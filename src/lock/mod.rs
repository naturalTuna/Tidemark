//! Transaction-level lock manager (heavyweight locks).
//!
//! Every transaction-level wait goes through here (DESIGN: lock manager),
//! so that deadlocks can be detected: table locks, and waiting for another
//! transaction to end (a transaction holds its own transaction lock in
//! Exclusive mode from xid assignment to commit/abort; waiting for it is
//! taking that lock in Share mode, as in PostgreSQL's XactLockTableWait).
//!
//! Locks are owned by [`TxnId`]s and released together at transaction end.
//! Requests are granted if they conflict neither with modes held by other
//! owners nor with earlier waiters (FIFO), unless the owner already holds
//! the lock. On release, waiters are granted in queue order as far as
//! possible (PostgreSQL's ProcLockWakeup).
//!
//! A wait that lasts `deadlock_timeout` checks the wait-for graph once; if
//! the waiter is in a cycle, its request fails with [`LockError::Deadlock`]
//! (PostgreSQL's deadlock_timeout and DeadLockCheck; the requester is the
//! victim). Latches are never part of this graph (DESIGN).
//!
//! Row-level key locks (DESIGN r2/r13) live in the same table, keyed by
//! (unique index, encoded key value) rather than TID, so a foreign key's
//! shared lock on a parent key survives updates of the parent row. Their
//! number is bounded; a request beyond the bound fails (PostgreSQL's "out
//! of shared memory").
//!
//! SELECT FOR UPDATE locks a row by the same tags, in Exclusive mode, so it
//! also excludes new references to the row (which take Share). An UPDATE or
//! DELETE takes RowShare for the moment of its change, which conflicts with
//! Exclusive but not with a foreign key's Share.
//!
//! The table is one mutex with one condition variable; PostgreSQL
//! partitions it 16 ways. Deadlock detection needs a consistent view of all
//! waits, which one mutex gives directly.

mod mode;

pub use mode::LockMode;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::interrupt::{Interrupt, Interrupted};
use crate::stats::wait::{WaitCounter, WaitEventStats};
use crate::storage::backend::RelFileId;
use crate::txn::{TxnId, Xid};

/// What a lock protects.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LockTag {
    /// A table (or index).
    Relation(RelFileId),
    /// A transaction, held by itself until it ends.
    Transaction(Xid),
    /// A key value of a unique index (memcomparable encoding): foreign
    /// keys share-lock the parent key they reference.
    Key { index: RelFileId, key: Vec<u8> },
    /// A role (its oid), against DROP ROLE while something comes to refer
    /// to it. 0 stands for PUBLIC.
    Role(u32),
    /// What an application agreed on: a number, or `two` of 32 bits side by
    /// side (advisory locks).
    Advisory { key: i64, two: bool },
}

impl LockTag {
    /// Whether it counts against the bound on key locks.
    fn is_key(&self) -> bool {
        matches!(self, LockTag::Key { .. } | LockTag::Advisory { .. })
    }

    /// Index into [`LockManager::waits`], in [`WAIT_EVENTS`] order.
    fn wait_index(&self) -> usize {
        match self {
            LockTag::Relation(_) => 0,
            LockTag::Transaction(_) => 1,
            LockTag::Key { .. } => 2,
            LockTag::Role(_) => 3,
            LockTag::Advisory { .. } => 4,
        }
    }
}

/// Wait event names of the lock tags (PostgreSQL's Lock wait events;
/// `key` and `role` have no counterpart there: it counts a role under
/// `object`).
const WAIT_EVENTS: [&str; 5] = ["relation", "transactionid", "key", "role", "advisory"];

/// Default bound on the number of key locks (distinct locked keys).
pub const DEFAULT_MAX_KEY_LOCKS: usize = 1_000_000;

