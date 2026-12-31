//! Values as they are stored when that is not simply their bytes: compressed
//! in the row, or moved out of it (compressed or not) into the table's chunk
//! table (`access::toast`), with a pointer left in the row.
//!
//! ```text
//! inline   1100mmmm | raw length u32 | stored length u16 | data
//! pointer  1110mmmm | raw length u32 | stored length u32 | xid u64 | n u32
//! ```
//!
//! `mmmm` is the [`Method`]. The raw length is that of the data a plain
//! varlena would carry. A value moved out is named by the transaction that
//! wrote it and a number within that transaction, so names never repeat and
//! need no search for a free one (PostgreSQL draws OIDs and has to look
//! whether the table uses them already).
//!
//! Decoding a row leaves such values unread, as [`Value::Stored`]: only the
//! columns a statement looks at are worth the work, and an UPDATE passes the
//! others on as they are.
//!
//! [`Value::Stored`]: super::Value::Stored

use super::varlena::MAX_VARLENA_LEN;
use super::{Result, TypeError};
use crate::txn::Xid;

const INLINE_TAG: u8 = 0b1100_0000;
const POINTER_TAG: u8 = 0b1110_0000;
const TAG_MASK: u8 = 0b1111_0000;

const INLINE_HEADER: usize = 7;
/// Encoded size of a pointer.
pub const POINTER_LEN: usize = 21;

/// How the data is compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Plain,
    /// An LZ4 block.
    Lz4,
}

impl Method {
    fn from_bits(b: u8) -> Result<Self> {
        match b {
            0 => Ok(Method::Plain),
            1 => Ok(Method::Lz4),
            _ => Err(TypeError::Corrupt("unknown compression method")),
        }
    }

    fn bits(self) -> u8 {
        match self {
            Method::Plain => 0,
            Method::Lz4 => 1,
        }
    }
}

/// Where a value moved out of its row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub method: Method,
    /// Length of the value.
    pub raw_len: u32,
    /// Length of what is in the chunk table.
    pub stored_len: u32,
    /// The transaction that wrote it, and which of its values it is.
    pub xid: Xid,
    pub n: u32,
}

/// A value in one of the two forms, as encoded in a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored(Box<[u8]>);

/// The two forms, taken apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form<'a> {
    Inline {
        method: Method,
        raw_len: u32,
        data: &'a [u8],
    },
    Pointer(Pointer),
}

/// Whether the varlena starting with `first` has one of these forms.
pub fn is_stored(first: u8) -> bool {
    first >= INLINE_TAG
}

impl Stored {
    /// Data compressed by `method` to be kept in the row; `None` if it is too
    /// long for that.
    pub fn inline(method: Method, raw_len: usize, data: &[u8]) -> Option<Self> {
        let len = u16::try_from(data.len()).ok()?;
        let raw_len = u32::try_from(raw_len).ok()?;
        let mut b = Vec::with_capacity(INLINE_HEADER + data.len());
        b.push(INLINE_TAG | method.bits());
        b.extend_from_slice(&raw_len.to_le_bytes());
        b.extend_from_slice(&len.to_le_bytes());
        b.extend_from_slice(data);
        Some(Self(b.into()))
    }

    pub fn pointer(p: &Pointer) -> Self {
        let mut b = Vec::with_capacity(POINTER_LEN);
        b.push(POINTER_TAG | p.method.bits());
        b.extend_from_slice(&p.raw_len.to_le_bytes());
        b.extend_from_slice(&p.stored_len.to_le_bytes());
        b.extend_from_slice(&p.xid.0.to_le_bytes());
        b.extend_from_slice(&p.n.to_le_bytes());
        Self(b.into())
    }

    /// The one at the start of `buf`.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let b = buf.get(..encoded_len(buf)?).ok_or(TypeError::Truncated)?;
        parse(b)?;
        Ok(Self(b.into()))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn form(&self) -> Result<Form<'_>> {
        parse(&self.0)
    }

    /// Where the value is, if it is not in the row.
    pub fn as_pointer(&self) -> Option<Pointer> {
        match self.form() {
            Ok(Form::Pointer(p)) => Some(p),
            _ => None,
        }
    }

    /// Length of the value once read.
    pub fn raw_len(&self) -> usize {
        match self.form() {
            Ok(Form::Inline { raw_len, .. }) => raw_len as usize,
            Ok(Form::Pointer(p)) => p.raw_len as usize,
            Err(_) => 0,
        }
    }
}

/// Size of the encoded form at the start of `buf`.
pub fn encoded_len(buf: &[u8]) -> Result<usize> {
    match buf.first().map(|b| b & TAG_MASK) {
        Some(INLINE_TAG) => {
            let b = buf.get(5..7).ok_or(TypeError::Truncated)?;
            Ok(INLINE_HEADER + usize::from(u16::from_le_bytes([b[0], b[1]])))
        }
        Some(POINTER_TAG) => Ok(POINTER_LEN),
        Some(_) => Err(TypeError::Corrupt("varlena tag")),
        None => Err(TypeError::Truncated),
    }
}

