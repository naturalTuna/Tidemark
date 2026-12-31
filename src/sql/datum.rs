//! Text input and output of values, matching PostgreSQL's type input and
//! output functions (int4in/int4out, float8in/float8out, boolin/boolout,
//! timestamp_in/timestamp_out, textin/textout, numeric_in/numeric_out).

use super::error::{Result, SqlError, code};
use crate::types::json;
use crate::types::zone::{self, Zone};
pub(super) use crate::types::zone::{civil_from_days, days_from_civil, days_in_month};
use crate::types::{Array, DataType, DateDays, Numeric, TimestampMicros, Value};

/// The text form of a value as PostgreSQL sends it; `None` for NULL.
pub fn format_value(v: &Value) -> Option<String> {
    Some(match v {
        // Scans have read what is shown.
        Value::Null | Value::Stored(_) => return None,
        Value::Int2(x) => x.to_string(),
        Value::Int4(x) => x.to_string(),
        Value::Int8(x) => x.to_string(),
        Value::Bool(b) => if *b { "t" } else { "f" }.to_owned(),
        Value::Float8(f) => format_float8(*f),
        Value::Date(d) => format_date(*d),
        Value::Timestamp(t) => format_timestamp(*t),
        Value::TimestampTz(t) => format_timestamptz(*t),
        Value::Text(s) | Value::Bpchar(s) => s.clone(),
        Value::Numeric(n) => n.to_string(),
        Value::Uuid(u) => format_uuid(u),
        Value::Bytea(b) => format_bytea(b),
        Value::Json(s) => s.clone(),
        Value::Jsonb(j) => {
            let mut out = String::new();
            j.part().write(&mut out);
            out
        }
        Value::Array(a) => super::arrays::format_array(a),
    })
}

/// float8out with extra_float_digits > 0 (PostgreSQL 12+ default): the
/// shortest decimal that reads back exactly, in exponent form when the
/// decimal exponent is below -4 or at least 15.
pub fn format_float8(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_owned();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    // Rust's `{:e}` is the shortest round-trip form: "d.ddde-x".
    let e = format!("{:e}", f.abs());
    let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if f == 0.0 {
        return format!("{sign}0");
    }
    if !(-4..15).contains(&exp) {
        let rest = &digits[1..];
        let m = if rest.is_empty() {
            digits[..1].to_owned()
        } else {
            format!("{}.{}", &digits[..1], rest)
        };
        let esign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{m}e{esign}{:02}", exp.abs());
    }
    let point = exp + 1; // digits before the decimal point
    let s = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), digits)
    } else if point as usize >= digits.len() {
        format!("{}{}", digits, "0".repeat(point as usize - digits.len()))
    } else {
        let (a, b) = digits.split_at(point as usize);
        format!("{a}.{b}")
    };
    format!("{sign}{s}")
}

pub(super) const USECS_PER_DAY: i64 = 86_400_000_000;
/// Days from 1970-01-01 to 2000-01-01.
pub(super) const EPOCH_2000_DAYS: i64 = 10_957;

/// timestamp_out in ISO style: `YYYY-MM-DD HH:MM:SS[.ffffff]` with
/// trailing zeros of the fraction removed (` BC` for years before 1).
pub fn format_timestamp(t: TimestampMicros) -> String {
    timestamp_text(t, "")
}

/// timestamptz_out: the time in the session's zone, with its offset.
pub fn format_timestamptz(t: TimestampMicros) -> String {
    let offset = zone::current().at(unix_seconds(t)).offset;
    timestamp_text(
        t.saturating_add(i64::from(offset) * 1_000_000),
        &zone::offset_text(offset),
    )
}

/// The second of an instant or local time, counted from 1970.
pub(super) fn unix_seconds(t: TimestampMicros) -> i64 {
    t.div_euclid(1_000_000) + EPOCH_2000_DAYS * 86_400
}

fn timestamp_out_of_range() -> SqlError {
    SqlError::new(code::DATETIME_FIELD_OVERFLOW, "timestamp out of range")
}

fn in_range(t: Option<i64>) -> Result<TimestampMicros> {
    t.filter(|t| *t < TIMESTAMP_END && *t >= i64::from(DATE_RANGE.start) * USECS_PER_DAY)
        .ok_or_else(timestamp_out_of_range)
}

