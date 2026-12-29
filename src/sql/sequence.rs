//! Sequences: CREATE, ALTER and DROP SEQUENCE, and what nextval(), currval(),
//! lastval() and setval() do.
//!
//! Taking a value changes the sequence's page at once, outside the
//! transaction (`access::sequence`). A bound call holds the sequence it
//! names, so evaluating one looks nothing up.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use sqlparser::ast;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use super::binder::{Binder, data_type, function_names, ident, object_name, parse_expr};
use super::error::{Result, SqlError, code};
use super::expr::Expr;
use super::session::{QueryResult, Session, check_not_view};
use super::{access, sysviews};
use crate::access::sequence::{self, SequenceError, State, Steps};
use crate::buffer::BufferPool;
use crate::catalog::{
    Catalog, CatalogError, Column, RelKind, RelationInfo, SequenceDef, SequenceInfo, SequenceType,
};
use crate::lock::LockMode;
use crate::storage::backend::RelFileId;
use crate::txn::Transaction;
use crate::types::{DataType, Value};
use crate::wal::recovery::FIRST_OID;

/// What a session remembers of the sequences it used.
#[derive(Debug, Default)]
pub struct SessionSequences {
    values: Mutex<Values>,
    /// A value was taken whose WAL record may not be durable.
    unflushed: AtomicBool,
}

#[derive(Debug, Default)]
struct Values {
    /// The last value nextval() returned here, by sequence oid.
    current: HashMap<u32, i64>,
    /// The sequence nextval() was last called on.
    last: Option<u32>,
}

impl SessionSequences {
    /// Whether a value was taken since the last call that only a flush of
    /// the WAL makes safe to give out.
    pub fn take_unflushed(&self) -> bool {
        self.unflushed.swap(false, Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqFunc {
    Nextval,
    Currval,
    Setval,
    Lastval,
}

impl SeqFunc {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "nextval" => Self::Nextval,
            "currval" => Self::Currval,
            "setval" => Self::Setval,
            "lastval" => Self::Lastval,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Nextval => "nextval",
            Self::Currval => "currval",
            Self::Setval => "setval",
            Self::Lastval => "lastval",
        }
    }
}

/// The sequence a call names.
#[derive(Debug)]
pub struct Target {
    pub info: SequenceInfo,
    pub pool: Arc<BufferPool>,
    /// Whether the user may make the call. Checked when it is made: a
    /// DEFAULT that is not used needs no privilege.
    pub allowed: bool,
}

/// A bound call.
#[derive(Debug, Clone)]
pub struct SeqCall {
    pub func: SeqFunc,
    /// None for lastval().
    pub target: Option<Arc<Target>>,
    /// setval()'s value and is_called.
    pub args: Vec<Expr>,
    pub session: Arc<SessionSequences>,
}

impl PartialEq for SeqCall {
    fn eq(&self, o: &Self) -> bool {
        let oid = |c: &Self| c.target.as_ref().map(|t| t.info.oid);
        self.func == o.func && oid(self) == oid(o) && self.args == o.args
    }
}

fn failed(e: SequenceError, func: SeqFunc, name: &str) -> SqlError {
    match e {
        SequenceError::Exhausted(limit, max) => SqlError::new(
            code::SEQUENCE_GENERATOR_LIMIT_EXCEEDED,
            format!(
                "{}: reached {} value of sequence \"{name}\" ({limit})",
                func.name(),
                if max { "maximum" } else { "minimum" }
            ),
        ),
        other => CatalogError::from(other).into(),
    }
}

fn undefined(msg: String) -> SqlError {
    SqlError::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, msg)
}

