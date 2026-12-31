//! System views computed when queried (no stored rows), with a subset of
//! the columns of PostgreSQL's: pg_stat_user_tables (DESIGN r14),
//! pg_stat_activity and pg_locks (r15), pg_stat_replication (r21),
//! pg_stat_ssl (step 36); and
//! the catalog views under Tidemark's own names (step 26): tm_tables,
//! tm_columns, tm_indexes, tm_constraints, tm_users, tm_privileges,
//! tm_sequences. The sys_* tables are
//! the storage layout; the tm_* views are what users and tools read.
//! Without a session environment the views are empty. PostgreSQL's catalogs
//! are in [`super::pgcatalog`] and [`super::infoschema`].

use std::collections::HashMap;

use super::binder::Env;
use super::error::Result;
use super::settings::{self, Current};
use crate::access::gin::GinOps;
use crate::access::sequence;
use crate::catalog::{
    Catalog, CatalogError, ConstraintInfo, FkAction, Identity, IndexInfo, PUBLIC_OID, RelationInfo,
};
use crate::lock::LockTag;
use crate::stats::StatsCollector;
use crate::storage::page::PAGE_SIZE;
use crate::txn::Transaction;
use crate::types::{DataType, Value};
use crate::wal::recovery::FIRST_OID;

/// A view's columns and current rows.
pub struct ViewRows {
    pub columns: Vec<(&'static str, DataType)>,
    pub rows: Vec<Vec<Value>>,
}

/// The rows of system view `name`, or `None` if there is no such view.
pub fn view(
    name: &str,
    cat: &Catalog,
    txn: &mut Transaction,
    env: Option<Env<'_>>,
) -> Result<Option<ViewRows>> {
    let mut v = match name {
        "pg_stat_user_tables" => {
            let empty = StatsCollector::new();
            stat_user_tables(cat, txn, env.map_or(&empty, |e| e.stats))?
        }
        "pg_stat_activity" => stat_activity(env),
        "pg_locks" => locks(env),
        "pg_stat_replication" => stat_replication(env),
        "pg_stat_ssl" => stat_ssl(env),
        "pg_cursors" => cursors(env),
        "tm_wait_events" => tm_wait_events(env),
        "tm_settings" => tm_settings(env),
        "pg_settings" => pg_settings(txn, env)?,
        "tm_tables" => tm_tables(cat, txn)?,
        "tm_columns" => tm_columns(cat, txn)?,
        "tm_indexes" => tm_indexes(cat, txn)?,
        "tm_constraints" => tm_constraints(cat, txn)?,
        "tm_users" => tm_users(cat, txn)?,
        "tm_privileges" => tm_privileges(cat, txn)?,
        "tm_sequences" => tm_sequences(cat, txn)?,
        "tm_views" => tm_views(cat, txn)?,
        _ => return Ok(None),
    };
    if env.is_none() {
        v.rows.clear();
    }
    Ok(Some(v))
}

/// Names of the system views of this module. No table or index may take the
/// name of a system view ([`is_view`]).
pub const VIEW_NAMES: [&str; 17] = [
    "pg_cursors",
    "pg_settings",
    "pg_stat_user_tables",
    "pg_stat_activity",
    "pg_stat_ssl",
    "pg_locks",
    "pg_stat_replication",
    "tm_tables",
    "tm_columns",
    "tm_indexes",
    "tm_constraints",
    "tm_users",
    "tm_privileges",
    "tm_sequences",
    "tm_views",
    "tm_wait_events",
    "tm_settings",
];

/// Whether `name` is a system view.
pub fn is_view(name: &str) -> bool {
    VIEW_NAMES.contains(&name)
        || super::pgcatalog::NAMES.contains(&name)
        || super::infoschema::NAMES.contains(&name)
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

/// The session's cursors.
fn cursors(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Bool, Text, TimestampTz};
    let rows = env.into_iter().flat_map(|e| e.cursors.iter());
    ViewRows {
        columns: vec![
            ("name", Text),
            ("statement", Text),
            ("is_holdable", Bool),
            ("is_binary", Bool),
            ("is_scrollable", Bool),
            ("creation_time", TimestampTz),
        ],
        rows: rows
            .map(|(name, c)| {
                vec![
                    text(name),
                    text(&c.statement),
                    Value::Bool(c.hold),
                    Value::Bool(false),
                    Value::Bool(c.scroll),
                    Value::TimestampTz(c.created),
                ]
            })
            .collect(),
    }
}

fn stat_activity(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Int4, Text, Timestamp};
    let columns = vec![
        ("pid", Int4),
        ("datname", Text),
        ("usename", Text),
        ("application_name", Text),
        ("client_addr", Text),
        ("backend_start", Timestamp),
        ("xact_start", Timestamp),
        ("state", Text),
        ("query", Text),
    ];
    let rows = env
        .map(|e| e.activity.snapshot())
        .unwrap_or_default()
        .into_iter()
        .map(|b| {
            vec![
                Value::Int4(i32::try_from(b.pid).unwrap_or(i32::MAX)),
                text(&b.database),
                text(&b.user),
                text(&b.application_name),
                b.client_addr.as_deref().map_or(Value::Null, text),
                Value::Timestamp(b.backend_start),
                b.xact_start.map_or(Value::Null, Value::Timestamp),
                text(b.state.name()),
                text(&b.query),
            ]
        })
        .collect();
    ViewRows { columns, rows }
}

