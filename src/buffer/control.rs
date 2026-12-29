//! Flush gate: decides whether a dirty page may be written now, and supplies
//! the fencing token for the write.
//!
//! In ha mode the writer may only write a page whose LSN every reader has
//! already replayed (PolarDB-style flush constraint), and every write must
//! carry the current epoch. Both concerns gate writer I/O, so they share one
//! trait.

use std::fmt;

use super::pool::BufferTag;
use crate::storage::backend::{FenceSource, FenceToken};
use crate::storage::page::{BlockNumber, Lsn, PAGE_SIZE};

/// Policy consulted on every page flush; also supplies the fencing token
/// passed to the storage backend.
pub trait FlushControl: FenceSource + fmt::Debug {
    /// Whether the page may be written now. A `false` leaves it dirty; the
    /// replacement sweep then skips it.
    fn may_flush(&self, tag: BufferTag, page_lsn: Lsn) -> bool;
}

/// Single install mode: flushes are always allowed, the token is fixed.
#[derive(Debug, Clone, Copy)]
pub struct SingleModeFlush {
    fence: FenceToken,
}

impl SingleModeFlush {
    pub const fn new(fence: FenceToken) -> Self {
        Self { fence }
    }
}

impl FlushControl for SingleModeFlush {
    fn may_flush(&self, _tag: BufferTag, _page_lsn: Lsn) -> bool {
        true
    }
}

impl FenceSource for SingleModeFlush {
    fn fence_token(&self) -> FenceToken {
        self.fence
    }
}

/// The pages of `buf`, which holds consecutive blocks starting at `first`.
pub(crate) fn run_pages(
    first: BufferTag,
    buf: &mut [u8],
) -> impl Iterator<Item = (BufferTag, &mut [u8])> {
    (first.blk.0..)
        .zip(buf.as_chunks_mut::<PAGE_SIZE>().0)
        .map(move |(blk, page)| {
            let tag = BufferTag {
                rel: first.rel,
                blk: BlockNumber(blk),
            };
            (tag, &mut page[..])
        })
}

/// Where the pages of a read-only pool come from (a reader node,
/// DESIGN: lazy replay). The pool calls [`PageSource::load`] instead of
/// reading the disk itself; the source hands back the page as of the
/// reader's replay position.
///
/// A pool with a source never writes: its pages are never dirty and
/// relations cannot be extended through it.
pub trait PageSource: Send + Sync + fmt::Debug {
    /// Fills `page` (`PAGE_SIZE` bytes, I/O aligned) with the contents of
    /// `tag`.
    fn load(&self, tag: BufferTag, page: &mut [u8]) -> super::Result<()>;

    /// Fills `buf` with the consecutive pages starting at `first`, and
    /// tells for each whether that worked. The answer for a page is what
    /// [`PageSource::load`] would have given at some point during the call.
    fn load_run(&self, first: BufferTag, buf: &mut [u8]) -> Vec<bool> {
        run_pages(first, buf)
            .map(|(tag, page)| self.load(tag, page).is_ok())
            .collect()
    }

    /// Whether `rel` has been dropped as of the source's position: its
    /// file, if still there, no longer tells how long the relation was.
    fn dropped(&self, _rel: crate::storage::backend::RelFileId) -> bool {
        false
    }
}
