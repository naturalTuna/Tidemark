//! System catalogs (DESIGN: catalog, r9/r10).
//!
//! The catalogs are ordinary MVCC heap tables with B+Tree indexes, so DDL
//! is transactional: creating or dropping a relation inserts or deletes
//! catalog rows inside the user's transaction, and relation files follow
//! the transaction outcome (pending deletes). Lookups of definitions go
//! through a shared cache of the latest committed catalogs (`cache`, step
//! 30); a transaction that has changed the catalogs reads them with its own
//! snapshot instead, so it sees its own uncommitted DDL.

mod alter;
mod cache;
mod predicate;
mod privilege;
pub mod schema;
mod sequence;
mod toast;
mod view;

pub use cache::CacheStats;
pub use predicate::{IndexPredicate, PredicateBinder, RowTest};
pub use privilege::{Grant, PUBLIC_OID, Privileges};
pub use sequence::{SequenceDef, SequenceInfo, SequenceType};
pub use view::ViewDef;

use std::ops::Bound;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;

use crate::access::btree::key::{KeyError, KeyOrder, TID_LEN, encode_key, encode_part};
use crate::access::btree::{
    BTree, BTreeError, EntrySorter, InsertOutcome, RootHint, SortSpace, UniqueCheck,
};
use crate::access::gin::GinOps;
use crate::access::heap::TmResult;
use crate::access::heap::{HeapError, HeapFile};
use crate::access::tuple::{
    Columns, Tid, TupleDesc, TupleError, deform_columns, deform_tuple, form_tuple,
};
use crate::access::visibility::Me;
use crate::buffer::{BufferPool, FlushControl};
use crate::lock::LockMode;
use crate::storage::backend::{FenceSource, RelFileId, StorageBackend};
use crate::txn::{CommandId, Snapshot, Transaction, TransactionError, TransactionManager, Xid};

use crate::types::{DataType, Value};
use crate::wal::{Engine, RecoveryError, WalConfig};
use cache::{CatalogCache, Entry, Key};

use schema::*;

/// Errors from catalog operations.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error(transparent)]
    Heap(#[from] HeapError),

    #[error(transparent)]
    BTree(#[from] BTreeError),

    #[error("data type {ty} has no default operator class for access method \"{method}\"")]
    NoOperatorClass { ty: DataType, method: &'static str },

    /// From binding or evaluating a partial index's condition.
    #[error("{0}")]
    Predicate(Box<dyn std::error::Error + Send + Sync>),

    #[error(transparent)]
    Tuple(#[from] TupleError),

    #[error(transparent)]
    Toast(#[from] crate::access::toast::ToastError),

    #[error(transparent)]
    Sequence(#[from] crate::access::sequence::SequenceError),

    #[error(transparent)]
    Key(#[from] KeyError),

    #[error(transparent)]
    Transaction(#[from] TransactionError),

    #[error(transparent)]
    Recovery(#[from] RecoveryError),

    #[error(transparent)]
    Vacuum(#[from] crate::vacuum::VacuumError),

    #[error(transparent)]
    Interrupted(#[from] crate::interrupt::Interrupted),

    #[error("relation \"{0}\" already exists")]
    DuplicateRelation(String),

    #[error("relation \"{0}\" does not exist")]
    UndefinedRelation(String),

    #[error("duplicate key value violates unique constraint \"{0}\"")]
    UniqueViolation(String),

    /// Rows already in the table are duplicates.
    #[error("could not create unique index \"{0}\"")]
    DuplicateRows(String),

    #[error("column \"{0}\" does not exist")]
    UndefinedColumn(String),

    #[error("constraint \"{name}\" for relation \"{table}\" already exists")]
    DuplicateConstraint { name: String, table: String },

    #[error("multiple primary keys for table \"{0}\" are not allowed")]
    MultiplePrimaryKeys(String),

    #[error("column \"{0}\" named in key does not exist")]
    KeyColumnMissing(String),

    #[error("cannot drop index {index} because constraint {index} on table {table} requires it")]
    IndexRequiredByConstraint { index: String, table: String },

    #[error("{0}")]
    InvalidForeignKey(String),

    #[error(
        "foreign key constraint \"{name}\" cannot be implemented: key columns \"{child}\" and \"{parent}\" are of incompatible types: {child_ty} and {parent_ty}"
    )]
    ForeignKeyTypes {
        name: String,
        child: String,
        parent: String,
        child_ty: DataType,
        parent_ty: DataType,
    },

    #[error("cannot drop {what} because other objects depend on it")]
    DependentObjects { what: String },

    #[error("role \"{0}\" already exists")]
    DuplicateUser(String),

    #[error("role \"{0}\" does not exist")]
    UndefinedUser(String),

    /// The role was dropped while a statement was about to refer to it.
    #[error("role with OID {0} was concurrently dropped")]
    UndefinedUserOid(u32),

    #[error("cannot drop role {0} because it is required by the database system")]
    RequiredUser(String),

    #[error("role \"{name}\" cannot be dropped because some objects depend on it: {objects}")]
    UserHasObjects { name: String, objects: String },

    /// Another transaction changed or deleted the catalog row first
    /// (PostgreSQL's wording).
    #[error("tuple concurrently updated")]
    ConcurrentUpdate,

    #[error("corrupt catalog: {0}")]
    Corrupt(&'static str),

    /// A change was asked of the catalogs of a reader node.
    #[error("cannot change the catalogs of a read-only node")]
    ReadOnly,
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, CatalogError>;

/// Kind of a relation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelKind {
    Table,
    Index,
    Sequence,
    View,
    /// The chunk table of a table (`access::toast`).
    Toast,
}

impl RelKind {
    /// The word for it in messages.
    pub fn name(self) -> &'static str {
        match self {
            RelKind::Table => "table",
            RelKind::Index => "index",
            RelKind::Sequence => "sequence",
            RelKind::View => "view",
            RelKind::Toast => "chunk table",
        }
    }
}

/// A column of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub ty: DataType,
    pub not_null: bool,
    /// DEFAULT expression as SQL text.
    pub default: Option<String>,
    /// GENERATED ... AS IDENTITY; `default` takes the next value then.
    pub identity: Option<Identity>,
}

/// When an identity column takes a value given to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// Only with OVERRIDING SYSTEM VALUE.
    Always,
    ByDefault,
}

impl Column {
    /// A nullable column without default.
    pub fn new(name: &str, ty: DataType) -> Self {
        Self {
            name: name.to_owned(),
            ty,
            not_null: false,
            default: None,
            identity: None,
        }
    }
}

/// Kind of a table constraint (sys_constraint.contype).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintKind {
    /// Columns (by name) of the primary key.
    PrimaryKey(Vec<String>),
    /// Columns of a UNIQUE constraint.
    Unique(Vec<String>),
    /// CHECK expression as SQL text.
    Check(String),
    /// FOREIGN KEY (columns) REFERENCES parent (parent_columns; its
    /// primary key if `None`).
    ForeignKey {
        columns: Vec<String>,
        parent: String,
        parent_columns: Option<Vec<String>>,
        on_delete: FkAction,
        on_update: FkAction,
    },
}

/// Referential action (PostgreSQL's confdeltype/confupdtype letters).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FkAction {
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl FkAction {
    pub fn letter(self) -> &'static str {
        match self {
            FkAction::NoAction => "a",
            FkAction::Restrict => "r",
            FkAction::Cascade => "c",
            FkAction::SetNull => "n",
            FkAction::SetDefault => "d",
        }
    }

    fn from_letter(s: &str) -> Result<Self> {
        Ok(match s {
            "a" => FkAction::NoAction,
            "r" => FkAction::Restrict,
            "c" => FkAction::Cascade,
            "n" => FkAction::SetNull,
            "d" => FkAction::SetDefault,
            _ => return Err(CatalogError::Corrupt("bad foreign key action")),
        })
    }
}

/// The referencing side of a foreign key as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignInfo {
    /// Referenced table OID.
    pub parent: u32,
    /// Referenced columns of the parent, 1-based, in the order of the
    /// referenced unique index (`ConstraintInfo::columns` matches them).
    pub parent_columns: Vec<u16>,
    pub on_delete: FkAction,
    pub on_update: FkAction,
}

/// A constraint to create with a table (names already chosen).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewConstraint {
    pub name: String,
    pub kind: ConstraintKind,
}

/// A constraint as stored in sys_constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintInfo {
    pub oid: u32,
    pub name: String,
    pub table: u32,
    /// Index enforcing a PRIMARY KEY or UNIQUE constraint.
    pub index: Option<u32>,
    /// Constrained columns, 1-based (empty for CHECK).
    pub columns: Vec<u16>,
    pub primary: bool,
    /// CHECK expression as SQL text.
    pub check: Option<String>,
    /// For a FOREIGN KEY: what it references (`index` is the referenced
    /// unique index).
    pub foreign: Option<ForeignInfo>,
}

/// A relation as described by sys_class (and sys_attribute for tables).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationInfo {
    pub oid: u32,
    pub name: String,
    pub kind: RelKind,
    pub rel: RelFileId,
    /// Columns in order (of a table or view).
    pub columns: Vec<Column>,
    /// The owning role's oid (0 for an index: its table's owner owns it).
    pub owner: u32,
    /// What a view stands for.
    pub view: Option<Arc<ViewDef>>,
    /// Where a table keeps the values too large for its rows.
    pub toast: Option<crate::access::toast::ToastInfo>,
}

impl RelationInfo {
    pub fn desc(&self) -> TupleDesc {
        TupleDesc {
            attrs: self.columns.iter().map(|c| c.ty).collect(),
        }
    }
}

/// An index as described by sys_index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    pub oid: u32,
    pub name: String,
    pub rel: RelFileId,
    pub table: u32,
    /// Indexed columns of the table, 1-based.
    pub columns: Vec<u16>,
    /// The order of each of them.
    pub order: Vec<KeyOrder>,
    /// Of an inverted index: how it makes keys of its one column. Such an
    /// index has any number of entries for a row, and serves only
    /// [`crate::access::gin::Search`].
    pub gin: Option<GinOps>,
    /// Of a partial index: which rows it has.
    pub predicate: Option<Arc<IndexPredicate>>,
    pub unique: bool,
    pub primary: bool,
    /// The index's root block as last seen, shared by every opener of this
    /// entry (see [`RootHint`]).
    pub root: Arc<RootHint>,
}