/// What the clocks in `zone` show at `t`.
pub(super) fn to_local(t: TimestampMicros, zone: &Zone) -> Result<TimestampMicros> {
    let offset = i64::from(zone.at(unix_seconds(t)).offset);
    in_range(t.checked_add(offset * 1_000_000))
}

/// When the clocks in `zone` show `t`.
pub(super) fn from_local(t: TimestampMicros, zone: &Zone) -> Result<TimestampMicros> {
    let offset = i64::from(zone.offset_of_local(unix_seconds(t)));
    in_range(t.checked_sub(offset * 1_000_000))
}

/// date_out in ISO style.
pub fn format_date(d: DateDays) -> String {
    let (y, m, d) = civil_from_days(i64::from(d) + EPOCH_2000_DAYS);
    let (year, bc) = if y <= 0 { (1 - y, " BC") } else { (y, "") };
    format!("{year:04}-{m:02}-{d:02}{bc}")
}

fn timestamp_text(t: TimestampMicros, zone: &str) -> String {
    let days = t.div_euclid(USECS_PER_DAY);
    let us = t.rem_euclid(USECS_PER_DAY);
    let (y, m, d) = civil_from_days(days + EPOCH_2000_DAYS);
    let secs = us / 1_000_000;
    let frac = us % 1_000_000;
    let (year, bc) = if y <= 0 { (1 - y, " BC") } else { (y, "") };
    let mut s = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        year,
        m,
        d,
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    );
    if frac != 0 {
        let f = format!("{frac:06}");
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    s.push_str(zone);
    s.push_str(bc);
    s
}

fn invalid(type_name: &str, s: &str) -> SqlError {
    SqlError::new(
        code::INVALID_TEXT_REPRESENTATION,
        format!("invalid input syntax for type {type_name}: \"{s}\""),
    )
}

fn out_of_range(type_name: &str, s: &str) -> SqlError {
    SqlError::new(
        code::NUMERIC_VALUE_OUT_OF_RANGE,
        format!("value \"{s}\" is out of range for type {type_name}"),
    )
}

/// Parses a decimal integer the way pg_strtoint64 does: surrounding
/// whitespace, an optional sign, digits with single underscores between
/// them. `None` on bad syntax, `Some(None)` on overflow.
fn parse_int(s: &str) -> Option<Option<i64>> {
    let t = s.trim_matches(|c: char| c.is_ascii_whitespace());
    let (neg, digits) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') {
        return None;
    }
    // Accumulate as a negative number so i64::MIN fits.
    let mut acc: Option<i64> = Some(0);
    let mut prev_us = false;
    for c in digits.chars() {
        if c == '_' {
            if prev_us {
                return None;
            }
            prev_us = true;
            continue;
        }
        prev_us = false;
        let d = c.to_digit(10)?;
        acc = acc.and_then(|a| a.checked_mul(10)?.checked_sub(i64::from(d)));
    }
    Some(match acc {
        Some(a) if neg => Some(a),
        Some(a) => a.checked_neg(),
        None => None,
    })
}

fn parse_bool(s: &str) -> Option<bool> {
    let t = s
        .trim_matches(|c: char| c.is_ascii_whitespace())
        .to_ascii_lowercase();
    let n = t.len();
    let prefix_of = |word: &str, min: usize| n >= min && n <= word.len() && word.starts_with(&t);
    match t.as_bytes().first()? {
        b't' if prefix_of("true", 1) => Some(true),
        b'y' if prefix_of("yes", 1) => Some(true),
        b'f' if prefix_of("false", 1) => Some(false),
        b'n' if prefix_of("no", 1) => Some(false),
        b'o' if t == "on" => Some(true),
        b'o' if prefix_of("off", 2) => Some(false),
        b'1' if n == 1 => Some(true),
        b'0' if n == 1 => Some(false),
        _ => None,
    }
}

