//! Functions that act on the session when they are evaluated: the advisory
//! locks and set_config().
//!
//! An advisory lock of the session belongs to an owner of its own in the
//! lock manager, so that it outlives transactions; the manager is told
//! which transaction acts for that owner ([`LockManager::join`]), so the two
//! never wait for each other and a deadlock through both is found.
//!
//! set_config() leaves what it was asked for here, and the session does it
//! after the statement; PostgreSQL does it at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;

use super::error::{Result, SqlError};
use super::expr::Expr;
use super::settings::Settings;
use crate::interrupt::Interrupt;
use crate::lock::{LockError, LockManager, LockMode, LockTag, WaitPolicy};
use crate::txn::{TransactionError, TxnId};
use crate::types::Value;

/// What a set_config() asked for.
#[derive(Debug, Clone)]
pub struct Change {
    pub name: String,
    pub value: String,
    pub local: bool,
}

/// An advisory lock of the transaction, for ROLLBACK TO.
#[derive(Debug)]
struct Taken {
    tag: LockTag,
    mode: LockMode,
    /// The savepoints open around it.
    depth: usize,
}

/// What these functions share with their session.
#[derive(Debug)]
pub struct SessionCalls {
    locks: Arc<LockManager>,
    /// The owner of the session's locks.
    owner: TxnId,
    /// It ever took one.
    used: AtomicBool,
    taken: Mutex<Vec<Taken>>,
    changes: Mutex<Vec<Change>>,
    warnings: Mutex<Vec<String>>,
}

impl SessionCalls {
    pub fn new(locks: Arc<LockManager>, owner: TxnId) -> Self {
        Self {
            locks,
            owner,
            used: AtomicBool::new(false),
            taken: Mutex::default(),
            changes: Mutex::default(),
            warnings: Mutex::default(),
        }
    }

    pub fn owner(&self) -> TxnId {
        self.owner
    }

    /// The session begins `txn`.
    pub fn begin(&self, txn: TxnId) {
        if self.used.load(Ordering::Relaxed) {
            self.locks.join(txn, self.owner);
        }
    }

    /// Gives up the session's locks.
    pub fn unlock_all(&self) {
        if self.used.load(Ordering::Relaxed) {
            self.locks.release_all(self.owner);
        }
    }

    /// The transaction ended, and with it its locks.
    pub fn end_transaction(&self) {
        self.taken.lock().clear();
    }

    /// ROLLBACK TO a savepoint of transaction `txn` which has `depth`
    /// savepoints open with it.
    pub fn roll_back(&self, txn: TxnId, depth: usize) {
        self.taken.lock().retain(|t| {
            let keep = t.depth < depth;
            if !keep {
                self.locks.release(txn, t.tag.clone(), t.mode);
            }
            keep
        });
    }

    /// RELEASE, which leaves `depth` savepoints open.
    pub fn release(&self, depth: usize) {
        for t in self.taken.lock().iter_mut() {
            t.depth = t.depth.min(depth);
        }
    }

    pub fn take_changes(&self) -> Vec<Change> {
        std::mem::take(&mut *self.changes.lock())
    }

    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.warnings.lock())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionFunc {
    Lock {
        mode: LockMode,
        /// Until the transaction ends, not the session.
        xact: bool,
        /// Without waiting; gives whether it was taken.
        only_try: bool,
    },
    Unlock(LockMode),
    UnlockAll,
    SetConfig,
}

/// The transaction a call is made in.
#[derive(Debug, Clone)]
pub struct Caller {
    pub txn: TxnId,
    pub policy: WaitPolicy,
    pub interrupt: Option<Interrupt>,
    pub depth: usize,
}

/// A bound call.
#[derive(Debug, Clone)]
pub struct SessionCall {
    pub name: String,
    pub func: SessionFunc,
    pub args: Vec<Expr>,
    pub session: Arc<SessionCalls>,
    pub caller: Caller,
    /// The settings of now and the defaults, for set_config().
    pub settings: Option<Arc<(Settings, Settings)>>,
}

