//! System catalog layout: relation ids, row formats, and index keys.
//!
//! Relation ids borrow PostgreSQL's OIDs for the corresponding catalogs.
//! OIDs are stored as INT8; an index's column list (`indkey`) is TEXT in
//! the form of PostgreSQL's int2vector output ("1 3").

use crate::access::btree::key::KeyOrder;
use crate::access::gin::GinOps;
use crate::access::tuple::TupleDesc;
use crate::storage::backend::RelFileId;
use crate::types::{DataType, Value};

use super::{CatalogError, Result};

pub const SYS_CLASS: RelFileId = RelFileId(1259);
pub const SYS_ATTRIBUTE: RelFileId = RelFileId(1249);
pub const SYS_INDEX: RelFileId = RelFileId(2610);
pub const SYS_CLASS_OID_INDEX: RelFileId = RelFileId(2662);
pub const SYS_CLASS_RELNAME_INDEX: RelFileId = RelFileId(2663);
pub const SYS_ATTRIBUTE_RELID_ATTNUM_INDEX: RelFileId = RelFileId(2659);
pub const SYS_INDEX_INDRELID_INDEX: RelFileId = RelFileId(2679);
pub const SYS_CONSTRAINT: RelFileId = RelFileId(2606);
pub const SYS_CONSTRAINT_CONRELID_INDEX: RelFileId = RelFileId(2665);
pub const SYS_USER: RelFileId = RelFileId(1260);
pub const SYS_USER_NAME_INDEX: RelFileId = RelFileId(2676);
/// No PostgreSQL counterpart (it keeps ACLs in pg_class).
pub const SYS_PRIVILEGE: RelFileId = RelFileId(9100);
pub const SYS_PRIVILEGE_RELID_GRANTEE_INDEX: RelFileId = RelFileId(9101);
pub const SYS_SEQUENCE: RelFileId = RelFileId(2224);
pub const SYS_SEQUENCE_SEQRELID_INDEX: RelFileId = RelFileId(5002);
/// PostgreSQL's pg_rewrite.
pub const SYS_VIEW: RelFileId = RelFileId(2618);
pub const SYS_VIEW_VIEWRELID_INDEX: RelFileId = RelFileId(2693);

/// The system tables (their oids equal their relation ids).
pub const SYSTEM_TABLES: [RelFileId; 8] = [
    SYS_CLASS,
    SYS_ATTRIBUTE,
    SYS_INDEX,
    SYS_CONSTRAINT,
    SYS_USER,
    SYS_PRIVILEGE,
    SYS_SEQUENCE,
    SYS_VIEW,
];

/// The user initdb creates (PostgreSQL's BOOTSTRAP_SUPERUSERID).
pub const BOOTSTRAP_USER_OID: u32 = 10;

/// `relkind` values.
pub const RELKIND_TABLE: &str = "r";
pub const RELKIND_INDEX: &str = "i";
pub const RELKIND_SEQUENCE: &str = "S";
pub const RELKIND_VIEW: &str = "v";
/// Where the large values of a table are.
pub const RELKIND_TOAST: &str = "t";

/// `contype` values.
pub const CONTYPE_PRIMARY: &str = "p";
pub const CONTYPE_UNIQUE: &str = "u";
pub const CONTYPE_CHECK: &str = "c";
pub const CONTYPE_FOREIGN: &str = "f";

/// sys_class: oid, relname, relkind, relfilenode, relnatts, relowner (a
/// role's oid; 0 for an index, which belongs to its table's owner).
pub fn class_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Text,
            DataType::Text,
            DataType::Int8,
            DataType::Int4,
            DataType::Int8,
        ],
    }
}

/// sys_attribute: attrelid, attnum, attname, atttypid, atttypmod,
/// attnotnull, attdefault (DEFAULT expression as SQL text, or NULL),
/// attidentity (`a`: GENERATED ALWAYS, `d`: BY DEFAULT, else empty).
pub fn attribute_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Int4,
            DataType::Text,
            DataType::Int4,
            DataType::Int4,
            DataType::Bool,
            DataType::Text,
            DataType::Text,
        ],
    }
}