fn parse_float8(s: &str) -> Result<f64> {
    let t = s.trim_matches(|c: char| c.is_ascii_whitespace());
    let lower = t.to_ascii_lowercase();
    let unsigned = lower.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "infinity" | "nan") {
        // Rust accepts these spellings too, PostgreSQL's float8in as well.
        return t.parse().map_err(|_| invalid("double precision", s));
    }
    if !unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return Err(invalid("double precision", s));
    }
    let f: f64 = t.parse().map_err(|_| invalid("double precision", s))?;
    let mantissa = lower.split('e').next().unwrap_or("");
    let nonzero = mantissa.chars().any(|c| ('1'..='9').contains(&c));
    if f.is_infinite() || (f == 0.0 && nonzero) {
        return Err(SqlError::new(
            code::NUMERIC_VALUE_OUT_OF_RANGE,
            format!("\"{t}\" is out of range for type double precision"),
        ));
    }
    Ok(f)
}

/// The days a date may be: 4714-11-24 BC to 5874897-12-31, as in PostgreSQL.
pub(super) const DATE_RANGE: std::ops::Range<i32> = -2_451_545..2_145_031_949;
/// The first timestamp out of range: 294277-01-01 00:00:00.
pub(super) const TIMESTAMP_END: i64 = 9_223_371_331_200_000_000;

/// A date and time as written.
struct DateTime {
    /// Days since 2000-01-01.
    days: i64,
    /// Microseconds of the day.
    time: i64,
    /// Seconds east of UTC.
    offset: Option<i64>,
}

/// Parses `YYYY-MM-DD[( |T)HH:MM[:SS[.fraction]]][zone][ BC]`, a zone being
/// `Z`, an offset `+HH[[:]MM[:SS]]`, an abbreviation the session's zone uses,
/// or the name of a zone.
fn parse_datetime(ty: DataType, s: &str) -> Result<DateTime> {
    let bad = || {
        let name = match ty {
            DataType::Timestamp => "timestamp".to_owned(),
            t => t.to_string(),
        };
        SqlError::new(
            code::INVALID_DATETIME_FORMAT,
            format!("invalid input syntax for type {name}: \"{s}\""),
        )
    };
    let range = || {
        SqlError::new(
            code::DATETIME_FIELD_OVERFLOW,
            format!("date/time field value out of range: \"{s}\""),
        )
    };
    let num = |p: &str, max_len: usize| -> Result<i64> {
        if p.is_empty() || p.len() > max_len || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        p.parse().map_err(|_| bad())
    };
    let space = |c: char| c.is_ascii_whitespace();
    let mut t = s.trim_matches(space);
    let mut bc = false;
    if let Some(i) = t.len().checked_sub(3)
        && t.is_char_boundary(i)
        && t[i..].eq_ignore_ascii_case(" bc")
    {
        bc = true;
        t = t[..i].trim_end_matches(space);
    }
    let (date, rest) = match t.find([' ', 'T', 't', '+', 'Z', 'z']) {
        Some(i) if matches!(t.as_bytes()[i], b'+' | b'Z' | b'z') => (&t[..i], &t[i..]),
        Some(i) if i + 1 == t.len() => return Err(bad()),
        Some(i) => (&t[..i], t[i + 1..].trim_start_matches(space)),
        None => (t, ""),
    };
    let mut dp = date.split('-');
    let (Some(ys), Some(ms), Some(ds), None) = (dp.next(), dp.next(), dp.next(), dp.next()) else {
        return Err(bad());
    };
    let mut y = num(ys, 7)?;
    let m = num(ms, 2)?;
    let d = num(ds, 2)?;
    if y < 1 {
        return Err(range());
    }
    if bc {
        y = 1 - y;
    }
    if !(1..=12).contains(&m) || d < 1 || d > i64::from(days_in_month(y, m as u32)) {
        return Err(range());
    }
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '.'))
        .unwrap_or(rest.len());
    let (clock, zone) = (&rest[..end], rest[end..].trim_start_matches(space));
    let mut time = 0i64;
    if !clock.is_empty() {
        let (hms, frac) = match clock.split_once('.') {
            Some((a, b)) => (a, Some(b)),
            None => (clock, None),
        };
        let mut tp = hms.split(':');
        let h = num(tp.next().ok_or_else(bad)?, 2)?;
        let mi = num(tp.next().ok_or_else(bad)?, 2)?;
        let se = match tp.next() {
            Some(p) => num(p, 2)?,
            None if frac.is_none() => 0,
            None => return Err(bad()),
        };
        if tp.next().is_some() {
            return Err(bad());
        }
        let mut f = 0i64;
        if let Some(fr) = frac {
            if fr.is_empty() || !fr.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            // Round to microseconds, half to even (rint).
            let padded = format!("{fr:0<7}");
            f = padded[..6].parse().map_err(|_| bad())?;
            let rest = &padded[6..];
            let first = rest.as_bytes()[0] - b'0';
            let tail_nonzero = rest[1..].bytes().any(|b| b != b'0');
            if first > 5 || (first == 5 && (tail_nonzero || f % 2 == 1)) {
                f += 1;
            }
        }
        let midnight = h == 24 && mi == 0 && se == 0 && f == 0;
        if !(h < 24 || midnight) || mi > 59 || se > 60 {
            return Err(range());
        }
        time = ((h * 60 + mi) * 60 + se) * 1_000_000 + f;
    }
    let days = days_from_civil(y, m as u32, d as u32) - EPOCH_2000_DAYS;
    let offset = match zone.to_ascii_lowercase().as_str() {
        "" => None,
        "z" | "utc" | "gmt" => Some(0),
        name if name.starts_with(|c: char| c.is_ascii_alphabetic()) => {
            let local = (days + EPOCH_2000_DAYS) * 86_400 + time / 1_000_000;
            let named = || Some(zone::find(name)?.offset_of_local(local));
            let offset = zone::current().abbreviation(name).or_else(named);
            Some(i64::from(offset.ok_or_else(|| {
                if !name.contains('/') {
                    return bad();
                }
                unknown_zone(name)
            })?))
        }
        o => {
            let (sign, digits) = match o.as_bytes()[0] {
                b'+' => (1, &o[1..]),
                b'-' => (-1, &o[1..]),
                _ => return Err(bad()),
            };
            let parts: Vec<&str> = match digits.len() {
                4 if digits.is_ascii() && !digits.contains(':') => {
                    vec![&digits[..2], &digits[2..]]
                }
                _ => digits.split(':').collect(),
            };
            if parts.len() > 3 {
                return Err(bad());
            }
            let n = parts
                .iter()
                .map(|p| num(p, 2))
                .collect::<Result<Vec<_>>>()?;
            let at = |i: usize| n.get(i).copied().unwrap_or(0);
            if at(0) > 15 || at(1) > 59 || at(2) > 59 {
                return Err(SqlError::new(
                    code::INVALID_TIME_ZONE_DISPLACEMENT_VALUE,
                    format!("time zone displacement out of range: \"{s}\""),
                ));
            }
            Some(sign * ((at(0) * 60 + at(1)) * 60 + at(2)))
        }
    };
    Ok(DateTime { days, time, offset })
}

