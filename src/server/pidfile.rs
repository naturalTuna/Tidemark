//! The data directory lock (`tidemark.pid`, docs/notes.md "Data directory
//! lock").
//!
//! A server process holds an exclusive `flock` on `<dir>/tidemark.pid` for
//! its whole life. The lock is the authority: the kernel drops it when the
//! process dies, so a file left by `kill -9` blocks nothing. The file's text
//! (pid, role, port, start time) is only for people and error messages.
//!
//! The file is never removed: unlinking a locked file lets a second server
//! open a new file of the same name and lock that one.
//!
//! Compared with PostgreSQL's `postmaster.pid`, which is judged by whether
//! the pid in it is alive (and a shared memory key), a lock cannot be fooled
//! by a reused pid and needs no stale file cleanup. Like Oracle's `lk<SID>`
//! file, it only works where the file system honours `flock` across the
//! processes that share the directory: on one host, not across the nodes of
//! a real shared storage, where epoch and lease fencing (DESIGN r16) decide.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The lock file's name in a data directory.
pub const FILE: &str = "tidemark.pid";

/// How long `acquire` keeps trying while the lock is busy. A probe
/// (`running`) holds it for a moment; a server holds it for good.
const ACQUIRE_TRIES: u32 = 20;
const ACQUIRE_PAUSE: Duration = Duration::from_millis(5);

#[derive(Debug, thiserror::Error)]
pub enum PidFileError {
    #[error("a server{} is running on data directory \"{dir}\"", holder_text(.holder))]
    Running { dir: String, holder: Option<Holder> },
    #[error("lock file \"{path}\": {source}")]
    Io { path: String, source: io::Error },
}

fn holder_text(h: &Option<Holder>) -> String {
    match h {
        Some(h) => format!(" (pid {}, {})", h.pid, h.role),
        None => String::new(),
    }
}

/// What the lock file says about the process holding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    /// What holds it: "server" (`tidemark server`, a writer or a
    /// standby), "writer" (a reader promoted on shared storage), or the
    /// tool changing a stopped directory ("restore", "rewind",
    /// "make-standby").
    pub role: String,
    /// The client port, if it has one.
    pub port: Option<u16>,
    /// Start time in seconds since the Unix epoch.
    pub started: u64,
}

impl Holder {
    fn render(&self) -> String {
        let port = self.port.map(|p| p.to_string()).unwrap_or_default();
        format!(
            "pid={}\nrole={}\nport={}\nstarted={}\n",
            self.pid, self.role, port, self.started
        )
    }

    /// Parses the file's text; `None` if it is empty or not ours (a holder
    /// between locking and writing, or a hand-edited file).
    fn parse(text: &str) -> Option<Holder> {
        let (mut pid, mut role, mut port, mut started) = (None, None, None, None);
        for line in text.lines() {
            match line.split_once('=')? {
                ("pid", v) => pid = v.parse().ok(),
                ("role", v) => role = Some(v.to_owned()),
                ("port", "") => {}
                ("port", v) => port = Some(v.parse().ok()?),
                ("started", v) => started = v.parse().ok(),
                _ => {}
            }
        }
        Some(Holder {
            pid: pid?,
            role: role?,
            port,
            started: started?,
        })
    }
}

/// An exclusive lock on a data directory, held until dropped (closing the
/// file releases the `flock`).
#[derive(Debug)]
pub struct DataDirLock {
    _file: File,
    path: PathBuf,
}

