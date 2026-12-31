//! ALTER TABLE. The actions of one statement are carried out in the order
//! written (PostgreSQL sorts them into passes).

use std::ops::ControlFlow;

use sqlparser::ast;

use super::access;
use super::binder::{
    Binder, ConstraintDef, column_def, data_type, ident, new_stored, object_name, parse_expr,
    sequence_type, table_constraint,
};
use super::error::{Result, SqlError, code};
use super::expr::Expr;
use super::session::{QueryResult, Session, check_not_view};
use super::{ri, sequence, view};
use crate::catalog::{
    Catalog, CatalogError, Column, ConstraintInfo, ConstraintKind, Identity, IndexInfo,
    RelationInfo, SequenceDef, compatible_key_types,
};
use crate::lock::LockMode;
use crate::storage::backend::RelFileId;
use crate::txn::Transaction;
use crate::types::{DataType, Value};

/// One action of ALTER TABLE.
#[derive(Debug, Clone, PartialEq)]
pub enum AlterOp {
    RenameTable(ast::Ident),
    RenameColumn {
        from: String,
        to: ast::Ident,
    },
    SetDefault {
        column: String,
        expr: Box<ast::Expr>,
    },
    DropDefault(String),
    SetNotNull(String),
    DropNotNull(String),
    SetType {
        column: String,
        ty: DataType,
        using: Option<Box<ast::Expr>>,
    },
    AddColumn {
        column: Column,
        /// Of a SERIAL or IDENTITY column.
        sequence: Option<SequenceDef>,
        constraints: Vec<ConstraintDef>,
        if_not_exists: bool,
    },
    AddIdentity {
        column: String,
        identity: Identity,
        options: Vec<ast::SequenceOptions>,
    },
    AddConstraint(ConstraintDef),
    DropConstraint {
        name: String,
        if_exists: bool,
        cascade: bool,
    },
    DropColumn {
        column: String,
        if_exists: bool,
        cascade: bool,
    },
}

/// The actions an ALTER TABLE of `table` names.
pub fn actions(ops: &[ast::AlterTableOperation], table: &str) -> Result<Vec<AlterOp>> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            ast::AlterTableOperation::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => out.extend(column_names.iter().map(|c| AlterOp::DropColumn {
                column: ident(c),
                if_exists: *if_exists,
                cascade: cascades(drop_behavior),
            })),
            op => out.push(action(op, table)?),
        }
    }
    Ok(out)
}

fn cascades(b: &Option<ast::DropBehavior>) -> bool {
    matches!(b, Some(ast::DropBehavior::Cascade))
}

fn action(op: &ast::AlterTableOperation, table: &str) -> Result<AlterOp> {
    use ast::AlterColumnOperation as C;
    use ast::AlterTableOperation as A;
    Ok(match op {
        A::RenameTable {
            table_name: ast::RenameTableNameKind::To(name),
        } => {
            // Refuses a qualified name.
            object_name(name)?;
            match name.0.last().and_then(|p| p.as_ident()) {
                Some(i) => AlterOp::RenameTable(i.clone()),
                None => return Err(SqlError::unsupported(format!("ALTER TABLE {op}"))),
            }
        }
        A::RenameColumn {
            old_column_name,
            new_column_name,
        } => AlterOp::RenameColumn {
            from: ident(old_column_name),
            to: new_column_name.clone(),
        },
        A::AlterColumn { column_name, op: c } => {
            let column = ident(column_name);
            match c {
                C::SetDefault { value } => AlterOp::SetDefault {
                    column,
                    expr: Box::new(value.clone()),
                },
                C::DropDefault => AlterOp::DropDefault(column),
                C::SetNotNull => AlterOp::SetNotNull(column),
                C::DropNotNull => AlterOp::DropNotNull(column),
                C::SetDataType {
                    data_type: ty,
                    using,
                    ..
                } => AlterOp::SetType {
                    column,
                    ty: data_type(ty)?,
                    using: using.clone().map(Box::new),
                },
                C::AddGenerated {
                    generated_as: Some(g),
                    sequence_options,
                } => AlterOp::AddIdentity {
                    column,
                    identity: match g {
                        ast::GeneratedAs::Always => Identity::Always,
                        _ => Identity::ByDefault,
                    },
                    options: sequence_options.clone().unwrap_or_default(),
                },
                _ => return Err(SqlError::unsupported(format!("ALTER TABLE {op}"))),
            }
        }
        A::AddConstraint {
            constraint,
            not_valid: false,
        } => AlterOp::AddConstraint(table_constraint(constraint)?),
        A::DropConstraint {
            if_exists,
            name,
            drop_behavior,
        } => AlterOp::DropConstraint {
            name: ident(name),
            if_exists: *if_exists,
            cascade: cascades(drop_behavior),
        },
        A::AddColumn {
            if_not_exists,
            column_def: def,
            column_position: None,
            ..
        } => {
            let mut constraints = Vec::new();
            let (column, sequence) = column_def(def, table, &mut constraints)?;
            AlterOp::AddColumn {
                column,
                sequence,
                constraints,
                if_not_exists: *if_not_exists,
            }
        }
        _ => return Err(SqlError::unsupported(format!("ALTER TABLE {op}"))),
    })
}

