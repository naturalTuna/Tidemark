//! Bound scalar expressions and their evaluation (PostgreSQL semantics:
//! three-valued logic, overflow and division-by-zero errors, C collation).
//!
//! The binder resolves names and types; an [`Expr`] refers to input columns
//! by position and its operands already have matching types.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::calls::SessionCall;
use super::datum::{
    DATE_RANGE, TIMESTAMP_END, USECS_PER_DAY, format_value, from_local, parse_value, to_local,
};
use super::error::{Result, SqlError, code};
use super::plan::Plan;
use super::regex::Regex;
use super::sequence::SeqCall;
use crate::types::numeric::ToIntError;
use crate::types::{DataType, Numeric, Value, unpadded, zone};

/// Binary operators. Operand types match (the binder inserts casts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    /// Of integers, as the two below (`&`, `|`, `#`).
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    /// Text concatenation (`||`).
    Concat,
}

impl BinOp {
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq
        )
    }

    /// The operator as written in SQL.
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "#",
            BinOp::Eq => "=",
            BinOp::NotEq => "<>",
            BinOp::Lt => "<",
            BinOp::LtEq => "<=",
            BinOp::Gt => ">",
            BinOp::GtEq => ">=",
            BinOp::Concat => "||",
        }
    }

    /// `a op b` == `b op.commute() a`.
    pub fn commute(self) -> Self {
        match self {
            BinOp::Lt => BinOp::Gt,
            BinOp::LtEq => BinOp::GtEq,
            BinOp::Gt => BinOp::Lt,
            BinOp::GtEq => BinOp::LtEq,
            other => other,
        }
    }
}

/// How a cast was requested (PostgreSQL's CoercionContext).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastMode {
    /// `CAST(x AS t)` / `x::t`: VARCHAR(n) truncates.
    Explicit,
    /// Storing into a column: VARCHAR(n) rejects longer values (except
    /// trailing spaces).
    Assignment,
}

/// Built-in scalar functions; those after `Upper` are evaluated in
/// [`super::funcs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Abs,
    /// round(float8): to the nearest integer, ties to even (rint).
    RoundFloat,
    /// trunc(float8)
    TruncFloat,
    /// round(numeric [, int])
    Round,
    /// trunc(numeric [, int])
    Trunc,
    Length,
    Lower,
    Upper,
    /// The largest (smallest) argument that is not NULL.
    Greatest,
    Least,
    /// The arguments' text forms joined, NULLs skipped.
    Concat,
    /// The same with the first argument between them.
    ConcatWs,
    Replace,
    Left,
    Right,
    Substring,
    Strpos,
    Btrim,
    Ltrim,
    Rtrim,
    Lpad,
    Rpad,
    Repeat,
    Reverse,
    SplitPart,
    Initcap,
    StartsWith,
    Ascii,
    Chr,
    OctetLength,
    Floor,
    Ceil,
    Sign,
    Mod,
    Sqrt,
    Power,
    Exp,
    Ln,
    Log10,
    ToChar,
    DateTrunc,
    /// timezone(zone, time), which is `time AT TIME ZONE zone`.
    AtTimeZone,
    /// date_part(): float8.
    DatePart,
    /// extract(): numeric.
    Extract,
    /// encode(bytea, format) and decode(text, format)
    Encode,
    Decode,
    /// Volatile.
    GenRandomUuid,
    /// `x op ANY (array)` and `x op ALL (array)`, `x` of the type of the
    /// elements.
    Any(BinOp),
    All(BinOp),
    /// `array[i]`
    ArrayItem,
    /// `array[lower:upper]`; a bound left out is false.
    ArraySlice,
    /// `array || array`
    ArrayCat,
    ArrayAppend,
    /// array_prepend(element, array)
    ArrayPrepend,
    ArrayRemove,
    ArrayReplace,
    ArrayPosition,
    ArrayPositions,
    ArrayFill,
    ArrayReverse,
    ArraySort,
    TrimArray,
    Cardinality,
    ArrayNdims,
    ArrayDims,
    /// `array @> array`
    ArrayContains,
    /// `array && array`
    ArrayOverlap,
    /// `ARRAY[...]`
    ArrayOf,
    /// array_to_string(array, separator [, for NULL])
    ArrayToString,
    StringToArray,
    /// array_length(array, 1)
    ArrayLength,
    ArrayLower,
    ArrayUpper,
    /// `json -> key` and `json -> element`; `->>`
    JsonGet,
    JsonGetText,
    /// `json #> path`; `#>>`
    JsonPath,
    JsonPathText,
    /// `jsonb @> jsonb`
    JsonContains,
    /// `jsonb ? key`, `?|` and `?&`
    JsonExists,
    JsonExistsAny,
    JsonExistsAll,
    /// `jsonb || jsonb`
    JsonConcat,
    /// `jsonb - key`, `- element` and `- keys`; `jsonb #- path`
    JsonDelete,
    JsonDeletePath,
    ToJson,
    JsonBuildObject,
    JsonBuildArray,
    /// A row of a table: the names of the columns, then their values.
    JsonRow,
    /// json_object(text[] [, text[]])
    JsonObject,
    JsonTypeof,
    JsonArrayLength,
    JsonbSet,
    JsonbInsert,
    JsonStripNulls,
    JsonbPretty,
    QuoteIdent,
    /// pg_size_pretty()
    SizePretty,
    /// format_type(oid, typmod)
    FormatType,
}

/// What a function gives for each oid, read from the catalogs when the
/// query was bound.
#[derive(Debug, Clone, PartialEq)]
pub struct Lookup {
    /// The function's name.
    pub name: &'static str,
    pub values: HashMap<i64, Value>,
    /// What it gives for each name, if it is not one of an oid.
    pub names: HashMap<String, Value>,
    pub missing: Missing,
}

/// What a [`Lookup`] gives for an oid it does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    Null,
    /// The oid itself, as text.
    Number,
    /// `unknown (OID=n)`
    Unknown,
    /// An error: the name is to be a relation's, or an oid.
    NoRelation,
}

impl Lookup {
    /// The expression that looks `arg` up.
    pub fn of(self, arg: Expr) -> Expr {
        Expr::Lookup {
            arg: Box::new(arg),
            from: Arc::new(self),
        }
    }

    fn get(&self, oid: i64) -> Value {
        match (self.values.get(&oid), self.missing) {
            (Some(v), _) => v.clone(),
            (None, Missing::Null | Missing::NoRelation) => Value::Null,
            (None, Missing::Number) => Value::Text(oid.to_string()),
            (None, Missing::Unknown) => Value::Text(format!("unknown (OID={oid})")),
        }
    }

    fn get_named(&self, name: &str) -> Result<Value> {
        match (self.names.get(name), self.missing) {
            (Some(v), _) => Ok(v.clone()),
            (None, Missing::NoRelation) => match name.parse::<u32>() {
                Ok(oid) => Ok(Value::Int8(i64::from(oid))),
                Err(_) => Err(SqlError::new(
                    super::error::code::UNDEFINED_TABLE,
                    format!("relation \"{name}\" does not exist"),
                )),
            },
            (None, _) => Ok(Value::Null),
        }
    }
}