impl SeqCall {
    pub fn eval(&self, row: &[Value]) -> Result<Value> {
        let Some(t) = &self.target else {
            let v = self.session.values.lock();
            return v
                .last
                .and_then(|oid| v.current.get(&oid))
                .map(|&n| Value::Int8(n))
                .ok_or_else(|| undefined("lastval is not yet defined in this session".to_owned()));
        };
        let s = &t.info;
        // NULL in, NULL out, before anything is checked.
        let args = self
            .args
            .iter()
            .map(|a| a.eval(row))
            .collect::<Result<Vec<_>>>()?;
        if args.contains(&Value::Null) {
            return Ok(Value::Null);
        }
        if !t.allowed {
            return Err(SqlError::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for sequence {}", s.name),
            ));
        }
        if self.func != SeqFunc::Currval && t.pool.read_only() {
            return Err(SqlError::new(
                code::READ_ONLY_SQL_TRANSACTION,
                format!(
                    "cannot execute {}() in a read-only transaction",
                    self.func.name()
                ),
            ));
        }
        let failed = |e| failed(e, self.func, &s.name);
        match self.func {
            SeqFunc::Nextval => {
                let taken = sequence::next(&t.pool, s.rel, &s.def.steps).map_err(failed)?;
                if taken.unflushed {
                    self.session.unflushed.store(true, Ordering::Relaxed);
                }
                let mut v = self.session.values.lock();
                v.current.insert(s.oid, taken.value);
                v.last = Some(s.oid);
                Ok(Value::Int8(taken.value))
            }
            SeqFunc::Currval => self
                .session
                .values
                .lock()
                .current
                .get(&s.oid)
                .map(|&n| Value::Int8(n))
                .ok_or_else(|| {
                    undefined(format!(
                        "currval of sequence \"{}\" is not yet defined in this session",
                        s.name
                    ))
                }),
            SeqFunc::Setval => {
                let (n, called) = match args.as_slice() {
                    [Value::Int8(n)] => (*n, true),
                    [Value::Int8(n), Value::Bool(c)] => (*n, *c),
                    _ => return Err(SqlError::internal("setval arguments")),
                };
                let Steps { min, max, .. } = s.def.steps;
                if n < min || n > max {
                    return Err(SqlError::new(
                        code::NUMERIC_VALUE_OUT_OF_RANGE,
                        format!(
                            "setval: value {n} is out of bounds for sequence \"{}\" ({min}..{max})",
                            s.name
                        ),
                    ));
                }
                sequence::set(&t.pool, s.rel, State::at(n, called)).map_err(failed)?;
                self.session.unflushed.store(true, Ordering::Relaxed);
                if called {
                    self.session.values.lock().current.insert(s.oid, n);
                }
                Ok(Value::Int8(n))
            }
            SeqFunc::Lastval => Err(SqlError::internal("lastval of a sequence")),
        }
    }
}

fn invalid(msg: String) -> SqlError {
    SqlError::new(code::INVALID_PARAMETER_VALUE, msg)
}

fn number(e: &ast::Expr) -> Result<i64> {
    let text = e.to_string();
    text.trim_start_matches('+').parse().map_err(|_| {
        SqlError::new(
            code::NUMERIC_VALUE_OUT_OF_RANGE,
            format!("value \"{text}\" is out of range for type bigint"),
        )
    })
}

/// The definition the options of CREATE SEQUENCE or IDENTITY give; `ty`
/// without AS.
pub fn definition(options: &[ast::SequenceOptions], ty: SequenceType) -> Result<SequenceDef> {
    define(options, ty, None)
}

