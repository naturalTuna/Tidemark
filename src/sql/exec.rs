//! Volcano-style executor: each plan node becomes an operator pulling rows
//! from its inputs. Hash tables, sorts, and the inner side of nested loops
//! are kept in memory as far as the statement's budget goes, and beyond that
//! on disk ([`super::spill`]).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::arrays;
use super::datum::format_value;
use super::error::{Result, SqlError};
use super::expr::{
    BinOp, CastMode, Expr, Func, SubKind, SubPlan, SubResult, arith, cast, compare,
    compare_nulls_last, in_set,
};
use super::hash::Dedup;
use super::json;
use super::keys::{KeySet, key_size};
use super::lock_rows::LockRows;
use super::plan::{
    AggCall, AggFunc, JoinKind, KeyRange, Plan, ScanOrder, SetCall, SortKey, TableFunc, WindowCall,
    tid_value,
};
use super::spill::{
    Account, Memory, NodeUse, Partitions, RowCursor, RowStore, SharedRows, Tape, TapeReader,
    row_size, value_size,
};
use super::window::Window;
use crate::access::btree::{BTree, ScanCursor};
use crate::access::gin::Search;
use crate::access::heap::{HeapFile, PageRows};
use crate::access::toast::Toast;
use crate::access::tuple::{Columns, Tid, TupleDesc, deform_columns, has_stored};
use crate::access::visibility::Me;
use crate::buffer::{BufferPool, ReadAhead};
use crate::catalog::{Catalog, IndexInfo, RelationInfo};
use crate::interrupt::Interrupt;
use crate::storage::page::BlockNumber;
use crate::txn::{RowLocker, Snapshot, TransactionManager};
use crate::types::{DataType, Numeric, Value};

pub type Row = Vec<Value>;

/// A row source.
///
/// A row's columns that the operator above does not read (it said so when
/// the tree was built, see [`Need`]) hold any value.
pub trait Operator: Send {
    fn next(&mut self) -> Result<Option<Row>>;