/// The position of column `name` in `t`.
fn column(t: &RelationInfo, name: &str) -> Result<usize> {
    t.columns
        .iter()
        .position(|c| c.name == name)
        .ok_or_else(|| {
            SqlError::new(
                code::UNDEFINED_COLUMN,
                format!(
                    "column \"{name}\" of relation \"{}\" does not exist",
                    t.name
                ),
            )
        })
}

fn column_exists(t: &RelationInfo, name: &str) -> SqlError {
    SqlError::new(
        code::DUPLICATE_COLUMN,
        format!(
            "column \"{name}\" of relation \"{}\" already exists",
            t.name
        ),
    )
}

/// Runs the actions `ops` on table `name`.
pub fn alter_table(
    s: &Session,
    txn: &mut Transaction,
    name: &str,
    if_exists: bool,
    ops: &[AlterOp],
) -> Result<QueryResult> {
    let cat = s.catalog();
    let mut result = QueryResult::tag("ALTER TABLE");
    if cat.lookup_relation(txn, name)?.is_none() {
        return if if_exists {
            Ok(result.with_notice(format!(
                "NOTICE: relation \"{name}\" does not exist, skipping"
            )))
        } else {
            Err(CatalogError::UndefinedRelation(name.to_owned()).into())
        };
    }
    let t = access::lock_owned(
        cat,
        txn,
        s.user(),
        name,
        &format!("table {name}"),
        LockMode::AccessExclusive,
    )?;
    require_current(cat, txn, t.oid)?;
    for op in ops {
        // Each action sees what those before it did.
        let t = cat
            .lookup_oid(txn, t.oid)?
            .ok_or_else(|| SqlError::internal("altered table is gone"))?;
        for n in run(s, txn, &t, op)? {
            result = result.with_notice(n);
        }
        if let Some(n) = keep_views(cat, txn, &t, op)? {
            result = result.with_notice(n);
        }
    }
    Ok(result)
}

/// Views reading `t` must still work after `op`, with the columns they had;
/// DROP COLUMN ... CASCADE drops those that do not. PostgreSQL's views name
/// columns by number, so there renaming never breaks one, and a column's type
/// can never change under one.
fn keep_views(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    op: &AlterOp,
) -> Result<Option<String>> {
    let broken = view::broken(cat, txn, t.oid)?;
    let Some((v, why)) = broken.first() else {
        return Ok(None);
    };
    match op {
        AlterOp::DropColumn {
            column, cascade, ..
        } => {
            let what = format!("column {column} of table {}", t.name);
            let views = broken.into_iter().map(|(v, _)| v).collect();
            let dropped = view::drop_all(cat, txn, views, &what, *cascade, &[])?;
            Ok(view::cascade_notice(&dropped))
        }
        AlterOp::SetType { .. } => Err(SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            "cannot alter type of a column used by a view or rule",
        )),
        _ => Err(SqlError::unsupported(format!(
            "a change of table \"{}\" that breaks view \"{}\" ({why})",
            t.name, v.name
        ))),
    }
}

