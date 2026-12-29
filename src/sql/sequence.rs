//! Sequences: CREATE and DROP SEQUENCE, and what nextval(), currval(),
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

use super::binder::{Binder, data_type, function_names, parse_expr};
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
/// without AS (PostgreSQL's init_params).
pub fn definition(options: &[ast::SequenceOptions], ty: SequenceType) -> Result<SequenceDef> {
    use ast::SequenceOptions as O;
    let mut ty = ty;
    let (mut increment, mut cache, mut cycle) = (1, 1, false);
    let (mut min, mut max, mut start) = (None, None, None);
    for o in options {
        match o {
            O::DataType(t) => {
                ty = match (t, data_type(t)) {
                    (ast::DataType::SmallInt(None) | ast::DataType::Int2(None), _) => {
                        SequenceType::SmallInt
                    }
                    (_, Ok(DataType::Int4)) => SequenceType::Integer,
                    (_, Ok(DataType::Int8)) => SequenceType::BigInt,
                    _ => {
                        return Err(invalid(
                            "sequence type must be smallint, integer, or bigint".to_owned(),
                        ));
                    }
                }
            }
            O::IncrementBy(e, _) => increment = number(e)?,
            O::MinValue(e) => min = e.as_ref().map(number).transpose()?,
            O::MaxValue(e) => max = e.as_ref().map(number).transpose()?,
            O::StartWith(e, _) => start = Some(number(e)?),
            O::Cache(e) => cache = number(e)?,
            // The parser's flag is for NO CYCLE.
            O::Cycle(no) => cycle = !no,
            O::OwnedBy(None) => {}
            O::OwnedBy(Some(_)) => return Err(SqlError::unsupported("OWNED BY a column")),
        }
    }
    if increment == 0 {
        return Err(invalid("INCREMENT must not be zero".to_owned()));
    }
    let (low, high) = ty.range();
    let up = increment > 0;
    for (v, what) in [(max, "MAXVALUE"), (min, "MINVALUE")] {
        if let Some(v) = v
            && !(low..=high).contains(&v)
        {
            return Err(invalid(format!(
                "{what} ({v}) is out of range for sequence data type {}",
                ty.name()
            )));
        }
    }
    let max = max.unwrap_or(if up { high } else { -1 });
    let min = min.unwrap_or(if up { 1 } else { low });
    if min >= max {
        return Err(invalid(format!(
            "MINVALUE ({min}) must be less than MAXVALUE ({max})"
        )));
    }
    let start = start.unwrap_or(if up { min } else { max });
    if start < min {
        return Err(invalid(format!(
            "START value ({start}) cannot be less than MINVALUE ({min})"
        )));
    }
    if start > max {
        return Err(invalid(format!(
            "START value ({start}) cannot be greater than MAXVALUE ({max})"
        )));
    }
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
        owned_by: None,
    })
}

/// Runs CREATE SEQUENCE.
pub fn create(
    s: &Session,
    txn: &mut Transaction,
    name: &str,
    def: &SequenceDef,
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
    cat.create_sequence(txn, name, def, owner)?;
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