/// The definition `options` give a new sequence of type `ty`, or make of
/// `old` (PostgreSQL's init_params). OWNED BY is not looked at.
fn define(
    options: &[ast::SequenceOptions],
    ty: SequenceType,
    old: Option<&SequenceDef>,
) -> Result<SequenceDef> {
    use ast::SequenceOptions as O;
    let mut ty = ty;
    let (mut increment, mut cache, mut cycle) = old.map_or((1, 1, false), |d| {
        (d.steps.increment, d.cache, d.steps.cycle)
    });
    // Of MINVALUE and MAXVALUE: Some(None) is NO.
    let (mut min, mut max, mut start) = (None, None, None);
    for o in options {
        match o {
            O::DataType(t) => {
                ty = match data_type(t) {
                    Ok(DataType::Int2) => SequenceType::SmallInt,
                    Ok(DataType::Int4) => SequenceType::Integer,
                    Ok(DataType::Int8) => SequenceType::BigInt,
                    _ => {
                        return Err(invalid(
                            "sequence type must be smallint, integer, or bigint".to_owned(),
                        ));
                    }
                }
            }
            O::IncrementBy(e, _) => increment = number(e)?,
            O::MinValue(e) => min = Some(e.as_ref().map(number).transpose()?),
            O::MaxValue(e) => max = Some(e.as_ref().map(number).transpose()?),
            O::StartWith(e, _) => start = Some(number(e)?),
            O::Cache(e) => cache = number(e)?,
            // The parser's flag is for NO CYCLE.
            O::Cycle(no) => cycle = !no,
            O::OwnedBy(_) => {}
        }
    }
    if increment == 0 {
        return Err(invalid("INCREMENT must not be zero".to_owned()));
    }
    let (low, high) = ty.range();
    let up = increment > 0;
    // A bound at the end of the old type moves to that of the new one.
    let old_range = old.filter(|d| d.ty != ty).map(|d| d.ty.range());
    let max = match (max, old) {
        (Some(Some(v)), _) => v,
        (None, Some(d)) if old_range.is_none_or(|(_, h)| h != d.steps.max) => d.steps.max,
        (None, Some(_)) => high,
        _ => {
            if up {
                high
            } else {
                -1
            }
        }
    };
    let min = match (min, old) {
        (Some(Some(v)), _) => v,
        (None, Some(d)) if old_range.is_none_or(|(l, _)| l != d.steps.min) => d.steps.min,
        (None, Some(_)) => low,
        _ => {
            if up {
                1
            } else {
                low
            }
        }
    };
    for (v, what) in [(max, "MAXVALUE"), (min, "MINVALUE")] {
        if !(low..=high).contains(&v) {
            return Err(invalid(format!(
                "{what} ({v}) is out of range for sequence data type {}",
                ty.name()
            )));
        }
    }
    if min >= max {
        return Err(invalid(format!(
            "MINVALUE ({min}) must be less than MAXVALUE ({max})"
        )));
    }
    let start = match (start, old) {
        (Some(v), _) => v,
        (None, Some(d)) => d.start,
        (None, None) if up => min,
        (None, None) => max,
    };
    within("START", start, min, max)?;
    if cache <= 0 {
        return Err(invalid(format!(
            "CACHE ({cache}) must be greater than zero"
        )));
    }
    Ok(SequenceDef {
        ty,
        start,
        steps: Steps {
            increment,
            min,
            max,
            cycle,
        },
        cache,
        owned_by: old.and_then(|d| d.owned_by),
    })
}

fn within(what: &str, v: i64, min: i64, max: i64) -> Result<()> {
    if v < min {
        return Err(invalid(format!(
            "{what} value ({v}) cannot be less than MINVALUE ({min})"
        )));
    }
    if v > max {
        return Err(invalid(format!(
            "{what} value ({v}) cannot be greater than MAXVALUE ({max})"
        )));
    }
    Ok(())
}

/// What OWNED BY names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    None,
    Column { table: String, column: String },
}

/// The OWNED BY among `options`.
pub fn owner(options: &[ast::SequenceOptions]) -> Result<Option<Owner>> {
    let name = options.iter().find_map(|o| match o {
        ast::SequenceOptions::OwnedBy(n) => Some(n),
        _ => None,
    });
    let name = match name {
        None => return Ok(None),
        Some(None) => return Ok(Some(Owner::None)),
        Some(Some(n)) => n,
    };
    match name.0.as_slice() {
        [table @ .., ast::ObjectNamePart::Identifier(c)] if !table.is_empty() => {
            Ok(Some(Owner::Column {
                table: object_name(&ast::ObjectName(table.to_vec()))?,
                column: ident(c),
            }))
        }
        _ => Err(SqlError::new(code::SYNTAX_ERROR, "invalid OWNED BY option")),
    }
}

/// ALTER SEQUENCE.
#[derive(Debug, Clone, PartialEq)]
pub struct Alter {
    pub name: String,
    pub if_exists: bool,
    options: Vec<ast::SequenceOptions>,
    owner: Option<Owner>,
    /// RESTART, with a value or back to the start.
    restart: Option<Option<i64>>,
}

