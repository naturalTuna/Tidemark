//! Parameters of the extended query protocol (DESIGN r15).
//!
//! A query or DML statement is bound and optimized once with `$n` as
//! `Expr::Param`, and the plan cached with the prepared statement
//! ([`PlanCache`]): a generic plan, as the rule-based planner chooses
//! indexes and joins from the shape of the predicates (`col = $1`), not
//! their values (DESIGN r39). Each execution replaces the parameters by
//! constants and sets the index bounds from them ([`instantiate`]), as a
//! correlated subquery does with its outer parameters. A value of an unspecified type is text
//! converted where it is used, as PostgreSQL's unknown-typed literals are;
//! one of a declared type is converted to that type. A client that asks
//! (Describe) is told the type the statement's use of the parameter gives
//! it, and from then on that is the declared type ([`inferred`]).
//!
//! Other statements (utility commands) get `$n` replaced by a literal
//! ([`substitute`]).

use std::ops::ControlFlow;

use sqlparser::ast;

use super::arrays;
use super::binder::{Bound, parse_expr};
use super::datum::{
    format_bytea, format_date, format_float8, format_timestamp, format_timestamptz, format_uuid,
    parse_value,
};
use super::error::{Result, SqlError, code};
use super::expr::{CastMode, Expr, cast};
use super::plan::OutCol;
use super::planner::bind_all_index_bounds;
use crate::lock::LockMode;
use crate::storage::backend::RelFileId;
use crate::types::{DataType, Numeric, TimestampMicros, Value};

/// A parameter's declared type (from Parse), as far as it maps to ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    /// Not given (OID 0) or a type without an equivalent: the value is an
    /// unknown-typed literal.
    Unknown,
    /// As `Unknown`, but the client was told that it is text: in binary
    /// format, too, the value is text.
    AsText,
    Known(DataType),
    /// Decoded from binary, cast to float8.
    Float4,
    /// An array, by its elements' type OID: its value is the array in text
    /// form, as an unknown-typed literal.
    Array(u32),
}

impl ParamType {
    pub fn from_oid(oid: u32) -> Self {
        match oid {
            16 => ParamType::Known(DataType::Bool),
            17 => ParamType::Known(DataType::Bytea),
            20 => ParamType::Known(DataType::Int8),
            21 => ParamType::Known(DataType::Int2),
            23 => ParamType::Known(DataType::Int4),
            25 => ParamType::Known(DataType::Text),
            700 => ParamType::Float4,
            701 => ParamType::Known(DataType::Float8),
            1042 => ParamType::Known(DataType::Char(None)),
            1043 => ParamType::Known(DataType::Varchar(None)),
            1082 => ParamType::Known(DataType::Date),
            1114 => ParamType::Known(DataType::Timestamp),
            1184 => ParamType::Known(DataType::TimestampTz),
            2950 => ParamType::Known(DataType::Uuid),
            1700 => ParamType::Known(DataType::Numeric(None)),
            _ => match ARRAYS.iter().find(|(a, _)| *a == oid) {
                Some((_, element)) => ParamType::Array(*element),
                None => ParamType::Unknown,
            },
        }
    }

    /// The type of the parameter's value (`None`: unknown, text).
    pub fn bound_type(self) -> Option<DataType> {
        self.cast_to()
    }

    /// The type the value is cast to, if any.
    fn cast_to(self) -> Option<DataType> {
        match self {
            ParamType::Unknown | ParamType::AsText | ParamType::Array(_) => None,
            ParamType::Known(DataType::Varchar(_)) => Some(DataType::Text),
            ParamType::Known(t) => Some(t),
            ParamType::Float4 => Some(DataType::Float8),
        }
    }
}

/// The type oid, whose values are bigint here, and the type oid[].
const OID: u32 = 26;
pub const OID_ARRAY: u32 = 1028;

/// The array types: OID, and that of the elements.
const ARRAYS: [(u32, u32); 16] = [
    (1000, 16),
    (1001, 17),
    (1005, 21),
    (1007, 23),
    (1009, 25),
    (1014, 1042),
    (1015, 1043),
    (1016, 20),
    (1021, 700),
    (1022, 701),
    (OID_ARRAY, OID),
    (1115, 1114),
    (1182, 1082),
    (1185, 1184),
    (1231, 1700),
    (2951, 2950),
];

/// The OID of the type of arrays of `element` (text for one without).
pub fn array_oid(element: DataType) -> u32 {
    let found = ARRAYS.iter().find(|(_, e)| *e == element.oid());
    found.map_or(DataType::Text.oid(), |(a, _)| *a)
}

