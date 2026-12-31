//! Buffer pool core: frames, mapping table, pin/unpin, page loading,
//! clock-sweep replacement, and the flush path.
//!
//! Frames that have never held a page (or lost it after a failed read) are
//! kept on a free list. When it is empty, clock-sweep picks a victim: an
//! unpinned frame whose usage count has decayed to zero.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use parking_lot::{Condvar, Mutex, RwLock};

use super::control::{FlushControl, run_pages};
use super::guard::PinGuard;
use super::{BufferError, Result};
use crate::stats::wait::{WaitCounter, WaitEventStats};
use crate::storage::backend::RelFileId;
use crate::storage::disk::DiskManager;
use crate::storage::page::{BlockNumber, Lsn, PAGE_SIZE, page_lsn};
use crate::storage::{AlignedBuf, ArenaBuf, PageArena};
use crate::wal::Wal;

/// Number of mapping table partitions (PostgreSQL uses 128).
pub const NUM_PARTITIONS: usize = 16;

/// Upper bound of a frame's usage count (PostgreSQL's BM_MAX_USAGE_COUNT).
pub const MAX_USAGE_COUNT: u8 = 5;

/// Identity of a page: relation file and block number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferTag {
    pub rel: RelFileId,
    pub blk: BlockNumber,
}

/// Result of a flush request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushOutcome {
    /// The page was written.
    Written,
    /// Nothing to write (clean or not resident).
    Clean,
    /// [`FlushControl::may_flush`] refused; the page stays dirty.
    Deferred,
}

/// Counts from a bulk flush.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlushStats {
    /// Pages written.
    pub written: usize,
    /// Dirty pages that [`FlushControl::may_flush`] refused.
    pub deferred: usize,
}

/// Most pages a bulk flush writes in one write (128 kB, PostgreSQL's
/// `io_combine_limit` default).
pub const MAX_COMBINE: usize = 16;

/// Threads a bulk flush writes with once it has [`PARALLEL_MIN_PAGES`]
/// dirty pages. Scattered 8 kB O_DIRECT writes overlap in the device: on
/// the dev VM one thread took 1.2 ms a page, four 0.53 ms, eight 0.47 ms
/// (PostgreSQL 18 leaves this to the kernel's writeback or its
/// `io_workers`, 3 by default).
pub const FLUSH_WORKERS: usize = 4;
/// Fewer dirty pages than this are written by the calling thread alone.
pub const PARALLEL_MIN_PAGES: usize = 256;

/// Result of staging a frame for writing.
enum Staged {
    /// Copied out and marked clean; `lsn` is the copy's page LSN.
    Copied {
        tag: BufferTag,
        lsn: Lsn,
    },
    Clean,
    Deferred,
}

/// State of a bulk flush: the run of consecutive pages staged in `buf`
/// (still pinned) and what was written so far.
struct BulkFlush {
    buf: AlignedBuf,
    run: Vec<(BufferTag, FrameId)>,
    /// Highest page LSN in the run.
    lsn: Lsn,
    stats: FlushStats,
    rels: HashSet<RelFileId>,
}

/// How a newly mapped frame gets its contents.
#[derive(Debug, Clone, Copy)]
enum Fill {
    /// Read the page from disk (and verify it).
    Read,
    /// Zero-fill; the block was just appended as an all-zero page.
    Zero,
}

/// Index of a frame in the pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameId(usize);

/// Per-frame bookkeeping, protected by the frame header lock.
#[derive(Debug, Default)]
pub(super) struct FrameHeader {
    /// Page held by the frame; `None` while free.
    tag: Option<BufferTag>,
    pin_count: u32,
    usage_count: u8,
    /// Modified since last written.
    pub(super) dirty: bool,
    /// Page bytes are loaded and usable.
    valid: bool,
    /// A thread is reading the page in; others wait on `io_done`.
    io_in_progress: bool,
}

/// One buffer slot.
#[derive(Debug)]
pub(super) struct Frame {
    pub(super) content: RwLock<ArenaBuf>,
    pub(super) hdr: Mutex<FrameHeader>,
    io_done: Condvar,
}

/// Outcome of trying to map a new tag onto a pinned frame.
enum Replace {
    Installed,
    /// The new tag was mapped by another thread meanwhile.
    AlreadyPresent,
    /// The victim was pinned or dirtied again meanwhile.
    VictimBusy,
}

type Partition = HashMap<BufferTag, FrameId>;

/// Fixed-size cache of pages over a [`DiskManager`].
#[derive(Debug)]
pub struct BufferPool {
    frames: Box<[Frame]>,
    table: [RwLock<Partition>; NUM_PARTITIONS],
    free_list: Mutex<Vec<FrameId>>,
    clock_hand: AtomicUsize,
    disk: Arc<DiskManager>,
    control: Arc<dyn FlushControl>,
    /// WAL to flush before writing a page (WAL-before-data); `None` for
    /// unlogged use (tests of the pool itself).
    wal: Option<Arc<Wal>>,
    /// Free space of heap blocks (advisory, in memory).
    fsm: super::fsm::FreeSpaceMap,
    /// A read-only pool's pages come from here instead of the disk.
    source: Option<Arc<dyn super::PageSource>>,
    /// Page reads on a miss.
    read_waits: WaitCounter,
    /// Dirty victims written by the session that needed the frame.
    evict_waits: WaitCounter,
    /// Frames pinned by reads ahead now (see [`BufferPool::read_run`]).
    run_frames: AtomicUsize,
}

impl BufferPool {
    /// Allocates a pool of `nframes` pages.
    pub fn new(
        nframes: usize,
        disk: Arc<DiskManager>,
        control: Arc<dyn FlushControl>,
    ) -> Result<Self> {
        if nframes == 0 {
            return Err(BufferError::InvalidPoolSize);
        }
        let frames = PageArena::split(nframes, PAGE_SIZE)?
            .into_iter()
            .map(|buf| Frame {
                content: RwLock::new(buf),
                hdr: Mutex::new(FrameHeader::default()),
                io_done: Condvar::new(),
            })
            .collect::<Box<[Frame]>>();
        // Pop order: frame 0 first.
        let free_list = (0..nframes).rev().map(FrameId).collect();
        Ok(Self {
            frames,
            table: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            free_list: Mutex::new(free_list),
            clock_hand: AtomicUsize::new(0),
            disk,
            control,
            wal: None,
            fsm: super::fsm::FreeSpaceMap::default(),
            source: None,
            read_waits: WaitCounter::default(),
            evict_waits: WaitCounter::default(),
            run_frames: AtomicUsize::new(0),
        })
    }

    /// Cumulative waits for page I/O: reads on a miss (PostgreSQL's IO
    /// DataFileRead) and writes of dirty victims, including the WAL
    /// flush before them (DataFileWrite; the checkpointer's and
    /// background writer's writes are not counted: no session waits).
    pub fn wait_stats(&self) -> Vec<WaitEventStats> {
        vec![
            WaitEventStats {
                event_type: "IO",
                event: "DataFileRead",
                totals: self.read_waits.totals(),
            },
            WaitEventStats {
                event_type: "IO",
                event: "DataFileWrite",
                totals: self.evict_waits.totals(),
            },
        ]
    }

    /// Makes the pool read-only (a reader node's): pages are loaded from
    /// `source`, marking a page dirty does nothing, and nothing is ever
    /// written. Changes made to a page in memory (replay by
    /// [`BufferPool::apply_if_resident`], hint bits) last until the page
    /// is evicted.
    pub fn with_source(mut self, source: Arc<dyn super::PageSource>) -> Self {
        self.source = Some(source);
        self
    }

    /// Whether the pool never writes (see [`BufferPool::with_source`]).
    pub fn read_only(&self) -> bool {
        self.source.is_some()
    }

    /// Runs `f` on the page `tag` under its exclusive content lock if the
    /// page is resident (waiting for a load in progress); `None` if it is
    /// not. The page is not marked dirty.
    ///
    /// A reader node replays a record on the pages it holds this way; the
    /// pages it does not hold are replayed when they are loaded. The
    /// caller must hold no content lock.
    pub fn apply_if_resident<T>(
        &self,
        tag: BufferTag,
        f: impl FnOnce(&mut [u8]) -> T,
    ) -> Option<T> {
        let fid = self.pin_resident(tag, false)?;
        let out = self.wait_until_loaded(fid, tag).then(|| {
            let mut page = self.frame(fid).content.write();
            f(&mut page)
        });
        self.unpin(fid);
        out
    }

    /// Attaches the WAL: pages are written only after the WAL is flushed up
    /// to their LSN, and modifications are expected to be logged.
    /// Replaces the flush control: the start hands its replay pool, with
    /// the replayed pages, over to the engine (DESIGN r40).
    pub fn with_control(mut self, control: Arc<dyn FlushControl>) -> Self {
        self.control = control;
        self
    }

    /// Dirty pages now.
    pub fn dirty_count(&self) -> usize {
        self.frames.iter().filter(|f| f.hdr.lock().dirty).count()
    }

    pub fn with_wal(mut self, wal: Arc<Wal>) -> Self {
        self.wal = Some(wal);
        self
    }

    /// Current fencing token (from the flush control).
    pub fn fence_token(&self) -> crate::storage::backend::FenceToken {
        self.control.fence_token()
    }

