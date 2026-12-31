//! One-dimensional arrays: the type of their elements, their values and
//! their on-disk form.
//!
//! An array is stored as a varlena: a byte with the number of dimensions (0
//! for an empty array, otherwise 1; room for more), the subscript of the
//! first element and the number of elements (i32 and u32), a byte that says
//! whether a NULL bitmap follows, the bitmap (bit set: not NULL), and the
//! elements that are not NULL, packed as they are in a tuple.

use super::{DataType, Result, TypeError, Value};

/// The array types: their OIDs, and those of the elements.
const OIDS: [(u32, u32); 16] = [
    (199, 114),
    (1000, 16),
    (1001, 17),
    (1005, 21),
    (1007, 23),
    (1009, 25),
    (1014, 1042),
    (1015, 1043),
    (1016, 20),
    (1022, 701),
    (1115, 1114),
    (1182, 1082),
    (1185, 1184),
    (1231, 1700),
    (2951, 2950),
    (3807, 3802),
];

/// The catalogs' vectors: arrays that start at 0, written `1 2`.
const INT2_VECTOR: u32 = 22;
const OID_VECTOR: u32 = 30;

const OID: u32 = 26;
const OID_ARRAY: u32 = 1028;

/// The element type of an array type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Elem {
    oid: u32,
    typmod: i32,
    vector: bool,
}

impl Elem {
    pub const INT2: Elem = Elem::plain(21);
    pub const INT4: Elem = Elem::plain(23);
    pub const INT8: Elem = Elem::plain(20);
    pub const TEXT: Elem = Elem::plain(25);
    /// oid[], as which a result with oids goes to a client; an oid is a
    /// bigint here.
    pub const OID: Elem = Elem::plain(OID);
    /// int2vector
    pub const INT2_VECTOR: Elem = Elem {
        vector: true,
        ..Elem::INT2
    };
    /// oidvector; an oid is a bigint here.
    pub const OID_VECTOR: Elem = Elem {
        vector: true,
        ..Elem::INT8
    };

    const fn plain(oid: u32) -> Self {
        Self {
            oid,
            typmod: -1,
            vector: false,
        }
    }

    /// `None` for an array type: there are no arrays of arrays.
    pub fn new(ty: DataType) -> Option<Self> {
        match ty {
            DataType::Array(_) => None,
            _ => Some(Self {
                oid: ty.oid(),
                typmod: ty.typmod(),
                vector: false,
            }),
        }
    }

    /// The elements' type.
    pub fn ty(self) -> DataType {
        if self.oid == OID {
            return DataType::Int8;
        }
        DataType::from_oid(self.oid, self.typmod).unwrap_or(DataType::Text)
    }

    /// Whether they are sent as oids.
    pub fn is_oid(self) -> bool {
        self == Elem::OID || self == Elem::OID_VECTOR
    }

    pub fn is_vector(self) -> bool {
        self.vector
    }

    /// Without a length or precision.
    pub fn without_typmod(self) -> Self {
        Self { typmod: -1, ..self }
    }

    pub(super) fn typmod(self) -> i32 {
        self.typmod
    }

    /// The OID of the array type.
    pub fn array_oid(self) -> u32 {
        if self.vector {
            return match self.oid {
                21 => INT2_VECTOR,
                _ => OID_VECTOR,
            };
        }
        if self.oid == OID {
            return OID_ARRAY;
        }
        let found = OIDS.iter().find(|(_, e)| *e == self.oid);
        found.map_or(0, |(a, _)| *a)
    }

    /// The element type of the array type with OID `oid`.
    pub(super) fn of_array(oid: u32, typmod: i32) -> Option<Self> {
        let (oid, vector) = match oid {
            INT2_VECTOR => (21, true),
            OID_VECTOR => (20, true),
            _ => (OIDS.iter().find(|(a, _)| *a == oid)?.1, false),
        };
        Some(Self {
            oid,
            typmod,
            vector,
        })
    }
}

