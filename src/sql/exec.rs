//! Volcano-style executor: each plan node becomes an operator pulling rows
//! from its inputs. Hash tables, sorts, and the inner side of nested loops
//! are kept in memory (DESIGN r11: no spill).

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::arrays;
use super::datum::format_value;
use super::error::{Result, SqlError};
use super::expr::{
    BinOp, CastMode, Expr, SubKind, SubPlan, SubResult, arith, cast, compare, compare_nulls_last,
    in_set,
};
use super::keys::KeySet;
use super::lock_rows::LockRows;
use super::plan::{
    AggCall, AggFunc, JoinKind, KeyRange, Plan, ScanOrder, SetCall, SortKey, TableFunc, WindowCall,
    tid_value,
};
use super::window::Window;
use crate::access::btree::{BTree, ScanCursor};
use crate::access::heap::{HeapFile, PageRows};
use crate::access::tuple::{Columns, Tid, TupleDesc, deform_columns};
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
pub trait Operator {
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
}

impl RowReader {
    /// `checked`: the columns the caller of [`RowReader::read`] looks at
    /// itself to decide.
    fn new(desc: TupleDesc, filter: Option<Expr>, need: Need, checked: Need) -> Self {
        let deciding = checked.and(&filter).0;
        let others = need.0.iter().zip(&deciding).map(|(&n, &d)| n && !d);
        Self {
            others: Columns::new(&desc, others.collect()),
            deciding: Columns::new(&desc, deciding),
            desc,
            filter,
        }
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
        deform_columns(&self.desc, tuple, &self.deciding, row)?;
        if !check(row)? || !passes(&self.filter, row)? || !accept(row)? {
            return Ok(false);
        }
        deform_columns(&self.desc, tuple, &self.others, row)?;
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
    entries: Vec<(Vec<u8>, Tid)>,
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
    fn open(plan: &Plan, env: &Arc<ExecEnv>, need: Need, mut checked: Need) -> Result<Self> {
        let Plan::IndexScan {
            table,
            index,
            ranges,
            order,
            filter,
        } = plan
        else {
            return Err(SqlError::internal("not an index scan"));
        };
        let mut ranges = ranges.clone();
        let backward = *order == ScanOrder::Backward;
        if backward {
            ranges.reverse();
        }
        let keyed = (*order != ScanOrder::Any).then(|| (table.clone(), index.clone()));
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
            reader: RowReader::new(table.desc(), filter.clone(), need, checked),
            tree: index.open_tree(&env.pool),
            ranges: ranges.into_iter(),
            cursor: None,
            entries: Vec::new(),
            pos: 0,
            rows: PageRows::default(),
            row: 0,
            origin: Vec::new(),
            batch: 1,
            key: Vec::new(),
            keyed,
            backward,
            seen: SeenTids::default(),
        })
    }

    /// Reads the next leaf with entries in the ranges; false at the end.
    fn next_leaf(&mut self) -> Result<bool> {
        self.entries.clear();
        self.pos = 0;
        while self.entries.is_empty() {
            self.env.check()?;
            if let Some(c) = &mut self.cursor
                && let Some(entries) = c.next_leaf(&self.tree)?
            {
                self.entries = entries;
                continue;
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
        let blk = self.entries[start].1.blk;
        let count = (self.entries[start..].iter())
            .take(self.batch)
            .take_while(|(_, tid)| tid.blk == blk)
            .count();
        self.pos += count;
        self.batch = (self.batch * 2).min(MOST);
        self.row = 0;
        self.origin.clear();
        let slots = self.entries[start..self.pos]
            .iter()
            .map(|(_, tid)| tid.slot);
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
                let key = &self.entries[self.origin[self.row]].0;
                self.row += 1;
                // Entries under several keys may lead to one version of a
                // HOT chain (an index built over the chain; see
                // `create_index`). It is returned once, and where the order
                // matters at the place of its own key.
                if self.keyed.is_none() && !self.seen.insert(tid) {
                    continue;
                }
                let at_its_place = |row: &[Value]| match &self.keyed {
                    Some((table, index)) => {
                        Catalog::index_key_into(table, index, row, &mut self.key)?;
                        Ok(self.key == *key)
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

/// Opens a scan node of the plan (`Scan` or `IndexScan`), decoding every
/// column.
pub fn table_scan(plan: &Plan, env: &Arc<ExecEnv>) -> Result<TableScan> {
    let width = plan.width();
    open_scan(plan, env, Need::all(width), Need::none(width))
}

/// Opens a scan node of the plan of whose rows the columns `need` are read,
/// `checked` already by the `accept` of [`Operator::next_if`].
fn open_scan(plan: &Plan, env: &Arc<ExecEnv>, need: Need, checked: Need) -> Result<TableScan> {
    match plan {
        Plan::Scan { table, filter } => {
            let heap = HeapFile::open(table.rel, env.pool.clone())?;
            let reader = RowReader::new(table.desc(), filter.clone(), need, checked);
            Ok(TableScan::Seq(Box::new(SeqScan::new(
                heap,
                reader,
                env.clone(),
            )?)))
        }
        Plan::IndexScan { .. } => Ok(TableScan::Index(Box::new(IndexScan::open(
            plan, env, need, checked,
        )?))),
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
        (TableFunc::Unnest(ty), [Value::Text(s)]) => {
            let rows = super::arrays::elements(s)?
                .0
                .into_iter()
                .map(|v| {
                    let v = v.map_or(Value::Null, Value::Text);
                    Ok(vec![Expr::Const(cast(v, ty, CastMode::Explicit)?)])
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Box::new(Values {
                rows: rows.into_iter(),
            }))
        }
        (TableFunc::Subscripts, [Value::Text(s), dimension]) => {
            let (items, first) = super::arrays::elements(s)?;
            if items.is_empty() || int(dimension)? != 1 {
                return Ok(none());
            }
            Ok(Box::new(Series {
                next: Some(first),
                stop: first + items.len() as i64 - 1,
                step: 1,
                int4: true,
            }))
        }
        (TableFunc::Expand, [Value::Text(s)]) => {
            let rows = super::arrays::elements(s)?.0.into_iter().enumerate();
            let rows: Vec<_> = rows
                .map(|(i, v)| {
                    let row = format!("({},{})", v.unwrap_or_default(), i + 1);
                    vec![Expr::Const(Value::Text(row))]
                })
                .collect();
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
    /// The input row, and what each call still has for it (`None`: it
    /// ended).
    row: Row,
    sets: Vec<Option<Box<dyn Operator>>>,
}

impl Operator for ProjectSet {
    fn next(&mut self) -> Result<Option<Row>> {
        loop {
            let mut any = false;
            let mut out = Vec::with_capacity(self.row.len() + self.calls.len());
            out.extend_from_slice(&self.row);
            for set in &mut self.sets {
                let next = match set {
                    Some(s) => s.next()?,
                    None => None,
                };
                any |= next.is_some();
                if next.is_none() {
                    *set = None;
                }
                out.push(
                    next.and_then(|r| r.into_iter().next())
                        .unwrap_or(Value::Null),
                );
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

fn collect(op: &mut dyn Operator) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    while let Some(r) = op.next()? {
        rows.push(r);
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

/// The right input of a join, with which of its rows have matched (kept
/// only for a join that returns the others at the end).
struct Inner {
    rows: Vec<Row>,
    matched: Vec<bool>,
    left_width: usize,
    /// The next row to look at once the left input has ended.
    pos: usize,
}

impl Inner {
    fn new(rows: Vec<Row>, kind: JoinKind, left_width: usize) -> Self {
        let kept = if kind.keeps_right() { rows.len() } else { 0 };
        Self {
            rows,
            matched: vec![false; kept],
            left_width,
            pos: 0,
        }
    }

    fn mark(&mut self, i: usize) {
        if let Some(m) = self.matched.get_mut(i) {
            *m = true;
        }
    }

    /// Puts the next row nothing matched in `out`, with NULLs on the left.
    fn next_unmatched(&mut self, out: &mut Row) -> bool {
        while let Some(&m) = self.matched.get(self.pos) {
            self.pos += 1;
            if !m {
                join_nulls(&[], self.left_width, out);
                out.extend_from_slice(&self.rows[self.pos - 1]);
                return true;
            }
        }
        false
    }
}

/// Nested loop join over the materialized right input.
struct NestedLoop {
    left: Box<dyn Operator>,
    right: Inner,
    right_width: usize,
    kind: JoinKind,
    on: Option<Expr>,
    /// The left row being joined, if `active`.
    current: Row,
    active: bool,
    pos: usize,
    matched: bool,
    env: Arc<ExecEnv>,
}

impl Operator for NestedLoop {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, out: &mut Row) -> Result<bool> {
        loop {
            if !self.active {
                if !self.left.next_into(&mut self.current)? {
                    return Ok(self.right.next_unmatched(out));
                }
                self.active = true;
                self.pos = 0;
                self.matched = false;
            }
            join_into(&self.current, &[], out);
            while let Some(right) = self.right.rows.get(self.pos) {
                if self.pos.is_multiple_of(CHECK_EVERY) {
                    self.env.check()?;
                }
                out.truncate(self.current.len());
                out.extend_from_slice(right);
                self.pos += 1;
                if passes(&self.on, out)? {
                    self.matched = true;
                    self.right.mark(self.pos - 1);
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

/// Hash join: builds on the right input, probes with the left.
struct HashJoin {
    left: Box<dyn Operator>,
    right: Inner,
    /// The keys of the right rows; at each one's number, the first row in
    /// `right` with it.
    keys: KeySet,
    first: Vec<usize>,
    /// For each right row, the next one with the same key ([`NO_ROW`]:
    /// none).
    next: Vec<usize>,
    right_width: usize,
    kind: JoinKind,
    left_keys: Vec<Expr>,
    residual: Option<Expr>,
    /// The left row being joined, if `active`; the next right row with its
    /// key; and whether one before was joined to it.
    current: Row,
    active: bool,
    at: usize,
    matched: bool,
    key: Vec<u8>,
}

const NO_ROW: usize = usize::MAX;

impl HashJoin {
    fn new(
        left: Box<dyn Operator>,
        mut right: Box<dyn Operator>,
        (left_width, right_width): (usize, usize),
        kind: JoinKind,
        left_keys: Vec<Expr>,
        right_keys: &[Expr],
        residual: Option<Expr>,
    ) -> Result<Self> {
        let mut rows = Vec::new();
        let mut keys = KeySet::default();
        let (mut first, mut last, mut next) = (Vec::new(), Vec::new(), Vec::new());
        let mut key = Vec::new();
        while let Some(r) = right.next()? {
            // NULL never equals anything.
            let can_match = key_into(right_keys, &r, &mut key)?;
            if can_match {
                let (number, new) = keys.insert(&key);
                if new {
                    first.push(rows.len());
                    last.push(rows.len());
                } else {
                    next[last[number]] = rows.len();
                    last[number] = rows.len();
                }
            }
            if can_match || kind.keeps_right() {
                rows.push(r);
                next.push(NO_ROW);
            }
        }
        Ok(Self {
            left,
            right: Inner::new(rows, kind, left_width),
            keys,
            first,
            next,
            right_width,
            kind,
            left_keys,
            residual,
            current: Row::new(),
            active: false,
            at: NO_ROW,
            matched: false,
            key,
        })
    }
}

impl Operator for HashJoin {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, out: &mut Row) -> Result<bool> {
        loop {
            while self.at != NO_ROW {
                let i = self.at;
                self.at = self.next[i];
                join_into(&self.current, &self.right.rows[i], out);
                if passes(&self.residual, out)? {
                    self.matched = true;
                    self.right.mark(i);
                    return Ok(true);
                }
            }
            if std::mem::take(&mut self.active) && self.kind.keeps_left() && !self.matched {
                join_nulls(&self.current, self.right_width, out);
                return Ok(true);
            }
            if !self.left.next_into(&mut self.current)? {
                return Ok(self.right.next_unmatched(out));
            }
            self.active = true;
            self.matched = false;
            if key_into(&self.left_keys, &self.current, &mut self.key)?
                && let Some(number) = self.keys.get(&self.key)
            {
                self.at = self.first[number];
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
    /// `None`: a NULL element of an array.
    text: Option<String>,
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
        AggFunc::StringAgg | AggFunc::ArrayAgg => Acc::Strings(Vec::new()),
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
fn join_strings(mut pieces: Vec<Piece>, func: AggFunc, order: &[SortKey], distinct: bool) -> Value {
    if !order.is_empty() {
        pieces.sort_by(|a, b| compare_keys(&a.keys, &b.keys, order));
    } else if distinct {
        // PostgreSQL finds duplicates by sorting, which shows here.
        pieces.sort_by(|a, b| {
            (a.text.as_deref(), a.separator.as_str()).cmp(&(b.text.as_deref(), &b.separator))
        });
    }
    if pieces.is_empty() {
        return Value::Null;
    }
    if func == AggFunc::ArrayAgg {
        return Value::Text(arrays::format(pieces.into_iter().map(|p| p.text)));
    }
    let mut out = String::new();
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 {
            out.push_str(&p.separator);
        }
        out.push_str(p.text.as_deref().unwrap_or_default());
    }
    Value::Text(out)
}

pub(super) fn acc_result(acc: Acc, call: &AggCall) -> Result<Value> {
    Ok(match acc {
        Acc::Bool(b) => b.map_or(Value::Null, Value::Bool),
        Acc::Strings(p) => join_strings(p, call.func, &call.order, call.distinct),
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

/// Adds `row` to the aggregate `call`. `seen` holds the values a DISTINCT
/// aggregate has had.
pub(super) fn acc_row(
    acc: &mut Acc,
    seen: &mut Option<KeySet>,
    call: &AggCall,
    row: &[Value],
) -> Result<()> {
    if !passes(&call.filter, row)? {
        return Ok(());
    }
    let v = match &call.arg {
        Some(a) => a.eval_ref(row)?,
        None => Cow::Owned(Value::Null),
    };
    let array = call.func == AggFunc::ArrayAgg;
    if call.distinct || call.separator.is_some() || array {
        let separator = match &call.separator {
            Some(s) => s.eval(row)?,
            None => Value::Null,
        };
        if call.distinct {
            if v.is_null() && !array {
                return Ok(());
            }
            let mut dk = Vec::new();
            group_key_value(&v, &mut dk);
            if call.separator.is_some() {
                group_key_value(&separator, &mut dk);
            }
            if !seen.get_or_insert_default().insert(&dk).1 {
                return Ok(());
            }
        }
        if let Acc::Strings(pieces) = acc {
            let text = match v.into_owned() {
                Value::Text(t) => Some(t),
                _ => None,
            };
            if text.is_some() || array {
                pieces.push(Piece {
                    text,
                    separator: match separator {
                        Value::Text(s) => s,
                        _ => String::new(),
                    },
                    keys: call
                        .order
                        .iter()
                        .map(|k| k.expr.eval(row))
                        .collect::<Result<_>>()?,
                });
            }
            return Ok(());
        }
    }
    acc_add(acc, call.func, &v)
}

struct Group {
    keys: Row,
    accs: Vec<Acc>,
    /// Seen argument values of DISTINCT aggregates.
    seen: Vec<Option<KeySet>>,
}

/// Hash aggregation, computed fully when first pulled.
struct Aggregate {
    input: Option<Box<dyn Operator>>,
    group_by: Vec<Expr>,
    aggs: Vec<AggCall>,
    out: std::vec::IntoIter<Row>,
}

impl Aggregate {
    fn compute(&mut self, mut input: Box<dyn Operator>) -> Result<Vec<Row>> {
        let new_group = |keys: Row, aggs: &[AggCall]| Group {
            keys,
            accs: aggs.iter().map(acc_init).collect(),
            seen: vec![None; aggs.len()],
        };
        // Each group at the number of its key.
        let mut keys = KeySet::default();
        let mut groups: Vec<Group> = Vec::new();
        let one = self.group_by.is_empty();
        if one {
            groups.push(new_group(Vec::new(), &self.aggs));
        }
        let mut row = Row::new();
        let mut key = Vec::new();
        while input.next_into(&mut row)? {
            let number = if one {
                0
            } else {
                key_into(&self.group_by, &row, &mut key)?;
                let (number, new) = keys.insert(&key);
                if new {
                    groups.push(new_group(eval_all(&self.group_by, &row)?, &self.aggs));
                }
                number
            };
            let g = &mut groups[number];
            for ((acc, seen), call) in g.accs.iter_mut().zip(&mut g.seen).zip(&self.aggs) {
                acc_row(acc, seen, call, &row)?;
            }
        }
        groups
            .into_iter()
            .map(|g| {
                let mut r = g.keys;
                for (acc, call) in g.accs.into_iter().zip(&self.aggs) {
                    r.push(acc_result(acc, call)?);
                }
                Ok(r)
            })
            .collect()
    }
}

impl Operator for Aggregate {
    fn next(&mut self) -> Result<Option<Row>> {
        if let Some(input) = self.input.take() {
            self.out = self.compute(input)?.into_iter();
        }
        Ok(self.out.next())
    }
}

/// In-memory sort, done when first pulled.
struct Sort {
    input: Option<Box<dyn Operator>>,
    keys: Vec<SortKey>,
    top: Option<u64>,
    rows: Vec<Row>,
    /// The places in `rows` of those not returned yet, in order.
    order: std::vec::IntoIter<usize>,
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
fn top_rows(input: &mut dyn Operator, keys: &[SortKey], n: usize) -> Result<Vec<Row>> {
    const FEW: usize = 64;
    if n == 0 {
        return Ok(Vec::new());
    }
    let most = n.saturating_mul(2).max(FEW);
    let mut kept: Vec<(Vec<Value>, Row)> = Vec::new();
    let mut cut = false;
    let shrink = |kept: &mut Vec<(Vec<Value>, Row)>| {
        kept.sort_by(|(a, _), (b, _)| compare_keys(a, b, keys));
        kept.truncate(n);
    };
    let mut row = Row::new();
    while input.next_if(&mut row, &mut |row| {
        Ok(!cut || compare_row(row, &kept[n - 1].0, keys)?.is_lt())
    })? {
        kept.push((sort_key(&row, keys)?, std::mem::take(&mut row)));
        if kept.len() >= most {
            shrink(&mut kept);
            cut = true;
        }
    }
    shrink(&mut kept);
    Ok(kept.into_iter().map(|(_, r)| r).collect())
}

/// The start of a sort key's value, for [`sort_order`]: where two rows
/// differ in it, that is their order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
            Value::Numeric(_) => (0, false),
        };
        let bits = if key.desc { !bits } else { bits };
        (Self { class: 1, bits }, exact)
    }
}

/// The order of `rows` by `keys`, equal rows as they came. Sorts numbers
/// with the start of the first key beside them, so most comparisons look at
/// no row.
fn sort_order(rows: &[Row], keys: &[SortKey]) -> Result<Vec<usize>> {
    // The values of the keys that are not columns, row by row.
    let computed: Vec<&SortKey> = (keys.iter())
        .filter(|k| !matches!(k.expr, Expr::Column(_)))
        .collect();
    let mut values = Vec::with_capacity(rows.len() * computed.len());
    for r in rows {
        for k in &computed {
            values.push(k.expr.eval(r)?);
        }
    }
    let mut n = 0;
    let places: Vec<(&SortKey, Option<usize>)> = keys
        .iter()
        .map(|k| match k.expr {
            Expr::Column(_) => (k, None),
            _ => {
                n += 1;
                (k, Some(n - 1))
            }
        })
        .collect();
    let value = |row: usize, (k, place): (&SortKey, Option<usize>)| match (place, &k.expr) {
        (Some(p), _) => values.get(row * computed.len() + p),
        (None, Expr::Column(c)) => rows[row].get(*c),
        _ => None,
    };
    let mut exact = keys.len() == 1;
    let mut order = Vec::with_capacity(rows.len());
    for row in 0..rows.len() {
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
    Ok(order.into_iter().map(|(_, row)| row).collect())
}

impl Operator for Sort {
    fn next(&mut self) -> Result<Option<Row>> {
        if let Some(mut input) = self.input.take() {
            match self.top.and_then(|n| usize::try_from(n).ok()) {
                Some(n) => {
                    self.rows = top_rows(input.as_mut(), &self.keys, n)?;
                    self.order = (0..self.rows.len()).collect::<Vec<_>>().into_iter();
                }
                None => {
                    self.rows = collect(input.as_mut())?;
                    self.order = sort_order(&self.rows, &self.keys)?.into_iter();
                }
            }
        }
        Ok(self.order.next().map(|i| std::mem::take(&mut self.rows[i])))
    }
}

struct Distinct {
    input: Box<dyn Operator>,
    seen: KeySet,
    key: Vec<u8>,
}

impl Operator for Distinct {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new();
        Ok(self.next_into(&mut row)?.then_some(row))
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        while self.input.next_into(row)? {
            self.key.clear();
            group_key(row, &mut self.key);
            if self.seen.insert(&self.key).1 {
                return Ok(true);
            }
        }
        Ok(false)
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
/// table when the first row is pulled, then the left input streams.
struct SetOp {
    left: Box<dyn Operator>,
    right: Option<Box<dyn Operator>>,
    /// The right input's rows, and at each one's number how often it came
    /// (with ALL, less those matched so far).
    keys: KeySet,
    counts: Vec<u64>,
    /// Left rows already returned or decided (without ALL).
    seen: KeySet,
    except: bool,
    all: bool,
}

impl Operator for SetOp {
    fn next(&mut self) -> Result<Option<Row>> {
        let mut k = Vec::new();
        if let Some(mut right) = self.right.take() {
            let mut row = Row::new();
            while right.next_into(&mut row)? {
                k.clear();
                group_key(&row, &mut k);
                let (number, new) = self.keys.insert(&k);
                if new {
                    self.counts.push(0);
                }
                self.counts[number] += 1;
            }
        }
        let mut row = Row::new();
        while self.left.next_into(&mut row)? {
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
            if on_right != self.except && (self.all || self.seen.insert(&k).1) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

/// The rows of the previous round of a recursive union.
struct WorkTable {
    rows: Arc<Vec<Row>>,
    pos: usize,
}

impl Operator for WorkTable {
    fn next(&mut self) -> Result<Option<Row>> {
        let r = self.rows.get(self.pos).cloned();
        self.pos += 1;
        Ok(r)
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
    /// The rows of the round being produced: the next round reads them.
    produced: Vec<Row>,
    round: Option<Round>,
    env: Arc<ExecEnv>,
    /// EXPLAIN ANALYZE: the statistics of the step's nodes, in pre-order.
    stats: Option<Vec<Rc<RefCell<NodeStats>>>>,
}

/// Sets the rows of work table `id` in `plan`.
fn set_work_table(plan: &mut Plan, id: usize, set: &Arc<Vec<Row>>) {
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
    fn keep(&mut self, row: &Row) -> bool {
        if self.distinct {
            let mut k = Vec::new();
            group_key(row, &mut k);
            if !self.seen.insert(&k).1 {
                return false;
            }
        }
        self.produced.push(row.clone());
        true
    }

    fn end_round(&mut self) {
        let (Some(round), Some(stats)) = (self.round.take(), &self.stats) else {
            return;
        };
        let Some(ins) = &round.ins else { return };
        let mut i = 0;
        round.plan.walk(&mut |p| {
            if let Some(s) = stats.get(i) {
                s.borrow_mut().add(&ins.get(p).unwrap_or_default());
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
                    Some(row) if self.keep(&row) => return Ok(Some(row)),
                    Some(_) => {}
                    None => self.base = None,
                }
                continue;
            }
            if let Some(round) = &mut self.round {
                match round.op.next()? {
                    Some(row) if self.keep(&row) => return Ok(Some(row)),
                    Some(_) => {}
                    None => self.end_round(),
                }
                continue;
            }
            if self.produced.is_empty() {
                return Ok(None);
            }
            self.env.check()?;
            let rows = Arc::new(std::mem::take(&mut self.produced));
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
    nodes: HashMap<*const Plan, Rc<RefCell<NodeStats>>>,
}

impl Instrument {
    fn node(&mut self, plan: &Plan) -> Rc<RefCell<NodeStats>> {
        self.nodes
            .entry(std::ptr::from_ref(plan))
            .or_default()
            .clone()
    }

    /// The statistics of `plan` (`None`: never built).
    pub fn get(&self, plan: &Plan) -> Option<NodeStats> {
        self.nodes
            .get(&std::ptr::from_ref(plan))
            .map(|s| *s.borrow())
    }

    /// Sets the statistics shown for `plan`.
    pub fn set(&mut self, plan: &Plan, stats: NodeStats) {
        *self.node(plan).borrow_mut() = stats;
    }

    /// Records into the statistics of `plan` directly, for a scan run
    /// outside an operator tree (UPDATE and DELETE).
    pub fn record(&mut self, plan: &Plan, took: Duration, produced: bool) {
        self.node(plan).borrow_mut().record(took, produced);
    }
}

/// An operator that times its input (EXPLAIN ANALYZE).
struct Timed {
    input: Box<dyn Operator>,
    stats: Rc<RefCell<NodeStats>>,
}

impl Operator for Timed {
    fn next(&mut self) -> Result<Option<Row>> {
        let start = Instant::now();
        let r = self.input.next()?;
        self.stats.borrow_mut().record(start.elapsed(), r.is_some());
        Ok(r)
    }

    fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        let start = Instant::now();
        let r = self.input.next_into(row)?;
        self.stats.borrow_mut().record(start.elapsed(), r);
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
    let op: Box<dyn Operator> = match plan {
        Plan::Scan { .. } | Plan::IndexScan { .. } => match open_scan(plan, env, need, checked)? {
            TableScan::Seq(s) => s,
            TableScan::Index(s) => s,
        },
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
            Box::new(NestedLoop {
                left: build_for(left, env, ins.as_deref_mut(), lneed)?,
                right: Inner::new(collect(r.as_mut())?, *kind, left.width()),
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
            Box::new(HashJoin::new(
                build_for(left, env, ins.as_deref_mut(), lneed.and(left_keys))?,
                build_for(right, env, ins.as_deref_mut(), rneed.and(right_keys))?,
                (left.width(), right.width()),
                *kind,
                left_keys.clone(),
                right_keys,
                residual.clone(),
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
                out: Vec::new().into_iter(),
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
            ))
        }
        Plan::ProjectSet { input, calls } => {
            let args = calls.iter().flat_map(|c| &c.args);
            let need = need.split(input.width()).0.and(args);
            Box::new(ProjectSet {
                input: build_for(input, env, ins.as_deref_mut(), need)?,
                calls: calls.clone(),
                row: Vec::new(),
                sets: Vec::new(),
            })
        }
        Plan::Sort { input, keys, top } => {
            let keyed = Need::of(input.width(), keys.iter().map(|k| &k.expr));
            let need = need.and(keys.iter().map(|k| &k.expr));
            Box::new(Sort {
                top: *top,
                input: Some(build_checked(input, env, ins.as_deref_mut(), need, keyed)?),
                keys: keys.clone(),
                rows: Vec::new(),
                order: Vec::new().into_iter(),
            })
        }
        Plan::Distinct { input } => Box::new(Distinct {
            input: build_with(input, env, ins.as_deref_mut())?,
            seen: KeySet::default(),
            key: Vec::new(),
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
        Plan::TidScan { input } => Box::new(TidScan(table_scan(input, env)?)),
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
            left: build_with(left, env, ins.as_deref_mut())?,
            right: Some(build_with(right, env, ins.as_deref_mut())?),
            keys: KeySet::default(),
            counts: Vec::new(),
            seen: KeySet::default(),
            except: *except,
            all: *all,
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
                produced: Vec::new(),
                round: None,
                env: env.clone(),
                stats,
            })
        }
        Plan::WorkTable { rows, name, .. } => Box::new(WorkTable {
            rows: rows
                .clone()
                .ok_or_else(|| SqlError::internal(format!("work table of \"{name}\" not set")))?,
            pos: 0,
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
            stats.borrow_mut().total += start.elapsed();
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
    sp.result = Some(sub_result(&sp.kind, op.as_mut())?);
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
        let stats = stats.lock().ok()?;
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
    let result = sub_result(&sp.kind, op.as_mut())?;
    drop(op);
    state.loops.fetch_add(1, AtomicOrdering::Relaxed);
    if let (Some(stats), Some(fresh)) = (&state.stats, &fresh)
        && let Ok(mut stats) = stats.lock()
    {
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
fn sub_result(kind: &SubKind, op: &mut dyn Operator) -> Result<SubResult> {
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
                items.push(row.first().and_then(format_value));
            }
            SubResult::Value(Value::Text(super::arrays::format(items)))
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
pub fn run(plan: &Plan, env: &Arc<ExecEnv>) -> Result<Vec<Row>> {
    let mut op = build(plan, env)?;
    collect(op.as_mut())
}

/// Runs `plan` to completion, timing every node into `ins`.
pub fn run_instrumented(plan: &Plan, env: &Arc<ExecEnv>, ins: &mut Instrument) -> Result<Vec<Row>> {
    let mut op = build_with(plan, env, Some(ins))?;
    collect(op.as_mut())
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
            prop_assert_eq!(sort_order(&rows, &keys).unwrap(), expected);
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
