//! Built-in string, math and date functions: their signatures and
//! evaluation (PostgreSQL semantics; case mapping is ASCII, as with the C
//! locale). Functions with special typing (abs, round, coalesce, ...) are
//! bound in the binder.

use super::arrays;
use super::datum::{
    EPOCH_2000_DAYS, USECS_PER_DAY, civil_from_days, days_from_civil, escape, format_value,
    from_local, hex, parse_escaped, parse_hex, to_local, unix_seconds, unknown_zone,
};
use super::error::{Result, SqlError, code};
use super::expr::{Func, compare, float_result};
use super::pgcatalog;
use super::to_char;
use crate::types::zone::{self, Zone};
use crate::types::{DataType, Elem, Numeric, TimestampMicros, Value};

/// One overload: argument types, result type.
pub struct Sig {
    name: &'static str,
    pub args: &'static [DataType],
    pub ret: DataType,
    pub func: Func,
}

const T: DataType = DataType::Text;
const I2: DataType = DataType::Int2;
const I4: DataType = DataType::Int4;
const I8: DataType = DataType::Int8;
const F8: DataType = DataType::Float8;
const NUM: DataType = DataType::Numeric(None);
const D: DataType = DataType::Date;
const TS: DataType = DataType::Timestamp;
const B: DataType = DataType::Bytea;
const C: DataType = DataType::Char(None);
const TZ: DataType = DataType::TimestampTz;
const TA: DataType = DataType::Array(Elem::TEXT);
const BOOL: DataType = DataType::Bool;
const J: DataType = DataType::Json;
const JB: DataType = DataType::Jsonb;

const fn sig(name: &'static str, args: &'static [DataType], ret: DataType, func: Func) -> Sig {
    Sig {
        name,
        args,
        ret,
        func,
    }
}

