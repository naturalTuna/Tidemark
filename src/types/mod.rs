//! SQL data types, values, and their on-disk encoding.
//!
//! Fixed-width types are little-endian. Variable-length types use the
//! [`varlena`] framing. Values are packed with no alignment padding and are
//! decoded byte-wise.

pub mod array;
pub mod json;
pub mod jsonb;
pub mod numeric;
pub mod stored;
pub mod varlena;
pub mod zone;

use std::fmt;

pub use array::{Array, Elem};
pub use json::Json;
pub use jsonb::Jsonb;
pub use numeric::{Numeric, NumericError};
pub use stored::Stored;

/// Errors from value validation and (de)serialization.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TypeError {
    #[error("value of kind {found} does not match type {expected}")]
    TypeMismatch {
        expected: DataType,
        found: &'static str,
    },

    #[error("value too long for type character varying({max})")]
    StringTooLong { max: u32 },

    #[error("value of {found} characters does not fill type character({len})")]
    BadCharLength { len: u32, found: usize },

    #[error("invalid byte sequence for encoding \"UTF8\": 0x00")]
    NulInText,

    #[error("value of {len} bytes exceeds the varlena limit")]
    ValueTooLarge { len: usize },

    #[error("invalid byte sequence for encoding \"UTF8\"")]
    InvalidUtf8,

    #[error("truncated value")]
    Truncated,

    /// A compressed value or a pointer where the value itself is needed.
    #[error("stored value used without reading it")]
    Unread,

    #[error("corrupt value: {0}")]
    Corrupt(&'static str),

    #[error(transparent)]
    Numeric(#[from] NumericError),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, TypeError>;

/// Days since 2000-01-01 (PostgreSQL's date epoch).
pub type DateDays = i32;

/// Microseconds since 2000-01-01 00:00:00 (PostgreSQL's timestamp epoch).
pub type TimestampMicros = i64;

/// A column data type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataType {
    Int2,
    Int4,
    Int8,
    Bool,
    Float8,
    Date,
    Timestamp,
    /// A moment, kept as its UTC time.
    TimestampTz,
    Text,
    /// `VARCHAR(n)` limits the length in characters; `None` is unlimited.
    Varchar(Option<u32>),
    /// `CHAR(n)`: always `n` characters, padded with spaces that comparisons
    /// ignore. `None` (PostgreSQL's `bpchar`) is any length.
    Char(Option<u32>),
    /// `NUMERIC(precision, scale)`; `None` is unconstrained.
    Numeric(Option<(i32, i32)>),
    Uuid,
    Bytea,
    /// JSON, kept as the text it was given as.
    Json,
    /// JSON, kept as what the text says.
    Jsonb,
    /// Of one dimension.
    Array(Elem),
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataType::Int2 => f.write_str("smallint"),
            DataType::Int4 => f.write_str("integer"),
            DataType::Int8 => f.write_str("bigint"),
            DataType::Bool => f.write_str("boolean"),
            DataType::Float8 => f.write_str("double precision"),
            DataType::Date => f.write_str("date"),
            DataType::Timestamp => f.write_str("timestamp without time zone"),
            DataType::TimestampTz => f.write_str("timestamp with time zone"),
            DataType::Text => f.write_str("text"),
            DataType::Varchar(None) => f.write_str("character varying"),
            DataType::Varchar(Some(n)) => write!(f, "character varying({n})"),
            DataType::Char(None) => f.write_str("bpchar"),
            DataType::Char(Some(n)) => write!(f, "character({n})"),
            DataType::Uuid => f.write_str("uuid"),
            DataType::Bytea => f.write_str("bytea"),
            DataType::Json => f.write_str("json"),
            DataType::Jsonb => f.write_str("jsonb"),
            DataType::Numeric(None) => f.write_str("numeric"),
            DataType::Numeric(Some((p, s))) => write!(f, "numeric({p},{s})"),
            DataType::Array(e) if e.is_vector() => f.write_str(match e.ty() {
                DataType::Int2 => "int2vector",
                _ => "oidvector",
            }),
            DataType::Array(e) => write!(f, "{}[]", e.ty()),
        }
    }
}