pub(super) fn unknown_zone(name: &str) -> SqlError {
    SqlError::new(
        code::INVALID_PARAMETER_VALUE,
        format!("time zone \"{name}\" not recognized"),
    )
}

/// timestamp_in; a zone is ignored, as in PostgreSQL.
pub fn parse_timestamp(s: &str) -> Result<TimestampMicros> {
    timestamp(DataType::Timestamp, s, |_| 0)
}

/// timestamptz_in: in the session's zone unless one is given.
fn parse_timestamptz(s: &str) -> Result<TimestampMicros> {
    timestamp(DataType::TimestampTz, s, |t| {
        t.offset.unwrap_or_else(|| {
            let local = (t.days + EPOCH_2000_DAYS) * 86_400 + t.time / 1_000_000;
            i64::from(zone::offset_of_literal(local))
        })
    })
}

fn timestamp(ty: DataType, s: &str, offset: impl Fn(&DateTime) -> i64) -> Result<TimestampMicros> {
    let t = parse_datetime(ty, s)?;
    t.days
        .checked_mul(USECS_PER_DAY)
        .and_then(|x| x.checked_add(t.time - offset(&t) * 1_000_000))
        .filter(|x| *x < TIMESTAMP_END && *x >= i64::from(DATE_RANGE.start) * USECS_PER_DAY)
        .ok_or_else(|| {
            SqlError::new(
                code::DATETIME_FIELD_OVERFLOW,
                format!("timestamp out of range: \"{s}\""),
            )
        })
}

/// date_in; a time and zone are ignored.
fn parse_date(s: &str) -> Result<DateDays> {
    let t = parse_datetime(DataType::Date, s)?;
    i32::try_from(t.days)
        .ok()
        .filter(|d| DATE_RANGE.contains(d))
        .ok_or_else(|| {
            SqlError::new(
                code::DATETIME_FIELD_OVERFLOW,
                format!("date out of range: \"{s}\""),
            )
        })
}

