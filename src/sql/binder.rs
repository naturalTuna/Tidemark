//! Binder: resolves names against the catalog, checks and coerces types
//! with PostgreSQL's rules, and builds a logical [`Plan`] (DESIGN r11).
//!
//! Tables are looked up, locked, and looked up again (a concurrent DDL may
//! have committed while we waited for the lock); under Read Committed the
//! statement snapshot is retaken after each lock.

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::sync::Arc;

use sqlparser::ast;

use super::access::{self, Actor, GrantStmt, RoleRef};
use super::datum::parse_value;
use super::error::{Result, SqlError, code};
use super::expr::{BinOp, CastMode, Expr, Func, Lookup, SubKind, SubPlan, cast};
use super::params::{self, ParamType};
use super::pgcatalog::Objects;
use super::plan::{AggCall, AggFunc, JoinKind, OutCol, Plan, RowWait, SortKey};
use super::regex::Regex;
use super::sequence::SeqFunc;
use super::sysviews;
use crate::access::btree::key::KeyOrder;
use crate::catalog::{
    Catalog, CatalogError, Column, FkAction, Identity, IndexInfo, Privileges, RelKind,
    RelationInfo, RowTest, SequenceDef, SequenceType,
};
use crate::lock::LockMode;
use crate::stats::StatsCollector;
use crate::storage::backend::RelFileId;
use crate::txn::{Isolation, Transaction};
use crate::types::{DataType, Elem, Numeric, Value, zone};
use crate::wal::recovery::FIRST_OID as FIRST_USER_OID;

/// Aggregate references are bound as `Column(AGG_MARK + i)` until the
/// aggregation layout is known (no real row is this wide).
const AGG_MARK: usize = 1 << 40;

mod calls;
mod catalog;
mod json;
mod sequence;
mod sets;
mod window;

use catalog::{
    CastTo, TableCall, array_operator, concat_arrays, empty_array, function_name, in_list,
    plain_ty, relation_name, selects_no_rows,
};
pub use sequence::function_names;
use window::WIN_MARK;

/// RETURNING: expressions over the row written (for DELETE, removed).
#[derive(Debug, Clone)]
pub struct Returning {
    pub exprs: Vec<Expr>,
    pub columns: Vec<OutCol>,
}

/// ON CONFLICT: what to do with a row whose key exists.
#[derive(Debug, Clone)]
pub struct OnConflict {
    /// Unique indexes in which a duplicate counts, oid and name (all of
    /// them if the statement names none).
    pub arbiters: Vec<(u32, String)>,
    /// `None`: DO NOTHING.
    pub update: Option<DoUpdate>,
}

/// DO UPDATE: expressions over the existing row followed by the row
/// proposed for insertion (EXCLUDED).
#[derive(Debug, Clone)]
pub struct DoUpdate {
    pub assignments: Vec<(usize, Expr)>,
    pub filter: Option<Expr>,
}

impl Bound {
    /// The result columns (`None`: the statement returns no rows).
    pub fn columns(&self) -> Option<&[OutCol]> {
        match self {
            Bound::Query { columns, .. } | Bound::Explain { columns, .. } => Some(columns),
            Bound::Insert { returning, .. }
            | Bound::Update { returning, .. }
            | Bound::Delete { returning, .. } => returning.as_ref().map(|r| r.columns.as_slice()),
        }
    }

    /// The statement's expressions outside its plan (as
    /// [`Bound::parts_mut`]).
    pub fn own_exprs(&self) -> Vec<&Expr> {
        let mut exprs = Vec::new();
        let returning = match self {
            Bound::Query { .. } | Bound::Explain { .. } => None,
            Bound::Insert {
                conflict,
                returning,
                ..
            } => {
                if let Some(u) = conflict.as_ref().and_then(|c| c.update.as_ref()) {
                    exprs.extend(u.assignments.iter().map(|(_, e)| e));
                    exprs.extend(&u.filter);
                }
                returning.as_ref()
            }
            Bound::Update {
                assignments,
                returning,
                ..
            } => {
                exprs.extend(assignments.iter().map(|(_, e)| e));
                returning.as_ref()
            }
            Bound::Delete { returning, .. } => returning.as_ref(),
        };
        exprs.extend(returning.into_iter().flat_map(|r| &r.exprs));
        exprs
    }

    /// The statement's plan and its expressions outside the plan (SET,
    /// RETURNING). `None` for EXPLAIN, whose statement is inside.
    pub fn parts_mut(&mut self) -> Option<(&mut Plan, Vec<&mut Expr>)> {
        let mut exprs = Vec::new();
        let (plan, returning) = match self {
            Bound::Query { plan, .. } => (plan, None),
            Bound::Insert {
                source,
                conflict,
                returning,
                ..
            } => {
                if let Some(u) = conflict.as_mut().and_then(|c| c.update.as_mut()) {
                    exprs.extend(u.assignments.iter_mut().map(|(_, e)| e));
                    exprs.extend(&mut u.filter);
                }
                (source, returning.as_mut())
            }
            Bound::Update {
                scan,
                assignments,
                returning,
                ..
            } => {
                exprs.extend(assignments.iter_mut().map(|(_, e)| e));
                (scan, returning.as_mut())
            }
            Bound::Delete {
                scan, returning, ..
            } => (scan, returning.as_mut()),
            Bound::Explain { .. } => return None,
        };
        exprs.extend(returning.into_iter().flat_map(|r| r.exprs.iter_mut()));
        Some((plan, exprs))
    }
}

/// A bound statement.
#[derive(Debug, Clone)]
pub enum Bound {
    Query {
        plan: Plan,
        columns: Vec<OutCol>,
        signals: Vec<Signal>,
    },
    /// `source` yields complete rows of `table` (already coerced).
    Insert {
        table: Arc<RelationInfo>,
        source: Plan,
        rules: Rules,
        conflict: Option<OnConflict>,
        returning: Option<Returning>,
    },
    /// `scan` is a scan of `table` with the WHERE clause as its filter;
    /// assignments are (column index, expression over the old row).
    Update {
        table: Arc<RelationInfo>,
        scan: Plan,
        assignments: Vec<(usize, Expr)>,
        rules: Rules,
        returning: Option<Returning>,
    },
    Delete {
        table: Arc<RelationInfo>,
        scan: Plan,
        rules: Rules,
        returning: Option<Returning>,
    },
    /// EXPLAIN of the bound statement `inner` (with `analyze`, run and
    /// measured); `columns` is the single `QUERY PLAN` text column.
    Explain {
        inner: Box<Bound>,
        analyze: bool,
        columns: Vec<OutCol>,
    },
}

/// A `pg_cancel_backend(pid)` or `pg_terminate_backend(pid)` item of a
/// statement's select list: the plan computes the pid in output column
/// `column`, and once all rows are there the session signals each one and
/// puts the answer in its place. So ORDER BY and LIMIT decide who is
/// signalled, and a query that fails signals nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    pub column: usize,
    pub terminate: bool,
}

/// The transaction modes BEGIN and SET TRANSACTION name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modes {
    pub isolation: Option<Isolation>,
    pub read_only: Option<bool>,
}

/// What DISCARD lets go of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discard {
    All,
    Sequences,
    /// Plans and temporary tables: nothing a session has to let go of.
    Nothing(&'static str),
}

/// Statements that need no binding against the catalog.
#[derive(Debug, Clone, PartialEq)]
pub enum Utility {
    Begin(Modes),
    Commit,
    Rollback,
    /// SAVEPOINT, RELEASE [SAVEPOINT], ROLLBACK TO [SAVEPOINT] (DESIGN
    /// r37), with the folded savepoint name.
    Savepoint(String),
    Release(String),
    RollbackTo(String),
    SetTransaction(Modes),
    /// SET SESSION CHARACTERISTICS AS TRANSACTION: the defaults of the
    /// transactions to come.
    SetCharacteristics(Modes),
    /// DECLARE CURSOR; `statement` is its text.
    Declare {
        name: String,
        statement: String,
        query: Box<ast::Query>,
        scroll: bool,
        hold: bool,
    },
    /// FETCH, or MOVE if not `keep`.
    Fetch {
        name: String,
        to: super::cursor::Direction,
        keep: bool,
    },
    /// CLOSE of one cursor, or of all.
    CloseCursor(Option<String>),
    /// DEALLOCATE of one prepared statement, or of all.
    Deallocate(Option<String>),
    Discard(Discard),
    /// Columns carry NOT NULL and DEFAULT (as SQL text); constraint names
    /// are chosen and CHECK/DEFAULT expressions validated when executed.
    CreateTable {
        name: String,
        columns: Vec<Column>,
        /// Of the SERIAL and IDENTITY columns, by position.
        sequences: Vec<(usize, SequenceDef)>,
        constraints: Vec<ConstraintDef>,
        if_not_exists: bool,
    },
    DropTable {
        names: Vec<String>,
        if_exists: bool,
        /// Also the views and foreign keys on them.
        cascade: bool,
    },
    CreateView(Box<super::view::CreateView>),
    DropView {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
    AlterSequence(Box<super::sequence::Alter>),
    CreateSequence {
        name: String,
        def: SequenceDef,
        owned: Option<super::sequence::Owner>,
        if_not_exists: bool,
    },
    DropSequence {
        names: Vec<String>,
        if_exists: bool,
    },
    Truncate {
        names: Vec<String>,
        /// Also every table that refers to them.
        cascade: bool,
        /// RESTART IDENTITY.
        restart: bool,
    },
    CreateIndex {
        name: Option<String>,
        table: String,
        columns: Vec<(String, KeyOrder)>,
        /// For an inverted index: the name of its operator class, if given.
        gin: Option<Option<String>>,
        predicate: Option<Box<ast::Expr>>,
        unique: bool,
        if_not_exists: bool,
    },
    DropIndex {
        names: Vec<String>,
        if_exists: bool,
    },
    /// VACUUM of one table, or of every table (`None`).
    Vacuum {
        table: Option<String>,
    },
    /// SET [LOCAL] name = value (`None`: DEFAULT).
    Set {
        local: bool,
        name: String,
        value: Option<String>,
    },
    Show(String),
    ShowAll,
    /// RESET name, or RESET ALL (`None`).
    Reset(Option<String>),
    /// `SELECT pg_switch_wal()` or `SELECT ... FROM pg_switch_wal()`;
    /// `columns` are the result columns' names (each has the LSN).
    SwitchWal {
        columns: Vec<String>,
    },
    /// `SELECT pg_sleep(seconds)`: waits unless the statement is
    /// canceled or times out first. `column` names the result column.
    Sleep {
        seconds: f64,
        column: String,
    },
    /// `SELECT pg_cancel_backend(pid)`, or with `terminate`
    /// `SELECT pg_terminate_backend(pid)`, with an integer literal.
    SignalBackend {
        pid: i64,
        terminate: bool,
        column: String,
    },
    /// `SELECT pg_reload_conf()`.
    ReloadConf {
        column: String,
    },
    /// `SELECT tidemark_base_backup('label')` or `SELECT ... FROM
    /// tidemark_base_backup('label')` (DESIGN r16). `columns`: (index in
    /// [`BACKUP_COLUMNS`], output name).
    BaseBackup {
        label: String,
        columns: Vec<(usize, String)>,
    },
    /// CREATE ROLE / CREATE USER (USER implies LOGIN). `password` is the
    /// text given (a password, or a SCRAM verifier stored as is).
    CreateRole {
        name: String,
        superuser: bool,
        login: bool,
        password: Option<String>,
        connection_limit: Option<u32>,
        valid_until: Option<i64>,
    },
    /// ALTER ROLE / ALTER USER; `None` keeps the current value, and
    /// `Some(None)` (PASSWORD NULL) removes the password.
    AlterRole {
        name: String,
        superuser: Option<bool>,
        login: Option<bool>,
        password: Option<Option<String>>,
        connection_limit: Option<Option<u32>>,
        valid_until: Option<Option<i64>>,
    },
    DropRole {
        names: Vec<String>,
        if_exists: bool,
    },
    /// GRANT or REVOKE of table privileges.
    Grant(GrantStmt),
    /// ALTER TABLE, except OWNER TO.
    AlterTable {
        table: String,
        ops: Vec<super::alter::AlterOp>,
        if_exists: bool,
    },
    /// ALTER TABLE ... OWNER TO.
    AlterOwner {
        table: String,
        owner: RoleRef,
        if_exists: bool,
    },
}

/// A table constraint as written in CREATE TABLE.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstraintDef {
    PrimaryKey {
        name: Option<String>,
        columns: Vec<String>,
    },
    Unique {
        name: Option<String>,
        columns: Vec<String>,
    },
    Check {
        name: Option<String>,
        expr: Box<ast::Expr>,
    },
    ForeignKey {
        name: Option<String>,
        columns: Vec<String>,
        parent: String,
        parent_columns: Option<Vec<String>>,
        on_delete: FkAction,
        on_update: FkAction,
    },
}

/// Row rules checked before a row is stored (PostgreSQL's
/// ExecConstraints): NOT NULL columns, then CHECK constraints by name.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub not_null: Vec<usize>,
    pub checks: Vec<(String, Expr)>,
    /// Foreign keys of this table.
    pub fk_out: Vec<super::ri::FkOut>,
    /// Foreign keys referencing this table.
    pub fk_in: Vec<super::ri::FkIn>,
}

/// Classified statement.
#[derive(Debug)]
pub enum Kind<'a> {
    Utility(Utility),
    /// Needs binding (query or DML).
    Plannable(&'a ast::Statement),
    /// COPY, with the client's data for COPY FROM STDIN when the
    /// connection can send it.
    Copy(&'a ast::Statement, Option<&'a dyn CopySource>),
}

impl Kind<'_> {
    /// Whether this is COPY ... FROM (which writes).
    pub fn is_copy_from(&self) -> bool {
        matches!(self, Kind::Copy(ast::Statement::Copy { to: false, .. }, _))
    }
}

/// The client side of COPY FROM STDIN (the connection; `&self` so that a
/// statement can carry it in its [`Kind`]).
pub trait CopySource: std::fmt::Debug {
    /// The statement is checked: the client may send its data
    /// (CopyInResponse for `columns` columns).
    fn start(&self, columns: usize) -> Result<()>;
    /// The next piece of data; `None` once the client is done
    /// (CopyDone). The client giving up (CopyFail) is an error.
    fn read(&self) -> Result<Option<bytes::Bytes>>;
}

/// What COPY FROM fills: see [`Binder::copy_target`].
#[derive(Debug)]
pub struct CopyTarget {
    pub table: Arc<RelationInfo>,
    /// The input's columns, as indexes into the table's columns.
    pub targets: Vec<usize>,
    /// The DEFAULT of each table column (NULL if none).
    pub defaults: Vec<Expr>,
    pub rules: Rules,
}

/// What SELECT ... FOR UPDATE locks.
struct LockTarget {
    table: Arc<RelationInfo>,
    indexes: Vec<IndexInfo>,
    filter: Option<Expr>,
    wait: RowWait,
}

/// An aggregate call as written.
struct AggArgs<'a> {
    star: bool,
    distinct: bool,
    args: &'a [&'a ast::Expr],
    order: &'a [ast::OrderByExpr],
    filter: Option<&'a ast::Expr>,
}

/// The type of a bound expression before coercion.
#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Known(DataType),
    /// A string literal or NULL, typed by context (PostgreSQL's unknown).
    Unknown,
    /// An oid (int8) that is shown as a name.
    Reg(Arc<Lookup>),
}