impl IndexInfo {
    /// Opens the index with this entry's shared root hint. Reads no page.
    pub fn open_tree(&self, pool: &Arc<BufferPool>) -> BTree {
        BTree::open_shared(self.rel, pool.clone(), self.root.clone())
    }
}

impl IndexInfo {
    /// The name of its access method.
    pub fn method(&self) -> &'static str {
        if self.gin.is_some() { "gin" } else { "btree" }
    }

    /// The keys of a row of `table` in this inverted index.
    pub fn gin_keys(&self, table: &RelationInfo, row: &[Value]) -> Result<Vec<Vec<u8>>> {
        let (Some(ops), &[c]) = (self.gin, self.columns.as_slice()) else {
            return Err(CatalogError::Corrupt("not an inverted index"));
        };
        let i = usize::from(c).wrapping_sub(1);
        match (table.columns.get(i), row.get(i)) {
            (Some(c), Some(v)) => Ok(ops.keys(c.ty, v)?),
            _ => Err(CatalogError::Corrupt("indkey out of range")),
        }
    }

    /// Whether the values of column `i` (0-based) have to stay in the row
    /// for this index: its keys are compared while pages are latched. Those
    /// of an inverted index are not.
    pub fn pins(&self, i: usize) -> bool {
        self.gin.is_none() && self.columns.iter().any(|&c| usize::from(c) == i + 1)
    }
}

/// What an index to be created is like.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexDef {
    /// Indexed columns of the table, 1-based.
    pub columns: Vec<u16>,
    /// The order of each of them.
    pub order: Vec<KeyOrder>,
    /// For an inverted index.
    pub gin: Option<GinOps>,
    pub unique: bool,
    /// The condition of a partial index as SQL text.
    pub predicate: Option<String>,
}

impl IndexDef {
    /// An index with ascending columns.
    pub fn plain(columns: Vec<u16>, unique: bool) -> Self {
        Self {
            order: vec![KeyOrder::default(); columns.len()],
            columns,
            gin: None,
            unique,
            predicate: None,
        }
    }
}

/// A user as stored in sys_user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub oid: u32,
    pub name: String,
    pub superuser: bool,
    pub can_login: bool,
    /// SCRAM verifier text; `None` if the user has no password.
    pub password: Option<String>,
    /// Sessions the user may have at once; `None` for no limit.
    pub connection_limit: Option<u32>,
    /// When the password expires, in microseconds since 2000 (UTC).
    pub valid_until: Option<i64>,
}

/// Changes to a user (ALTER ROLE); `None` keeps the current value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserChange {
    pub superuser: Option<bool>,
    pub can_login: Option<bool>,
    /// `Some(None)` removes the password.
    pub password: Option<Option<String>>,
    pub connection_limit: Option<Option<u32>>,
    pub valid_until: Option<Option<i64>>,
}

/// The superuser initdb creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapUser {
    pub name: String,
    /// SCRAM verifier text, or `None` for no password.
    pub password: Option<String>,
}

impl Default for BootstrapUser {
    /// `tidemark` without a password (the built-in session's user).
    fn default() -> Self {
        Self {
            name: "tidemark".to_owned(),
            password: None,
        }
    }
}

/// Creates a new cluster with its system catalogs (initdb) and the
/// default bootstrap user.
pub fn initdb(
    backend: Arc<dyn StorageBackend>,
    flush: Arc<dyn FlushControl>,
    cfg: WalConfig,
) -> Result<()> {
    initdb_with(backend, flush, cfg, &BootstrapUser::default())
}

/// Creates a new cluster whose bootstrap superuser is `user`.
pub fn initdb_with(
    backend: Arc<dyn StorageBackend>,
    flush: Arc<dyn FlushControl>,
    cfg: WalConfig,
    user: &BootstrapUser,
) -> Result<()> {
    let fence: Arc<dyn FenceSource> = flush.clone();
    crate::wal::initdb(backend.clone(), fence, cfg)?;
    let engine = Arc::new(Engine::start(backend, flush, cfg, 64)?);
    for (rel, _, _) in sys_tables() {
        engine.create_relation(rel)?;
    }
    for idx in SYS_INDEXES {
        engine.create_relation(idx.rel)?;
        BTree::create(idx.rel, engine.pool().clone())?;
    }
    let cat = Catalog::open(engine.clone())?;
    let (xid, cid) = (Xid::BOOTSTRAP, CommandId(0));
    for (rel, name, cols) in sys_tables() {
        cat.insert_row(
            SYS_CLASS,
            &class_row(
                rel.0,
                name,
                RELKIND_TABLE,
                rel,
                cols.len(),
                BOOTSTRAP_USER_OID,
            ),
            xid,
            cid,
        )?;
        for (i, (cname, ty)) in cols.iter().enumerate() {
            cat.insert_row(
                SYS_ATTRIBUTE,
                &attribute_row(rel.0, i + 1, &Column::new(cname, *ty)),
                xid,
                cid,
            )?;
        }
    }
    for idx in SYS_INDEXES {
        cat.insert_row(
            SYS_CLASS,
            &class_row(
                idx.rel.0,
                idx.name,
                RELKIND_INDEX,
                idx.rel,
                idx.columns.len(),
                0,
            ),
            xid,
            cid,
        )?;
        cat.insert_row(
            SYS_INDEX,
            &index_row(
                idx.rel.0,
                idx.table.0,
                &IndexDef::plain(idx.columns.to_vec(), idx.unique),
                false,
            ),
            xid,
            cid,
        )?;
    }
    cat.insert_row(
        SYS_USER,
        &user_row(&UserInfo {
            oid: BOOTSTRAP_USER_OID,
            name: user.name.clone(),
            superuser: true,
            can_login: true,
            password: user.password.clone(),
            connection_limit: None,
            valid_until: None,
        }),
        xid,
        cid,
    )?;
    drop(cat);
    engine.shutdown()?;
    Ok(())
}

fn class_row(
    oid: u32,
    name: &str,
    kind: &str,
    rel: RelFileId,
    natts: usize,
    owner: u32,
) -> Vec<Value> {
    vec![
        Value::Int8(i64::from(oid)),
        Value::Text(name.to_owned()),
        Value::Text(kind.to_owned()),
        Value::Int8(i64::from(rel.0)),
        Value::Int4(natts as i32),
        Value::Int8(i64::from(owner)),
    ]
}

fn attribute_row(relid: u32, attnum: usize, c: &Column) -> Vec<Value> {
    let (typid, typmod) = type_to_oid(c.ty);
    vec![
        Value::Int8(i64::from(relid)),
        Value::Int4(attnum as i32),
        Value::Text(c.name.clone()),
        Value::Int4(typid),
        Value::Int4(typmod),
        Value::Bool(c.not_null),
        c.default.clone().map_or(Value::Null, Value::Text),
        Value::Text(
            match c.identity {
                None => "",
                Some(Identity::Always) => "a",
                Some(Identity::ByDefault) => "d",
            }
            .to_owned(),
        ),
    ]
}

fn constraint_row(oid: u32, c: &ConstraintInfo) -> Vec<Value> {
    let contype = match (&c.check, &c.foreign, c.primary) {
        (Some(_), _, _) => CONTYPE_CHECK,
        (None, Some(_), _) => CONTYPE_FOREIGN,
        (None, None, true) => CONTYPE_PRIMARY,
        (None, None, false) => CONTYPE_UNIQUE,
    };
    let f = c.foreign.as_ref();
    vec![
        Value::Int8(i64::from(oid)),
        Value::Text(c.name.clone()),
        Value::Text(contype.to_owned()),
        Value::Int8(i64::from(c.table)),
        Value::Int8(i64::from(c.index.unwrap_or(0))),
        Value::Text(format_indkey(&c.columns)),
        c.check.clone().map_or(Value::Null, Value::Text),
        Value::Int8(f.map_or(0, |f| i64::from(f.parent))),
        Value::Text(f.map_or_else(String::new, |f| format_indkey(&f.parent_columns))),
        Value::Text(f.map_or("", |f| f.on_update.letter()).to_owned()),
        Value::Text(f.map_or("", |f| f.on_delete.letter()).to_owned()),
    ]
}

fn user_row(u: &UserInfo) -> Vec<Value> {
    vec![
        Value::Int8(i64::from(u.oid)),
        Value::Text(u.name.clone()),
        Value::Bool(u.superuser),
        Value::Bool(u.can_login),
        u.password.clone().map_or(Value::Null, Value::Text),
        // As in PostgreSQL, -1 is no limit.
        Value::Int4(
            u.connection_limit
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(-1),
        ),
        u.valid_until.map_or(Value::Null, Value::TimestampTz),
    ]
}

fn user_from_row(r: &[Value]) -> Result<UserInfo> {
    Ok(UserInfo {
        oid: int(r, 0)? as u32,
        name: text(r, 1)?,
        superuser: boolean(r, 2)?,
        can_login: boolean(r, 3)?,
        password: opt_text(r, 4)?,
        connection_limit: u32::try_from(int(r, 5)?).ok(),
        valid_until: match r.get(6) {
            Some(Value::TimestampTz(t)) => Some(*t),
            Some(Value::Null) => None,
            _ => return Err(CatalogError::Corrupt("bad valuntil")),
        },
    })
}

fn grant_from_row(r: &[Value]) -> Result<Grant> {
    Ok(Grant {
        table: int(r, 0)? as u32,
        grantee: int(r, 1)? as u32,
        privileges: Privileges::from_letters(&text(r, 2)?)?,
    })
}

fn index_row(indexrelid: u32, indrelid: u32, def: &IndexDef, primary: bool) -> Vec<Value> {
    vec![
        Value::Int8(i64::from(indexrelid)),
        Value::Int8(i64::from(indrelid)),
        Value::Text(format_indkey(&def.columns)),
        Value::Bool(def.unique),
        Value::Bool(primary),
        Value::Text(match def.gin {
            Some(ops) => format_gin(ops),
            None => format_indoption(&def.order),
        }),
        def.predicate.clone().map_or(Value::Null, Value::Text),
    ]
}

