//! Statement interrupts: cancel requests, statement_timeout, and the
//! termination of a session (pg_terminate_backend).
//!
//! Each session owns one [`Interrupt`]. The session marks the span in
//! which a cancel request applies ([`Interrupt::begin`] .. [`Interrupt::end`],
//! from a query message to ReadyForQuery) and arms a deadline for each
//! statement. Code that runs for long polls [`Interrupt::check`] at safe
//! points (between rows of a scan, in lock waits), where returning an
//! error leaves no page half changed; the error then aborts the statement
//! like any other (PostgreSQL's CHECK_FOR_INTERRUPTS with QueryCancelPending
//! set by SIGINT or the statement_timeout alarm).
//!
//! Unlike PostgreSQL there is no signal and no timer: a cancel sets a flag
//! from another thread, and the deadline is compared with the clock when
//! polled. A thread blocked on a condition variable is woken by whoever
//! cancels (the lock manager's waiters by [`crate::lock::LockManager::wake_all`])
//! or bounds its wait by [`Interrupt::deadline`].
//!
//! A termination ([`Interrupt::terminate`]) differs from a cancel: it also
//! applies to an idle session and is never cleared, so that every later
//! check fails too and the connection ends (PostgreSQL's ProcDiePending).
//! A session blocked reading from its client is woken by the waker its
//! connection installed ([`Interrupt::set_waker`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

/// Why a statement stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Interrupted {
    #[error("canceling statement due to user request")]
    Cancel,
    #[error("canceling statement due to statement timeout")]
    Timeout,
    #[error("terminating connection due to administrator command")]
    Terminate,
}

/// `state` bits: the span is open, and it was canceled. The rest counts
/// spans, so that a cancel aimed at one span never lands in the next.
const ACTIVE: u64 = 1;
const CANCELED: u64 = 2;
const SPAN: u64 = 4;

/// Wakes a session blocked outside the interrupt's own waits.
type Waker = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    state: AtomicU64,
    /// Nanoseconds after [`base`] plus one; 0: no deadline.
    deadline: AtomicU64,
    sleep: Mutex<()>,
    cv: Condvar,
    warnings: Mutex<Vec<String>>,
    terminated: AtomicBool,
    waker: OnceLock<Waker>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Interrupt")
            .field("state", &self.state)
            .field("deadline", &self.deadline)
            .field("terminated", &self.terminated)
            .finish_non_exhaustive()
    }
}

/// One session's interrupt flag and statement deadline. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Arc<Inner>);

/// The origin of deadline encodings.
fn base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

fn encode(t: Instant) -> u64 {
    let n = t.saturating_duration_since(base()).as_nanos();
    u64::try_from(n).unwrap_or(u64::MAX - 1) + 1
}

fn decode(v: u64) -> Option<Instant> {
    (v != 0).then(|| base() + Duration::from_nanos(v - 1))
}