impl Ty {
    fn name(&self) -> String {
        match self {
            Ty::Known(t) => t.to_string(),
            Ty::Unknown => "unknown".to_owned(),
            Ty::Reg(names) => names.name.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
struct BExpr {
    expr: Expr,
    ty: Ty,
}

impl BExpr {
    fn known(expr: Expr, ty: DataType) -> Self {
        Self {
            expr,
            ty: Ty::Known(ty),
        }
    }
}

#[derive(Debug, Clone)]
struct ScopeCol {
    /// The FROM item's label; empty for a column merged by USING.
    table: String,
    name: String,
    ty: DataType,
    /// Its value over the row FROM produces.
    expr: Expr,
    /// Replaced by a column merged by USING: found only by its qualified
    /// name, and left out of `*`.
    merged: bool,
    /// The only column of a function in FROM, for which the item's label
    /// stands too.
    scalar: bool,
    /// See [`OutCol::one_char`].
    one_char: bool,
}

/// The columns `(name, type)` of a FROM item labeled `label`, in row order.
fn scope_of(label: &str, cols: impl Iterator<Item = (String, DataType)>) -> Scope {
    Scope {
        cols: cols
            .enumerate()
            .map(|(i, (name, ty))| ScopeCol {
                table: label.to_owned(),
                name,
                ty,
                expr: Expr::Column(i),
                merged: false,
                scalar: false,
                one_char: false,
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Default)]
struct Scope {
    cols: Vec<ScopeCol>,
}

fn err(code: &'static str, msg: impl Into<String>) -> SqlError {
    SqlError::new(code, msg)
}

/// NUMERIC without its type modifier: the type of computed values.
const NUMERIC: DataType = DataType::Numeric(None);

/// Drops a NUMERIC or CHAR type modifier (results of operators and
/// functions carry none, as in PostgreSQL).
fn plain(t: DataType) -> DataType {
    match t {
        DataType::Char(_) => DataType::Char(None),
        DataType::Numeric(_) => NUMERIC,
        DataType::Array(e) => DataType::Array(e.without_typmod()),
        t => t,
    }
}

fn numeric_typmod(info: &ast::ExactNumberInfo) -> Result<Option<(i32, i32)>> {
    use crate::types::numeric::{MAX_PRECISION, MAX_SCALE, MIN_SCALE};
    let (p, s) = match *info {
        ast::ExactNumberInfo::None => return Ok(None),
        ast::ExactNumberInfo::Precision(p) => (p, 0),
        ast::ExactNumberInfo::PrecisionAndScale(p, s) => (p, s),
    };
    let p = i32::try_from(p).unwrap_or(i32::MAX);
    if !(1..=MAX_PRECISION).contains(&p) {
        return Err(err(
            code::INVALID_PARAMETER_VALUE,
            format!("NUMERIC precision {p} must be between 1 and {MAX_PRECISION}"),
        ));
    }
    let s = i32::try_from(s).unwrap_or(i32::MAX);
    if !(MIN_SCALE..=MAX_SCALE).contains(&s) {
        return Err(err(
            code::INVALID_PARAMETER_VALUE,
            format!("NUMERIC scale {s} must be between {MIN_SCALE} and {MAX_SCALE}"),
        ));
    }
    Ok(Some((p, s)))
}

/// An identifier as PostgreSQL folds it: unquoted names are lowercased.
pub fn ident(i: &ast::Ident) -> String {
    if i.quote_style.is_some() {
        i.value.clone()
    } else {
        i.value.to_ascii_lowercase()
    }
}

pub(super) fn object_name(n: &ast::ObjectName) -> Result<String> {
    let parts: Vec<&ast::Ident> = n.0.iter().filter_map(|p| p.as_ident()).collect();
    match parts.as_slice() {
        [i] => Ok(ident(i)),
        [schema, i] if ident(schema) == "public" => Ok(ident(i)),
        _ => Err(SqlError::unsupported(format!("qualified name {n}"))),
    }
}

/// The columns of `table` that `names` name, in that order (all columns
/// for no names), as INSERT and COPY take a column list.
fn target_columns(table: &RelationInfo, names: &[String]) -> Result<Vec<usize>> {
    if names.is_empty() {
        return Ok((0..table.columns.len()).collect());
    }
    let mut t = Vec::new();
    for n in names {
        let idx = table
            .columns
            .iter()
            .position(|col| &col.name == n)
            .ok_or_else(|| {
                err(
                    code::UNDEFINED_COLUMN,
                    format!(
                        "column \"{n}\" of relation \"{}\" does not exist",
                        table.name
                    ),
                )
            })?;
        if t.contains(&idx) {
            return Err(err(
                code::DUPLICATE_COLUMN,
                format!("column \"{n}\" specified more than once"),
            ));
        }
        t.push(idx);
    }
    Ok(t)
}

/// The length in `char(n)` or `varchar(n)`.
fn char_length(len: &ast::CharacterLength, name: &str) -> Result<u32> {
    let ast::CharacterLength::IntegerLength { length, .. } = len else {
        return Err(SqlError::unsupported(format!("{name}(max)")));
    };
    let problem = match *length {
        0 => "must be at least 1",
        1..=10_485_760 => return Ok(*length as u32),
        _ => "cannot exceed 10485760",
    };
    Err(err(
        code::INVALID_PARAMETER_VALUE,
        format!("length for type {name} {problem}"),
    ))
}

/// Maps a SQL type name to a column type.
pub fn data_type(t: &ast::DataType) -> Result<DataType> {
    use ast::DataType as T;
    Ok(match t {
        T::SmallInt(None) | T::Int2(None) => DataType::Int2,
        T::Int(None) | T::Integer(None) | T::Int4(None) => DataType::Int4,
        T::BigInt(None) | T::Int8(None) => DataType::Int8,
        T::Bool | T::Boolean => DataType::Bool,
        T::Text => DataType::Text,
        T::Varchar(len) | T::CharacterVarying(len) | T::CharVarying(len) => {
            DataType::Varchar(match len {
                None => None,
                Some(n) => Some(char_length(n, "varchar")?),
            })
        }
        T::Char(None) | T::Character(None) => DataType::Char(Some(1)),
        T::Char(Some(n)) | T::Character(Some(n)) => DataType::Char(Some(char_length(n, "char")?)),
        T::Custom(name, mods)
            if mods.is_empty() && object_name(name).is_ok_and(|n| n == "bpchar") =>
        {
            DataType::Char(None)
        }
        T::DoublePrecision | T::Float8 | T::Double(ast::ExactNumberInfo::None) => DataType::Float8,
        T::Float(ast::ExactNumberInfo::None) => DataType::Float8,
        T::Float(ast::ExactNumberInfo::Precision(p)) if (25..=53).contains(p) => DataType::Float8,
        T::Uuid => DataType::Uuid,
        T::Bytea => DataType::Bytea,
        T::JSON => DataType::Json,
        T::JSONB => DataType::Jsonb,
        T::Date => DataType::Date,
        T::Timestamp(None, ast::TimezoneInfo::WithTimeZone | ast::TimezoneInfo::Tz) => {
            DataType::TimestampTz
        }
        T::Timestamp(None, ast::TimezoneInfo::None | ast::TimezoneInfo::WithoutTimeZone) => {
            DataType::Timestamp
        }
        T::Numeric(info) | T::Decimal(info) | T::Dec(info) => {
            DataType::Numeric(numeric_typmod(info)?)
        }
        // The number of dimensions, or a size, says nothing.
        T::Array(
            ast::ArrayElemTypeDef::SquareBracket(of, _) | ast::ArrayElemTypeDef::Qualified(of, _),
        ) => array_of(data_type(of)?),
        other => {
            return Err(err(
                code::FEATURE_NOT_SUPPORTED,
                format!("type \"{other}\" is not supported"),
            ));
        }
    })
}

/// The type of arrays of `ty`, or `ty` if it is one.
fn array_of(ty: DataType) -> DataType {
    Elem::new(ty).map_or(ty, DataType::Array)
}

fn isolation(level: &ast::TransactionIsolationLevel) -> Result<Isolation> {
    use ast::TransactionIsolationLevel as L;
    match level {
        L::ReadUncommitted | L::ReadCommitted => Ok(Isolation::ReadCommitted),
        L::RepeatableRead | L::Snapshot => Ok(Isolation::SnapshotIsolation),
        L::Serializable => Err(SqlError::unsupported(
            "SERIALIZABLE isolation (use REPEATABLE READ)",
        )),
    }
}

fn transaction_modes(modes: &[ast::TransactionMode]) -> Result<Modes> {
    use ast::TransactionAccessMode as A;
    let mut out = Modes::default();
    for m in modes {
        match m {
            ast::TransactionMode::IsolationLevel(l) => out.isolation = Some(isolation(l)?),
            ast::TransactionMode::AccessMode(A::ReadWrite) => out.read_only = Some(false),
            ast::TransactionMode::AccessMode(A::ReadOnly) => out.read_only = Some(true),
        }
    }
    Ok(out)
}

fn key_columns(cols: &[ast::IndexColumn]) -> Result<Vec<String>> {
    cols.iter()
        .map(
            |c| match (&c.column.expr, &c.column.options.sort, &c.operator_class) {
                (ast::Expr::Identifier(i), None, None) => Ok(ident(i)),
                _ => Err(SqlError::unsupported(format!("key column {}", c.column))),
            },
        )
        .collect()
}

fn plain_key(
    index_name: &Option<ast::Ident>,
    index_type: &Option<ast::IndexType>,
    include: &[ast::Ident],
    options: &[ast::IndexOption],
    characteristics: &Option<ast::ConstraintCharacteristics>,
) -> Result<()> {
    if index_name.is_some()
        || index_type.is_some()
        || !include.is_empty()
        || !options.is_empty()
        || characteristics.is_some()
    {
        return Err(SqlError::unsupported("key constraint options"));
    }
    Ok(())
}

fn unique_def(
    u: &ast::UniqueConstraint,
    name: Option<String>,
    columns: Vec<String>,
) -> Result<ConstraintDef> {
    plain_key(
        &u.index_name,
        &u.index_type,
        &u.include,
        &u.index_options,
        &u.characteristics,
    )?;
    if matches!(u.nulls_distinct, ast::NullsDistinctOption::NotDistinct) {
        return Err(SqlError::unsupported("NULLS NOT DISTINCT"));
    }
    Ok(ConstraintDef::Unique {
        name: name.or_else(|| u.name.as_ref().map(ident)),
        columns,
    })
}

fn pk_def(
    p: &ast::PrimaryKeyConstraint,
    name: Option<String>,
    columns: Vec<String>,
) -> Result<ConstraintDef> {
    plain_key(
        &p.index_name,
        &p.index_type,
        &p.include,
        &p.index_options,
        &p.characteristics,
    )?;
    Ok(ConstraintDef::PrimaryKey {
        name: name.or_else(|| p.name.as_ref().map(ident)),
        columns,
    })
}

fn fk_action(a: Option<ast::ReferentialAction>) -> FkAction {
    match a {
        None | Some(ast::ReferentialAction::NoAction) => FkAction::NoAction,
        Some(ast::ReferentialAction::Restrict) => FkAction::Restrict,
        Some(ast::ReferentialAction::Cascade) => FkAction::Cascade,
        Some(ast::ReferentialAction::SetNull) => FkAction::SetNull,
        Some(ast::ReferentialAction::SetDefault) => FkAction::SetDefault,
    }
}

/// A FOREIGN KEY or REFERENCES clause; `column` is set for the column
/// form (its own column).
fn fk_def(
    f: &ast::ForeignKeyConstraint,
    name: Option<String>,
    column: Option<String>,
) -> Result<ConstraintDef> {
    if f.index_name.is_some()
        || f.characteristics.is_some()
        || !matches!(
            f.match_kind,
            None | Some(ast::ConstraintReferenceMatchKind::Simple)
        )
    {
        return Err(SqlError::unsupported(format!("{f}")));
    }
    let columns = match column {
        Some(c) => vec![c],
        None => f.columns.iter().map(ident).collect(),
    };
    Ok(ConstraintDef::ForeignKey {
        name: name.or_else(|| f.name.as_ref().map(ident)),
        columns,
        parent: object_name(&f.foreign_table)?,
        parent_columns: (!f.referred_columns.is_empty())
            .then(|| f.referred_columns.iter().map(ident).collect()),
        on_delete: fk_action(f.on_delete),
        on_update: fk_action(f.on_update),
    })
}

fn check_def(c: &ast::CheckConstraint, name: Option<String>) -> Result<ConstraintDef> {
    if c.no_inherit || c.enforced == Some(false) {
        return Err(SqlError::unsupported(format!("{c}")));
    }
    Ok(ConstraintDef::Check {
        name: name.or_else(|| c.name.as_ref().map(ident)),
        expr: c.expr.clone(),
    })
}

/// A constraint written as an element of its own.
pub(super) fn table_constraint(c: &ast::TableConstraint) -> Result<ConstraintDef> {
    Ok(match c {
        ast::TableConstraint::PrimaryKey(p) => pk_def(p, None, key_columns(&p.columns)?)?,
        ast::TableConstraint::Unique(u) => unique_def(u, None, key_columns(&u.columns)?)?,
        ast::TableConstraint::Check(c) => check_def(c, None)?,
        ast::TableConstraint::ForeignKey(f) => fk_def(f, None, None)?,
        other => return Err(SqlError::unsupported(format!("constraint {other}"))),
    })
}

/// A column definition and the constraints written on it.
pub(super) fn column_def(
    c: &ast::ColumnDef,
    table: &str,
    out: &mut Vec<ConstraintDef>,
) -> Result<(Column, Option<SequenceDef>)> {
    let name = ident(&c.name);
    let serial = serial_type(&c.data_type);
    let mut col = match serial {
        Some(ty) => Column::new(&name, ty),
        None => Column::new(&name, data_type(&c.data_type)?),
    };
    let mut sequence = match serial {
        Some(ty) => Some(super::sequence::definition(&[], sequence_type(ty)?)?),
        None => None,
    };
    let (mut saw_null, mut saw_not_null) = (false, serial.is_some());
    let syntax = |what: &str| {
        err(
            code::SYNTAX_ERROR,
            format!("{what} for column \"{name}\" of table \"{table}\""),
        )
    };
    for o in &c.options {
        let cname = o.name.as_ref().map(ident);
        match &o.option {
            ast::ColumnOption::Null => saw_null = true,
            ast::ColumnOption::NotNull => saw_not_null = true,
            ast::ColumnOption::Default(e) => {
                if col.identity.is_some() {
                    return Err(syntax("both default and identity specified"));
                }
                if col.default.is_some() || serial.is_some() {
                    return Err(syntax("multiple default values specified"));
                }
                col.default = Some(e.to_string());
            }
            ast::ColumnOption::Generated {
                generated_as: generated @ (ast::GeneratedAs::Always | ast::GeneratedAs::ByDefault),
                sequence_options: Some(options),
                generation_expr: None,
                ..
            } => {
                if col.identity.is_some() {
                    return Err(syntax("multiple identity specifications"));
                }
                if col.default.is_some() || serial.is_some() {
                    return Err(syntax("both default and identity specified"));
                }
                sequence = Some(super::sequence::definition(
                    options,
                    sequence_type(col.ty)?,
                )?);
                col.identity = Some(match generated {
                    ast::GeneratedAs::Always => Identity::Always,
                    _ => Identity::ByDefault,
                });
                saw_not_null = true;
            }
            ast::ColumnOption::PrimaryKey(p) => out.push(pk_def(p, cname, vec![name.clone()])?),
            ast::ColumnOption::Unique(u) => out.push(unique_def(u, cname, vec![name.clone()])?),
            ast::ColumnOption::Check(ch) => out.push(check_def(ch, cname)?),
            ast::ColumnOption::ForeignKey(f) => out.push(fk_def(f, cname, Some(name.clone()))?),
            other => {
                return Err(SqlError::unsupported(format!("column option {other}")));
            }
        }
    }
    if saw_null && saw_not_null {
        return Err(err(
            code::SYNTAX_ERROR,
            format!(
                "conflicting NULL/NOT NULL declarations for column \"{name}\" of table \"{table}\""
            ),
        ));
    }
    col.not_null = saw_not_null;
    Ok((col, sequence))
}

/// The column type SERIAL, SMALLSERIAL and BIGSERIAL stand for.
fn serial_type(t: &ast::DataType) -> Option<DataType> {
    let ast::DataType::Custom(name, args) = t else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    match object_name(name).ok()?.as_str() {
        "smallserial" | "serial2" => Some(DataType::Int2),
        "serial" | "serial4" => Some(DataType::Int4),
        "bigserial" | "serial8" => Some(DataType::Int8),
        _ => None,
    }
}

/// The type of the sequence of an identity column of type `t`.
pub(super) fn sequence_type(t: DataType) -> Result<SequenceType> {
    match t {
        DataType::Int2 => Ok(SequenceType::SmallInt),
        DataType::Int4 => Ok(SequenceType::Integer),
        DataType::Int8 => Ok(SequenceType::BigInt),
        _ => Err(err(
            code::INVALID_PARAMETER_VALUE,
            "identity column type must be smallint, integer, or bigint",
        )),
    }
}

/// Binds an expression that is to be stored as text (`bind`). Refused if it
/// has a time without a zone and the session's is not UTC, which is how the
/// text will be read.
pub(super) fn new_stored<T>(bind: impl FnOnce() -> Result<T>) -> Result<T> {
    let (r, ambiguous) = zone::ambiguous(bind);
    if r.is_ok() && ambiguous {
        return Err(SqlError::unsupported(
            "a timestamptz constant without a time zone in a stored expression \
             (write its zone, as in '2026-01-01 00:00+09')",
        ));
    }
    r
}

/// Binds the text of a partial index's condition, for the catalog
/// ([`Catalog::set_predicate_binder`]).
pub fn index_predicate(
    cat: &Catalog,
    txn: &mut Transaction,
    table: &RelationInfo,
    text: &str,
) -> std::result::Result<Arc<dyn RowTest>, CatalogError> {
    // Sessions share it.
    let _zone = zone::enter(zone::utc());
    let bound =
        parse_expr(text).and_then(|e| Binder::new(cat, txn).bind_index_predicate(table, &e));
    match bound {
        Ok(e) => Ok(Arc::new(super::planner::Predicate::new(e))),
        Err(e) => Err(CatalogError::Predicate(Box::new(e))),
    }
}

/// Parses a query stored as SQL text in the catalog.
pub(super) fn parse_query(text: &str) -> Result<ast::Query> {
    Ok(
        *sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
            .try_with_sql(text)?
            .parse_query()?,
    )
}

/// Parses an expression stored as SQL text in the catalog.
pub fn parse_expr(text: &str) -> Result<ast::Expr> {
    Ok(
        sqlparser::parser::Parser::new(&sqlparser::dialect::PostgreSqlDialect {})
            .try_with_sql(text)?
            .parse_expr()?,
    )
}

fn is_default_keyword(e: &ast::Expr) -> bool {
    matches!(e, ast::Expr::Identifier(i) if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default"))
}

/// The value of SET as text (`None` for DEFAULT); several values are
/// joined with ", " as PostgreSQL does for list parameters.
fn set_value(values: &[ast::Expr]) -> Result<Option<String>> {
    if let [v] = values
        && is_default_keyword(v)
    {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for v in values {
        parts.push(match v {
            ast::Expr::Value(v) => match &v.value {
                ast::Value::SingleQuotedString(s) => s.clone(),
                ast::Value::Number(n, _) => n.clone(),
                ast::Value::Boolean(b) => b.to_string(),
                other => return Err(SqlError::unsupported(format!("SET value {other}"))),
            },
            ast::Expr::Identifier(i) => ident(i),
            ast::Expr::UnaryOp {
                op: ast::UnaryOperator::Minus,
                expr,
            } => match expr.as_ref() {
                ast::Expr::Value(v) if matches!(v.value, ast::Value::Number(..)) => {
                    format!("-{}", v.value)
                }
                other => return Err(SqlError::unsupported(format!("SET value -{other}"))),
            },
            other => return Err(SqlError::unsupported(format!("SET value {other}"))),
        });
    }
    Ok(Some(parts.join(", ")))
}

/// DECLARE CURSOR.
fn declare(stmt: &ast::Statement, parts: &[ast::Declare]) -> Result<Utility> {
    let [d] = parts else {
        return Err(SqlError::unsupported("DECLARE of several cursors"));
    };
    let ([name], Some(query), Some(ast::DeclareType::Cursor)) =
        (d.names.as_slice(), &d.for_query, &d.declare_type)
    else {
        return Err(SqlError::unsupported("DECLARE of other than a cursor"));
    };
    if d.binary == Some(true) {
        return Err(SqlError::unsupported("DECLARE BINARY CURSOR"));
    }
    let (scroll, hold) = (d.scroll == Some(true), d.hold == Some(true));
    if let (Some(l), true) = (query.locks.first(), scroll || hold) {
        let kind = match hold {
            true => "CURSOR WITH HOLD",
            false => "SCROLL CURSOR",
        };
        return Err(SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("DECLARE {kind} ... FOR {} is not supported", l.lock_type),
        ));
    }
    Ok(Utility::Declare {
        name: ident(name),
        statement: stmt.to_string(),
        query: query.clone(),
        scroll,
        hold,
    })
}

/// Splits off statements that need no catalog binding.
pub fn classify(stmt: &ast::Statement) -> Result<Kind<'_>> {
    use ast::Statement as S;
    Ok(Kind::Utility(match stmt {
        S::Query(q) if let Some(u) = wal_function(q)? => u,
        S::Query(_)
        | S::Insert(_)
        | S::Update(_)
        | S::Delete(_)
        | S::ShowTables { .. }
        | S::ShowColumns { .. }
        | S::ExplainTable { .. }
        | S::Explain { .. } => {
            return Ok(Kind::Plannable(stmt));
        }
        S::Copy { .. } => return Ok(Kind::Copy(stmt, None)),
        S::StartTransaction { modes, .. } => Utility::Begin(transaction_modes(modes)?),
        S::Commit { chain: false, .. } => Utility::Commit,
        S::Rollback {
            chain: false,
            savepoint: None,
        } => Utility::Rollback,
        S::Rollback {
            chain: false,
            savepoint: Some(name),
        } => Utility::RollbackTo(ident(name)),
        S::Savepoint { name } => Utility::Savepoint(ident(name)),
        S::ReleaseSavepoint { name } => Utility::Release(ident(name)),
        S::Set(ast::Set::SetTransaction {
            modes,
            snapshot: None,
            session,
        }) if !modes.is_empty() => {
            let modes = transaction_modes(modes)?;
            if *session {
                Utility::SetCharacteristics(modes)
            } else {
                Utility::SetTransaction(modes)
            }
        }
        S::Deallocate { name, .. } => {
            let all = name.quote_style.is_none() && name.value.eq_ignore_ascii_case("all");
            Utility::Deallocate((!all).then(|| ident(name)))
        }
        S::Declare { stmts, .. } => declare(stmt, stmts)?,
        S::Fetch {
            name,
            direction,
            into,
            ..
        } => Utility::Fetch {
            name: ident(name),
            to: super::cursor::direction(direction)?,
            // See `cursor::parse_fetch`.
            keep: into.is_none(),
        },
        S::Close { cursor } => Utility::CloseCursor(match cursor {
            ast::CloseCursor::All => None,
            ast::CloseCursor::Specific { name } => Some(ident(name)),
        }),
        S::Discard { object_type } => Utility::Discard(match object_type {
            ast::DiscardObject::ALL => Discard::All,
            ast::DiscardObject::SEQUENCES => Discard::Sequences,
            ast::DiscardObject::PLANS => Discard::Nothing("DISCARD PLANS"),
            ast::DiscardObject::TEMP => Discard::Nothing("DISCARD TEMP"),
        }),
        S::CreateTable(ct) => {
            if ct.query.is_some() || ct.temporary {
                return Err(SqlError::unsupported(format!("statement {stmt}")));
            }
            let table = object_name(&ct.name)?;
            let mut constraints = Vec::new();
            let columns = ct
                .columns
                .iter()
                .map(|c| column_def(c, &table, &mut constraints))
                .collect::<Result<Vec<_>>>()?;
            let (columns, defs): (Vec<_>, Vec<_>) = columns.into_iter().unzip();
            let sequences = defs
                .into_iter()
                .enumerate()
                .filter_map(|(i, d)| Some((i, d?)))
                .collect();
            for tc in &ct.constraints {
                constraints.push(table_constraint(tc)?);
            }
            for (i, c) in columns.iter().enumerate() {
                if columns[..i].iter().any(|d| d.name == c.name) {
                    return Err(err(
                        code::DUPLICATE_COLUMN,
                        format!("column \"{}\" specified more than once", c.name),
                    ));
                }
            }
            Utility::CreateTable {
                name: table,
                columns,
                sequences,
                constraints,
                if_not_exists: ct.if_not_exists,
            }
        }
        S::Drop {
            object_type,
            if_exists,
            names,
            cascade,
            ..
        } => {
            let cascade = *cascade;
            let names = names.iter().map(object_name).collect::<Result<Vec<_>>>()?;
            let if_exists = *if_exists;
            match object_type {
                ast::ObjectType::Table => Utility::DropTable {
                    names,
                    if_exists,
                    cascade,
                },
                ast::ObjectType::View => Utility::DropView {
                    names,
                    if_exists,
                    cascade,
                },
                ast::ObjectType::Index => Utility::DropIndex { names, if_exists },
                ast::ObjectType::Sequence => Utility::DropSequence { names, if_exists },
                ast::ObjectType::Role | ast::ObjectType::User => {
                    Utility::DropRole { names, if_exists }
                }
                _ => return Err(SqlError::unsupported(format!("statement {stmt}"))),
            }
        }
        S::CreateView(v) => Utility::CreateView(Box::new(super::view::CreateView::from_ast(v)?)),
        S::CreateSequence {
            temporary: false,
            if_not_exists,
            name,
            sequence_options,
        } => Utility::CreateSequence {
            name: object_name(name)?,
            def: super::sequence::definition(sequence_options, SequenceType::BigInt)?,
            owned: super::sequence::owner(sequence_options)?,
            if_not_exists: *if_not_exists,
        },
        S::Truncate(t) => {
            if t.partitions.is_some() || t.if_exists || t.on_cluster.is_some() {
                return Err(SqlError::unsupported(format!("statement {stmt}")));
            }
            Utility::Truncate {
                names: t
                    .table_names
                    .iter()
                    .map(|n| object_name(&n.name))
                    .collect::<Result<_>>()?,
                cascade: t.cascade == Some(ast::CascadeOption::Cascade),
                restart: t.identity == Some(ast::TruncateIdentityOption::Restart),
            }
        }
        S::CreateIndex(ci) => {
            if ci.concurrently || !ci.include.is_empty() {
                return Err(SqlError::unsupported(format!("statement {stmt}")));
            }
            let gin = match &ci.using {
                None => false,
                Some(u) => match u.to_string().to_ascii_lowercase().as_str() {
                    "btree" => false,
                    "gin" => true,
                    _ => return Err(SqlError::unsupported(format!("index method {u}"))),
                },
            };
            let mut class = None;
            let no = |what: &str| {
                SqlError::unsupported(format!("access method \"gin\" does not support {what}"))
            };
            if gin && ci.unique {
                return Err(no("unique indexes"));
            }
            if gin && ci.columns.len() != 1 {
                return Err(SqlError::unsupported("a gin index on several columns"));
            }
            let mut columns = Vec::new();
            for c in &ci.columns {
                let o = &c.column.options;
                let desc = match o.sort {
                    None | Some(ast::OrderBySort::Asc) => false,
                    Some(ast::OrderBySort::Desc) => true,
                    _ => {
                        return Err(SqlError::unsupported(format!("index column {}", c.column)));
                    }
                };
                let order = KeyOrder {
                    desc,
                    nulls_first: o.nulls_first.unwrap_or(desc),
                };
                if gin && (o.sort.is_some() || o.nulls_first.is_some()) {
                    return Err(no("ASC/DESC or NULLS FIRST/LAST options"));
                }
                match (&c.column.expr, &c.operator_class) {
                    (ast::Expr::Identifier(i), None) => columns.push((ident(i), order)),
                    (ast::Expr::Identifier(i), Some(n)) if gin => {
                        class = Some(object_name(n)?);
                        columns.push((ident(i), order));
                    }
                    _ => return Err(SqlError::unsupported(format!("index column {}", c.column))),
                }
            }
            Utility::CreateIndex {
                name: ci.name.as_ref().map(object_name).transpose()?,
                table: object_name(&ci.table_name)?,
                columns,
                gin: gin.then_some(class),
                predicate: ci.predicate.clone().map(Box::new),
                unique: ci.unique,
                if_not_exists: ci.if_not_exists,
            }
        }
        S::Set(ast::Set::SingleAssignment {
            scope,
            hivevar: false,
            variable,
            values,
        }) => Utility::Set {
            local: matches!(scope, Some(ast::ContextModifier::Local)),
            name: object_name(variable)?,
            value: set_value(values)?,
        },
        S::Set(ast::Set::SetTimeZone { local, value }) => Utility::Set {
            local: *local,
            name: "TimeZone".to_owned(),
            value: match value {
                ast::Expr::Identifier(i) if ident(i) == "local" => None,
                v => set_value(std::slice::from_ref(v))?,
            },
        },
        S::ShowVariable { variable } => {
            let words: Vec<String> = variable
                .iter()
                .map(|i| i.value.to_ascii_lowercase())
                .collect();
            let name = match words.join(" ").as_str() {
                "transaction isolation level" => "transaction_isolation".to_owned(),
                "time zone" => "TimeZone".to_owned(),
                "all" => {
                    return Ok(Kind::Utility(Utility::ShowAll));
                }
                _ if variable.len() == 1 => ident(&variable[0]),
                _ => return Err(SqlError::unsupported(format!("statement {stmt}"))),
            };
            Utility::Show(name)
        }
        S::Reset(r) => match &r.reset {
            ast::Reset::ALL => Utility::Reset(None),
            ast::Reset::ConfigurationParameter(n) => Utility::Reset(Some(object_name(n)?)),
            ast::Reset::SessionAuthorization => {
                return Err(SqlError::unsupported(format!("statement {stmt}")));
            }
        },
        S::Vacuum(v) => {
            if v.full
                || v.sort_only
                || v.delete_only
                || v.reindex
                || v.recluster
                || v.boost
                || v.threshold.is_some()
            {
                return Err(SqlError::unsupported(format!("statement {stmt}")));
            }
            Utility::Vacuum {
                table: v.table_name.as_ref().map(object_name).transpose()?,
            }
        }
        S::CreateRole(r) => create_role(r)?,
        S::Grant(g) => Utility::Grant(GrantStmt::grant(g)?),
        S::Revoke(r) => Utility::Grant(GrantStmt::revoke(r)?),
        S::AlterTable(a) if a.table_type.is_some() => match super::sequence::altered(a)? {
            Some(a) => Utility::AlterSequence(Box::new(a)),
            None => return Err(SqlError::unsupported(format!("statement {stmt}"))),
        },
        S::AlterTable(ast::AlterTable {
            name,
            if_exists,
            only: false,
            operations,
            location: None,
            on_cluster: None,
            table_type: None,
            ..
        }) => {
            if let [ast::AlterTableOperation::OwnerTo { new_owner }] = operations.as_slice() {
                Utility::AlterOwner {
                    table: object_name(name)?,
                    owner: access::new_owner(new_owner),
                    if_exists: *if_exists,
                }
            } else {
                let table = object_name(name)?;
                Utility::AlterTable {
                    ops: super::alter::actions(operations, &table)?,
                    table,
                    if_exists: *if_exists,
                }
            }
        }
        S::AlterRole {
            name,
            operation: ast::AlterRoleOperation::WithOptions { options },
        } => alter_role(ident(name), options)?,
        _ => return Err(SqlError::unsupported(format!("statement {stmt}"))),
    }))
}

/// CREATE ROLE with the options Tidemark has: SUPERUSER, LOGIN, PASSWORD,
/// CONNECTION LIMIT, VALID UNTIL.
/// Options that only restate what every role is (INHERIT, NOCREATEDB,
/// NOCREATEROLE, NOREPLICATION, NOBYPASSRLS, as pg_dumpall writes them)
/// are accepted; the others are refused.
fn create_role(r: &ast::CreateRole) -> Result<Utility> {
    let unsupported = |what: &str| Err(SqlError::unsupported(format!("role option {what}")));
    let [name] = r.names.as_slice() else {
        return Err(SqlError::unsupported("CREATE ROLE with several names"));
    };
    if r.if_not_exists {
        return unsupported("IF NOT EXISTS");
    }
    for (set, what) in [
        (r.create_db, "CREATEDB"),
        (r.create_role, "CREATEROLE"),
        (r.replication, "REPLICATION"),
        (r.bypassrls, "BYPASSRLS"),
    ] {
        if set == Some(true) {
            return unsupported(what);
        }
    }
    if r.inherit == Some(false) {
        return unsupported("NOINHERIT");
    }
    if !(r.in_role.is_empty()
        && r.in_group.is_empty()
        && r.role.is_empty()
        && r.user.is_empty()
        && r.admin.is_empty()
        && r.authorization_owner.is_none())
    {
        return Err(SqlError::unsupported("role membership"));
    }
    let name = object_name(name)?;
    if name == "public" {
        return Err(err(code::RESERVED_NAME, "role name \"public\" is reserved"));
    }
    Ok(Utility::CreateRole {
        name,
        superuser: r.superuser.unwrap_or(false),
        login: r.login.unwrap_or(false),
        password: r
            .password
            .as_ref()
            .map(role_password)
            .transpose()?
            .flatten(),
        connection_limit: r
            .connection_limit
            .as_ref()
            .map(connection_limit)
            .transpose()?
            .flatten(),
        valid_until: r
            .valid_until
            .as_ref()
            .map(valid_until)
            .transpose()?
            .flatten(),
    })
}

/// CONNECTION LIMIT n (`None` for -1, no limit).
fn connection_limit(e: &ast::Expr) -> Result<Option<u32>> {
    match e.to_string().parse::<i32>() {
        Ok(-1) => Ok(None),
        Ok(n) if n >= 0 => Ok(Some(n.unsigned_abs())),
        _ => Err(err(
            code::INVALID_PARAMETER_VALUE,
            format!("invalid connection limit: {e}"),
        )),
    }
}

/// VALID UNTIL 'time' (`None` for 'infinity': the password never expires).
fn valid_until(e: &ast::Expr) -> Result<Option<i64>> {
    let ast::Expr::Value(ast::ValueWithSpan {
        value: ast::Value::SingleQuotedString(s),
        ..
    }) = e
    else {
        return Err(err(
            code::SYNTAX_ERROR,
            format!("syntax error: expected a string as VALID UNTIL, found {e}"),
        ));
    };
    if s.trim().eq_ignore_ascii_case("infinity") {
        return Ok(None);
    }
    match parse_value(DataType::TimestampTz, s)? {
        Value::TimestampTz(t) => Ok(Some(t)),
        _ => Err(SqlError::internal("a timestamptz of another type")),
    }
}

/// ALTER ROLE name [WITH] option...: SUPERUSER, LOGIN, PASSWORD, CONNECTION
/// LIMIT, VALID UNTIL (and the options [`create_role`] accepts as no-ops).
fn alter_role(name: String, options: &[ast::RoleOption]) -> Result<Utility> {
    use ast::RoleOption as O;
    let (mut superuser, mut login, mut password) = (None, None, None);
    let (mut limit, mut until) = (None, None);
    for o in options {
        match o {
            O::SuperUser(b) => superuser = Some(*b),
            O::Login(b) => login = Some(*b),
            O::Password(p) => password = Some(role_password(p)?),
            O::ConnectionLimit(n) => limit = Some(connection_limit(n)?),
            O::ValidUntil(t) => until = Some(valid_until(t)?),
            O::Inherit(true)
            | O::CreateDB(false)
            | O::CreateRole(false)
            | O::Replication(false)
            | O::BypassRLS(false) => {}
            other => return Err(SqlError::unsupported(format!("role option {other}"))),
        }
    }
    Ok(Utility::AlterRole {
        name,
        superuser,
        login,
        password,
        connection_limit: limit,
        valid_until: until,
    })
}

/// PASSWORD 'text' or PASSWORD NULL (`None`).
fn role_password(p: &ast::Password) -> Result<Option<String>> {
    match p {
        ast::Password::NullPassword => Ok(None),
        ast::Password::Password(ast::Expr::Value(v)) => match &v.value {
            ast::Value::SingleQuotedString(s) | ast::Value::EscapedStringLiteral(s) => {
                Ok(Some(s.clone()))
            }
            ast::Value::Null => Ok(None),
            other => Err(err(
                code::SYNTAX_ERROR,
                format!("syntax error: expected a string as the password, found {other}"),
            )),
        },
        ast::Password::Password(e) => Err(err(
            code::SYNTAX_ERROR,
            format!("syntax error: expected a string as the password, found {e}"),
        )),
    }
}

/// Functions with side effects outside the transaction, which run as
/// utility statements when called alone: `SELECT f(args) [AS name]`, or
/// `SELECT * FROM f(args)`.
fn wal_function(q: &ast::Query) -> Result<Option<Utility>> {
    let ast::SetExpr::Select(sel) = q.body.as_ref() else {
        return Ok(None);
    };
    let plain = q.with.is_none()
        && q.order_by.is_none()
        && q.limit_clause.is_none()
        && q.fetch.is_none()
        && q.locks.is_empty()
        && sel.distinct.is_none()
        && sel.selection.is_none()
        && sel.having.is_none()
        && matches!(&sel.group_by, ast::GroupByExpr::Expressions(e, m) if e.is_empty() && m.is_empty())
        && !sel.projection.is_empty();
    if !plain {
        return Ok(None);
    }
    // In the select list the call is the only item; in FROM the select
    // list names the function's result columns.
    let (name, args, select) = match (sel.from.as_slice(), sel.projection.as_slice()) {
        ([], [ast::SelectItem::UnnamedExpr(ast::Expr::Function(f))]) => {
            (&f.name, function_args(&f.args), None)
        }
        (
            [],
            [
                ast::SelectItem::ExprWithAlias {
                    expr: ast::Expr::Function(f),
                    alias,
                },
            ],
        ) => (&f.name, function_args(&f.args), Some(ident(alias))),
        (
            [
                ast::TableWithJoins {
                    relation:
                        ast::TableFactor::Table {
                            name,
                            args: Some(args),
                            alias: None,
                            ..
                        },
                    joins,
                },
            ],
            _,
        ) if joins.is_empty() => (name, Some(args.args.as_slice()), None),
        _ => return Ok(None),
    };
    let Ok(name) = object_name(name) else {
        return Ok(None);
    };
    let in_from = !sel.from.is_empty();
    let no_func = |n: &str| {
        err(
            code::UNDEFINED_FUNCTION,
            format!("function {n} with these arguments does not exist"),
        )
    };
    match name.as_str() {
        "pg_switch_wal" => match args {
            Some([]) => {
                let columns = if in_from {
                    from_columns(&sel.projection, &["pg_switch_wal"])?
                        .into_iter()
                        .map(|(_, n)| n)
                        .collect()
                } else {
                    vec![select.unwrap_or(name)]
                };
                Ok(Some(Utility::SwitchWal { columns }))
            }
            _ => Err(no_func("pg_switch_wal")),
        },
        "pg_reload_conf" => match args {
            Some([]) if !in_from => Ok(Some(Utility::ReloadConf {
                column: select.unwrap_or(name),
            })),
            Some([]) => Err(SqlError::unsupported("pg_reload_conf() in FROM")),
            _ => Err(no_func("pg_reload_conf")),
        },
        "pg_sleep" => match args {
            Some([arg]) if !in_from => match number_arg(arg) {
                Some(seconds) => Ok(Some(Utility::Sleep {
                    seconds,
                    column: select.unwrap_or(name),
                })),
                None => Err(SqlError::unsupported(
                    "pg_sleep() with an argument other than a numeric literal",
                )),
            },
            Some([_]) => Err(SqlError::unsupported("pg_sleep() in FROM")),
            _ => Err(no_func("pg_sleep")),
        },
        "pg_cancel_backend" | "pg_terminate_backend" => match args {
            Some([arg]) if !in_from => match number_arg(arg) {
                Some(pid) if pid.fract() == 0.0 && pid.abs() <= 2f64.powi(53) => {
                    Ok(Some(Utility::SignalBackend {
                        pid: pid as i64,
                        terminate: name == "pg_terminate_backend",
                        column: select.unwrap_or(name),
                    }))
                }
                // Bound as a query (Binder::signal_item).
                _ => Ok(None),
            },
            Some([_]) => Err(SqlError::unsupported(format!("{name}() in FROM"))),
            _ => Err(no_func(&name)),
        },
        "tidemark_base_backup" => match args {
            Some([arg]) => match string_arg(arg) {
                Some(label) => {
                    let columns = if in_from {
                        from_columns(&sel.projection, &BACKUP_COLUMNS)?
                    } else {
                        // PostgreSQL would return one record column; the
                        // three columns are more useful here.
                        BACKUP_COLUMNS
                            .iter()
                            .enumerate()
                            .map(|(i, n)| (i, (*n).to_owned()))
                            .collect()
                    };
                    Ok(Some(Utility::BaseBackup { label, columns }))
                }
                None => Err(SqlError::unsupported(
                    "tidemark_base_backup() takes a string literal label",
                )),
            },
            _ => Err(no_func("tidemark_base_backup")),
        },
        _ => Ok(None),
    }
}

/// Result columns of tidemark_base_backup().
pub const BACKUP_COLUMNS: [&str; 3] = ["label", "start_lsn", "end_lsn"];

/// The columns a select list picks from a function's result columns
/// `all`: `*`, or column names with optional aliases. Returns (index in
/// `all`, output name).
fn from_columns(items: &[ast::SelectItem], all: &[&str]) -> Result<Vec<(usize, String)>> {
    let pick = |i: &ast::Ident, out: String| {
        let n = ident(i);
        all.iter()
            .position(|c| *c == n)
            .map(|p| (p, out))
            .ok_or_else(|| {
                err(
                    code::UNDEFINED_COLUMN,
                    format!("column \"{n}\" does not exist"),
                )
            })
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            ast::SelectItem::Wildcard(_) => {
                out.extend(all.iter().enumerate().map(|(i, n)| (i, (*n).to_owned())));
            }
            ast::SelectItem::UnnamedExpr(ast::Expr::Identifier(i)) => out.push(pick(i, ident(i))?),
            ast::SelectItem::ExprWithAlias {
                expr: ast::Expr::Identifier(i),
                alias,
            } => out.push(pick(i, ident(alias))?),
            other => {
                return Err(SqlError::unsupported(format!(
                    "select list item {other} with a function in FROM"
                )));
            }
        }
    }
    Ok(out)
}

/// `pg_cancel_backend(arg)` / `pg_terminate_backend(arg)`: whether it
/// terminates, and `arg`.
fn signal_call(e: &ast::Expr) -> Option<(bool, &ast::Expr)> {
    let ast::Expr::Function(f) = e else {
        return None;
    };
    let terminate = match object_name(&f.name).ok()?.as_str() {
        "pg_cancel_backend" => false,
        "pg_terminate_backend" => true,
        _ => return None,
    };
    if f.filter.is_some() || f.over.is_some() || !f.within_group.is_empty() {
        return None;
    }
    match function_args(&f.args)? {
        [ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(a))] => Some((terminate, a)),
        _ => None,
    }
}

fn function_args(a: &ast::FunctionArguments) -> Option<&[ast::FunctionArg]> {
    match a {
        ast::FunctionArguments::List(l)
            if l.clauses.is_empty() && l.duplicate_treatment.is_none() =>
        {
            Some(&l.args)
        }
        _ => None,
    }
}

/// A string literal argument (possibly cast to text, as bound parameters
/// with a declared type are).
/// A numeric literal argument, possibly negated.
fn number_arg(a: &ast::FunctionArg) -> Option<f64> {
    let ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(e)) = a else {
        return None;
    };
    let (e, sign) = match e {
        ast::Expr::UnaryOp {
            op: ast::UnaryOperator::Minus,
            expr,
        } => (expr.as_ref(), -1.0),
        e => (e, 1.0),
    };
    match e {
        ast::Expr::Value(v) => match &v.value {
            ast::Value::Number(n, _) => n.parse::<f64>().ok().map(|x| sign * x),
            _ => None,
        },
        _ => None,
    }
}

fn string_arg(a: &ast::FunctionArg) -> Option<String> {
    let ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(e)) = a else {
        return None;
    };
    let mut e = e;
    if let ast::Expr::Cast {
        expr, data_type, ..
    } = e
        && matches!(data_type, ast::DataType::Text | ast::DataType::Varchar(_))
    {
        e = expr;
    }
    match e {
        ast::Expr::Value(v) => match &v.value {
            ast::Value::SingleQuotedString(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// SHOW statements take no LIKE, STARTS WITH, or LIMIT.
fn no_show_options(o: &ast::ShowStatementOptions) -> bool {
    o.filter_position.is_none()
        && o.starts_with.is_none()
        && o.limit.is_none()
        && o.limit_from.is_none()
}

/// A query returning constant `rows`.
fn constant_query(columns: &[(&str, DataType)], rows: Vec<Vec<Value>>) -> Bound {
    Bound::Query {
        plan: Plan::Values {
            rows: rows
                .into_iter()
                .map(|r| r.into_iter().map(Expr::Const).collect())
                .collect(),
            width: columns.len(),
        },
        signals: Vec::new(),
        columns: columns
            .iter()
            .map(|&(name, ty)| OutCol {
                name: name.to_owned(),
                ty,
                one_char: false,
            })
            .collect(),
    }
}

/// The label and column names of a FROM item named `name` with columns
/// `names`, after its alias (`AS label (c1, c2, ...)`, which may rename
/// only the first columns).
fn aliased(
    name: &str,
    mut names: Vec<String>,
    alias: Option<&ast::TableAlias>,
) -> Result<(String, Vec<String>)> {
    let Some(a) = alias else {
        return Ok((name.to_owned(), names));
    };
    let label = ident(&a.name);
    if a.columns.len() > names.len() {
        return Err(err(
            code::INVALID_COLUMN_REFERENCE,
            format!(
                "table \"{label}\" has {} columns available but {} columns specified",
                names.len(),
                a.columns.len()
            ),
        ));
    }
    for (n, c) in names.iter_mut().zip(&a.columns) {
        if c.data_type.is_some() {
            return Err(SqlError::unsupported("column definition list"));
        }
        *n = ident(&c.name);
    }
    Ok((label, names))
}

/// A system view in FROM: its rows as constants.
fn view_factor(
    name: &str,
    alias: Option<&ast::TableAlias>,
    v: sysviews::ViewRows,
) -> Result<(Plan, Scope)> {
    let (label, names) = aliased(
        name,
        v.columns.iter().map(|(n, _)| (*n).to_owned()).collect(),
        alias,
    )?;
    let mut scope = scope_of(&label, names.into_iter().zip(v.columns.iter().map(|c| c.1)));
    for (c, (name, _)) in scope.cols.iter_mut().zip(&v.columns) {
        c.one_char = super::pgcatalog::ONE_CHAR.contains(name);
    }
    let width = v.columns.len();
    let rows = v
        .rows
        .into_iter()
        .map(|r| r.into_iter().map(Expr::Const).collect())
        .collect();
    Ok((Plan::Values { rows, width }, scope))
}

/// Numeric ordering of the number types for implicit promotion.
fn numeric_rank(t: DataType) -> Option<u8> {
    match t {
        DataType::Int2 => Some(0),
        DataType::Int4 => Some(1),
        DataType::Int8 => Some(2),
        DataType::Numeric(_) => Some(3),
        DataType::Float8 => Some(4),
        _ => None,
    }
}

/// The same for dates and times: a date is its midnight.
fn datetime_rank(t: DataType) -> Option<u8> {
    match t {
        DataType::Date => Some(0),
        DataType::Timestamp => Some(1),
        DataType::TimestampTz => Some(2),
        _ => None,
    }
}

/// The type of two that the other converts to implicitly.
fn wider(a: DataType, b: DataType) -> Option<DataType> {
    [numeric_rank, datetime_rank].iter().find_map(|rank| {
        let (x, y) = (rank(a)?, rank(b)?);
        Some(if x >= y { a } else { b })
    })
}

fn is_text(t: DataType) -> bool {
    matches!(t, DataType::Text | DataType::Varchar(_))
}

/// Any character type; all convert to each other implicitly.
fn is_string(t: DataType) -> bool {
    is_text(t) || matches!(t, DataType::Char(_))
}

/// The type two character types are compared as, or combined to: a CHAR and
/// a TEXT meet as TEXT, and a CHAR and a VARCHAR as CHAR.
fn string_type(a: DataType, b: DataType) -> Option<DataType> {
    if !is_string(a) || !is_string(b) {
        return None;
    }
    let char = |t| matches!(t, DataType::Char(_));
    let text = |t| t == DataType::Text;
    Some(if (char(a) || char(b)) && !text(a) && !text(b) {
        DataType::Char(None)
    } else {
        DataType::Text
    })
}

/// Coerces `b` to `to`. Implicit coercions are those PostgreSQL applies
/// in operators and comparisons; assignment adds the casts allowed when
/// storing into a column; explicit adds the rest of the cast table.
fn coerce(b: BExpr, to: DataType, mode: Coercion) -> Result<Expr> {
    let fail = |b: &BExpr| match mode {
        Coercion::Explicit => err(
            code::CANNOT_COERCE,
            format!("cannot cast type {} to {to}", b.ty.name()),
        ),
        _ => err(
            code::DATATYPE_MISMATCH,
            format!("expected type {to}, found type {}", b.ty.name()),
        ),
    };
    let cast_mode = if mode == Coercion::Explicit {
        CastMode::Explicit
    } else {
        CastMode::Assignment
    };
    match &b.ty {
        Ty::Reg(names) if is_string(to) => {
            let known = matches!(b.expr, Expr::Const(_));
            let mut name = Expr::Lookup {
                arg: Box::new(b.expr),
                from: names.clone(),
            };
            if known {
                name = Expr::Const(name.eval(&[])?);
            }
            coerce(BExpr::known(name, DataType::Text), to, mode)
        }
        Ty::Reg(_) => coerce(BExpr::known(b.expr, DataType::Int8), to, mode),
        Ty::Unknown => match b.expr {
            Expr::Const(Value::Null) => Ok(Expr::Const(Value::Null)),
            // An unspecified-type parameter is text converted like an
            // unknown literal when the value is known (params::instantiate).
            Expr::Param(_) => Ok(Expr::Cast {
                arg: Box::new(b.expr),
                to,
                mode: cast_mode,
            }),
            Expr::Const(Value::Text(s)) => {
                let base = match to {
                    DataType::Varchar(_) | DataType::Char(_) => DataType::Text,
                    t @ DataType::Array(_) => plain(t),
                    t => t,
                };
                let v = parse_value(base, &s)?;
                Ok(Expr::Const(cast(v, to, cast_mode)?))
            }
            _ => Err(SqlError::internal("unknown-typed non-literal")),
        },
        Ty::Known(from) => {
            let from = *from;
            if from == to {
                return Ok(b.expr);
            }
            if let (DataType::Numeric(_), DataType::Numeric(typmod)) = (from, to) {
                // Only storing (or an explicit cast) applies a modifier.
                if typmod.is_none() || mode == Coercion::Implicit {
                    return Ok(b.expr);
                }
                if let Expr::Const(v) = b.expr {
                    return Ok(Expr::Const(cast(v, to, cast_mode)?));
                }
                return Ok(Expr::Cast {
                    arg: Box::new(b.expr),
                    to,
                    mode: cast_mode,
                });
            }
            if let (DataType::Char(_), DataType::Char(n)) = (from, to)
                && (n.is_none() || mode == Coercion::Implicit)
            {
                return Ok(b.expr);
            }
            if let (DataType::Array(f), DataType::Array(t)) = (from, to) {
                let alike = f.ty().oid() == t.ty().oid() && f.is_vector() == t.is_vector();
                if alike && (mode == Coercion::Implicit || t.without_typmod() == t) {
                    return Ok(b.expr);
                }
                // As its elements are.
                let element = BExpr::known(Expr::Column(0), f.ty());
                if !alike && coerce(element, t.ty(), mode).is_err() {
                    return Err(fail(&b));
                }
                if let Expr::Const(v) = b.expr {
                    return Ok(Expr::Const(cast(v, to, cast_mode)?));
                }
                return Ok(Expr::Cast {
                    arg: Box::new(b.expr),
                    to,
                    mode: cast_mode,
                });
            }
            let implicit = match (from, to) {
                (f, t) if is_text(f) && is_text(t) => {
                    // A length limit only matters when storing.
                    if matches!(t, DataType::Varchar(Some(_))) && mode != Coercion::Implicit {
                        return Ok(Expr::Cast {
                            arg: Box::new(b.expr),
                            to,
                            mode: cast_mode,
                        });
                    }
                    return Ok(b.expr);
                }
                (f, t) => (is_string(f) && is_string(t)) || wider(f, t) == Some(t),
            };
            let assignment = implicit
                || wider(from, to).is_some()
                || is_string(to)
                || (json::is_json(&b.ty) && json::is_json(&Ty::Known(to)));
            let explicit = assignment
                || is_string(from)
                || matches!(
                    (from, to),
                    (DataType::Bool, DataType::Int4) | (DataType::Int4, DataType::Bool)
                )
                || (from == DataType::Jsonb && json::casts_to(to));
            let ok = match mode {
                Coercion::Implicit => implicit,
                Coercion::Assignment => assignment,
                Coercion::Explicit => explicit,
            };
            if !ok {
                return Err(fail(&b));
            }
            // Fold casts of constants (so the planner sees `col = const`).
            if let Expr::Const(v) = b.expr {
                return Ok(Expr::Const(cast(v, to, cast_mode)?));
            }
            Ok(Expr::Cast {
                arg: Box::new(b.expr),
                to,
                mode: cast_mode,
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coercion {
    Implicit,
    Assignment,
    Explicit,
}

/// The common type of several expressions (PostgreSQL's
/// select_common_type for UNION/CASE/IN/COALESCE).
fn common_type(tys: &[&Ty], what: &str) -> Result<Ty> {
    let mut result: Option<DataType> = None;
    for t in tys {
        match &plain_ty(t) {
            Ty::Unknown | Ty::Reg(_) => {}
            Ty::Known(k) => {
                result = Some(match result {
                    None => *k,
                    Some(r) if r == *k => r,
                    Some(DataType::Numeric(_)) if matches!(k, DataType::Numeric(_)) => NUMERIC,
                    Some(DataType::Array(a)) if matches!(k, DataType::Array(_)) => {
                        let DataType::Array(b) = k else {
                            continue;
                        };
                        let tys = [a.ty(), b.ty()].map(Ty::Known);
                        let ty = common_type(&[&tys[0], &tys[1]], what).map_err(|_| {
                            err(
                                code::DATATYPE_MISMATCH,
                                format!(
                                    "{what} types {a} and {k} cannot be matched",
                                    a = DataType::Array(a)
                                ),
                            )
                        })?;
                        array_of(known(&ty)?)
                    }
                    // The first of CHAR and VARCHAR wins.
                    Some(DataType::Varchar(_)) if matches!(k, DataType::Char(_)) => {
                        DataType::Varchar(None)
                    }
                    Some(r) => match string_type(r, *k).or_else(|| wider(r, *k)) {
                        Some(t) => t,
                        None => {
                            return Err(err(
                                code::DATATYPE_MISMATCH,
                                format!("{what} types {r} and {k} cannot be matched"),
                            ));
                        }
                    },
                });
            }
        }
    }
    Ok(Ty::Known(result.unwrap_or(DataType::Text)))
}

fn known(t: &Ty) -> Result<DataType> {
    match t {
        Ty::Known(k) => Ok(*k),
        Ty::Unknown => Ok(DataType::Text),
        Ty::Reg(_) => Ok(DataType::Int8),
    }
}

/// Where an expression is bound (for aggregate rules and messages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    Where,
    On,
    GroupBy,
    Values,
    /// Arguments of a function in FROM.
    FromFunction,
    Update,
    Limit,
    /// An offset in a window frame.
    Frame,
    Check,
    /// WHERE of a partial index.
    IndexPredicate,
    Default,
    /// USING of ALTER COLUMN ... TYPE.
    Transform,
    /// FILTER of an aggregate.
    Filter,
    Returning,
    /// Aggregates allowed.
    Having,
    /// SELECT list, ORDER BY: aggregates and window functions allowed.
    Select,
}

impl Clause {
    fn name(self) -> &'static str {
        match self {
            Clause::Where => "WHERE",
            Clause::On => "JOIN conditions",
            Clause::GroupBy => "GROUP BY",
            Clause::Values => "VALUES",
            Clause::FromFunction => "functions in FROM",
            Clause::Update => "UPDATE",
            Clause::Limit => "LIMIT",
            Clause::Frame => "window ROWS",
            Clause::Check => "check constraints",
            Clause::IndexPredicate => "index predicates",
            Clause::Default => "DEFAULT expressions",
            Clause::Transform => "transform expressions",
            Clause::Filter => "FILTER",
            Clause::Returning => "RETURNING",
            Clause::Having => "HAVING",
            Clause::Select => "SELECT",
        }
    }
}

/// One SELECT list entry after `*` expansion.
struct Item {
    expr: BExpr,
    name: String,
    /// The AST, for GROUP BY ordinal/alias references.
    ast: Option<ast::Expr>,
    /// A signalling function: `expr` is its pid argument (see [`Signal`]).
    signal: bool,
}

/// A signalling function where its answer would be needed before the
/// query's rows are complete.
fn signal_place() -> SqlError {
    SqlError::unsupported(
        "pg_cancel_backend() or pg_terminate_backend() other than as an item of the \
         statement's select list",
    )
}

pub struct Binder<'a> {
    cat: &'a Catalog,
    txn: &'a mut Transaction,
    aggs: Vec<AggCall>,
    in_agg: bool,
    windows: window::Windows,
    /// Set-returning functions of the select being bound.
    sets: Vec<super::plan::SetCall>,
    /// The session and database the statement runs in (none: system
    /// views are empty and session functions return defaults).
    env: Option<Env<'a>>,
    /// A prepared statement's parameter types and this execution's values:
    /// `$n` is bound to `Expr::Param` (none: `$n` is not allowed).
    params: Option<(&'a [ParamType], &'a [Value])>,
    /// Parameters of unspecified type whose use the bound statement does
    /// not show (arrays, LIMIT), with the OID of the type.
    param_oids: Vec<(usize, u32)>,
    /// The types parameters of unspecified type are cast to.
    param_casts: Vec<(usize, u32)>,
    /// Whether the bound statement may be reused with other parameter
    /// values while the catalogs do not change: false once binding folded
    /// something that depends on the transaction or on the values.
    reusable: bool,
    /// The CTEs visible where binding is (innermost WITH last).
    ctes: Vec<BoundCte>,
    /// The queries enclosing the subquery being bound (innermost last).
    outer: Vec<OuterQuery>,
    /// Work tables numbered so far (recursive CTEs).
    work_tables: usize,
    /// The next query bound is the statement itself: its select list may
    /// signal sessions.
    top: bool,
    signals: Vec<Signal>,
    /// Whether an expression read a column of the outermost query: an
    /// UPDATE or DELETE that does reads its target table.
    reads_target: bool,
    /// Calls of volatile functions bound so far.
    volatile: usize,
    /// Sequence calls need no privilege.
    trusted: bool,
    /// The views being bound (innermost last). A view's query reads with the
    /// rights of its owner.
    views: Vec<(u32, Option<Actor>)>,
    /// While the query of a new view is bound: what it names.
    recording: Option<Recording>,
    /// The catalogs, once a system view or function needed them.
    objects: Option<Arc<Objects>>,
    /// Whether the rows of the query being bound are only compared
    /// (`x IN (SELECT ...)`).
    comparing: bool,
    /// The statement casts to `oid[]`.
    oid_arrays: bool,
}

/// What a view's query names.
#[derive(Default)]
struct Recording {
    /// The oids of the relations.
    uses: BTreeSet<u32>,
    /// The columns each `*` stands for, by the address of its select item
    /// in the query being bound.
    stars: HashMap<usize, Vec<ast::SelectItem>>,
}

/// An identifier that reads back as the name `n`.
fn quoted(n: &str) -> ast::Ident {
    let plain = n.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !sqlparser::keywords::ALL_KEYWORDS.contains(&n.to_ascii_uppercase().as_str());
    if plain {
        ast::Ident::new(n)
    } else {
        ast::Ident::with_quote('"', n)
    }
}

/// Replaces each recorded `*` by its columns.
struct WriteStars(HashMap<usize, Vec<ast::SelectItem>>);

impl ast::VisitorMut for WriteStars {
    type Break = ();

    fn pre_visit_select(&mut self, s: &mut ast::Select) -> ControlFlow<()> {
        if s.projection
            .iter()
            .any(|p| self.0.contains_key(&(std::ptr::from_ref(p) as usize)))
        {
            s.projection = s
                .projection
                .iter()
                .flat_map(|p| match self.0.get(&(std::ptr::from_ref(p) as usize)) {
                    Some(columns) => columns.clone(),
                    None => vec![p.clone()],
                })
                .collect();
        }
        ControlFlow::Continue(())
    }
}

/// A query enclosing a subquery being bound.
struct OuterQuery {
    scope: Scope,
    /// The parameters of the subquery directly inside (expressions over
    /// this query's row): the columns it reads of this query and of those
    /// outside it, passed down.
    params: Vec<Expr>,
}

/// A common table expression, bound where its WITH clause is.
struct BoundCte {
    name: String,
    plan: Plan,
    columns: Vec<OutCol>,
    /// The subquery depth of the WITH (`Binder::outer`'s length) if the
    /// CTE reads an enclosing query's columns: its outer parameters are
    /// those of that depth, so it can be inlined only there.
    correlated_at: Option<usize>,
    /// While its recursive term is bound: the CTE as seen from there.
    self_ref: Option<SelfRef>,
    /// References to it so far.
    refs: usize,
    /// Whether it calls a volatile function.
    volatile: bool,
}

/// A recursive CTE seen from its own recursive term (as the work table).
struct SelfRef {
    /// The subquery depth of the recursive term: a reference from an
    /// expression's subquery is refused (42P19), as in PostgreSQL.
    depth: usize,
    refs: usize,
}

/// How many times `v` names the relation `name` (unqualified).
fn relation_refs<V: sqlparser::ast::Visit>(v: &V, name: &str) -> usize {
    let mut n = 0;
    let _ = ast::visit_relations(v, |r| {
        if let [ast::ObjectNamePart::Identifier(i)] = r.0.as_slice()
            && ident(i) == name
        {
            n += 1;
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    n
}

/// The first recursive CTE referred to between two counts.
fn changed_ref(before: &[(String, usize)], after: &[(String, usize)]) -> Option<String> {
    before
        .iter()
        .zip(after)
        .find(|(b, a)| b.1 != a.1)
        .map(|(_, a)| a.0.clone())
}

/// Whether a set operation keeps duplicates (ALL).
fn keeps_all(op: &ast::SetOperator, q: &ast::SetQuantifier) -> Result<bool> {
    match q {
        ast::SetQuantifier::All => Ok(true),
        ast::SetQuantifier::Distinct | ast::SetQuantifier::None => Ok(false),
        other => Err(SqlError::unsupported(format!("{op} {other}"))),
    }
}

/// `plan` with its columns (`cols`) converted to `types`. A column that
/// was an untyped literal (`untyped`, bound as text) takes any type, as an
/// unknown-type literal does in PostgreSQL.
fn cast_columns(plan: Plan, cols: &[OutCol], untyped: &[bool], types: &[DataType]) -> Result<Plan> {
    if cols.iter().zip(types).all(|(c, t)| c.ty == *t) {
        return Ok(plan);
    }
    let exprs = cols
        .iter()
        .zip(types)
        .enumerate()
        .map(|(i, (c, t))| {
            let mode = if untyped.get(i).copied().unwrap_or(false) {
                Coercion::Explicit
            } else {
                Coercion::Implicit
            };
            coerce(BExpr::known(Expr::Column(i), c.ty), *t, mode)
        })
        .collect::<Result<_>>()?;
    Ok(Plan::Project {
        input: Box::new(plan),
        exprs,
    })
}

/// Which output columns of a set operation's side are untyped literals
/// (a string or NULL in every row); all false when not known.
fn untyped_columns(e: &ast::SetExpr, width: usize) -> Vec<bool> {
    fn untyped(e: &ast::Expr) -> bool {
        match e {
            ast::Expr::Value(v) => matches!(
                v.value,
                ast::Value::Null | ast::Value::SingleQuotedString(_)
            ),
            ast::Expr::Nested(e) => untyped(e),
            _ => false,
        }
    }
    let found = match e {
        ast::SetExpr::Select(s) => s
            .projection
            .iter()
            .map(|p| match p {
                ast::SelectItem::UnnamedExpr(e)
                | ast::SelectItem::ExprWithAlias { expr: e, .. } => Some(untyped(e)),
                _ => None,
            })
            .collect::<Option<Vec<bool>>>(),
        ast::SetExpr::Values(v) => Some(
            (0..width)
                .map(|c| v.rows.iter().all(|r| r.get(c).is_some_and(untyped)))
                .collect(),
        ),
        ast::SetExpr::Query(q) => Some(untyped_columns(&q.body, width)),
        _ => None,
    };
    match found {
        Some(v) if v.len() == width => v,
        _ => vec![false; width],
    }
}

fn same_width(what: &str, l: &[OutCol], r: &[OutCol]) -> Result<()> {
    if l.len() != r.len() {
        return Err(err(
            code::SYNTAX_ERROR,
            format!("each {what} query must have the same number of columns"),
        ));
    }
    Ok(())
}

/// Whether `plan` (not counting its subqueries' plans) reads an outer
/// parameter.
fn reads_outer(plan: &Plan) -> bool {
    let mut plan = plan.clone();
    let mut found = false;
    let _ = plan.for_each_expr(&mut |e| {
        e.walk(&mut |x| found |= matches!(x, Expr::OuterParam(_)));
        Ok(())
    });
    found
}

/// What a statement may see of its session and database.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub stats: &'a StatsCollector,
    pub activity: &'a super::activity::Activity,
    pub locks: &'a crate::lock::LockManager,
    /// What the session's nextval() calls returned.
    pub sequences: &'a Arc<super::sequence::SessionSequences>,
    pub user: &'a str,
    pub database: &'a str,
    pub pid: u32,
    /// pg_current_wal_lsn(): the flushed WAL position when the statement
    /// was bound.
    pub wal_lsn: crate::storage::page::Lsn,
    /// The connected standbys (pg_stat_replication; none without senders).
    pub replication: Option<&'a crate::replication::sender::SenderStatusSource>,
    /// The node's buffer pool, and through it its WAL (tm_wait_events).
    pub pool: &'a crate::buffer::BufferPool,
    /// The server's settings (tm_settings; none without a server).
    pub settings: &'a parking_lot::Mutex<Vec<super::settings::ServerSetting>>,
    /// The session's own (current_setting(), pg_settings).
    pub session: &'a super::settings::Settings,
    pub cursors: &'a super::cursor::Cursors,
    pub calls: &'a Arc<super::calls::SessionCalls>,
    /// For what the settings are by default, and the connection limit.
    pub db: &'a super::session::Database,
}

impl<'a> Binder<'a> {
    pub fn new(cat: &'a Catalog, txn: &'a mut Transaction) -> Self {
        Self {
            cat,
            txn,
            aggs: Vec::new(),
            in_agg: false,
            windows: window::Windows::default(),
            sets: Vec::new(),
            env: None,
            params: None,
            param_oids: Vec::new(),
            param_casts: Vec::new(),
            reusable: true,
            ctes: Vec::new(),
            outer: Vec::new(),
            work_tables: 0,
            top: false,
            signals: Vec::new(),
            reads_target: false,
            volatile: 0,
            trusted: false,
            views: Vec::new(),
            recording: None,
            objects: None,
            comparing: false,
            oid_arrays: false,
        }
    }

    /// Binds `$n` to parameter n of `types`, whose values for this
    /// execution are `values` (`params::values`).
    pub fn with_params(mut self, types: &'a [ParamType], values: &'a [Value]) -> Self {
        self.params = Some((types, values));
        self
    }

    /// Whether the last bound statement can be cached and run again with
    /// other parameter values (`params::instantiate`).
    pub fn reusable(&self) -> bool {
        self.reusable
    }

    /// The parameters whose use `params::inferred` cannot see, with the OID
    /// of the type they are used as.
    pub fn param_oids(&mut self) -> Vec<(usize, u32)> {
        std::mem::take(&mut self.param_oids)
    }

    /// The types parameters of unspecified type are cast to, for those of
    /// which the plan does not say more.
    pub fn param_casts(&mut self) -> Vec<(usize, u32)> {
        std::mem::take(&mut self.param_casts)
    }

    /// Gives queries the session's view of the database.
    pub fn with_env(mut self, env: Env<'a>) -> Self {
        self.env = Some(env);
        self
    }

    pub fn bind(&mut self, stmt: &ast::Statement) -> Result<Bound> {
        use ast::Statement as S;
        match stmt {
            S::Query(q) => {
                self.top = true;
                let (plan, mut columns) = self.bind_query(q)?;
                if self.oid_arrays && self.objects.is_some() {
                    // Without the type it expects, asyncpg asks about that
                    // of this answer, without end.
                    for c in &mut columns {
                        if c.ty == DataType::Array(Elem::INT8) {
                            c.ty = DataType::Array(Elem::OID);
                        }
                    }
                }
                Ok(Bound::Query {
                    plan,
                    columns,
                    signals: std::mem::take(&mut self.signals),
                })
            }
            S::Insert(i) => self.bind_insert(i),
            S::Update(u) => self.bind_update(u),
            S::Delete(d) => self.bind_delete(d),
            S::Explain {
                describe_alias: ast::DescribeAlias::Explain,
                analyze,
                verbose: false,
                query_plan: false,
                estimate: false,
                statement,
                format: None,
                options: None,
            } if matches!(
                **statement,
                S::Query(_) | S::Insert(_) | S::Update(_) | S::Delete(_)
            ) =>
            {
                let inner = Box::new(self.bind(statement)?);
                if *analyze
                    && matches!(&*inner, Bound::Query { signals, .. } if !signals.is_empty())
                {
                    return Err(SqlError::unsupported(
                        "EXPLAIN ANALYZE of a query that signals sessions",
                    ));
                }
                Ok(Bound::Explain {
                    inner,
                    analyze: *analyze,
                    columns: vec![OutCol {
                        name: "QUERY PLAN".to_owned(),
                        ty: DataType::Text,
                        one_char: false,
                    }],
                })
            }
            S::ShowTables {
                terse: false,
                history: false,
                extended: false,
                full: false,
                external: false,
                show_options,
            } if no_show_options(show_options) && show_options.show_in.is_none() => {
                self.bind_show_tables()
            }
            S::ShowColumns {
                extended: false,
                full: false,
                show_options,
            } if no_show_options(show_options) => match &show_options.show_in {
                Some(ast::ShowStatementIn {
                    parent_type: None | Some(ast::ShowStatementInParentType::Table),
                    parent_name: Some(name),
                    ..
                }) => self.bind_describe(name),
                _ => Err(SqlError::unsupported(format!("statement {stmt}"))),
            },
            S::ExplainTable {
                describe_alias: ast::DescribeAlias::Describe | ast::DescribeAlias::Desc,
                hive_format: None,
                table_name,
                ..
            } => self.bind_describe(table_name),
            _ => Err(SqlError::unsupported(format!("statement {stmt}"))),
        }
    }

    /// SHOW TABLES: the names of the user tables (tm_tables without the
    /// system tables), sorted.
    fn bind_show_tables(&mut self) -> Result<Bound> {
        self.reusable = false;
        let mut names: Vec<String> = self
            .cat
            .tables(self.txn)?
            .into_iter()
            .filter(|t| t.oid >= FIRST_USER_OID)
            .map(|t| t.name)
            .collect();
        names.sort();
        let rows = names.into_iter().map(|n| vec![Value::Text(n)]).collect();
        Ok(constant_query(&[("table_name", DataType::Text)], rows))
    }

    /// DESCRIBE t and SHOW COLUMNS FROM t: tm_columns of one table (or
    /// the columns of a system view), in position order. The table is
    /// locked as SELECT locks it, so a concurrent DROP waits.
    fn bind_describe(&mut self, name: &ast::ObjectName) -> Result<Bound> {
        self.reusable = false;
        let name = relation_name(name)?;
        let rows = match self.system_view(&name)? {
            Some(v) => v
                .columns
                .iter()
                .map(|(n, ty)| {
                    vec![
                        Value::Text((*n).to_owned()),
                        Value::Text(ty.to_string()),
                        Value::Bool(false),
                        Value::Null,
                    ]
                })
                .collect(),
            None => {
                let kind = match self.cat.lookup_relation(self.txn, &name)? {
                    Some(r) if r.kind == RelKind::View => r.kind,
                    _ => RelKind::Table,
                };
                let table = self.open_relation(&name, kind, LockMode::AccessShare)?;
                sysviews::column_rows(&table)
                    .into_iter()
                    .map(|(_, r)| r)
                    .collect()
            }
        };
        Ok(constant_query(
            &[
                ("column_name", DataType::Text),
                ("data_type", DataType::Text),
                ("not_null", DataType::Bool),
                ("default_value", DataType::Text),
            ],
            rows,
        ))
    }

    /// 42501 unless the session's user holds `need` on `t`. Binding without
    /// a session (CHECK and DEFAULT expressions) reads no tables. A cached
    /// plan needs no check of its own: GRANT, REVOKE and role changes
    /// advance the catalog generation, after which it is bound again.
    fn require(&mut self, t: &RelationInfo, need: Privileges) -> Result<()> {
        if let Some((_, Some(owner))) = self.views.last() {
            return owner.require(self.cat, self.txn, t, need);
        }
        match self.env {
            None => Ok(()),
            Some(env) => {
                Actor::new(self.cat, self.txn, env.user)?.require(self.cat, self.txn, t, need)
            }
        }
    }

    /// Whether the user holds `need` on `t`.
    fn may(&mut self, t: &RelationInfo, need: Privileges) -> Result<bool> {
        match self.env {
            None => Ok(true),
            Some(env) => {
                Actor::new(self.cat, self.txn, env.user)?.holds(self.cat, self.txn, t, need)
            }
        }
    }

    /// Looks up, locks, and re-checks table `name`.
    pub(super) fn open_table(&mut self, name: &str, mode: LockMode) -> Result<Arc<RelationInfo>> {
        self.open_relation(name, RelKind::Table, mode)
    }

    /// The same for a relation of another kind.
    pub(super) fn open_relation(
        &mut self,
        name: &str,
        kind: RelKind,
        mode: LockMode,
    ) -> Result<Arc<RelationInfo>> {
        for _ in 0..16 {
            let Some(info) = self.cat.lookup_relation(self.txn, name)? else {
                return Err(err(
                    code::UNDEFINED_TABLE,
                    format!("relation \"{name}\" does not exist"),
                ));
            };
            if info.kind != kind {
                let what = match kind {
                    RelKind::Table => "a table",
                    RelKind::Index => "an index",
                    RelKind::Sequence => "a sequence",
                    RelKind::View => "a view",
                    RelKind::Toast => "a chunk table",
                };
                return Err(err(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{name}\" is not {what}"),
                ));
            }
            self.txn.lock_relation(RelFileId(info.oid), mode)?;
            self.txn.statement_snapshot();
            if self.cat.lookup_relation(self.txn, name)?.as_ref() == Some(&info) {
                if let Some(r) = &mut self.recording
                    && info.oid >= FIRST_USER_OID
                {
                    r.uses.insert(info.oid);
                }
                return Ok(Arc::new(info));
            }
        }
        Err(SqlError::internal(format!(
            "relation \"{name}\" keeps changing"
        )))
    }

    /// Opens the table a statement writes, which takes the privileges
    /// `need`.
    fn open_target(
        &mut self,
        name: &ast::ObjectName,
        need: Privileges,
    ) -> Result<Arc<RelationInfo>> {
        let name = object_name(name)?;
        if let Some(v) = self.cat.lookup_relation(self.txn, &name)?
            && v.kind == RelKind::View
        {
            return Err(err(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("cannot change view \"{name}\": views are read-only"),
            ));
        }
        let t = self.open_table(&name, LockMode::RowExclusive)?;
        if t.oid < FIRST_USER_OID {
            return Err(err(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for table {name}"),
            ));
        }
        self.require(&t, need)?;
        Ok(t)
    }

    // ---- FROM ----

    fn bind_from(&mut self, from: &[ast::TableWithJoins]) -> Result<(Plan, Scope)> {
        let mut acc: Option<(Plan, Scope)> = None;
        for twj in from {
            if let Some((left, scope)) = &acc
                && let Some(call) = self.bind_table_function(&twj.relation, scope)?
                && call.is_lateral()
            {
                let inner = |j: &ast::Join| {
                    use ast::JoinOperator as J;
                    matches!(
                        j.join_operator,
                        J::Join(_) | J::Inner(_) | J::CrossJoin(_) | J::Left(_) | J::LeftOuter(_)
                    )
                };
                if !twj.joins.iter().all(inner) {
                    return Err(SqlError::unsupported(
                        "a RIGHT or FULL JOIN after a function of other FROM items",
                    ));
                }
                let joined = call.over(left.clone(), scope.clone(), false)?;
                acc = Some(self.bind_more_joins(joined, &twj.joins)?);
                continue;
            }
            let (plan, scope) = self.bind_joins(twj)?;
            acc = Some(match acc {
                None => (plan, scope),
                Some((lp, ls)) => {
                    let scope = merge_scopes(ls, lp.width(), scope)?;
                    (
                        Plan::NestedLoop {
                            left: Box::new(lp),
                            right: Box::new(plan),
                            kind: JoinKind::Inner,
                            on: None,
                        },
                        scope,
                    )
                }
            });
        }
        Ok(acc.unwrap_or((
            Plan::Values {
                rows: vec![Vec::new()],
                width: 0,
            },
            Scope::default(),
        )))
    }

    /// One FROM item with the joins that follow it.
    fn bind_joins(&mut self, twj: &ast::TableWithJoins) -> Result<(Plan, Scope)> {
        let first = self.bind_factor(&twj.relation)?;
        self.bind_more_joins(first, &twj.joins)
    }

    /// Joins `joins` to what precedes them.
    fn bind_more_joins(
        &mut self,
        (mut plan, mut scope): (Plan, Scope),
        joins: &[ast::Join],
    ) -> Result<(Plan, Scope)> {
        use ast::JoinOperator as J;
        for j in joins {
            let call = self.bind_table_function(&j.relation, &scope)?;
            if let Some(call) = call.filter(TableCall::is_lateral) {
                (plan, scope) = self.join_lateral(plan, scope, call, &j.join_operator)?;
                continue;
            }
            let (rplan, rscope) = self.bind_factor(&j.relation)?;
            let (kind, constraint) = match &j.join_operator {
                J::Join(c) | J::Inner(c) => (JoinKind::Inner, c),
                J::Left(c) | J::LeftOuter(c) => (JoinKind::Left, c),
                J::Right(c) | J::RightOuter(c) => (JoinKind::Right, c),
                J::FullOuter(c) => (JoinKind::Full, c),
                J::CrossJoin(c @ ast::JoinConstraint::None) => (JoinKind::Inner, c),
                other => return Err(SqlError::unsupported(format!("join type {other:?}"))),
            };
            let width = plan.width();
            let on;
            (on, scope) = match constraint {
                ast::JoinConstraint::On(e) => {
                    let joined = merge_scopes(scope, width, rscope)?;
                    (Some(self.bind_bool(e, &joined, Clause::On)?), joined)
                }
                ast::JoinConstraint::Using(names) => {
                    let names = names.iter().map(object_name).collect::<Result<Vec<_>>>()?;
                    join_using(scope, width, rscope, kind, &names)?
                }
                ast::JoinConstraint::Natural => {
                    let names = natural_names(&scope, &rscope);
                    join_using(scope, width, rscope, kind, &names)?
                }
                ast::JoinConstraint::UsingAlias(..) => {
                    return Err(SqlError::unsupported("an alias of JOIN ... USING"));
                }
                ast::JoinConstraint::None if kind == JoinKind::Inner => {
                    (None, merge_scopes(scope, width, rscope)?)
                }
                ast::JoinConstraint::None => {
                    return Err(err(
                        code::SYNTAX_ERROR,
                        "an outer join requires a join condition",
                    ));
                }
            };
            plan = Plan::NestedLoop {
                left: Box::new(plan),
                right: Box::new(rplan),
                kind,
                on,
            };
        }
        Ok((plan, scope))
    }

    fn bind_factor(&mut self, f: &ast::TableFactor) -> Result<(Plan, Scope)> {
        match f {
            ast::TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                ..
            } if with_hints.is_empty() => {
                if let [ast::ObjectNamePart::Identifier(i)] = name.0.as_slice()
                    && let Some(pos) = self.ctes.iter().rposition(|c| c.name == ident(i))
                {
                    let depth = self.outer.len();
                    let cte = &mut self.ctes[pos];
                    if let Some(r) = &mut cte.self_ref {
                        let recursion = |what: &str| {
                            err(
                                code::INVALID_RECURSION,
                                format!(
                                    "recursive reference to query \"{}\" must not appear {what}",
                                    cte.name
                                ),
                            )
                        };
                        if r.depth != depth {
                            return Err(recursion("within a subquery"));
                        }
                        r.refs += 1;
                        if r.refs > 1 {
                            return Err(recursion("more than once"));
                        }
                    }
                    let cte = &self.ctes[pos];
                    if cte.correlated_at.is_some_and(|d| d != depth) {
                        return Err(SqlError::unsupported(format!(
                            "a reference to WITH query \"{}\" from a subquery, when it reads an outer query's columns",
                            cte.name
                        )));
                    }
                    // Inlined: every reference runs the CTE's query.
                    self.ctes[pos].refs += 1;
                    let cte = &self.ctes[pos];
                    if cte.volatile && cte.refs > 1 {
                        return Err(SqlError::unsupported(format!(
                            "several references to WITH query \"{}\", which calls a volatile function",
                            cte.name
                        )));
                    }
                    let (plan, columns) = (cte.plan.clone(), cte.columns.clone());
                    return derived(&cte.name.clone(), alias.as_ref(), plan, &columns);
                }
                let tname = relation_name(name)?;
                if let Some(v) = self.system_view(&tname)? {
                    let label = tname.rsplit('.').next().unwrap_or(&tname);
                    return view_factor(label, alias.as_ref(), v);
                }
                let kind = self.cat.lookup_relation(self.txn, &tname)?.map(|r| r.kind);
                if kind == Some(RelKind::View) {
                    let v = self.open_relation(&tname, RelKind::View, LockMode::AccessShare)?;
                    self.require(&v, Privileges::SELECT)?;
                    let (plan, columns) = self.bind_view(&v)?;
                    return derived(&tname, alias.as_ref(), plan, &columns);
                }
                if kind == Some(RelKind::Sequence) {
                    let r = self.open_relation(&tname, RelKind::Sequence, LockMode::AccessShare)?;
                    self.require(&r, Privileges::SELECT)?;
                    self.reusable = false;
                    let v = sysviews::sequence_state(self.cat, &r)?;
                    return view_factor(&tname, alias.as_ref(), v);
                }
                let table = self.open_table(&tname, LockMode::AccessShare)?;
                self.require(&table, Privileges::SELECT)?;
                let (label, names) = aliased(
                    &tname,
                    table.columns.iter().map(|c| c.name.clone()).collect(),
                    alias.as_ref(),
                )?;
                let scope = scope_of(
                    &label,
                    names.into_iter().zip(table.columns.iter().map(|c| c.ty)),
                );
                Ok((
                    Plan::Scan {
                        table,
                        filter: None,
                    },
                    scope,
                ))
            }
            ast::TableFactor::Derived {
                lateral: false,
                subquery,
                alias,
                sample: None,
            } => {
                let (plan, columns) = self.bind_query(subquery)?;
                // Unaliased subqueries (allowed since PostgreSQL 16) have
                // no label: their columns are referenced unqualified.
                derived("", alias.as_ref(), plan, &columns)
            }
            ast::TableFactor::NestedJoin {
                table_with_joins,
                alias: None,
            } => self.bind_joins(table_with_joins),
            other => match self.bind_table_function(other, &Scope::default())? {
                Some(f) => Ok(f.alone()),
                None => Err(SqlError::unsupported(format!("FROM item {other}"))),
            },
        }
    }

    /// Binds a WITH clause: each CTE sees the ones before it (with
    /// RECURSIVE, also itself).
    fn bind_with(&mut self, w: &ast::With) -> Result<()> {
        let first = self.ctes.len();
        for c in &w.cte_tables {
            if c.from.is_some() {
                return Err(SqlError::unsupported(format!("{c}")));
            }
            let name = ident(&c.alias.name);
            if self.ctes[first..].iter().any(|x| x.name == name) {
                return Err(err(
                    code::DUPLICATE_ALIAS,
                    format!("WITH query name \"{name}\" specified more than once"),
                ));
            }
            let calls = self.volatile;
            // Bound once here so that errors in an unreferenced CTE are
            // still reported, as in PostgreSQL; references copy the plan.
            let (plan, columns) = if w.recursive && relation_refs(&*c.query, &name) > 0 {
                self.bind_recursive_cte(&name, c)?
            } else {
                let (plan, mut columns) = self.bind_query(&c.query)?;
                rename_columns(&name, &mut columns, &c.alias)?;
                (plan, columns)
            };
            let correlated_at = reads_outer(&plan).then_some(self.outer.len());
            self.ctes.push(BoundCte {
                name,
                plan,
                columns,
                correlated_at,
                self_ref: None,
                refs: 0,
                volatile: self.volatile > calls,
            });
        }
        Ok(())
    }

    /// Binds a CTE that reads itself: `base UNION [ALL] step`, where the
    /// step reads the CTE once, as the rows of the previous round. The
    /// result has the base's column types (PostgreSQL's rule).
    fn bind_recursive_cte(&mut self, name: &str, c: &ast::Cte) -> Result<(Plan, Vec<OutCol>)> {
        let q = &c.query;
        if q.with.is_some()
            || q.order_by.is_some()
            || q.limit_clause.is_some()
            || q.fetch.is_some()
            || !q.locks.is_empty()
        {
            return Err(SqlError::unsupported(format!(
                "WITH, ORDER BY or LIMIT in recursive query \"{name}\""
            )));
        }
        let ast::SetExpr::SetOperation {
            left,
            op: op @ ast::SetOperator::Union,
            set_quantifier,
            right,
        } = q.body.as_ref()
        else {
            return Err(err(
                code::INVALID_RECURSION,
                format!(
                    "recursive query \"{name}\" does not have the form non-recursive-term UNION [ALL] recursive-term"
                ),
            ));
        };
        let all = keeps_all(op, set_quantifier)?;
        if relation_refs(&**left, name) > 0 {
            return Err(err(
                code::INVALID_RECURSION,
                format!(
                    "recursive reference to query \"{name}\" must not appear within its non-recursive term"
                ),
            ));
        }
        let (base, mut columns) = self.bind_set_expr(left)?;
        rename_columns(name, &mut columns, &c.alias)?;
        let id = self.work_tables;
        self.work_tables += 1;
        let mark = self.ctes.len();
        self.ctes.push(BoundCte {
            name: name.to_owned(),
            plan: Plan::WorkTable {
                id,
                name: name.to_owned(),
                columns: columns.iter().map(|c| c.name.clone()).collect(),
                rows: None,
            },
            columns: columns.clone(),
            correlated_at: None,
            self_ref: Some(SelfRef {
                depth: self.outer.len(),
                refs: 0,
            }),
            refs: 0,
            volatile: false,
        });
        let r = self.bind_set_expr(right);
        let refs = self
            .ctes
            .get(mark)
            .and_then(|c| c.self_ref.as_ref())
            .map_or(0, |r| r.refs);
        self.ctes.truncate(mark);
        let (step, step_cols) = r?;
        same_width("UNION", &columns, &step_cols)?;
        let types: Vec<DataType> = columns.iter().map(|c| c.ty).collect();
        for (i, (b, s)) in columns.iter().zip(&step_cols).enumerate() {
            let overall = known(&common_type(
                &[&Ty::Known(b.ty), &Ty::Known(s.ty)],
                "UNION",
            )?)?;
            if overall != b.ty {
                return Err(err(
                    code::DATATYPE_MISMATCH,
                    format!(
                        "recursive query \"{name}\" column {} has type {} in non-recursive term but type {overall} overall",
                        i + 1,
                        b.ty
                    ),
                ));
            }
        }
        let step = cast_columns(step, &step_cols, &[], &types)?;
        if refs == 0 {
            // Not recursive after all (the name was shadowed).
            let plan = Plan::Append {
                inputs: vec![base, step],
            };
            return Ok((distinct_unless(all, plan), columns));
        }
        Ok((
            Plan::RecursiveUnion {
                base: Box::new(base),
                step: Box::new(step),
                id,
                distinct: !all,
            },
            columns,
        ))
    }

    /// Binds one side of a set operation (no ORDER BY of its own).
    /// How often each open recursive CTE has been referred to so far.
    fn self_refs(&self) -> Vec<(String, usize)> {
        self.ctes
            .iter()
            .filter_map(|c| c.self_ref.as_ref().map(|r| (c.name.clone(), r.refs)))
            .collect()
    }

    fn bind_set_expr(&mut self, e: &ast::SetExpr) -> Result<(Plan, Vec<OutCol>)> {
        match e {
            ast::SetExpr::Select(s) => self.bind_select(s, &[], false, None),
            ast::SetExpr::Values(v) => self.bind_values(v),
            ast::SetExpr::Query(q) => self.bind_query(q),
            ast::SetExpr::SetOperation {
                left,
                op,
                set_quantifier,
                right,
            } => {
                let all = keeps_all(op, set_quantifier)?;
                let what = match op {
                    ast::SetOperator::Union => "UNION",
                    ast::SetOperator::Intersect => "INTERSECT",
                    ast::SetOperator::Except => "EXCEPT",
                    other => return Err(SqlError::unsupported(format!("{other}"))),
                };
                let before = self.self_refs();
                let (lp, lc) = self.bind_set_expr(left)?;
                let between = self.self_refs();
                let (rp, rc) = self.bind_set_expr(right)?;
                // A later round could take back rows an earlier one gave.
                let changed = match what {
                    "UNION" => None,
                    "EXCEPT" if !all => changed_ref(&between, &self.self_refs()),
                    "INTERSECT" if !all => None,
                    _ => changed_ref(&before, &self.self_refs()),
                };
                if let Some(name) = changed {
                    return Err(err(
                        code::INVALID_RECURSION,
                        format!(
                            "recursive reference to query \"{name}\" must not appear within {what}"
                        ),
                    ));
                }
                same_width(what, &lc, &rc)?;
                let lu = untyped_columns(left, lc.len());
                let ru = untyped_columns(right, rc.len());
                let ty = |c: &OutCol, untyped: bool| {
                    if untyped {
                        Ty::Unknown
                    } else {
                        Ty::Known(c.ty)
                    }
                };
                let mut types = Vec::new();
                for (i, (l, r)) in lc.iter().zip(&rc).enumerate() {
                    types.push(known(&common_type(&[&ty(l, lu[i]), &ty(r, ru[i])], what)?)?);
                }
                if what != "UNION" || !all {
                    for t in &types {
                        json::comparable(*t, "an equality")?;
                    }
                }
                let columns = lc
                    .iter()
                    .zip(&types)
                    .map(|(c, t)| OutCol {
                        name: c.name.clone(),
                        ty: *t,
                        one_char: false,
                    })
                    .collect();
                let left = cast_columns(lp, &lc, &lu, &types)?;
                let right = cast_columns(rp, &rc, &ru, &types)?;
                if what != "UNION" {
                    let plan = Plan::SetOp {
                        left: Box::new(left),
                        right: Box::new(right),
                        except: what == "EXCEPT",
                        all,
                    };
                    return Ok((plan, columns));
                }
                let plan = Plan::Append {
                    inputs: vec![left, right],
                };
                Ok((distinct_unless(all, plan), columns))
            }
            other => Err(SqlError::unsupported(format!("query {other}"))),
        }
    }

    /// ORDER BY over a UNION: by output column name or position only.
    fn order_set_result(
        &mut self,
        plan: Plan,
        columns: &[OutCol],
        order: &[ast::OrderByExpr],
    ) -> Result<Plan> {
        if order.is_empty() {
            return Ok(plan);
        }
        let mut keys = Vec::new();
        for o in order {
            let (desc, nulls_first) = sort_options(o)?;
            let col = match &o.expr {
                ast::Expr::Value(v) => match &v.value {
                    ast::Value::Number(n, _) => ordinal(n, columns.len(), "ORDER BY")?,
                    _ => return Err(set_order_error()),
                },
                ast::Expr::Identifier(i) => {
                    let name = ident(i);
                    columns.iter().position(|c| c.name == name).ok_or_else(|| {
                        err(
                            code::UNDEFINED_COLUMN,
                            format!("column \"{name}\" does not exist"),
                        )
                    })?
                }
                _ => return Err(set_order_error()),
            };
            json::comparable(columns[col].ty, "an ordering")?;
            keys.push(SortKey {
                expr: Expr::Column(col),
                desc,
                nulls_first,
            });
        }
        Ok(Plan::Sort {
            input: Box::new(plan),
            keys,
            top: None,
        })
    }

    // ---- SELECT ----

    fn bind_query(&mut self, q: &ast::Query) -> Result<(Plan, Vec<OutCol>)> {
        let visible = self.ctes.len();
        let r = self.bind_query_body(q);
        self.ctes.truncate(visible);
        r
    }

    fn bind_query_body(&mut self, q: &ast::Query) -> Result<(Plan, Vec<OutCol>)> {
        // Only for this query's own select list, not for its CTEs.
        let top = std::mem::take(&mut self.top);
        if q.fetch.is_some() || q.for_clause.is_some() || !q.pipe_operators.is_empty() {
            return Err(SqlError::unsupported(format!("query {q}")));
        }
        let lock = match q.locks.as_slice() {
            [] => None,
            [l] if l.lock_type == ast::LockType::Update => {
                let not_with = match q.body.as_ref() {
                    ast::SetExpr::Select(_) => None,
                    ast::SetExpr::SetOperation { .. } => {
                        Some("is not allowed with UNION/INTERSECT/EXCEPT")
                    }
                    ast::SetExpr::Values(_) => Some("cannot be applied to VALUES"),
                    _ => Some("is not supported here"),
                };
                if let Some(w) = not_with {
                    return Err(err(code::FEATURE_NOT_SUPPORTED, format!("FOR UPDATE {w}")));
                }
                Some(l)
            }
            [l, ..] => return Err(SqlError::unsupported(l.to_string())),
        };
        if let Some(w) = &q.with {
            self.bind_with(w)?;
        }
        let order: &[ast::OrderByExpr] = match &q.order_by {
            None => &[],
            Some(ast::OrderBy {
                kind: ast::OrderByKind::Expressions(e),
                interpolate: None,
            }) => e,
            Some(o) => return Err(SqlError::unsupported(format!("{o}"))),
        };
        let (limit, offset) = self.bind_limit(q.limit_clause.as_ref())?;
        let (mut plan, columns) = match q.body.as_ref() {
            ast::SetExpr::Select(s) => self.bind_select(s, order, top, lock)?,
            ast::SetExpr::Values(v) => {
                if !order.is_empty() {
                    return Err(SqlError::unsupported("ORDER BY on VALUES"));
                }
                self.bind_values(v)?
            }
            ast::SetExpr::Query(inner) if order.is_empty() => self.bind_query(inner)?,
            body @ ast::SetExpr::SetOperation { .. } => {
                let (plan, columns) = self.bind_set_expr(body)?;
                (self.order_set_result(plan, &columns, order)?, columns)
            }
            other => return Err(SqlError::unsupported(format!("query {other}"))),
        };
        if limit.is_some() || offset > 0 {
            plan = Plan::Limit {
                input: Box::new(plan),
                limit,
                offset,
            };
        }
        Ok((plan, columns))
    }

    fn bind_limit(&mut self, l: Option<&ast::LimitClause>) -> Result<(Option<u64>, u64)> {
        let Some(l) = l else {
            return Ok((None, 0));
        };
        let (limit, offset) = match l {
            ast::LimitClause::LimitOffset {
                limit,
                offset,
                limit_by,
            } if limit_by.is_empty() => (limit.as_ref(), offset.as_ref().map(|o| &o.value)),
            other => return Err(SqlError::unsupported(format!("{other}"))),
        };
        let eval = |b: &mut Self, e: Option<&ast::Expr>, what: &str| -> Result<Option<u64>> {
            let Some(e) = e else { return Ok(None) };
            let be = b.bind_expr(e, &Scope::default(), Clause::Limit)?;
            let mut x = coerce(be, DataType::Int8, Coercion::Assignment)?;
            if let Expr::Cast { arg, to, .. } = &x
                && let Expr::Param(i) = **arg
            {
                b.param_oids.push((i, to.oid()));
            }
            if let Some((_, values)) = b.params {
                let mut has_param = false;
                x.walk(&mut |e| has_param |= matches!(e, Expr::Param(_) | Expr::TxnStart));
                if has_param {
                    // The plan holds the count itself.
                    b.reusable = false;
                    x = params::instantiate_expr(&x, values, b.txn.start_time())?;
                }
            }
            match x.eval(&[])? {
                Value::Null => Ok(None),
                Value::Int8(n) if n < 0 => Err(err(
                    if what == "LIMIT" { "2201W" } else { "2201X" },
                    format!("{what} must not be negative"),
                )),
                Value::Int8(n) => Ok(Some(n as u64)),
                _ => Err(SqlError::internal("limit value")),
            }
        };
        let lim = eval(self, limit, "LIMIT")?;
        let off = eval(self, offset, "OFFSET")?.unwrap_or(0);
        Ok((lim, off))
    }

    fn bind_values(&mut self, v: &ast::Values) -> Result<(Plan, Vec<OutCol>)> {
        let width = v.rows.first().map_or(0, |r| r.len());
        let mut rows: Vec<Vec<BExpr>> = Vec::new();
        for r in &v.rows {
            if r.len() != width {
                return Err(err(
                    code::SYNTAX_ERROR,
                    "VALUES lists must all be the same length",
                ));
            }
            rows.push(
                r.iter()
                    .map(|e| {
                        let b = self.bind_expr(e, &Scope::default(), Clause::Values)?;
                        self.as_column(b)
                    })
                    .collect::<Result<_>>()?,
            );
        }
        let mut columns = Vec::new();
        let mut out: Vec<Vec<Expr>> = vec![Vec::new(); rows.len()];
        for c in 0..width {
            let tys: Vec<&Ty> = rows.iter().map(|r| &r[c].ty).collect();
            let ty = known(&common_type(&tys, "VALUES")?)?;
            for (i, r) in rows.iter().enumerate() {
                out[i].push(coerce(r[c].clone(), ty, Coercion::Implicit)?);
            }
            columns.push(OutCol {
                name: format!("column{}", c + 1),
                ty,
                one_char: false,
            });
        }
        Ok((Plan::Values { rows: out, width }, columns))
    }

    fn expand_items(
        &mut self,
        list: &[ast::SelectItem],
        scope: &Scope,
        clause: Clause,
        top: bool,
    ) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        let col_item = |c: &ScopeCol| Item {
            expr: BExpr::known(c.expr.clone(), c.ty),
            name: c.name.clone(),
            ast: None,
            signal: false,
        };
        for p in list {
            if top {
                let (e, name) = match p {
                    ast::SelectItem::UnnamedExpr(e) => (Some(e), column_name(e)),
                    ast::SelectItem::ExprWithAlias { expr, alias } => (Some(expr), ident(alias)),
                    _ => (None, String::new()),
                };
                if let Some((terminate, arg)) = e.and_then(signal_call) {
                    self.signals.push(Signal {
                        column: items.len(),
                        terminate,
                    });
                    items.push(Item {
                        expr: self.bind_pid(arg, scope)?,
                        name,
                        ast: None,
                        signal: true,
                    });
                    continue;
                }
            }
            match p {
                ast::SelectItem::UnnamedExpr(e) => items.push(Item {
                    expr: self.bind_expr(e, scope, clause)?,
                    name: column_name(e),
                    ast: Some(e.clone()),
                    signal: false,
                }),
                ast::SelectItem::ExprWithAlias { expr, alias } => items.push(Item {
                    expr: self.bind_expr(expr, scope, clause)?,
                    name: ident(alias),
                    ast: Some(expr.clone()),
                    signal: false,
                }),
                ast::SelectItem::Wildcard(o) if wildcard_plain(o) => {
                    if scope.cols.is_empty() {
                        return Err(err(
                            code::SYNTAX_ERROR,
                            "SELECT * with no tables specified is not valid",
                        ));
                    }
                    self.reads_target |= self.outer.is_empty();
                    self.record_star(p, scope.cols.iter().filter(|c| !c.merged));
                    items.extend(scope.cols.iter().filter(|c| !c.merged).map(col_item));
                }
                ast::SelectItem::QualifiedWildcard(
                    ast::SelectItemQualifiedWildcardKind::ObjectName(n),
                    o,
                ) if wildcard_plain(o) => {
                    let t = object_name(n)?;
                    let mut any = false;
                    for c in &scope.cols {
                        if c.table == t {
                            any = true;
                            self.reads_target |= self.outer.is_empty();
                            items.push(col_item(c));
                        }
                    }
                    self.record_star(p, scope.cols.iter().filter(|c| c.table == t));
                    if !any {
                        return Err(err(
                            code::UNDEFINED_TABLE,
                            format!("missing FROM-clause entry for table \"{t}\""),
                        ));
                    }
                }
                other => return Err(SqlError::unsupported(format!("select item {other}"))),
            }
        }
        Ok(items)
    }

    fn record_star<'c>(
        &mut self,
        item: &ast::SelectItem,
        columns: impl Iterator<Item = &'c ScopeCol>,
    ) {
        if let Some(r) = &mut self.recording {
            let columns = columns
                .map(|c| {
                    ast::SelectItem::UnnamedExpr(if c.table.is_empty() {
                        ast::Expr::Identifier(quoted(&c.name))
                    } else {
                        ast::Expr::CompoundIdentifier(vec![quoted(&c.table), quoted(&c.name)])
                    })
                })
                .collect();
            r.stars.insert(std::ptr::from_ref(item) as usize, columns);
        }
    }

    /// Binds the query of a view to be created. Returns it with every `*`
    /// written out (columns added to a table later are not the view's), its
    /// columns, and the oids of the relations it names.
    pub(super) fn bind_view_query(
        &mut self,
        q: &ast::Query,
    ) -> Result<(ast::Query, Vec<OutCol>, Vec<u32>)> {
        let _stored = zone::read_stored();
        let mut q = q.clone();
        self.recording = Some(Recording::default());
        let r = self.bind_query(&q);
        let recorded = self.recording.take().unwrap_or_default();
        let (_, columns) = r?;
        let _ = ast::VisitMut::visit(&mut q, &mut WriteStars(recorded.stars));
        Ok((q, columns, recorded.uses.into_iter().collect()))
    }

    /// Binds the query the view `v` stands for, checking that it still has
    /// the view's columns.
    pub(super) fn bind_view(&mut self, v: &RelationInfo) -> Result<(Plan, Vec<OutCol>)> {
        if self.views.iter().any(|(oid, _)| *oid == v.oid) {
            return Err(err(
                code::INVALID_OBJECT_DEFINITION,
                format!(
                    "infinite recursion detected in rules for relation \"{}\"",
                    v.name
                ),
            ));
        }
        let owner = match self.env {
            Some(_) => Some(Actor::of(self.cat, self.txn, v.owner)?),
            None => None,
        };
        let q = super::view::stored_query(v)?;
        self.views.push((v.oid, owner));
        // Nothing around the view is visible in it.
        let ctes = std::mem::take(&mut self.ctes);
        let outer = std::mem::take(&mut self.outer);
        let aggs = std::mem::take(&mut self.aggs);
        let windows = std::mem::take(&mut self.windows);
        let sets = std::mem::take(&mut self.sets);
        let in_agg = std::mem::take(&mut self.in_agg);
        let top = std::mem::take(&mut self.top);
        let recording = self.recording.take();
        let reads_target = self.reads_target;
        let stored = zone::read_stored();
        let r = self.bind_query(&q);
        drop(stored);
        self.reads_target = reads_target;
        self.recording = recording;
        self.top = top;
        self.in_agg = in_agg;
        self.windows = windows;
        self.sets = sets;
        self.aggs = aggs;
        self.outer = outer;
        self.ctes = ctes;
        self.views.pop();
        let (plan, mut columns) = r?;
        if columns.len() != v.columns.len()
            || columns.iter().zip(&v.columns).any(|(a, b)| a.ty != b.ty)
        {
            return Err(err(
                code::DATATYPE_MISMATCH,
                format!("the columns of view \"{}\" would change", v.name),
            ));
        }
        for (c, stored) in columns.iter_mut().zip(&v.columns) {
            c.name.clone_from(&stored.name);
        }
        Ok((plan, columns))
    }

    /// The argument of a signalling function, as bigint.
    fn bind_pid(&mut self, arg: &ast::Expr, scope: &Scope) -> Result<BExpr> {
        let b = self.bind_expr(arg, scope, Clause::Select)?;
        if !matches!(
            b.ty,
            Ty::Unknown | Ty::Known(DataType::Int2 | DataType::Int4 | DataType::Int8)
        ) {
            return Err(err(
                code::UNDEFINED_FUNCTION,
                format!(
                    "pg_cancel_backend() and pg_terminate_backend() take an integer, not {}",
                    b.ty.name()
                ),
            ));
        }
        Ok(BExpr::known(
            coerce(b, DataType::Int8, Coercion::Implicit)?,
            DataType::Int8,
        ))
    }

    /// The table FOR UPDATE locks: the only one in FROM (`plan`, before
    /// WHERE), which `scope` shows.
    fn lock_target(
        &mut self,
        l: &ast::LockClause,
        plan: &Plan,
        scope: &Scope,
    ) -> Result<LockTarget> {
        let Plan::Scan { table, .. } = plan else {
            return Err(SqlError::unsupported(
                "FOR UPDATE on anything but a single table",
            ));
        };
        if let Some(of) = &l.of {
            let n = object_name(of)?;
            if scope.cols.first().is_none_or(|c| c.table != n) {
                return Err(err(
                    code::UNDEFINED_TABLE,
                    format!("relation \"{n}\" in FOR UPDATE clause not found in FROM clause"),
                ));
            }
        }
        if table.oid < FIRST_USER_OID {
            return Err(SqlError::unsupported("FOR UPDATE on a system table"));
        }
        self.require(table, Privileges::UPDATE)?;
        self.txn
            .lock_relation(RelFileId(table.oid), LockMode::RowShare)?;
        let mut indexes = self.cat.indexes_of(self.txn, table.oid)?;
        if super::writer::row_lock_index(table, indexes.iter()).is_none() {
            return Err(SqlError::unsupported(
                "FOR UPDATE on a table without a primary key or a unique index on NOT NULL columns",
            ));
        }
        indexes.retain(|i| i.unique && i.predicate.is_none());
        Ok(LockTarget {
            table: table.clone(),
            indexes,
            filter: None,
            wait: match l.nonblock {
                None => RowWait::Wait,
                Some(ast::NonBlock::Nowait) => RowWait::Fail,
                Some(ast::NonBlock::SkipLocked) => RowWait::Skip,
            },
        })
    }

    fn bind_select(
        &mut self,
        s: &ast::Select,
        order: &[ast::OrderByExpr],
        top: bool,
        lock: Option<&ast::LockClause>,
    ) -> Result<(Plan, Vec<OutCol>)> {
        if s.top.is_some()
            || s.into.is_some()
            || !s.lateral_views.is_empty()
            || s.prewhere.is_some()
            || !s.cluster_by.is_empty()
            || !s.distribute_by.is_empty()
            || !s.sort_by.is_empty()
            || s.qualify.is_some()
            || !s.connect_by.is_empty()
        {
            return Err(SqlError::unsupported(format!("query {s}")));
        }
        let calls = self.volatile;
        let distinct = match &s.distinct {
            None | Some(ast::Distinct::All) => false,
            Some(ast::Distinct::Distinct) => true,
            Some(other) => return Err(SqlError::unsupported(format!("{other}"))),
        };
        let (mut plan, scope) = self.bind_from(&s.from)?;
        let mut target = None;
        if let Some(l) = lock {
            target = Some(self.lock_target(l, &plan, &scope)?);
            plan = Plan::TidScan {
                input: Box::new(plan),
            };
        }
        if let Some(w) = &s.selection {
            let pred = self.bind_bool(w, &scope, Clause::Where)?;
            if let Some(t) = &mut target {
                t.filter = Some(pred.clone());
            }
            plan = Plan::Filter {
                input: Box::new(plan),
                pred,
            };
        }

        self.aggs.clear();
        self.windows = window::Windows::default();
        self.sets.clear();
        self.bind_named_windows(&s.named_window, &scope)?;
        if selects_no_rows(&s.projection) {
            plan = Plan::Filter {
                input: Box::new(plan),
                pred: Expr::Const(Value::Bool(false)),
            };
        }
        let mut items = self.expand_items(&s.projection, &scope, Clause::Select, top)?;
        for i in &mut items {
            i.expr = self.as_column(i.expr.clone())?;
        }
        if distinct {
            for i in &items {
                json::comparable(known(&i.expr.ty)?, "an equality")?;
            }
        }
        if distinct && items.iter().any(|it| it.signal) {
            return Err(SqlError::unsupported(
                "SELECT DISTINCT with a function that signals sessions",
            ));
        }

        // GROUP BY: input columns first, then output names and ordinals.
        let group_asts: &[ast::Expr] = match &s.group_by {
            ast::GroupByExpr::Expressions(e, m) if m.is_empty() => e,
            other => return Err(SqlError::unsupported(format!("{other}"))),
        };
        let mut groups: Vec<Expr> = Vec::new();
        for g in group_asts {
            let e = match self.output_ref(g, &items, &scope)? {
                Some(i) if items[i].signal => return Err(signal_place()),
                Some(i) => {
                    let ast = items[i].ast.clone().ok_or_else(|| {
                        SqlError::internal("GROUP BY reference to a wildcard column")
                    });
                    match ast {
                        Ok(a) => self.bind_expr(&a, &scope, Clause::GroupBy)?,
                        Err(_) => items[i].expr.clone(),
                    }
                }
                None => self.bind_expr(g, &scope, Clause::GroupBy)?,
            };
            json::comparable(known(&e.ty)?, "an equality")?;
            let e = e.expr;
            if !groups.contains(&e) {
                groups.push(e);
            }
        }

        let having = match &s.having {
            Some(h) => Some(self.bind_bool(h, &scope, Clause::Having)?),
            None => None,
        };

        // ORDER BY: output column (ordinal or name) or an input expression.
        enum Key {
            Out(usize),
            Expr(Expr),
        }
        let mut keys = Vec::new();
        for o in order {
            let (desc, nulls_first) = sort_options(o)?;
            let key = match self.order_ref(&o.expr, &items)? {
                Some(i) if items[i].signal => return Err(signal_place()),
                Some(i) => {
                    json::comparable(known(&items[i].expr.ty)?, "an ordering")?;
                    Key::Out(i)
                }
                None => {
                    let b = self.bind_expr(&o.expr, &scope, Clause::Select)?;
                    json::comparable(known(&b.ty)?, "an ordering")?;
                    Key::Expr(b.expr)
                }
            };
            keys.push((key, desc, nulls_first));
        }

        let aggregated = !groups.is_empty() || !self.aggs.is_empty() || having.is_some();
        if lock.is_some() {
            let with = if distinct {
                "DISTINCT clause"
            } else if !groups.is_empty() {
                "GROUP BY clause"
            } else if having.is_some() {
                "HAVING clause"
            } else if aggregated {
                "aggregate functions"
            } else if !self.windows.is_empty() {
                "window functions"
            } else if !self.sets.is_empty() {
                "set-returning functions in the target list"
            } else {
                ""
            };
            if !with.is_empty() {
                return Err(err(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("FOR UPDATE is not allowed with {with}"),
                ));
            }
        }
        let mut columns = Vec::new();
        let mut exprs = Vec::new();
        for it in &items {
            let ty = match &it.expr.ty {
                Ty::Unknown => {
                    // Output literals resolve to text.
                    DataType::Text
                }
                t => known(t)?,
            };
            let mut e = match &it.expr.ty {
                Ty::Unknown => coerce(it.expr.clone(), DataType::Text, Coercion::Implicit)?,
                _ => it.expr.expr.clone(),
            };
            if aggregated {
                e = self.finish_agg(&e, &groups, &scope)?;
            }
            let one_char = (scope.cols.iter()).any(|c| c.one_char && c.expr == e) && !aggregated;
            exprs.push(e);
            columns.push(OutCol {
                name: it.name.clone(),
                ty: if it.signal { DataType::Bool } else { ty },
                one_char,
            });
        }
        let visible = exprs.len();
        let mut sort_keys = Vec::new();
        for (k, desc, nulls_first) in keys {
            let col = match k {
                Key::Out(i) => i,
                Key::Expr(e) => {
                    let e = if aggregated {
                        self.finish_agg(&e, &groups, &scope)?
                    } else {
                        e
                    };
                    match exprs.iter().position(|x| *x == e) {
                        Some(i) => i,
                        None => {
                            if distinct {
                                return Err(err(
                                    code::INVALID_COLUMN_REFERENCE,
                                    "for SELECT DISTINCT, ORDER BY expressions must appear in select list",
                                ));
                            }
                            exprs.push(e);
                            exprs.len() - 1
                        }
                    }
                }
            };
            sort_keys.push(SortKey {
                expr: Expr::Column(col),
                desc,
                nulls_first,
            });
        }

        if aggregated {
            let having = match having {
                Some(h) => Some(self.finish_agg(&h, &groups, &scope)?),
                None => None,
            };
            plan = Plan::Aggregate {
                input: Box::new(plan),
                group_by: groups.clone(),
                aggs: std::mem::take(&mut self.aggs),
            };
            if let Some(pred) = having {
                plan = Plan::Filter {
                    input: Box::new(plan),
                    pred,
                };
            }
        }
        let mut window_columns = Vec::new();
        if !self.windows.is_empty() {
            let (p, columns) = self.window_plan(plan, |b, e| {
                if aggregated {
                    b.finish_agg(e, &groups, &scope)
                } else {
                    Ok(e.clone())
                }
            })?;
            plan = p;
            for e in &mut exprs {
                *e = window::place(e, &columns);
            }
            window_columns = columns;
        }
        plan = self.set_plan(plan, &mut exprs, |b, e| {
            let e = if aggregated {
                b.finish_agg(e, &groups, &scope)?
            } else {
                e.clone()
            };
            Ok(window::place(&e, &window_columns))
        })?;
        let hidden = exprs.len() > visible;
        let shown = target.is_some().then(|| exprs[..visible].to_vec());
        if let Some(t) = &target {
            exprs.push(Expr::Column(t.table.columns.len())); // the TID
        }
        // Volatile results are computed after the sort, in its order
        // (PostgreSQL's make_sort_input_target).
        if self.volatile > calls && !distinct && target.is_none() && !sort_keys.is_empty() {
            let keys: Vec<SortKey> = sort_keys
                .iter()
                .map(|k| SortKey {
                    expr: super::planner::inline(&k.expr, &exprs),
                    ..k.clone()
                })
                .collect();
            if !keys.iter().any(|k| k.expr.is_volatile()) {
                plan = Plan::Sort {
                    input: Box::new(plan),
                    keys,
                    top: None,
                };
                sort_keys.clear();
            }
        }
        plan = Plan::Project {
            input: Box::new(plan),
            exprs,
        };
        if distinct {
            plan = Plan::Distinct {
                input: Box::new(plan),
            };
        }
        if !sort_keys.is_empty() {
            plan = Plan::Sort {
                input: Box::new(plan),
                keys: sort_keys,
                top: None,
            };
        }
        if let (Some(t), Some(exprs)) = (target, shown) {
            // Above the sort and below LIMIT, as in PostgreSQL: only rows
            // that are returned get locked.
            plan = Plan::LockRows {
                input: Box::new(plan),
                table: t.table,
                indexes: t.indexes,
                filter: t.filter,
                exprs,
                wait: t.wait,
            };
        } else if hidden {
            plan = Plan::Project {
                input: Box::new(plan),
                exprs: (0..visible).map(Expr::Column).collect(),
            };
        }
        Ok((plan, columns))
    }

    /// For GROUP BY: an output column referenced by ordinal, or by name
    /// when no input column has that name.
    fn output_ref(&self, e: &ast::Expr, items: &[Item], scope: &Scope) -> Result<Option<usize>> {
        match e {
            ast::Expr::Value(v) => match &v.value {
                ast::Value::Number(n, _) => ordinal(n, items.len(), "GROUP BY").map(Some),
                _ => Ok(None),
            },
            ast::Expr::Identifier(i) => {
                let name = ident(i);
                if scope.cols.iter().any(|c| c.name == name && !c.merged) {
                    return Ok(None);
                }
                Ok(items.iter().position(|it| it.name == name))
            }
            _ => Ok(None),
        }
    }

    /// For ORDER BY: an output column referenced by ordinal or by name
    /// (output names take precedence over input columns).
    fn order_ref(&self, e: &ast::Expr, items: &[Item]) -> Result<Option<usize>> {
        match e {
            ast::Expr::Value(v) => match &v.value {
                ast::Value::Number(n, _) => ordinal(n, items.len(), "ORDER BY").map(Some),
                _ => Ok(None),
            },
            ast::Expr::Identifier(i) => {
                let name = ident(i);
                let hits: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter(|(_, it)| it.name == name)
                    .map(|(k, _)| k)
                    .collect();
                match hits.as_slice() {
                    [] => Ok(None),
                    [k] => Ok(Some(*k)),
                    [first, rest @ ..] => {
                        // Duplicates referring to the same expression are fine.
                        if rest
                            .iter()
                            .all(|k| items[*k].expr.expr == items[*first].expr.expr)
                        {
                            Ok(Some(*first))
                        } else {
                            Err(err(
                                code::AMBIGUOUS_COLUMN,
                                format!("ORDER BY \"{name}\" is ambiguous"),
                            ))
                        }
                    }
                }
            }
            _ => Ok(None),
        }
    }

    /// Rewrites an expression over the input row into one over the
    /// aggregation output (group values, then aggregates).
    fn finish_agg(&self, e: &Expr, groups: &[Expr], scope: &Scope) -> Result<Expr> {
        if let Some(i) = groups.iter().position(|g| g == e) {
            return Ok(Expr::Column(i));
        }
        match e {
            Expr::Column(c) if *c >= WIN_MARK => Ok(e.clone()),
            Expr::Column(c) if *c >= AGG_MARK => Ok(Expr::Column(groups.len() + c - AGG_MARK)),
            Expr::Column(_) => {
                let col = scope
                    .cols
                    .iter()
                    .find(|s| s.expr == *e && !s.table.is_empty())
                    .ok_or_else(|| SqlError::internal("column outside the scope"))?;
                Err(err(
                    code::GROUPING_ERROR,
                    format!(
                        "column \"{}.{}\" must appear in the GROUP BY clause or be used in an aggregate function",
                        col.table, col.name
                    ),
                ))
            }
            other => other.rebuild(&mut |c| self.finish_agg(c, groups, scope)),
        }
    }

    // ---- DML ----

    fn bind_insert(&mut self, i: &ast::Insert) -> Result<Bound> {
        if i.or.is_some()
            || i.ignore
            || i.overwrite
            || !i.assignments.is_empty()
            || i.partitioned.is_some()
            || !i.after_columns.is_empty()
            || i.by_name
        {
            return Err(SqlError::unsupported(format!("statement {i}")));
        }
        let ast::TableObject::TableName(name) = &i.table else {
            return Err(SqlError::unsupported(format!("statement {i}")));
        };
        let table = self.open_target(name, Privileges::INSERT)?;
        let implicit_targets = i.columns.is_empty();
        let names = i
            .columns
            .iter()
            .map(object_name)
            .collect::<Result<Vec<_>>>()?;
        let mut targets = target_columns(&table, &names)?;
        let defaults = self.defaults(&table)?;
        let rules = self.table_rules(&table)?;
        let label = i
            .table_alias
            .as_ref()
            .map_or(table.name.clone(), |a| ident(&a.alias));
        let scope = Self::table_scope(&table, &label);
        self.reads_target = false;
        let conflict = match &i.on {
            None => None,
            Some(ast::OnInsert::OnConflict(c)) => Some(self.bind_conflict(&table, c, &scope)?),
            Some(_) => return Err(SqlError::unsupported(format!("statement {i}"))),
        };
        let returning = self.bind_returning(&i.returning, &scope)?;
        if self.reads_target {
            self.require(&table, Privileges::SELECT)?;
        }
        let Some(src) = &i.source else {
            // INSERT ... DEFAULT VALUES
            return Ok(Bound::Insert {
                source: Plan::Values {
                    rows: vec![defaults],
                    width: table.columns.len(),
                },
                table,
                rules,
                conflict,
                returning,
            });
        };
        // Without a column list, a shorter row fills the leading columns.
        if implicit_targets {
            let width = match src.body.as_ref() {
                ast::SetExpr::Values(v) => v.rows.first().map_or(0, |r| r.len()),
                ast::SetExpr::Select(sel)
                    if !sel.projection.iter().any(|p| {
                        matches!(
                            p,
                            ast::SelectItem::Wildcard(_) | ast::SelectItem::QualifiedWildcard(..)
                        )
                    }) =>
                {
                    sel.projection.len()
                }
                _ => targets.len(),
            };
            targets.truncate(width.max(1).min(targets.len()));
        }
        let check_width = |n: usize| -> Result<()> {
            if n > targets.len() {
                Err(err(
                    code::SYNTAX_ERROR,
                    "INSERT has more expressions than target columns",
                ))
            } else if n < targets.len() {
                Err(err(
                    code::SYNTAX_ERROR,
                    "INSERT has more target columns than expressions",
                ))
            } else {
                Ok(())
            }
        };
        let assign = |b: BExpr, col: usize| -> Result<Expr> {
            let c = &table.columns[col];
            let found = b.ty.name();
            coerce(b, c.ty, Coercion::Assignment).map_err(|e| {
                if e.code == code::DATATYPE_MISMATCH {
                    err(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "column \"{}\" is of type {} but expression is of type {found}",
                            c.name, c.ty
                        ),
                    )
                } else {
                    e
                }
            })
        };
        // What becomes of a value given for column `col`: kept, or replaced
        // by the default.
        let keeps = |col: usize| -> Result<bool> {
            let c = &table.columns[col];
            match (c.identity, i.overriding) {
                (Some(_), Some(ast::InsertOverriding::User)) => Ok(false),
                (Some(Identity::Always), None) => Err(err(
                    code::GENERATED_ALWAYS,
                    format!(
                        "cannot insert a non-DEFAULT value into column \"{}\"",
                        c.name
                    ),
                )),
                _ => Ok(true),
            }
        };
        let full_row = |vals: Vec<Expr>| -> Vec<Expr> {
            let mut row = defaults.clone();
            for (v, &col) in vals.into_iter().zip(&targets) {
                row[col] = v;
            }
            row
        };
        let simple_values = match src.body.as_ref() {
            ast::SetExpr::Values(v)
                if src.order_by.is_none() && src.limit_clause.is_none() && src.with.is_none() =>
            {
                Some(v)
            }
            _ => None,
        };
        let source = if let Some(v) = simple_values {
            // VALUES rows are coerced straight to the target columns.
            let mut rows = Vec::new();
            for r in &v.rows {
                check_width(r.len())?;
                let mut vals = Vec::new();
                for (e, &col) in r.iter().zip(&targets) {
                    if is_default_keyword(e) {
                        vals.push(defaults[col].clone());
                        continue;
                    }
                    let b = self.bind_expr(e, &Scope::default(), Clause::Values)?;
                    let v = assign(b, col)?;
                    vals.push(if keeps(col)? {
                        v
                    } else {
                        defaults[col].clone()
                    });
                }
                rows.push(full_row(vals));
            }
            Plan::Values {
                rows,
                width: table.columns.len(),
            }
        } else {
            let (plan, cols) = self.bind_query(src)?;
            check_width(cols.len())?;
            let vals = cols
                .iter()
                .enumerate()
                .zip(&targets)
                .map(|((k, c), &col)| {
                    if !keeps(col)? {
                        return Ok(defaults[col].clone());
                    }
                    assign(BExpr::known(Expr::Column(k), c.ty), col)
                })
                .collect::<Result<Vec<_>>>()?;
            Plan::Project {
                input: Box::new(plan),
                exprs: full_row(vals),
            }
        };
        Ok(Bound::Insert {
            table,
            source,
            rules,
            conflict,
            returning,
        })
    }

    /// The table COPY FROM fills, locked as INSERT locks it, and the
    /// columns `columns` name (all if empty).
    pub fn copy_target(
        &mut self,
        name: &ast::ObjectName,
        columns: &[ast::Ident],
    ) -> Result<CopyTarget> {
        let table = self.open_target(name, Privileges::INSERT)?;
        let names: Vec<String> = columns.iter().map(ident).collect();
        Ok(CopyTarget {
            targets: target_columns(&table, &names)?,
            defaults: self.defaults(&table)?,
            rules: self.table_rules(&table)?,
            table,
        })
    }

    /// The DEFAULT expression of each column of `table` (NULL if none).
    fn defaults(&mut self, table: &RelationInfo) -> Result<Vec<Expr>> {
        table
            .columns
            .iter()
            .map(|c| match &c.default {
                Some(text) => self.bind_default(c, &parse_expr(text)?),
                None => Ok(Expr::Const(Value::Null)),
            })
            .collect()
    }

    /// NOT NULL columns, bound CHECK constraints, and foreign keys of
    /// `table` (locking the other tables of its foreign keys).
    pub fn table_rules(&mut self, table: &RelationInfo) -> Result<Rules> {
        let mut checks = Vec::new();
        for c in self.cat.constraints_of(self.txn, table.oid)? {
            if let Some(text) = &c.check {
                let e = self.bind_check(&table.name, &table.columns, &parse_expr(text)?)?;
                checks.push((c.name, e));
            }
        }
        checks.sort_by(|a, b| a.0.cmp(&b.0));
        let (fk_out, fk_in) = super::ri::foreign_keys(self.cat, self.txn, table)?;
        Ok(Rules {
            fk_out,
            fk_in,
            not_null: (0..table.columns.len())
                .filter(|&i| table.columns[i].not_null)
                .collect(),
            checks,
        })
    }

    /// Binds a CHECK expression over the columns of a table.
    pub fn bind_check(&mut self, table: &str, columns: &[Column], e: &ast::Expr) -> Result<Expr> {
        let _stored = zone::read_stored();
        let scope = scope_of(table, columns.iter().map(|c| (c.name.clone(), c.ty)));
        let b = self.bind_expr(e, &scope, Clause::Check)?;
        to_bool(b, "CHECK")
    }

    /// Binds the condition of a partial index of `table`, which may depend
    /// on nothing but the row.
    pub fn bind_index_predicate(&mut self, table: &RelationInfo, e: &ast::Expr) -> Result<Expr> {
        let columns = table.columns.iter().map(|c| (c.name.clone(), c.ty));
        let scope = scope_of(&table.name, columns);
        let (reusable, volatile) = (self.reusable, self.volatile);
        self.reusable = true;
        let b = self.bind_expr(e, &scope, Clause::IndexPredicate);
        let fixed = self.reusable && self.volatile == volatile;
        self.reusable = reusable;
        let e = to_bool(b?, "WHERE")?;
        let types: Vec<DataType> = table.columns.iter().map(|c| c.ty).collect();
        let mut varies = false;
        e.walk(&mut |e| varies |= *e == Expr::TxnStart || depends_on_zone(e, &types));
        if !fixed || varies {
            return Err(err(
                code::INVALID_OBJECT_DEFINITION,
                "functions in index predicate must be marked IMMUTABLE",
            ));
        }
        Ok(e)
    }

    /// Binds a DEFAULT expression for column `col` (no column references).
    pub fn bind_default(&mut self, col: &Column, e: &ast::Expr) -> Result<Expr> {
        let _stored = zone::read_stored();
        // An identity column's sequence is part of the table.
        self.trusted = col.identity.is_some();
        let b = self.bind_expr(e, &Scope::default(), Clause::Default);
        self.trusted = false;
        let b = b.map_err(|e| {
            if e.code == code::UNDEFINED_COLUMN {
                err(
                    code::INVALID_COLUMN_REFERENCE,
                    "cannot use column reference in DEFAULT expression",
                )
            } else {
                e
            }
        })?;
        let found = b.ty.name();
        coerce(b, col.ty, Coercion::Assignment).map_err(|e| {
            if e.code == code::DATATYPE_MISMATCH {
                err(
                    code::DATATYPE_MISMATCH,
                    format!(
                        "column \"{}\" is of type {} but default expression is of type {found}",
                        col.name, col.ty
                    ),
                )
            } else {
                e
            }
        })
    }

    /// Binds the value `ty` takes from the rows of `table` when it becomes
    /// the type of column `i`: that of `using`, else of the column.
    pub fn bind_transform(
        &mut self,
        table: &RelationInfo,
        i: usize,
        ty: DataType,
        using: Option<&ast::Expr>,
    ) -> Result<Expr> {
        let c = &table.columns[i];
        let b = match using {
            Some(e) => {
                self.bind_expr(e, &Self::table_scope(table, &table.name), Clause::Transform)?
            }
            None => BExpr::known(Expr::Column(i), c.ty),
        };
        coerce(b, ty, Coercion::Assignment).map_err(|e| {
            cannot_convert(
                e,
                ty,
                &match using {
                    Some(_) => format!("result of USING clause for column \"{}\"", c.name),
                    None => format!("column \"{}\"", c.name),
                },
            )
        })
    }

    /// The text of `c`'s DEFAULT once its type is `ty`.
    pub fn convert_default(&mut self, c: &Column, ty: DataType) -> Result<Option<String>> {
        let Some(text) = &c.default else {
            return Ok(None);
        };
        let _stored = zone::read_stored();
        self.trusted = c.identity.is_some();
        let b = self.bind_expr(&parse_expr(text)?, &Scope::default(), Clause::Default);
        self.trusted = false;
        let b = b?;
        // An untyped literal is a value of the old type.
        let untyped = matches!(b.ty, Ty::Unknown);
        let b = match untyped {
            true => BExpr::known(coerce(b, c.ty, Coercion::Assignment)?, c.ty),
            false => b,
        };
        let new = coerce(b, ty, Coercion::Assignment)
            .map_err(|e| cannot_convert(e, ty, &format!("default for column \"{}\"", c.name)))?;
        let column = Column { ty, ..c.clone() };
        let same = !untyped
            || self
                .bind_default(&column, &parse_expr(text)?)
                .is_ok_and(|e| e == new);
        Ok(Some(match same {
            true => text.clone(),
            false => format!("CAST({text} AS {})", c.ty),
        }))
    }

    fn table_scope(table: &RelationInfo, label: &str) -> Scope {
        scope_of(label, table.columns.iter().map(|c| (c.name.clone(), c.ty)))
    }

    /// RETURNING over the target table's row.
    fn bind_returning(
        &mut self,
        list: &Option<Vec<ast::SelectItem>>,
        scope: &Scope,
    ) -> Result<Option<Returning>> {
        let Some(list) = list else {
            return Ok(None);
        };
        let mut r = Returning {
            exprs: Vec::new(),
            columns: Vec::new(),
        };
        for it in self.expand_items(list, scope, Clause::Returning, false)? {
            // Output literals resolve to text.
            let ty = match &it.expr.ty {
                Ty::Unknown => DataType::Text,
                t => known(t)?,
            };
            r.exprs.push(coerce(it.expr, ty, Coercion::Implicit)?);
            r.columns.push(OutCol {
                name: it.name,
                ty,
                one_char: false,
            });
        }
        Ok(Some(r))
    }

    /// The assignments of SET: columns of `table`, expressions over `scope`.
    fn bind_assignments(
        &mut self,
        table: &RelationInfo,
        list: &[ast::Assignment],
        scope: &Scope,
    ) -> Result<Vec<(usize, Expr)>> {
        let mut assignments: Vec<(usize, Expr)> = Vec::new();
        for a in list {
            let ast::AssignmentTarget::ColumnName(cn) = &a.target else {
                return Err(SqlError::unsupported("multi-column assignment"));
            };
            let n = object_name(cn)?;
            let col = table
                .columns
                .iter()
                .position(|c| c.name == n)
                .ok_or_else(|| {
                    err(
                        code::UNDEFINED_COLUMN,
                        format!(
                            "column \"{n}\" of relation \"{}\" does not exist",
                            table.name
                        ),
                    )
                })?;
            if assignments.iter().any(|(c, _)| *c == col) {
                return Err(err(
                    code::SYNTAX_ERROR,
                    format!("multiple assignments to same column \"{n}\""),
                ));
            }
            if is_default_keyword(&a.value) {
                let c = table.columns[col].clone();
                let e = match &c.default {
                    Some(text) => self.bind_default(&c, &parse_expr(text)?)?,
                    None => Expr::Const(Value::Null),
                };
                assignments.push((col, e));
                continue;
            }
            let c = &table.columns[col];
            if c.identity == Some(Identity::Always) {
                return Err(err(
                    code::GENERATED_ALWAYS,
                    format!("column \"{n}\" can only be updated to DEFAULT"),
                ));
            }
            let b = self.bind_expr(&a.value, scope, Clause::Update)?;
            let found = b.ty.name();
            let e = coerce(b, c.ty, Coercion::Assignment).map_err(|e| {
                if e.code == code::DATATYPE_MISMATCH {
                    err(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "column \"{}\" is of type {} but expression is of type {found}",
                            c.name, c.ty
                        ),
                    )
                } else {
                    e
                }
            })?;
            assignments.push((col, e));
        }
        Ok(assignments)
    }

    /// ON CONFLICT of an INSERT into `table`, seen as `scope`.
    fn bind_conflict(
        &mut self,
        table: &RelationInfo,
        c: &ast::OnConflict,
        scope: &Scope,
    ) -> Result<OnConflict> {
        let unique: Vec<_> = self
            .cat
            .bound_indexes(self.txn, table)?
            .into_iter()
            .filter(|i| i.unique)
            .collect();
        let arbiters: Vec<(u32, String)> = match &c.conflict_target {
            None => unique.into_iter().map(|i| (i.oid, i.name)).collect(),
            Some(ast::ConflictTarget::Columns { columns, predicate }) => {
                // With it a partial index may be meant too.
                let given = match predicate {
                    Some(e) => Some(self.bind_index_predicate(table, e)?),
                    None => None,
                };
                let mut conds = Vec::new();
                if let Some(e) = &given {
                    super::planner::conjunct_refs(e, &mut conds);
                }
                let mut want = Vec::new();
                for n in columns.iter().map(ident) {
                    let i = table.columns.iter().position(|c| c.name == n);
                    let i = i.ok_or_else(|| {
                        err(
                            code::UNDEFINED_COLUMN,
                            format!("column \"{n}\" does not exist"),
                        )
                    })?;
                    want.push(i as u16 + 1);
                }
                want.sort_unstable();
                want.dedup();
                let found: Vec<(u32, String)> = unique
                    .into_iter()
                    .filter(|i| {
                        let mut have = i.columns.clone();
                        have.sort_unstable();
                        have == want && super::planner::usable(i, &conds)
                    })
                    .map(|i| (i.oid, i.name))
                    .collect();
                if found.is_empty() {
                    return Err(err(
                        code::INVALID_COLUMN_REFERENCE,
                        "there is no unique or exclusion constraint matching the ON CONFLICT specification",
                    ));
                }
                found
            }
            Some(ast::ConflictTarget::OnConstraint(n)) => {
                let n = object_name(n)?;
                let constraints = self.cat.constraints_of(self.txn, table.oid)?;
                let Some(con) = constraints.into_iter().find(|c| c.name == n) else {
                    return Err(err(
                        code::UNDEFINED_OBJECT,
                        format!(
                            "constraint \"{n}\" for table \"{}\" does not exist",
                            table.name
                        ),
                    ));
                };
                match con.index {
                    Some(oid) if con.foreign.is_none() => vec![(oid, con.name)],
                    _ => {
                        return Err(err(
                            code::WRONG_OBJECT_TYPE,
                            "constraint in ON CONFLICT clause has no associated index",
                        ));
                    }
                }
            }
        };
        // Finding the conflicting row reads its key.
        self.reads_target |= c.conflict_target.is_some();
        let update = match &c.action {
            ast::OnConflictAction::DoNothing => None,
            ast::OnConflictAction::DoUpdate(_) if c.conflict_target.is_none() => {
                return Err(err(
                    code::SYNTAX_ERROR,
                    "ON CONFLICT DO UPDATE requires inference specification or constraint name",
                ));
            }
            ast::OnConflictAction::DoUpdate(u) => {
                self.require(table, Privileges::UPDATE)?;
                let width = scope.cols.len();
                let both =
                    merge_scopes(scope.clone(), width, Self::table_scope(table, "excluded"))?;
                Some(DoUpdate {
                    assignments: self.bind_assignments(table, &u.assignments, &both)?,
                    filter: match &u.selection {
                        Some(w) => Some(self.bind_bool(w, &both, Clause::Where)?),
                        None => None,
                    },
                })
            }
        };
        Ok(OnConflict { arbiters, update })
    }

    fn bind_update(&mut self, u: &ast::Update) -> Result<Bound> {
        if u.from.is_some()
            || !u.table.joins.is_empty()
            || u.or.is_some()
            || !u.order_by.is_empty()
            || u.limit.is_some()
        {
            return Err(SqlError::unsupported(format!("statement {u}")));
        }
        let ast::TableFactor::Table { name, alias, .. } = &u.table.relation else {
            return Err(SqlError::unsupported(format!("statement {u}")));
        };
        let table = self.open_target(name, Privileges::UPDATE)?;
        let label = alias
            .as_ref()
            .map_or(table.name.clone(), |a| ident(&a.name));
        let scope = Self::table_scope(&table, &label);
        self.reads_target = false;
        let assignments = self.bind_assignments(&table, &u.assignments, &scope)?;
        let filter = match &u.selection {
            Some(w) => Some(self.bind_bool(w, &scope, Clause::Where)?),
            None => None,
        };
        let returning = self.bind_returning(&u.returning, &scope)?;
        // As in PostgreSQL, reading the old rows' columns takes SELECT.
        if self.reads_target {
            self.require(&table, Privileges::SELECT)?;
        }
        let rules = self.table_rules(&table)?;
        Ok(Bound::Update {
            scan: Plan::Scan {
                table: table.clone(),
                filter,
            },
            table,
            assignments,
            rules,
            returning,
        })
    }

    fn bind_delete(&mut self, d: &ast::Delete) -> Result<Bound> {
        let from = match &d.from {
            ast::FromTable::WithFromKeyword(f) | ast::FromTable::WithoutKeyword(f) => f,
        };
        if !d.tables.is_empty()
            || d.using.is_some()
            || !d.order_by.is_empty()
            || d.limit.is_some()
            || from.len() != 1
            || !from[0].joins.is_empty()
        {
            return Err(SqlError::unsupported(format!("statement {d}")));
        }
        let ast::TableFactor::Table { name, alias, .. } = &from[0].relation else {
            return Err(SqlError::unsupported(format!("statement {d}")));
        };
        let table = self.open_target(name, Privileges::DELETE)?;
        let label = alias
            .as_ref()
            .map_or(table.name.clone(), |a| ident(&a.name));
        let scope = Self::table_scope(&table, &label);
        self.reads_target = false;
        let filter = match &d.selection {
            Some(w) => Some(self.bind_bool(w, &scope, Clause::Where)?),
            None => None,
        };
        let returning = self.bind_returning(&d.returning, &scope)?;
        // As in PostgreSQL, reading the old rows' columns takes SELECT.
        if self.reads_target {
            self.require(&table, Privileges::SELECT)?;
        }
        let rules = self.table_rules(&table)?;
        Ok(Bound::Delete {
            scan: Plan::Scan {
                table: table.clone(),
                filter,
            },
            table,
            rules,
            returning,
        })
    }

    // ---- expressions ----

    fn bind_bool(&mut self, e: &ast::Expr, scope: &Scope, clause: Clause) -> Result<Expr> {
        let b = self.bind_expr(e, scope, clause)?;
        let what = match clause {
            Clause::On => "JOIN/ON".to_owned(),
            c => c.name().to_owned(),
        };
        to_bool(b, &what)
    }

    fn resolve_column(&mut self, parts: &[String], scope: &Scope) -> Result<BExpr> {
        let (table, name) = match parts {
            [n] => (None, n),
            [t, n] => (Some(t), n),
            // The table is known by its name alone, but must be of that
            // schema (an alias is of none).
            [schema, t, n] if catalog::schema_of(t) == schema => (Some(t), n),
            [schema, t, _] => {
                return Err(err(
                    code::UNDEFINED_TABLE,
                    format!("missing FROM-clause entry for table \"{schema}.{t}\""),
                ));
            }
            _ => {
                return Err(SqlError::unsupported(format!(
                    "column reference {}",
                    parts.join(".")
                )));
            }
        };
        let full = parts.join(".");
        if let Some(i) = find_column(scope, table, name, &full)? {
            self.reads_target |= self.outer.is_empty();
            return Ok(BExpr::known(scope.cols[i].expr.clone(), scope.cols[i].ty));
        }
        // An enclosing query's column (innermost first): the subqueries in
        // between each get it as a parameter (PostgreSQL's PARAM_EXEC).
        for level in (0..self.outer.len()).rev() {
            let outer = &self.outer[level].scope;
            if let Some(i) = find_column(outer, table, name, &full)? {
                let ty = outer.cols[i].ty;
                self.reads_target |= level == 0;
                let mut e = outer.cols[i].expr.clone();
                for q in &mut self.outer[level..] {
                    let k = match q.params.iter().position(|p| *p == e) {
                        Some(k) => k,
                        None => {
                            q.params.push(e);
                            q.params.len() - 1
                        }
                    };
                    e = Expr::OuterParam(k);
                }
                return Ok(BExpr::known(e, ty));
            }
        }
        Err(match table {
            Some(t) if !scope.cols.iter().any(|c| &c.table == t) => err(
                code::UNDEFINED_TABLE,
                format!("missing FROM-clause entry for table \"{t}\""),
            ),
            _ => err(
                code::UNDEFINED_COLUMN,
                format!("column \"{full}\" does not exist"),
            ),
        })
    }

    /// Binds a subquery in an expression over `scope`: its plan, columns
    /// and parameters (the expressions over `scope`'s row it reads).
    fn bind_subquery(
        &mut self,
        q: &ast::Query,
        scope: &Scope,
        clause: Clause,
    ) -> Result<(Plan, Vec<OutCol>, Vec<Expr>)> {
        let refused = match clause {
            Clause::Transform => Some("transform expression"),
            Clause::IndexPredicate => Some("index predicate"),
            _ => None,
        };
        if let Some(place) = refused {
            return Err(err(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot use subquery in {place}"),
            ));
        }
        if matches!(clause, Clause::Check | Clause::Default | Clause::Limit) {
            return Err(SqlError::unsupported(format!(
                "a subquery in {}",
                clause.name()
            )));
        }
        let aggs = std::mem::take(&mut self.aggs);
        let in_agg = std::mem::replace(&mut self.in_agg, false);
        let windows = std::mem::take(&mut self.windows);
        let sets = std::mem::take(&mut self.sets);
        self.outer.push(OuterQuery {
            scope: scope.clone(),
            params: Vec::new(),
        });
        let r = self.bind_query(q);
        let params = self.outer.pop().map(|o| o.params).unwrap_or_default();
        self.aggs = aggs;
        self.in_agg = in_agg;
        self.windows = windows;
        self.sets = sets;
        let (plan, columns) = r?;
        Ok((plan, columns, params))
    }

    /// Binds a subquery that must return one column: its plan and type.
    /// `comparing`: its values are only compared with others.
    fn bind_column_subquery(
        &mut self,
        q: &ast::Query,
        scope: &Scope,
        clause: Clause,
        comparing: bool,
    ) -> Result<(Plan, DataType, Vec<Expr>)> {
        let before = std::mem::replace(&mut self.comparing, comparing);
        let bound = self.bind_subquery(q, scope, clause);
        self.comparing = before;
        let (plan, columns, params) = bound?;
        match columns.as_slice() {
            [c] => Ok((plan, c.ty, params)),
            _ => Err(err(
                code::SYNTAX_ERROR,
                "subquery must return only one column",
            )),
        }
    }

    fn bind_expr(&mut self, e: &ast::Expr, scope: &Scope, clause: Clause) -> Result<BExpr> {
        use ast::Expr as E;
        let sub = |plan: Plan, kind: SubKind, params: Vec<Expr>| {
            Expr::SubPlan(Box::new(SubPlan {
                plan,
                kind,
                params,
                result: None,
            }))
        };
        let not_if = |negated: bool, e: Expr| {
            if negated { Expr::Not(Box::new(e)) } else { e }
        };
        Ok(match e {
            E::Subquery(q) => {
                let (plan, ty, params) = self.bind_column_subquery(q, scope, clause, false)?;
                BExpr::known(sub(plan, SubKind::Scalar, params), ty)
            }
            E::Exists { subquery, negated } => {
                let (plan, _, params) = self.bind_subquery(subquery, scope, clause)?;
                BExpr::known(
                    not_if(*negated, sub(plan, SubKind::Exists, params)),
                    DataType::Bool,
                )
            }
            E::In {
                expr,
                target: ast::InTarget::Subquery(q),
                negated,
                ..
            } => {
                let x = self.bind_expr(expr, scope, clause)?;
                let (mut plan, col, params) = self.bind_column_subquery(q, scope, clause, true)?;
                let ty = comparison_type(common_type(&[&x.ty, &Ty::Known(col)], "IN")?)?;
                if col != ty {
                    plan = Plan::Project {
                        input: Box::new(plan),
                        exprs: vec![coerce(
                            BExpr::known(Expr::Column(0), col),
                            ty,
                            Coercion::Implicit,
                        )?],
                    };
                }
                let arg = Box::new(coerce(x, ty, Coercion::Implicit)?);
                BExpr::known(
                    not_if(*negated, sub(plan, SubKind::In(arg), params)),
                    DataType::Bool,
                )
            }
            E::Identifier(i) => self.resolve_column(&[ident(i)], scope)?,
            E::CompoundIdentifier(parts) => {
                let p: Vec<String> = parts.iter().map(ident).collect();
                self.resolve_column(&p, scope)?
            }
            E::Nested(inner) => self.bind_expr(inner, scope, clause)?,
            E::Value(v) => match (&v.value, self.params) {
                (ast::Value::Placeholder(p), Some((types, _))) => {
                    let i = params::placeholder_index(p)
                        .filter(|&n| n <= types.len())
                        .ok_or_else(|| {
                            err(
                                code::UNDEFINED_PARAMETER,
                                format!("there is no parameter {p}"),
                            )
                        })?
                        - 1;
                    match types[i].bound_type() {
                        Some(t) => BExpr::known(Expr::Param(i), t),
                        None => BExpr {
                            expr: Expr::Param(i),
                            ty: Ty::Unknown,
                        },
                    }
                }
                (v, _) => literal(v, false)?,
            },
            E::TypedString(ts) => {
                let ty = data_type(&ts.data_type)?;
                let s = match &ts.value.value {
                    ast::Value::SingleQuotedString(s) => s.clone(),
                    other => return Err(SqlError::unsupported(format!("literal {other}"))),
                };
                BExpr::known(
                    coerce(
                        BExpr {
                            expr: Expr::Const(Value::Text(s)),
                            ty: Ty::Unknown,
                        },
                        ty,
                        Coercion::Explicit,
                    )?,
                    ty,
                )
            }
            E::UnaryOp { op, expr } => match op {
                ast::UnaryOperator::Minus => {
                    if let E::Value(v) = expr.as_ref()
                        && let ast::Value::Number(..) = v.value
                    {
                        return literal(&v.value, true);
                    }
                    let b = self.bind_expr(expr, scope, clause)?;
                    match b.ty {
                        Ty::Known(t) if numeric_rank(t).is_some() => {
                            BExpr::known(Expr::Neg(Box::new(b.expr)), plain(t))
                        }
                        t => {
                            return Err(err(
                                code::UNDEFINED_FUNCTION,
                                format!("operator does not exist: - {}", t.name()),
                            ));
                        }
                    }
                }
                ast::UnaryOperator::Plus => {
                    let b = self.bind_expr(expr, scope, clause)?;
                    match &b.ty {
                        Ty::Known(t) if numeric_rank(*t).is_some() => b,
                        t => {
                            return Err(err(
                                code::UNDEFINED_FUNCTION,
                                format!("operator does not exist: + {}", t.name()),
                            ));
                        }
                    }
                }
                ast::UnaryOperator::Not => {
                    let b = self.bind_expr(expr, scope, clause)?;
                    BExpr::known(Expr::Not(Box::new(to_bool(b, "NOT")?)), DataType::Bool)
                }
                other => return Err(SqlError::unsupported(format!("operator {other}"))),
            },
            E::BinaryOp { left, op, right } => {
                let l = self.bind_expr(left, scope, clause)?;
                let r = self.bind_expr(right, scope, clause)?;
                binary(op, l, r)?
            }
            E::IsNull(a) | E::IsNotNull(a) => {
                let b = self.bind_expr(a, scope, clause)?;
                BExpr::known(
                    Expr::IsNull {
                        arg: Box::new(b.expr),
                        negated: matches!(e, E::IsNotNull(_)),
                    },
                    DataType::Bool,
                )
            }
            E::IsUnknown(a) | E::IsNotUnknown(a) => {
                let b = to_bool(self.bind_expr(a, scope, clause)?, "IS UNKNOWN")?;
                BExpr::known(
                    Expr::IsNull {
                        arg: Box::new(b),
                        negated: matches!(e, E::IsNotUnknown(_)),
                    },
                    DataType::Bool,
                )
            }
            E::IsTrue(a) | E::IsNotTrue(a) | E::IsFalse(a) | E::IsNotFalse(a) => {
                let b = to_bool(self.bind_expr(a, scope, clause)?, "IS")?;
                let b = if matches!(e, E::IsFalse(_) | E::IsNotFalse(_)) {
                    Expr::Not(Box::new(b))
                } else {
                    b
                };
                let is = Expr::Coalesce(vec![b, Expr::Const(Value::Bool(false))]);
                let is = if matches!(e, E::IsNotTrue(_) | E::IsNotFalse(_)) {
                    Expr::Not(Box::new(is))
                } else {
                    is
                };
                BExpr::known(is, DataType::Bool)
            }
            E::IsDistinctFrom(a, b) | E::IsNotDistinctFrom(a, b) => {
                let l = self.bind_expr(a, scope, clause)?;
                let r = self.bind_expr(b, scope, clause)?;
                let eq = binary(&ast::BinaryOperator::Eq, l.clone(), r.clone())?.expr;
                let ln = Expr::IsNull {
                    arg: Box::new(match &eq {
                        Expr::Binary { l, .. } => (**l).clone(),
                        _ => l.expr.clone(),
                    }),
                    negated: false,
                };
                let rn = Expr::IsNull {
                    arg: Box::new(match &eq {
                        Expr::Binary { r, .. } => (**r).clone(),
                        _ => r.expr.clone(),
                    }),
                    negated: false,
                };
                // NOT DISTINCT: both NULL, or neither NULL and equal.
                let not_distinct = Expr::Case {
                    whens: vec![
                        (
                            Expr::And(Box::new(ln.clone()), Box::new(rn.clone())),
                            Expr::Const(Value::Bool(true)),
                        ),
                        (
                            Expr::Or(Box::new(ln), Box::new(rn)),
                            Expr::Const(Value::Bool(false)),
                        ),
                    ],
                    otherwise: Some(Box::new(eq)),
                };
                let out = if matches!(e, E::IsDistinctFrom(..)) {
                    Expr::Not(Box::new(not_distinct))
                } else {
                    not_distinct
                };
                BExpr::known(out, DataType::Bool)
            }
            E::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let x = self.bind_expr(expr, scope, clause)?;
                let lo = self.bind_expr(low, scope, clause)?;
                let hi = self.bind_expr(high, scope, clause)?;
                let ge = binary(&ast::BinaryOperator::GtEq, x.clone(), lo)?.expr;
                let le = binary(&ast::BinaryOperator::LtEq, x, hi)?.expr;
                let both = Expr::And(Box::new(ge), Box::new(le));
                BExpr::known(
                    if *negated {
                        Expr::Not(Box::new(both))
                    } else {
                        both
                    },
                    DataType::Bool,
                )
            }
            E::In {
                expr,
                target: ast::InTarget::List(list),
                negated,
                ..
            } => {
                let x = self.bind_expr(expr, scope, clause)?;
                let items = list
                    .iter()
                    .map(|i| self.bind_expr(i, scope, clause))
                    .collect::<Result<Vec<_>>>()?;
                in_list(x, items, *negated)?
            }
            E::Like {
                negated,
                any: false,
                expr,
                pattern,
                escape_char: None,
            }
            | E::ILike {
                negated,
                any: false,
                expr,
                pattern,
                escape_char: None,
            } => {
                let x = to_text(self.bind_expr(expr, scope, clause)?, "LIKE")?;
                let p = to_text(self.bind_expr(pattern, scope, clause)?, "LIKE pattern")?;
                BExpr::known(
                    Expr::Like {
                        arg: Box::new(x),
                        pattern: Box::new(p),
                        negated: *negated,
                        case_insensitive: matches!(e, E::ILike { .. }),
                    },
                    DataType::Bool,
                )
            }
            E::Cast {
                kind: ast::CastKind::Cast | ast::CastKind::DoubleColon,
                expr,
                data_type: dt,
                format: None,
            } => {
                let b = match empty_array(expr, dt) {
                    Some(b) => b,
                    None => self.bind_expr(expr, scope, clause)?,
                };
                self.bind_cast(b, dt)?
            }
            E::AnyOp {
                left,
                compare_op,
                right,
                ..
            } => self.bind_any(left, compare_op, right, false, scope, clause)?,
            E::AllOp {
                left,
                compare_op,
                right,
            } => self.bind_any(left, compare_op, right, true, scope, clause)?,
            E::Array(a) => self.bind_array(a, scope, clause)?,
            E::CompoundFieldAccess { root, access_chain } => {
                self.bind_subscript(root, access_chain, scope, clause)?
            }
            E::Case {
                operand,
                conditions,
                else_result,
                ..
            } => self.bind_case(
                operand.as_deref(),
                conditions,
                else_result.as_deref(),
                scope,
                clause,
            )?,
            E::Function(f) => self.bind_function(f, scope, clause)?,
            E::Collate { expr, collation } => {
                // Every collation there is compares bytes.
                let last = collation.0.last().and_then(|p| p.as_ident());
                let name = last.map(|i| i.value.to_ascii_lowercase());
                if !matches!(
                    name.as_deref(),
                    Some("default" | "c" | "posix" | "ucs_basic")
                ) {
                    return Err(err(
                        code::UNDEFINED_OBJECT,
                        format!("collation \"{collation}\" for encoding \"UTF8\" does not exist"),
                    ));
                }
                let b = self.bind_expr(expr, scope, clause)?;
                if !matches!(b.ty, Ty::Unknown) && !matches!(b.ty, Ty::Known(t) if is_string(t)) {
                    return Err(err(
                        code::DATATYPE_MISMATCH,
                        format!("collations are not supported by type {}", b.ty.name()),
                    ));
                }
                b
            }
            E::Substring {
                expr,
                substring_from,
                substring_for,
                special: _,
                shorthand: _,
            } => {
                let mut args = vec![self.bind_expr(expr, scope, clause)?];
                match substring_from {
                    Some(f) => args.push(self.bind_expr(f, scope, clause)?),
                    None => args.push(BExpr::known(Expr::Const(Value::Int4(1)), DataType::Int4)),
                }
                if let Some(n) = substring_for {
                    args.push(self.bind_expr(n, scope, clause)?);
                }
                builtin("substring", args)?
            }
            E::Trim {
                trim_where,
                trim_what,
                expr,
                trim_characters,
            } => {
                let mut args = vec![self.bind_expr(expr, scope, clause)?];
                match (trim_what, trim_characters.as_deref()) {
                    (None, None) => {}
                    (Some(c), None) => args.push(self.bind_expr(c, scope, clause)?),
                    // trim(s, chars)
                    (None, Some([c])) => args.push(self.bind_expr(c, scope, clause)?),
                    _ => return Err(SqlError::unsupported(format!("expression {e}"))),
                }
                builtin(trim_name(trim_where.as_ref()), args)?
            }
            E::Position { expr, r#in } => {
                let sub = self.bind_expr(expr, scope, clause)?;
                let s = self.bind_expr(r#in, scope, clause)?;
                builtin("strpos", vec![s, sub])?
            }
            E::Floor {
                expr,
                field: ast::CeilFloorKind::DateTimeField(ast::DateTimeField::NoDateTime),
            } => builtin("floor", vec![self.bind_expr(expr, scope, clause)?])?,
            E::Ceil {
                expr,
                field: ast::CeilFloorKind::DateTimeField(ast::DateTimeField::NoDateTime),
            } => builtin("ceil", vec![self.bind_expr(expr, scope, clause)?])?,
            E::Extract { field, expr, .. } => {
                let field = BExpr {
                    expr: Expr::Const(Value::Text(
                        field.to_string().trim_matches('\'').to_ascii_lowercase(),
                    )),
                    ty: Ty::Unknown,
                };
                builtin("extract", vec![field, self.bind_expr(expr, scope, clause)?])?
            }
            E::AtTimeZone {
                timestamp,
                time_zone,
            } => {
                let name = self.bind_expr(time_zone, scope, clause)?;
                let time = self.bind_expr(timestamp, scope, clause)?;
                builtin("timezone", vec![name, time])?
            }
            E::In { .. } => return Err(SqlError::unsupported(format!("expression {e}"))),
            other => return Err(SqlError::unsupported(format!("expression {other}"))),
        })
    }

    fn bind_case(
        &mut self,
        operand: Option<&ast::Expr>,
        conditions: &[ast::CaseWhen],
        else_result: Option<&ast::Expr>,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let op = match operand {
            Some(o) => Some(self.bind_expr(o, scope, clause)?),
            None => None,
        };
        let mut conds = Vec::new();
        let mut results = Vec::new();
        for w in conditions {
            let c = self.bind_expr(&w.condition, scope, clause)?;
            let c = match &op {
                Some(o) => binary(&ast::BinaryOperator::Eq, o.clone(), c)?.expr,
                None => to_bool(c, "CASE/WHEN")?,
            };
            conds.push(c);
            let result = self.bind_expr(&w.result, scope, clause)?;
            results.push(self.as_column(result)?);
        }
        let otherwise = match else_result {
            Some(e) => {
                let e = self.bind_expr(e, scope, clause)?;
                Some(self.as_column(e)?)
            }
            None => None,
        };
        let mut tys: Vec<&Ty> = results.iter().map(|r| &r.ty).collect();
        if let Some(o) = &otherwise {
            tys.push(&o.ty);
        }
        let ty = known(&common_type(&tys, "CASE")?)?;
        let whens = conds
            .into_iter()
            .zip(results)
            .map(|(c, r)| Ok((c, coerce(r, ty, Coercion::Implicit)?)))
            .collect::<Result<Vec<_>>>()?;
        let otherwise = match otherwise {
            Some(o) => Some(Box::new(coerce(o, ty, Coercion::Implicit)?)),
            None => None,
        };
        Ok(BExpr::known(Expr::Case { whens, otherwise }, ty))
    }

    fn bind_function(&mut self, f: &ast::Function, scope: &Scope, clause: Clause) -> Result<BExpr> {
        let name = function_name(&f.name)?;
        if let ast::FunctionArguments::Subquery(q) = &f.args
            && name == "array"
        {
            return self.bind_array_subquery(q, scope, clause);
        }
        if name == "current_date" && matches!(f.args, ast::FunctionArguments::None) {
            let mut now = f.clone();
            now.name = ast::ObjectName::from(vec![ast::Ident::new("current_timestamp")]);
            let b = self.bind_function(&now, scope, clause)?;
            let e = coerce(b, DataType::Date, Coercion::Explicit)?;
            return Ok(BExpr::known(e, DataType::Date));
        }
        if let Some(v) = self.session_function(&name, &f.args) {
            // The transaction's start and the WAL position change between
            // executions; the session's user, database and pid do not. A
            // prepared statement takes the start at each execution.
            if matches!(v, Value::TimestampTz(_) | Value::Timestamp(_)) && self.params.is_some() {
                // Filled in for each execution (params::instantiate).
                let now = BExpr::known(Expr::TxnStart, DataType::TimestampTz);
                return match v {
                    Value::Timestamp(_) => {
                        let e = coerce(now, DataType::Timestamp, Coercion::Assignment)?;
                        Ok(BExpr::known(e, DataType::Timestamp))
                    }
                    _ => Ok(now),
                };
            }
            if matches!(v, Value::TimestampTz(_) | Value::Timestamp(_))
                || name == "pg_current_wal_lsn"
                || clause == Clause::IndexPredicate
            {
                self.reusable = false;
            }
            let ty = match v {
                Value::Int4(_) => DataType::Int4,
                Value::Timestamp(_) => DataType::Timestamp,
                Value::TimestampTz(_) => DataType::TimestampTz,
                _ => DataType::Text,
            };
            return Ok(BExpr::known(Expr::Const(v), ty));
        }
        let aggregate = matches!(
            name.as_str(),
            "count"
                | "sum"
                | "avg"
                | "min"
                | "max"
                | "string_agg"
                | "array_agg"
                | "json_agg"
                | "jsonb_agg"
                | "json_object_agg"
                | "jsonb_object_agg"
                | "bool_and"
                | "bool_or"
                | "every"
        );
        if f.filter.is_some() && window::is_window_function(&name) {
            return Err(SqlError::unsupported(
                "FILTER for non-aggregate window functions",
            ));
        }
        if f.filter.is_some() && !aggregate {
            return Err(err(
                code::WRONG_OBJECT_TYPE,
                format!("FILTER specified, but {name} is not an aggregate function"),
            ));
        }
        if f.null_treatment.is_some() || !f.within_group.is_empty() {
            return Err(SqlError::unsupported(format!("function call {f}")));
        }
        if name == "pg_cancel_backend" || name == "pg_terminate_backend" {
            return Err(signal_place());
        }
        let ast::FunctionArguments::List(list) = &f.args else {
            return Err(SqlError::unsupported(format!("function call {f}")));
        };
        let order: &[ast::OrderByExpr] = match list.clauses.as_slice() {
            [] => &[],
            [ast::FunctionArgumentClause::OrderBy(o)] if aggregate => o,
            _ => return Err(SqlError::unsupported(format!("function call {f}"))),
        };
        let distinct = matches!(
            list.duplicate_treatment,
            Some(ast::DuplicateTreatment::Distinct)
        );
        let star = matches!(
            list.args.as_slice(),
            [ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Wildcard)]
        );
        let mut arg_asts = Vec::new();
        if !star {
            for a in &list.args {
                match a {
                    ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(e)) => arg_asts.push(e),
                    _ => return Err(SqlError::unsupported(format!("function call {f}"))),
                }
            }
        }
        if window::is_window_function(&name) {
            let Some(over) = &f.over else {
                return Err(err(
                    code::WRONG_OBJECT_TYPE,
                    format!("window function {name} requires an OVER clause"),
                ));
            };
            if star || distinct {
                return Err(SqlError::unsupported(format!("function call {f}")));
            }
            return self.bind_window(over, scope, clause, |b| {
                b.window_call(&name, &arg_asts, scope)
            });
        }
        if f.over.is_some() && !aggregate {
            return Err(err(
                code::WRONG_OBJECT_TYPE,
                format!(
                    "OVER specified, but {name} is not a window function nor an aggregate function"
                ),
            ));
        }
        if aggregate {
            let args = AggArgs {
                star,
                distinct,
                args: &arg_asts,
                order,
                filter: f.filter.as_deref(),
            };
            if let Some(over) = &f.over {
                return self.bind_window(over, scope, clause, |b| {
                    b.window_agg_call(&name, &args, scope)
                });
            }
            return self.bind_aggregate(&name, &args, scope, clause);
        }
        if star || distinct {
            return Err(err(
                code::WRONG_OBJECT_TYPE,
                format!("{name}(*) specified, but {name} is not an aggregate function"),
            ));
        }
        if let Some(func) = SeqFunc::from_name(&name)
            && let Some(b) = self.bind_sequence(func, &arg_asts, scope, clause)?
        {
            return Ok(b);
        }
        if sets::returns_set(&name) {
            return self.bind_set(&name, &arg_asts, scope, clause);
        }
        let args = arg_asts
            .iter()
            .map(|a| self.bind_argument(&name, a, scope, clause))
            .collect::<Result<Vec<_>>>()?;
        let no_func = |args: &[BExpr]| {
            let tys: Vec<String> = args.iter().map(|a| a.ty.name()).collect();
            err(
                code::UNDEFINED_FUNCTION,
                format!("function {name}({}) does not exist", tys.join(", ")),
            )
        };
        Ok(match (name.as_str(), args.len()) {
            ("length", 1) if args[0].ty == Ty::Known(DataType::Bytea) => BExpr::known(
                Expr::Func {
                    func: Func::Length,
                    args: args.into_iter().map(|a| a.expr).collect(),
                },
                DataType::Int4,
            ),
            ("lower" | "upper" | "length", 1) => {
                let a = args
                    .into_iter()
                    .next()
                    .ok_or_else(|| SqlError::internal("arg"))?;
                if !matches!(a.ty, Ty::Unknown) && !matches!(a.ty, Ty::Known(t) if is_string(t)) {
                    return Err(no_func(&[a]));
                }
                let a = coerce(a, DataType::Text, Coercion::Implicit)?;
                let (func, ty) = match name.as_str() {
                    "lower" => (Func::Lower, DataType::Text),
                    "upper" => (Func::Upper, DataType::Text),
                    _ => (Func::Length, DataType::Int4),
                };
                BExpr::known(
                    Expr::Func {
                        func,
                        args: vec![a],
                    },
                    ty,
                )
            }
            ("abs", 1) => {
                let a = args
                    .into_iter()
                    .next()
                    .ok_or_else(|| SqlError::internal("arg"))?;
                let ty = match &a.ty {
                    Ty::Known(t) if numeric_rank(*t).is_some() => plain(*t),
                    Ty::Unknown => DataType::Float8,
                    _ => return Err(no_func(&[a])),
                };
                let a = coerce(a, ty, Coercion::Implicit)?;
                BExpr::known(
                    Expr::Func {
                        func: Func::Abs,
                        args: vec![a],
                    },
                    ty,
                )
            }
            ("round" | "trunc", 1) => {
                let a = args
                    .into_iter()
                    .next()
                    .ok_or_else(|| SqlError::internal("arg"))?;
                // round(numeric) for numeric input; integers and floats
                // resolve to round(double precision), as in PostgreSQL.
                let ty = match &a.ty {
                    Ty::Known(DataType::Numeric(_)) => NUMERIC,
                    Ty::Known(t) if numeric_rank(*t).is_some() => DataType::Float8,
                    Ty::Unknown => DataType::Float8,
                    _ => return Err(no_func(&[a])),
                };
                let func = match (name.as_str(), ty) {
                    ("round", DataType::Float8) => Func::RoundFloat,
                    ("round", _) => Func::Round,
                    (_, DataType::Float8) => Func::TruncFloat,
                    _ => Func::Trunc,
                };
                let a = coerce(a, ty, Coercion::Implicit)?;
                BExpr::known(
                    Expr::Func {
                        func,
                        args: vec![a],
                    },
                    ty,
                )
            }
            ("round" | "trunc", 2) => {
                // round(numeric, integer): the first argument must convert
                // implicitly to numeric (not float8), the second is int4.
                let first = match &args[0].ty {
                    Ty::Unknown => true,
                    Ty::Known(t) => matches!(numeric_rank(*t), Some(0..=3)),
                    _ => false,
                };
                let second = matches!(
                    &args[1].ty,
                    Ty::Unknown | Ty::Known(DataType::Int2 | DataType::Int4)
                );
                if !(first && second) {
                    return Err(no_func(&args));
                }
                let mut it = args.into_iter();
                let (Some(a), Some(b)) = (it.next(), it.next()) else {
                    return Err(SqlError::internal("args"));
                };
                let func = if name == "round" {
                    Func::Round
                } else {
                    Func::Trunc
                };
                BExpr::known(
                    Expr::Func {
                        func,
                        args: vec![
                            coerce(a, NUMERIC, Coercion::Implicit)?,
                            coerce(b, DataType::Int4, Coercion::Implicit)?,
                        ],
                    },
                    NUMERIC,
                )
            }
            ("coalesce", n) if n > 0 => {
                let tys: Vec<&Ty> = args.iter().map(|a| &a.ty).collect();
                let ty = known(&common_type(&tys, "COALESCE")?)?;
                let args = args
                    .into_iter()
                    .map(|a| coerce(a, ty, Coercion::Implicit))
                    .collect::<Result<Vec<_>>>()?;
                BExpr::known(Expr::Coalesce(args), ty)
            }
            ("nullif", 2) => {
                let mut it = args.into_iter();
                let (Some(a), Some(b)) = (it.next(), it.next()) else {
                    return Err(SqlError::internal("nullif args"));
                };
                let ty = known(&a.ty)?;
                let a_expr = coerce(a.clone(), ty, Coercion::Implicit)?;
                let eq = binary(&ast::BinaryOperator::Eq, a, b)?;
                BExpr::known(
                    Expr::Case {
                        whens: vec![(eq.expr, Expr::Const(Value::Null))],
                        otherwise: Some(Box::new(a_expr)),
                    },
                    ty,
                )
            }
            ("greatest" | "least", n) if n > 0 => {
                let (func, what) = match name.as_str() {
                    "greatest" => (Func::Greatest, "GREATEST"),
                    _ => (Func::Least, "LEAST"),
                };
                let tys: Vec<&Ty> = args.iter().map(|a| &a.ty).collect();
                let ty = known(&common_type(&tys, what)?)?;
                let args = args
                    .into_iter()
                    .map(|a| coerce(a, ty, Coercion::Implicit))
                    .collect::<Result<Vec<_>>>()?;
                BExpr::known(Expr::Func { func, args }, ty)
            }
            // Any types: each argument's own text form is used.
            ("concat", n) if n > 0 => concat(Func::Concat, args)?,
            ("concat_ws", n) if n > 1 => concat(Func::ConcatWs, args)?,
            _ => {
                if name == "gen_random_uuid" {
                    self.volatile += 1;
                }
                match self.catalog_function(&name, args)? {
                    Ok(b) => b,
                    Err(args) => builtin(&name, args)?,
                }
            }
        })
    }

    /// Functions answered from the session: version(), current_database(),
    /// current_schema[()], pg_backend_pid(), pg_current_wal_lsn() (text:
    /// there is no pg_lsn type), now() / transaction_timestamp() /
    /// CURRENT_TIMESTAMP / LOCALTIMESTAMP, and current_user /
    /// session_user / user.
    fn session_function(&self, name: &str, args: &ast::FunctionArguments) -> Option<Value> {
        let no_parens = matches!(args, ast::FunctionArguments::None);
        let empty = match args {
            ast::FunctionArguments::List(l) => l.args.is_empty() && l.clauses.is_empty(),
            _ => false,
        };
        let user = self.env.map_or("tidemark", |e| e.user);
        let text = |s: &str| Some(Value::Text(s.to_owned()));
        match name {
            "version" if empty => Some(Value::Text(super::settings::version_string())),
            "current_catalog" if no_parens => text(self.env.map_or("tidemark", |e| e.database)),
            "current_database" if empty => text(self.env.map_or("tidemark", |e| e.database)),
            "current_schema" if empty || no_parens => text("public"),
            "current_user" | "session_user" | "user" if no_parens => text(user),
            "pg_current_wal_lsn" if empty => Some(Value::Text(
                self.env
                    .map_or(crate::storage::page::Lsn::INVALID, |e| e.wal_lsn)
                    .to_string(),
            )),
            // The transaction's start, as PostgreSQL (the same value for
            // every statement of the transaction).
            "now" | "transaction_timestamp" if empty => {
                Some(Value::TimestampTz(self.txn.start_time()))
            }
            "current_timestamp" if no_parens => Some(Value::TimestampTz(self.txn.start_time())),
            "localtimestamp" if no_parens => {
                let now = self.txn.start_time();
                Some(Value::Timestamp(
                    super::datum::to_local(now, &zone::current()).unwrap_or(now),
                ))
            }
            "pg_backend_pid" if empty => Some(Value::Int4(
                self.env
                    .map_or(0, |e| i32::try_from(e.pid).unwrap_or(i32::MAX)),
            )),
            _ => None,
        }
    }

    /// ORDER BY inside an aggregate call: expressions over its input row
    /// (no output names or positions).
    fn agg_order(&mut self, order: &[ast::OrderByExpr], scope: &Scope) -> Result<Vec<SortKey>> {
        order
            .iter()
            .map(|o| {
                let (desc, nulls_first) = sort_options(o)?;
                let b = self.bind_expr(&o.expr, scope, Clause::Select)?;
                let ty = known(&b.ty)?;
                json::comparable(ty, "an ordering")?;
                Ok(SortKey {
                    expr: coerce(b, ty, Coercion::Implicit)?,
                    desc,
                    nulls_first,
                })
            })
            .collect()
    }

    fn bind_aggregate(
        &mut self,
        name: &str,
        a: &AggArgs<'_>,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        if !matches!(clause, Clause::Select | Clause::Having) {
            return Err(err(
                code::GROUPING_ERROR,
                format!("aggregate functions are not allowed in {}", clause.name()),
            ));
        }
        if self.in_agg {
            return Err(err(
                code::GROUPING_ERROR,
                "aggregate function calls cannot be nested",
            ));
        }
        let (call, ty) = self.agg_call(name, a, scope, true)?;
        let i = match self.aggs.iter().position(|c| *c == call) {
            Some(i) => i,
            None => {
                self.aggs.push(call);
                self.aggs.len() - 1
            }
        };
        Ok(BExpr {
            expr: Expr::Column(AGG_MARK + i),
            ty,
        })
    }

