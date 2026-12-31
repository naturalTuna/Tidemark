//! Values too large for their row (PostgreSQL's TOAST, "the oversized
//! attribute storage technique").
//!
//! A row longer than [`TARGET`] is made shorter before it is stored: its
//! largest values are compressed, and if that is not enough moved to the
//! table's chunk table, in pieces of [`CHUNK`] bytes with a unique index on
//! `(xid, n, seq)`. The row keeps a pointer ([`Stored`]).
//!
//! Chunks are ordinary rows of an ordinary table, so logging, recovery,
//! replication and vacuum need nothing new. They are read without looking at
//! their visibility: who sees a row may read what it points at. That holds
//! because chunks are deleted by the transaction that deletes the last row
//! version pointing at them, so vacuum keeps them for as long as any
//! snapshot sees such a version. An UPDATE that leaves a value alone passes
//! the pointer on, and nothing happens to the chunks.
//!
//! Values of indexed columns are compressed but never moved out: the checks
//! of a unique index read them while they hold a page latch, and a key
//! larger than about 2000 bytes does not fit in an index anyway. Only the
//! values of a column indexed later may be elsewhere.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::ops::Bound;
use std::sync::Arc;

use super::btree::key::encode_key;
use super::btree::{BTree, BTreeError};
use super::heap::{HeapError, HeapFile, TmResult};
use super::tuple::{Tid, TupleDesc, TupleError, deform_tuple, form_tuple, tuple_len};
use crate::buffer::BufferPool;
use crate::storage::backend::RelFileId;
use crate::storage::page::{PAGE_HEADER_SIZE, PAGE_SIZE};
use crate::storage::slotted::{ITEM_ALIGN, LINE_POINTER_SIZE};
use crate::txn::{Transaction, TransactionError};
use crate::types::stored::{Form, Method, Pointer, compress, expand};
use crate::types::{DataType, Stored, TypeError, Value};

/// The longest item of which four fit on a page.
const QUARTER: usize = ((PAGE_SIZE - PAGE_HEADER_SIZE) / 4 - LINE_POINTER_SIZE) & !(ITEM_ALIGN - 1);

/// Rows are made shorter until they are at most this long, or nothing more
/// can be done: at least four fit on a page (as in PostgreSQL).
pub const TARGET: usize = QUARTER;

/// Data bytes of a chunk: four rows of the chunk table fill a page. What
/// remains is the tuple header, the three key columns and the length.
pub const CHUNK: usize = QUARTER - super::tuple::TUPLE_HEADER_SIZE - 16 - 4;

/// Values shorter than this are left alone.
const SMALLEST: usize = 64;

/// The columns of a chunk table: who wrote the value and which of its values
/// it is, the number of the piece, and the piece.
pub const COLUMNS: [(&str, DataType); 4] = [
    ("chunk_xid", DataType::Int8),
    ("chunk_n", DataType::Int4),
    ("chunk_seq", DataType::Int4),
    ("chunk_data", DataType::Bytea),
];

