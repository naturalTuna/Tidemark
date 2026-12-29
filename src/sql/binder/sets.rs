//! Set-returning functions in a select list. A call is bound to
//! `Column(SET_MARK + i)` while its select is bound; [`Binder::set_plan`]
//! then puts a ProjectSet node above the aggregation and the window nodes,
//! and the real columns in (as window functions are bound).

use sqlparser::ast;

use super::{
    BExpr, Binder, Clause, Scope, Ty, builtin, code, coerce, common_type, err, ident, known,
};
use crate::sql::binder::Coercion;
use crate::sql::error::{Result, SqlError};
use crate::sql::expr::Expr;
use crate::sql::plan::{Plan, SetCall, TableFunc};
use crate::types::{DataType, Value};

/// References to calls (above the marks of aggregates and window calls).
const SET_MARK: usize = 1 << 42;

/// A function's call: what it is, the type of its rows, its arguments.
pub(super) type Call = (TableFunc, Ty, Vec<Expr>);

/// Whether `name` returns a set.
pub(super) fn returns_set(name: &str) -> bool {
    matches!(
        name,
        "generate_series" | "generate_subscripts" | "unnest" | "_pg_expandarray"
    )
}

/// The elements' type of the catalogs' array columns, which are text here.
/// Known by name: a derived table keeps only the name.
fn catalog_array(e: Option<&ast::Expr>) -> Option<DataType> {
    let name = match e? {
        ast::Expr::Identifier(i) => ident(i),
        ast::Expr::CompoundIdentifier(path) => ident(path.last()?),
        ast::Expr::Nested(e) => return catalog_array(Some(e)),
        _ => return None,
    };
    match name.as_str() {
        "conkey" | "confkey" | "indkey" | "indoption" => Some(DataType::Int2),
        "indclass" | "indcollation" => Some(DataType::Int8),
        _ => None,
    }
}

/// The call of set-returning function `name` with `args`, bound from
/// `asts`; `None` if there is none like it.
pub(super) fn set_call(name: &str, asts: &[&ast::Expr], args: Vec<BExpr>) -> Result<Option<Call>> {
    let no_func = |t: &Ty| {
        err(
            code::UNDEFINED_FUNCTION,
            format!("function {name}({}) does not exist", t.name()),
        )
    };
    let element = |array: &BExpr| match &array.ty {
        Ty::Array(t) => Ok(*t),
        Ty::Known(DataType::Text) => {
            Ok(catalog_array(asts.first().copied()).unwrap_or(DataType::Text))
        }
        Ty::Unknown => Ok(DataType::Text),
        t => Err(no_func(t)),
    };
    let text = |b: BExpr| coerce(b, DataType::Text, Coercion::Implicit);
    let count = args.len();
    let mut args = args.into_iter();
    Ok(match (name, count, args.next()) {
        ("generate_series", 2 | 3, Some(first)) => {
            let args: Vec<BExpr> = std::iter::once(first).chain(args).collect();
            let tys: Vec<&Ty> = args.iter().map(|a| &a.ty).collect();
            let ty = match common_type(&tys, "generate_series")? {
                Ty::Known(DataType::Int8) => DataType::Int8,
                Ty::Known(DataType::Int2 | DataType::Int4) => DataType::Int4,
                _ if tys.iter().all(|t| matches!(t, Ty::Unknown)) => DataType::Int4,
                t => {
                    return Err(SqlError::unsupported(format!(
                        "generate_series of type {}",
                        t.name()
                    )));
                }
            };
            let args = args.into_iter().map(|a| coerce(a, ty, Coercion::Implicit));
            let args = args.collect::<Result<Vec<_>>>()?;
            Some((TableFunc::Series, Ty::Known(ty), args))
        }
        ("unnest", 1, Some(array)) => {
            let ty = element(&array)?;
            Some((TableFunc::Unnest(ty), Ty::Known(ty), vec![text(array)?]))
        }
        ("generate_subscripts", 2, Some(array)) => {
            element(&array)?;
            let mut out = vec![text(array)?];
            for dimension in args {
                out.push(coerce(dimension, DataType::Int4, Coercion::Implicit)?);
            }
            let ty = Ty::Known(DataType::Int4);
            Some((TableFunc::Subscripts, ty, out))
        }
        // Rows (element, position): see `Binder::bind_field`.
        ("_pg_expandarray", 1, Some(array)) => {
            element(&array)?;
            let ty = Ty::Known(DataType::Text);
            Some((TableFunc::Expand, ty, vec![text(array)?]))
        }
        _ => None,
    })
}