    /// Binds an aggregate's arguments; also gives the type of its result.
    /// `nested` refuses aggregates in them; those of an aggregate used as a
    /// window function may have some.
    fn agg_call(
        &mut self,
        name: &str,
        a: &AggArgs<'_>,
        scope: &Scope,
        nested: bool,
    ) -> Result<(AggCall, Ty)> {
        let &AggArgs {
            star,
            distinct,
            args,
            order,
            filter,
        } = a;
        let sets = self.sets.len();
        let filter = match filter {
            Some(f) => Some(self.bind_bool(f, scope, Clause::Filter)?),
            None => None,
        };
        let mut call = if star {
            if name != "count" {
                return Err(err(
                    code::UNDEFINED_FUNCTION,
                    format!("function {name}(*) does not exist"),
                ));
            }
            AggCall {
                func: AggFunc::CountStar,
                arg: None,
                distinct: false,
                ty: DataType::Int8,
                separator: None,
                filter,
                order: Vec::new(),
            }
        } else {
            let (a, separator) = match args {
                [a] if name != "string_agg" && !name.ends_with("_object_agg") => (a, None),
                // The key goes where string_agg has its separator.
                [k, a] if name.ends_with("_object_agg") => {
                    self.in_agg = nested;
                    let k = self.bind_expr(k, scope, Clause::Select);
                    self.in_agg = false;
                    let k = k?;
                    if json::is_json(&k.ty) || matches!(k.ty, Ty::Known(DataType::Array(_))) {
                        return Err(err(
                            code::INVALID_PARAMETER_VALUE,
                            "key value must be scalar, not array, composite, or json",
                        ));
                    }
                    (a, Some(coerce(k, DataType::Text, Coercion::Explicit)?))
                }
                [a, s] if name == "string_agg" => {
                    self.in_agg = nested;
                    let s = self.bind_expr(s, scope, Clause::Select);
                    self.in_agg = false;
                    let s = s?;
                    if matches!(s.ty, Ty::Known(t) if !is_string(t)) {
                        return Err(err(
                            code::UNDEFINED_FUNCTION,
                            format!("function string_agg(text, {}) does not exist", s.ty.name()),
                        ));
                    }
                    (a, Some(coerce(s, DataType::Text, Coercion::Implicit)?))
                }
                _ => {
                    return Err(err(
                        code::UNDEFINED_FUNCTION,
                        format!(
                            "function {name} with {} arguments does not exist",
                            args.len()
                        ),
                    ));
                }
            };
            self.in_agg = nested;
            let b = self.bind_argument(name, a, scope, Clause::Select);
            self.in_agg = false;
            let b = b?;
            let arg_ty = match &b.ty {
                Ty::Known(DataType::Char(_)) if name == "string_agg" => DataType::Text,
                Ty::Unknown if matches!(name, "bool_and" | "bool_or" | "every") => DataType::Bool,
                Ty::Unknown => DataType::Text,
                t => known(t)?,
            };
            let no_func = || {
                err(
                    code::UNDEFINED_FUNCTION,
                    format!("function {name}({arg_ty}) does not exist"),
                )
            };
            let (func, ty) = match name {
                "count" => (AggFunc::Count, DataType::Int8),
                "sum" => match arg_ty {
                    DataType::Int2 | DataType::Int4 => (AggFunc::Sum, DataType::Int8),
                    DataType::Float8 => (AggFunc::Sum, DataType::Float8),
                    DataType::Int8 | DataType::Numeric(_) => (AggFunc::Sum, NUMERIC),
                    _ => return Err(no_func()),
                },
                "avg" => match arg_ty {
                    DataType::Float8 => (AggFunc::Avg, DataType::Float8),
                    DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Numeric(_) => {
                        (AggFunc::Avg, NUMERIC)
                    }
                    _ => return Err(no_func()),
                },
                "min" | "max" => {
                    if matches!(arg_ty, DataType::Bool | DataType::Uuid)
                        || json::is_json(&Ty::Known(arg_ty))
                    {
                        return Err(no_func());
                    }
                    let f = if name == "min" {
                        AggFunc::Min
                    } else {
                        AggFunc::Max
                    };
                    let ty = if is_text(arg_ty) {
                        DataType::Text
                    } else {
                        plain(arg_ty)
                    };
                    (f, ty)
                }
                "bool_and" | "every" if arg_ty == DataType::Bool => {
                    (AggFunc::BoolAnd, DataType::Bool)
                }
                "bool_or" if arg_ty == DataType::Bool => (AggFunc::BoolOr, DataType::Bool),
                "string_agg" if is_text(arg_ty) => (AggFunc::StringAgg, DataType::Text),
                "json_agg" => (AggFunc::JsonAgg, DataType::Json),
                "jsonb_agg" => (AggFunc::JsonAgg, DataType::Jsonb),
                "json_object_agg" => (AggFunc::JsonObjectAgg, DataType::Json),
                "jsonb_object_agg" => (AggFunc::JsonObjectAgg, DataType::Jsonb),
                "array_agg" => match Elem::new(plain(arg_ty)) {
                    Some(e) => (AggFunc::ArrayAgg, DataType::Array(e.without_typmod())),
                    None => {
                        return Err(SqlError::unsupported("an array of more than one dimension"));
                    }
                },
                _ => return Err(no_func()),
            };
            if distinct {
                json::comparable(arg_ty, "an equality")?;
            }
            let arg = coerce(b, arg_ty, Coercion::Implicit)?;
            AggCall {
                func,
                arg: Some(arg),
                distinct,
                ty,
                separator,
                filter,
                order: Vec::new(),
            }
        };
        self.in_agg = nested;
        let order = self.agg_order(order, scope);
        self.in_agg = false;
        let mut order = order?;
        let arg = call.arg.as_ref();
        if distinct
            && order
                .iter()
                .any(|k| Some(&k.expr) != arg && Some(&k.expr) != call.separator.as_ref())
        {
            return Err(err(
                code::INVALID_COLUMN_REFERENCE,
                "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list",
            ));
        }
        // The order of the rows shows in no other aggregate's result.
        if matches!(call.func, AggFunc::ArrayAgg | AggFunc::JsonAgg)
            && distinct
            && order.is_empty()
            && let Some(arg) = &call.arg
        {
            // Duplicates are found by sorting in PostgreSQL.
            order.push(SortKey {
                expr: arg.clone(),
                desc: false,
                nulls_first: false,
            });
        }
        let ty = Ty::Known(call.ty);
        if call.func.collects() {
            call.order = order;
        }
        self.no_sets_since(sets, "aggregate arguments")?;
        Ok((call, ty))
    }
}