impl DataDirLock {
    /// Locks `dir` for this process, or reports the server that holds it.
    pub fn acquire(dir: &Path, role: &str, port: Option<u16>) -> Result<Self, PidFileError> {
        let path = dir.join(FILE);
        let io_err = |source| PidFileError::Io {
            path: path.display().to_string(),
            source,
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io_err)?;
        let mut tries = 0;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if tries + 1 < ACQUIRE_TRIES => {
                    tries += 1;
                    thread::sleep(ACQUIRE_PAUSE);
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(PidFileError::Running {
                        dir: dir.display().to_string(),
                        holder: read_holder(&file),
                    });
                }
                Err(TryLockError::Error(e)) => return Err(io_err(e)),
            }
        }
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let holder = Holder {
            pid: std::process::id(),
            role: role.to_owned(),
            port,
            started,
        };
        file.set_len(0).map_err(io_err)?;
        file.write_all_at(holder.render().as_bytes(), 0)
            .map_err(io_err)?;
        Ok(DataDirLock { _file: file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Who holds `dir`'s lock, if anyone. `Ok(None)` when no process does (or
/// the directory never had a server). Does not create the file.
pub fn running(dir: &Path) -> Result<Option<Holder>, PidFileError> {
    let path = dir.join(FILE);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(PidFileError::Io {
                path: path.display().to_string(),
                source,
            });
        }
    };
    // A shared lock: two probes do not disturb each other, and a server
    // starting meanwhile retries (`ACQUIRE_TRIES`).
    match file.try_lock_shared() {
        Ok(()) => Ok(None),
        Err(TryLockError::WouldBlock) => Ok(Some(read_holder(&file).unwrap_or(Holder {
            pid: 0,
            role: "unknown".to_owned(),
            port: None,
            started: 0,
        }))),
        Err(TryLockError::Error(source)) => Err(PidFileError::Io {
            path: path.display().to_string(),
            source,
        }),
    }
}

/// Fails with `Running` if a server holds `dir`'s lock: for the tools that
/// must not change a running server's directory.
pub fn ensure_stopped(dir: &Path) -> Result<(), PidFileError> {
    match running(dir)? {
        None => Ok(()),
        Some(h) => Err(PidFileError::Running {
            dir: dir.display().to_string(),
            holder: (h.pid != 0).then_some(h),
        }),
    }
}

fn read_holder(file: &File) -> Option<Holder> {
    let mut buf = vec![0u8; 512];
    let n = file.read_at(&mut buf, 0).ok()?;
    Holder::parse(std::str::from_utf8(&buf[..n]).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_lock_on_the_same_directory_is_refused_until_the_first_drops() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(running(dir.path()).unwrap(), None);
        let lock = DataDirLock::acquire(dir.path(), "writer", Some(5432)).unwrap();
        let h = running(dir.path()).unwrap().unwrap();
        assert_eq!(h.pid, std::process::id());
        assert_eq!((h.role.as_str(), h.port), ("writer", Some(5432)));
        assert!(h.started > 0);
        match DataDirLock::acquire(dir.path(), "writer", None) {
            Err(PidFileError::Running { holder, .. }) => assert_eq!(holder, Some(h)),
            other => panic!("expected Running, got {other:?}"),
        }
        assert!(ensure_stopped(dir.path()).is_err());
        drop(lock);
        // The file stays; the lock is gone.
        assert!(dir.path().join(FILE).exists());
        assert_eq!(running(dir.path()).unwrap(), None);
        ensure_stopped(dir.path()).unwrap();
        let again = DataDirLock::acquire(dir.path(), "reader", None).unwrap();
        assert_eq!(running(dir.path()).unwrap().unwrap().role, "reader");
        drop(again);
    }

    #[test]
    fn a_left_over_file_does_not_block_and_a_probe_does_not_create_one() {
        let dir = tempfile::tempdir().unwrap();
        ensure_stopped(dir.path()).unwrap();
        assert!(!dir.path().join(FILE).exists());
        // As after kill -9: text from a dead process, no lock.
        std::fs::write(
            dir.path().join(FILE),
            "pid=999999999\nrole=writer\nport=1\nstarted=1\n",
        )
        .unwrap();
        assert_eq!(running(dir.path()).unwrap(), None);
        let lock = DataDirLock::acquire(dir.path(), "writer", None).unwrap();
        let h = running(dir.path()).unwrap().unwrap();
        assert_eq!((h.pid, h.port), (std::process::id(), None));
        drop(lock);
    }

    #[test]
    fn holder_text_round_trips_and_rejects_garbage() {
        let h = Holder {
            pid: 7,
            role: "writer".into(),
            port: None,
            started: 3,
        };
        assert_eq!(Holder::parse(&h.render()), Some(h));
        assert_eq!(Holder::parse(""), None);
        assert_eq!(Holder::parse("garbage"), None);
        assert_eq!(Holder::parse("pid=1\nrole=w\nport=x\nstarted=1\n"), None);
    }
}
