//! Cumulative wait-event counters (tm_wait_events).
//!
//! Each place where a session can block for another session or for the
//! disk owns a [`WaitCounter`] and records every wait that actually
//! blocked: how many, the total time and the longest. This is Oracle's
//! v$system_event model (cumulative counts and times since startup)
//! rather than PostgreSQL's, which only shows the current wait of each
//! backend in pg_stat_activity and leaves accumulation to sampling.
//!
//! Counters live in memory and start at zero after a restart. They are
//! plain relaxed atomics: a reader may see a count without its time, which
//! is fine for statistics.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Waits at one place.
#[derive(Debug, Default)]
pub struct WaitCounter {
    count: AtomicU64,
    total_us: AtomicU64,
    max_us: AtomicU64,
}

/// A counter's values at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaitTotals {
    pub count: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl WaitCounter {
    /// Records one wait of `d`.
    pub fn record(&self, d: Duration) {
        let us = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_us.fetch_add(us, Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
    }

    /// Records one wait that began at `start` and ends now.
    pub fn record_since(&self, start: Instant) {
        self.record(start.elapsed());
    }

    pub fn totals(&self) -> WaitTotals {
        WaitTotals {
            count: self.count.load(Ordering::Relaxed),
            total_us: self.total_us.load(Ordering::Relaxed),
            max_us: self.max_us.load(Ordering::Relaxed),
        }
    }
}

/// One row of tm_wait_events: a wait event named as in PostgreSQL's
/// wait_event_type / wait_event where there is a counterpart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitEventStats {
    pub event_type: &'static str,
    pub event: &'static str,
    pub totals: WaitTotals,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_count_total_and_max() {
        let c = WaitCounter::default();
        assert_eq!(c.totals(), WaitTotals::default());
        c.record(Duration::from_micros(30));
        c.record(Duration::from_micros(100));
        c.record(Duration::from_micros(20));
        assert_eq!(
            c.totals(),
            WaitTotals {
                count: 3,
                total_us: 150,
                max_us: 100
            }
        );
    }
}