/// Overloads with the same number of arguments are tried in this order:
/// float8 first, PostgreSQL's preferred numeric type.
const SIGS: &[Sig] = &[
    sig("replace", &[T, T, T], T, Func::Replace),
    sig("left", &[T, I4], T, Func::Left),
    sig("right", &[T, I4], T, Func::Right),
    sig("substring", &[T, I4], T, Func::Substring),
    sig("substring", &[T, I4, I4], T, Func::Substring),
    sig("substr", &[T, I4], T, Func::Substring),
    sig("substr", &[T, I4, I4], T, Func::Substring),
    // position(sub IN s) is bound as strpos(s, sub).
    sig("strpos", &[T, T], I4, Func::Strpos),
    sig("btrim", &[T], T, Func::Btrim),
    sig("btrim", &[T, T], T, Func::Btrim),
    sig("ltrim", &[T], T, Func::Ltrim),
    sig("ltrim", &[T, T], T, Func::Ltrim),
    sig("rtrim", &[T], T, Func::Rtrim),
    sig("rtrim", &[T, T], T, Func::Rtrim),
    sig("lpad", &[T, I4], T, Func::Lpad),
    sig("lpad", &[T, I4, T], T, Func::Lpad),
    sig("rpad", &[T, I4], T, Func::Rpad),
    sig("rpad", &[T, I4, T], T, Func::Rpad),
    sig("repeat", &[T, I4], T, Func::Repeat),
    sig("reverse", &[T], T, Func::Reverse),
    sig("split_part", &[T, T, I4], T, Func::SplitPart),
    sig("initcap", &[T], T, Func::Initcap),
    sig("starts_with", &[T, T], DataType::Bool, Func::StartsWith),
    sig("ascii", &[T], I4, Func::Ascii),
    sig("chr", &[I4], T, Func::Chr),
    sig("char_length", &[T], I4, Func::Length),
    sig("character_length", &[T], I4, Func::Length),
    sig("octet_length", &[T], I4, Func::OctetLength),
    sig("octet_length", &[B], I4, Func::OctetLength),
    sig("octet_length", &[C], I4, Func::OctetLength),
    sig("substring", &[B, I4], B, Func::Substring),
    sig("substring", &[B, I4, I4], B, Func::Substring),
    sig("substr", &[B, I4], B, Func::Substring),
    sig("substr", &[B, I4, I4], B, Func::Substring),
    sig("encode", &[B, T], T, Func::Encode),
    sig("decode", &[T, T], B, Func::Decode),
    sig("gen_random_uuid", &[], DataType::Uuid, Func::GenRandomUuid),
    sig("string_to_array", &[T, T], TA, Func::StringToArray),
    sig("string_to_array", &[T, T, T], TA, Func::StringToArray),
    sig("jsonb_typeof", &[JB], T, Func::JsonTypeof),
    sig("json_typeof", &[J], T, Func::JsonTypeof),
    sig("jsonb_array_length", &[JB], I4, Func::JsonArrayLength),
    sig("json_array_length", &[J], I4, Func::JsonArrayLength),
    sig("jsonb_set", &[JB, TA, JB], JB, Func::JsonbSet),
    sig("jsonb_set", &[JB, TA, JB, BOOL], JB, Func::JsonbSet),
    sig("jsonb_insert", &[JB, TA, JB], JB, Func::JsonbInsert),
    sig("jsonb_insert", &[JB, TA, JB, BOOL], JB, Func::JsonbInsert),
    sig("jsonb_strip_nulls", &[JB], JB, Func::JsonStripNulls),
    sig("json_strip_nulls", &[J], J, Func::JsonStripNulls),
    sig("jsonb_pretty", &[JB], T, Func::JsonbPretty),
    sig("json_object", &[TA], J, Func::JsonObject),
    sig("json_object", &[TA, TA], J, Func::JsonObject),
    sig("quote_ident", &[T], T, Func::QuoteIdent),
    sig("pg_size_pretty", &[I8], T, Func::SizePretty),
    sig("format_type", &[I8, I4], T, Func::FormatType),
    sig("floor", &[F8], F8, Func::Floor),
    sig("floor", &[NUM], NUM, Func::Floor),
    sig("ceil", &[F8], F8, Func::Ceil),
    sig("ceil", &[NUM], NUM, Func::Ceil),
    sig("ceiling", &[F8], F8, Func::Ceil),
    sig("ceiling", &[NUM], NUM, Func::Ceil),
    sig("sign", &[F8], F8, Func::Sign),
    sig("sign", &[NUM], NUM, Func::Sign),
    sig("mod", &[I4, I4], I4, Func::Mod),
    sig("mod", &[I8, I8], I8, Func::Mod),
    sig("mod", &[NUM, NUM], NUM, Func::Mod),
    sig("mod", &[I2, I2], I2, Func::Mod),
    sig("sqrt", &[F8], F8, Func::Sqrt),
    sig("power", &[F8, F8], F8, Func::Power),
    sig("pow", &[F8, F8], F8, Func::Power),
    sig("exp", &[F8], F8, Func::Exp),
    sig("ln", &[F8], F8, Func::Ln),
    sig("log", &[F8], F8, Func::Log10),
    // timestamptz is the preferred type of the others.
    sig("to_char", &[TZ, T], T, Func::ToChar),
    sig("to_char", &[TS, T], T, Func::ToChar),
    sig("to_char", &[NUM, T], T, Func::ToChar),
    sig("to_char", &[F8, T], T, Func::ToChar),
    sig("date_trunc", &[T, TZ], TZ, Func::DateTrunc),
    sig("date_trunc", &[T, TS], TS, Func::DateTrunc),
    sig("date_trunc", &[T, TZ, T], TZ, Func::DateTrunc),
    sig("timezone", &[T, TZ], TS, Func::AtTimeZone),
    sig("timezone", &[T, TS], TZ, Func::AtTimeZone),
    sig("date_part", &[T, TS], F8, Func::DatePart),
    sig("date_part", &[T, TZ], F8, Func::DatePart),
    sig("extract", &[T, TS], NUM, Func::Extract),
    sig("extract", &[T, TZ], NUM, Func::Extract),
    sig("extract", &[T, D], NUM, Func::Extract),
];

fn same(a: DataType, b: DataType) -> bool {
    let text = |t| matches!(t, DataType::Text | DataType::Varchar(_));
    a == b
        || (text(a) && text(b))
        || matches!(
            (a, b),
            (DataType::Numeric(_), DataType::Numeric(_)) | (DataType::Char(_), DataType::Char(_))
        )
}

fn widens(from: DataType, to: DataType) -> bool {
    let rank = |t| match t {
        DataType::Int2 => Some(0),
        DataType::Int4 => Some(1),
        DataType::Int8 => Some(2),
        DataType::Numeric(_) => Some(3),
        DataType::Float8 => Some(4),
        _ => None,
    };
    let date = |t| match t {
        DataType::Date => Some(1),
        DataType::Timestamp => Some(2),
        DataType::TimestampTz => Some(3),
        _ => None,
    };
    matches!((from, to), (DataType::Char(_), DataType::Text))
        || matches!((rank(from), rank(to)), (Some(a), Some(b)) if a < b)
        || matches!((date(from), date(to)), (Some(a), Some(b)) if a < b)
}

/// The overload of `name` for arguments of types `args` (`None`: an
/// untyped literal): the one with the most exact matches among those every
/// argument converts to implicitly.
pub fn resolve(name: &str, args: &[Option<DataType>]) -> Option<&'static Sig> {
    let mut best: Option<(usize, &Sig)> = None;
    for s in SIGS {
        if s.name != name || s.args.len() != args.len() {
            continue;
        }
        let fits = |(a, p): (&Option<DataType>, &DataType)| match a {
            None => true,
            Some(t) => same(*t, *p) || widens(*t, *p),
        };
        if !args.iter().zip(s.args).all(fits) {
            continue;
        }
        let exact = args
            .iter()
            .zip(s.args)
            .filter(|(a, p)| a.is_some_and(|t| same(t, **p)))
            .count();
        if best.is_none_or(|(n, _)| exact > n) {
            best = Some((exact, s));
        }
    }
    best.map(|(_, s)| s)
}

