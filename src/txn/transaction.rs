//! A transaction as seen by one session: identity, lazily assigned xid,
//! snapshots per isolation level, command ids, lock ownership, and
//! savepoints.
//!
//! # Savepoints (DESIGN r37)
//!
//! There are no subtransaction xids. While a savepoint exists, the heap
//! records every tuple version the transaction inserts or deletes
//! ([`Transaction::record_undo`]); a savepoint is a position in that list.
//! Rolling back to it hands the entries past it to the access layer, which
//! undoes them in the heap (`access::undo`), and restores the in-memory
//! state taken at the savepoint (relation files to drop, table counts).
//! Locks taken since are kept until the transaction ends.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{CommandId, Snapshot, TransactionManager, TxnError, TxnId, Xid};
use crate::interrupt::{Interrupt, Interrupted};
use crate::lock::{LockError, LockManager, LockMode, LockTag, WaitPolicy};
use crate::stats::{StatsCollector, XactCounts};
use crate::storage::backend::RelFileId;
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;

/// Supported isolation levels (DESIGN: no SSI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// A new snapshot per statement; concurrent updates are followed to the
    /// newest version (EvalPlanQual).
    ReadCommitted,
    /// One snapshot for the whole transaction; a concurrent committed update
    /// of a row being changed is a serialization failure (first updater
    /// wins). PostgreSQL's REPEATABLE READ.
    SnapshotIsolation,
}

/// Errors from transaction operations.
#[derive(Debug, thiserror::Error)]
pub enum TransactionError {
    #[error(transparent)]
    Txn(#[from] TxnError),

    #[error(transparent)]
    Lock(#[from] LockError),

    #[error("could not serialize access due to concurrent update")]
    SerializationFailure,

    #[error("transaction is already finished")]
    Finished,

    #[error("too many large values in one transaction")]
    TooManyValues,

    #[error("savepoint \"{0}\" does not exist")]
    NoSavepoint(String),
}

/// What a transaction did to one tuple version, to be undone by a
/// rollback to a savepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoKind {
    /// It inserted the version (undo: the version never becomes visible).
    Inserted,
    /// It set the version's xmax, deleting or updating it (undo: clear it).
    Deleted,
}

/// One tuple version changed while a savepoint existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoEntry {
    pub rel: RelFileId,
    pub blk: BlockNumber,
    pub slot: SlotId,
    pub kind: UndoKind,
}