/// Each session's TLS connection (PostgreSQL's pg_stat_ssl without the
/// client certificate columns: no client certificates are asked for).
fn stat_ssl(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Bool, Int4, Text};
    let columns = vec![
        ("pid", Int4),
        ("ssl", Bool),
        ("version", Text),
        ("cipher", Text),
        ("bits", Int4),
    ];
    let rows = env
        .map(|e| e.activity.snapshot())
        .unwrap_or_default()
        .into_iter()
        .map(|b| {
            let pid = Value::Int4(i32::try_from(b.pid).unwrap_or(i32::MAX));
            match b.ssl {
                Some(s) => vec![
                    pid,
                    Value::Bool(true),
                    text(&s.version),
                    text(&s.cipher),
                    Value::Int4(s.bits),
                ],
                None => vec![
                    pid,
                    Value::Bool(false),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ],
            }
        })
        .collect();
    ViewRows { columns, rows }
}

/// The server's settings, from tidemark.conf and `-c` (PostgreSQL's
/// pg_settings, with fewer columns). What a session has SET is not here:
/// SHOW tells that.
fn tm_settings(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Bool, Text};
    let columns = vec![
        ("name", Text),
        ("setting", Text),
        ("boot_val", Text),
        ("context", Text),
        ("pending_restart", Bool),
    ];
    let rows = env
        .map(|e| e.settings.lock().clone())
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            vec![
                text(s.name),
                text(&s.value),
                text(&s.default),
                text(if s.reload { "reload" } else { "restart" }),
                Value::Bool(s.pending_restart),
            ]
        })
        .collect();
    ViewRows { columns, rows }
}

/// The session's parameters under PostgreSQL's names (the columns clients
/// read). Times are in milliseconds.
fn pg_settings(txn: &Transaction, env: Option<Env<'_>>) -> Result<ViewRows> {
    use DataType::{Bool, Text};
    let columns = vec![
        ("name", Text),
        ("setting", Text),
        ("unit", Text),
        ("short_desc", Text),
        ("context", Text),
        ("vartype", Text),
        ("boot_val", Text),
        ("reset_val", Text),
        ("pending_restart", Bool),
    ];
    let Some(env) = env else {
        return Ok(ViewRows {
            columns,
            rows: Vec::new(),
        });
    };
    let now = Current::of(txn);
    let defaults = env.db.default_settings();
    let limit = env.db.max_connections();
    let mut rows = Vec::new();
    for [name, value, description] in env.session.show_all(Some(now), limit)? {
        let (_, reset) = defaults.show(&name, None, limit)?;
        let (value, kind, unit) = settings::describe(&name, &value);
        let (reset, _, _) = settings::describe(&name, &reset);
        rows.push(vec![
            text(&name),
            text(&value),
            unit.map_or(Value::Null, text),
            text(&description),
            text(if settings::can_set(&name) {
                "user"
            } else {
                "internal"
            }),
            text(kind),
            text(&reset),
            text(&reset),
            Value::Bool(false),
        ]);
    }
    Ok(ViewRows { columns, rows })
}