fn wildcard_plain(o: &ast::WildcardAdditionalOptions) -> bool {
    o.opt_ilike.is_none()
        && o.opt_exclude.is_none()
        && o.opt_except.is_none()
        && o.opt_replace.is_none()
        && o.opt_rename.is_none()
}

fn ordinal(n: &str, len: usize, what: &str) -> Result<usize> {
    match n.parse::<usize>() {
        Ok(k) if (1..=len).contains(&k) => Ok(k - 1),
        _ => Err(err(
            code::INVALID_COLUMN_REFERENCE,
            format!("{what} position {n} is not in select list"),
        )),
    }
}

/// The CTE `name`'s columns renamed by its column list.
fn rename_columns(name: &str, columns: &mut [OutCol], alias: &ast::TableAlias) -> Result<()> {
    let (_, names) = aliased(
        name,
        columns.iter().map(|c| c.name.clone()).collect(),
        Some(alias),
    )?;
    for (col, n) in columns.iter_mut().zip(names) {
        col.name = n;
    }
    Ok(())
}

/// UNION without ALL: duplicates removed.
fn distinct_unless(all: bool, plan: Plan) -> Plan {
    if all {
        plan
    } else {
        Plan::Distinct {
            input: Box::new(plan),
        }
    }
}

fn set_order_error() -> SqlError {
    err(
        code::FEATURE_NOT_SUPPORTED,
        "invalid UNION/INTERSECT/EXCEPT ORDER BY clause: only result column names or positions can be used",
    )
}

