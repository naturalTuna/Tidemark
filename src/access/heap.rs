//! Heap file: unordered tuples in slotted pages, accessed through the
//! buffer pool.
//!
//! Inserts go to a cached target block (the last block that had room) and
//! extend the relation when it is full. There is no free space map yet, so
//! space freed by vacuum in earlier blocks is not reused until one is added.
//! All-zero pages (extended but never initialized, e.g. after a crash) are
//! initialized on first insert, like PostgreSQL's `PageIsNew` handling.
//!
//! This step has no visibility checks or row locks: concurrent delete or
//! update of the same tuple is prevented by the transaction layer later.
//! Here, deleting or updating a tuple whose xmax is already set is an error.
//!
//! # HOT
//!
//! An update that changes no index key and fits on the old version's page
//! writes a heap-only tuple (PostgreSQL's HOT): no index entries; the old
//! version is marked HOT-updated and its ctid continues the chain. Index
//! entries point at the chain's root; readers walk the chain from there
//! ([`HeapFile::fetch_visible`]). Pruning removes dead chain prefixes,
//! leaving the root as a redirect, and frees heap-only slots at once.
//!
//! # WAL
//!
//! When the pool has a WAL, every change is logged while the page lock is
//! held, and the page LSN is set to the record's end (a failure there aborts
//! the process: the page is already modified). Each block reference carries
//! everything needed to redo that page alone ([`redo`]), so pages can be
//! replayed independently. An update that moves to another page locks both
//! pages in block order and logs one record, so it is atomic after a crash.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::tuple::infomask;
use super::tuple::{self, MAX_TUPLE_SIZE, Tid, TupleError, TupleHeader};
use super::visibility::{Me, satisfies_mvcc};
use crate::buffer::{BufferError, BufferPool, BufferTag, PageMut, ReadAhead};
use crate::storage::StorageError;
use crate::storage::backend::RelFileId;
use crate::storage::page::{self, BlockNumber, PageKind, is_new_page, page_flags};
use crate::storage::slotted::{SlotId, SlottedPage};
use crate::txn::{
    CommandId, Isolation, Snapshot, Transaction, TransactionError, TransactionManager, TxnError,
    UndoEntry, UndoKind, Xid, XidStatus,
};
use crate::wal::log_and_stamp;
use crate::wal::record::{BlockRef, Record, RmgrId};

/// Marker for "no target block yet".
const NO_TARGET: u32 = u32::MAX;

/// Marker for "target not looked up yet": the relation size is read on
/// the first insert, so opening a heap for reads, index fetches or an
/// update that stays on its page costs no file size lookup. (A last
/// block numbered `u32::MAX - 1` only makes every insert look it up.)
const UNKNOWN_TARGET: u32 = u32::MAX - 1;

/// A page with this many line pointers is not pruned on the way. A pruned
/// version that index entries point at (not a heap-only one) leaves a DEAD
/// line pointer until vacuum, so a page holding one row often updated
/// without HOT (index keys changing) would fill up with them, and each
/// update would then prune again for the space of one version. Past this
/// many (a eighth of the page) the update moves to another page instead.
const PRUNE_MAX_SLOTS: u16 =
    (crate::storage::page::PAGE_SIZE / (8 * crate::storage::slotted::LINE_POINTER_SIZE)) as u16;

/// `info` values of heap WAL records.
pub mod info {
    /// Block 0: `slot u16 | tuple`.
    pub const INSERT: u8 = 0;
    /// Block 0: `slot u16 | xmax u64 | cmax u32`.
    pub const DELETE: u8 = 1;
    /// Block 0 (old): `slot u16 | xmax u64 | cmax u32 | new blk u32 | new
    /// slot u16`; block 1 (new): `slot u16 | tuple`.
    pub const UPDATE: u8 = 2;
    /// Block 0: `old slot u16 | xmax u64 | cmax u32 | new slot u16 | tuple`.
    pub const UPDATE_SAME: u8 = 3;
    /// Block 0: `nredirect u16 | ndead u16 | (slot u16, target u16) *
    /// nredirect | dead slot u16 * ndead | unused slot u16 ...`; the page
    /// is compacted. Main data: the conflict xid ([`super::prune_conflict_xid`]).
    pub const PRUNE: u8 = 4;
    /// Block 0: DEAD slots made unused (u16 each); the page is compacted.
    pub const VACUUM: u8 = 5;
    /// A HOT update: the layout of `UPDATE_SAME`; the new version is a
    /// heap-only tuple and the old one is marked HOT-updated.
    pub const HOT_UPDATE: u8 = 6;
    /// A rollback to a savepoint (DESIGN r37). Block 0: `(slot u16, action
    /// u8) ...`, action [`super::UNDO_KILL`] or [`super::UNDO_REVIVE`].
    pub const UNDO: u8 = 7;
}

/// UNDO action: the transaction inserted the version; it never becomes
/// visible ([`tuple::kill_inserter`]).
pub const UNDO_KILL: u8 = 0;
/// UNDO action: the transaction deleted or updated the version; that is
/// taken back ([`tuple::clear_deleter`]).
pub const UNDO_REVIVE: u8 = 1;

