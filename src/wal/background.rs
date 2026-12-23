//! Background threads: the checkpointer and the background writer.
//!
//! The checkpointer runs a checkpoint when `checkpoint_timeout` has passed
//! since the last one began, when the WAL written since the last redo point
//! nears `checkpoint_wal_bytes`, or at once when the engine asks for one
//! (after a fast promotion). The first two spread their page writes over
//! `checkpoint_completion_target` of the time to the next checkpoint (as
//! PostgreSQL), so that they do not take the disk from the sessions; an
//! immediate checkpoint or a stop ends the spreading. In between it logs the running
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
    /// WAL a crash recovery should at most have to replay
    /// (max_wal_size): a checkpoint starts early enough to be complete by
    /// then.
    pub checkpoint_wal_bytes: u64,
    /// The part of the interval between checkpoints that one spreads its
    /// writes over, 0 to 1 (0: at full speed).
    pub checkpoint_completion_target: f64,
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
            checkpoint_completion_target: 0.9,
            bgwriter_delay: Duration::from_millis(200),
            bgwriter_max_pages: 100,
            running_xacts_interval: Duration::from_secs(15),
        }
    }
}

impl BackgroundConfig {
    /// WAL since the last redo point that starts a checkpoint: until it is
    /// complete, a recovery begins at the redo point before, so its own
    /// share of WAL is left room (PostgreSQL's CalculateCheckpointSegments).
    fn wal_trigger(&self) -> u64 {
        (self.checkpoint_wal_bytes as f64 / (1.0 + self.checkpoint_completion_target)) as u64
    }
}

/// Longest pause between two writes of a paced checkpoint.
const PACE: Duration = Duration::from_millis(100);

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
        let requested = engine.checkpoint_requested();
        if last.elapsed() < cfg.checkpoint_timeout && since_redo < cfg.wal_trigger() && !requested {
            log_running(engine, &cfg, &mut last_running);
            continue;
        }
        let began = Instant::now();
        // The checkpoint logs the running transactions first.
        last_running = began;
        let r = if requested {
            engine.checkpoint()
        } else {
            engine.checkpoint_paced(&mut |done, total| {
                pace(
                    engine,
                    signal,
                    began,
                    done as f64 / total.max(1) as f64,
                    &mut last_running,
                )
            })
        };
        if let Err(e) = r {
            eprintln!("checkpoint failed: {e}");
        }
        // From its start, so that checkpoints keep their distance however
        // long their writes take.
        last = began;
    }
}

/// Before a write of the checkpoint that began at `began`, with `progress`
/// (0 to 1) of its pages written: sleeps while it is ahead of the time and
/// of the WAL written since. False once it should go at full speed.
fn pace(
    engine: &Engine,
    signal: &StopSignal,
    began: Instant,
    progress: f64,
    last_running: &mut Instant,
) -> bool {
    loop {
        let cfg = *signal.cfg.lock();
        let target = cfg.checkpoint_completion_target;
        if target <= 0.0 || signal.stop.load(Ordering::SeqCst) || engine.checkpoint_hurried() {
            return false;
        }
        let wal = engine.wal();
        let written = wal.insert_lsn().0.saturating_sub(wal.redo_ptr().0);
        let time = began.elapsed().as_secs_f64() / cfg.checkpoint_timeout.as_secs_f64();
        let volume = written as f64 / cfg.wal_trigger().max(1) as f64;
        if progress * target <= time.max(volume) {
            return true;
        }
        log_running(engine, &cfg, last_running);
        signal.sleep(PACE);
    }
}

/// Logs the running transactions if it is time and WAL was written since.
fn log_running(engine: &Engine, cfg: &BackgroundConfig, last: &mut Instant) {
    if last.elapsed() < cfg.running_xacts_interval {
        return;
    }
    if engine.running_xacts_stale() {
        // Flushed, as nothing else may write for a while and readers only
        // see what is in the WAL files.
        match engine.log_running_xacts() {
            Ok(end) => engine.wal().flush_to(end),
            Err(e) => eprintln!("logging the running transactions failed: {e}"),
        }
    }
    *last = Instant::now();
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
    use crate::storage::page::PageKind;
    use crate::storage::slotted::SlottedPage;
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
                checkpoint_completion_target: 0.0,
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

    /// Dirties `n` new pages of a new relation, none next to another (each
    /// is a write of its own).
    fn dirty_pages(e: &Engine, rel: u32, n: u32) {
        use crate::storage::backend::RelFileId;
        let rel = RelFileId(rel);
        e.create_relation(rel).unwrap();
        for i in 0..2 * n {
            let (_, pin) = e.pool().extend(rel).unwrap();
            if i % 2 == 0 {
                let mut g = pin.write();
                SlottedPage::init(&mut g[..], PageKind::Heap, 0).unwrap();
                g.mark_dirty();
            }
        }
    }

    /// A timed checkpoint spreads its writes; one that somebody waits for,
    /// and a stop, end that.
    #[test]
    fn a_paced_checkpoint_takes_its_time_until_hurried() {
        use crate::wal::record::{Record, RmgrId};
        let e = engine();
        let redo = || e.control_data().redo;
        let hour = Duration::from_secs(3600);
        // Starts after 10000 bytes of WAL, and then has an hour, or as much
        // WAL again.
        let cfg = BackgroundConfig {
            checkpoint_timeout: hour,
            checkpoint_wal_bytes: 19_000,
            bgwriter_delay: hour,
            running_xacts_interval: hour,
            ..BackgroundConfig::default()
        };
        let start = || {
            let before = e.wal().redo_ptr();
            let mut rec = Record::new(RmgrId::Heap, 0);
            rec.main = vec![0; 1000];
            for _ in 0..11 {
                e.wal().insert(&rec).unwrap();
            }
            wait_for(|| e.wal().redo_ptr() > before);
            std::thread::sleep(PACE * 3);
        };
        dirty_pages(&e, 900, 5);
        let r0 = redo();
        let bg = Background::start(&e, cfg).unwrap();
        start();
        assert_eq!(redo(), r0, "still writing");
        // A checkpoint somebody asks for makes it finish, and follows.
        let r1 = e.checkpoint().unwrap();
        assert!(r1 > r0 && redo() == r1);

        dirty_pages(&e, 901, 5);
        start();
        assert_eq!(redo(), r1, "still writing");
        bg.stop();
        assert!(redo() > r1, "finished at the stop");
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