    /// Puts the next row in `row`, whose memory is used again; false at the
    /// end. For callers that are done with a row before they ask for the
    /// next: called again and again with the same `row`, a scan allocates
    /// nothing.
    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        match self.next()? {
            Some(r) => {
                *row = r;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// As [`Operator::next_into`] for the next row for which `accept` is
    /// true. A scan asks before it decodes what `accept` does not read
    /// (the columns its caller named when it opened the scan).
    fn next_if(
        &mut self,
        row: &mut Row,
        accept: &mut dyn FnMut(&[Value]) -> Result<bool>,
    ) -> Result<bool> {
        while self.next_into(row)? {
            if accept(row)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Passes over the next `n` rows (OFFSET). Returns how many there were.
    fn skip(&mut self, n: u64) -> Result<u64> {
        let mut row = Row::new();
        for done in 0..n {
            if !self.next_into(&mut row)? {
                return Ok(done);
            }
        }
        Ok(n)
    }
}

/// [`Operator::skip`] of a scan: a row passed over is not decoded further
/// than it takes to know that it is one.
fn skip_rows(scan: &mut dyn Operator, n: u64) -> Result<u64> {
    if n == 0 {
        return Ok(0);
    }
    let mut left = n;
    scan.next_if(&mut Row::new(), &mut |_| {
        left -= 1;
        Ok(left == 0)
    })?;
    Ok(n - left)
}

/// Which columns of an input's rows are read, so that scans decode only
/// those.
#[derive(Debug, Clone)]
struct Need(Vec<bool>);

impl Need {
    fn none(width: usize) -> Self {
        Self(vec![false; width])
    }

    fn all(width: usize) -> Self {
        Self(vec![true; width])
    }

    /// Those that `exprs` read.
    fn of<'a>(width: usize, exprs: impl IntoIterator<Item = &'a Expr>) -> Self {
        Self::none(width).and(exprs)
    }

    /// Also those that `exprs` read.
    fn and<'a>(mut self, exprs: impl IntoIterator<Item = &'a Expr>) -> Self {
        for e in exprs {
            e.walk(&mut |e| {
                if let Expr::Column(i) = e
                    && let Some(n) = self.0.get_mut(*i)
                {
                    *n = true;
                }
            });
        }
        self
    }

    /// The first `width` columns, and the others.
    fn split(mut self, width: usize) -> (Self, Self) {
        let right = self.0.split_off(width.min(self.0.len()));
        (self, Self(right))
    }
}

/// What scans need to read rows as one statement sees them.
#[derive(Clone)]
pub struct ExecEnv {
    pub pool: Arc<BufferPool>,
    pub tm: Arc<dyn TransactionManager>,
    pub snap: Snapshot,
    pub me: Me,
    /// The session's statement interrupt (`None`: cannot be interrupted).
    pub interrupt: Option<Interrupt>,
    /// Takes row locks (`None`: a reader node, where nothing is locked).
    pub locker: Option<RowLocker>,
    /// The statement's memory.
    pub mem: Memory,
}

impl ExecEnv {
    /// Fails if the statement was canceled or timed out. Called between
    /// rows, where stopping leaves nothing half done.
    pub fn check(&self) -> Result<()> {
        if let Some(i) = &self.interrupt {
            i.check()?;
        }
        Ok(())
    }
}

/// How many inner iterations an operator runs between interrupt checks
/// when it produces no row (a nested loop whose join condition rarely
/// matches, an index range being collected).
pub(super) const CHECK_EVERY: usize = 1024;

/// Appends a hashable encoding of `vals` in which equal values (by SQL
/// equality, with NULLs equal to each other as in GROUP BY and DISTINCT)
/// have equal bytes.
pub fn group_key(vals: &[Value], out: &mut Vec<u8>) {
    vals.iter().for_each(|v| group_key_value(v, out));
}

fn group_key_value(v: &Value, out: &mut Vec<u8>) {
    {
        match v {
            Value::Null => out.push(0),
            Value::Int2(x) => {
                out.push(8);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::Int4(x) => {
                out.push(1);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::Int8(x) => {
                out.push(2);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::Bool(b) => out.extend_from_slice(&[3, u8::from(*b)]),
            Value::Float8(x) => {
                out.push(4);
                let bits = if x.is_nan() {
                    f64::NAN.to_bits()
                } else if *x == 0.0 {
                    0
                } else {
                    x.to_bits()
                };
                out.extend_from_slice(&bits.to_le_bytes());
            }
            Value::Date(x) => {
                out.push(9);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::Timestamp(x) => {
                out.push(5);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::TimestampTz(x) => {
                out.push(10);
                out.extend_from_slice(&x.to_le_bytes());
            }
            Value::Text(s) => {
                out.push(6);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Value::Bpchar(s) => {
                let s = crate::types::unpadded(s);
                out.push(13);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Value::Uuid(u) => {
                out.push(11);
                out.extend_from_slice(u);
            }
            Value::Bytea(b) => {
                out.push(12);
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
            Value::Numeric(n) => {
                // The index key form: self-delimiting, scale-independent.
                out.push(7);
                crate::access::btree::key::numeric_key(n, out);
            }
            // The binder groups by no json; its text would do.
            Value::Json(s) => {
                out.push(15);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Value::Jsonb(j) => {
                // As for numbers.
                out.push(16);
                crate::access::btree::key::json_key(j.part(), out);
            }
            // Not read, so not grouped by either.
            Value::Stored(s) => {
                out.push(17);
                out.extend_from_slice(s.as_bytes());
            }
            Value::Array(a) => {
                out.push(14);
                out.extend_from_slice(&(a.items.len() as u32).to_le_bytes());
                let lower = if a.items.is_empty() { 0 } else { a.lower };
                out.extend_from_slice(&lower.to_le_bytes());
                a.items.iter().for_each(|v| group_key_value(v, out));
            }
        }
    }
}

/// Puts the [`group_key`] of the values of `exprs` over `row` in `out`, in
/// place of what it held. False if one is NULL.
fn key_into(exprs: &[Expr], row: &[Value], out: &mut Vec<u8>) -> Result<bool> {
    out.clear();
    let mut no_null = true;
    for e in exprs {
        let v = e.eval_ref(row)?;
        no_null &= !v.is_null();
        group_key_value(&v, out);
    }
    Ok(no_null)
}

pub(super) fn eval_all(exprs: &[Expr], row: &[Value]) -> Result<Row> {
    exprs.iter().map(|e| e.eval(row)).collect()
}

pub(super) fn passes(filter: &Option<Expr>, row: &[Value]) -> Result<bool> {
    Ok(match filter {
        Some(f) => f.holds(row)?,
        None => true,
    })
}

/// Decodes the tuples of a scan: first the columns that decide whether the
/// row is wanted, and only if it is the others that are read.
struct RowReader {
    desc: TupleDesc,
    filter: Option<Expr>,
    deciding: Columns,
    others: Columns,
    toast: Toast,
    mem: Memory,
    /// Leave the values that are compressed or not in the row unread, for
    /// an UPDATE to pass on; only the filter sees them.
    raw: bool,
}

impl RowReader {
    /// `checked`: the columns the caller of [`RowReader::read`] looks at
    /// itself to decide.
    fn new(
        table: &RelationInfo,
        env: &ExecEnv,
        filter: Option<Expr>,
        need: Need,
        checked: Need,
        raw: bool,
    ) -> Self {
        let desc = table.desc();
        let deciding = checked.and(&filter).0;
        let others = need.0.iter().zip(&deciding).map(|(&n, &d)| n && !d);
        Self {
            others: Columns::new(&desc, others.collect()),
            deciding: Columns::new(&desc, deciding),
            desc,
            filter,
            toast: Toast::new(table.toast, &env.pool),
            mem: env.mem.clone(),
            raw,
        }
    }

    /// Reads the values in the columns `cols` of `row` that are compressed
    /// or elsewhere.
    fn read_stored(&self, row: &mut Row, cols: &Columns) -> Result<()> {
        for (i, v) in row.iter().enumerate() {
            if let Value::Stored(s) = v
                && cols.has(i)
                && let Some(p) = s.as_pointer()
            {
                self.mem.read_large(p.raw_len as usize)?;
            }
        }
        Ok(self.toast.read_columns(&self.desc, row, |i| cols.has(i))?)
    }

    /// Decodes `tuple` into `row` if `check`, the filter and then `accept`
    /// hold.
    fn read(
        &self,
        tuple: &[u8],
        row: &mut Row,
        check: impl FnOnce(&[Value]) -> Result<bool>,
        accept: impl FnOnce(&[Value]) -> Result<bool>,
    ) -> Result<bool> {
        let width = self.desc.attrs.len();
        if row.len() != width {
            row.clear();
            row.resize(width, Value::Null);
        }
        let stored = has_stored(tuple);
        deform_columns(&self.desc, tuple, &self.deciding, row)?;
        if stored {
            self.read_stored(row, &self.deciding)?;
        }
        if !check(row)? || !passes(&self.filter, row)? || !accept(row)? {
            return Ok(false);
        }
        deform_columns(&self.desc, tuple, &self.others, row)?;
        if stored && self.raw {
            deform_columns(&self.desc, tuple, &self.deciding, row)?;
        } else if stored {
            self.read_stored(row, &self.others)?;
        }
        Ok(true)
    }
}

/// Sequential scan returning visible rows with their TIDs.
pub struct SeqScan {
    heap: HeapFile,
    env: Arc<ExecEnv>,
    reader: RowReader,
    nblocks: u32,
    next_blk: u32,
    ahead: ReadAhead,
    /// The visible tuples of the block read last, and the next one to look
    /// at.
    page: PageRows,
    pos: usize,
}

impl SeqScan {
    fn new(heap: HeapFile, reader: RowReader, env: Arc<ExecEnv>) -> Result<Self> {
        let nblocks = heap.nblocks()?;
        Ok(Self {
            heap,
            env,
            reader,
            nblocks,
            next_blk: 0,
            ahead: ReadAhead::default(),
            page: PageRows::default(),
            pos: 0,
        })
    }

    /// Puts the next row that `accept` takes in `row` and returns its TID.
    fn advance(
        &mut self,
        row: &mut Row,
        mut accept: impl FnMut(&[Value]) -> Result<bool>,
    ) -> Result<Option<Tid>> {
        loop {
            while let Some((tid, t)) = self.page.get(self.pos) {
                self.pos += 1;
                if self.reader.read(t, row, |_| Ok(true), &mut accept)? {
                    return Ok(Some(tid));
                }
            }
            if self.next_blk >= self.nblocks {
                return Ok(None);
            }
            self.env.check()?;
            let blk = BlockNumber(self.next_blk);
            self.heap
                .read_ahead(&mut self.ahead, self.next_blk, self.nblocks);
            self.next_blk += 1;
            self.pos = 0;
            let env = &self.env;
            self.heap
                .read_page_into(blk, &env.snap, &env.me, env.tm.as_ref(), &mut self.page)?;
        }
    }

    pub fn next_with_tid(&mut self) -> Result<Option<(Tid, Row)>> {
        let mut row = Row::new();
        Ok(self.advance(&mut row, |_| Ok(true))?.map(|tid| (tid, row)))
    }
}

impl Operator for SeqScan {
    fn next(&mut self) -> Result<Option<Row>> {
        Ok(self.next_with_tid()?.map(|(_, r)| r))
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        Ok(self.advance(row, |_| Ok(true))?.is_some())
    }

    fn next_if(
        &mut self,
        row: &mut Row,
        accept: &mut dyn FnMut(&[Value]) -> Result<bool>,
    ) -> Result<bool> {
        Ok(self.advance(row, accept)?.is_some())
    }

    fn skip(&mut self, n: u64) -> Result<u64> {
        skip_rows(self, n)
    }
}

/// Index scan: TIDs in key order from the index ranges, each fetched from
/// the heap if visible. The TIDs are read one index leaf at a time, so a
/// scan that is not run to its end (LIMIT) reads little of the index.
pub struct IndexScan {
    heap: HeapFile,
    env: Arc<ExecEnv>,
    reader: RowReader,
    tree: BTree,
    /// The ranges after the one `cursor` is in.
    ranges: std::vec::IntoIter<KeyRange>,
    cursor: Option<ScanCursor>,
    /// The entries of the leaf read last, and the next one to look at.
    entries: Vec<Tid>,
    /// Their keys, if `keyed`.
    keys: Vec<Vec<u8>>,
    pos: usize,
    /// The visible rows of the entries before `pos` that were fetched
    /// together, the next one to look at, and the place in `entries` of
    /// each.
    rows: PageRows,
    row: usize,
    origin: Vec<usize>,
    /// How many entries to fetch together next, if they are on one page:
    /// few at first, for a scan that is not run to its end.
    batch: usize,
    /// The key of the row being looked at.
    key: Vec<u8>,
    /// If the rows must come in the order of the index: to compute a row's
    /// key.
    keyed: Option<(Arc<RelationInfo>, Arc<IndexInfo>)>,
    backward: bool,
    seen: SeenTids,
    /// Through an inverted index: where the entries come from, and how many
    /// to ask for next. It gives each TID once, without its key.
    search: Option<(Search, usize)>,
}

/// The TIDs an index scan has returned. Most scans return one row, so the
/// first is kept apart and the set (hashing, an allocation) is used only
/// from the second on.
#[derive(Default)]
struct SeenTids {
    first: Option<Tid>,
    rest: HashSet<Tid, BuildHasherDefault<TidHasher>>,
}

/// A cheap hash of a [`Tid`]: its numbers put together and spread by a
/// multiplication (nobody chooses them, so it needs no secret).
#[derive(Default)]
struct TidHasher(u64);

impl Hasher for TidHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) ^ u64::from(b);
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0 = (self.0 << 32) ^ u64::from(n);
    }

    fn write_u16(&mut self, n: u16) {
        self.0 = (self.0 << 16) ^ u64::from(n);
    }

    fn finish(&self) -> u64 {
        let h = self.0.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^ (h >> 32)
    }
}

impl SeenTids {
    /// Records `tid`; false if it was already recorded.
    fn insert(&mut self, tid: Tid) -> bool {
        match self.first {
            None => {
                self.first = Some(tid);
                true
            }
            Some(f) if f == tid => false,
            Some(_) => self.rest.insert(tid),
        }
    }
}

impl IndexScan {
    /// Opens `plan`, a [`Plan::IndexScan`].
    fn open(
        plan: &Plan,
        env: &Arc<ExecEnv>,
        need: Need,
        mut checked: Need,
        raw: bool,
    ) -> Result<Self> {
        let (table, index, mut ranges, order, filter, query) = match plan {
            Plan::IndexScan {
                table,
                index,
                ranges,
                order,
                filter,
            } => (table, index, ranges.clone(), *order, filter, None),
            Plan::GinScan {
                table,
                index,
                query: query @ Some(_),
                filter,
            } => {
                let none = Vec::new();
                (table, index, none, ScanOrder::Any, filter, query.as_ref())
            }
            _ => return Err(SqlError::internal("not an index scan")),
        };
        let backward = order == ScanOrder::Backward;
        if backward {
            ranges.reverse();
        }
        let keyed = (order != ScanOrder::Any).then(|| (table.clone(), index.clone()));
        if keyed.is_some() {
            for &c in &index.columns {
                if let Some(n) = checked.0.get_mut(usize::from(c).wrapping_sub(1)) {
                    *n = true;
                }
            }
        }
        Ok(Self {
            heap: HeapFile::open(table.rel, env.pool.clone())?,
            env: env.clone(),
            reader: RowReader::new(table, env, filter.clone(), need, checked, raw),
            tree: index.open_tree(&env.pool),
            ranges: ranges.into_iter(),
            cursor: None,
            entries: Vec::new(),
            keys: Vec::new(),
            pos: 0,
            rows: PageRows::default(),
            row: 0,
            origin: Vec::new(),
            batch: 1,
            key: Vec::new(),
            keyed,
            backward,
            seen: SeenTids::default(),
            search: query.map(|q| (Search::new(q), 1)),
        })
    }

    /// Reads the next leaf with entries in the ranges; false at the end.
    fn next_leaf(&mut self) -> Result<bool> {
        self.entries.clear();
        self.pos = 0;
        if let Some((search, want)) = &mut self.search {
            let env = &self.env;
            while self.entries.len() < *want {
                match search.next(&self.tree, &mut || env.check())? {
                    Some(tid) => self.entries.push(tid),
                    None => break,
                }
            }
            *want = (*want * 2).min(256);
            return Ok(!self.entries.is_empty());
        }
        while self.entries.is_empty() {
            self.env.check()?;
            if let Some(c) = &mut self.cursor {
                let more = if self.keyed.is_some() {
                    let found = c.next_leaf(&self.tree)?;
                    let more = found.is_some();
                    (self.keys, self.entries) = found.into_iter().flatten().unzip();
                    more
                } else {
                    c.next_tids(&self.tree, &mut self.entries)?
                };
                if more {
                    continue;
                }
            }
            let Some((lower, upper)) = self.ranges.next() else {
                self.cursor = None;
                return Ok(false);
            };
            self.cursor = Some(ScanCursor::new(
                lower,
                upper,
                self.keyed.is_some(),
                self.backward,
            ));
        }
        Ok(true)
    }

    /// Fetches the rows of the next entries that point at one page; false
    /// at the end.
    fn next_rows(&mut self) -> Result<bool> {
        const MOST: usize = 64;
        if self.pos == self.entries.len() && !self.next_leaf()? {
            return Ok(false);
        }
        let env = &self.env;
        env.check()?;
        let start = self.pos;
        let blk = self.entries[start].blk;
        let count = (self.entries[start..].iter())
            .take(self.batch)
            .take_while(|tid| tid.blk == blk)
            .count();
        self.pos += count;
        self.batch = (self.batch * 2).min(MOST);
        self.row = 0;
        self.origin.clear();
        let slots = self.entries[start..self.pos].iter().map(|tid| tid.slot);
        self.heap.fetch_visible_into(
            blk,
            slots,
            &env.snap,
            &env.me,
            env.tm.as_ref(),
            &mut self.rows,
            |i| self.origin.push(start + i),
        )?;
        Ok(true)
    }

    /// Puts the next row that `accept` takes in `row` and returns its TID.
    fn advance(
        &mut self,
        row: &mut Row,
        mut accept: impl FnMut(&[Value]) -> Result<bool>,
    ) -> Result<Option<Tid>> {
        loop {
            while let Some((tid, t)) = self.rows.get(self.row) {
                let entry = self.origin[self.row];
                self.row += 1;
                // Entries under several keys may lead to one version of a
                // HOT chain (an index built over the chain; see
                // `create_index`). It is returned once, and where the order
                // matters at the place of its own key.
                if self.keyed.is_none() && self.search.is_none() && !self.seen.insert(tid) {
                    continue;
                }
                let at_its_place = |row: &[Value]| match &self.keyed {
                    Some((table, index)) => {
                        Catalog::index_key_into(table, index, row, &mut self.key)?;
                        Ok(self.key == self.keys[entry])
                    }
                    None => Ok(true),
                };
                if self.reader.read(t, row, at_its_place, &mut accept)? {
                    return Ok(Some(tid));
                }
            }
            if !self.next_rows()? {
                return Ok(None);
            }
        }
    }

    pub fn next_with_tid(&mut self) -> Result<Option<(Tid, Row)>> {
        let mut row = Row::new();
        Ok(self.advance(&mut row, |_| Ok(true))?.map(|tid| (tid, row)))
    }
}

impl Operator for IndexScan {
    fn next(&mut self) -> Result<Option<Row>> {
        Ok(self.next_with_tid()?.map(|(_, r)| r))
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        Ok(self.advance(row, |_| Ok(true))?.is_some())
    }

    fn next_if(
        &mut self,
        row: &mut Row,
        accept: &mut dyn FnMut(&[Value]) -> Result<bool>,
    ) -> Result<bool> {
        Ok(self.advance(row, accept)?.is_some())
    }

    fn skip(&mut self, n: u64) -> Result<u64> {
        skip_rows(self, n)
    }
}

/// A scan of one table returning TIDs (UPDATE and DELETE targets).
pub enum TableScan {
    Seq(Box<SeqScan>),
    Index(Box<IndexScan>),
}

impl TableScan {
    pub fn next_with_tid(&mut self) -> Result<Option<(Tid, Row)>> {
        match self {
            TableScan::Seq(s) => s.next_with_tid(),
            TableScan::Index(s) => s.next_with_tid(),
        }
    }
}

/// Opens a scan node of the plan (`Scan` or `IndexScan`) for an UPDATE or
/// DELETE: it decodes every column, but leaves large values unread
/// ([`Value::Stored`]).
pub fn table_scan(plan: &Plan, env: &Arc<ExecEnv>) -> Result<TableScan> {
    let width = plan.width();
    open_scan(plan, env, Need::all(width), Need::none(width), true)
}

/// For each of `width` columns whether `exprs` read it.
pub fn columns_of<'a>(width: usize, exprs: impl IntoIterator<Item = &'a Expr>) -> Vec<bool> {
    Need::of(width, exprs).0
}

/// Opens a scan node of the plan of whose rows the columns `need` are read,
/// `checked` already by the `accept` of [`Operator::next_if`].
fn open_scan(
    plan: &Plan,
    env: &Arc<ExecEnv>,
    need: Need,
    checked: Need,
    raw: bool,
) -> Result<TableScan> {
    match plan {
        Plan::Scan { table, filter }
        | Plan::GinScan {
            table,
            filter,
            query: None,
            ..
        } => {
            let heap = HeapFile::open(table.rel, env.pool.clone())?;
            let reader = RowReader::new(table, env, filter.clone(), need, checked, raw);
            Ok(TableScan::Seq(Box::new(SeqScan::new(
                heap,
                reader,
                env.clone(),
            )?)))
        }
        Plan::IndexScan { .. } | Plan::GinScan { .. } => Ok(TableScan::Index(Box::new(
            IndexScan::open(plan, env, need, checked, raw)?,
        ))),
        _ => Err(SqlError::internal("not a table scan")),
    }
}

struct TidScan(TableScan);

impl Operator for TidScan {
    fn next(&mut self) -> Result<Option<Row>> {
        Ok(self.0.next_with_tid()?.map(|(tid, mut row)| {
            row.push(tid_value(tid));
            row
        }))
    }
}

struct Values {
    rows: std::vec::IntoIter<Vec<Expr>>,
}

impl Operator for Values {
    fn next(&mut self) -> Result<Option<Row>> {
        match self.rows.next() {
            Some(exprs) => Ok(Some(eval_all(&exprs, &[])?)),
            None => Ok(None),
        }
    }
}

/// The rows of generate_series().
struct Series {
    next: Option<i64>,
    stop: i64,
    step: i64,
    /// Whether the values are int4.
    int4: bool,
}

impl Operator for Series {
    fn next(&mut self) -> Result<Option<Row>> {
        let Some(n) = self.next.filter(|&n| {
            if self.step > 0 {
                n <= self.stop
            } else {
                n >= self.stop
            }
        }) else {
            return Ok(None);
        };
        // The series ends where the type does.
        self.next = n.checked_add(self.step);
        Ok(Some(vec![match i32::try_from(n) {
            Ok(n) if self.int4 => Value::Int4(n),
            _ => Value::Int8(n),
        }]))
    }
}

/// The rows of a set-returning function whose arguments, over `row`, are
/// `args`.
fn function_rows(func: TableFunc, args: &[Expr], row: &[Value]) -> Result<Box<dyn Operator>> {
    let none = || {
        Box::new(Values {
            rows: Vec::new().into_iter(),
        })
    };
    let args = eval_all(args, row)?;
    if args.iter().any(Value::is_null) {
        return Ok(none());
    }
    let int = |v: &Value| match v {
        Value::Int4(n) => Ok(i64::from(*n)),
        Value::Int8(n) => Ok(*n),
        _ => Err(SqlError::internal("generate_series argument")),
    };
    match (func, args.as_slice()) {
        (TableFunc::Series, [start, stop, rest @ ..]) => {
            let step = rest.first().map_or(Ok(1), int)?;
            if step == 0 {
                return Err(SqlError::new(
                    super::error::code::INVALID_PARAMETER_VALUE,
                    "step size cannot equal zero",
                ));
            }
            Ok(Box::new(Series {
                next: Some(int(start)?),
                stop: int(stop)?,
                step,
                int4: matches!(start, Value::Int4(_)),
            }))
        }
        (TableFunc::Unnest, [Value::Array(a)]) => {
            let rows: Vec<_> = (a.items.iter())
                .map(|v| vec![Expr::Const(v.clone())])
                .collect();
            Ok(Box::new(Values {
                rows: rows.into_iter(),
            }))
        }
        (TableFunc::Subscripts, [Value::Array(a), dimension]) => {
            if a.items.is_empty() || int(dimension)? != 1 {
                return Ok(none());
            }
            Ok(Box::new(Series {
                next: Some(i64::from(a.lower)),
                stop: i64::from(a.upper()),
                step: 1,
                int4: true,
            }))
        }
        (TableFunc::Expand, [Value::Array(a)]) => {
            let rows: Vec<_> = (a.items.iter().zip(1..))
                .map(|(v, i)| {
                    let row = format!("({},{i})", format_value(v).unwrap_or_default());
                    vec![Expr::Const(Value::Text(row))]
                })
                .collect();
            Ok(Box::new(Values {
                rows: rows.into_iter(),
            }))
        }
        (TableFunc::Json(what), [v]) => {
            let row = |r: Row| r.into_iter().map(Expr::Const).collect();
            let rows: Vec<_> = (json::expand(what, v)?.into_iter()).map(row).collect();
            Ok(Box::new(Values {
                rows: rows.into_iter(),
            }))
        }
        _ => Err(SqlError::internal("function arguments")),
    }
}

/// See [`Plan::ProjectSet`].
struct ProjectSet {
    input: Box<dyn Operator>,
    calls: Vec<SetCall>,
    outer: bool,
    /// The input row, and what each call still has for it (`None`: it
    /// ended).
    row: Row,
    sets: Vec<Option<Box<dyn Operator>>>,
    unmatched: bool,
}

impl Operator for ProjectSet {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            // Of a row just read for which there may be none.
            let mut any = std::mem::take(&mut self.unmatched);
            let mut out = Vec::with_capacity(self.row.len() + self.calls.len());
            out.extend_from_slice(&self.row);
            for (set, call) in self.sets.iter_mut().zip(&self.calls) {
                let next = match set {
                    Some(s) => s.next()?,
                    None => None,
                };
                any |= next.is_some();
                if next.is_none() {
                    *set = None;
                }
                match next {
                    Some(r) => out.extend(r),
                    None => out.extend(std::iter::repeat_n(Value::Null, call.func.width())),
                }
            }
            if any {
                return Ok(Some(out));
            }
            let Some(row) = self.input.next()? else {
                return Ok(None);
            };
            self.sets = self
                .calls
                .iter()
                .map(|c| function_rows(c.func, &c.args, &row).map(Some))
                .collect::<Result<_>>()?;
            self.unmatched = self.outer;
            self.row = row;
        }
    }
}

struct Filter {
    input: Box<dyn Operator>,
    pred: Expr,
}

impl Operator for Filter {
    fn next(&mut self) -> Result<Option<Row>> {
        while let Some(row) = self.input.next()? {
            if self.pred.holds(&row)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        while self.input.next_into(row)? {
            if self.pred.holds(row)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct Project {
    input: Box<dyn Operator>,
    exprs: Vec<Expr>,
    /// For each of `exprs` that is a column no other one reads, that
    /// column: its value is moved, not copied.
    moved: Vec<Option<usize>>,
    /// The input row.
    row: Row,
}

impl Project {
    fn new(input: Box<dyn Operator>, exprs: Vec<Expr>, width: usize) -> Self {
        let mut reads = vec![0u32; width];
        for e in &exprs {
            e.walk(&mut |e| {
                if let Expr::Column(i) = e
                    && let Some(n) = reads.get_mut(*i)
                {
                    *n += 1;
                }
            });
        }
        let moved = exprs
            .iter()
            .map(|e| match e {
                Expr::Column(i) if reads.get(*i) == Some(&1) => Some(*i),
                _ => None,
            })
            .collect();
        Self {
            input,
            exprs,
            moved,
            row: Row::new(),
        }
    }
}

impl Operator for Project {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut out = Row::with_capacity(self.exprs.len());
        Ok(self.next_into(&mut out)?.then_some(out))
    }

    fn next_into(&mut self, out: &mut Row) -> Result<bool> {
        if !self.input.next_into(&mut self.row)? {
            return Ok(false);
        }
        out.clear();
        for (e, moved) in self.exprs.iter().zip(&self.moved) {
            out.push(match moved.and_then(|i| self.row.get_mut(i)) {
                Some(v) => std::mem::replace(v, Value::Null),
                None => e.eval(&self.row)?,
            });
        }
        Ok(true)
    }

    fn skip(&mut self, n: u64) -> Result<u64> {
        if self.moved.iter().all(Option::is_some) {
            return self.input.skip(n); // nothing to compute
        }
        let mut row = Row::new();
        for done in 0..n {
            if !self.next_into(&mut row)? {
                return Ok(done);
            }
        }
        Ok(n)
    }
}

fn collect(op: &mut dyn Operator, env: &ExecEnv, memory: &Memory) -> Result<RowStore> {
    let mut rows = RowStore::new(memory);
    while let Some(r) = op.next()? {
        rows.push(r)?;
        // Not every input is a scan, which checks by itself.
        if rows.len().is_multiple_of(CHECK_EVERY) {
            env.check()?;
        }
    }
    Ok(rows)
}

/// Puts the values of `left` and then of `right` in `out`.
fn join_into(left: &[Value], right: &[Value], out: &mut Row) {
    out.clear();
    out.reserve(left.len() + right.len());
    out.extend_from_slice(left);
    out.extend_from_slice(right);
}

/// Puts the values of `left` and then `width` NULLs in `out`.
fn join_nulls(left: &[Value], width: usize, out: &mut Row) {
    join_into(left, &[], out);
    out.resize(left.len() + width, Value::Null);
}

/// Nested loop join over the materialized right input.
struct NestedLoop {
    left: Box<dyn Operator>,
    right: RowStore,
    /// The next right row to look at.
    at: RowCursor,
    pos: usize,
    /// Which right rows have matched (kept only for a join that returns
    /// the others at the end), and whether it is the time for those.
    right_matched: Vec<bool>,
    ending: bool,
    left_width: usize,
    right_width: usize,
    kind: JoinKind,
    on: Option<Expr>,
    /// The left row being joined, if `active`.
    current: Row,
    active: bool,
    matched: bool,
    env: Arc<ExecEnv>,
}

impl NestedLoop {
    /// Puts the next right row nothing matched in `out`, with NULLs on the
    /// left.
    fn next_unmatched(&mut self, out: &mut Row) -> Result<bool> {
        if !self.kind.keeps_right() {
            return Ok(false);
        }
        if !std::mem::replace(&mut self.ending, true) {
            self.at.rewind();
            self.pos = 0;
        }
        while let Some(right) = self.right.next(&mut self.at)? {
            self.pos += 1;
            if !self.right_matched[self.pos - 1] {
                join_nulls(&[], self.left_width, out);
                out.extend_from_slice(right);
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Operator for NestedLoop {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, out: &mut Row) -> Result<bool> {
        loop {
            if !self.active {
                if self.ending || !self.left.next_into(&mut self.current)? {
                    return self.next_unmatched(out);
                }
                self.active = true;
                self.at.rewind();
                self.pos = 0;
                self.matched = false;
            }
            join_into(&self.current, &[], out);
            while let Some(right) = self.right.next(&mut self.at)? {
                if self.pos.is_multiple_of(CHECK_EVERY) {
                    self.env.check()?;
                }
                out.truncate(self.current.len());
                out.extend_from_slice(right);
                self.pos += 1;
                if passes(&self.on, out)? {
                    self.matched = true;
                    if let Some(m) = self.right_matched.get_mut(self.pos - 1) {
                        *m = true;
                    }
                    return Ok(true);
                }
            }
            self.active = false;
            if self.kind.keeps_left() && !self.matched {
                join_nulls(&self.current, self.right_width, out);
                return Ok(true);
            }
        }
    }
}

/// Rows without the columns nobody reads, one after the other: a vector for
/// each, with places for all columns, would take several times the memory.
struct PackedRows {
    /// The columns kept, and how many a row has.
    columns: Vec<usize>,
    width: usize,
    values: Vec<Value>,
    len: usize,
}

impl PackedRows {
    fn new(read: &Need) -> Self {
        let columns = read.0.iter().enumerate().filter(|(_, r)| **r);
        Self {
            columns: columns.map(|(i, _)| i).collect(),
            width: read.0.len(),
            values: Vec::new(),
            len: 0,
        }
    }

    /// Adds a row, whose values it takes, and returns the memory they need.
    fn push(&mut self, row: &mut [Value]) -> Result<usize> {
        let mut size = 0;
        for &c in &self.columns {
            let v = (row.get_mut(c)).ok_or_else(|| SqlError::internal("a row too short"))?;
            size += value_size(v);
            self.values.push(std::mem::replace(v, Value::Null));
        }
        self.len += 1;
        Ok(size)
    }

    /// The values kept of row `i`.
    fn get(&self, i: usize) -> &[Value] {
        let n = self.columns.len();
        &self.values[i * n..(i + 1) * n]
    }

    /// Where column `c` is among them.
    fn place(&self, c: usize) -> Option<usize> {
        self.columns.binary_search(&c).ok()
    }

    /// Appends row `i` to `out`, with NULL in the columns nobody reads.
    fn append(&self, i: usize, out: &mut Row) {
        if self.columns.len() == self.width {
            out.extend_from_slice(self.get(i));
            return;
        }
        let from = out.len();
        out.resize(from + self.width, Value::Null);
        for (&c, v) in self.columns.iter().zip(self.get(i)) {
            out[from + c].clone_from(v);
        }
    }

    /// Moves row `i` to `out`, in place of what it held. Returns the memory
    /// that is no longer needed here.
    fn take(&mut self, i: usize, out: &mut Row) -> usize {
        out.clear();
        out.resize(self.width, Value::Null);
        let n = self.columns.len();
        let mut size = 0;
        for (&c, v) in self
            .columns
            .iter()
            .zip(&mut self.values[i * n..(i + 1) * n])
        {
            size += value_size(v) - size_of::<Value>();
            out[c] = std::mem::replace(v, Value::Null);
        }
        size
    }

    fn clear(&mut self) {
        self.values.clear();
        self.len = 0;
    }
}

/// The hash table of a join.
struct JoinTable {
    rows: PackedRows,
    /// Which rows have matched (kept only for a join that returns the
    /// others at the end), and the next one to look at then.
    matched: Vec<bool>,
    pos: usize,
    /// The keys of the rows; at each one's number, the first and the last
    /// row with it.
    keys: KeySet,
    first: Vec<usize>,
    last: Vec<usize>,
    /// For each row, the next one with the same key ([`NO_ROW`]: none).
    next: Vec<usize>,
    account: Account,
}

const NO_ROW: usize = usize::MAX;

impl JoinTable {
    fn new(memory: &Memory, read: &Need) -> Self {
        Self {
            rows: PackedRows::new(read),
            matched: Vec::new(),
            pos: 0,
            keys: KeySet::default(),
            first: Vec::new(),
            last: Vec::new(),
            next: Vec::new(),
            account: memory.account(),
        }
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.matched.clear();
        self.pos = 0;
        self.keys = KeySet::default();
        self.first.clear();
        self.last.clear();
        self.next.clear();
        self.account.clear();
    }

    /// Adds a row, taking the values it keeps out of `row`; `key`: `None`
    /// for one that matches nothing. `kept`: the join returns unmatched rows.
    fn add(&mut self, key: Option<&[u8]>, row: &mut [Value], kept: bool) -> Result<()> {
        let at = self.rows.len;
        let mut size = self.rows.push(row)? + 2 * size_of::<usize>();
        if let Some(key) = key {
            let (number, new) = self.keys.insert(key);
            if new {
                self.first.push(at);
                self.last.push(at);
                size += key_size(key.len()) + 2 * size_of::<usize>();
            } else {
                self.next[self.last[number]] = at;
                self.last[number] = at;
            }
        }
        self.next.push(NO_ROW);
        if kept {
            self.matched.push(false);
        }
        self.account.grow(size)
    }

    /// Puts the next row nothing matched in `out`, with NULLs on the left.
    fn next_unmatched(&mut self, left_width: usize, out: &mut Row) -> bool {
        while let Some(&m) = self.matched.get(self.pos) {
            self.pos += 1;
            if !m {
                join_nulls(&[], left_width, out);
                self.rows.append(self.pos - 1, out);
                return true;
            }
        }
        false
    }
}

/// Hash join: builds on the right input, probes with the left.
///
/// If the right input does not fit in memory, both are divided by the hash
/// of the key and the parts joined one after the other. A right part that
/// is still too large (many rows with one key, which no division takes
/// apart) is loaded piece by piece, each joined to the whole left part.
struct HashJoin {
    left: Option<Box<dyn Operator>>,
    table: JoinTable,
    parts: Option<JoinParts>,
    left_width: usize,
    right_width: usize,
    kind: JoinKind,
    left_keys: Vec<Expr>,
    right_keys: Vec<Expr>,
    residual: Option<Expr>,
    /// The left row being joined, if `active`; the next right row with its
    /// key; and whether one before was joined to it.
    current: Row,
    active: bool,
    at: usize,
    matched: bool,
    key: Vec<u8>,
    memory: Memory,
}

/// The two inputs of a hash join on disk.
struct JoinParts {
    /// The right input while it is divided, then the parts not yet joined,
    /// right and left.
    right: Option<Partitions>,
    waiting: Vec<(Tape, Tape)>,
    /// The parts being joined.
    build: Option<TapeReader>,
    probe: Option<TapeReader>,
    /// More of the right part follows after what is in the table.
    more: bool,
    /// The number of the current row in the left part.
    row: usize,
    /// If the right part comes in pieces: which left rows have matched.
    matched: Option<Vec<bool>>,
}

impl HashJoin {
    #[allow(clippy::too_many_arguments)]
    fn new(
        left: Box<dyn Operator>,
        mut right: Box<dyn Operator>,
        (left_width, right_width): (usize, usize),
        kind: JoinKind,
        left_keys: Vec<Expr>,
        right_keys: Vec<Expr>,
        residual: Option<Expr>,
        right_read: &Need,
        memory: Memory,
    ) -> Result<Self> {
        let mut table = JoinTable::new(&memory, right_read);
        let mut parts: Option<Partitions> = None;
        let mut key = Vec::new();
        let mut r = Row::new();
        while right.next_into(&mut r)? {
            // NULL never equals anything.
            let can_match = key_into(&right_keys, &r, &mut key)?;
            if !can_match && !kind.keeps_right() {
                continue;
            }
            if let Some(p) = &mut parts {
                p.push(&key, &r)?;
                continue;
            }
            table.add(can_match.then_some(&key), &mut r, kind.keeps_right())?;
            if table.account.full() {
                let mut p = Partitions::new(&memory, 0);
                for i in 0..table.rows.len {
                    r.clear();
                    table.rows.append(i, &mut r);
                    key_into(&right_keys, &r, &mut key)?;
                    p.push(&key, &r)?;
                }
                table.clear();
                parts = Some(p);
            }
        }
        Ok(Self {
            left: Some(left),
            table,
            parts: parts.map(|right| JoinParts {
                right: Some(right),
                waiting: Vec::new(),
                build: None,
                probe: None,
                more: false,
                row: 0,
                matched: None,
            }),
            left_width,
            right_width,
            kind,
            left_keys,
            right_keys,
            residual,
            current: Row::new(),
            active: false,
            at: NO_ROW,
            matched: false,
            key,
            memory,
        })
    }

    /// Divides the left input as the right one was.
    fn divide_left(&mut self) -> Result<()> {
        let (Some(parts), Some(mut left)) = (&mut self.parts, self.left.take()) else {
            return Ok(());
        };
        let mut divided = Partitions::new(&self.memory, 0);
        while left.next_into(&mut self.current)? {
            let can_match = key_into(&self.left_keys, &self.current, &mut self.key)?;
            if can_match || self.kind.keeps_left() {
                divided.push(&self.key, &self.current)?;
            }
        }
        let right = parts.right.take().map(Partitions::into_tapes);
        parts.waiting = (right.unwrap_or_default().into_iter())
            .zip(divided.into_tapes())
            .filter(|(r, l)| {
                !(l.is_empty() && !self.kind.keeps_right()
                    || r.is_empty() && !self.kind.keeps_left())
            })
            .collect();
        Ok(())
    }

    /// Loads what the left rows are to be joined with next: the next piece
    /// of the right part or, after its last one, the next part. False if
    /// there is none.
    fn next_table(&mut self) -> Result<bool> {
        let Some(parts) = &mut self.parts else {
            return Ok(false);
        };
        self.table.clear();
        if parts.more {
            if let Some(p) = &mut parts.probe {
                p.rewind();
            }
        } else {
            let Some((right, left)) = parts.waiting.pop() else {
                return Ok(false);
            };
            parts.build = Some(right.into_reader());
            parts.probe = Some(left.into_rereader());
            parts.matched = None;
        }
        parts.row = 0;
        parts.more = false;
        let Some(build) = &mut parts.build else {
            return Ok(false);
        };
        let mut row = Row::new();
        while build.next_into(&mut row)? {
            let can_match = key_into(&self.right_keys, &row, &mut self.key)?;
            let key = can_match.then_some(self.key.as_slice());
            self.table.add(key, &mut row, self.kind.keeps_right())?;
            if self.table.account.full() {
                parts.more = true;
                parts.matched.get_or_insert_default();
                break;
            }
        }
        Ok(true)
    }

    fn next_left(&mut self) -> Result<bool> {
        match (&mut self.left, &mut self.parts) {
            (Some(left), _) => left.next_into(&mut self.current),
            (None, Some(parts)) => {
                let Some(probe) = &mut parts.probe else {
                    return Ok(false);
                };
                parts.row += 1;
                probe.next_into(&mut self.current)
            }
            (None, None) => Ok(false),
        }
    }

    /// Notes that the current left row has matched, and whether it did in
    /// an earlier piece of the right part.
    fn matched_in_parts(&mut self, now: bool) -> bool {
        let Some(JoinParts {
            matched: Some(m),
            row,
            ..
        }) = &mut self.parts
        else {
            return false;
        };
        let i = *row - 1;
        if m.len() <= i {
            m.resize(i + 1, false);
        }
        m[i] |= now;
        m[i]
    }
}

impl Operator for HashJoin {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, out: &mut Row) -> Result<bool> {
        if self.parts.is_some() && self.left.is_some() {
            self.divide_left()?;
        }
        loop {
            while self.at != NO_ROW {
                let i = self.at;
                self.at = self.table.next[i];
                out.clear();
                out.extend_from_slice(&self.current);
                self.table.rows.append(i, out);
                if passes(&self.residual, out)? {
                    if !self.matched {
                        self.matched = true;
                        self.matched_in_parts(true);
                    }
                    if let Some(m) = self.table.matched.get_mut(i) {
                        *m = true;
                    }
                    return Ok(true);
                }
            }
            if std::mem::take(&mut self.active)
                && self.kind.keeps_left()
                && !self.matched
                && !self.parts.as_ref().is_some_and(|p| p.more)
                && !self.matched_in_parts(false)
            {
                join_nulls(&self.current, self.right_width, out);
                return Ok(true);
            }
            if !self.next_left()? {
                if self.table.next_unmatched(self.left_width, out) {
                    return Ok(true);
                }
                if !self.next_table()? {
                    return Ok(false);
                }
                continue;
            }
            self.active = true;
            self.matched = false;
            if key_into(&self.left_keys, &self.current, &mut self.key)?
                && let Some(number) = self.table.keys.get(&self.key)
            {
                self.at = self.table.first[number];
            }
        }
    }
}

/// Running state of one aggregate in one group.
#[derive(Debug, Clone)]
pub(super) enum Acc {
    Count(i64),
    SumInt(Option<i64>),
    SumFloat(Option<f64>),
    Avg {
        sum: f64,
        n: i64,
    },
    /// sum(int8) and sum(numeric).
    SumNumeric(Exact),
    /// avg of integers and numerics: exact sum over the count.
    AvgNumeric(Exact),
    MinMax(Option<Value>),
    Bool(Option<bool>),
    /// Value, separator and sort keys of each row.
    Strings(Vec<Piece>),
}

/// An exact sum of integers and numerics. The integers are added up as
/// such: no number of rows overflows 128 bits.
#[derive(Debug, Clone, Default)]
pub(super) struct Exact {
    ints: i128,
    numerics: Option<Numeric>,
    /// How many values were added.
    n: i64,
}

impl Exact {
    fn add(&mut self, v: &Value) -> Result<()> {
        match v {
            Value::Int2(x) => self.ints += i128::from(*x),
            Value::Int4(x) => self.ints += i128::from(*x),
            Value::Int8(x) => self.ints += i128::from(*x),
            Value::Numeric(x) => {
                self.numerics = Some(match &self.numerics {
                    None => x.clone(),
                    Some(sum) => sum.add(x)?,
                });
            }
            _ => return Err(SqlError::internal("numeric aggregate of a non-number")),
        }
        self.n += 1;
        Ok(())
    }

    /// `None` if nothing was added.
    fn sum(self) -> Result<Option<Numeric>> {
        if self.n == 0 {
            return Ok(None);
        }
        let ints = || match i64::try_from(self.ints) {
            Ok(x) => Ok(Numeric::from_i64(x)),
            Err(_) => Numeric::parse(&self.ints.to_string()),
        };
        Ok(Some(match self.numerics {
            None => ints()?,
            Some(sum) if self.ints == 0 => sum,
            Some(sum) => sum.add(&ints()?)?,
        }))
    }
}

#[derive(Debug, Clone)]
pub(super) struct Piece {
    /// A text of string_agg, an element of array_agg.
    value: Value,
    separator: String,
    keys: Row,
}

pub(super) fn acc_init(call: &AggCall) -> Acc {
    match call.func {
        AggFunc::CountStar | AggFunc::Count => Acc::Count(0),
        AggFunc::Sum => match call.ty {
            DataType::Float8 => Acc::SumFloat(None),
            DataType::Numeric(_) => Acc::SumNumeric(Exact::default()),
            _ => Acc::SumInt(None),
        },
        AggFunc::Avg => match call.ty {
            DataType::Numeric(_) => Acc::AvgNumeric(Exact::default()),
            _ => Acc::Avg { sum: 0.0, n: 0 },
        },
        AggFunc::Min | AggFunc::Max => Acc::MinMax(None),
        AggFunc::BoolAnd | AggFunc::BoolOr => Acc::Bool(None),
        AggFunc::StringAgg | AggFunc::ArrayAgg | AggFunc::JsonAgg | AggFunc::JsonObjectAgg => {
            Acc::Strings(Vec::new())
        }
    }
}

fn float_add(a: f64, b: f64) -> Result<f64> {
    match arith(BinOp::Add, &Value::Float8(a), &Value::Float8(b))? {
        Value::Float8(x) => Ok(x),
        _ => Err(SqlError::internal("float addition")),
    }
}

fn acc_add(acc: &mut Acc, func: AggFunc, v: &Value) -> Result<()> {
    if func != AggFunc::CountStar && v.is_null() {
        return Ok(()); // aggregates skip NULL inputs
    }
    match acc {
        Acc::Count(n) => *n += 1,
        Acc::SumInt(s) => {
            let x = match v {
                Value::Int2(x) => i64::from(*x),
                Value::Int4(x) => i64::from(*x),
                Value::Int8(x) => *x,
                _ => return Err(SqlError::internal("sum of a non-integer")),
            };
            let cur = s.unwrap_or(0);
            *s = Some(cur.checked_add(x).ok_or_else(|| {
                SqlError::new(
                    super::error::code::NUMERIC_VALUE_OUT_OF_RANGE,
                    "bigint out of range",
                )
            })?);
        }
        Acc::SumFloat(s) => {
            let Value::Float8(x) = v else {
                return Err(SqlError::internal("sum of a non-float"));
            };
            *s = Some(float_add(s.unwrap_or(0.0), *x)?);
        }
        Acc::Avg { sum, n } => {
            let Value::Float8(x) = v else {
                return Err(SqlError::internal("avg of a non-float"));
            };
            *sum = float_add(*sum, *x)?;
            *n += 1;
        }
        Acc::SumNumeric(sum) | Acc::AvgNumeric(sum) => sum.add(v)?,
        Acc::Bool(cur) => {
            let Value::Bool(b) = v else {
                return Err(SqlError::internal("bool_and of a non-boolean"));
            };
            *cur = Some(match (*cur, func) {
                (None, _) => *b,
                (Some(c), AggFunc::BoolAnd) => c && *b,
                (Some(c), _) => c || *b,
            });
        }
        Acc::Strings(_) => return Err(SqlError::internal("string_agg without a separator")),
        Acc::MinMax(cur) => {
            let replace = match cur {
                None => true,
                Some(c) => {
                    let o = compare(v, c).unwrap_or(Ordering::Equal);
                    if func == AggFunc::Min {
                        o == Ordering::Less
                    } else {
                        o == Ordering::Greater
                    }
                }
            };
            if replace {
                *cur = Some(v.clone());
            }
        }
    }
    Ok(())
}

/// Joins the strings of a string_agg in the order asked for; each but the
/// first is preceded by its own row's separator, as in PostgreSQL.
fn join_strings(mut pieces: Vec<Piece>, call: &AggCall) -> Result<Value> {
    let AggCall {
        func,
        order,
        distinct,
        ..
    } = call;
    if !order.is_empty() {
        pieces.sort_by(|a, b| compare_keys(&a.keys, &b.keys, order));
    } else if *distinct {
        // PostgreSQL finds duplicates by sorting, which shows here.
        pieces.sort_by(|a, b| {
            compare_nulls_last(&a.value, &b.value).then_with(|| a.separator.cmp(&b.separator))
        });
    }
    if pieces.is_empty() {
        return Ok(Value::Null);
    }
    let json = match func {
        AggFunc::ArrayAgg => {
            let items = pieces.into_iter().map(|p| p.value).collect();
            return Ok(arrays::value(items));
        }
        AggFunc::JsonAgg => {
            let rows = matches!(
                call.arg,
                Some(Expr::Func {
                    func: Func::JsonRow,
                    ..
                })
            );
            Some(json::aggregate(pieces.iter().map(|p| &p.value), rows))
        }
        AggFunc::JsonObjectAgg => {
            let members = pieces.iter().map(|p| (p.separator.as_str(), &p.value));
            Some(json::aggregate_object(members))
        }
        _ => None,
    };
    if let Some(json) = json {
        return cast(Value::Json(json), call.ty, CastMode::Explicit);
    }
    let mut out = String::new();
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 {
            out.push_str(&p.separator);
        }
        if let Value::Text(s) = &p.value {
            out.push_str(s);
        }
    }
    Ok(Value::Text(out))
}

pub(super) fn acc_result(acc: Acc, call: &AggCall) -> Result<Value> {
    Ok(match acc {
        Acc::Bool(b) => b.map_or(Value::Null, Value::Bool),
        Acc::Strings(p) => join_strings(p, call)?,
        Acc::Count(n) => Value::Int8(n),
        Acc::SumInt(s) => s.map_or(Value::Null, Value::Int8),
        Acc::SumFloat(s) => s.map_or(Value::Null, Value::Float8),
        Acc::Avg { n: 0, .. } => Value::Null,
        Acc::Avg { sum, n } => Value::Float8(sum / n as f64),
        Acc::SumNumeric(s) => s.sum()?.map_or(Value::Null, Value::Numeric),
        Acc::AvgNumeric(s) => {
            let n = Numeric::from_i64(s.n);
            match s.sum()? {
                Some(sum) => Value::Numeric(sum.div(&n)?),
                None => Value::Null,
            }
        }
        Acc::MinMax(v) => v.unwrap_or(Value::Null),
    })
}

/// What `row` gives the aggregate `call`: a value and, for string_agg and
/// array_agg, the separator. `None` if nothing.
fn acc_input<'r>(
    call: &'r AggCall,
    row: &'r [Value],
) -> Result<Option<(Cow<'r, Value>, Option<Value>)>> {
    if !passes(&call.filter, row)? {
        return Ok(None);
    }
    let v = match &call.arg {
        Some(a) => a.eval_ref(row)?,
        None => Cow::Owned(Value::Null),
    };
    let separator = match &call.separator {
        Some(s) => Some(s.eval(row)?),
        None => None,
    };
    if call.func == AggFunc::JsonObjectAgg && separator == Some(Value::Null) {
        return Err(json::null_key());
    }
    if v.is_null()
        && (call.func == AggFunc::StringAgg || !call.func.collects())
        && call.func != AggFunc::CountStar
    {
        return Ok(None);
    }
    Ok(Some((v, separator)))
}

/// Adds what [`acc_input`] returned to the state of `call`, with the values
/// of the call's ORDER BY. Returns the memory the state grew by.
fn acc_value(
    acc: &mut Acc,
    call: &AggCall,
    v: Cow<'_, Value>,
    separator: Option<Value>,
    keys: impl FnOnce() -> Result<Row>,
) -> Result<usize> {
    let Acc::Strings(pieces) = acc else {
        acc_add(acc, call.func, &v)?;
        return Ok(0);
    };
    let piece = Piece {
        value: v.into_owned(),
        separator: match separator {
            Some(Value::Text(s)) => s,
            _ => String::new(),
        },
        keys: keys()?,
    };
    let size = value_size(&piece.value) + piece.separator.len() + row_size(&piece.keys);
    pieces.push(piece);
    Ok(size)
}

/// Adds `row` to the aggregate `call` (without DISTINCT). Returns the
/// memory its state grew by.
pub(super) fn acc_row(acc: &mut Acc, call: &AggCall, row: &[Value]) -> Result<usize> {
    if !matches!(acc, Acc::Strings(_)) {
        // The usual case, without a value to move around for each row.
        if passes(&call.filter, row)? {
            match &call.arg {
                Some(a) => acc_add(acc, call.func, &*a.eval_ref(row)?)?,
                None => acc_add(acc, call.func, &Value::Null)?,
            }
        }
        return Ok(0);
    }
    match acc_input(call, row)? {
        Some((v, separator)) => acc_value(acc, call, v, separator, || sort_key(row, &call.order)),
        None => Ok(0),
    }
}

struct Group {
    keys: Row,
    accs: Vec<Acc>,
}

/// Hash aggregation, computed fully when first pulled.
///
/// Once the groups fill the memory, rows of other groups are put aside on
/// disk, divided by their key, and each part is aggregated by itself after
/// the groups in memory are returned.
struct Aggregate {
    input: Option<Box<dyn Operator>>,
    group_by: Vec<Expr>,
    aggs: Vec<AggCall>,
    parts: Vec<(Tape, u32)>,
    out: std::vec::IntoIter<Group>,
    /// The memory of the groups being returned.
    account: Account,
    memory: Memory,
}

/// Where an aggregation reads its rows.
enum Source {
    Input(Box<dyn Operator>),
    Part(TapeReader),
}

impl Source {
    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        match self {
            Source::Input(op) => op.next_into(row),
            Source::Part(t) => t.next_into(row),
        }
    }
}

/// The columns of the rows by which a DISTINCT aggregate finds duplicates:
/// the group's number, the value, and string_agg's separator. The values of
/// its ORDER BY follow them.
fn distinct_width(call: &AggCall) -> usize {
    2 + usize::from(call.separator.is_some())
}

impl Aggregate {
    /// The groups of the rows of `input`, which was divided `level` times.
    fn compute(&mut self, mut input: Source, level: u32) -> Result<Vec<Group>> {
        let new_group = |keys: Row, aggs: &[AggCall]| Group {
            keys,
            accs: aggs.iter().map(acc_init).collect(),
        };
        self.account.clear();
        // Each group at the number of its key.
        let mut keys = KeySet::default();
        let mut groups: Vec<Group> = Vec::new();
        let mut aside: Option<Partitions> = None;
        let mut distinct: Vec<Option<Dedup>> = (self.aggs.iter())
            .map(|a| {
                a.distinct
                    .then(|| Dedup::new(&self.memory, distinct_width(a)))
            })
            .collect();
        let one = self.group_by.is_empty();
        if one {
            groups.push(new_group(Vec::new(), &self.aggs));
        }
        let mut row = Row::new();
        let mut key = Vec::new();
        while input.next_into(&mut row)? {
            let mut grown = 0;
            let number = if one {
                0
            } else {
                key_into(&self.group_by, &row, &mut key)?;
                if let Some(aside) = &mut aside {
                    let Some(number) = keys.get(&key) else {
                        aside.push(&key, &row)?;
                        continue;
                    };
                    number
                } else {
                    let (number, new) = keys.insert(&key);
                    if new {
                        let g = new_group(eval_all(&self.group_by, &row)?, &self.aggs);
                        grown += key_size(key.len())
                            + size_of::<Group>()
                            + row_size(&g.keys)
                            + g.accs.capacity() * size_of::<Acc>();
                        groups.push(g);
                    }
                    number
                }
            };
            let g = &mut groups[number];
            for ((acc, distinct), call) in g.accs.iter_mut().zip(&mut distinct).zip(&self.aggs) {
                let Some(distinct) = distinct else {
                    grown += acc_row(acc, call, &row)?;
                    continue;
                };
                let Some((v, separator)) = acc_input(call, &row)? else {
                    continue;
                };
                let mut record = vec![Value::Int8(number as i64), v.into_owned()];
                record.extend(separator);
                for k in &call.order {
                    record.push(k.expr.eval(&row)?);
                }
                if distinct.offer(&record)? {
                    grown += acc_record(acc, call, record)?;
                }
            }
            if grown > 0 {
                self.account.grow(grown)?;
                if !one && aside.is_none() && self.account.full() {
                    aside = Some(Partitions::new(&self.memory, level));
                }
            }
        }
        for (i, (distinct, call)) in distinct.into_iter().zip(&self.aggs).enumerate() {
            let Some(mut distinct) = distinct else {
                continue;
            };
            let mut record = Row::new();
            while distinct.next_deferred(&mut record)? {
                let Some(Value::Int8(number)) = record.first() else {
                    return Err(SqlError::internal("distinct aggregate"));
                };
                let acc = &mut groups[*number as usize].accs[i];
                let grown = acc_record(acc, call, std::mem::take(&mut record))?;
                self.account.grow(grown)?;
            }
        }
        self.parts
            .extend(aside.into_iter().flat_map(|a| a.into_parts()));
        Ok(groups)
    }
}

/// Adds a row of [`distinct_width`] to the state of a DISTINCT aggregate.
fn acc_record(acc: &mut Acc, call: &AggCall, mut record: Row) -> Result<usize> {
    let keys = record.split_off(distinct_width(call));
    let separator = call.separator.is_some().then(|| record.pop()).flatten();
    let v = record.pop().unwrap_or(Value::Null);
    acc_value(acc, call, Cow::Owned(v), separator, || Ok(keys))
}

impl Operator for Aggregate {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            if let Some(g) = self.out.next() {
                let mut r = g.keys;
                for (acc, call) in g.accs.into_iter().zip(&self.aggs) {
                    r.push(acc_result(acc, call)?);
                }
                return Ok(Some(r));
            }
            let groups = match (self.input.take(), self.parts.pop()) {
                (Some(input), _) => self.compute(Source::Input(input), 0)?,
                (None, Some((part, level))) => {
                    self.compute(Source::Part(part.into_reader()), level)?
                }
                (None, None) => return Ok(None),
            };
            self.out = groups.into_iter();
        }
    }
}

/// Sort, done when first pulled. Rows that do not fit in memory are written
/// to disk in sorted runs, which are merged as the result is read.
struct Sort {
    input: Option<Box<dyn Operator>>,
    /// The columns that are read here or above.
    read: Need,
    keys: Vec<SortKey>,
    top: Option<u64>,
    sorted: SortedRows,
    memory: Memory,
    account: Account,
    env: Arc<ExecEnv>,
}

enum SortedRows {
    /// The rows, and the places in them of those not returned yet, in
    /// order.
    Memory(PackedRows, std::vec::IntoIter<usize>),
    Merge(Merge),
}

/// What sorting takes for a row besides the row itself.
const SORT_ENTRY: usize = size_of::<(Lead, usize)>();

impl Sort {
    fn start(&mut self, input: &mut dyn Operator) -> Result<SortedRows> {
        let mut rows = PackedRows::new(&self.read);
        if let Some(n) = self.top.and_then(|n| usize::try_from(n).ok()) {
            let (top, all) = top_rows(input, &self.keys, n, &mut self.account)?;
            for mut r in top {
                rows.push(&mut r)?;
            }
            if all {
                let order: Vec<usize> = (0..rows.len).collect();
                return Ok(SortedRows::Memory(rows, order.into_iter()));
            }
            // Too many to keep: the rest is sorted like any input.
        }
        let computed = (self.keys.iter())
            .filter(|k| !matches!(k.expr, Expr::Column(_)))
            .count();
        let entry = SORT_ENTRY + computed * size_of::<Value>();
        let mut runs = Vec::new();
        let mut r = Row::new();
        loop {
            if self.account.full() {
                self.env.check()?;
                runs.push(self.write_run(&mut rows)?);
            }
            if !input.next_into(&mut r)? {
                break;
            }
            let size = rows.push(&mut r)?;
            self.account.grow(size + entry)?;
        }
        if runs.is_empty() {
            let order = sort_order(&rows, &self.keys)?.0;
            return Ok(SortedRows::Memory(rows, order.into_iter()));
        }
        if rows.len > 0 {
            runs.push(self.write_run(&mut rows)?);
        }
        drop(rows);
        let keys: Arc<[MergeKey]> = self.merge_keys().into();
        let fan_in = self.memory.fan_in();
        // Neighbouring runs are merged, so that equal rows stay in order.
        while runs.len() > fan_in {
            let mut merged = Vec::new();
            let mut rest = runs.into_iter();
            loop {
                let some: Vec<Run> = rest.by_ref().take(fan_in).collect();
                match some.len() {
                    0 => break,
                    1 => merged.extend(some),
                    _ => merged.push(self.merge_runs(some, &keys)?),
                }
            }
            runs = merged;
        }
        Ok(SortedRows::Merge(Merge::new(runs, keys)?))
    }

    /// Writes `rows` in order, each followed by the values of the keys that
    /// are not columns.
    fn write_run(&mut self, rows: &mut PackedRows) -> Result<Run> {
        let (order, values) = sort_order(rows, &self.keys)?;
        let computed = values.len() / rows.len.max(1);
        let mut tape = self.memory.tape();
        let mut row = Row::new();
        for i in order {
            rows.take(i, &mut row);
            tape.push(&row, &values[i * computed..(i + 1) * computed])?;
        }
        let width = rows.width;
        rows.clear();
        self.account.clear();
        Ok(Run { tape, width })
    }

    /// Where a run's rows have the sort keys.
    fn merge_keys(&self) -> Vec<MergeKey> {
        let mut computed = 0;
        (self.keys.iter())
            .map(|k| MergeKey {
                key: k.clone(),
                place: match k.expr {
                    Expr::Column(c) => KeyPlace::Column(c),
                    _ => {
                        computed += 1;
                        KeyPlace::Computed(computed - 1)
                    }
                },
            })
            .collect()
    }

    fn merge_runs(&self, runs: Vec<Run>, keys: &Arc<[MergeKey]>) -> Result<Run> {
        let width = runs.first().map_or(0, |r| r.width);
        let mut merge = Merge::new(runs, keys.clone())?;
        let mut tape = self.memory.tape();
        let mut row = Row::new();
        let mut n = 0;
        while merge.next_with_keys(&mut row)? {
            tape.push(&row, &[])?;
            n += 1;
            if n % CHECK_EVERY == 0 {
                self.env.check()?;
            }
        }
        Ok(Run { tape, width })
    }
}

/// Sorted rows on disk, of `width` columns before the computed keys.
struct Run {
    tape: Tape,
    width: usize,
}

struct MergeKey {
    key: SortKey,
    place: KeyPlace,
}

enum KeyPlace {
    Column(usize),
    /// Behind the row's columns.
    Computed(usize),
}

/// The first row of a run not returned yet.
struct Head {
    lead: Lead,
    row: Row,
    /// The place of the run among those merged.
    run: usize,
    rest: TapeReader,
}

impl MergeKey {
    /// The value of the key in a row of a run.
    fn of<'r>(&self, row: &'r [Value], width: usize) -> &'r Value {
        let i = match self.place {
            KeyPlace::Column(c) => c,
            KeyPlace::Computed(n) => width + n,
        };
        row.get(i).unwrap_or(&Value::Null)
    }
}

impl Head {
    /// Reads the next row of the run; false at its end.
    fn advance(&mut self, keys: &[MergeKey], width: usize) -> Result<bool> {
        if !self.rest.next_into(&mut self.row)? {
            return Ok(false);
        }
        if let Some(k) = keys.first() {
            self.lead = Lead::new(k.of(&self.row, width), &k.key).0;
        }
        Ok(true)
    }
}

/// Merges sorted runs; of equal rows, those of an earlier run come first.
struct Merge {
    /// A heap: no element is before its parent, the one at half its place.
    heads: Vec<Head>,
    keys: Arc<[MergeKey]>,
    width: usize,
}

impl Merge {
    fn new(runs: Vec<Run>, keys: Arc<[MergeKey]>) -> Result<Self> {
        let mut m = Self {
            width: runs.first().map_or(0, |r| r.width),
            heads: Vec::with_capacity(runs.len()),
            keys,
        };
        for (run, r) in runs.into_iter().enumerate() {
            let mut head = Head {
                lead: Lead::default(),
                row: Row::new(),
                run,
                rest: r.tape.into_reader(),
            };
            if head.advance(&m.keys, m.width)? {
                m.heads.push(head);
            }
        }
        for i in (0..m.heads.len() / 2).rev() {
            m.sink(i);
        }
        Ok(m)
    }

    fn before(&self, a: &Head, b: &Head) -> bool {
        let o = a.lead.cmp(&b.lead).then_with(|| {
            (self.keys.iter())
                .map(|k| {
                    let (x, y) = (k.of(&a.row, self.width), k.of(&b.row, self.width));
                    compare_key(x, y, &k.key)
                })
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        o.then(a.run.cmp(&b.run)).is_lt()
    }

    /// Moves the element at `i` down to where it belongs.
    fn sink(&mut self, mut i: usize) {
        loop {
            let mut least = i;
            for child in [2 * i + 1, 2 * i + 2] {
                if child < self.heads.len() && self.before(&self.heads[child], &self.heads[least]) {
                    least = child;
                }
            }
            if least == i {
                return;
            }
            self.heads.swap(i, least);
            i = least;
        }
    }

    /// The next row, with the computed keys behind its columns.
    fn next_with_keys(&mut self, row: &mut Row) -> Result<bool> {
        let Some(first) = self.heads.first_mut() else {
            return Ok(false);
        };
        std::mem::swap(row, &mut first.row);
        if !first.advance(&self.keys, self.width)? {
            self.heads.swap_remove(0);
        }
        self.sink(0);
        Ok(true)
    }
}

/// Orders two values of one sort key.
fn compare_key(x: &Value, y: &Value, k: &SortKey) -> Ordering {
    match (x.is_null(), y.is_null()) {
        (true, true) => Ordering::Equal,
        (false, false) => {
            let o = compare_nulls_last(x, y);
            if k.desc { o.reverse() } else { o }
        }
        (x_null, _) if x_null == k.nulls_first => Ordering::Less,
        _ => Ordering::Greater,
    }
}

/// Orders two rows' sort key values.
pub(super) fn compare_keys(a: &[Value], b: &[Value], keys: &[SortKey]) -> Ordering {
    keys.iter()
        .zip(a.iter().zip(b))
        .map(|(k, (x, y))| compare_key(x, y, k))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// Orders `row` against the sort key values `b`.
fn compare_row(row: &[Value], b: &[Value], keys: &[SortKey]) -> Result<Ordering> {
    let mut o = Ordering::Equal;
    // Every key is evaluated, so that an error in one does not depend on
    // the other rows.
    for (k, y) in keys.iter().zip(b) {
        let x = k.expr.eval_ref(row)?;
        o = o.then_with(|| compare_key(&x, y, k));
    }
    Ok(o)
}

/// The values of the sort keys for a row.
fn sort_key(row: &[Value], keys: &[SortKey]) -> Result<Vec<Value>> {
    keys.iter().map(|k| k.expr.eval(row)).collect()
}

/// The first `n` rows of `input` in the order of `keys`: those a sort of all
/// rows would put first, also among equal ones. Keeps at most 2 `n` rows (or
/// a few): once there are that many, it sorts them and drops all but `n`,
/// and from then on also every row not below the last of those.
///
/// Stops when those it keeps fill the memory, and then returns them (and
/// false) in an order that leaves equal rows as they came.
fn top_rows(
    input: &mut dyn Operator,
    keys: &[SortKey],
    n: usize,
    account: &mut Account,
) -> Result<(Vec<Row>, bool)> {
    const FEW: usize = 64;
    if n == 0 {
        return Ok((Vec::new(), true));
    }
    let most = n.saturating_mul(2).max(FEW);
    let mut kept: Vec<(Vec<Value>, Row)> = Vec::new();
    let mut cut = false;
    let size = |(key, row): &(Vec<Value>, Row)| row_size(key) + row_size(row);
    let shrink = |kept: &mut Vec<(Vec<Value>, Row)>, account: &mut Account| {
        kept.sort_by(|(a, _), (b, _)| compare_keys(a, b, keys));
        account.shrink(kept.iter().skip(n).map(size).sum());
        kept.truncate(n);
    };
    let mut all = true;
    let mut row = Row::new();
    while input.next_if(&mut row, &mut |row| {
        Ok(!cut || compare_row(row, &kept[n - 1].0, keys)?.is_lt())
    })? {
        let new = (sort_key(&row, keys)?, std::mem::take(&mut row));
        account.grow(size(&new))?;
        kept.push(new);
        if kept.len() >= most {
            shrink(&mut kept, account);
            cut = true;
        }
        if account.full() {
            all = false;
            break;
        }
    }
    if all {
        shrink(&mut kept, account);
    }
    Ok((kept.into_iter().map(|(_, r)| r).collect(), all))
}

/// The start of a sort key's value, for [`sort_order`]: where two rows
/// differ in it, that is their order.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Lead {
    /// NULLs before (0) or after (2) the other values (1).
    class: u8,
    bits: u64,
}

impl Lead {
    /// Also returns whether equal leads mean equal values.
    fn new(v: &Value, key: &SortKey) -> (Self, bool) {
        const SIGN: u64 = 1 << 63;
        let int = |x: i64| (x as u64 ^ SIGN, true);
        let bytes = |b: &[u8]| {
            let mut w = [0; 8];
            let n = b.len().min(8);
            w[..n].copy_from_slice(&b[..n]);
            (u64::from_be_bytes(w), false)
        };
        let (bits, exact) = match v {
            Value::Null => {
                let class = if key.nulls_first { 0 } else { 2 };
                return (Self { class, bits: 0 }, true);
            }
            Value::Int2(x) => int(i64::from(*x)),
            Value::Int4(x) | Value::Date(x) => int(i64::from(*x)),
            Value::Int8(x) | Value::Timestamp(x) | Value::TimestampTz(x) => int(*x),
            Value::Bool(b) => int(i64::from(*b)),
            // Above all others, and -0 equals 0.
            Value::Float8(x) if x.is_nan() => (u64::MAX, true),
            Value::Float8(x) => {
                let b = if *x == 0.0 { 0 } else { x.to_bits() };
                (if b & SIGN != 0 { !b } else { b | SIGN }, true)
            }
            Value::Text(s) => bytes(s.as_bytes()),
            Value::Bpchar(s) => bytes(crate::types::unpadded(s).as_bytes()),
            Value::Bytea(b) => bytes(b),
            Value::Uuid(u) => bytes(u),
            Value::Numeric(_)
            | Value::Array(_)
            | Value::Json(_)
            | Value::Jsonb(_)
            | Value::Stored(_) => (0, false),
        };
        let bits = if key.desc { !bits } else { bits };
        (Self { class: 1, bits }, exact)
    }
}

/// The order of `rows` by `keys`, equal rows as they came. Sorts numbers
/// with the start of the first key beside them, so most comparisons look at
/// no row. Also returns the values of the keys that are not columns, row by
/// row.
fn sort_order(rows: &PackedRows, keys: &[SortKey]) -> Result<(Vec<usize>, Vec<Value>)> {
    let computed: Vec<&SortKey> = (keys.iter())
        .filter(|k| !matches!(k.expr, Expr::Column(_)))
        .collect();
    let mut values = Vec::with_capacity(rows.len * computed.len());
    if !computed.is_empty() {
        let mut row = Row::new();
        for i in 0..rows.len {
            row.clear();
            rows.append(i, &mut row);
            for k in &computed {
                values.push(k.expr.eval(&row)?);
            }
        }
    }
    let mut n = 0;
    // For each key whether it is a column, and its place among these or
    // those computed.
    let places: Vec<(&SortKey, bool, usize)> = keys
        .iter()
        .map(|k| match k.expr {
            Expr::Column(c) => (k, true, rows.place(c).unwrap_or(usize::MAX)),
            _ => {
                n += 1;
                (k, false, n - 1)
            }
        })
        .collect();
    let value = |row: usize, (_, column, p): (&SortKey, bool, usize)| match column {
        true => rows.get(row).get(p),
        false => values.get(row * computed.len() + p),
    };
    let mut exact = keys.len() == 1;
    let mut order = Vec::with_capacity(rows.len);
    for row in 0..rows.len {
        let mut lead = Lead { class: 0, bits: 0 };
        if let Some(&p) = places.first() {
            let v = value(row, p).ok_or_else(|| SqlError::internal("column index out of range"))?;
            let (l, e) = Lead::new(v, p.0);
            lead = l;
            exact &= e;
        }
        order.push((lead, row));
    }
    order.sort_unstable_by(|(a, i), (b, j)| {
        let mut o = a.cmp(b);
        if o.is_eq() && !exact {
            o = (places.iter())
                .map(|&p| match (value(*i, p), value(*j, p)) {
                    (Some(x), Some(y)) => compare_key(x, y, p.0),
                    _ => Ordering::Equal,
                })
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal);
        }
        o.then(i.cmp(j))
    });
    let order = order.into_iter().map(|(_, row)| row).collect();
    Ok((order, values))
}

impl Operator for Sort {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        if let Some(mut input) = self.input.take() {
            self.sorted = self.start(input.as_mut())?;
        }
        match &mut self.sorted {
            SortedRows::Memory(rows, order) => {
                let Some(i) = order.next() else {
                    return Ok(false);
                };
                // Whoever keeps the row books it.
                self.account.shrink(rows.take(i, row));
                Ok(true)
            }
            SortedRows::Merge(m) => {
                let more = m.next_with_keys(row)?;
                row.truncate(m.width);
                Ok(more)
            }
        }
    }
}

struct Distinct {
    input: Option<Box<dyn Operator>>,
    dedup: Dedup,
}

impl Operator for Distinct {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        if let Some(input) = &mut self.input {
            while input.next_into(row)? {
                if self.dedup.offer(row)? {
                    return Ok(true);
                }
            }
            self.input = None;
        }
        self.dedup.next_deferred(row)
    }
}

struct Limit {
    input: Box<dyn Operator>,
    remaining: Option<u64>,
    skip: u64,
}

impl Operator for Limit {
    fn next(&mut self) -> Result<Option<Row>> {
        if self.remaining == Some(0) {
            return Ok(None);
        }
        let skip = std::mem::take(&mut self.skip);
        if self.input.skip(skip)? < skip {
            self.remaining = Some(0);
            return Ok(None);
        }
        let r = self.input.next()?;
        if r.is_some()
            && let Some(n) = &mut self.remaining
        {
            *n -= 1;
        }
        Ok(r)
    }
}

/// UNION ALL: each input in turn.
struct Append {
    inputs: std::vec::IntoIter<Box<dyn Operator>>,
    current: Option<Box<dyn Operator>>,
}

impl Operator for Append {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            if let Some(op) = &mut self.current
                && let Some(row) = op.next()?
            {
                return Ok(Some(row));
            }
            match self.inputs.next() {
                Some(op) => self.current = Some(op),
                None => return Ok(None),
            }
        }
    }
}