impl Func {
    /// The function's name in SQL.
    pub fn name(self) -> &'static str {
        match self {
            Func::Abs => "abs",
            Func::RoundFloat | Func::Round => "round",
            Func::TruncFloat | Func::Trunc => "trunc",
            Func::Length => "length",
            Func::Lower => "lower",
            Func::Upper => "upper",
            Func::Greatest => "GREATEST",
            Func::Least => "LEAST",
            Func::Concat => "concat",
            Func::ConcatWs => "concat_ws",
            Func::Any(_) => "ANY",
            Func::All(_) => "ALL",
            Func::ArrayItem => "array_item",
            Func::ArraySlice => "array_slice",
            Func::ArrayOf => "ARRAY",
            Func::ArrayCat => "array_cat",
            Func::ArrayAppend => "array_append",
            Func::ArrayPrepend => "array_prepend",
            Func::ArrayRemove => "array_remove",
            Func::ArrayReplace => "array_replace",
            Func::ArrayPosition => "array_position",
            Func::ArrayPositions => "array_positions",
            Func::ArrayFill => "array_fill",
            Func::ArrayReverse => "array_reverse",
            Func::ArraySort => "array_sort",
            Func::TrimArray => "trim_array",
            Func::Cardinality => "cardinality",
            Func::ArrayNdims => "array_ndims",
            Func::ArrayDims => "array_dims",
            Func::ArrayContains => "arraycontains",
            Func::ArrayOverlap => "arrayoverlap",
            Func::ArrayToString => "array_to_string",
            Func::ArrayLength => "array_length",
            Func::ArrayLower => "array_lower",
            Func::ArrayUpper => "array_upper",
            Func::JsonGet => "json_object_field",
            Func::JsonGetText => "json_object_field_text",
            Func::JsonPath => "json_extract_path",
            Func::JsonPathText => "json_extract_path_text",
            Func::JsonContains => "jsonb_contains",
            Func::JsonExists => "jsonb_exists",
            Func::JsonExistsAny => "jsonb_exists_any",
            Func::JsonExistsAll => "jsonb_exists_all",
            Func::JsonConcat => "jsonb_concat",
            Func::JsonDelete => "jsonb_delete",
            Func::JsonDeletePath => "jsonb_delete_path",
            Func::ToJson => "to_json",
            Func::JsonBuildObject => "json_build_object",
            Func::JsonBuildArray => "json_build_array",
            Func::JsonRow => "row_to_json",
            f => SIGS.iter().find(|s| s.func == f).map_or("?", |s| s.name),
        }
    }

    /// Whether a NULL argument makes the result NULL without a call.
    pub fn strict(self) -> bool {
        !matches!(
            self,
            Func::Greatest
                | Func::Least
                | Func::Concat
                | Func::ConcatWs
                | Func::ArrayCat
                | Func::ArrayOf
                | Func::ArrayToString
                | Func::ArrayAppend
                | Func::ArrayPrepend
                | Func::ArrayRemove
                | Func::ArrayReplace
                | Func::ArrayPosition
                | Func::ArrayPositions
                | Func::ArrayFill
                | Func::StringToArray
                | Func::FormatType
                | Func::JsonBuildObject
                | Func::JsonBuildArray
                | Func::JsonRow
        )
    }
}

fn error(code: &'static str, msg: impl Into<String>) -> SqlError {
    SqlError::new(code, msg)
}

/// Longest text a function builds (PostgreSQL's 1GB field limit is far
/// above what fits a page here; this bounds memory).
const MAX_TEXT: usize = 256 * 1024 * 1024;

fn check_len(bytes: usize) -> Result<()> {
    if bytes > MAX_TEXT {
        return Err(error(
            code::PROGRAM_LIMIT_EXCEEDED,
            "requested length too large",
        ));
    }
    Ok(())
}

