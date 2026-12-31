//! The functions and operators of json and jsonb.

use sqlparser::ast;

use super::{
    BExpr, Binder, Clause, Coercion, NUMERIC, Scope, Ty, code, coerce, err, ident, is_string,
    plain_ty,
};
use crate::sql::arrays;
use crate::sql::error::{Result, SqlError};
use crate::sql::expr::{CastMode, Expr, Func};
use crate::types::{DataType, Elem, Value};

const PATH: DataType = DataType::Array(Elem::TEXT);

pub(super) fn is_json(t: &Ty) -> bool {
    matches!(t, Ty::Known(DataType::Json | DataType::Jsonb))
}

/// Refuses json, whose values have no order and no equality, not even as
/// elements. `what` is "an ordering" or "an equality".
pub(super) fn comparable(ty: DataType, what: &str) -> Result<()> {
    let inner = match ty {
        DataType::Array(e) => e.ty(),
        t => t,
    };
    if inner != DataType::Json {
        return Ok(());
    }
    Err(err(
        code::UNDEFINED_FUNCTION,
        format!("could not identify {what} operator for type {ty}"),
    ))
}

/// `l symbol r`, where one of them may be JSON.
pub(super) fn operator(symbol: &str, l: BExpr, r: BExpr) -> Result<BExpr> {
    use DataType::{Bool, Int2, Int4, Jsonb, Text};
    let missing = |l: &BExpr, r: &BExpr| {
        err(
            code::UNDEFINED_FUNCTION,
            format!(
                "operator does not exist: {} {symbol} {}",
                l.ty.name(),
                r.ty.name()
            ),
        )
    };
    let (left, right) = (plain_ty(&l.ty), plain_ty(&r.ty));
    let json = match (&left, &right) {
        (Ty::Known(t @ (DataType::Json | Jsonb)), _) => *t,
        // The operators of two values are those of jsonb.
        (Ty::Unknown, Ty::Known(Jsonb)) if matches!(symbol, "@>" | "<@" | "||") => Jsonb,
        _ => return Err(missing(&l, &r)),
    };
    let texts = |t: &Ty| matches!(t, Ty::Known(DataType::Array(e)) if is_string(e.ty()));
    let (func, to, ret) = match (symbol, json, &right) {
        ("->" | "->>", _, t) => {
            let to = match t {
                Ty::Known(Int2 | Int4) => Int4,
                Ty::Unknown => Text,
                Ty::Known(t) if is_string(*t) => Text,
                _ => return Err(missing(&l, &r)),
            };
            match symbol {
                "->" => (Func::JsonGet, to, json),
                _ => (Func::JsonGetText, to, Text),
            }
        }
        ("#>", _, t) if texts(t) || *t == Ty::Unknown => (Func::JsonPath, PATH, json),
        ("#>>", _, t) if texts(t) || *t == Ty::Unknown => (Func::JsonPathText, PATH, Text),
        ("@>" | "<@", Jsonb, Ty::Unknown | Ty::Known(Jsonb)) => (Func::JsonContains, Jsonb, Bool),
        ("||", Jsonb, Ty::Unknown | Ty::Known(Jsonb)) => (Func::JsonConcat, Jsonb, Jsonb),
        ("?", Jsonb, Ty::Unknown) => (Func::JsonExists, Text, Bool),
        ("?", Jsonb, Ty::Known(t)) if is_string(*t) => (Func::JsonExists, Text, Bool),
        ("?|", Jsonb, t) if texts(t) || *t == Ty::Unknown => (Func::JsonExistsAny, PATH, Bool),
        ("?&", Jsonb, t) if texts(t) || *t == Ty::Unknown => (Func::JsonExistsAll, PATH, Bool),
        ("-", Jsonb, Ty::Known(Int2 | Int4)) => (Func::JsonDelete, Int4, Jsonb),
        ("-", Jsonb, Ty::Unknown) => (Func::JsonDelete, Text, Jsonb),
        ("-", Jsonb, Ty::Known(t)) if is_string(*t) => (Func::JsonDelete, Text, Jsonb),
        ("-", Jsonb, t) if texts(t) => (Func::JsonDelete, PATH, Jsonb),
        ("#-", Jsonb, t) if texts(t) || *t == Ty::Unknown => (Func::JsonDeletePath, PATH, Jsonb),
        _ => return Err(missing(&l, &r)),
    };
    let mut args = vec![
        coerce(l, json, Coercion::Implicit)?,
        coerce(r, to, Coercion::Implicit)?,
    ];
    if symbol == "<@" {
        args.reverse();
    }
    Ok(BExpr::known(Expr::Func { func, args }, ret))
}

/// Text as jsonb.
fn to_jsonb(e: Expr) -> Expr {
    Expr::Cast {
        arg: Box::new(e),
        to: DataType::Jsonb,
        mode: CastMode::Explicit,
    }
}

/// Whether a function takes rows of a table (`row_to_json(t)`).
fn takes_rows(name: &str) -> bool {
    matches!(
        name,
        "to_json"
            | "to_jsonb"
            | "row_to_json"
            | "json_agg"
            | "jsonb_agg"
            | "json_object_agg"
            | "jsonb_object_agg"
            | "json_build_object"
            | "jsonb_build_object"
            | "json_build_array"
            | "jsonb_build_array"
    )
}