/// Cumulative waits since startup, one row per wait event (times in
/// microseconds).
fn tm_wait_events(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Int8, Text};
    let columns = vec![
        ("wait_event_type", Text),
        ("wait_event", Text),
        ("waits", Int8),
        ("total_us", Int8),
        ("max_us", Int8),
    ];
    let mut events = Vec::new();
    if let Some(e) = env {
        events.extend(e.locks.wait_stats());
        events.extend(e.pool.wait_stats());
        if let Some(wal) = e.pool.wal() {
            events.extend(wal.wait_stats());
        }
    }
    let int8 = |v: u64| Value::Int8(i64::try_from(v).unwrap_or(i64::MAX));
    let rows = events
        .into_iter()
        .map(|w| {
            vec![
                text(w.event_type),
                text(w.event),
                int8(w.totals.count),
                int8(w.totals.total_us),
                int8(w.totals.max_us),
            ]
        })
        .collect();
    ViewRows { columns, rows }
}

fn locks(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Bool, Int4, Int8, Text};
    let columns = vec![
        ("locktype", Text),
        ("relation", Int8),
        ("transactionid", Int8),
        ("classid", Int8),
        ("objid", Int8),
        ("objsubid", Int4),
        ("mode", Text),
        ("granted", Bool),
        ("pid", Int4),
    ];
    let mut rows = Vec::new();
    if let Some(e) = env {
        let backends = e.activity.snapshot();
        for l in e.locks.snapshot() {
            let (kind, rel, xid) = match &l.tag {
                LockTag::Relation(r) => ("relation", Value::Int8(i64::from(r.0)), Value::Null),
                LockTag::Transaction(x) => (
                    "transactionid",
                    Value::Null,
                    Value::Int8(i64::try_from(x.0).unwrap_or(i64::MAX)),
                ),
                // Foreign key locks on a unique index key (no PostgreSQL
                // counterpart: it uses tuple locks).
                LockTag::Key { index, .. } => ("key", Value::Int8(i64::from(index.0)), Value::Null),
                LockTag::Role(_) => ("role", Value::Null, Value::Null),
                LockTag::Advisory { .. } => ("advisory", Value::Null, Value::Null),
            };
            // As PostgreSQL shows an advisory lock: the halves of its number,
            // and 2 if it was given as two.
            let [class, obj, sub] = match l.tag {
                LockTag::Advisory { key, two } => [
                    Value::Int8(key.cast_unsigned().unbounded_shr(32).cast_signed()),
                    Value::Int8(key & 0xffff_ffff),
                    Value::Int4(if two { 2 } else { 1 }),
                ],
                _ => [Value::Null, Value::Null, Value::Null],
            };
            let pid = backends
                .iter()
                .find(|b| b.txn == Some(l.owner) || b.lock_owner == Some(l.owner))
                .map_or(Value::Null, |b| {
                    Value::Int4(i32::try_from(b.pid).unwrap_or(i32::MAX))
                });
            rows.push(vec![
                text(kind),
                rel,
                xid,
                class,
                obj,
                sub,
                text(l.mode.pg_name()),
                Value::Bool(l.granted),
                pid,
            ]);
        }
    }
    ViewRows { columns, rows }
}

