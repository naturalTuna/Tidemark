//! Who may do what with a table (DESIGN r42): owners, table privileges,
//! and the statements that change them.
//!
//! A superuser may do everything and an owner everything with their
//! tables; anyone else needs a grant, to them or to PUBLIC. A session whose
//! role has been dropped keeps what PUBLIC has.

use std::sync::Arc;

use sqlparser::ast;

use super::binder::{Binder, ident, object_name};
use super::error::{Result, SqlError, code};
use crate::catalog::schema::SYS_USER;
use crate::catalog::{
    Catalog, CatalogError, PUBLIC_OID, Privileges, RelKind, RelationInfo, UserInfo,
};
use crate::lock::LockMode;
use crate::storage::backend::RelFileId;
use crate::txn::Transaction;
use crate::wal::recovery::FIRST_OID;

/// A role as GRANT, REVOKE and OWNER TO name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleRef {
    Public,
    /// CURRENT_USER, CURRENT_ROLE or SESSION_USER (all the same here).
    Current,
    Name(String),
}

impl RoleRef {
    fn from_ident(i: &ast::Ident) -> Self {
        let name = ident(i);
        match name.as_str() {
            "current_user" | "current_role" | "session_user" if i.quote_style.is_none() => {
                Self::Current
            }
            _ => Self::Name(name),
        }
    }
}

/// GRANT or REVOKE on tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantStmt {
    pub revoke: bool,
    pub privileges: Privileges,
    /// Table or Sequence.
    pub kind: RelKind,
    /// `None`: ALL ... IN SCHEMA public.
    pub objects: Option<Vec<String>>,
    pub grantees: Vec<RoleRef>,
}

impl GrantStmt {
    pub fn grant(g: &ast::Grant) -> Result<Self> {
        if g.with_grant_option {
            return Err(SqlError::unsupported("WITH GRANT OPTION"));
        }
        if g.as_grantor.is_some() || g.granted_by.is_some() || g.current_grants.is_some() {
            return Err(SqlError::unsupported(format!("statement {g}")));
        }
        Self::new(false, &g.privileges, g.objects.as_ref(), &g.grantees)
    }

    /// CASCADE and RESTRICT mean the same: without grant options no grant
    /// depends on another.
    pub fn revoke(r: &ast::Revoke) -> Result<Self> {
        if r.grant_option_for {
            return Err(SqlError::unsupported("GRANT OPTION FOR"));
        }
        if r.granted_by.is_some() {
            return Err(SqlError::unsupported(format!("statement {r}")));
        }
        Self::new(true, &r.privileges, r.objects.as_ref(), &r.grantees)
    }

    fn new(
        revoke: bool,
        privileges: &ast::Privileges,
        objects: Option<&ast::GrantObjects>,
        grantees: &[ast::Grantee],
    ) -> Result<Self> {
        use ast::GrantObjects as O;
        let (kind, all) = match objects {
            Some(O::Sequences(_) | O::AllSequencesInSchema { .. }) => {
                (RelKind::Sequence, Privileges::SEQUENCE)
            }
            _ => (RelKind::Table, Privileges::ALL),
        };
        let privileges = match privileges {
            ast::Privileges::All { .. } => all,
            ast::Privileges::Actions(a) => a
                .iter()
                .map(privilege)
                .try_fold(Privileges::NONE, |set, p| Ok::<_, SqlError>(set.union(p?)))?,
        };
        if let Some(p) = privileges.without(all).names().next() {
            let what = match kind {
                RelKind::Sequence => "sequence",
                _ => "relation",
            };
            return Err(SqlError::new(
                code::INVALID_GRANT_OPERATION,
                format!("invalid privilege type {p} for {what}"),
            ));
        }
        let objects = match objects {
            Some(O::Tables(t) | O::Sequences(t)) => {
                Some(t.iter().map(object_name).collect::<Result<_>>()?)
            }
            Some(O::AllTablesInSchema { schemas } | O::AllSequencesInSchema { schemas }) => {
                for s in schemas {
                    if object_name(s)? != "public" {
                        return Err(SqlError::new(
                            code::INVALID_SCHEMA_NAME,
                            format!("schema \"{s}\" does not exist"),
                        ));
                    }
                }
                None
            }
            Some(o) => return Err(SqlError::unsupported(format!("privileges on {o}"))),
            None => return Err(SqlError::unsupported("role membership")),
        };
        let grantees = grantees
            .iter()
            .map(|g| match (&g.grantee_type, &g.name) {
                (ast::GranteesType::Public, _) => Ok(RoleRef::Public),
                (
                    ast::GranteesType::None | ast::GranteesType::Group,
                    Some(ast::GranteeName::ObjectName(n)),
                ) => match n.0.as_slice() {
                    [ast::ObjectNamePart::Identifier(i)] => Ok(RoleRef::from_ident(i)),
                    _ => Err(SqlError::unsupported(format!("grantee {g}"))),
                },
                _ => Err(SqlError::unsupported(format!("grantee {g}"))),
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            revoke,
            privileges,
            kind,
            objects,
            grantees,
        })
    }
}

