//! Temporary files.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// A new file in `dir` that no name leads to: the kernel frees it with its
/// last descriptor, also after a crash.
pub fn unnamed_file(dir: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).mode(0o600);
    match o.clone().custom_flags(libc::O_TMPFILE).open(dir) {
        // A file system or kernel without it.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)
            ) => {}
        r => return r,
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("tidemark-tmp-{}-{n}", std::process::id()));
    let file = o.create_new(true).open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}
