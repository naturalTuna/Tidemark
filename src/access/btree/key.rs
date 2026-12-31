//! Memcomparable index key encoding: comparing encoded keys with `memcmp`
//! gives the same order as comparing the typed values.
//!
//! Per attribute, a marker byte (`0x01` value, `0x02` NULL: NULLS LAST)
//! followed by the value:
//!
//! | type                 | encoding                                          |
//! |----------------------|---------------------------------------------------|
//! | INT2/4/8, DATE,       |                                                   |
//! | TIMESTAMP[TZ]        | big-endian with the sign bit flipped              |
//! | BOOL                 | `0x00` / `0x01`                                   |
//! | FLOAT8               | -0 → 0 and NaN → one NaN, then: positive → flip   |
//! |                      | sign bit, negative → flip all bits (NaN greatest) |
//! | TEXT/VARCHAR         | bytes + `0x00` (text never contains NUL; C order) |
//! | CHAR                 | the same without its trailing spaces              |
//! | UUID                 | its 16 bytes                                      |
//! | BYTEA                | bytes with `0x00` as `0x00 0xFF`, then `0x00 0x01`|
//! | NUMERIC              | class byte; finite non-zero values add the weight |
//! |                      | (BE i16, sign flipped), digits as BE u16 of d + 1 |
//! |                      | and `0x0000`; negative values invert those bytes  |
//!
//! A descending attribute ([`KeyOrder`]) has the bytes of its value inverted
//! (no value's encoding is a prefix of another's, so this reverses the
//! order), and NULLS FIRST gives NULL the marker `0x00`. Only ascending keys
//! are ever decoded.
//!
//! Float semantics match PostgreSQL: -0 equals 0, NaN equals NaN and sorts
//! above every other value. Decoding returns the normalized value.
//! NUMERIC keys leave out the display scale (1.0 and 1.00 are one key, as in
//! PostgreSQL's btree); decoding gives the smallest scale showing all digits.
//!
//! Index entries append the heap TID (block u32 BE, slot u16 BE) so every
//! entry is unique and duplicates are ordered by TID.

use crate::access::tuple::Tid;
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;
use crate::types::json::Members;
use crate::types::jsonb::{Kind, Part};
use crate::types::{Array, DataType, Elem, Json, Numeric, TypeError, Value, unpadded};

/// Marker for a non-null attribute.
const NOT_NULL: u8 = 0x01;
/// The end of an array's elements; below the markers of an element.
const ARRAY_END: u8 = 0x00;
/// Marker for NULL; larger than `NOT_NULL`, so NULLS LAST.
const NULL: u8 = 0x02;
/// Marker for NULL under NULLS FIRST.
const NULL_FIRST: u8 = 0x00;
/// Terminator of a text value.
const TEXT_END: u8 = 0x00;

/// After a `0x00` in a BYTEA value: the byte itself, or the end.
const BYTEA_ZERO: u8 = 0xFF;
const BYTEA_END: u8 = 0x01;

/// Encoded size of a TID suffix.
pub const TID_LEN: usize = 6;

const SIGN64: u64 = 1 << 63;
const SIGN32: u32 = 1 << 31;
const SIGN16: u16 = 1 << 15;
const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;

/// NUMERIC class bytes, in sort order.
const NUM_NEG_INF: u8 = 0x01;
const NUM_NEG: u8 = 0x02;
const NUM_ZERO: u8 = 0x03;
const NUM_POS: u8 = 0x04;
const NUM_POS_INF: u8 = 0x05;
const NUM_NAN: u8 = 0x06;