fn parse(b: &[u8]) -> Result<Form<'_>> {
    if b.len() != encoded_len(b)? {
        return Err(TypeError::Truncated);
    }
    let method = Method::from_bits(b[0] & !TAG_MASK)?;
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let raw_len = u32_at(1);
    if raw_len as usize > MAX_VARLENA_LEN {
        return Err(TypeError::Corrupt("length of a stored value"));
    }
    Ok(if b[0] & TAG_MASK == INLINE_TAG {
        Form::Inline {
            method,
            raw_len,
            data: &b[INLINE_HEADER..],
        }
    } else {
        Form::Pointer(Pointer {
            method,
            raw_len,
            stored_len: u32_at(5),
            xid: Xid(u64::from(u32_at(9)) | u64::from(u32_at(13)) << 32),
            n: u32_at(17),
        })
    })
}

/// `raw` compressed, unless that saves less than an eighth: then reading it
/// would cost more than the space is worth.
pub fn compress(raw: &[u8]) -> Option<Vec<u8>> {
    let c = lz4_flex::block::compress(raw);
    (c.len() <= raw.len() - raw.len() / 8).then_some(c)
}

/// Undoes [`compress`], or returns `data` itself for [`Method::Plain`].
/// `raw_len` bytes must come out.
pub fn expand(method: Method, raw_len: usize, data: Vec<u8>) -> Result<Vec<u8>> {
    let raw = match method {
        Method::Plain => data,
        Method::Lz4 => {
            // No LZ4 block expands more than 255 times: a length beyond that
            // is damage, not to be believed with an allocation.
            if raw_len / 255 > data.len() {
                return Err(TypeError::Corrupt("length of a compressed value"));
            }
            let mut out = vec![0; raw_len];
            let n = lz4_flex::block::decompress_into(&data, &mut out)
                .map_err(|_| TypeError::Corrupt("compressed value"))?;
            out.truncate(n);
            out
        }
    };
    if raw.len() != raw_len {
        return Err(TypeError::Corrupt("length of a stored value"));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn pointer() -> Pointer {
        Pointer {
            method: Method::Lz4,
            raw_len: 123_456,
            stored_len: 7_890,
            xid: Xid(0x1234_5678_9abc_def0),
            n: 42,
        }
    }

    #[test]
    fn pointers_and_inline_values_round_trip() {
        let p = Stored::pointer(&pointer());
        assert_eq!(p.as_bytes().len(), POINTER_LEN);
        assert!(is_stored(p.as_bytes()[0]));
        assert_eq!(p.as_pointer(), Some(pointer()));
        assert_eq!(p.raw_len(), 123_456);

        let s = Stored::inline(Method::Lz4, 500, b"abc").unwrap();
        let mut buf = s.as_bytes().to_vec();
        buf.extend_from_slice(b"tail");
        assert_eq!(Stored::decode(&buf).unwrap(), s);
        assert_eq!(s.as_pointer(), None);
        assert_eq!(s.raw_len(), 500);
        assert!(Stored::inline(Method::Lz4, 1 << 20, &vec![0; 1 << 16]).is_none());
    }

    #[test]
    fn damage_is_noticed() {
        let p = Stored::pointer(&pointer());
        assert!(Stored::decode(&p.as_bytes()[..POINTER_LEN - 1]).is_err());
        assert!(Stored::decode(&[]).is_err());
        assert!(Stored::decode(&[0xC1, 0, 0]).is_err());
        assert!(Stored::decode(&[0xD0; 30]).is_err()); // no such form
        let mut b = p.as_bytes().to_vec();
        b[0] |= 0x0F; // no such method
        assert!(Stored::decode(&b).is_err());

        let raw = vec![7u8; 10_000];
        let c = compress(&raw).unwrap();
        assert_eq!(expand(Method::Lz4, raw.len(), c.clone()).unwrap(), raw);
        assert!(expand(Method::Lz4, raw.len() + 1, c.clone()).is_err());
        assert!(expand(Method::Lz4, raw.len() - 1, c.clone()).is_err());
        assert!(expand(Method::Lz4, MAX_VARLENA_LEN, c.clone()).is_err());
        assert!(expand(Method::Lz4, raw.len(), c[..c.len() / 2].to_vec()).is_err());
        assert!(expand(Method::Plain, 3, vec![1, 2]).is_err());
    }

    #[test]
    fn what_does_not_shrink_stays_as_it_is() {
        // A linear congruential generator: nothing repeats.
        let mut x = 1u64;
        let noise: Vec<u8> = (0..5000)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (x >> 56) as u8
            })
            .collect();
        assert_eq!(compress(&noise), None);
    }

    proptest! {
        #[test]
        fn compression_round_trips(
            part in prop::collection::vec(any::<u8>(), 1..60),
            times in 1usize..200,
        ) {
            let raw = part.repeat(times);
            if let Some(c) = compress(&raw) {
                prop_assert_eq!(expand(Method::Lz4, raw.len(), c).unwrap(), raw);
            }
        }

        #[test]
        fn garbage_never_panics(data in prop::collection::vec(any::<u8>(), 0..300), len in 0usize..5000) {
            let _ = expand(Method::Lz4, len, data.clone());
            let _ = Stored::decode(&data);
        }
    }
}
