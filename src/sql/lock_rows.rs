//! SELECT ... FOR UPDATE (PostgreSQL's LockRows node).
//!
//! PostgreSQL writes the locker's xid into the row's xmax. Here a row lock
//! lives only in memory, on the row's keys in the lock manager (DESIGN
//! [constraints]): a crash ends every transaction anyway, no page is
//! dirtied and nothing is logged. UPDATE and DELETE ask for the key lock
//! when some transaction locks rows (`writer::change_row`).

use std::sync::Arc;

use super::error::{Result, SqlError, code};
use super::exec::{ExecEnv, Operator, Row, passes};
use super::expr::Expr;
use super::plan::{Plan, RowWait, tid_of};
use crate::access::heap::{HeapFile, TmResult};
use crate::access::toast::Toast;
use crate::access::tuple::{Tid, TupleDesc, TupleHeader, deform_tuple};
use crate::catalog::{Catalog, IndexInfo, RelationInfo};
use crate::storage::backend::RelFileId;
use crate::txn::{Isolation, RowLocker};
use crate::types::Value;

pub(super) struct LockRows {
    input: Box<dyn Operator>,
    env: Arc<ExecEnv>,
    locker: RowLocker,
    heap: HeapFile,
    desc: TupleDesc,
    toast: Toast,
    table: Arc<RelationInfo>,
    indexes: Vec<IndexInfo>,
    filter: Option<Expr>,
    exprs: Vec<Expr>,
    wait: RowWait,
}

/// Key locks held on one row: unique index and key.
type RowKeys = Vec<(RelFileId, Vec<u8>)>;

/// The outcome for one row.
enum Locked {
    /// Locked as the scan saw it.
    Same,
    /// Locked, but a newer version than the scan saw.
    Newer(Row),
    /// Gone, or locked by someone else (SKIP LOCKED).
    Skip,
}

impl LockRows {
    pub fn new(plan: &Plan, input: Box<dyn Operator>, env: &Arc<ExecEnv>) -> Result<Self> {
        let Plan::LockRows {
            table,
            indexes,
            filter,
            exprs,
            wait,
            ..
        } = plan
        else {
            return Err(SqlError::internal("not a LockRows node"));
        };
        let Some(locker) = env.locker.clone() else {
            return Err(SqlError::new(
                code::READ_ONLY_SQL_TRANSACTION,
                "cannot execute SELECT FOR UPDATE in a read-only transaction",
            ));
        };
        Ok(Self {
            input,
            env: env.clone(),
            locker,
            heap: HeapFile::open(table.rel, env.pool.clone())?,
            desc: table.desc(),
            toast: Toast::new(table.toast, &env.pool),
            table: table.clone(),
            indexes: indexes.clone(),
            filter: filter.clone(),
            exprs: exprs.clone(),
            wait: *wait,
        })
    }

    /// `free` from the locker: false means someone else holds the row.
    /// Then `Ok(false)` for SKIP LOCKED and an error for NOWAIT.
    fn got(&self, free: bool) -> Result<bool> {
        if !free && self.wait == RowWait::Fail {
            return Err(SqlError::new(
                code::LOCK_NOT_AVAILABLE,
                format!(
                    "could not obtain lock on row in relation \"{}\"",
                    self.table.name
                ),
            ));
        }
        Ok(free)
    }

    fn unlock(&self, keys: RowKeys) {
        for (index, key) in keys {
            self.locker.unlock(index, key);
        }
    }

    /// Locks `row` under each of its keys: the one UPDATE and DELETE ask
    /// for, and those foreign keys may refer to. `None` if it was not free.
    fn lock_keys(&self, row: &[Value]) -> Result<Option<RowKeys>> {
        let mut held = Vec::new();
        for idx in &self.indexes {
            let null = |&c: &u16| row.get(usize::from(c) - 1).is_none_or(Value::is_null);
            if idx.columns.iter().any(null) {
                continue;
            }
            let key = Catalog::index_key(&self.table, idx, row)?;
            let free = self
                .locker
                .lock(idx.rel, key.clone(), self.wait == RowWait::Wait)?;
            if !self.got(free)? {
                self.unlock(held);
                return Ok(None);
            }
            held.push((idx.rel, key));
        }
        Ok(Some(held))
    }

    /// Locks the newest version of the row whose version `tid` the scan saw.
    fn lock_row(&self, mut tid: Tid) -> Result<Locked> {
        let env = &self.env;
        let tm = env.tm.as_ref();
        let mut newer = false;
        loop {
            env.check()?;
            // A transaction changing the row is waited for without holding
            // the key, which it may still need (a row referring to this
            // one).
            if let Some(TmResult::BeingModified(x)) = self.heap.row_state(tid, &env.me, tm)? {
                let ended = self.locker.wait_for(x, self.wait == RowWait::Wait)?;
                if !self.got(ended)? {
                    return Ok(Locked::Skip);
                }
            }
            let Some(t) = self.heap.fetch(tid)? else {
                return Ok(Locked::Skip);
            };
            let mut row = deform_tuple(&self.desc, &t)?;
            let keys = |i| self.indexes.iter().any(|x| x.reads(i));
            self.toast.read_columns(&self.desc, &mut row, keys)?;
            let own = Some(TupleHeader::decode(&t)?.xmin) == env.me.xid;
            let keys = if own {
                Vec::new() // others wait for us to end already
            } else {
                match self.lock_keys(&row)? {
                    Some(k) => k,
                    None => return Ok(Locked::Skip),
                }
            };
            // With the key held, nobody can start changing the row.
            let state = self.heap.row_state(tid, &env.me, tm)?;
            if state.is_none() {
                return Ok(if newer {
                    self.toast.read_columns(&self.desc, &mut row, |_| true)?;
                    Locked::Newer(row)
                } else {
                    Locked::Same
                });
            }
            self.unlock(keys);
            match state {
                Some(TmResult::BeingModified(_)) => {}
                Some(TmResult::Updated { .. } | TmResult::Deleted { .. })
                    if self.locker.isolation() == Isolation::SnapshotIsolation =>
                {
                    return Err(SqlError::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
                Some(TmResult::Updated { ctid, .. }) => {
                    let Some(latest) = self.heap.latest_version(ctid, tm)? else {
                        return Ok(Locked::Skip); // deleted since
                    };
                    tid = latest;
                    newer = true;
                }
                _ => return Ok(Locked::Skip),
            }
        }
    }
}

impl Operator for LockRows {
    fn next(&mut self) -> Result<Option<Row>> {
        while let Some(mut row) = self.input.next()? {
            let tid = row
                .last()
                .and_then(tid_of)
                .ok_or_else(|| SqlError::internal("row to lock without a TID"))?;
            match self.lock_row(tid)? {
                Locked::Same => {
                    row.truncate(self.exprs.len());
                    return Ok(Some(row));
                }
                Locked::Newer(new) if passes(&self.filter, &new)? => {
                    let out = self.exprs.iter().map(|e| e.eval(&new));
                    return Ok(Some(out.collect::<Result<_>>()?));
                }
                Locked::Newer(_) | Locked::Skip => {}
            }
        }
        Ok(None)
    }
}