/// The position of column `name` (of `table`, if given) in `scope`:
/// `None` if `scope` has no such column (with `table`, no such table);
/// an error if it is ambiguous or `table` has no such column.
fn find_column(
    scope: &Scope,
    table: Option<&String>,
    name: &str,
    full: &str,
) -> Result<Option<usize>> {
    if let Some(t) = table
        && !scope.cols.iter().any(|c| &c.table == t)
    {
        return Ok(None);
    }
    let hits: Vec<usize> = scope
        .cols
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name == name && table.map_or(!c.merged, |t| &c.table == t))
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [i] => Ok(Some(*i)),
        [] if table.is_some() => Err(err(
            code::UNDEFINED_COLUMN,
            format!("column \"{full}\" does not exist"),
        )),
        // The row of a function whose result is one value is that value.
        [] => Ok((scope.cols.iter()).position(|c| c.scalar && c.table == name)),
        _ => Err(err(
            code::AMBIGUOUS_COLUMN,
            format!("column reference \"{full}\" is ambiguous"),
        )),
    }
}

/// A subquery or CTE in FROM: its plan, with the output columns as the
/// columns of a table labeled `name` (or its alias).
fn derived(
    name: &str,
    alias: Option<&ast::TableAlias>,
    plan: Plan,
    columns: &[OutCol],
) -> Result<(Plan, Scope)> {
    let (label, names) = aliased(
        name,
        columns.iter().map(|c| c.name.clone()).collect(),
        alias,
    )?;
    let scope = scope_of(&label, names.into_iter().zip(columns.iter().map(|c| c.ty)));
    Ok((plan, scope))
}