/// Errors from heap operations.
#[derive(Debug, thiserror::Error)]
pub enum HeapError {
    #[error(transparent)]
    Buffer(#[from] BufferError),

    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error(transparent)]
    Tuple(#[from] TupleError),

    #[error("tuple ({}, {}) not found", tid.blk.0, tid.slot.0)]
    TupleNotFound { tid: Tid },

    #[error("tuple ({}, {}) already deleted or updated by xid {}", tid.blk.0, tid.slot.0, xmax.0)]
    AlreadyDeleted { tid: Tid, xmax: Xid },

    #[error("heap redo failed: {0}")]
    Redo(&'static str),

    #[error(transparent)]
    Transaction(#[from] TransactionError),

    #[error(transparent)]
    Txn(#[from] TxnError),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, HeapError>;

/// Copies of tuples, one behind the other in memory that is used again for
/// the next lot: a scan allocates nothing per row.
#[derive(Debug, Default)]
pub struct PageRows {
    data: Vec<u8>,
    /// Each tuple's TID and its end in `data`.
    rows: Vec<(Tid, usize)>,
}

impl PageRows {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<(Tid, &[u8])> {
        let &(tid, end) = self.rows.get(i)?;
        let start = match i {
            0 => 0,
            _ => self.rows[i - 1].1,
        };
        Some((tid, &self.data[start..end]))
    }

    pub fn clear(&mut self) {
        self.data.clear();
        self.rows.clear();
    }

    fn push(&mut self, tid: Tid, tuple: &[u8]) {
        self.data.extend_from_slice(tuple);
        self.rows.push((tid, self.data.len()));
    }
}

/// A heap relation.
#[derive(Debug)]
pub struct HeapFile {
    rel: RelFileId,
    pool: Arc<BufferPool>,
    target: AtomicU32,
}

impl HeapFile {
    /// Opens an existing relation file.
    pub fn open(rel: RelFileId, pool: Arc<BufferPool>) -> Result<Self> {
        Ok(Self {
            rel,
            pool,
            target: AtomicU32::new(UNKNOWN_TARGET),
        })
    }

    /// The cached target block, looked up on first use: the last block,
    /// or [`NO_TARGET`] for an empty relation.
    fn target(&self) -> Result<u32> {
        let cur = self.target.load(Ordering::Relaxed);
        if cur != UNKNOWN_TARGET {
            return Ok(cur);
        }
        let n = self.pool.nblocks(self.rel)?;
        let last = if n == 0 { NO_TARGET } else { n - 1 };
        // A concurrent insert may have set it meanwhile: keep the higher
        // block (NO_TARGET only if nothing was set).
        let _ = self.target.compare_exchange(
            UNKNOWN_TARGET,
            last,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        if last != NO_TARGET {
            self.advance_target(BlockNumber(last));
        }
        Ok(self.target.load(Ordering::Relaxed))
    }

    pub fn rel(&self) -> RelFileId {
        self.rel
    }

    /// Inserts a formed tuple and sets its ctid to its own location.
    pub fn insert(&self, tuple: &[u8]) -> Result<Tid> {
        self.insert_expecting(tuple, 0)
    }

    /// [`HeapFile::insert`] when `more` bytes of tuples are to follow: if
    /// the file has to grow, it grows for them as well, with one write (each
    /// costs about the same whatever its size). What the caller does not
    /// use is free space like any other.
    fn insert_expecting(&self, tuple: &[u8], more: usize) -> Result<Tid> {
        check_size(tuple)?;
        let target = self.target()?;
        if target != NO_TARGET {
            let pin = self.pool.fetch(self.tag(BlockNumber(target)))?;
            let mut page = pin.write();
            if let Some(p) = place(&mut page, BlockNumber(target), tuple)? {
                self.log_insert(&mut page, &p);
                return Ok(p.tid);
            }
        }
        // Then a block vacuum freed space in.
        let need = tuple
            .len()
            .next_multiple_of(crate::storage::slotted::ITEM_ALIGN)
            + crate::storage::slotted::LINE_POINTER_SIZE;
        for _ in 0..4 {
            let Some(blk) = self.pool.fsm().find(self.rel, need) else {
                break;
            };
            let blk = BlockNumber(blk);
            let pin = self.pool.fetch(self.tag(blk))?;
            let mut page = pin.write();
            let placed = place(&mut page, blk, tuple)?;
            if let Some(p) = &placed {
                self.log_insert(&mut page, p);
            }
            self.pool
                .fsm()
                .record(self.rel, blk.0, free_for_insert(&page)?);
            if let Some(p) = placed {
                return Ok(p.tid);
            }
        }
        // Otherwise append a block. Concurrent inserters may each extend;
        // that only costs a little space.
        const MOST: usize = 64;
        let pages = 1 + (more / crate::storage::slotted::MAX_ITEM_SIZE).min(MOST - 1);
        let (blk, count, pin) = self.pool.extend_by(self.rel, pages as u32)?;
        let mut page = pin.write();
        for i in 1..count {
            let free = crate::storage::slotted::MAX_ITEM_SIZE;
            self.pool.fsm().record(self.rel, blk.0 + i, free);
        }
        let p = place(&mut page, blk, tuple)?.ok_or(too_large(tuple))?;
        self.log_insert(&mut page, &p);
        self.advance_target(blk);
        Ok(p.tid)
    }

    /// [`HeapFile::insert`] of a tuple formed with `txn`'s xid and command
    /// id, noted for a rollback to a savepoint.
    pub fn insert_for(&self, tuple: &[u8], txn: &mut Transaction) -> Result<Tid> {
        self.insert_for_expecting(tuple, 0, txn)
    }

    /// [`HeapFile::insert_for`] when `more` bytes of tuples are to follow.
    pub fn insert_for_expecting(
        &self,
        tuple: &[u8],
        more: usize,
        txn: &mut Transaction,
    ) -> Result<Tid> {
        let tid = self.insert_expecting(tuple, more)?;
        txn.record_undo(self.undo_entry(tid, UndoKind::Inserted));
        Ok(tid)
    }

    /// Takes back the version [`HeapFile::insert_for`] has just inserted,
    /// before anything else changed: it was never there for anyone
    /// (PostgreSQL's heap_abort_speculative).
    pub fn undo_insert(&self, tid: Tid, txn: &mut Transaction) -> Result<()> {
        let xid = txn.write_xid()?;
        self.undo(tid.blk, xid, &[(tid.slot, UNDO_KILL)])?;
        txn.forget_undo(&self.undo_entry(tid, UndoKind::Inserted));
        Ok(())
    }

    fn undo_entry(&self, tid: Tid, kind: UndoKind) -> UndoEntry {
        UndoEntry {
            rel: self.rel,
            blk: tid.blk,
            slot: tid.slot,
            kind,
        }
    }

    /// Undoes this transaction's changes to versions on page `blk` for a
    /// rollback to a savepoint: each slot's action is [`UNDO_KILL`] or
    /// [`UNDO_REVIVE`]. Logged as one UNDO record of `xid`.
    pub fn undo(&self, blk: BlockNumber, xid: Xid, actions: &[(SlotId, u8)]) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        let mut data = Vec::with_capacity(actions.len() * 3);
        for &(slot, action) in actions {
            data.extend_from_slice(&slot.0.to_le_bytes());
            data.push(action);
        }
        let pin = self.pool.fetch(self.tag(blk))?;
        let mut page = pin.write();
        apply_undo(&mut page, blk, &data)?;
        page.mark_dirty();
        let mut b = BlockRef::new(self.rel, blk);
        b.data = data;
        let mut rec = Record::new(RmgrId::Heap, info::UNDO);
        rec.xid = xid;
        self.log1(rec, b, &mut page);
        Ok(())
    }

    /// Copies the tuple at `tid`, or `None` if the slot holds no tuple.
    pub fn fetch(&self, tid: Tid) -> Result<Option<Vec<u8>>> {
        let pin = self.pool.fetch(self.tag(tid.blk))?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(None);
        }
        let p = SlottedPage::open(&page[..])?;
        Ok(p.get_item(tid.slot).map(<[u8]>::to_vec))
    }

    /// Marks the tuple deleted by `xmax` (no visibility checks; an existing
    /// xmax is an error). See [`HeapFile::delete_mvcc`] for transactions.
    pub fn delete(&self, tid: Tid, xmax: Xid, cmax: CommandId) -> Result<()> {
        match self.delete_checked(tid, xmax, cmax, &|page| {
            check_updatable(page, tid).map(|()| None)
        })? {
            TmResult::Ok(_) => Ok(()),
            _ => Err(HeapError::Redo("unexpected update result")),
        }
    }

    /// Deletes the tuple at `tid` for `txn` if it may (PostgreSQL's
    /// heap_delete with HeapTupleSatisfiesUpdate). Does not wait; see
    /// [`HeapFile::delete_waiting`].
    pub fn delete_mvcc(&self, tid: Tid, txn: &mut Transaction) -> Result<TmResult> {
        self.delete_unlocked(tid, txn, true)?
            .ok_or(HeapError::Redo("row lock checked twice"))
    }

    /// [`HeapFile::delete_mvcc`], but `None` (and nothing changed) if SELECT
    /// FOR UPDATE may have locked the row and the caller does not hold its
    /// key lock (`holds_key`).
    pub fn delete_unlocked(
        &self,
        tid: Tid,
        txn: &mut Transaction,
        holds_key: bool,
    ) -> Result<Option<TmResult>> {
        let xid = txn.write_xid()?;
        let cid = txn.command_id();
        let tm = txn.tm();
        let blocked = Cell::new(false);
        let r = self.delete_checked(tid, xid, cid, &|page| match satisfies_update(
            page, tid, xid, cid, tm,
        )? {
            None if !holds_key && txn.rows_may_be_locked() && !inserted_by(page, tid, xid)? => {
                blocked.set(true);
                Ok(Some(TmResult::Invisible))
            }
            r => Ok(r),
        })?;
        if blocked.get() {
            return Ok(None);
        }
        if let TmResult::Ok(_) = r {
            txn.record_undo(self.undo_entry(tid, UndoKind::Deleted));
        }
        Ok(Some(r))
    }

    fn delete_checked(
        &self,
        tid: Tid,
        xmax: Xid,
        cmax: CommandId,
        check: &dyn Fn(&[u8]) -> Result<Option<TmResult>>,
    ) -> Result<TmResult> {
        let pin = self.pool.fetch(self.tag(tid.blk))?;
        let mut page = pin.write();
        if let Some(r) = check(&page)? {
            return Ok(r);
        }
        stamp_xmax(&mut page, tid, xmax, cmax, None, false)?;
        let mut b = BlockRef::new(self.rel, tid.blk);
        b.data = xmax_data(tid.slot, xmax, cmax);
        let mut rec = Record::new(RmgrId::Heap, info::DELETE);
        rec.xid = xmax;
        self.log1(rec, b, &mut page);
        Ok(TmResult::Ok(tid))
    }

    /// Inserts `new_tuple` as the next version of `tid`, marking the old one
    /// deleted by `xid` with its ctid pointing at the new version (no
    /// visibility checks; an existing xmax is an error). See
    /// [`HeapFile::update_mvcc`] for transactions.
    pub fn update(&self, tid: Tid, new_tuple: &[u8], xid: Xid, cid: CommandId) -> Result<Tid> {
        match self.update_checked(tid, new_tuple, xid, cid, None, false, &|page| {
            check_updatable(page, tid).map(|()| None)
        })? {
            TmResult::Ok(t) => Ok(t),
            _ => Err(HeapError::Redo("unexpected update result")),
        }
    }

    /// Updates the tuple at `tid` for `txn` if it may. `new_tuple` must be
    /// formed with `txn`'s xid and command id. With `hot` (no index key
    /// changes), a new version that lands on the old one's page is a
    /// heap-only tuple of its HOT chain: then the caller adds no index
    /// entries. So the update is HOT exactly when `hot` is given and the
    /// new TID is on `tid`'s page. Does not wait; see
    /// [`HeapFile::update_waiting`].
    pub fn update_mvcc(
        &self,
        tid: Tid,
        new_tuple: &[u8],
        txn: &mut Transaction,
        hot: bool,
    ) -> Result<TmResult> {
        self.update_unlocked(tid, new_tuple, txn, hot, true)?
            .ok_or(HeapError::Redo("row lock checked twice"))
    }

    /// [`HeapFile::update_mvcc`] with the row lock check of
    /// [`HeapFile::delete_unlocked`].
    pub fn update_unlocked(
        &self,
        tid: Tid,
        new_tuple: &[u8],
        txn: &mut Transaction,
        hot: bool,
        holds_key: bool,
    ) -> Result<Option<TmResult>> {
        let xid = txn.write_xid()?;
        let cid = txn.command_id();
        let tm = txn.tm();
        let blocked = Cell::new(false);
        let r = self.update_checked(tid, new_tuple, xid, cid, Some(tm), hot, &|page| {
            match satisfies_update(page, tid, xid, cid, tm)? {
                None if !holds_key && txn.rows_may_be_locked() && !inserted_by(page, tid, xid)? => {
                    blocked.set(true);
                    Ok(Some(TmResult::Invisible))
                }
                r => Ok(r),
            }
        })?;
        if blocked.get() {
            return Ok(None);
        }
        if let TmResult::Ok(new) = r {
            txn.record_undo(self.undo_entry(tid, UndoKind::Deleted));
            txn.record_undo(self.undo_entry(new, UndoKind::Inserted));
        }
        Ok(Some(r))
    }

    /// Whether the transaction `me` could update the version at `tid` now
    /// (`None`: it could), without changing it.
    pub fn row_state(
        &self,
        tid: Tid,
        me: &Me,
        tm: &dyn TransactionManager,
    ) -> Result<Option<TmResult>> {
        let pin = self.pool.fetch(self.tag(tid.blk))?;
        let page = pin.read();
        satisfies_update(&page, tid, me.xid.unwrap_or(Xid::INVALID), me.cid, tm)
    }

    /// The new version goes on the same page when it fits, if need be
    /// after pruning the page (with `prune`, the transaction manager that
    /// decides what is dead; see [`HeapFile::prune_if_full`]). Otherwise the
    /// old page and a target page are locked together in block order and
    /// both changes are logged in one record. `check` decides, under the
    /// old page's lock, whether the update may proceed. With `hot`, the
    /// same-page version is a heap-only tuple (see [`HeapFile::update_mvcc`]).
    #[allow(clippy::too_many_arguments)]
    fn update_checked(
        &self,
        tid: Tid,
        new_tuple: &[u8],
        xid: Xid,
        cid: CommandId,
        prune: Option<&dyn TransactionManager>,
        hot: bool,
        check: &dyn Fn(&[u8]) -> Result<Option<TmResult>>,
    ) -> Result<TmResult> {
        check_size(new_tuple)?;
        let old_pin = self.pool.fetch(self.tag(tid.blk))?;
        {
            let mut page = old_pin.write();
            if let Some(r) = check(&page)? {
                return Ok(r);
            }
            let heap_only;
            let same_page_tuple = if hot {
                let mut t = new_tuple.to_vec();
                tuple::set_flags(&mut t, infomask::HEAP_ONLY, true)?;
                heap_only = t;
                &heap_only[..]
            } else {
                new_tuple
            };
            let mut placed = place(&mut page, tid.blk, same_page_tuple)?;
            if placed.is_none()
                && let Some(tm) = prune
                && self.prune_if_full(tid.blk, &mut page, tm)?
            {
                placed = place(&mut page, tid.blk, same_page_tuple)?;
            }
            if let Some(p) = placed {
                stamp_xmax(&mut page, tid, xid, cid, Some(p.tid), hot)?;
                let mut b = BlockRef::new(self.rel, tid.blk);
                b.data = xmax_data(tid.slot, xid, cid);
                b.data.extend_from_slice(&p.tid.slot.0.to_le_bytes());
                b.data.extend_from_slice(&p.stored);
                let kind = if hot {
                    info::HOT_UPDATE
                } else {
                    info::UPDATE_SAME
                };
                let mut rec = Record::new(RmgrId::Heap, kind);
                rec.xid = xid;
                self.log1(rec, b, &mut page);
                return Ok(TmResult::Ok(p.tid));
            }
        }

        // Try the cached target block first, then a fresh block.
        let target = self.target()?;
        if target != NO_TARGET && target != tid.blk.0 {
            let tblk = BlockNumber(target);
            let tpin = self.pool.fetch(self.tag(tblk))?;
            let (mut old, mut new) = lock_pair(&old_pin, tid.blk, &tpin, tblk);
            match self.update_across(&mut old, &mut new, tid, tblk, new_tuple, xid, cid, check)? {
                Across::Done(r) => return Ok(r),
                Across::Full => {}
            }
        }
        let (nblk, npin) = self.pool.extend(self.rel)?;
        // A fresh block is always above the old one: lock old first.
        let mut old = old_pin.write();
        let mut new = npin.write();
        let r =
            match self.update_across(&mut old, &mut new, tid, nblk, new_tuple, xid, cid, check)? {
                Across::Done(r) => r,
                Across::Full => return Err(too_large(new_tuple)),
            };
        self.advance_target(nblk);
        Ok(r)
    }

    /// Update with both pages locked (re-checking the old version, which
    /// may have changed while it was unlocked).
    #[allow(clippy::too_many_arguments)]
    fn update_across(
        &self,
        old: &mut PageMut<'_>,
        new: &mut PageMut<'_>,
        tid: Tid,
        nblk: BlockNumber,
        new_tuple: &[u8],
        xid: Xid,
        cid: CommandId,
        check: &dyn Fn(&[u8]) -> Result<Option<TmResult>>,
    ) -> Result<Across> {
        if let Some(r) = check(old)? {
            return Ok(Across::Done(r));
        }
        let Some(p) = place(new, nblk, new_tuple)? else {
            return Ok(Across::Full);
        };
        stamp_xmax(old, tid, xid, cid, Some(p.tid), false)?;
        let mut ob = BlockRef::new(self.rel, tid.blk);
        ob.data = xmax_data(tid.slot, xid, cid);
        ob.data.extend_from_slice(&nblk.0.to_le_bytes());
        ob.data.extend_from_slice(&p.tid.slot.0.to_le_bytes());
        let nb = insert_block(self.rel, &p);
        let mut rec = Record::new(RmgrId::Heap, info::UPDATE);
        rec.xid = xid;
        rec.blocks = vec![ob, nb];
        self.log(rec, &mut [&mut old[..], &mut new[..]]);
        Ok(Across::Done(TmResult::Ok(p.tid)))
    }

    /// [`HeapFile::delete_mvcc`] with the waiting and isolation rules: waits
    /// for a transaction modifying the row and retries. A row changed by a
    /// transaction that committed after `txn`'s snapshot is a serialization
    /// failure under Snapshot Isolation; under Read Committed the result is
    /// returned so the caller can re-check the newest version.
    pub fn delete_waiting(&self, tid: Tid, txn: &mut Transaction) -> Result<TmResult> {
        loop {
            let r = self.delete_mvcc(tid, txn)?;
            if let Some(r) = resolve(r, txn)? {
                return Ok(r);
            }
        }
    }

    /// [`HeapFile::update_mvcc`] with the waiting and isolation rules of
    /// [`HeapFile::delete_waiting`].
    pub fn update_waiting(
        &self,
        tid: Tid,
        new_tuple: &[u8],
        txn: &mut Transaction,
        hot: bool,
    ) -> Result<TmResult> {
        loop {
            let r = self.update_mvcc(tid, new_tuple, txn, hot)?;
            if let Some(r) = resolve(r, txn)? {
                return Ok(r);
            }
        }
    }

    /// For a unique index check: the state of the row whose index entry
    /// points at `tid`, regardless of any snapshot (PostgreSQL's dirty
    /// snapshot). Every version of its HOT chain for which `matches` holds
    /// (it has the key being inserted; an index built over a HOT chain
    /// points at its root under each key the chain had) is looked at: one
    /// inserted or deleted by an unfinished transaction other than `me`
    /// means wait; a committed one that is not deleted (or one `me`
    /// inserted) is live.
    pub fn unique_check(
        &self,
        tid: Tid,
        me: Option<Xid>,
        tm: &dyn TransactionManager,
        matches: &dyn Fn(&[u8]) -> bool,
    ) -> Result<crate::access::btree::UniqueCheck> {
        Ok(self
            .unique_match(tid, me, tm, matches)?
            .map_or(crate::access::btree::UniqueCheck::Ignore, |(c, ..)| c))
    }

    /// As [`HeapFile::unique_check`], with the version found; `None` if
    /// none counts (or all are pruned).
    pub fn unique_match(
        &self,
        tid: Tid,
        me: Option<Xid>,
        tm: &dyn TransactionManager,
        matches: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Option<(crate::access::btree::UniqueCheck, Tid, Vec<u8>)>> {
        let mut found = None;
        self.visit_chain(tid, |at, t| -> Result<bool> {
            if matches(t) {
                match unique_state(&TupleHeader::decode(t)?, me, tm)? {
                    crate::access::btree::UniqueCheck::Ignore => {}
                    other => found = Some((other, at, t.to_vec())),
                }
            }
            Ok(found.is_none())
        })?;
        Ok(found)
    }

    /// Every version of the HOT chain that starts at `tid` (through a
    /// redirect), oldest first. Empty if `tid` holds nothing.
    pub fn chain(&self, tid: Tid) -> Result<Vec<(Tid, Vec<u8>)>> {
        let mut out = Vec::new();
        self.visit_chain(tid, |tid, t| -> Result<bool> {
            out.push((tid, t.to_vec()));
            Ok(true)
        })?;
        Ok(out)
    }

    /// Calls `visit` for the versions [`HeapFile::chain`] returns, until it
    /// returns false, holding the page latch.
    ///
    /// Whether a version counts *now* (not in a snapshot) must be decided
    /// in here: a header copied while its transaction ran says nothing once
    /// that transaction has committed, for it may have undone the change in
    /// between (ROLLBACK TO SAVEPOINT). Under the latch, a transaction seen
    /// as committed has done its undoing before we read the header.
    pub fn visit_chain<E: From<HeapError>>(
        &self,
        tid: Tid,
        mut visit: impl FnMut(Tid, &[u8]) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        let pin = self
            .pool
            .fetch(self.tag(tid.blk))
            .map_err(HeapError::from)?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(());
        }
        let p = SlottedPage::open(&page[..]).map_err(HeapError::from)?;
        for slot in chain_slots(&p, tid.blk, tid.slot)? {
            if let Some(t) = p.get_item(slot)
                && !visit(Tid { blk: tid.blk, slot }, t)?
            {
                break;
            }
        }
        Ok(())
    }

    /// Copies the version of the HOT chain at `tid` visible to `snap`, with
    /// its own TID (an index entry points at the chain's root).
    pub fn fetch_visible(
        &self,
        tid: Tid,
        snap: &Snapshot,
        me: &Me,
        tm: &dyn TransactionManager,
    ) -> Result<Option<(Tid, Vec<u8>)>> {
        let mut out = PageRows::default();
        self.fetch_visible_into(tid.blk, [tid.slot], snap, me, tm, &mut out, |_| {})?;
        Ok(out.get(0).map(|(tid, t)| (tid, t.to_vec())))
    }

    /// As [`HeapFile::fetch_visible`] for several chains on block `blk`,
    /// which is looked up and latched once: puts the versions in `out`, in
    /// place of what it held, and for each tells `found` the place of its
    /// chain in `roots`.
    #[allow(clippy::too_many_arguments)]
    pub fn fetch_visible_into(
        &self,
        blk: BlockNumber,
        roots: impl IntoIterator<Item = SlotId>,
        snap: &Snapshot,
        me: &Me,
        tm: &dyn TransactionManager,
        out: &mut PageRows,
        mut found: impl FnMut(usize),
    ) -> Result<()> {
        out.clear();
        let pin = self.pool.fetch(self.tag(blk))?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(());
        }
        let p = SlottedPage::open(&page[..])?;
        for (i, root) in roots.into_iter().enumerate() {
            walk_chain(&p, blk, root, |slot, h, t| {
                let visible = satisfies_mvcc(h, snap, me, tm)?.visible;
                if visible {
                    out.push(Tid { blk, slot }, t);
                    found(i);
                }
                Ok(!visible)
            })?;
        }
        Ok(())
    }

    /// Every version on block `blk` reachable from a HOT chain root, with
    /// that root's TID (for index builds: an entry points at the root).
    /// Heap-only tuples no chain reaches (left by aborted updates) are
    /// left out.
    pub fn page_chains(&self, blk: BlockNumber) -> Result<Vec<(Tid, Tid, Vec<u8>)>> {
        let pin = self.pool.fetch(self.tag(blk))?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(Vec::new());
        }
        let p = SlottedPage::open(&page[..])?;
        let mut out = Vec::new();
        for s in 0..p.slot_count() {
            let root = SlotId(s);
            let is_root = match p.get_item(root) {
                Some(t) => !TupleHeader::decode(t)?.is_heap_only(),
                None => p.redirect_target(root).is_some(),
            };
            if !is_root {
                continue;
            }
            for slot in chain_slots(&p, blk, root)? {
                if let Some(t) = p.get_item(slot) {
                    out.push((Tid { blk, slot: root }, Tid { blk, slot }, t.to_vec()));
                }
            }
        }
        Ok(out)
    }
}

/// A version's state for a unique index check (see
/// [`HeapFile::unique_check`]).
pub(crate) fn unique_state(
    h: &TupleHeader,
    me: Option<Xid>,
    tm: &dyn TransactionManager,
) -> Result<crate::access::btree::UniqueCheck> {
    use crate::access::btree::UniqueCheck;
    {
        let mask = h.infomask;
        if Some(h.xmin) != me {
            if mask & infomask::XMIN_INVALID != 0 {
                return Ok(UniqueCheck::Ignore);
            }
            if mask & infomask::XMIN_COMMITTED == 0 {
                match tm.status(h.xmin)? {
                    XidStatus::InProgress => return Ok(UniqueCheck::Wait(h.xmin)),
                    XidStatus::Aborted => return Ok(UniqueCheck::Ignore),
                    XidStatus::Committed => {}
                }
            }
        }
        if !h.xmax.is_valid() || mask & infomask::XMAX_INVALID != 0 {
            return Ok(UniqueCheck::Live);
        }
        if Some(h.xmax) == me {
            return Ok(UniqueCheck::Ignore);
        }
        let status = if mask & infomask::XMAX_COMMITTED != 0 {
            XidStatus::Committed
        } else {
            tm.status(h.xmax)?
        };
        Ok(match status {
            XidStatus::InProgress => UniqueCheck::Wait(h.xmax),
            XidStatus::Aborted => UniqueCheck::Live,
            XidStatus::Committed => UniqueCheck::Ignore,
        })
    }
}

/// The slots of the HOT chain starting at `start`, as [`walk_chain`].
fn chain_slots<B: AsRef<[u8]>>(
    p: &SlottedPage<B>,
    blk: BlockNumber,
    start: SlotId,
) -> Result<Vec<SlotId>> {
    let mut out = Vec::new();
    walk_chain(p, blk, start, |slot, _, _| {
        out.push(slot);
        Ok(true)
    })?;
    Ok(out)
}

/// Calls `visit` for each version of the HOT chain starting at `start` on
/// page `p` (block `blk`), oldest first, until it returns false: through a
/// redirect, then each heap-only version the previous one was HOT-updated
/// to, as long as its xmin is that updater (PostgreSQL's
/// heap_hot_search_buffer walk).
fn walk_chain<B: AsRef<[u8]>>(
    p: &SlottedPage<B>,
    blk: BlockNumber,
    start: SlotId,
    mut visit: impl FnMut(SlotId, &TupleHeader, &[u8]) -> Result<bool>,
) -> Result<()> {
    let mut cur = p.redirect_target(start).unwrap_or(start);
    let mut prev_xmax: Option<Xid> = None;
    let mut visited = 0;
    while let Some(t) = p.get_item(cur) {
        let h = TupleHeader::decode(t)?;
        if let Some(x) = prev_xmax
            && (!h.is_heap_only() || h.xmin != x)
        {
            break;
        }
        if visited >= p.slot_count() {
            return Err(HeapError::Redo("HOT chain loops"));
        }
        visited += 1;
        if !visit(cur, &h, t)? || !h.is_hot_updated() || h.ctid.blk != blk {
            break;
        }
        prev_xmax = Some(h.xmax);
        cur = h.ctid.slot;
    }
    Ok(())
}

impl HeapFile {
    /// Follows the update chain from `tid` to the newest version that is
    /// not deleted by a committed transaction (Read Committed re-check;
    /// PostgreSQL's EvalPlanQual fetch). `None` if the row was deleted.
    pub fn latest_version(&self, mut tid: Tid, tm: &dyn TransactionManager) -> Result<Option<Tid>> {
        loop {
            let h = {
                // Decided under the latch: see `visit_chain`.
                let pin = self.pool.fetch(self.tag(tid.blk))?;
                let page = pin.read();
                if is_new_page(&page) {
                    return Ok(None);
                }
                let p = SlottedPage::open(&page[..])?;
                let Some(t) = p.get_item(tid.slot) else {
                    return Ok(None);
                };
                let h = TupleHeader::decode(t)?;
                if !h.xmax.is_valid() || tm.status(h.xmax)? != XidStatus::Committed {
                    return Ok(Some(tid));
                }
                h
            };
            if h.ctid == tid {
                return Ok(None); // deleted
            }
            // The next version must be the one this updater inserted.
            match self.fetch(h.ctid)? {
                Some(n) if TupleHeader::decode(&n)?.xmin == h.xmax => tid = h.ctid,
                _ => return Ok(None),
            }
        }
    }

    /// Number of blocks in the heap now.
    pub fn nblocks(&self) -> Result<u32> {
        Ok(self.pool.nblocks(self.rel)?)
    }

    /// To be called by a pass over the blocks below `end`, in ascending
    /// order, before it looks at `blk` (see [`ReadAhead`]).
    pub fn read_ahead(&self, ahead: &mut ReadAhead, blk: u32, end: u32) {
        ahead.before(&self.pool, self.rel, blk, end);
    }

    /// Prunes block `blk`: tuples dead to everyone (by `horizon`) become
    /// DEAD line pointers and the page is compacted; slot numbers stay, so
    /// index entries still point at the dead slots until index vacuum.
    /// Returns every DEAD slot on the page (including ones left by an
    /// earlier, interrupted vacuum). Logged as one PRUNE record, which
    /// also names the newest transaction whose commit made one of them
    /// dead ([`prune_conflict_xid`]).
    pub fn prune_page(
        &self,
        blk: BlockNumber,
        horizon: Xid,
        tm: &dyn TransactionManager,
    ) -> Result<Prune> {
        let pin = self.pool.fetch(self.tag(blk))?;
        let mut page = pin.write();
        if is_new_page(&page) {
            return Ok(Prune::default());
        }
        let (mut out, _) = self.prune_locked(blk, &mut page, horizon, tm)?;
        let p = SlottedPage::open(&page[..])?;
        out.dead = (0..p.slot_count())
            .map(SlotId)
            .filter(|&s| {
                p.item_id(s)
                    .is_some_and(|id| id.state == crate::storage::slotted::ItemState::Dead)
            })
            .map(|slot| Tid { blk, slot })
            .collect();
        Ok(out)
    }

    /// Pruning on the way (PostgreSQL's heap_page_prune_opt): an update
    /// whose new version does not fit on its page prunes that page first,
    /// if a deletion or update has happened there since the last prune
    /// ([`page_flags::PRUNABLE`]), with the current horizon. The page stays
    /// locked, so the update then retries on it. Returns whether any space
    /// was freed. As with vacuum's prune, the removed versions keep DEAD
    /// line pointers until vacuum removes their index entries.
    fn prune_if_full(
        &self,
        blk: BlockNumber,
        page: &mut PageMut<'_>,
        tm: &dyn TransactionManager,
    ) -> Result<bool> {
        if page::flags(page) & page_flags::PRUNABLE == 0
            || SlottedPage::open(&page[..])?.slot_count() >= PRUNE_MAX_SLOTS
        {
            return Ok(false);
        }
        let (_, freed) = self.prune_locked(blk, page, tm.oldest_xmin(), tm)?;
        if freed {
            self.pool
                .fsm()
                .record(self.rel, blk.0, free_for_insert(page)?);
        }
        Ok(freed)
    }

    /// Prunes the locked, initialized page `blk` and logs a PRUNE record
    /// if a version was removed (then returning true). Clears
    /// [`page_flags::PRUNABLE`] when no version left can still become
    /// dead. `dead` of the result is left empty.
    ///
    /// HOT chains (PostgreSQL's heap_page_prune): along each chain from
    /// its root, the versions up to the last dead one are removed. A
    /// removed root becomes a redirect to the first version left, or DEAD
    /// if none is (index entries point at the root); removed heap-only
    /// versions become unused at once, as do dead heap-only versions no
    /// chain reaches (left by aborted updates).
    fn prune_locked(
        &self,
        blk: BlockNumber,
        page: &mut PageMut<'_>,
        horizon: Xid,
        tm: &dyn TransactionManager,
    ) -> Result<(Prune, bool)> {
        let mut out = Prune::default();
        // Versions that may still become dead: deleted ones some snapshot
        // sees, ones being deleted, and ones being inserted.
        let mut pending = 0usize;
        let mut plan = PrunePlan::default();
        let mut newest_removed = Xid::INVALID;
        {
            let p = SlottedPage::open(&page[..])?;
            let n = usize::from(p.slot_count());
            let mut state: Vec<Option<(VacuumState, TupleHeader)>> = vec![None; n];
            for (s, st) in state.iter_mut().enumerate() {
                let Some(t) = p.get_item(SlotId(s as u16)) else {
                    continue;
                };
                let h = TupleHeader::decode(t)?;
                let v = satisfies_vacuum(&h, horizon, tm)?;
                match v {
                    VacuumState::Dead => {}
                    VacuumState::Live => out.live += 1,
                    VacuumState::DeleteInProgress => {
                        out.live += 1;
                        pending += 1;
                    }
                    VacuumState::RecentlyDead => {
                        out.recently_dead += 1;
                        pending += 1;
                    }
                    VacuumState::InsertInProgress => pending += 1,
                }
                *st = Some((v, h));
            }
            let mut reached = vec![false; n];
            for s in 0..n {
                let root = SlotId(s as u16);
                let redirect = p.redirect_target(root).is_some();
                match state[s] {
                    Some((_, h)) if !h.is_heap_only() => {}
                    None if redirect => {}
                    _ => continue,
                }
                // The chain up to its first version that is neither dead
                // nor recently dead (a later one may still be dead).
                let mut walked = Vec::new();
                let mut last_dead = None;
                for slot in chain_slots(&p, blk, root)? {
                    let i = usize::from(slot.0);
                    let Some((v, _)) = state[i] else { break };
                    reached[i] = true;
                    walked.push(slot);
                    match v {
                        VacuumState::Dead => last_dead = Some(walked.len() - 1),
                        VacuumState::RecentlyDead => {}
                        _ => break,
                    }
                }
                let Some(last) = last_dead else {
                    if redirect && walked.is_empty() {
                        plan.dead.push(root); // nothing left to point at
                    }
                    continue;
                };
                for &m in &walked[..=last] {
                    if let Some((_, h)) = state[usize::from(m.0)]
                        && let Some(x) = removal_xid(&h, tm)?
                    {
                        newest_removed = newest_removed.max(x);
                    }
                    if m != root {
                        plan.unused.push(m);
                    }
                }
                match walked.get(last + 1) {
                    Some(&next) => plan.redirect.push((root, next)),
                    None => plan.dead.push(root),
                }
            }
            for s in 0..n {
                if let Some((VacuumState::Dead, h)) = state[s]
                    && h.is_heap_only()
                    && !reached[s]
                {
                    plan.unused.push(SlotId(s as u16));
                }
            }
        }
        let flags = page::flags(page);
        let clear = pending == 0 && flags & page_flags::PRUNABLE != 0;
        if clear {
            page::set_flags(page, flags & !page_flags::PRUNABLE);
        }
        let freed = !plan.is_empty();
        if freed {
            plan.apply(page)?;
            page.mark_dirty();
            let mut b = BlockRef::new(self.rel, blk);
            b.data = plan.encode();
            let mut rec = Record::new(RmgrId::Heap, info::PRUNE);
            rec.main = newest_removed.0.to_le_bytes().to_vec();
            self.log1(rec, b, page);
        } else if clear {
            page.mark_dirty_hint();
        }
        Ok((out, freed))
    }

    /// Vacuum's last heap step: marks `slots` of `blk` (DEAD, and no longer
    /// referenced by any index) unused so they can be reused, compacts the
    /// page, records its free space in the free space map, and logs a VACUUM
    /// record. Slots that are not DEAD are skipped. Returns how many were
    /// made unused.
    pub fn vacuum_page(&self, blk: BlockNumber, slots: &[SlotId]) -> Result<usize> {
        let pin = self.pool.fetch(self.tag(blk))?;
        let mut page = pin.write();
        if is_new_page(&page) {
            return Ok(0);
        }
        let mut done = Vec::new();
        {
            let mut p = SlottedPage::open(&mut page[..])?;
            for &slot in slots {
                if p.item_id(slot)
                    .is_some_and(|id| id.state == crate::storage::slotted::ItemState::Dead)
                {
                    p.mark_unused(slot)?;
                    done.push(slot);
                }
            }
            if !done.is_empty() {
                p.compact();
            }
        }
        if !done.is_empty() {
            page.mark_dirty();
            let mut b = BlockRef::new(self.rel, blk);
            b.data = done.iter().flat_map(|s| s.0.to_le_bytes()).collect();
            self.log1(Record::new(RmgrId::Heap, info::VACUUM), b, &mut page);
        }
        self.pool
            .fsm()
            .record(self.rel, blk.0, free_for_insert(&page)?);
        Ok(done.len())
    }

    /// Sequential scan returning only versions visible to `snap`, setting
    /// hint bits opportunistically page by page.
    pub fn scan_mvcc<'a>(
        &'a self,
        snap: Snapshot,
        me: Me,
        tm: &'a dyn TransactionManager,
    ) -> Result<HeapMvccScan<'a>> {
        Ok(HeapMvccScan {
            heap: self,
            snap,
            me,
            tm,
            nblocks: self.pool.nblocks(self.rel)?,
            next_blk: 0,
            ahead: ReadAhead::default(),
            buffered: Vec::new().into_iter(),
        })
    }