/// See [`Catalog::snapshot_is_current`].
fn require_current(cat: &Catalog, txn: &mut Transaction, oid: u32) -> Result<()> {
    if cat.snapshot_is_current(txn, oid)? {
        return Ok(());
    }
    Err(SqlError::new(
        code::SERIALIZATION_FAILURE,
        "could not serialize access due to concurrent update",
    ))
}

/// Runs one action; returns the notices to send.
fn run(s: &Session, txn: &mut Transaction, t: &RelationInfo, op: &AlterOp) -> Result<Vec<String>> {
    let cat = s.catalog();
    let mut notices = Vec::new();
    match op {
        AlterOp::AddColumn {
            column,
            sequence,
            constraints,
            if_not_exists,
        } => {
            if t.columns.iter().any(|c| c.name == column.name) {
                let e = column_exists(t, &column.name);
                if !if_not_exists {
                    return Err(e);
                }
                notices.push(format!("NOTICE: {}, skipping", e.message));
                return Ok(notices);
            }
            let mut column = column.clone();
            let made = match sequence {
                Some(d) => Some(sequence::for_column(
                    cat,
                    txn,
                    &t.name,
                    &mut column,
                    d,
                    t.owner,
                )?),
                None => None,
            };
            add_column(cat, txn, t, &column)?;
            if let Some(s) = made {
                cat.own_sequence(txn, &s, t.oid, t.columns.len() as u16 + 1)?;
            }
            add_constraints(s, txn, t.oid, constraints)?;
        }
        AlterOp::AddIdentity {
            column: name,
            identity,
            options,
        } => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            let wrong = |what: &str| {
                Err(SqlError::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("column \"{name}\" of relation \"{}\" {what}", t.name),
                ))
            };
            if !c.not_null {
                return wrong("must be declared NOT NULL before identity can be added");
            }
            if c.identity.is_some() {
                return wrong("is already an identity column");
            }
            if c.default.is_some() {
                return wrong("already has a default value");
            }
            let def = sequence::definition(options, sequence_type(c.ty)?)?;
            let s = sequence::for_column(cat, txn, &t.name, &mut c, &def, t.owner)?;
            c.identity = Some(*identity);
            cat.change_column(txn, t, i, &c)?;
            cat.own_sequence(txn, &s, t.oid, i as u16 + 1)?;
        }
        AlterOp::AddConstraint(def) => {
            add_constraints(s, txn, t.oid, std::slice::from_ref(def))?;
        }
        AlterOp::DropConstraint {
            name,
            if_exists,
            cascade,
        } => {
            let found = cat
                .constraints_of(txn, t.oid)?
                .into_iter()
                .find(|c| c.name == *name);
            match found {
                Some(c) => notices.extend(drop_constraint(cat, txn, t, &c, *cascade)?),
                None => {
                    let m = format!(
                        "constraint \"{name}\" of relation \"{}\" does not exist",
                        t.name
                    );
                    if !if_exists {
                        return Err(SqlError::new(code::UNDEFINED_OBJECT, m));
                    }
                    notices.push(format!("NOTICE: {m}, skipping"));
                }
            }
        }
        AlterOp::DropColumn {
            column: name,
            if_exists,
            cascade,
        } => match column(t, name) {
            Err(e) if *if_exists => {
                notices.push(format!("NOTICE: {}, skipping", e.message));
            }
            i => notices.extend(drop_column(cat, txn, t, i?, *cascade)?),
        },
        AlterOp::RenameTable(to) => {
            let name = ident(to);
            check_not_view(&name)?;
            if cat.lookup_relation(txn, &name)?.is_some() {
                return Err(CatalogError::DuplicateRelation(name).into());
            }
            cat.rename_table(txn, t, &name)?;
            rewrite_checks(cat, txn, t, &mut |parts| {
                if let [table, _] = parts
                    && ident(table) == t.name
                {
                    *table = to.clone();
                }
            })?;
        }
        AlterOp::RenameColumn { from, to } => {
            let i = t
                .columns
                .iter()
                .position(|c| c.name == *from)
                .ok_or_else(|| SqlError::from(CatalogError::UndefinedColumn(from.clone())))?;
            let name = ident(to);
            if t.columns.iter().any(|c| c.name == name) {
                return Err(column_exists(t, &name));
            }
            let mut c = t.columns[i].clone();
            c.name = name;
            cat.change_column(txn, t, i, &c)?;
            rewrite_checks(cat, txn, t, &mut |parts| {
                if let Some(column) = parts.last_mut()
                    && ident(column) == *from
                {
                    *column = to.clone();
                }
            })?;
        }
        AlterOp::SetDefault { column: name, expr } => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            not_identity(t, &c)?;
            new_stored(|| Binder::new(cat, txn).bind_default(&c, expr))?;
            c.default = Some(expr.to_string());
            cat.change_column(txn, t, i, &c)?;
        }
        AlterOp::DropDefault(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            not_identity(t, &c)?;
            c.default = None;
            cat.change_column(txn, t, i, &c)?;
        }
        AlterOp::SetType {
            column: name,
            ty,
            using,
        } => set_type(cat, txn, t, column(t, name)?, *ty, using.as_deref())?,
        AlterOp::SetNotNull(name) => set_not_null(cat, txn, t, column(t, name)?)?,
        AlterOp::DropNotNull(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            if !c.not_null {
                return Ok(notices);
            }
            not_identity(t, &c)?;
            if cat
                .constraints_of(txn, t.oid)?
                .iter()
                .any(|k| k.primary && k.columns.contains(&(i as u16 + 1)))
            {
                return Err(SqlError::new(
                    code::INVALID_TABLE_DEFINITION,
                    format!("column \"{name}\" is in a primary key"),
                ));
            }
            c.not_null = false;
            cat.change_column(txn, t, i, &c)?;
        }
    }
    Ok(notices)
}

