//! The window operator: reads its input, sorted by PARTITION BY and ORDER
//! BY, one partition at a time and appends the results of the window
//! functions to each row.
//!
//! A partition is kept as rows, on disk if it is large; what is known about
//! the current row (its peers, the state of the aggregates) moves with it,
//! so nothing else grows with the partition.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::Arc;

use super::error::{Result, SqlError, code};
use super::exec::{
    Acc, CHECK_EVERY, ExecEnv, Operator, Row, acc_init, acc_result, acc_row, compare_keys,
    eval_all, group_key,
};
use super::expr::Expr;
use super::plan::{AggCall, Frame, FrameBound, SortKey, WindowCall, WindowFunc};
use super::spill::{Account, Memory, RowCursor, RowStore};
use crate::types::Value;

pub(super) struct Window {
    input: Box<dyn Operator>,
    partition: Vec<Expr>,
    order: Vec<SortKey>,
    calls: Vec<WindowCall>,
    env: Arc<ExecEnv>,
    memory: Memory,
    /// The first row of the next partition and its partition key.
    ahead: Option<(Vec<u8>, Row)>,
    done: bool,
    current: Option<Partition>,
}

/// The rows of one partition in order, and the state of each call at the
/// current one.
struct Partition {
    rows: RowStore,
    /// Blocks read last from disk.
    blocks: RefCell<RowCursor>,
    calls: Vec<Running>,
    /// The current row, and its peers (the rows equal to it in ORDER BY;
    /// all of them without one).
    at: usize,
    peers: std::ops::Range<usize>,
    /// How many groups of peers there are up to that one.
    group: usize,
}

/// A window call while its partition is gone through.
struct Running {
    frame: Bounds,
    agg: Option<AggState>,
    /// ntile: the number of buckets, read from the first row.
    buckets: Option<i32>,
}

/// The state of an aggregate over the rows `lo..hi`.
struct AggState {
    acc: Acc,
    lo: usize,
    hi: usize,
    result: Option<Value>,
    account: Account,
}

impl Partition {
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn row(&self, i: usize) -> Result<Cow<'_, [Value]>> {
        self.rows
            .get(i, &mut self.blocks.borrow_mut())?
            .ok_or_else(|| SqlError::internal("row of a window partition"))
    }

    /// Finds the peers of the current row if it is the first after those of
    /// the row before.
    fn find_peers(&mut self, order: &[SortKey], env: &ExecEnv) -> Result<()> {
        if self.at < self.peers.end {
            return Ok(());
        }
        let keys =
            |row: &[Value]| -> Result<Row> { order.iter().map(|k| k.expr.eval(row)).collect() };
        self.group += 1;
        self.peers = self.at..self.at + 1;
        if order.is_empty() {
            self.peers.end = self.len();
            return Ok(());
        }
        let first = keys(&self.row(self.at)?)?;
        while self.peers.end < self.len() {
            if self.peers.end.is_multiple_of(CHECK_EVERY) {
                env.check()?;
            }
            let next = keys(&self.row(self.peers.end)?)?;
            if compare_keys(&first, &next, order) != Ordering::Equal {
                break;
            }
            self.peers.end += 1;
        }
        Ok(())
    }
}

/// A frame with its offsets known.
struct Bounds {
    /// ROWS, not RANGE.
    by_row: bool,
    start: Bound,
    end: Bound,
}

enum Bound {
    Unbounded,
    /// Rows after the current one (before it if negative).
    At(i64),
}

impl Bounds {
    fn new(f: &Frame) -> Result<Self> {
        let offset = |e: &Expr, which: &str| match e.eval(&[])? {
            Value::Int8(n @ 0..) => Ok(n),
            Value::Int8(_) => Err(SqlError::new(
                code::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
                format!("frame {which} offset must not be negative"),
            )),
            _ => Err(SqlError::new(
                code::NULL_VALUE_NOT_ALLOWED,
                format!("frame {which} offset must not be null"),
            )),
        };
        let bound = |b: &FrameBound, which: &str| {
            Ok::<_, SqlError>(match b {
                FrameBound::Unbounded => Bound::Unbounded,
                FrameBound::CurrentRow => Bound::At(0),
                FrameBound::Preceding(e) => Bound::At(-offset(e, which)?),
                FrameBound::Following(e) => Bound::At(offset(e, which)?),
            })
        };
        Ok(Self {
            by_row: f.rows,
            start: bound(&f.start, "starting")?,
            end: bound(&f.end, "ending")?,
        })
    }