/// INTERSECT and EXCEPT: the right input's rows are counted in a hash
/// table when the first row is pulled, then the left input streams. If the
/// table does not fit in memory, both inputs are divided by the hash of
/// their rows and the parts dealt with one after the other.
struct SetOp {
    left: Option<Source>,
    right: Option<Box<dyn Operator>>,
    /// The right input's rows, and at each one's number how often it came
    /// (with ALL, less those matched so far).
    keys: KeySet,
    counts: Vec<u64>,
    account: Account,
    /// The parts not dealt with yet, right and left, and how often they
    /// were divided. A right one has the keys of its rows and how often
    /// each came.
    parts: Vec<(Tape, Tape, u32)>,
    /// Left rows already returned (without ALL).
    dedup: Dedup,
    except: bool,
    all: bool,
    memory: Memory,
}

impl SetOp {
    /// Counts `count` more right rows with `key`. Once the table is full,
    /// moves it to the parts returned.
    fn count(&mut self, key: &[u8], count: u64, level: u32) -> Result<Option<Partitions>> {
        let (number, new) = self.keys.insert(key);
        if new {
            self.counts.push(0);
            self.account.grow(key_size(key.len()) + size_of::<u64>())?;
        }
        self.counts[number] += count;
        // A single key cannot be divided.
        if !new || self.keys.len() == 1 || !self.account.full() {
            return Ok(None);
        }
        let mut parts = Partitions::new(&self.memory, level);
        for (number, &count) in self.counts.iter().enumerate() {
            push_count(&mut parts, self.keys.key(number), count)?;
        }
        self.clear();
        Ok(Some(parts))
    }