/// Parses ALTER SEQUENCE, which sqlparser does not know. The parser stands
/// after the two words.
///
/// The statement travels as an ALTER EXTERNAL TABLE, which PostgreSQL's
/// dialect never gives: one operation holds the options, and a second,
/// with RESTART, sets or drops a default ([`altered`] reads it back).
pub fn parse_alter(p: &mut Parser<'_>) -> Result<ast::Statement> {
    use ast::SequenceOptions as O;
    let if_exists = p.parse_keywords(&[Keyword::IF, Keyword::EXISTS]);
    let name = p.parse_object_name(false)?;
    for (word, what) in [
        (Keyword::RENAME, "ALTER SEQUENCE ... RENAME"),
        (Keyword::OWNER, "ALTER SEQUENCE ... OWNER TO"),
        (Keyword::SET, "ALTER SEQUENCE ... SET"),
    ] {
        if p.parse_keyword(word) {
            return Err(SqlError::unsupported(what));
        }
    }
    let mut options: Vec<O> = Vec::new();
    let mut restart = None;
    loop {
        let option = if p.parse_keyword(Keyword::RESTART) {
            let with = p.parse_keyword(Keyword::WITH);
            let op = if with || starts_number(p) {
                ast::AlterColumnOperation::SetDefault {
                    value: signed_number(p)?,
                }
            } else {
                ast::AlterColumnOperation::DropDefault
            };
            if restart.replace(op).is_some() {
                return Err(redundant());
            }
            continue;
        } else if p.parse_keyword(Keyword::INCREMENT) {
            let by = p.parse_keyword(Keyword::BY);
            O::IncrementBy(signed_number(p)?, by)
        } else if p.parse_keyword(Keyword::MINVALUE) {
            O::MinValue(Some(signed_number(p)?))
        } else if p.parse_keywords(&[Keyword::NO, Keyword::MINVALUE]) {
            O::MinValue(None)
        } else if p.parse_keyword(Keyword::MAXVALUE) {
            O::MaxValue(Some(signed_number(p)?))
        } else if p.parse_keywords(&[Keyword::NO, Keyword::MAXVALUE]) {
            O::MaxValue(None)
        } else if p.parse_keyword(Keyword::START) {
            let with = p.parse_keyword(Keyword::WITH);
            O::StartWith(signed_number(p)?, with)
        } else if p.parse_keyword(Keyword::CACHE) {
            O::Cache(signed_number(p)?)
        } else if p.parse_keywords(&[Keyword::NO, Keyword::CYCLE]) {
            O::Cycle(true)
        } else if p.parse_keyword(Keyword::CYCLE) {
            O::Cycle(false)
        } else if p.parse_keyword(Keyword::AS) {
            O::DataType(p.parse_data_type()?)
        } else if p.parse_keywords(&[Keyword::OWNED, Keyword::BY]) {
            let owner = p.parse_object_name(false)?;
            let none = matches!(owner.0.as_slice(), [ast::ObjectNamePart::Identifier(i)]
                if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("none"));
            O::OwnedBy((!none).then_some(owner))
        } else {
            break;
        };
        if options
            .iter()
            .any(|o| std::mem::discriminant(o) == std::mem::discriminant(&option))
        {
            return Err(redundant());
        }
        options.push(option);
    }
    if options.is_empty() && restart.is_none() {
        p.expected_ref::<()>("a sequence option", p.peek_token_ref())?;
    }
    let operation = |op| ast::AlterTableOperation::AlterColumn {
        column_name: ast::Ident::new("sequence"),
        op,
    };
    let given = ast::AlterColumnOperation::AddGenerated {
        generated_as: None,
        sequence_options: Some(options),
    };
    Ok(ast::Statement::AlterTable(ast::AlterTable {
        name,
        if_exists,
        only: false,
        operations: std::iter::once(given)
            .chain(restart)
            .map(operation)
            .collect(),
        location: None,
        on_cluster: None,
        table_type: Some(ast::AlterTableType::External),
        end_token: ast::helpers::attached_token::AttachedToken::empty(),
    }))
}

