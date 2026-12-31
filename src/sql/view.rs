//! CREATE and DROP VIEW, and what becomes of views when the relations they
//! read change. A view's query is kept as SQL text and bound again wherever
//! the view is used, so a change under it is allowed if the text still
//! gives the same columns.

use sqlparser::ast;

use super::access::{self, Actor};
use super::binder::{Binder, new_stored, object_name, parse_query};
use super::error::{Result, SqlError, code};
use super::plan::OutCol;
use super::session::{QueryResult, Session, check_not_view};
use crate::catalog::{Catalog, CatalogError, Column, RelKind, RelationInfo, ViewDef};
use crate::lock::LockMode;
use crate::txn::Transaction;

/// CREATE VIEW as written.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateView {
    name: String,
    columns: Vec<String>,
    query: Box<ast::Query>,
    or_replace: bool,
}

impl CreateView {
    pub fn from_ast(v: &ast::CreateView) -> Result<Self> {
        let plain = ast::CreateView {
            or_alter: false,
            or_replace: v.or_replace,
            materialized: false,
            secure: false,
            name: v.name.clone(),
            name_before_not_exists: false,
            columns: v.columns.clone(),
            query: v.query.clone(),
            options: ast::CreateTableOptions::None,
            cluster_by: Vec::new(),
            comment: None,
            with_no_schema_binding: false,
            if_not_exists: false,
            temporary: false,
            copy_grants: false,
            to: None,
            params: None,
        };
        if *v != plain {
            return Err(SqlError::unsupported("CREATE VIEW with options"));
        }
        let columns = v
            .columns
            .iter()
            .map(|c| match (&c.data_type, &c.options) {
                (None, None) => Ok(super::binder::ident(&c.name)),
                _ => Err(SqlError::unsupported(format!("view column {c}"))),
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            name: object_name(&v.name)?,
            columns,
            query: v.query.clone(),
            or_replace: v.or_replace,
        })
    }
}

/// The columns of a view whose query yields `of`, renamed by `names`.
fn view_columns(of: Vec<OutCol>, names: &[String]) -> Result<Vec<Column>> {
    if names.len() > of.len() {
        return Err(SqlError::new(
            code::SYNTAX_ERROR,
            "CREATE VIEW specifies more column names than columns",
        ));
    }
    let mut columns: Vec<Column> = Vec::with_capacity(of.len());
    for (i, c) in of.into_iter().enumerate() {
        let name = names.get(i).unwrap_or(&c.name);
        if columns.iter().any(|x| x.name == *name) {
            return Err(SqlError::new(
                code::DUPLICATE_COLUMN,
                format!("column \"{name}\" specified more than once"),
            ));
        }
        columns.push(Column::new(name, c.ty));
    }
    Ok(columns)
}

/// CREATE OR REPLACE VIEW may only add columns after those there are.
fn require_same_columns(old: &[Column], new: &[Column]) -> Result<()> {
    let bad = |m: String| Err(SqlError::new(code::INVALID_TABLE_DEFINITION, m));
    if new.len() < old.len() {
        return bad("cannot drop columns from view".to_owned());
    }
    for (o, n) in old.iter().zip(new) {
        if o.name != n.name {
            return bad(format!(
                "cannot change name of view column \"{}\" to \"{}\"",
                o.name, n.name
            ));
        }
        if o.ty != n.ty {
            return bad(format!(
                "cannot change data type of view column \"{}\" from {} to {}",
                o.name, o.ty, n.ty
            ));
        }
    }
    Ok(())
}

/// Runs CREATE [OR REPLACE] VIEW.
pub fn create(s: &Session, txn: &mut Transaction, v: &CreateView) -> Result<QueryResult> {
    let cat = s.catalog();
    let done = QueryResult::tag("CREATE VIEW");
    check_not_view(&v.name)?;
    let (query, columns, uses) = new_stored(|| {
        Binder::new(cat, txn)
            .with_env(s.env_for_binder())
            .bind_view_query(&v.query)
    })?;
    let def = ViewDef {
        query: query.to_string(),
        uses,
    };
    let columns = view_columns(columns, &v.columns)?;
    let made = match cat.lookup_relation(txn, &v.name)? {
        Some(old) if v.or_replace => {
            let old = lock(s, txn, &old)?;
            require_same_columns(&old.columns, &columns)?;
            cat.replace_view(txn, &old, &columns, &def)?;
            RelationInfo {
                toast: None,
                columns,
                view: Some(std::sync::Arc::new(def)),
                ..(*old).clone()
            }
        }
        Some(_) => return Err(CatalogError::DuplicateRelation(v.name.clone()).into()),
        None => {
            let owner = access::user_oid(cat, txn, s.user())?;
            cat.create_view(txn, &v.name, &columns, &def, owner)?
        }
    };
    // The text stored must mean what was written, and not the view itself.
    match Binder::new(cat, txn).bind_view(&made) {
        Ok(_) => Ok(done),
        Err(e) if e.code == code::INVALID_OBJECT_DEFINITION => Err(e),
        Err(e) => Err(SqlError::unsupported(format!(
            "this query in a view ({})",
            e.message
        ))),
    }
}