    fn clear(&mut self) {
        self.keys = KeySet::default();
        self.counts.clear();
        self.account.clear();
    }

    /// Divides what is left of the left input as `right` was.
    fn divide(&mut self, right: Partitions, mut left: Source, level: u32) -> Result<()> {
        let mut divided = Partitions::new(&self.memory, level);
        let (mut row, mut key) = (Row::new(), Vec::new());
        while left.next_into(&mut row)? {
            key.clear();
            group_key(&row, &mut key);
            divided.push(&key, &row)?;
        }
        let pairs = right.into_tapes().into_iter().zip(divided.into_tapes());
        let pairs = pairs.filter(|(_, left)| !left.is_empty());
        self.parts.extend(pairs.map(|(r, l)| (r, l, level + 1)));
        Ok(())
    }

    /// Counts the right input.
    fn start(&mut self, mut right: Box<dyn Operator>) -> Result<()> {
        let (mut row, mut key) = (Row::new(), Vec::new());
        let mut parts = None;
        while right.next_into(&mut row)? {
            key.clear();
            group_key(&row, &mut key);
            match &mut parts {
                None => parts = self.count(&key, 1, 0)?,
                Some(p) => push_count(p, &key, 1)?,
            }
        }
        if let Some(parts) = parts
            && let Some(left) = self.left.take()
        {
            self.divide(parts, left, 0)?;
        }
        Ok(())
    }

