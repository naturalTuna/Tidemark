//! Inverted indexes (GIN): one entry for each key inside a value, so that
//! `@>`, `?` and `&&` find the rows with those keys.
//!
//! PostgreSQL's GIN is an access method with pages of its own: a tree of
//! keys, each with a compressed list or tree of TIDs, and a list of
//! insertions not sorted in yet. Here the entries are those of a common
//! B+Tree ([`super::btree`]), `key || tid`, a row having several. WAL,
//! recovery, standbys, readers and vacuum need nothing new; the price is
//! that a key is stored once for each row.
//!
//! All entries of a key are together and in the order of their TIDs (no key
//! is the start of another), so each key is a sorted list of rows with fast
//! access to any place in it. [`Search`] intersects and merges such lists
//! without collecting them.
//!
//! What a search returns may include rows that do not match (keys do not
//! say where in a document they are, long ones are hashed, and an index
//! built over a HOT chain has the keys of all its versions): the condition
//! is checked on each row.
//!
//! | class            | keys                                                |
//! |------------------|-----------------------------------------------------|
//! | `jsonb_ops`      | each object key and string element; each other value |
//! | `jsonb_path_ops` | for each value a hash of it and the keys above it    |
//! | `array_ops`      | each element that is not NULL                        |
//!
//! A value without keys (`{}`, NULL) has no entry. So a condition without
//! keys (`@> '{}'`) cannot be answered from the index.

use super::btree::key::{self, KeyOrder, encode_part};
use super::btree::{BTree, BTreeError, ScanCursor};
use super::tuple::Tid;
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;
use crate::types::jsonb::{self, Kind};
use crate::types::{DataType, Value};

/// Longer keys are replaced by a hash (as in PostgreSQL's jsonb_ops).
const LONGEST: usize = 125;

/// First bytes of keys. Those of an array element start with the byte of
/// [`encode_part`] for a value that is not NULL, which is `ELEMENT`.
const ELEMENT: u8 = 1;
/// A long key's hash follows.
const HASHED: u8 = 2;
/// An object's key, or a string in an array: what `?` looks for.
const NAME: u8 = 3;
/// Any other value.
const SCALAR: u8 = 4;
const PATH: u8 = 5;

/// What an inverted index takes as the keys of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GinOps {
    Jsonb,
    JsonbPath,
    Array,
}

impl GinOps {
    /// The name of the operator class.
    pub fn name(self) -> &'static str {
        match self {
            GinOps::Jsonb => "jsonb_ops",
            GinOps::JsonbPath => "jsonb_path_ops",
            GinOps::Array => "array_ops",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [GinOps::Jsonb, GinOps::JsonbPath, GinOps::Array]
            .into_iter()
            .find(|o| o.name() == name)
    }

    /// The class used for a column of type `ty` if none is named.
    pub fn default_for(ty: DataType) -> Option<Self> {
        [GinOps::Jsonb, GinOps::Array]
            .into_iter()
            .find(|o| o.takes(ty))
    }

    /// Whether a column of type `ty` can have an index of this class.
    pub fn takes(self, ty: DataType) -> bool {
        match (self, ty) {
            (GinOps::Array, DataType::Array(e)) => e.ty() != DataType::Json,
            (GinOps::Jsonb | GinOps::JsonbPath, DataType::Jsonb) => true,
            _ => false,
        }
    }

