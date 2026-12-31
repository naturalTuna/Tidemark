//! PostgreSQL's catalogs (`pg_catalog`) as views computed when queried, for
//! psql's `\d` commands and for tools that read them. Tidemark's own
//! catalogs (`sys_*`) stay the storage layout; what is here is read from
//! them with the statement's snapshot, so uncommitted DDL of the own
//! transaction shows, as in PostgreSQL.
//!
//! Object identifiers are bigint and names and "char" are text. Catalogs of things Tidemark does not have (policies,
//! triggers, publications, ...) are there without rows.

use std::collections::HashMap;

use super::access::Actor;
use super::arrays;
use super::binder::Env;
use super::error::Result;
use super::expr::{Lookup, Missing};
use super::sysviews::{ViewRows, action_sql, column_list, constraint_def, index_columns};
use crate::access::sequence;
use crate::catalog::schema::BOOTSTRAP_USER_OID;
use crate::catalog::{
    Catalog, ConstraintInfo, FkAction, Grant, Identity, IndexInfo, PUBLIC_OID, Privileges,
    RelationInfo, SequenceInfo, SequenceType, UserInfo,
};
use crate::storage::backend::RelFileId;
use crate::storage::page::PAGE_SIZE;
use crate::txn::Transaction;
use crate::types::{Array, DataType, Elem, Value};
use crate::wal::recovery::FIRST_OID;

const PG_CATALOG: u32 = 11;
const PUBLIC: u32 = 2200;
const INFORMATION_SCHEMA: u32 = 13426;
const BTREE: u32 = 403;
const GIN: u32 = 2742;
const HEAP: u32 = 2;
const PG_CLASS: u32 = 1259;
const DEFAULT_COLLATION: u32 = 100;
const DEFAULT_TABLESPACE: u32 = 1663;
const DATABASE: u32 = 5;

/// The views of this module. Those of [`super::infoschema`] have their
/// schema in their name, as they are found only with it.
pub const NAMES: [&str; 34] = [
    "pg_am",
    "pg_attrdef",
    "pg_attribute",
    "pg_class",
    "pg_collation",
    "pg_constraint",
    "pg_database",
    "pg_depend",
    "pg_description",
    "pg_enum",
    "pg_index",
    "pg_indexes",
    "pg_inherits",
    "pg_namespace",
    "pg_policy",
    "pg_publication",
    "pg_publication_namespace",
    "pg_publication_rel",
    "pg_range",
    "pg_rewrite",
    "pg_roles",
    "pg_sequence",
    "pg_sequences",
    "pg_shdescription",
    "pg_statistic_ext",
    "pg_tables",
    "pg_tablespace",
    "pg_trigger",
    "pg_type",
    "pg_user",
    "pg_views",
    "pg_auth_members",
    "pg_extension",
    "pg_proc",
];

/// PostgreSQL's oids of catalogs, for `'pg_class'::regclass`.
const CATALOG_OIDS: [(&str, u32); 20] = [
    ("pg_enum", 3501),
    ("pg_proc", 1255),
    ("pg_extension", 3079),
    ("pg_type", 1247),
    ("pg_attribute", 1249),
    ("pg_class", PG_CLASS),
    ("pg_database", 1262),
    ("pg_am", 2601),
    ("pg_attrdef", 2604),
    ("pg_constraint", 2606),
    ("pg_depend", 2608),
    ("pg_description", 2609),
    ("pg_index", 2610),
    ("pg_inherits", 2611),
    ("pg_namespace", 2615),
    ("pg_rewrite", 2618),
    ("pg_trigger", 2620),
    ("pg_sequence", 2224),
    ("pg_policy", 3256),
    ("pg_collation", 3456),
];

/// The keywords that are quoted as names: all but PostgreSQL's unreserved.
const KEYWORDS: [&str; 164] = [
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "between",
    "bigint",
    "binary",
    "bit",
    "boolean",
    "both",
    "case",
    "cast",
    "char",
    "character",
    "check",
    "coalesce",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "dec",
    "decimal",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "exists",
    "extract",
    "false",
    "fetch",
    "float",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "greatest",
    "group",
    "grouping",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "inout",
    "int",
    "integer",
    "intersect",
    "interval",
    "into",
    "is",
    "isnull",
    "join",
    "json",
    "json_array",
    "json_arrayagg",
    "json_exists",
    "json_object",
    "json_objectagg",
    "json_query",
    "json_scalar",
    "json_serialize",
    "json_table",
    "json_value",
    "lateral",
    "leading",
    "least",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "merge_action",
    "national",
    "natural",
    "nchar",
    "none",
    "normalize",
    "not",
    "notnull",
    "null",
    "nullif",
    "numeric",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "out",
    "outer",
    "overlaps",
    "overlay",
    "placing",
    "position",
    "precision",
    "primary",
    "real",
    "references",
    "returning",
    "right",
    "row",
    "select",
    "session_user",
    "setof",
    "similar",
    "smallint",
    "some",
    "substring",
    "symmetric",
    "system_user",
    "table",
    "tablesample",
    "then",
    "time",
    "timestamp",
    "to",
    "trailing",
    "treat",
    "trim",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "values",
    "varchar",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
    "xmlattributes",
    "xmlconcat",
    "xmlelement",
    "xmlexists",
    "xmlforest",
    "xmlnamespaces",
    "xmlparse",
    "xmlpi",
    "xmlroot",
    "xmlserialize",
    "xmltable",
];

