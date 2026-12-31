//! SQL cursors: DECLARE, FETCH, MOVE and CLOSE.
//!
//! A cursor keeps the operators of its plan, with the snapshot of its
//! DECLARE, and takes rows from them as they are fetched; the transaction
//! keeps vacuum from removing what that snapshot sees
//! ([`crate::txn::Transaction::pin_snapshot`]). The rest of the rows is read
//! at once where the plan cannot stay open: at the commit that a cursor WITH
//! HOLD survives, before a statement that changes relations, for a query
//! that locks rows, and on a reader node, whose pages replay changes.
//!
//! Only a cursor declared SCROLL keeps the rows it returned, to move
//! backward; PostgreSQL allows that also for some plans without the word.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use sqlparser::ast;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use super::error::{Result, SqlError, code};
use super::exec::Operator;
use super::plan::OutCol;
use super::spill::{Memory, RowCursor, RowStore, Rows};
use crate::types::{TimestampMicros, Value};

type Row = Vec<Value>;

/// Where FETCH and MOVE go, with PostgreSQL's meaning of the counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// `None`: all the rows ahead.
    Forward(Option<u64>),
    Backward(Option<u64>),
    Absolute(i64),
    Relative(i64),
}

/// Where a cursor's rows come from.
enum Source {
    Plan(Box<dyn Operator>),
    Rows(Rows),
    /// Reading it failed.
    Failed,
}

pub struct Cursor {
    /// The DECLARE.
    pub statement: String,
    pub columns: Vec<OutCol>,
    pub scroll: bool,
    pub hold: bool,
    pub created: TimestampMicros,
    /// The transaction that declared it has committed.
    held: bool,
    /// The savepoints open around it.
    depth: usize,
    source: Source,
    /// Of a SCROLL cursor: the rows read so far.
    rows: RowStore,
    /// What was read of them from disk last.
    blocks: RowCursor,
    memory: Memory,
    /// The number of the current row, from 1; 0 before the first, and one
    /// more than there are after the last.
    pos: u64,
    /// The source has no more rows.
    done: bool,
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cursor({} at {})", self.statement, self.pos)
    }
}

impl Cursor {
    pub fn new(
        statement: String,
        columns: Vec<OutCol>,
        (scroll, hold): (bool, bool),
        depth: usize,
        created: TimestampMicros,
        memory: Memory,
    ) -> Self {
        Self {
            statement,
            columns,
            scroll,
            hold,
            created,
            held: false,
            depth,
            source: Source::Failed,
            rows: RowStore::indexed(&memory),
            blocks: RowCursor::default(),
            memory,
            pos: 0,
            done: false,
        }
    }

    pub fn read_plan(mut self, plan: Box<dyn Operator>) -> Self {
        self.source = Source::Plan(plan);
        self
    }

    pub fn read_rows(mut self, rows: Rows) -> Self {
        self.source = Source::Rows(rows);
        self
    }