/// A bound expression evaluated against one input row.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Const(Value),
    /// Input column by position.
    Column(usize),
    /// Parameter `$n` of a prepared statement (index n - 1). Replaced by a
    /// constant before the plan runs (see `params::instantiate`): the value
    /// of an unspecified-type parameter is text, of a declared one that
    /// type.
    Param(usize),
    /// The transaction's start (now() and its synonyms) in a reusable
    /// prepared statement: replaced by a constant before the plan runs, as
    /// `Param` is, since it changes between executions.
    TxnStart,
    Neg(Box<Expr>),
    Binary {
        op: BinOp,
        l: Box<Expr>,
        r: Box<Expr>,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IsNull {
        arg: Box<Expr>,
        negated: bool,
    },
    Cast {
        arg: Box<Expr>,
        to: DataType,
        mode: CastMode,
    },
    /// Searched CASE (a simple CASE is bound to this with equalities).
    Case {
        whens: Vec<(Expr, Expr)>,
        otherwise: Option<Box<Expr>>,
    },
    Like {
        arg: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
        case_insensitive: bool,
    },
    /// `arg ~ pattern` (`~*`, `!~`, `!~*`).
    Regex {
        arg: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
        case_insensitive: bool,
        /// The pattern, if it is a constant.
        compiled: Option<Arc<Regex>>,
    },
    InList {
        arg: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    /// First non-null argument.
    Coalesce(Vec<Expr>),
    Func {
        func: Func,
        args: Vec<Expr>,
    },
    /// The value `from` has for an oid.
    Lookup {
        arg: Box<Expr>,
        from: Arc<Lookup>,
    },
    /// A subquery: uncorrelated ones run once per execution before the
    /// plan (`exec::run_subplans`), correlated ones once per row.
    SubPlan(Box<SubPlan>),
    /// In a correlated subquery's plan: the value of its parameter i, a
    /// column of the enclosing query's row. Replaced by a constant before
    /// each run of the subquery (`exec::eval_correlated`).
    OuterParam(usize),
    /// nextval() and the like. Volatile: each evaluation counts.
    Sequence(Box<SeqCall>),
    /// A function that acts on the session.
    Session(Box<SessionCall>),
}

/// A subquery in an expression. One that reads nothing of the enclosing
/// row (no `params`) runs once per execution (PostgreSQL's InitPlan); its
/// result is kept in the node itself, so the plan that EXPLAIN ANALYZE
/// prints is the one that ran. A correlated one (PostgreSQL's SubPlan)
/// runs again for each enclosing row with `params` evaluated over it.
#[derive(Debug, Clone, PartialEq)]
pub struct SubPlan {
    pub plan: Plan,
    pub kind: SubKind,
    /// Expressions over the enclosing row whose values the plan reads as
    /// `Expr::OuterParam(i)`; empty for an uncorrelated subquery.
    pub params: Vec<Expr>,
    /// Set by running the subquery (for a correlated one, what each row's
    /// run needs); `None` in a plan not yet run.
    pub result: Option<SubResult>,
}

impl SubPlan {
    pub fn correlated(&self) -> bool {
        !self.params.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SubKind {
    /// `(SELECT x ...)`: the only value, NULL with no row.
    Scalar,
    /// `EXISTS (SELECT ...)`
    Exists,
    /// `arg IN (SELECT x ...)`, `arg` and `x` of the same type.
    In(Box<Expr>),
    /// `ARRAY(SELECT x ...)`: the values as an array.
    Array,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SubResult {
    Value(Value),
    /// The subquery's non-null values as `exec::group_key` encodings.
    Set {
        keys: Arc<HashSet<Vec<u8>>>,
        has_null: bool,
    },
    /// A correlated subquery ready to run for each row.
    PerRow(super::exec::Correlated),
}

/// SQL's `v IN (set)`: false for no rows, else NULL when `v` or some value
/// is NULL and nothing matched.
pub fn in_set(v: &Value, keys: &HashSet<Vec<u8>>, has_null: bool) -> Value {
    if keys.is_empty() && !has_null {
        return Value::Bool(false);
    }
    if v.is_null() {
        return Value::Null;
    }
    let mut k = Vec::new();
    super::exec::group_key(std::slice::from_ref(v), &mut k);
    if keys.contains(&k) {
        Value::Bool(true)
    } else if has_null {
        Value::Null
    } else {
        Value::Bool(false)
    }
}

impl BinOp {
    /// The result of the comparison `a op b` of values that are not NULL.
    fn compares(self, a: &Value, b: &Value) -> Result<bool> {
        let o =
            compare(a, b).ok_or_else(|| SqlError::internal("comparison of mismatched types"))?;
        Ok(match self {
            BinOp::Eq => o == Ordering::Equal,
            BinOp::NotEq => o != Ordering::Equal,
            BinOp::Lt => o == Ordering::Less,
            BinOp::LtEq => o != Ordering::Greater,
            BinOp::Gt => o == Ordering::Greater,
            _ => o != Ordering::Less,
        })
    }
}

fn overflow(ty: &str) -> SqlError {
    SqlError::new(
        code::NUMERIC_VALUE_OUT_OF_RANGE,
        format!("{ty} out of range"),
    )
}

fn div_zero() -> SqlError {
    SqlError::new(code::DIVISION_BY_ZERO, "division by zero")
}

/// Orders two non-null values of the same type (C collation for text; NaN
/// above all other floats, as in PostgreSQL). `None` for mixed types.
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    Some(match (a, b) {
        (Value::Int2(x), Value::Int2(y)) => x.cmp(y),
        (Value::Int4(x), Value::Int4(y)) => x.cmp(y),
        (Value::Date(x), Value::Date(y)) => x.cmp(y),
        (Value::Int8(x), Value::Int8(y))
        | (Value::Timestamp(x), Value::Timestamp(y))
        | (Value::TimestampTz(x), Value::TimestampTz(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Uuid(x), Value::Uuid(y)) => x.cmp(y),
        (Value::Bytea(x), Value::Bytea(y)) => x.cmp(y),
        (Value::Text(x), Value::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Bpchar(x), Value::Bpchar(y)) => unpadded(x).as_bytes().cmp(unpadded(y).as_bytes()),
        (Value::Numeric(x), Value::Numeric(y)) => x.cmp(y),
        (Value::Jsonb(x), Value::Jsonb(y)) => x.part().compare(y.part()),
        (Value::Float8(x), Value::Float8(y)) => match (x.is_nan(), y.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        },
        (Value::Array(x), Value::Array(y)) => return super::arrays::compare_arrays(x, y),
        _ => return None,
    })
}

/// Orders values for ORDER BY: NULLs last ascending (first descending,
/// via the caller reversing).
pub fn compare_nulls_last(a: &Value, b: &Value) -> Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => compare(a, b).unwrap_or(Ordering::Equal),
    }
}

pub(super) fn float_result(r: f64, a: f64, b: f64, zero_ok: bool) -> Result<Value> {
    if r.is_infinite() && !a.is_infinite() && !b.is_infinite() {
        return Err(SqlError::new(
            code::NUMERIC_VALUE_OUT_OF_RANGE,
            "value out of range: overflow",
        ));
    }
    if r == 0.0 && !zero_ok {
        return Err(SqlError::new(
            code::NUMERIC_VALUE_OUT_OF_RANGE,
            "value out of range: underflow",
        ));
    }
    Ok(Value::Float8(r))
}

pub(super) fn arith(op: BinOp, a: &Value, b: &Value) -> Result<Value> {
    Ok(match (a, b) {
        (Value::Int2(x), Value::Int2(y)) => Value::Int2(
            match op {
                BinOp::Add => x.checked_add(*y),
                BinOp::Sub => x.checked_sub(*y),
                BinOp::Mul => x.checked_mul(*y),
                BinOp::Div if *y == 0 => return Err(div_zero()),
                BinOp::Div => x.checked_div(*y),
                BinOp::Mod if *y == 0 => return Err(div_zero()),
                BinOp::Mod => Some(x.checked_rem(*y).unwrap_or(0)),
                BinOp::BitAnd => Some(x & y),
                BinOp::BitOr => Some(x | y),
                BinOp::BitXor => Some(x ^ y),
                _ => None,
            }
            .ok_or_else(|| overflow("smallint"))?,
        ),
        (Value::Int4(x), Value::Int4(y)) => Value::Int4(
            match op {
                BinOp::Add => x.checked_add(*y),
                BinOp::Sub => x.checked_sub(*y),
                BinOp::Mul => x.checked_mul(*y),
                BinOp::Div if *y == 0 => return Err(div_zero()),
                BinOp::Div => x.checked_div(*y),
                BinOp::Mod if *y == 0 => return Err(div_zero()),
                // INT_MIN % -1 is 0 in PostgreSQL.
                BinOp::Mod => Some(x.checked_rem(*y).unwrap_or(0)),
                BinOp::BitAnd => Some(x & y),
                BinOp::BitOr => Some(x | y),
                BinOp::BitXor => Some(x ^ y),
                _ => None,
            }
            .ok_or_else(|| overflow("integer"))?,
        ),
        (Value::Int8(x), Value::Int8(y)) => Value::Int8(
            match op {
                BinOp::Add => x.checked_add(*y),
                BinOp::Sub => x.checked_sub(*y),
                BinOp::Mul => x.checked_mul(*y),
                BinOp::Div if *y == 0 => return Err(div_zero()),
                BinOp::Div => x.checked_div(*y),
                BinOp::Mod if *y == 0 => return Err(div_zero()),
                BinOp::Mod => Some(x.checked_rem(*y).unwrap_or(0)),
                BinOp::BitAnd => Some(x & y),
                BinOp::BitOr => Some(x | y),
                BinOp::BitXor => Some(x ^ y),
                _ => None,
            }
            .ok_or_else(|| overflow("bigint"))?,
        ),
        (Value::Float8(x), Value::Float8(y)) => {
            let (x, y) = (*x, *y);
            match op {
                BinOp::Add => float_result(x + y, x, y, true)?,
                BinOp::Sub => float_result(x - y, x, y, true)?,
                BinOp::Mul => float_result(x * y, x, y, x == 0.0 || y == 0.0)?,
                BinOp::Div if y == 0.0 => return Err(div_zero()),
                BinOp::Div => float_result(x / y, x, y, x == 0.0 || y.is_infinite())?,
                _ => return Err(SqlError::internal("bad float operator")),
            }
        }
        (Value::Numeric(x), Value::Numeric(y)) => Value::Numeric(match op {
            BinOp::Add => x.add(y)?,
            BinOp::Sub => x.sub(y)?,
            BinOp::Mul => x.mul(y)?,
            BinOp::Div => x.div(y)?,
            BinOp::Mod => x.rem(y)?,
            _ => return Err(SqlError::internal("bad numeric operator")),
        }),
        (Value::Date(d), Value::Int4(n)) | (Value::Int4(n), Value::Date(d)) => Value::Date(
            match op {
                BinOp::Add => d.checked_add(*n),
                BinOp::Sub => d.checked_sub(*n),
                _ => None,
            }
            .filter(|d| DATE_RANGE.contains(d))
            .ok_or_else(|| SqlError::new(code::DATETIME_FIELD_OVERFLOW, "date out of range"))?,
        ),
        (Value::Date(x), Value::Date(y)) if op == BinOp::Sub => Value::Int4(x - y),
        _ => return Err(SqlError::internal("arithmetic on mismatched types")),
    })
}

/// LIKE matching with `%`, `_` (one character), and backslash escapes.
///
/// Works on the bytes: a character is only stepped over for `_`, and UTF-8
/// characters never match in the middle of another. After a mismatch only
/// the last `%` is tried one place further on, since what an earlier one
/// could take, the last can as well; so the time is at most the product of
/// the lengths.
fn like(s: &str, p: &str) -> bool {
    let (s, p) = (s.as_bytes(), p.as_bytes());
    let (mut i, mut j) = (0, 0);
    // Where to go on after a mismatch: past the last `%`, and the place in
    // `s` that it takes everything before.
    let mut retry: Option<(usize, usize)> = None;
    loop {
        let matched = match p.get(j) {
            Some(b'%') => {
                j += 1;
                if j == p.len() {
                    return true;
                }
                retry = Some((j, i));
                continue;
            }
            None if i == s.len() => return true,
            None => false,
            Some(b'_') if i < s.len() => {
                i += char_len(s[i]);
                j += 1;
                true
            }
            // A backslash at the end stands for itself.
            Some(b'\\') if j + 1 < p.len() && s.get(i) == Some(&p[j + 1]) => {
                i += 1;
                j += 2;
                true
            }
            Some(b'\\') if j + 1 < p.len() => false,
            Some(c) if s.get(i) == Some(c) => {
                i += 1;
                j += 1;
                true
            }
            Some(_) => false,
        };
        if matched {
            continue;
        }
        let Some((after, from)) = retry else {
            return false;
        };
        let mut from = match s.get(from) {
            Some(&b) => from + char_len(b),
            None => return false,
        };
        // Straight to the next place where the text after the `%` can start.
        let first = p[after];
        if !matches!(first, b'%' | b'_' | b'\\') {
            match s[from..].iter().position(|&b| b == first) {
                Some(n) => from += n,
                None => return false,
            }
        }
        retry = Some((after, from));
        (i, j) = (from, after);
    }
}

/// The length of the UTF-8 character that starts with byte `b`.
fn char_len(b: u8) -> usize {
    match b {
        0..=0x7f => 1,
        0x80..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

/// `s` as a value of CHAR(n): padded to `n` characters, and cut to them if
/// only spaces are lost or the cast is explicit.
fn to_char(mut s: String, n: Option<u32>, mode: CastMode) -> Result<Value> {
    let Some(n) = n else {
        return Ok(Value::Bpchar(s));
    };
    let n = n as usize;
    match s.char_indices().nth(n) {
        Some((i, _)) => {
            if mode == CastMode::Assignment && !unpadded(&s[i..]).is_empty() {
                return Err(SqlError::new(
                    code::STRING_DATA_RIGHT_TRUNCATION,
                    format!("value too long for type character({n})"),
                ));
            }
            s.truncate(i);
        }
        None => {
            let have = s.chars().count();
            s.extend(std::iter::repeat_n(' ', n - have));
        }
    }
    Ok(Value::Bpchar(s))
}

/// Converts `v` to `to` (PostgreSQL's cast functions; the binder only
/// creates casts that exist).
pub fn cast(v: Value, to: DataType, mode: CastMode) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    Ok(match (v, to) {
        (Value::Text(s) | Value::Bpchar(s), DataType::Char(n)) => to_char(s, n, mode)?,
        // As any other type a CHAR value loses its padding.
        (Value::Bpchar(s), to) => cast(Value::Text(unpadded(&s).to_owned()), to, mode)?,
        (Value::Text(s), DataType::Varchar(Some(n))) => {
            let n = n as usize;
            match s.char_indices().nth(n) {
                None => Value::Text(s),
                Some((i, _)) => {
                    if mode == CastMode::Assignment && s[i..].chars().any(|c| c != ' ') {
                        return Err(SqlError::new(
                            code::STRING_DATA_RIGHT_TRUNCATION,
                            format!("value too long for type character varying({n})"),
                        ));
                    }
                    Value::Text(s[..i].to_owned())
                }
            }
        }
        (Value::Text(s), DataType::Text | DataType::Varchar(None)) => Value::Text(s),
        (Value::Text(s), DataType::Array(e)) => {
            let v = parse_value(DataType::Array(e.without_typmod()), &s)?;
            cast(v, to, mode)?
        }
        (Value::Text(s), ty) => parse_value(ty, &s)?,
        (v @ Value::Json(_), DataType::Json) | (v @ Value::Jsonb(_), DataType::Jsonb) => v,
        (Value::Json(s), DataType::Jsonb) => parse_value(to, &s)?,
        (v @ Value::Jsonb(_), DataType::Json) => Value::Json(format_value(&v).unwrap_or_default()),
        // To a number or a boolean, which it must be.
        (
            Value::Jsonb(j),
            DataType::Bool
            | DataType::Int2
            | DataType::Int4
            | DataType::Int8
            | DataType::Float8
            | DataType::Numeric(_),
        ) => super::json::to_scalar(j.part(), to, mode)?,
        (Value::Array(mut a), DataType::Array(e)) => {
            let ty = e.ty();
            for v in &mut a.items {
                *v = cast(std::mem::replace(v, Value::Null), ty, mode)?;
            }
            a.vector = e.is_vector();
            Value::Array(a)
        }
        // bool's text cast spells the word out (booltext), unlike boolout.
        (Value::Bool(b), DataType::Text | DataType::Varchar(_) | DataType::Char(_)) => {
            let s = if b { "true" } else { "false" };
            cast(Value::Text(s.to_owned()), to, mode)?
        }
        (v, DataType::Text | DataType::Varchar(_) | DataType::Char(_)) => {
            let s = format_value(&v).unwrap_or_default();
            cast(Value::Text(s), to, mode)?
        }
        (Value::Int2(x), DataType::Int2) => Value::Int2(x),
        // Every other cast of a smallint is that of the same integer.
        (Value::Int2(x), to) => cast(Value::Int4(i32::from(x)), to, mode)?,
        (Value::Int4(x), DataType::Int2) => {
            Value::Int2(i16::try_from(x).map_err(|_| overflow("smallint"))?)
        }
        (Value::Int8(x), DataType::Int2) => {
            Value::Int2(i16::try_from(x).map_err(|_| overflow("smallint"))?)
        }
        (Value::Float8(x), DataType::Int2) => {
            let r = x.round_ties_even();
            if r.is_nan() || !(-32768.0..32768.0).contains(&r) {
                return Err(overflow("smallint"));
            }
            Value::Int2(r as i16)
        }
        (Value::Numeric(n), DataType::Int2) => {
            let x = numeric_to_int(&n, "smallint")?;
            Value::Int2(i16::try_from(x).map_err(|_| overflow("smallint"))?)
        }
        (Value::Int4(x), DataType::Int4) => Value::Int4(x),
        (Value::Int4(x), DataType::Int8) => Value::Int8(i64::from(x)),
        (Value::Int4(x), DataType::Float8) => Value::Float8(f64::from(x)),
        (Value::Int4(x), DataType::Bool) => Value::Bool(x != 0),
        (Value::Int8(x), DataType::Int8) => Value::Int8(x),
        (Value::Int8(x), DataType::Int4) => {
            Value::Int4(i32::try_from(x).map_err(|_| overflow("integer"))?)
        }
        (Value::Int8(x), DataType::Float8) => Value::Float8(x as f64),
        (Value::Float8(x), DataType::Float8) => Value::Float8(x),
        (Value::Float8(x), DataType::Int4) => {
            let r = x.round_ties_even();
            if r.is_nan() || !(-2147483648.0..2147483648.0).contains(&r) {
                return Err(overflow("integer"));
            }
            Value::Int4(r as i32)
        }
        (Value::Float8(x), DataType::Int8) => {
            let r = x.round_ties_even();
            if r.is_nan() || !(-9.223372036854776e18..9.223372036854776e18).contains(&r) {
                return Err(overflow("bigint"));
            }
            Value::Int8(r as i64)
        }
        (Value::Int4(x), DataType::Numeric(typmod)) => {
            with_typmod(Numeric::from_i64(i64::from(x)), typmod)?
        }
        (Value::Int8(x), DataType::Numeric(typmod)) => with_typmod(Numeric::from_i64(x), typmod)?,
        (Value::Float8(x), DataType::Numeric(typmod)) => {
            with_typmod(Numeric::from_f64(x)?, typmod)?
        }
        (Value::Numeric(n), DataType::Numeric(typmod)) => with_typmod(n, typmod)?,
        (Value::Numeric(n), DataType::Int4) => {
            let x = numeric_to_int(&n, "integer")?;
            Value::Int4(i32::try_from(x).map_err(|_| overflow("integer"))?)
        }
        (Value::Numeric(n), DataType::Int8) => Value::Int8(numeric_to_int(&n, "bigint")?),
        (Value::Numeric(n), DataType::Float8) => Value::Float8(numeric_to_float8(&n)?),
        (Value::Bool(b), DataType::Bool) => Value::Bool(b),
        (v @ Value::Uuid(_), DataType::Uuid) | (v @ Value::Bytea(_), DataType::Bytea) => v,
        (Value::Bool(b), DataType::Int4) => Value::Int4(i32::from(b)),
        (Value::Date(d), DataType::Date) => Value::Date(d),
        (Value::Date(d), DataType::Timestamp) => Value::Timestamp(midnight(d)?),
        (Value::Date(d), DataType::TimestampTz) => {
            Value::TimestampTz(from_local(midnight(d)?, &zone::current())?)
        }
        (Value::Timestamp(t), DataType::Timestamp) => Value::Timestamp(t),
        (Value::TimestampTz(t), DataType::TimestampTz) => Value::TimestampTz(t),
        (Value::Timestamp(t), DataType::TimestampTz) => {
            Value::TimestampTz(from_local(t, &zone::current())?)
        }
        (Value::TimestampTz(t), DataType::Timestamp) => {
            Value::Timestamp(to_local(t, &zone::current())?)
        }
        (Value::Timestamp(t), DataType::Date) => Value::Date(t.div_euclid(USECS_PER_DAY) as i32),
        (Value::TimestampTz(t), DataType::Date) => {
            let local = to_local(t, &zone::current())?;
            Value::Date(local.div_euclid(USECS_PER_DAY) as i32)
        }
        (v, to) => {
            return Err(SqlError::new(
                code::CANNOT_COERCE,
                format!("cannot cast {v:?} to {to}"),
            ));
        }
    })
}

/// The start of day `d` as a timestamp.
fn midnight(d: i32) -> Result<i64> {
    i64::from(d)
        .checked_mul(USECS_PER_DAY)
        .filter(|t| *t < TIMESTAMP_END)
        .ok_or_else(|| {
            SqlError::new(
                code::DATETIME_FIELD_OVERFLOW,
                "date out of range for timestamp",
            )
        })
}

fn with_typmod(n: Numeric, typmod: Option<(i32, i32)>) -> Result<Value> {
    Ok(Value::Numeric(match typmod {
        Some((p, s)) => n.apply_typmod(p, s)?,
        None => n,
    }))
}

/// numeric → integer: rounds half away from zero (numeric_int4/int8).
fn numeric_to_int(n: &Numeric, ty: &str) -> Result<i64> {
    n.to_i64().map_err(|e| match e {
        ToIntError::NaN => SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("cannot convert NaN to {ty}"),
        ),
        ToIntError::Infinity => SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("cannot convert infinity to {ty}"),
        ),
        ToIntError::OutOfRange => overflow(ty),
    })
}

/// numeric → float8 through the text form, failing like float8in when the
/// value overflows or underflows.
fn numeric_to_float8(n: &Numeric) -> Result<f64> {
    let f = n.to_f64();
    let lost =
        (f.is_infinite() && n.is_finite()) || (f == 0.0 && n.is_finite() && *n != Numeric::zero());
    if lost {
        return Err(SqlError::new(
            code::NUMERIC_VALUE_OUT_OF_RANGE,
            format!("\"{n}\" is out of range for type double precision"),
        ));
    }
    Ok(f)
}

/// Truth value of a predicate result: only TRUE passes.
fn bool_value(b: Option<bool>) -> Value {
    b.map_or(Value::Null, Value::Bool)
}

/// Column `i` of `row`. A value nobody has read from where it is stored is a
/// scan's mistake: better an error than a wrong answer.
#[inline]
fn column(row: &[Value], i: usize) -> Result<&Value> {
    match row.get(i) {
        Some(Value::Stored(_)) => Err(crate::types::TypeError::Unread.into()),
        Some(v) => Ok(v),
        None => Err(SqlError::internal("column index out of range")),
    }
}

impl Expr {
    pub fn col(i: usize) -> Self {
        Expr::Column(i)
    }

    /// The value over `row`, borrowed where it is there already: comparing
    /// a text column with a constant copies neither.
    pub fn eval_ref<'a>(&'a self, row: &'a [Value]) -> Result<Cow<'a, Value>> {
        match self {
            Expr::Const(v) => Ok(Cow::Borrowed(v)),
            Expr::Column(i) => column(row, *i).map(Cow::Borrowed),
            // A cast that changes nothing (a VARCHAR column used as text).
            Expr::Cast {
                arg,
                to: to @ (DataType::Text | DataType::Varchar(None)),
                mode,
            } => match arg.eval_ref(row)? {
                v if matches!(*v, Value::Text(_)) => Ok(v),
                v => cast(v.into_owned(), *to, *mode).map(Cow::Owned),
            },
            e => e.eval(row).map(Cow::Owned),
        }
    }

    /// Whether the condition holds over `row` (it is not false or NULL).
    pub fn holds(&self, row: &[Value]) -> Result<bool> {
        Ok(self.truth(row)? == Some(true))
    }

    /// The truth value over `row` of a boolean expression, `None` for NULL:
    /// how conditions are evaluated, without a `Value` for each step.
    pub fn truth(&self, row: &[Value]) -> Result<Option<bool>> {
        Ok(match self {
            Expr::Binary { op, l, r } if op.is_comparison() => {
                let a = l.eval_ref(row)?;
                let b = r.eval_ref(row)?;
                if a.is_null() || b.is_null() {
                    return Ok(None);
                }
                Some(op.compares(&a, &b)?)
            }
            Expr::Func {
                func: func @ (Func::Any(op) | Func::All(op)),
                args,
            } => {
                let [x, array] = args.as_slice() else {
                    return Err(SqlError::internal("arguments of ANY"));
                };
                let array = array.eval_ref(row)?;
                let Value::Array(array) = &*array else {
                    return Ok(None);
                };
                // What decides: one that holds for ANY, one that does not
                // for ALL.
                let decides = matches!(func, Func::Any(_));
                let x = x.eval_ref(row)?;
                let mut unknown = false;
                for v in &array.items {
                    if x.is_null() || v.is_null() {
                        unknown = true;
                    } else if op.compares(&x, v)? == decides {
                        return Ok(Some(decides));
                    }
                }
                (!unknown).then_some(!decides)
            }
            Expr::And(l, r) => match l.truth(row)? {
                Some(false) => Some(false),
                lv => match (lv, r.truth(row)?) {
                    (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                },
            },
            Expr::Or(l, r) => match l.truth(row)? {
                Some(true) => Some(true),
                lv => match (lv, r.truth(row)?) {
                    (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                },
            },
            Expr::Not(a) => a.truth(row)?.map(|b| !b),
            Expr::IsNull { arg, negated } => Some(arg.eval_ref(row)?.is_null() != *negated),
            Expr::Like {
                arg,
                pattern,
                negated,
                case_insensitive,
            } => {
                let (s, p) = (arg.eval_ref(row)?, pattern.eval_ref(row)?);
                match (&*s, &*p) {
                    // The padding of a CHAR value counts here.
                    (Value::Text(s) | Value::Bpchar(s), Value::Text(p)) => {
                        let found = if *case_insensitive {
                            like(&s.to_ascii_lowercase(), &p.to_ascii_lowercase())
                        } else {
                            like(s, p)
                        };
                        Some(found != *negated)
                    }
                    _ => None,
                }
            }
            Expr::Regex {
                arg,
                pattern,
                negated,
                case_insensitive,
                compiled,
            } => {
                let (s, p) = (arg.eval_ref(row)?, pattern.eval_ref(row)?);
                match (&*s, &*p) {
                    (Value::Text(s) | Value::Bpchar(s), Value::Text(p)) => {
                        let found = match compiled {
                            Some(r) => r.is_match(s),
                            None => Regex::new(p, *case_insensitive)?.is_match(s),
                        };
                        Some(found != *negated)
                    }
                    _ => None,
                }
            }
            Expr::InList { arg, list, negated } => {
                let a = arg.eval_ref(row)?;
                if a.is_null() {
                    return Ok(None);
                }
                let mut saw_null = false;
                for e in list {
                    let v = e.eval_ref(row)?;
                    if v.is_null() {
                        saw_null = true;
                    } else if compare(&a, &v) == Some(Ordering::Equal) {
                        return Ok(Some(!negated));
                    }
                }
                if saw_null { None } else { Some(*negated) }
            }
            e => match &*e.eval_ref(row)? {
                Value::Bool(b) => Some(*b),
                _ => None,
            },
        })
    }

    pub fn eval(&self, row: &[Value]) -> Result<Value> {
        Ok(match self {
            Expr::Const(v) => v.clone(),
            Expr::Param(_) | Expr::TxnStart | Expr::OuterParam(_) => {
                return Err(SqlError::internal("unbound parameter"));
            }
            Expr::Sequence(c) => c.eval(row)?,
            Expr::Session(c) => c.eval(row)?,
            Expr::SubPlan(sp) => match (&sp.kind, &sp.result) {
                (_, Some(SubResult::PerRow(c))) => return super::exec::eval_correlated(sp, c, row),
                (SubKind::Scalar | SubKind::Exists | SubKind::Array, Some(SubResult::Value(v))) => {
                    v.clone()
                }
                (SubKind::In(arg), Some(SubResult::Set { keys, has_null })) => {
                    if keys.is_empty() && !has_null {
                        // Without evaluating the operand, as before.
                        return Ok(Value::Bool(false));
                    }
                    in_set(&arg.eval(row)?, keys, *has_null)
                }
                _ => return Err(SqlError::internal("subquery not run")),
            },
            Expr::Column(i) => column(row, *i)?.clone(),
            Expr::Neg(a) => match a.eval(row)? {
                Value::Null => Value::Null,
                Value::Int2(x) => Value::Int2(x.checked_neg().ok_or_else(|| overflow("smallint"))?),
                Value::Int4(x) => Value::Int4(x.checked_neg().ok_or_else(|| overflow("integer"))?),
                Value::Int8(x) => Value::Int8(x.checked_neg().ok_or_else(|| overflow("bigint"))?),
                Value::Float8(x) => Value::Float8(-x),
                Value::Numeric(n) => Value::Numeric(n.neg()),
                _ => return Err(SqlError::internal("negation of a non-number")),
            },
            Expr::Binary { op, .. } if op.is_comparison() => bool_value(self.truth(row)?),
            Expr::Func {
                func: Func::Any(_) | Func::All(_),
                ..
            } => bool_value(self.truth(row)?),
            Expr::Binary {
                op: BinOp::Concat,
                l,
                r,
            } => match (l.eval(row)?, r.eval(row)?) {
                (Value::Null, _) | (_, Value::Null) => Value::Null,
                (Value::Text(mut x), Value::Text(y)) => {
                    x.push_str(&y);
                    Value::Text(x)
                }
                (Value::Bytea(mut x), Value::Bytea(y)) => {
                    x.extend_from_slice(&y);
                    Value::Bytea(x)
                }
                _ => return Err(SqlError::internal("|| on non-text")),
            },
            Expr::Binary { op, l, r } => {
                let a = l.eval_ref(row)?;
                let b = r.eval_ref(row)?;
                if a.is_null() || b.is_null() {
                    return Ok(Value::Null);
                }
                arith(*op, &a, &b)?
            }
            Expr::And(..)
            | Expr::Or(..)
            | Expr::Not(_)
            | Expr::IsNull { .. }
            | Expr::Like { .. }
            | Expr::Regex { .. }
            | Expr::InList { .. } => bool_value(self.truth(row)?),
            Expr::Cast { arg, to, mode } => cast(arg.eval(row)?, *to, *mode)?,
            Expr::Lookup { arg, from } => match *arg.eval_ref(row)? {
                Value::Null => Value::Null,
                Value::Int8(oid) => from.get(oid),
                Value::Text(ref name) => from.get_named(name)?,
                _ => return Err(SqlError::internal("lookup of a value that is not an oid")),
            },
            Expr::Case { whens, otherwise } => {
                for (cond, val) in whens {
                    if cond.holds(row)? {
                        return val.eval(row);
                    }
                }
                match otherwise {
                    Some(e) => e.eval(row)?,
                    None => Value::Null,
                }
            }
            Expr::Coalesce(args) => {
                for e in args {
                    let v = e.eval(row)?;
                    if !v.is_null() {
                        return Ok(v);
                    }
                }
                Value::Null
            }
            Expr::Func { func, args } => {
                let vals = args
                    .iter()
                    .map(|a| a.eval(row))
                    .collect::<Result<Vec<_>>>()?;
                if func.strict() && vals.iter().any(Value::is_null) {
                    return Ok(Value::Null);
                }
                match (func, vals.as_slice()) {
                    (Func::Abs, [Value::Int2(x)]) => {
                        Value::Int2(x.checked_abs().ok_or_else(|| overflow("smallint"))?)
                    }
                    (Func::Abs, [Value::Int4(x)]) => {
                        Value::Int4(x.checked_abs().ok_or_else(|| overflow("integer"))?)
                    }
                    (Func::Abs, [Value::Int8(x)]) => {
                        Value::Int8(x.checked_abs().ok_or_else(|| overflow("bigint"))?)
                    }
                    (Func::Abs, [Value::Float8(x)]) => Value::Float8(x.abs()),
                    (Func::Abs, [Value::Numeric(n)]) => Value::Numeric(n.abs()),
                    (Func::RoundFloat, [Value::Float8(x)]) => Value::Float8(x.round_ties_even()),
                    (Func::TruncFloat, [Value::Float8(x)]) => Value::Float8(x.trunc()),
                    (Func::Round, [Value::Numeric(n)]) => Value::Numeric(n.round(0)?),
                    (Func::Round, [Value::Numeric(n), Value::Int4(s)]) => {
                        Value::Numeric(n.round(*s)?)
                    }
                    (Func::Trunc, [Value::Numeric(n)]) => Value::Numeric(n.trunc(0)?),
                    (Func::Trunc, [Value::Numeric(n), Value::Int4(s)]) => {
                        Value::Numeric(n.trunc(*s)?)
                    }
                    (Func::Length, [Value::Bytea(b)]) => Value::Int4(b.len() as i32),
                    (Func::Length, [Value::Text(s)]) => Value::Int4(s.chars().count() as i32),
                    (Func::Lower, [Value::Text(s)]) => Value::Text(s.to_ascii_lowercase()),
                    (Func::Upper, [Value::Text(s)]) => Value::Text(s.to_ascii_uppercase()),
                    _ => super::funcs::call(*func, &vals)?,
                }
            }
        })
    }

    /// Whether the expression reads no input columns and has one value.
    pub fn is_constant(&self) -> bool {
        let mut cols = false;
        self.walk(&mut |e| cols |= matches!(e, Expr::Column(_)));
        !cols && !self.is_volatile()
    }

    /// Whether evaluating the expression again gives another result.
    pub fn is_volatile(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| {
            found |= matches!(
                e,
                Expr::Sequence(_)
                    | Expr::Session(_)
                    | Expr::Func {
                        func: Func::GenRandomUuid,
                        ..
                    }
            )
        });
        found
    }

    /// Calls `f` on this expression and every subexpression.
    pub fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Const(_)
            | Expr::Column(_)
            | Expr::Param(_)
            | Expr::TxnStart
            | Expr::OuterParam(_) => {}
            Expr::Neg(a) | Expr::Not(a) => a.walk(f),
            Expr::IsNull { arg, .. } | Expr::Cast { arg, .. } | Expr::Lookup { arg, .. } => {
                arg.walk(f)
            }
            Expr::Binary { l, r, .. } | Expr::And(l, r) | Expr::Or(l, r) => {
                l.walk(f);
                r.walk(f);
            }
            Expr::Case { whens, otherwise } => {
                for (c, v) in whens {
                    c.walk(f);
                    v.walk(f);
                }
                if let Some(o) = otherwise {
                    o.walk(f);
                }
            }
            Expr::Like { arg, pattern, .. } | Expr::Regex { arg, pattern, .. } => {
                arg.walk(f);
                pattern.walk(f);
            }
            Expr::InList { arg, list, .. } => {
                arg.walk(f);
                for e in list {
                    e.walk(f);
                }
            }
            Expr::Coalesce(args) | Expr::Func { args, .. } => {
                for e in args {
                    e.walk(f);
                }
            }
            Expr::Sequence(c) => c.args.iter().for_each(|e| e.walk(f)),
            Expr::Session(c) => c.args.iter().for_each(|e| e.walk(f)),
            // The subquery's own plan reads its own rows, not this one's;
            // its parameters read this row.
            Expr::SubPlan(sp) => {
                if let SubKind::In(arg) = &sp.kind {
                    arg.walk(f);
                }
                for p in &sp.params {
                    p.walk(f);
                }
            }
        }
    }

    /// Calls `f` on each direct subexpression (not those inside a
    /// subquery's plan), stopping at the first error. Allocates nothing:
    /// it runs for every node of a prepared plan at every execution.
    pub(super) fn try_for_each_child_mut(
        &mut self,
        f: &mut dyn FnMut(&mut Expr) -> Result<()>,
    ) -> Result<()> {
        match self {
            Expr::Const(_)
            | Expr::Column(_)
            | Expr::Param(_)
            | Expr::TxnStart
            | Expr::OuterParam(_) => Ok(()),
            Expr::Neg(a) | Expr::Not(a) => f(a),
            Expr::IsNull { arg, .. } | Expr::Cast { arg, .. } | Expr::Lookup { arg, .. } => f(arg),
            Expr::Binary { l, r, .. } | Expr::And(l, r) | Expr::Or(l, r) => {
                f(l)?;
                f(r)
            }
            Expr::Case { whens, otherwise } => {
                for (c, t) in whens {
                    f(c)?;
                    f(t)?;
                }
                match otherwise {
                    Some(o) => f(o),
                    None => Ok(()),
                }
            }
            Expr::Like { arg, pattern, .. } | Expr::Regex { arg, pattern, .. } => {
                f(arg)?;
                f(pattern)
            }
            Expr::InList { arg, list, .. } => {
                f(arg)?;
                list.iter_mut().try_for_each(f)
            }
            Expr::Coalesce(args) | Expr::Func { args, .. } => args.iter_mut().try_for_each(f),
            Expr::Sequence(c) => c.args.iter_mut().try_for_each(f),
            Expr::Session(c) => c.args.iter_mut().try_for_each(f),
            Expr::SubPlan(sp) => {
                let sp = &mut **sp;
                if let SubKind::In(arg) = &mut sp.kind {
                    f(arg)?;
                }
                sp.params.iter_mut().try_for_each(f)
            }
        }
    }

    /// Replaces the outer parameters with `values` (a cast of one is
    /// applied to its value, so the planner sees `column = constant`), in
    /// this expression and in the parameters of its subqueries, not in
    /// their plans (whose outer parameters are their own).
    pub fn bind_outer(&mut self, values: &[Value]) -> Result<()> {
        match self {
            Expr::OuterParam(i) => {
                let v = values
                    .get(*i)
                    .cloned()
                    .ok_or_else(|| SqlError::internal("outer parameter out of range"))?;
                *self = Expr::Const(v);
            }
            Expr::Cast { arg, to, mode } if matches!(**arg, Expr::OuterParam(_)) => {
                arg.bind_outer(values)?;
                if let Expr::Const(v) = &**arg {
                    *self = Expr::Const(cast(v.clone(), *to, *mode)?);
                }
            }
            e => e.try_for_each_child_mut(&mut |c| c.bind_outer(values))?,
        }
        Ok(())
    }

    /// Calls `f` on every subquery of this expression (outermost first;
    /// not those nested in a subquery's plan).
    pub fn for_each_subplan(
        &mut self,
        f: &mut dyn FnMut(&mut SubPlan) -> Result<()>,
    ) -> Result<()> {
        if let Expr::SubPlan(sp) = self {
            f(sp)?;
        }
        self.try_for_each_child_mut(&mut |c| c.for_each_subplan(f))
    }

    /// Rewrites column references with `f` (e.g. to shift them when the
    /// input row layout changes).
    pub fn map_columns(&self, f: &dyn Fn(usize) -> usize) -> Expr {
        match self {
            Expr::Column(i) => Expr::Column(f(*i)),
            e => e
                .rebuild(&mut |c| Ok(c.map_columns(f)))
                .unwrap_or_else(|_| e.clone()),
        }
    }

    /// The same node with each direct child replaced by `f(child)`.
    pub fn rebuild(&self, f: &mut dyn FnMut(&Expr) -> Result<Expr>) -> Result<Expr> {
        let mut b = |e: &Expr| -> Result<Box<Expr>> { Ok(Box::new(f(e)?)) };
        Ok(match self {
            Expr::Const(_)
            | Expr::Column(_)
            | Expr::Param(_)
            | Expr::TxnStart
            | Expr::OuterParam(_) => self.clone(),
            Expr::Neg(a) => Expr::Neg(b(a)?),
            Expr::Not(a) => Expr::Not(b(a)?),
            Expr::IsNull { arg, negated } => Expr::IsNull {
                arg: b(arg)?,
                negated: *negated,
            },
            Expr::Cast { arg, to, mode } => Expr::Cast {
                arg: b(arg)?,
                to: *to,
                mode: *mode,
            },
            Expr::Lookup { arg, from } => Expr::Lookup {
                arg: b(arg)?,
                from: from.clone(),
            },
            Expr::Binary { op, l, r } => Expr::Binary {
                op: *op,
                l: b(l)?,
                r: b(r)?,
            },
            Expr::And(l, r) => Expr::And(b(l)?, b(r)?),
            Expr::Or(l, r) => Expr::Or(b(l)?, b(r)?),
            Expr::Case { whens, otherwise } => Expr::Case {
                whens: whens
                    .iter()
                    .map(|(c, v)| Ok((*b(c)?, *b(v)?)))
                    .collect::<Result<_>>()?,
                otherwise: match otherwise {
                    Some(o) => Some(b(o)?),
                    None => None,
                },
            },
            Expr::Like {
                arg,
                pattern,
                negated,
                case_insensitive,
            } => Expr::Like {
                arg: b(arg)?,
                pattern: b(pattern)?,
                negated: *negated,
                case_insensitive: *case_insensitive,
            },
            Expr::Regex {
                arg,
                pattern,
                negated,
                case_insensitive,
                compiled,
            } => Expr::Regex {
                arg: b(arg)?,
                pattern: b(pattern)?,
                negated: *negated,
                case_insensitive: *case_insensitive,
                // Rewriting changes no constant.
                compiled: compiled.clone(),
            },
            Expr::InList { arg, list, negated } => Expr::InList {
                arg: b(arg)?,
                list: list.iter().map(|e| Ok(*b(e)?)).collect::<Result<_>>()?,
                negated: *negated,
            },
            Expr::Coalesce(args) => {
                Expr::Coalesce(args.iter().map(|e| Ok(*b(e)?)).collect::<Result<_>>()?)
            }
            Expr::Func { func, args } => Expr::Func {
                func: *func,
                args: args.iter().map(|e| Ok(*b(e)?)).collect::<Result<_>>()?,
            },
            Expr::Sequence(c) => {
                let mut c = c.clone();
                c.args = c.args.iter().map(|e| Ok(*b(e)?)).collect::<Result<_>>()?;
                Expr::Sequence(c)
            }
            Expr::Session(c) => {
                let mut c = c.clone();
                c.args = c.args.iter().map(|e| Ok(*b(e)?)).collect::<Result<_>>()?;
                Expr::Session(c)
            }
            Expr::SubPlan(sp) => {
                let mut sp = sp.clone();
                if let SubKind::In(arg) = &sp.kind {
                    sp.kind = SubKind::In(b(arg)?);
                }
                sp.params = sp
                    .params
                    .iter()
                    .map(|e| Ok(*b(e)?))
                    .collect::<Result<_>>()?;
                Expr::SubPlan(sp)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(v: Value) -> Box<Expr> {
        Box::new(Expr::Const(v))
    }

    fn bin(op: BinOp, a: Value, b: Value) -> Result<Value> {
        Expr::Binary {
            op,
            l: c(a),
            r: c(b),
        }
        .eval(&[])
    }

    #[test]
    fn integer_arithmetic_and_errors() {
        use Value::*;
        assert_eq!(bin(BinOp::Div, Int4(7), Int4(2)).unwrap(), Int4(3));
        assert_eq!(bin(BinOp::Div, Int4(-7), Int4(2)).unwrap(), Int4(-3));
        assert_eq!(bin(BinOp::Mod, Int4(-7), Int4(2)).unwrap(), Int4(-1));
        assert_eq!(bin(BinOp::Mod, Int4(i32::MIN), Int4(-1)).unwrap(), Int4(0));
        let e = bin(BinOp::Add, Int4(i32::MAX), Int4(1)).unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (code::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
        );
        assert_eq!(
            bin(BinOp::Div, Int4(i32::MIN), Int4(-1)).unwrap_err().code,
            code::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            bin(BinOp::Mul, Int8(i64::MAX), Int8(2))
                .unwrap_err()
                .message,
            "bigint out of range"
        );
        let e = bin(BinOp::Div, Int8(1), Int8(0)).unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (code::DIVISION_BY_ZERO, "division by zero")
        );
        assert_eq!(bin(BinOp::Add, Null, Int4(1)).unwrap(), Null);
        let neg = Expr::Neg(c(Int4(i32::MIN))).eval(&[]);
        assert!(neg.is_err());
    }

    #[test]
    fn float_arithmetic() {
        use Value::*;
        assert_eq!(
            bin(BinOp::Div, Float8(1.0), Float8(4.0)).unwrap(),
            Float8(0.25)
        );
        assert_eq!(
            bin(BinOp::Div, Float8(1.0), Float8(0.0)).unwrap_err().code,
            code::DIVISION_BY_ZERO
        );
        assert_eq!(
            bin(BinOp::Mul, Float8(1e300), Float8(1e300))
                .unwrap_err()
                .message,
            "value out of range: overflow"
        );
        assert_eq!(
            bin(BinOp::Mul, Float8(1e-300), Float8(1e-300))
                .unwrap_err()
                .message,
            "value out of range: underflow"
        );
        assert_eq!(
            bin(BinOp::Add, Float8(f64::INFINITY), Float8(1.0)).unwrap(),
            Float8(f64::INFINITY)
        );
        assert_eq!(
            bin(BinOp::Eq, Float8(f64::NAN), Float8(f64::NAN)).unwrap(),
            Bool(true)
        );
        assert_eq!(
            bin(BinOp::Gt, Float8(f64::NAN), Float8(f64::INFINITY)).unwrap(),
            Bool(true)
        );
        assert_eq!(
            bin(BinOp::Eq, Float8(0.0), Float8(-0.0)).unwrap(),
            Bool(true)
        );
    }

    #[test]
    fn three_valued_logic() {
        use Value::*;
        let and = |a, b| Expr::And(c(a), c(b)).eval(&[]).unwrap();
        let or = |a, b| Expr::Or(c(a), c(b)).eval(&[]).unwrap();
        assert_eq!(and(Null, Bool(false)), Bool(false));
        assert_eq!(and(Null, Bool(true)), Null);
        assert_eq!(and(Bool(true), Bool(true)), Bool(true));
        assert_eq!(or(Null, Bool(true)), Bool(true));
        assert_eq!(or(Null, Bool(false)), Null);
        assert_eq!(Expr::Not(c(Null)).eval(&[]).unwrap(), Null);
        // Short circuit: the right side is not evaluated.
        let boom = Expr::Binary {
            op: BinOp::Eq,
            l: Box::new(Expr::Binary {
                op: BinOp::Div,
                l: c(Int4(1)),
                r: c(Int4(0)),
            }),
            r: c(Int4(1)),
        };
        assert_eq!(
            Expr::And(c(Bool(false)), Box::new(boom.clone()))
                .eval(&[])
                .unwrap(),
            Bool(false)
        );
        assert!(Expr::And(c(Bool(true)), Box::new(boom)).eval(&[]).is_err());
        let inl = |a, list: Vec<Value>| {
            Expr::InList {
                arg: c(a),
                list: list.into_iter().map(Expr::Const).collect(),
                negated: false,
            }
            .eval(&[])
            .unwrap()
        };
        assert_eq!(inl(Int4(1), vec![Int4(2), Int4(1)]), Bool(true));
        assert_eq!(inl(Int4(1), vec![Int4(2), Null]), Null);
        assert_eq!(inl(Int4(1), vec![Int4(2)]), Bool(false));
        assert_eq!(inl(Null, vec![Int4(2)]), Null);
    }

    #[test]
    fn casts() {
        use Value::*;
        let x = |v, t| cast(v, t, CastMode::Explicit);
        assert_eq!(x(Float8(2.5), DataType::Int4).unwrap(), Int4(2));
        assert_eq!(x(Float8(3.5), DataType::Int4).unwrap(), Int4(4));
        assert_eq!(x(Float8(-2.5), DataType::Int8).unwrap(), Int8(-2));
        assert!(x(Float8(3e9), DataType::Int4).is_err());
        assert!(x(Int8(1 << 40), DataType::Int4).is_err());
        assert_eq!(x(Text(" 12 ".into()), DataType::Int4).unwrap(), Int4(12));
        assert_eq!(x(Float8(0.1), DataType::Text).unwrap(), Text("0.1".into()));
        assert_eq!(x(Bool(true), DataType::Text).unwrap(), Text("true".into()));
        assert_eq!(
            x(Text("abcdef".into()), DataType::Varchar(Some(3))).unwrap(),
            Text("abc".into())
        );
        let a = cast(
            Text("abcdef".into()),
            DataType::Varchar(Some(3)),
            CastMode::Assignment,
        );
        assert_eq!(a.unwrap_err().code, code::STRING_DATA_RIGHT_TRUNCATION);
        let a = cast(
            Text("ab   ".into()),
            DataType::Varchar(Some(3)),
            CastMode::Assignment,
        );
        assert_eq!(a.unwrap(), Text("ab ".into()));
        assert_eq!(x(Null, DataType::Int4).unwrap(), Null);
    }

    #[test]
    fn like_patterns() {
        let l = like;
        assert!(l("hello", "h%o"));
        assert!(l("hello", "_ello"));
        assert!(!l("hello", "_llo"));
        assert!(l("", "%"));
        assert!(l("a%b", "a\\%b"));
        assert!(!l("axb", "a\\%b"));
        assert!(l("한글", "_글"));
        assert!(!l("한글", "__글"));
        assert!(l("a\\", "a\\"));
        assert!(!l("ab", "a\\"));
        // Would take forever trying every place for every `%`.
        assert!(!l(&"a".repeat(5000), &format!("{}b", "%a".repeat(30))));
    }

    /// The definition of LIKE, character by character.
    fn like_by_definition(s: &[char], p: &[char]) -> bool {
        let Some((&c, rest)) = p.split_first() else {
            return s.is_empty();
        };
        match c {
            '%' => (0..=s.len()).any(|i| like_by_definition(&s[i..], rest)),
            '_' => !s.is_empty() && like_by_definition(&s[1..], rest),
            '\\' => match rest.split_first() {
                Some((&e, rest2)) => s.first() == Some(&e) && like_by_definition(&s[1..], rest2),
                None => s == ['\\'],
            },
            _ => s.first() == Some(&c) && like_by_definition(&s[1..], rest),
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]
        #[test]
        fn like_follows_its_definition(s in "[ab한\u{e9}😀\\\\%_]{0,8}", p in "[ab한\u{e9}😀\\\\%_%]{0,7}") {
            let sc: Vec<char> = s.chars().collect();
            let pc: Vec<char> = p.chars().collect();
            proptest::prop_assert_eq!(like(&s, &p), like_by_definition(&sc, &pc), "{:?} LIKE {:?}", s, p);
        }
    }

    #[test]
    fn borrowed_and_owned_evaluation_agree() {
        let row = [Value::Text("x".into()), Value::Null, Value::Int4(3)];
        let text = Expr::Cast {
            arg: Box::new(Expr::Column(0)),
            to: DataType::Text,
            mode: CastMode::Explicit,
        };
        assert!(matches!(
            text.eval_ref(&row),
            Ok(Cow::Borrowed(Value::Text(_)))
        ));
        assert_eq!(text.eval(&row).unwrap(), Value::Text("x".into()));
        for e in [
            Expr::Column(1),
            Expr::Column(2),
            Expr::Neg(Box::new(Expr::Column(2))),
        ] {
            assert_eq!(*e.eval_ref(&row).unwrap(), e.eval(&row).unwrap());
        }
        assert!(Expr::Column(3).eval_ref(&row).is_err());
    }
}