/// The first `n` characters of `s`.
fn prefix(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

fn suffix_from(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or("", |(i, _)| &s[i..])
}

fn count(s: &str) -> usize {
    s.chars().count()
}

/// How many characters left(s, n) keeps, or right(s, n): a negative n is
/// counted off the length.
fn kept(s: &str, n: i32) -> usize {
    if n >= 0 {
        n as usize
    } else {
        count(s).saturating_sub(n.unsigned_abs() as usize)
    }
}

fn substring(s: &str, from: i32, len: Option<i32>) -> Result<Value> {
    let start = i64::from(from);
    let first = start.max(1) as usize - 1;
    let rest = suffix_from(s, first);
    let Some(len) = len else {
        return Ok(Value::Text(rest.to_owned()));
    };
    if len < 0 {
        return Err(error(
            code::SUBSTRING_ERROR,
            "negative substring length not allowed",
        ));
    }
    // Positions before the first character count towards the length.
    let end = start + i64::from(len);
    let n = (end - start.max(1)).max(0) as usize;
    Ok(Value::Text(prefix(rest, n).to_owned()))
}

fn pad(s: &str, len: i32, fill: &str, left: bool) -> Result<Value> {
    let len = len.max(0) as usize;
    let have = count(s);
    if have >= len {
        return Ok(Value::Text(prefix(s, len).to_owned()));
    }
    if fill.is_empty() {
        return Ok(Value::Text(s.to_owned()));
    }
    check_len(len.saturating_mul(4))?;
    let filler: String = fill.chars().cycle().take(len - have).collect();
    Ok(Value::Text(if left {
        filler + s
    } else {
        s.to_owned() + &filler
    }))
}

fn split_part(s: &str, sep: &str, n: i32) -> Result<Value> {
    if n == 0 {
        return Err(error(
            code::INVALID_PARAMETER_VALUE,
            "field position must not be zero",
        ));
    }
    let i = n.unsigned_abs() as usize - 1;
    let part = if s.is_empty() {
        None
    } else if sep.is_empty() {
        (i == 0).then_some(s)
    } else if n > 0 {
        s.split(sep).nth(i)
    } else {
        // The separators are found from the left, as in PostgreSQL.
        let all: Vec<&str> = s.split(sep).collect();
        all.len().checked_sub(i + 1).map(|k| all[k])
    };
    Ok(Value::Text(part.unwrap_or_default().to_owned()))
}

fn initcap(s: &str) -> String {
    let mut in_word = false;
    s.chars()
        .map(|c| {
            let out = if in_word {
                c.to_ascii_lowercase()
            } else {
                c.to_ascii_uppercase()
            };
            in_word = c.is_ascii_alphanumeric();
            out
        })
        .collect()
}

fn chr(n: i32) -> Result<Value> {
    if n == 0 {
        return Err(error(
            code::PROGRAM_LIMIT_EXCEEDED,
            "null character not permitted",
        ));
    }
    if n < 0 {
        return Err(error(
            code::PROGRAM_LIMIT_EXCEEDED,
            "character number must be positive",
        ));
    }
    match char::from_u32(n as u32) {
        Some(c) => Ok(Value::Text(c.to_string())),
        None if n > 0x0010_FFFF => Err(error(
            code::PROGRAM_LIMIT_EXCEEDED,
            format!("requested character too large for encoding: {n}"),
        )),
        None => Err(error(
            code::PROGRAM_LIMIT_EXCEEDED,
            format!("requested character not valid for encoding: {n}"),
        )),
    }
}

fn floor(n: &Numeric) -> Result<Numeric> {
    let t = n.trunc(0)?;
    if *n < t {
        return Ok(t.sub(&Numeric::from_i64(1))?);
    }
    Ok(t)
}

fn power(x: f64, y: f64) -> Result<Value> {
    if x == 0.0 && y < 0.0 {
        return Err(error(
            code::INVALID_ARGUMENT_FOR_POWER,
            "zero raised to a negative power is undefined",
        ));
    }
    if x < 0.0 && x.is_finite() && y.is_finite() && y.fract() != 0.0 {
        return Err(error(
            code::INVALID_ARGUMENT_FOR_POWER,
            "a negative number raised to a non-integer power yields a complex result",
        ));
    }
    float_result(x.powf(y), x, y, x == 0.0)
}

fn logarithm(x: f64, f: fn(f64) -> f64) -> Result<Value> {
    if x == 0.0 {
        return Err(error(
            code::INVALID_ARGUMENT_FOR_LOG,
            "cannot take logarithm of zero",
        ));
    }
    if x < 0.0 {
        return Err(error(
            code::INVALID_ARGUMENT_FOR_LOG,
            "cannot take logarithm of a negative number",
        ));
    }
    Ok(Value::Float8(f(x)))
}

/// pg_size_pretty(): a size in the largest unit in which it has at least
/// two digits.
fn size_pretty(bytes: i64) -> String {
    if bytes.unsigned_abs() < 10 * 1024 {
        return format!("{bytes} bytes");
    }
    // Kept in half units, to round halves away from zero at the end.
    let mut halves = bytes / 512;
    for unit in ["kB", "MB", "GB", "TB"] {
        if halves.unsigned_abs() < 20 * 1024 - 1 {
            return format!("{} {unit}", (halves + halves.signum()) / 2);
        }
        halves /= 1024;
    }
    format!("{} PB", (halves + halves.signum()) / 2)
}

/// Evaluates `f` (not one of those evaluated in `Expr::eval`).
pub fn call(f: Func, args: &[Value]) -> Result<Value> {
    use Value::{Float8, Int2, Int4, Int8, Numeric as Num, Text};
    let text = |s: &str| Ok(Text(s.to_owned()));
    if let Some(v) = super::json::call(f, args)? {
        return Ok(v);
    }
    if let Some(v) = arrays::call(f, args)? {
        return Ok(v);
    }
    match (f, args) {
        (Func::QuoteIdent, [Text(s)]) => Ok(Text(pgcatalog::quote_ident(s))),
        (Func::SizePretty, [Int8(n)]) => Ok(Text(size_pretty(*n))),
        (Func::FormatType, [Value::Null, _]) => Ok(Value::Null),
        (Func::FormatType, [Int8(oid), m]) => Ok(Text(pgcatalog::format_type(
            *oid,
            match m {
                Int4(m) => Some(*m),
                _ => None,
            },
        ))),
        (Func::Greatest | Func::Least, vals) => {
            let mut best = Value::Null;
            for v in vals.iter().filter(|v| !v.is_null()) {
                let o = compare(v, &best);
                let better = match f {
                    Func::Greatest => o == Some(std::cmp::Ordering::Greater),
                    _ => o == Some(std::cmp::Ordering::Less),
                };
                if best.is_null() || better {
                    best = v.clone();
                }
            }
            Ok(best)
        }
        (Func::Concat, vals) => Ok(Text(vals.iter().filter_map(format_value).collect())),
        (Func::ConcatWs, [Value::Null, ..]) => Ok(Value::Null),
        (Func::ConcatWs, [Text(sep), vals @ ..]) => {
            let parts: Vec<String> = vals.iter().filter_map(format_value).collect();
            Ok(Text(parts.join(sep)))
        }
        (Func::Replace, [Text(s), Text(from), Text(to)]) => {
            if from.is_empty() {
                return text(s);
            }
            if to.len() > from.len() {
                let hits = s.matches(from.as_str()).count();
                check_len(s.len().saturating_add(hits.saturating_mul(to.len())))?;
            }
            Ok(Text(s.replace(from.as_str(), to)))
        }
        (Func::Left, [Text(s), Int4(n)]) => text(prefix(s, kept(s, *n))),
        (Func::Right, [Text(s), Int4(n)]) => {
            text(suffix_from(s, count(s).saturating_sub(kept(s, *n))))
        }
        (Func::Substring, [Text(s), Int4(from)]) => substring(s, *from, None),
        (Func::Substring, [Text(s), Int4(from), Int4(len)]) => substring(s, *from, Some(*len)),
        (Func::Substring, [Value::Bytea(b), Int4(from), rest @ ..]) => {
            let len = match rest {
                [Int4(n)] if *n < 0 => {
                    return Err(error(
                        code::SUBSTRING_ERROR,
                        "negative substring length not allowed",
                    ));
                }
                [Int4(n)] => i64::from(*n),
                _ => i64::from(i32::MAX) * 2,
            };
            let at = |i: i64| (i - 1).clamp(0, b.len() as i64) as usize;
            let from = i64::from(*from);
            Ok(Value::Bytea(b[at(from)..at(from + len)].to_vec()))
        }
        (Func::Strpos, [Text(s), Text(sub)]) => Ok(Int4(
            s.find(sub.as_str()).map_or(0, |i| count(&s[..i]) + 1) as i32,
        )),
        (Func::Btrim | Func::Ltrim | Func::Rtrim, [Text(s), rest @ ..]) => {
            let set: Vec<char> = match rest {
                [Text(c)] => c.chars().collect(),
                _ => vec![' '],
            };
            text(match f {
                Func::Btrim => s.trim_matches(set.as_slice()),
                Func::Ltrim => s.trim_start_matches(set.as_slice()),
                _ => s.trim_end_matches(set.as_slice()),
            })
        }
        (Func::Lpad | Func::Rpad, [Text(s), Int4(n), rest @ ..]) => {
            let fill = match rest {
                [Text(c)] => c.as_str(),
                _ => " ",
            };
            pad(s, *n, fill, f == Func::Lpad)
        }
        (Func::Repeat, [Text(s), Int4(n)]) => {
            let n = (*n).max(0) as usize;
            check_len(s.len().saturating_mul(n))?;
            Ok(Text(s.repeat(n)))
        }
        (Func::Reverse, [Text(s)]) => Ok(Text(s.chars().rev().collect())),
        (Func::SplitPart, [Text(s), Text(sep), Int4(n)]) => split_part(s, sep, *n),
        (Func::Initcap, [Text(s)]) => Ok(Text(initcap(s))),
        (Func::StartsWith, [Text(s), Text(p)]) => Ok(Value::Bool(s.starts_with(p.as_str()))),
        (Func::Ascii, [Text(s)]) => Ok(Int4(s.chars().next().map_or(0, |c| c as i32))),
        (Func::Chr, [Int4(n)]) => chr(*n),
        (Func::OctetLength, [Value::Bpchar(s)]) => Ok(Int4(s.len() as i32)),
        (Func::OctetLength, [Value::Bytea(b)]) => Ok(Int4(b.len() as i32)),
        (Func::Encode, [Value::Bytea(b), Text(format)]) => {
            check_len(b.len().saturating_mul(4))?;
            Ok(Text(match format.to_ascii_lowercase().as_str() {
                "hex" => hex(b),
                "base64" => base64(b),
                "escape" => escape(b),
                _ => return Err(unknown_encoding(format)),
            }))
        }
        (Func::Decode, [Text(s), Text(format)]) => {
            Ok(Value::Bytea(match format.to_ascii_lowercase().as_str() {
                "hex" => parse_hex(s)?,
                "base64" => from_base64(s)?,
                "escape" => parse_escaped(s)?,
                _ => return Err(unknown_encoding(format)),
            }))
        }
        (Func::GenRandomUuid, []) => {
            let mut u = [0; 16];
            crate::auth::random_bytes(&mut u).map_err(|e| {
                SqlError::internal(format!("could not generate random values: {e}"))
            })?;
            // Version 4, variant RFC 9562.
            u[6] = u[6] & 0x0F | 0x40;
            u[8] = u[8] & 0x3F | 0x80;
            Ok(Value::Uuid(u))
        }
        (Func::OctetLength, [Text(s)]) => Ok(Int4(s.len() as i32)),
        (Func::Floor, [Float8(x)]) => Ok(Float8(x.floor())),
        (Func::Floor, [Num(n)]) => Ok(Num(floor(n)?)),
        (Func::Ceil, [Float8(x)]) => Ok(Float8(x.ceil())),
        (Func::Ceil, [Num(n)]) => Ok(Num(floor(&n.neg())?.neg())),
        (Func::Sign, [Float8(x)]) => Ok(Float8(if *x > 0.0 {
            1.0
        } else if *x < 0.0 {
            -1.0
        } else if x.is_nan() {
            f64::NAN
        } else {
            0.0
        })),
        (Func::Sign, [Num(n)]) if n.is_nan() => Ok(Num(n.clone())),
        (Func::Sign, [Num(n)]) => Ok(Num(Numeric::from_i64(n.cmp(&Numeric::zero()) as i64))),
        (Func::Mod, [a @ (Int2(_) | Int4(_) | Int8(_) | Num(_)), b]) => {
            super::expr::arith(super::expr::BinOp::Mod, a, b)
        }
        (Func::Sqrt, [Float8(x)]) if *x < 0.0 => Err(error(
            code::INVALID_ARGUMENT_FOR_POWER,
            "cannot take square root of a negative number",
        )),
        (Func::Sqrt, [Float8(x)]) => Ok(Float8(x.sqrt())),
        (Func::Power, [Float8(x), Float8(y)]) => power(*x, *y),
        (Func::Exp, [Float8(x)]) => float_result(x.exp(), *x, *x, x.is_infinite()),
        (Func::Ln, [Float8(x)]) => logarithm(*x, f64::ln),
        (Func::Log10, [Float8(x)]) => logarithm(*x, f64::log10),
        (Func::ToChar, [Value::Timestamp(t), Text(p)]) => Ok(to_char::timestamp(*t, 0, None, p)),
        (Func::ToChar, [Value::TimestampTz(t), Text(p)]) => {
            let zone = zone::current();
            let clock = zone.at(unix_seconds(*t));
            let local = t.saturating_add(i64::from(clock.offset) * 1_000_000);
            Ok(to_char::timestamp(
                local,
                clock.offset,
                Some(&clock.abbreviation),
                p,
            ))
        }
        (Func::ToChar, [n, Text(p)]) => to_char::number(n, p),
        (Func::DateTrunc, [Text(unit), Value::Timestamp(t)]) => {
            Ok(Value::Timestamp(date_trunc(unit, *t, TS)?))
        }
        (Func::DateTrunc, [Text(unit), Value::TimestampTz(t)]) => Ok(Value::TimestampTz(
            trunc_in_zone(unit, *t, &zone::current())?,
        )),
        (Func::DateTrunc, [Text(unit), Value::TimestampTz(t), Text(name)]) => Ok(
            Value::TimestampTz(trunc_in_zone(unit, *t, &*named_zone(name)?)?),
        ),
        (Func::AtTimeZone, [Text(name), Value::TimestampTz(t)]) => {
            Ok(Value::Timestamp(to_local(*t, &*named_zone(name)?)?))
        }
        (Func::AtTimeZone, [Text(name), Value::Timestamp(t)]) => {
            Ok(Value::TimestampTz(from_local(*t, &*named_zone(name)?)?))
        }
        (Func::DatePart, [Text(field), t]) => {
            let (v, scale) = date_field(field, t)?;
            Ok(Float8(v as f64 / 10f64.powi(scale)))
        }
        (Func::Extract, [Text(field), t]) => {
            let (v, scale) = date_field(field, t)?;
            let scale = scale as usize;
            let digits = format!("{:0width$}", v.unsigned_abs(), width = scale + 1);
            let (int, frac) = digits.split_at(digits.len() - scale);
            let sign = if v < 0 { "-" } else { "" };
            let dot = if scale > 0 { "." } else { "" };
            Ok(Num(Numeric::parse(&format!("{sign}{int}{dot}{frac}"))?))
        }
        _ => Err(SqlError::internal("bad function arguments")),
    }
}

fn unknown_encoding(name: &str) -> SqlError {
    error(
        code::INVALID_PARAMETER_VALUE,
        format!("unrecognized encoding: \"{name}\""),
    )
}

/// Base64 with a line break after every 76 characters, as in PostgreSQL.
fn base64(b: &[u8]) -> String {
    b.chunks(57)
        .map(|line| {
            let end = if line.len() == 57 { "\n" } else { "" };
            crate::auth::base64::encode(line) + end
        })
        .collect()
}

fn from_base64(s: &str) -> Result<Vec<u8>> {
    let bad = |msg: String| error(code::INVALID_PARAMETER_VALUE, msg);
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut n, mut have, mut pads) = (0u32, 0, 0);
    for c in s.chars().filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\r')) {
        let v = if c == '=' {
            if pads == 0 {
                if have < 2 {
                    return Err(bad(
                        "unexpected \"=\" while decoding base64 sequence".to_owned()
                    ));
                }
                pads = 4 - have;
            }
            0
        } else {
            u8::try_from(c)
                .ok()
                .and_then(crate::auth::base64::value)
                .ok_or_else(|| {
                    bad(format!(
                        "invalid symbol \"{c}\" found while decoding base64 sequence"
                    ))
                })?
        };
        n = n << 6 | v;
        have += 1;
        if have == 4 {
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pads]);
            (n, have) = (0, 0);
        }
    }
    if have != 0 {
        return Err(bad("invalid base64 end sequence".to_owned()));
    }
    Ok(out)
}