/// sys_constraint: oid, conname, contype, conrelid, conindid (the
/// enforcing unique index; for a foreign key the referenced one; 0 for
/// CHECK), conkey (column list as in indkey), consrc (CHECK expression as
/// SQL text, or NULL), confrelid (referenced table, 0 if not a foreign
/// key), confkey, confupdtype and confdeltype (PostgreSQL's action
/// letters a/r/c/n/d, empty if not a foreign key).
pub fn constraint_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Text,
            DataType::Text,
            DataType::Int8,
            DataType::Int8,
            DataType::Text,
            DataType::Text,
            DataType::Int8,
            DataType::Text,
            DataType::Text,
            DataType::Text,
        ],
    }
}

/// sys_user: oid, usename, usesuper, usecanlogin, passwd (a SCRAM
/// verifier in PostgreSQL's text format, or NULL for no password).
pub fn user_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Text,
            DataType::Bool,
            DataType::Bool,
            DataType::Text,
            DataType::Int4,
            DataType::TimestampTz,
        ],
    }
}

/// sys_privilege: relid, grantee (a role's oid, or 0 for PUBLIC),
/// privileges (PostgreSQL's ACL letters, see `Privileges`).
pub fn privilege_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![DataType::Int8, DataType::Int8, DataType::Text],
    }
}

/// sys_index: indexrelid, indrelid, indkey, indisunique, indisprimary,
/// indoption (per column: 1 for DESC, plus 2 for NULLS FIRST; "gin" and the
/// operator class for an inverted index), indpred
/// (the condition of a partial index as SQL text).
pub fn index_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Int8,
            DataType::Text,
            DataType::Bool,
            DataType::Bool,
            DataType::Text,
            DataType::Text,
        ],
    }
}

/// sys_sequence: seqrelid, seqtypid, seqstart, seqincrement, seqmin,
/// seqmax, seqcache, seqcycle, and the owning table's oid and column (0, 0
/// without one; PostgreSQL has them in pg_depend).
pub fn sequence_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![
            DataType::Int8,
            DataType::Int4,
            DataType::Int8,
            DataType::Int8,
            DataType::Int8,
            DataType::Int8,
            DataType::Int8,
            DataType::Bool,
            DataType::Int8,
            DataType::Int4,
        ],
    }
}

/// sys_view: viewrelid, viewquery (SQL text), viewuses (the oids of the
/// relations it names, as in indkey).
pub fn view_desc() -> TupleDesc {
    TupleDesc {
        attrs: vec![DataType::Int8, DataType::Text, DataType::Text],
    }
}

/// A system index: its relation, the catalog it indexes, the indexed
/// columns (1-based), and whether it is unique.
#[derive(Debug, Clone, Copy)]
pub struct SysIndex {
    pub rel: RelFileId,
    pub name: &'static str,
    pub table: RelFileId,
    pub columns: &'static [u16],
    pub unique: bool,
}

pub const SYS_INDEXES: [SysIndex; 9] = [
    SysIndex {
        rel: SYS_CLASS_OID_INDEX,
        name: "sys_class_oid_index",
        table: SYS_CLASS,
        columns: &[1],
        unique: true,
    },
    SysIndex {
        rel: SYS_CLASS_RELNAME_INDEX,
        name: "sys_class_relname_index",
        table: SYS_CLASS,
        columns: &[2],
        unique: true,
    },
    SysIndex {
        rel: SYS_ATTRIBUTE_RELID_ATTNUM_INDEX,
        name: "sys_attribute_relid_attnum_index",
        table: SYS_ATTRIBUTE,
        columns: &[1, 2],
        unique: true,
    },
    SysIndex {
        rel: SYS_INDEX_INDRELID_INDEX,
        name: "sys_index_indrelid_index",
        table: SYS_INDEX,
        columns: &[2],
        unique: false,
    },
    SysIndex {
        rel: SYS_CONSTRAINT_CONRELID_INDEX,
        name: "sys_constraint_conrelid_index",
        table: SYS_CONSTRAINT,
        columns: &[4],
        unique: false,
    },
    SysIndex {
        rel: SYS_USER_NAME_INDEX,
        name: "sys_user_name_index",
        table: SYS_USER,
        columns: &[2],
        unique: true,
    },
    SysIndex {
        rel: SYS_PRIVILEGE_RELID_GRANTEE_INDEX,
        name: "sys_privilege_relid_grantee_index",
        table: SYS_PRIVILEGE,
        columns: &[1, 2],
        unique: true,
    },
    SysIndex {
        rel: SYS_SEQUENCE_SEQRELID_INDEX,
        name: "sys_sequence_seqrelid_index",
        table: SYS_SEQUENCE,
        columns: &[1],
        unique: true,
    },
    SysIndex {
        rel: SYS_VIEW_VIEWRELID_INDEX,
        name: "sys_view_viewrelid_index",
        table: SYS_VIEW,
        columns: &[1],
        unique: true,
    },
];

