//! Background threads: the checkpointer and the background writer.
//!
//! The checkpointer runs a checkpoint when `checkpoint_timeout` has passed
//! since the last one, when the WAL written since the last redo point
//! exceeds `checkpoint_wal_bytes`, or at once when the engine asks for one
//! (after a fast promotion). In between it logs the running
//! transactions every `running_xacts_interval`, if WAL was written since
//! the last such record (readers build snapshots from them; PostgreSQL's
//! background writer does this). The background writer periodically
//! writes dirty pages that are about to be replaced, so sessions rarely
//! have to write a page themselves to get a free frame.
//!
//! Errors are reported on stderr and retried on the next round (a failed
//! data sync inside a checkpoint aborts the process, as everywhere).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::recovery::Engine;

/// Tuning of the background threads.
#[derive(Debug, Clone, Copy)]
pub struct BackgroundConfig {
    pub checkpoint_timeout: Duration,
    /// WAL bytes since the last redo point that trigger a checkpoint.
    pub checkpoint_wal_bytes: u64,
    pub bgwriter_delay: Duration,
    /// Pages written per background writer round at most.
    pub bgwriter_max_pages: usize,
    /// How often the running transactions are logged between checkpoints,
    /// if WAL was written since (PostgreSQL's LOG_SNAPSHOT_INTERVAL_MS).
    pub running_xacts_interval: Duration,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            checkpoint_timeout: Duration::from_secs(300),
            checkpoint_wal_bytes: 256 << 20,
            bgwriter_delay: Duration::from_millis(200),
            bgwriter_max_pages: 100,
            running_xacts_interval: Duration::from_secs(15),
        }
    }
}

/// How often the checkpointer re-checks its triggers.
const CHECKPOINTER_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
struct StopSignal {
    stop: AtomicBool,
    /// Read by the threads on every round.
    cfg: Mutex<BackgroundConfig>,
    lock: Mutex<()>,
    cv: Condvar,
}

impl StopSignal {
    /// Sleeps up to `d`; returns true if stop was requested.
    fn sleep(&self, d: Duration) -> bool {
        let mut g = self.lock.lock();
        if !self.stop.load(Ordering::SeqCst) {
            self.cv.wait_for(&mut g, d);
        }
        self.stop.load(Ordering::SeqCst)
    }
}

/// Running background threads; stop them with [`Background::stop`].
#[derive(Debug)]
pub struct Background {
    signal: Arc<StopSignal>,
    handles: Vec<JoinHandle<()>>,
}

impl Background {
    /// Starts the checkpointer and the background writer.
    pub fn start(engine: &Arc<Engine>, cfg: BackgroundConfig) -> std::io::Result<Self> {
        let signal = Arc::new(StopSignal {
            cfg: Mutex::new(cfg),
            ..StopSignal::default()
        });
        let ckpt = {
            let (engine, signal) = (engine.clone(), signal.clone());
            std::thread::Builder::new()
                .name("checkpointer".into())
                .spawn(move || checkpointer(&engine, &signal))?
        };
        let bgw = {
            let (engine, signal) = (engine.clone(), signal.clone());
            std::thread::Builder::new()
                .name("bgwriter".into())
                .spawn(move || bgwriter(&engine, &signal))?
        };
        Ok(Self {
            signal,
            handles: vec![ckpt, bgw],
        })
    }

    /// Changes the settings of the running threads.
    pub fn configure(&self, cfg: BackgroundConfig) {
        *self.signal.cfg.lock() = cfg;
        // Ends a sleep under a longer bgwriter_delay; an early round does
        // no harm.
        let _g = self.signal.lock.lock();
        self.signal.cv.notify_all();
    }

    /// Wakes the threads, asks them to finish, and waits for them.
    pub fn stop(self) {
        self.signal.stop.store(true, Ordering::SeqCst);
        {
            let _g = self.signal.lock.lock();
            self.signal.cv.notify_all();
        }
        for h in self.handles {
            let _ = h.join();
        }
    }
}

fn checkpointer(engine: &Engine, signal: &StopSignal) {
    let mut last = Instant::now();
    let mut last_running = Instant::now();
    while !signal.sleep(CHECKPOINTER_POLL) {
        let cfg = *signal.cfg.lock();
        let wal = engine.wal();
        let since_redo = wal.insert_lsn().0.saturating_sub(wal.redo_ptr().0);
        if last.elapsed() < cfg.checkpoint_timeout
            && since_redo < cfg.checkpoint_wal_bytes
            && !engine.checkpoint_requested()
        {
            if last_running.elapsed() >= cfg.running_xacts_interval {
                if engine.running_xacts_stale() {
                    // Flushed, as nothing else may write for a while and
                    // readers only see what is in the WAL files.
                    match engine.log_running_xacts() {
                        Ok(end) => wal.flush_to(end),
                        Err(e) => eprintln!("logging the running transactions failed: {e}"),
                    }
                }
                last_running = Instant::now();
            }
            continue;
        }
        if let Err(e) = engine.checkpoint() {
            eprintln!("checkpoint failed: {e}");
        }
        // The checkpoint logged the running transactions too.
        last = Instant::now();
        last_running = last;
    }
}