/// A single datum. `Varchar` columns hold `Value::Text`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int2(i16),
    Int4(i32),
    Int8(i64),
    Bool(bool),
    Float8(f64),
    Date(DateDays),
    Timestamp(TimestampMicros),
    TimestampTz(TimestampMicros),
    Text(String),
    /// Of a `Char` column, with its padding (see [`unpadded`]).
    Bpchar(String),
    Numeric(Numeric),
    Uuid([u8; 16]),
    Bytea(Vec<u8>),
    /// Valid JSON.
    Json(String),
    Jsonb(Jsonb),
    Array(Box<Array>),
    /// Of a column of variable length: compressed, or not in the row at all,
    /// and not read yet. Scans read what a statement looks at, so no
    /// expression meets one.
    Stored(Stored),
}

/// A CHAR value without its trailing spaces, which do not count.
pub fn unpadded(s: &str) -> &str {
    s.trim_end_matches(' ')
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Int2(_) => "int2",
            Value::Int4(_) => "int4",
            Value::Int8(_) => "int8",
            Value::Bool(_) => "bool",
            Value::Float8(_) => "float8",
            Value::Date(_) => "date",
            Value::Timestamp(_) => "timestamp",
            Value::TimestampTz(_) => "timestamptz",
            Value::Text(_) => "text",
            Value::Bpchar(_) => "bpchar",
            Value::Numeric(_) => "numeric",
            Value::Uuid(_) => "uuid",
            Value::Bytea(_) => "bytea",
            Value::Json(_) => "json",
            Value::Jsonb(_) => "jsonb",
            Value::Array(_) => "array",
            Value::Stored(_) => "stored",
        }
    }
}

impl DataType {
    /// PostgreSQL type OID (fixed to PG's values; sent in RowDescription).
    pub fn oid(&self) -> u32 {
        match self {
            DataType::Bool => 16,
            DataType::Bytea => 17,
            DataType::Json => 114,
            DataType::Jsonb => 3802,
            DataType::Uuid => 2950,
            DataType::Int8 => 20,
            DataType::Int2 => 21,
            DataType::Int4 => 23,
            DataType::Text => 25,
            DataType::Float8 => 701,
            DataType::Char(_) => 1042,
            DataType::Varchar(_) => 1043,
            DataType::Date => 1082,
            DataType::Timestamp => 1114,
            DataType::TimestampTz => 1184,
            DataType::Numeric(_) => 1700,
            DataType::Array(e) => e.array_oid(),
        }
    }

    /// The length or precision of the type as a number, -1 without one.
    pub fn typmod(&self) -> i32 {
        match self {
            DataType::Varchar(Some(n)) | DataType::Char(Some(n)) => *n as i32,
            DataType::Numeric(Some((p, s))) => numeric::typmod_encode(*p, *s),
            DataType::Array(e) => e.typmod(),
            _ => -1,
        }
    }

    /// PostgreSQL's atttypmod of the type.
    pub fn wire_typmod(&self) -> i32 {
        match self {
            DataType::Varchar(Some(n)) | DataType::Char(Some(n)) => {
                i32::try_from(*n).map_or(-1, |n| n.saturating_add(4))
            }
            DataType::Array(e) => e.ty().wire_typmod(),
            t => t.typmod(),
        }
    }

    /// The type with this OID and [`DataType::typmod`].
    pub fn from_oid(oid: u32, typmod: i32) -> Option<Self> {
        let length = (typmod >= 0).then_some(typmod as u32);
        Some(match oid {
            16 => DataType::Bool,
            17 => DataType::Bytea,
            114 => DataType::Json,
            3802 => DataType::Jsonb,
            2950 => DataType::Uuid,
            20 => DataType::Int8,
            21 => DataType::Int2,
            23 => DataType::Int4,
            25 => DataType::Text,
            701 => DataType::Float8,
            1042 => DataType::Char(length),
            1043 => DataType::Varchar(length),
            1082 => DataType::Date,
            1114 => DataType::Timestamp,
            1184 => DataType::TimestampTz,
            1700 => DataType::Numeric(numeric::typmod_decode(typmod)),
            _ => DataType::Array(Elem::of_array(oid, typmod)?),
        })
    }

