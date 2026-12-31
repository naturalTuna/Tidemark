//! The SQL standard's information_schema: the views tools ask first, over
//! the same [`Objects`] as `pg_catalog`. As the standard says, a user sees
//! the relations they own or have some privilege on.

use super::pgcatalog::{Objects, columns, int, opt_text, rule, schema, text, type_name};
use super::sysviews::ViewRows;
use crate::catalog::{Identity, PUBLIC_OID, Privileges, RelationInfo, SequenceInfo, SequenceType};
use crate::types::{DataType, Value};

/// The views, with their schema: they are not found without it.
pub const NAMES: [&str; 12] = [
    "information_schema.check_constraints",
    "information_schema.columns",
    "information_schema.constraint_column_usage",
    "information_schema.key_column_usage",
    "information_schema.referential_constraints",
    "information_schema.role_table_grants",
    "information_schema.schemata",
    "information_schema.sequences",
    "information_schema.table_constraints",
    "information_schema.table_privileges",
    "information_schema.tables",
    "information_schema.views",
];

const NULL: Value = Value::Null;

fn yes(b: bool) -> Value {
    text(if b { "YES" } else { "NO" })
}

/// The rows of the view `name` (with its schema), or `None` if there is no
/// such view.
pub fn view(name: &str, o: &Objects) -> Option<ViewRows> {
    let (spec, rows) = match name.strip_prefix("information_schema.")? {
        "schemata" => schemata(o),
        "tables" => tables(o),
        "columns" => table_columns(o),
        "views" => views(o),
        "table_constraints" => table_constraints(o),
        "key_column_usage" => key_column_usage(o),
        "constraint_column_usage" => constraint_column_usage(o),
        "referential_constraints" => referential_constraints(o),
        "check_constraints" => check_constraints(o),
        "sequences" => sequences(o),
        "table_privileges" | "role_table_grants" => table_privileges(o),
        _ => return None,
    };
    Some(ViewRows {
        columns: columns(spec),
        rows,
    })
}

