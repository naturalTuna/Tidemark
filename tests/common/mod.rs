//! Shared settings for integration tests.

use std::time::Duration;

/// How long a test waits for a condition (a server to start, a log line,
/// a promotion) before it fails. Long on purpose: a stalled machine
/// (timer wake-ups minutes late have been seen on VMs) should make a test
/// slow, not fail it. A passing test never waits this long.
pub const DEADLINE: Duration = Duration::from_secs(120);