/// Monday of the ISO week of day `d` (days since 1970-01-01).
fn monday(d: i64) -> i64 {
    d - (d + 3).rem_euclid(7)
}

/// The ISO year of day `d`, and the first Monday of that year.
fn iso_year(d: i64) -> (i64, i64) {
    // A week belongs to the year of its Thursday; January 4th is always in
    // week 1.
    let (y, _, _) = civil_from_days(monday(d) + 3);
    (y, monday(days_from_civil(y, 1, 4)))
}

/// A year as shown (there is no year 0: 1 BC is -1).
fn shown_year(y: i64) -> i64 {
    if y > 0 { y } else { y - 1 }
}

/// The number of the `n`-year period (century, millennium) of year `y`,
/// counted from year 1; negative before it.
fn period(y: i64, n: i64) -> i64 {
    if y > 0 {
        (y + n - 1) / n
    } else {
        -((n - 1 - (y - 1)) / n)
    }
}

fn unknown_unit(unit: &str, ty: DataType) -> SqlError {
    error(
        code::INVALID_PARAMETER_VALUE,
        format!("unit \"{unit}\" not recognized for type {ty}"),
    )
}

/// The zone AT TIME ZONE names: an abbreviation the session's zone uses, or
/// as [`zone::find`].
fn named_zone(name: &str) -> Result<std::sync::Arc<Zone>> {
    if let Some(offset) = zone::current().abbreviation(name) {
        return Ok(zone::offset(offset));
    }
    zone::find(name).ok_or_else(|| unknown_zone(name))
}