/// The state a rollback to a savepoint returns to.
#[derive(Debug)]
struct Savepoint {
    name: String,
    undo_len: usize,
    drop_on_commit_len: usize,
    drop_on_abort_len: usize,
    counts: XactCounts,
    catalog_marks: u64,
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, TransactionError>;

/// Counts its transaction as a row locker from the first row lock until
/// dropped (by the transaction, after its locks are released).
#[derive(Debug)]
struct RowLockMark {
    locks: Arc<LockManager>,
    used: AtomicBool,
}

impl Drop for RowLockMark {
    fn drop(&mut self) {
        if *self.used.get_mut() {
            self.locks.remove_row_locker();
        }
    }
}

/// Takes a transaction's row locks (SELECT FOR UPDATE) while its plan runs.
/// The locks are held until the transaction ends.
#[derive(Debug, Clone)]
pub struct RowLocker {
    mark: Arc<RowLockMark>,
    id: TxnId,
    policy: WaitPolicy,
    interrupt: Option<Interrupt>,
    isolation: Isolation,
}

impl RowLocker {
    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    /// `Ok(false)` if `wait` is false and the lock is not free.
    fn acquire(&self, tag: LockTag, mode: LockMode, wait: bool) -> Result<bool> {
        let mut policy = self.policy;
        if !wait {
            policy.lock_timeout = Some(std::time::Duration::ZERO);
        }
        let r = self.mark.locks.acquire_interruptible(
            self.id,
            tag,
            mode,
            policy,
            self.interrupt.as_ref(),
        );
        match r {
            Ok(()) => Ok(true),
            Err(LockError::Timeout) if !wait => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Locks a row by its key in unique index `index`.
    pub fn lock(&self, index: RelFileId, key: Vec<u8>, wait: bool) -> Result<bool> {
        if !self.mark.used.swap(true, Ordering::SeqCst) {
            self.mark.locks.add_row_locker();
        }
        self.acquire(LockTag::Key { index, key }, LockMode::Exclusive, wait)
    }

    /// Takes back one [`RowLocker::lock`].
    pub fn unlock(&self, index: RelFileId, key: Vec<u8>) {
        self.mark
            .locks
            .release(self.id, LockTag::Key { index, key }, LockMode::Exclusive);
    }

    /// Waits until `xid` has ended.
    pub fn wait_for(&self, xid: Xid, wait: bool) -> Result<bool> {
        let tag = LockTag::Transaction(xid);
        let ended = self.acquire(tag.clone(), LockMode::Share, wait)?;
        if ended {
            self.mark.locks.release(self.id, tag, LockMode::Share);
        }
        Ok(ended)
    }
}

/// One transaction. Dropping it without commit or abort aborts it.
#[derive(Debug)]
pub struct Transaction {
    tm: Arc<dyn TransactionManager>,
    locks: Arc<LockManager>,
    id: TxnId,
    xid: Option<Xid>,
    cid: CommandId,
    isolation: Isolation,
    read_only: bool,
    snapshot: Option<Snapshot>,
    policy: WaitPolicy,
    /// The session's statement interrupt: lock waits end when it fires.
    interrupt: Option<Interrupt>,
    /// When the transaction began (now(), CURRENT_TIMESTAMP).
    start_time: crate::types::TimestampMicros,
    finished: bool,
    /// Relation files to delete if the transaction commits (DROP).
    drop_on_commit: Vec<RelFileId>,
    /// Relation files to delete if it aborts (CREATE).
    drop_on_abort: Vec<RelFileId>,
    /// Where this transaction's table counts go when it ends.
    stats: Option<Arc<StatsCollector>>,
    counts: XactCounts,
    /// Set once the transaction changes the system catalogs: the catalog
    /// cache generation to advance when it ends.
    catalog_gen: Option<Arc<AtomicU64>>,
    /// Relation locks taken while recording (see [`Transaction::record_locks`]).
    lock_log: RefCell<Option<Vec<(RelFileId, LockMode)>>>,
    /// Open savepoints, oldest first.
    savepoints: Vec<Savepoint>,
    /// Tuple versions changed since the oldest open savepoint.
    undo: Vec<UndoEntry>,
    /// Relation files created after a savepoint that was rolled back:
    /// deleted whatever the outcome.
    drop_always: Vec<RelFileId>,
    /// How many times the catalogs were marked changed.
    catalog_marks: u64,
    /// How many values it has moved out of their rows (`access::toast`).
    values: u32,
    /// Shared with the plans that lock rows.
    row_mark: Arc<RowLockMark>,
}

impl Transaction {
    pub fn begin(
        tm: Arc<dyn TransactionManager>,
        locks: Arc<LockManager>,
        isolation: Isolation,
        policy: WaitPolicy,
    ) -> Self {
        let id = tm.begin();
        let row_mark = Arc::new(RowLockMark {
            locks: locks.clone(),
            used: AtomicBool::new(false),
        });
        Self {
            tm,
            locks,
            id,
            xid: None,
            cid: CommandId(0),
            isolation,
            read_only: false,
            snapshot: None,
            policy,
            interrupt: None,
            start_time: crate::stats::now_micros(),
            finished: false,
            drop_on_commit: Vec::new(),
            drop_on_abort: Vec::new(),
            stats: None,
            counts: XactCounts::new(),
            catalog_gen: None,
            lock_log: RefCell::new(None),
            savepoints: Vec::new(),
            undo: Vec::new(),
            drop_always: Vec::new(),
            catalog_marks: 0,
            values: 0,
            row_mark,
        }
    }

    /// Reports this transaction's table counts to `stats` when it ends.
    pub fn with_stats(mut self, stats: Arc<StatsCollector>) -> Self {
        self.stats = Some(stats);
        self
    }

    /// Counts a row inserted into table `oid` (for statistics).
    pub fn count_insert(&mut self, oid: u32) {
        self.counts.entry(oid).or_default().inserted += 1;
    }

    /// Counts a row of table `oid` updated (a new version written).
    pub fn count_update(&mut self, oid: u32) {
        self.counts.entry(oid).or_default().updated += 1;
    }

    /// Counts an update of table `oid` already counted by
    /// [`Transaction::count_update`] as HOT.
    pub fn count_hot_update(&mut self, oid: u32) {
        self.counts.entry(oid).or_default().hot_updated += 1;
    }

    /// Counts a row of table `oid` deleted.
    pub fn count_delete(&mut self, oid: u32) {
        self.counts.entry(oid).or_default().deleted += 1;
    }

    /// Changes how later lock waits of this transaction behave.
    pub fn count_truncate(&mut self, oid: u32) {
        let c = self.counts.entry(oid).or_default();
        c.truncated = Some((c.inserted, c.updated, c.deleted));
    }

    pub fn set_policy(&mut self, policy: WaitPolicy) {
        self.policy = policy;
    }

    pub fn policy(&self) -> WaitPolicy {
        self.policy
    }

    /// Lets `interrupt` end this transaction's lock waits.
    pub fn set_interrupt(&mut self, interrupt: Interrupt) {
        self.interrupt = Some(interrupt);
    }

    /// The statement interrupt, if any.
    pub fn interrupt(&self) -> Option<&Interrupt> {
        self.interrupt.as_ref()
    }

    /// When the transaction began, in microseconds since 2000-01-01 UTC.
    pub fn start_time(&self) -> crate::types::TimestampMicros {
        self.start_time
    }

    /// Fails if the running statement was canceled or timed out.
    pub fn check_interrupt(&self) -> std::result::Result<(), Interrupted> {
        self.interrupt.as_ref().map_or(Ok(()), Interrupt::check)
    }

    pub fn id(&self) -> TxnId {
        self.id
    }

    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    /// Whether statements that write are refused (SET TRANSACTION READ
    /// ONLY); the session checks it, not this module.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Sets the access mode; making a read-only transaction read-write is
    /// refused (`false`) once a snapshot has been taken.
    pub fn set_read_only(&mut self, on: bool) -> bool {
        if self.read_only && !on && self.snapshot.is_some() {
            return false;
        }
        self.read_only = on;
        true
    }

    /// Changes the isolation level; refused (`false`) once a snapshot has
    /// been taken (SET TRANSACTION must precede any query).
    pub fn set_isolation(&mut self, isolation: Isolation) -> bool {
        if self.snapshot.is_some() {
            return false;
        }
        self.isolation = isolation;
        true
    }

    pub fn tm(&self) -> &dyn TransactionManager {
        self.tm.as_ref()
    }

    /// The xid, if the transaction has written anything.
    pub fn xid(&self) -> Option<Xid> {
        self.xid
    }

    /// The xid, assigning one (and taking the transaction's own lock) on
    /// first write.
    pub fn write_xid(&mut self) -> Result<Xid> {
        if self.finished {
            return Err(TransactionError::Finished);
        }
        if let Some(x) = self.xid {
            return Ok(x);
        }
        let x = self.tm.assign_xid()?;
        // Never waits: nobody else can hold a brand-new xid's lock.
        self.locks.acquire(
            self.id,
            LockTag::Transaction(x),
            LockMode::Exclusive,
            self.policy,
        )?;
        self.xid = Some(x);
        Ok(x)
    }

    /// A number for a value moved out of its row. With the xid it names the
    /// value for good: numbers are not given back by a rollback to a
    /// savepoint.
    pub fn next_value(&mut self) -> Result<u32> {
        let n = self.values;
        self.values = n.checked_add(1).ok_or(TransactionError::TooManyValues)?;
        Ok(n)
    }

    pub fn command_id(&self) -> CommandId {
        self.cid
    }

    /// Makes this statement's changes visible to the next statement.
    pub fn next_command(&mut self) {
        self.cid = CommandId(self.cid.0 + 1);
    }

    /// Snapshot for a new statement: fresh under Read Committed, the first
    /// one under Snapshot Isolation.
    pub fn statement_snapshot(&mut self) -> Snapshot {
        match (&self.snapshot, self.isolation) {
            (Some(s), Isolation::SnapshotIsolation) => s.clone(),
            _ => {
                let s = self.tm.snapshot_for(self.id);
                self.snapshot = Some(s.clone());
                s
            }
        }
    }

    /// The snapshot of the current statement (taking one if none yet).
    pub fn snapshot(&mut self) -> Snapshot {
        match &self.snapshot {
            Some(s) => s.clone(),
            None => self.statement_snapshot(),
        }
    }

    /// Keeps the rows of the current snapshot from vacuum until the
    /// transaction ends, for a cursor.
    pub fn pin_snapshot(&mut self) {
        self.snapshot();
        self.tm.pin_snapshot(self.id);
    }

    /// Waits until transaction `xid` ends (row update conflicts).
    pub fn wait_for(&self, xid: Xid) -> Result<()> {
        Ok(self
            .locks
            .wait_for_xid(self.id, xid, self.policy, self.interrupt.as_ref())?)
    }

    /// Takes a table lock until the transaction ends.
    pub fn lock_relation(&self, rel: RelFileId, mode: LockMode) -> Result<()> {
        self.locks.acquire_interruptible(
            self.id,
            LockTag::Relation(rel),
            mode,
            self.policy,
            self.interrupt.as_ref(),
        )?;
        if let Some(log) = self.lock_log.borrow_mut().as_mut() {
            log.push((rel, mode));
        }
        Ok(())
    }

    /// Locks a role by its oid until the transaction ends.
    pub fn lock_role(&self, oid: u32, mode: LockMode) -> Result<()> {
        Ok(self.locks.acquire_interruptible(
            self.id,
            LockTag::Role(oid),
            mode,
            self.policy,
            self.interrupt.as_ref(),
        )?)
    }

    /// Starts recording the relation locks this transaction takes (a
    /// prepared statement's cached plan retakes them before it runs).
    pub fn record_locks(&self) {
        *self.lock_log.borrow_mut() = Some(Vec::new());
    }

    /// Stops recording and returns the relation locks taken since
    /// [`Transaction::record_locks`].
    pub fn recorded_locks(&self) -> Vec<(RelFileId, LockMode)> {
        self.lock_log.borrow_mut().take().unwrap_or_default()
    }

    /// Locks a key value of unique index `index` until the transaction
    /// ends (foreign keys: Share on a referenced parent key, Exclusive to
    /// remove or change it).
    pub fn lock_key(&self, index: RelFileId, key: Vec<u8>, mode: LockMode) -> Result<()> {
        Ok(self.locks.acquire_interruptible(
            self.id,
            LockTag::Key { index, key },
            mode,
            self.policy,
            self.interrupt.as_ref(),
        )?)
    }

    /// Releases one [`Transaction::lock_key`].
    pub fn unlock_key(&self, index: RelFileId, key: Vec<u8>, mode: LockMode) {
        self.locks
            .release(self.id, LockTag::Key { index, key }, mode);
    }

    /// What a plan needs to lock rows for this transaction.
    pub fn row_locker(&self) -> RowLocker {
        RowLocker {
            mark: self.row_mark.clone(),
            id: self.id,
            policy: self.policy,
            interrupt: self.interrupt.clone(),
            isolation: self.isolation,
        }
    }

    /// See [`LockManager::rows_may_be_locked`].
    pub fn rows_may_be_locked(&self) -> bool {
        self.locks.rows_may_be_locked()
    }

    /// Deletes `rel`'s file if this transaction aborts (it created it).
    pub fn drop_on_abort(&mut self, rel: RelFileId) {
        self.drop_on_abort.push(rel);
    }

    /// Deletes `rel`'s file once this transaction commits (it dropped it).
    pub fn drop_on_commit(&mut self, rel: RelFileId) {
        self.drop_on_commit.push(rel);
    }

    /// Records that this transaction changed the system catalogs: `gen`
    /// advances when it ends, after its outcome is visible and before its
    /// locks go, so a session that waited on one of its locks never reads
    /// a cached definition from before it.
    pub fn mark_catalog_changed(&mut self, counter: &Arc<AtomicU64>) {
        self.catalog_marks += 1;
        if self.catalog_gen.is_none() {
            self.catalog_gen = Some(counter.clone());
        }
    }

    /// Whether this transaction has changed the system catalogs.
    pub fn changed_catalog(&self) -> bool {
        self.catalog_gen.is_some()
    }

    /// Notes a tuple version this transaction changed, if a savepoint may
    /// need to undo it (called by the heap right after the change).
    pub fn record_undo(&mut self, entry: UndoEntry) {
        if !self.savepoints.is_empty() {
            self.undo.push(entry);
        }
    }

    /// Forgets the change noted last if it is `entry`: the heap has undone
    /// it, and its slot may be reused before a rollback to a savepoint.
    pub fn forget_undo(&mut self, entry: &UndoEntry) {
        if self.undo.last() == Some(entry) {
            self.undo.pop();
        }
    }

    /// Whether any savepoint is open.
    pub fn has_savepoints(&self) -> bool {
        !self.savepoints.is_empty()
    }

    /// Opens savepoint `name` (an existing one of that name is hidden
    /// until this one is released).
    pub fn savepoint(&mut self, name: &str) {
        self.savepoints.push(Savepoint {
            name: name.to_owned(),
            undo_len: self.undo.len(),
            drop_on_commit_len: self.drop_on_commit.len(),
            drop_on_abort_len: self.drop_on_abort.len(),
            counts: self.counts.clone(),
            catalog_marks: self.catalog_marks,
        });
    }

    /// How many savepoints are open.
    pub fn savepoint_depth(&self) -> usize {
        self.savepoints.len()
    }

    /// Position of the newest savepoint named `name`.
    fn find_savepoint(&self, name: &str) -> Result<usize> {
        self.savepoints
            .iter()
            .rposition(|s| s.name == name)
            .ok_or_else(|| TransactionError::NoSavepoint(name.to_owned()))
    }

    /// Releases the newest savepoint named `name` and every later one;
    /// their changes become part of the enclosing savepoint (or of the
    /// transaction).
    pub fn release_savepoint(&mut self, name: &str) -> Result<()> {
        let i = self.find_savepoint(name)?;
        self.savepoints.truncate(i);
        if self.savepoints.is_empty() {
            self.undo.clear();
        }
        Ok(())
    }

    /// Rolls back to the newest savepoint named `name`, which stays open
    /// (later ones are released). Returns the tuple versions to undo in
    /// the heap, newest first; the caller must undo them all or abort the
    /// transaction. Relation files created since are deleted when the
    /// transaction ends, whatever its outcome; files dropped since are
    /// kept; the changes since count as aborted in the table statistics;
    /// a catalog change since advances the catalog generation at once, so
    /// cached plans built on it are rebuilt.
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<Vec<UndoEntry>> {
        if self.finished {
            return Err(TransactionError::Finished);
        }
        let i = self.find_savepoint(name)?;
        self.savepoints.truncate(i + 1);
        let sp = &self.savepoints[i];
        let mut undone = self.undo.split_off(sp.undo_len);
        undone.reverse();
        self.drop_on_commit.truncate(sp.drop_on_commit_len);
        self.drop_always
            .extend(self.drop_on_abort.drain(sp.drop_on_abort_len..));
        let since = subtract_counts(&self.counts, &sp.counts);
        self.counts = sp.counts.clone();
        if let Some(stats) = &self.stats {
            stats.apply(&since, false);
        }
        if self.catalog_marks != sp.catalog_marks
            && let Some(g) = &self.catalog_gen
        {
            g.fetch_add(1, Ordering::AcqRel);
        }
        Ok(undone)
    }

    pub fn commit(mut self) -> Result<()> {
        self.finish(true)
    }

    pub fn abort(mut self) -> Result<()> {
        self.finish(false)
    }

    fn finish(&mut self, commit: bool) -> Result<()> {
        if self.finished {
            return Err(TransactionError::Finished);
        }
        self.finished = true;
        let mut drop = if commit {
            std::mem::take(&mut self.drop_on_commit)
        } else {
            std::mem::take(&mut self.drop_on_abort)
        };
        drop.append(&mut self.drop_always);
        let res = match self.xid {
            Some(x) if commit => self
                .tm
                .commit_interruptible(x, &drop, self.interrupt.as_ref()),
            Some(x) => self.tm.abort_dropping(x, &drop),
            None => Ok(()),
        };
        if let Some(stats) = &self.stats {
            stats.apply(&self.counts, commit && res.is_ok());
        }
        if let Some(g) = self.catalog_gen.take() {
            g.fetch_add(1, Ordering::AcqRel);
        }
        // Locks go after the outcome is recorded, so waiters see it.
        self.locks.release_all(self.id);
        self.tm.release_snapshot(self.id);
        Ok(res?)
    }
}

/// `now - then` per table (the changes made since `then` was copied).
fn subtract_counts(now: &XactCounts, then: &XactCounts) -> XactCounts {
    let mut out = XactCounts::new();
    for (&oid, c) in now {
        let t = then.get(&oid).copied().unwrap_or_default();
        let d = crate::stats::RelCounts {
            inserted: c.inserted.saturating_sub(t.inserted),
            updated: c.updated.saturating_sub(t.updated),
            hot_updated: c.hot_updated.saturating_sub(t.hot_updated),
            deleted: c.deleted.saturating_sub(t.deleted),
            truncated: None, // undone: the table has its old file again
        };
        if d != crate::stats::RelCounts::default() {
            out.insert(oid, d);
        }
    }
    out
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.finish(false);
        }
    }
}
