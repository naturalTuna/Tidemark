//! The source's side of a rewind session (DESIGN r38): a node rewinding
//! from this running server reads its relation files and WAL over the
//! replication port, one request at a time (the client is
//! `backup::rewind::RemoteSource`).
//!
//! Relation pages are read from disk as they are: a page torn by a
//! concurrent write, or older than the buffer pool's copy, is set right
//! by replaying the WAL from the last common checkpoint's redo point,
//! as for a base backup. WAL is read only where flushed.

use std::net::TcpStream;
use std::time::Duration;

use super::protocol::{MAX_WAL_CHUNK, Msg, ProtoError, RewindReq, read_msg, write_msg};
use crate::storage::StorageError;
use crate::storage::backend::{FileKey, RelFileId, StorageBackend};
use crate::wal::{Engine, WalError, is_not_found};

/// Why a session ended other than by the client closing it.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(transparent)]
    Proto(#[from] ProtoError),

    #[error(transparent)]
    Wal(#[from] WalError),

    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error("{0}")]
    Refused(String),
}

/// Serves a rewind session on an authenticated connection until the
/// client closes it. `id` holds the WAL the client asks to keep; the
/// caller releases it. A client silent for `timeout` (zero: never) is
/// dropped.
pub fn serve(
    engine: &Engine,
    id: u64,
    s: &mut TcpStream,
    timeout: Duration,
) -> Result<(), ServeError> {
    let r = session(engine, id, s, timeout);
    if let Err(e @ (ServeError::Wal(_) | ServeError::Storage(_))) = &r {
        // The client is told why, rather than seeing the connection close.
        let _ = write_msg(
            s,
            &Msg::Error {
                message: e.to_string(),
            },
        );
    }
    r
}

fn session(
    engine: &Engine,
    id: u64,
    s: &mut TcpStream,
    timeout: Duration,
) -> Result<(), ServeError> {
    let wal = engine.wal();
    let cfg = wal.config();
    write_msg(
        s,
        &Msg::RewindInfo {
            timeline: cfg.timeline,
            segment_size: cfg.segment_size,
            next_xid: engine.txn().next_xid(),
            next_oid: engine.control_data().next_oid,
            history: wal.history().to_text(),
        },
    )?;
    s.set_read_timeout((!timeout.is_zero()).then_some(timeout))
        .map_err(ProtoError::from)?;
    loop {
        let req = match read_msg(s) {
            Ok(Msg::RewindReq(r)) => r,
            Ok(Msg::Error { message }) => return Err(ProtoError::Remote(message).into()),
            Ok(other) => return Err(ProtoError::Unexpected(other.tag_char()).into()),
            Err(ProtoError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        let answer = match req {
            RewindReq::Hold { from } => {
                // Hold first, then check, so that a checkpoint cannot
                // remove the segment in between.
                wal.hold(id, Some(wal.segno(from)));
                let flushed = wal.flushed_lsn();
                if from > flushed || wal.read_flushed(from, 0)?.is_none() {
                    return Err(refuse(
                        s,
                        format!(
                            "WAL segment {} has already been removed (or {from} is past the \
                             flush position {flushed})",
                            wal.segno(from)
                        ),
                    ));
                }
                Msg::RewindPos { lsn: flushed }
            }
            RewindReq::Relations => {
                let backend = engine.backend();
                let mut rels = Vec::new();
                for key in backend.list()? {
                    if let FileKey::Relation(rel) = key {
                        match backend.file_len(key) {
                            Ok(len) => rels.push((rel.0, len)),
                            Err(e) if is_not_found(&e) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
                Msg::RewindRels(rels)
            }
            RewindReq::ReadRel { rel, off, len } => {
                let len = (len as usize).min(MAX_WAL_CHUNK);
                match read_relation(engine.backend().as_ref(), RelFileId(rel), off, len)? {
                    Some(data) => Msg::RewindData { found: true, data },
                    None => Msg::RewindData {
                        found: false,
                        data: Vec::new(),
                    },
                }
            }
            RewindReq::ReadWal { from, len } => {
                let len = (len as usize).min(MAX_WAL_CHUNK);
                match wal.read_flushed(from, len)? {
                    Some(data) => Msg::RewindData { found: true, data },
                    None => Msg::RewindData {
                        found: false,
                        data: Vec::new(),
                    },
                }
            }
            RewindReq::End => {
                let end = wal.insert_lsn();
                wal.flush_to(end);
                Msg::RewindPos { lsn: end }
            }
        };
        write_msg(s, &answer)?;
    }
}

fn refuse(s: &mut TcpStream, message: String) -> ServeError {
    let _ = write_msg(
        s,
        &Msg::Error {
            message: message.clone(),
        },
    );
    ServeError::Refused(message)
}

/// Up to `len` bytes of `rel` at `off` as on disk now; `None` if the
/// file is gone. A file truncated meanwhile is read to its new length.
fn read_relation(
    backend: &dyn StorageBackend,
    rel: RelFileId,
    off: u64,
    len: usize,
) -> Result<Option<Vec<u8>>, ServeError> {
    let key = FileKey::Relation(rel);
    loop {
        let flen = match backend.file_len(key) {
            Ok(l) => l,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let n = flen.saturating_sub(off).min(len as u64) as usize;
        if n == 0 {
            return Ok(Some(Vec::new()));
        }
        let mut buf = crate::storage::AlignedBuf::new(n)?;
        match backend.read_at(key, off, &mut buf[..n]) {
            Ok(()) => return Ok(Some(buf[..n].to_vec())),
            Err(e) => match backend.file_len(key) {
                Err(e) if is_not_found(&e) => return Ok(None),
                // Truncated meanwhile: read again up to the new length.
                Ok(now) if now < off + n as u64 => continue,
                _ => return Err(e.into()),
            },
        }
    }
}