/// Errors from key encoding and decoding.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum KeyError {
    #[error(transparent)]
    Type(#[from] TypeError),

    #[error("expected {expected} key values, got {got}")]
    AttributeCountMismatch { expected: usize, got: usize },

    #[error("truncated key")]
    Truncated,

    #[error("corrupt key: {0}")]
    Corrupt(&'static str),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, KeyError>;

/// The order of an index on one of its columns; the default is ASC NULLS
/// LAST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyOrder {
    pub desc: bool,
    pub nulls_first: bool,
}

impl KeyOrder {
    /// The byte that parts the keys with a value in this column from those
    /// with NULL: the latter are below it under NULLS FIRST, and not below
    /// it under NULLS LAST.
    pub fn null_fence(self) -> u8 {
        if self.nulls_first { NOT_NULL } else { NULL }
    }
}

/// Appends the encoding of `values` (one per attribute in `attrs`), all
/// ascending.
pub fn encode_key(attrs: &[DataType], values: &[Value], out: &mut Vec<u8>) -> Result<()> {
    encode_ordered_key(attrs, &[], values, out)
}

/// Appends the encoding of `values` (one per attribute in `attrs`) in an
/// index with the given order (the default for columns it leaves out).
pub fn encode_ordered_key(
    attrs: &[DataType],
    order: &[KeyOrder],
    values: &[Value],
    out: &mut Vec<u8>,
) -> Result<()> {
    if attrs.len() != values.len() {
        return Err(KeyError::AttributeCountMismatch {
            expected: attrs.len(),
            got: values.len(),
        });
    }
    for (i, (ty, v)) in attrs.iter().zip(values).enumerate() {
        encode_part(*ty, order.get(i).copied().unwrap_or_default(), v, out)?;
    }
    Ok(())
}

/// Appends the encoding of one column's value.
pub fn encode_part(ty: DataType, order: KeyOrder, v: &Value, out: &mut Vec<u8>) -> Result<()> {
    ty.validate(v)?;
    match v {
        Value::Null => {
            out.push(if order.nulls_first { NULL_FIRST } else { NULL });
            return Ok(());
        }
        _ => out.push(NOT_NULL),
    }
    let start = out.len();
    match v {
        Value::Null => {}
        Value::Int2(x) => out.extend_from_slice(&((*x as u16) ^ SIGN16).to_be_bytes()),
        Value::Int4(x) | Value::Date(x) => {
            out.extend_from_slice(&((*x as u32) ^ SIGN32).to_be_bytes());
        }
        Value::Int8(x) | Value::Timestamp(x) | Value::TimestampTz(x) => {
            out.extend_from_slice(&((*x as u64) ^ SIGN64).to_be_bytes());
        }
        Value::Bool(b) => out.push(u8::from(*b)),
        Value::Float8(x) => out.extend_from_slice(&float_key(*x).to_be_bytes()),
        Value::Text(s) => {
            out.extend_from_slice(s.as_bytes());
            out.push(TEXT_END);
        }
        Value::Bpchar(s) => {
            out.extend_from_slice(unpadded(s).as_bytes());
            out.push(TEXT_END);
        }
        Value::Uuid(u) => out.extend_from_slice(u),
        Value::Bytea(b) => {
            for &x in b {
                out.push(x);
                if x == 0 {
                    out.push(BYTEA_ZERO);
                }
            }
            out.extend_from_slice(&[0, BYTEA_END]);
        }
        Value::Numeric(n) => numeric_key(n, out),
        Value::Json(_) => return Err(KeyError::Corrupt("json has no order")),
        Value::Jsonb(j) => json_key(j.part(), out),
        Value::Stored(_) => return Err(TypeError::Unread.into()),
        Value::Array(a) => {
            let DataType::Array(elem) = ty else {
                return Err(KeyError::Corrupt("array of another type"));
            };
            array_key(elem.ty(), a, out)?;
        }
    }
    if order.desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
    Ok(())
}

/// Decodes a key from the start of `buf`.
/// Returns the values and the number of bytes consumed.
pub fn decode_key(attrs: &[DataType], buf: &[u8]) -> Result<(Vec<Value>, usize)> {
    let mut pos = 0;
    let mut values = Vec::with_capacity(attrs.len());
    for ty in attrs {
        let marker = *buf.get(pos).ok_or(KeyError::Truncated)?;
        pos += 1;
        match marker {
            NULL => {
                values.push(Value::Null);
                continue;
            }
            NOT_NULL => {}
            _ => return Err(KeyError::Corrupt("null marker")),
        }
        let rest = &buf[pos..];
        let (v, used) = match ty {
            DataType::Int2 => {
                let b = rest.get(..2).ok_or(KeyError::Truncated)?;
                let u = u16::from_be_bytes([b[0], b[1]]) ^ SIGN16;
                (Value::Int2(u as i16), 2)
            }
            DataType::Int4 | DataType::Date => {
                let b = rest.get(..4).ok_or(KeyError::Truncated)?;
                let x = (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) ^ SIGN32) as i32;
                let v = match ty {
                    DataType::Date => Value::Date(x),
                    _ => Value::Int4(x),
                };
                (v, 4)
            }
            DataType::Int8 => (Value::Int8((be_u64(rest)? ^ SIGN64) as i64), 8),
            DataType::Timestamp => (Value::Timestamp((be_u64(rest)? ^ SIGN64) as i64), 8),
            DataType::TimestampTz => (Value::TimestampTz((be_u64(rest)? ^ SIGN64) as i64), 8),
            DataType::Bool => match rest.first() {
                Some(0) => (Value::Bool(false), 1),
                Some(1) => (Value::Bool(true), 1),
                Some(_) => return Err(KeyError::Corrupt("bool byte")),
                None => return Err(KeyError::Truncated),
            },
            DataType::Float8 => (Value::Float8(float_from_key(be_u64(rest)?)), 8),
            DataType::Text | DataType::Varchar(_) | DataType::Char(_) => {
                let end = rest
                    .iter()
                    .position(|&b| b == TEXT_END)
                    .ok_or(KeyError::Truncated)?;
                let s = std::str::from_utf8(&rest[..end]).map_err(|_| TypeError::InvalidUtf8)?;
                let s = s.to_owned();
                let v = match ty {
                    DataType::Char(_) => Value::Bpchar(s),
                    _ => Value::Text(s),
                };
                (v, end + 1)
            }
            DataType::Uuid => {
                let mut u = [0; 16];
                u.copy_from_slice(rest.get(..16).ok_or(KeyError::Truncated)?);
                (Value::Uuid(u), 16)
            }
            DataType::Bytea => bytea_from_key(rest)?,
            DataType::Numeric(_) => numeric_from_key(rest)?,
            DataType::Json => return Err(KeyError::Corrupt("json has no order")),
            DataType::Jsonb => {
                let mut left = rest;
                let j = json_from_key(&mut left, 0)?;
                (Value::Jsonb(j.into()), rest.len() - left.len())
            }
            DataType::Array(elem) => array_from_key(*elem, rest)?,
        };
        values.push(v);
        pos += used;
    }
    Ok((values, pos))
}