fn redundant() -> SqlError {
    SqlError::new(code::SYNTAX_ERROR, "conflicting or redundant options")
}

fn starts_number(p: &Parser<'_>) -> bool {
    matches!(
        p.peek_token_ref().token,
        Token::Number(..) | Token::Minus | Token::Plus
    )
}

fn signed_number(p: &mut Parser<'_>) -> Result<ast::Expr> {
    if !starts_number(p) {
        p.expected_ref::<()>("a number", p.peek_token_ref())?;
    }
    let minus = p.consume_token(&Token::Minus);
    if !minus {
        let _ = p.consume_token(&Token::Plus);
    }
    let n = ast::Expr::Value(p.parse_number_value()?);
    Ok(if minus {
        ast::Expr::UnaryOp {
            op: ast::UnaryOperator::Minus,
            expr: Box::new(n),
        }
    } else {
        n
    })
}

/// The ALTER SEQUENCE that [`parse_alter`] made `s` from, if it did.
pub fn altered(s: &ast::AlterTable) -> Result<Option<Alter>> {
    use ast::AlterColumnOperation as C;
    if s.table_type != Some(ast::AlterTableType::External) {
        return Ok(None);
    }
    let mut a = Alter {
        name: object_name(&s.name)?,
        if_exists: s.if_exists,
        options: Vec::new(),
        owner: None,
        restart: None,
    };
    for o in &s.operations {
        match o {
            ast::AlterTableOperation::AlterColumn { op, .. } => match op {
                C::AddGenerated {
                    sequence_options: Some(o),
                    ..
                } => {
                    a.owner = owner(o)?;
                    a.options.clone_from(o);
                }
                C::SetDefault { value } => a.restart = Some(Some(number(value)?)),
                C::DropDefault => a.restart = Some(None),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }
    }
    Ok(Some(a))
}

/// Runs ALTER SEQUENCE. It is transactional: a changed sequence gets a new
/// file, and those who would take a value wait.
pub fn alter(s: &Session, txn: &mut Transaction, a: &Alter) -> Result<QueryResult> {
    let cat = s.catalog();
    let done = QueryResult::tag("ALTER SEQUENCE");
    let Some(r) = cat.lookup_relation(txn, &a.name)? else {
        if a.if_exists {
            return Ok(done.with_notice(format!(
                "NOTICE: relation \"{}\" does not exist, skipping",
                a.name
            )));
        }
        return Err(SqlError::new(
            code::UNDEFINED_TABLE,
            format!("relation \"{}\" does not exist", a.name),
        ));
    };
    let what = format!("sequence {}", a.name);
    if r.kind == RelKind::Sequence {
        access::Actor::new(cat, txn, s.user())?.require_owner(&r, &what)?;
    }
    let r = Binder::new(cat, txn).open_relation(
        &a.name,
        RelKind::Sequence,
        LockMode::AccessExclusive,
    )?;
    access::Actor::new(cat, txn, s.user())?.require_owner(&r, &what)?;
    let info = cat.sequence(txn, &r)?;
    let mut def = define(&a.options, info.def.ty, Some(&info.def))?;
    let state =
        sequence::read(cat.pool(), info.rel).map_err(|e| failed(e, SeqFunc::Nextval, &a.name))?;
    let state = match a.restart {
        Some(v) => State::at(v.unwrap_or(def.start), false),
        None => State::at(state.last_value, state.is_called),
    };
    within("RESTART", state.last_value, def.steps.min, def.steps.max)?;
    if let Some(o) = &a.owner {
        def.owned_by = owner_column(cat, txn, &info, o)?;
    }
    cat.redefine_sequence(txn, &info, &def)?;
    let only_owner = |o: &ast::SequenceOptions| matches!(o, ast::SequenceOptions::OwnedBy(_));
    if a.restart.is_some() || !a.options.iter().all(only_owner) {
        cat.rewrite_sequence(txn, &info, state)?;
    }
    Ok(done)
}

/// Makes `ty` the type of the sequence `s`, as ALTER SEQUENCE ... AS does.
pub fn change_type(
    cat: &Catalog,
    txn: &mut Transaction,
    s: &SequenceInfo,
    ty: SequenceType,
) -> Result<()> {
    if s.def.ty == ty {
        return Ok(());
    }
    txn.lock_relation(RelFileId(s.oid), LockMode::AccessExclusive)?;
    let def = define(
        &[ast::SequenceOptions::DataType(match ty {
            SequenceType::SmallInt => ast::DataType::SmallInt(None),
            SequenceType::Integer => ast::DataType::Integer(None),
            SequenceType::BigInt => ast::DataType::BigInt(None),
        })],
        s.def.ty,
        Some(&s.def),
    )?;
    let state =
        sequence::read(cat.pool(), s.rel).map_err(|e| failed(e, SeqFunc::Nextval, &s.name))?;
    within("RESTART", state.last_value, def.steps.min, def.steps.max)?;
    cat.redefine_sequence(txn, s, &def)?;
    let state = State::at(state.last_value, state.is_called);
    Ok(cat.rewrite_sequence(txn, s, state)?)
}

/// The column OWNED BY names for the sequence `s` (PostgreSQL's
/// process_owned_by).
fn owner_column(
    cat: &Catalog,
    txn: &mut Transaction,
    s: &SequenceInfo,
    to: &Owner,
) -> Result<Option<(u32, u16)>> {
    if let Some((t, c)) = s.def.owned_by
        && let Some(t) = cat.lookup_oid(txn, t)?
        && let Some(c) = t.columns.get(usize::from(c).wrapping_sub(1))
        && c.identity.is_some()
    {
        return Err(SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            "cannot change ownership of identity sequence",
        ));
    }
    let Owner::Column { table, column } = to else {
        return Ok(None);
    };
    if cat
        .lookup_relation(txn, table)?
        .is_some_and(|t| t.kind != RelKind::Table || t.oid < FIRST_OID)
    {
        return Err(SqlError::new(
            code::WRONG_OBJECT_TYPE,
            format!("sequence cannot be owned by relation \"{table}\""),
        ));
    }
    let t = Binder::new(cat, txn).open_relation(table, RelKind::Table, LockMode::AccessShare)?;
    if t.owner != s.owner {
        return Err(SqlError::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "sequence must have same owner as table it is linked to",
        ));
    }
    let i = t
        .columns
        .iter()
        .position(|c| c.name == *column)
        .ok_or_else(|| {
            SqlError::new(
                code::UNDEFINED_COLUMN,
                format!("column \"{column}\" of relation \"{table}\" does not exist"),
            )
        })?;
    Ok(Some((t.oid, i as u16 + 1)))
}