/// Key column types a foreign key can compare (after implicit casts).
pub fn compatible_key_types(a: DataType, b: DataType) -> bool {
    let text = |t| matches!(t, DataType::Text | DataType::Varchar(_) | DataType::Char(_));
    let num = |t| {
        matches!(
            t,
            DataType::Int2
                | DataType::Int4
                | DataType::Int8
                | DataType::Numeric(_)
                | DataType::Float8
        )
    };
    a == b || (text(a) && text(b)) || (num(a) && num(b))
}

/// The numbers of the columns named in a key.
fn attnums(cols: &[String], columns: &[Column]) -> Result<Vec<u16>> {
    cols.iter()
        .map(|c| {
            columns
                .iter()
                .position(|col| col.name == *c)
                .map(|i| (i + 1) as u16)
                .ok_or_else(|| CatalogError::KeyColumnMissing(c.clone()))
        })
        .collect()
}

/// The foreign key part of a sys_constraint row.
fn foreign_of(r: &[Value]) -> Result<Option<ForeignInfo>> {
    if text(r, 2)? != CONTYPE_FOREIGN {
        return Ok(None);
    }
    Ok(Some(ForeignInfo {
        parent: int(r, 7)? as u32,
        parent_columns: parse_indkey(&text(r, 8)?)?,
        on_update: FkAction::from_letter(&text(r, 9)?)?,
        on_delete: FkAction::from_letter(&text(r, 10)?)?,
    }))
}

fn desc_of(table: RelFileId) -> Result<TupleDesc> {
    Ok(match table {
        SYS_CLASS => class_desc(),
        SYS_ATTRIBUTE => attribute_desc(),
        SYS_INDEX => index_desc(),
        SYS_CONSTRAINT => constraint_desc(),
        SYS_USER => user_desc(),
        SYS_PRIVILEGE => privilege_desc(),
        SYS_SEQUENCE => sequence_desc(),
        SYS_VIEW => view_desc(),
        _ => return Err(CatalogError::Corrupt("not a system table")),
    })
}

/// Access to the system catalogs.
#[derive(Debug)]
pub struct Catalog {
    pool: Arc<BufferPool>,
    tm: Arc<dyn TransactionManager>,
    /// `None` on a reader node, whose catalogs are read-only.
    engine: Option<Arc<Engine>>,
    class: HeapFile,
    attribute: HeapFile,
    index: HeapFile,
    constraint: HeapFile,
    user: HeapFile,
    privilege: HeapFile,
    sequence: HeapFile,
    view: HeapFile,
    indexes: Vec<(SysIndex, BTree)>,
    /// `None` on a reader node: replayed catalog changes do not advance a
    /// generation there.
    cache: Option<CatalogCache>,
    /// Makes the conditions of partial indexes from their text.
    predicates: OnceLock<PredicateBinder>,
    sort_space: Mutex<SortSpace>,
}

/// What a catalog read sees: a snapshot and the reading transaction.
struct View {
    snap: Snapshot,
    me: Me,
}

impl View {
    /// The transaction's own view (its snapshot and uncommitted changes).
    fn of(txn: &mut Transaction) -> Self {
        Self {
            snap: txn.snapshot(),
            me: Me {
                xid: txn.xid(),
                cid: txn.command_id(),
            },
        }
    }
}

impl Catalog {
    pub fn open(engine: Arc<Engine>) -> Result<Self> {
        let tm: Arc<dyn TransactionManager> = engine.txn().clone();
        Self::open_on(engine.pool().clone(), tm, Some(engine))
    }

    /// The catalogs of a reader node: read through its `pool` with the
    /// snapshots of `tm`. Everything that changes them fails with
    /// [`CatalogError::ReadOnly`].
    pub fn open_read_only(pool: Arc<BufferPool>, tm: Arc<dyn TransactionManager>) -> Result<Self> {
        Self::open_on(pool, tm, None)
    }