/// A system table: relation id, name, and (column name, type) pairs.
pub type SysTable = (RelFileId, &'static str, Vec<(&'static str, DataType)>);

/// The system tables with their column names and types.
pub fn sys_tables() -> [SysTable; 8] {
    [
        (
            SYS_CLASS,
            "sys_class",
            vec![
                ("oid", DataType::Int8),
                ("relname", DataType::Text),
                ("relkind", DataType::Text),
                ("relfilenode", DataType::Int8),
                ("relnatts", DataType::Int4),
                ("relowner", DataType::Int8),
            ],
        ),
        (
            SYS_ATTRIBUTE,
            "sys_attribute",
            vec![
                ("attrelid", DataType::Int8),
                ("attnum", DataType::Int4),
                ("attname", DataType::Text),
                ("atttypid", DataType::Int4),
                ("atttypmod", DataType::Int4),
                ("attnotnull", DataType::Bool),
                ("attdefault", DataType::Text),
                ("attidentity", DataType::Text),
            ],
        ),
        (
            SYS_INDEX,
            "sys_index",
            vec![
                ("indexrelid", DataType::Int8),
                ("indrelid", DataType::Int8),
                ("indkey", DataType::Text),
                ("indisunique", DataType::Bool),
                ("indisprimary", DataType::Bool),
                ("indoption", DataType::Text),
                ("indpred", DataType::Text),
            ],
        ),
        (
            SYS_CONSTRAINT,
            "sys_constraint",
            vec![
                ("oid", DataType::Int8),
                ("conname", DataType::Text),
                ("contype", DataType::Text),
                ("conrelid", DataType::Int8),
                ("conindid", DataType::Int8),
                ("conkey", DataType::Text),
                ("consrc", DataType::Text),
                ("confrelid", DataType::Int8),
                ("confkey", DataType::Text),
                ("confupdtype", DataType::Text),
                ("confdeltype", DataType::Text),
            ],
        ),
        (
            SYS_USER,
            "sys_user",
            vec![
                ("oid", DataType::Int8),
                ("usename", DataType::Text),
                ("usesuper", DataType::Bool),
                ("usecanlogin", DataType::Bool),
                ("passwd", DataType::Text),
                ("useconnlimit", DataType::Int4),
                ("valuntil", DataType::TimestampTz),
            ],
        ),
        (
            SYS_PRIVILEGE,
            "sys_privilege",
            vec![
                ("relid", DataType::Int8),
                ("grantee", DataType::Int8),
                ("privileges", DataType::Text),
            ],
        ),
        (
            SYS_SEQUENCE,
            "sys_sequence",
            vec![
                ("seqrelid", DataType::Int8),
                ("seqtypid", DataType::Int4),
                ("seqstart", DataType::Int8),
                ("seqincrement", DataType::Int8),
                ("seqmin", DataType::Int8),
                ("seqmax", DataType::Int8),
                ("seqcache", DataType::Int8),
                ("seqcycle", DataType::Bool),
                ("seqownerrel", DataType::Int8),
                ("seqownercol", DataType::Int4),
            ],
        ),
        (
            SYS_VIEW,
            "sys_view",
            vec![
                ("viewrelid", DataType::Int8),
                ("viewquery", DataType::Text),
                ("viewuses", DataType::Text),
            ],
        ),
    ]
}

/// (type OID, typmod) of a data type, as stored in sys_attribute.
pub fn type_to_oid(ty: DataType) -> (i32, i32) {
    (ty.oid() as i32, ty.typmod())
}

