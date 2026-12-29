//! Sequence relations: one page holding the current value.
//!
//! As in PostgreSQL, a sequence changes in place and outside transactions:
//! a value handed out is gone even if its transaction rolls back, and
//! nobody waits for anybody's commit. To keep it from logging every call,
//! a WAL record carries a value [`LOG_AHEAD`] calls further on, and the
//! calls up to there change the page only. After a crash the sequence goes
//! on from the logged value: numbers are skipped, never repeated.
//!
//! Two rules make that safe. The page may have been written with a value
//! older than calls made since, so redo always rebuilds it (`will_init`),
//! whatever its LSN says. And recovery may start at a checkpoint after the
//! last record, so the first call after a checkpoint logs again.

use std::sync::Arc;

use crate::buffer::{BufferError, BufferPool, BufferTag};
use crate::storage::StorageError;
use crate::storage::backend::RelFileId;
use crate::storage::page::{BlockNumber, PageKind, page_lsn};
use crate::storage::slotted::{SlotId, SlottedPage};
use crate::wal::log_and_stamp;
use crate::wal::record::{BlockRef, Record, RmgrId};

/// Calls a WAL record covers beyond the one that wrote it (PostgreSQL's
/// SEQ_LOG_VALS).
pub const LOG_AHEAD: i64 = 32;

/// WAL record kinds.
pub mod info {
    /// The page's whole state.
    pub const SET: u8 = 0;
}

const BLOCK: BlockNumber = BlockNumber(0);
const SLOT: SlotId = SlotId(0);
const STATE_LEN: usize = 17;

#[derive(Debug, thiserror::Error)]
pub enum SequenceError {
    #[error(transparent)]
    Buffer(#[from] BufferError),

    #[error(transparent)]
    Page(#[from] StorageError),

    #[error("corrupt sequence page")]
    Corrupt,

    /// The limit reached, and whether it is the maximum.
    #[error("sequence reached its limit {0}")]
    Exhausted(i64, bool),
}

pub type Result<T> = std::result::Result<T, SequenceError>;

/// What the page holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub last_value: i64,
    /// Calls left before one must log.
    pub log_cnt: i64,
    /// Whether `last_value` was handed out.
    pub is_called: bool,
}

impl State {
    /// A sequence whose next value is `value` (`called`: the one after it).
    pub fn at(value: i64, called: bool) -> Self {
        Self {
            last_value: value,
            log_cnt: 0,
            is_called: called,
        }
    }

    fn encode(self) -> [u8; STATE_LEN] {
        let mut b = [0; STATE_LEN];
        b[..8].copy_from_slice(&self.last_value.to_le_bytes());
        b[8..16].copy_from_slice(&self.log_cnt.to_le_bytes());
        b[16] = u8::from(self.is_called);
        b
    }

    fn decode(b: &[u8]) -> Result<Self> {
        let b: &[u8; STATE_LEN] = b.try_into().map_err(|_| SequenceError::Corrupt)?;
        let int = |at: usize| {
            let mut v = [0; 8];
            v.copy_from_slice(&b[at..at + 8]);
            i64::from_le_bytes(v)
        };
        Ok(Self {
            last_value: int(0),
            log_cnt: int(8),
            is_called: b[16] != 0,
        })
    }
}

/// How a sequence counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Steps {
    pub increment: i64,
    pub min: i64,
    pub max: i64,
    pub cycle: bool,
}

impl Steps {
    /// The value after `v`.
    fn after(&self, v: i64) -> Result<i64> {
        let (limit, restart, up) = if self.increment > 0 {
            (self.max, self.min, true)
        } else {
            (self.min, self.max, false)
        };
        match v.checked_add(self.increment) {
            Some(n) if self.min <= n && n <= self.max => Ok(n),
            _ if self.cycle => Ok(restart),
            _ => Err(SequenceError::Exhausted(limit, up)),
        }
    }
}

/// A value taken from a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Taken {
    pub value: i64,
    /// The WAL record that covers it may not be durable yet: the caller's
    /// transaction must wait for the WAL before the value is relied on.
    pub unflushed: bool,
}

fn read_state(page: &[u8]) -> Result<State> {
    let p = SlottedPage::open(page)?;
    State::decode(p.get_item(SLOT).ok_or(SequenceError::Corrupt)?)
}

fn write_state(page: &mut [u8], s: State) -> Result<()> {
    SlottedPage::open(page)?
        .get_item_mut(SLOT)
        .ok_or(SequenceError::Corrupt)?
        .copy_from_slice(&s.encode());
    Ok(())
}

