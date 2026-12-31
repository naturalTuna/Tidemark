//! The memory of a statement, and the disk space it uses beyond that.
//!
//! PostgreSQL gives every sort and hash table of a plan `work_mem` of its
//! own, so what a statement takes grows with its plan. Here `work_mem` is
//! one budget for the whole statement: each operator books what it keeps in
//! an [`Account`], and one that finds the budget used up moves its own rows
//! to disk. An operator may always keep a small share, so that one that
//! started late still makes progress.
//!
//! What cannot go to disk (the state of an array_agg, the set of an IN
//! subquery) is booked too, and fails the statement alone (53200) once it
//! has `statement_mem_limit`, a limit only the server's configuration sets.
//!
//! All of a statement's rows on disk are in one file, a pool of blocks that
//! [`Tape`]s take and give back. The file has no name (`O_TMPFILE`): the
//! kernel frees it with the last descriptor, also after a crash, so there
//! is nothing to clean up at a start, and a reader node may put its files
//! in the directory it shares with the writer.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;

use super::error::{Result, SqlError, code};
use super::exec::Row;
use super::keys;
use crate::types::{Array, Json, Numeric, Stored, TypeError, Value};

/// The unit of the temporary file.
const BLOCK: usize = 32 << 10;

/// An account tells the statement about its memory in steps of this many
/// bytes.
const STEP: usize = 16 << 10;

pub const MIN_WORK_MEM: usize = 64 << 10;

/// What a statement may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Bytes of memory from which on operators use the disk.
    pub work_mem: usize,
    /// Bytes of memory at which the statement fails.
    pub statement: usize,
    /// Bytes of disk at which the statement fails (`None`: no limit).
    pub temp_file: Option<u64>,
    /// Where temporary files are made.
    pub directory: PathBuf,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            work_mem: 32 << 20,
            statement: 512 << 20,
            temp_file: Some(8 << 30),
            directory: std::env::temp_dir(),
        }
    }
}

/// What one plan node used (EXPLAIN ANALYZE).
#[derive(Debug, Default)]
pub struct NodeUse {
    used: AtomicUsize,
    peak: AtomicUsize,
    disk: AtomicU64,
    /// Values read that were not in their rows.
    large: AtomicU64,
}

impl NodeUse {
    /// How many large values it read from a chunk table.
    pub fn large_values(&self) -> u64 {
        self.large.load(Ordering::Relaxed)
    }

    /// The most memory it held at a time, and what it wrote to disk.
    pub fn get(&self) -> (u64, u64) {
        (
            self.peak.load(Ordering::Relaxed) as u64,
            self.disk.load(Ordering::Relaxed),
        )
    }
}

#[derive(Debug)]
struct Statement {
    limits: Limits,
    used: AtomicUsize,
    space: Mutex<Option<Arc<TempSpace>>>,
}

/// A plan node's access to the memory of its statement.
#[derive(Debug, Clone)]
pub struct Memory {
    statement: Arc<Statement>,
    node: Option<Arc<NodeUse>>,
}

impl Memory {
    pub fn new(limits: Limits) -> Self {
        Self {
            statement: Arc::new(Statement {
                limits,
                used: AtomicUsize::new(0),
                space: Mutex::new(None),
            }),
            node: None,
        }
    }

    /// The same memory, with what is used counted for `node`.
    pub fn at(&self, node: Option<Arc<NodeUse>>) -> Self {
        Self {
            statement: self.statement.clone(),
            node,
        }
    }

    pub fn account(&self) -> Account {
        Account {
            memory: self.clone(),
            used: 0,
            booked: 0,
        }
    }

    pub fn tape(&self) -> Tape {
        Tape {
            memory: self.clone(),
            space: None,
            blocks: Vec::new(),
            tail: Vec::new(),
        }
    }