/// An error if `c` is an identity column, whose default and NOT NULL
/// belong together.
fn not_identity(t: &RelationInfo, c: &Column) -> Result<()> {
    if c.identity.is_none() {
        return Ok(());
    }
    Err(SqlError::new(
        code::SYNTAX_ERROR,
        format!(
            "column \"{}\" of relation \"{}\" is an identity column",
            c.name, t.name
        ),
    ))
}

/// Adds a column. Without a default the existing rows stay as they are;
/// with one they are rewritten (PostgreSQL keeps the value of a constant
/// default in the catalogs instead).
fn add_column(cat: &Catalog, txn: &mut Transaction, t: &RelationInfo, c: &Column) -> Result<()> {
    let default = match &c.default {
        Some(text) => Some(Binder::new(cat, txn).bind_default(c, &parse_expr(text)?)?),
        None => None,
    }
    .filter(|e| *e != Expr::Const(Value::Null));
    cat.add_column(txn, t, c)?;
    match default {
        // Evaluated for each row: nextval() numbers them.
        Some(e) => cat.rewrite(txn, t, &mut |mut row| {
            let v = e.eval(&[])?;
            if c.not_null && v.is_null() {
                return Err(contains_nulls(t, &c.name));
            }
            row.push(v);
            Ok(row)
        }),
        None if c.not_null => {
            cat.for_each_live(txn, t, &mut |_, _| Err(contains_nulls(t, &c.name)))
        }
        None => Ok(()),
    }
}