    /// The source's next row.
    fn pull(&mut self) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        let r = match &mut self.source {
            Source::Plan(p) => p.next(),
            Source::Rows(r) => r.next_row(),
            Source::Failed => {
                return Err(SqlError::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "portal of the cursor cannot be run",
                ));
            }
        };
        match &r {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.done = true;
                self.source = Source::Rows(Rows::of(Vec::new(), None));
            }
            Err(_) => self.source = Source::Failed,
        }
        r
    }

    /// Row `i` of those read so far.
    fn kept(&mut self, i: usize) -> Result<Option<Row>> {
        let row = self.rows.get(i, &mut self.blocks)?;
        Ok(row.map(Cow::into_owned))
    }

    /// Reads what is left (into memory, or a temporary file) and closes the
    /// plan.
    fn read_rest(&mut self) -> Result<()> {
        if !matches!(self.source, Source::Plan(_)) {
            return Ok(());
        }
        let mut rows = RowStore::new(&self.memory);
        while let Some(r) = self.pull()? {
            rows.push(r)?;
        }
        self.done = false;
        self.source = Source::Rows(rows.into_rows());
        Ok(())
    }

    fn only_forward() -> SqlError {
        SqlError::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cursor can only scan forward",
        )
    }

    /// Moves to the next row; `None` and after the last if there is none.
    fn step(&mut self) -> Result<Option<Row>> {
        let next = usize::try_from(self.pos).unwrap_or(usize::MAX);
        if self.scroll && next < self.rows.len() {
            self.pos += 1;
            return self.kept(next);
        }
        if self.scroll && next > self.rows.len() {
            return Ok(None); // after the last already
        }
        match self.pull()? {
            Some(r) => {
                self.pos += 1;
                if self.scroll {
                    self.rows.push(r.clone())?;
                }
                Ok(Some(r))
            }
            None => {
                self.end();
                Ok(None)
            }
        }
    }

    /// After the last row, once the source has ended.
    fn end(&mut self) {
        if self.scroll {
            self.pos = self.rows.len() as u64 + 1;
        }
    }

    /// Up to `n` rows ahead; the count without the rows for MOVE.
    fn forward(&mut self, n: Option<u64>, keep: bool) -> Result<(RowStore, u64)> {
        let (mut out, mut count) = (RowStore::new(&self.memory), 0);
        while n.is_none_or(|n| count < n) {
            let Some(r) = self.step()? else {
                break;
            };
            count += 1;
            if keep {
                out.push(r)?;
            }
        }
        Ok((out, count))
    }

    fn backward(&mut self, n: Option<u64>, keep: bool) -> Result<(RowStore, u64)> {
        if !self.scroll {
            return Err(Self::only_forward());
        }
        let (mut out, mut count) = (RowStore::new(&self.memory), 0);
        while self.pos > 0 && n.is_none_or(|n| count < n) {
            self.pos -= 1;
            let Some(i) = self.pos.checked_sub(1) else {
                break;
            };
            count += 1;
            if keep && let Some(r) = self.kept(usize::try_from(i).unwrap_or(usize::MAX))? {
                out.push(r)?;
            }
        }
        Ok((out, count))
    }

    /// The current row again.
    fn again(&mut self, keep: bool) -> Result<(RowStore, u64)> {
        let on_row = self.pos > 0
            && match self.scroll {
                true => self.pos <= self.rows.len() as u64,
                false => !self.done,
            };
        match (on_row, keep) {
            (false, _) => Ok((RowStore::new(&self.memory), 0)),
            (true, false) => Ok((RowStore::new(&self.memory), 1)),
            (true, true) if self.scroll => {
                self.pos -= 1;
                self.forward(Some(1), true)
            }
            (true, true) => Err(Self::only_forward()),
        }
    }

    /// FETCH, or MOVE if not `keep`: the rows, and how many there were.
    fn go(&mut self, to: Direction, keep: bool) -> Result<(RowStore, u64)> {
        match to {
            Direction::Forward(Some(0)) | Direction::Backward(Some(0)) | Direction::Relative(0) => {
                self.again(keep)
            }
            Direction::Forward(n) => self.forward(n, keep),
            Direction::Backward(n) => self.backward(n, keep),
            Direction::Relative(n) if n > 0 => {
                self.forward(Some(n.unsigned_abs() - 1), false)?;
                self.forward(Some(1), keep)
            }
            Direction::Relative(n) => {
                self.backward(Some(n.unsigned_abs() - 1), false)?;
                self.backward(Some(1), keep)
            }
            Direction::Absolute(n) if n >= 0 => {
                let n = n.unsigned_abs();
                if n <= self.pos && self.pos > 0 {
                    if !self.scroll {
                        return Err(Self::only_forward());
                    }
                    self.pos = n.saturating_sub(1);
                } else if n > 0 {
                    let ahead = n - 1 - self.pos;
                    self.forward(Some(ahead), false)?;
                }
                if n == 0 {
                    self.pos = 0;
                    return Ok((RowStore::new(&self.memory), 0));
                }
                self.forward(Some(1), keep)
            }
            Direction::Absolute(n) => {
                if !self.scroll {
                    return Err(Self::only_forward());
                }
                self.forward(None, false)?;
                self.backward(Some(n.unsigned_abs() - 1), false)?;
                self.backward(Some(1), keep)
            }
        }
    }
}

/// The cursors of a session, by name.
#[derive(Debug, Default)]
pub struct Cursors {
    open: BTreeMap<String, Cursor>,
}

fn no_cursor(name: &str) -> SqlError {
    SqlError::new(
        code::INVALID_CURSOR_NAME,
        format!("cursor \"{name}\" does not exist"),
    )
}

impl Cursors {
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Cursor)> {
        self.open.iter()
    }

    pub fn get(&self, name: &str) -> Result<&Cursor> {
        self.open.get(name).ok_or_else(|| no_cursor(name))
    }

    /// Fails if `name` is taken.
    pub fn check_new(&self, name: &str) -> Result<()> {
        match self.open.contains_key(name) {
            false => Ok(()),
            true => Err(SqlError::new(
                code::DUPLICATE_CURSOR,
                format!("cursor \"{name}\" already exists"),
            )),
        }
    }

    pub fn insert(&mut self, name: String, c: Cursor) {
        self.open.insert(name, c);
    }

    pub fn fetch(&mut self, name: &str, to: Direction, keep: bool) -> Result<(RowStore, u64)> {
        let c = self.open.get_mut(name).ok_or_else(|| no_cursor(name))?;
        c.go(to, keep)
    }

    /// CLOSE; all of them for no name.
    pub fn close(&mut self, name: Option<&str>) -> Result<()> {
        match name {
            None => self.open.clear(),
            Some(n) => {
                self.open.remove(n).ok_or_else(|| no_cursor(n))?;
            }
        }
        Ok(())
    }

    /// Reads the open plans to their ends: relations are about to change.
    pub fn read_plans(&mut self) -> Result<()> {
        self.open.values_mut().try_for_each(Cursor::read_rest)
    }

    /// Before a commit: reads the rest of those WITH HOLD.
    pub fn before_commit(&mut self) -> Result<()> {
        let mut of = self.open.values_mut().filter(|c| c.hold);
        of.try_for_each(Cursor::read_rest)
    }

    /// The transaction ended: those of it are closed, but for those WITH
    /// HOLD if it committed.
    pub fn end_transaction(&mut self, committed: bool) {
        self.open.retain(|_, c| {
            c.held |= c.hold && committed;
            c.held
        });
    }

    /// ROLLBACK TO a savepoint which has `depth` savepoints open with it:
    /// those declared since are closed.
    pub fn roll_back(&mut self, depth: usize) {
        self.open.retain(|_, c| c.held || c.depth < depth);
    }

    /// RELEASE, which leaves `depth` savepoints open.
    pub fn release(&mut self, depth: usize) {
        for c in self.open.values_mut() {
            c.depth = c.depth.min(depth);
        }
    }
}

