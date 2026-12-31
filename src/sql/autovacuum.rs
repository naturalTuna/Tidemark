//! Autovacuum (DESIGN r14): a background thread that wakes up every
//! `naptime` and vacuums the tables whose dead tuple estimate exceeds
//! `threshold + scale_factor * live tuples` (PostgreSQL's
//! autovacuum_vacuum_threshold and autovacuum_vacuum_scale_factor).
//!
//! PostgreSQL splits this into a launcher and up to
//! autovacuum_max_workers workers; here one thread does both, one table at
//! a time. A table whose lock is not immediately available is left for
//! the next round. Unlike PostgreSQL, a running autovacuum does not cancel
//! itself when a conflicting lock request (DDL) arrives.

use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::error::{Result, SqlError, code};
use super::session::Database;
use crate::lock::WaitPolicy;
use crate::stats::TableStats;
use crate::txn::{Isolation, Transaction};

/// Autovacuum settings.
#[derive(Debug, Clone, Copy)]
pub struct AutovacuumConfig {
    /// Time between rounds (PostgreSQL's autovacuum_naptime).
    pub naptime: Duration,
    /// Dead tuples needed regardless of table size.
    pub threshold: u64,
    /// Fraction of live tuples added to the threshold.
    pub scale_factor: f64,
}

impl Default for AutovacuumConfig {
    fn default() -> Self {
        Self {
            naptime: Duration::from_secs(60),
            threshold: 50,
            scale_factor: 0.2,
        }
    }
}

impl AutovacuumConfig {
    /// Whether a table with statistics `s` is due for vacuum.
    pub fn needs_vacuum(&self, s: &TableStats) -> bool {
        s.n_dead_tup as f64 > self.threshold as f64 + self.scale_factor * s.n_live_tup as f64
    }
}

/// What one autovacuum round did, by table oid.
#[derive(Debug, Default)]
pub struct Round {
    pub vacuumed: Vec<u32>,
    /// Due, but the table lock was taken.
    pub skipped: Vec<u32>,
    pub errors: Vec<(u32, SqlError)>,
}

impl Database {
    /// Runs one autovacuum round: vacuums every table that is due.
    /// Statistics of tables that no longer exist are dropped.
    pub fn autovacuum_round(&self, cfg: &AutovacuumConfig) -> Round {
        let mut round = Round::default();
        for (oid, s) in self.stats().all() {
            if !cfg.needs_vacuum(&s) {
                continue;
            }
            let info = match self.lookup_table(oid) {
                Ok(Some(info)) => info,
                Ok(None) => {
                    self.stats().remove(oid);
                    continue;
                }
                Err(e) => {
                    round.errors.push((oid, e));
                    continue;
                }
            };
            match self.vacuum_table(&info, true, None) {
                Ok(Some(_)) => round.vacuumed.push(oid),
                Ok(None) => self.stats().remove(oid),
                Err(e) if e.code == code::LOCK_NOT_AVAILABLE => round.skipped.push(oid),
                Err(e) => round.errors.push((oid, e)),
            }
        }
        round
    }

    /// Table `oid` as the latest committed catalogs describe it.
    pub(super) fn lookup_table(&self, oid: u32) -> Result<Option<crate::catalog::RelationInfo>> {
        let tm = self.catalog().txn_manager().clone();
        let mut t = Transaction::begin(
            tm,
            self.lock_manager().clone(),
            Isolation::ReadCommitted,
            WaitPolicy::default(),
        );
        t.statement_snapshot();
        let r = self.catalog().lookup_oid(&mut t, oid);
        t.abort()?;
        Ok(r?)
    }
}

/// What the thread is told.
#[derive(Debug)]
struct Control {
    stop: bool,
    enabled: bool,
    cfg: AutovacuumConfig,
}

/// A running autovacuum thread; dropping it stops the thread (after the
/// table being vacuumed, if any).
#[derive(Debug)]
pub struct Autovacuum {
    control: Arc<(Mutex<Control>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Autovacuum {
    /// Starts autovacuum for `db`. The thread holds only a weak reference
    /// and exits when the database is gone.
    pub fn start(db: &Arc<Database>, cfg: AutovacuumConfig) -> std::io::Result<Self> {
        let control = Arc::new((
            Mutex::new(Control {
                stop: false,
                enabled: true,
                cfg,
            }),
            Condvar::new(),
        ));
        let weak: Weak<Database> = Arc::downgrade(db);
        let c = control.clone();
        let thread = std::thread::Builder::new()
            .name("autovacuum".into())
            .spawn(move || run(&weak, &c))?;
        Ok(Self {
            control,
            thread: Some(thread),
        })
    }

    /// Changes the settings of the running thread, or pauses it
    /// (`autovacuum = off`; a round under way is finished).
    pub fn configure(&self, enabled: bool, cfg: AutovacuumConfig) {
        let (control, cv) = &*self.control;
        let mut c = control.lock();
        c.enabled = enabled;
        c.cfg = cfg;
        cv.notify_all();
    }
}

impl Drop for Autovacuum {
    fn drop(&mut self) {
        let (control, cv) = &*self.control;
        control.lock().stop = true;
        cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(db: &Weak<Database>, control: &(Mutex<Control>, Condvar)) {
    let (control, cv) = control;
    let mut last = Instant::now();
    loop {
        // Until naptime has passed since the last round, looking at the
        // settings again whenever they change.
        let cfg = {
            let mut c = control.lock();
            loop {
                if c.stop {
                    return;
                }
                if !c.enabled {
                    cv.wait(&mut c);
                    continue;
                }
                let left = c.cfg.naptime.saturating_sub(last.elapsed());
                if left.is_zero() {
                    break c.cfg;
                }
                cv.wait_for(&mut c, left);
            }
        };
        let Some(db) = db.upgrade() else {
            return;
        };
        for (oid, e) in db.autovacuum_round(&cfg).errors {
            eprintln!("autovacuum: table {oid}: {e} ({})", e.code);
        }
        last = Instant::now();
    }
}