/// Before table `t` is dropped with CASCADE: drops the foreign keys of
/// other tables that reference it.
pub fn drop_referencing(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
) -> Result<Vec<String>> {
    let mut dropped = Vec::new();
    for c in lock_referencing(cat, txn, t)? {
        if c.table != t.oid {
            dropped.push(drop_named(cat, txn, &c)?);
        }
    }
    Ok(dropped)
}

/// Drops constraint `c`; returns what it was.
fn drop_named(cat: &Catalog, txn: &mut Transaction, c: &ConstraintInfo) -> Result<String> {
    let table = cat
        .lookup_oid(txn, c.table)?
        .map_or_else(String::new, |t| t.name);
    cat.drop_constraint(txn, c)?;
    Ok(format!("constraint {} on table {table}", c.name))
}

/// Foreign keys referencing `t`, with the tables they are on locked
/// AccessExclusive so that they can be changed.
fn lock_referencing(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
) -> Result<Vec<ConstraintInfo>> {
    let mut tables: Vec<u32> = cat
        .referencing(txn, t.oid)?
        .iter()
        .map(|c| c.table)
        .filter(|c| *c != t.oid)
        .collect();
    tables.sort_unstable();
    tables.dedup();
    for &c in &tables {
        txn.lock_relation(RelFileId(c), LockMode::AccessExclusive)?;
    }
    // One of them may have dropped its foreign key while we waited. New
    // ones cannot come: they need a lock on `t`.
    txn.statement_snapshot();
    for c in tables {
        require_current(cat, txn, c)?;
    }
    Ok(cat.referencing(txn, t.oid)?)
}

/// Drops the constraints `dependent` with `what`, if CASCADE was given;
/// returns the notices.
fn drop_dependent(
    cat: &Catalog,
    txn: &mut Transaction,
    dependent: &[ConstraintInfo],
    what: String,
    cascade: bool,
) -> Result<Vec<String>> {
    if dependent.is_empty() {
        return Ok(Vec::new());
    }
    if !cascade {
        return Err(CatalogError::DependentObjects { what }.into());
    }
    let mut dropped = Vec::new();
    for c in dependent {
        dropped.push(drop_named(cat, txn, c)?);
    }
    Ok(view::cascade_notice(&dropped).into_iter().collect())
}

fn drop_constraint(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    c: &ConstraintInfo,
    cascade: bool,
) -> Result<Vec<String>> {
    let mut notices = Vec::new();
    if c.foreign.is_none() && c.index.is_some() {
        let dependent: Vec<ConstraintInfo> = lock_referencing(cat, txn, t)?
            .into_iter()
            .filter(|f| f.index == c.index)
            .collect();
        let what = format!("constraint {} on table {}", c.name, t.name);
        notices = drop_dependent(cat, txn, &dependent, what, cascade)?;
    }
    cat.drop_constraint(txn, c)?;
    Ok(notices)
}