/// Appends the key form of an array: its elements, each after a byte that
/// says whether it is NULL, a byte below those, and the first subscript. So
/// an array sorts below those it is the start of.
fn array_key(ty: DataType, a: &Array, out: &mut Vec<u8>) -> Result<()> {
    for v in &a.items {
        encode_part(ty, KeyOrder::default(), v, out)?;
    }
    out.push(ARRAY_END);
    let lower = if a.items.is_empty() { 0 } else { a.lower };
    out.extend_from_slice(&((lower as u32) ^ SIGN32).to_be_bytes());
    Ok(())
}

fn array_from_key(elem: Elem, b: &[u8]) -> Result<(Value, usize)> {
    let mut items = Vec::new();
    let mut pos = 0;
    while *b.get(pos).ok_or(KeyError::Truncated)? != ARRAY_END {
        let (v, used) = decode_key(&[elem.ty()], &b[pos..])?;
        items.extend(v);
        pos += used;
    }
    let lower = b.get(pos + 1..pos + 5).ok_or(KeyError::Truncated)?;
    let lower = u32::from_be_bytes([lower[0], lower[1], lower[2], lower[3]]) ^ SIGN32;
    let mut a = Array::new(items);
    a.vector = elem.is_vector();
    if !a.items.is_empty() {
        a.lower = lower as i32;
    }
    Ok((Value::Array(Box::new(a)), pos + 5))
}

/// The first byte of the key form of a jsonb value and of each part of it,
/// in PostgreSQL's order; an empty array that is the whole value is below
/// all others.
const JSON_EMPTY: u8 = 0;
const JSON_NULL: u8 = 1;
const JSON_STRING: u8 = 2;
const JSON_NUMBER: u8 = 3;
const JSON_FALSE: u8 = 4;
const JSON_TRUE: u8 = 5;
const JSON_ARRAY: u8 = 6;
const JSON_OBJECT: u8 = 7;

/// Appends the key form of a jsonb value: containers start with the number
/// of their parts, by which they are ordered first.
pub(crate) fn json_key(j: Part<'_>, out: &mut Vec<u8>) {
    match j.kind {
        Kind::Array(items) if items.len() == 0 => out.push(JSON_EMPTY),
        _ => json_part_key(j, out),
    }
}