/// uuid_out.
pub fn format_uuid(u: &[u8; 16]) -> String {
    let h = hex(u);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// uuid_in: 32 hex digits, a hyphen allowed after every fourth, the whole
/// in braces or not.
fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    let s = match s.strip_prefix('{') {
        Some(r) => r.strip_suffix('}')?,
        None => s,
    };
    let mut rest = s.as_bytes();
    let mut out = [0; 16];
    for (i, b) in out.iter_mut().enumerate() {
        let (&[hi, lo], after) = rest.split_first_chunk::<2>()?;
        let digit = |c: u8| char::from(c).to_digit(16);
        *b = (digit(hi)? * 16 + digit(lo)?) as u8;
        rest = after;
        if i % 2 == 1
            && i < 15
            && let Some(r) = rest.strip_prefix(b"-")
        {
            rest = r;
        }
    }
    rest.is_empty().then_some(out)
}

/// bytea_out with bytea_output = hex.
pub fn format_bytea(b: &[u8]) -> String {
    format!("\\x{}", hex(b))
}

pub(super) fn hex(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(char::from(DIGITS[usize::from(x >> 4)]));
        s.push(char::from(DIGITS[usize::from(x & 15)]));
    }
    s
}

/// Hex digits in pairs, whitespace allowed between the pairs.
pub(super) fn parse_hex(s: &str) -> Result<Vec<u8>> {
    let bad = |msg: String| SqlError::new(code::INVALID_PARAMETER_VALUE, msg);
    let digit = |c: char| {
        c.to_digit(16)
            .map(|d| d as u8)
            .ok_or_else(|| bad(format!("invalid hexadecimal digit: \"{c}\"")))
    };
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if matches!(c, ' ' | '\n' | '\t' | '\r') {
            continue;
        }
        let hi = digit(c)?;
        let lo = it
            .next()
            .ok_or_else(|| bad("invalid hexadecimal data: odd number of digits".to_owned()))?;
        out.push(hi << 4 | digit(lo)?);
    }
    Ok(out)
}

/// The escape format of bytea: `\\` is a backslash, `\ooo` an octal byte.
pub(super) fn parse_escaped(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let [c, after @ ..] = rest {
        rest = after;
        if *c != b'\\' {
            out.push(*c);
            continue;
        }
        (rest, _) = match rest {
            [b'\\', r @ ..] => (r, out.push(b'\\')),
            [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', r @ ..] => {
                (r, out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0')))
            }
            _ => {
                return Err(SqlError::new(
                    code::INVALID_TEXT_REPRESENTATION,
                    "invalid input syntax for type bytea",
                ));
            }
        };
    }
    Ok(out)
}

/// The escape format: zero and bytes above 0x7F as octal.
pub(super) fn escape(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len());
    for &x in b {
        match x {
            0 | 0x80.. => s.push_str(&format!("\\{x:03o}")),
            b'\\' => s.push_str("\\\\"),
            _ => s.push(char::from(x)),
        }
    }
    s
}

