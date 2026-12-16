//! Rollback to a savepoint (DESIGN r37): undoes in the heap the tuple
//! versions a transaction changed since the savepoint.
//!
//! PostgreSQL gives each subtransaction its own xid and marks it aborted;
//! here, as in Oracle and InnoDB, a savepoint is a position in a list of
//! changes, and rolling back applies the inverse of each change: an
//! inserted version is killed (xmin invalid), a deleted or updated one gets
//! its xmax cleared. Index entries are left for vacuum. The cost is one
//! page visit per changed page instead of PostgreSQL's single abort record.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::heap::{HeapError, HeapFile, Result, UNDO_KILL, UNDO_REVIVE};
use crate::buffer::BufferPool;
use crate::storage::backend::RelFileId;
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;
use crate::txn::{Transaction, TransactionError, UndoKind};

/// Rolls `txn` back to its newest savepoint named `name` (which stays
/// open), undoing its heap changes since then page by page. On an error the
/// transaction must be aborted: some changes may not have been undone.
pub fn rollback_to_savepoint(
    pool: &Arc<BufferPool>,
    txn: &mut Transaction,
    name: &str,
) -> Result<()> {
    let entries = txn.rollback_to_savepoint(name)?;
    if entries.is_empty() {
        return Ok(());
    }
    // Changes are recorded only after the xid was assigned.
    let xid = txn
        .xid()
        .ok_or(HeapError::Transaction(TransactionError::Finished))?;
    let mut pages: BTreeMap<(RelFileId, BlockNumber), Vec<(SlotId, u8)>> = BTreeMap::new();
    for e in entries {
        let action = match e.kind {
            UndoKind::Inserted => UNDO_KILL,
            UndoKind::Deleted => UNDO_REVIVE,
        };
        pages
            .entry((e.rel, e.blk))
            .or_default()
            .push((e.slot, action));
    }
    let mut heap: Option<HeapFile> = None;
    for ((rel, blk), actions) in pages {
        if heap.as_ref().is_none_or(|h| h.rel() != rel) {
            heap = Some(HeapFile::open(rel, pool.clone())?);
        }
        if let Some(h) = &heap {
            h.undo(blk, xid, &actions)?;
        }
    }
    Ok(())
}