/// Runs CREATE SEQUENCE.
pub fn create(
    s: &Session,
    txn: &mut Transaction,
    name: &str,
    def: &SequenceDef,
    owned: Option<&Owner>,
    if_not_exists: bool,
) -> Result<QueryResult> {
    let cat = s.catalog();
    let done = QueryResult::tag("CREATE SEQUENCE");
    if if_not_exists && (sysviews::is_view(name) || cat.lookup_relation(txn, name)?.is_some()) {
        return Ok(done.with_notice(format!(
            "NOTICE: relation \"{name}\" already exists, skipping"
        )));
    }
    check_not_view(name)?;
    let owner = access::user_oid(cat, txn, s.user())?;
    let made = cat.create_sequence(txn, name, def, owner)?;
    if let Some(o) = owned
        && let Some((table, column)) = owner_column(cat, txn, &made, o)?
    {
        cat.own_sequence(txn, &made, table, column)?;
    }
    Ok(done)
}

/// Runs DROP SEQUENCE.
pub fn drop(
    s: &Session,
    txn: &mut Transaction,
    names: &[String],
    if_exists: bool,
) -> Result<QueryResult> {
    let cat = s.catalog();
    let mut done = QueryResult::tag("DROP SEQUENCE");
    for name in names {
        let Some(r) = cat.lookup_relation(txn, name)? else {
            if if_exists {
                done = done.with_notice(format!(
                    "NOTICE: sequence \"{name}\" does not exist, skipping"
                ));
                continue;
            }
            return Err(SqlError::new(
                code::UNDEFINED_TABLE,
                format!("sequence \"{name}\" does not exist"),
            ));
        };
        let what = format!("sequence {name}");
        // Before the lock, which would block its users, and again under it.
        if r.kind == RelKind::Sequence {
            access::Actor::new(cat, txn, s.user())?.require_owner(&r, &what)?;
        }
        let r = Binder::new(cat, txn).open_relation(
            name,
            RelKind::Sequence,
            LockMode::AccessExclusive,
        )?;
        access::Actor::new(cat, txn, s.user())?.require_owner(&r, &what)?;
        let info = cat.sequence(txn, &r)?;
        if let Some((t, c)) = info.def.owned_by
            && let Some(t) = cat.lookup_oid(txn, t)?
            && let Some(c) = t.columns.get(usize::from(c).wrapping_sub(1))
            && c.identity.is_some()
        {
            return Err(SqlError::new(
                code::DEPENDENT_OBJECTS_STILL_EXIST,
                format!(
                    "cannot drop {what} because column {} of table {} requires it",
                    c.name, t.name
                ),
            ));
        }
        if used_by_default(cat, txn, name, &|_, _| false)? {
            return Err(CatalogError::DependentObjects { what }.into());
        }
        super::view::drop_using(cat, txn, r.oid, &what, false, &[])?;
        cat.drop_sequence(txn, &info)?;
    }
    Ok(done)
}