    /// The keys of `v`, sorted and each once.
    pub fn keys(self, ty: DataType, v: &Value) -> Result<Vec<Vec<u8>>, BTreeError> {
        let mut keys = Vec::new();
        match (self, v) {
            (_, Value::Null) => {}
            (GinOps::Jsonb, Value::Jsonb(j)) => json_keys(j.part(), true, &mut keys),
            (GinOps::JsonbPath, Value::Jsonb(j)) => path_keys(j.part(), HASH_START, &mut keys),
            (GinOps::Array, Value::Array(a)) => {
                let ty = element_type(ty)?;
                for item in a.items.iter().filter(|i| !i.is_null()) {
                    keys.push(element_key(ty, item)?);
                }
            }
            _ => return Err(BTreeError::Corrupt("value of another type for its index")),
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(keys)
    }

    /// The rows whose value may contain `v` (`@>`). `None`: all.
    pub fn contains(self, ty: DataType, v: &Value) -> Result<Option<Query>, BTreeError> {
        if v.is_null() || matches!(v, Value::Array(a) if a.items.iter().any(Value::is_null)) {
            // Nothing contains NULL.
            return Ok(Some(Query::NOTHING));
        }
        Ok(Query::all(self.keys(ty, v)?))
    }

    /// The rows whose array may have an element in common with `v` (`&&`).
    pub fn overlaps(self, ty: DataType, v: &Value) -> Result<Option<Query>, BTreeError> {
        Ok(Some(Query::any(self.keys(ty, v)?)))
    }

    /// The rows whose array may have the element `v`.
    pub fn has_element(self, ty: DataType, v: &Value) -> Result<Option<Query>, BTreeError> {
        if v.is_null() {
            return Ok(Some(Query::NOTHING));
        }
        Ok(Some(Query::Key(element_key(element_type(ty)?, v)?)))
    }

    /// The rows whose jsonb value may have the key `name` (`?`). `None` if
    /// the class cannot tell.
    pub fn has_name(self, name: &str) -> Option<Query> {
        (self == GinOps::Jsonb).then(|| Query::Key(text_key(NAME, name)))
    }
}

/// The type to encode the elements of an array of type `ty` with: without
/// the limits of the column's, which the value searched for need not keep.
fn element_type(ty: DataType) -> Result<DataType, BTreeError> {
    let DataType::Array(e) = ty else {
        return Err(BTreeError::Corrupt("array index on another type"));
    };
    Ok(match e.ty() {
        DataType::Varchar(_) => DataType::Text,
        DataType::Char(_) => DataType::Char(None),
        DataType::Numeric(_) => DataType::Numeric(None),
        t => t,
    })
}

fn element_key(ty: DataType, v: &Value) -> Result<Vec<u8>, BTreeError> {
    let mut k = Vec::new();
    encode_part(ty, KeyOrder::default(), v, &mut k)?;
    debug_assert_eq!(k.first(), Some(&ELEMENT));
    Ok(short(k))
}

fn text_key(tag: u8, s: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(s.len() + 2);
    k.push(tag);
    k.extend_from_slice(s.as_bytes());
    // No jsonb string has a NUL.
    k.push(0);
    short(k)
}

/// `k`, or a hash of it if it is long.
fn short(k: Vec<u8>) -> Vec<u8> {
    if k.len() <= LONGEST {
        return k;
    }
    let mut h = vec![HASHED];
    h.extend_from_slice(&hash(HASH_START, &k).to_be_bytes());
    h
}

const HASH_START: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a, which is on disk: it must never change.
fn hash(start: u64, bytes: &[u8]) -> u64 {
    (bytes.iter()).fold(start, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// `name`: whether a string counts as a name: an array's element, or the
/// whole document (which `?` takes for an array with it).
fn json_keys(j: jsonb::Part<'_>, name: bool, out: &mut Vec<Vec<u8>>) {
    match j.kind {
        Kind::Array(items) => items.for_each(|i| json_keys(i, true, out)),
        Kind::Object(members) => {
            for (k, v) in members {
                out.push(text_key(NAME, k));
                json_keys(v, false, out);
            }
        }
        Kind::String(s) if name => out.push(text_key(NAME, s)),
        _ => {
            let mut k = vec![SCALAR];
            key::json_key(j, &mut k);
            out.push(short(k));
        }
    }
}

/// `above`: the hash of the names on the way to `j`. Arrays do not count,
/// so that `[1, 2]` has the key of `1`, which it contains.
fn path_keys(j: jsonb::Part<'_>, above: u64, out: &mut Vec<Vec<u8>>) {
    match j.kind {
        Kind::Array(items) => items.for_each(|i| path_keys(i, above, out)),
        Kind::Object(members) => {
            for (k, v) in members {
                // 0xFF is in no string, and starts no value.
                path_keys(v, hash(hash(above, k.as_bytes()), &[0xFF]), out);
            }
        }
        _ => {
            let mut k = Vec::new();
            key::json_key(j, &mut k);
            let mut path = vec![PATH];
            path.extend_from_slice(&hash(above, &k).to_be_bytes());
            out.push(path);
        }
    }
}

/// Which keys the rows searched for have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    Key(Vec<u8>),
    /// Never empty.
    All(Vec<Query>),
    Any(Vec<Query>),
}

impl Query {
    /// No row.
    pub const NOTHING: Query = Query::Any(Vec::new());

    /// All of `keys`; `None` without any, as every row may match then.
    fn all(keys: Vec<Vec<u8>>) -> Option<Self> {
        Self::and(keys.into_iter().map(Query::Key).collect())
    }

    fn any(keys: Vec<Vec<u8>>) -> Self {
        Query::Any(keys.into_iter().map(Query::Key).collect())
    }

    /// The rows all of `parts` ask for; `None` without any part.
    pub fn and(mut parts: Vec<Query>) -> Option<Self> {
        match parts.len() {
            0 => None,
            1 => parts.pop(),
            _ => Some(Query::All(parts)),
        }
    }
}

/// The rows of a [`Query`] in the order of their TIDs. Holds no page
/// between two calls, and of each key at most the entries of one leaf.
#[derive(Debug)]
pub struct Search {
    root: Part,
    /// Where to go on; `None` at the end.
    from: Option<Tid>,
}

#[derive(Debug)]
enum Part {
    Key(List),
    All(Vec<Part>),
    Any(Vec<Part>),
}

impl Part {
    fn new(q: &Query) -> Self {
        match q {
            Query::Key(k) => Part::Key(List::new(k.clone())),
            Query::All(p) => Part::All(p.iter().map(Part::new).collect()),
            Query::Any(p) => Part::Any(p.iter().map(Part::new).collect()),
        }
    }

    /// The first row at or after `at`, which never goes back.
    fn seek<E: From<BTreeError>>(
        &mut self,
        tree: &BTree,
        at: Tid,
        check: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Option<Tid>, E> {
        match self {
            Part::Key(list) => list.seek(tree, at, check),
            Part::Any(parts) => {
                let mut first: Option<Tid> = None;
                for p in parts {
                    if let Some(t) = p.seek(tree, at, check)? {
                        first = Some(first.map_or(t, |f| f.min(t)));
                    }
                }
                Ok(first)
            }
            // Each list skips to where the others are, so the work is
            // bounded by the rarest key.
            Part::All(parts) => {
                let (mut at, mut i, mut agreed) = (at, 0, 0);
                while agreed < parts.len() {
                    let Some(t) = parts[i].seek(tree, at, check)? else {
                        return Ok(None);
                    };
                    if t > at {
                        at = t;
                        agreed = 0;
                    }
                    agreed += 1;
                    i = (i + 1) % parts.len();
                }
                Ok(Some(at))
            }
        }
    }
}

/// The rows of one key.
#[derive(Debug)]
struct List {
    key: Vec<u8>,
    /// `None` before the first call.
    cursor: Option<ScanCursor>,
    /// Those of the leaf read last, from `pos` on.
    entries: Vec<(Vec<u8>, Tid)>,
    pos: usize,
    done: bool,
}

impl List {
    fn new(key: Vec<u8>) -> Self {
        Self {
            key,
            cursor: None,
            entries: Vec::new(),
            pos: 0,
            done: false,
        }
    }

    fn seek<E: From<BTreeError>>(
        &mut self,
        tree: &BTree,
        at: Tid,
        check: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Option<Tid>, E> {
        // The next leaf often has the place. If it ends before it, search for
        // the place; from there on, every entry is behind it.
        let (mut before, mut searched) = (false, false);
        loop {
            let rest = &self.entries[self.pos..];
            if rest.first().is_some_and(|(_, t)| *t < at) {
                self.pos += rest.partition_point(|(_, t)| *t < at);
            }
            if let Some((_, t)) = self.entries.get(self.pos) {
                return Ok(Some(*t));
            }
            if self.done {
                return Ok(None);
            }
            check()?;
            let cursor = match &mut self.cursor {
                Some(c) if searched || !before => c,
                c => {
                    searched = true;
                    c.insert(ScanCursor::of_key(self.key.clone(), at))
                }
            };
            self.pos = 0;
            match cursor.next_leaf(tree)? {
                Some(entries) => {
                    before = !entries.is_empty();
                    self.entries = entries;
                }
                None => {
                    self.entries.clear();
                    self.done = true;
                }
            }
        }
    }
}

impl Search {
    pub fn new(q: &Query) -> Self {
        Self {
            root: Part::new(q),
            from: Some(Tid {
                blk: BlockNumber(0),
                slot: SlotId(0),
            }),
        }
    }

    /// The next row; `None` at the end. `check` runs before each page read,
    /// and may end the search with an error.
    pub fn next<E: From<BTreeError>>(
        &mut self,
        tree: &BTree,
        check: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Option<Tid>, E> {
        let Some(at) = self.from else {
            return Ok(None);
        };
        let found = self.root.seek(tree, at, check)?;
        self.from = found.and_then(after);
        Ok(found)
    }
}

/// The least TID above `t`.
fn after(t: Tid) -> Option<Tid> {
    Some(match t.slot.0.checked_add(1) {
        Some(slot) => Tid {
            slot: SlotId(slot),
            ..t
        },
        None => Tid {
            blk: BlockNumber(t.blk.0.checked_add(1)?),
            slot: SlotId(0),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::*;
    use crate::buffer::{BufferPool, SingleModeFlush};
    use crate::storage::backend::{FenceToken, RelFileId};
    use crate::storage::disk::DiskManager;
    use crate::storage::mem::MemBackend;
    use crate::types::{Array, Elem};

    fn jsonb(s: &str) -> Value {
        Value::Jsonb(crate::types::json::parse(s).unwrap().into())
    }

    fn has_all(ops: GinOps, ty: DataType, doc: &Value, v: &Value) -> bool {
        let of = ops.keys(ty, doc).unwrap();
        ops.keys(ty, v).unwrap().iter().all(|k| of.contains(k))
    }

    /// A value that contains another has all its keys.
    #[test]
    fn keys_of_what_a_document_contains_are_among_its_own() {
        let long = "x".repeat(300);
        let docs = [
            "{}".to_owned(),
            "[]".to_owned(),
            "null".to_owned(),
            r#""a""#.to_owned(),
            r#"["a", "b", 1, null, [2, "c"]]"#.to_owned(),
            r#"{"a": 1, "b": {"c": "a", "d": [1.0, true]}}"#.to_owned(),
            r#"{"a": [{"b": 1}, {"b": 2, "c": []}]}"#.to_owned(),
            format!(r#"{{"{long}": "{long}", "n": 1e200}}"#),
        ];
        let parts = [
            "{}",
            "1",
            "1.00",
            "null",
            r#""a""#,
            r#"["a"]"#,
            r#"["b", "a"]"#,
            r#"[[2]]"#,
            r#"{"a": 1}"#,
            r#"{"b": {"d": [1]}}"#,
            r#"{"b": {"c": "a"}}"#,
            r#"{"a": [{"b": 2}]}"#,
            r#"{"a": [{"b": 1, "c": []}]}"#,
            r#"{"a": []}"#,
        ];
        let mut found = 0;
        for d in &docs {
            let doc = jsonb(d);
            for p in parts.iter().copied().chain(docs.iter().map(String::as_str)) {
                let part = jsonb(p);
                let (Value::Jsonb(a), Value::Jsonb(b)) = (&doc, &part) else {
                    unreachable!()
                };
                if a.part().contains(b.part()) {
                    found += 1;
                    for ops in [GinOps::Jsonb, GinOps::JsonbPath] {
                        assert!(has_all(ops, DataType::Jsonb, &doc, &part), "{d} @> {p}");
                    }
                }
            }
        }
        assert!(found > 25, "{found}");
        // The path tells apart what the parts alone do not.
        let (doc, other) = (jsonb(r#"{"a": 1, "b": 2}"#), jsonb(r#"{"a": 2}"#));
        assert!(has_all(GinOps::Jsonb, DataType::Jsonb, &doc, &other));
        assert!(!has_all(GinOps::JsonbPath, DataType::Jsonb, &doc, &other));
    }

    /// The form of keys is on disk.
    #[test]
    fn keys_keep_their_form() {
        let v = jsonb(r#"{"a": ["b", true], "c": "d"}"#);
        let keys = GinOps::Jsonb.keys(DataType::Jsonb, &v).unwrap();
        let want: [&[u8]; 5] = [
            b"\x03a\0",
            b"\x03b\0",
            b"\x03c\0",
            b"\x04\x02d\0",
            b"\x04\x05",
        ];
        assert_eq!(keys, want);
        assert_eq!(hash(HASH_START, b"a"), 0xaf63_dc4c_8601_ec8c);
        let long = GinOps::Jsonb
            .keys(DataType::Jsonb, &jsonb(&format!("\"{}\"", "a".repeat(125))))
            .unwrap();
        assert_eq!((long[0][0], long[0].len()), (HASHED, 9));
        assert!(
            GinOps::Jsonb
                .keys(DataType::Jsonb, &Value::Null)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn arrays_and_conditions_without_keys() {
        let ty = DataType::Array(Elem::INT4);
        let arr = |items: &[Option<i32>]| {
            let items = items.iter().map(|i| i.map_or(Value::Null, Value::Int4));
            Value::Array(Box::new(Array::new(items.collect())))
        };
        let ops = GinOps::Array;
        assert_eq!(
            ops.keys(ty, &arr(&[Some(2), None, Some(1), Some(2)]))
                .unwrap(),
            ops.keys(ty, &arr(&[Some(1), Some(2)])).unwrap()
        );
        assert_eq!(ops.contains(ty, &arr(&[])).unwrap(), None);
        let nothing = Some(Query::NOTHING);
        assert_eq!(ops.contains(ty, &arr(&[Some(1), None])).unwrap(), nothing);
        assert_eq!(ops.contains(ty, &Value::Null).unwrap(), nothing);
        assert_eq!(ops.overlaps(ty, &arr(&[None])).unwrap(), nothing);
        assert_eq!(ops.has_element(ty, &Value::Null).unwrap(), nothing);
        let j = DataType::Jsonb;
        assert_eq!(GinOps::Jsonb.contains(j, &jsonb("{}")).unwrap(), None);
        assert_eq!(GinOps::JsonbPath.has_name("a"), None);
        assert_eq!(
            GinOps::JsonbPath
                .contains(j, &jsonb(r#"{"a": {}}"#))
                .unwrap(),
            None
        );
    }

    fn tree() -> BTree {
        let (rel, fence) = (RelFileId(10), FenceToken::new(1));
        let disk = DiskManager::new(Arc::new(MemBackend::default()));
        disk.create_relation(rel, fence).unwrap();
        let flush = Arc::new(SingleModeFlush::new(fence));
        let pool = BufferPool::new(256, Arc::new(disk), flush).unwrap();
        BTree::create(rel, Arc::new(pool)).unwrap()
    }

    fn tid(n: u32) -> Tid {
        Tid {
            blk: BlockNumber(n / 50),
            slot: SlotId((n % 50) as u16),
        }
    }

    #[test]
    fn a_search_gives_the_rows_of_sets_of_keys() {
        let tree = tree();
        // Key k has the multiples of STEPS[k]; the last ones are rare.
        const STEPS: [u32; 6] = [1, 2, 3, 7, 1000, 4999];
        const ROWS: u32 = 20_000;
        let key = |k: usize| vec![NAME, b'a' + k as u8, 0];
        for (k, step) in STEPS.iter().enumerate() {
            for n in (0..ROWS).step_by(*step as usize) {
                tree.insert(&key(k), tid(n)).unwrap();
            }
        }
        let k = |k: usize| Query::Key(key(k));
        type Holds = fn(u32) -> bool;
        let cases: [(Query, Holds); 9] = [
            (k(0), |_| true),
            (k(5), |n| n % 4999 == 0),
            (Query::All(vec![k(1), k(2)]), |n| n % 6 == 0),
            (Query::All(vec![k(0), k(4), k(1)]), |n| n % 1000 == 0),
            (Query::All(vec![k(5), k(0), k(3)]), |n| n % 34993 == 0),
            (Query::Any(vec![k(2), k(3), k(2)]), |n| {
                n % 3 == 0 || n % 7 == 0
            }),
            (Query::All(vec![Query::Any(vec![k(4), k(5)]), k(1)]), |n| {
                n % 2 == 0 && (n % 1000 == 0 || n % 4999 == 0)
            }),
            (Query::NOTHING, |_| false),
            (
                Query::All(vec![k(0), Query::Key(vec![NAME, b'z', 0])]),
                |_| false,
            ),
        ];
        for (q, holds) in cases {
            let mut s = Search::new(&q);
            let mut pages = 0;
            let mut got = Vec::new();
            while let Some(t) = s
                .next::<BTreeError>(&tree, &mut || {
                    pages += 1;
                    Ok(())
                })
                .unwrap()
            {
                got.push(t);
            }
            assert!(
                s.next::<BTreeError>(&tree, &mut || Ok(()))
                    .unwrap()
                    .is_none()
            );
            let want: Vec<Tid> = (0..ROWS).filter(|n| holds(*n)).map(tid).collect();
            assert_eq!(got, want, "{q:?}");
            // A rare key keeps the search from reading the common one whole.
            if q == Query::All(vec![k(5), k(0), k(3)]) {
                assert!(pages < 40, "{pages}");
            }
        }
    }

    /// Short lists, many of which end with their leaf, searched for places
    /// behind their ends.
    #[test]
    fn lists_end_wherever_their_leaves_do() {
        let tree = tree();
        let key = |k: u32| [&[NAME], &k.to_be_bytes()[..]].concat();
        const KEYS: u32 = 5000;
        for k in 0..KEYS {
            for n in 0..(k * 37 % 5 + 1) {
                tree.insert(&key(k), tid(n)).unwrap();
            }
        }
        tree.insert(&key(KEYS), tid(5000)).unwrap();
        for k in 0..KEYS {
            let both = Query::All(vec![Query::Key(key(k)), Query::Key(key(KEYS))]);
            let mut reads = 0;
            let found = Search::new(&both)
                .next::<BTreeError>(&tree, &mut || {
                    reads += 1;
                    assert!(reads < 50, "no end of {k}");
                    Ok(())
                })
                .unwrap();
            assert_eq!(found, None);
        }
    }

    /// Entries that come and go around a search: it gives every row that
    /// was there all the time, in order.
    #[test]
    fn a_search_among_changes() {
        let tree = tree();
        let key = vec![NAME, b'a', 0];
        for n in (0..30_000).step_by(3) {
            tree.insert(&key, tid(n)).unwrap();
        }
        std::thread::scope(|s| {
            s.spawn(|| {
                for n in (1..30_000).step_by(3) {
                    tree.insert(&key, tid(n)).unwrap();
                }
                for n in (1..30_000).step_by(3) {
                    assert!(tree.delete(&key, tid(n)).unwrap());
                }
            });
            for _ in 0..5 {
                let mut s = Search::new(&Query::Key(key.clone()));
                let mut got = Vec::new();
                while let Some(t) = s.next::<BTreeError>(&tree, &mut || Ok(())).unwrap() {
                    got.push(t);
                }
                assert!(got.is_sorted());
                let got: BTreeSet<Tid> = got.into_iter().collect();
                assert!((0..30_000).step_by(3).all(|n| got.contains(&tid(n))));
            }
        });
    }
}