fn stat_replication(env: Option<Env<'_>>) -> ViewRows {
    use DataType::{Int4, Text};
    let columns = vec![
        ("pid", Int4),
        ("application_name", Text),
        ("client_addr", Text),
        ("client_port", Int4),
        ("state", Text),
        ("sent_lsn", Text),
        ("write_lsn", Text),
        ("flush_lsn", Text),
        ("replay_lsn", Text),
        ("sync_state", Text),
        // Not in PostgreSQL, which has no reader nodes.
        ("role", Text),
    ];
    let rows = env
        .and_then(|e| e.replication)
        .map(|r| r.status())
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            // Before the start request the positions are not known yet.
            let lsn = |l: crate::storage::page::Lsn| {
                if s.streaming {
                    text(&l.to_string())
                } else {
                    Value::Null
                }
            };
            // The receiver reports append and flush together.
            vec![
                Value::Int4(i32::try_from(s.id).unwrap_or(i32::MAX)),
                text(&s.name),
                text(&crate::server::config::canonical(s.peer.ip()).to_string()),
                Value::Int4(i32::from(s.peer.port())),
                text(if s.streaming { "streaming" } else { "startup" }),
                lsn(s.sent),
                lsn(s.flushed),
                lsn(s.flushed),
                lsn(s.replayed),
                text(if s.sync { "sync" } else { "async" }),
                // Known from the start request.
                match (s.streaming, s.reader) {
                    (false, _) => Value::Null,
                    (true, true) => text("reader"),
                    (true, false) => text("standby"),
                },
            ]
        })
        .collect();
    ViewRows { columns, rows }
}

fn stat_user_tables(
    cat: &Catalog,
    txn: &mut Transaction,
    stats: &StatsCollector,
) -> Result<ViewRows> {
    use DataType::{Int8, Text, Timestamp};
    let columns = vec![
        ("relid", Int8),
        ("relname", Text),
        ("n_tup_ins", Int8),
        ("n_tup_upd", Int8),
        ("n_tup_hot_upd", Int8),
        ("n_tup_del", Int8),
        ("n_live_tup", Int8),
        ("n_dead_tup", Int8),
        ("last_vacuum", Timestamp),
        ("last_autovacuum", Timestamp),
        ("vacuum_count", Int8),
        ("autovacuum_count", Int8),
    ];
    let count = |n: u64| Value::Int8(i64::try_from(n).unwrap_or(i64::MAX));
    let time = |t: Option<i64>| t.map_or(Value::Null, Value::Timestamp);
    let mut rows = Vec::new();
    for t in cat.tables(txn)? {
        if t.oid < FIRST_OID {
            continue;
        }
        let s = stats.get(t.oid);
        rows.push(vec![
            Value::Int8(i64::from(t.oid)),
            Value::Text(t.name),
            count(s.n_tup_ins),
            count(s.n_tup_upd),
            count(s.n_tup_hot_upd),
            count(s.n_tup_del),
            count(s.n_live_tup),
            count(s.n_dead_tup),
            time(s.last_vacuum),
            time(s.last_autovacuum),
            count(s.vacuum_count),
            count(s.autovacuum_count),
        ]);
    }
    Ok(ViewRows { columns, rows })
}

/// Size on disk of `rel`, or NULL if it cannot be read (a file another
/// transaction is creating or the writer dropped).
fn size_bytes(cat: &Catalog, rel: crate::storage::backend::RelFileId) -> Value {
    cat.pool().nblocks(rel).map_or(Value::Null, |n| {
        Value::Int8(i64::from(n) * i64::try_from(PAGE_SIZE).unwrap_or(i64::MAX))
    })
}