    /// Encoded size of a fixed-width type, `None` for varlena types.
    pub fn fixed_len(&self) -> Option<usize> {
        match self {
            DataType::Bool => Some(1),
            DataType::Int2 => Some(2),
            DataType::Int4 | DataType::Date => Some(4),
            DataType::Int8 | DataType::Float8 | DataType::Timestamp | DataType::TimestampTz => {
                Some(8)
            }
            DataType::Uuid => Some(16),
            DataType::Text
            | DataType::Varchar(_)
            | DataType::Char(_)
            | DataType::Numeric(_)
            | DataType::Bytea
            | DataType::Json
            | DataType::Jsonb
            | DataType::Array(_) => None,
        }
    }

    /// Checks that `v` is storable in this type. `Null` is always accepted
    /// (NOT NULL is a constraint, checked elsewhere).
    pub fn validate(&self, v: &Value) -> Result<()> {
        match (self, v) {
            (_, Value::Null)
            | (DataType::Int2, Value::Int2(_))
            | (DataType::Int4, Value::Int4(_))
            | (DataType::Int8, Value::Int8(_))
            | (DataType::Bool, Value::Bool(_))
            | (DataType::Float8, Value::Float8(_))
            | (DataType::Date, Value::Date(_))
            | (DataType::Timestamp, Value::Timestamp(_))
            | (DataType::TimestampTz, Value::TimestampTz(_)) => Ok(()),
            (DataType::Uuid, Value::Uuid(_)) => Ok(()),
            (DataType::Bytea, Value::Bytea(b)) if b.len() > varlena::MAX_VARLENA_LEN => {
                Err(TypeError::ValueTooLarge { len: b.len() })
            }
            (DataType::Bytea, Value::Bytea(_)) => Ok(()),
            (DataType::Json, Value::Json(s)) if s.len() > varlena::MAX_VARLENA_LEN => {
                Err(TypeError::ValueTooLarge { len: s.len() })
            }
            (DataType::Json, Value::Json(_)) => Ok(()),
            (DataType::Jsonb, Value::Jsonb(j)) => match j.as_bytes().len() {
                len if len > varlena::MAX_VARLENA_LEN => Err(TypeError::ValueTooLarge { len }),
                _ => Ok(()),
            },
            (DataType::Text | DataType::Varchar(_), Value::Text(s))
            | (DataType::Char(_), Value::Bpchar(s)) => {
                if s.contains('\0') {
                    return Err(TypeError::NulInText);
                }
                if let DataType::Varchar(Some(max)) = self
                    && s.chars().count() > *max as usize
                {
                    return Err(TypeError::StringTooLong { max: *max });
                }
                if let DataType::Char(Some(len)) = self {
                    let found = s.chars().count();
                    if found != *len as usize {
                        return Err(TypeError::BadCharLength { len: *len, found });
                    }
                }
                if s.len() > varlena::MAX_VARLENA_LEN {
                    return Err(TypeError::ValueTooLarge { len: s.len() });
                }
                Ok(())
            }
            (DataType::Numeric(typmod), Value::Numeric(n)) => {
                // The SQL layer coerces to the typmod; here the value must
                // already be in that form.
                if let Some((p, s)) = typmod {
                    let c = n.apply_typmod(*p, *s)?;
                    if c.to_string() != n.to_string() {
                        return Err(TypeError::Corrupt("numeric not coerced to its typmod"));
                    }
                }
                Ok(())
            }
            (DataType::Array(e), Value::Array(a)) => a.validate(*e),
            // Checked before it was compressed or moved out.
            (_, Value::Stored(_)) if self.fixed_len().is_none() => Ok(()),
            _ => Err(TypeError::TypeMismatch {
                expected: *self,
                found: v.kind(),
            }),
        }
    }

