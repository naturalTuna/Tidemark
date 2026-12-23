//! Service manager notifications (systemd's sd_notify protocol): the
//! server tells when it is ready, reloading, and stopping, so that
//! `Type=notify` units order and time their dependents by the end of
//! recovery instead of the start of the process.
//!
//! The protocol is one datagram of `NAME=value` lines to the Unix socket
//! named in `NOTIFY_SOCKET` (a path, or an abstract name after `@`). It is
//! implemented here, without libsystemd (PostgreSQL links it with
//! `--with-systemd`). Without `NOTIFY_SOCKET` nothing is sent.

use std::ffi::OsStr;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

use super::log::log;

/// The environment variable that names the service manager's socket.
pub const SOCKET_VAR: &str = "NOTIFY_SOCKET";

/// The server accepts connections (or has finished reloading).
pub fn ready(status: &str) {
    notify(&format!("READY=1\nSTATUS={status}"));
}

/// Start-up progress shown by `systemctl status`.
pub fn status(status: &str) {
    notify(&format!("STATUS={status}"));
}

/// The server is shutting down.
pub fn stopping() {
    notify("STOPPING=1\nSTATUS=shutting down");
}

/// Sends `state` to the service manager, if there is one. A failure is
/// logged: under `Type=notify` the unit would then time out.
fn notify(state: &str) {
    let Some(name) = std::env::var_os(SOCKET_VAR).filter(|n| !n.is_empty()) else {
        return;
    };
    if let Err(e) = send(&name, state) {
        log(
            "WARNING",
            None,
            &format!("could not notify the service manager: {e}"),
        );
    }
}

fn send(name: &OsStr, state: &str) -> io::Result<()> {
    let addr = match name.as_bytes() {
        [b'@', rest @ ..] => SocketAddr::from_abstract_name(rest)?,
        _ => SocketAddr::from_pathname(name)?,
    };
    let sock = UnixDatagram::unbound()?;
    // The service manager's queue may be full, but a stuck one must not
    // hang the server.
    sock.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
    sock.send_to_addr(state.as_bytes(), &addr)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recv(s: &UnixDatagram) -> String {
        let mut buf = [0u8; 256];
        s.set_read_timeout(Some(crate::test_util::DEADLINE))
            .unwrap();
        let n = s.recv(&mut buf).unwrap();
        String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    #[test]
    fn sends_to_a_path_and_to_an_abstract_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let s = UnixDatagram::bind(&path).unwrap();
        send(path.as_os_str(), "READY=1\nSTATUS=x").unwrap();
        assert_eq!(recv(&s), "READY=1\nSTATUS=x");

        let name = format!("tidemark-notify-test-{}", std::process::id());
        let s = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name).unwrap()).unwrap();
        send(OsStr::new(&format!("@{name}")), "STOPPING=1").unwrap();
        assert_eq!(recv(&s), "STOPPING=1");

        assert!(send(dir.path().join("none").as_os_str(), "READY=1").is_err());
    }
}