/// Column names of `table` at 1-based positions, joined with ", ".
pub(super) fn column_list(table: &RelationInfo, positions: &[u16]) -> String {
    positions
        .iter()
        .map(|&p| {
            table
                .columns
                .get(usize::from(p).wrapping_sub(1))
                .map_or("?", |c| c.name.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// tm_tables: every table, system tables included (`system`).
fn tm_tables(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Bool, Int4, Int8, Text};
    let columns = vec![
        ("table_oid", Int8),
        ("table_name", Text),
        ("system", Bool),
        ("column_count", Int4),
        ("size_bytes", Int8),
        ("owner", Text),
        ("large_values_bytes", Int8),
    ];
    let names = RoleNames::read(cat, txn)?;
    let rows = cat
        .tables(txn)?
        .into_iter()
        .map(|t| {
            vec![
                Value::Int8(i64::from(t.oid)),
                text(&t.name),
                Value::Bool(t.oid < FIRST_OID),
                Value::Int4(i32::try_from(t.columns.len()).unwrap_or(i32::MAX)),
                size_bytes(cat, t.rel),
                names.name(t.owner),
                t.toast.map_or(Value::Null, |x| size_bytes(cat, x.rel)),
            ]
        })
        .collect();
    Ok(ViewRows { columns, rows })
}

/// tm_views: every view with its query.
fn tm_views(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Int8, Text};
    let columns = vec![
        ("view_oid", Int8),
        ("view_name", Text),
        ("owner", Text),
        ("definition", Text),
    ];
    let names = RoleNames::read(cat, txn)?;
    let rows = cat
        .views(txn)?
        .into_iter()
        .map(|v| {
            vec![
                Value::Int8(i64::from(v.oid)),
                text(&v.name),
                names.name(v.owner),
                v.view.as_ref().map_or(Value::Null, |d| text(&d.query)),
            ]
        })
        .collect();
    Ok(ViewRows { columns, rows })
}

/// The names of all roles, by oid.
struct RoleNames(HashMap<u32, String>);

impl RoleNames {
    fn read(cat: &Catalog, txn: &mut Transaction) -> Result<Self> {
        Ok(Self(
            cat.users(txn)?
                .into_iter()
                .map(|u| (u.oid, u.name))
                .collect(),
        ))
    }

    fn name(&self, oid: u32) -> Value {
        self.0
            .get(&oid)
            .map_or_else(|| Value::Text(format!("<oid {oid}>")), |n| text(n))
    }
}

/// tm_privileges: one row per table or sequence, grantee and granted privilege
/// (information_schema.table_privileges in PostgreSQL). Owners and
/// superusers hold every privilege without a row (tm_tables.owner,
/// tm_users.superuser).
fn tm_privileges(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::Text;
    let columns = vec![("table_name", Text), ("grantee", Text), ("privilege", Text)];
    let names = RoleNames::read(cat, txn)?;
    let mut rows = Vec::new();
    let mut relations = cat.tables(txn)?;
    relations.extend(cat.views(txn)?);
    relations.extend(cat.sequence_relations(txn)?);
    for t in relations {
        for g in cat.grants_on(txn, t.oid)? {
            let grantee = match g.grantee {
                PUBLIC_OID => text("PUBLIC"),
                oid => names.name(oid),
            };
            rows.extend(
                g.privileges
                    .names()
                    .map(|p| vec![text(&t.name), grantee.clone(), text(p)]),
            );
        }
    }
    Ok(ViewRows { columns, rows })
}

/// tm_sequences: every sequence (PostgreSQL's pg_sequences); last_value is
/// NULL until the first nextval(). It may be ahead of the values given out
/// after a crash.
fn tm_sequences(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Bool, Int8, Text};
    let columns = vec![
        ("sequence_name", Text),
        ("owner", Text),
        ("data_type", Text),
        ("start_value", Int8),
        ("min_value", Int8),
        ("max_value", Int8),
        ("increment", Int8),
        ("cycle", Bool),
        ("last_value", Int8),
        ("owned_by", Text),
    ];
    let names = RoleNames::read(cat, txn)?;
    let mut rows = Vec::new();
    for s in cat.sequences(txn)? {
        // Dropped meanwhile, its file may be gone.
        let last = match sequence::read(cat.pool(), s.rel) {
            Ok(s) if s.is_called => Value::Int8(s.last_value),
            _ => Value::Null,
        };
        let table = match s.def.owned_by {
            Some((t, c)) => cat.lookup_oid(txn, t)?.map(|t| (t, c)),
            None => None,
        };
        let owned_by = table
            .and_then(|(t, c)| {
                let c = t.columns.get(usize::from(c).checked_sub(1)?)?;
                Some(text(&format!("{}.{}", t.name, c.name)))
            })
            .unwrap_or(Value::Null);
        rows.push(vec![
            text(&s.name),
            names.name(s.owner),
            text(s.def.ty.name()),
            Value::Int8(s.def.start),
            Value::Int8(s.def.steps.min),
            Value::Int8(s.def.steps.max),
            Value::Int8(s.def.steps.increment),
            Value::Bool(s.def.steps.cycle),
            last,
            owned_by,
        ]);
    }
    Ok(ViewRows { columns, rows })
}

/// `SELECT ... FROM sequence`: its page as one row.
pub fn sequence_state(cat: &Catalog, r: &RelationInfo) -> Result<ViewRows> {
    let s = sequence::read(cat.pool(), r.rel).map_err(CatalogError::from)?;
    Ok(ViewRows {
        columns: vec![
            ("last_value", DataType::Int8),
            ("log_cnt", DataType::Int8),
            ("is_called", DataType::Bool),
        ],
        rows: vec![vec![
            Value::Int8(s.last_value),
            Value::Int8(s.log_cnt),
            Value::Bool(s.is_called),
        ]],
    })
}

/// tm_columns: the columns of every table, in table and position order.
fn tm_columns(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Bool, Int4, Text};
    let columns = vec![
        ("table_name", Text),
        ("position", Int4),
        ("column_name", Text),
        ("data_type", Text),
        ("not_null", Bool),
        ("default_value", Text),
    ];
    let mut rows = Vec::new();
    let mut relations = cat.tables(txn)?;
    relations.extend(cat.views(txn)?);
    for t in relations {
        rows.extend(column_rows(&t).into_iter().map(|(pos, mut r)| {
            r.insert(0, Value::Int4(pos));
            r.insert(0, text(&t.name));
            r
        }));
    }
    Ok(ViewRows { columns, rows })
}

