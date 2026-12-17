//! Shared settings for unit tests.

use std::time::Duration;

/// How long a test waits for a condition before it fails. Long on purpose:
/// a stalled machine (timer wake-ups minutes late have been seen on VMs)
/// should make a test slow, not fail it. A passing test never waits this
/// long; only a broken one does.
pub(crate) const DEADLINE: Duration = Duration::from_secs(120);

#[path = "../tests/common/port.rs"]
mod port;
pub(crate) use port::free_port;