/// The columns of a join: those of `a`, whose rows are `width` wide, then
/// those of `b`.
fn merge_scopes(mut a: Scope, width: usize, b: Scope) -> Result<Scope> {
    for c in &b.cols {
        if !c.table.is_empty() && a.cols.iter().any(|x| x.table == c.table) {
            return Err(err(
                code::DUPLICATE_ALIAS,
                format!("table name \"{}\" specified more than once", c.table),
            ));
        }
    }
    a.cols.extend(b.cols.into_iter().map(|c| ScopeCol {
        expr: c.expr.map_columns(&|i| i + width),
        ..c
    }));
    Ok(a)
}

/// The names two sides of a NATURAL join share, in the left side's order.
fn natural_names(l: &Scope, r: &Scope) -> Vec<String> {
    l.cols
        .iter()
        .filter(|c| !c.merged && r.cols.iter().any(|x| !x.merged && x.name == c.name))
        .map(|c| c.name.clone())
        .collect()
}

/// `JOIN ... USING (names)`: the join condition and the joined columns. As
/// in PostgreSQL, each named column comes first and once: the left side's,
/// the right side's in a right join, and whichever is not NULL in a full
/// join.
fn join_using(
    l: Scope,
    width: usize,
    r: Scope,
    kind: JoinKind,
    names: &[String],
) -> Result<(Option<Expr>, Scope)> {
    let split = l.cols.len();
    let mut joined = merge_scopes(l, width, r)?;
    let mut merged: Vec<ScopeCol> = Vec::new();
    let mut on: Option<Expr> = None;
    for name in names {
        if merged.iter().any(|m| m.name == *name) {
            return Err(err(
                code::DUPLICATE_COLUMN,
                format!("column name \"{name}\" appears more than once in USING clause"),
            ));
        }
        let find = |from: usize, to: usize, side: &str| {
            let mut hits = (from..to).filter(|&i| {
                let c = &joined.cols[i];
                !c.merged && c.name == *name
            });
            match (hits.next(), hits.next()) {
                (Some(i), None) => Ok(i),
                (None, _) => Err(err(
                    code::UNDEFINED_COLUMN,
                    format!(
                        "column \"{name}\" specified in USING clause does not exist in {side} table"
                    ),
                )),
                _ => Err(err(
                    code::AMBIGUOUS_COLUMN,
                    format!("common column name \"{name}\" appears more than once in {side} table"),
                )),
            }
        };
        let li = find(0, split, "left")?;
        let ri = find(split, joined.cols.len(), "right")?;
        let side = |i: usize| BExpr::known(joined.cols[i].expr.clone(), joined.cols[i].ty);
        let eq = binary(&ast::BinaryOperator::Eq, side(li), side(ri))?.expr;
        let ty = known(&common_type(&[&side(li).ty, &side(ri).ty], "JOIN/USING")?)?;
        on = Some(match on {
            None => eq,
            Some(o) => Expr::And(Box::new(o), Box::new(eq)),
        });
        let value = |i: usize| coerce(side(i), ty, Coercion::Implicit);
        let expr = match kind {
            JoinKind::Inner | JoinKind::Left => value(li)?,
            JoinKind::Right => value(ri)?,
            JoinKind::Full => Expr::Coalesce(vec![value(li)?, value(ri)?]),
        };
        merged.push(ScopeCol {
            table: String::new(),
            name: name.clone(),
            ty,
            expr,
            merged: false,
            scalar: false,
            one_char: false,
        });
        joined.cols[li].merged = true;
        joined.cols[ri].merged = true;
    }
    merged.append(&mut joined.cols);
    Ok((on, Scope { cols: merged }))
}