/// Errors from storing and reading large values.
#[derive(Debug, thiserror::Error)]
pub enum ToastError {
    #[error(transparent)]
    Heap(#[from] HeapError),

    #[error(transparent)]
    BTree(#[from] BTreeError),

    #[error(transparent)]
    Tuple(#[from] TupleError),

    #[error(transparent)]
    Type(#[from] TypeError),

    #[error(transparent)]
    Transaction(#[from] TransactionError),

    #[error(transparent)]
    Interrupted(#[from] crate::interrupt::Interrupted),

    #[error("missing chunk {seq} of large value {}/{} in relation {}", value.xid.0, value.n, rel.0)]
    MissingChunk {
        rel: RelFileId,
        value: Pointer,
        seq: usize,
    },

    #[error("large value {}/{} of a table without a chunk table", .0.xid.0, .0.n)]
    NoStore(Pointer),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, ToastError>;

/// A table's chunk table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastInfo {
    pub oid: u32,
    pub rel: RelFileId,
    pub index_oid: u32,
    pub index: RelFileId,
}

struct Store {
    oid: u32,
    heap: HeapFile,
    index: BTree,
}

/// Reads and writes the large values of one table. The chunk table is opened
/// when a value needs it.
pub struct Toast {
    /// None for a table without one: made before there were chunk tables, or
    /// without columns of variable length.
    info: Option<ToastInfo>,
    pool: Arc<BufferPool>,
    store: OnceCell<Store>,
}

/// A value on its way into a row.
struct Packed {
    column: usize,
    method: Method,
    raw_len: usize,
    data: Vec<u8>,
    /// What it takes in the row as things are.
    len: usize,
}

/// A row made short enough, and the values that were moved out for it.
pub struct Shrunk {
    pub row: Vec<Value>,
    pub written: Vec<Pointer>,
}

fn chunk_desc() -> TupleDesc {
    TupleDesc {
        attrs: COLUMNS.iter().map(|c| c.1).collect(),
    }
}

/// The index key of chunk `seq` of a value, or what the keys of all of its
/// chunks start with.
fn chunk_key(p: &Pointer, seq: Option<usize>) -> Result<Vec<u8>> {
    let mut values = vec![Value::Int8(p.xid.0 as i64), Value::Int4(p.n as i32)];
    values.extend(seq.map(|s| Value::Int4(s as i32)));
    let types = [DataType::Int8, DataType::Int4, DataType::Int4];
    let mut k = Vec::new();
    encode_key(&types[..values.len()], &values, &mut k).map_err(BTreeError::from)?;
    Ok(k)
}

impl Toast {
    pub fn new(info: Option<ToastInfo>, pool: &Arc<BufferPool>) -> Self {
        Self {
            info,
            pool: pool.clone(),
            store: OnceCell::new(),
        }
    }

    fn store(&self) -> Result<Option<&Store>> {
        let Some(i) = &self.info else {
            return Ok(None);
        };
        if let Some(s) = self.store.get() {
            return Ok(Some(s));
        }
        let s = Store {
            oid: i.oid,
            heap: HeapFile::open(i.rel, self.pool.clone())?,
            index: BTree::open_shared(i.index, self.pool.clone(), Arc::default()),
        };
        Ok(Some(self.store.get_or_init(|| s)))
    }

    /// The chunk table a pointer leads to.
    fn store_of(&self, p: &Pointer) -> Result<&Store> {
        self.store()?.ok_or(ToastError::NoStore(*p))
    }

    /// Reads a value of type `ty`.
    pub fn read(&self, ty: DataType, s: &Stored) -> Result<Value> {
        let (method, raw_len, data) = match s.form()? {
            Form::Inline {
                method,
                raw_len,
                data,
            } => (method, raw_len, data.to_vec()),
            Form::Pointer(p) => {
                let store = self.store_of(&p)?;
                (p.method, p.raw_len, store.fetch(&p)?)
            }
        };
        Ok(ty.from_payload(&expand(method, raw_len as usize, data)?)?)
    }

    /// Reads the values of `row` that are not read yet, of those columns
    /// `wanted` holds for.
    pub fn read_columns(
        &self,
        desc: &TupleDesc,
        row: &mut [Value],
        wanted: impl Fn(usize) -> bool,
    ) -> Result<()> {
        for (i, (v, ty)) in row.iter_mut().zip(&desc.attrs).enumerate() {
            if let Value::Stored(s) = v
                && wanted(i)
            {
                *v = self.read(*ty, s)?;
            }
        }
        Ok(())
    }

    /// `row`, with the columns read that `wanted` holds for.
    pub fn seen<'a>(
        &self,
        desc: &TupleDesc,
        row: &'a [Value],
        wanted: impl Fn(usize) -> bool,
    ) -> Result<Cow<'a, [Value]>> {
        let unread = |(i, v): (usize, &Value)| matches!(v, Value::Stored(_)) && wanted(i);
        if !row.iter().enumerate().any(unread) {
            return Ok(Cow::Borrowed(row));
        }
        let mut row = row.to_vec();
        self.read_columns(desc, &mut row, wanted)?;
        Ok(Cow::Owned(row))
    }

    /// Makes `row` at most [`TARGET`] long if it is longer: `None` if it is
    /// not. Values of the columns `pinned` holds for stay in the row. The
    /// row may be too long for a page still, which is for [`form_tuple`] to
    /// say.
    pub fn shrink(
        &self,
        txn: &mut Transaction,
        desc: &TupleDesc,
        row: &[Value],
        pinned: impl Fn(usize) -> bool,
    ) -> Result<Option<Shrunk>> {
        let mut len = tuple_len(desc, row);
        if len <= TARGET {
            return Ok(None);
        }
        // The largest first.
        let mut order: Vec<(usize, usize)> = (desc.attrs.iter().zip(row).enumerate())
            .filter(|(_, (ty, v))| ty.fixed_len().is_none() && !v.is_null())
            .map(|(i, (ty, v))| (i, ty.encoded_len(v)))
            .filter(|&(_, n)| n >= SMALLEST)
            .collect();
        order.sort_by_key(|&(i, n)| (std::cmp::Reverse(n), i));

        let mut packed: Vec<Packed> = Vec::new();
        let mut moved: Vec<(usize, Pointer)> = Vec::new();
        for (column, before) in order {
            if len <= TARGET {
                break;
            }
            let p = pack(desc.attrs[column], column, &row[column], before)?;
            len = len - before + p.len;
            // No other value can make room for this one.
            if p.len > TARGET
                && !pinned(column)
                && let Some(store) = self.store()?
            {
                len = len - p.len + crate::types::stored::POINTER_LEN;
                moved.push((column, store.write(txn, &p)?));
            } else {
                packed.push(p);
            }
        }
        if len > TARGET
            && let Some(store) = self.store()?
        {
            packed.sort_by_key(|p| std::cmp::Reverse(p.len));
            let mut kept = Vec::new();
            for p in packed {
                if len <= TARGET || pinned(p.column) {
                    kept.push(p);
                    continue;
                }
                len = len - p.len + crate::types::stored::POINTER_LEN;
                moved.push((p.column, store.write(txn, &p)?));
            }
            packed = kept;
        }

        let mut new: Vec<Option<Value>> = vec![None; row.len()];
        for (column, p) in &moved {
            new[*column] = Some(Value::Stored(Stored::pointer(p)));
        }
        for p in packed {
            if p.method != Method::Plain {
                new[p.column] = Stored::inline(p.method, p.raw_len, &p.data).map(Value::Stored);
            }
        }
        Ok(Some(Shrunk {
            row: (new.into_iter().zip(row))
                .map(|(n, v)| n.unwrap_or_else(|| v.clone()))
                .collect(),
            written: moved.into_iter().map(|(_, p)| p).collect(),
        }))
    }

    /// Takes back values [`Toast::shrink`] has just moved out for a row that
    /// was not stored after all.
    pub fn take_back(&self, txn: &mut Transaction, written: &[Pointer]) -> Result<()> {
        for p in written {
            let store = self.store_of(p)?;
            for tid in store.chunks(p)? {
                store.heap.undo_insert(tid?, txn)?;
            }
        }
        Ok(())
    }

    /// Deletes the values that the row version `old`, which `txn` has
    /// deleted or replaced by `new`, was the last to point at.
    pub fn delete_unused(
        &self,
        txn: &mut Transaction,
        old: &[Value],
        new: Option<&[Value]>,
    ) -> Result<()> {
        for (i, v) in old.iter().enumerate() {
            let Value::Stored(s) = v else { continue };
            let Some(p) = s.as_pointer() else { continue };
            if new.is_some_and(|n| n.get(i) == Some(v)) {
                continue;
            }
            let store = self.store_of(&p)?;
            for tid in store.chunks(&p)? {
                let tid = tid?;
                match store.heap.delete_waiting(tid, txn)? {
                    TmResult::Ok(_) | TmResult::SelfModified => {}
                    // Written by this very command.
                    TmResult::Invisible => {
                        let xid = txn.write_xid()?;
                        store.heap.delete(tid, xid, txn.command_id())?;
                    }
                    _ => {
                        return Err(ToastError::MissingChunk {
                            rel: store.heap.rel(),
                            value: p,
                            seq: 0,
                        });
                    }
                }
                txn.count_delete(store.oid);
            }
        }
        Ok(())
    }
}

/// `v`, compressed if that helps.
fn pack(ty: DataType, column: usize, v: &Value, before: usize) -> Result<Packed> {
    if let Value::Stored(s) = v {
        // From the version before: compressed in the row, or a pointer (too
        // short to get here).
        return Ok(match s.form()? {
            Form::Inline {
                method,
                raw_len,
                data,
            } => Packed {
                column,
                method,
                raw_len: raw_len as usize,
                data: data.to_vec(),
                len: before,
            },
            Form::Pointer(_) => return Err(TypeError::Corrupt("length of a pointer").into()),
        });
    }
    // Checks the value, which nobody can do once it is compressed.
    let raw = ty.payload(v)?.ok_or(TypeError::Unread)?;
    let raw_len = raw.len();
    Ok(match compress(&raw) {
        Some(data) => Packed {
            column,
            method: Method::Lz4,
            raw_len,
            len: Stored::inline(Method::Lz4, raw_len, &data).map_or(before, |s| s.as_bytes().len()),
            data,
        },
        None => Packed {
            column,
            method: Method::Plain,
            raw_len,
            data: raw,
            len: before,
        },
    })
}

impl Store {
    /// The versions of a value's chunks, in order.
    fn chunks(&self, p: &Pointer) -> Result<impl Iterator<Item = Result<Tid>> + '_> {
        let first = chunk_key(p, Some(0))?;
        let last = chunk_key(p, Some(i32::MAX as usize))?;
        let scan = self
            .index
            .scan(Bound::Included(first), Bound::Included(last))?;
        Ok(scan.map(|e| Ok(e?.1)))
    }

    fn fetch(&self, p: &Pointer) -> Result<Vec<u8>> {
        let missing = |seq| ToastError::MissingChunk {
            rel: self.heap.rel(),
            value: *p,
            seq,
        };
        let desc = chunk_desc();
        let len = p.stored_len as usize;
        let count = len.div_ceil(CHUNK);
        let mut out = Vec::new();
        let mut seq = 0;
        for tid in self.chunks(p)? {
            let Some(t) = self.heap.fetch(tid?)? else {
                return Err(missing(seq));
            };
            let row = deform_tuple(&desc, &t)?;
            match row.as_slice() {
                [_, _, Value::Int4(s), Value::Bytea(b)]
                    if usize::try_from(*s) == Ok(seq) && seq < count =>
                {
                    out.extend_from_slice(b);
                }
                _ => return Err(missing(seq)),
            }
            seq += 1;
        }
        if out.len() != len {
            return Err(missing(seq));
        }
        Ok(out)
    }

    fn write(&self, txn: &mut Transaction, v: &Packed) -> Result<Pointer> {
        let too_long = || TypeError::ValueTooLarge { len: v.raw_len };
        let p = Pointer {
            method: v.method,
            raw_len: u32::try_from(v.raw_len).map_err(|_| too_long())?,
            stored_len: u32::try_from(v.data.len()).map_err(|_| too_long())?,
            xid: txn.write_xid()?,
            n: txn.next_value()?,
        };
        let desc = chunk_desc();
        for (seq, piece) in v.data.chunks(CHUNK).enumerate() {
            if seq % 64 == 0 {
                txn.check_interrupt()?;
            }
            let row = [
                Value::Int8(p.xid.0 as i64),
                Value::Int4(p.n as i32),
                Value::Int4(seq as i32),
                Value::Bytea(piece.to_vec()),
            ];
            let t = form_tuple(&desc, &row, p.xid, txn.command_id())?;
            // Four chunks to a page, and the rest of them.
            let more = (v.data.len() - seq * CHUNK).saturating_sub(4 * CHUNK) / CHUNK * QUARTER;
            let tid = self.heap.insert_for_expecting(&t, more, txn)?;
            self.index.insert(&chunk_key(&p, Some(seq))?, tid)?;
            txn.count_insert(self.oid);
        }
        Ok(p)
    }
}