/// (position, [column_name, data_type, not_null, default_value]) of each
/// column of `t` (tm_columns and DESCRIBE).
pub fn column_rows(t: &RelationInfo) -> Vec<(i32, Vec<Value>)> {
    t.columns
        .iter()
        .zip(1..)
        .map(|(c, pos)| {
            (
                pos,
                vec![
                    text(&c.name),
                    text(&c.ty.to_string()),
                    Value::Bool(c.not_null),
                    match c.identity {
                        Some(Identity::Always) => text("generated always as identity"),
                        Some(Identity::ByDefault) => text("generated by default as identity"),
                        None => c.default.as_deref().map_or(Value::Null, text),
                    },
                ],
            )
        })
        .collect()
}

/// The columns of index `i` of table `t` as CREATE INDEX takes them.
pub(super) fn index_columns(t: &RelationInfo, i: &IndexInfo) -> String {
    let columns: Vec<String> = i
        .columns
        .iter()
        .zip(&i.order)
        .map(|(&c, o)| {
            let nulls = match (o.desc, o.nulls_first) {
                (false, true) => " NULLS FIRST",
                (true, false) => " NULLS LAST",
                _ => "",
            };
            let desc = if o.desc { " DESC" } else { "" };
            // As in PostgreSQL, the class only if it is not the default.
            let class = match i.gin {
                Some(GinOps::JsonbPath) => " jsonb_path_ops",
                _ => "",
            };
            format!("{}{class}{desc}{nulls}", column_list(t, &[c]))
        })
        .collect();
    columns.join(", ")
}

/// tm_indexes: every index with its table and key columns.
fn tm_indexes(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Bool, Int8, Text};
    let columns = vec![
        ("index_oid", Int8),
        ("index_name", Text),
        ("table_name", Text),
        ("columns", Text),
        ("is_unique", Bool),
        ("is_primary", Bool),
        ("size_bytes", Int8),
        ("predicate", Text),
        ("method", Text),
    ];
    let mut rows = Vec::new();
    for t in cat.tables(txn)? {
        for i in cat.indexes_of(txn, t.oid)? {
            rows.push(vec![
                Value::Int8(i64::from(i.oid)),
                text(&i.name),
                text(&t.name),
                text(&index_columns(&t, &i)),
                Value::Bool(i.unique),
                Value::Bool(i.primary),
                size_bytes(cat, i.rel),
                i.predicate.as_ref().map_or(Value::Null, |p| text(&p.text)),
                text(i.method()),
            ]);
        }
    }
    rows.sort_by_key(|r| match r[0] {
        Value::Int8(o) => o,
        _ => 0,
    });
    Ok(ViewRows { columns, rows })
}