    /// Goes on to the next part; false if there is none.
    fn next_part(&mut self) -> Result<bool> {
        let Some((right, left, level)) = self.parts.pop() else {
            return Ok(false);
        };
        self.clear();
        let left = Source::Part(left.into_reader());
        let mut right = right.into_reader();
        let mut row = Row::new();
        let mut parts = None;
        while right.next_into(&mut row)? {
            let [Value::Bytea(key), Value::Int8(count)] = row.as_slice() else {
                return Err(SqlError::internal("counted row"));
            };
            let count = *count as u64;
            match &mut parts {
                None => parts = self.count(key, count, level)?,
                Some(p) => push_count(p, key, count)?,
            }
        }
        match parts {
            Some(parts) => self.divide(parts, left, level)?,
            None => self.left = Some(left),
        }
        Ok(true)
    }
}

fn push_count(parts: &mut Partitions, key: &[u8], count: u64) -> Result<()> {
    let row = [Value::Bytea(key.to_vec()), Value::Int8(count as i64)];
    parts.push(key, &row)
}

impl Operator for SetOp {
    fn next(&mut self) -> Result<Option<Row>> {
        if let Some(right) = self.right.take() {
            self.start(right)?;
        }
        let (mut row, mut k) = (Row::new(), Vec::new());
        loop {
            while let Some(left) = &mut self.left {
                if !left.next_into(&mut row)? {
                    self.left = None;
                    break;
                }
                k.clear();
                group_key(&row, &mut k);
                let on_right = match self.keys.get(&k) {
                    Some(number) if self.counts[number] > 0 => {
                        // With ALL each right row matches one left row.
                        if self.all {
                            self.counts[number] -= 1;
                        }
                        true
                    }
                    _ => false,
                };
                if on_right != self.except && (self.all || self.dedup.offer(&row)?) {
                    return Ok(Some(row));
                }
            }
            if !self.next_part()? {
                return Ok(self.dedup.next_deferred(&mut row)?.then_some(row));
            }
        }
    }
}