/// `name` as an identifier in SQL (quote_ident).
pub fn quote_ident(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && KEYWORDS.binary_search(&name).is_err();
    if plain {
        name.to_owned()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// Column names and types from their short form: `name:t`, with `o` for an
/// oid, `t` text, `b` boolean, `2`, `4` and `8` the integers, `f` float8 and
/// `z` timestamptz; `a` for text[], `k` smallint[], `n` an array of oids, and
/// `v` and `w` for int2vector and oidvector.
pub(super) fn columns(spec: &'static str) -> Vec<(&'static str, DataType)> {
    spec.split_whitespace()
        .map(|c| {
            let (name, ty) = c.split_once(':').unwrap_or((c, "t"));
            let ty = match ty {
                "o" | "8" => DataType::Int8,
                "b" => DataType::Bool,
                "2" => DataType::Int2,
                "4" => DataType::Int4,
                "f" => DataType::Float8,
                "z" => DataType::TimestampTz,
                "a" => DataType::Array(Elem::TEXT),
                "k" => DataType::Array(Elem::INT2),
                "n" => DataType::Array(Elem::INT8),
                "v" => DataType::Array(Elem::INT2_VECTOR),
                "w" => DataType::Array(Elem::OID_VECTOR),
                _ => DataType::Text,
            };
            (name, ty)
        })
        .collect()
}

/// How [`Objects::owned_sequences`] knows a column. No name has a line
/// break before its table's ends.
pub(super) fn owned_key(table: &str, column: &str) -> String {
    format!("{table}\n{column}")
}

/// The columns of the type "char".
pub(super) const ONE_CHAR: [&str; 15] = [
    "relkind",
    "relpersistence",
    "relreplident",
    "contype",
    "confupdtype",
    "confdeltype",
    "confmatchtype",
    "typtype",
    "typcategory",
    "typalign",
    "typstorage",
    "attidentity",
    "attgenerated",
    "provolatile",
    "deptype",
];

pub(super) fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

pub(super) fn opt_text(s: Option<&str>) -> Value {
    s.map_or(Value::Null, text)
}

fn oid(n: u32) -> Value {
    Value::Int8(i64::from(n))
}

pub(super) fn int(n: usize) -> Value {
    Value::Int4(i32::try_from(n).unwrap_or(i32::MAX))
}

fn small(n: usize) -> Value {
    Value::Int2(i16::try_from(n).unwrap_or(i16::MAX))
}

const NO: Value = Value::Bool(false);
const YES: Value = Value::Bool(true);
const NULL: Value = Value::Null;

/// A table with what belongs to it.
pub(super) struct Table {
    pub info: RelationInfo,
    pub indexes: Vec<IndexInfo>,
    pub constraints: Vec<ConstraintInfo>,
    /// Definitions of `constraints`.
    pub definitions: Vec<String>,
}

/// Everything in the catalogs, read once for a statement that asks.
pub struct Objects {
    pub(super) database: String,
    pub(super) roles: Vec<UserInfo>,
    /// The role the statement runs as.
    pub(super) me: Option<u32>,
    pub(super) tables: Vec<Table>,
    pub(super) views: Vec<RelationInfo>,
    pub(super) sequences: Vec<SequenceInfo>,
    /// On each relation that has some.
    pub(super) grants: HashMap<u32, Vec<Grant>>,
    /// The relations the role has some privilege on.
    pub(super) mine: Vec<u32>,
    /// Rows by relation, where the statistics know.
    live: HashMap<u32, u64>,
}

/// The type's row of pg_type: name, length, passed by value, category,
/// preferred, alignment, storage.
type TypeRow = (
    DataType,
    &'static str,
    i16,
    bool,
    &'static str,
    bool,
    &'static str,
    &'static str,
);

const TYPES: [TypeRow; 16] = [
    (DataType::Bool, "bool", 1, true, "B", true, "c", "p"),
    (DataType::Bytea, "bytea", -1, false, "U", false, "i", "x"),
    (DataType::Int8, "int8", 8, true, "N", false, "d", "p"),
    (DataType::Int2, "int2", 2, true, "N", false, "s", "p"),
    (DataType::Int4, "int4", 4, true, "N", false, "i", "p"),
    (DataType::Text, "text", -1, false, "S", true, "i", "x"),
    (DataType::Float8, "float8", 8, true, "N", true, "d", "p"),
    (
        DataType::Char(None),
        "bpchar",
        -1,
        false,
        "S",
        false,
        "i",
        "x",
    ),
    (
        DataType::Varchar(None),
        "varchar",
        -1,
        false,
        "S",
        false,
        "i",
        "x",
    ),
    (DataType::Date, "date", 4, true, "D", false, "i", "p"),
    (
        DataType::Timestamp,
        "timestamp",
        8,
        true,
        "D",
        false,
        "d",
        "p",
    ),
    (
        DataType::TimestampTz,
        "timestamptz",
        8,
        true,
        "D",
        true,
        "d",
        "p",
    ),
    (
        DataType::Numeric(None),
        "numeric",
        -1,
        false,
        "N",
        false,
        "i",
        "m",
    ),
    (DataType::Uuid, "uuid", 16, false, "U", false, "c", "p"),
    (DataType::Json, "json", -1, false, "U", false, "i", "x"),
    (DataType::Jsonb, "jsonb", -1, false, "U", false, "i", "x"),
];

fn type_row(ty: DataType) -> Option<&'static TypeRow> {
    TYPES.iter().find(|t| t.0.oid() == ty.oid())
}

/// The internal name of a type (`int4`).
pub(super) fn type_name(ty: DataType) -> String {
    match ty {
        DataType::Array(e) if e.is_vector() => ty.to_string(),
        DataType::Array(e) => format!("_{}", type_name(e.ty())),
        _ => type_row(ty).map_or("?", |t| t.1).to_owned(),
    }
}

/// The array types.
fn array_types() -> impl Iterator<Item = (Elem, &'static TypeRow)> {
    TYPES.iter().filter_map(|t| Some((Elem::new(t.0)?, t)))
}

const VECTORS: [Elem; 2] = [Elem::INT2_VECTOR, Elem::OID_VECTOR];

/// The type with an internal name.
pub fn type_named(name: &str) -> Option<DataType> {
    if let Some(e) = VECTORS
        .iter()
        .find(|e| DataType::Array(**e).to_string() == name)
    {
        return Some(DataType::Array(*e));
    }
    if let Some(of) = name.strip_prefix('_') {
        let (e, _) = array_types().find(|(_, t)| t.1 == of)?;
        return Some(DataType::Array(e));
    }
    TYPES.iter().find(|t| t.1 == name).map(|t| t.0)
}

/// format_type(): the SQL name of the type with an oid and a type modifier.
pub fn format_type(oid: i64, typmod: Option<i32>) -> String {
    let array = u32::try_from(oid)
        .ok()
        .and_then(|o| DataType::from_oid(o, -1));
    if let Some(ty @ DataType::Array(e)) = array {
        return match e.is_vector() {
            true => ty.to_string(),
            false => format_type(i64::from(e.ty().oid()), typmod) + "[]",
        };
    }
    let Some(&(ty, ..)) = TYPES.iter().find(|t| i64::from(t.0.oid()) == oid) else {
        return if oid == 0 { "-" } else { "???" }.to_owned();
    };
    let given = typmod.is_some();
    let m = typmod.filter(|m| *m >= 4).map(|m| m - 4);
    match (ty, m) {
        (DataType::Varchar(_), Some(m)) => DataType::Varchar(u32::try_from(m).ok()).to_string(),
        (DataType::Char(_), Some(m)) => DataType::Char(u32::try_from(m).ok()).to_string(),
        // Without a length, which SQL cannot say but by the internal name.
        (DataType::Char(_), None) if !given => "character".to_owned(),
        (DataType::Numeric(_), Some(m)) => {
            // The scale is a signed number of 11 bits.
            DataType::Numeric(Some((m >> 16, ((m & 0x7ff) ^ 1024) - 1024))).to_string()
        }
        _ => ty.to_string(),
    }
}

fn sequence_type(t: SequenceType) -> DataType {
    match t {
        SequenceType::SmallInt => DataType::Int2,
        SequenceType::Integer => DataType::Int4,
        SequenceType::BigInt => DataType::Int8,
    }
}

/// The schema of a relation or its index.
fn namespace(relation: u32) -> u32 {
    if relation < FIRST_OID {
        PG_CATALOG
    } else {
        PUBLIC
    }
}

pub(super) fn schema(relation: u32) -> &'static str {
    if relation < FIRST_OID {
        "pg_catalog"
    } else {
        "public"
    }
}