    fn open_on(
        pool: Arc<BufferPool>,
        tm: Arc<dyn TransactionManager>,
        engine: Option<Arc<Engine>>,
    ) -> Result<Self> {
        let indexes = SYS_INDEXES
            .iter()
            .map(|i| Ok((*i, BTree::open(i.rel, pool.clone())?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            class: HeapFile::open(SYS_CLASS, pool.clone())?,
            attribute: HeapFile::open(SYS_ATTRIBUTE, pool.clone())?,
            index: HeapFile::open(SYS_INDEX, pool.clone())?,
            constraint: HeapFile::open(SYS_CONSTRAINT, pool.clone())?,
            user: HeapFile::open(SYS_USER, pool.clone())?,
            privilege: HeapFile::open(SYS_PRIVILEGE, pool.clone())?,
            sequence: HeapFile::open(SYS_SEQUENCE, pool.clone())?,
            view: HeapFile::open(SYS_VIEW, pool.clone())?,
            indexes,
            predicates: OnceLock::new(),
            sort_space: Mutex::default(),
            cache: engine.as_ref().map(|_| CatalogCache::default()),
            pool,
            tm,
            engine,
        })
    }

    /// The storage engine of a writer; [`CatalogError::ReadOnly`] on a
    /// reader node.
    pub fn engine(&self) -> Result<&Arc<Engine>> {
        self.engine.as_ref().ok_or(CatalogError::ReadOnly)
    }

    /// The buffer pool the relations are read through.
    pub fn pool(&self) -> &Arc<BufferPool> {
        &self.pool
    }

    /// Where transactions on these catalogs get snapshots and outcomes.
    pub fn txn_manager(&self) -> &Arc<dyn TransactionManager> {
        &self.tm
    }

    fn heap(&self, table: RelFileId) -> Result<&HeapFile> {
        Ok(match table {
            SYS_CLASS => &self.class,
            SYS_ATTRIBUTE => &self.attribute,
            SYS_INDEX => &self.index,
            SYS_CONSTRAINT => &self.constraint,
            SYS_USER => &self.user,
            SYS_PRIVILEGE => &self.privilege,
            SYS_SEQUENCE => &self.sequence,
            SYS_VIEW => &self.view,
            _ => return Err(CatalogError::Corrupt("not a system table")),
        })
    }

    fn sys_index(&self, rel: RelFileId) -> Result<&BTree> {
        self.indexes
            .iter()
            .find(|(i, _)| i.rel == rel)
            .map(|(_, t)| t)
            .ok_or(CatalogError::Corrupt("not a system index"))
    }

    /// Encodes the key of system index `idx` for a row of its table.
    fn key_for(idx: &SysIndex, row: &[Value]) -> Result<Vec<u8>> {
        let desc = desc_of(idx.table)?;
        let cols: Vec<usize> = idx.columns.iter().map(|&c| usize::from(c) - 1).collect();
        let types: Vec<DataType> = cols.iter().map(|&c| desc.attrs[c]).collect();
        let values: Vec<Value> = cols.iter().map(|&c| row[c].clone()).collect();
        let mut k = Vec::new();
        encode_key(&types, &values, &mut k)?;
        Ok(k)
    }

    /// Inserts a catalog row and its entries in the table's system indexes
    /// (no uniqueness check; used by bootstrap and after explicit checks).
    fn insert_row(&self, table: RelFileId, row: &[Value], xid: Xid, cid: CommandId) -> Result<Tid> {
        let t = form_tuple(&desc_of(table)?, row, xid, cid)?;
        let tid = self.heap(table)?.insert(&t)?;
        for (idx, tree) in &self.indexes {
            if idx.table == table {
                tree.insert(&Self::key_for(idx, row)?, tid)?;
            }
        }
        Ok(tid)
    }

    /// Rows of `table` visible to `txn` whose system index `idx` key starts
    /// with the encoding of `prefix` (typed as the index's first columns).
    fn lookup(
        &self,
        txn: &mut Transaction,
        idx: RelFileId,
        prefix_types: &[DataType],
        prefix: &[Value],
    ) -> Result<Vec<(Tid, Vec<Value>)>> {
        self.lookup_in(&View::of(txn), idx, prefix_types, prefix)
    }

    /// [`Catalog::lookup`] as `v` sees the catalogs.
    fn lookup_in(
        &self,
        v: &View,
        idx: RelFileId,
        prefix_types: &[DataType],
        prefix: &[Value],
    ) -> Result<Vec<(Tid, Vec<Value>)>> {
        let tree = self.sys_index(idx)?;
        let table = SYS_INDEXES
            .iter()
            .find(|i| i.rel == idx)
            .map(|i| i.table)
            .ok_or(CatalogError::Corrupt("not a system index"))?;
        let heap = self.heap(table)?;
        let desc = desc_of(table)?;
        let mut key = Vec::new();
        encode_key(prefix_types, prefix, &mut key)?;
        let mut out = Vec::new();
        for e in tree.scan(Bound::Included(key.clone()), Bound::Unbounded)? {
            let (k, tid) = e?;
            if !k.starts_with(&key) {
                break;
            }
            if let Some((tid, row)) = heap.fetch_visible(tid, &v.snap, &v.me, self.tm.as_ref())? {
                out.push((tid, deform_tuple(&desc, &row)?));
            }
        }
        Ok(out)
    }

    /// Inserts a catalog row for `txn`, checking its unique system indexes
    /// (waiting for transactions whose rows are in flux). On a duplicate,
    /// the transaction must be aborted (its heap row is left behind).
    fn insert_row_checked(
        &self,
        txn: &mut Transaction,
        table: RelFileId,
        row: &[Value],
        what: &str,
    ) -> Result<Tid> {
        let xid = txn.write_xid()?;
        self.mark_changed(txn);
        let t = form_tuple(&desc_of(table)?, row, xid, txn.command_id())?;
        let heap = self.heap(table)?;
        let tid = heap.insert_for(&t, txn)?;
        txn.count_insert(table.0);
        for (idx, tree) in &self.indexes {
            if idx.table != table {
                continue;
            }
            let key = Self::key_for(idx, row)?;
            if !idx.unique {
                tree.insert(&key, tid)?;
                continue;
            }
            loop {
                let check = |t| {
                    heap.unique_check(t, Some(xid), txn.tm(), &|_| true)
                        .map_err(|e| BTreeError::External(Box::new(e)))
                };
                match tree.insert_unique(&key, tid, &check)? {
                    InsertOutcome::Inserted => break,
                    InsertOutcome::Duplicate => {
                        return Err(CatalogError::DuplicateRelation(what.to_owned()));
                    }
                    InsertOutcome::Wait(x) => txn.wait_for(x)?,
                }
            }
        }
        Ok(tid)
    }

    /// Creates table `name` within `txn` (visible to others once `txn`
    /// commits; its file is deleted if `txn` aborts).
    pub fn create_table(
        &self,
        txn: &mut Transaction,
        name: &str,
        columns: &[Column],
    ) -> Result<RelationInfo> {
        self.create_table_with(txn, name, columns, &[], BOOTSTRAP_USER_OID)
    }

    /// Creates table `name`, owned by role `owner`, with `constraints`:
    /// PRIMARY KEY and UNIQUE get
    /// their unique index (named like the constraint), PRIMARY KEY columns
    /// become NOT NULL, CHECK expressions are stored as given.
    pub fn create_table_with(
        &self,
        txn: &mut Transaction,
        name: &str,
        columns: &[Column],
        constraints: &[NewConstraint],
        owner: u32,
    ) -> Result<RelationInfo> {
        self.lock_user(txn, owner, LockMode::AccessShare)?;
        let mut columns = columns.to_vec();
        let mut primary = false;
        for (i, c) in constraints.iter().enumerate() {
            if constraints[..i].iter().any(|d| d.name == c.name) {
                return Err(CatalogError::DuplicateConstraint {
                    name: c.name.clone(),
                    table: name.to_owned(),
                });
            }
            match &c.kind {
                ConstraintKind::PrimaryKey(cols) => {
                    if primary {
                        return Err(CatalogError::MultiplePrimaryKeys(name.to_owned()));
                    }
                    primary = true;
                    for a in attnums(cols, &columns)? {
                        columns[usize::from(a) - 1].not_null = true;
                    }
                }
                ConstraintKind::Unique(cols) => {
                    attnums(cols, &columns)?;
                }
                ConstraintKind::Check(_) => {}
                ConstraintKind::ForeignKey { columns: cols, .. } => {
                    attnums(cols, &columns)?;
                }
            }
        }
        let columns = &columns[..];
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let rel = RelFileId(oid);
        self.insert_row_checked(
            txn,
            SYS_CLASS,
            &class_row(oid, name, RELKIND_TABLE, rel, columns.len(), owner),
            name,
        )?;
        for (i, c) in columns.iter().enumerate() {
            self.insert_row_checked(txn, SYS_ATTRIBUTE, &attribute_row(oid, i + 1, c), name)?;
        }
        self.engine()?.create_relation(rel)?;
        txn.drop_on_abort(rel);
        txn.lock_relation(rel, LockMode::AccessExclusive)?;
        txn.next_command();
        let mut info = RelationInfo {
            oid,
            name: name.to_owned(),
            kind: RelKind::Table,
            rel,
            columns: columns.to_vec(),
            owner,
            view: None,
            toast: None,
        };
        if info.lacks_toast() {
            info.toast = self.create_toast(txn, &info)?;
        }
        for c in constraints {
            self.add_constraint(txn, &info, c)?;
        }
        txn.next_command();
        Ok(info)
    }

    /// Adds a constraint to `info`, which the caller has locked
    /// AccessExclusive: PRIMARY KEY (whose columns must be NOT NULL already)
    /// and UNIQUE build their index over the rows there are; the others do
    /// not look at the rows.
    pub fn add_constraint(
        &self,
        txn: &mut Transaction,
        info: &RelationInfo,
        c: &NewConstraint,
    ) -> Result<ConstraintInfo> {
        let mut con = ConstraintInfo {
            oid: 0,
            name: c.name.clone(),
            table: info.oid,
            index: None,
            columns: Vec::new(),
            primary: false,
            check: None,
            foreign: None,
        };
        match &c.kind {
            ConstraintKind::PrimaryKey(cols) | ConstraintKind::Unique(cols) => {
                con.columns = attnums(cols, &info.columns)?;
                con.primary = matches!(c.kind, ConstraintKind::PrimaryKey(_));
                let idx = self.build_index(
                    txn,
                    &c.name,
                    info,
                    IndexDef::plain(con.columns.clone(), true),
                    con.primary,
                )?;
                con.index = Some(idx.oid);
            }
            ConstraintKind::Check(expr) => con.check = Some(expr.clone()),
            ConstraintKind::ForeignKey {
                columns: cols,
                parent,
                parent_columns,
                on_delete,
                on_update,
            } => {
                let (child_cols, index, foreign) = self.resolve_foreign_key(
                    txn,
                    info,
                    &c.name,
                    &attnums(cols, &info.columns)?,
                    parent,
                    parent_columns.as_deref(),
                )?;
                con.columns = child_cols;
                con.index = Some(index);
                con.foreign = Some(ForeignInfo {
                    on_delete: *on_delete,
                    on_update: *on_update,
                    ..foreign
                });
            }
        }
        let coid = self.engine()?.allocate_oid()?;
        self.insert_row_checked(txn, SYS_CONSTRAINT, &constraint_row(coid, &con), &c.name)?;
        // Later constraints (a self-referencing foreign key) see it.
        txn.next_command();
        con.oid = coid;
        Ok(con)
    }

    /// Constraints of the table with OID `table`, by OID.
    pub fn constraints_of(&self, txn: &mut Transaction, table: u32) -> Result<Vec<ConstraintInfo>> {
        match self.cached(txn, Key::Constraints(table), |v| {
            Ok(Entry::Constraints(self.load_constraints(v, table)?))
        })? {
            Entry::Constraints(c) => Ok(c),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    fn load_constraints(&self, v: &View, table: u32) -> Result<Vec<ConstraintInfo>> {
        let rows = self.lookup_in(
            v,
            SYS_CONSTRAINT_CONRELID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(table))],
        )?;
        let mut out = Vec::new();
        for (_, r) in rows {
            let index = int(&r, 4)? as u32;
            out.push(ConstraintInfo {
                oid: int(&r, 0)? as u32,
                name: text(&r, 1)?,
                table: int(&r, 3)? as u32,
                index: (index != 0).then_some(index),
                columns: parse_indkey(&text(&r, 5)?)?,
                primary: text(&r, 2)? == CONTYPE_PRIMARY,
                check: opt_text(&r, 6)?,
                foreign: foreign_of(&r)?,
            });
        }
        out.sort_by_key(|c| c.oid);
        Ok(out)
    }

    /// Foreign keys (of any table) referencing the table with OID
    /// `parent`, by OID. (sys_constraint has no index on confrelid; it is
    /// scanned.)
    pub fn referencing(&self, txn: &mut Transaction, parent: u32) -> Result<Vec<ConstraintInfo>> {
        match self.cached(txn, Key::Referencing(parent), |v| {
            Ok(Entry::Constraints(self.load_referencing(v, parent)?))
        })? {
            Entry::Constraints(c) => Ok(c),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    fn load_referencing(&self, v: &View, parent: u32) -> Result<Vec<ConstraintInfo>> {
        let mut out = Vec::new();
        for r in self
            .heap(SYS_CONSTRAINT)?
            .scan_mvcc(v.snap.clone(), v.me, self.tm.as_ref())?
        {
            let r = deform_tuple(&constraint_desc(), &r?.1)?;
            let Some(foreign) = foreign_of(&r)? else {
                continue;
            };
            if foreign.parent != parent {
                continue;
            }
            let index = int(&r, 4)? as u32;
            out.push(ConstraintInfo {
                oid: int(&r, 0)? as u32,
                name: text(&r, 1)?,
                table: int(&r, 3)? as u32,
                index: (index != 0).then_some(index),
                columns: parse_indkey(&text(&r, 5)?)?,
                primary: false,
                check: None,
                foreign: Some(foreign),
            });
        }
        out.sort_by_key(|c| c.oid);
        Ok(out)
    }

    /// Finds the unique index of `parent` a foreign key references and
    /// orders the key columns like it: (child columns, index OID, info).
    fn resolve_foreign_key(
        &self,
        txn: &mut Transaction,
        child: &RelationInfo,
        name: &str,
        child_cols: &[u16],
        parent: &str,
        parent_columns: Option<&[String]>,
    ) -> Result<(Vec<u16>, u32, ForeignInfo)> {
        let p = if parent == child.name {
            child.clone()
        } else {
            let p = self
                .lookup_relation(txn, parent)?
                .filter(|r| r.kind == RelKind::Table)
                .ok_or_else(|| CatalogError::UndefinedRelation(parent.to_owned()))?;
            // Keeps the parent's definition stable (PostgreSQL takes
            // ShareRowExclusive on the referenced table).
            txn.lock_relation(RelFileId(p.oid), LockMode::ShareRowExclusive)?;
            p
        };
        let parent_cols: Vec<u16> = match parent_columns {
            Some(names) => names
                .iter()
                .map(|n| {
                    p.columns
                        .iter()
                        .position(|c| c.name == *n)
                        .map(|i| (i + 1) as u16)
                        .ok_or_else(|| CatalogError::KeyColumnMissing(n.clone()))
                })
                .collect::<Result<_>>()?,
            None => self
                .constraints_of(txn, p.oid)?
                .into_iter()
                .find(|c| c.primary)
                .map(|c| c.columns)
                .ok_or_else(|| {
                    CatalogError::InvalidForeignKey(format!(
                        "there is no primary key for referenced table \"{}\"",
                        p.name
                    ))
                })?,
        };
        if parent_cols.len() != child_cols.len() {
            return Err(CatalogError::InvalidForeignKey(
                "number of referencing and referenced columns for foreign key disagree".into(),
            ));
        }
        let mut wanted = parent_cols.clone();
        wanted.sort_unstable();
        let index = self
            .indexes_of(txn, p.oid)?
            .into_iter()
            .find(|i| {
                let mut cols = i.columns.clone();
                cols.sort_unstable();
                i.unique && i.predicate.is_none() && cols == wanted
            })
            .ok_or_else(|| {
                CatalogError::InvalidForeignKey(format!(
                    "there is no unique constraint matching given keys for referenced table \"{}\"",
                    p.name
                ))
            })?;
        // Order the pairs like the index columns.
        let mut ordered_child = Vec::new();
        for ic in &index.columns {
            let k = parent_cols
                .iter()
                .position(|c| c == ic)
                .ok_or(CatalogError::Corrupt("index column not in key"))?;
            let (cc, pc) = (child_cols[k], *ic);
            let ct = &child.columns[usize::from(cc) - 1];
            let pt = &p.columns[usize::from(pc) - 1];
            if !compatible_key_types(ct.ty, pt.ty) {
                return Err(CatalogError::ForeignKeyTypes {
                    name: name.to_owned(),
                    child: ct.name.clone(),
                    parent: pt.name.clone(),
                    child_ty: ct.ty,
                    parent_ty: pt.ty,
                });
            }
            ordered_child.push(cc);
        }
        Ok((
            ordered_child,
            index.oid,
            ForeignInfo {
                parent: p.oid,
                parent_columns: index.columns.clone(),
                on_delete: FkAction::NoAction,
                on_update: FkAction::NoAction,
            },
        ))
    }

    /// A free relation name: `base`, else `base1`, `base2`, ...
    /// (PostgreSQL's ChooseRelationName).
    pub fn choose_relation_name(&self, txn: &mut Transaction, base: &str) -> Result<String> {
        let mut n = base.to_owned();
        let mut k = 0;
        while self.lookup_relation(txn, &n)?.is_some() {
            k += 1;
            n = format!("{base}{k}");
        }
        Ok(n)
    }

    /// Drops table `name` and its indexes within `txn` (files are deleted
    /// when `txn` commits).
    pub fn drop_table(&self, txn: &mut Transaction, name: &str) -> Result<()> {
        let info = self
            .lookup_relation(txn, name)?
            .filter(|r| r.kind == RelKind::Table)
            .ok_or_else(|| CatalogError::UndefinedRelation(name.to_owned()))?;
        txn.lock_relation(RelFileId(info.oid), LockMode::AccessExclusive)?;
        // It may have been dropped while we waited for the lock.
        txn.statement_snapshot();
        let info = self
            .lookup_relation(txn, name)?
            .filter(|r| r.kind == RelKind::Table && r.oid == info.oid)
            .ok_or_else(|| CatalogError::UndefinedRelation(name.to_owned()))?;
        if self
            .referencing(txn, info.oid)?
            .iter()
            .any(|c| c.table != info.oid)
        {
            return Err(CatalogError::DependentObjects {
                what: format!("table {name}"),
            });
        }
        for s in self.owned_sequences(txn, info.oid)? {
            self.drop_owned_sequence(txn, &s)?;
        }
        self.drop_toast(txn, &info)?;
        for idx in self.indexes_of(txn, info.oid)? {
            self.drop_index_rows(txn, idx.oid)?;
            txn.drop_on_commit(idx.rel);
        }
        for (tid, _) in self.lookup(
            txn,
            SYS_CONSTRAINT_CONRELID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(info.oid))],
        )? {
            self.delete_row(txn, SYS_CONSTRAINT, tid)?;
        }
        let oid = Value::Int8(i64::from(info.oid));
        for (tid, _) in self.lookup(
            txn,
            SYS_ATTRIBUTE_RELID_ATTNUM_INDEX,
            &[DataType::Int8],
            std::slice::from_ref(&oid),
        )? {
            self.delete_row(txn, SYS_ATTRIBUTE, tid)?;
        }
        for (tid, _) in self.lookup(txn, SYS_CLASS_OID_INDEX, &[DataType::Int8], &[oid])? {
            self.delete_row(txn, SYS_CLASS, tid)?;
        }
        for (tid, _) in self.grant_rows(&View::of(txn), info.oid)? {
            self.delete_row(txn, SYS_PRIVILEGE, tid)?;
        }
        txn.drop_on_commit(info.rel);
        txn.next_command();
        Ok(())
    }

    /// Empties `table`, which the caller has locked AccessExclusive: the
    /// table and its indexes get new empty files. The old ones are deleted
    /// at commit, the new ones on a rollback (PostgreSQL's
    /// RelationSetNewRelfilenumber).
    pub fn truncate_table(&self, txn: &mut Transaction, table: &RelationInfo) -> Result<()> {
        txn.write_xid()?;
        let mut files = vec![(table.oid, table.rel, false)];
        files.extend(
            self.indexes_of(txn, table.oid)?
                .iter()
                .map(|i| (i.oid, i.rel, true)),
        );
        if let Some(t) = &table.toast {
            // Autovacuum may be at it.
            txn.lock_relation(RelFileId(t.oid), LockMode::AccessExclusive)?;
            files.push((t.oid, t.rel, false));
            files.push((t.index_oid, t.index, true));
        }
        for (oid, old, index) in files {
            let rel = RelFileId(self.engine()?.allocate_oid()?);
            let v = self.latest(txn);
            let rows = self.lookup_in(
                &v,
                SYS_CLASS_OID_INDEX,
                &[DataType::Int8],
                &[Value::Int8(i64::from(oid))],
            )?;
            let [(tid, row)] = rows.as_slice() else {
                return Err(CatalogError::UndefinedRelation(table.name.clone()));
            };
            let mut row = row.clone();
            row[3] = Value::Int8(i64::from(rel.0));
            self.delete_row(txn, SYS_CLASS, *tid)?;
            self.insert_row_checked(txn, SYS_CLASS, &row, &table.name)?;
            self.engine()?.create_relation(rel)?;
            txn.drop_on_abort(rel);
            if index {
                BTree::create(rel, self.pool.clone())?;
            }
            txn.drop_on_commit(old);
        }
        txn.count_truncate(table.oid);
        txn.next_command();
        Ok(())
    }

    /// Creates index `name` on table `table` over `columns` within `txn`,
    /// indexing the table's existing rows. Takes a Share lock on the table
    /// (writers wait; DESIGN r10). A unique index fails on duplicate data.
    pub fn create_index(
        &self,
        txn: &mut Transaction,
        name: &str,
        table: &str,
        columns: &[&str],
        unique: bool,
    ) -> Result<IndexInfo> {
        let order = vec![KeyOrder::default(); columns.len()];
        self.create_index_with(txn, name, table, columns, order, None, unique, None)
    }

    /// [`Catalog::create_index`] with the order of each column, the operator
    /// class of an inverted index and the condition of a partial index.
    #[allow(clippy::too_many_arguments)]
    pub fn create_index_with(
        &self,
        txn: &mut Transaction,
        name: &str,
        table: &str,
        columns: &[&str],
        order: Vec<KeyOrder>,
        gin: Option<GinOps>,
        unique: bool,
        predicate: Option<String>,
    ) -> Result<IndexInfo> {
        let t = self
            .lookup_relation(txn, table)?
            .filter(|r| r.kind == RelKind::Table)
            .ok_or_else(|| CatalogError::UndefinedRelation(table.to_owned()))?;
        txn.lock_relation(RelFileId(t.oid), LockMode::Share)?;
        txn.statement_snapshot();
        let t = self
            .lookup_relation(txn, table)?
            .filter(|r| r.kind == RelKind::Table && r.oid == t.oid)
            .ok_or_else(|| CatalogError::UndefinedRelation(table.to_owned()))?;
        let columns = columns
            .iter()
            .map(|c| {
                t.columns
                    .iter()
                    .position(|col| col.name == *c)
                    .map(|i| (i + 1) as u16)
                    .ok_or_else(|| CatalogError::UndefinedColumn((*c).to_owned()))
            })
            .collect::<Result<Vec<u16>>>()?;
        let def = IndexDef {
            columns,
            order,
            gin,
            unique,
            predicate,
        };
        self.build_index(txn, name, &t, def, false)
    }

    /// Creates and fills index `name` on locked table `t`.
    fn build_index(
        &self,
        txn: &mut Transaction,
        name: &str,
        t: &RelationInfo,
        def: IndexDef,
        primary: bool,
    ) -> Result<IndexInfo> {
        for &c in &def.columns {
            let ty = t.columns[usize::from(c) - 1].ty;
            let inner = match ty {
                DataType::Array(e) => e.ty(),
                t => t,
            };
            let (method, fits) = match def.gin {
                Some(ops) => (
                    "gin",
                    ops.takes(ty) && def.columns.len() == 1 && !def.unique,
                ),
                None => ("btree", inner != DataType::Json),
            };
            if !fits {
                return Err(CatalogError::NoOperatorClass { ty, method });
            }
        }
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let rel = RelFileId(oid);
        self.insert_row_checked(
            txn,
            SYS_CLASS,
            &class_row(oid, name, RELKIND_INDEX, rel, def.columns.len(), 0),
            name,
        )?;
        self.insert_row_checked(txn, SYS_INDEX, &index_row(oid, t.oid, &def, primary), name)?;
        self.engine()?.create_relation(rel)?;
        txn.drop_on_abort(rel);
        let info = IndexInfo {
            oid,
            name: name.to_owned(),
            rel,
            table: t.oid,
            columns: def.columns,
            order: def.order,
            gin: def.gin,
            predicate: def.predicate.map(|p| Arc::new(IndexPredicate::new(p))),
            unique: def.unique,
            primary,
            root: Arc::default(),
        };
        self.bind_predicates(txn, t, std::slice::from_ref(&info))?;

        // Index every version some snapshot may still see. A version of a
        // HOT chain is indexed at the chain's root, once per distinct key:
        // versions of one chain may differ in this index's columns, which
        // no index covered when they were HOT-updated. Readers of the
        // index check the key of the version they find (PostgreSQL indexes
        // one key per chain and hides the index from older snapshots with
        // indcheckxmin instead).
        let entries = self.collect_entries(txn, t, &info)?;
        self.fill_index(txn, &info, entries)?;
        txn.next_command();
        Ok(info)
    }

    /// The entries the index `info` has to have for the rows of `t`. Those
    /// that count are of rows that no other may equal in a unique index.
    fn collect_entries(
        &self,
        txn: &mut Transaction,
        t: &RelationInfo,
        info: &IndexInfo,
    ) -> Result<EntrySorter> {
        let xid = txn.write_xid()?;
        let heap = HeapFile::open(t.rel, self.pool.clone())?;
        let toast = self.open_toast(t);
        let horizon = txn.tm().oldest_xmin();
        let desc = t.desc();
        let reads = |i| info.reads(i);
        let cols = Columns::new(&desc, (0..desc.attrs.len()).map(reads).collect());
        let mut row = vec![Value::Null; desc.attrs.len()];
        let mut key = Vec::new();
        let mut entries = EntrySorter::new(self.sort_space.lock().clone());
        let end = heap.nblocks()?;
        let mut ahead = crate::buffer::ReadAhead::default();
        let mut blk = 0;
        'pages: while blk < end {
            // Between pages: a cancel aborts the transaction, which
            // deletes the new index file.
            txn.check_interrupt()?;
            heap.read_ahead(&mut ahead, blk, end);
            for (root, _, tuple) in heap.page_chains(crate::storage::page::BlockNumber(blk))? {
                let h =
                    crate::access::tuple::TupleHeader::decode(&tuple).map_err(HeapError::from)?;
                if crate::access::heap::satisfies_vacuum(&h, horizon, txn.tm())?
                    == crate::access::heap::VacuumState::Dead
                {
                    continue;
                }
                deform_columns(&desc, &tuple, &cols, &mut row)?;
                toast.read_columns(&desc, &mut row, reads)?;
                if !info.covers(&row)? {
                    continue;
                }
                if info.gin.is_some() {
                    for key in info.gin_keys(t, &row)? {
                        entries.add(&key, root, false)?;
                    }
                    continue;
                }
                // NULLs never conflict in a unique index.
                let mut columns = info.columns.iter();
                let null = columns.any(|&c| row[usize::from(c) - 1].is_null());
                let counts = info.unique
                    && !null
                    && match crate::access::heap::unique_state(&h, Some(xid), txn.tm())? {
                        UniqueCheck::Live => true,
                        UniqueCheck::Ignore => false,
                        UniqueCheck::Wait(x) => {
                            // Adding entries of the page again does no harm.
                            txn.wait_for(x)?;
                            continue 'pages;
                        }
                    };
                Self::index_key_into(t, info, &row, &mut key)?;
                entries.add(&key, root, counts)?;
            }
            blk += 1;
        }
        Ok(entries)
    }