/// Locks the view `r` for a change by its owner.
fn lock(
    s: &Session,
    txn: &mut Transaction,
    r: &RelationInfo,
) -> Result<std::sync::Arc<RelationInfo>> {
    let cat = s.catalog();
    let what = format!("view {}", r.name);
    // Before the lock, which would block its users, and again under it.
    if r.kind == RelKind::View {
        Actor::new(cat, txn, s.user())?.require_owner(r, &what)?;
    }
    let r =
        Binder::new(cat, txn).open_relation(&r.name, RelKind::View, LockMode::AccessExclusive)?;
    Actor::new(cat, txn, s.user())?.require_owner(&r, &what)?;
    Ok(r)
}

/// Runs DROP VIEW.
pub fn drop(
    s: &Session,
    txn: &mut Transaction,
    names: &[String],
    if_exists: bool,
    cascade: bool,
) -> Result<QueryResult> {
    let cat = s.catalog();
    let mut done = QueryResult::tag("DROP VIEW");
    // Views dropped by this statement do not hold each other up.
    let mut views = Vec::new();
    for name in names {
        match cat.lookup_relation(txn, name)? {
            Some(r) => views.push(lock(s, txn, &r)?),
            None if if_exists => {
                done =
                    done.with_notice(format!("NOTICE: view \"{name}\" does not exist, skipping"));
            }
            None => {
                return Err(SqlError::new(
                    code::UNDEFINED_TABLE,
                    format!("view \"{name}\" does not exist"),
                ));
            }
        }
    }
    let named: Vec<u32> = views.iter().map(|v| v.oid).collect();
    let mut dropped = Vec::new();
    for v in &views {
        let what = format!("view {}", v.name);
        dropped.extend(drop_using(cat, txn, v.oid, &what, cascade, &named)?);
    }
    let mut gone = Vec::new();
    for v in &views {
        if !gone.contains(&v.oid) {
            gone.push(v.oid);
            cat.drop_view(txn, v)?;
        }
    }
    Ok(match cascade_notice(&dropped) {
        Some(n) => done.with_notice(n),
        None => done,
    })
}

/// What a DROP ... CASCADE tells of the objects dropped with the one named.
pub fn cascade_notice(dropped: &[String]) -> Option<String> {
    match dropped {
        [] => None,
        [one] => Some(format!("NOTICE: drop cascades to {one}")),
        many => Some(format!(
            "NOTICE: drop cascades to {} other objects",
            many.len()
        )),
    }
}

/// Before relation `oid` (`what`) is dropped: drops the views that read it,
/// and those that read them, with CASCADE; an error without. Those in
/// `except` go anyway and are left to the caller. Returns what was dropped.
pub fn drop_using(
    cat: &Catalog,
    txn: &mut Transaction,
    oid: u32,
    what: &str,
    cascade: bool,
    except: &[u32],
) -> Result<Vec<String>> {
    let mut views = cat.views_using(txn, oid)?;
    views.retain(|v| !except.contains(&v.oid));
    drop_all(cat, txn, views, what, cascade, except)
}

/// The same for the given views.
pub fn drop_all(
    cat: &Catalog,
    txn: &mut Transaction,
    views: Vec<RelationInfo>,
    what: &str,
    cascade: bool,
    except: &[u32],
) -> Result<Vec<String>> {
    if !views.is_empty() && !cascade {
        return Err(CatalogError::DependentObjects {
            what: what.to_owned(),
        }
        .into());
    }
    let mut dropped = Vec::new();
    for v in views {
        txn.lock_relation(
            crate::storage::backend::RelFileId(v.oid),
            LockMode::AccessExclusive,
        )?;
        // Another one's view of this may have taken it along, or another
        // session while we waited.
        if cat.latest_relation(txn, v.oid)?.is_none() {
            continue;
        }
        let name = format!("view {}", v.name);
        dropped.push(name.clone());
        dropped.extend(drop_using(cat, txn, v.oid, &name, true, except)?);
        cat.drop_view(txn, &v)?;
    }
    Ok(dropped)
}

/// The views reading `oid`, just changed by this transaction, that no longer
/// work or would have other columns, each with the reason.
pub fn broken(
    cat: &Catalog,
    txn: &mut Transaction,
    oid: u32,
) -> Result<Vec<(RelationInfo, String)>> {
    let mut out = Vec::new();
    for v in cat.views_using(txn, oid)? {
        match Binder::new(cat, txn).bind_view(&v) {
            Ok(_) => {}
            // The errors about the text of a statement.
            Err(e) if e.code.starts_with("42") || e.code == code::FEATURE_NOT_SUPPORTED => {
                out.push((v, e.message));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// The query of a stored view.
pub fn stored_query(v: &RelationInfo) -> Result<ast::Query> {
    let def = v
        .view
        .as_ref()
        .ok_or_else(|| SqlError::internal("view without a definition"))?;
    parse_query(&def.query)
}