/// `FETCH` and `MOVE [direction] [FROM | IN] name`, which sqlparser reads
/// only in part. A MOVE is a FETCH with INTO, which SQL (outside of
/// functions) does not have.
pub fn parse_fetch(p: &mut Parser<'_>) -> Result<ast::Statement> {
    let is_move = match p.next_token().token {
        Token::Word(w) => w.value.eq_ignore_ascii_case("move"),
        _ => false,
    };
    let number = |p: &mut Parser<'_>| -> Result<Option<ast::ValueWithSpan>> {
        let minus = p.consume_token(&Token::Minus);
        let plus = !minus && p.consume_token(&Token::Plus);
        if !minus && !plus && !matches!(p.peek_token_ref().token, Token::Number(..)) {
            return Ok(None);
        }
        let mut n = p.parse_number_value()?;
        if let ast::Value::Number(text, _) = &mut n.value
            && minus
        {
            text.insert(0, '-');
        }
        Ok(Some(n))
    };
    use ast::FetchDirection as D;
    let words = [
        Keyword::NEXT,
        Keyword::PRIOR,
        Keyword::FIRST,
        Keyword::LAST,
        Keyword::ABSOLUTE,
        Keyword::RELATIVE,
        Keyword::FORWARD,
        Keyword::BACKWARD,
        Keyword::ALL,
    ];
    let needed = |p: &mut Parser<'_>| -> Result<ast::ValueWithSpan> {
        match number(p)? {
            Some(n) => Ok(n),
            None => Ok(p.expected_ref("a number", p.peek_token_ref())?),
        }
    };
    let direction = match p.parse_one_of_keywords(&words) {
        Some(Keyword::PRIOR) => D::Prior,
        Some(Keyword::FIRST) => D::First,
        Some(Keyword::LAST) => D::Last,
        Some(Keyword::ALL) => D::All,
        Some(Keyword::ABSOLUTE) => D::Absolute { limit: needed(p)? },
        Some(Keyword::RELATIVE) => D::Relative { limit: needed(p)? },
        Some(Keyword::FORWARD) if p.parse_keyword(Keyword::ALL) => D::ForwardAll,
        Some(Keyword::FORWARD) => D::Forward { limit: number(p)? },
        Some(Keyword::BACKWARD) if p.parse_keyword(Keyword::ALL) => D::BackwardAll,
        Some(Keyword::BACKWARD) => D::Backward { limit: number(p)? },
        Some(_) => D::Next,
        None => match number(p)? {
            Some(limit) => D::Count { limit },
            None => D::Next,
        },
    };
    let position = match p.parse_one_of_keywords(&[Keyword::FROM, Keyword::IN]) {
        Some(Keyword::IN) => ast::FetchPosition::In,
        _ => ast::FetchPosition::From,
    };
    let name = p.parse_identifier()?;
    Ok(ast::Statement::Fetch {
        name,
        direction,
        position,
        into: is_move.then(|| ast::Ident::new("move").into()),
    })
}

/// The direction of a parsed FETCH.
pub fn direction(d: &ast::FetchDirection) -> Result<Direction> {
    use ast::FetchDirection as D;
    let int = |v: &ast::ValueWithSpan| {
        let text = v.value.to_string();
        text.parse::<i32>().map(i64::from).map_err(|_| {
            SqlError::new(
                code::SYNTAX_ERROR,
                format!("syntax error at or near \"{text}\""),
            )
        })
    };
    // A negative count goes the other way.
    let count = |n: i64| match n {
        0.. => Direction::Forward(Some(n.unsigned_abs())),
        _ => Direction::Backward(Some(n.unsigned_abs())),
    };
    let limit = |v: &Option<ast::ValueWithSpan>| v.as_ref().map_or(Ok(1), int);
    Ok(match d {
        D::Next => Direction::Forward(Some(1)),
        D::Prior => Direction::Backward(Some(1)),
        D::First => Direction::Absolute(1),
        D::Last => Direction::Absolute(-1),
        D::Absolute { limit } => Direction::Absolute(int(limit)?),
        D::Relative { limit } => Direction::Relative(int(limit)?),
        D::All | D::ForwardAll => Direction::Forward(None),
        D::BackwardAll => Direction::Backward(None),
        D::Count { limit } => count(int(limit)?),
        D::Forward { limit: n } => count(limit(n)?),
        D::Backward { limit: n } => count(-limit(n)?),
    })
}
