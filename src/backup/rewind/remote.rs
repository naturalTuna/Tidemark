//! A running node as the rewind source, read over its replication port
//! (DESIGN r38): after the channel's authentication (r16) a rewind
//! session answers one request at a time from the node's disk and WAL
//! (`replication::rewind`).
//!
//! The connection is dropped after the first exchange and opened again
//! for the copy: the target's WAL scan in between may outlast the
//! source's idle timeout. A source on another timeline by then is an
//! error, and the WAL hold is asked for again on every new connection.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use super::{Result, RewindError, Source, SourceInfo};
use crate::replication::auth;
use crate::replication::protocol::{
    MAX_WAL_CHUNK, Msg, ProtoError, RewindReq, read_msg, write_msg,
};
use crate::storage::backend::RelFileId;
use crate::storage::page::Lsn;
use crate::wal::{TimelineHistory, WalConfig};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for one answer.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// A running node's replication port.
#[derive(Debug)]
pub struct RemoteSource {
    addr: String,
    secret: Vec<u8>,
    name: String,
    stream: Option<TcpStream>,
    info: SourceInfo,
    held: Option<Lsn>,
}

impl RemoteSource {
    /// Connects to the replication port at `addr` (host:port) with the
    /// shared secret and learns what the source is. `name` shows in the
    /// source's log.
    pub fn connect(addr: &str, secret: Vec<u8>, name: &str, cfg: WalConfig) -> Result<Self> {
        let (stream, info) = open(addr, &secret, name, cfg.segment_size)?;
        drop(stream);
        Ok(Self {
            addr: addr.to_owned(),
            secret,
            name: name.to_owned(),
            stream: None,
            info,
            held: None,
        })
    }

    fn remote(&self, source: ProtoError) -> RewindError {
        RewindError::Remote {
            addr: self.addr.clone(),
            source,
        }
    }

    /// The open session, opened again if needed.
    fn session(&mut self) -> Result<&mut TcpStream> {
        let s = match self.stream.take() {
            Some(s) => s,
            None => {
                let (mut s, info) = open(&self.addr, &self.secret, &self.name, 0)?;
                if info.timeline != self.info.timeline {
                    return Err(RewindError::SourceChanged {
                        before: self.info.timeline,
                        after: info.timeline,
                    });
                }
                if let Some(from) = self.held {
                    exchange(&mut s, RewindReq::Hold { from }).map_err(|e| self.remote(e))?;
                }
                s
            }
        };
        Ok(self.stream.insert(s))
    }

    /// Sends `req` and returns the answer; a broken session is closed.
    fn request(&mut self, req: RewindReq) -> Result<Msg> {
        let s = self.session()?;
        match exchange(s, req) {
            Ok(m) => Ok(m),
            Err(e) => {
                self.stream = None;
                Err(self.remote(e))
            }
        }
    }

    fn unexpected(&mut self, m: &Msg) -> RewindError {
        self.stream = None;
        self.remote(ProtoError::Unexpected(m.tag_char()))
    }
}

/// Connects, authenticates, opens a rewind session and reads the
/// source's description. A nonzero `segment_size` must match the
/// source's.
fn open(
    addr: &str,
    secret: &[u8],
    name: &str,
    segment_size: u64,
) -> Result<(TcpStream, SourceInfo)> {
    let remote = |source: ProtoError| RewindError::Remote {
        addr: addr.to_owned(),
        source,
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "address resolves to nothing");
    let mut stream = None;
    for a in addr.to_socket_addrs().map_err(|e| remote(e.into()))? {
        match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let mut s = stream.ok_or_else(|| remote(last.into()))?;
    let info = (|| {
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(READ_TIMEOUT))?;
        auth::connect(&mut s, secret)?;
        write_msg(
            &mut s,
            &Msg::Rewind {
                name: name.to_owned(),
            },
        )?;
        match read_msg(&mut s)? {
            Msg::RewindInfo {
                timeline,
                segment_size,
                next_xid,
                next_oid,
                history,
            } => Ok((timeline, segment_size, next_xid, next_oid, history)),
            Msg::Error { message } => Err(ProtoError::Remote(message)),
            other => Err(ProtoError::Unexpected(other.tag_char())),
        }
    })()
    .map_err(remote)?;
    let (timeline, size, next_xid, next_oid, history) = info;
    if segment_size != 0 && size != segment_size {
        return Err(RewindError::SegmentSize {
            source_size: size,
            target: segment_size,
        });
    }
    let history = TimelineHistory::parse(timeline, &history)?;
    Ok((
        s,
        SourceInfo {
            timeline,
            history,
            next_xid,
            next_oid,
        },
    ))
}

fn exchange(s: &mut TcpStream, req: RewindReq) -> std::result::Result<Msg, ProtoError> {
    write_msg(s, &Msg::RewindReq(req))?;
    match read_msg(s)? {
        Msg::Error { message } => Err(ProtoError::Remote(message)),
        m => Ok(m),
    }
}

impl Source for RemoteSource {
    fn info(&mut self) -> Result<SourceInfo> {
        Ok(self.info.clone())
    }

    fn hold(&mut self, from: Lsn) -> Result<()> {
        self.held = Some(from);
        match self.request(RewindReq::Hold { from })? {
            Msg::RewindPos { .. } => Ok(()),
            m => Err(self.unexpected(&m)),
        }
    }

    fn relations(&mut self) -> Result<Vec<(RelFileId, u64)>> {
        match self.request(RewindReq::Relations)? {
            Msg::RewindRels(v) => Ok(v.into_iter().map(|(r, l)| (RelFileId(r), l)).collect()),
            m => Err(self.unexpected(&m)),
        }
    }

    fn read_relation(&mut self, rel: RelFileId, off: u64, buf: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let len = (buf.len() - done).min(MAX_WAL_CHUNK) as u32;
            let req = RewindReq::ReadRel {
                rel: rel.0,
                off: off + done as u64,
                len,
            };
            let data = match self.request(req)? {
                Msg::RewindData { found: false, .. } => break,
                Msg::RewindData { data, .. } if data.len() <= len as usize => data,
                m => return Err(self.unexpected(&m)),
            };
            buf[done..done + data.len()].copy_from_slice(&data);
            done += data.len();
            if data.len() < len as usize {
                break;
            }
        }
        Ok(done)
    }

    /// The flushed bytes of the segment up to `end`, zeros after (as a
    /// new segment is created): WAL the source writes meanwhile is
    /// streamed to the standby later.
    fn read_wal(&mut self, _timeline: u32, segno: u64, end: Lsn, buf: &mut [u8]) -> Result<bool> {
        let seg = buf.len() as u64;
        let start = segno * seg;
        let upto = end.0.clamp(start, start + seg);
        let mut at = start;
        while at < upto {
            let len = (upto - at).min(MAX_WAL_CHUNK as u64) as u32;
            let req = RewindReq::ReadWal { from: Lsn(at), len };
            let data = match self.request(req)? {
                Msg::RewindData { found: false, .. } => return Ok(false),
                Msg::RewindData { data, .. } if !data.is_empty() && data.len() <= len as usize => {
                    data
                }
                m => return Err(self.unexpected(&m)),
            };
            let off = (at - start) as usize;
            buf[off..off + data.len()].copy_from_slice(&data);
            at += data.len() as u64;
        }
        buf[(upto - start) as usize..].fill(0);
        Ok(true)
    }

    fn end(&mut self) -> Result<Lsn> {
        match self.request(RewindReq::End)? {
            Msg::RewindPos { lsn } => Ok(lsn),
            m => Err(self.unexpected(&m)),
        }
    }
}