/// Whether an ORDER BY entry is descending and puts NULLs first.
fn sort_options(o: &ast::OrderByExpr) -> Result<(bool, bool)> {
    if o.with_fill.is_some() {
        return Err(SqlError::unsupported("WITH FILL"));
    }
    let desc = match o.options.sort {
        None | Some(ast::OrderBySort::Asc) => false,
        Some(ast::OrderBySort::Desc) => true,
        Some(ast::OrderBySort::Using(_)) => {
            return Err(SqlError::unsupported("ORDER BY USING"));
        }
    };
    Ok((desc, o.options.nulls_first.unwrap_or(desc)))
}

/// The function trim() stands for.
fn trim_name(w: Option<&ast::TrimWhereField>) -> &'static str {
    match w {
        None | Some(ast::TrimWhereField::Both) => "btrim",
        Some(ast::TrimWhereField::Leading) => "ltrim",
        Some(ast::TrimWhereField::Trailing) => "rtrim",
    }
}

/// A call of concat() or concat_ws(), whose separator is text.
fn concat(func: Func, args: Vec<BExpr>) -> Result<BExpr> {
    let args = args
        .into_iter()
        .enumerate()
        .map(|(i, a)| match a.ty {
            Ty::Known(DataType::Char(_)) if i == 0 && func == Func::ConcatWs => {
                coerce(a, DataType::Text, Coercion::Implicit)
            }
            Ty::Known(t) if is_text(t) || i > 0 || func == Func::Concat => Ok(a.expr),
            Ty::Known(t) => Err(err(
                code::UNDEFINED_FUNCTION,
                format!("function concat_ws({t}, ...) does not exist"),
            )),
            Ty::Unknown | Ty::Reg(_) => coerce(a, DataType::Text, Coercion::Implicit),
        })
        .collect::<Result<_>>()?;
    Ok(BExpr::known(Expr::Func { func, args }, DataType::Text))
}

