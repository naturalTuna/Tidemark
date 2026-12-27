//! ALTER TABLE. The actions of one statement are carried out in the order
//! written (PostgreSQL sorts them into passes).

use std::ops::ControlFlow;

use sqlparser::ast;

use super::access;
use super::binder::{Binder, ConstraintDef, column_def, ident, object_name, parse_expr};
use super::error::{Result, SqlError, code};
use super::expr::Expr;
use super::session::{QueryResult, Session, check_not_view};
use crate::catalog::{Catalog, CatalogError, Column, RelationInfo};
use crate::lock::LockMode;
use crate::txn::Transaction;
use crate::types::Value;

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
    AddColumn {
        column: Column,
        constraints: Vec<ConstraintDef>,
        if_not_exists: bool,
    },
}

/// The action an ALTER TABLE of `table` names.
pub fn action(op: &ast::AlterTableOperation, table: &str) -> Result<AlterOp> {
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
                _ => return Err(SqlError::unsupported(format!("ALTER TABLE {op}"))),
            }
        }
        A::AddColumn {
            if_not_exists,
            column_def: def,
            column_position: None,
            ..
        } => {
            let mut constraints = Vec::new();
            let column = column_def(def, table, &mut constraints)?;
            if !constraints.is_empty() {
                return Err(SqlError::unsupported(format!("ALTER TABLE {op}")));
            }
            AlterOp::AddColumn {
                column,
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
    if !cat.snapshot_is_current(txn, t.oid)? {
        return Err(SqlError::new(
            code::SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent update",
        ));
    }
    for op in ops {
        // Each action sees what those before it did.
        let t = cat
            .lookup_oid(txn, t.oid)?
            .ok_or_else(|| SqlError::internal("altered table is gone"))?;
        for n in run(cat, txn, &t, op)? {
            result = result.with_notice(n);
        }
    }
    Ok(result)
}

/// Runs one action; returns the notices to send.
fn run(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    op: &AlterOp,
) -> Result<Vec<String>> {
    let mut notices = Vec::new();
    match op {
        AlterOp::AddColumn {
            column,
            if_not_exists,
            ..
        } => {
            if t.columns.iter().any(|c| c.name == column.name) {
                let e = column_exists(t, &column.name);
                if !if_not_exists {
                    return Err(e);
                }
                notices.push(format!("NOTICE: {}, skipping", e.message));
                return Ok(notices);
            }
            add_column(cat, txn, t, column)?;
        }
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
            Binder::new(cat, txn).bind_default(&c, expr)?;
            c.default = Some(expr.to_string());
            cat.change_column(txn, t, i, &c)?;
        }
        AlterOp::DropDefault(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            c.default = None;
            cat.change_column(txn, t, i, &c)?;
        }
        AlterOp::SetNotNull(name) => set_not_null(cat, txn, t, column(t, name)?)?,
        AlterOp::DropNotNull(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            if !c.not_null {
                return Ok(notices);
            }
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

/// Changes the column references in the text of `t`'s CHECK constraints
/// (PostgreSQL stores expression trees, which name columns by number).
/// `f` gets the parts of each: `[column]` or `[table, column]`.
fn rewrite_checks(
    cat: &Catalog,
    txn: &mut Transaction,
    t: &RelationInfo,
    f: &mut dyn FnMut(&mut [ast::Ident]),
) -> Result<()> {
    for c in cat.constraints_of(txn, t.oid)? {
        let Some(text) = &c.check else {
            continue;
        };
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
        if new != *text {
            cat.change_check(txn, t, c.oid, &new)?;
        }
    }
    Ok(())
}