/// Adds constraints to the table `oid` after checking its rows.
fn add_constraints(
    s: &Session,
    txn: &mut Transaction,
    oid: u32,
    defs: &[ConstraintDef],
) -> Result<()> {
    if defs.is_empty() {
        return Ok(());
    }
    let cat = s.catalog();
    let table = |txn: &mut Transaction| -> Result<RelationInfo> {
        cat.lookup_oid(txn, oid)?
            .ok_or_else(|| SqlError::internal("altered table is gone"))
    };
    let mut t = table(txn)?;
    let existing = cat.constraints_of(txn, oid)?;
    let names: Vec<String> = existing.iter().map(|c| c.name.clone()).collect();
    let mut primary = existing.iter().any(|c| c.primary);
    for c in s.name_constraints(txn, &t.name, &t.columns, defs, &names)? {
        match &c.kind {
            ConstraintKind::PrimaryKey(columns) => {
                if primary {
                    return Err(CatalogError::MultiplePrimaryKeys(t.name).into());
                }
                primary = true;
                for name in columns {
                    let i = column(&t, name)?;
                    set_not_null(cat, txn, &t, i)?;
                    t = table(txn)?;
                }
                cat.add_constraint(txn, &t, &c)?;
            }
            ConstraintKind::Unique(_) => {
                cat.add_constraint(txn, &t, &c)?;
            }
            ConstraintKind::Check(text) => {
                let e =
                    Binder::new(cat, txn).bind_check(&t.name, &t.columns, &parse_expr(text)?)?;
                cat.for_each_live(txn, &t, &mut |_, row| {
                    require_check(&t.name, &c.name, &e, &row)
                })?;
                cat.add_constraint(txn, &t, &c)?;
            }
            ConstraintKind::ForeignKey { parent, .. } => {
                // The parent is locked before its definition is used.
                if *parent != t.name {
                    let p =
                        Binder::new(cat, txn).open_table(parent, LockMode::ShareRowExclusive)?;
                    require_current(cat, txn, p.oid)?;
                }
                cat.add_constraint(txn, &t, &c)?;
                s.may_reference(txn, &c)?;
                let (out, _) = ri::foreign_keys(cat, txn, &t)?;
                if let Some(fk) = out.iter().find(|f| f.name == c.name) {
                    ri::check_existing(cat, txn, &t, fk)?;
                }
            }
        }
    }
    Ok(())
}

/// Drops column `i` with the indexes and constraints of the table it is
/// part of, and writes the rows anew without it (PostgreSQL only hides the
/// column and gets the space back as rows are updated).
fn drop_column(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    i: usize,
    cascade: bool,
) -> Result<Vec<String>> {
    if t.columns.len() == 1 {
        return Err(SqlError::unsupported("a table without columns"));
    }
    let n = i as u16 + 1;
    let referencing = lock_referencing(cat, txn, t)?;
    let mut own = Vec::new();
    for c in cat.constraints_of(txn, t.oid)? {
        let uses = match &c.check {
            None => c.columns.contains(&n),
            Some(text) => {
                let e =
                    Binder::new(cat, txn).bind_check(&t.name, &t.columns, &parse_expr(text)?)?;
                let mut uses = false;
                e.walk(&mut |e| uses |= *e == Expr::Column(i));
                uses
            }
        };
        if uses {
            own.push(c);
        }
    }
    let dependent: Vec<ConstraintInfo> = referencing
        .into_iter()
        .filter(|c| {
            !own.iter().any(|o| o.oid == c.oid)
                && c.foreign
                    .as_ref()
                    .is_some_and(|f| f.parent_columns.contains(&n))
        })
        .collect();
    let what = format!("column {} of table {}", t.columns[i].name, t.name);
    sequence::require_unused(cat, txn, t, Some(i))?;
    let notices = drop_dependent(cat, txn, &dependent, what, cascade)?;
    for c in &own {
        cat.drop_constraint(txn, c)?;
    }
    for x in cat.indexes_of(txn, t.oid)? {
        if x.columns.contains(&n) || condition_uses(cat, txn, t, &x, i)? {
            cat.drop_plain_index(txn, &x)?;
        }
    }
    cat.drop_column(txn, t, i)?;
    cat.rewrite(txn, t, &mut |mut row| {
        row.remove(i);
        Ok::<_, SqlError>(row)
    })?;
    Ok(notices)
}

/// Whether the partial index `x` of `t` has column `i` in its condition.
fn condition_uses(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    x: &IndexInfo,
    i: usize,
) -> Result<bool> {
    let Some(p) = &x.predicate else {
        return Ok(false);
    };
    let e = Binder::new(cat, txn).bind_index_predicate(t, &parse_expr(&p.text)?)?;
    let mut uses = false;
    e.walk(&mut |e| uses |= *e == Expr::Column(i));
    Ok(uses)
}

