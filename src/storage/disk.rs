//! Disk manager: page-granular access to relation files.
//!
//! Maps (relation, block) to a byte offset in the backend, stamps the page
//! checksum on write, and verifies checksum + header on read (PostgreSQL's
//! `PageSetChecksumInplace` / `PageIsVerified`). All-zero pages are "new"
//! pages: they are written without a checksum and accepted on read.
//!
//! Only `extend` may write past the end of a file; it is serialized by an
//! internal lock (the role of PostgreSQL's relation extension lock).
//!
//! Every relation written since its last sync is remembered, so a
//! checkpoint can make all of them durable with [`DiskManager::sync_pending`]
//! (PostgreSQL's pending fsync requests), including pages written by
//! eviction between checkpoints.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;

use super::aligned::AlignedBuf;
use super::backend::{FenceToken, FileKey, RelFileId, StorageBackend};
use super::checksum::{set_checksum, verify_checksum};
use super::page::{self, BlockNumber, PAGE_SIZE, PageHeader, is_new_page};
use super::{Result, StorageError};

/// Page-level access to relation files on top of a [`StorageBackend`].
#[derive(Debug)]
pub struct DiskManager {
    backend: Arc<dyn StorageBackend>,
    extend_lock: Mutex<()>,
    /// Relations written since they were last synced.
    pending_sync: Mutex<HashSet<RelFileId>>,
}

impl DiskManager {
    pub fn new(backend: Arc<dyn StorageBackend>) -> Self {
        Self {
            backend,
            extend_lock: Mutex::new(()),
            pending_sync: Mutex::new(HashSet::new()),
        }
    }

    /// Creates an empty relation file.
    pub fn create_relation(&self, rel: RelFileId, fence: FenceToken) -> Result<()> {
        self.backend.create(FileKey::Relation(rel), fence)
    }

    /// Removes a relation file.
    pub fn remove_relation(&self, rel: RelFileId, fence: FenceToken) -> Result<()> {
        self.forget(rel);
        self.backend.remove(FileKey::Relation(rel), fence)
    }

    /// Forgets a relation whose file another process removed (see
    /// [`StorageBackend::forget`]).
    pub fn forget_relation(&self, rel: RelFileId) {
        self.forget(rel);
        self.backend.forget(FileKey::Relation(rel));
    }

    /// Number of blocks in the relation.
    pub fn nblocks(&self, rel: RelFileId) -> Result<u32> {
        let file = FileKey::Relation(rel);
        let len = self.backend.file_len(file)?;
        if !len.is_multiple_of(PAGE_SIZE as u64) {
            return Err(StorageError::InvalidFileLength { file, len });
        }
        u32::try_from(len / PAGE_SIZE as u64).map_err(|_| StorageError::RelationTooLarge { file })
    }

    /// Reads block `blk` into `buf` and verifies its checksum and header.
    ///
    /// `buf` must be `PAGE_SIZE` bytes and `IO_ALIGN`-aligned.
    pub fn read_page(&self, rel: RelFileId, blk: BlockNumber, buf: &mut [u8]) -> Result<()> {
        page::check_page_len(buf)?;
        self.read_unverified(rel, blk, buf)?;
        Self::verify(blk, buf)
    }

    /// Reads consecutive blocks starting at `first` in one request; `buf`
    /// takes whole pages. The caller must [`DiskManager::verify`] each.
    pub fn read_unverified(
        &self,
        rel: RelFileId,
        first: BlockNumber,
        buf: &mut [u8],
    ) -> Result<()> {
        self.backend
            .read_at(FileKey::Relation(rel), first.byte_offset(), buf)
    }

    /// Verifies the checksum and header of a page read from block `blk`.
    pub fn verify(blk: BlockNumber, page: &[u8]) -> Result<()> {
        verify_checksum(page, blk)?;
        if !is_new_page(page) {
            PageHeader::decode(page)?;
        }
        Ok(())
    }

    /// Stamps the checksum into `buf` and writes it to block `blk`.
    ///
    /// The block must already exist (see [`DiskManager::extend`]).
    /// Not durable until [`DiskManager::sync_relation`].
    pub fn write_page(
        &self,
        rel: RelFileId,
        blk: BlockNumber,
        buf: &mut [u8],
        fence: FenceToken,
    ) -> Result<()> {
        page::check_page_len(buf)?;
        self.write_pages(rel, blk, buf, fence)
    }

    /// Writes consecutive blocks starting at `first` in one write: `buf`
    /// holds whole pages, each stamped with its own checksum. Fewer, larger
    /// writes matter with direct I/O, where every write waits for the
    /// device (PostgreSQL leaves the combining to the OS page cache).
    ///
    /// The blocks must already exist. Not durable until
    /// [`DiskManager::sync_relation`].
    pub fn write_pages(
        &self,
        rel: RelFileId,
        first: BlockNumber,
        buf: &mut [u8],
        fence: FenceToken,
    ) -> Result<()> {
        if buf.is_empty() || !buf.len().is_multiple_of(PAGE_SIZE) {
            return Err(StorageError::InvalidPageLength { len: buf.len() });
        }
        for (i, page) in buf.as_chunks_mut::<PAGE_SIZE>().0.iter_mut().enumerate() {
            if !is_new_page(page) {
                let blk = u32::try_from(i)
                    .ok()
                    .and_then(|i| first.0.checked_add(i))
                    .ok_or(StorageError::RelationTooLarge {
                        file: FileKey::Relation(rel),
                    })?;
                set_checksum(page, BlockNumber(blk))?;
            }
        }
        self.backend
            .write_at(FileKey::Relation(rel), first.byte_offset(), buf, fence)?;
        self.pending_sync.lock().insert(rel);
        Ok(())
    }

    /// Appends an all-zero page and returns its block number.
    pub fn extend(&self, rel: RelFileId, fence: FenceToken) -> Result<BlockNumber> {
        self.extend_by(rel, 1, fence)
    }

    /// Appends `count` all-zero pages (at least one) with one write and
    /// returns the block number of the first.
    pub fn extend_by(&self, rel: RelFileId, count: u32, fence: FenceToken) -> Result<BlockNumber> {
        let count = count.max(1);
        let _guard = self.extend_lock.lock();
        let n = self.nblocks(rel)?;
        if n.checked_add(count).is_none() {
            return Err(StorageError::RelationTooLarge {
                file: FileKey::Relation(rel),
            });
        }
        let blk = BlockNumber(n);
        let zero = AlignedBuf::new(PAGE_SIZE * count as usize)?;
        self.backend
            .write_at(FileKey::Relation(rel), blk.byte_offset(), &zero, fence)?;
        self.pending_sync.lock().insert(rel);
        Ok(blk)
    }

    /// Syncs every relation written since its last sync. On error, the
    /// relations not yet synced stay pending.
    pub fn sync_pending(&self) -> Result<()> {
        let rels: Vec<RelFileId> = self.pending_sync.lock().drain().collect();
        for (i, rel) in rels.iter().enumerate() {
            if let Err(e) = self.backend.sync(FileKey::Relation(*rel)) {
                self.pending_sync.lock().extend(rels[i..].iter().copied());
                return Err(e);
            }
        }
        Ok(())
    }

    /// Forgets pending syncs of a removed relation.
    fn forget(&self, rel: RelFileId) {
        self.pending_sync.lock().remove(&rel);
    }

    /// Makes written pages and extensions durable (fdatasync).
    pub fn sync_relation(&self, rel: RelFileId) -> Result<()> {
        self.backend.sync(FileKey::Relation(rel))
    }
}
