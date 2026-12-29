//! Reading ahead of a sequential pass over a relation.
//!
//! With direct I/O nothing reads ahead for us, and a request costs about
//! the same whatever its size (0.9 ms on the dev VM, for 8 kB as for
//! 512 kB). A pass therefore reads the blocks it is about to need in runs:
//! one request for up to [`MAX_READ_AHEAD`] consecutive blocks.
//!
//! The run is read by the thread that needs its first block, which waits
//! for all of it (PostgreSQL 18 combines reads the same way, up to
//! `io_combine_limit`, and also overlaps them with `io_workers`). Nothing
//! is read in the background, so no read outlives the lock on the relation.

use super::{BufferPool, BufferTag};
use crate::storage::AlignedBuf;
use crate::storage::backend::RelFileId;
use crate::storage::page::{BlockNumber, PAGE_SIZE};

/// Most pages read in one request (512 kB).
pub const MAX_READ_AHEAD: usize = 64;

/// The state of one sequential pass.
///
/// The first block that is not resident is read alone and each further
/// read is twice as long as the one before, so that a pass that ends early
/// (LIMIT) has read little for nothing.
#[derive(Debug)]
pub struct ReadAhead {
    /// Blocks below this one were looked at already.
    done: u32,
    /// Pages to read the next time a block is missing.
    run: usize,
    /// Where runs are read; allocated for the first one.
    buf: Option<AlignedBuf>,
}

impl Default for ReadAhead {
    fn default() -> Self {
        Self {
            done: 0,
            run: 1,
            buf: None,
        }
    }
}

impl ReadAhead {
    /// To be called before the pass fetches block `blk` of `rel`, of which
    /// it will read the blocks below `end`. Blocks must come in ascending
    /// order.
    ///
    /// This is only an optimization and has no result: a block that could
    /// not be read ahead is read by the fetch, which reports what is wrong
    /// with it.
    pub fn before(&mut self, pool: &BufferPool, rel: RelFileId, blk: u32, end: u32) {
        if blk < self.done {
            return;
        }
        self.done = blk.saturating_add(1);
        let tag = |b| BufferTag {
            rel,
            blk: BlockNumber(b),
        };
        if pool.is_resident(tag(blk)) {
            return;
        }
        let run = self.run;
        self.run = (run * 2).min(MAX_READ_AHEAD);
        let missing = (blk..end)
            .take(run)
            .take_while(|&b| b == blk || !pool.is_resident(tag(b)))
            .count();
        if missing < 2 {
            return; // the fetch reads one block just as well
        }
        if self.buf.as_ref().is_none_or(|b| b.len() < run * PAGE_SIZE) {
            // Short of memory: go on one block at a time.
            self.buf = AlignedBuf::new(run * PAGE_SIZE).ok();
        }
        let Some(buf) = &mut self.buf else { return };
        let read = pool.read_run(tag(blk), &mut buf[..missing * PAGE_SIZE]);
        self.done = blk.saturating_add(read.max(1) as u32);
    }
}