/// One of the relations, whatever its kind.
struct Rel<'a> {
    oid: u32,
    name: &'a str,
    owner: u32,
    kind: &'static str,
    /// Its access method.
    am: u32,
    file: Option<RelFileId>,
    /// The number of columns.
    width: usize,
    table: Option<&'a Table>,
}

impl Objects {
    pub fn read(cat: &Catalog, txn: &mut Transaction, env: Option<Env<'_>>) -> Result<Self> {
        let user = env.map_or("tidemark", |e| e.user);
        let actor = Actor::new(cat, txn, user)?;
        let roles = cat.users(txn)?;
        let mut tables = Vec::new();
        for info in cat.tables(txn)? {
            let mut constraints = cat.constraints_of(txn, info.oid)?;
            constraints.sort_by(|a, b| a.name.cmp(&b.name));
            let definitions = constraints
                .iter()
                .map(|c| Ok(constraint_def(cat, txn, &info, c)?.1))
                .collect::<Result<_>>()?;
            tables.push(Table {
                indexes: cat.indexes_of(txn, info.oid)?,
                constraints,
                definitions,
                info,
            });
        }
        let views = cat.views(txn)?;
        let sequences = cat.sequences(txn)?;
        let mut o = Self {
            database: env.map_or("tidemark", |e| e.database).to_owned(),
            me: roles.iter().find(|r| r.name == user).map(|r| r.oid),
            roles,
            tables,
            views,
            sequences,
            grants: HashMap::new(),
            mine: Vec::new(),
            live: HashMap::new(),
        };
        let seqs = cat.sequence_relations(txn)?;
        let tables = o.tables.iter().map(|t| &t.info);
        for r in tables.chain(&o.views).chain(&seqs) {
            let grants = cat.grants_on(txn, r.oid)?;
            let given = |g: &Grant| g.grantee == PUBLIC_OID || Some(g.grantee) == o.me;
            if actor.holds(cat, txn, r, Privileges::SELECT)? || grants.iter().any(given) {
                o.mine.push(r.oid);
            }
            if !grants.is_empty() {
                o.grants.insert(r.oid, grants);
            }
            if let Some(env) = env {
                o.live.insert(r.oid, env.stats.get(r.oid).n_live_tup);
            }
        }
        Ok(o)
    }

    pub(super) fn role(&self, oid: u32) -> Option<&str> {
        self.roles
            .iter()
            .find(|r| r.oid == oid)
            .map(|r| r.name.as_str())
    }

    fn role_name(&self, oid: u32) -> Value {
        opt_text(self.role(oid))
    }

    /// Whether information_schema shows a relation to the role.
    pub(super) fn shown(&self, relation: u32) -> bool {
        self.mine.contains(&relation)
    }

    pub(super) fn indexes(&self) -> impl Iterator<Item = (&Table, &IndexInfo)> {
        self.tables
            .iter()
            .flat_map(|t| t.indexes.iter().map(move |i| (t, i)))
    }

    pub(super) fn constraints(&self) -> impl Iterator<Item = (&Table, &ConstraintInfo, &str)> {
        self.tables.iter().flat_map(|t| {
            t.constraints
                .iter()
                .zip(&t.definitions)
                .map(move |(c, d)| (t, c, d.as_str()))
        })
    }

    pub(super) fn table(&self, oid: u32) -> Option<&Table> {
        self.tables.iter().find(|t| t.info.oid == oid)
    }