    /// The rows of the current row's frame, from the first to before the
    /// second.
    fn rows(&self, p: &Partition) -> (usize, usize) {
        let (n, i) = (p.len(), p.at);
        let clamp = |at: i64| usize::try_from(at.max(0)).unwrap_or(n).min(n);
        let start = match self.start {
            Bound::Unbounded => 0,
            Bound::At(_) if !self.by_row => p.peers.start,
            Bound::At(by) => clamp((i as i64).saturating_add(by)),
        };
        let end = match self.end {
            Bound::Unbounded => n,
            Bound::At(_) if !self.by_row => p.peers.end,
            Bound::At(by) => clamp((i as i64).saturating_add(by).saturating_add(1)),
        };
        (start, end.max(start))
    }
}

impl Window {
    pub fn new(
        input: Box<dyn Operator>,
        partition: Vec<Expr>,
        order: Vec<SortKey>,
        calls: Vec<WindowCall>,
        env: Arc<ExecEnv>,
        memory: Memory,
    ) -> Self {
        Self {
            input,
            partition,
            order,
            calls,
            env,
            memory,
            ahead: None,
            done: false,
            current: None,
        }
    }

    fn pull(&mut self) -> Result<Option<(Vec<u8>, Row)>> {
        let Some(row) = self.input.next()? else {
            self.done = true;
            return Ok(None);
        };
        let mut key = Vec::new();
        group_key(&eval_all(&self.partition, &row)?, &mut key);
        Ok(Some((key, row)))
    }

    /// Reads the next partition; `None` after the last one.
    fn next_partition(&mut self) -> Result<Option<Partition>> {
        let first = match self.ahead.take() {
            Some(r) => Some(r),
            None if self.done => None,
            None => self.pull()?,
        };
        let Some((key, row)) = first else {
            return Ok(None);
        };
        let mut rows = RowStore::indexed(&self.memory);
        rows.push(row)?;
        while let Some((k, row)) = self.pull()? {
            if k != key {
                self.ahead = Some((k, row));
                break;
            }
            rows.push(row)?;
        }
        let mut p = Partition {
            rows,
            blocks: RefCell::default(),
            calls: Vec::with_capacity(self.calls.len()),
            at: 0,
            peers: 0..0,
            group: 0,
        };
        for c in &self.calls {
            self.env.check()?;
            let call = Running {
                frame: Bounds::new(&c.frame)?,
                agg: match &c.func {
                    WindowFunc::Agg(a) => Some(AggState {
                        acc: acc_init(a),
                        lo: 0,
                        hi: 0,
                        result: None,
                        account: self.memory.account(),
                    }),
                    _ => None,
                },
                buckets: match c.func {
                    WindowFunc::Ntile => arg_int(c, 0, &p.row(0)?)?,
                    _ => None,
                },
            };
            p.calls.push(call);
        }
        Ok(Some(p))
    }
}

/// `call` over the current row's frame, `start..end`. A frame that only
/// grew at its end adds the new rows to the last one's state; any other is
/// computed from its first row.
fn aggregate(
    call: &AggCall,
    s: &mut AggState,
    (start, end): (usize, usize),
    p: &Partition,
    env: &ExecEnv,
) -> Result<Value> {
    if let Some(last) = &s.result
        && (start, end) == (s.lo, s.hi)
    {
        return Ok(last.clone());
    }
    if start != s.lo || end < s.hi {
        s.acc = acc_init(call);
        s.account.clear();
        s.hi = start;
    }
    s.lo = start;
    while s.hi < end {
        if s.hi.is_multiple_of(CHECK_EVERY) {
            env.check()?;
        }
        let grown = acc_row(&mut s.acc, call, &p.row(s.hi)?)?;
        s.account.grow(grown)?;
        s.hi += 1;
    }
    let v = acc_result(s.acc.clone(), call)?;
    s.result = Some(v.clone());
    Ok(v)
}