impl PartialEq for SessionCall {
    fn eq(&self, o: &Self) -> bool {
        self.func == o.func && self.args == o.args && self.caller.txn == o.caller.txn
    }
}

impl SessionCall {
    pub fn eval(&self, row: &[Value]) -> Result<Value> {
        let args = self
            .args
            .iter()
            .map(|a| a.eval(row))
            .collect::<Result<Vec<_>>>()?;
        if self.func == SessionFunc::SetConfig {
            return self.set_config(&args);
        }
        if args.contains(&Value::Null) {
            return Ok(Value::Null);
        }
        let tag = match args.as_slice() {
            [] => None,
            [Value::Int8(k)] => Some(LockTag::Advisory {
                key: *k,
                two: false,
            }),
            [Value::Int4(a), Value::Int4(b)] => Some(LockTag::Advisory {
                // Their bits side by side.
                key: i64::from(*a) << 32 | i64::from(b.cast_unsigned()),
                two: true,
            }),
            _ => return Err(SqlError::internal("advisory lock arguments")),
        };
        let nothing = Value::Text(String::new());
        match (self.func, tag) {
            (
                SessionFunc::Lock {
                    mode,
                    xact,
                    only_try,
                },
                Some(tag),
            ) => {
                let taken = self.lock(tag, mode, xact, only_try)?;
                Ok(if only_try {
                    Value::Bool(taken)
                } else {
                    nothing
                })
            }
            (SessionFunc::Unlock(mode), Some(tag)) => {
                let held = self.session.locks.held(self.session.owner, tag.clone());
                let held = held.contains(&mode);
                if held {
                    self.session.locks.release(self.session.owner, tag, mode);
                } else {
                    self.session.warnings.lock().push(format!(
                        "WARNING: you don't own a lock of type {}",
                        mode.pg_name()
                    ));
                }
                Ok(Value::Bool(held))
            }
            (SessionFunc::UnlockAll, _) => {
                self.session.unlock_all();
                Ok(nothing)
            }
            _ => Err(SqlError::internal("session function")),
        }
    }

    fn lock(&self, tag: LockTag, mode: LockMode, xact: bool, only_try: bool) -> Result<bool> {
        let (s, c) = (&self.session, &self.caller);
        if !s.used.swap(true, Ordering::Relaxed) {
            s.locks.join(c.txn, s.owner);
        }
        let mut policy = c.policy;
        if only_try {
            policy.lock_timeout = Some(Duration::ZERO);
        }
        let owner = if xact { c.txn } else { s.owner };
        let interrupt = c.interrupt.as_ref();
        match (s.locks).acquire_interruptible(owner, tag.clone(), mode, policy, interrupt) {
            Err(LockError::Timeout) if only_try => return Ok(false),
            r => r.map_err(TransactionError::from)?,
        }
        if xact && c.depth > 0 {
            s.taken.lock().push(Taken {
                tag,
                mode,
                depth: c.depth,
            });
        }
        Ok(true)
    }

    fn set_config(&self, args: &[Value]) -> Result<Value> {
        let [name, value, local] = args else {
            return Err(SqlError::internal("set_config arguments"));
        };
        let Value::Text(name) = name else {
            return Err(SqlError::new(
                super::error::code::NULL_VALUE_NOT_ALLOWED,
                "SET requires parameter name",
            ));
        };
        let value = match value {
            Value::Text(v) => v.clone(),
            _ => String::new(),
        };
        let settings = (self.settings.as_deref()).ok_or_else(|| SqlError::internal("settings"))?;
        let (now, defaults) = settings;
        let mut new = now.clone();
        let canonical = new.set(name, Some(&value), defaults)?;
        let (_, shown) = new.show(canonical, None, 0)?;
        self.session.changes.lock().push(Change {
            name: name.clone(),
            value,
            local: *local == Value::Bool(true),
        });
        Ok(Value::Text(shown))
    }
}