fn init_page(page: &mut [u8], state: &[u8]) -> Result<()> {
    let mut p = SlottedPage::init(page, PageKind::Heap, 0)?;
    p.add_item(state)?.ok_or(SequenceError::Corrupt)?;
    Ok(())
}

fn log(pool: &BufferPool, rel: RelFileId, page: &mut [u8], logged: State) {
    let mut b = BlockRef::new(rel, BLOCK);
    b.will_init = true;
    b.data = logged.encode().to_vec();
    let mut rec = Record::new(RmgrId::Sequence, info::SET);
    rec.blocks.push(b);
    log_and_stamp(pool.wal(), rec, &mut [page]);
}

/// Writes the first page of the new relation file `rel`.
pub fn create(pool: &Arc<BufferPool>, rel: RelFileId, state: State) -> Result<()> {
    let (_, pin) = pool.extend(rel)?;
    let mut page = pin.write();
    init_page(&mut page, &state.encode())?;
    page.mark_dirty();
    log(pool, rel, &mut page, state);
    Ok(())
}

/// The sequence's current state.
pub fn read(pool: &BufferPool, rel: RelFileId) -> Result<State> {
    let pin = pool.fetch(BufferTag { rel, blk: BLOCK })?;
    let page = pin.read();
    read_state(&page)
}

/// Takes the next value (PostgreSQL's nextval_internal).
pub fn next(pool: &BufferPool, rel: RelFileId, steps: &Steps) -> Result<Taken> {
    if pool.read_only() {
        return Err(BufferError::ReadOnly.into());
    }
    let pin = pool.fetch(BufferTag { rel, blk: BLOCK })?;
    let mut page = pin.write();
    let s = read_state(&page)?;
    let value = if s.is_called {
        steps.after(s.last_value)?
    } else {
        s.last_value
    };
    // Calls this one can be followed by without a record.
    let left = s.log_cnt - i64::from(s.is_called);
    let after_checkpoint = pool.wal().is_some_and(|w| page_lsn(&page) <= w.redo_ptr());
    let logs = !s.is_called || left < 0 || after_checkpoint;
    let state = |last_value, log_cnt| State {
        last_value,
        log_cnt,
        is_called: true,
    };
    write_state(&mut page, state(value, if logs { LOG_AHEAD } else { left }))?;
    page.mark_dirty();
    if logs {
        // Near the end the record stops at the last value there is.
        let mut ahead = value;
        for _ in 0..LOG_AHEAD {
            match steps.after(ahead) {
                Ok(n) => ahead = n,
                Err(_) => break,
            }
        }
        log(pool, rel, &mut page, state(ahead, 0));
    }
    Ok(Taken {
        value,
        unflushed: logs
            || pool
                .wal()
                .is_some_and(|w| page_lsn(&page) > w.flushed_lsn()),
    })
}

/// Moves the sequence to `state`.
pub fn set(pool: &BufferPool, rel: RelFileId, state: State) -> Result<()> {
    if pool.read_only() {
        return Err(BufferError::ReadOnly.into());
    }
    let pin = pool.fetch(BufferTag { rel, blk: BLOCK })?;
    let mut page = pin.write();
    write_state(&mut page, state)?;
    page.mark_dirty();
    log(pool, rel, &mut page, state);
    Ok(())
}

/// Applies a record's block to `page`.
pub fn redo(kind: u8, block: &BlockRef, page: &mut [u8]) -> Result<()> {
    if kind != info::SET {
        return Err(SequenceError::Corrupt);
    }
    init_page(page, &block.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(increment: i64, min: i64, max: i64, cycle: bool) -> Steps {
        Steps {
            increment,
            min,
            max,
            cycle,
        }
    }

    #[test]
    fn state_roundtrip() {
        for s in [State::at(i64::MIN, false), State::at(7, true)] {
            assert_eq!(State::decode(&s.encode()).unwrap(), s);
        }
        assert!(State::decode(&[0; 3]).is_err());
    }

    #[test]
    fn steps_stop_or_cycle_at_the_limits() {
        let up = steps(3, 1, 8, false);
        assert_eq!(up.after(4).unwrap(), 7);
        assert!(matches!(
            up.after(7),
            Err(SequenceError::Exhausted(8, true))
        ));
        assert_eq!(steps(3, 1, 8, true).after(7).unwrap(), 1);
        let down = steps(-1, i64::MIN, -1, false);
        assert!(matches!(
            down.after(i64::MIN),
            Err(SequenceError::Exhausted(i64::MIN, false))
        ));
        assert_eq!(steps(-2, -5, -1, true).after(-5).unwrap(), -1);
    }
}