pub(super) fn action_sql(a: FkAction) -> &'static str {
    match a {
        FkAction::NoAction => "NO ACTION",
        FkAction::Restrict => "RESTRICT",
        FkAction::Cascade => "CASCADE",
        FkAction::SetNull => "SET NULL",
        FkAction::SetDefault => "SET DEFAULT",
    }
}

/// tm_constraints: every table constraint with its definition as SQL
/// (the form CREATE TABLE ... CONSTRAINT name <definition> takes).
/// NOT NULL is a column property (tm_columns.not_null), as in
/// PostgreSQL before 18.
fn tm_constraints(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::Text;
    let columns = vec![
        ("constraint_name", Text),
        ("table_name", Text),
        ("constraint_type", Text),
        ("columns", Text),
        ("definition", Text),
    ];
    let mut rows = Vec::new();
    for t in cat.tables(txn)? {
        let mut cons = cat.constraints_of(txn, t.oid)?;
        cons.sort_by(|a, b| a.name.cmp(&b.name));
        for c in cons {
            let (kind, def) = constraint_def(cat, txn, &t, &c)?;
            let cols = if c.columns.is_empty() {
                Value::Null
            } else {
                text(&column_list(&t, &c.columns))
            };
            rows.push(vec![
                text(&c.name),
                text(&t.name),
                text(kind),
                cols,
                text(&def),
            ]);
        }
    }
    Ok(ViewRows { columns, rows })
}

pub(super) fn constraint_def(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    c: &ConstraintInfo,
) -> Result<(&'static str, String)> {
    let cols = column_list(t, &c.columns);
    if let Some(f) = &c.foreign {
        let (parent, parent_cols) = match cat.lookup_oid(txn, f.parent)? {
            Some(p) => {
                let cols = column_list(&p, &f.parent_columns);
                (p.name, cols)
            }
            None => (format!("<oid {}>", f.parent), String::new()),
        };
        let mut def = format!("FOREIGN KEY ({cols}) REFERENCES {parent}({parent_cols})");
        if f.on_update != FkAction::NoAction {
            def.push_str(" ON UPDATE ");
            def.push_str(action_sql(f.on_update));
        }
        if f.on_delete != FkAction::NoAction {
            def.push_str(" ON DELETE ");
            def.push_str(action_sql(f.on_delete));
        }
        return Ok(("FOREIGN KEY", def));
    }
    if let Some(check) = &c.check {
        return Ok(("CHECK", format!("CHECK ({check})")));
    }
    if c.primary {
        return Ok(("PRIMARY KEY", format!("PRIMARY KEY ({cols})")));
    }
    Ok(("UNIQUE", format!("UNIQUE ({cols})")))
}

/// tm_users: every user without the password verifier (sys_user, which
/// holds it, stays superuser-only; as PostgreSQL's pg_roles over
/// pg_authid).
fn tm_users(cat: &Catalog, txn: &mut Transaction) -> Result<ViewRows> {
    use DataType::{Bool, Int4, Int8, Text, TimestampTz};
    let columns = vec![
        ("user_oid", Int8),
        ("user_name", Text),
        ("superuser", Bool),
        ("can_login", Bool),
        ("has_password", Bool),
        ("connection_limit", Int4),
        ("valid_until", TimestampTz),
    ];
    let rows = cat
        .users(txn)?
        .into_iter()
        .map(|u| {
            vec![
                Value::Int8(i64::from(u.oid)),
                text(&u.name),
                Value::Bool(u.superuser),
                Value::Bool(u.can_login),
                Value::Bool(u.password.is_some()),
                u.connection_limit
                    .and_then(|n| i32::try_from(n).ok())
                    .map_or(Value::Null, Value::Int4),
                u.valid_until.map_or(Value::Null, Value::TimestampTz),
            ]
        })
        .collect();
    Ok(ViewRows { columns, rows })
}