    /// Called before a value of `bytes` that is not in its row is read:
    /// fails if it alone is more than the statement may have.
    pub fn read_large(&self, bytes: usize) -> Result<()> {
        if bytes > self.statement.limits.statement {
            return Err(self.too_much());
        }
        if let Some(n) = &self.node {
            n.large.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn too_much(&self) -> SqlError {
        SqlError::new(
            code::OUT_OF_MEMORY,
            format!(
                "statement needs more memory than statement_mem_limit ({}kB)",
                self.statement.limits.statement >> 10
            ),
        )
    }

    fn work_mem(&self) -> usize {
        let l = &self.statement.limits;
        l.work_mem.min(l.statement / 2)
    }

    /// How many runs to merge at a time.
    pub fn fan_in(&self) -> usize {
        (self.work_mem() / BLOCK / 2).clamp(4, 256)
    }

    /// How many parts to divide rows into: each has a block in memory.
    fn fan_out(&self) -> usize {
        (self.work_mem() / BLOCK / 4).clamp(8, 64)
    }

    fn space(&self) -> Result<Arc<TempSpace>> {
        let mut space = self.statement.space.lock();
        if let Some(s) = &*space {
            return Ok(s.clone());
        }
        let l = &self.statement.limits;
        let file = unnamed_file(&l.directory).map_err(|e| {
            let dir = l.directory.display();
            io_error(
                &e,
                &format!("could not create a temporary file in \"{dir}\""),
            )
        })?;
        let new = Arc::new(TempSpace {
            file,
            limit: l.temp_file,
            blocks: Mutex::default(),
        });
        *space = Some(new.clone());
        Ok(new)
    }
}

/// Whether TIDEMARK_TEST_SPILL is set: then every operator goes to disk
/// with its first row, so that the tests of the SQL layer test that too.
#[cfg(test)]
pub(super) fn always_full() -> bool {
    static SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SET.get_or_init(|| std::env::var_os("TIDEMARK_TEST_SPILL").is_some())
}

/// The memory one operator holds, given back when dropped.
#[derive(Debug)]
pub struct Account {
    memory: Memory,
    used: usize,
    /// The part of `used` the statement knows of.
    booked: usize,
}

impl Account {
    /// Books `bytes` more; fails if the statement then has more than it may
    /// ever have.
    pub fn grow(&mut self, bytes: usize) -> Result<()> {
        self.used += bytes;
        if self.used < self.booked + STEP {
            return Ok(());
        }
        let more = self.used - self.booked;
        self.booked = self.used;
        let s = &self.memory.statement;
        let total = s.used.fetch_add(more, Ordering::Relaxed) + more;
        if let Some(n) = &self.memory.node {
            let used = n.used.fetch_add(more, Ordering::Relaxed) + more;
            n.peak.fetch_max(used, Ordering::Relaxed);
        }
        if total > s.limits.statement {
            return Err(self.memory.too_much());
        }
        Ok(())
    }

    pub fn shrink(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
        if self.booked >= self.used + 4 * STEP {
            self.release(self.booked - self.used);
        }
    }

    fn release(&mut self, bytes: usize) {
        self.booked -= bytes;
        let s = &self.memory.statement;
        s.used.fetch_sub(bytes, Ordering::Relaxed);
        if let Some(n) = &self.memory.node {
            n.used.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    /// Gives everything back.
    pub fn clear(&mut self) {
        // The peak also of what was too little to be booked.
        if let Some(n) = &self.memory.node {
            let used = n.used.load(Ordering::Relaxed) + (self.used - self.booked.min(self.used));
            n.peak.fetch_max(used, Ordering::Relaxed);
        }
        self.used = 0;
        self.release(self.booked);
    }

    /// Whether its owner should go on on disk.
    pub fn full(&self) -> bool {
        #[cfg(test)]
        if always_full() {
            return self.used > 0;
        }
        let limit = self.memory.work_mem();
        self.used >= limit / 8 && {
            let booked = self.memory.statement.used.load(Ordering::Relaxed);
            (booked + self.used).saturating_sub(self.booked) > limit
        }
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        self.clear();
    }
}

/// What an allocation costs besides its bytes.
const ALLOCATION: usize = 16;

fn heap_size(v: &Value) -> usize {
    match v {
        Value::Text(s) | Value::Bpchar(s) | Value::Json(s) => s.capacity() + ALLOCATION,
        Value::Jsonb(j) => size_of::<Json>() + ALLOCATION + j.heap_size(),
        Value::Bytea(b) => b.capacity() + ALLOCATION,
        Value::Stored(s) => s.as_bytes().len() + ALLOCATION,
        Value::Numeric(n) => n.encoded_len() + ALLOCATION,
        Value::Array(a) => {
            size_of::<Array>() + ALLOCATION + a.items.iter().map(value_size).sum::<usize>()
        }
        Value::Null
        | Value::Int2(_)
        | Value::Int4(_)
        | Value::Int8(_)
        | Value::Bool(_)
        | Value::Float8(_)
        | Value::Date(_)
        | Value::Timestamp(_)
        | Value::TimestampTz(_)
        | Value::Uuid(_) => 0,
    }
}

/// The memory `v` takes.
pub fn value_size(v: &Value) -> usize {
    size_of::<Value>() + heap_size(v)
}

/// The memory `row` takes in a vector of rows.
pub fn row_size(row: &Row) -> usize {
    size_of::<Row>()
        + ALLOCATION
        + row.capacity() * size_of::<Value>()
        + row.iter().map(heap_size).sum::<usize>()
}

fn io_error(e: &io::Error, what: &str) -> SqlError {
    let code = match e.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => code::DISK_FULL,
        _ => code::IO_ERROR,
    };
    SqlError::new(code, format!("{what}: {e}"))
}

/// A new file in `dir` that no name leads to.
fn unnamed_file(dir: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).mode(0o600);
    match o.clone().custom_flags(libc::O_TMPFILE).open(dir) {
        // A file system or kernel without it.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)
            ) => {}
        r => return r,
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("tidemark-tmp-{}-{n}", std::process::id()));
    let file = o.create_new(true).open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

/// The temporary file of a statement.
#[derive(Debug)]
struct TempSpace {
    file: File,
    limit: Option<u64>,
    blocks: Mutex<Blocks>,
}

#[derive(Debug, Default)]
struct Blocks {
    /// The length of the file.
    end: u32,
    free: Vec<u32>,
}

impl TempSpace {
    fn write(&self, data: &[u8]) -> Result<u32> {
        let n = {
            let mut b = self.blocks.lock();
            match b.free.pop() {
                Some(n) => n,
                None => {
                    let n = b.end;
                    let length = (u64::from(n) + 1) * BLOCK as u64;
                    if let Some(limit) = self.limit.filter(|&l| length > l) {
                        return Err(SqlError::new(
                            code::CONFIGURATION_LIMIT_EXCEEDED,
                            format!(
                                "temporary file size exceeds temp_file_limit ({}kB)",
                                limit >> 10
                            ),
                        ));
                    }
                    b.end = n
                        .checked_add(1)
                        .ok_or_else(|| SqlError::internal("temporary file too large"))?;
                    n
                }
            }
        };
        self.file
            .write_all_at(data, u64::from(n) * BLOCK as u64)
            .map_err(|e| io_error(&e, "could not write to temporary file"))?;
        Ok(n)
    }

    fn read(&self, block: u32, out: &mut Vec<u8>) -> Result<()> {
        out.resize(BLOCK, 0);
        self.file
            .read_exact_at(out, u64::from(block) * BLOCK as u64)
            .map_err(|e| io_error(&e, "could not read from temporary file"))
    }
}

/// The number of a block given back already.
const GONE: u32 = u32::MAX;

/// A sequence of rows on disk (the end of it in memory until it fills a
/// block).
#[derive(Debug)]
pub struct Tape {
    memory: Memory,
    space: Option<Arc<TempSpace>>,
    blocks: Vec<u32>,
    tail: Vec<u8>,
}

impl Drop for Tape {
    fn drop(&mut self) {
        if let Some(s) = &self.space {
            let blocks = self.blocks.iter().filter(|&&b| b != GONE);
            s.blocks.lock().free.extend(blocks);
        }
    }
}

impl Tape {
    fn len(&self) -> u64 {
        (self.blocks.len() * BLOCK + self.tail.len()) as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the values of `row` and then of `more`; they are read as one
    /// row.
    pub fn push(&mut self, row: &[Value], more: &[Value]) -> Result<()> {
        let start = self.tail.len();
        self.tail.extend_from_slice(&[0; 4]);
        row.iter()
            .chain(more)
            .for_each(|v| encode(v, &mut self.tail));
        let len = u32::try_from(self.tail.len() - start - 4)
            .map_err(|_| SqlError::new(code::PROGRAM_LIMIT_EXCEEDED, "row too large"))?;
        self.tail[start..start + 4].copy_from_slice(&len.to_le_bytes());
        let mut done = 0;
        while self.tail.len() - done >= BLOCK {
            if self.space.is_none() {
                self.space = Some(self.memory.space()?);
            }
            if let Some(s) = &self.space {
                self.blocks.push(s.write(&self.tail[done..done + BLOCK])?);
            }
            if let Some(n) = &self.memory.node {
                n.disk.fetch_add(BLOCK as u64, Ordering::Relaxed);
            }
            done += BLOCK;
        }
        if done > 0 {
            self.tail.drain(..done);
        }
        Ok(())
    }

    /// Reads the row at `at` into `row` and moves `at` to the next one;
    /// false at the end.
    fn read(&self, at: &mut Place, row: &mut Row) -> Result<bool> {
        if at.pos >= self.len() {
            return Ok(false);
        }
        let mut len = [0; 4];
        self.copy(at, &mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        let mut record = std::mem::take(&mut at.record);
        record.resize(len, 0);
        self.copy(at, &mut record)?;
        row.clear();
        let mut rest = record.as_slice();
        while !rest.is_empty() {
            row.push(decode(&mut rest)?);
        }
        at.record = record;
        Ok(true)
    }

    fn copy(&self, at: &mut Place, out: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < out.len() {
            let block = (at.pos / BLOCK as u64) as usize;
            let offset = (at.pos % BLOCK as u64) as usize;
            let data = match self.blocks.get(block) {
                Some(&number) => {
                    let space = (self.space.as_ref())
                        .ok_or_else(|| SqlError::internal("tape without a file"))?;
                    at.load(space, block, number)?
                }
                None => &self.tail,
            };
            let from = data.get(offset..).unwrap_or_default();
            let n = from.len().min(out.len() - done);
            if n == 0 {
                return Err(TypeError::Truncated.into());
            }
            out[done..done + n].copy_from_slice(&from[..n]);
            done += n;
            at.pos += n as u64;
        }
        Ok(())
    }

    /// Reads the tape from its start, giving back the blocks read.
    pub fn into_reader(self) -> TapeReader {
        TapeReader {
            tape: self,
            at: Place::default(),
            given: Some(0),
        }
    }

    /// Reads the tape from its start, as often as [`TapeReader::rewind`]
    /// is called.
    pub fn into_rereader(self) -> TapeReader {
        TapeReader {
            tape: self,
            at: Place::default(),
            given: None,
        }
    }
}

/// How many blocks a [`Place`] keeps: a window function reads at several
/// places of its partition in turn.
const KEPT: usize = 4;

/// A position on a tape and the blocks read last.
#[derive(Debug, Default)]
struct Place {
    pos: u64,
    /// The latest one first.
    blocks: Vec<(usize, Vec<u8>)>,
    record: Vec<u8>,
}

impl Place {
    /// The data of block `index` of the tape, which is block `number` of
    /// the file.
    fn load(&mut self, space: &TempSpace, index: usize, number: u32) -> Result<&[u8]> {
        match self.blocks.iter().position(|b| b.0 == index) {
            Some(0) => {}
            Some(i) => self.blocks[..=i].rotate_right(1),
            None => {
                let mut data = match self.blocks.len() < KEPT {
                    true => Vec::new(),
                    false => self.blocks.pop().map(|b| b.1).unwrap_or_default(),
                };
                space.read(number, &mut data)?;
                self.blocks.insert(0, (index, data));
            }
        }
        Ok(&self.blocks[0].1)
    }
}

#[derive(Debug)]
pub struct TapeReader {
    tape: Tape,
    at: Place,
    /// The blocks before this one have been given back (`None`: they are
    /// kept).
    given: Option<usize>,
}

impl TapeReader {
    pub fn next_into(&mut self, row: &mut Row) -> Result<bool> {
        let more = self.tape.read(&mut self.at, row)?;
        if let Some(given) = &mut self.given {
            let block = (self.at.pos / BLOCK as u64) as usize;
            let end = block.min(self.tape.blocks.len());
            if *given < end
                && let Some(s) = &self.tape.space
            {
                let read = &mut self.tape.blocks[*given..end];
                s.blocks.lock().free.extend_from_slice(read);
                read.fill(GONE);
                *given = end;
            }
        }
        Ok(more)
    }

    pub fn rewind(&mut self) {
        self.at.pos = 0;
    }
}

/// Rows in the order they were added: in memory as far as the budget goes,
/// the others on disk.
#[derive(Debug)]
pub struct RowStore {
    rows: Vec<Row>,
    account: Account,
    tape: Option<Tape>,
    len: usize,
    /// Where each row on disk starts, for [`RowStore::get`].
    index: Option<Vec<u64>>,
}

/// A position in a [`RowStore`].
#[derive(Debug, Default)]
pub struct RowCursor {
    next: usize,
    place: Place,
    row: Row,
}

impl RowCursor {
    pub fn rewind(&mut self) {
        self.next = 0;
        self.place.pos = 0;
    }
}

impl RowStore {
    pub fn new(memory: &Memory) -> Self {
        Self {
            rows: Vec::new(),
            account: memory.account(),
            tape: None,
            len: 0,
            index: None,
        }
    }

    /// One whose rows can be read in any order.
    pub fn indexed(memory: &Memory) -> Self {
        Self {
            index: Some(Vec::new()),
            ..Self::new(memory)
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, row: Row) -> Result<()> {
        // A mistake of the operator below: rather an error than a NULL.
        if row.iter().any(|v| matches!(v, Value::Stored(_))) {
            return Err(TypeError::Unread.into());
        }
        if self.tape.is_none() {
            if !self.account.full() {
                self.account.grow(row_size(&row))?;
                self.rows.push(row);
                self.len += 1;
                return Ok(());
            }
            self.tape = Some(self.account.memory.tape());
        }
        if let Some(t) = &mut self.tape {
            if let Some(i) = &mut self.index {
                self.account.grow(size_of::<u64>())?;
                i.push(t.len());
            }
            t.push(&row, &[])?;
        }
        self.len += 1;
        Ok(())
    }

    /// The row at the cursor, which moves on; `None` at the end.
    pub fn next<'a>(&'a self, at: &'a mut RowCursor) -> Result<Option<&'a [Value]>> {
        if let Some(r) = self.rows.get(at.next) {
            at.next += 1;
            return Ok(Some(r));
        }
        Ok(match &self.tape {
            Some(t) if t.read(&mut at.place, &mut at.row)? => {
                at.next += 1;
                Some(&at.row)
            }
            _ => None,
        })
    }

    /// Row `i` of an indexed store; `None` past the end. The cursor only
    /// keeps what was read from disk.
    pub fn get(&self, i: usize, at: &mut RowCursor) -> Result<Option<Cow<'_, [Value]>>> {
        if let Some(r) = self.rows.get(i) {
            return Ok(Some(Cow::Borrowed(r)));
        }
        let (Some(t), Some(index)) = (&self.tape, &self.index) else {
            return Ok(None);
        };
        let Some(&pos) = index.get(i - self.rows.len()) else {
            return Ok(None);
        };
        at.place.pos = pos;
        let mut row = Row::new();
        Ok(t.read(&mut at.place, &mut row)?.then_some(Cow::Owned(row)))
    }

    /// Takes the rows out in their order.
    pub fn into_rows(self) -> Rows {
        Rows {
            rows: self.rows.into_iter(),
            rest: match self.tape {
                Some(t) => Rest::Tape(t.into_reader()),
                None => Rest::None,
            },
            left: self.len,
            _account: Some(self.account),
        }
    }

    /// All the rows, in memory.
    pub fn into_vec(self) -> Result<Vec<Row>> {
        let mut account = self.account.memory.account();
        let mut rows = self.into_rows();
        let mut out: Vec<Row> = rows.rows.by_ref().collect();
        while let Some(r) = rows.next_row()? {
            account.grow(row_size(&r))?;
            out.push(r);
        }
        Ok(out)
    }

    /// The rows in memory, and those on disk.
    pub fn split(mut self) -> (Vec<Row>, Option<SharedRows>) {
        let rows = std::mem::take(&mut self.rows);
        self.len -= rows.len();
        self.account.clear();
        let rest = self.tape.is_some().then(|| SharedRows(Arc::new(self)));
        (rows, rest)
    }
}

/// Rows being taken out one after the other.
#[derive(Debug)]
pub struct Rows {
    rows: std::vec::IntoIter<Row>,
    rest: Rest,
    left: usize,
    _account: Option<Account>,
}

/// Where the rows after those in memory are.
#[derive(Debug)]
enum Rest {
    None,
    Tape(TapeReader),
    Shared(SharedRows, RowCursor),
}

impl Rows {
    pub fn of(rows: Vec<Row>, rest: Option<SharedRows>) -> Self {
        Self {
            left: rows.len() + rest.as_ref().map_or(0, |r| r.0.len()),
            rows: rows.into_iter(),
            rest: rest.map_or(Rest::None, |r| Rest::Shared(r, RowCursor::default())),
            _account: None,
        }
    }

    pub fn next_row(&mut self) -> Result<Option<Row>> {
        let row = match (self.rows.next(), &mut self.rest) {
            (Some(r), _) => Some(r),
            (None, Rest::None) => None,
            (None, Rest::Tape(t)) => {
                let mut row = Row::new();
                t.next_into(&mut row)?.then_some(row)
            }
            (None, Rest::Shared(s, at)) => s.0.next(at)?.map(<[Value]>::to_vec),
        };
        self.left -= usize::from(row.is_some());
        Ok(row)
    }

    pub fn len(&self) -> usize {
        self.left
    }

    pub fn is_empty(&self) -> bool {
        self.left == 0
    }
}

/// Rows that several hold and only read.
#[derive(Clone)]
pub struct SharedRows(pub Arc<RowStore>);

impl std::fmt::Debug for SharedRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedRows({})", self.0.len())
    }
}

impl PartialEq for SharedRows {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl SharedRows {
    /// Calls `f` with each row.
    pub fn for_each<E: From<SqlError>>(
        &self,
        mut f: impl FnMut(&[Value]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let mut at = RowCursor::default();
        while let Some(r) = self.0.next(&mut at)? {
            f(r)?;
        }
        Ok(())
    }
}

/// Rows divided by the hash of a key, so that rows with equal keys are in
/// the same part.
#[derive(Debug)]
pub struct Partitions {
    tapes: Vec<Tape>,
    level: u32,
}

impl Partitions {
    /// `level`: how often the rows were divided before. The same rows are
    /// divided differently at each level, and by the same `fan_out` at one.
    pub fn new(memory: &Memory, level: u32) -> Self {
        Self {
            tapes: (0..memory.fan_out()).map(|_| memory.tape()).collect(),
            level,
        }
    }

    pub fn push(&mut self, key: &[u8], row: &[Value]) -> Result<()> {
        let h = keys::partition_hash(self.level, key);
        let n = (u128::from(h) * self.tapes.len() as u128) >> 64;
        self.tapes[n as usize].push(row, &[])
    }

    pub fn into_tapes(self) -> Vec<Tape> {
        self.tapes
    }

    /// The parts with rows, with the level at which to divide them again.
    pub fn into_parts(self) -> impl Iterator<Item = (Tape, u32)> {
        let level = self.level + 1;
        (self.tapes.into_iter())
            .filter(|t| !t.is_empty())
            .map(move |t| (t, level))
    }
}

/// Appends `v` in a form that says its type. For temporary files only.
fn encode(v: &Value, out: &mut Vec<u8>) {
    let bytes = |tag: u8, b: &[u8], out: &mut Vec<u8>| {
        out.push(tag);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    };
    let mut fixed = |tag: u8, b: &[u8]| {
        out.push(tag);
        out.extend_from_slice(b);
    };
    match v {
        Value::Null => fixed(0, &[]),
        Value::Int2(x) => fixed(1, &x.to_le_bytes()),
        Value::Int4(x) => fixed(2, &x.to_le_bytes()),
        Value::Int8(x) => fixed(3, &x.to_le_bytes()),
        Value::Bool(b) => fixed(4, &[u8::from(*b)]),
        Value::Float8(x) => fixed(5, &x.to_bits().to_le_bytes()),
        Value::Date(x) => fixed(6, &x.to_le_bytes()),
        Value::Timestamp(x) => fixed(7, &x.to_le_bytes()),
        Value::TimestampTz(x) => fixed(8, &x.to_le_bytes()),
        Value::Uuid(u) => fixed(9, u),
        Value::Text(s) => bytes(10, s.as_bytes(), out),
        Value::Bpchar(s) => bytes(11, s.as_bytes(), out),
        Value::Bytea(b) => bytes(12, b, out),
        Value::Json(s) => bytes(15, s.as_bytes(), out),
        Value::Stored(s) => bytes(17, s.as_bytes(), out),
        Value::Jsonb(j) => {
            out.push(16);
            out.extend_from_slice(&(j.encoded_len() as u32).to_le_bytes());
            j.encode(out);
        }
        Value::Numeric(n) => {
            out.push(13);
            out.extend_from_slice(&(n.encoded_len() as u32).to_le_bytes());
            n.encode(out);
        }
        Value::Array(a) => {
            out.extend_from_slice(&[14, u8::from(a.vector)]);
            out.extend_from_slice(&a.lower.to_le_bytes());
            out.extend_from_slice(&(a.items.len() as u32).to_le_bytes());
            a.items.iter().for_each(|v| encode(v, out));
        }
    }
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, rest) = buf.split_at_checked(n).ok_or(TypeError::Truncated)?;
    *buf = rest;
    Ok(head)
}

fn take_array<const N: usize>(buf: &mut &[u8]) -> Result<[u8; N]> {
    let mut a = [0; N];
    a.copy_from_slice(take(buf, N)?);
    Ok(a)
}

/// Reads a value that [`encode`] wrote, and moves `buf` behind it.
fn decode(buf: &mut &[u8]) -> Result<Value> {
    let [tag] = take_array(buf)?;
    let bytes = |buf: &mut &[u8]| -> Result<Vec<u8>> {
        let len = u32::from_le_bytes(take_array(buf)?);
        Ok(take(buf, len as usize)?.to_vec())
    };
    let text = |buf: &mut &[u8]| -> Result<String> {
        Ok(String::from_utf8(bytes(buf)?).map_err(|_| TypeError::InvalidUtf8)?)
    };
    Ok(match tag {
        0 => Value::Null,
        1 => Value::Int2(i16::from_le_bytes(take_array(buf)?)),
        2 => Value::Int4(i32::from_le_bytes(take_array(buf)?)),
        3 => Value::Int8(i64::from_le_bytes(take_array(buf)?)),
        4 => Value::Bool(take_array::<1>(buf)? != [0]),
        5 => Value::Float8(f64::from_bits(u64::from_le_bytes(take_array(buf)?))),
        6 => Value::Date(i32::from_le_bytes(take_array(buf)?)),
        7 => Value::Timestamp(i64::from_le_bytes(take_array(buf)?)),
        8 => Value::TimestampTz(i64::from_le_bytes(take_array(buf)?)),
        9 => Value::Uuid(take_array(buf)?),
        10 => Value::Text(text(buf)?),
        11 => Value::Bpchar(text(buf)?),
        12 => Value::Bytea(bytes(buf)?),
        13 => {
            let len = u32::from_le_bytes(take_array(buf)?);
            let n = Numeric::decode(take(buf, len as usize)?).map_err(TypeError::from)?;
            Value::Numeric(n)
        }
        15 => Value::Json(text(buf)?),
        17 => Value::Stored(Stored::decode(&bytes(buf)?)?),
        16 => {
            let len = u32::from_le_bytes(take_array(buf)?);
            Value::Jsonb(Box::new(Json::decode(take(buf, len as usize)?)?))
        }
        14 => {
            let vector = take_array::<1>(buf)? != [0];
            let lower = i32::from_le_bytes(take_array(buf)?);
            let n = u32::from_le_bytes(take_array(buf)?);
            let items = (0..n).map(|_| decode(buf)).collect::<Result<_>>()?;
            Value::Array(Box::new(Array {
                lower,
                vector,
                items,
            }))
        }
        _ => return Err(TypeError::Corrupt("temporary row").into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn memory(work_mem: usize) -> Memory {
        Memory::new(Limits {
            work_mem,
            ..Limits::default()
        })
    }

    fn row(i: i64, len: usize) -> Row {
        vec![Value::Int8(i), Value::Text("x".repeat(len)), Value::Null]
    }

    fn blocks(m: &Memory) -> (usize, usize) {
        let s = m.statement.space.lock();
        s.as_ref().map_or((0, 0), |s| {
            let b = s.blocks.lock();
            (b.end as usize, b.free.len())
        })
    }

    #[test]
    fn accounts_share_the_statement_s_memory() {
        if always_full() {
            return;
        }
        let m = memory(1 << 20);
        let (mut a, mut b) = (m.account(), m.account());
        a.grow(1 << 20).unwrap();
        assert!(!a.full());
        a.grow(STEP).unwrap();
        assert!(a.full());
        // One that comes late gets its share all the same.
        b.grow((1 << 17) - 1).unwrap();
        assert!(!b.full());
        b.grow(1).unwrap();
        assert!(b.full());
        a.clear();
        assert!(!b.full());
        drop((a, b));
        assert_eq!(m.statement.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_statement_has_a_limit() {
        let m = Memory::new(Limits {
            statement: 1 << 20,
            ..Limits::default()
        });
        let mut a = m.account();
        a.grow(1 << 20).unwrap();
        let e = a.grow(STEP).unwrap_err();
        assert_eq!(e.code, code::OUT_OF_MEMORY);
        assert!(e.message.contains("(1024kB)"), "{e}");
    }

    #[test]
    fn nodes_know_what_they_used() {
        let node = Arc::new(NodeUse::default());
        let m = memory(1 << 20).at(Some(node.clone()));
        let mut a = m.account();
        a.grow(100_000).unwrap();
        a.clear();
        a.grow(100).unwrap();
        drop(a);
        assert_eq!(node.get(), (100_000, 0));
        let mut t = m.tape();
        t.push(&row(1, BLOCK), &[]).unwrap();
        assert_eq!(node.get(), (100_000, BLOCK as u64));
    }

    #[test]
    fn stores_keep_the_order_and_reuse_blocks() {
        let m = memory(MIN_WORK_MEM);
        for _ in 0..3 {
            let mut s = RowStore::indexed(&m);
            for i in 0..2000 {
                // Some longer than a block.
                let len = if i % 500 == 3 { 3 * BLOCK } else { i % 700 };
                s.push(row(i as i64, len)).unwrap();
            }
            assert!(s.tape.is_some() && !s.rows.is_empty());
            let mut at = RowCursor::default();
            for _ in 0..2 {
                for i in 0..2000 {
                    let r = s.next(&mut at).unwrap().unwrap();
                    assert_eq!(r[0], Value::Int8(i));
                }
                assert!(s.next(&mut at).unwrap().is_none());
                at.rewind();
            }
            for i in [1999, 0, 1000, 1001, 503, 1998] {
                let r = s.get(i, &mut at).unwrap().unwrap();
                assert_eq!(r[0], Value::Int8(i as i64));
            }
            assert!(s.get(2000, &mut at).unwrap().is_none());
            let mut rows = s.into_rows();
            for i in 0..2000 {
                assert_eq!(rows.len(), 2000 - i);
                assert_eq!(rows.next_row().unwrap().unwrap()[0], Value::Int8(i as i64));
            }
            assert!(rows.next_row().unwrap().is_none());
        }
        // Each round used the blocks of the one before.
        let (end, free) = blocks(&m);
        assert!(end > 0 && end < 60, "{end}");
        assert_eq!(free, end);
        assert_eq!(m.statement.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn readers_give_blocks_back_as_they_go() {
        let m = memory(MIN_WORK_MEM);
        let mut t = m.tape();
        for i in 0..1000 {
            t.push(&row(i, 1000), &[Value::Bool(true)]).unwrap();
        }
        let end = blocks(&m).0;
        let mut r = t.into_reader();
        let mut row = Row::new();
        for _ in 0..500 {
            assert!(r.next_into(&mut row).unwrap());
        }
        assert_eq!(row[3], Value::Bool(true));
        let free = blocks(&m).1;
        assert!((end / 3..end).contains(&free), "{free} of {end}");
        drop(r);
        assert_eq!(blocks(&m), (end, end));
    }

    #[test]
    fn the_file_has_a_limit_and_no_name() {
        let dir = tempfile::tempdir().unwrap();
        let m = Memory::new(Limits {
            temp_file: Some(2 * BLOCK as u64),
            directory: dir.path().to_owned(),
            ..Limits::default()
        });
        let mut t = m.tape();
        t.push(&row(0, 2 * BLOCK), &[]).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let e = t.push(&row(0, BLOCK), &[]).unwrap_err();
        assert_eq!(e.code, code::CONFIGURATION_LIMIT_EXCEEDED);
        let m = Memory::new(Limits {
            directory: dir.path().join("missing"),
            ..Limits::default()
        });
        let e = m.tape().push(&row(0, BLOCK), &[]).unwrap_err();
        assert_eq!(e.code, code::IO_ERROR);
    }

    #[test]
    fn partitions_differ_by_level() {
        let m = memory(MIN_WORK_MEM);
        let part = |level| {
            let mut p = Partitions::new(&m, level);
            for i in 0..1000i64 {
                p.push(&i.to_le_bytes(), &[Value::Int8(i)]).unwrap();
            }
            let sets: Vec<Vec<Row>> = (p.into_parts())
                .map(|(t, next)| {
                    assert_eq!(next, level + 1);
                    let mut r = t.into_reader();
                    let mut out = Vec::new();
                    let mut row = Row::new();
                    while r.next_into(&mut row).unwrap() {
                        out.push(row.clone());
                    }
                    out
                })
                .collect();
            assert_eq!(sets.iter().map(Vec::len).sum::<usize>(), 1000);
            assert!(sets.iter().all(|s| s.len() < 300));
            sets
        };
        assert_eq!(part(0), part(0));
        assert_ne!(part(0), part(1));
    }

    fn value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<i16>().prop_map(Value::Int2),
            any::<i32>().prop_map(Value::Int4),
            any::<i64>().prop_map(Value::Int8),
            any::<bool>().prop_map(Value::Bool),
            (-1e9..1e9f64).prop_map(Value::Float8),
            any::<i32>().prop_map(Value::Date),
            any::<i64>().prop_map(Value::Timestamp),
            any::<i64>().prop_map(Value::TimestampTz),
            any::<[u8; 16]>().prop_map(Value::Uuid),
            "[a-c]{0,3}".prop_map(Value::Json),
            crate::types::json::tests::any_json().prop_map(|j| Value::Jsonb(Box::new(j))),
            ".{0,40}".prop_map(Value::Text),
            ".{0,9}".prop_map(Value::Bpchar),
            prop::collection::vec(any::<u8>(), 0..50).prop_map(Value::Bytea),
            "-?[0-9]{1,30}\\.[0-9]{0,20}".prop_map(|s| Value::Numeric(Numeric::parse(&s).unwrap())),
        ];
        let items = prop::collection::vec(leaf.clone(), 0..5);
        prop_oneof![
            9 => leaf,
            1 => (any::<i32>(), any::<bool>(), items).prop_map(|(lower, vector, items)| {
                Value::Array(Box::new(Array { lower, vector, items }))
            }),
        ]
    }

    proptest! {
        #[test]
        fn values_come_back(rows in prop::collection::vec(prop::collection::vec(value(), 0..6), 0..20)) {
            let mut t = memory(MIN_WORK_MEM).tape();
            for r in &rows {
                t.push(r, &[]).unwrap();
            }
            let mut r = t.into_reader();
            let mut row = Row::new();
            for want in &rows {
                prop_assert!(r.next_into(&mut row).unwrap());
                // Also the scale of a numeric, which == does not see.
                prop_assert_eq!(format!("{row:?}"), format!("{want:?}"));
            }
            prop_assert!(!r.next_into(&mut row).unwrap());
        }
    }
}