impl Binder<'_> {
    /// A call in the select list or ORDER BY.
    pub(super) fn bind_set(
        &mut self,
        name: &str,
        asts: &[&ast::Expr],
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        if clause != Clause::Select || self.in_agg {
            let place = match self.in_agg {
                true => "aggregate arguments",
                false => clause.name(),
            };
            return Err(err(
                code::FEATURE_NOT_SUPPORTED,
                format!("set-returning functions are not allowed in {place}"),
            ));
        }
        let before = self.sets.len();
        let args = asts
            .iter()
            .map(|a| self.bind_expr(a, scope, clause))
            .collect::<Result<Vec<_>>>()?;
        self.no_sets_since(before, "arguments of set-returning functions")?;
        let tys: Vec<String> = args.iter().map(|a| a.ty.name()).collect();
        let Some((func, ty, args)) = set_call(name, asts, args)? else {
            return Err(err(
                code::UNDEFINED_FUNCTION,
                format!("function {name}({}) does not exist", tys.join(", ")),
            ));
        };
        let call = SetCall { func, args };
        // The same call twice gives the same rows side by side.
        let i = match self.sets.iter().position(|c| *c == call) {
            Some(i) => i,
            None => {
                self.sets.push(call);
                self.sets.len() - 1
            }
        };
        Ok(BExpr {
            expr: Expr::Column(SET_MARK + i),
            ty,
        })
    }

    /// Refuses calls bound since there were `before`.
    pub(super) fn no_sets_since(&self, before: usize, place: &str) -> Result<()> {
        if self.sets.len() > before {
            return Err(SqlError::unsupported(format!(
                "a set-returning function in {place}"
            )));
        }
        Ok(())
    }

    /// Puts the calls bound so far above `plan`: `finish` turns their
    /// arguments into expressions over it, and `exprs`, which may use the
    /// results, get the real columns.
    pub(super) fn set_plan(
        &mut self,
        plan: Plan,
        exprs: &mut [Expr],
        finish: impl Fn(&Self, &Expr) -> Result<Expr>,
    ) -> Result<Plan> {
        let mut calls = std::mem::take(&mut self.sets);
        if calls.is_empty() {
            return Ok(plan);
        }
        for e in calls.iter_mut().flat_map(|c| &mut c.args) {
            *e = finish(self, e)?;
        }
        let width = plan.width();
        for e in exprs {
            *e = e.map_columns(&|c| c.checked_sub(SET_MARK).map_or(c, |i| width + i));
        }
        Ok(Plan::ProjectSet {
            input: Box::new(plan),
            calls,
        })
    }

    /// `(row).x` and `(row).n`: the fields of the rows of
    /// `_pg_expandarray`, the only composite values, whose text is taken
    /// apart. Its elements are the integers of the catalogs' arrays.
    pub(super) fn bind_field(
        &mut self,
        root: &ast::Expr,
        field: &ast::Ident,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let name = ident(field);
        let (part, ty) = match name.as_str() {
            "x" => (1, DataType::Int8),
            "n" => (2, DataType::Int4),
            _ => {
                return Err(SqlError::unsupported(format!("field access .{name}")));
            }
        };
        let row = self.bind_expr(root, scope, clause)?;
        if known(&row.ty)? != DataType::Text {
            return Err(err(
                code::WRONG_OBJECT_TYPE,
                format!(
                    "column notation .{name} applied to type {}, which is not a composite type",
                    row.ty.name()
                ),
            ));
        }
        let text = |s: &str| BExpr::known(Expr::Const(Value::Text(s.to_owned())), DataType::Text);
        let int = |n| BExpr::known(Expr::Const(Value::Int4(n)), DataType::Int4);
        let inside = builtin("btrim", vec![row, text("()")])?;
        let item = builtin("split_part", vec![inside, text(","), int(part)])?;
        Ok(BExpr::known(coerce(item, ty, Coercion::Explicit)?, ty))
    }
}