/// A call of a function that builds JSON from values of any types, or of
/// pg_typeof(); gives the arguments back if `name` is not one for them.
pub(super) fn function(
    name: &str,
    args: Vec<BExpr>,
) -> Result<std::result::Result<BExpr, Vec<BExpr>>> {
    let (base, binary) = match name {
        "to_jsonb" => ("to_json", true),
        n => match n.strip_prefix("jsonb_") {
            Some(rest) => (rest, true),
            None => (n.strip_prefix("json_").unwrap_or(n), false),
        },
    };
    let array = |a: &BExpr| matches!(a.ty, Ty::Known(DataType::Array(_)));
    let row = |a: &BExpr| {
        matches!(
            a.expr,
            Expr::Func {
                func: Func::JsonRow,
                ..
            }
        )
    };
    if let ("pg_typeof", [a]) = (name, args.as_slice()) {
        let ty = Expr::Const(Value::Text(a.ty.name()));
        return Ok(Ok(BExpr::known(ty, DataType::Text)));
    }
    let func = match (base, args.as_slice()) {
        ("to_json", [_]) => Func::ToJson,
        ("array_to_json", [a]) if array(a) && !binary => Func::ToJson,
        ("row_to_json", [a]) if row(a) && !binary => Func::ToJson,
        ("object", [_] | [_, _]) if binary => {
            let b = super::builtin("json_object", args)?;
            return Ok(Ok(BExpr::known(to_jsonb(b.expr), DataType::Jsonb)));
        }
        ("build_object", _) => Func::JsonBuildObject,
        ("build_array", _) => Func::JsonBuildArray,
        // Its path is the arguments.
        ("extract_path" | "extract_path_text", [a, ..]) => {
            let to = match (binary, &a.ty) {
                (true, Ty::Known(DataType::Jsonb) | Ty::Unknown) => DataType::Jsonb,
                (false, Ty::Known(DataType::Json) | Ty::Unknown) => DataType::Json,
                _ => return Ok(Err(args)),
            };
            let (func, ret) = match base {
                "extract_path" => (Func::JsonPath, to),
                _ => (Func::JsonPathText, DataType::Text),
            };
            let mut args = args.into_iter();
            let first = args.next().ok_or_else(|| SqlError::internal("argument"))?;
            let first = coerce(first, to, Coercion::Implicit)?;
            let path = Expr::Func {
                func: Func::ArrayOf,
                args: args
                    .map(|a| coerce(a, DataType::Text, Coercion::Implicit))
                    .collect::<Result<_>>()?,
            };
            let args = vec![first, path];
            return Ok(Ok(BExpr::known(Expr::Func { func, args }, ret)));
        }
        _ => return Ok(Err(args)),
    };
    let args = args.into_iter().map(any).collect::<Result<_>>()?;
    let e = Expr::Func { func, args };
    Ok(Ok(match binary {
        true => BExpr::known(to_jsonb(e), DataType::Jsonb),
        false => BExpr::known(e, DataType::Json),
    }))
}

/// A value of any type, a literal as text.
pub(super) fn any(a: BExpr) -> Result<Expr> {
    match plain_ty(&a.ty) {
        Ty::Unknown => coerce(a, DataType::Text, Coercion::Implicit),
        _ => Ok(a.expr),
    }
}

/// `value[subscript]` of jsonb, NULL if there is nothing.
pub(super) fn subscript(value: Expr, at: BExpr) -> Result<BExpr> {
    let to = match plain_ty(&at.ty) {
        Ty::Known(DataType::Int2 | DataType::Int4) => DataType::Int4,
        Ty::Unknown => DataType::Text,
        Ty::Known(t) if is_string(t) => DataType::Text,
        t => {
            return Err(err(
                code::DATATYPE_MISMATCH,
                format!("subscript type {} is not supported", t.name()),
            ));
        }
    };
    let args = vec![value, coerce(at, to, Coercion::Implicit)?];
    let func = Func::JsonGet;
    Ok(BExpr::known(Expr::Func { func, args }, DataType::Jsonb))
}

impl Binder<'_> {
    /// The argument `e` of function `name`: for the functions that take
    /// one, the name of a FROM item is its row as JSON.
    pub(super) fn bind_argument(
        &mut self,
        name: &str,
        e: &ast::Expr,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let ast::Expr::Identifier(i) = e else {
            return self.bind_expr(e, scope, clause);
        };
        let label = ident(i);
        let of_item: Vec<&str> = (scope.cols.iter())
            .filter(|c| c.table == label)
            .map(|c| c.name.as_str())
            .collect();
        let column = scope.cols.iter().any(|c| c.name == label && !c.merged);
        if !takes_rows(name) || column || of_item.is_empty() {
            return self.bind_expr(e, scope, clause);
        }
        let names = of_item.iter().map(|n| Value::Text((*n).to_owned()));
        let mut args = vec![Expr::Const(arrays::value(names.collect()))];
        for n in of_item {
            let path = vec![i.clone(), ast::Ident::with_quote('"', n)];
            let column = self.bind_expr(&ast::Expr::CompoundIdentifier(path), scope, clause)?;
            args.push(any(column)?);
        }
        let func = Func::JsonRow;
        Ok(BExpr::known(Expr::Func { func, args }, DataType::Json))
    }
}

/// Whether jsonb is cast to `t`.
pub(super) fn casts_to(t: DataType) -> bool {
    use DataType::{Bool, Float8, Int2, Int4, Int8, Numeric};
    t == NUMERIC || matches!(t, Bool | Int2 | Int4 | Int8 | Float8 | Numeric(_))
}