    /// The tuples of block `blk` visible to `snap`, copied out.
    pub fn read_page_mvcc(
        &self,
        blk: BlockNumber,
        snap: &Snapshot,
        me: &Me,
        tm: &dyn TransactionManager,
    ) -> Result<Vec<(Tid, Vec<u8>)>> {
        let mut rows = PageRows::default();
        self.read_page_into(blk, snap, me, tm, &mut rows)?;
        Ok((0..rows.len())
            .filter_map(|i| rows.get(i).map(|(tid, t)| (tid, t.to_vec())))
            .collect())
    }

    /// Puts the tuples of block `blk` visible to `snap` in `out`, in place
    /// of what it held (one page of a sequential scan). Suggested hint bits
    /// are applied if the exclusive lock is free, to tuples whose xmin/xmax
    /// are unchanged.
    pub fn read_page_into(
        &self,
        blk: BlockNumber,
        snap: &Snapshot,
        me: &Me,
        tm: &dyn TransactionManager,
        out: &mut PageRows,
    ) -> Result<()> {
        out.clear();
        let pin = self.pool.fetch(self.tag(blk))?;
        let mut hints: Vec<(SlotId, Xid, Xid, u16)> = Vec::new();
        {
            let page = pin.read();
            if is_new_page(&page) {
                return Ok(());
            }
            let p = SlottedPage::open(&page[..])?;
            for s in 0..p.slot_count() {
                let slot = SlotId(s);
                let Some(t) = p.get_item(slot) else { continue };
                let h = TupleHeader::decode(t)?;
                let v = satisfies_mvcc(&h, snap, me, tm)?;
                if v.hints != 0 && h.infomask & v.hints != v.hints {
                    hints.push((slot, h.xmin, h.xmax, v.hints));
                }
                if v.visible {
                    out.push(Tid { blk, slot }, t);
                }
            }
        }
        if !hints.is_empty()
            && let Some(mut page) = pin.try_write()
        {
            let mut changed = false;
            let mut p = SlottedPage::open(&mut page[..])?;
            for (slot, xmin, xmax, bits) in hints {
                if let Some(item) = p.get_item_mut(slot) {
                    let h = TupleHeader::decode(item)?;
                    if h.xmin == xmin && h.xmax == xmax {
                        tuple::set_hint_bits(item, bits)?;
                        changed = true;
                    }
                }
            }
            if changed {
                page.mark_dirty_hint();
            }
        }
        Ok(())
    }

    /// Sets hint bits on the tuple at `tid` if the page's exclusive lock is
    /// free right now. Returns whether the bits are now set; `false` means
    /// the attempt was skipped (hint bits are optional, so this is safe).
    ///
    /// The caller is responsible for the hint bit policy, e.g. setting
    /// `XMIN_COMMITTED` only after the commit record is flushed.
    pub fn set_hint_bits(&self, tid: Tid, bits: u16) -> Result<bool> {
        let pin = self.pool.fetch(self.tag(tid.blk))?;
        let Some(mut page) = pin.try_write() else {
            return Ok(false);
        };
        if is_new_page(&page) {
            return Err(HeapError::TupleNotFound { tid });
        }
        let mut p = SlottedPage::open(&mut page[..])?;
        let item = p
            .get_item_mut(tid.slot)
            .ok_or(HeapError::TupleNotFound { tid })?;
        let before = TupleHeader::decode(item)?.infomask;
        tuple::set_hint_bits(item, bits)?;
        if before | bits != before {
            page.mark_dirty_hint();
        }
        Ok(true)
    }