fn json_part_key(j: Part<'_>, out: &mut Vec<u8>) {
    let mut count = |tag: u8, n: usize| {
        out.push(tag);
        out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes());
    };
    match j.kind {
        Kind::Null => out.push(JSON_NULL),
        Kind::Bool(b) => out.push(if b { JSON_TRUE } else { JSON_FALSE }),
        Kind::Number(n) => {
            out.push(JSON_NUMBER);
            numeric_key(&n.get(), out);
        }
        Kind::String(s) => {
            out.push(JSON_STRING);
            out.extend_from_slice(s.as_bytes());
            out.push(TEXT_END);
        }
        Kind::Array(items) => {
            count(JSON_ARRAY, items.len());
            items.for_each(|i| json_part_key(i, out));
        }
        Kind::Object(members) => {
            count(JSON_OBJECT, members.len());
            for (k, v) in members {
                out.extend_from_slice(k.as_bytes());
                out.push(TEXT_END);
                json_part_key(v, out);
            }
        }
    }
}

/// Reads a value [`json_key`] wrote, and moves `b` behind it.
fn json_from_key(b: &mut &[u8], depth: usize) -> Result<Json> {
    fn text(b: &mut &[u8]) -> Result<String> {
        let end = b.iter().position(|&x| x == TEXT_END);
        let end = end.ok_or(KeyError::Truncated)?;
        let s = std::str::from_utf8(&b[..end]).map_err(|_| TypeError::InvalidUtf8)?;
        *b = &b[end + 1..];
        Ok(s.to_owned())
    }
    fn count(b: &mut &[u8]) -> Result<u32> {
        let (n, rest) = b.split_first_chunk().ok_or(KeyError::Truncated)?;
        *b = rest;
        Ok(u32::from_be_bytes(*n))
    }
    if depth > crate::types::json::MAX_DEPTH {
        return Err(KeyError::Corrupt("jsonb nesting"));
    }
    let (tag, rest) = b.split_first().ok_or(KeyError::Truncated)?;
    *b = rest;
    Ok(match *tag {
        JSON_EMPTY => Json::Array(Vec::new()),
        JSON_NULL => Json::Null,
        JSON_FALSE => Json::Bool(false),
        JSON_TRUE => Json::Bool(true),
        JSON_STRING => Json::String(text(b)?),
        JSON_NUMBER => {
            let (v, used) = numeric_from_key(b)?;
            *b = &b[used..];
            match v {
                Value::Numeric(n) => Json::Number(n),
                _ => return Err(KeyError::Corrupt("jsonb number")),
            }
        }
        JSON_ARRAY => {
            let n = count(b)?;
            let items = (0..n).map(|_| json_from_key(b, depth + 1));
            Json::Array(items.collect::<Result<_>>()?)
        }
        JSON_OBJECT => {
            let n = count(b)?;
            let members = (0..n).map(|_| Ok((text(b)?, json_from_key(b, depth + 1)?)));
            Json::Object(Members::new(members.collect::<Result<_>>()?))
        }
        _ => return Err(KeyError::Corrupt("jsonb tag")),
    })
}

fn bytea_from_key(b: &[u8]) -> Result<(Value, usize)> {
    let mut out = Vec::new();
    let mut it = b.iter().enumerate();
    while let Some((_, &x)) = it.next() {
        if x == 0 {
            match it.next() {
                Some((_, &BYTEA_ZERO)) => {}
                Some((i, &BYTEA_END)) => return Ok((Value::Bytea(out), i + 1)),
                Some(_) => return Err(KeyError::Corrupt("bytea escape")),
                None => break,
            }
        }
        out.push(x);
    }
    Err(KeyError::Truncated)
}

/// Appends a TID suffix (sorts by block, then slot).
pub fn encode_tid(tid: Tid, out: &mut Vec<u8>) {
    out.extend_from_slice(&tid.blk.0.to_be_bytes());
    out.extend_from_slice(&tid.slot.0.to_be_bytes());
}

/// Decodes a TID suffix of exactly [`TID_LEN`] bytes.
pub fn decode_tid(buf: &[u8]) -> Result<Tid> {
    if buf.len() != TID_LEN {
        return Err(KeyError::Corrupt("tid length"));
    }
    Ok(Tid {
        blk: BlockNumber(u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]])),
        slot: SlotId(u16::from_be_bytes([buf[4], buf[5]])),
    })
}