    /// Makes the file of the index `info` from its entries.
    fn fill_index(&self, txn: &Transaction, info: &IndexInfo, entries: EntrySorter) -> Result<()> {
        let mut entries = entries.finish()?;
        let mut n = 0u32;
        // The key of the last entry that counts.
        let mut last: Option<Vec<u8>> = None;
        BTree::build(info.rel, self.pool.clone(), &mut |entry| -> Result<bool> {
            n = n.wrapping_add(1);
            if n.is_multiple_of(1024) {
                txn.check_interrupt()?;
            }
            let Some(counts) = entries.next(entry)? else {
                return Ok(false);
            };
            if counts {
                let key = &entry[..entry.len() - TID_LEN];
                if last.as_deref() == Some(key) {
                    return Err(CatalogError::DuplicateRows(info.name.clone()));
                }
                let last = last.get_or_insert_default();
                last.clear();
                last.extend_from_slice(key);
            }
            Ok(true)
        })?;
        Ok(())
    }

    /// Sets what building an index may use of memory and disk.
    pub fn set_sort_space(&self, space: SortSpace) {
        *self.sort_space.lock() = space;
    }

    /// Drops index `name` within `txn` (file deleted at commit).
    pub fn drop_index(&self, txn: &mut Transaction, name: &str) -> Result<()> {
        let idx = self
            .lookup_relation(txn, name)?
            .filter(|r| r.kind == RelKind::Index)
            .ok_or_else(|| CatalogError::UndefinedRelation(name.to_owned()))?;
        let table = self
            .index_table(txn, idx.oid)?
            .ok_or(CatalogError::Corrupt("index without sys_index row"))?;
        txn.lock_relation(RelFileId(table), LockMode::AccessExclusive)?;
        if self
            .constraints_of(txn, table)?
            .iter()
            .any(|c| c.index == Some(idx.oid))
        {
            let table = self
                .lookup_oid(txn, table)?
                .map_or_else(String::new, |t| t.name);
            return Err(CatalogError::IndexRequiredByConstraint {
                index: name.to_owned(),
                table,
            });
        }
        if self
            .referencing(txn, table)?
            .iter()
            .any(|c| c.index == Some(idx.oid))
        {
            return Err(CatalogError::DependentObjects {
                what: format!("index {name}"),
            });
        }
        self.drop_index_rows(txn, idx.oid)?;
        txn.drop_on_commit(idx.rel);
        txn.next_command();
        Ok(())
    }