    /// Sequential scan over the blocks that exist now.
    pub fn scan(&self) -> Result<HeapScan<'_>> {
        Ok(HeapScan {
            heap: self,
            nblocks: self.pool.nblocks(self.rel)?,
            next_blk: 0,
            ahead: ReadAhead::default(),
            buffered: Vec::new().into_iter(),
        })
    }

    fn log_insert(&self, page: &mut PageMut<'_>, p: &Placed) {
        let b = insert_block(self.rel, p);
        let mut rec = Record::new(RmgrId::Heap, info::INSERT);
        // The inserter's xid, so recovery never hands it out again.
        rec.xid = TupleHeader::decode(&p.stored)
            .map(|h| h.xmin)
            .unwrap_or(Xid::INVALID);
        self.log1(rec, b, page);
    }

    fn log1(&self, mut rec: Record, block: BlockRef, page: &mut PageMut<'_>) {
        rec.blocks = vec![block];
        self.log(rec, &mut [&mut page[..]]);
    }

    fn log(&self, rec: Record, pages: &mut [&mut [u8]]) {
        log_and_stamp(self.pool.wal(), rec, pages);
    }

    /// Moves the target block forward to `blk` (never backward).
    fn advance_target(&self, blk: BlockNumber) {
        let _ = self
            .target
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                (cur == NO_TARGET || cur == UNKNOWN_TARGET || cur < blk.0).then_some(blk.0)
            });
    }

    fn tag(&self, blk: BlockNumber) -> BufferTag {
        BufferTag { rel: self.rel, blk }
    }

    /// Calls `visit` for every tuple stored in block `blk`, dead or alive,
    /// holding the page latch (see [`HeapFile::visit_chain`]).
    pub fn visit_page<E: From<HeapError>>(
        &self,
        blk: BlockNumber,
        mut visit: impl FnMut(Tid, &[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let pin = self.pool.fetch(self.tag(blk)).map_err(HeapError::from)?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(());
        }
        let p = SlottedPage::open(&page[..]).map_err(HeapError::from)?;
        for n in 0..p.slot_count() {
            let slot = SlotId(n);
            if let Some(t) = p.get_item(slot) {
                visit(Tid { blk, slot }, t)?;
            }
        }
        Ok(())
    }

    /// Copies the tuples of one page under its shared lock.
    fn read_page(&self, blk: BlockNumber) -> Result<Vec<(Tid, Vec<u8>)>> {
        let pin = self.pool.fetch(self.tag(blk))?;
        let page = pin.read();
        if is_new_page(&page) {
            return Ok(Vec::new());
        }
        let p = SlottedPage::open(&page[..])?;
        Ok((0..p.slot_count())
            .filter_map(|s| {
                let slot = SlotId(s);
                p.get_item(slot).map(|t| (Tid { blk, slot }, t.to_vec()))
            })
            .collect())
    }
}

/// Line pointer changes of one prune (the PRUNE record's block data).
#[derive(Debug, Default)]
struct PrunePlan {
    /// Chain roots that now redirect to a later version.
    redirect: Vec<(SlotId, SlotId)>,
    /// Chain roots with nothing left (index entries still point at them).
    dead: Vec<SlotId>,
    /// Removed heap-only versions, which nothing outside the page points at.
    unused: Vec<SlotId>,
}

impl PrunePlan {
    fn is_empty(&self) -> bool {
        self.redirect.is_empty() && self.dead.is_empty() && self.unused.is_empty()
    }

    fn apply(&self, page: &mut [u8]) -> Result<()> {
        let mut p = SlottedPage::open(page)?;
        for &(slot, target) in &self.redirect {
            p.set_redirect(slot, target)?;
        }
        for &slot in &self.dead {
            p.mark_dead(slot)?;
        }
        for &slot in &self.unused {
            p.remove_item(slot)?;
        }
        p.compact();
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&(self.redirect.len() as u16).to_le_bytes());
        d.extend_from_slice(&(self.dead.len() as u16).to_le_bytes());
        for (a, b) in &self.redirect {
            d.extend_from_slice(&a.0.to_le_bytes());
            d.extend_from_slice(&b.0.to_le_bytes());
        }
        for s in self.dead.iter().chain(&self.unused) {
            d.extend_from_slice(&s.0.to_le_bytes());
        }
        d
    }

    fn decode(d: &[u8]) -> Result<Self> {
        let nredirect = usize::from(u16_at(d, 0)?);
        let ndead = usize::from(u16_at(d, 2)?);
        let slots: Vec<SlotId> = d
            .get(4..)
            .ok_or(HeapError::Redo("short data"))?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| SlotId(u16::from_le_bytes(*c)))
            .collect();
        if slots.len() < 2 * nredirect + ndead {
            return Err(HeapError::Redo("short data"));
        }
        let (pairs, rest) = slots.split_at(2 * nredirect);
        let (dead, unused) = rest.split_at(ndead);
        Ok(Self {
            redirect: pairs
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| (c[0], c[1]))
                .collect(),
            dead: dead.to_vec(),
            unused: unused.to_vec(),
        })
    }
}

/// What pruning one heap page found.
#[derive(Debug, Default)]
pub struct Prune {
    /// DEAD line pointers on the page (newly pruned or left by an earlier
    /// run), to be removed from indexes.
    pub dead: Vec<Tid>,
    /// Tuples visible to someone, including ones being deleted.
    pub live: usize,
    /// Deleted tuples some snapshot may still see.
    pub recently_dead: usize,
}

/// State of a tuple version for vacuum (PostgreSQL's HTSV_Result).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VacuumState {
    /// Visible to someone and not deleted by a committed transaction.
    Live,
    /// Invisible to every current and future snapshot: removable.
    Dead,
    /// Deleted by a committed transaction some snapshot may predate.
    RecentlyDead,
    InsertInProgress,
    DeleteInProgress,
}

/// Classifies a tuple version against the vacuum `horizon` (the oldest
/// xmin any snapshot may hold; PostgreSQL's HeapTupleSatisfiesVacuum).
pub fn satisfies_vacuum(
    h: &TupleHeader,
    horizon: Xid,
    tm: &dyn TransactionManager,
) -> Result<VacuumState> {
    let mask = h.infomask;
    if mask & infomask::XMIN_INVALID != 0 {
        return Ok(VacuumState::Dead);
    }
    if mask & infomask::XMIN_COMMITTED == 0 {
        match tm.status(h.xmin)? {
            XidStatus::InProgress => return Ok(VacuumState::InsertInProgress),
            XidStatus::Aborted => return Ok(VacuumState::Dead),
            XidStatus::Committed => {}
        }
    }
    if !h.xmax.is_valid() || mask & infomask::XMAX_INVALID != 0 {
        return Ok(VacuumState::Live);
    }
    let status = if mask & infomask::XMAX_COMMITTED != 0 {
        XidStatus::Committed
    } else {
        tm.status(h.xmax)?
    };
    Ok(match status {
        XidStatus::InProgress => VacuumState::DeleteInProgress,
        XidStatus::Aborted => VacuumState::Live,
        XidStatus::Committed if h.xmax < horizon => VacuumState::Dead,
        XidStatus::Committed => VacuumState::RecentlyDead,
    })
}

/// For a tuple version that is [`VacuumState::Dead`]: the transaction
/// whose commit made it so, if some snapshot could ever see the version
/// (its inserter committed, and is not its deleter). PostgreSQL's
/// `HeapTupleHeaderAdvanceConflictHorizon`.
fn removal_xid(h: &TupleHeader, tm: &dyn TransactionManager) -> Result<Option<Xid>> {
    let mask = h.infomask;
    if mask & infomask::XMIN_INVALID != 0 {
        return Ok(None);
    }
    if mask & infomask::XMIN_COMMITTED == 0 && tm.status(h.xmin)? != XidStatus::Committed {
        return Ok(None);
    }
    Ok((h.xmax.is_valid() && h.xmax != h.xmin).then_some(h.xmax))
}

/// The newest transaction whose deletions a PRUNE record removes: a
/// snapshot that does not see it as finished may still need the removed
/// versions (PostgreSQL's snapshotConflictHorizon). `None` for other
/// records, and for a PRUNE record that removes only versions nobody
/// could see.
pub fn prune_conflict_xid(rec: &Record) -> Option<Xid> {
    if rec.rmgr != RmgrId::Heap || rec.info != info::PRUNE {
        return None;
    }
    let b: [u8; 8] = rec.main.get(..8)?.try_into().ok()?;
    let x = Xid(u64::from_le_bytes(b));
    x.is_valid().then_some(x)
}

/// Result of trying to delete or update a tuple (PostgreSQL's TM_Result).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmResult {
    /// Done. For an update, the new version's TID; for a delete, `tid`.
    Ok(Tid),
    /// Not visible to the current command (inserted by it, by an aborted or
    /// still running transaction, or deleted by an earlier command of ours).
    Invisible,
    /// Already deleted or updated by the current command.
    SelfModified,
    /// Another running transaction is deleting or updating it.
    BeingModified(Xid),
    /// Updated by committed transaction `xmax`; the newer version is `ctid`.
    Updated { ctid: Tid, xmax: Xid },
    /// Deleted by committed transaction `xmax`.
    Deleted { xmax: Xid },
}

/// Outcome of an update with both pages locked.
enum Across {
    Done(TmResult),
    /// The target page has no room.
    Full,
}

/// Whether `txn` (xid, cid) may delete or update the version at `tid`
/// (PostgreSQL's HeapTupleSatisfiesUpdate). `None` means it may.
fn satisfies_update(
    page: &[u8],
    tid: Tid,
    xid: Xid,
    cid: CommandId,
    tm: &dyn TransactionManager,
) -> Result<Option<TmResult>> {
    if is_new_page(page) {
        return Err(HeapError::TupleNotFound { tid });
    }
    let p = SlottedPage::open(page)?;
    let item = p
        .get_item(tid.slot)
        .ok_or(HeapError::TupleNotFound { tid })?;
    let h = TupleHeader::decode(item)?;
    let mask = h.infomask;

    if h.xmin == xid {
        if h.cmin >= cid {
            return Ok(Some(TmResult::Invisible));
        }
    } else if mask & infomask::XMIN_INVALID != 0
        || (mask & infomask::XMIN_COMMITTED == 0 && tm.status(h.xmin)? != XidStatus::Committed)
    {
        return Ok(Some(TmResult::Invisible));
    }

    if !h.xmax.is_valid() || mask & infomask::XMAX_INVALID != 0 {
        return Ok(None);
    }
    if h.xmax == xid {
        return Ok(Some(if h.cmax >= cid {
            TmResult::SelfModified
        } else {
            TmResult::Invisible
        }));
    }
    let status = if mask & infomask::XMAX_COMMITTED != 0 {
        XidStatus::Committed
    } else {
        tm.status(h.xmax)?
    };
    Ok(match status {
        XidStatus::InProgress => Some(TmResult::BeingModified(h.xmax)),
        XidStatus::Aborted => None, // the old xmax is overwritten
        XidStatus::Committed if h.ctid != tid => Some(TmResult::Updated {
            ctid: h.ctid,
            xmax: h.xmax,
        }),
        XidStatus::Committed => Some(TmResult::Deleted { xmax: h.xmax }),
    })
}

/// Whether transaction `xid` wrote the version at `tid`. Others cannot have
/// locked it: they would have waited for `xid`.
fn inserted_by(page: &[u8], tid: Tid, xid: Xid) -> Result<bool> {
    let p = SlottedPage::open(page)?;
    let item = p
        .get_item(tid.slot)
        .ok_or(HeapError::TupleNotFound { tid })?;
    Ok(TupleHeader::decode(item)?.xmin == xid)
}

/// Applies the waiting and isolation rules to a DML result: `None` means
/// "waited for the other transaction, retry".
pub fn resolve(r: TmResult, txn: &mut Transaction) -> Result<Option<TmResult>> {
    match r {
        TmResult::BeingModified(x) => {
            txn.wait_for(x)?;
            Ok(None)
        }
        TmResult::Updated { xmax, .. } | TmResult::Deleted { xmax }
            if txn.isolation() == Isolation::SnapshotIsolation
                && txn.snapshot().is_running(xmax) =>
        {
            Err(TransactionError::SerializationFailure.into())
        }
        other => Ok(Some(other)),
    }
}

/// Locks two different pages of one relation in block order.
fn lock_pair<'a>(
    a_pin: &'a crate::buffer::PinGuard<'_>,
    a_blk: BlockNumber,
    b_pin: &'a crate::buffer::PinGuard<'_>,
    b_blk: BlockNumber,
) -> (PageMut<'a>, PageMut<'a>) {
    if a_blk < b_blk {
        let a = a_pin.write();
        (a, b_pin.write())
    } else {
        let b = b_pin.write();
        (a_pin.write(), b)
    }
}

/// Applies block `idx` of a heap record to `page`. The caller has checked
/// that the page LSN is below the record's and sets the page LSN afterwards.
pub fn redo(info: u8, idx: usize, block: &BlockRef, page: &mut [u8]) -> Result<()> {
    if block.will_init {
        SlottedPage::init(&mut *page, PageKind::Heap, 0)?;
    }
    let d = &block.data;
    match (info, idx) {
        (info::INSERT, 0) | (info::UPDATE, 1) => redo_add(
            page,
            u16_at(d, 0)?,
            d.get(2..).ok_or(HeapError::Redo("short data"))?,
        ),
        (info::DELETE, 0) => redo_xmax(page, block.blk, d, None, false),
        (info::VACUUM, 0) => {
            let mut p = SlottedPage::open(page)?;
            for c in d.as_chunks::<2>().0 {
                p.mark_unused(SlotId(u16::from_le_bytes(*c)))?;
            }
            p.compact();
            Ok(())
        }
        (info::PRUNE, 0) => PrunePlan::decode(d)?.apply(page),
        (info::UNDO, 0) => apply_undo(page, block.blk, d),
        (info::UPDATE, 0) => {
            let new = Tid {
                blk: BlockNumber(u32_at(d, 14)?),
                slot: SlotId(u16_at(d, 18)?),
            };
            redo_xmax(page, block.blk, d, Some(new), false)
        }
        (info::UPDATE_SAME | info::HOT_UPDATE, 0) => {
            let new_slot = u16_at(d, 14)?;
            redo_add(
                page,
                new_slot,
                d.get(16..).ok_or(HeapError::Redo("short data"))?,
            )?;
            let new = Tid {
                blk: block.blk,
                slot: SlotId(new_slot),
            };
            redo_xmax(page, block.blk, d, Some(new), info == info::HOT_UPDATE)
        }
        _ => Err(HeapError::Redo("unknown record")),
    }
}

/// Re-adds a tuple; it must land in the slot it had originally.
fn redo_add(page: &mut [u8], slot: u16, tuple: &[u8]) -> Result<()> {
    let mut p = SlottedPage::open(page)?;
    match p.add_item(tuple)? {
        Some(s) if s.0 == slot => Ok(()),
        _ => Err(HeapError::Redo("tuple did not land in its original slot")),
    }
}

fn redo_xmax(
    page: &mut [u8],
    blk: BlockNumber,
    d: &[u8],
    new: Option<Tid>,
    hot: bool,
) -> Result<()> {
    let slot = SlotId(u16_at(d, 0)?);
    let xmax = Xid(u64_at(d, 2)?);
    let cmax = CommandId(u32_at(d, 10)?);
    let mut p = SlottedPage::open(&mut *page)?;
    let item = p
        .get_item_mut(slot)
        .ok_or(HeapError::Redo("missing tuple"))?;
    set_deleter(item, Tid { blk, slot }, xmax, cmax, new, hot)?;
    mark_prunable(page);
    Ok(())
}