fn bgwriter(engine: &Engine, signal: &StopSignal) {
    loop {
        let delay = signal.cfg.lock().bgwriter_delay;
        if signal.sleep(delay) {
            return;
        }
        let max_pages = signal.cfg.lock().bgwriter_max_pages;
        if let Err(e) = engine.pool().bgwriter_pass(max_pages) {
            eprintln!("background writer failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::SingleModeFlush;
    use crate::storage::backend::{FenceToken, FixedFence};
    use crate::storage::mem::MemBackend;
    use crate::wal::{WalConfig, initdb};

    fn engine() -> Arc<Engine> {
        let mem = Arc::new(MemBackend::default());
        let cfg = WalConfig {
            timeline: 1,
            segment_size: 64 * 1024,
        };
        initdb(mem.clone(), Arc::new(FixedFence(FenceToken::new(1))), cfg).unwrap();
        Arc::new(
            Engine::start(
                mem,
                Arc::new(SingleModeFlush::new(FenceToken::new(1))),
                cfg,
                16,
            )
            .unwrap(),
        )
    }

    fn wait_for(mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + crate::test_util::DEADLINE;
        while !cond() {
            assert!(Instant::now() < deadline, "condition not reached");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn checkpoint_on_request() {
        let e = engine();
        let redo = e.control_data().redo;
        let bg = Background::start(&e, BackgroundConfig::default()).unwrap();
        e.request_checkpoint();
        wait_for(|| e.control_data().redo > redo && !e.checkpoint_requested());
        bg.stop();
    }

    #[test]
    fn checkpoint_on_timeout() {
        let e = engine();
        let redo = e.control_data().redo;
        let bg = Background::start(
            &e,
            BackgroundConfig {
                checkpoint_timeout: Duration::from_millis(20),
                ..BackgroundConfig::default()
            },
        )
        .unwrap();
        wait_for(|| e.control_data().redo > redo);
        bg.stop();
    }

    #[test]
    fn new_settings_reach_the_running_threads() {
        let e = engine();
        let redo = e.control_data().redo;
        let cfg = BackgroundConfig {
            checkpoint_timeout: Duration::from_secs(3600),
            bgwriter_delay: Duration::from_secs(3600),
            ..BackgroundConfig::default()
        };
        let bg = Background::start(&e, cfg).unwrap();
        std::thread::sleep(CHECKPOINTER_POLL * 3);
        assert_eq!(e.control_data().redo, redo, "no trigger yet");
        bg.configure(BackgroundConfig {
            checkpoint_timeout: Duration::from_millis(20),
            ..cfg
        });
        wait_for(|| e.control_data().redo > redo);
        bg.stop();
    }

    #[test]
    fn checkpoint_on_wal_volume() {
        use crate::wal::record::{Record, RmgrId};
        let e = engine();
        let redo = e.control_data().redo;
        let bg = Background::start(
            &e,
            BackgroundConfig {
                checkpoint_timeout: Duration::from_secs(3600),
                checkpoint_wal_bytes: 32 * 1024,
                ..BackgroundConfig::default()
            },
        )
        .unwrap();
        std::thread::sleep(CHECKPOINTER_POLL * 3);
        assert_eq!(e.control_data().redo, redo, "no trigger yet");
        let mut rec = Record::new(RmgrId::Heap, 0);
        rec.main = vec![0; 1000];
        for _ in 0..40 {
            e.wal().insert(&rec).unwrap();
        }
        wait_for(|| e.control_data().redo > redo);
        bg.stop();
    }

    #[test]
    fn running_transactions_are_logged_between_checkpoints() {
        use crate::txn::{RunningXacts, TransactionManager};
        use crate::wal::WalReader;
        let e = engine();
        let redo = e.control_data().redo;
        let x = e.txn().assign_xid().unwrap();
        let bg = Background::start(
            &e,
            BackgroundConfig {
                checkpoint_timeout: Duration::from_secs(3600),
                running_xacts_interval: Duration::from_millis(20),
                ..BackgroundConfig::default()
            },
        )
        .unwrap();
        // The startup checkpoint's record came after its own list.
        wait_for(|| !e.running_xacts_stale());
        let at = e.wal().insert_lsn();
        // Nothing was written since: an idle server logs no more.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(e.wal().insert_lsn(), at);

        let y = e.txn().assign_xid().unwrap();
        e.txn().commit(x).unwrap();
        wait_for(|| !e.running_xacts_stale());
        bg.stop();
        assert_eq!(e.control_data().redo, redo, "no checkpoint ran");

        let backend = e.backend().clone();
        let cfg = WalConfig {
            timeline: 1,
            segment_size: 64 * 1024,
        };
        let mut rd = WalReader::new(backend, cfg, redo, None).unwrap();
        let mut lists = Vec::new();
        while let Some((_, _, d)) = rd.next_record().unwrap() {
            lists.extend(RunningXacts::from_record(&d.record));
        }
        // Startup checkpoint (nothing ran), then x, then the lists logged
        // after x's commit record. The list is taken before its record is
        // inserted, so one may still show x if it was taken while x's
        // commit was being flushed (readers ask the commit log then, as
        // PostgreSQL's hot standby does); y is in each of them.
        let running: Vec<_> = lists.iter().map(|r| r.xids.clone()).collect();
        assert!(running.len() >= 3, "{running:?}");
        assert_eq!(running[..2], [vec![], vec![x]]);
        for later in &lists[2..] {
            assert!(later.xids == [y] || later.xids == [x, y], "{running:?}");
            assert_eq!(later.next_xid, y.next());
        }
    }

    #[test]
    fn stop_returns_promptly() {
        let e = engine();
        let bg = Background::start(&e, BackgroundConfig::default()).unwrap();
        let t = Instant::now();
        bg.stop();
        // Well below the checkpoint timeout (300s) the threads sleep
        // toward: stop wakes them instead of waiting it out.
        assert!(t.elapsed() < Duration::from_secs(60));
    }
}