type Rows = (&'static str, Vec<Vec<Value>>);

/// The names that identify an object: database, schema, name.
fn named(o: &Objects, relation: u32, name: &str) -> [Value; 3] {
    [text(&o.database), text(schema(relation)), text(name)]
}

fn schemata(o: &Objects) -> Rows {
    let owner = opt_text(o.role(crate::catalog::schema::BOOTSTRAP_USER_OID));
    let rows = ["pg_catalog", "public", "information_schema"]
        .iter()
        .map(|s| {
            vec![
                text(&o.database),
                text(s),
                owner.clone(),
                NULL,
                NULL,
                NULL,
                NULL,
            ]
        });
    (
        "catalog_name:t schema_name:t schema_owner:t default_character_set_catalog:t \
         default_character_set_schema:t default_character_set_name:t sql_path:t",
        rows.collect(),
    )
}

/// The tables and views shown to the role, and whether each is a view.
fn relations(o: &Objects) -> impl Iterator<Item = (&RelationInfo, bool)> {
    let tables = o.tables.iter().map(|t| (&t.info, false));
    let views = o.views.iter().map(|v| (v, true));
    tables.chain(views).filter(|(r, _)| o.shown(r.oid))
}

fn tables(o: &Objects) -> Rows {
    let rows = relations(o).map(|(r, view)| {
        let mut row = named(o, r.oid, &r.name).to_vec();
        row.push(text(if view { "VIEW" } else { "BASE TABLE" }));
        row.extend([NULL, NULL, NULL, NULL, NULL]);
        row.extend([yes(!view), yes(false), NULL]);
        row
    });
    (
        "table_catalog:t table_schema:t table_name:t table_type:t \
         self_referencing_column_name:t reference_generation:t user_defined_type_catalog:t \
         user_defined_type_schema:t user_defined_type_name:t is_insertable_into:t is_typed:t \
         commit_action:t",
        rows.collect(),
    )
}

/// character_maximum_length and character_octet_length.
fn char_lengths(ty: DataType) -> [Value; 2] {
    match ty {
        // The longest value of an unlimited type, as PostgreSQL gives it.
        DataType::Text | DataType::Varchar(None) | DataType::Char(None) => {
            [NULL, Value::Int4(1 << 30)]
        }
        DataType::Varchar(Some(n)) | DataType::Char(Some(n)) => {
            let n = usize::try_from(n).unwrap_or(usize::MAX);
            [int(n), int(n.saturating_mul(4))]
        }
        _ => [NULL, NULL],
    }
}

/// numeric_precision, its radix, and numeric_scale.
fn precision(ty: DataType) -> [Value; 3] {
    let v = Value::Int4;
    match ty {
        DataType::Int2 => [v(16), v(2), v(0)],
        DataType::Int4 => [v(32), v(2), v(0)],
        DataType::Int8 => [v(64), v(2), v(0)],
        DataType::Float8 => [v(53), v(2), NULL],
        DataType::Numeric(Some((p, s))) => [v(p), v(10), v(s)],
        DataType::Numeric(None) => [NULL, v(10), NULL],
        _ => [NULL, NULL, NULL],
    }
}

/// The type without its length or precision.
fn base_type(ty: DataType) -> String {
    match ty {
        DataType::Varchar(_) => DataType::Varchar(None).to_string(),
        DataType::Char(_) => "character".to_owned(),
        DataType::Numeric(_) => DataType::Numeric(None).to_string(),
        DataType::Array(_) => "ARRAY".to_owned(),
        t => t.to_string(),
    }
}

fn table_columns(o: &Objects) -> Rows {
    let mut rows = Vec::new();
    for (r, view) in relations(o) {
        for (c, n) in r.columns.iter().zip(1..) {
            let mut row = named(o, r.oid, &r.name).to_vec();
            row.push(text(&c.name));
            row.push(Value::Int4(n));
            row.push(match c.identity {
                Some(_) => NULL,
                None => opt_text(c.default.as_deref()),
            });
            row.push(yes(!c.not_null));
            row.push(text(&base_type(c.ty)));
            row.extend(char_lengths(c.ty));
            row.extend(precision(c.ty));
            row.push(match c.ty {
                DataType::Date => Value::Int4(0),
                DataType::Timestamp | DataType::TimestampTz => Value::Int4(6),
                _ => NULL,
            });
            // Intervals, character sets, collations and domains.
            row.extend(std::iter::repeat_n(NULL, 11));
            row.extend([
                text(&o.database),
                text("pg_catalog"),
                text(&type_name(c.ty)),
                NULL,
                NULL,
                NULL,
                NULL,
                text(&n.to_string()),
                yes(false),
                yes(c.identity.is_some()),
            ]);
            let owned = Some((r.oid, u16::try_from(n).unwrap_or(0)));
            let seq = (o.sequences.iter())
                .find(|s| c.identity.is_some() && s.def.owned_by == owned)
                .map(|s| (&s.def.steps, s.def.start));
            row.push(match c.identity {
                None => NULL,
                Some(Identity::Always) => text("ALWAYS"),
                Some(Identity::ByDefault) => text("BY DEFAULT"),
            });
            match seq {
                Some((s, start)) => {
                    row.extend([start, s.increment, s.max, s.min].map(|n| text(&n.to_string())));
                    row.push(yes(s.cycle));
                }
                None => row.extend([NULL, NULL, NULL, NULL, yes(false)]),
            }
            row.extend([text("NEVER"), NULL, yes(!view)]);
            rows.push(row);
        }
    }
    (
        "table_catalog:t table_schema:t table_name:t column_name:t ordinal_position:4 \
         column_default:t is_nullable:t data_type:t character_maximum_length:4 \
         character_octet_length:4 numeric_precision:4 numeric_precision_radix:4 numeric_scale:4 \
         datetime_precision:4 interval_type:t interval_precision:4 character_set_catalog:t \
         character_set_schema:t character_set_name:t collation_catalog:t collation_schema:t \
         collation_name:t domain_catalog:t domain_schema:t domain_name:t udt_catalog:t \
         udt_schema:t udt_name:t scope_catalog:t scope_schema:t scope_name:t \
         maximum_cardinality:4 dtd_identifier:t is_self_referencing:t is_identity:t \
         identity_generation:t identity_start:t identity_increment:t identity_maximum:t \
         identity_minimum:t identity_cycle:t is_generated:t generation_expression:t \
         is_updatable:t",
        rows,
    )
}

fn views(o: &Objects) -> Rows {
    let rows = relations(o).filter_map(|(r, _)| {
        let v = r.view.as_ref()?;
        let mut row = named(o, r.oid, &r.name).to_vec();
        // The query is only for its owner to see.
        let mine = o.me == Some(r.owner);
        let superuser = o.roles.iter().any(|u| Some(u.oid) == o.me && u.superuser);
        row.push(if mine || superuser {
            Value::Text(format!(" {};", v.query))
        } else {
            NULL
        });
        row.push(text("NONE"));
        row.extend(std::iter::repeat_n(yes(false), 5));
        Some(row)
    });
    (
        "table_catalog:t table_schema:t table_name:t view_definition:t check_option:t \
         is_updatable:t is_insertable_into:t is_trigger_updatable:t is_trigger_deletable:t \
         is_trigger_insertable_into:t",
        rows.collect(),
    )
}

/// Every constraint but NOT NULL, which is only in `columns.is_nullable`.
fn table_constraints(o: &Objects) -> Rows {
    let rows = o
        .constraints()
        .filter(|(t, ..)| o.shown(t.info.oid))
        .map(|(t, c, _)| {
            let (kind, distinct) = match c {
                _ if c.foreign.is_some() => ("FOREIGN KEY", NULL),
                _ if c.check.is_some() => ("CHECK", NULL),
                _ if c.primary => ("PRIMARY KEY", NULL),
                _ => ("UNIQUE", yes(true)),
            };
            let mut row = named(o, t.info.oid, &c.name).to_vec();
            row.extend(named(o, t.info.oid, &t.info.name));
            row.extend([text(kind), yes(false), yes(false), yes(true), distinct]);
            row
        });
    (
        "constraint_catalog:t constraint_schema:t constraint_name:t table_catalog:t \
         table_schema:t table_name:t constraint_type:t is_deferrable:t initially_deferred:t \
         enforced:t nulls_distinct:t",
        rows.collect(),
    )
}

fn key_column_usage(o: &Objects) -> Rows {
    let mut rows = Vec::new();
    for (t, c, _) in o.constraints().filter(|(t, ..)| o.shown(t.info.oid)) {
        // Empty for a CHECK. A foreign key's columns are in the order of
        // the unique index they refer to.
        for (&col, n) in c.columns.iter().zip(1..) {
            let Some(column) = t.info.columns.get(usize::from(col).wrapping_sub(1)) else {
                continue;
            };
            let mut row = named(o, t.info.oid, &c.name).to_vec();
            row.extend(named(o, t.info.oid, &t.info.name));
            row.extend([
                text(&column.name),
                Value::Int4(n),
                c.foreign.as_ref().map_or(NULL, |_| Value::Int4(n)),
            ]);
            rows.push(row);
        }
    }
    (
        "constraint_catalog:t constraint_schema:t constraint_name:t table_catalog:t \
         table_schema:t table_name:t column_name:t ordinal_position:4 \
         position_in_unique_constraint:4",
        rows,
    )
}

/// The columns a constraint needs: those of a key, or those a foreign key
/// refers to. The columns in a CHECK are not listed.
fn constraint_column_usage(o: &Objects) -> Rows {
    let mut rows = Vec::new();
    for (t, c, _) in o.constraints() {
        let (table, cols) = match &c.foreign {
            None => (Some(t), &c.columns),
            Some(f) => (o.table(f.parent), &f.parent_columns),
        };
        let Some(used) = table.filter(|t| o.shown(t.info.oid)) else {
            continue;
        };
        for &col in cols {
            if let Some(column) = used.info.columns.get(usize::from(col).wrapping_sub(1)) {
                let mut row = named(o, used.info.oid, &used.info.name).to_vec();
                row.push(text(&column.name));
                row.extend(named(o, t.info.oid, &c.name));
                rows.push(row);
            }
        }
    }
    (
        "table_catalog:t table_schema:t table_name:t column_name:t constraint_catalog:t \
         constraint_schema:t constraint_name:t",
        rows,
    )
}

fn referential_constraints(o: &Objects) -> Rows {
    let rows = o.constraints().filter_map(|(t, c, _)| {
        let f = c.foreign.as_ref().filter(|_| o.shown(t.info.oid))?;
        // None if the foreign key refers to a unique index of no constraint.
        let key = o.table(f.parent).and_then(|p| {
            (p.constraints.iter())
                .find(|k| k.foreign.is_none() && k.index.is_some() && k.index == c.index)
        });
        let mut row = named(o, t.info.oid, &c.name).to_vec();
        match key {
            Some(k) => row.extend(named(o, f.parent, &k.name)),
            None => row.extend([NULL, NULL, NULL]),
        }
        row.extend([text("NONE"), rule(f.on_update), rule(f.on_delete)]);
        Some(row)
    });
    (
        "constraint_catalog:t constraint_schema:t constraint_name:t \
         unique_constraint_catalog:t unique_constraint_schema:t unique_constraint_name:t \
         match_option:t update_rule:t delete_rule:t",
        rows.collect(),
    )
}

fn check_constraints(o: &Objects) -> Rows {
    let rows = o.constraints().filter_map(|(t, c, _)| {
        let check = c.check.as_ref().filter(|_| o.shown(t.info.oid))?;
        let mut row = named(o, t.info.oid, &c.name).to_vec();
        row.push(Value::Text(format!("({check})")));
        Some(row)
    });
    (
        "constraint_catalog:t constraint_schema:t constraint_name:t check_clause:t",
        rows.collect(),
    )
}

/// The sequences but those of identity columns, which belong to the column.
fn sequences(o: &Objects) -> Rows {
    let shown = |s: &&SequenceInfo| o.shown(s.oid) && o.identity(s).is_none();
    let rows = o.sequences.iter().filter(shown).map(|s| {
        let mut row = named(o, s.oid, &s.name).to_vec();
        row.extend([
            text(s.def.ty.name()),
            Value::Int4(match s.def.ty {
                SequenceType::SmallInt => 16,
                SequenceType::Integer => 32,
                SequenceType::BigInt => 64,
            }),
            Value::Int4(2),
            Value::Int4(0),
        ]);
        let steps = &s.def.steps;
        row.extend(
            [s.def.start, steps.min, steps.max, steps.increment].map(|n| text(&n.to_string())),
        );
        row.push(yes(steps.cycle));
        row
    });
    (
        "sequence_catalog:t sequence_schema:t sequence_name:t data_type:t numeric_precision:4 \
         numeric_precision_radix:4 numeric_scale:4 start_value:t minimum_value:t \
         maximum_value:t increment:t cycle_option:t",
        rows.collect(),
    )
}

/// The privileges on tables and views: the owner's, who holds them all and
/// may grant them, and those granted.
fn table_privileges(o: &Objects) -> Rows {
    let mut rows = Vec::new();
    for (r, _) in relations(o) {
        let owner = o.role(r.owner).unwrap_or("?");
        let mut add = |grantee: &str, p: Privileges, grantable: bool| {
            for name in p.names() {
                let mut row = vec![text(owner), text(grantee)];
                row.extend(named(o, r.oid, &r.name));
                row.extend([text(name), yes(grantable), yes(name == "SELECT")]);
                rows.push(row);
            }
        };
        add(owner, Privileges::ALL, true);
        for g in o.grants.get(&r.oid).into_iter().flatten() {
            match g.grantee {
                PUBLIC_OID => add("PUBLIC", g.privileges, false),
                role => add(o.role(role).unwrap_or("?"), g.privileges, false),
            }
        }
    }
    (
        "grantor:t grantee:t table_catalog:t table_schema:t table_name:t privilege_type:t \
         is_grantable:t with_hierarchy:t",
        rows,
    )
}