/// A call of a function with a fixed signature ([`super::funcs`]).
fn builtin(name: &str, args: Vec<BExpr>) -> Result<BExpr> {
    let tys: Vec<Option<DataType>> = args
        .iter()
        .map(|a| match plain_ty(&a.ty) {
            Ty::Known(t) => Some(t),
            _ => None,
        })
        .collect();
    let Some(sig) = super::funcs::resolve(name, &tys) else {
        let tys: Vec<String> = args.iter().map(|a| a.ty.name()).collect();
        return Err(err(
            code::UNDEFINED_FUNCTION,
            format!("function {name}({}) does not exist", tys.join(", ")),
        ));
    };
    // PostgreSQL has numeric versions of these, with exact results.
    if matches!(
        sig.func,
        Func::Sqrt | Func::Power | Func::Exp | Func::Ln | Func::Log10
    ) && tys.iter().any(|t| matches!(t, Some(DataType::Numeric(_))))
    {
        return Err(SqlError::unsupported(format!(
            "{name}(numeric) (cast the argument to double precision)"
        )));
    }
    let args = args
        .into_iter()
        .zip(sig.args)
        .map(|(a, t)| coerce(a, *t, Coercion::Implicit))
        .collect::<Result<_>>()?;
    Ok(BExpr::known(
        Expr::Func {
            func: sig.func,
            args,
        },
        sig.ret,
    ))
}

/// The name PostgreSQL gives an unaliased output column (FigureColname).
fn column_name(e: &ast::Expr) -> String {
    use ast::Expr as E;
    match e {
        E::Identifier(i) => ident(i),
        E::CompoundIdentifier(p) => p.last().map(ident).unwrap_or_default(),
        E::Nested(inner) => column_name(inner),
        E::Function(f) => f
            .name
            .0
            .last()
            .and_then(|p| p.as_ident())
            .map(ident)
            .unwrap_or_default(),
        E::Cast {
            expr, data_type, ..
        } => match column_name(expr).as_str() {
            "?column?" => {
                match data_type_name(data_type).or_else(|| CastTo::column_name(data_type)) {
                    Some(n) => n.to_owned(),
                    None => "?column?".to_owned(),
                }
            }
            n => n.to_owned(),
        },
        E::TypedString(ts) => data_type_name(&ts.data_type)
            .unwrap_or("?column?")
            .to_owned(),
        E::Case { .. } => "case".to_owned(),
        E::Substring { .. } => "substring".to_owned(),
        E::Position { .. } => "position".to_owned(),
        E::Trim { trim_where, .. } => trim_name(trim_where.as_ref()).to_owned(),
        E::Floor { .. } => "floor".to_owned(),
        E::Ceil { .. } => "ceil".to_owned(),
        E::Extract { .. } => "extract".to_owned(),
        E::AtTimeZone { .. } => "timezone".to_owned(),
        E::Array(_) => "array".to_owned(),
        E::CompoundFieldAccess { root, access_chain } => {
            let field = access_chain.iter().rev().find_map(|a| match a {
                ast::AccessExpr::Dot(e) => Some(e),
                ast::AccessExpr::Subscript(_) => None,
            });
            column_name(field.unwrap_or(root))
        }
        _ => "?column?".to_owned(),
    }
}

/// PostgreSQL's internal type name (as used for column names of casts).
fn data_type_name(t: &ast::DataType) -> Option<&'static str> {
    let ty = match data_type(t).ok()? {
        DataType::Array(e) if !e.is_vector() => e.ty(),
        t => t,
    };
    Some(match ty {
        DataType::Array(_) => return None,
        DataType::Int2 => "int2",
        DataType::Int4 => "int4",
        DataType::Int8 => "int8",
        DataType::Bool => "bool",
        DataType::Float8 => "float8",
        DataType::Date => "date",
        DataType::Timestamp => "timestamp",
        DataType::TimestampTz => "timestamptz",
        DataType::Text => "text",
        DataType::Varchar(_) => "varchar",
        DataType::Char(_) => "bpchar",
        DataType::Numeric(_) => "numeric",
        DataType::Uuid => "uuid",
        DataType::Bytea => "bytea",
        DataType::Json => "json",
        DataType::Jsonb => "jsonb",
    })
}

fn literal(v: &ast::Value, negate: bool) -> Result<BExpr> {
    Ok(match v {
        ast::Value::Number(n, _) => {
            let text = if negate { format!("-{n}") } else { n.clone() };
            let integral = n.bytes().all(|b| b.is_ascii_digit());
            if integral {
                if let Ok(x) = text.parse::<i32>() {
                    return Ok(BExpr::known(Expr::Const(Value::Int4(x)), DataType::Int4));
                }
                if let Ok(x) = text.parse::<i64>() {
                    return Ok(BExpr::known(Expr::Const(Value::Int8(x)), DataType::Int8));
                }
            }
            // Other numeric literals (decimal, exponent, or too large for
            // bigint) are numeric, as in PostgreSQL.
            let n = Numeric::parse(&text)
                .map_err(|_| err(code::SYNTAX_ERROR, format!("invalid number {text}")))?;
            BExpr::known(Expr::Const(Value::Numeric(n)), NUMERIC)
        }
        ast::Value::SingleQuotedString(s) | ast::Value::EscapedStringLiteral(s) => BExpr {
            expr: Expr::Const(Value::Text(s.clone())),
            ty: Ty::Unknown,
        },
        ast::Value::Boolean(b) => BExpr::known(Expr::Const(Value::Bool(*b)), DataType::Bool),
        ast::Value::Null => BExpr {
            expr: Expr::Const(Value::Null),
            ty: Ty::Unknown,
        },
        other => return Err(SqlError::unsupported(format!("literal {other}"))),
    })
}

fn to_bool(b: BExpr, what: &str) -> Result<Expr> {
    match &b.ty {
        Ty::Known(DataType::Bool) | Ty::Unknown => coerce(b, DataType::Bool, Coercion::Implicit),
        t => Err(err(
            code::DATATYPE_MISMATCH,
            format!(
                "argument of {what} must be type boolean, not type {}",
                t.name()
            ),
        )),
    }
}

fn to_text(b: BExpr, what: &str) -> Result<Expr> {
    match &b.ty {
        Ty::Unknown => coerce(b, DataType::Text, Coercion::Implicit),
        // The padding of a CHAR value counts, but not that of a pattern.
        Ty::Known(DataType::Char(_)) if what == "LIKE pattern" => {
            coerce(b, DataType::Text, Coercion::Implicit)
        }
        Ty::Known(t) if is_string(*t) => Ok(b.expr),
        t => Err(err(
            code::UNDEFINED_FUNCTION,
            format!("operator does not exist: {} ~~ text ({what})", t.name()),
        )),
    }
}

/// The type of `e` over columns of types `columns` if it is a time; other
/// types may give None.
fn time_type(e: &Expr, columns: &[DataType]) -> Option<DataType> {
    let of = |e: &Expr| time_type(e, columns);
    match e {
        Expr::Column(i) => columns.get(*i).copied(),
        Expr::Const(Value::TimestampTz(_)) => Some(DataType::TimestampTz),
        Expr::Const(Value::Timestamp(_)) => Some(DataType::Timestamp),
        Expr::Const(Value::Date(_)) => Some(DataType::Date),
        Expr::Cast { to, .. } => Some(*to),
        Expr::Case { whens, otherwise } => whens
            .iter()
            .map(|(_, v)| v)
            .chain(otherwise.as_deref())
            .find_map(of),
        Expr::Coalesce(args) => args.iter().find_map(of),
        Expr::Func { func, args } => match func {
            Func::AtTimeZone => match args.get(1).and_then(of)? {
                DataType::TimestampTz => Some(DataType::Timestamp),
                _ => Some(DataType::TimestampTz),
            },
            Func::DateTrunc => args.get(1).and_then(of),
            Func::Greatest | Func::Least => args.iter().find_map(of),
            _ => None,
        },
        _ => None,
    }
}

/// Whether evaluating the node `e` itself reads the session's time zone.
fn depends_on_zone(e: &Expr, columns: &[DataType]) -> bool {
    use DataType as T;
    // An array depends on it as its elements do.
    let scalar = |t: T| match t {
        T::Array(e) => e.ty(),
        t => t,
    };
    let of = |e: &Expr| time_type(e, columns).map(scalar);
    let is_tz = |e: &Expr| of(e) == Some(T::TimestampTz);
    match e {
        Expr::Cast { arg, to, .. } => match &scalar(*to) {
            T::Date | T::Timestamp => is_tz(arg) || of(arg).is_none_or(is_string),
            T::TimestampTz => !is_tz(arg),
            to => is_string(*to) && is_tz(arg),
        },
        Expr::Func { func, args } => match func {
            // As PostgreSQL has it, whatever it shows.
            Func::ToChar => true,
            Func::DateTrunc if args.len() == 3 => false,
            Func::DateTrunc
            | Func::DatePart
            | Func::Extract
            | Func::Concat
            | Func::ConcatWs
            | Func::ArrayToString => args.iter().any(is_tz),
            _ => false,
        },
        _ => false,
    }
}

/// The error of ALTER COLUMN ... TYPE for a value without an assignment cast.
fn cannot_convert(e: SqlError, ty: DataType, what: &str) -> SqlError {
    if e.code != code::DATATYPE_MISMATCH {
        return e;
    }
    err(
        code::DATATYPE_MISMATCH,
        format!("{what} cannot be cast automatically to type {ty}"),
    )
}

/// The type in which an operator takes operands of types `a` and `b`.
fn operand_type(a: DataType, b: DataType) -> Option<DataType> {
    if let (DataType::Array(x), DataType::Array(y)) = (a, b) {
        // Those of varchar and of text have no operator in common.
        let array = if x.is_vector() { b } else { a };
        return (x.ty().oid() == y.ty().oid()).then_some(plain(array));
    }
    string_type(a, b)
        .or_else(|| wider(a, b))
        .or_else(|| (a == b).then_some(a))
}

/// The type both sides of a comparison are converted to.
fn comparison_type(t: Ty) -> Result<DataType> {
    match t {
        Ty::Known(k) if is_text(k) => Ok(DataType::Text),
        Ty::Known(k) => {
            json::comparable(k, "an equality")?;
            Ok(plain(k))
        }
        Ty::Unknown => Ok(DataType::Text),
        Ty::Reg(_) => Ok(DataType::Int8),
    }
}

/// `date + integer`, `integer + date`, `date - integer` (dates) and
/// `date - date` (a number of days); None for other operands.
fn date_arithmetic(op: BinOp, l: &BExpr, r: &BExpr) -> Result<Option<BExpr>> {
    const DATE: Ty = Ty::Known(DataType::Date);
    let int = |t: &Ty| matches!(t, Ty::Known(DataType::Int2 | DataType::Int4));
    let (lt, rt, ty) = match op {
        BinOp::Add if l.ty == DATE && int(&r.ty) => {
            (DataType::Date, DataType::Int4, DataType::Date)
        }
        BinOp::Add if int(&l.ty) && r.ty == DATE => {
            (DataType::Int4, DataType::Date, DataType::Date)
        }
        BinOp::Sub if l.ty == DATE && int(&r.ty) => {
            (DataType::Date, DataType::Int4, DataType::Date)
        }
        BinOp::Sub
            if (l.ty == DATE || r.ty == DATE)
                && [&l.ty, &r.ty]
                    .iter()
                    .all(|t| matches!(t, Ty::Unknown) || **t == DATE) =>
        {
            (DataType::Date, DataType::Date, DataType::Int4)
        }
        _ => return Ok(None),
    };
    let l = coerce(l.clone(), lt, Coercion::Implicit)?;
    let r = coerce(r.clone(), rt, Coercion::Implicit)?;
    if let (Expr::Const(a), Expr::Const(b)) = (&l, &r)
        && !a.is_null()
        && !b.is_null()
    {
        // Folded, so that an index serves `d >= current_date - 7`.
        return Ok(Some(BExpr::known(
            Expr::Const(super::expr::arith(op, a, b)?),
            ty,
        )));
    }
    Ok(Some(BExpr::known(
        Expr::Binary {
            op,
            l: Box::new(l),
            r: Box::new(r),
        },
        ty,
    )))
}

/// The operator `OPERATOR(pg_catalog.x)` names.
fn named_operator(name: &[String]) -> Result<ast::BinaryOperator> {
    use ast::BinaryOperator as B;
    let (schema, op) = match name {
        [op] => (None, op),
        [schema, op] => (Some(schema), op),
        _ => (None, &String::new()),
    };
    Ok(match op.as_str() {
        _ if schema.is_some_and(|s| !s.eq_ignore_ascii_case("pg_catalog")) => {
            return Err(err(
                code::UNDEFINED_FUNCTION,
                format!("operator does not exist: {}", name.join(".")),
            ));
        }
        "=" => B::Eq,
        "<>" => B::NotEq,
        "<" => B::Lt,
        "<=" => B::LtEq,
        ">" => B::Gt,
        ">=" => B::GtEq,
        "+" => B::Plus,
        "-" => B::Minus,
        "*" => B::Multiply,
        "/" => B::Divide,
        "%" => B::Modulo,
        "&" => B::BitwiseAnd,
        "|" => B::BitwiseOr,
        "#" => B::PGBitwiseXor,
        "||" => B::StringConcat,
        "~" => B::PGRegexMatch,
        "~*" => B::PGRegexIMatch,
        "!~" => B::PGRegexNotMatch,
        "!~*" => B::PGRegexNotIMatch,
        "@>" => B::AtArrow,
        "<@" => B::ArrowAt,
        "&&" => B::PGOverlap,
        _ => {
            return Err(SqlError::unsupported(format!(
                "operator {}",
                name.join(".")
            )));
        }
    })
}

/// `l ~ r` and its variants.
fn regex_match(l: BExpr, r: BExpr, negated: bool, case_insensitive: bool) -> Result<BExpr> {
    let textish = |t: &Ty| matches!(t, Ty::Unknown) || matches!(t, Ty::Known(k) if is_string(*k));
    if !textish(&l.ty) || !textish(&r.ty) {
        let op = match (negated, case_insensitive) {
            (false, false) => "~",
            (false, true) => "~*",
            (true, false) => "!~",
            (true, true) => "!~*",
        };
        return Err(err(
            code::UNDEFINED_FUNCTION,
            format!(
                "operator does not exist: {} {op} {}",
                l.ty.name(),
                r.ty.name()
            ),
        ));
    }
    let arg = to_text(l, "regular expression match")?;
    let pattern = match &r.ty {
        // The padding of a CHAR value is not part of a pattern.
        Ty::Known(DataType::Char(_)) => coerce(r, DataType::Text, Coercion::Implicit)?,
        _ => to_text(r, "regular expression")?,
    };
    let compiled = match &pattern {
        Expr::Const(Value::Text(p)) => Some(Arc::new(Regex::new(p, case_insensitive)?)),
        _ => None,
    };
    Ok(BExpr::known(
        Expr::Regex {
            arg: Box::new(arg),
            pattern: Box::new(pattern),
            negated,
            case_insensitive,
            compiled,
        },
        DataType::Bool,
    ))
}

/// Whether `op` is the operator written `symbol`, by name or not.
fn is_operator(op: &ast::BinaryOperator, symbol: &str) -> bool {
    match op {
        ast::BinaryOperator::PGCustomBinaryOperator(name) => {
            named_operator(name).is_ok_and(|op| is_operator(&op, symbol))
        }
        op => op.to_string() == symbol,
    }
}

fn binary(op: &ast::BinaryOperator, l: BExpr, r: BExpr) -> Result<BExpr> {
    use ast::BinaryOperator as B;
    match op {
        B::PGCustomBinaryOperator(name) => return binary(&named_operator(name)?, l, r),
        B::PGRegexMatch => return regex_match(l, r, false, false),
        B::PGRegexIMatch => return regex_match(l, r, false, true),
        B::PGRegexNotMatch => return regex_match(l, r, true, false),
        B::PGRegexNotIMatch => return regex_match(l, r, true, true),
        B::Arrow
        | B::LongArrow
        | B::HashArrow
        | B::HashLongArrow
        | B::Question
        | B::QuestionPipe
        | B::QuestionAnd
        | B::HashMinus => return json::operator(&op.to_string(), l, r),
        B::AtArrow | B::ArrowAt | B::StringConcat | B::Minus
            if [&l.ty, &r.ty].contains(&&Ty::Known(DataType::Jsonb))
                && (*op != B::StringConcat
                    || [&l.ty, &r.ty].iter().all(|t| {
                        matches!(t, Ty::Unknown | Ty::Known(DataType::Jsonb | DataType::Json))
                    })) =>
        {
            return json::operator(&op.to_string(), l, r);
        }
        B::AtArrow => return array_operator(Func::ArrayContains, "@>", l, r),
        B::PGOverlap => return array_operator(Func::ArrayOverlap, "&&", l, r),
        B::ArrowAt => {
            // `a <@ b` is `b @> a`.
            return array_operator(Func::ArrayContains, "<@", l, r);
        }
        _ => {}
    }
    let bop = match op {
        B::Plus => BinOp::Add,
        B::Minus => BinOp::Sub,
        B::Multiply => BinOp::Mul,
        B::Divide => BinOp::Div,
        B::Modulo => BinOp::Mod,
        B::BitwiseAnd => BinOp::BitAnd,
        B::BitwiseOr => BinOp::BitOr,
        B::PGBitwiseXor => BinOp::BitXor,
        B::Eq => BinOp::Eq,
        B::NotEq => BinOp::NotEq,
        B::Lt => BinOp::Lt,
        B::LtEq => BinOp::LtEq,
        B::Gt => BinOp::Gt,
        B::GtEq => BinOp::GtEq,
        B::StringConcat => BinOp::Concat,
        B::And | B::Or => {
            let what = if matches!(op, B::And) { "AND" } else { "OR" };
            let a = Box::new(to_bool(l, what)?);
            let b = Box::new(to_bool(r, what)?);
            let e = if matches!(op, B::And) {
                Expr::And(a, b)
            } else {
                Expr::Or(a, b)
            };
            return Ok(BExpr::known(e, DataType::Bool));
        }
        other => return Err(SqlError::unsupported(format!("operator {other}"))),
    };
    let array = |t: &Ty| matches!(t, Ty::Known(DataType::Array(_)));
    if bop == BinOp::Concat && (array(&l.ty) || array(&r.ty)) {
        return concat_arrays(l, r);
    }
    let (l, r) = if bop == BinOp::Concat {
        (l, r)
    } else {
        let plain = |b: BExpr| BExpr {
            ty: plain_ty(&b.ty),
            expr: b.expr,
        };
        (plain(l), plain(r))
    };
    let no_op = |l: &Ty, r: &Ty| {
        err(
            code::UNDEFINED_FUNCTION,
            format!(
                "operator does not exist: {} {} {}",
                l.name(),
                bop.symbol(),
                r.name()
            ),
        )
    };
    if bop != BinOp::Concat && [&l.ty, &r.ty].contains(&&Ty::Known(DataType::Json)) {
        return Err(no_op(&l.ty, &r.ty));
    }
    let mk = |l: Expr, r: Expr| Expr::Binary {
        op: bop,
        l: Box::new(l),
        r: Box::new(r),
    };
    if bop == BinOp::Concat {
        const BYTEA: Ty = Ty::Known(DataType::Bytea);
        if [&l.ty, &r.ty]
            .iter()
            .all(|t| matches!(t, Ty::Unknown) || **t == BYTEA)
            && (l.ty == BYTEA || r.ty == BYTEA)
        {
            let l = coerce(l, DataType::Bytea, Coercion::Implicit)?;
            let r = coerce(r, DataType::Bytea, Coercion::Implicit)?;
            return Ok(BExpr::known(mk(l, r), DataType::Bytea));
        }
        // text || anything (anytextcat); unknown || unknown is text.
        let textish =
            |t: &Ty| matches!(t, Ty::Unknown) || matches!(t, Ty::Known(k) if is_string(*k));
        if !textish(&l.ty) && !textish(&r.ty) {
            return Err(no_op(&l.ty, &r.ty));
        }
        let lt = coerce(l, DataType::Text, Coercion::Explicit)?;
        let rt = coerce(r, DataType::Text, Coercion::Explicit)?;
        return Ok(BExpr::known(mk(lt, rt), DataType::Text));
    }
    if let Some(e) = date_arithmetic(bop, &l, &r)? {
        return Ok(e);
    }
    // Operand type: an unknown side takes the other side's type.
    let ty = match (&l.ty, &r.ty) {
        (Ty::Unknown, Ty::Unknown) => {
            if bop.is_comparison() {
                Ty::Known(DataType::Text)
            } else {
                return Err(err(
                    code::AMBIGUOUS_FUNCTION,
                    format!("operator is not unique: unknown {} unknown", bop.symbol()),
                ));
            }
        }
        (Ty::Unknown, t) | (t, Ty::Unknown) => t.clone(),
        (Ty::Known(a), Ty::Known(b)) => match operand_type(*a, *b) {
            Some(t) => Ty::Known(t),
            None => return Err(no_op(&l.ty, &r.ty)),
        },
        _ => return Err(no_op(&l.ty, &r.ty)),
    };
    let ty = comparison_type(ty)?;
    let bitwise = matches!(bop, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor);
    let valid = if bop.is_comparison() {
        true
    } else {
        match ty {
            DataType::Int2 | DataType::Int4 | DataType::Int8 => true,
            DataType::Numeric(_) => !bitwise,
            DataType::Float8 => !bitwise && bop != BinOp::Mod,
            _ => false,
        }
    };
    if !valid {
        let shown = Ty::Known(ty);
        return Err(no_op(&shown, &shown));
    }
    let result = if bop.is_comparison() {
        DataType::Bool
    } else {
        ty
    };
    Ok(BExpr::known(
        mk(
            coerce(l, ty, Coercion::Implicit)?,
            coerce(r, ty, Coercion::Implicit)?,
        ),
        result,
    ))
}