/// Whether every value of type `from` is stored, and ordered in an index,
/// as the same value of type `to`.
fn stored_alike(from: DataType, to: DataType) -> bool {
    use DataType as T;
    match (from, to) {
        (T::Text | T::Varchar(_), T::Text | T::Varchar(None)) => true,
        (T::Varchar(Some(a)), T::Varchar(Some(b))) => a <= b,
        (T::Char(_), T::Char(None)) => true,
        (T::Numeric(_), T::Numeric(None)) => true,
        (T::Numeric(Some((p, s))), T::Numeric(Some((q, r)))) => s == r && p <= q,
        (T::Timestamp, T::TimestampTz) | (T::TimestampTz, T::Timestamp) => {
            crate::types::zone::current().fixed_offset() == Some(0)
        }
        (a, b) => a == b,
    }
}

/// Gives column `i` the type `ty`, its values converted by `using` or the
/// assignment cast. The rows and indexes are written anew unless the values
/// are stored alike; the constraints are checked again.
fn set_type(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    i: usize,
    ty: DataType,
    using: Option<&ast::Expr>,
) -> Result<()> {
    let old = &t.columns[i];
    let value = Binder::new(cat, txn).bind_transform(t, i, ty, using)?;
    let mut c = old.clone();
    c.default = Binder::new(cat, txn).convert_default(old, ty)?;
    c.ty = ty;
    if old.identity.is_some() {
        let ty = sequence_type(ty)?;
        for s in cat.owned_sequences(txn, t.oid)? {
            if s.def.owned_by == Some((t.oid, i as u16 + 1)) {
                sequence::change_type(cat, txn, &s, ty)?;
            }
        }
    }
    let new = {
        let mut new = t.clone();
        new.columns[i] = c.clone();
        new
    };
    let mut checks = Vec::new();
    for k in cat.constraints_of(txn, t.oid)? {
        if let Some(text) = &k.check {
            let e = Binder::new(cat, txn).bind_check(&t.name, &new.columns, &parse_expr(text)?)?;
            checks.push((k.name, e));
        }
    }
    let mut alike = using.is_none() && stored_alike(old.ty, ty);
    for x in cat.indexes_of(txn, t.oid)? {
        // Its condition may come to mean something else.
        alike &= !condition_uses(cat, txn, t, &x, i)?;
        if let Some(ops) = x.gin
            && x.columns.contains(&(i as u16 + 1))
            && !ops.takes(ty)
        {
            let method = "gin";
            return Err(CatalogError::NoOperatorClass { ty, method }.into());
        }
    }
    // The foreign keys the column is part of, by the table they are on.
    let mut keys = Vec::new();
    if !alike {
        let n = i as u16 + 1;
        let mut all = cat.constraints_of(txn, t.oid)?;
        all.extend(
            lock_referencing(cat, txn, t)?
                .into_iter()
                .filter(|k| k.table != t.oid),
        );
        for k in all {
            let Some(f) = &k.foreign else { continue };
            let child = (k.table == t.oid && k.columns.contains(&n))
                || (f.parent == t.oid && f.parent_columns.contains(&n));
            if child {
                keys.push(k);
            }
        }
        for k in &keys {
            require_comparable(cat, txn, &new, k)?;
        }
    }
    cat.change_column(txn, t, i, &c)?;
    if alike {
        return Ok(());
    }
    cat.rewrite(txn, t, &mut |mut row| {
        let v = value.eval(&row)?;
        if c.not_null && v.is_null() {
            return Err(contains_nulls(t, &c.name));
        }
        // Rows from before ADD COLUMN may be shorter.
        row.resize(t.columns.len(), Value::Null);
        row[i] = v;
        for (name, e) in &checks {
            require_check(&t.name, name, e, &row)?;
        }
        Ok(row)
    })?;
    for k in &keys {
        let child = cat
            .lookup_oid(txn, k.table)?
            .ok_or_else(|| SqlError::internal("foreign key of a missing table"))?;
        let (out, _) = ri::foreign_keys(cat, txn, &child)?;
        if let Some(fk) = out.iter().find(|f| f.name == k.name) {
            ri::check_existing(cat, txn, &child, fk)?;
        }
    }
    Ok(())
}