impl Interrupt {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a span in which [`Interrupt::cancel`] applies (a query
    /// message arrived). A cancel that came while idle is forgotten.
    pub fn begin(&self) {
        let s = &self.0.state;
        let mut cur = s.load(Ordering::SeqCst);
        loop {
            let next = (cur & !(ACTIVE | CANCELED)).wrapping_add(SPAN) | ACTIVE;
            match s.compare_exchange(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
        self.0.deadline.store(0, Ordering::SeqCst);
    }

    /// Whether a span is open.
    pub fn is_active(&self) -> bool {
        self.0.state.load(Ordering::SeqCst) & ACTIVE != 0
    }

    /// Closes the span: later cancels are ignored until the next one.
    pub fn end(&self) {
        self.0
            .state
            .fetch_and(!(ACTIVE | CANCELED), Ordering::SeqCst);
        self.0.deadline.store(0, Ordering::SeqCst);
    }

    /// Starts one statement's timeout (`None`: no timeout).
    pub fn arm(&self, timeout: Option<Duration>) {
        let v = timeout.map_or(0, |t| encode(Instant::now() + t));
        self.0.deadline.store(v, Ordering::SeqCst);
    }

    /// Stops the statement's timeout.
    pub fn disarm(&self) {
        self.0.deadline.store(0, Ordering::SeqCst);
    }

    /// Cancels the open span; false (and no effect) if there is none.
    /// The caller wakes waits that do not poll (see the module comment).
    pub fn cancel(&self) -> bool {
        let s = &self.0.state;
        let mut cur = s.load(Ordering::SeqCst);
        loop {
            if cur & ACTIVE == 0 {
                return false;
            }
            match s.compare_exchange(cur, cur | CANCELED, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
        self.wake_sleep();
        true
    }

    fn wake_sleep(&self) {
        // Taking the mutex orders this after a sleeper's check, so the
        // notification cannot fall between its check and its wait.
        drop(self.0.sleep.lock());
        self.0.cv.notify_all();
    }

    /// What [`Interrupt::terminate`] calls to wake the session's thread
    /// from a read on its client's socket. Only the first call counts.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        let _ = self.0.waker.set(Box::new(waker));
        if self.is_terminated() {
            self.wake_client_read();
        }
    }

    fn wake_client_read(&self) {
        if let Some(w) = self.0.waker.get() {
            w();
        }
    }

    /// Ends the session, idle or not: from now on every check fails.
    /// The caller wakes waits that do not poll, as for a cancel.
    pub fn terminate(&self) {
        self.0.terminated.store(true, Ordering::SeqCst);
        self.wake_sleep();
        self.wake_client_read();
    }

    /// Whether the session is to end.
    pub fn is_terminated(&self) -> bool {
        self.0.terminated.load(Ordering::SeqCst)
    }

    /// Takes a cancel or timeout as handled without failing the statement
    /// (a commit that stopped waiting for a standby): clears both and
    /// leaves `warning` for the client.
    pub fn consume(&self, warning: String) {
        self.0.state.fetch_and(!CANCELED, Ordering::SeqCst);
        self.0.deadline.store(0, Ordering::SeqCst);
        self.0.warnings.lock().push(warning);
    }

    /// Warnings left by [`Interrupt::consume`] since the last call.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.warnings.lock())
    }

    /// Fails if the session was terminated, the span was canceled, or the
    /// statement's deadline passed.
    pub fn check(&self) -> Result<(), Interrupted> {
        if self.is_terminated() {
            return Err(Interrupted::Terminate);
        }
        if self.0.state.load(Ordering::SeqCst) & CANCELED != 0 {
            return Err(Interrupted::Cancel);
        }
        if let Some(d) = self.deadline()
            && Instant::now() >= d
        {
            return Err(Interrupted::Timeout);
        }
        Ok(())
    }

    /// When the statement times out, if it can.
    pub fn deadline(&self) -> Option<Instant> {
        decode(self.0.deadline.load(Ordering::SeqCst))
    }

    /// Sleeps for `d` unless interrupted first (pg_sleep).
    pub fn sleep(&self, d: Duration) -> Result<(), Interrupted> {
        let until = Instant::now() + d;
        let mut g = self.0.sleep.lock();
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            let wake = self.deadline().map_or(until, |dl| dl.min(until));
            self.0.cv.wait_until(&mut g, wake.max(now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn cancel_applies_only_inside_a_span() {
        let i = Interrupt::new();
        assert!(!i.cancel(), "idle: ignored");
        i.begin();
        assert_eq!(i.check(), Ok(()));
        assert!(i.cancel());
        assert_eq!(i.check(), Err(Interrupted::Cancel));
        i.end();
        assert_eq!(i.check(), Ok(()));
        i.begin();
        assert_eq!(i.check(), Ok(()), "a new span starts clean");
    }

    #[test]
    fn termination_is_sticky_and_wakes_the_session() {
        let i = Interrupt::new();
        let woken = Arc::new(AtomicU64::new(0));
        let w = woken.clone();
        i.set_waker(move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        i.begin();
        let c = i.clone();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            c.terminate();
        });
        assert_eq!(i.sleep(LONG_SLEEP), Err(Interrupted::Terminate));
        t.join().unwrap();
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        // Neither the span's end nor a handled wait clears it.
        i.consume("w".into());
        i.end();
        i.begin();
        assert_eq!(i.check(), Err(Interrupted::Terminate));

        // Terminated before its connection installed the waker.
        let i = Interrupt::new();
        i.terminate();
        let w = woken.clone();
        i.set_waker(move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(woken.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn deadline_times_out() {
        let i = Interrupt::new();
        i.begin();
        i.arm(Some(Duration::ZERO));
        assert_eq!(i.check(), Err(Interrupted::Timeout));
        i.disarm();
        assert_eq!(i.check(), Ok(()));
        i.arm(Some(Duration::from_secs(3600)));
        assert_eq!(i.check(), Ok(()));
        assert!(i.deadline().is_some());
        i.end();
        assert!(i.deadline().is_none());
    }

    const LONG_SLEEP: Duration = Duration::from_secs(600);

    #[test]
    fn sleep_wakes_on_cancel_and_timeout() {
        let i = Interrupt::new();
        i.begin();
        let start = Instant::now();
        assert_eq!(i.sleep(Duration::from_millis(20)), Ok(()));
        assert!(start.elapsed() >= Duration::from_millis(20));

        let c = i.clone();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            c.cancel()
        });
        // The result tells why the sleep ended; the bound only checks that
        // it ended well before its own length (far above any stall).
        let start = Instant::now();
        assert_eq!(i.sleep(LONG_SLEEP), Err(Interrupted::Cancel));
        assert!(start.elapsed() < LONG_SLEEP / 2);
        assert!(t.join().unwrap());

        i.begin();
        i.arm(Some(Duration::from_millis(50)));
        let start = Instant::now();
        assert_eq!(i.sleep(LONG_SLEEP), Err(Interrupted::Timeout));
        assert!(start.elapsed() < LONG_SLEEP / 2);
    }
}