/// What the uses of a parameter say about its type.
#[derive(Clone, Copy)]
enum Use {
    None,
    As(DataType),
    /// Uses as several types: each converts the text.
    Mixed,
}

impl Use {
    fn and(self, to: DataType) -> Self {
        let width = |t| match t {
            DataType::Int2 => 1,
            DataType::Int4 => 2,
            DataType::Int8 => 3,
            _ => 0,
        };
        let is_text = |t| matches!(t, DataType::Text | DataType::Varchar(_) | DataType::Char(_));
        match self {
            Use::None => Use::As(to),
            Use::As(t) if t.oid() == to.oid() => self,
            Use::As(t) if width(t) > 0 && width(to) > 0 => {
                Use::As(if width(t) > width(to) { t } else { to })
            }
            Use::As(t) if is_text(t) && is_text(to) => Use::As(DataType::Text),
            _ => Use::Mixed,
        }
    }
}

/// The types that the places where `bound` (just bound, with parameters of
/// unspecified types) uses its `count` parameters ask for; `None`: no
/// place does, or they differ.
pub fn inferred(bound: &mut Bound, count: usize) -> Result<Vec<Option<DataType>>> {
    fn look(e: &mut Expr, uses: &mut [Use]) -> Result<()> {
        if let Expr::Cast { arg, to, .. } = e
            && let Expr::Param(i) = **arg
        {
            if let Some(u) = uses.get_mut(i) {
                *u = u.and(*to);
            }
            return Ok(());
        }
        if let Expr::SubPlan(sp) = e {
            sp.plan.for_each_expr(&mut |x| look(x, uses))?;
        }
        e.try_for_each_child_mut(&mut |c| look(c, uses))
    }
    let mut bound = bound;
    while let Bound::Explain { inner, .. } = bound {
        bound = inner;
    }
    let mut uses = vec![Use::None; count];
    if let Some((plan, exprs)) = bound.parts_mut() {
        plan.for_each_expr(&mut |e| look(e, &mut uses))?;
        for e in exprs {
            look(e, &mut uses)?;
        }
    }
    let types = uses.into_iter().map(|u| match u {
        Use::As(t) => Some(t),
        Use::None | Use::Mixed => None,
    });
    Ok(types.collect())
}