/// The result of `call` for the current row of `p`.
fn result(
    call: &WindowCall,
    state: &mut Running,
    p: &Partition,
    row: &[Value],
    env: &ExecEnv,
) -> Result<Value> {
    let (n, i) = (p.len(), p.at);
    let int = |i: usize| Value::Int8(i as i64);
    Ok(match &call.func {
        WindowFunc::Agg(a) => {
            let s = (state.agg.as_mut()).ok_or_else(|| SqlError::internal("aggregate window"))?;
            aggregate(a, s, state.frame.rows(p), p, env)?
        }
        WindowFunc::RowNumber => int(i + 1),
        WindowFunc::Rank => int(p.peers.start + 1),
        WindowFunc::DenseRank => int(p.group),
        WindowFunc::PercentRank if n == 1 => Value::Float8(0.0),
        WindowFunc::PercentRank => Value::Float8(p.peers.start as f64 / (n - 1) as f64),
        WindowFunc::CumeDist => Value::Float8(p.peers.end as f64 / n as f64),
        WindowFunc::Ntile => match state.buckets {
            None => Value::Null,
            Some(b) => Value::Int4(ntile(i, n, b)?),
        },
        WindowFunc::Lag | WindowFunc::Lead => {
            let by = match call.args.len() {
                1 => Some(1),
                _ => arg_int(call, 1, row)?,
            };
            let Some(by) = by else {
                return Ok(Value::Null);
            };
            let by = i64::from(by);
            let at = match call.func {
                WindowFunc::Lag => i as i64 - by,
                _ => i as i64 + by,
            };
            match usize::try_from(at).ok().filter(|&at| at < n) {
                Some(at) => arg(call, 0, &p.row(at)?)?,
                None if call.args.len() > 2 => arg(call, 2, row)?,
                None => Value::Null,
            }
        }
        WindowFunc::FirstValue | WindowFunc::LastValue | WindowFunc::NthValue => {
            let (start, end) = state.frame.rows(p);
            let at = match call.func {
                WindowFunc::FirstValue => Some(start),
                WindowFunc::LastValue => end.checked_sub(1),
                _ => match arg_int(call, 1, row)? {
                    None => None,
                    Some(k @ 1..) => Some(start + k as usize - 1),
                    Some(_) => {
                        return Err(SqlError::new(
                            code::INVALID_ARGUMENT_FOR_NTH_VALUE,
                            "argument of nth_value must be greater than zero",
                        ));
                    }
                },
            };
            match at.filter(|at| (start..end).contains(at)) {
                Some(at) => arg(call, 0, &p.row(at)?)?,
                None => Value::Null,
            }
        }
    })
}

/// Argument `i` of `call` for `row`.
fn arg(call: &WindowCall, i: usize, row: &[Value]) -> Result<Value> {
    match call.args.get(i) {
        Some(e) => e.eval(row),
        None => Err(SqlError::internal("window function argument")),
    }
}

fn arg_int(call: &WindowCall, i: usize, row: &[Value]) -> Result<Option<i32>> {
    match arg(call, i, row)? {
        Value::Null => Ok(None),
        Value::Int4(n) => Ok(Some(n)),
        _ => Err(SqlError::internal("window function argument type")),
    }
}

/// The bucket of row `i` of `n` rows divided into `buckets`, the first ones
/// being a row larger if they do not divide evenly.
fn ntile(i: usize, n: usize, buckets: i32) -> Result<i32> {
    let b = match usize::try_from(buckets) {
        Ok(b) if b > 0 => b,
        _ => {
            return Err(SqlError::new(
                code::INVALID_ARGUMENT_FOR_NTILE,
                "argument of ntile must be greater than zero",
            ));
        }
    };
    let (size, larger) = (n / b, n % b);
    let in_larger = larger * (size + 1);
    let at = if i < in_larger {
        i / (size + 1)
    } else {
        larger + (i - in_larger) / size
    };
    Ok(at as i32 + 1)
}

impl Operator for Window {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            let Some(p) = &mut self.current else {
                self.current = self.next_partition()?;
                if self.current.is_none() {
                    return Ok(None);
                }
                continue;
            };
            if p.at == p.len() {
                self.current = None;
                continue;
            }
            p.find_peers(&self.order, &self.env)?;
            let mut calls = std::mem::take(&mut p.calls);
            let mut row = p.row(p.at)?.into_owned();
            let width = row.len();
            for (c, state) in self.calls.iter().zip(&mut calls) {
                let v = result(c, state, p, &row[..width], &self.env)?;
                row.push(v);
            }
            p.calls = calls;
            p.at += 1;
            return Ok(Some(row));
        }
    }
}