/// Converts text to a value of `ty` (the type's input function; also used
/// for string literals and casts from text).
pub fn parse_value(ty: DataType, s: &str) -> Result<Value> {
    Ok(match ty {
        DataType::Int2 => match parse_int(s) {
            None => return Err(invalid("smallint", s)),
            Some(v) => Value::Int2(
                v.and_then(|v| i16::try_from(v).ok())
                    .ok_or_else(|| out_of_range("smallint", s))?,
            ),
        },
        DataType::Int4 => match parse_int(s) {
            None => return Err(invalid("integer", s)),
            Some(Some(v)) => Value::Int4(i32::try_from(v).map_err(|_| out_of_range("integer", s))?),
            Some(None) => return Err(out_of_range("integer", s)),
        },
        DataType::Int8 => match parse_int(s) {
            None => return Err(invalid("bigint", s)),
            Some(Some(v)) => Value::Int8(v),
            Some(None) => return Err(out_of_range("bigint", s)),
        },
        DataType::Bool => Value::Bool(parse_bool(s).ok_or_else(|| invalid("boolean", s))?),
        DataType::Float8 => Value::Float8(parse_float8(s)?),
        DataType::Date => Value::Date(parse_date(s)?),
        DataType::Timestamp => Value::Timestamp(parse_timestamp(s)?),
        DataType::TimestampTz => Value::TimestampTz(parse_timestamptz(s)?),
        DataType::Text | DataType::Varchar(_) => {
            if s.contains('\0') {
                return Err(SqlError::new(
                    code::CHARACTER_NOT_IN_REPERTOIRE,
                    "invalid byte sequence for encoding \"UTF8\": 0x00",
                ));
            }
            Value::Text(s.to_owned())
        }
        DataType::Char(_) => {
            let v = parse_value(DataType::Text, s)?;
            super::expr::cast(v, ty, super::expr::CastMode::Assignment)?
        }
        DataType::Uuid => Value::Uuid(parse_uuid(s).ok_or_else(|| invalid("uuid", s))?),
        DataType::Bytea => Value::Bytea(match s.strip_prefix("\\x") {
            Some(digits) => parse_hex(digits)?,
            None => parse_escaped(s)?,
        }),
        DataType::Numeric(typmod) => {
            let n = Numeric::parse(s)?;
            Value::Numeric(match typmod {
                Some((p, sc)) => n.apply_typmod(p, sc)?,
                None => n,
            })
        }
        DataType::Json => {
            json::check(s)?;
            Value::Json(s.to_owned())
        }
        DataType::Jsonb => Value::Jsonb(json::parse(s)?.into()),
        DataType::Array(elem) if elem.is_vector() => {
            let items = s.split_ascii_whitespace();
            let items = items.map(|i| parse_value(elem.ty(), i));
            Value::Array(Box::new(Array {
                lower: 0,
                vector: true,
                items: items.collect::<Result<_>>()?,
            }))
        }
        DataType::Array(elem) => {
            let (items, lower) = super::arrays::parse(s)?;
            let ty = elem.ty();
            let item = |i: Option<String>| match i {
                None => Ok(Value::Null),
                Some(s) => {
                    let v = parse_value(ty, &s)?;
                    super::expr::cast(v, ty, super::expr::CastMode::Assignment)
                }
            };
            let mut a = Array::new(items.into_iter().map(item).collect::<Result<_>>()?);
            a.lower = lower;
            Value::Array(Box::new(a))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float8_output_matches_postgres() {
        let cases = [
            (0.0, "0"),
            (-0.0, "-0"),
            (1.0, "1"),
            (1.5, "1.5"),
            (-2.25, "-2.25"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1.0 / 3.0, "0.3333333333333333"),
            (100.0, "100"),
            (1e14, "100000000000000"),
            (1e15, "1e+15"),
            (1.5e15, "1.5e+15"),
            (123456789012345.0, "123456789012345"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.25e-7, "1.25e-07"),
            (1e100, "1e+100"),
            (f64::MAX, "1.7976931348623157e+308"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (f64::NAN, "NaN"),
        ];
        for (f, want) in cases {
            assert_eq!(format_float8(f), want, "{f:?}");
        }
    }

    #[test]
    fn timestamp_roundtrip() {
        let cases = [
            ("2000-01-01 00:00:00", 0),
            ("2000-01-02 00:00:01", USECS_PER_DAY + 1_000_000),
            ("1999-12-31 23:59:59.5", -500_000),
            ("2024-02-29 12:34:56.000123", 0),
            ("1970-01-01 00:00:00", -EPOCH_2000_DAYS * USECS_PER_DAY),
            ("0001-01-01 00:00:00", 0),
        ];
        for (s, us) in cases {
            let Value::Timestamp(t) = parse_value(DataType::Timestamp, s).unwrap() else {
                panic!()
            };
            if us != 0 || s.starts_with("2000-01-01") {
                assert_eq!(t, us, "{s}");
            }
            assert_eq!(format_timestamp(t), s);
        }
        let p = |s| parse_value(DataType::Timestamp, s);
        assert_eq!(p("2024-01-02").unwrap(), p("2024-01-02 00:00:00").unwrap());
        assert_eq!(
            p("2024-01-02T03:04").unwrap(),
            p("2024-01-02 03:04:00").unwrap()
        );
        assert_eq!(
            p("2000-01-01 00:00:00.0000005").unwrap(),
            Value::Timestamp(0),
            "half to even"
        );
        assert_eq!(
            p("2000-01-01 00:00:00.0000015").unwrap(),
            Value::Timestamp(2)
        );
        assert_eq!(p("2000-01-01 24:00:00").unwrap(), p("2000-01-02").unwrap());
        assert_eq!(
            p("2023-02-29").unwrap_err().code,
            code::DATETIME_FIELD_OVERFLOW
        );
        assert_eq!(
            p("2023-01-01 25:00").unwrap_err().code,
            code::DATETIME_FIELD_OVERFLOW
        );
        assert_eq!(
            p("yesterday-ish").unwrap_err().code,
            code::INVALID_DATETIME_FORMAT
        );
        assert_eq!(
            p("2023-1-1x").unwrap_err().code,
            code::INVALID_DATETIME_FORMAT
        );
    }

    #[test]
    fn integer_input() {
        let i4 = |s| parse_value(DataType::Int4, s);
        assert_eq!(i4(" 42 ").unwrap(), Value::Int4(42));
        assert_eq!(i4("-2147483648").unwrap(), Value::Int4(i32::MIN));
        assert_eq!(i4("+1_000").unwrap(), Value::Int4(1000));
        let e = i4("2147483648").unwrap_err();
        assert_eq!(e.code, code::NUMERIC_VALUE_OUT_OF_RANGE);
        assert_eq!(
            e.message,
            "value \"2147483648\" is out of range for type integer"
        );
        let e = i4("12a").unwrap_err();
        assert_eq!(e.message, "invalid input syntax for type integer: \"12a\"");
        for bad in ["", "-", "1__0", "_1", "1_", "1.0"] {
            assert!(i4(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_value(DataType::Int8, "-9223372036854775808").unwrap(),
            Value::Int8(i64::MIN)
        );
        assert!(parse_value(DataType::Int8, "9223372036854775808").is_err());
    }

    #[test]
    fn bool_and_float_input() {
        let b = |s| parse_value(DataType::Bool, s);
        for t in ["t", "TRUE", "tr", "yes", "y", "on", "1", " true "] {
            assert_eq!(b(t).unwrap(), Value::Bool(true), "{t}");
        }
        for f in ["f", "false", "no", "n", "off", "of", "0"] {
            assert_eq!(b(f).unwrap(), Value::Bool(false), "{f}");
        }
        for bad in ["o", "truex", "2", ""] {
            assert!(b(bad).is_err(), "{bad}");
        }
        let f = |s| parse_value(DataType::Float8, s);
        assert_eq!(f(" 1.5 ").unwrap(), Value::Float8(1.5));
        assert_eq!(f("-Infinity").unwrap(), Value::Float8(f64::NEG_INFINITY));
        assert_eq!(f(".5e1").unwrap(), Value::Float8(5.0));
        assert!(matches!(f("NaN").unwrap(), Value::Float8(x) if x.is_nan()));
        assert_eq!(
            f("1e400").unwrap_err().code,
            code::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            f("1e-400").unwrap_err().code,
            code::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(f("0e-400").unwrap(), Value::Float8(0.0));
        assert!(f("abc").is_err());
    }

    #[test]
    fn value_output() {
        assert_eq!(format_value(&Value::Null), None);
        assert_eq!(format_value(&Value::Bool(true)).unwrap(), "t");
        assert_eq!(format_value(&Value::Int8(-5)).unwrap(), "-5");
        assert_eq!(format_value(&Value::Text("x y".into())).unwrap(), "x y");
    }

    #[test]
    fn numeric_input_and_output() {
        let t = DataType::Numeric(Some((5, 2)));
        let v = parse_value(t, " 12.345 ").unwrap();
        assert_eq!(format_value(&v).as_deref(), Some("12.35"));
        assert_eq!(
            parse_value(t, "1000").unwrap_err().code,
            code::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            parse_value(t, "Infinity").unwrap_err().code,
            code::NUMERIC_VALUE_OUT_OF_RANGE
        );
        let e = parse_value(DataType::Numeric(None), "1x").unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (
                code::INVALID_TEXT_REPRESENTATION,
                "invalid input syntax for type numeric: \"1x\""
            )
        );
        let v = parse_value(DataType::Numeric(None), "-0.10").unwrap();
        assert_eq!(format_value(&v).as_deref(), Some("-0.10"));
    }
}