/// The rows of the previous round of a recursive union.
struct WorkTable {
    rows: SharedRows,
    at: RowCursor,
}

impl Operator for WorkTable {
    fn next(&mut self) -> Result<Option<Row>> {
        Ok(self.rows.0.next(&mut self.at)?.map(<[Value]>::to_vec))
    }
}

/// One round of a recursive union: a copy of the step over the previous
/// round's rows (boxed: EXPLAIN ANALYZE finds its nodes by address).
struct Round {
    op: Box<dyn Operator>,
    plan: Box<Plan>,
    ins: Option<Instrument>,
}

/// WITH RECURSIVE, producing rows as they are asked for (so a LIMIT
/// above stops an endless recursion, as in PostgreSQL).
struct RecursiveUnion {
    base: Option<Box<dyn Operator>>,
    step: Plan,
    id: usize,
    distinct: bool,
    /// UNION: the rows produced so far.
    seen: KeySet,
    account: Account,
    /// The rows of the round being produced: the next round reads them.
    produced: RowStore,
    memory: Memory,
    round: Option<Round>,
    env: Arc<ExecEnv>,
    /// EXPLAIN ANALYZE: the statistics of the step's nodes, in pre-order.
    stats: Option<Vec<Arc<Mutex<NodeStats>>>>,
}