/// Creates the sequence of a SERIAL or IDENTITY column `c` of `table`,
/// named table_column_seq, and makes it the column's default. The caller
/// ties it to the column.
pub fn for_column(
    cat: &Catalog,
    txn: &mut Transaction,
    table: &str,
    c: &mut Column,
    def: &SequenceDef,
    owner: u32,
) -> Result<SequenceInfo> {
    let name = cat.choose_relation_name(txn, &format!("{table}_{}_seq", c.name))?;
    let s = cat.create_sequence(txn, &name, def, owner)?;
    // Quoted if the parser would fold or split it (PostgreSQL's
    // quote_identifier).
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    let ident = if plain {
        name
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    };
    c.default = Some(format!(
        "nextval('{}'::regclass)",
        ident.replace('\'', "''")
    ));
    Ok(s)
}

/// An error if a DEFAULT elsewhere uses a sequence that goes away with
/// `table`, or with only its column `column`.
pub fn require_unused(
    cat: &Catalog,
    txn: &mut Transaction,
    table: &RelationInfo,
    column: Option<usize>,
) -> Result<()> {
    for s in cat.owned_sequences(txn, table.oid)? {
        let goes = |c: usize| column.is_none_or(|g| g == c);
        if !s
            .def
            .owned_by
            .is_some_and(|(_, c)| goes(usize::from(c) - 1))
        {
            continue;
        }
        if used_by_default(cat, txn, &s.name, &|t, c| t == table.oid && goes(c))? {
            let what = match column {
                Some(c) => format!("column {} of table {}", table.columns[c].name, table.name),
                None => format!("table {}", table.name),
            };
            return Err(CatalogError::DependentObjects { what }.into());
        }
    }
    Ok(())
}

/// Whether the DEFAULT of a column names the sequence `name`, other than
/// of those (by table and position) for which `except` holds.
fn used_by_default(
    cat: &Catalog,
    txn: &mut Transaction,
    name: &str,
    except: &dyn Fn(u32, usize) -> bool,
) -> Result<bool> {
    for t in cat.latest_tables(txn)? {
        if t.oid < FIRST_OID {
            continue;
        }
        for (i, c) in t.columns.iter().enumerate() {
            let Some(text) = &c.default else {
                continue;
            };
            if except(t.oid, i) {
                continue;
            }
            if function_names(&parse_expr(text)?).iter().any(|n| n == name) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