    /// The table an index belongs to.
    pub fn index_table(&self, txn: &mut Transaction, index_oid: u32) -> Result<Option<u32>> {
        let snap = txn.snapshot();
        let me = Me {
            xid: txn.xid(),
            cid: txn.command_id(),
        };
        for r in self.heap(SYS_INDEX)?.scan_mvcc(snap, me, txn.tm())? {
            let row = deform_tuple(&index_desc(), &r?.1)?;
            if int(&row, 0)? == i64::from(index_oid) {
                return Ok(Some(int(&row, 1)? as u32));
            }
        }
        Ok(None)
    }

    /// Encodes `idx`'s key for a row of `table`.
    pub fn index_key(table: &RelationInfo, idx: &IndexInfo, row: &[Value]) -> Result<Vec<u8>> {
        let mut k = Vec::new();
        Self::index_key_into(table, idx, row, &mut k)?;
        Ok(k)
    }

    /// As [`Catalog::index_key`], into `out` in place of what it held.
    pub fn index_key_into(
        table: &RelationInfo,
        idx: &IndexInfo,
        row: &[Value],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.clear();
        for (n, &c) in idx.columns.iter().enumerate() {
            let i = usize::from(c) - 1;
            let column =
                (table.columns.get(i)).ok_or(CatalogError::Corrupt("indkey out of range"))?;
            let value = row.get(i).ok_or(CatalogError::Corrupt("row too short"))?;
            let order = idx.order.get(n).copied().unwrap_or_default();
            encode_part(column.ty, order, value, out)?;
        }
        Ok(())
    }

    /// Adds the index entries for a row just inserted at `tid` into
    /// `table`, enforcing unique indexes (for the executor's INSERT and
    /// UPDATE). On a violation the transaction must be aborted.
    pub fn insert_index_entries(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        row: &[Value],
        tid: Tid,
    ) -> Result<()> {
        let heap = HeapFile::open(table.rel, self.pool.clone())?;
        for idx in self.bound_indexes(txn, table)? {
            let tree = idx.open_tree(&self.pool);
            self.insert_entry(txn, table, &idx, &tree, &heap, row, tid)?;
        }
        Ok(())
    }

    /// The indexes of `table`, opened (for statements maintaining them row
    /// by row).
    pub fn table_indexes(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
    ) -> Result<Vec<(IndexInfo, BTree)>> {
        Ok(self
            .bound_indexes(txn, table)?
            .into_iter()
            .map(|i| {
                let tree = i.open_tree(&self.pool);
                (i, tree)
            })
            .collect())
    }

    /// Adds the entry for a row at `tid` to one index of `table`, enforcing
    /// uniqueness; see [`Catalog::insert_index_entries`].
    #[allow(clippy::too_many_arguments)]
    pub fn insert_entry(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        idx: &IndexInfo,
        tree: &BTree,
        heap: &HeapFile,
        row: &[Value],
        tid: Tid,
    ) -> Result<()> {
        if !idx.covers(row)? {
            return Ok(());
        }
        if idx.gin.is_some() {
            for key in idx.gin_keys(table, row)? {
                tree.insert(&key, tid)?;
            }
            return Ok(());
        }
        let key = Self::index_key(table, idx, row)?;
        // NULLs never conflict in a unique index (as in PostgreSQL).
        let has_null = idx
            .columns
            .iter()
            .any(|&c| row.get(usize::from(c) - 1).is_some_and(Value::is_null));
        if !idx.unique || has_null {
            tree.insert(&key, tid)?;
            return Ok(());
        }
        let xid = txn.write_xid()?;
        loop {
            // A version of a HOT chain counts only under its own key: an
            // index built over the chain may point at its root under
            // several (see `create_index`).
            let desc = table.desc();
            let matches = |t: &[u8]| {
                self.row_for_index(table, &desc, idx, t)
                    .and_then(|r| Ok(idx.covers(&r)? && Self::index_key(table, idx, &r)? == key))
                    .unwrap_or(true)
            };
            let check = |t| {
                heap.unique_check(t, Some(xid), txn.tm(), &matches)
                    .map_err(|e| BTreeError::External(Box::new(e)))
            };
            match tree.insert_unique(&key, tid, &check)? {
                InsertOutcome::Inserted => return Ok(()),
                InsertOutcome::Duplicate => {
                    return Err(CatalogError::UniqueViolation(idx.name.clone()));
                }
                InsertOutcome::Wait(x) => txn.wait_for(x)?,
            }
        }
    }

    /// The live row (version and tuple) that would make `row` a duplicate
    /// in unique index `idx`, waiting for transactions that have not
    /// decided yet; `None` if `row` could be inserted now.
    pub fn find_duplicate(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        idx: &IndexInfo,
        tree: &BTree,
        heap: &HeapFile,
        row: &[Value],
    ) -> Result<Option<(Tid, Vec<u8>)>> {
        if idx
            .columns
            .iter()
            .any(|&c| row.get(usize::from(c) - 1).is_some_and(Value::is_null))
            || !idx.covers(row)?
        {
            return Ok(None);
        }
        let key = Self::index_key(table, idx, row)?;
        let desc = table.desc();
        let matches = |t: &[u8]| {
            self.row_for_index(table, &desc, idx, t)
                .and_then(|r| Ok(idx.covers(&r)? && Self::index_key(table, idx, &r)? == key))
                .unwrap_or(true)
        };
        loop {
            let mut wait = None;
            for e in tree.scan(Bound::Included(key.clone()), Bound::Included(key.clone()))? {
                match heap.unique_match(e?.1, txn.xid(), txn.tm(), &matches)? {
                    Some((UniqueCheck::Live, tid, t)) => return Ok(Some((tid, t))),
                    Some((UniqueCheck::Wait(x), ..)) => {
                        wait = Some(x);
                        break;
                    }
                    _ => {}
                }
            }
            match wait {
                Some(x) => txn.wait_for(x)?,
                None => return Ok(None),
            }
        }
    }

    /// Deletes the sys_index and sys_class rows of index `oid`.
    fn drop_index_rows(&self, txn: &mut Transaction, oid: u32) -> Result<()> {
        let v = Value::Int8(i64::from(oid));
        for (tid, _) in self.lookup(
            txn,
            SYS_CLASS_OID_INDEX,
            &[DataType::Int8],
            std::slice::from_ref(&v),
        )? {
            self.delete_row(txn, SYS_CLASS, tid)?;
        }
        // sys_index has no index on indexrelid: scan its rows for the table.
        let heap = self.heap(SYS_INDEX)?;
        let snap = txn.snapshot();
        let me = Me {
            xid: txn.xid(),
            cid: txn.command_id(),
        };
        let mut tids = Vec::new();
        for r in heap.scan_mvcc(snap, me, txn.tm())? {
            let (tid, row) = r?;
            if int(&deform_tuple(&index_desc(), &row)?, 0)? == i64::from(oid) {
                tids.push(tid);
            }
        }
        for tid in tids {
            self.delete_row(txn, SYS_INDEX, tid)?;
        }
        Ok(())
    }