    /// Encoded size of a non-null value that passed `validate`.
    pub fn encoded_len(&self, v: &Value) -> usize {
        match (self.fixed_len(), v) {
            (Some(n), _) => n,
            (None, Value::Text(s) | Value::Bpchar(s)) => varlena::encoded_len(s.len()),
            (None, Value::Bytea(b)) => varlena::encoded_len(b.len()),
            (None, Value::Json(s)) => varlena::encoded_len(s.len()),
            (None, Value::Jsonb(j)) => varlena::encoded_len(j.as_bytes().len()),
            (None, Value::Numeric(n)) => varlena::encoded_len(n.encoded_len()),
            (None, Value::Array(a)) => match self {
                DataType::Array(e) => varlena::encoded_len(a.encoded_len(*e)),
                _ => 0,
            },
            (None, Value::Stored(s)) => s.as_bytes().len(),
            (None, _) => 0,
        }
    }

    /// Validates and appends a non-null value.
    pub fn encode(&self, v: &Value, out: &mut Vec<u8>) -> Result<()> {
        self.validate(v)?;
        match v {
            Value::Null => {
                return Err(TypeError::TypeMismatch {
                    expected: *self,
                    found: "null",
                });
            }
            Value::Int2(x) => out.extend_from_slice(&x.to_le_bytes()),
            Value::Int4(x) | Value::Date(x) => out.extend_from_slice(&x.to_le_bytes()),
            Value::Int8(x) | Value::Timestamp(x) | Value::TimestampTz(x) => {
                out.extend_from_slice(&x.to_le_bytes())
            }
            Value::Bool(b) => out.push(u8::from(*b)),
            Value::Float8(x) => out.extend_from_slice(&x.to_bits().to_le_bytes()),
            Value::Text(s) | Value::Bpchar(s) | Value::Json(s) => {
                varlena::encode(s.as_bytes(), out)?;
            }
            Value::Jsonb(j) => varlena::encode(j.as_bytes(), out)?,
            Value::Uuid(u) => out.extend_from_slice(u),
            Value::Bytea(b) => varlena::encode(b, out)?,
            Value::Numeric(n) => {
                let mut payload = Vec::with_capacity(n.encoded_len());
                n.encode(&mut payload);
                varlena::encode(&payload, out)?;
            }
            Value::Array(a) => {
                let DataType::Array(e) = self else {
                    return Err(TypeError::Corrupt("array of another type"));
                };
                let mut payload = Vec::with_capacity(a.encoded_len(*e));
                a.encode(*e, &mut payload)?;
                varlena::encode(&payload, out)?;
            }
            Value::Stored(s) => out.extend_from_slice(s.as_bytes()),
        }
        Ok(())
    }

    /// The number of bytes the non-null value at the start of `buf` takes,
    /// without decoding it.
    pub fn skip(&self, buf: &[u8]) -> Result<usize> {
        match self.fixed_len() {
            Some(n) if n <= buf.len() => Ok(n),
            Some(_) => Err(TypeError::Truncated),
            None if buf.first().is_some_and(|&b| stored::is_stored(b)) => {
                let len = stored::encoded_len(buf)?;
                buf.get(..len).ok_or(TypeError::Truncated)?;
                Ok(len)
            }
            None => Ok(varlena::decode(buf)?.1),
        }
    }