fn u16_at(d: &[u8], at: usize) -> Result<u16> {
    let b = d.get(at..at + 2).ok_or(HeapError::Redo("short data"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], at: usize) -> Result<u32> {
    let b = d.get(at..at + 4).ok_or(HeapError::Redo("short data"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(d: &[u8], at: usize) -> Result<u64> {
    let b = d.get(at..at + 8).ok_or(HeapError::Redo("short data"))?;
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    Ok(u64::from_le_bytes(a))
}

/// Iterator over all tuples of a heap, page at a time.
#[derive(Debug)]
pub struct HeapScan<'a> {
    heap: &'a HeapFile,
    nblocks: u32,
    next_blk: u32,
    ahead: ReadAhead,
    buffered: std::vec::IntoIter<(Tid, Vec<u8>)>,
}

impl Iterator for HeapScan<'_> {
    type Item = Result<(Tid, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(t) = self.buffered.next() {
                return Some(Ok(t));
            }
            if self.next_blk >= self.nblocks {
                return None;
            }
            let blk = BlockNumber(self.next_blk);
            self.heap
                .read_ahead(&mut self.ahead, self.next_blk, self.nblocks);
            self.next_blk += 1;
            match self.heap.read_page(blk) {
                Ok(tuples) => self.buffered = tuples.into_iter(),
                Err(e) => {
                    self.next_blk = self.nblocks;
                    return Some(Err(e));
                }
            }
        }
    }
}

/// Iterator over the tuples visible to a snapshot, page at a time.
pub struct HeapMvccScan<'a> {
    heap: &'a HeapFile,
    snap: Snapshot,
    me: Me,
    tm: &'a dyn TransactionManager,
    nblocks: u32,
    next_blk: u32,
    ahead: ReadAhead,
    buffered: std::vec::IntoIter<(Tid, Vec<u8>)>,
}

impl Iterator for HeapMvccScan<'_> {
    type Item = Result<(Tid, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(t) = self.buffered.next() {
                return Some(Ok(t));
            }
            if self.next_blk >= self.nblocks {
                return None;
            }
            let blk = BlockNumber(self.next_blk);
            self.heap
                .read_ahead(&mut self.ahead, self.next_blk, self.nblocks);
            self.next_blk += 1;
            match self.heap.read_page_mvcc(blk, &self.snap, &self.me, self.tm) {
                Ok(tuples) => self.buffered = tuples.into_iter(),
                Err(e) => {
                    self.next_blk = self.nblocks;
                    return Some(Err(e));
                }
            }
        }
    }
}

/// Bytes an insert can use on a page (data + line pointer); an all-zero
/// page counts as empty.
fn free_for_insert(page: &[u8]) -> Result<usize> {
    if is_new_page(page) {
        return Ok(crate::storage::slotted::MAX_ITEM_SIZE);
    }
    let p = SlottedPage::open(page)?;
    Ok(p.upper() - p.lower())
}

fn check_size(tuple: &[u8]) -> Result<()> {
    if tuple.len() > MAX_TUPLE_SIZE {
        return Err(too_large(tuple));
    }
    TupleHeader::decode(tuple)?;
    Ok(())
}

fn too_large(tuple: &[u8]) -> HeapError {
    TupleError::TooLarge {
        len: tuple.len(),
        max: MAX_TUPLE_SIZE,
    }
    .into()
}

/// A tuple just added to a page.
struct Placed {
    tid: Tid,
    /// The page was all-zero and initialized by this insert.
    initialized: bool,
    /// The tuple as stored (ctid set).
    stored: Vec<u8>,
}

fn insert_block(rel: RelFileId, p: &Placed) -> BlockRef {
    let mut b = BlockRef::new(rel, p.tid.blk);
    b.will_init = p.initialized;
    b.data = p.tid.slot.0.to_le_bytes().to_vec();
    b.data.extend_from_slice(&p.stored);
    b
}

fn xmax_data(slot: SlotId, xmax: Xid, cmax: CommandId) -> Vec<u8> {
    let mut d = Vec::with_capacity(14);
    d.extend_from_slice(&slot.0.to_le_bytes());
    d.extend_from_slice(&xmax.0.to_le_bytes());
    d.extend_from_slice(&cmax.0.to_le_bytes());
    d
}

/// Adds `tuple` to the locked page `blk` (initializing an all-zero page),
/// sets its ctid to itself and marks the page dirty. `None` if it does not
/// fit.
fn place(page: &mut PageMut<'_>, blk: BlockNumber, tuple: &[u8]) -> Result<Option<Placed>> {
    let initialized = is_new_page(page);
    if initialized {
        SlottedPage::init(&mut page[..], PageKind::Heap, 0)?;
        page.mark_dirty();
    }
    let mut p = SlottedPage::open(&mut page[..])?;
    let Some(slot) = p.add_item(tuple)? else {
        return Ok(None);
    };
    let tid = Tid { blk, slot };
    let item = p
        .get_item_mut(slot)
        .ok_or(HeapError::Redo("added tuple missing"))?;
    tuple::set_ctid(item, tid)?;
    let stored = item.to_vec();
    page.mark_dirty();
    Ok(Some(Placed {
        tid,
        initialized,
        stored,
    }))
}

/// Fails unless `tid` holds a tuple with no xmax.
fn check_updatable(page: &[u8], tid: Tid) -> Result<()> {
    if is_new_page(page) {
        return Err(HeapError::TupleNotFound { tid });
    }
    let p = SlottedPage::open(page)?;
    let item = p
        .get_item(tid.slot)
        .ok_or(HeapError::TupleNotFound { tid })?;
    let h = TupleHeader::decode(item)?;
    if h.xmax.is_valid() {
        return Err(HeapError::AlreadyDeleted { tid, xmax: h.xmax });
    }
    Ok(())
}

/// Sets xmax/cmax, ctid (the new version, or itself for a delete) and the
/// HOT-updated flag on the tuple at `tid`.
fn stamp_xmax(
    page: &mut PageMut<'_>,
    tid: Tid,
    xmax: Xid,
    cmax: CommandId,
    new_tid: Option<Tid>,
    hot: bool,
) -> Result<()> {
    let mut p = SlottedPage::open(&mut page[..])?;
    let item = p
        .get_item_mut(tid.slot)
        .ok_or(HeapError::TupleNotFound { tid })?;
    set_deleter(item, tid, xmax, cmax, new_tid, hot)?;
    mark_prunable(page);
    page.mark_dirty();
    Ok(())
}

/// The tuple stored at `tid` is deleted (`new` is `None`) or updated by
/// `xmax`. Both overwrite what an aborted earlier deleter left (its ctid
/// and HOT flag).
fn set_deleter(
    item: &mut [u8],
    tid: Tid,
    xmax: Xid,
    cmax: CommandId,
    new: Option<Tid>,
    hot: bool,
) -> Result<()> {
    tuple::set_xmax(item, xmax, cmax)?;
    tuple::set_ctid(item, new.unwrap_or(tid))?;
    tuple::set_flags(item, infomask::HOT_UPDATED, hot)?;
    Ok(())
}

/// Applies the actions of an UNDO record to page `blk` (also in redo). A
/// killed version can be pruned at once.
fn apply_undo(page: &mut [u8], blk: BlockNumber, data: &[u8]) -> Result<()> {
    let (chunks, rest) = data.as_chunks::<3>();
    if !rest.is_empty() {
        return Err(HeapError::Redo("short undo data"));
    }
    let mut killed = false;
    {
        let mut p = SlottedPage::open(&mut *page)?;
        for c in chunks {
            let slot = SlotId(u16::from_le_bytes([c[0], c[1]]));
            let tid = Tid { blk, slot };
            let item = p
                .get_item_mut(slot)
                .ok_or(HeapError::TupleNotFound { tid })?;
            match c[2] {
                UNDO_KILL => {
                    tuple::kill_inserter(item)?;
                    killed = true;
                }
                UNDO_REVIVE => tuple::clear_deleter(item, tid)?,
                _ => return Err(HeapError::Redo("unknown undo action")),
            }
        }
    }
    if killed {
        mark_prunable(page);
    }
    Ok(())
}