/// Sets the rows of work table `id` in `plan`.
fn set_work_table(plan: &mut Plan, id: usize, set: &SharedRows) {
    if let Plan::WorkTable { id: i, rows, .. } = plan
        && *i == id
    {
        *rows = Some(set.clone());
    }
    for p in plan.inputs_mut() {
        set_work_table(p, id, set);
    }
}

impl RecursiveUnion {
    /// Whether `row` is new (always, for UNION ALL); keeps it for the next
    /// round if so.
    fn keep(&mut self, row: &Row) -> Result<bool> {
        if self.distinct {
            let mut k = Vec::new();
            group_key(row, &mut k);
            if !self.seen.insert(&k).1 {
                return Ok(false);
            }
            self.account.grow(key_size(k.len()))?;
        }
        self.produced.push(row.clone())?;
        Ok(true)
    }

    fn end_round(&mut self) {
        let (Some(round), Some(stats)) = (self.round.take(), &self.stats) else {
            return;
        };
        let Some(ins) = &round.ins else { return };
        let mut i = 0;
        round.plan.walk(&mut |p| {
            if let Some(s) = stats.get(i) {
                s.lock().add(&ins.get(p).unwrap_or_default());
            }
            i += 1;
        });
    }
}

impl Operator for RecursiveUnion {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            if let Some(base) = &mut self.base {
                match base.next()? {
                    Some(row) if self.keep(&row)? => return Ok(Some(row)),
                    Some(_) => {}
                    None => self.base = None,
                }
                continue;
            }
            if let Some(round) = &mut self.round {
                match round.op.next()? {
                    Some(row) if self.keep(&row)? => return Ok(Some(row)),
                    Some(_) => {}
                    None => self.end_round(),
                }
                continue;
            }
            if self.produced.is_empty() {
                return Ok(None);
            }
            self.env.check()?;
            let next = RowStore::new(&self.memory);
            let rows = SharedRows(Arc::new(std::mem::replace(&mut self.produced, next)));
            let mut plan = Box::new(self.step.clone());
            set_work_table(&mut plan, self.id, &rows);
            let mut ins = self.stats.as_ref().map(|_| Instrument::default());
            let op = build_with(&plan, &self.env, ins.as_mut())?;
            self.round = Some(Round { op, plan, ins });
        }
    }
}

/// What one plan node did while running (EXPLAIN ANALYZE).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct NodeStats {
    /// Calls to produce a row, the last one finding none.
    pub calls: u64,
    pub rows: u64,
    /// Time until the first row, and in all, including the node's inputs
    /// and the work done when the node was built (a nested loop's inner
    /// side, a hash join's table).
    pub first: Option<Duration>,
    pub total: Duration,
    /// Runs of the node summed here (a correlated subquery's nodes run
    /// once per outer row); 0 for a node built once.
    pub loops: u64,
    /// The most memory it held at a time, and what it wrote to disk, in
    /// bytes.
    pub memory: u64,
    /// Values read from a chunk table.
    pub large_values: u64,
    pub disk: u64,
}

impl NodeStats {
    /// Adds the counts of one more run.
    fn add(&mut self, run: &NodeStats) {
        if self.first.is_none() {
            self.first = run.first.map(|f| self.total + f);
        }
        self.calls += run.calls;
        self.rows += run.rows;
        self.total += run.total;
        self.loops += 1;
        self.memory = self.memory.max(run.memory);
        self.disk += run.disk;
    }

    /// Accounts one call that took `took` and produced a row or not.
    pub fn record(&mut self, took: Duration, produced: bool) {
        self.calls += 1;
        self.total += took;
        if produced {
            self.rows += 1;
            if self.first.is_none() {
                self.first = Some(self.total);
            }
        }
    }
}

/// Per-node statistics of an instrumented run, by plan node (its address:
/// the plan must stay in place between running and reporting).
#[derive(Debug, Default)]
pub struct Instrument {
    nodes: HashMap<usize, NodeRun>,
}

#[derive(Debug, Default)]
struct NodeRun {
    stats: Arc<Mutex<NodeStats>>,
    /// The memory and disk it uses.
    used: Arc<NodeUse>,
}

impl Instrument {
    fn node(&mut self, plan: &Plan) -> Arc<Mutex<NodeStats>> {
        self.run(plan).stats.clone()
    }

    fn run(&mut self, plan: &Plan) -> &mut NodeRun {
        (self.nodes)
            .entry(std::ptr::from_ref(plan).addr())
            .or_default()
    }

    /// The statistics of `plan` (`None`: never built).
    pub fn get(&self, plan: &Plan) -> Option<NodeStats> {
        let run = self.nodes.get(&std::ptr::from_ref(plan).addr())?;
        let mut stats = *run.stats.lock();
        let (memory, disk) = run.used.get();
        stats.large_values += run.used.large_values();
        stats.memory = stats.memory.max(memory);
        stats.disk += disk;
        Some(stats)
    }

    /// Sets the statistics shown for `plan`.
    pub fn set(&mut self, plan: &Plan, stats: NodeStats) {
        *self.node(plan).lock() = stats;
    }

    /// Records into the statistics of `plan` directly, for a scan run
    /// outside an operator tree (UPDATE and DELETE).
    pub fn record(&mut self, plan: &Plan, took: Duration, produced: bool) {
        self.node(plan).lock().record(took, produced);
    }
}

/// An operator that times its input (EXPLAIN ANALYZE).
struct Timed {
    input: Box<dyn Operator>,
    stats: Arc<Mutex<NodeStats>>,
}

impl Operator for Timed {
    fn next(&mut self) -> Result<Option<Row>> {
        let start = Instant::now();
        let r = self.input.next()?;
        self.stats.lock().record(start.elapsed(), r.is_some());
        Ok(r)
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        let start = Instant::now();
        let r = self.input.next_into(row)?;
        self.stats.lock().record(start.elapsed(), r);
        Ok(r)
    }
}

/// Builds the operator tree for `plan`.
pub fn build(plan: &Plan, env: &Arc<ExecEnv>) -> Result<Box<dyn Operator>> {
    build_with(plan, env, None)
}

/// Builds the operator tree for `plan`, timing every node into `ins`.
fn build_with(
    plan: &Plan,
    env: &Arc<ExecEnv>,
    ins: Option<&mut Instrument>,
) -> Result<Box<dyn Operator>> {
    build_for(plan, env, ins, Need::all(plan.width()))
}

/// Builds the operator tree for `plan` when only the columns `need` of its
/// rows are read.
fn build_for(
    plan: &Plan,
    env: &Arc<ExecEnv>,
    ins: Option<&mut Instrument>,
    need: Need,
) -> Result<Box<dyn Operator>> {
    build_checked(plan, env, ins, need, Need::none(plan.width()))
}

/// [`build_for`] an operator that takes rows with [`Operator::next_if`] and
/// decides by the columns `checked`.
fn build_checked(
    plan: &Plan,
    env: &Arc<ExecEnv>,
    mut ins: Option<&mut Instrument>,
    need: Need,
    checked: Need,
) -> Result<Box<dyn Operator>> {
    let start = Instant::now();
    let memory = (env.mem).at(ins.as_deref_mut().map(|i| i.run(plan).used.clone()));
    let op: Box<dyn Operator> = match plan {
        Plan::Scan { .. } | Plan::IndexScan { .. } | Plan::GinScan { .. } => {
            // For EXPLAIN ANALYZE to say what it read.
            let counted = ins.is_some().then(|| {
                Arc::new(ExecEnv {
                    mem: memory,
                    ..(**env).clone()
                })
            });
            match open_scan(plan, counted.as_ref().unwrap_or(env), need, checked, false)? {
                TableScan::Seq(s) => s,
                TableScan::Index(s) => s,
            }
        }
        Plan::Values { rows, .. } => Box::new(Values {
            rows: rows.clone().into_iter(),
        }),
        Plan::Function { func, args } => function_rows(*func, args, &[])?,
        Plan::Filter { input, pred } => Box::new(Filter {
            input: build_for(input, env, ins.as_deref_mut(), need.and([pred]))?,
            pred: pred.clone(),
        }),
        Plan::Project { input, exprs } => {
            let width = input.width();
            let need = Need::of(width, exprs);
            Box::new(Project::new(
                build_for(input, env, ins.as_deref_mut(), need)?,
                exprs.clone(),
                width,
            ))
        }
        Plan::NestedLoop {
            left,
            right,
            kind,
            on,
        } => {
            let (lneed, rneed) = need.and(on).split(left.width());
            let mut r = build_for(right, env, ins.as_deref_mut(), rneed)?;
            let left_op = build_for(left, env, ins.as_deref_mut(), lneed)?;
            let rows = collect(r.as_mut(), env, &memory)?;
            Box::new(NestedLoop {
                left: left_op,
                right_matched: match kind.keeps_right() {
                    true => vec![false; rows.len()],
                    false => Vec::new(),
                },
                right: rows,
                at: RowCursor::default(),
                ending: false,
                left_width: left.width(),
                right_width: right.width(),
                kind: *kind,
                on: on.clone(),
                current: Row::new(),
                active: false,
                pos: 0,
                matched: false,
                env: env.clone(),
            })
        }
        Plan::HashJoin {
            left,
            right,
            kind,
            left_keys,
            right_keys,
            residual,
        } => {
            let (lneed, rneed) = need.and(residual).split(left.width());
            let rneed = rneed.and(right_keys);
            Box::new(HashJoin::new(
                build_for(left, env, ins.as_deref_mut(), lneed.and(left_keys))?,
                build_for(right, env, ins.as_deref_mut(), rneed.clone())?,
                (left.width(), right.width()),
                *kind,
                left_keys.clone(),
                right_keys.clone(),
                residual.clone(),
                &rneed,
                memory,
            )?)
        }
        Plan::Aggregate {
            input,
            group_by,
            aggs,
        } => {
            let need = Need::of(input.width(), group_by).and(aggs.iter().flat_map(AggCall::exprs));
            Box::new(Aggregate {
                input: Some(build_for(input, env, ins.as_deref_mut(), need)?),
                group_by: group_by.clone(),
                aggs: aggs.clone(),
                parts: Vec::new(),
                out: Vec::new().into_iter(),
                account: memory.account(),
                memory,
            })
        }
        Plan::Window {
            input,
            partition,
            order,
            calls,
        } => {
            let need = need.split(input.width()).0.and(
                partition
                    .iter()
                    .chain(order.iter().map(|k| &k.expr))
                    .chain(calls.iter().flat_map(WindowCall::exprs)),
            );
            Box::new(Window::new(
                build_for(input, env, ins.as_deref_mut(), need)?,
                partition.clone(),
                order.clone(),
                calls.clone(),
                env.clone(),
                memory,
            ))
        }
        Plan::ProjectSet {
            input,
            calls,
            outer,
        } => {
            let args = calls.iter().flat_map(|c| &c.args);
            let need = need.split(input.width()).0.and(args);
            Box::new(ProjectSet {
                input: build_for(input, env, ins.as_deref_mut(), need)?,
                calls: calls.clone(),
                row: Vec::new(),
                sets: Vec::new(),
                outer: *outer,
                unmatched: false,
            })
        }
        Plan::Sort { input, keys, top } => {
            let keyed = Need::of(input.width(), keys.iter().map(|k| &k.expr));
            let need = need.and(keys.iter().map(|k| &k.expr));
            Box::new(Sort {
                top: *top,
                sorted: SortedRows::Memory(PackedRows::new(&need), Vec::new().into_iter()),
                read: need.clone(),
                input: Some(build_checked(input, env, ins.as_deref_mut(), need, keyed)?),
                keys: keys.clone(),
                account: memory.account(),
                memory,
                env: env.clone(),
            })
        }
        Plan::Distinct { input } => Box::new(Distinct {
            input: Some(build_with(input, env, ins.as_deref_mut())?),
            dedup: Dedup::new(&memory, plan.width()),
        }),
        Plan::Limit {
            input,
            limit,
            offset,
        } => Box::new(Limit {
            input: build_for(input, env, ins.as_deref_mut(), need)?,
            remaining: *limit,
            skip: *offset,
        }),
        Plan::TidScan { input } => {
            let width = input.width();
            let (need, checked) = (Need::all(width), Need::none(width));
            Box::new(TidScan(open_scan(input, env, need, checked, false)?))
        }
        Plan::LockRows { input, .. } => {
            let input = build_with(input, env, ins.as_deref_mut())?;
            Box::new(LockRows::new(plan, input, env)?)
        }
        Plan::Append { inputs } => Box::new(Append {
            inputs: inputs
                .iter()
                .map(|i| build_for(i, env, ins.as_deref_mut(), need.clone()))
                .collect::<Result<Vec<_>>>()?
                .into_iter(),
            current: None,
        }),
        Plan::SetOp {
            left,
            right,
            except,
            all,
        } => Box::new(SetOp {
            left: Some(Source::Input(build_with(left, env, ins.as_deref_mut())?)),
            right: Some(build_with(right, env, ins.as_deref_mut())?),
            keys: KeySet::default(),
            counts: Vec::new(),
            account: memory.account(),
            parts: Vec::new(),
            dedup: Dedup::new(&memory, plan.width()),
            except: *except,
            all: *all,
            memory,
        }),
        Plan::RecursiveUnion {
            base,
            step,
            id,
            distinct,
        } => {
            // The step's nodes sum the rounds (each round builds a copy).
            let stats = ins.as_deref_mut().map(|ins| {
                let mut v = Vec::new();
                step.walk(&mut |p| v.push(ins.node(p)));
                v
            });
            Box::new(RecursiveUnion {
                base: Some(build_with(base, env, ins.as_deref_mut())?),
                step: (**step).clone(),
                id: *id,
                distinct: *distinct,
                seen: KeySet::default(),
                account: memory.account(),
                produced: RowStore::new(&memory),
                memory,
                round: None,
                env: env.clone(),
                stats,
            })
        }
        Plan::WorkTable { rows, name, .. } => Box::new(WorkTable {
            rows: rows
                .clone()
                .ok_or_else(|| SqlError::internal(format!("work table of \"{name}\" not set")))?,
            at: RowCursor::default(),
        }),
    };
    Ok(match ins {
        None => op,
        Some(ins) => {
            // A TID scan is shown as the scan inside it.
            let stats = ins.node(match plan {
                Plan::TidScan { input } => input,
                p => p,
            });
            stats.lock().total += start.elapsed();
            Box::new(Timed { input: op, stats })
        }
    })
}