    /// Free space map shared by everyone using this pool.
    pub fn fsm(&self) -> &super::fsm::FreeSpaceMap {
        &self.fsm
    }

    /// The attached WAL, if any.
    pub fn wal(&self) -> Option<&Arc<Wal>> {
        self.wal.as_ref()
    }

    /// Number of frames.
    pub fn capacity(&self) -> usize {
        self.frames.len()
    }

    /// Pins the page `tag`, reading it from disk if it is not resident.
    pub fn fetch(&self, tag: BufferTag) -> Result<PinGuard<'_>> {
        self.pin_or_load(tag, Fill::Read)
    }

    /// Pins `tag` without reading it from disk if it is not resident (the
    /// frame is zero-filled). For recovery of blocks whose WAL record
    /// rebuilds the whole page (full image or will-init), so a torn page on
    /// disk is never read (PostgreSQL's `RBM_ZERO_AND_LOCK`).
    pub fn fetch_for_overwrite(&self, tag: BufferTag) -> Result<PinGuard<'_>> {
        self.pin_or_load(tag, Fill::Zero)
    }

    /// Appends a new block to `rel` and returns it pinned.
    ///
    /// The block is added to the file as an all-zero page and the frame is
    /// zero-filled without reading it back (PostgreSQL's
    /// `ExtendBufferedRel`). The caller initializes the page and marks it
    /// dirty.
    pub fn extend(&self, rel: RelFileId) -> Result<(BlockNumber, PinGuard<'_>)> {
        if self.read_only() {
            return Err(BufferError::ReadOnly);
        }
        let blk = self.disk.extend(rel, self.control.fence_token())?;
        let pin = self.pin_or_load(BufferTag { rel, blk }, Fill::Zero)?;
        Ok((blk, pin))
    }

    /// Appends `count` new blocks to `rel` in one request and returns the
    /// first of them, pinned. The others are in the pool too, so that using
    /// them soon reads nothing. At most an eighth of the pool is taken; the
    /// second value tells how many blocks were appended.
    pub fn extend_by(
        &self,
        rel: RelFileId,
        count: u32,
    ) -> Result<(BlockNumber, u32, PinGuard<'_>)> {
        if self.read_only() {
            return Err(BufferError::ReadOnly);
        }
        let most = u32::try_from(self.frames.len() / 8).unwrap_or(u32::MAX);
        let count = count.min(most).max(1);
        let first = self
            .disk
            .extend_by(rel, count, self.control.fence_token())?;
        for i in 1..count {
            let blk = BlockNumber(first.0 + i);
            drop(self.pin_or_load(BufferTag { rel, blk }, Fill::Zero)?);
        }
        let pin = self.pin_or_load(BufferTag { rel, blk: first }, Fill::Zero)?;
        Ok((first, count, pin))
    }

    /// Writes every dirty page of `rel` and syncs the file.
    ///
    /// Deferred pages are counted and stay dirty; the sync covers only what
    /// was written.
    pub fn flush_relation(&self, rel: RelFileId) -> Result<FlushStats> {
        let (stats, _) = self.flush_matching(|t| t.rel == rel)?;
        self.disk.sync_relation(rel)?;
        Ok(stats)
    }

    /// Writes every dirty page in the pool and syncs the files written to.
    pub fn flush_all(&self) -> Result<FlushStats> {
        let stats = self.write_all()?;
        self.disk.sync_pending()?;
        Ok(stats)
    }

    /// Writes every dirty page without syncing (a checkpoint syncs
    /// separately, so it can treat a sync failure as fatal).
    pub fn write_all(&self) -> Result<FlushStats> {
        Ok(self.flush_matching(|_| true)?.0)
    }

    /// Writes every dirty page as [`BufferPool::write_all`] does, but one
    /// run at a time, calling `pace(done, total)` before each: it may
    /// sleep to spread the writes. Once it returns false the rest is
    /// written at full speed.
    pub fn write_all_paced(
        &self,
        pace: &mut dyn FnMut(usize, usize) -> bool,
    ) -> Result<FlushStats> {
        let dirty = self.dirty_pages(|_| true);
        let total = dirty.len();
        let (mut stats, _, done) = self.flush_sorted(&dirty, &mut |i| pace(i, total))?;
        let (rest, _) = self.flush_list(&dirty[done..])?;
        stats.written += rest.written;
        stats.deferred += rest.deferred;
        Ok(stats)
    }

    /// One background writer round: starting at the clock hand, writes up
    /// to `max` dirty pages that are unpinned and have a usage count of
    /// zero, i.e. the next replacement victims (PostgreSQL's bgwriter LRU
    /// scan). Returns how many pages were written.
    pub fn bgwriter_pass(&self, max: usize) -> Result<usize> {
        let n = self.frames.len();
        let start = self.clock_hand.load(Ordering::Relaxed);
        let mut written = 0;
        for k in 0..n {
            if written >= max {
                break;
            }
            let fid = FrameId((start + k) % n);
            {
                let mut h = self.frame(fid).hdr.lock();
                if h.pin_count > 0 || !h.valid || !h.dirty || h.usage_count > 0 || h.tag.is_none() {
                    continue;
                }
                h.pin_count += 1;
            }
            let res = self.flush_frame(fid);
            self.unpin(fid);
            if res? == FlushOutcome::Written {
                written += 1;
            }
        }
        Ok(written)
    }

    /// Syncs every relation written since its last sync.
    pub fn sync_pending(&self) -> Result<()> {
        Ok(self.disk.sync_pending()?)
    }

    /// Drops a relation for good: discards its buffers, deletes its file
    /// (a missing file is fine), and forgets its free space.
    pub fn remove_relation(&self, rel: RelFileId) -> Result<()> {
        self.drop_relation_buffers(rel)?;
        match self.disk.remove_relation(rel, self.fence_token()) {
            Ok(()) => {}
            Err(crate::storage::StorageError::FileIo { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        self.fsm.forget(rel);
        Ok(())
    }

    /// Discards all buffers of `rel` without writing them (for DROP TABLE;
    /// PostgreSQL's `DropRelationBuffers`).
    ///
    /// The caller must ensure nobody else uses the relation. A pinned buffer
    /// is an error; buffers dropped before it stay dropped.
    pub fn drop_relation_buffers(&self, rel: RelFileId) -> Result<()> {
        self.drop_buffers(rel, false).map(|_| ())
    }

    /// Discards the buffers of `rel` that nobody has pinned and returns
    /// how many pinned ones were left. For a reader node replaying a
    /// relation's deletion while its statements still look at the pages:
    /// those keep what they hold, a page left behind is as the relation
    /// was when it was dropped, and it goes like any unused page later
    /// (relation file ids are not reused).
    pub fn discard_relation_buffers(&self, rel: RelFileId) -> usize {
        // Only a pinned buffer is an error, and those are skipped.
        self.drop_buffers(rel, true).unwrap_or(0)
    }

    fn drop_buffers(&self, rel: RelFileId, skip_pinned: bool) -> Result<usize> {
        let mut left = 0;
        for i in 0..self.frames.len() {
            let fid = FrameId(i);
            let tag = match self.frame(fid).hdr.lock().tag {
                Some(t) if t.rel == rel => t,
                _ => continue,
            };
            let mut part = self.partition(tag).write();
            let mut h = self.frame(fid).hdr.lock();
            if h.tag != Some(tag) {
                continue; // evicted meanwhile
            }
            if h.pin_count > 0 {
                if skip_pinned {
                    left += 1;
                    continue;
                }
                return Err(BufferError::Pinned {
                    rel: tag.rel.0,
                    blk: tag.blk.0,
                });
            }
            part.remove(&tag);
            *h = FrameHeader::default();
            drop(h);
            drop(part);
            self.free_list.lock().push(fid);
        }
        Ok(left)
    }

    fn pin_or_load(&self, tag: BufferTag, fill: Fill) -> Result<PinGuard<'_>> {
        loop {
            if let Some(fid) = self.pin_resident(tag, true) {
                if self.wait_until_loaded(fid, tag) {
                    return Ok(PinGuard::new(self, fid, tag));
                }
                // The loader failed; retry from scratch.
                self.unpin(fid);
                continue;
            }

            let (fid, old) = self.get_victim()?;
            match self.replace(fid, old, tag) {
                Replace::Installed => {}
                Replace::AlreadyPresent | Replace::VictimBusy => {
                    self.unpin(fid);
                    continue;
                }
            }
            self.load(tag, fid, fill)?;
            return Ok(PinGuard::new(self, fid, tag));
        }
    }

    /// Writes the page if it is resident and dirty. Not durable until the
    /// relation is synced.
    ///
    /// Must not be called while this thread holds the page's content lock.
    pub fn flush_page(&self, tag: BufferTag) -> Result<FlushOutcome> {
        let Some(fid) = self.pin_resident(tag, false) else {
            return Ok(FlushOutcome::Clean);
        };
        let res = self.flush_frame(fid);
        self.unpin(fid);
        res
    }

    /// Number of blocks in `rel` on disk (extended blocks included).
    ///
    /// In a read-only pool a relation that the source has seen dropped,
    /// or whose file is missing, is [`BufferError::Dropped`]: the reader
    /// knows the relation from WAL it has replayed, so the writer
    /// deleted the file after that.
    pub fn nblocks(&self, rel: RelFileId) -> Result<u32> {
        let n = self.disk.nblocks(rel);
        let Some(source) = &self.source else {
            return Ok(n?);
        };
        match n {
            Ok(n) if !source.dropped(rel) => Ok(n),
            Err(e) if !crate::wal::is_not_found(&e) => Err(e.into()),
            _ => Err(BufferError::Dropped { rel: rel.0 }),
        }
    }

    /// Pin count of a resident page (diagnostics and tests).
    pub fn pin_count(&self, tag: BufferTag) -> Option<u32> {
        self.with_resident_header(tag, |h| h.pin_count)
    }

    /// Dirty flag of a resident page (diagnostics and tests).
    pub fn is_dirty(&self, tag: BufferTag) -> Option<bool> {
        self.with_resident_header(tag, |h| h.dirty)
    }

    pub(super) fn frame(&self, fid: FrameId) -> &Frame {
        &self.frames[fid.0]
    }

    /// Releases one pin. A frame that holds no page goes back to the free
    /// list when its last pin is released.
    pub(super) fn unpin(&self, fid: FrameId) {
        let mut h = self.frame(fid).hdr.lock();
        debug_assert!(h.pin_count > 0, "unpin of an unpinned frame");
        h.pin_count = h.pin_count.saturating_sub(1);
        let reusable = h.pin_count == 0 && h.tag.is_none();
        drop(h);
        if reusable {
            self.free_list.lock().push(fid);
        }
    }

    fn partition_index(&self, tag: BufferTag) -> usize {
        let mut hasher = DefaultHasher::new();
        tag.hash(&mut hasher);
        (hasher.finish() as usize) % NUM_PARTITIONS
    }

    fn partition(&self, tag: BufferTag) -> &RwLock<Partition> {
        &self.table[self.partition_index(tag)]
    }

    /// If `tag` is mapped, pins its frame (bumping the usage count if
    /// `touch`). The partition lock is held while pinning so the frame
    /// cannot be remapped in between.
    fn pin_resident(&self, tag: BufferTag, touch: bool) -> Option<FrameId> {
        let part = self.partition(tag).read();
        let fid = *part.get(&tag)?;
        let mut h = self.frame(fid).hdr.lock();
        h.pin_count += 1;
        if touch {
            h.usage_count = (h.usage_count + 1).min(MAX_USAGE_COUNT);
        }
        Some(fid)
    }

    /// Waits for an in-progress read of a pinned frame. Returns whether the
    /// frame now validly holds `tag`.
    fn wait_until_loaded(&self, fid: FrameId, tag: BufferTag) -> bool {
        let frame = self.frame(fid);
        let mut h = frame.hdr.lock();
        while h.io_in_progress {
            frame.io_done.wait(&mut h);
        }
        h.valid && h.tag == Some(tag)
    }

    /// Returns a pinned frame that can take a new page, along with the tag
    /// it currently holds (`None` for a free frame). A dirty victim has been
    /// written back already.
    fn get_victim(&self) -> Result<(FrameId, Option<BufferTag>)> {
        if let Some(fid) = self.pop_free() {
            return Ok((fid, None));
        }

        // Clock-sweep with PostgreSQL's StrategyGetBuffer give-up rule:
        // Exhausted after `n` consecutive frames that cannot be used
        // (pinned, being read, on the free list, or flush deferred).
        // Decrementing a usage count is progress and resets the counter.
        //
        // The hand is shared by all sweepers, so a pool only slightly larger
        // than the number of concurrent pins can report Exhausted while an
        // unpinned frame exists. The pool must be sized well above the
        // maximum number of concurrent pins, as in PostgreSQL.
        let n = self.frames.len();
        let mut tries = n;
        loop {
            let fid = FrameId(self.clock_hand.fetch_add(1, Ordering::Relaxed) % n);
            let mut h = self.frame(fid).hdr.lock();
            // Untagged unpinned frames are on the free list; leave them there.
            if h.pin_count > 0 || h.io_in_progress || h.tag.is_none() {
                drop(h);
                tries -= 1;
                if tries == 0 {
                    return Err(BufferError::Exhausted);
                }
                continue;
            }
            if h.usage_count > 0 {
                h.usage_count -= 1;
                tries = n;
                continue;
            }
            h.pin_count = 1;
            let (tag, dirty) = (h.tag, h.dirty);
            drop(h);

            if dirty {
                let began = Instant::now();
                let flushed = self.flush_frame(fid);
                self.evict_waits.record_since(began);
                match flushed {
                    Ok(FlushOutcome::Written | FlushOutcome::Clean) => {}
                    Ok(FlushOutcome::Deferred) if self.wait_for_readers(fid)? => {}
                    Ok(FlushOutcome::Deferred) => {
                        // Deferred by the flush control itself.
                        self.unpin(fid);
                        tries -= 1;
                        if tries == 0 {
                            return Err(BufferError::Exhausted);
                        }
                        continue;
                    }
                    Err(e) => {
                        self.unpin(fid);
                        return Err(e);
                    }
                }
            }
            return Ok((fid, tag));
        }
    }

    /// A victim's write was deferred: if readers on the shared storage
    /// hold it back, waits for them (those that stay behind are
    /// excluded, so the wait is bounded) and writes the page. Returns
    /// whether the frame is clean now.
    fn wait_for_readers(&self, fid: FrameId) -> Result<bool> {
        let Some(wal) = &self.wal else {
            return Ok(false);
        };
        let lsn = page_lsn(&self.frame(fid).content.read());
        if wal.readers().may_flush(lsn) {
            return Ok(false);
        }
        // The readers can only replay WAL that is flushed.
        wal.flush_to(lsn);
        wal.readers().wait_for(lsn);
        Ok(matches!(
            self.flush_frame(fid)?,
            FlushOutcome::Written | FlushOutcome::Clean
        ))
    }

    /// Takes a frame from the free list, pinned.
    fn pop_free(&self) -> Option<FrameId> {
        let fid = self.free_list.lock().pop()?;
        self.frame(fid).hdr.lock().pin_count = 1;
        Some(fid)
    }

    /// Maps `new` onto the pinned frame `fid`, unmapping `old` if given.
    ///
    /// Both partitions are locked (ascending order) so the switch is atomic:
    /// if `new` turns out to be present already, the victim keeps its page.
    fn replace(&self, fid: FrameId, old: Option<BufferTag>, new: BufferTag) -> Replace {
        let pn = self.partition_index(new);
        let po = old.map_or(pn, |t| self.partition_index(t));
        let (lo, hi) = (pn.min(po), pn.max(po));
        let mut g_lo = self.table[lo].write();
        let mut g_hi = (hi != lo).then(|| self.table[hi].write());

        if pick(&mut g_lo, g_hi.as_deref_mut(), hi, pn).contains_key(&new) {
            return Replace::AlreadyPresent;
        }
        let mut h = self.frame(fid).hdr.lock();
        if let Some(old) = old {
            if h.pin_count != 1 || h.dirty || h.tag != Some(old) {
                return Replace::VictimBusy;
            }
            pick(&mut g_lo, g_hi.as_deref_mut(), hi, po).remove(&old);
        }
        pick(&mut g_lo, g_hi.as_deref_mut(), hi, pn).insert(new, fid);
        h.tag = Some(new);
        h.valid = false;
        h.dirty = false;
        h.io_in_progress = true;
        h.usage_count = 1;
        Replace::Installed
    }

    /// Fills the installed frame `fid` with `tag`'s contents. On failure,
    /// unmaps the frame, wakes waiters, and drops the caller's pin.
    fn load(&self, tag: BufferTag, fid: FrameId, fill: Fill) -> Result<()> {
        let frame = self.frame(fid);
        let res = {
            let mut page = frame.content.write();
            let began = Instant::now();
            let res = match (fill, &self.source) {
                (Fill::Read, Some(source)) => source.load(tag, &mut page),
                (Fill::Read, None) => self
                    .disk
                    .read_page(tag.rel, tag.blk, &mut page)
                    .map_err(BufferError::from),
                (Fill::Zero, _) => {
                    page.fill(0);
                    Ok(())
                }
            };
            if matches!(fill, Fill::Read) {
                self.read_waits.record_since(began);
            }
            res
        };
        self.finish_load(tag, fid, res.is_ok());
        res
    }

    /// Ends the load of the installed frame `fid`: its page is usable, or
    /// the frame is unmapped and the caller's pin dropped. Wakes waiters.
    fn finish_load(&self, tag: BufferTag, fid: FrameId, loaded: bool) {
        let frame = self.frame(fid);
        if loaded {
            let mut h = frame.hdr.lock();
            h.valid = true;
            h.io_in_progress = false;
            drop(h);
            frame.io_done.notify_all();
            return;
        }
        {
            let mut part = self.partition(tag).write();
            if part.get(&tag) == Some(&fid) {
                part.remove(&tag);
            }
            let mut h = frame.hdr.lock();
            h.tag = None;
            h.valid = false;
            h.io_in_progress = false;
            h.usage_count = 0;
        }
        frame.io_done.notify_all();
        self.unpin(fid);
    }

    /// Whether `tag` is mapped (it may still be loading).
    pub(super) fn is_resident(&self, tag: BufferTag) -> bool {
        self.partition(tag).read().contains_key(&tag)
    }

    /// Reads the consecutive blocks starting at `first`, as many as `buf`
    /// has room for, in one request and leaves them in the pool unpinned.
    /// Returns how many it took on: fewer if a block turns out to be
    /// resident or frames are short. A block whose read failed is not
    /// resident afterwards; whoever fetches it gets the error.
    ///
    /// All reads ahead together pin at most an eighth of the pool, so they
    /// do not exhaust it for the others.
    pub(super) fn read_run(&self, first: BufferTag, buf: &mut [u8]) -> usize {
        let want = buf.len() / PAGE_SIZE;
        let limit = self.frames.len() / 8;
        let before = self.run_frames.fetch_add(want, Ordering::Relaxed);
        let n = want.min(limit.saturating_sub(before));
        let read = if n < 2 {
            0
        } else {
            self.read_run_of(first, &mut buf[..n * PAGE_SIZE])
        };
        self.run_frames.fetch_sub(want, Ordering::Relaxed);
        read
    }

    fn read_run_of(&self, first: BufferTag, buf: &mut [u8]) -> usize {
        // All victims are taken before the first block is mapped: writing
        // a dirty one back takes time, and whoever wants a mapped block
        // waits for it. Without a victim the run is just shorter.
        let mut victims = Vec::with_capacity(buf.len() / PAGE_SIZE);
        while victims.len() < buf.len() / PAGE_SIZE {
            match self.get_victim() {
                Ok(v) => victims.push(v),
                Err(_) => break,
            }
        }
        let mut run: Vec<(BufferTag, FrameId)> = Vec::with_capacity(victims.len());
        let mut contiguous = true;
        for ((fid, old), blk) in victims.into_iter().zip(first.blk.0..) {
            let tag = BufferTag {
                rel: first.rel,
                blk: BlockNumber(blk),
            };
            contiguous = contiguous && matches!(self.replace(fid, old, tag), Replace::Installed);
            if contiguous {
                // The fetch to come counts as the first use.
                self.frame(fid).hdr.lock().usage_count = 0;
                run.push((tag, fid));
            } else {
                self.unpin(fid);
            }
        }
        if run.is_empty() {
            return 0;
        }
        let buf = &mut buf[..run.len() * PAGE_SIZE];
        let began = Instant::now();
        let loaded: Vec<bool> = match &self.source {
            Some(source) => source.load_run(first, buf),
            None => match self.disk.read_unverified(first.rel, first.blk, buf) {
                Ok(()) => run_pages(first, buf)
                    .map(|(tag, page)| DiskManager::verify(tag.blk, page).is_ok())
                    .collect(),
                Err(_) => Vec::new(),
            },
        };
        self.read_waits.record_since(began);
        let pages = buf.as_chunks::<PAGE_SIZE>().0;
        for (i, (&(tag, fid), page)) in run.iter().zip(pages).enumerate() {
            let ok = loaded.get(i).copied().unwrap_or(false);
            if ok {
                self.frame(fid).content.write().copy_from_slice(page);
            }
            self.finish_load(tag, fid, ok);
            if ok {
                self.unpin(fid);
            }
        }
        run.len()
    }

    /// Writes a pinned frame back if it is dirty.
    fn flush_frame(&self, fid: FrameId) -> Result<FlushOutcome> {
        let mut copy = AlignedBuf::new(PAGE_SIZE)?;
        let (tag, lsn) = match self.stage(fid, &mut copy) {
            Staged::Copied { tag, lsn } => (tag, lsn),
            Staged::Clean => return Ok(FlushOutcome::Clean),
            Staged::Deferred => return Ok(FlushOutcome::Deferred),
        };
        // WAL before data: the changes in this page must be durable in the
        // log before the page itself reaches disk.
        if let Some(wal) = &self.wal {
            wal.flush_to(lsn);
        }
        let fence = self.control.fence_token();
        if let Err(e) = self.disk.write_page(tag.rel, tag.blk, &mut copy, fence) {
            self.frame(fid).hdr.lock().dirty = true;
            return Err(e.into());
        }
        Ok(FlushOutcome::Written)
    }

    /// Copies a pinned dirty frame into `dst` for writing, unless the
    /// flush constraints defer it.
    ///
    /// The page is copied under the shared content lock and the checksum is
    /// stamped on the copy: hint bits may change under a shared lock, so
    /// checksumming the live page could write a torn checksum (PostgreSQL's
    /// `PageSetChecksumCopy`). `dirty` is cleared before the copy, so any
    /// change made after it marks the page dirty again; a caller whose
    /// write fails must set it again.
    fn stage(&self, fid: FrameId, dst: &mut [u8]) -> Staged {
        let frame = self.frame(fid);
        let page = frame.content.read();
        let tag = {
            let h = frame.hdr.lock();
            match h.tag {
                Some(t) if h.valid && h.dirty => t,
                _ => return Staged::Clean,
            }
        };
        let lsn = page_lsn(&page);
        if !self.control.may_flush(tag, lsn) {
            return Staged::Deferred;
        }
        // The flush constraint of shared storage: no page newer than
        // what every attached reader has replayed.
        if let Some(wal) = &self.wal
            && !wal.readers().may_flush(lsn)
        {
            return Staged::Deferred;
        }
        frame.hdr.lock().dirty = false;
        dst.copy_from_slice(&page);
        Staged::Copied { tag, lsn }
    }

    /// Flushes dirty pages matching `pred`. Returns the counts and the
    /// relations written to (which still need a sync).
    ///
    /// Pages are written in (relation, block) order, and runs of
    /// consecutive blocks go out in one write of up to [`MAX_COMBINE`]
    /// pages (PostgreSQL's checkpointer sorts the same way and leaves the
    /// combining to the OS page cache, which direct I/O bypasses).
    fn flush_matching(
        &self,
        pred: impl Fn(&BufferTag) -> bool,
    ) -> Result<(FlushStats, HashSet<RelFileId>)> {
        self.flush_list(&self.dirty_pages(pred))
    }

    /// The dirty pages matching `pred`, by (relation, block).
    fn dirty_pages(&self, pred: impl Fn(&BufferTag) -> bool) -> Vec<(BufferTag, FrameId)> {
        let mut dirty: Vec<(BufferTag, FrameId)> = (0..self.frames.len())
            .filter_map(|i| {
                let h = self.frame(FrameId(i)).hdr.lock();
                let tag = h.tag?;
                (h.valid && h.dirty && pred(&tag)).then_some((tag, FrameId(i)))
            })
            .collect();
        dirty.sort_unstable_by_key(|&(t, _)| (t.rel, t.blk));
        dirty
    }

    /// Writes the pages of a sorted dirty list, in parallel if it is long.
    fn flush_list(
        &self,
        dirty: &[(BufferTag, FrameId)],
    ) -> Result<(FlushStats, HashSet<RelFileId>)> {
        let whole = |part: &[(BufferTag, FrameId)]| {
            self.flush_sorted(part, &mut |_| true)
                .map(|(stats, rels, _)| (stats, rels))
        };
        if dirty.len() < PARALLEL_MIN_PAGES {
            return whole(dirty);
        }
        let whole = &whole;
        let parts = split_at_runs(dirty, FLUSH_WORKERS);
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = parts
                .iter()
                .map(|part| s.spawn(move || whole(part)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        });
        // Each part leaves its failed run dirty; the first error is the
        // answer once every part has finished.
        let mut stats = FlushStats::default();
        let mut rels = HashSet::new();
        for r in results {
            let (st, r) = r?;
            stats.written += st.written;
            stats.deferred += st.deferred;
            rels.extend(r);
        }
        Ok((stats, rels))
    }

    /// Writes the dirty pages of `dirty`, sorted by (relation, block), in
    /// runs of consecutive blocks. Calls `go_on` with the number of pages
    /// done before each run, with nothing pinned, and stops when it returns
    /// false; the last result is the number of pages done.
    fn flush_sorted(
        &self,
        dirty: &[(BufferTag, FrameId)],
        go_on: &mut dyn FnMut(usize) -> bool,
    ) -> Result<(FlushStats, HashSet<RelFileId>, usize)> {
        let mut out = BulkFlush {
            buf: AlignedBuf::new(PAGE_SIZE * MAX_COMBINE.min(dirty.len().max(1)))?,
            run: Vec::new(),
            lsn: Lsn::INVALID,
            stats: FlushStats::default(),
            rels: HashSet::new(),
        };
        for (i, &(tag, fid)) in dirty.iter().enumerate() {
            let contiguous = out.run.last().is_some_and(|&(last, _)| follows(last, tag));
            if !contiguous || out.run.len() * PAGE_SIZE == out.buf.len() {
                self.write_run(&mut out)?;
                if !go_on(i) {
                    return Ok((out.stats, out.rels, i));
                }
            }
            // The frame may hold another page by now.
            if !self.pin_tagged(fid, tag) {
                continue;
            }
            let slot = out.run.len() * PAGE_SIZE;
            match self.stage(fid, &mut out.buf[slot..slot + PAGE_SIZE]) {
                Staged::Copied { lsn, .. } => {
                    out.run.push((tag, fid));
                    out.lsn = out.lsn.max(lsn);
                }
                Staged::Deferred => {
                    self.unpin(fid);
                    out.stats.deferred += 1;
                }
                Staged::Clean => self.unpin(fid),
            }
        }
        self.write_run(&mut out)?;
        Ok((out.stats, out.rels, dirty.len()))
    }

    /// Writes the staged run of consecutive pages and unpins its frames.
    fn write_run(&self, out: &mut BulkFlush) -> Result<()> {
        let Some(&(first, _)) = out.run.first() else {
            return Ok(());
        };
        if let Some(wal) = &self.wal {
            wal.flush_to(out.lsn);
        }
        let n = out.run.len();
        let fence = self.control.fence_token();
        let res = self
            .disk
            .write_pages(first.rel, first.blk, &mut out.buf[..n * PAGE_SIZE], fence);
        for (_, fid) in out.run.drain(..) {
            if res.is_err() {
                self.frame(fid).hdr.lock().dirty = true;
            }
            self.unpin(fid);
        }
        out.lsn = Lsn::INVALID;
        res?;
        out.stats.written += n;
        out.rels.insert(first.rel);
        Ok(())
    }

    /// Pins frame `fid` if it still holds `tag` as a valid page.
    fn pin_tagged(&self, fid: FrameId, tag: BufferTag) -> bool {
        let mut h = self.frame(fid).hdr.lock();
        if !(h.valid && h.tag == Some(tag)) {
            return false;
        }
        h.pin_count += 1;
        true
    }

    fn with_resident_header<T>(
        &self,
        tag: BufferTag,
        f: impl FnOnce(&FrameHeader) -> T,
    ) -> Option<T> {
        let part = self.partition(tag).read();
        let fid = *part.get(&tag)?;
        let h = self.frame(fid).hdr.lock();
        Some(f(&h))
    }
}

/// Whether `next` is the block right after `last` in the same relation.
fn follows(last: BufferTag, next: BufferTag) -> bool {
    last.rel == next.rel && last.blk.0.checked_add(1) == Some(next.blk.0)
}

/// Splits a sorted dirty list into at most `n` slices of about equal
/// length, moving each cut forward past consecutive blocks so that no run
/// is split between two writers.
fn split_at_runs(dirty: &[(BufferTag, FrameId)], n: usize) -> Vec<&[(BufferTag, FrameId)]> {
    let target = dirty.len().div_ceil(n.max(1)).max(1);
    let mut parts = Vec::with_capacity(n);
    let mut rest = dirty;
    while !rest.is_empty() {
        let mut cut = target.min(rest.len());
        while cut < rest.len() && follows(rest[cut - 1].0, rest[cut].0) {
            cut += 1;
        }
        let (part, tail) = rest.split_at(cut);
        parts.push(part);
        rest = tail;
    }
    parts
}

/// Selects the partition `idx` among the (one or two) locked partitions.
fn pick<'g>(
    lo: &'g mut Partition,
    hi: Option<&'g mut Partition>,
    hi_idx: usize,
    idx: usize,
) -> &'g mut Partition {
    match hi {
        Some(g) if idx == hi_idx => g,
        _ => lo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::ReadAhead;
    use crate::buffer::control::SingleModeFlush;
    use crate::storage::backend::{FenceSource, FenceToken, FileKey};
    use crate::storage::checksum::verify_checksum;
    use crate::storage::mem::MemBackend;
    use crate::storage::page::PageKind;
    use crate::storage::slotted::{SlotId, SlottedPage};
    use crate::storage::{StorageError, page};
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;

    const REL: RelFileId = RelFileId(1);
    const FENCE: FenceToken = FenceToken::new(1);

    fn tag(blk: u32) -> BufferTag {
        BufferTag {
            rel: REL,
            blk: BlockNumber(blk),
        }
    }

    /// Flush control whose permission can be toggled.
    #[derive(Debug)]
    struct Gate {
        allow: AtomicBool,
        fence: FenceToken,
    }

    impl FlushControl for Gate {
        fn may_flush(&self, _tag: BufferTag, _lsn: Lsn) -> bool {
            self.allow.load(Ordering::SeqCst)
        }
    }

    impl FenceSource for Gate {
        fn fence_token(&self) -> FenceToken {
            self.fence
        }
    }

    /// Relation with `nblocks` heap pages; block `b` holds one item `[b; 16]`.
    fn setup_with(
        nframes: usize,
        nblocks: u32,
        control: Arc<dyn FlushControl>,
    ) -> (Arc<MemBackend>, Arc<DiskManager>, BufferPool) {
        let mem = Arc::new(MemBackend::default());
        let disk = Arc::new(DiskManager::new(mem.clone()));
        disk.create_relation(REL, FENCE).unwrap();
        for b in 0..nblocks {
            let blk = disk.extend(REL, FENCE).unwrap();
            let mut p =
                SlottedPage::init(AlignedBuf::new(PAGE_SIZE).unwrap(), PageKind::Heap, 0).unwrap();
            p.add_item(&[b as u8; 16]).unwrap().unwrap();
            let mut buf = p.into_inner();
            disk.write_page(REL, blk, &mut buf, FENCE).unwrap();
        }
        let pool = BufferPool::new(nframes, disk.clone(), control).unwrap();
        (mem, disk, pool)
    }

    fn setup(nframes: usize, nblocks: u32) -> (Arc<MemBackend>, BufferPool) {
        let (mem, _disk, pool) =
            setup_with(nframes, nblocks, Arc::new(SingleModeFlush::new(FENCE)));
        (mem, pool)
    }

    fn gate(allow: bool, fence: u64) -> Arc<Gate> {
        Arc::new(Gate {
            allow: AtomicBool::new(allow),
            fence: FenceToken::new(fence),
        })
    }

    fn item(page: &[u8]) -> Vec<u8> {
        SlottedPage::open(page)
            .unwrap()
            .get_item(SlotId(0))
            .unwrap()
            .to_vec()
    }

    /// Overwrites the first byte of the page's item and marks it dirty.
    fn modify(pool: &BufferPool, blk: u32, byte: u8) {
        let pin = pool.fetch(tag(blk)).unwrap();
        let mut w = pin.write();
        SlottedPage::open(&mut w[..])
            .unwrap()
            .get_item_mut(SlotId(0))
            .unwrap()[0] = byte;
        w.mark_dirty();
    }

    /// Every fetch in these tests holds at most one pin at a time.
    const MAX_PINS_PER_THREAD: usize = 1;
    /// Frames beyond the maximum number of concurrent pins.
    const SLACK: usize = 4;

    /// Pool size for `threads` concurrent workers. With at least this many
    /// frames, Exhausted means a bug, not a pool that is too small.
    fn pool_size(threads: usize) -> usize {
        threads * MAX_PINS_PER_THREAD + SLACK
    }

    /// `fetch` that fails the test with a clear message on Exhausted.
    fn fetch_or_fail(pool: &BufferPool, blk: u32) -> PinGuard<'_> {
        match pool.fetch(tag(blk)) {
            Ok(pin) => pin,
            Err(BufferError::Exhausted) => panic!(
                "Exhausted with {} frames, sized for the test's concurrency",
                pool.capacity()
            ),
            Err(e) => panic!("fetch {blk}: {e}"),
        }
    }

    fn on_disk(mem: &MemBackend, blk: u32) -> Vec<u8> {
        mem.raw(
            FileKey::Relation(REL),
            BlockNumber(blk).byte_offset() as usize,
            PAGE_SIZE,
        )
    }

    #[test]
    fn rejects_empty_pool() {
        let mem = Arc::new(MemBackend::default());
        let disk = Arc::new(DiskManager::new(mem));
        assert!(matches!(
            BufferPool::new(0, disk, Arc::new(SingleModeFlush::new(FENCE))),
            Err(BufferError::InvalidPoolSize)
        ));
    }

    #[test]
    fn miss_then_hit() {
        let (mem, pool) = setup(4, 3);
        let reads = mem.reads();
        {
            let pin = pool.fetch(tag(2)).unwrap();
            assert_eq!(item(&pin.read()), vec![2u8; 16]);
        }
        assert_eq!(mem.reads(), reads + 1);
        {
            let pin = pool.fetch(tag(2)).unwrap();
            assert_eq!(item(&pin.read()), vec![2u8; 16]);
            assert_eq!(pin.tag(), tag(2));
        }
        assert_eq!(mem.reads(), reads + 1, "second fetch must hit");
    }

    #[test]
    fn pin_counts_follow_guards() {
        let (_mem, pool) = setup(4, 1);
        assert_eq!(pool.pin_count(tag(0)), None);
        let a = pool.fetch(tag(0)).unwrap();
        let b = pool.fetch(tag(0)).unwrap();
        assert_eq!(pool.pin_count(tag(0)), Some(2));
        drop(a);
        assert_eq!(pool.pin_count(tag(0)), Some(1));
        drop(b);
        assert_eq!(pool.pin_count(tag(0)), Some(0));
    }

    #[test]
    fn write_and_mark_dirty() {
        let (_mem, pool) = setup(4, 1);
        let pin = pool.fetch(tag(0)).unwrap();
        {
            let mut w = pin.write();
            let mut p = SlottedPage::open(&mut w[..]).unwrap();
            p.get_item_mut(SlotId(0)).unwrap()[0] = 0xAA;
            assert_eq!(pool.is_dirty(tag(0)), Some(false));
            w.mark_dirty();
        }
        assert_eq!(pool.is_dirty(tag(0)), Some(true));
        assert_eq!(item(&pin.read())[0], 0xAA);
        // Shared locks can be held together.
        let (r1, r2) = (pin.read(), pin.read());
        assert_eq!(r1[..], r2[..]);
    }

    #[test]
    fn exhausted_when_all_frames_pinned() {
        let (_mem, pool) = setup(2, 3);
        let _a = pool.fetch(tag(0)).unwrap();
        let _b = pool.fetch(tag(1)).unwrap();
        assert!(matches!(pool.fetch(tag(2)), Err(BufferError::Exhausted)));
        // Resident pages are still reachable.
        assert!(pool.fetch(tag(0)).is_ok());
    }

    #[test]
    fn failed_read_releases_frame() {
        let (mem, pool) = setup(1, 2);
        let file = FileKey::Relation(REL);
        let off = BlockNumber(0).byte_offset() as usize + page::PAGE_SIZE - 1;
        mem.corrupt(file, off);
        assert!(matches!(
            pool.fetch(tag(0)),
            Err(BufferError::Storage(StorageError::ChecksumMismatch { .. }))
        ));
        assert_eq!(pool.pin_count(tag(0)), None);
        // The only frame is free again.
        assert_eq!(item(&pool.fetch(tag(1)).unwrap().read()), vec![1u8; 16]);
    }

    #[test]
    fn missing_block_is_an_error() {
        let (_mem, pool) = setup(2, 1);
        assert!(matches!(
            pool.fetch(tag(5)),
            Err(BufferError::Storage(StorageError::ShortRead { .. }))
        ));
        assert!(pool.fetch(tag(0)).is_ok());
    }

    #[test]
    fn evicts_unpinned_pages() {
        let (mem, pool) = setup(2, 5);
        let reads = mem.reads();
        for b in 0..5 {
            assert_eq!(item(&pool.fetch(tag(b)).unwrap().read()), vec![b as u8; 16]);
        }
        assert_eq!(mem.reads(), reads + 5);
        assert_eq!(pool.pin_count(tag(0)), None, "block 0 was evicted");
        assert_eq!(item(&pool.fetch(tag(0)).unwrap().read()), vec![0u8; 16]);
        assert_eq!(mem.reads(), reads + 6);
    }

    #[test]
    fn hot_page_survives_sweep() {
        let (_mem, pool) = setup(3, 6);
        for _ in 0..MAX_USAGE_COUNT {
            drop(pool.fetch(tag(0)).unwrap());
        }
        // Fewer misses than it takes to decay a usage count of 5.
        for b in 1..5 {
            drop(pool.fetch(tag(b)).unwrap());
        }
        assert!(pool.pin_count(tag(0)).is_some(), "hot page stays resident");
    }

    #[test]
    fn pinned_page_is_never_evicted() {
        let (_mem, pool) = setup(2, 6);
        let pinned = pool.fetch(tag(0)).unwrap();
        for b in 1..6 {
            drop(pool.fetch(tag(b)).unwrap());
        }
        assert_eq!(pool.pin_count(tag(0)), Some(1));
        assert_eq!(item(&pinned.read()), vec![0u8; 16]);
    }

    #[test]
    fn dirty_victim_is_written_back() {
        let (mem, pool) = setup(1, 2);
        modify(&pool, 0, 0xAB);
        drop(pool.fetch(tag(1)).unwrap()); // evicts block 0
        assert_eq!(pool.pin_count(tag(0)), None);
        let disk_page = on_disk(&mem, 0);
        verify_checksum(&disk_page, BlockNumber(0)).unwrap();
        assert_eq!(item(&disk_page)[0], 0xAB);
        assert_eq!(item(&pool.fetch(tag(0)).unwrap().read())[0], 0xAB);
    }

    #[test]
    fn flush_page_writes_copy_with_checksum() {
        let (mem, pool) = setup(2, 1);
        modify(&pool, 0, 0x5A);
        let pin = pool.fetch(tag(0)).unwrap();
        let live_checksum = pin.read()[8..12].to_vec();

        assert_eq!(pool.flush_page(tag(0)).unwrap(), FlushOutcome::Written);
        assert_eq!(pool.is_dirty(tag(0)), Some(false));
        assert_eq!(pool.flush_page(tag(0)).unwrap(), FlushOutcome::Clean);
        assert_eq!(pool.flush_page(tag(9)).unwrap(), FlushOutcome::Clean);

        let disk_page = on_disk(&mem, 0);
        verify_checksum(&disk_page, BlockNumber(0)).unwrap();
        assert_eq!(item(&disk_page)[0], 0x5A);
        // The checksum was stamped on a copy, not on the cached page.
        assert_eq!(pin.read()[8..12], live_checksum[..]);
        assert_ne!(disk_page[8..12], live_checksum[..]);
    }

    #[test]
    fn flush_passes_fence_token() {
        let (mem, _disk, pool) = setup_with(1, 2, gate(true, 42));
        modify(&pool, 0, 1);
        pool.flush_page(tag(0)).unwrap();
        modify(&pool, 0, 2);
        drop(pool.fetch(tag(1)).unwrap()); // eviction write
        let page_writes: Vec<_> = mem.fences().into_iter().skip(1 + 2 * 2).collect();
        assert_eq!(page_writes, vec![FenceToken::new(42); 2]);
    }

    #[test]
    fn deferred_flush_blocks_eviction() {
        let g = gate(false, 1);
        let (mem, _disk, pool) = setup_with(1, 2, g.clone());
        modify(&pool, 0, 0xEE);
        let writes = mem.writes();

        assert_eq!(pool.flush_page(tag(0)).unwrap(), FlushOutcome::Deferred);
        assert_eq!(pool.is_dirty(tag(0)), Some(true));
        assert!(matches!(pool.fetch(tag(1)), Err(BufferError::Exhausted)));
        assert_eq!(mem.writes(), writes);

        g.allow.store(true, Ordering::SeqCst);
        drop(pool.fetch(tag(1)).unwrap());
        assert_eq!(item(&on_disk(&mem, 0))[0], 0xEE);
    }

    #[test]
    fn failed_write_keeps_page_dirty() {
        let (_mem, disk, pool) = setup_with(2, 1, Arc::new(SingleModeFlush::new(FENCE)));
        modify(&pool, 0, 3);
        disk.remove_relation(REL, FENCE).unwrap();
        assert!(pool.flush_page(tag(0)).is_err());
        assert_eq!(pool.is_dirty(tag(0)), Some(true));
    }

    const REL2: RelFileId = RelFileId(2);

    fn tag2(blk: u32) -> BufferTag {
        BufferTag {
            rel: REL2,
            blk: BlockNumber(blk),
        }
    }

    #[test]
    fn extend_returns_zeroed_pinned_page_without_read() {
        let (mem, disk, pool) = setup_with(2, 1, Arc::new(SingleModeFlush::new(FENCE)));
        let reads = mem.reads();
        let (blk, pin) = pool.extend(REL).unwrap();
        assert_eq!(blk, BlockNumber(1));
        assert_eq!(disk.nblocks(REL).unwrap(), 2);
        assert!(page::is_new_page(&pin.read()));
        assert_eq!(pool.pin_count(tag(1)), Some(1));
        assert_eq!(pool.is_dirty(tag(1)), Some(false));
        assert_eq!(mem.reads(), reads, "extend must not read the block");

        {
            let mut w = pin.write();
            let mut p = SlottedPage::init(&mut w[..], PageKind::Heap, 0).unwrap();
            p.add_item(b"new row").unwrap().unwrap();
            w.mark_dirty();
        }
        drop(pin);
        assert_eq!(pool.flush_page(tag(1)).unwrap(), FlushOutcome::Written);
        let disk_page = on_disk(&mem, 1);
        verify_checksum(&disk_page, BlockNumber(1)).unwrap();
        assert_eq!(item(&disk_page), b"new row");
    }

    #[test]
    fn extend_by_appends_zeroed_blocks_and_caps_their_number() {
        let (_dir, pool) = setup(32, 2);
        let before = pool.nblocks(REL).unwrap();
        let (first, count, pin) = pool.extend_by(REL, 3).unwrap();
        assert_eq!((first.0, count), (before, 3));
        assert!(pin.read().iter().all(|b| *b == 0));
        drop(pin);
        assert_eq!(pool.nblocks(REL).unwrap(), before + 3);
        // At most an eighth of the pool, and never none.
        let (first, count, pin) = pool.extend_by(REL, 1000).unwrap();
        assert_eq!((first.0, count), (before + 3, 4));
        drop(pin);
        let (first, count, _pin) = pool.extend_by(REL, 0).unwrap();
        assert_eq!((first.0, count), (before + 7, 1));
        assert_eq!(pool.nblocks(REL).unwrap(), before + 8);
    }

    #[test]
    fn extend_uses_fence_token() {
        let (mem, _disk, pool) = setup_with(2, 0, gate(true, 7));
        let before = mem.fences().len();
        let (_blk, _pin) = pool.extend(REL).unwrap();
        assert_eq!(mem.fences()[before..], [FenceToken::new(7)]);
    }

    #[test]
    fn flush_relation_writes_only_that_relation() {
        let (mem, disk, pool) = setup_with(4, 2, Arc::new(SingleModeFlush::new(FENCE)));
        disk.create_relation(REL2, FENCE).unwrap();
        let (_b, pin) = pool.extend(REL2).unwrap();
        SlottedPage::init(&mut pin.write()[..], PageKind::Heap, 0).unwrap();
        pin.write().mark_dirty();
        drop(pin);
        modify(&pool, 0, 9);
        modify(&pool, 1, 9);

        let stats = pool.flush_relation(REL).unwrap();
        assert_eq!(
            stats,
            FlushStats {
                written: 2,
                deferred: 0
            }
        );
        assert_eq!(pool.is_dirty(tag(0)), Some(false));
        assert_eq!(pool.is_dirty(tag2(0)), Some(true));
        assert_eq!(item(&on_disk(&mem, 1))[0], 9);

        let stats = pool.flush_all().unwrap();
        assert_eq!(stats.written, 1);
        assert_eq!(pool.is_dirty(tag2(0)), Some(false));
        assert_eq!(pool.flush_all().unwrap(), FlushStats::default());
    }

    #[test]
    fn bulk_flush_counts_deferred_pages() {
        let g = gate(false, 1);
        let (_mem, _disk, pool) = setup_with(4, 3, g.clone());
        for b in 0..3 {
            modify(&pool, b, 1);
        }
        assert_eq!(
            pool.flush_all().unwrap(),
            FlushStats {
                written: 0,
                deferred: 3
            }
        );
        g.allow.store(true, Ordering::SeqCst);
        assert_eq!(pool.flush_relation(REL).unwrap().written, 3);
    }

    /// Defers one block and allows the rest.
    #[derive(Debug)]
    struct DeferBlock(u32);

    impl FlushControl for DeferBlock {
        fn may_flush(&self, tag: BufferTag, _lsn: Lsn) -> bool {
            tag.blk.0 != self.0
        }
    }

    impl FenceSource for DeferBlock {
        fn fence_token(&self) -> FenceToken {
            FENCE
        }
    }

    #[test]
    fn bulk_flush_writes_sorted_runs_of_consecutive_blocks() {
        let nblocks = MAX_COMBINE as u32 + 12;
        let (mem, disk, pool) = setup_with(nblocks as usize, nblocks, Arc::new(DeferBlock(5)));
        // Dirtied out of order, so frame order is not block order.
        let mut blocks: Vec<u32> = (0..nblocks).filter(|&b| b != 7).collect();
        blocks.reverse();
        blocks.swap(0, 3);
        for &b in &blocks {
            modify(&pool, b, 0xA0 | (b as u8 & 0x0F));
        }
        let writes = mem.writes();
        let stats = pool.flush_all().unwrap();
        assert_eq!(
            stats,
            FlushStats {
                written: nblocks as usize - 2,
                deferred: 1
            }
        );
        // Runs: 0-4 (5 deferred), 6 (7 clean), 8..8+MAX_COMBINE, the rest.
        assert_eq!(mem.writes(), writes + 4);
        for &b in &blocks {
            assert_eq!(pool.is_dirty(tag(b)), Some(b == 5), "block {b}");
            if b != 5 {
                // Every page of a combined write has its own checksum.
                let mut buf = AlignedBuf::new(PAGE_SIZE).unwrap();
                disk.read_page(REL, BlockNumber(b), &mut buf).unwrap();
                assert_eq!(item(&buf)[0], 0xA0 | (b as u8 & 0x0F), "block {b}");
            }
        }
        for b in 0..nblocks {
            assert_eq!(pool.pin_count(tag(b)).unwrap_or(0), 0, "block {b} unpinned");
        }
    }

    #[test]
    fn a_paced_flush_asks_before_each_run_and_can_hurry() {
        let nblocks = 40;
        let (mem, _disk, pool) = setup_with(nblocks as usize, nblocks, Arc::new(DeferBlock(99)));
        // Runs of four pages: 0-3, 5-8, ...
        let blocks: Vec<u32> = (0..nblocks).filter(|b| b % 5 != 4).collect();
        let dirty = |v| blocks.iter().for_each(|&b| modify(&pool, b, v));
        dirty(1);
        let writes = mem.writes();
        let mut asked = Vec::new();
        let stats = pool
            .write_all_paced(&mut |done, total| {
                asked.push((done, total, mem.writes() - writes));
                true
            })
            .unwrap();
        assert_eq!((stats.written, stats.deferred), (32, 0));
        let want: Vec<_> = (0..8).map(|r| (r * 4, 32, r)).collect();
        assert_eq!(asked, want, "(pages done, total, writes so far)");

        // Told to hurry after two runs: not asked again, all written.
        dirty(2);
        let mut calls = 0;
        let stats = pool
            .write_all_paced(&mut |_, _| {
                calls += 1;
                calls < 3
            })
            .unwrap();
        assert_eq!((stats.written, calls), (32, 3));
        assert!(blocks.iter().all(|&b| pool.is_dirty(tag(b)) == Some(false)));
    }

    #[test]
    fn a_large_bulk_flush_writes_in_parallel_without_splitting_runs() {
        let nblocks = (PARALLEL_MIN_PAGES as u32 / 10 + 4) * 10;
        let (mem, disk, pool) = setup_with(nblocks as usize, nblocks, Arc::new(DeferBlock(5)));
        // Every tenth block stays clean, so the runs are 1-9, 11-19, ...
        // (0-4 and 6-9 around the deferred block 5).
        let blocks: Vec<u32> = (0..nblocks).filter(|b| b % 10 != 0).collect();
        for &b in blocks.iter().rev() {
            modify(&pool, b, 0x50 | (b as u8 & 0x0F));
        }
        let writes = mem.writes();
        let stats = pool.flush_all().unwrap();
        assert_eq!(
            stats,
            FlushStats {
                written: blocks.len() - 1,
                deferred: 1
            }
        );
        // One write per run: a run cut between two writers would add one.
        assert_eq!(mem.writes(), writes + nblocks as usize / 10 + 1);
        for &b in &blocks {
            assert_eq!(pool.is_dirty(tag(b)), Some(b == 5), "block {b}");
            assert_eq!(pool.pin_count(tag(b)), Some(0), "block {b}");
            if b != 5 {
                let mut buf = AlignedBuf::new(PAGE_SIZE).unwrap();
                disk.read_page(REL, BlockNumber(b), &mut buf).unwrap();
                assert_eq!(item(&buf)[0], 0x50 | (b as u8 & 0x0F), "block {b}");
            }
        }
        // A failing write in parallel leaves everything dirty and unpinned.
        for &b in &blocks {
            modify(&pool, b, 0x60);
        }
        disk.remove_relation(REL, FENCE).unwrap();
        assert!(pool.flush_all().is_err());
        for &b in &blocks {
            assert_eq!(pool.is_dirty(tag(b)), Some(true), "block {b}");
            assert_eq!(pool.pin_count(tag(b)), Some(0), "block {b}");
        }
    }

    #[test]
    fn split_at_runs_keeps_runs_whole() {
        let t = |rel: u32, blk: u32| {
            (
                BufferTag {
                    rel: RelFileId(rel),
                    blk: BlockNumber(blk),
                },
                FrameId(0),
            )
        };
        let lens = |v: &[(BufferTag, FrameId)], n| {
            split_at_runs(v, n)
                .iter()
                .map(|p| p.len())
                .collect::<Vec<_>>()
        };
        assert!(split_at_runs(&[], 4).is_empty());
        // One long run is never cut.
        let run: Vec<_> = (0..10).map(|b| t(1, b)).collect();
        assert_eq!(lens(&run, 4), [10]);
        // Gaps: cuts land on the next run boundary at or after 3, 6, 9.
        let v: Vec<_> = [0, 1, 2, 3, 5, 6, 8, 20, 21, 22]
            .iter()
            .map(|&b| t(1, b))
            .chain([t(2, 23)])
            .collect();
        assert_eq!(lens(&v, 4), [4, 3, 3, 1]);
        assert_eq!(lens(&v, 1), [11]);
    }

    #[test]
    fn failed_bulk_write_keeps_the_run_dirty_and_unpinned() {
        let g = gate(true, 1);
        let (_mem, disk, pool) = setup_with(4, 3, g);
        for b in 0..3 {
            modify(&pool, b, 1);
        }
        // Removing the file makes the write fail.
        disk.remove_relation(REL, FENCE).unwrap();
        assert!(pool.flush_all().is_err());
        for b in 0..3 {
            assert_eq!(pool.is_dirty(tag(b)), Some(true), "block {b}");
            assert_eq!(pool.pin_count(tag(b)), Some(0), "block {b}");
        }
    }

    #[test]
    fn drop_relation_buffers_discards_without_writing() {
        let (mem, disk, pool) = setup_with(2, 2, Arc::new(SingleModeFlush::new(FENCE)));
        modify(&pool, 0, 0xDD);
        modify(&pool, 1, 0xDD);
        let writes = mem.writes();

        pool.drop_relation_buffers(REL).unwrap();
        assert_eq!(pool.pin_count(tag(0)), None);
        assert_eq!(pool.pin_count(tag(1)), None);

        // Frames are reusable without evicting (and thus writing) anything.
        disk.create_relation(REL2, FENCE).unwrap();
        let _a = pool.extend(REL2).unwrap();
        let _b = pool.extend(REL2).unwrap();
        assert_eq!(mem.writes(), writes + 2, "only the two extend writes");
        assert_ne!(item(&on_disk(&mem, 0))[0], 0xDD, "dirty data discarded");
    }

    #[test]
    fn discard_relation_buffers_leaves_pinned() {
        let (_mem, pool) = setup(4, 3);
        let pin = pool.fetch(tag(0)).unwrap();
        drop(pool.fetch(tag(1)).unwrap());
        drop(pool.fetch(tag(2)).unwrap());
        assert_eq!(pool.discard_relation_buffers(REL), 1);
        // The pinned page is still there and readable, the others went.
        assert_eq!(pool.pin_count(tag(0)), Some(1));
        assert_eq!(pool.pin_count(tag(1)), None);
        assert_eq!(pool.pin_count(tag(2)), None);
        drop(pin);
        assert_eq!(pool.discard_relation_buffers(REL), 0);
        assert_eq!(pool.pin_count(tag(0)), None);
    }

    #[test]
    fn drop_relation_buffers_rejects_pinned() {
        let (_mem, pool) = setup(2, 1);
        let _pin = pool.fetch(tag(0)).unwrap();
        assert!(matches!(
            pool.drop_relation_buffers(REL),
            Err(BufferError::Pinned { rel: 1, blk: 0 })
        ));
    }

    #[test]
    fn bgwriter_writes_only_upcoming_victims() {
        let (mem, pool) = setup(8, 4);
        for b in 0..4 {
            modify(&pool, b, 0x11);
        }
        // Blocks 0 and 1 look like replacement victims; 2 is still hot.
        for b in [0u32, 1, 2] {
            let fid = *pool.partition(tag(b)).read().get(&tag(b)).unwrap();
            pool.frame(fid).hdr.lock().usage_count = u8::from(b == 2);
        }
        let pinned = pool.fetch(tag(3)).unwrap();
        pool.frame(*pool.partition(tag(3)).read().get(&tag(3)).unwrap())
            .hdr
            .lock()
            .usage_count = 0;
        let writes = mem.writes();
        assert_eq!(pool.bgwriter_pass(10).unwrap(), 2);
        assert_eq!(mem.writes(), writes + 2);
        assert_eq!(pool.is_dirty(tag(0)), Some(false));
        assert_eq!(pool.is_dirty(tag(1)), Some(false));
        assert_eq!(pool.is_dirty(tag(2)), Some(true), "hot page left alone");
        assert_eq!(pool.is_dirty(tag(3)), Some(true), "pinned page left alone");
        drop(pinned);
        assert_eq!(pool.bgwriter_pass(1).unwrap(), 1, "respects the page limit");
    }

    #[test]
    fn concurrent_fetch_reads_once() {
        let n = 8;
        let (mem, pool) = setup(pool_size(n), 1);
        let reads = mem.reads();
        let barrier = Barrier::new(n);
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| {
                    barrier.wait();
                    let pin = fetch_or_fail(&pool, 0);
                    assert_eq!(item(&pin.read()), vec![0u8; 16]);
                });
            }
        });
        assert_eq!(mem.reads(), reads + 1);
        assert_eq!(pool.pin_count(tag(0)), Some(0));
    }

    #[test]
    fn concurrent_dirty_eviction_uses_pool_fence() {
        const THREADS: u32 = 4;
        const PAGES: u32 = 32; // well above the pool size: constant eviction
        let (mem, _disk, pool) = setup_with(pool_size(THREADS as usize), PAGES, gate(true, 99));
        let before = mem.fences().len();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let pool = &pool;
                s.spawn(move || {
                    for i in 0..300u32 {
                        let pin = fetch_or_fail(pool, (i * 7 + t * 3) % PAGES);
                        let mut w = pin.write();
                        SlottedPage::open(&mut w[..])
                            .unwrap()
                            .get_item_mut(SlotId(0))
                            .unwrap()[0] = (i % 251) as u8;
                        w.mark_dirty();
                    }
                });
            }
        });
        pool.flush_all().unwrap();
        let page_writes = &mem.fences()[before..];
        assert!(page_writes.len() >= PAGES as usize);
        assert!(page_writes.iter().all(|&f| f == FenceToken::new(99)));
        for b in 0..PAGES {
            verify_checksum(&on_disk(&mem, b), BlockNumber(b)).unwrap();
        }
    }

    #[test]
    fn concurrent_fetch_with_eviction() {
        const THREADS: u32 = 4;
        let (_mem, pool) = setup(pool_size(THREADS as usize), 32);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let pool = &pool;
                s.spawn(move || {
                    for i in 0..500u32 {
                        let b = (i * 13 + t * 5) % 32;
                        let pin = fetch_or_fail(pool, b);
                        assert_eq!(item(&pin.read()), vec![b as u8; 16]);
                    }
                });
            }
        });
    }

    /// Passes over blocks `0..end` with read-ahead, checking each page,
    /// and returns the number of read requests it took.
    fn pass(mem: &MemBackend, pool: &BufferPool, end: u32) -> usize {
        let before = mem.reads();
        let mut ahead = ReadAhead::default();
        for b in 0..end {
            ahead.before(pool, REL, b, end);
            assert_eq!(item(&fetch_or_fail(pool, b).read()), vec![b as u8; 16]);
        }
        mem.reads() - before
    }

    #[test]
    fn a_pass_reads_in_growing_runs() {
        let (mem, pool) = setup(1024, 200);
        // 1, 2, 4, 8, 16, 32, 64, and the 73 left in two.
        assert_eq!(pass(&mem, &pool, 200), 9);
        // Everything is resident, unpinned and used once.
        assert_eq!(pass(&mem, &pool, 200), 0);
        for b in 0..200 {
            assert_eq!(pool.pin_count(tag(b)), Some(0));
        }
    }

    #[test]
    fn a_pass_ends_its_runs_at_resident_blocks() {
        let (mem, pool) = setup(1024, 40);
        drop(pool.fetch(tag(5)).unwrap());
        modify(&pool, 20, 20);
        // 0, 1-2, 3-4 | 6-13, 14-19 | 21-39.
        assert_eq!(pass(&mem, &pool, 40), 6);
        // The page changed in memory was not read over.
        assert_eq!(pool.is_dirty(tag(20)), Some(true));
    }

    #[test]
    fn a_pass_goes_past_the_pool_size_and_writes_back_dirty_victims() {
        let (mem, pool) = setup(64, 200);
        for b in 0..60 {
            modify(&pool, b, b as u8);
        }
        let writes = mem.writes();
        let reads = pass(&mem, &pool, 200);
        // 140 blocks are missing: 1, 2, 4, then an eighth of the pool each.
        assert_eq!(reads, 20);
        assert_eq!(mem.writes() - writes, 60);
        assert_eq!(pool.run_frames.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_small_or_pinned_pool_reads_one_block_at_a_time() {
        let (mem, pool) = setup(8, 30);
        assert_eq!(pass(&mem, &pool, 30), 30);
        let (mem, pool) = setup(32, 100);
        let pins: Vec<_> = (70..100).map(|b| pool.fetch(tag(b)).unwrap()).collect();
        // Two frames left.
        assert!(pass(&mem, &pool, 70) >= 35);
        drop(pins);
    }

    #[test]
    fn a_bad_block_in_a_run_is_reported_by_its_own_fetch() {
        let (mem, pool) = setup(1024, 40);
        mem.corrupt(
            FileKey::Relation(REL),
            BlockNumber(10).byte_offset() as usize + 100,
        );
        // The file is shorter than the pass believes, too.
        let end = 50;
        let mut ahead = ReadAhead::default();
        for b in 0..end {
            ahead.before(&pool, REL, b, end);
            let got = pool.fetch(tag(b));
            match b {
                10 => assert!(matches!(
                    got,
                    Err(BufferError::Storage(StorageError::ChecksumMismatch { .. }))
                )),
                40.. => assert!(matches!(
                    got,
                    Err(BufferError::Storage(StorageError::ShortRead { .. }))
                )),
                _ => assert_eq!(item(&got.unwrap().read()), vec![b as u8; 16]),
            }
        }
        assert_eq!(pool.pin_count(tag(10)), None);
        // Every frame is usable again.
        let pins: Vec<_> = (0..1024).map(|_| pool.get_victim().unwrap().0).collect();
        for fid in pins {
            pool.unpin(fid);
        }
    }

    #[test]
    fn concurrent_passes_and_writers_agree() {
        const PAGES: u32 = 150;
        let (mem, pool) = setup(96, PAGES);
        std::thread::scope(|s| {
            for t in 0..3 {
                let (mem, pool) = (&mem, &pool);
                s.spawn(move || {
                    for _ in 0..20 {
                        if t == 0 {
                            for b in (0..PAGES).step_by(3) {
                                modify(pool, b, b as u8);
                            }
                        } else {
                            pass(mem, pool, PAGES);
                        }
                    }
                });
            }
        });
        for b in 0..PAGES {
            assert_eq!(pool.pin_count(tag(b)).unwrap_or(0), 0);
        }
        assert_eq!(pool.run_frames.load(Ordering::Relaxed), 0);
    }
}