    fn relations(&self) -> Vec<Rel<'_>> {
        let mut out: Vec<Rel<'_>> = Vec::new();
        for t in &self.tables {
            out.push(Rel {
                oid: t.info.oid,
                name: &t.info.name,
                owner: t.info.owner,
                kind: "r",
                am: HEAP,
                file: Some(t.info.rel),
                width: t.info.columns.len(),
                table: Some(t),
            });
        }
        out.extend(self.indexes().map(|(t, i)| Rel {
            oid: i.oid,
            name: &i.name,
            owner: t.info.owner,
            kind: "i",
            am: if i.gin.is_some() { GIN } else { BTREE },
            file: Some(i.rel),
            width: i.columns.len(),
            table: None,
        }));
        out.extend(self.views.iter().map(|v| Rel {
            oid: v.oid,
            name: &v.name,
            owner: v.owner,
            kind: "v",
            am: 0,
            file: None,
            width: v.columns.len(),
            table: None,
        }));
        out.extend(self.sequences.iter().map(|s| Rel {
            oid: s.oid,
            name: &s.name,
            owner: s.owner,
            kind: "S",
            am: 0,
            file: Some(s.rel),
            width: 3,
            table: None,
        }));
        out
    }

    /// Relations by oid, as `x::regclass` shows them.
    pub fn class_names(&self) -> HashMap<i64, Value> {
        let mut names: HashMap<i64, Value> = (self.relations().iter())
            .map(|r| (i64::from(r.oid), Value::Text(quote_ident(r.name))))
            .collect();
        // Some of these are the oids of the sys_* tables behind them.
        names.extend(CATALOG_OIDS.map(|(n, o)| (i64::from(o), text(n))));
        names.insert(0, text("-"));
        names
    }

    /// The oid of the relation with this name (`'t'::regclass`).
    pub fn class_oid(&self, name: &str) -> Option<i64> {
        (self.relations().iter())
            .find(|r| r.name == name)
            .map(|r| r.oid)
            .or_else(|| {
                CATALOG_OIDS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, o)| *o)
            })
            .map(i64::from)
    }

    /// What the function `name` of an oid gives, for each oid; `None` if it
    /// is not such a function.
    pub fn lookup(&self, name: &str, cat: &Catalog) -> Option<Lookup> {
        let by_oid = |v: &mut dyn Iterator<Item = (u32, Value)>| -> HashMap<i64, Value> {
            v.map(|(o, v)| (i64::from(o), v)).collect()
        };
        let mut missing = Missing::Null;
        let blocks = |r: Option<RelFileId>| {
            let n = r.map_or(0, |r| cat.pool().nblocks(r).unwrap_or(0));
            i64::from(n) * i64::try_from(PAGE_SIZE).unwrap_or(0)
        };
        let indexed = |r: &Rel<'_>| -> i64 {
            let own = r.table.map_or(&[][..], |t| &t.indexes);
            own.iter().map(|i| blocks(Some(i.rel))).sum()
        };
        // As in PostgreSQL, pg_relation_size leaves the large values out.
        let whole = |r: &Rel<'_>| -> i64 {
            let toast = r.table.and_then(|t| t.info.toast);
            blocks(r.file) + toast.map_or(0, |t| blocks(Some(t.rel)) + blocks(Some(t.index)))
        };
        let sizes = |size: &dyn Fn(&Rel<'_>) -> i64| {
            by_oid(&mut (self.relations().iter()).map(|r| (r.oid, Value::Int8(size(r)))))
        };
        let (name, values) = match name {
            "pg_get_userbyid" => {
                missing = Missing::Unknown;
                let names = &mut self.roles.iter().map(|r| (r.oid, text(&r.name)));
                ("pg_get_userbyid", by_oid(names))
            }
            "pg_table_is_visible" => (
                "pg_table_is_visible",
                by_oid(&mut self.relations().iter().map(|r| (r.oid, YES))),
            ),
            "pg_type_is_visible" => (
                "pg_type_is_visible",
                by_oid(&mut TYPES.iter().map(|t| (t.0.oid(), YES))),
            ),
            "pg_relation_is_publishable" => (
                "pg_relation_is_publishable",
                by_oid(&mut (self.relations().iter()).map(|r| {
                    let user = r.kind == "r" && r.oid >= FIRST_OID;
                    (r.oid, Value::Bool(user))
                })),
            ),
            "pg_get_constraintdef" => (
                "pg_get_constraintdef",
                by_oid(&mut self.constraints().map(|(_, c, d)| (c.oid, text(d)))),
            ),
            "pg_get_viewdef" => (
                "pg_get_viewdef",
                by_oid(&mut self.views.iter().filter_map(|v| {
                    let d = v.view.as_ref()?;
                    Some((v.oid, Value::Text(format!(" {};", d.query))))
                })),
            ),
            "pg_relation_size" => ("pg_relation_size", sizes(&|r| blocks(r.file))),
            "pg_table_size" => ("pg_table_size", sizes(&whole)),
            "pg_indexes_size" => ("pg_indexes_size", sizes(&|r| indexed(r))),
            "pg_total_relation_size" => {
                ("pg_total_relation_size", sizes(&|r| whole(r) + indexed(r)))
            }
            _ => return None,
        };
        Some(Lookup {
            name,
            values,
            names: HashMap::new(),
            missing,
        })
    }

    /// pg_get_indexdef(): the definition of each index, with the schema of
    /// its table if `qualified`; and at `(oid << 16) + n` its nth column.
    pub fn index_defs(&self, qualified: bool) -> Lookup {
        let mut values = HashMap::new();
        for (t, i) in self.indexes() {
            let key = i64::from(i.oid) << 16;
            values.insert(key, Value::Text(index_def(t, i, qualified)));
            for (n, &c) in (1..).zip(&i.columns) {
                values.insert(key + n, Value::Text(column_list(&t.info, &[c])));
            }
        }
        Lookup {
            name: "pg_get_indexdef",
            values,
            names: HashMap::new(),
            missing: Missing::Null,
        }
    }

    /// The oid of each relation by its name, as a value cast to regclass
    /// has it.
    pub fn class_oids(&self) -> Lookup {
        let mut names = HashMap::new();
        for (oid, name) in self.class_names() {
            let Value::Text(name) = name else { continue };
            let schema = match CATALOG_OIDS.iter().any(|(n, _)| *n == name) {
                true => "pg_catalog",
                false => "public",
            };
            names.insert(format!("{schema}.{name}"), Value::Int8(oid));
            names.insert(name, Value::Int8(oid));
        }
        Lookup {
            name: "regclass",
            values: HashMap::new(),
            names,
            missing: Missing::NoRelation,
        }
    }

    /// The sequence each column owns, by [`owned_key`].
    pub fn owned_sequences(&self) -> Lookup {
        let mut names = HashMap::new();
        for s in &self.sequences {
            let Some((table, column)) = s.def.owned_by else {
                continue;
            };
            let Some(t) = self.tables.iter().find(|t| t.info.oid == table) else {
                continue;
            };
            let Some(c) = t.info.columns.get(usize::from(column).wrapping_sub(1)) else {
                continue;
            };
            let table = quote_ident(&t.info.name);
            let found = Value::Text(format!("public.{}", quote_ident(&s.name)));
            for table in [format!("public.{table}"), table] {
                names.insert(owned_key(&table, &c.name), found.clone());
            }
        }
        Lookup {
            name: "pg_get_serial_sequence",
            values: HashMap::new(),
            names,
            missing: Missing::Null,
        }
    }

    /// The size of all relations.
    pub fn database_size(&self, cat: &Catalog) -> i64 {
        let toast = (self.tables.iter())
            .filter_map(|t| t.info.toast)
            .flat_map(|t| [t.rel, t.index]);
        let files = (self.relations().into_iter())
            .filter_map(|r| r.file)
            .chain(toast);
        let blocks: i64 = files
            .map(|f| i64::from(cat.pool().nblocks(f).unwrap_or(0)))
            .sum();
        blocks * i64::try_from(PAGE_SIZE).unwrap_or(0)
    }

    /// The access privileges of a relation (PostgreSQL's aclitem[]), NULL
    /// if none were ever granted. Who granted is not recorded: the owner
    /// stands for them.
    fn acl(&self, relation: u32, owner: u32, all: Privileges) -> Value {
        let Some(grants) = self.grants.get(&relation) else {
            return NULL;
        };
        let owner = self.role(owner).unwrap_or("?");
        let item = |who: &str, p: Privileges| {
            let mut letters = p.letters();
            // As PostgreSQL orders them: INSERT comes first.
            if letters.starts_with("ra") {
                letters.replace_range(..2, "ar");
            }
            Value::Text(format!("{who}={letters}/{owner}"))
        };
        let mut items = vec![item(owner, all)];
        items.extend(grants.iter().map(|g| match g.grantee {
            PUBLIC_OID => item("", g.privileges),
            r => item(self.role(r).unwrap_or("?"), g.privileges),
        }));
        arrays::value(items)
    }
}

/// CREATE INDEX for an index.
fn index_def(t: &Table, i: &IndexInfo, qualified: bool) -> String {
    let unique = if i.unique { "UNIQUE " } else { "" };
    let schema = if qualified {
        format!("{}.", schema(t.info.oid))
    } else {
        String::new()
    };
    let mut def = format!(
        "CREATE {unique}INDEX {} ON {schema}{} USING {} ({})",
        quote_ident(&i.name),
        quote_ident(&t.info.name),
        i.method(),
        index_columns(&t.info, i),
    );
    if let Some(p) = &i.predicate {
        def += &if qualified {
            format!(" WHERE ({})", p.text)
        } else {
            format!(" WHERE {}", p.text)
        };
    }
    def
}