/// The number of parameters a statement uses (its highest `$n`).
pub fn param_count(stmt: &ast::Statement) -> Result<usize> {
    let mut max = 0usize;
    let mut bad = None;
    let _ = ast::visit_expressions(stmt, |e| {
        if let ast::Expr::Value(v) = e
            && let ast::Value::Placeholder(p) = &v.value
        {
            match placeholder_index(p) {
                Some(n) => max = max.max(n),
                None => {
                    bad = Some(p.clone());
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    });
    match bad {
        Some(p) => Err(SqlError::new(
            code::SYNTAX_ERROR,
            format!("syntax error at or near \"{p}\""),
        )),
        None => Ok(max),
    }
}

/// `$3` → 3.
pub(super) fn placeholder_index(p: &str) -> Option<usize> {
    p.strip_prefix('$')?.parse().ok().filter(|&n| n > 0)
}

/// Decodes a binary-format parameter into its text form.
pub fn decode_binary(ty: ParamType, b: &[u8]) -> Result<String> {
    let bad = || {
        SqlError::new(
            code::INVALID_BINARY_REPRESENTATION,
            "incorrect binary data format in bind parameter",
        )
    };
    let fixed = |n: usize| -> Result<&[u8]> { (b.len() == n).then_some(b).ok_or_else(bad) };
    Ok(match ty {
        ParamType::Float4 => {
            let f = f32::from_be_bytes(fixed(4)?.try_into().map_err(|_| bad())?);
            format_float8(f64::from(f))
        }
        ParamType::Known(DataType::Int2) => {
            i16::from_be_bytes(fixed(2)?.try_into().map_err(|_| bad())?).to_string()
        }
        ParamType::Known(DataType::Int4) => {
            i32::from_be_bytes(fixed(4)?.try_into().map_err(|_| bad())?).to_string()
        }
        ParamType::Known(DataType::Int8) => {
            i64::from_be_bytes(fixed(8)?.try_into().map_err(|_| bad())?).to_string()
        }
        ParamType::Known(DataType::Float8) => {
            format_float8(f64::from_be_bytes(fixed(8)?.try_into().map_err(|_| bad())?))
        }
        ParamType::Known(DataType::Bool) => match fixed(1)?[0] {
            0 => "f".to_owned(),
            _ => "t".to_owned(),
        },
        ParamType::Known(DataType::Date) => {
            format_date(i32::from_be_bytes(fixed(4)?.try_into().map_err(|_| bad())?))
        }
        ParamType::Known(DataType::Timestamp) => {
            format_timestamp(i64::from_be_bytes(fixed(8)?.try_into().map_err(|_| bad())?))
        }
        ParamType::Known(DataType::TimestampTz) => {
            format_timestamptz(i64::from_be_bytes(fixed(8)?.try_into().map_err(|_| bad())?))
        }
        ParamType::Known(DataType::Numeric(_)) => {
            Numeric::from_binary(b).ok_or_else(bad)?.to_string()
        }
        ParamType::Known(DataType::Uuid) => format_uuid(fixed(16)?.try_into().map_err(|_| bad())?),
        ParamType::Known(DataType::Bytea) => format_bytea(b),
        ParamType::AsText
        | ParamType::Known(DataType::Text | DataType::Varchar(_) | DataType::Char(_)) => {
            String::from_utf8(b.to_vec()).map_err(|_| {
                SqlError::new(
                    code::CHARACTER_NOT_IN_REPERTOIRE,
                    "invalid byte sequence for encoding \"UTF8\"",
                )
            })?
        }
        ParamType::Array(element) => decode_array(element, b)?.ok_or_else(bad)?,
        ParamType::Unknown => {
            return Err(SqlError::unsupported(
                "binary format for a parameter of unspecified type",
            ));
        }
    })
}

/// The text form of a one-dimensional array in binary format; `None` if it
/// is malformed.
fn decode_array(element: u32, b: &[u8]) -> Result<Option<String>> {
    fn int(b: &mut &[u8]) -> Option<i32> {
        let (n, rest) = b.split_first_chunk::<4>()?;
        *b = rest;
        Some(i32::from_be_bytes(*n))
    }
    let mut b = b;
    let (Some(dimensions), Some(_has_nulls), Some(oid)) = (int(&mut b), int(&mut b), int(&mut b))
    else {
        return Ok(None);
    };
    if dimensions == 0 {
        return Ok(b.is_empty().then(|| "{}".to_owned()));
    }
    if dimensions != 1 {
        return Err(SqlError::unsupported("arrays of more than one dimension"));
    }
    if u32::try_from(oid) != Ok(element) {
        return Ok(None);
    }
    let (Some(len), Some(_first)) = (int(&mut b), int(&mut b)) else {
        return Ok(None);
    };
    let mut items = Vec::new();
    for _ in 0..len {
        items.push(match int(&mut b) {
            Some(-1) => None,
            Some(n) => {
                let Some((v, rest)) = usize::try_from(n).ok().and_then(|n| b.split_at_checked(n))
                else {
                    return Ok(None);
                };
                b = rest;
                if element == OID {
                    let Ok(v) = v.try_into() else {
                        return Ok(None);
                    };
                    items.push(Some(u32::from_be_bytes(v).to_string()));
                    continue;
                }
                Some(decode_binary(ParamType::from_oid(element), v)?)
            }
            None => return Ok(None),
        });
    }
    Ok(b.is_empty().then(|| arrays::format(items)))
}

/// `stmt` with `$n` replaced by `values[n - 1]` (`None`: NULL), each of
/// type `types[n - 1]` (missing entries are unknown).
pub fn substitute(
    stmt: &ast::Statement,
    values: &[Option<String>],
    types: &[ParamType],
) -> Result<ast::Statement> {
    let mut out = stmt.clone();
    let mut exprs = Vec::with_capacity(values.len());
    for (i, v) in values.iter().enumerate() {
        let ty = types.get(i).copied().unwrap_or(ParamType::Unknown);
        let lit = match v {
            None => "NULL".to_owned(),
            Some(s) => quote(s),
        };
        let text = match ty.cast_to() {
            Some(t) => format!("CAST({lit} AS {t})"),
            None => lit,
        };
        exprs.push(parse_expr(&text)?);
    }
    let mut err = None;
    let _ = ast::visit_expressions_mut(&mut out, |e| {
        if let ast::Expr::Value(v) = e
            && let ast::Value::Placeholder(p) = &v.value
        {
            match placeholder_index(p).and_then(|n| exprs.get(n - 1)) {
                Some(x) => *e = ast::Expr::Nested(Box::new(x.clone())),
                None => {
                    err = Some(SqlError::new(
                        code::UNDEFINED_PARAMETER,
                        format!("there is no parameter {p}"),
                    ));
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    });
    match err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

/// The values of one execution from the text of a Bind (`None`: NULL):
/// text for an unspecified type, otherwise the declared type.
pub fn values(types: &[ParamType], raw: &[Option<String>]) -> Result<Vec<Value>> {
    raw.iter()
        .enumerate()
        .map(|(i, v)| match v {
            None => Ok(Value::Null),
            Some(s) => {
                let ty = types.get(i).copied().unwrap_or(ParamType::Unknown);
                parse_value(ty.cast_to().unwrap_or(DataType::Text), s)
            }
        })
        .collect()
}

fn value(values: &[Value], i: usize) -> Result<Value> {
    values.get(i).cloned().ok_or_else(|| {
        SqlError::new(
            code::UNDEFINED_PARAMETER,
            format!("there is no parameter ${}", i + 1),
        )
    })
}

/// Parameter `i` converted to `to`. A text value (a parameter of
/// unspecified type) cast to a non-text type is parsed where it lies
/// instead of being copied first, as `cast` would need.
fn cast_param(values: &[Value], i: usize, to: DataType, mode: CastMode) -> Result<Value> {
    match values.get(i) {
        Some(Value::Text(s))
            if !matches!(
                to,
                DataType::Text | DataType::Varchar(_) | DataType::Char(_)
            ) =>
        {
            parse_value(to, s)
        }
        _ => cast(value(values, i)?, to, mode),
    }
}

/// `e` with each parameter replaced by its value, and a conversion of a
/// parameter applied to the value (so the planner sees `column = constant`).
pub fn instantiate_expr(e: &Expr, values: &[Value], now: TimestampMicros) -> Result<Expr> {
    match e {
        Expr::Param(i) => Ok(Expr::Const(value(values, *i)?)),
        Expr::TxnStart => Ok(Expr::Const(Value::TimestampTz(now))),
        Expr::Cast { arg, to, mode } if matches!(**arg, Expr::TxnStart) => {
            Ok(Expr::Const(cast(Value::TimestampTz(now), *to, *mode)?))
        }
        Expr::Cast { arg, to, mode } if matches!(**arg, Expr::Param(_)) => {
            let Expr::Param(i) = **arg else {
                return Err(SqlError::internal("parameter cast"));
            };
            Ok(Expr::Const(cast_param(values, i, *to, *mode)?))
        }
        Expr::SubPlan(_) => {
            let mut e = e.rebuild(&mut |c| instantiate_expr(c, values, now))?;
            if let Expr::SubPlan(sp) = &mut e {
                sp.plan.for_each_expr(&mut |x| {
                    *x = instantiate_expr(x, values, now)?;
                    Ok(())
                })?;
            }
            Ok(e)
        }
        e => e.rebuild(&mut |c| instantiate_expr(c, values, now)),
    }
}

/// Replaces, in place, each parameter in `e` by its value, and a
/// conversion of a parameter by the converted value (so the index bounds
/// are built from `column = constant`).
fn instantiate_mut(e: &mut Expr, values: &[Value], now: TimestampMicros) -> Result<()> {
    match e {
        Expr::Param(i) => *e = Expr::Const(value(values, *i)?),
        Expr::TxnStart => *e = Expr::Const(Value::TimestampTz(now)),
        Expr::Cast { arg, to, mode } if matches!(**arg, Expr::TxnStart) => {
            *e = Expr::Const(cast(Value::TimestampTz(now), *to, *mode)?);
        }
        Expr::Cast { arg, to, mode } if matches!(**arg, Expr::Param(_)) => {
            let Expr::Param(i) = **arg else {
                return Err(SqlError::internal("parameter cast"));
            };
            *e = Expr::Const(cast_param(values, i, *to, *mode)?);
        }
        e => {
            if let Expr::SubPlan(sp) = e {
                sp.plan
                    .for_each_expr(&mut |x| instantiate_mut(x, values, now))?;
            }
            e.try_for_each_child_mut(&mut |c| instantiate_mut(c, values, now))?;
        }
    }
    Ok(())
}

/// A prepared statement's optimized plan (`bound`, from a binder with
/// parameters, kept with them) made ready to run: the parameters replaced
/// by `values`, the transaction's start by `now`, and the bounds of the
/// index scans set from the values (the generic plan chose the indexes).
pub fn instantiate(mut bound: Bound, values: &[Value], now: TimestampMicros) -> Result<Bound> {
    if let Bound::Explain {
        inner,
        analyze,
        columns,
    } = bound
    {
        let inner = Box::new(instantiate(*inner, values, now)?);
        return Ok(Bound::Explain {
            inner,
            analyze,
            columns,
        });
    }
    let mut f = |e: &mut Expr| instantiate_mut(e, values, now);
    let Some((plan, exprs)) = bound.parts_mut() else {
        return Err(SqlError::internal("nested EXPLAIN"));
    };
    plan.for_each_expr(&mut f)?;
    bind_all_index_bounds(plan)?;
    for e in exprs {
        f(e)?;
        e.for_each_subplan(&mut |sp| bind_all_index_bounds(&mut sp.plan))?;
    }
    Ok(bound)
}

/// A prepared statement's bound form, kept between executions while the
/// catalogs do not change (empty until the first execution, or when the
/// statement cannot be reused).
#[derive(Debug, Default)]
pub struct PlanCache {
    pub(super) entry: Option<CachedPlan>,
}

#[derive(Debug)]
pub(super) struct CachedPlan {
    /// The catalog cache generation read before binding.
    pub generation: u64,
    /// The time zone it was bound in, which its constants depend on.
    pub zone: std::sync::Arc<crate::types::zone::Zone>,
    /// Bound with `Expr::Param` for the parameters and optimized (the
    /// generic plan; [`instantiate`] makes it ready for one execution).
    pub bound: Bound,
    /// The relation locks binding took, retaken before each execution.
    pub locks: Vec<(RelFileId, LockMode)>,
}

impl CachedPlan {
    /// The result columns (`None`: the statement returns no rows).
    pub fn columns(&self) -> Option<&[OutCol]> {
        self.bound.columns()
    }
}

/// A standard SQL string literal.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::session::parse;

    fn one(sql: &str) -> ast::Statement {
        parse(sql).unwrap().remove(0)
    }

    #[test]
    fn counts_and_substitutes() {
        let s = one("SELECT a FROM t WHERE a = $1 AND b IN ($3, $1)");
        assert_eq!(param_count(&s).unwrap(), 3);
        let out = substitute(
            &s,
            &[Some("it's".into()), None, Some("7".into())],
            &[
                ParamType::Unknown,
                ParamType::Unknown,
                ParamType::from_oid(23),
            ],
        )
        .unwrap();
        assert_eq!(
            out.to_string(),
            "SELECT a FROM t WHERE a = ('it''s') AND b IN ((CAST('7' AS INTEGER)), ('it''s'))"
        );
        assert_eq!(
            substitute(&s, &[Some("1".into())], &[]).unwrap_err().code,
            code::UNDEFINED_PARAMETER
        );
        assert_eq!(param_count(&one("SELECT 1")).unwrap(), 0);
        assert!(parse("SELECT ?").is_err());
    }

    #[test]
    fn binary_parameters() {
        let t = ParamType::from_oid;
        assert_eq!(decode_binary(t(23), &(-5i32).to_be_bytes()).unwrap(), "-5");
        assert_eq!(
            decode_binary(t(20), &(1i64 << 40).to_be_bytes()).unwrap(),
            "1099511627776"
        );
        assert_eq!(decode_binary(t(21), &7i16.to_be_bytes()).unwrap(), "7");
        assert_eq!(decode_binary(t(701), &0.5f64.to_be_bytes()).unwrap(), "0.5");
        assert_eq!(
            decode_binary(t(700), &0.25f32.to_be_bytes()).unwrap(),
            "0.25"
        );
        assert_eq!(decode_binary(t(16), &[1]).unwrap(), "t");
        let num = [0, 2, 0, 0, 0x40, 0, 0, 4, 0x04, 0xD2, 0x16, 0x2E];
        assert_eq!(decode_binary(t(1700), &num).unwrap(), "-1234.5678");
        assert_eq!(
            decode_binary(t(1700), &num[..10]).unwrap_err().code,
            "22P03"
        );
        assert_eq!(decode_binary(t(25), "héllo".as_bytes()).unwrap(), "héllo");
        assert_eq!(
            decode_binary(t(1114), &0i64.to_be_bytes()).unwrap(),
            "2000-01-01 00:00:00"
        );
        assert_eq!(
            decode_binary(t(23), &[0, 1]).unwrap_err().code,
            code::INVALID_BINARY_REPRESENTATION
        );
        assert_eq!(
            decode_binary(t(0), b"x").unwrap_err().code,
            code::FEATURE_NOT_SUPPORTED
        );
    }
}
