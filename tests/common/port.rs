//! Loopback ports for the servers that tests start.
//!
//! Binding port 0 and closing the listener picks a port from the kernel's
//! ephemeral range (ip_local_port_range, 32768-60999 by default). Between
//! closing it and the server binding it, often seconds, any outgoing
//! connection on the machine may take the same port as its source port,
//! and the server then fails with "Address already in use". Ports below
//! the ephemeral range are never handed out that way, so the tests take
//! theirs from there: each process starts at its own place in the range
//! (so concurrent test binaries rarely meet) and never gives out a port
//! twice; a port someone already listens on is skipped.

use std::net::TcpListener;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// The lowest port handed out, above the ports common services use.
const LOW: u32 = 20000;

/// The ports handed out: from `LOW` up to the start of the ephemeral range.
fn window() -> (u32, u32) {
    static WINDOW: OnceLock<(u32, u32)> = OnceLock::new();
    *WINDOW.get_or_init(|| {
        let ephemeral_low = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<u32>().ok())
            .unwrap_or(32768);
        assert!(
            ephemeral_low >= LOW + 1000,
            "the ephemeral port range starts at {ephemeral_low}: \
             test ports need at least 1000 ports from {LOW} below it"
        );
        (LOW, ephemeral_low)
    })
}

/// A loopback port nobody listens on, not given out before by this process.
pub fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let (low, high) = window();
    let span = high - low;
    // Knuth's multiplicative hash spreads neighbouring pids apart.
    let start = std::process::id().wrapping_mul(2_654_435_761) % span;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(n < span, "all {span} test ports were handed out");
        let port = u16::try_from(low + (start + n) % span).unwrap();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}