fn be_u64(b: &[u8]) -> Result<u64> {
    let b = b.get(..8).ok_or(KeyError::Truncated)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    Ok(u64::from_be_bytes(a))
}

/// Appends the key form of a NUMERIC (no null marker): equal values,
/// whatever their display scale, give equal bytes.
pub fn numeric_key(n: &Numeric, out: &mut Vec<u8>) {
    let Some((neg, weight, digits)) = n.parts() else {
        out.push(match n {
            Numeric::NaN => NUM_NAN,
            Numeric::PosInf => NUM_POS_INF,
            _ => NUM_NEG_INF,
        });
        return;
    };
    if digits.is_empty() {
        out.push(NUM_ZERO);
        return;
    }
    out.push(if neg { NUM_NEG } else { NUM_POS });
    let start = out.len();
    // weight fits i16 for every stored value
    out.extend_from_slice(&((weight as i16 as u16) ^ 0x8000).to_be_bytes());
    for &d in digits {
        out.extend_from_slice(&(d + 1).to_be_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    if neg {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

fn numeric_from_key(rest: &[u8]) -> Result<(Value, usize)> {
    let class = *rest.first().ok_or(KeyError::Truncated)?;
    let special = |n| Ok((Value::Numeric(n), 1));
    let neg = match class {
        NUM_NEG_INF => return special(Numeric::NegInf),
        NUM_POS_INF => return special(Numeric::PosInf),
        NUM_NAN => return special(Numeric::NaN),
        NUM_ZERO => return special(Numeric::zero()),
        NUM_NEG => true,
        NUM_POS => false,
        _ => return Err(KeyError::Corrupt("numeric class")),
    };
    let flip = if neg { 0xFFFF } else { 0 };
    let mut words = rest[1..].chunks(2).map(|c| match c {
        [a, b] => Ok(u16::from_be_bytes([*a, *b]) ^ flip),
        _ => Err(KeyError::Truncated),
    });
    let weight = i32::from((words.next().ok_or(KeyError::Truncated)?? ^ 0x8000) as i16);
    let mut digits = Vec::new();
    loop {
        match words.next().ok_or(KeyError::Truncated)?? {
            0 => break,
            d => digits.push(d - 1),
        }
    }
    let used = 1 + 2 * (digits.len() + 2);
    let n = Numeric::from_parts(neg, weight, digits, 0)
        .map_err(|_| KeyError::Corrupt("numeric digits"))?;
    let scale = n.natural_dscale();
    let n = n
        .round(scale)
        .map_err(|_| KeyError::Corrupt("numeric scale"))?;
    Ok((Value::Numeric(n), used))
}

fn float_key(x: f64) -> u64 {
    let bits = if x.is_nan() {
        CANONICAL_NAN
    } else if x == 0.0 {
        0 // -0 and +0 both become +0
    } else {
        x.to_bits()
    };
    if bits & SIGN64 == 0 {
        bits ^ SIGN64
    } else {
        !bits
    }
}

fn float_from_key(k: u64) -> f64 {
    let bits = if k & SIGN64 != 0 { k ^ SIGN64 } else { !k };
    f64::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::cmp::Ordering;

    fn enc(attrs: &[DataType], values: &[Value]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_key(attrs, values, &mut out).unwrap();
        out
    }

    /// Reference order with PostgreSQL semantics (NULLS LAST, NaN greatest,
    /// -0 == 0, text in byte order).
    fn cmp_value(a: &Value, b: &Value) -> Ordering {
        match (a, b) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            (Value::Int2(x), Value::Int2(y)) => x.cmp(y),
            (Value::Int4(x), Value::Int4(y)) | (Value::Date(x), Value::Date(y)) => x.cmp(y),
            (Value::Int8(x), Value::Int8(y))
            | (Value::Timestamp(x), Value::Timestamp(y))
            | (Value::TimestampTz(x), Value::TimestampTz(y)) => x.cmp(y),
            (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
            (Value::Float8(x), Value::Float8(y)) => match (x.is_nan(), y.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
            },
            (Value::Text(x), Value::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
            (Value::Bpchar(x), Value::Bpchar(y)) => {
                unpadded(x).as_bytes().cmp(unpadded(y).as_bytes())
            }
            (Value::Uuid(x), Value::Uuid(y)) => x.cmp(y),
            (Value::Bytea(x), Value::Bytea(y)) => x.cmp(y),
            (Value::Numeric(x), Value::Numeric(y)) => x.cmp(y),
            (Value::Jsonb(x), Value::Jsonb(y)) => x.part().compare(y.part()),
            (Value::Array(x), Value::Array(y)) => cmp_row(&x.items, &y.items)
                .then(x.items.len().cmp(&y.items.len()))
                .then(x.lower.cmp(&y.lower)),
            _ => panic!("mixed types"),
        }
    }

    fn cmp_row(a: &[Value], b: &[Value]) -> Ordering {
        a.iter()
            .zip(b)
            .map(|(x, y)| cmp_value(x, y))
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
    }

    #[test]
    fn integer_and_sign_order() {
        let t = [DataType::Int4];
        let keys: Vec<_> = [i32::MIN, -1, 0, 1, i32::MAX]
            .iter()
            .map(|&x| enc(&t, &[Value::Int4(x)]))
            .collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn float_special_values() {
        let t = [DataType::Float8];
        let k = |x: f64| enc(&t, &[Value::Float8(x)]);
        assert_eq!(k(-0.0), k(0.0));
        assert_eq!(k(f64::NAN), k(-f64::NAN));
        let ordered = [
            f64::NEG_INFINITY,
            -1.5,
            -f64::MIN_POSITIVE,
            0.0,
            2.0,
            f64::INFINITY,
            f64::NAN,
        ];
        let keys: Vec<_> = ordered.iter().map(|&x| k(x)).collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        let (v, _) = decode_key(&t, &k(-0.0)).unwrap();
        assert_eq!(v[0], Value::Float8(0.0));
        assert!(
            matches!(decode_key(&t, &k(f64::NAN)).unwrap().0[0], Value::Float8(x) if x.is_nan())
        );
    }

    #[test]
    fn nulls_last_and_text_prefix() {
        let t = [DataType::Text];
        let a = enc(&t, &[Value::Text("a".into())]);
        let ab = enc(&t, &[Value::Text("ab".into())]);
        let empty = enc(&t, &[Value::Text(String::new())]);
        let null = enc(&t, &[Value::Null]);
        assert!(empty < a && a < ab && ab < null);
        // A text attribute ending does not bleed into the next attribute.
        let t2 = [DataType::Text, DataType::Int4];
        assert!(
            enc(&t2, &[Value::Text("a".into()), Value::Int4(i32::MAX)])
                < enc(&t2, &[Value::Text("ab".into()), Value::Int4(i32::MIN)])
        );
    }

    #[test]
    fn numeric_order_prefixes_and_scale() {
        let t = [DataType::Numeric(None), DataType::Int4];
        let n = |s: &str| Value::Numeric(Numeric::parse(s).unwrap());
        let k = |s: &str, i: i32| enc(&t, &[n(s), Value::Int4(i)]);
        let ordered = [
            "-Infinity",
            "-10000",
            "-1.50001",
            "-1.5",
            "-0.0001",
            "0",
            "0.00001",
            "1.5",
            "1.50001",
            "9999",
            "10000",
            "Infinity",
            "NaN",
        ];
        for w in ordered.windows(2) {
            // The second attribute must not decide between different numerics.
            assert!(k(w[0], i32::MAX) < k(w[1], i32::MIN), "{} < {}", w[0], w[1]);
        }
        assert_eq!(k("1.5", 0), k("1.500", 0));
        let (v, used) = decode_key(&t, &k("-12.500", 7)).unwrap();
        assert_eq!(used, k("-12.500", 7).len());
        assert_eq!(v[0], n("-12.5"));
        let Value::Numeric(d) = &v[0] else { panic!() };
        assert_eq!(d.to_string(), "-12.5");
        assert!(matches!(decode_key(&t, &[1, 9]), Err(KeyError::Corrupt(_))));
        assert_eq!(
            decode_key(&t, &[1, 4, 0x80, 0, 0, 2]),
            Err(KeyError::Truncated)
        );
    }

    #[test]
    fn tid_suffix_orders_by_block_then_slot() {
        let tid = |b, s| Tid {
            blk: BlockNumber(b),
            slot: SlotId(s),
        };
        let e = |t| {
            let mut v = Vec::new();
            encode_tid(t, &mut v);
            v
        };
        assert!(e(tid(1, 65535)) < e(tid(2, 0)));
        assert!(e(tid(2, 0)) < e(tid(2, 1)));
        assert_eq!(decode_tid(&e(tid(7, 9))).unwrap(), tid(7, 9));
        assert!(decode_tid(&[0; 5]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            encode_key(&[DataType::Int4], &[], &mut Vec::new()),
            Err(KeyError::AttributeCountMismatch { .. })
        ));
        assert!(matches!(
            encode_key(
                &[DataType::Text],
                &[Value::Text("a\0".into())],
                &mut Vec::new()
            ),
            Err(KeyError::Type(TypeError::NulInText))
        ));
        assert_eq!(
            decode_key(&[DataType::Int8], &[1, 0, 0]),
            Err(KeyError::Truncated)
        );
        assert_eq!(
            decode_key(&[DataType::Text], &[1, b'a']),
            Err(KeyError::Truncated)
        );
        assert!(matches!(
            decode_key(&[DataType::Int4], &[9]),
            Err(KeyError::Corrupt(_))
        ));
    }

    fn scalar(ty: DataType) -> BoxedStrategy<Value> {
        let v: BoxedStrategy<Value> = match ty {
            DataType::Uuid => any::<[u8; 16]>().prop_map(Value::Uuid).boxed(),
            // Few distinct bytes, so that values share prefixes.
            DataType::Bytea => prop::collection::vec(
                prop_oneof![Just(0u8), Just(1), Just(255), any::<u8>()],
                0..6,
            )
            .prop_map(Value::Bytea)
            .boxed(),
            DataType::Int2 => any::<i16>().prop_map(Value::Int2).boxed(),
            DataType::Int4 => any::<i32>().prop_map(Value::Int4).boxed(),
            DataType::Int8 => any::<i64>().prop_map(Value::Int8).boxed(),
            DataType::Date => any::<i32>().prop_map(Value::Date).boxed(),
            DataType::Timestamp => any::<i64>().prop_map(Value::Timestamp).boxed(),
            DataType::TimestampTz => any::<i64>().prop_map(Value::TimestampTz).boxed(),
            DataType::Bool => any::<bool>().prop_map(Value::Bool).boxed(),
            DataType::Float8 => prop_oneof![
                any::<f64>(),
                Just(f64::NAN),
                Just(-0.0),
                Just(0.0),
                Just(f64::INFINITY),
                Just(f64::NEG_INFINITY),
            ]
            .prop_map(Value::Float8)
            .boxed(),
            DataType::Text | DataType::Varchar(_) => "[^\u{0}]{0,6}".prop_map(Value::Text).boxed(),
            DataType::Char(_) => "[ -#a]{0,4}".prop_map(Value::Bpchar).boxed(),
            DataType::Numeric(_) => prop_oneof![
                8 => (any::<bool>(), "[0-9]{1,12}", "[0-9]{0,12}").prop_map(|(neg, i, f)| {
                    let s = format!("{}{i}.{f}", if neg { "-" } else { "" });
                    Numeric::parse(&s).unwrap()
                }),
                1 => Just(Numeric::NaN),
                1 => Just(Numeric::PosInf),
                1 => Just(Numeric::NegInf),
            ]
            .prop_map(Value::Numeric)
            .boxed(),
            DataType::Json => unreachable!("json has no order"),
            DataType::Jsonb => crate::types::json::tests::any_json()
                .prop_map(|j| Value::Jsonb(j.into()))
                .boxed(),
            DataType::Array(e) => (prop::collection::vec(scalar(e.ty()), 0..4), -1i32..3)
                .prop_map(|(items, lower)| {
                    let mut a = Array::new(items);
                    if !a.items.is_empty() {
                        a.lower = lower;
                    }
                    Value::Array(Box::new(a))
                })
                .boxed(),
        };
        prop_oneof![9 => v, 1 => Just(Value::Null)].boxed()
    }

    fn schema() -> impl Strategy<Value = Vec<DataType>> {
        prop::collection::vec(
            prop_oneof![
                Just(DataType::Uuid),
                Just(DataType::Bytea),
                Just(DataType::Int2),
                Just(DataType::Int4),
                Just(DataType::Int8),
                Just(DataType::Date),
                Just(DataType::Timestamp),
                Just(DataType::TimestampTz),
                Just(DataType::Bool),
                Just(DataType::Float8),
                Just(DataType::Text),
                Just(DataType::Char(None)),
                Just(DataType::Numeric(None)),
                Just(DataType::Jsonb),
                Just(DataType::Array(Elem::INT2)),
                Just(DataType::Array(Elem::TEXT)),
                Just(DataType::Array(Elem::new(DataType::Bytea).unwrap())),
                Just(DataType::Array(Elem::new(DataType::Float8).unwrap())),
            ],
            1..4,
        )
    }

    fn rows() -> impl Strategy<Value = (Vec<DataType>, Vec<Value>, Vec<Value>)> {
        schema().prop_flat_map(|s| {
            let row = s.iter().map(|&t| scalar(t)).collect::<Vec<_>>();
            (Just(s), row.clone(), row)
        })
    }

    fn normalized(v: &Value) -> Value {
        match v {
            Value::Float8(x) if *x == 0.0 => Value::Float8(0.0),
            Value::Bpchar(s) => Value::Bpchar(unpadded(s).to_owned()),
            Value::Array(a) => {
                let mut a = a.clone();
                a.items = a.items.iter().map(normalized).collect();
                Value::Array(a)
            }
            other => other.clone(),
        }
    }

    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Float8(x), Value::Float8(y)) => {
                (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits()
            }
            (Value::Array(x), Value::Array(y)) => {
                x.lower == y.lower
                    && x.items.len() == y.items.len()
                    && x.items.iter().zip(&y.items).all(|(x, y)| same(x, y))
            }
            _ => a == b,
        }
    }

    proptest! {
        #[test]
        fn byte_order_matches_value_order((s, a, b) in rows()) {
            let (ka, kb) = (enc(&s, &a), enc(&s, &b));
            prop_assert_eq!(ka.cmp(&kb), cmp_row(&a, &b), "{:?} vs {:?}", a, b);
        }

        #[test]
        fn decode_roundtrip((s, a, _b) in rows(), tail in prop::collection::vec(any::<u8>(), 0..8)) {
            let mut k = enc(&s, &a);
            let len = k.len();
            k.extend_from_slice(&tail);
            let (vals, used) = decode_key(&s, &k).unwrap();
            prop_assert_eq!(used, len);
            for (got, want) in vals.iter().zip(&a) {
                prop_assert!(same(got, &normalized(want)), "{:?} vs {:?}", got, want);
            }
        }
    }

    #[test]
    fn ordered_keys_compare_as_asked() {
        let n = |s: &str| Value::Numeric(Numeric::parse(s).unwrap());
        let t = |s: &str| Value::Text(s.into());
        let cases: Vec<(DataType, Vec<Value>)> = vec![
            (
                DataType::Int4,
                vec![Value::Int4(-5), Value::Int4(0), Value::Int4(7)],
            ),
            (DataType::Text, vec![t(""), t("a"), t("ab"), t("b"), t("é")]),
            (
                DataType::Bytea,
                [&b""[..], b"\0", b"\0\0", b"\0a", b"a", b"a\0", b"\xff"]
                    .iter()
                    .map(|b| Value::Bytea(b.to_vec()))
                    .collect(),
            ),
            (
                DataType::Numeric(None),
                vec![n("-10.5"), n("-10"), n("0"), n("0.001"), n("10"), n("10.5")],
            ),
        ];
        for (ty, values) in cases {
            for (desc, nulls_first) in [(false, false), (false, true), (true, false), (true, true)]
            {
                let order = [KeyOrder { desc, nulls_first }, KeyOrder::default()];
                let mut want = values.clone();
                if desc {
                    want.reverse();
                }
                let at = if nulls_first { 0 } else { want.len() };
                want.insert(at, Value::Null);
                // A second column must not disturb the first one's order.
                let keys: Vec<Vec<u8>> = want
                    .iter()
                    .flat_map(|v| [i32::MIN, i32::MAX].map(|x| (v.clone(), Value::Int4(x))))
                    .map(|(v, x)| {
                        let mut k = Vec::new();
                        encode_ordered_key(&[ty, DataType::Int4], &order, &[v, x], &mut k).unwrap();
                        k
                    })
                    .collect();
                assert!(keys.is_sorted_by(|a, b| a < b), "{ty} {order:?}: {keys:?}");
            }
        }
    }
}