/// date_trunc by the clocks in `zone`.
fn trunc_in_zone(unit: &str, t: TimestampMicros, zone: &Zone) -> Result<TimestampMicros> {
    let local = to_local(t, zone)?;
    let start = date_trunc(unit, local, TZ)?;
    // Within a day the clock stays the one at `t`, also in an hour that
    // comes twice.
    let unit = unit.to_ascii_lowercase();
    if matches!(
        unit.trim_end_matches('s'),
        "microsecond" | "millisecond" | "second" | "minute" | "hour"
    ) {
        return Ok(t - (local - start));
    }
    from_local(start, zone)
}

/// A date field as `value / 10^scale`, with the scale extract() shows.
fn date_field(field: &str, v: &Value) -> Result<(i64, i32)> {
    let (t, ty) = match v {
        Value::Date(d) => (i64::from(*d).saturating_mul(USECS_PER_DAY), D),
        Value::Timestamp(t) => (*t, TS),
        Value::TimestampTz(t) => (to_local(*t, &zone::current())?, TZ),
        _ => return Err(SqlError::internal("field of a value without a date")),
    };
    let field = field.to_ascii_lowercase();
    let time_only = matches!(
        field.trim_end_matches('s'),
        "microsecond" | "millisecond" | "second" | "minute" | "hour"
    );
    let zone = matches!(
        field.as_str(),
        "timezone" | "timezone_hour" | "timezone_minute"
    );
    if (ty == D && time_only) || (ty != TZ && zone) {
        return Err(error(
            code::FEATURE_NOT_SUPPORTED,
            format!("unit \"{field}\" not supported for type {ty}"),
        ));
    }
    if let (Value::Date(d), "epoch") = (v, field.as_str()) {
        return Ok(((i64::from(*d) + EPOCH_2000_DAYS) * 86_400, 0));
    }
    // Seconds that the session's zone is ahead of UTC.
    let offset = match v {
        Value::TimestampTz(utc) => (t - utc) / 1_000_000,
        _ => 0,
    };
    let d = t.div_euclid(USECS_PER_DAY) + EPOCH_2000_DAYS;
    let us = t.rem_euclid(USECS_PER_DAY);
    let (y, m, day) = civil_from_days(d);
    let whole = |v: i64| Ok((v, 0));
    match field.as_str() {
        "timezone" => whole(offset),
        "timezone_hour" => whole(offset / 3600),
        "timezone_minute" => whole(offset / 60 % 60),
        "microsecond" | "microseconds" => whole(us % 60_000_000),
        "millisecond" | "milliseconds" => Ok((us % 60_000_000, 3)),
        "second" | "seconds" => Ok((us % 60_000_000, 6)),
        "minute" | "minutes" => whole(us / 60_000_000 % 60),
        "hour" | "hours" => whole(us / 3_600_000_000),
        "day" | "days" => whole(i64::from(day)),
        "month" | "months" => whole(i64::from(m)),
        "quarter" => whole(i64::from((m - 1) / 3 + 1)),
        "year" | "years" => whole(shown_year(y)),
        "decade" | "decades" => whole(y.div_euclid(10)),
        "century" | "centuries" => whole(period(y, 100)),
        "millennium" | "millennia" => whole(period(y, 1000)),
        "dow" => whole((d + 4).rem_euclid(7)),
        "isodow" => whole((d + 3).rem_euclid(7) + 1),
        "doy" => whole(d - days_from_civil(y, 1, 1) + 1),
        "week" | "weeks" => whole((d - iso_year(d).1) / 7 + 1),
        "isoyear" => whole(shown_year(iso_year(d).0)),
        "epoch" => {
            let us = (t - offset * 1_000_000)
                .checked_add(EPOCH_2000_DAYS * USECS_PER_DAY)
                .ok_or_else(|| error(code::DATETIME_FIELD_OVERFLOW, "timestamp out of range"))?;
            Ok((us, 6))
        }
        _ => Err(unknown_unit(&field, ty)),
    }
}