/// Notes that a version on the page has been deleted or updated (also in
/// redo, so that pages rebuilt from WAL prune too).
fn mark_prunable(page: &mut [u8]) {
    let f = page::flags(page);
    page::set_flags(page, f | page_flags::PRUNABLE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::tuple::{TupleDesc, deform_tuple, form_tuple};
    use crate::buffer::SingleModeFlush;
    use crate::storage::backend::FenceToken;
    use crate::storage::disk::DiskManager;
    use crate::storage::mem::MemBackend;
    use crate::types::{DataType, Value};
    use std::collections::HashSet;

    const REL: RelFileId = RelFileId(1);
    const FENCE: FenceToken = FenceToken::new(1);

    fn setup(frames: usize) -> (Arc<BufferPool>, HeapFile) {
        let mem = Arc::new(MemBackend::default());
        let disk = Arc::new(DiskManager::new(mem));
        disk.create_relation(REL, FENCE).unwrap();
        let pool =
            Arc::new(BufferPool::new(frames, disk, Arc::new(SingleModeFlush::new(FENCE))).unwrap());
        let heap = HeapFile::open(REL, pool.clone()).unwrap();
        (pool, heap)
    }

    fn desc() -> TupleDesc {
        TupleDesc::new(vec![DataType::Int8, DataType::Text]).unwrap()
    }

    fn row(id: i64, text: &str) -> Vec<u8> {
        form_tuple(
            &desc(),
            &[Value::Int8(id), Value::Text(text.into())],
            Xid(1),
            CommandId(0),
        )
        .unwrap()
    }

    fn id_of(t: &[u8]) -> i64 {
        match deform_tuple(&desc(), t).unwrap()[0] {
            Value::Int8(i) => i,
            ref v => panic!("unexpected {v:?}"),
        }
    }

    #[test]
    fn insert_fetch_roundtrip() {
        let (_pool, heap) = setup(4);
        let tid = heap.insert(&row(7, "seven")).unwrap();
        assert_eq!(tid.blk, BlockNumber(0));
        let t = heap.fetch(tid).unwrap().unwrap();
        assert_eq!(
            deform_tuple(&desc(), &t).unwrap(),
            vec![Value::Int8(7), Value::Text("seven".into())]
        );
        assert_eq!(TupleHeader::decode(&t).unwrap().ctid, tid);
        assert_eq!(
            heap.fetch(Tid {
                blk: tid.blk,
                slot: SlotId(9)
            })
            .unwrap(),
            None
        );
    }

    #[test]
    fn inserts_spill_to_new_pages_and_scan_sees_all() {
        let (pool, heap) = setup(4);
        let text = "x".repeat(500);
        let tids: Vec<Tid> = (0..100)
            .map(|i| heap.insert(&row(i, &text)).unwrap())
            .collect();
        // 100 tuples of ~550 bytes fill pages of 8KB: about 14 per page.
        let nblocks = pool.nblocks(REL).unwrap();
        assert!((7..=8).contains(&nblocks), "nblocks = {nblocks}");
        assert!(tids.windows(2).all(|w| w[0] < w[1]), "appended in order");

        let scanned: Vec<(Tid, i64)> = heap
            .scan()
            .unwrap()
            .map(|r| r.map(|(tid, t)| (tid, id_of(&t))))
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(scanned.len(), 100);
        for (i, (tid, id)) in scanned.iter().enumerate() {
            assert_eq!((*tid, *id), (tids[i], i as i64));
        }
    }

    #[test]
    fn scan_empty_relation() {
        let (_pool, heap) = setup(2);
        assert_eq!(heap.scan().unwrap().count(), 0);
    }

    #[test]
    fn largest_tuple_gets_own_page() {
        let (_pool, heap) = setup(2);
        heap.insert(&row(1, "small")).unwrap();
        let d = TupleDesc::new(vec![DataType::Text]).unwrap();
        let n = MAX_TUPLE_SIZE - tuple::TUPLE_HEADER_SIZE - 4;
        let big = form_tuple(&d, &[Value::Text("z".repeat(n))], Xid(1), CommandId(0)).unwrap();
        let tid = heap.insert(&big).unwrap();
        assert_eq!(
            tid,
            Tid {
                blk: BlockNumber(1),
                slot: SlotId(0)
            }
        );
    }

    #[test]
    fn delete_sets_xmax_once() {
        let (_pool, heap) = setup(2);
        let tid = heap.insert(&row(1, "a")).unwrap();
        heap.delete(tid, Xid(5), CommandId(2)).unwrap();
        let h = TupleHeader::decode(&heap.fetch(tid).unwrap().unwrap()).unwrap();
        assert_eq!((h.xmax, h.cmax), (Xid(5), CommandId(2)));
        assert!(matches!(
            heap.delete(tid, Xid(6), CommandId(0)),
            Err(HeapError::AlreadyDeleted { xmax: Xid(5), .. })
        ));
        let missing = Tid {
            blk: BlockNumber(0),
            slot: SlotId(3),
        };
        assert!(matches!(
            heap.delete(missing, Xid(6), CommandId(0)),
            Err(HeapError::TupleNotFound { .. })
        ));
    }

    #[test]
    fn update_on_same_page_links_versions() {
        let (_pool, heap) = setup(2);
        let old = heap.insert(&row(1, "v1")).unwrap();
        let new = heap
            .update(old, &row(1, "v2"), Xid(9), CommandId(1))
            .unwrap();
        assert_eq!(new.blk, old.blk);
        let oh = TupleHeader::decode(&heap.fetch(old).unwrap().unwrap()).unwrap();
        assert_eq!((oh.xmax, oh.ctid), (Xid(9), new));
        let nt = heap.fetch(new).unwrap().unwrap();
        assert_eq!(TupleHeader::decode(&nt).unwrap().ctid, new);
        assert_eq!(
            deform_tuple(&desc(), &nt).unwrap()[1],
            Value::Text("v2".into())
        );
        assert!(matches!(
            heap.update(old, &row(1, "v3"), Xid(10), CommandId(0)),
            Err(HeapError::AlreadyDeleted { .. })
        ));
    }

    #[test]
    fn update_moves_to_other_page_when_full() {
        let (_pool, heap) = setup(4);
        let big = "b".repeat(3000);
        let old = heap.insert(&row(1, &big)).unwrap();
        heap.insert(&row(2, &big)).unwrap(); // page 0 now nearly full
        let new = heap
            .update(old, &row(1, &big), Xid(3), CommandId(0))
            .unwrap();
        assert_ne!(new.blk, old.blk);
        let oh = TupleHeader::decode(&heap.fetch(old).unwrap().unwrap()).unwrap();
        assert_eq!((oh.xmax, oh.ctid), (Xid(3), new));
    }

    #[test]
    fn uninitialized_page_is_initialized_on_insert() {
        let (pool, _heap) = setup(2);
        drop(pool.extend(REL).unwrap()); // zero page, never initialized
        let heap = HeapFile::open(REL, pool.clone()).unwrap();
        assert_eq!(heap.scan().unwrap().count(), 0);
        let tid = heap.insert(&row(1, "a")).unwrap();
        assert_eq!(tid.blk, BlockNumber(0));
        assert_eq!(heap.scan().unwrap().count(), 1);
    }

    #[test]
    fn concurrent_inserts_are_all_visible_to_scan() {
        // Each insert holds at most one pin at a time; 4 frames of slack.
        const THREADS: i64 = 4;
        let (pool, heap) = setup(THREADS as usize + 4);
        let text = "c".repeat(200);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let (heap, text) = (&heap, &text);
                s.spawn(move || {
                    for i in 0..500 {
                        match heap.insert(&row(t * 1000 + i, text)) {
                            Ok(_) => {}
                            Err(HeapError::Buffer(BufferError::Exhausted)) => {
                                panic!("Exhausted with a pool sized for {THREADS} threads")
                            }
                            Err(e) => panic!("insert: {e}"),
                        }
                    }
                });
            }
        });
        let ids: HashSet<i64> = heap.scan().unwrap().map(|r| id_of(&r.unwrap().1)).collect();
        assert_eq!(ids.len(), 2000);
        assert!((0..THREADS).all(|t| (0..500).all(|i| ids.contains(&(t * 1000 + i)))));
        pool.flush_all().unwrap();
    }

    #[test]
    fn hint_bits_set_when_lock_is_free() {
        use crate::access::tuple::infomask;
        let (pool, heap) = setup(2);
        let tid = heap.insert(&row(1, "h")).unwrap();
        pool.flush_all().unwrap();
        let tag = BufferTag {
            rel: REL,
            blk: tid.blk,
        };

        assert!(heap.set_hint_bits(tid, infomask::XMIN_COMMITTED).unwrap());
        let h = TupleHeader::decode(&heap.fetch(tid).unwrap().unwrap()).unwrap();
        assert_ne!(h.infomask & infomask::XMIN_COMMITTED, 0);
        assert_eq!(pool.is_dirty(tag), Some(true));

        // Setting bits that are already set does not dirty the page.
        pool.flush_all().unwrap();
        assert!(heap.set_hint_bits(tid, infomask::XMIN_COMMITTED).unwrap());
        assert_eq!(pool.is_dirty(tag), Some(false));
    }

    #[test]
    fn hint_bits_skipped_under_shared_lock() {
        use crate::access::tuple::infomask;
        let (pool, heap) = setup(2);
        let tid = heap.insert(&row(1, "h")).unwrap();
        let tag = BufferTag {
            rel: REL,
            blk: tid.blk,
        };
        let pin = pool.fetch(tag).unwrap();
        let reader = pin.read();
        assert!(pin.try_write().is_none());
        assert!(!heap.set_hint_bits(tid, infomask::XMAX_INVALID).unwrap());
        drop(reader);

        assert!(heap.set_hint_bits(tid, infomask::XMIN_INVALID).unwrap());
        assert!(matches!(
            heap.set_hint_bits(tid, infomask::HAS_NULL),
            Err(HeapError::Tuple(TupleError::Corrupt(_)))
        ));
        let missing = Tid {
            blk: tid.blk,
            slot: SlotId(5),
        };
        assert!(matches!(
            heap.set_hint_bits(missing, infomask::XMIN_COMMITTED),
            Err(HeapError::TupleNotFound { .. })
        ));
    }

    // ---- WAL ----

    use crate::access::tuple::infomask;
    use crate::storage::backend::{FileKey, FixedFence};
    use crate::storage::page::{Lsn, PAGE_SIZE, page_lsn, set_page_lsn};
    use crate::wal::log::{FIRST_LSN, xlog_info};
    use crate::wal::{Wal, WalConfig, WalReader};
    use std::collections::HashMap;

    fn wal_cfg() -> WalConfig {
        WalConfig {
            timeline: 1,
            segment_size: 64 * 1024,
        }
    }

    fn setup_wal(frames: usize) -> (Arc<MemBackend>, Arc<BufferPool>, HeapFile) {
        let mem = Arc::new(MemBackend::default());
        let disk = Arc::new(DiskManager::new(mem.clone()));
        disk.create_relation(REL, FENCE).unwrap();
        let wal =
            Arc::new(Wal::create(mem.clone(), Arc::new(FixedFence(FENCE)), wal_cfg()).unwrap());
        let pool = Arc::new(
            BufferPool::new(frames, disk, Arc::new(SingleModeFlush::new(FENCE)))
                .unwrap()
                .with_wal(wal),
        );
        let heap = HeapFile::open(REL, pool.clone()).unwrap();
        (mem, pool, heap)
    }

    fn records(mem: &Arc<MemBackend>) -> Vec<(Lsn, crate::wal::record::Record)> {
        let mut rd = WalReader::new(mem.clone(), wal_cfg(), FIRST_LSN, Some(Lsn::INVALID)).unwrap();
        let mut out = Vec::new();
        while let Some((_, end, d)) = rd.next_record().unwrap() {
            out.push((end, d.record));
        }
        out
    }

    /// Minimal redo loop over all WAL, starting from empty pages.
    fn replay(mem: &Arc<MemBackend>) -> HashMap<u32, Vec<u8>> {
        let mut pages: HashMap<u32, Vec<u8>> = HashMap::new();
        for (end, rec) in records(mem) {
            for (i, b) in rec.blocks.iter().enumerate() {
                let page = pages.entry(b.blk.0).or_insert_with(|| vec![0u8; PAGE_SIZE]);
                if let Some(img) = &b.image {
                    page.copy_from_slice(img);
                } else if page_lsn(page) < end {
                    assert_eq!(rec.rmgr, RmgrId::Heap);
                    redo(rec.info, i, b, page).unwrap();
                } else {
                    continue;
                }
                set_page_lsn(page, end);
            }
        }
        pages
    }

    fn live_page(pool: &BufferPool, blk: u32) -> Vec<u8> {
        let pin = pool
            .fetch(BufferTag {
                rel: REL,
                blk: BlockNumber(blk),
            })
            .unwrap();
        let mut p = pin.read().to_vec();
        p[8..12].fill(0); // checksum is stamped on write copies only
        p
    }

    #[test]
    fn wal_replay_reproduces_pages() {
        let (mem, pool, heap) = setup_wal(64);
        let big = "u".repeat(900);
        let mut tids = Vec::new();
        for i in 0..60 {
            tids.push(heap.insert(&row(i, &big)).unwrap());
        }
        for (n, &t) in tids.iter().enumerate().step_by(5) {
            heap.delete(t, Xid(100 + n as u64), CommandId(1)).unwrap();
        }
        let live = |t: Tid| {
            heap.fetch(t)
                .unwrap()
                .is_some_and(|b| !TupleHeader::decode(&b).unwrap().xmax.is_valid())
        };
        // Small new versions stay on the page; large ones move elsewhere.
        for &t in tids.iter().skip(1).step_by(7) {
            if live(t) {
                heap.update(t, &row(7, "short"), Xid(200), CommandId(2))
                    .unwrap();
            }
        }
        for &t in tids.iter().skip(3).step_by(11) {
            if live(t) {
                heap.update(t, &row(8, &"w".repeat(3000)), Xid(300), CommandId(3))
                    .unwrap();
            }
        }
        pool.wal().unwrap().flush_all();

        let replayed = replay(&mem);
        let n = pool.nblocks(REL).unwrap();
        assert!(n > 5);
        for blk in 0..n {
            let mut want = replayed
                .get(&blk)
                .cloned()
                .unwrap_or_else(|| vec![0u8; PAGE_SIZE]);
            want[8..12].fill(0);
            assert_eq!(
                live_page(&pool, blk),
                want,
                "block {blk} differs after replay"
            );
        }
    }

    #[test]
    fn cross_page_update_is_one_record() {
        let (mem, pool, heap) = setup_wal(8);
        let fill = "f".repeat(2500);
        let t = heap.insert(&row(1, &fill)).unwrap();
        heap.insert(&row(2, &fill)).unwrap();
        heap.insert(&row(3, &fill)).unwrap(); // page 0 nearly full
        let new = heap
            .update(t, &row(1, &fill), Xid(9), CommandId(0))
            .unwrap();
        assert_ne!(new.blk, t.blk);
        pool.wal().unwrap().flush_all();
        let recs = records(&mem);
        let (_, upd) = recs.iter().find(|(_, r)| r.info == info::UPDATE).unwrap();
        assert_eq!(upd.blocks.len(), 2);
        assert_eq!((upd.blocks[0].blk, upd.blocks[1].blk), (t.blk, new.blk));
        assert!(upd.blocks[1].will_init, "fresh page is rebuilt by redo");
    }

    #[test]
    fn full_page_image_on_first_change_after_checkpoint() {
        let (mem, pool, heap) = setup_wal(8);
        let a = heap.insert(&row(1, "a")).unwrap();
        let b = heap.insert(&row(2, "b")).unwrap();
        let wal = pool.wal().unwrap().clone();
        wal.begin_checkpoint();
        heap.delete(a, Xid(5), CommandId(0)).unwrap();
        heap.delete(b, Xid(5), CommandId(0)).unwrap();
        wal.flush_all();
        let dels: Vec<_> = records(&mem)
            .into_iter()
            .filter(|(_, r)| r.rmgr == RmgrId::Heap && r.info == info::DELETE)
            .collect();
        assert_eq!(dels.len(), 2);
        assert!(
            dels[0].1.blocks[0].image.is_some(),
            "first change after redo point"
        );
        assert!(
            dels[1].1.blocks[0].image.is_none(),
            "page already logged since"
        );
        // The first insert initialized the page: no image needed there.
        let first = &records(&mem)[0].1;
        assert!(first.blocks[0].will_init && first.blocks[0].image.is_none());
    }

    #[test]
    fn hint_bits_log_one_image_per_checkpoint() {
        let (mem, pool, heap) = setup_wal(8);
        let t = heap.insert(&row(1, "h")).unwrap();
        let wal = pool.wal().unwrap().clone();
        wal.begin_checkpoint();
        let before = page_lsn(&live_page(&pool, t.blk.0));
        assert!(heap.set_hint_bits(t, infomask::XMIN_COMMITTED).unwrap());
        let after = page_lsn(&live_page(&pool, t.blk.0));
        assert!(after > before, "hint image advanced the page LSN");
        assert!(heap.set_hint_bits(t, infomask::XMAX_INVALID).unwrap());
        wal.flush_all();
        let fpis = records(&mem)
            .into_iter()
            .filter(|(_, r)| r.rmgr == RmgrId::Xlog && r.info == xlog_info::FPI_FOR_HINT)
            .count();
        assert_eq!(fpis, 1);
    }

    #[test]
    fn page_write_flushes_wal_first() {
        let (mem, pool, heap) = setup_wal(8);
        let t = heap.insert(&row(1, "x")).unwrap();
        let wal = pool.wal().unwrap().clone();
        let lsn = page_lsn(&live_page(&pool, t.blk.0));
        assert!(wal.flushed_lsn() < lsn);
        pool.flush_all().unwrap();
        assert!(wal.flushed_lsn() >= lsn);
        let on_disk = mem.raw(FileKey::Relation(REL), 0, PAGE_SIZE);
        assert_eq!(page_lsn(&on_disk), lsn);
    }

    // ---- MVCC ----

    mod mvcc {
        use super::super::*;
        use crate::access::tuple::{TupleDesc, deform_tuple, form_tuple, infomask};
        use crate::buffer::SingleModeFlush;
        use crate::lock::{LockManager, WaitPolicy};
        use crate::storage::backend::{FenceToken, FixedFence};
        use crate::storage::mem::MemBackend;
        use crate::types::{DataType, Value};
        use crate::wal::{Engine, WalConfig, initdb};
        use std::collections::BTreeSet;
        use std::time::Duration;

        const FENCE: FenceToken = FenceToken::new(1);
        const REL: RelFileId = RelFileId(16384);

        fn cfg() -> WalConfig {
            WalConfig {
                timeline: 1,
                segment_size: 256 * 1024,
            }
        }

        struct Env {
            mem: Arc<MemBackend>,
            engine: Engine,
            locks: Arc<LockManager>,
            heap: HeapFile,
        }

        fn start(mem: &Arc<MemBackend>) -> Env {
            let engine = Engine::start(
                mem.clone(),
                Arc::new(SingleModeFlush::new(FENCE)),
                cfg(),
                64,
            )
            .unwrap();
            let heap = HeapFile::open(REL, engine.pool().clone()).unwrap();
            Env {
                mem: mem.clone(),
                engine,
                locks: Arc::new(LockManager::new()),
                heap,
            }
        }

        fn env() -> Env {
            let mem = Arc::new(MemBackend::default());
            initdb(mem.clone(), Arc::new(FixedFence(FENCE)), cfg()).unwrap();
            let engine = Engine::start(
                mem.clone(),
                Arc::new(SingleModeFlush::new(FENCE)),
                cfg(),
                64,
            )
            .unwrap();
            engine.create_relation(REL).unwrap();
            drop(engine);
            start(&mem)
        }

        impl Env {
            fn begin(&self, iso: Isolation) -> Transaction {
                let tm: Arc<dyn TransactionManager> = self.engine.txn().clone();
                Transaction::begin(
                    tm,
                    self.locks.clone(),
                    iso,
                    WaitPolicy {
                        lock_timeout: Some(Duration::from_secs(5)),
                        deadlock_timeout: Duration::from_millis(100),
                    },
                )
            }

            fn insert(&self, txn: &mut Transaction, id: i64) -> Tid {
                let xid = txn.write_xid().unwrap();
                self.heap
                    .insert_for(&row(id, xid, txn.command_id()), txn)
                    .unwrap()
            }

            fn update(&self, txn: &mut Transaction, tid: Tid, id: i64, hot: bool) -> Tid {
                let xid = txn.write_xid().unwrap();
                match self
                    .heap
                    .update_mvcc(tid, &row(id, xid, txn.command_id()), txn, hot)
                    .unwrap()
                {
                    TmResult::Ok(n) => n,
                    other => panic!("not updated: {other:?}"),
                }
            }

            fn rollback_to(&self, txn: &mut Transaction, name: &str) {
                crate::access::undo::rollback_to_savepoint(self.engine.pool(), txn, name).unwrap();
                txn.next_command();
            }

            /// Ids visible to `txn`'s current statement snapshot.
            fn ids(&self, txn: &mut Transaction) -> BTreeSet<i64> {
                let snap = txn.snapshot();
                let me = Me {
                    xid: txn.xid(),
                    cid: txn.command_id(),
                };
                self.heap
                    .scan_mvcc(snap, me, txn.tm())
                    .unwrap()
                    .map(|r| id_of(&r.unwrap().1))
                    .collect()
            }

            fn infomask(&self, tid: Tid) -> u16 {
                TupleHeader::decode(&self.heap.fetch(tid).unwrap().unwrap())
                    .unwrap()
                    .infomask
            }
        }

        fn desc() -> TupleDesc {
            TupleDesc::new(vec![DataType::Int8]).unwrap()
        }

        fn row(id: i64, xid: Xid, cid: CommandId) -> Vec<u8> {
            form_tuple(&desc(), &[Value::Int8(id)], xid, cid).unwrap()
        }

        fn id_of(t: &[u8]) -> i64 {
            match deform_tuple(&desc(), t).unwrap()[0] {
                Value::Int8(i) => i,
                _ => panic!("bad row"),
            }
        }

        fn set(ids: &[i64]) -> BTreeSet<i64> {
            ids.iter().copied().collect()
        }

        /// A committed row.
        fn committed_row(e: &Env, id: i64) -> Tid {
            let mut t = e.begin(Isolation::ReadCommitted);
            let tid = e.insert(&mut t, id);
            t.commit().unwrap();
            tid
        }

        #[test]
        fn insert_visibility_by_snapshot_and_command() {
            let e = env();
            let mut t1 = e.begin(Isolation::ReadCommitted);
            let mut rc = e.begin(Isolation::ReadCommitted);
            let mut si = e.begin(Isolation::SnapshotIsolation);
            assert!(e.ids(&mut si).is_empty()); // SI snapshot taken now
            e.insert(&mut t1, 1);
            assert!(e.ids(&mut t1).is_empty(), "current command's insert");
            t1.next_command();
            assert_eq!(e.ids(&mut t1), set(&[1]));
            rc.statement_snapshot();
            assert!(e.ids(&mut rc).is_empty(), "uncommitted");
            t1.commit().unwrap();
            assert!(e.ids(&mut rc).is_empty(), "same statement, same snapshot");
            rc.statement_snapshot();
            assert_eq!(e.ids(&mut rc), set(&[1]), "new statement sees the commit");
            si.statement_snapshot();
            assert!(e.ids(&mut si).is_empty(), "SI keeps its first snapshot");
        }

        #[test]
        fn aborted_rows_stay_invisible_and_get_hints() {
            let e = env();
            let mut t1 = e.begin(Isolation::ReadCommitted);
            let a = e.insert(&mut t1, 1);
            t1.abort().unwrap();
            let c = committed_row(&e, 2);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[2]));
            assert_ne!(e.infomask(a) & infomask::XMIN_INVALID, 0);
            assert_ne!(e.infomask(c) & infomask::XMIN_COMMITTED, 0);
        }

        #[test]
        fn concurrent_delete_waits_for_the_other_transaction() {
            for commit_first in [true, false] {
                let e = env();
                let tid = committed_row(&e, 1);
                let mut t1 = e.begin(Isolation::ReadCommitted);
                assert_eq!(e.heap.delete_mvcc(tid, &mut t1).unwrap(), TmResult::Ok(tid));
                let x1 = t1.xid().unwrap();
                let mut t2 = e.begin(Isolation::ReadCommitted);
                assert_eq!(
                    e.heap.delete_mvcc(tid, &mut t2).unwrap(),
                    TmResult::BeingModified(x1)
                );
                let r = std::thread::scope(|s| {
                    let h = s.spawn(|| e.heap.delete_waiting(tid, &mut t2).unwrap());
                    std::thread::sleep(Duration::from_millis(50));
                    if commit_first {
                        t1.commit().unwrap();
                    } else {
                        t1.abort().unwrap();
                    }
                    h.join().unwrap()
                });
                if commit_first {
                    assert_eq!(r, TmResult::Deleted { xmax: x1 });
                } else {
                    assert_eq!(r, TmResult::Ok(tid), "aborted xmax is overwritten");
                }
            }
        }

        #[test]
        fn snapshot_isolation_first_updater_wins() {
            let e = env();
            let tid = committed_row(&e, 1);
            let mut si = e.begin(Isolation::SnapshotIsolation);
            assert_eq!(e.ids(&mut si), set(&[1]));
            let mut t1 = e.begin(Isolation::ReadCommitted);
            let x1 = t1.write_xid().unwrap();
            e.heap
                .update_mvcc(tid, &row(10, x1, t1.command_id()), &mut t1, false)
                .unwrap();
            t1.commit().unwrap();
            let xs = si.write_xid().unwrap();
            let err = e
                .heap
                .update_waiting(tid, &row(20, xs, si.command_id()), &mut si, false)
                .unwrap_err();
            assert!(matches!(
                err,
                HeapError::Transaction(TransactionError::SerializationFailure)
            ));
        }

        #[test]
        fn read_committed_follows_update_chain() {
            let e = env();
            let tid = committed_row(&e, 1);
            let mut t1 = e.begin(Isolation::ReadCommitted);
            let x1 = t1.write_xid().unwrap();
            let TmResult::Ok(v2) = e
                .heap
                .update_mvcc(tid, &row(2, x1, t1.command_id()), &mut t1, false)
                .unwrap()
            else {
                panic!("update failed");
            };
            t1.commit().unwrap();

            let mut t2 = e.begin(Isolation::ReadCommitted);
            let x2 = t2.write_xid().unwrap();
            let r = e
                .heap
                .update_waiting(tid, &row(3, x2, t2.command_id()), &mut t2, false)
                .unwrap();
            assert_eq!(r, TmResult::Updated { ctid: v2, xmax: x1 });
            let latest = e.heap.latest_version(tid, t2.tm()).unwrap();
            assert_eq!(latest, Some(v2));
            let r = e
                .heap
                .update_waiting(v2, &row(3, x2, t2.command_id()), &mut t2, false)
                .unwrap();
            assert!(matches!(r, TmResult::Ok(_)));
            t2.commit().unwrap();
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[3]));
        }

        #[test]
        fn own_modifications_by_command() {
            let e = env();
            let tid = committed_row(&e, 1);
            let mut t = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.heap.delete_mvcc(tid, &mut t).unwrap(), TmResult::Ok(tid));
            assert_eq!(
                e.heap.delete_mvcc(tid, &mut t).unwrap(),
                TmResult::SelfModified
            );
            t.next_command();
            assert_eq!(
                e.heap.delete_mvcc(tid, &mut t).unwrap(),
                TmResult::Invisible
            );
            assert!(e.ids(&mut t).is_empty());
        }

        #[test]
        fn snapshots_hold_the_vacuum_horizon() {
            let e = env();
            let tm = e.engine.txn().clone();
            let mut si = e.begin(Isolation::SnapshotIsolation);
            let mut rc = e.begin(Isolation::ReadCommitted);
            si.statement_snapshot();
            rc.statement_snapshot();
            let held = tm.oldest_xmin();
            for i in 0..3 {
                committed_row(&e, i);
            }
            rc.statement_snapshot();
            si.statement_snapshot();
            assert_eq!(tm.oldest_xmin(), held, "SI keeps its first snapshot's xmin");
            si.commit().unwrap();
            rc.statement_snapshot();
            let advanced = tm.oldest_xmin();
            assert!(advanced > held, "RC moves its xmin with each statement");
            rc.commit().unwrap();
            assert_eq!(tm.oldest_xmin(), tm.next_xid(), "nothing holds it back");
        }

        fn header_at(e: &Env, tid: Tid) -> TupleHeader {
            TupleHeader::decode(&e.heap.fetch(tid).unwrap().unwrap()).unwrap()
        }

        #[test]
        fn vacuum_classification() {
            let e = env();
            let tm = e.engine.txn().clone();
            let live = committed_row(&e, 1);
            let deleted = committed_row(&e, 2);
            let recent = committed_row(&e, 3);
            let mut ab = e.begin(Isolation::ReadCommitted);
            let aborted = e.insert(&mut ab, 4);
            ab.abort().unwrap();
            let mut d = e.begin(Isolation::ReadCommitted);
            e.heap.delete_mvcc(deleted, &mut d).unwrap();
            d.commit().unwrap();
            let mut holder = e.begin(Isolation::SnapshotIsolation);
            holder.statement_snapshot(); // sees row 3 as live from here on
            let mut d = e.begin(Isolation::ReadCommitted);
            e.heap.delete_mvcc(recent, &mut d).unwrap();
            d.commit().unwrap();
            let mut running = e.begin(Isolation::ReadCommitted);
            let ins = e.insert(&mut running, 5);
            let mut del = e.begin(Isolation::ReadCommitted);
            let pending = committed_row(&e, 6);
            e.heap.delete_mvcc(pending, &mut del).unwrap();

            let h = tm.oldest_xmin();
            let st = |tid| satisfies_vacuum(&header_at(&e, tid), h, tm.as_ref()).unwrap();
            assert_eq!(st(live), VacuumState::Live);
            assert_eq!(st(deleted), VacuumState::Dead);
            assert_eq!(st(recent), VacuumState::RecentlyDead);
            assert_eq!(st(aborted), VacuumState::Dead);
            assert_eq!(st(ins), VacuumState::InsertInProgress);
            assert_eq!(st(pending), VacuumState::DeleteInProgress);
            holder.commit().unwrap();
            running.commit().unwrap();
            del.commit().unwrap();
            let h = tm.oldest_xmin();
            let st = |tid| satisfies_vacuum(&header_at(&e, tid), h, tm.as_ref()).unwrap();
            assert_eq!(
                st(recent),
                VacuumState::Dead,
                "no snapshot holds it any more"
            );
        }

        /// Updates the row at `tid` to `id` in a transaction of its own.
        fn update_committed(e: &Env, tid: Tid, id: i64) -> Tid {
            let mut t = e.begin(Isolation::ReadCommitted);
            let x = t.write_xid().unwrap();
            let TmResult::Ok(n) = e
                .heap
                .update_mvcc(tid, &row(id, x, t.command_id()), &mut t, false)
                .unwrap()
            else {
                panic!("not updated");
            };
            t.commit().unwrap();
            n
        }

        fn page_flags_of(e: &Env, blk: BlockNumber) -> u16 {
            let pin = e.engine.pool().fetch(BufferTag { rel: REL, blk }).unwrap();
            page::flags(&pin.read())
        }

        fn prune_records(mem: &Arc<MemBackend>) -> usize {
            super::records(mem)
                .into_iter()
                .filter(|(_, r)| r.rmgr == RmgrId::Heap && r.info == info::PRUNE)
                .count()
        }

        /// How many versions of the row in this module fit on an empty
        /// page without pruning.
        fn versions_per_page() -> usize {
            let size = row(0, Xid(1), CommandId(0))
                .len()
                .next_multiple_of(crate::storage::slotted::ITEM_ALIGN)
                + crate::storage::slotted::LINE_POINTER_SIZE;
            (crate::storage::page::PAGE_SIZE - crate::storage::page::PAGE_HEADER_SIZE) / size
        }

        #[test]
        fn a_row_updated_many_times_stays_on_its_page_until_the_slot_limit() {
            let e = env();
            let fit = versions_per_page();
            assert!(
                fit < usize::from(PRUNE_MAX_SLOTS),
                "the test needs pruning to matter"
            );
            let mut tid = committed_row(&e, 0);
            let mut on_first = 0;
            for i in 1..=600 {
                tid = update_committed(&e, tid, i);
                if tid.blk == BlockNumber(0) {
                    on_first += 1;
                }
            }
            // Pruned on the way: the first page takes versions until it has
            // PRUNE_MAX_SLOTS line pointers, far more than fit unpruned.
            assert!(
                on_first >= usize::from(PRUNE_MAX_SLOTS) - 1,
                "{on_first} updates on the first page ({fit} fit unpruned)"
            );
            assert!(e.heap.nblocks().unwrap() < 600_u32.div_ceil(fit as u32));
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[600]));
            drop(r);
            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            assert!(prune_records(&mem) > 0);

            // Recovery replays the prunes: the same row, and the page is
            // marked prunable again by the replayed updates.
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[600]));
            drop(r);
            assert_ne!(page_flags_of(&e, tid.blk) & page_flags::PRUNABLE, 0);
            for i in 601..=700 {
                tid = update_committed(&e, tid, i);
            }
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[700]));
        }

        #[test]
        fn an_update_keeps_the_versions_an_open_snapshot_sees() {
            let e = env();
            let fit = versions_per_page();
            let mut tid = committed_row(&e, 0);
            let mut old = e.begin(Isolation::SnapshotIsolation);
            assert_eq!(e.ids(&mut old), set(&[0]));
            // Enough versions to fill more than a page, with the last page
            // half full.
            let n = fit + fit / 2;
            for i in 1..=n {
                tid = update_committed(&e, tid, i as i64);
            }
            // Nothing could be pruned: the versions moved on to a new page.
            assert_eq!(e.heap.nblocks().unwrap(), 2);
            assert_eq!(e.ids(&mut old), set(&[0]));
            drop(old);
            // With the snapshot gone, the last page is pruned as it fills:
            // more versions than its free space holds go there.
            let last = tid.blk;
            for i in 1..=fit {
                tid = update_committed(&e, tid, (n + i) as i64);
                assert_eq!(tid.blk, last, "update {i} after the snapshot left the page");
            }
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[(n + fit) as i64]));
        }

        #[test]
        fn the_prunable_flag_follows_deletes_and_prunes() {
            let e = env();
            let tm = e.engine.txn().clone();
            let a = committed_row(&e, 1);
            let b = committed_row(&e, 2);
            let blk = a.blk;
            assert_eq!(page_flags_of(&e, blk), 0, "inserts only");

            // A deletion marks the page; a prune that leaves something that
            // may still die (the deleter is running) keeps the mark.
            let mut d = e.begin(Isolation::ReadCommitted);
            e.heap.delete_mvcc(a, &mut d).unwrap();
            assert_eq!(page_flags_of(&e, blk), page_flags::PRUNABLE);
            e.heap
                .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                .unwrap();
            assert_eq!(page_flags_of(&e, blk), page_flags::PRUNABLE);

            // A rolled-back deletion leaves nothing to prune: the mark goes.
            d.abort().unwrap();
            e.heap
                .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                .unwrap();
            assert_eq!(page_flags_of(&e, blk), 0);

            // A committed one is pruned, and the mark goes with it.
            let mut d = e.begin(Isolation::ReadCommitted);
            e.heap.delete_mvcc(b, &mut d).unwrap();
            d.commit().unwrap();
            let p = e
                .heap
                .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                .unwrap();
            assert_eq!(p.dead, vec![b]);
            assert_eq!(page_flags_of(&e, blk), 0);
        }

        #[test]
        fn prune_frees_space_and_survives_crash() {
            let e = env();
            let tm = e.engine.txn().clone();
            let tids: Vec<Tid> = (0..40).map(|i| committed_row(&e, i)).collect();
            let mut d = e.begin(Isolation::ReadCommitted);
            for &t in tids.iter().step_by(2) {
                e.heap.delete_mvcc(t, &mut d).unwrap();
            }
            let deleter = d.xid().unwrap();
            d.commit().unwrap();
            let blk = tids[0].blk;
            let free = |e: &Env| {
                let pin = e.engine.pool().fetch(BufferTag { rel: REL, blk }).unwrap();
                let page = pin.read();
                SlottedPage::open(&page[..]).unwrap().free_space()
            };
            let before = free(&e);
            let dead = e
                .heap
                .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                .unwrap()
                .dead;
            assert_eq!(dead.len(), 20);
            assert!(free(&e) > before);
            assert!(dead.iter().all(|t| e.heap.fetch(*t).unwrap().is_none()));
            let mut r = e.begin(Isolation::ReadCommitted);
            let want: BTreeSet<i64> = (0..40).filter(|i| i % 2 == 1).collect();
            assert_eq!(e.ids(&mut r), want);
            drop(r);
            // Pruning again finds the same DEAD slots and logs nothing new.
            assert_eq!(
                e.heap
                    .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                    .unwrap()
                    .dead,
                dead
            );

            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            // The one PRUNE record names the deleter: a reader's snapshot
            // that does not see it as finished needs the removed rows.
            let prunes: Vec<_> = super::records(&mem)
                .into_iter()
                .filter(|(_, r)| r.rmgr == RmgrId::Heap && r.info == info::PRUNE)
                .collect();
            assert_eq!(prunes.len(), 1);
            assert_eq!(prune_conflict_xid(&prunes[0].1), Some(deleter));
            assert_eq!(
                prune_conflict_xid(&Record::new(RmgrId::Heap, info::PRUNE)),
                None
            );
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), want);
            let tm = e.engine.txn().clone();
            assert_eq!(
                e.heap
                    .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                    .unwrap()
                    .dead,
                dead
            );
        }

        #[test]
        fn vacuumed_space_is_reused_through_the_fsm() {
            let e = env();
            let tm = e.engine.txn().clone();
            let tids: Vec<Tid> = (0..800).map(|i| committed_row(&e, i)).collect();
            let blocks = e.heap.nblocks().unwrap();
            assert!(blocks > 2);
            // Delete every row of block 0, then vacuum it (no indexes).
            let victims: Vec<Tid> = tids.iter().copied().filter(|t| t.blk.0 == 0).collect();
            let mut d = e.begin(Isolation::ReadCommitted);
            for &t in &victims {
                e.heap.delete_mvcc(t, &mut d).unwrap();
            }
            d.commit().unwrap();
            let dead = e
                .heap
                .prune_page(BlockNumber(0), tm.oldest_xmin(), tm.as_ref())
                .unwrap()
                .dead;
            assert_eq!(dead.len(), victims.len());
            let slots: Vec<SlotId> = dead.iter().map(|t| t.slot).collect();
            assert_eq!(
                e.heap.vacuum_page(BlockNumber(0), &slots).unwrap(),
                slots.len()
            );
            assert_eq!(
                e.heap.vacuum_page(BlockNumber(0), &slots).unwrap(),
                0,
                "already unused"
            );

            // Re-inserting as many rows fills the last block's remainder,
            // then block 0 through the FSM, without extending the heap.
            let placed: Vec<Tid> = (0..victims.len() as i64)
                .map(|i| committed_row(&e, 10_000 + i))
                .collect();
            assert!(
                placed.iter().any(|t| t.blk == BlockNumber(0)),
                "space in block 0 reused"
            );
            assert_eq!(e.heap.nblocks().unwrap(), blocks, "no extension needed");

            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r).len(), 800, "same row count after crash");
        }

        fn update_hot(e: &Env, tid: Tid, id: i64) -> Tid {
            let mut t = e.begin(Isolation::ReadCommitted);
            let x = t.write_xid().unwrap();
            let TmResult::Ok(n) = e
                .heap
                .update_mvcc(tid, &row(id, x, t.command_id()), &mut t, true)
                .unwrap()
            else {
                panic!("not updated");
            };
            t.commit().unwrap();
            n
        }

        /// The version of the chain at `tid` `txn` sees, with its id.
        fn visible(e: &Env, txn: &mut Transaction, tid: Tid) -> Option<(Tid, i64)> {
            let snap = txn.snapshot();
            let me = Me {
                xid: txn.xid(),
                cid: txn.command_id(),
            };
            e.heap
                .fetch_visible(tid, &snap, &me, txn.tm())
                .unwrap()
                .map(|(t, b)| (t, id_of(&b)))
        }

        fn lp_state(e: &Env, tid: Tid) -> Option<crate::storage::slotted::ItemState> {
            let pin = e
                .engine
                .pool()
                .fetch(BufferTag {
                    rel: REL,
                    blk: tid.blk,
                })
                .unwrap();
            let page = pin.read();
            SlottedPage::open(&page[..])
                .unwrap()
                .item_id(tid.slot)
                .map(|id| id.state)
        }

        fn prune(e: &Env, blk: BlockNumber) -> Vec<Tid> {
            let tm = e.engine.txn().clone();
            e.heap
                .prune_page(blk, tm.oldest_xmin(), tm.as_ref())
                .unwrap()
                .dead
        }

        #[test]
        fn chains_fetched_together_are_those_fetched_alone() {
            let e = env();
            let roots: Vec<Tid> = (0..6).map(|i| committed_row(&e, i)).collect();
            let mut old = e.begin(Isolation::SnapshotIsolation);
            assert_eq!(e.ids(&mut old).len(), 6);
            // One updated twice, one deleted, and a slot that
            // does not exist.
            let v = update_hot(&e, roots[1], 11);
            update_hot(&e, v, 12);
            let mut t = e.begin(Isolation::ReadCommitted);
            assert!(matches!(
                e.heap.delete_mvcc(roots[3], &mut t),
                Ok(TmResult::Ok(_))
            ));
            t.commit().unwrap();
            let mut new = e.begin(Isolation::ReadCommitted);
            let mut slots: Vec<SlotId> = roots.iter().rev().map(|t| t.slot).collect();
            slots.push(SlotId(99));
            for txn in [&mut old, &mut new] {
                let snap = txn.snapshot();
                let me = Me {
                    xid: txn.xid(),
                    cid: txn.command_id(),
                };
                let blk = roots[0].blk;
                let mut out = PageRows::default();
                let mut from = Vec::new();
                e.heap
                    .fetch_visible_into(blk, slots.clone(), &snap, &me, txn.tm(), &mut out, |i| {
                        from.push(i);
                    })
                    .unwrap();
                let together: Vec<_> = (0..out.len())
                    .map(|i| out.get(i).map(|(t, b)| (from[i], t, id_of(b))).unwrap())
                    .collect();
                let alone: Vec<_> = (slots.iter().enumerate())
                    .filter_map(|(i, &slot)| {
                        visible(&e, txn, Tid { blk, slot }).map(|(t, id)| (i, t, id))
                    })
                    .collect();
                assert_eq!(together, alone);
                assert!(together.len() >= 5);
            }
        }

        #[test]
        fn hot_updates_form_a_chain_its_root_leads_through() {
            use crate::storage::slotted::ItemState;
            let e = env();
            let root = committed_row(&e, 0);
            let mut old = e.begin(Isolation::SnapshotIsolation);
            assert_eq!(e.ids(&mut old), set(&[0]));
            let v1 = update_hot(&e, root, 1);
            let v2 = update_hot(&e, v1, 2);
            assert_eq!((v1.blk, v2.blk), (root.blk, root.blk));
            let flags = |t| e.infomask(t) & (infomask::HOT_UPDATED | infomask::HEAP_ONLY);
            assert_eq!(flags(root), infomask::HOT_UPDATED);
            assert_eq!(flags(v1), infomask::HOT_UPDATED | infomask::HEAP_ONLY);
            assert_eq!(flags(v2), infomask::HEAP_ONLY);
            assert_eq!(e.heap.chain(root).unwrap().len(), 3);

            // Each snapshot finds its version from the root.
            let mut now = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut old, root), Some((root, 0)));
            assert_eq!(visible(&e, &mut now, root), Some((v2, 2)));
            assert!(prune(&e, root.blk).is_empty());
            assert_eq!(lp_state(&e, root), Some(ItemState::Normal), "old snapshot");
            drop(old);

            // Pruned: the root redirects to the live version, the removed
            // heap-only version's slot is free at once (no DEAD pointer).
            assert!(prune(&e, root.blk).is_empty());
            assert_eq!(lp_state(&e, root), Some(ItemState::Redirect));
            assert_eq!(lp_state(&e, v1), Some(ItemState::Unused));
            now.statement_snapshot();
            assert_eq!(visible(&e, &mut now, root), Some((v2, 2)));
            let other = committed_row(&e, 9);
            assert_eq!(other, v1, "the freed slot is reused");
            assert_eq!(visible(&e, &mut now, root), Some((v2, 2)));
            assert_eq!(
                visible(&e, &mut now, other),
                None,
                "inserted after the snapshot"
            );
            drop(now);

            // Recovery rebuilds the redirect; deleting the row then leaves
            // the root DEAD for vacuum to take out of indexes.
            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut r, root), Some((v2, 2)));
            assert_eq!(e.ids(&mut r), set(&[2, 9]));
            drop(r);
            let mut d = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.heap.delete_mvcc(v2, &mut d).unwrap(), TmResult::Ok(v2));
            d.commit().unwrap();
            assert_eq!(prune(&e, root.blk), vec![root]);
            // Unused, or gone with the line pointers past the last item.
            assert!(matches!(lp_state(&e, v2), None | Some(ItemState::Unused)));
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut r, root), None);
            assert_eq!(e.ids(&mut r), set(&[9]));
        }

        #[test]
        fn an_aborted_hot_update_is_skipped_and_pruned() {
            use crate::storage::slotted::ItemState;
            let e = env();
            let root = committed_row(&e, 0);
            let mut t = e.begin(Isolation::ReadCommitted);
            let x = t.write_xid().unwrap();
            let TmResult::Ok(orphan) = e
                .heap
                .update_mvcc(root, &row(1, x, t.command_id()), &mut t, true)
                .unwrap()
            else {
                panic!("not updated");
            };
            t.abort().unwrap();
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut r, root), Some((root, 0)));
            drop(r);

            // A later update overwrites the aborted one's link; the orphan,
            // which no chain reaches, is removed by the prune.
            let v = update_hot(&e, root, 2);
            assert_ne!(v, orphan);
            assert!(prune(&e, root.blk).is_empty());
            assert_eq!(lp_state(&e, orphan), Some(ItemState::Unused));
            assert_eq!(lp_state(&e, root), Some(ItemState::Redirect));
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut r, root), Some((v, 2)));

            // A delete after an aborted update points ctid back at itself
            // and drops the HOT flag (it is a delete, not an update).
            let other = committed_row(&e, 5);
            let mut t = e.begin(Isolation::ReadCommitted);
            let x = t.write_xid().unwrap();
            e.heap
                .update_mvcc(other, &row(6, x, t.command_id()), &mut t, true)
                .unwrap();
            t.abort().unwrap();
            let mut d = e.begin(Isolation::ReadCommitted);
            assert_eq!(
                e.heap.delete_mvcc(other, &mut d).unwrap(),
                TmResult::Ok(other)
            );
            let h = TupleHeader::decode(&e.heap.fetch(other).unwrap().unwrap()).unwrap();
            assert_eq!(h.ctid, other);
            assert_eq!(h.infomask & infomask::HOT_UPDATED, 0);
            let xd = d.xid().unwrap();
            d.commit().unwrap();
            let mut later = e.begin(Isolation::ReadCommitted);
            let xl = later.write_xid().unwrap();
            assert_eq!(
                e.heap
                    .update_mvcc(other, &row(7, xl, later.command_id()), &mut later, true)
                    .unwrap(),
                TmResult::Deleted { xmax: xd }
            );
        }

        #[test]
        fn a_row_hot_updated_many_times_stays_on_its_page() {
            let e = env();
            let fit = versions_per_page();
            let root = committed_row(&e, 0);
            let mut tid = root;
            for i in 1..=(4 * fit as i64) {
                tid = update_hot(&e, tid, i);
            }
            assert_eq!(e.heap.nblocks().unwrap(), 1);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[4 * fit as i64]));
            assert_eq!(visible(&e, &mut r, root), Some((tid, 4 * fit as i64)));
            drop(r);
            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(visible(&e, &mut r, root), Some((tid, 4 * fit as i64)));
        }

        #[test]
        fn rollback_to_savepoint_undoes_inserts_updates_and_deletes() {
            use crate::storage::slotted::ItemState;
            let e = env();
            let r1 = committed_row(&e, 1);
            let r2 = committed_row(&e, 2);
            let r3 = committed_row(&e, 3);
            let mut t = e.begin(Isolation::ReadCommitted);
            e.insert(&mut t, 10);
            t.savepoint("a");
            let killed = e.insert(&mut t, 11);
            let moved = e.update(&mut t, r1, 101, false);
            let hot = e.update(&mut t, r2, 102, true);
            assert_eq!(e.heap.delete_mvcc(r3, &mut t).unwrap(), TmResult::Ok(r3));
            t.next_command();
            assert_eq!(e.ids(&mut t), set(&[10, 11, 101, 102]));
            e.rollback_to(&mut t, "a");
            assert_eq!(e.ids(&mut t), set(&[1, 2, 3, 10]));
            assert_eq!(visible(&e, &mut t, r2), Some((r2, 2)), "HOT chain cut");
            for tid in [r1, r2, r3] {
                let h = TupleHeader::decode(&e.heap.fetch(tid).unwrap().unwrap()).unwrap();
                assert_eq!((h.xmax, h.ctid), (Xid::INVALID, tid));
                assert_eq!(h.infomask & infomask::HOT_UPDATED, 0);
            }
            for tid in [killed, moved, hot] {
                let h = TupleHeader::decode(&e.heap.fetch(tid).unwrap().unwrap()).unwrap();
                assert_eq!(h.xmin, Xid::INVALID);
                assert_ne!(h.infomask & infomask::XMIN_INVALID, 0);
            }
            // The savepoint stays: the rows can change again and be rolled
            // back again.
            let again = e.update(&mut t, r1, 201, true);
            t.next_command();
            assert_eq!(e.ids(&mut t), set(&[2, 3, 10, 201]));
            e.rollback_to(&mut t, "a");
            assert_eq!(e.ids(&mut t), set(&[1, 2, 3, 10]));
            let kept = e.update(&mut t, r3, 303, true);
            t.commit().unwrap();
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[1, 2, 10, 303]));
            assert_eq!(visible(&e, &mut r, r3), Some((kept, 303)));
            drop(r);
            // Killed versions are dead to pruning at once: the heap-only
            // ones no chain reaches become unused, the others DEAD.
            let dead = prune(&e, r1.blk);
            for tid in [hot, again] {
                assert_eq!(lp_state(&e, tid), Some(ItemState::Unused), "{tid:?}");
            }
            for tid in [killed, moved] {
                if tid.blk == r1.blk {
                    assert!(dead.contains(&tid), "{tid:?}");
                }
            }
            // The undo is redone after a crash.
            e.engine.wal().flush_all();
            let mem = e.mem.clone();
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[1, 2, 10, 303]));
        }

        #[test]
        fn nested_savepoints_release_and_rollback() {
            let e = env();
            let mut t = e.begin(Isolation::ReadCommitted);
            assert!(!t.has_savepoints());
            e.insert(&mut t, 1); // no savepoint: nothing recorded
            t.savepoint("a");
            e.insert(&mut t, 2);
            t.savepoint("b");
            e.insert(&mut t, 3);
            t.release_savepoint("b").unwrap(); // 3 now belongs to "a"
            assert!(matches!(
                crate::access::undo::rollback_to_savepoint(e.engine.pool(), &mut t, "b"),
                Err(HeapError::Transaction(TransactionError::NoSavepoint(n))) if n == "b"
            ));
            t.savepoint("c");
            e.insert(&mut t, 4);
            e.rollback_to(&mut t, "c");
            assert_eq!(e.ids(&mut t), set(&[1, 2, 3]));
            e.rollback_to(&mut t, "a");
            assert_eq!(e.ids(&mut t), set(&[1]));
            // A name used twice: the newer one hides the older.
            t.savepoint("x");
            e.insert(&mut t, 5);
            t.savepoint("x");
            e.insert(&mut t, 6);
            e.rollback_to(&mut t, "x");
            assert_eq!(e.ids(&mut t), set(&[1, 5]));
            t.release_savepoint("x").unwrap();
            e.rollback_to(&mut t, "x");
            assert_eq!(e.ids(&mut t), set(&[1]));
            // Releasing the outermost savepoint stops recording.
            t.release_savepoint("a").unwrap();
            assert!(!t.has_savepoints());
            e.insert(&mut t, 7);
            t.commit().unwrap();
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[1, 7]));
        }

        #[test]
        fn a_rolled_back_insert_never_becomes_visible_or_blocks_others() {
            let e = env();
            let mut t = e.begin(Isolation::ReadCommitted);
            let x = t.write_xid().unwrap();
            t.savepoint("a");
            let tid = e.insert(&mut t, 1);
            e.rollback_to(&mut t, "a");
            // A unique check ignores it, though its transaction runs on.
            let tm = e.engine.txn().clone();
            assert!(matches!(
                e.heap
                    .unique_check(tid, None, tm.as_ref(), &|_| true)
                    .unwrap(),
                crate::access::btree::UniqueCheck::Ignore
            ));
            assert!(tm.is_running(x));
            // A crash after the rollback, before the end: still invisible.
            committed_row(&e, 2); // flushes WAL past the undo
            let mem = e.mem.clone();
            std::mem::forget(t);
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[2]));
        }

        #[test]
        fn rollback_to_savepoint_counts_and_catalog_generation() {
            use std::sync::atomic::{AtomicU64, Ordering};
            let e = env();
            let stats = Arc::new(crate::stats::StatsCollector::new());
            let generation = Arc::new(AtomicU64::new(0));
            let mut t = e.begin(Isolation::ReadCommitted).with_stats(stats.clone());
            e.insert(&mut t, 1);
            t.count_insert(REL.0);
            t.mark_catalog_changed(&generation);
            t.savepoint("a");
            e.rollback_to(&mut t, "a");
            assert_eq!(generation.load(Ordering::Acquire), 0, "no change since");
            e.insert(&mut t, 2);
            t.count_insert(REL.0);
            t.mark_catalog_changed(&generation);
            e.rollback_to(&mut t, "a");
            assert_eq!(generation.load(Ordering::Acquire), 1, "plans rebuilt");
            let s = stats.get(REL.0);
            assert_eq!((s.n_tup_ins, s.n_dead_tup), (1, 1), "counted as aborted");
            t.commit().unwrap();
            let s = stats.get(REL.0);
            assert_eq!((s.n_tup_ins, s.n_live_tup, s.n_dead_tup), (2, 1, 1));
            assert_eq!(generation.load(Ordering::Acquire), 2);
        }

        #[test]
        fn uncommitted_rows_are_invisible_after_crash() {
            let e = env();
            committed_row(&e, 1);
            let mut open = e.begin(Isolation::ReadCommitted);
            e.insert(&mut open, 2);
            let open_xid = open.xid().unwrap();
            let mem = e.mem.clone();
            committed_row(&e, 3); // flushes WAL past the uncommitted insert
            std::mem::forget(open); // crash: no abort record
            drop(e);
            let e = start(&mem);
            let mut r = e.begin(Isolation::ReadCommitted);
            assert_eq!(e.ids(&mut r), set(&[1, 3]));
            assert!(
                e.engine.txn().next_xid() > open_xid,
                "xid that wrote a row is not reused"
            );
        }
    }

    #[test]
    fn rejects_malformed_tuple() {
        let (_pool, heap) = setup(2);
        assert!(matches!(
            heap.insert(&[1, 2, 3]),
            Err(HeapError::Tuple(TupleError::Corrupt(_)))
        ));
    }
}