    /// As [`DataType::decode`], into `out`, whose memory a text reuses.
    /// Returns the number of bytes consumed.
    pub fn decode_into(&self, buf: &[u8], out: &mut Value) -> Result<usize> {
        match (self, &mut *out) {
            (DataType::Text | DataType::Varchar(_), Value::Text(s))
                if buf.first().is_some_and(|&b| !stored::is_stored(b)) =>
            {
                let (data, used) = varlena::decode(buf)?;
                let text = std::str::from_utf8(data).map_err(|_| TypeError::InvalidUtf8)?;
                s.clear();
                s.push_str(text);
                Ok(used)
            }
            (DataType::Jsonb, Value::Jsonb(j))
                if buf.first().is_some_and(|&b| !stored::is_stored(b)) =>
            {
                let (data, used) = varlena::decode(buf)?;
                j.read_into(data)?;
                Ok(used)
            }
            // The usual types of numbers, in a place that held one before.
            (DataType::Int4, Value::Int4(x)) => {
                *x = i32::from_le_bytes(*buf.first_chunk().ok_or(TypeError::Truncated)?);
                Ok(4)
            }
            (DataType::Int8, Value::Int8(x)) | (DataType::Timestamp, Value::Timestamp(x)) => {
                *x = i64::from_le_bytes(*buf.first_chunk().ok_or(TypeError::Truncated)?);
                Ok(8)
            }
            _ => {
                let (v, used) = self.decode(buf)?;
                *out = v;
                Ok(used)
            }
        }
    }