/// Errors from lock acquisition.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LockError {
    #[error("canceling statement due to lock timeout")]
    Timeout,

    #[error("deadlock detected")]
    Deadlock,

    #[error("out of shared memory: the key lock table is full ({0} keys)")]
    OutOfKeyLocks(usize),

    /// The waiting statement was canceled or timed out.
    #[error(transparent)]
    Interrupted(#[from] Interrupted),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, LockError>;

/// Waiting policy for one request.
#[derive(Debug, Clone, Copy)]
pub struct WaitPolicy {
    /// Give up after this long (`None`: wait forever; PostgreSQL's
    /// lock_timeout = 0).
    pub lock_timeout: Option<Duration>,
    /// Check for deadlocks once a wait has lasted this long.
    pub deadlock_timeout: Duration,
}

impl Default for WaitPolicy {
    fn default() -> Self {
        Self {
            lock_timeout: None,
            deadlock_timeout: Duration::from_secs(1),
        }
    }
}

#[derive(Debug)]
struct Waiter {
    owner: TxnId,
    mode: LockMode,
    granted: Arc<AtomicBool>,
}

/// Acquisition counts per mode.
type Counts = [u32; LockMode::COUNT];

#[derive(Debug, Default)]
struct LockState {
    /// Granted modes per owner, with acquisition counts. A list: a lock
    /// usually has one or a few holders, and a map cost a hash per request
    /// and its own allocation for every lock taken.
    holders: Vec<(TxnId, Counts)>,
    waiters: VecDeque<Waiter>,
}

impl LockState {
    fn holds_any(&self, owner: TxnId) -> bool {
        self.holders.iter().any(|(o, _)| *o == owner)
    }

    /// Whether `owner` or one it acts for holds the lock.
    fn held_by_us(&self, owner: TxnId, joined: &Joined) -> bool {
        self.holders.iter().any(|(o, _)| joined.same(*o, owner))
    }

    fn counts(&self, owner: TxnId) -> Option<&Counts> {
        self.holders
            .iter()
            .find(|(o, _)| *o == owner)
            .map(|(_, c)| c)
    }

    /// Removes `owner`'s holds; false if it held nothing.
    fn remove_holder(&mut self, owner: TxnId) -> bool {
        match self.holders.iter().position(|(o, _)| *o == owner) {
            Some(i) => {
                self.holders.swap_remove(i);
                true
            }
            None => false,
        }
    }

    /// Whether `mode` conflicts with a mode held by an owner other than
    /// `owner`.
    fn conflicts_with_holders(&self, owner: TxnId, mode: LockMode, joined: &Joined) -> bool {
        self.holders.iter().any(|(o, counts)| {
            !joined.same(*o, owner)
                && LockMode::ALL
                    .iter()
                    .any(|m| counts[m.index()] > 0 && mode.conflicts(*m))
        })
    }

    fn grant(&mut self, owner: TxnId, mode: LockMode) {
        match self.holders.iter_mut().find(|(o, _)| *o == owner) {
            Some((_, counts)) => counts[mode.index()] += 1,
            None => {
                let mut counts = [0; LockMode::COUNT];
                counts[mode.index()] = 1;
                self.holders.push((owner, counts));
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.holders.is_empty() && self.waiters.is_empty()
    }

    /// Grants waiters in queue order while they are compatible with the
    /// holders and with the waiters still ahead of them.
    fn wake(&mut self, joined: &Joined) -> bool {
        let mut woke = false;
        let mut still_waiting: Vec<LockMode> = Vec::new();
        let mut i = 0;
        while i < self.waiters.len() {
            let w = &self.waiters[i];
            let blocked_by_queue = still_waiting.iter().any(|m| w.mode.conflicts(*m));
            if !blocked_by_queue && !self.conflicts_with_holders(w.owner, w.mode, joined) {
                if let Some(w) = self.waiters.remove(i) {
                    w.granted.store(true, Ordering::SeqCst);
                    self.grant(w.owner, w.mode);
                    woke = true;
                }
            } else {
                still_waiting.push(w.mode);
                i += 1;
            }
        }
        woke
    }
}

/// Records a blocked request's wait when it ends, on every return path.
struct WaitTimer<'a> {
    counter: &'a WaitCounter,
    start: Instant,
}

impl Drop for WaitTimer<'_> {
    fn drop(&mut self) {
        self.counter.record_since(self.start);
    }
}

/// The transactions that act for another owner too: a session's, for the
/// owner of the locks that the session keeps ([`LockManager::join`]).
#[derive(Debug, Default)]
struct Joined(HashMap<TxnId, TxnId>);

impl Joined {
    fn of(&self, owner: TxnId) -> TxnId {
        match self.0.is_empty() {
            true => owner,
            false => self.0.get(&owner).copied().unwrap_or(owner),
        }
    }

    fn same(&self, a: TxnId, b: TxnId) -> bool {
        a == b || self.of(a) == self.of(b)
    }
}

/// The locks, and per owner the tags it holds or waits for, so that the
/// end of a transaction visits its own locks only (PostgreSQL keeps a
/// backend-local LOCALLOCK table for this). A tag may be listed for an
/// owner that no longer holds it (released, or its wait failed); releasing
/// then finds nothing.
#[derive(Debug, Default)]
struct Table {
    locks: HashMap<LockTag, LockState>,
    owned: HashMap<TxnId, Vec<LockTag>>,
    joined: Joined,
}

impl Table {
    fn forget(&mut self, owner: TxnId, tag: &LockTag) {
        if let Some(tags) = self.owned.get_mut(&owner) {
            if let Some(i) = tags.iter().rposition(|t| t == tag) {
                tags.swap_remove(i);
            }
            if tags.is_empty() {
                self.owned.remove(&owner);
            }
        }
    }
}

/// The lock manager.
#[derive(Debug)]
pub struct LockManager {
    table: Mutex<Table>,
    cv: Condvar,
    /// Key lock entries in `table` (changed under its mutex).
    keys: AtomicUsize,
    max_keys: usize,
    /// Transactions that lock rows with SELECT FOR UPDATE.
    row_lockers: AtomicUsize,
    /// Blocked requests per tag kind, however they ended.
    waits: [WaitCounter; WAIT_EVENTS.len()],
}

impl Default for LockManager {
    fn default() -> Self {
        Self::with_key_limit(DEFAULT_MAX_KEY_LOCKS)
    }
}

/// One granted or awaited lock (pg_locks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInfo {
    pub tag: LockTag,
    pub mode: LockMode,
    pub owner: TxnId,
    pub granted: bool,
}