/// The data type for a (type OID, typmod) pair.
pub fn oid_to_type(oid: i32, typmod: i32) -> Result<DataType> {
    u32::try_from(oid)
        .ok()
        .and_then(|oid| DataType::from_oid(oid, typmod))
        .ok_or(CatalogError::Corrupt("unknown type oid"))
}

/// Formats the order of an index's columns as stored in `indoption`.
pub fn format_indoption(order: &[KeyOrder]) -> String {
    let bits: Vec<String> = order
        .iter()
        .map(|o| (u8::from(o.desc) | u8::from(o.nulls_first) << 1).to_string())
        .collect();
    bits.join(" ")
}

/// What `indoption` starts with for an inverted index; the name of its
/// operator class follows.
const GIN: &str = "gin ";

/// Formats what sort of inverted index it is as stored in `indoption`.
pub fn format_gin(ops: GinOps) -> String {
    format!("{GIN}{}", ops.name())
}

/// The operator class in the `indoption` of an inverted index; `None` for
/// a B+Tree.
pub fn parse_gin(s: &str) -> Result<Option<GinOps>> {
    s.strip_prefix(GIN)
        .map(|n| GinOps::from_name(n).ok_or(CatalogError::Corrupt("bad indoption")))
        .transpose()
}

/// Parses `indoption` of a B+Tree.
pub fn parse_indoption(s: &str) -> Result<Vec<KeyOrder>> {
    s.split_whitespace()
        .map(|o| match o.parse::<u8>() {
            Ok(b @ 0..=3) => Ok(KeyOrder {
                desc: b & 1 != 0,
                nulls_first: b & 2 != 0,
            }),
            _ => Err(CatalogError::Corrupt("bad indoption")),
        })
        .collect()
}

/// Formats an index column list as stored in `indkey`.
pub fn format_indkey(columns: &[u16]) -> String {
    columns
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_indkey(s: &str) -> Result<Vec<u16>> {
    s.split_whitespace()
        .map(|c| c.parse().map_err(|_| CatalogError::Corrupt("bad indkey")))
        .collect()
}

/// Reads column `i` of a catalog row.
pub fn int(v: &[Value], i: usize) -> Result<i64> {
    match v.get(i) {
        Some(Value::Int8(x)) => Ok(*x),
        Some(Value::Int4(x)) => Ok(i64::from(*x)),
        _ => Err(CatalogError::Corrupt("expected an integer column")),
    }
}

/// Reads a nullable text column.
pub fn opt_text(v: &[Value], i: usize) -> Result<Option<String>> {
    match v.get(i) {
        Some(Value::Null) => Ok(None),
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        _ => Err(CatalogError::Corrupt("expected a text column")),
    }
}

pub fn text(v: &[Value], i: usize) -> Result<String> {
    match v.get(i) {
        Some(Value::Text(s)) => Ok(s.clone()),
        _ => Err(CatalogError::Corrupt("expected a text column")),
    }
}

pub fn boolean(v: &[Value], i: usize) -> Result<bool> {
    match v.get(i) {
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(CatalogError::Corrupt("expected a boolean column")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_oids_roundtrip() {
        for ty in [
            DataType::Bool,
            DataType::Bytea,
            DataType::Uuid,
            DataType::Json,
            DataType::Jsonb,
            DataType::Int2,
            DataType::Int4,
            DataType::Int8,
            DataType::Float8,
            DataType::Date,
            DataType::Timestamp,
            DataType::TimestampTz,
            DataType::Text,
            DataType::Varchar(None),
            DataType::Char(None),
            DataType::Char(Some(3)),
            DataType::Varchar(Some(30)),
            DataType::Numeric(None),
            DataType::Numeric(Some((10, 2))),
            DataType::Numeric(Some((5, -3))),
            DataType::Array(crate::types::Elem::INT4),
        ] {
            let (oid, m) = type_to_oid(ty);
            assert_eq!(oid_to_type(oid, m).unwrap(), ty);
        }
        assert!(oid_to_type(9999, -1).is_err());
    }

    #[test]
    fn indkey_roundtrip() {
        assert_eq!(format_indkey(&[1, 3]), "1 3");
        assert_eq!(parse_indkey("1 3").unwrap(), vec![1, 3]);
        assert!(parse_indkey("x").is_err());
    }
}