    /// Decodes one non-null value at the start of `buf`; one that is
    /// compressed or not in the row stays unread ([`Value::Stored`]).
    /// Returns the value and the number of bytes consumed.
    pub fn decode(&self, buf: &[u8]) -> Result<(Value, usize)> {
        if let Some(n) = self.fixed_len() {
            let b = buf.get(..n).ok_or(TypeError::Truncated)?;
            let v = match self {
                DataType::Bool => match b[0] {
                    0 => Value::Bool(false),
                    1 => Value::Bool(true),
                    _ => return Err(TypeError::Corrupt("bool byte")),
                },
                DataType::Int2 => Value::Int2(i16::from_le_bytes([b[0], b[1]])),
                DataType::Int4 => Value::Int4(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                DataType::Int8 => Value::Int8(i64::from_le_bytes(arr8(b))),
                DataType::Float8 => Value::Float8(f64::from_bits(u64::from_le_bytes(arr8(b)))),
                DataType::Date => Value::Date(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                DataType::Timestamp => Value::Timestamp(i64::from_le_bytes(arr8(b))),
                DataType::TimestampTz => Value::TimestampTz(i64::from_le_bytes(arr8(b))),
                DataType::Uuid => {
                    let mut u = [0; 16];
                    u.copy_from_slice(b);
                    Value::Uuid(u)
                }
                DataType::Text
                | DataType::Varchar(_)
                | DataType::Char(_)
                | DataType::Numeric(_)
                | DataType::Bytea
                | DataType::Json
                | DataType::Jsonb
                | DataType::Array(_) => {
                    return Err(TypeError::Corrupt("varlena type with fixed length"));
                }
            };
            return Ok((v, n));
        }
        if buf.first().is_some_and(|&b| stored::is_stored(b)) {
            let s = Stored::decode(buf)?;
            let used = s.as_bytes().len();
            return Ok((Value::Stored(s), used));
        }
        let (data, used) = varlena::decode(buf)?;
        Ok((self.from_payload(data)?, used))
    }

    /// The value of this type of variable length whose data (what a varlena
    /// carries) is `data`.
    pub fn from_payload(&self, data: &[u8]) -> Result<Value> {
        let text = || std::str::from_utf8(data).map_err(|_| TypeError::InvalidUtf8);
        Ok(match self {
            DataType::Numeric(_) => Value::Numeric(Numeric::decode(data)?),
            DataType::Bytea => Value::Bytea(data.to_vec()),
            DataType::Jsonb => Value::Jsonb(Jsonb::from_payload(data)?),
            DataType::Array(e) => Value::Array(Box::new(Array::decode(*e, data)?)),
            DataType::Char(_) => Value::Bpchar(text()?.to_owned()),
            DataType::Json => Value::Json(text()?.to_owned()),
            DataType::Text | DataType::Varchar(_) => Value::Text(text()?.to_owned()),
            _ => return Err(TypeError::Corrupt("stored value of fixed length")),
        })
    }

    /// What a varlena of the value would carry; `None` for a type of fixed
    /// length, NULL, and a value that is stored in another way already.
    pub fn payload(&self, v: &Value) -> Result<Option<Vec<u8>>> {
        if self.fixed_len().is_some() || matches!(v, Value::Null | Value::Stored(_)) {
            return Ok(None);
        }
        let mut b = Vec::with_capacity(self.encoded_len(v));
        self.encode(v, &mut b)?;
        let len = varlena::decode(&b)?.0.len();
        b.drain(..b.len() - len);
        Ok(Some(b))
    }
}

fn arr8(b: &[u8]) -> [u8; 8] {
    [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn oids_match_postgres() {
        assert_eq!(DataType::Bool.oid(), 16);
        assert_eq!(DataType::Bytea.oid(), 17);
        assert_eq!(DataType::Uuid.oid(), 2950);
        assert_eq!(DataType::Int8.oid(), 20);
        assert_eq!(DataType::Int2.oid(), 21);
        assert_eq!(DataType::Int4.oid(), 23);
        assert_eq!(DataType::Text.oid(), 25);
        assert_eq!(DataType::Float8.oid(), 701);
        assert_eq!(DataType::Varchar(Some(3)).oid(), 1043);
        assert_eq!(DataType::Char(Some(3)).oid(), 1042);
        assert_eq!(DataType::Date.oid(), 1082);
        assert_eq!(DataType::Timestamp.oid(), 1114);
        assert_eq!(DataType::TimestampTz.oid(), 1184);
        assert_eq!(DataType::Numeric(None).oid(), 1700);
    }

    #[test]
    fn numeric_typmod_must_be_applied() {
        let t = DataType::Numeric(Some((4, 2)));
        let n = |s: &str| Value::Numeric(Numeric::parse(s).unwrap());
        t.validate(&n("12.30")).unwrap();
        assert!(t.validate(&n("12.3")).is_err()); // not rounded to scale 2
        assert!(t.validate(&n("123.00")).is_err());
        DataType::Numeric(None).validate(&n("12.3")).unwrap();
        assert!(DataType::Numeric(None).validate(&Value::Int4(1)).is_err());
    }

    #[test]
    fn varchar_counts_characters() {
        let t = DataType::Varchar(Some(3));
        t.validate(&Value::Text("한글자".into())).unwrap(); // 3 chars, 9 bytes
        assert_eq!(
            t.validate(&Value::Text("abcd".into())),
            Err(TypeError::StringTooLong { max: 3 })
        );
        DataType::Varchar(None)
            .validate(&Value::Text("x".repeat(10_000)))
            .unwrap();
    }

    #[test]
    fn char_values_fill_the_type() {
        let t = DataType::Char(Some(3));
        t.validate(&Value::Bpchar("한  ".into())).unwrap();
        assert!(t.validate(&Value::Bpchar("ab".into())).is_err());
        assert!(t.validate(&Value::Text("abc".into())).is_err());
        DataType::Char(None)
            .validate(&Value::Bpchar("ab ".into()))
            .unwrap();
        assert_eq!(unpadded("a b  "), "a b");
    }

    #[test]
    fn rejects_nul_and_mismatch() {
        assert_eq!(
            DataType::Text.validate(&Value::Text("a\0b".into())),
            Err(TypeError::NulInText)
        );
        assert!(matches!(
            DataType::Int4.validate(&Value::Int8(1)),
            Err(TypeError::TypeMismatch { .. })
        ));
        DataType::Int4.validate(&Value::Null).unwrap();
        assert!(
            DataType::Int4
                .encode(&Value::Null, &mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn fixed_encodings() {
        let mut out = Vec::new();
        DataType::Int4.encode(&Value::Int4(-2), &mut out).unwrap();
        DataType::Bool.encode(&Value::Bool(true), &mut out).unwrap();
        DataType::Timestamp
            .encode(&Value::Timestamp(1), &mut out)
            .unwrap();
        assert_eq!(out, [0xFE, 0xFF, 0xFF, 0xFF, 1, 1, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn decode_errors() {
        assert_eq!(DataType::Int8.decode(&[1, 2, 3]), Err(TypeError::Truncated));
        assert!(matches!(
            DataType::Bool.decode(&[2]),
            Err(TypeError::Corrupt(_))
        ));
        assert_eq!(
            DataType::Text.decode(&[2, 0xC3, 0x28]),
            Err(TypeError::InvalidUtf8)
        );
    }

    fn typed_value() -> impl Strategy<Value = (DataType, Value)> {
        prop_oneof![
            any::<i16>().prop_map(|x| (DataType::Int2, Value::Int2(x))),
            any::<i32>().prop_map(|x| (DataType::Int4, Value::Int4(x))),
            any::<i64>().prop_map(|x| (DataType::Int8, Value::Int8(x))),
            any::<bool>().prop_map(|x| (DataType::Bool, Value::Bool(x))),
            any::<[u8; 16]>().prop_map(|x| (DataType::Uuid, Value::Uuid(x))),
            prop::collection::vec(any::<u8>(), 0..300)
                .prop_map(|x| (DataType::Bytea, Value::Bytea(x))),
            any::<f64>().prop_map(|x| (DataType::Float8, Value::Float8(x))),
            any::<i32>().prop_map(|x| (DataType::Date, Value::Date(x))),
            any::<i64>().prop_map(|x| (DataType::Timestamp, Value::Timestamp(x))),
            any::<i64>().prop_map(|x| (DataType::TimestampTz, Value::TimestampTz(x))),
            "[^\u{0}]{0,300}".prop_map(|s| (DataType::Text, Value::Text(s))),
            "[^\u{0}]{0,20}".prop_map(|s| (DataType::Varchar(Some(20)), Value::Text(s))),
            "[^\u{0}]{4}".prop_map(|s| (DataType::Char(Some(4)), Value::Bpchar(s))),
            (any::<bool>(), "[0-9]{1,40}", "[0-9]{0,40}").prop_map(|(neg, i, f)| {
                let s = format!("{}{i}.{f}", if neg { "-" } else { "" });
                (
                    DataType::Numeric(None),
                    Value::Numeric(Numeric::parse(&s).unwrap()),
                )
            }),
            Just((DataType::Numeric(None), Value::Numeric(Numeric::NaN))),
        ]
    }

    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Float8(x), Value::Float8(y)) => x.to_bits() == y.to_bits(),
            (Value::Numeric(x), Value::Numeric(y)) => x.to_string() == y.to_string(),
            _ => a == b,
        }
    }

    proptest! {
        #[test]
        fn sequence_roundtrip(vals in prop::collection::vec(typed_value(), 0..20)) {
            let mut out = Vec::new();
            for (t, v) in &vals {
                let before = out.len();
                t.encode(v, &mut out).unwrap();
                prop_assert_eq!(out.len() - before, t.encoded_len(v));
            }
            let mut pos = 0;
            let mut reused = Value::Text("before".into());
            for (t, v) in &vals {
                let (got, used) = t.decode(&out[pos..]).unwrap();
                prop_assert!(same(&got, v), "{:?} != {:?}", got, v);
                prop_assert_eq!(t.skip(&out[pos..]).unwrap(), used);
                // Over a value of another type, and over one of its own.
                for _ in 0..2 {
                    prop_assert_eq!(t.decode_into(&out[pos..], &mut reused).unwrap(), used);
                    prop_assert!(same(&reused, v), "{:?} != {:?}", reused, v);
                }
                pos += used;
            }
            prop_assert_eq!(pos, out.len());
        }

        #[test]
        fn truncated_input_never_panics((t, v) in typed_value(), cut in 0usize..400) {
            let mut out = Vec::new();
            t.encode(&v, &mut out).unwrap();
            let cut = cut.min(out.len());
            let r = t.decode(&out[..cut]);
            if cut < out.len() {
                prop_assert!(r.is_err());
                prop_assert!(t.skip(&out[..cut]).is_err());
                prop_assert!(t.decode_into(&out[..cut], &mut v.clone()).is_err());
            }
        }
    }
}