    fn delete_row(&self, txn: &mut Transaction, table: RelFileId, tid: Tid) -> Result<()> {
        self.mark_changed(txn);
        match self.heap(table)?.delete_waiting(tid, txn)? {
            TmResult::Ok(_) => {
                txn.count_delete(table.0);
                Ok(())
            }
            _ => Err(CatalogError::ConcurrentUpdate),
        }
    }

    /// Vacuums the system tables and their indexes (dead catalog rows left
    /// by DROP and by aborted or repeated DDL).
    pub fn vacuum_system(&self, txn: &mut Transaction) -> Result<crate::vacuum::VacuumStats> {
        let mut total = crate::vacuum::VacuumStats::default();
        for table in SYSTEM_TABLES {
            total.add(&self.vacuum_system_table(txn, table)?);
        }
        Ok(total)
    }

    /// Vacuums one system table and its indexes.
    pub fn vacuum_system_table(
        &self,
        txn: &mut Transaction,
        table: RelFileId,
    ) -> Result<crate::vacuum::VacuumStats> {
        let trees: Vec<&BTree> = self
            .indexes
            .iter()
            .filter(|(i, _)| i.table == table)
            .map(|(_, t)| t)
            .collect();
        Ok(crate::vacuum::vacuum(self.heap(table)?, &trees, txn)?)
    }

    /// All tables (system tables included), by oid, as `txn` sees them.
    pub fn tables(&self, txn: &mut Transaction) -> Result<Vec<RelationInfo>> {
        let v = View::of(txn);
        self.relations_of_kind(txn, &v, RELKIND_TABLE)
    }

    /// The same, committed since the transaction's snapshot or not.
    pub fn latest_tables(&self, txn: &mut Transaction) -> Result<Vec<RelationInfo>> {
        let v = self.latest(txn);
        self.relations_of_kind(txn, &v, RELKIND_TABLE)
    }

    fn relations_of_kind(
        &self,
        txn: &Transaction,
        v: &View,
        kind: &str,
    ) -> Result<Vec<RelationInfo>> {
        let mut rows = Vec::new();
        for r in self.class.scan_mvcc(v.snap.clone(), v.me, txn.tm())? {
            let (_, row) = r?;
            let row = deform_tuple(&class_desc(), &row)?;
            if text(&row, 2)? == kind {
                rows.push(row);
            }
        }
        let mut out = rows
            .iter()
            .map(|r| self.relation_from_row(v, r))
            .collect::<Result<Vec<_>>>()?;
        out.sort_by_key(|r| r.oid);
        Ok(out)
    }