/// The rows of the view `name`, or `None` if it is not of this module.
pub fn view(name: &str, o: &Objects, cat: &Catalog) -> Result<Option<ViewRows>> {
    let none = |spec| ViewRows {
        columns: columns(spec),
        rows: Vec::new(),
    };
    Ok(Some(match name {
        "pg_am" => pg_am(),
        "pg_attrdef" => pg_attrdef(o),
        "pg_attribute" => pg_attribute(o),
        "pg_class" => pg_class(o, cat),
        "pg_collation" => pg_collation(),
        "pg_constraint" => pg_constraint(o),
        "pg_database" => pg_database(o),
        "pg_depend" => pg_depend(o),
        "pg_index" => pg_index(o),
        "pg_indexes" => pg_indexes(o),
        "pg_namespace" => pg_namespace(),
        "pg_roles" => pg_roles(o),
        "pg_sequence" => pg_sequence(o),
        "pg_sequences" => pg_sequences(o, cat),
        "pg_tables" => pg_tables(o),
        "pg_tablespace" => pg_tablespace(),
        "pg_type" => pg_type(),
        "pg_user" => pg_user(o),
        "pg_views" => pg_views(o),
        // What Tidemark has none of.
        "pg_auth_members" => {
            none("oid:o roleid:o member:o grantor:o admin_option:b inherit_option:b set_option:b")
        }
        "pg_range" => none(
            "rngtypid:o rngsubtype:o rngmultitypid:o rngcollation:o rngsubopc:o rngcanonical:o \
             rngsubdiff:o",
        ),
        "pg_description" => none("objoid:o classoid:o objsubid:4 description:t"),
        "pg_shdescription" => none("objoid:o classoid:o description:t"),
        "pg_extension" => none(
            "oid:o extname:t extowner:o extnamespace:o extrelocatable:b extversion:t \
             extconfig:n extcondition:a",
        ),
        // The built-in functions are not listed.
        "pg_proc" => none(
            "oid:o proname:t pronamespace:o proowner:o prolang:o procost:f prorows:f \
             provariadic:o prokind:t prosecdef:b proleakproof:b proisstrict:b proretset:b \
             provolatile:t proparallel:t pronargs:2 pronargdefaults:2 prorettype:o \
             proargtypes:w proargnames:a prosrc:t proacl:a",
        ),
        "pg_enum" => none("oid:o enumtypid:o enumsortorder:f enumlabel:t"),
        "pg_inherits" => none("inhrelid:o inhparent:o inhseqno:4 inhdetachpending:b"),
        "pg_policy" => none(
            "oid:o polname:t polrelid:o polcmd:t polpermissive:b polroles:n polqual:t \
             polwithcheck:t",
        ),
        "pg_publication" => none(
            "oid:o pubname:t pubowner:o puballtables:b pubinsert:b pubupdate:b pubdelete:b \
             pubtruncate:b pubviaroot:b pubgencols:t",
        ),
        "pg_publication_namespace" => none("oid:o pnpubid:o pnnspid:o"),
        "pg_publication_rel" => none("oid:o prpubid:o prrelid:o prqual:t prattrs:v"),
        "pg_rewrite" => none(
            "oid:o rulename:t ev_class:o ev_type:t ev_enabled:t is_instead:b ev_qual:t \
             ev_action:t",
        ),
        "pg_statistic_ext" => none(
            "oid:o stxrelid:o stxname:t stxnamespace:o stxowner:o stxkeys:v stxstattarget:2 \
             stxkind:a stxexprs:t",
        ),
        "pg_trigger" => none(
            "oid:o tgrelid:o tgparentid:o tgname:t tgfoid:o tgtype:2 tgenabled:t tgisinternal:b \
             tgconstrrelid:o tgconstrindid:o tgconstraint:o tgdeferrable:b tginitdeferred:b \
             tgnargs:2 tgattr:v tgargs:t tgqual:t tgoldtable:t tgnewtable:t",
        ),
        _ => return Ok(None),
    }))
}

fn pg_am() -> ViewRows {
    let row = |o, name, handler, kind| vec![oid(o), text(name), text(handler), text(kind)];
    ViewRows {
        columns: columns("oid:o amname:t amhandler:t amtype:t"),
        rows: vec![
            row(HEAP, "heap", "heap_tableam_handler", "t"),
            row(BTREE, "btree", "bthandler", "i"),
            row(GIN, "gin", "ginhandler", "i"),
        ],
    }
}

fn pg_tablespace() -> ViewRows {
    ViewRows {
        columns: columns("oid:o spcname:t spcowner:o spcacl:a spcoptions:a"),
        rows: vec![vec![
            oid(DEFAULT_TABLESPACE),
            text("pg_default"),
            oid(BOOTSTRAP_USER_OID),
            NULL,
            NULL,
        ]],
    }
}

/// The schemas: relations have none, and are shown in `public` (system
/// tables in `pg_catalog`).
fn pg_namespace() -> ViewRows {
    ViewRows {
        columns: columns("oid:o nspname:t nspowner:o nspacl:a"),
        rows: [
            (PG_CATALOG, "pg_catalog"),
            (PUBLIC, "public"),
            (INFORMATION_SCHEMA, "information_schema"),
        ]
        .into_iter()
        .map(|(o, n)| vec![oid(o), text(n), oid(BOOTSTRAP_USER_OID), NULL])
        .collect(),
    }
}

/// Names of the schemas by oid (regnamespace).
pub fn namespace_names() -> HashMap<i64, Value> {
    pg_namespace()
        .rows
        .into_iter()
        .filter_map(|r| match r.as_slice() {
            [Value::Int8(o), name, ..] => Some((*o, name.clone())),
            _ => None,
        })
        .collect()
}

/// Names of the types by oid (regtype).
pub fn type_names() -> HashMap<i64, Value> {
    let arrays = array_types().map(|(e, _)| e).chain(VECTORS);
    TYPES
        .iter()
        .map(|t| t.0.oid())
        .chain(arrays.map(Elem::array_oid))
        .map(i64::from)
        .chain([0])
        .map(|o| (o, Value::Text(format_type(o, None))))
        .collect()
}

fn pg_collation() -> ViewRows {
    let row = |o, name: &str, provider, locale: Value| {
        vec![
            oid(o),
            text(name),
            oid(PG_CATALOG),
            oid(BOOTSTRAP_USER_OID),
            text(provider),
            YES,
            Value::Int4(-1),
            locale.clone(),
            locale,
            NULL,
            NULL,
            NULL,
        ]
    };
    ViewRows {
        columns: columns(
            "oid:o collname:t collnamespace:o collowner:o collprovider:t collisdeterministic:b \
             collencoding:4 collcollate:t collctype:t colllocale:t collicurules:t collversion:t",
        ),
        rows: vec![
            row(DEFAULT_COLLATION, "default", "d", NULL),
            row(950, "C", "c", text("C")),
            row(951, "POSIX", "c", text("POSIX")),
        ],
    }
}