/// Runs the subqueries in the expressions of `plan` and keeps their
/// results in place (with `ins`, timing their nodes).
pub fn run_subplans(
    plan: &mut Plan,
    env: &Arc<ExecEnv>,
    mut ins: Option<&mut Instrument>,
) -> Result<()> {
    plan.for_each_subplan(&mut |sp| run_subplan(sp, env, ins.as_deref_mut()))
}

/// Runs the subqueries of `e`, as [`run_subplans`].
pub fn run_expr_subplans(
    e: &mut Expr,
    env: &Arc<ExecEnv>,
    mut ins: Option<&mut Instrument>,
) -> Result<()> {
    e.for_each_subplan(&mut |sp| run_subplan(sp, env, ins.as_deref_mut()))
}

/// Runs one subquery (after those in its own plan) and stores its result.
/// It runs before the enclosing plan, even if that plan would never use
/// it (PostgreSQL runs an InitPlan at its first use). A correlated one is
/// only made ready to run for each row.
fn run_subplan(
    sp: &mut SubPlan,
    env: &Arc<ExecEnv>,
    mut ins: Option<&mut Instrument>,
) -> Result<()> {
    if sp.correlated() {
        sp.result = Some(SubResult::PerRow(Correlated(Arc::new(PerRow {
            env: env.clone(),
            stats: ins.map(|_| Mutex::new(Vec::new())),
            loops: AtomicU64::new(0),
        }))));
        return Ok(());
    }
    run_subplans(&mut sp.plan, env, ins.as_deref_mut())?;
    let mut op = build_with(&sp.plan, env, ins)?;
    sp.result = Some(sub_result(&sp.kind, op.as_mut(), &env.mem)?);
    Ok(())
}

/// What a correlated subquery needs to run for each row of the statement:
/// shared by the copies of its node that the operators hold.
#[derive(Clone)]
pub struct Correlated(Arc<PerRow>);

pub struct PerRow {
    env: Arc<ExecEnv>,
    /// With EXPLAIN ANALYZE: the statistics of the plan's nodes summed over
    /// the runs, in pre-order.
    stats: Option<Mutex<Vec<NodeStats>>>,
    loops: AtomicU64,
}

impl std::fmt::Debug for Correlated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Correlated")
    }
}

impl PartialEq for Correlated {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Correlated {
    /// How many times the subquery ran.
    pub fn loops(&self) -> u64 {
        self.0.loops.load(AtomicOrdering::Relaxed)
    }

    /// With EXPLAIN ANALYZE, the summed statistics of the nodes of `plan`
    /// (the subquery's plan), keyed by its nodes.
    pub fn instrument(&self, plan: &Plan) -> Option<Instrument> {
        let stats = self.0.stats.as_ref()?;
        let stats = stats.lock();
        let mut ins = Instrument::default();
        let mut i = 0;
        plan.walk(&mut |p| {
            ins.set(p, stats.get(i).copied().unwrap_or_default());
            i += 1;
        });
        Some(ins)
    }
}

/// Runs the correlated subquery `sp` for the enclosing row `row`: its plan
/// with the parameters replaced by their values over `row` (PostgreSQL
/// passes them as executor parameters and rescans).
pub fn eval_correlated(sp: &SubPlan, c: &Correlated, row: &[Value]) -> Result<Value> {
    let state = &c.0;
    state.env.check()?;
    let values: Vec<Value> = sp
        .params
        .iter()
        .map(|p| p.eval(row))
        .collect::<Result<_>>()?;
    let mut plan = sp.plan.clone();
    plan.for_each_expr(&mut |e| e.bind_outer(&values))?;
    super::planner::bind_index_bounds(&mut plan);
    let mut fresh = state.stats.as_ref().map(|_| Instrument::default());
    run_subplans(&mut plan, &state.env, fresh.as_mut())?;
    let mut op = build_with(&plan, &state.env, fresh.as_mut())?;
    let result = sub_result(&sp.kind, op.as_mut(), &state.env.mem)?;
    drop(op);
    state.loops.fetch_add(1, AtomicOrdering::Relaxed);
    if let (Some(stats), Some(fresh)) = (&state.stats, &fresh) {
        let mut stats = stats.lock();
        let mut i = 0;
        plan.walk(&mut |p| {
            if stats.len() <= i {
                stats.push(NodeStats::default());
            }
            stats[i].add(&fresh.get(p).unwrap_or_default());
            i += 1;
        });
    }
    Ok(match (&sp.kind, result) {
        (SubKind::In(arg), SubResult::Set { keys, has_null }) => {
            in_set(&arg.eval(row)?, &keys, has_null)
        }
        (_, SubResult::Value(v)) => v,
        _ => return Err(SqlError::internal("subquery result")),
    })
}

/// The result of a subquery from its plan's rows.
fn sub_result(kind: &SubKind, op: &mut dyn Operator, memory: &Memory) -> Result<SubResult> {
    let mut account = memory.account();
    Ok(match kind {
        SubKind::Scalar => match op.next()? {
            None => SubResult::Value(Value::Null),
            Some(row) => {
                if op.next()?.is_some() {
                    return Err(SqlError::new(
                        super::error::code::CARDINALITY_VIOLATION,
                        "more than one row returned by a subquery used as an expression",
                    ));
                }
                SubResult::Value(row.into_iter().next().unwrap_or(Value::Null))
            }
        },
        SubKind::Exists => SubResult::Value(Value::Bool(op.next()?.is_some())),
        SubKind::Array => {
            let mut items = Vec::new();
            while let Some(row) = op.next()? {
                let v = row.into_iter().next().unwrap_or(Value::Null);
                account.grow(value_size(&v))?;
                items.push(v);
            }
            SubResult::Value(arrays::value(items))
        }
        SubKind::In(_) => {
            let mut keys = HashSet::new();
            let mut has_null = false;
            while let Some(row) = op.next()? {
                match row.first() {
                    None | Some(Value::Null) => has_null = true,
                    Some(v) => {
                        let mut k = Vec::new();
                        group_key(std::slice::from_ref(v), &mut k);
                        account.grow(key_size(k.len()))?;
                        keys.insert(k);
                    }
                }
            }
            SubResult::Set {
                keys: Arc::new(keys),
                has_null,
            }
        }
    })
}

/// Runs `plan` to completion.
pub fn run(plan: &Plan, env: &Arc<ExecEnv>) -> Result<RowStore> {
    let mut op = build(plan, env)?;
    collect(op.as_mut(), env, &env.mem)
}

/// Runs `plan` to completion, timing every node into `ins`.
pub fn run_instrumented(plan: &Plan, env: &Arc<ExecEnv>, ins: &mut Instrument) -> Result<RowStore> {
    let mut op = build_with(plan, env, Some(ins))?;
    collect(op.as_mut(), env, &env.mem)
}

#[cfg(test)]
mod seen_tests {
    use super::SeenTids;
    use crate::access::tuple::Tid;
    use crate::storage::page::BlockNumber;
    use crate::storage::slotted::SlotId;

    fn tid(blk: u32, slot: u16) -> Tid {
        Tid {
            blk: BlockNumber(blk),
            slot: SlotId(slot),
        }
    }

    #[test]
    fn seen_tids_reports_repeats_before_and_after_the_first() {
        let mut s = SeenTids::default();
        assert!(s.insert(tid(1, 1)));
        assert!(!s.insert(tid(1, 1)));
        assert!(s.insert(tid(1, 2)));
        assert!(s.insert(tid(2, 1)));
        assert!(!s.insert(tid(1, 2)));
        assert!(!s.insert(tid(1, 1)));
        assert!(!s.insert(tid(2, 1)));
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use proptest::prelude::*;

    /// Values of one type, close enough together to repeat and to share
    /// their beginnings.
    fn column(kind: u8) -> BoxedStrategy<Value> {
        let v = match kind {
            0 => (-3i32..3).prop_map(Value::Int4).boxed(),
            1 => prop_oneof![Just(i64::MIN), Just(i64::MAX), -2i64..2]
                .prop_map(Value::Int8)
                .boxed(),
            2 => prop_oneof![
                Just(f64::NAN),
                Just(-f64::NAN),
                Just(f64::INFINITY),
                Just(f64::NEG_INFINITY),
                Just(-0.0),
                Just(0.0),
                -2.0..2.0f64
            ]
            .prop_map(Value::Float8)
            .boxed(),
            3 => "(abcdefg)?[a-b\u{0}\u{ff}]{0,3}"
                .prop_map(Value::Text)
                .boxed(),
            4 => "[ab ]{0,3}".prop_map(Value::Bpchar).boxed(),
            5 => prop::collection::vec(0u8..2, 0..10)
                .prop_map(Value::Bytea)
                .boxed(),
            6 => any::<bool>().prop_map(Value::Bool).boxed(),
            _ => (-300i64..300)
                .prop_map(|x| Value::Numeric(Numeric::from_i64(x)))
                .boxed(),
        };
        prop_oneof![1 => Just(Value::Null), 6 => v].boxed()
    }

    fn rows() -> impl Strategy<Value = Vec<Row>> {
        (0u8..8, 0u8..8).prop_flat_map(|(a, b)| {
            let row = (column(a), column(b)).prop_map(|(a, b)| vec![a, b]);
            prop::collection::vec(row, 0..60)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        #[test]
        fn sorting_by_leads_is_a_stable_sort(
            rows in rows(),
            flags in any::<[bool; 4]>(),
            two in any::<bool>(),
            computed in any::<bool>(),
        ) {
            let key = |i: usize, desc, nulls_first| SortKey {
                // Coalesce of one argument: a key that is not a column.
                expr: match computed && i == 0 {
                    true => Expr::Coalesce(vec![Expr::Column(i)]),
                    false => Expr::Column(i),
                },
                desc,
                nulls_first,
            };
            let mut keys = vec![key(0, flags[0], flags[1])];
            if two {
                keys.push(key(1, flags[2], flags[3]));
            }
            let mut expected: Vec<usize> = (0..rows.len()).collect();
            expected.sort_by(|&a, &b| compare_keys(&rows[a], &rows[b], &keys));
            let mut packed = PackedRows::new(&Need::all(2));
            for mut r in rows {
                packed.push(&mut r).unwrap();
            }
            prop_assert_eq!(sort_order(&packed, &keys).unwrap().0, expected);
        }
    }

    #[test]
    fn integers_add_up_beyond_64_bits() {
        let mut s = Exact::default();
        for _ in 0..3 {
            s.add(&Value::Int8(i64::MAX)).unwrap();
        }
        assert_eq!(
            s.clone().sum().unwrap().unwrap().to_string(),
            "27670116110564327421"
        );
        s.add(&Value::Numeric(Numeric::parse("0.50").unwrap()))
            .unwrap();
        assert_eq!(
            s.sum().unwrap().unwrap().to_string(),
            "27670116110564327421.50"
        );
        assert!(Exact::default().sum().unwrap().is_none());
    }
}