    /// The relation named `name`, as `txn` sees the catalogs.
    pub fn lookup_relation(
        &self,
        txn: &mut Transaction,
        name: &str,
    ) -> Result<Option<RelationInfo>> {
        match self.cached(txn, Key::RelationByName(name.to_owned()), |v| {
            let rows = self.lookup_in(
                v,
                SYS_CLASS_RELNAME_INDEX,
                &[DataType::Text],
                &[Value::Text(name.to_owned())],
            )?;
            Ok(Entry::Relation(match rows.as_slice() {
                [] => None,
                [(_, row)] => Some(self.relation_from_row(v, row)?),
                _ => return Err(CatalogError::Corrupt("two visible relations with one name")),
            }))
        })? {
            Entry::Relation(r) => Ok(r),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    /// The relation with OID `oid`.
    pub fn lookup_oid(&self, txn: &mut Transaction, oid: u32) -> Result<Option<RelationInfo>> {
        match self.cached(txn, Key::RelationByOid(oid), |v| {
            Ok(Entry::Relation(self.load_oid(v, oid)?))
        })? {
            Entry::Relation(r) => Ok(r),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    /// The relation with OID `oid`, committed since the transaction's
    /// snapshot or not.
    pub fn latest_relation(&self, txn: &mut Transaction, oid: u32) -> Result<Option<RelationInfo>> {
        let v = self.latest(txn);
        self.load_oid(&v, oid)
    }

    fn load_oid(&self, v: &View, oid: u32) -> Result<Option<RelationInfo>> {
        let rows = self.lookup_in(
            v,
            SYS_CLASS_OID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(oid))],
        )?;
        match rows.as_slice() {
            [] => Ok(None),
            [(_, row)] => Ok(Some(self.relation_from_row(v, row)?)),
            _ => Err(CatalogError::Corrupt("two visible relations with one oid")),
        }
    }

    /// Reads a definition through the shared cache: the latest committed
    /// one, read with a fresh catalog snapshot on a miss. A transaction
    /// that has changed the catalogs (and a reader node) reads with its own
    /// snapshot and bypasses the cache.
    fn cached(
        &self,
        txn: &mut Transaction,
        key: Key,
        load: impl FnOnce(&View) -> Result<Entry>,
    ) -> Result<Entry> {
        let Some(cache) = &self.cache else {
            return load(&View::of(txn));
        };
        if txn.changed_catalog() {
            return load(&View::of(txn));
        }
        let generation = cache.current();
        if let Some(e) = cache.get(generation, &key) {
            return Ok(e);
        }
        // The transaction's registered snapshot is no newer than the
        // catalog snapshot, so vacuum keeps what the load reads.
        let mut v = View::of(txn);
        v.snap = self.tm.snapshot();
        let e = load(&v)?;
        cache.put(generation, key, e.clone());
        Ok(e)
    }

    /// Records that `txn` changes the catalogs (the cache's generation
    /// advances when it ends).
    fn mark_changed(&self, txn: &mut Transaction) {
        if let Some(cache) = &self.cache {
            txn.mark_catalog_changed(cache.generation());
        }
    }

    /// The catalog cache's generation (`None` on a reader node, which has
    /// no cache). A prepared statement's cached plan is valid while it is
    /// unchanged.
    pub fn cache_generation(&self) -> Option<u64> {
        self.cache.as_ref().map(|c| c.current())
    }

    /// Hits and misses of the shared catalog cache (zero on a reader).
    pub fn cache_stats(&self) -> CacheStats {
        self.cache.as_ref().map(|c| c.stats()).unwrap_or_default()
    }

    fn relation_from_row(&self, v: &View, row: &[Value]) -> Result<RelationInfo> {
        let oid = int(row, 0)? as u32;
        let kind = match text(row, 2)?.as_str() {
            RELKIND_TABLE => RelKind::Table,
            RELKIND_INDEX => RelKind::Index,
            RELKIND_SEQUENCE => RelKind::Sequence,
            RELKIND_VIEW => RelKind::View,
            RELKIND_TOAST => RelKind::Toast,
            _ => return Err(CatalogError::Corrupt("unknown relkind")),
        };
        let mut columns = Vec::new();
        if matches!(kind, RelKind::Table | RelKind::View) {
            let mut attrs = self.lookup_in(
                v,
                SYS_ATTRIBUTE_RELID_ATTNUM_INDEX,
                &[DataType::Int8],
                &[Value::Int8(i64::from(oid))],
            )?;
            attrs.sort_by_key(|(_, a)| int(a, 1).unwrap_or(0));
            for (_, a) in attrs {
                columns.push(Column {
                    name: text(&a, 2)?,
                    ty: oid_to_type(int(&a, 3)? as i32, int(&a, 4)? as i32)?,
                    not_null: boolean(&a, 5)?,
                    default: opt_text(&a, 6)?,
                    identity: match text(&a, 7)?.as_str() {
                        "" => None,
                        "a" => Some(Identity::Always),
                        "d" => Some(Identity::ByDefault),
                        _ => return Err(CatalogError::Corrupt("unknown attidentity")),
                    },
                });
            }
        }
        let toast = match kind {
            RelKind::Table => self.load_toast(v, oid, &columns)?,
            _ => None,
        };
        if kind == RelKind::Toast {
            columns = toast::toast_columns();
        }
        Ok(RelationInfo {
            oid,
            toast,
            name: text(row, 1)?,
            kind,
            rel: RelFileId(int(row, 3)? as u32),
            columns,
            owner: int(row, 5)? as u32,
            view: match kind {
                RelKind::View => Some(Arc::new(self.load_view(v, oid)?)),
                _ => None,
            },
        })
    }

    /// The user named `name`, as `txn` sees the catalogs.
    pub fn lookup_user(&self, txn: &mut Transaction, name: &str) -> Result<Option<UserInfo>> {
        match self.cached(txn, Key::User(name.to_owned()), |v| {
            Ok(Entry::User(self.user_row_in(v, name)?.map(|(_, u)| u)))
        })? {
            Entry::User(u) => Ok(u),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    fn user_row(&self, txn: &mut Transaction, name: &str) -> Result<Option<(Tid, UserInfo)>> {
        self.user_row_in(&View::of(txn), name)
    }

    fn user_row_in(&self, v: &View, name: &str) -> Result<Option<(Tid, UserInfo)>> {
        let rows = self.lookup_in(
            v,
            SYS_USER_NAME_INDEX,
            &[DataType::Text],
            &[Value::Text(name.to_owned())],
        )?;
        match rows.as_slice() {
            [] => Ok(None),
            [(tid, row)] => Ok(Some((*tid, user_from_row(row)?))),
            _ => Err(CatalogError::Corrupt("two visible users with one name")),
        }
    }

    /// All users, by oid.
    pub fn users(&self, txn: &mut Transaction) -> Result<Vec<UserInfo>> {
        let snap = txn.snapshot();
        let me = Me {
            xid: txn.xid(),
            cid: txn.command_id(),
        };
        let mut out = Vec::new();
        for r in self.user.scan_mvcc(snap, me, txn.tm())? {
            out.push(user_from_row(&deform_tuple(&user_desc(), &r?.1)?)?);
        }
        out.sort_by_key(|u| u.oid);
        Ok(out)
    }

    /// Creates a user within `txn` (`user.oid` is ignored); returns its
    /// oid. A name taken by a committed or in-flight user fails (after
    /// waiting for the in-flight one).
    pub fn create_user(&self, txn: &mut Transaction, user: &UserInfo) -> Result<u32> {
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let row = user_row(&UserInfo {
            oid,
            ..user.clone()
        });
        self.insert_user_row(txn, &row, &user.name)?;
        txn.next_command();
        Ok(oid)
    }

    fn insert_user_row(&self, txn: &mut Transaction, row: &[Value], name: &str) -> Result<()> {
        match self.insert_row_checked(txn, SYS_USER, row, name) {
            Err(CatalogError::DuplicateRelation(n)) => Err(CatalogError::DuplicateUser(n)),
            r => r.map(|_| ()),
        }
    }

    /// Applies `change` to user `name` within `txn`; returns the new row.
    /// A concurrent change of the same user fails with
    /// [`CatalogError::ConcurrentUpdate`].
    pub fn alter_user(
        &self,
        txn: &mut Transaction,
        name: &str,
        change: &UserChange,
    ) -> Result<UserInfo> {
        self.engine()?;
        let (tid, mut u) = self
            .user_row(txn, name)?
            .ok_or_else(|| CatalogError::UndefinedUser(name.to_owned()))?;
        if let Some(s) = change.superuser {
            u.superuser = s;
        }
        if let Some(l) = change.can_login {
            u.can_login = l;
        }
        if let Some(p) = &change.password {
            u.password = p.clone();
        }
        if let Some(n) = change.connection_limit {
            u.connection_limit = n;
        }
        if let Some(t) = change.valid_until {
            u.valid_until = t;
        }
        self.delete_row(txn, SYS_USER, tid)?;
        self.insert_user_row(txn, &user_row(&u), name)?;
        txn.next_command();
        Ok(u)
    }

    /// Drops user `name` within `txn`. The bootstrap user cannot be
    /// dropped, nor one that owns tables or has been granted privileges.
    pub fn drop_user(&self, txn: &mut Transaction, name: &str) -> Result<()> {
        self.engine()?;
        let (tid, u) = self
            .user_row(txn, name)?
            .ok_or_else(|| CatalogError::UndefinedUser(name.to_owned()))?;
        if u.oid == BOOTSTRAP_USER_OID {
            return Err(CatalogError::RequiredUser(name.to_owned()));
        }
        // From here nothing new can come to depend on the role.
        self.lock_user(txn, u.oid, LockMode::AccessExclusive)?;
        let objects = self.objects_of_user(txn, u.oid)?;
        if !objects.is_empty() {
            const SHOWN: usize = 5;
            let more = objects.len().saturating_sub(SHOWN);
            let mut list = objects[..objects.len() - more].join(", ");
            if more > 0 {
                list.push_str(&format!(", and {more} more"));
            }
            return Err(CatalogError::UserHasObjects {
                name: name.to_owned(),
                objects: list,
            });
        }
        self.delete_row(txn, SYS_USER, tid)?;
        txn.next_command();
        Ok(())
    }

    /// Locks role `oid` until `txn` ends, so that it is not dropped while
    /// a new owner or grant comes to name it, and checks that it still
    /// exists. DROP ROLE takes AccessExclusive, whoever adds a reference
    /// AccessShare; GRANT and REVOKE take ShareRowExclusive, which keeps
    /// two of them off one sys_privilege row.
    fn lock_user(&self, txn: &mut Transaction, oid: u32, mode: LockMode) -> Result<()> {
        txn.lock_role(oid, mode)?;
        if oid == PUBLIC_OID || oid == BOOTSTRAP_USER_OID {
            return Ok(());
        }
        for r in self
            .user
            .scan_mvcc(self.latest(txn).snap, View::of(txn).me, txn.tm())?
        {
            if int(&deform_tuple(&user_desc(), &r?.1)?, 0)? == i64::from(oid) {
                return Ok(());
            }
        }
        Err(CatalogError::UndefinedUserOid(oid))
    }

    /// The latest committed state plus the transaction's own changes: for
    /// checks made after waiting for a lock, which the transaction's
    /// snapshot may predate.
    fn latest(&self, txn: &mut Transaction) -> View {
        // Registers the transaction's snapshot, which keeps what this
        // newer one reads from vacuum.
        let mut v = View::of(txn);
        v.snap = self.tm.snapshot();
        v
    }

    /// What role `oid` owns or was granted, described for DROP ROLE.
    fn objects_of_user(&self, txn: &mut Transaction, oid: u32) -> Result<Vec<String>> {
        let v = self.latest(txn);
        let mut out = Vec::new();
        for r in self.class.scan_mvcc(v.snap.clone(), v.me, txn.tm())? {
            let r = deform_tuple(&class_desc(), &r?.1)?;
            if int(&r, 5)? == i64::from(oid) {
                let kind = match text(&r, 2)?.as_str() {
                    RELKIND_SEQUENCE => "sequence",
                    RELKIND_VIEW => "view",
                    _ => "table",
                };
                out.push(format!("owner of {kind} {}", text(&r, 1)?));
            }
        }
        let mut tables = Vec::new();
        for r in self.privilege.scan_mvcc(v.snap.clone(), v.me, txn.tm())? {
            let g = grant_from_row(&deform_tuple(&privilege_desc(), &r?.1)?)?;
            if g.grantee == oid {
                tables.push(g.table);
            }
        }
        for t in tables {
            if let Some(t) = self.load_oid(&v, t)? {
                let kind = t.kind.name();
                out.push(format!("privileges for {kind} {}", t.name));
            }
        }
        out.sort();
        Ok(out)
    }

    /// What was granted on the table with OID `table`, by grantee.
    pub fn grants_on(&self, txn: &mut Transaction, table: u32) -> Result<Vec<Grant>> {
        match self.cached(txn, Key::Grants(table), |v| {
            Ok(Entry::Grants(
                self.grant_rows(v, table)?
                    .into_iter()
                    .map(|(_, g)| g)
                    .collect(),
            ))
        })? {
            Entry::Grants(g) => Ok(g),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    fn grant_rows(&self, v: &View, table: u32) -> Result<Vec<(Tid, Grant)>> {
        self.lookup_in(
            v,
            SYS_PRIVILEGE_RELID_GRANTEE_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(table))],
        )?
        .iter()
        .map(|(tid, r)| Ok((*tid, grant_from_row(r)?)))
        .collect()
    }

    /// Gives `grantee` (a role's oid or [`PUBLIC_OID`]) `add` on the table
    /// with OID `table` and takes `remove` away, within `txn`. The caller
    /// holds a lock on the table that keeps it from being dropped.
    pub fn change_grant(
        &self,
        txn: &mut Transaction,
        table: u32,
        grantee: u32,
        add: Privileges,
        remove: Privileges,
    ) -> Result<()> {
        self.engine()?;
        self.lock_user(txn, grantee, LockMode::ShareRowExclusive)?;
        let v = self.latest(txn);
        let old = self
            .grant_rows(&v, table)?
            .into_iter()
            .find(|(_, g)| g.grantee == grantee);
        let had = old.map_or(Privileges::NONE, |(_, g)| g.privileges);
        let new = had.union(add).without(remove);
        if new == had {
            return Ok(());
        }
        if let Some((tid, _)) = old {
            self.delete_row(txn, SYS_PRIVILEGE, tid)?;
        }
        if !new.is_empty() {
            let row = [
                Value::Int8(i64::from(table)),
                Value::Int8(i64::from(grantee)),
                Value::Text(new.letters()),
            ];
            self.insert_row_checked(txn, SYS_PRIVILEGE, &row, "sys_privilege")?;
        }
        txn.next_command();
        Ok(())
    }

    /// Makes role `owner` the owner of `table`, which the caller has
    /// locked AccessExclusive. The new owner's own grants go: an owner
    /// holds every privilege without them.
    pub fn set_owner(&self, txn: &mut Transaction, table: &RelationInfo, owner: u32) -> Result<()> {
        self.engine()?;
        self.lock_user(txn, owner, LockMode::AccessShare)?;
        let v = self.latest(txn);
        let rows = self.lookup_in(
            &v,
            SYS_CLASS_OID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(table.oid))],
        )?;
        let [(tid, row)] = rows.as_slice() else {
            return Err(CatalogError::UndefinedRelation(table.name.clone()));
        };
        let mut row = row.clone();
        row[5] = Value::Int8(i64::from(owner));
        self.delete_row(txn, SYS_CLASS, *tid)?;
        self.insert_row_checked(txn, SYS_CLASS, &row, &table.name)?;
        for (tid, g) in self.grant_rows(&v, table.oid)? {
            if g.grantee == owner {
                self.delete_row(txn, SYS_PRIVILEGE, tid)?;
            }
        }
        txn.next_command();
        Ok(())
    }

    /// Indexes of the table with OID `table`.
    pub fn indexes_of(&self, txn: &mut Transaction, table: u32) -> Result<Vec<IndexInfo>> {
        match self.cached(txn, Key::Indexes(table), |v| {
            Ok(Entry::Indexes(self.load_indexes(v, table)?))
        })? {
            Entry::Indexes(i) => Ok(i),
            _ => Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        }
    }

    fn load_indexes(&self, v: &View, table: u32) -> Result<Vec<IndexInfo>> {
        let rows = self.lookup_in(
            v,
            SYS_INDEX_INDRELID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(table))],
        )?;
        let mut out = Vec::new();
        for (_, r) in rows {
            let oid = int(&r, 0)? as u32;
            let rel = self
                .load_oid(v, oid)?
                .ok_or(CatalogError::Corrupt("index without sys_class row"))?;
            let columns = parse_indkey(&text(&r, 2)?)?;
            let options = text(&r, 5)?;
            let gin = parse_gin(&options)?;
            out.push(IndexInfo {
                oid,
                name: rel.name,
                rel: rel.rel,
                table: int(&r, 1)? as u32,
                order: match gin {
                    Some(_) => vec![KeyOrder::default(); columns.len()],
                    None => parse_indoption(&options)?,
                },
                columns,
                gin,
                predicate: opt_text(&r, 6)?.map(|p| Arc::new(IndexPredicate::new(p))),
                unique: boolean(&r, 3)?,
                primary: boolean(&r, 4)?,
                root: Arc::default(),
            });
        }
        out.sort_by_key(|i| i.oid);
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