fn pg_database(o: &Objects) -> ViewRows {
    ViewRows {
        columns: columns(
            "oid:o datname:t datdba:o encoding:4 datlocprovider:t datistemplate:b \
             datallowconn:b dathasloginevt:b datconnlimit:4 dattablespace:o datcollate:t \
             datctype:t datlocale:t daticurules:t datcollversion:t datacl:a",
        ),
        rows: vec![vec![
            oid(DATABASE),
            text(&o.database),
            oid(BOOTSTRAP_USER_OID),
            Value::Int4(6), // UTF8
            text("c"),
            NO,
            YES,
            NO,
            Value::Int4(-1),
            oid(DEFAULT_TABLESPACE),
            text("C"),
            text("C"),
            NULL,
            NULL,
            NULL,
            NULL,
        ]],
    }
}

fn pg_roles(o: &Objects) -> ViewRows {
    let rows = o.roles.iter().map(|r| {
        let su = Value::Bool(r.superuser);
        vec![
            text(&r.name),
            su.clone(),
            YES,
            su.clone(),
            su.clone(),
            Value::Bool(r.can_login),
            su.clone(),
            Value::Int4(limit(r)),
            text("********"),
            r.valid_until.map_or(NULL, Value::TimestampTz),
            su,
            NULL,
            oid(r.oid),
        ]
    });
    ViewRows {
        columns: columns(
            "rolname:t rolsuper:b rolinherit:b rolcreaterole:b rolcreatedb:b rolcanlogin:b \
             rolreplication:b rolconnlimit:4 rolpassword:t rolvaliduntil:z rolbypassrls:b \
             rolconfig:a oid:o",
        ),
        rows: rows.collect(),
    }
}

fn limit(r: &UserInfo) -> i32 {
    r.connection_limit
        .map_or(-1, |n| i32::try_from(n).unwrap_or(i32::MAX))
}

fn pg_user(o: &Objects) -> ViewRows {
    let rows = o.roles.iter().filter(|r| r.can_login).map(|r| {
        let su = Value::Bool(r.superuser);
        vec![
            text(&r.name),
            oid(r.oid),
            su.clone(),
            su.clone(),
            su.clone(),
            su,
            text("********"),
            r.valid_until.map_or(NULL, Value::TimestampTz),
            NULL,
        ]
    });
    ViewRows {
        columns: columns(
            "usename:t usesysid:o usecreatedb:b usesuper:b userepl:b usebypassrls:b passwd:t \
             valuntil:z useconfig:a",
        ),
        rows: rows.collect(),
    }
}

fn pg_type() -> ViewRows {
    // Clients look up `name` for the longest identifier (JDBC).
    // The elements of `name` and of the vectors are looked up too.
    let base = |number, name, len, category, of, array, align, collation| {
        vec![
            oid(number),
            text(name),
            oid(PG_CATALOG),
            oid(BOOTSTRAP_USER_OID),
            Value::Int2(len),
            Value::Bool(len <= 8),
            text("b"),
            text(category),
            Value::Bool(category == "N"),
            YES,
            text(","),
            oid(0),
            oid(of),
            oid(array),
            text(align),
            text("p"),
            NO,
            oid(0),
            Value::Int4(-1),
            Value::Int4(0),
            oid(collation),
            NULL,
            NULL,
        ]
    };
    let name = base(19, "name", 64, "S", 18, 0, "c", 950);
    let one_char = base(18, "char", 1, "Z", 0, 0, "c", 0);
    let object = base(26, "oid", 4, "N", 0, 1028, "i", 0);
    let row = |ty: DataType, of: u32, array: u32, t: &TypeRow| {
        let (_, _, len, by_value, category, preferred, align, storage) = *t;
        vec![
            oid(ty.oid()),
            text(&type_name(ty)),
            oid(PG_CATALOG),
            oid(BOOTSTRAP_USER_OID),
            Value::Int2(len),
            Value::Bool(by_value),
            text("b"),
            text(category),
            Value::Bool(preferred),
            YES,
            text(","),
            oid(0),
            oid(of),
            oid(array),
            text(align),
            text(storage),
            NO,
            oid(0),
            Value::Int4(-1),
            Value::Int4(0),
            oid(collation(ty)),
            NULL,
            NULL,
        ]
    };
    let array = |e: Elem, align| {
        let t = (e.ty(), "", -1, false, "A", false, align, "x");
        let of = if e.is_oid() { 26 } else { e.ty().oid() };
        row(DataType::Array(e), of, 0, &t)
    };
    let mut objects = array(Elem::OID, "i");
    objects[1] = text("_oid");
    let mut rows = vec![name, one_char, object, objects];
    for (e, t) in array_types() {
        rows.push(row(t.0, 0, e.array_oid(), t));
        rows.push(array(e, if t.6 == "d" { "d" } else { "i" }));
    }
    rows.extend(VECTORS.map(|e| array(e, "i")));
    ViewRows {
        columns: columns(
            "oid:o typname:t typnamespace:o typowner:o typlen:2 typbyval:b typtype:t \
             typcategory:t typispreferred:b typisdefined:b typdelim:t typrelid:o typelem:o \
             typarray:o typalign:t typstorage:t typnotnull:b typbasetype:o typtypmod:4 \
             typndims:4 typcollation:o typdefault:t typacl:a",
        ),
        rows,
    }
}

fn collation(ty: DataType) -> u32 {
    match ty {
        DataType::Array(e) => collation(e.ty()),
        DataType::Text | DataType::Varchar(_) | DataType::Char(_) => DEFAULT_COLLATION,
        _ => 0,
    }
}