impl LockManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// All locks held or waited for right now: one entry per owner and
    /// mode (waiters after holders of the same lock).
    pub fn snapshot(&self) -> Vec<LockInfo> {
        let table = self.table.lock();
        let mut out = Vec::new();
        for (tag, st) in table.locks.iter() {
            for &(owner, ref counts) in &st.holders {
                for m in LockMode::ALL {
                    if counts[m.index()] > 0 {
                        out.push(LockInfo {
                            tag: tag.clone(),
                            mode: m,
                            owner,
                            granted: true,
                        });
                    }
                }
            }
            for w in &st.waiters {
                out.push(LockInfo {
                    tag: tag.clone(),
                    mode: w.mode,
                    owner: w.owner,
                    granted: false,
                });
            }
        }
        out
    }

    /// A lock manager holding at most `max_keys` key locks.
    pub fn with_key_limit(max_keys: usize) -> Self {
        Self {
            table: Mutex::new(Table::default()),
            cv: Condvar::new(),
            keys: AtomicUsize::new(0),
            max_keys,
            row_lockers: AtomicUsize::new(0),
            waits: Default::default(),
        }
    }

    /// Cumulative waits of requests that blocked, per tag kind.
    pub fn wait_stats(&self) -> Vec<WaitEventStats> {
        WAIT_EVENTS
            .iter()
            .zip(&self.waits)
            .map(|(event, c)| WaitEventStats {
                event_type: "Lock",
                event,
                totals: c.totals(),
            })
            .collect()
    }

    /// Counts a transaction that is about to lock rows (once each). It must
    /// do so before it looks at the first row: see
    /// [`LockManager::rows_may_be_locked`].
    pub fn add_row_locker(&self) {
        self.row_lockers.fetch_add(1, Ordering::SeqCst);
    }

    /// Takes back [`LockManager::add_row_locker`], after the locks are gone.
    pub fn remove_row_locker(&self) {
        self.row_lockers.fetch_sub(1, Ordering::SeqCst);
    }

    /// Whether a row about to be updated or deleted may be locked by SELECT
    /// FOR UPDATE, so that its key lock must be asked for first. Read while
    /// holding the row's page latch: a locker counts itself, then locks the
    /// key, then looks at the row under the latch. If this returns false,
    /// the locker's look comes after our change and finds it.
    pub fn rows_may_be_locked(&self) -> bool {
        self.row_lockers.load(Ordering::SeqCst) > 0
    }

    /// Number of key locks in the table (tests and diagnostics).
    pub fn key_locks(&self) -> usize {
        let _t = self.table.lock();
        self.keys.load(Ordering::SeqCst)
    }

    /// Removes `tag`'s entry if nothing holds or waits for it.
    fn remove_if_empty(&self, table: &mut HashMap<LockTag, LockState>, tag: &LockTag) {
        if table.get(tag).is_some_and(LockState::is_empty) {
            table.remove(tag);
            if tag.is_key() {
                self.keys.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Acquires `tag` in `mode` for `owner`, waiting as `policy` allows.
    pub fn acquire(
        &self,
        owner: TxnId,
        tag: LockTag,
        mode: LockMode,
        policy: WaitPolicy,
    ) -> Result<()> {
        self.acquire_interruptible(owner, tag, mode, policy, None)
    }

    /// As [`LockManager::acquire`], but a wait also ends when `interrupt`
    /// fires (whoever cancels calls [`LockManager::wake_all`]).
    pub fn acquire_interruptible(
        &self,
        owner: TxnId,
        tag: LockTag,
        mode: LockMode,
        policy: WaitPolicy,
        interrupt: Option<&Interrupt>,
    ) -> Result<()> {
        let mut table = self.table.lock();
        let t = &mut *table;
        let state = match t.locks.get_mut(&tag) {
            Some(state) => state,
            None => {
                if tag.is_key() {
                    if self.keys.load(Ordering::SeqCst) >= self.max_keys {
                        return Err(LockError::OutOfKeyLocks(self.max_keys));
                    }
                    self.keys.fetch_add(1, Ordering::SeqCst);
                }
                t.locks.entry(tag.clone()).or_default()
            }
        };
        let holds = state.held_by_us(owner, &t.joined);
        if !state.holds_any(owner) {
            t.owned.entry(owner).or_default().push(tag.clone());
        }
        let ahead_conflict = !holds && state.waiters.iter().any(|w| mode.conflicts(w.mode));
        if !ahead_conflict && !state.conflicts_with_holders(owner, mode, &t.joined) {
            state.grant(owner, mode);
            return Ok(());
        }

        let granted = Arc::new(AtomicBool::new(false));
        state.waiters.push_back(Waiter {
            owner,
            mode,
            granted: granted.clone(),
        });
        let start = Instant::now();
        let _timer = WaitTimer {
            counter: &self.waits[tag.wait_index()],
            start,
        };
        let deadline = policy.lock_timeout.map(|t| start + t);
        let mut deadlock_check = Some(start + policy.deadlock_timeout);
        loop {
            if granted.load(Ordering::SeqCst) {
                return Ok(());
            }
            let now = Instant::now();
            let failure = if let Some(Err(i)) = interrupt.map(Interrupt::check) {
                Some(LockError::Interrupted(i))
            } else if deadline.is_some_and(|d| now >= d) {
                Some(LockError::Timeout)
            } else if deadlock_check.is_some_and(|d| now >= d) {
                // Checked once, like PostgreSQL: a cycle completed later is
                // found by the waiter whose wait completes it.
                deadlock_check = None;
                Self::in_cycle(&table, owner).then_some(LockError::Deadlock)
            } else {
                None
            };
            if let Some(err) = failure {
                let t = &mut *table;
                Self::cancel_wait(&mut t.locks, &tag, &granted);
                // Our departure may unblock waiters queued behind us.
                let joined = &t.joined;
                if t.locks.get_mut(&tag).is_some_and(|s| s.wake(joined)) {
                    self.cv.notify_all();
                }
                if !t.locks.get(&tag).is_some_and(|s| s.holds_any(owner)) {
                    t.forget(owner, &tag);
                }
                self.remove_if_empty(&mut t.locks, &tag);
                return if granted.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(err)
                };
            }
            let statement_deadline = interrupt.and_then(Interrupt::deadline);
            match [deadline, deadlock_check, statement_deadline]
                .into_iter()
                .flatten()
                .min()
            {
                Some(d) => {
                    self.cv.wait_until(&mut table, d);
                }
                None => self.cv.wait(&mut table),
            }
        }
    }

    /// Whether `me` waits in a cycle of the wait-for graph. An owner waits
    /// for every other owner holding a conflicting mode on the lock it is
    /// queued for, and for every conflicting waiter queued ahead of it.
    fn in_cycle(table: &Table, me: TxnId) -> bool {
        let joined = &table.joined;
        let me = joined.of(me);
        let mut edges: HashMap<TxnId, Vec<TxnId>> = HashMap::new();
        for state in table.locks.values() {
            for (i, w) in state.waiters.iter().enumerate() {
                let out = edges.entry(joined.of(w.owner)).or_default();
                for (holder, counts) in &state.holders {
                    if !joined.same(*holder, w.owner)
                        && LockMode::ALL
                            .iter()
                            .any(|m| counts[m.index()] > 0 && w.mode.conflicts(*m))
                    {
                        out.push(joined.of(*holder));
                    }
                }
                for ahead in state.waiters.iter().take(i) {
                    if !joined.same(ahead.owner, w.owner) && w.mode.conflicts(ahead.mode) {
                        out.push(joined.of(ahead.owner));
                    }
                }
            }
        }
        // Depth-first search for a path from `me` back to `me`.
        let mut stack: Vec<TxnId> = edges.get(&me).cloned().unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        while let Some(t) = stack.pop() {
            if t == me {
                return true;
            }
            if seen.insert(t)
                && let Some(next) = edges.get(&t)
            {
                stack.extend(next.iter().copied());
            }
        }
        false
    }

    /// Removes our queued request (if not granted meanwhile).
    fn cancel_wait(
        table: &mut HashMap<LockTag, LockState>,
        tag: &LockTag,
        granted: &Arc<AtomicBool>,
    ) {
        if let Some(state) = table.get_mut(tag) {
            state.waiters.retain(|w| !Arc::ptr_eq(&w.granted, granted));
        }
    }

    /// Releases one acquisition of `tag` in `mode`.
    pub fn release(&self, owner: TxnId, tag: LockTag, mode: LockMode) {
        let mut table = self.table.lock();
        let t = &mut *table;
        let Some(state) = t.locks.get_mut(&tag) else {
            return;
        };
        let mut gone = false;
        if let Some((_, counts)) = state.holders.iter_mut().find(|(o, _)| *o == owner) {
            let c = &mut counts[mode.index()];
            *c = c.saturating_sub(1);
            gone = counts.iter().all(|&c| c == 0);
        }
        if gone {
            state.remove_holder(owner);
        }
        let woke = state.wake(&t.joined);
        if gone {
            t.forget(owner, &tag);
        }
        self.remove_if_empty(&mut t.locks, &tag);
        if woke {
            self.cv.notify_all();
        }
    }

    /// Releases every lock held by `owner` (at transaction end).
    pub fn release_all(&self, owner: TxnId) {
        let mut table = self.table.lock();
        let table = &mut *table;
        table.joined.0.remove(&owner);
        let Some(tags) = table.owned.remove(&owner) else {
            return;
        };
        let mut woke = false;
        for tag in &tags {
            if let Some(state) = table.locks.get_mut(tag)
                && state.remove_holder(owner)
            {
                woke |= state.wake(&table.joined);
            }
            self.remove_if_empty(&mut table.locks, tag);
        }
        if woke {
            self.cv.notify_all();
        }
    }

    /// Until its end, transaction `txn` acts for `session` as well: neither
    /// waits for the other, and a deadlock may go through both.
    pub fn join(&self, txn: TxnId, session: TxnId) {
        self.table.lock().joined.0.insert(txn, session);
    }

    /// Waits until transaction `xid` has ended (its lock is free).
    pub fn wait_for_xid(
        &self,
        owner: TxnId,
        xid: Xid,
        policy: WaitPolicy,
        interrupt: Option<&Interrupt>,
    ) -> Result<()> {
        let tag = LockTag::Transaction(xid);
        self.acquire_interruptible(owner, tag.clone(), LockMode::Share, policy, interrupt)?;
        self.release(owner, tag, LockMode::Share);
        Ok(())
    }

    /// Wakes every waiter to look at its interrupt again (after a cancel).
    pub fn wake_all(&self) {
        // Holding the table orders this after a waiter's check, so the
        // notification cannot fall between its check and its wait.
        let _t = self.table.lock();
        self.cv.notify_all();
    }

    /// Modes `owner` holds on `tag` (diagnostics and tests).
    pub fn held(&self, owner: TxnId, tag: LockTag) -> Vec<LockMode> {
        let table = self.table.lock();
        table
            .locks
            .get(&tag)
            .and_then(|s| s.counts(owner))
            .map(|counts| {
                LockMode::ALL
                    .iter()
                    .copied()
                    .filter(|m| counts[m.index()] > 0)
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