/// An array.
#[derive(Debug, Clone, PartialEq)]
pub struct Array {
    /// The subscript of the first element.
    pub lower: i32,
    /// A vector of the catalogs, which is written without braces.
    pub vector: bool,
    pub items: Vec<Value>,
}

impl Array {
    pub fn new(items: Vec<Value>) -> Self {
        Self {
            lower: 1,
            vector: false,
            items,
        }
    }

    /// The element with subscript `i`.
    pub fn get(&self, i: i32) -> Option<&Value> {
        let i = i64::from(i) - i64::from(self.lower);
        self.items.get(usize::try_from(i).ok()?)
    }

    /// The subscript of the last element.
    pub fn upper(&self) -> i32 {
        let n = i64::try_from(self.items.len()).unwrap_or(i64::MAX);
        i32::try_from(i64::from(self.lower) - 1 + n).unwrap_or(i32::MAX)
    }

    pub(super) fn validate(&self, elem: Elem) -> Result<()> {
        let ty = elem.ty();
        self.items.iter().try_for_each(|v| ty.validate(v))?;
        let len = self.encoded_len(elem);
        if len > super::varlena::MAX_VARLENA_LEN {
            return Err(TypeError::ValueTooLarge { len });
        }
        Ok(())
    }

    /// Bytes of the payload.
    pub(super) fn encoded_len(&self, elem: Elem) -> usize {
        if self.items.is_empty() {
            return 1;
        }
        let ty = elem.ty();
        let present = self.items.iter().filter(|v| !v.is_null());
        let (mut n, mut bytes) = (0, 0);
        for v in present {
            n += 1;
            bytes += ty.encoded_len(v);
        }
        let bitmap = match n == self.items.len() {
            true => 0,
            false => self.items.len().div_ceil(8),
        };
        10 + bitmap + bytes
    }