fn pg_class(o: &Objects, cat: &Catalog) -> ViewRows {
    let rows = o.relations().into_iter().map(|r| {
        let has_file = r.file.is_some();
        let pages = r.file.map_or(0, |f| cat.pool().nblocks(f).unwrap_or(0));
        let tuples = match (r.kind, o.live.get(&r.oid)) {
            ("r", Some(n)) if *n > 0 => *n as f64,
            ("r" | "i", _) => -1.0, // unknown
            ("S", _) => 1.0,
            _ => 0.0,
        };
        let checks = r.table.map_or(0, |t| {
            t.constraints.iter().filter(|c| c.check.is_some()).count()
        });
        let all = match r.kind {
            "S" => Privileges::SEQUENCE,
            _ => Privileges::ALL,
        };
        vec![
            oid(r.oid),
            text(r.name),
            oid(namespace(r.oid)),
            oid(0),
            oid(0),
            oid(r.owner),
            oid(r.am),
            oid(r.file.map_or(0, |f| f.0)),
            oid(0),
            Value::Int4(i32::try_from(pages).unwrap_or(i32::MAX)),
            Value::Float8(tuples),
            Value::Int4(0),
            oid(0),
            Value::Bool(r.table.is_some_and(|t| !t.indexes.is_empty())),
            NO,
            text("p"),
            text(r.kind),
            small(r.width),
            small(checks),
            NO,
            NO,
            NO,
            NO,
            NO,
            YES,
            text(if r.kind == "r" && has_file { "d" } else { "n" }),
            NO,
            oid(0),
            o.acl(r.oid, r.owner, all),
            NULL,
            NULL,
        ]
    });
    ViewRows {
        columns: columns(
            "oid:o relname:t relnamespace:o reltype:o reloftype:o relowner:o relam:o \
             relfilenode:o reltablespace:o relpages:4 reltuples:f relallvisible:4 \
             reltoastrelid:o relhasindex:b relisshared:b relpersistence:t relkind:t relnatts:2 \
             relchecks:2 relhasrules:b relhastriggers:b relhassubclass:b relrowsecurity:b \
             relforcerowsecurity:b relispopulated:b relreplident:t relispartition:b relrewrite:o \
             relacl:a reloptions:a relpartbound:t",
        ),
        rows: rows.collect(),
    }
}

/// What a row of pg_attribute depends on.
struct Attribute<'a> {
    name: &'a str,
    ty: DataType,
    not_null: bool,
    default: bool,
    identity: Option<Identity>,
}

fn attribute_row(relation: u32, n: usize, a: &Attribute<'_>) -> Vec<Value> {
    let (len, by_value, align, storage) =
        type_row(a.ty).map_or((-1, false, "i", "x"), |t| (t.2, t.3, t.6, t.7));
    let align = match a.ty {
        DataType::Array(e) if type_row(e.ty()).is_some_and(|t| t.6 == "d") => "d",
        _ => align,
    };
    vec![
        oid(relation),
        text(a.name),
        oid(a.ty.oid()),
        Value::Int2(len),
        small(n),
        Value::Int4(a.ty.wire_typmod()),
        Value::Int2(i16::from(matches!(a.ty, DataType::Array(_)))),
        Value::Bool(by_value),
        text(align),
        text(storage),
        text(""),
        Value::Bool(a.not_null),
        Value::Bool(a.default),
        NO,
        text(match a.identity {
            None => "",
            Some(Identity::Always) => "a",
            Some(Identity::ByDefault) => "d",
        }),
        text(""),
        NO,
        YES,
        Value::Int2(0),
        oid(collation(a.ty)),
        NULL,
        NULL,
        NULL,
        NULL,
    ]
}

fn pg_attribute(o: &Objects) -> ViewRows {
    let mut rows = Vec::new();
    for r in o.tables.iter().map(|t| &t.info).chain(&o.views) {
        rows.extend(r.columns.iter().zip(1..).map(|(c, n)| {
            let a = Attribute {
                name: &c.name,
                ty: c.ty,
                not_null: c.not_null,
                default: c.default.is_some() && c.identity.is_none(),
                identity: c.identity,
            };
            attribute_row(r.oid, n, &a)
        }));
    }
    let plain = |name, ty, not_null| Attribute {
        name,
        ty,
        not_null,
        default: false,
        identity: None,
    };
    for (t, i) in o.indexes() {
        for (&c, n) in i.columns.iter().zip(1..) {
            if let Some(c) = t.info.columns.get(usize::from(c).wrapping_sub(1)) {
                rows.push(attribute_row(i.oid, n, &plain(&c.name, c.ty, false)));
            }
        }
    }
    for s in &o.sequences {
        for (n, (name, ty)) in (1..).zip([
            ("last_value", DataType::Int8),
            ("log_cnt", DataType::Int8),
            ("is_called", DataType::Bool),
        ]) {
            rows.push(attribute_row(s.oid, n, &plain(name, ty, true)));
        }
    }
    ViewRows {
        columns: columns(
            "attrelid:o attname:t atttypid:o attlen:2 attnum:2 atttypmod:4 attndims:2 \
             attbyval:b attalign:t attstorage:t attcompression:t attnotnull:b atthasdef:b \
             atthasmissing:b attidentity:t attgenerated:t attisdropped:b attislocal:b \
             attinhcount:2 attcollation:o attstattarget:2 attacl:a attoptions:a attfdwoptions:a",
        ),
        rows,
    }
}

/// Defaults by column. A default has no oid of its own: `oid` is made of
/// the table's and the column's number, and is unique in this view.
fn pg_attrdef(o: &Objects) -> ViewRows {
    let mut rows = Vec::new();
    for t in &o.tables {
        for (c, n) in t.info.columns.iter().zip(1..) {
            if let (Some(d), None) = (&c.default, c.identity) {
                rows.push(vec![
                    Value::Int8((i64::from(t.info.oid) << 16) + i64::from(n)),
                    oid(t.info.oid),
                    Value::Int2(n),
                    text(d),
                ]);
            }
        }
    }
    ViewRows {
        columns: columns("oid:o adrelid:o adnum:2 adbin:t"),
        rows,
    }
}

fn pg_index(o: &Objects) -> ViewRows {
    let vector = |items: Vec<Value>| {
        Value::Array(Box::new(Array {
            lower: 0,
            vector: true,
            items,
        }))
    };
    let rows = o.indexes().map(|(t, i)| {
        let of = |f: &dyn Fn(DataType) -> u32| {
            let tys = (i.columns.iter()).filter_map(|&c| {
                let c = t.info.columns.get(usize::from(c).wrapping_sub(1))?;
                Some(oid(f(c.ty)))
            });
            vector(tys.collect())
        };
        // Bit 0: descending; bit 1: NULLs first.
        let options = (i.order.iter())
            .map(|k| Value::Int2(i16::from(k.desc) | i16::from(k.nulls_first) << 1))
            .collect();
        vec![
            oid(i.oid),
            oid(t.info.oid),
            small(i.columns.len()),
            small(i.columns.len()),
            Value::Bool(i.unique),
            NO,
            Value::Bool(i.primary),
            NO,
            YES,
            NO,
            YES,
            NO,
            YES,
            YES,
            NO,
            vector(i.columns.iter().map(|c| small(usize::from(*c))).collect()),
            of(&collation),
            of(&|_| 0),
            vector(options),
            NULL,
            opt_text(i.predicate.as_ref().map(|p| p.text.as_str())),
        ]
    });
    ViewRows {
        columns: columns(
            "indexrelid:o indrelid:o indnatts:2 indnkeyatts:2 indisunique:b \
             indnullsnotdistinct:b indisprimary:b indisexclusion:b indimmediate:b \
             indisclustered:b indisvalid:b indcheckxmin:b indisready:b indislive:b \
             indisreplident:b indkey:v indcollation:w indclass:w indoption:v indexprs:t indpred:t",
        ),
        rows: rows.collect(),
    }
}