fn privilege(a: &ast::Action) -> Result<Privileges> {
    use ast::Action as A;
    let (p, columns) = match a {
        A::Select { columns } => (Privileges::SELECT, columns),
        A::Insert { columns } => (Privileges::INSERT, columns),
        A::Update { columns } => (Privileges::UPDATE, columns),
        A::References { columns } => (Privileges::REFERENCES, columns),
        A::Delete => return Ok(Privileges::DELETE),
        A::Truncate => return Ok(Privileges::TRUNCATE),
        A::Usage => return Ok(Privileges::USAGE),
        other => return Err(SqlError::unsupported(format!("privilege {other}"))),
    };
    if columns.is_some() {
        return Err(SqlError::unsupported("column privileges"));
    }
    Ok(p)
}

/// The role OWNER TO names.
pub fn new_owner(o: &ast::Owner) -> RoleRef {
    match o {
        ast::Owner::Ident(i) => RoleRef::from_ident(i),
        ast::Owner::CurrentRole | ast::Owner::CurrentUser | ast::Owner::SessionUser => {
            RoleRef::Current
        }
    }
}

fn denied(msg: String) -> SqlError {
    SqlError::new(code::INSUFFICIENT_PRIVILEGE, msg)
}

/// The access rights of a session's user, as its statement sees them.
#[derive(Debug, Clone)]
pub struct Actor {
    /// `None` once the role has been dropped.
    info: Option<UserInfo>,
}

impl Actor {
    pub fn new(cat: &Catalog, txn: &mut Transaction, user: &str) -> Result<Self> {
        Ok(Self {
            info: cat.lookup_user(txn, user)?,
        })
    }

    pub fn exists(&self) -> bool {
        self.info.is_some()
    }

    /// The role with oid `oid`, whose view is read.
    pub fn of(cat: &Catalog, txn: &mut Transaction, oid: u32) -> Result<Self> {
        Ok(Self {
            info: cat.users(txn)?.into_iter().find(|u| u.oid == oid),
        })
    }

    /// Whether the user owns `table` or is a superuser. The system tables
    /// belong to the bootstrap superuser.
    pub fn owns(&self, table: &RelationInfo) -> bool {
        self.info
            .as_ref()
            .is_some_and(|u| u.superuser || u.oid == table.owner)
    }

    /// 42501 unless [`Actor::owns`]. `what` is the object the statement
    /// names ("table t", "index i").
    pub fn require_owner(&self, table: &RelationInfo, what: &str) -> Result<()> {
        if self.owns(table) {
            Ok(())
        } else {
            Err(denied(format!("must be owner of {what}")))
        }
    }

    /// 42501 unless the user holds all of `need` on `table`. Everyone may
    /// read the system tables but sys_user, which holds the password
    /// verifiers (PostgreSQL's pg_authid).
    pub fn require(
        &self,
        cat: &Catalog,
        txn: &mut Transaction,
        table: &RelationInfo,
        need: Privileges,
    ) -> Result<()> {
        if self.holds(cat, txn, table, need)? {
            return Ok(());
        }
        Err(denied(format!(
            "permission denied for {} {}",
            table.kind.name(),
            table.name
        )))
    }

    /// Whether [`Actor::require`] would pass.
    pub fn holds(
        &self,
        cat: &Catalog,
        txn: &mut Transaction,
        table: &RelationInfo,
        need: Privileges,
    ) -> Result<bool> {
        if self.owns(table)
            || table.oid < FIRST_OID && table.oid != SYS_USER.0 && need == Privileges::SELECT
        {
            return Ok(true);
        }
        let me = self.info.as_ref().map(|u| u.oid);
        let held = cat
            .grants_on(txn, table.oid)?
            .iter()
            .filter(|g| g.grantee == PUBLIC_OID || Some(g.grantee) == me)
            .fold(Privileges::NONE, |set, g| set.union(g.privileges));
        Ok(held.contains(need))
    }

    fn known(&self, user: &str) -> Result<&UserInfo> {
        self.info
            .as_ref()
            .ok_or_else(|| CatalogError::UndefinedUser(user.to_owned()).into())
    }
}

/// The oid of session user `user`, who comes to own what it creates.
pub fn user_oid(cat: &Catalog, txn: &mut Transaction, user: &str) -> Result<u32> {
    Ok(Actor::new(cat, txn, user)?.known(user)?.oid)
}

/// The oid of the role `r` names for the session of `user`.
fn role(cat: &Catalog, txn: &mut Transaction, user: &str, r: &RoleRef) -> Result<u32> {
    let name = match r {
        RoleRef::Public => return Ok(PUBLIC_OID),
        RoleRef::Current => user,
        RoleRef::Name(n) => n,
    };
    user_oid(cat, txn, name)
}

fn user_table(t: &RelationInfo) -> Result<()> {
    if t.oid < FIRST_OID {
        return Err(denied(format!(
            "permission denied: \"{}\" is a system catalog",
            t.name
        )));
    }
    Ok(())
}

