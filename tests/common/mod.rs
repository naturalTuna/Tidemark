//! Shared settings for integration tests.

// Each test binary includes this module and uses only part of it.
#![allow(dead_code)]

use std::sync::OnceLock;
use std::time::Duration;

/// How long a test waits for a condition (a server to start, a log line,
/// a promotion) before it fails. Long on purpose: a stalled machine
/// (timer wake-ups minutes late have been seen on VMs) should make a test
/// slow, not fail it. A passing test never waits this long.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// The environment variable that multiplies the product's time settings
/// in the tests (see `scaled`).
pub const TIME_SCALE_VAR: &str = "TIDEMARK_TEST_TIME_SCALE";

/// The factor from `TIDEMARK_TEST_TIME_SCALE`: a whole number, at least
/// 1, and 1 when the variable is not set.
pub fn time_scale() -> u32 {
    static SCALE: OnceLock<u32> = OnceLock::new();
    *SCALE.get_or_init(|| match std::env::var(TIME_SCALE_VAR) {
        Err(_) => 1,
        Ok(v) => v
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| n >= 1)
            .unwrap_or_else(|| panic!("{TIME_SCALE_VAR} must be a whole number >= 1, not {v:?}")),
    })
}

/// A time the product acts on (a lease, a timeout) or one derived from
/// it (a sleep meant to outlast it, a lower bound on when something
/// happens), multiplied by the time scale. Tests that check behavior
/// driven by real time (a lease running out, a standby given up on) fail
/// when the machine stalls for longer than such a time; on a slow machine
/// a larger scale makes that less likely, at the cost of slower tests.
/// Times that only set how often something happens (checkpoint_timeout)
/// are not scaled: longer ones would make the tests slower, not sturdier.
pub fn scaled(d: Duration) -> Duration {
    d * time_scale()
}

/// A `name=<n>ms` setting with the scaled time.
pub fn setting(name: &str, d: Duration) -> String {
    format!("{name}={}ms", scaled(d).as_millis())
}