/// The constraints. NOT NULL is only in pg_attribute.attnotnull, as before
/// PostgreSQL 18.
fn pg_constraint(o: &Objects) -> ViewRows {
    let list = |c: &[u16]| {
        if c.is_empty() {
            return NULL;
        }
        arrays::value(c.iter().map(|c| small(usize::from(*c))).collect())
    };
    let letter = |a: Option<FkAction>| {
        text(match a {
            None => " ",
            Some(a) => a.letter(),
        })
    };
    let rows = o.constraints().map(|(t, c, _)| {
        let f = c.foreign.as_ref();
        vec![
            oid(c.oid),
            text(&c.name),
            oid(namespace(t.info.oid)),
            text(match c {
                _ if f.is_some() => "f",
                _ if c.check.is_some() => "c",
                _ if c.primary => "p",
                _ => "u",
            }),
            NO,
            NO,
            YES,
            YES,
            oid(t.info.oid),
            oid(0),
            oid(c.index.unwrap_or(0)),
            oid(0),
            oid(f.map_or(0, |f| f.parent)),
            letter(f.map(|f| f.on_update)),
            letter(f.map(|f| f.on_delete)),
            text(if f.is_some() { "s" } else { " " }),
            YES,
            Value::Int2(0),
            Value::Bool(c.check.is_none()),
            NO,
            list(&c.columns),
            f.map_or(NULL, |f| list(&f.parent_columns)),
            opt_text(c.check.as_deref()),
        ]
    });
    ViewRows {
        columns: columns(
            "oid:o conname:t connamespace:o contype:t condeferrable:b condeferred:b \
             conenforced:b convalidated:b conrelid:o contypid:o conindid:o conparentid:o \
             confrelid:o confupdtype:t confdeltype:t confmatchtype:t conislocal:b \
             coninhcount:2 connoinherit:b conperiod:b conkey:k confkey:k conbin:t",
        ),
        rows: rows.collect(),
    }
}

/// Only the dependency of a sequence on the column that owns it.
fn pg_depend(o: &Objects) -> ViewRows {
    let rows = o.sequences.iter().filter_map(|s| {
        let (table, column) = s.def.owned_by?;
        Some(vec![
            oid(PG_CLASS),
            oid(s.oid),
            Value::Int4(0),
            oid(PG_CLASS),
            oid(table),
            Value::Int4(i32::from(column)),
            text(if o.identity(s).is_some() { "i" } else { "a" }),
        ])
    });
    ViewRows {
        columns: columns(
            "classid:o objid:o objsubid:4 refclassid:o refobjid:o refobjsubid:4 deptype:t",
        ),
        rows: rows.collect(),
    }
}

impl Objects {
    /// How the column that owns `s` is an identity column, if it is one.
    pub(super) fn identity(&self, s: &SequenceInfo) -> Option<Identity> {
        let (table, column) = s.def.owned_by?;
        let columns = &self.table(table)?.info.columns;
        columns.get(usize::from(column).checked_sub(1)?)?.identity
    }
}

fn pg_sequence(o: &Objects) -> ViewRows {
    let rows = o.sequences.iter().map(|s| {
        vec![
            oid(s.oid),
            oid(sequence_type(s.def.ty).oid()),
            Value::Int8(s.def.start),
            Value::Int8(s.def.steps.increment),
            Value::Int8(s.def.steps.max),
            Value::Int8(s.def.steps.min),
            Value::Int8(s.def.cache),
            Value::Bool(s.def.steps.cycle),
        ]
    });
    ViewRows {
        columns: columns(
            "seqrelid:o seqtypid:o seqstart:8 seqincrement:8 seqmax:8 seqmin:8 seqcache:8 \
             seqcycle:b",
        ),
        rows: rows.collect(),
    }
}

fn pg_sequences(o: &Objects, cat: &Catalog) -> ViewRows {
    let rows = o.sequences.iter().map(|s| {
        // Dropped meanwhile, its file may be gone.
        let last = match sequence::read(cat.pool(), s.rel) {
            Ok(s) if s.is_called => Value::Int8(s.last_value),
            _ => NULL,
        };
        vec![
            text(schema(s.oid)),
            text(&s.name),
            o.role_name(s.owner),
            text(s.def.ty.name()),
            Value::Int8(s.def.start),
            Value::Int8(s.def.steps.min),
            Value::Int8(s.def.steps.max),
            Value::Int8(s.def.steps.increment),
            Value::Bool(s.def.steps.cycle),
            Value::Int8(s.def.cache),
            last,
        ]
    });
    ViewRows {
        columns: columns(
            "schemaname:t sequencename:t sequenceowner:t data_type:t start_value:8 min_value:8 \
             max_value:8 increment_by:8 cycle:b cache_size:8 last_value:8",
        ),
        rows: rows.collect(),
    }
}

fn pg_tables(o: &Objects) -> ViewRows {
    let rows = o.tables.iter().map(|t| {
        vec![
            text(schema(t.info.oid)),
            text(&t.info.name),
            o.role_name(t.info.owner),
            NULL,
            Value::Bool(!t.indexes.is_empty()),
            NO,
            NO,
            NO,
        ]
    });
    ViewRows {
        columns: columns(
            "schemaname:t tablename:t tableowner:t tablespace:t hasindexes:b hasrules:b \
             hastriggers:b rowsecurity:b",
        ),
        rows: rows.collect(),
    }
}

fn pg_indexes(o: &Objects) -> ViewRows {
    let rows = o.indexes().map(|(t, i)| {
        vec![
            text(schema(t.info.oid)),
            text(&t.info.name),
            text(&i.name),
            NULL,
            Value::Text(index_def(t, i, true)),
        ]
    });
    ViewRows {
        columns: columns("schemaname:t tablename:t indexname:t tablespace:t indexdef:t"),
        rows: rows.collect(),
    }
}

fn pg_views(o: &Objects) -> ViewRows {
    let rows = o.views.iter().map(|v| {
        vec![
            text(schema(v.oid)),
            text(&v.name),
            o.role_name(v.owner),
            (v.view.as_ref()).map_or(NULL, |d| Value::Text(format!(" {};", d.query))),
        ]
    });
    ViewRows {
        columns: columns("schemaname:t viewname:t viewowner:t definition:t"),
        rows: rows.collect(),
    }
}

/// The rule of a foreign key's action, for information_schema.
pub(super) fn rule(a: FkAction) -> Value {
    text(action_sql(a))
}