    /// Appends the payload.
    pub(super) fn encode(&self, elem: Elem, out: &mut Vec<u8>) -> Result<()> {
        if self.items.is_empty() {
            out.push(0);
            return Ok(());
        }
        let too_large = |_| TypeError::ValueTooLarge {
            len: self.items.len(),
        };
        let count = u32::try_from(self.items.len()).map_err(too_large)?;
        out.push(1);
        out.extend_from_slice(&self.lower.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        let nulls = self.items.iter().any(Value::is_null);
        out.push(u8::from(nulls));
        if nulls {
            for part in self.items.chunks(8) {
                let bits = part.iter().enumerate();
                out.push(bits.fold(0, |b, (i, v)| b | u8::from(!v.is_null()) << i));
            }
        }
        let ty = elem.ty();
        for v in self.items.iter().filter(|v| !v.is_null()) {
            ty.encode(v, out)?;
        }
        Ok(())
    }

    /// The array of a whole payload.
    pub(super) fn decode(elem: Elem, buf: &[u8]) -> Result<Self> {
        let mut out = Self {
            lower: i32::from(!elem.is_vector()),
            vector: elem.is_vector(),
            items: Vec::new(),
        };
        let (dimensions, rest) = buf.split_first().ok_or(TypeError::Truncated)?;
        match dimensions {
            0 if rest.is_empty() => return Ok(out),
            1 => {}
            _ => return Err(TypeError::Corrupt("array dimensions")),
        }
        let (lower, rest) = rest.split_first_chunk().ok_or(TypeError::Truncated)?;
        let (count, rest) = rest.split_first_chunk().ok_or(TypeError::Truncated)?;
        let (nulls, mut rest) = rest.split_first().ok_or(TypeError::Truncated)?;
        out.lower = i32::from_le_bytes(*lower);
        let count = u32::from_le_bytes(*count) as usize;
        let mut bitmap: &[u8] = &[];
        if *nulls != 0 {
            (bitmap, rest) = rest
                .split_at_checked(count.div_ceil(8))
                .ok_or(TypeError::Truncated)?;
        } else if rest.len() < count {
            // Every element takes a byte: a wrong count reserves no memory.
            return Err(TypeError::Truncated);
        }
        let ty = elem.ty();
        out.items.reserve_exact(count);
        for i in 0..count {
            if *nulls != 0 && bitmap[i / 8] & (1 << (i % 8)) == 0 {
                out.items.push(Value::Null);
                continue;
            }
            let (v, used) = ty.decode(rest)?;
            out.items.push(v);
            rest = &rest[used..];
        }
        if !rest.is_empty() {
            return Err(TypeError::Corrupt("array length"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn array(ty: DataType) -> DataType {
        DataType::Array(Elem::new(ty).unwrap())
    }

    #[test]
    fn types() {
        for ty in [
            DataType::Int4,
            DataType::Varchar(Some(5)),
            DataType::Char(Some(2)),
            DataType::Numeric(Some((10, 2))),
            DataType::TimestampTz,
        ] {
            let a = array(ty);
            assert_eq!(DataType::from_oid(a.oid(), a.typmod()), Some(a));
            assert_eq!(a.to_string(), format!("{ty}[]"));
        }
        assert_eq!(array(DataType::Int4).oid(), 1007);
        assert_eq!(Elem::new(array(DataType::Int4)), None);
        let v = DataType::Array(Elem::INT2_VECTOR);
        assert_eq!((v.oid(), v.to_string().as_str()), (22, "int2vector"));
        assert_eq!(DataType::from_oid(22, -1), Some(v));
    }

    #[test]
    fn elements_are_checked() {
        let v = |items| Value::Array(Box::new(Array::new(items)));
        let ty = array(DataType::Varchar(Some(2)));
        ty.validate(&v(vec![Value::Null, Value::Text("ab".into())]))
            .unwrap();
        assert_eq!(
            ty.validate(&v(vec![Value::Text("abc".into())])),
            Err(TypeError::StringTooLong { max: 2 })
        );
        assert!(ty.validate(&v(vec![Value::Int4(1)])).is_err());
        assert!(DataType::Text.validate(&v(vec![])).is_err());
    }

    #[test]
    fn damaged_arrays_are_errors() {
        let v = Value::Array(Box::new(Array::new(vec![Value::Int4(1), Value::Null])));
        let ty = array(DataType::Int4);
        let mut payload = Vec::new();
        let Value::Array(a) = &v else { unreachable!() };
        let elem = Elem::INT4;
        a.encode(elem, &mut payload).unwrap();
        assert_eq!(payload.len(), a.encoded_len(elem));
        for n in 0..payload.len() {
            assert!(Array::decode(elem, &payload[..n]).is_err(), "{n}");
        }
        payload.push(0);
        assert!(Array::decode(elem, &payload).is_err());
        // A count far beyond the bytes there are.
        let huge = [1, 1, 0, 0, 0, 255, 255, 255, 255, 0, 1];
        assert_eq!(Array::decode(elem, &huge), Err(TypeError::Truncated));
        let mut whole = Vec::new();
        ty.encode(&v, &mut whole).unwrap();
        assert_eq!(whole.len(), ty.encoded_len(&v));
        assert_eq!(ty.skip(&whole).unwrap(), whole.len());
    }

    proptest! {
        #[test]
        fn roundtrip(
            lower in -3i32..3,
            items in proptest::collection::vec(proptest::option::of("[a-c]{0,3}"), 0..20),
        ) {
            let mut a = Array::new(
                items.into_iter().map(|i| i.map_or(Value::Null, Value::Text)).collect(),
            );
            if !a.items.is_empty() {
                a.lower = lower;
            }
            let v = Value::Array(Box::new(a));
            let ty = array(DataType::Text);
            let mut b = Vec::new();
            ty.encode(&v, &mut b).unwrap();
            prop_assert_eq!(ty.decode(&b).unwrap(), (v, b.len()));
        }
    }
}