fn date_trunc(unit: &str, t: TimestampMicros, ty: DataType) -> Result<TimestampMicros> {
    let floor_to = |n: i64| t - t.rem_euclid(n);
    let d = t.div_euclid(USECS_PER_DAY) + EPOCH_2000_DAYS;
    let (y, m, _) = civil_from_days(d);
    let day = |d: i64| {
        (d - EPOCH_2000_DAYS)
            .checked_mul(USECS_PER_DAY)
            .ok_or_else(|| error(code::DATETIME_FIELD_OVERFLOW, "timestamp out of range"))
    };
    // The first year of the n-year period of `y`, which starts at year 1.
    let first = |n: i64| (y - 1).div_euclid(n) * n + 1;
    match unit.to_ascii_lowercase().as_str() {
        "microsecond" | "microseconds" => Ok(t),
        "millisecond" | "milliseconds" => Ok(floor_to(1000)),
        "second" | "seconds" => Ok(floor_to(1_000_000)),
        "minute" | "minutes" => Ok(floor_to(60_000_000)),
        "hour" | "hours" => Ok(floor_to(3_600_000_000)),
        "day" | "days" => Ok(floor_to(USECS_PER_DAY)),
        "week" | "weeks" => day(monday(d)),
        "month" | "months" => day(days_from_civil(y, m, 1)),
        "quarter" => day(days_from_civil(y, (m - 1) / 3 * 3 + 1, 1)),
        "year" | "years" => day(days_from_civil(y, 1, 1)),
        "decade" | "decades" => day(days_from_civil(y.div_euclid(10) * 10, 1, 1)),
        "century" | "centuries" => day(days_from_civil(first(100), 1, 1)),
        "millennium" | "millennia" => day(days_from_civil(first(1000), 1, 1)),
        _ => Err(unknown_unit(unit, ty)),
    }
}