/// An error unless the key columns of the foreign key `k` can be compared
/// once `new` is the definition of one of its tables.
fn require_comparable(
    cat: &Catalog,
    txn: &mut Transaction,
    new: &RelationInfo,
    k: &ConstraintInfo,
) -> Result<()> {
    let Some(f) = &k.foreign else {
        return Ok(());
    };
    let mut table = |oid: u32| -> Result<RelationInfo> {
        if oid == new.oid {
            return Ok(new.clone());
        }
        cat.lookup_oid(txn, oid)?
            .ok_or_else(|| SqlError::internal("foreign key of a missing table"))
    };
    let (child, parent) = (table(k.table)?, table(f.parent)?);
    for (&a, &b) in k.columns.iter().zip(&f.parent_columns) {
        let a = &child.columns[usize::from(a) - 1];
        let b = &parent.columns[usize::from(b) - 1];
        if !compatible_key_types(a.ty, b.ty) {
            return Err(CatalogError::ForeignKeyTypes {
                name: k.name.clone(),
                child: a.name.clone(),
                parent: b.name.clone(),
                child_ty: a.ty,
                parent_ty: b.ty,
            }
            .into());
        }
    }
    Ok(())
}

/// An error if a row already in `table` violates the CHECK `name`.
fn require_check(table: &str, name: &str, e: &Expr, row: &[Value]) -> Result<()> {
    match e.eval(row)? {
        Value::Bool(false) => Err(SqlError::new(
            code::CHECK_VIOLATION,
            format!("check constraint \"{name}\" of relation \"{table}\" is violated by some row"),
        )),
        _ => Ok(()),
    }
}

/// Makes column `i` NOT NULL after checking the rows.
fn set_not_null(cat: &Catalog, txn: &mut Transaction, t: &RelationInfo, i: usize) -> Result<()> {
    let mut c = t.columns[i].clone();
    if c.not_null {
        return Ok(());
    }
    cat.for_each_live(txn, t, &mut |_, row| match row.get(i) {
        Some(v) if !v.is_null() => Ok(()),
        _ => Err(contains_nulls(t, &c.name)),
    })?;
    c.not_null = true;
    Ok(cat.change_column(txn, t, i, &c)?)
}

fn contains_nulls(t: &RelationInfo, column: &str) -> SqlError {
    SqlError::new(
        code::NOT_NULL_VIOLATION,
        format!(
            "column \"{column}\" of relation \"{}\" contains null values",
            t.name
        ),
    )
}

/// Changes the column references in the text of `t`'s CHECK constraints and
/// of its partial indexes' conditions
/// (PostgreSQL stores expression trees, which name columns by number).
/// `f` gets the parts of each: `[column]` or `[table, column]`.
fn rewrite_checks(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    f: &mut dyn FnMut(&mut [ast::Ident]),
) -> Result<()> {
    let mut change = |text: &str| -> Result<Option<String>> {
        let mut e = parse_expr(text)?;
        let _ = ast::visit_expressions_mut(&mut e, |e| {
            match e {
                ast::Expr::Identifier(i) => f(std::slice::from_mut(i)),
                ast::Expr::CompoundIdentifier(parts) => f(parts),
                _ => {}
            }
            ControlFlow::<()>::Continue(())
        });
        let new = e.to_string();
        Ok((new != text).then_some(new))
    };
    for c in cat.constraints_of(txn, t.oid)? {
        if let Some(text) = &c.check
            && let Some(new) = change(text)?
        {
            cat.change_check(txn, t, c.oid, &new)?;
        }
    }
    for x in cat.indexes_of(txn, t.oid)? {
        if let Some(p) = &x.predicate
            && let Some(new) = change(&p.text)?
        {
            cat.change_predicate(txn, t, x.oid, &new)?;
        }
    }
    Ok(())
}