/// Runs GRANT or REVOKE for `user`; returns the notices.
pub fn run_grant(
    cat: &Catalog,
    txn: &mut Transaction,
    user: &str,
    g: &GrantStmt,
) -> Result<Vec<String>> {
    let mut grantees = Vec::new();
    for r in &g.grantees {
        grantees.push(role(cat, txn, user, r)?);
    }
    // One order for every statement, so that two of them do not deadlock.
    grantees.sort_unstable();
    grantees.dedup();
    let what = match g.kind {
        RelKind::Sequence => "sequence",
        _ => "table",
    };
    let names = match (&g.objects, g.kind) {
        (Some(t), _) => t.clone(),
        (None, kind) => match kind {
            RelKind::Sequence => cat.sequence_relations(txn)?,
            _ => {
                let mut all = cat.tables(txn)?;
                all.extend(cat.views(txn)?);
                all
            }
        }
        .into_iter()
        .filter(|t| t.oid >= FIRST_OID)
        .map(|t| t.name)
        .collect(),
    };
    let mut tables = Vec::new();
    for name in &names {
        // Keeps the table from being dropped; readers and writers go on.
        // A view is granted like a table.
        let kind = match cat.lookup_relation(txn, name)? {
            Some(r) if r.kind == RelKind::View && g.kind == RelKind::Table => r.kind,
            _ => g.kind,
        };
        let t = Binder::new(cat, txn).open_relation(name, kind, LockMode::AccessShare)?;
        user_table(&t)?;
        Actor::new(cat, txn, user)?.require_owner(&t, &format!("{what} {name}"))?;
        tables.push(t);
    }
    let (add, remove) = match g.revoke {
        false => (g.privileges, Privileges::NONE),
        true => (Privileges::NONE, g.privileges),
    };
    let mut notices = Vec::new();
    for &grantee in &grantees {
        for t in &tables {
            if grantee == t.owner {
                // An owner's rights are not grants: nothing to add, and
                // nothing that could be taken away.
                if g.revoke {
                    notices.push(format!(
                        "WARNING: the owner of {what} {} keeps all privileges on it",
                        t.name
                    ));
                }
                continue;
            }
            cat.change_grant(txn, t.oid, grantee, add, remove)?;
        }
    }
    Ok(notices)
}

/// Locks table `name` for a change only its owner may make. Ownership is
/// checked before the lock too, which would block the table's users, and
/// again under it, where it no longer changes. `what` is the object the
/// statement names.
pub fn lock_owned(
    cat: &Catalog,
    txn: &mut Transaction,
    user: &str,
    name: &str,
    what: &str,
    mode: LockMode,
) -> Result<Arc<RelationInfo>> {
    if let Some(t) = cat.lookup_relation(txn, name)?
        && t.kind == RelKind::Table
    {
        user_table(&t)?;
        Actor::new(cat, txn, user)?.require_owner(&t, what)?;
    }
    let t = Binder::new(cat, txn).open_table(name, mode)?;
    user_table(&t)?;
    Actor::new(cat, txn, user)?.require_owner(&t, what)?;
    Ok(t)
}

/// Locks table `name` for TRUNCATE, which its owner and those granted it may
/// do; checked twice like [`lock_owned`].
pub fn lock_to_truncate(
    cat: &Catalog,
    txn: &mut Transaction,
    user: &str,
    name: &str,
) -> Result<Arc<RelationInfo>> {
    if let Some(t) = cat.lookup_relation(txn, name)?
        && t.kind == RelKind::Table
    {
        user_table(&t)?;
        Actor::new(cat, txn, user)?.require(cat, txn, &t, Privileges::TRUNCATE)?;
    }
    let t = Binder::new(cat, txn).open_table(name, LockMode::AccessExclusive)?;
    user_table(&t)?;
    Actor::new(cat, txn, user)?.require(cat, txn, &t, Privileges::TRUNCATE)?;
    Ok(t)
}

/// ALTER TABLE `table` OWNER TO `to`, for `user`. Giving a table away takes
/// a superuser (PostgreSQL: a member of the new role, and there is no role
/// membership here). `None` if there is no such table.
pub fn alter_owner(
    cat: &Catalog,
    txn: &mut Transaction,
    user: &str,
    table: &str,
    to: &RoleRef,
) -> Result<Option<()>> {
    if cat.lookup_relation(txn, table)?.is_none() {
        return Ok(None);
    }
    let what = format!("table {table}");
    let t = lock_owned(cat, txn, user, table, &what, LockMode::AccessExclusive)?;
    let actor = Actor::new(cat, txn, user)?;
    let owner = role(cat, txn, user, to)?;
    if owner == t.owner {
        return Ok(Some(()));
    }
    if !actor.known(user)?.superuser {
        return Err(denied(
            "must be superuser to give a table to another role".to_owned(),
        ));
    }
    cat.set_owner(txn, &t, owner)?;
    // Its sequences go with it.
    for s in cat.owned_sequences(txn, t.oid)? {
        txn.lock_relation(RelFileId(s.oid), LockMode::AccessExclusive)?;
        if let Some(s) = cat.lookup_oid(txn, s.oid)? {
            cat.set_owner(txn, &s, owner)?;
        }
    }
    Ok(Some(()))
}
