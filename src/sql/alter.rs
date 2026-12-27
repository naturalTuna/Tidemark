//! ALTER TABLE. The actions of one statement are carried out in the order
//! written (PostgreSQL sorts them into passes).

use std::ops::ControlFlow;

use sqlparser::ast;

use super::access;
use super::binder::{Binder, ident, object_name, parse_expr};
use super::error::{Result, SqlError, code};
use super::session::{QueryResult, Session, check_not_view};
use crate::catalog::{Catalog, CatalogError, RelationInfo};
use crate::lock::LockMode;
use crate::txn::Transaction;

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
}

/// The action an ALTER TABLE names.
pub fn action(op: &ast::AlterTableOperation) -> Result<AlterOp> {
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
    let result = QueryResult::tag("ALTER TABLE");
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
        run(cat, txn, &t, op)?;
    }
    Ok(result)
}

fn run(cat: &Catalog, txn: &mut Transaction, t: &RelationInfo, op: &AlterOp) -> Result<()> {
    match op {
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
            })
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
            })
        }
        AlterOp::SetDefault { column: name, expr } => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            Binder::new(cat, txn).bind_default(&c, expr)?;
            c.default = Some(expr.to_string());
            Ok(cat.change_column(txn, t, i, &c)?)
        }
        AlterOp::DropDefault(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            c.default = None;
            Ok(cat.change_column(txn, t, i, &c)?)
        }
        AlterOp::SetNotNull(name) => set_not_null(cat, txn, t, column(t, name)?),
        AlterOp::DropNotNull(name) => {
            let i = column(t, name)?;
            let mut c = t.columns[i].clone();
            if !c.not_null {
                return Ok(());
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
            Ok(cat.change_column(txn, t, i, &c)?)
        }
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
