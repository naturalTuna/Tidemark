//! Rewinding a diverged node into a standby of another (step 38,
//! PostgreSQL's pg_rewind): instead of a new base backup, copy only the
//! data the target changed since the two histories forked, and let WAL
//! replay of the source's history bring it to the source's state.
//!
//! 1. The fork point F: the newest timeline both histories contain, left
//!    by the first of them at F.
//! 2. The last common checkpoint: the target's latest checkpoint if its
//!    record ends at or before F, else the first one before it, walking
//!    back through the records' `prev_lsn`.
//! 3. The target's WAL from that checkpoint's redo point to its end names
//!    every page the target changed after the data files last agreed with
//!    the source (WAL before data: a page written to disk has its record
//!    in the flushed WAL, so a crashed target needs no recovery first).
//!    Starting at the redo point rather than at the checkpoint record also
//!    covers a page changed before F whose later hint-bit change logged no
//!    image. Segments a checkpoint removed are read from the archive
//!    (`Options::archive`), without copying them into the data directory:
//!    the standby restores them from the same archive.
//! 4. Those pages, relation files the target lacks or created in that WAL,
//!    and the source's tails are copied from the source; files the source
//!    lacks are removed, longer files truncated.
//! 5. The source's WAL from F's segment on and its history file are
//!    copied. The target's own diverged segments stay: reading follows the
//!    source's history and never opens them, and until the control file is
//!    written (last) a failed rewind can simply be run again.
//! 6. The control file points at the common checkpoint on the source's
//!    timeline, must be replayed past the source's position after the
//!    copy (`backup_end`), and asks for a standby.
//!
//! Only relation files, WAL and the control file are touched: the
//! configuration, access rules, secrets and keys stay the target's own
//! (pg_rewind copies the source's configuration over).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use thiserror::Error;

use crate::storage::backend::{FenceToken, FileKey, FixedFence, RelFileId, StorageBackend};
use crate::storage::page::{Lsn, PAGE_SIZE};
use crate::storage::{AlignedBuf, StorageError};
use crate::txn::Xid;
use crate::wal::control::{DbState, RecoveryRequest, RecoveryTarget};
use crate::wal::record::RmgrId;
use crate::wal::recovery::{checkpoint_redo, is_checkpoint, rel_from_main};
use crate::wal::{
    ArchiveDir, ControlData, ControlFile, RecordFetcher, TimelineHistory, WalConfig, WalError,
    WalReader,
};

/// Fencing token of the target's writes: the target is offline.
const FENCE: FenceToken = FenceToken::new(1);

/// Pages read from the source per request.
const CHUNK_PAGES: usize = 32;

const PAGE: u64 = PAGE_SIZE as u64;

#[derive(Debug, Error)]
pub enum RewindError {
    #[error(
        "the source cluster was not shut down cleanly: a source data directory must be \
         stopped (rewind from a running node with --source-address)"
    )]
    SourceNotShutDown,

    #[error("the target cluster has an unfinished recovery (run tidemark server first)")]
    RecoveryPending,

    #[error(
        "the source and target clusters share no timeline (target timeline {target_timeline}, \
         source timeline {source_timeline})"
    )]
    NoCommonTimeline {
        target_timeline: u32,
        source_timeline: u32,
    },

    #[error(
        "the target's WAL ends at {target_end}, past the source's end at {source_end} on the \
         same timeline: the source is behind the target"
    )]
    SourceBehind { target_end: Lsn, source_end: Lsn },

    #[error(
        "the target's WAL is missing from {0} on (removed by a checkpoint?): give the \
         archive that has it with --archive, or make the standby from a new base backup"
    )]
    TargetWalMissing(Lsn),

    #[error("WAL archive {path}: {source}")]
    Archive {
        path: String,
        source: std::io::Error,
    },

    #[error("no checkpoint in the target's WAL before the fork point {0}")]
    NoCommonCheckpoint(Lsn),

    #[error(
        "the source has no WAL segment {0}, which the target needs: make the standby from a new base backup"
    )]
    SourceWalMissing(String),

    #[error("the source's checkpoint record at {0} could not be read")]
    BadSourceCheckpoint(Lsn),

    #[error("WAL segment size differs: the source's is {source_size}, the target's {target}")]
    SegmentSize { source_size: u64, target: u64 },

    #[error("the source moved from timeline {before} to {after} during the rewind: run it again")]
    SourceChanged { before: u32, after: u32 },

    #[error("source {addr}: {source}")]
    Remote {
        addr: String,
        source: crate::replication::protocol::ProtoError,
    },

    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error(transparent)]
    Wal(#[from] WalError),
}

pub type Result<T> = std::result::Result<T, RewindError>;

/// What a rewind needs to know about the source cluster.
#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub timeline: u32,
    /// The history of `timeline`.
    pub history: TimelineHistory,
    /// Lower bounds the target starts from (replay raises them).
    pub next_xid: Xid,
    pub next_oid: u32,
}

/// Where a rewind reads the source cluster from.
pub trait Source {
    /// The source's timeline, history and counters.
    fn info(&mut self) -> Result<SourceInfo>;

    /// Keeps the source's WAL from `from` on until the rewind ends (a
    /// running source's checkpoints would remove it). Called once the
    /// fork point is known, before anything else is read.
    fn hold(&mut self, _from: Lsn) -> Result<()> {
        Ok(())
    }

    /// The source's relation files and their lengths in bytes.
    fn relations(&mut self) -> Result<Vec<(RelFileId, u64)>>;

    /// Reads relation file `rel` at `off` (page aligned) into `buf` (a
    /// multiple of the page size). Returns the bytes read: fewer at the
    /// end of the file, none if the file is gone.
    fn read_relation(&mut self, rel: RelFileId, off: u64, buf: &mut [u8]) -> Result<usize>;

    /// Reads WAL segment `segno` of `timeline` into `buf` (the segment
    /// size), with nothing past `end`. Returns false if the source does
    /// not have it.
    fn read_wal(&mut self, timeline: u32, segno: u64, end: Lsn, buf: &mut [u8]) -> Result<bool>;

    /// The source's WAL position once everything has been read: the
    /// copy is consistent only after replaying up to it.
    fn end(&mut self) -> Result<Lsn>;
}

/// A cleanly shut down cluster in a data directory.
#[derive(Debug)]
pub struct LocalSource {
    backend: Arc<dyn StorageBackend>,
    data: ControlData,
    cfg: WalConfig,
}

impl LocalSource {
    pub fn open(backend: Arc<dyn StorageBackend>, cfg: WalConfig) -> Result<Self> {
        let data = ControlFile::read(backend.as_ref())?;
        if data.state != DbState::Shutdown || data.recovery.is_some() {
            return Err(RewindError::SourceNotShutDown);
        }
        Ok(Self { backend, data, cfg })
    }
}

impl Source for LocalSource {
    fn info(&mut self) -> Result<SourceInfo> {
        Ok(SourceInfo {
            timeline: self.data.timeline,
            history: crate::wal::timeline::read(self.backend.as_ref(), self.data.timeline)?,
            next_xid: self.data.next_xid,
            next_oid: self.data.next_oid,
        })
    }

    fn relations(&mut self) -> Result<Vec<(RelFileId, u64)>> {
        let mut v = Vec::new();
        for key in self.backend.list()? {
            if let FileKey::Relation(rel) = key {
                v.push((rel, self.backend.file_len(key)?));
            }
        }
        Ok(v)
    }

    fn read_relation(&mut self, rel: RelFileId, off: u64, buf: &mut [u8]) -> Result<usize> {
        let key = FileKey::Relation(rel);
        let len = match self.backend.file_len(key) {
            Ok(len) => len,
            Err(e) if crate::wal::is_not_found(&e) => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let n = len.saturating_sub(off).min(buf.len() as u64) as usize;
        if n > 0 {
            self.backend.read_at(key, off, &mut buf[..n])?;
        }
        Ok(n)
    }

    /// A stopped cluster's WAL ends at `end`: the segment is copied whole.
    fn read_wal(&mut self, timeline: u32, segno: u64, _end: Lsn, buf: &mut [u8]) -> Result<bool> {
        match self
            .backend
            .read_at(FileKey::Wal { timeline, segno }, 0, buf)
        {
            Ok(()) => Ok(true),
            Err(e) if crate::wal::is_not_found(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// A cleanly shut down cluster's WAL ends with its shutdown checkpoint.
    fn end(&mut self) -> Result<Lsn> {
        let history = crate::wal::timeline::read(self.backend.as_ref(), self.data.timeline)?;
        let cfg = WalConfig {
            timeline: self.data.timeline,
            ..self.cfg
        };
        let fetcher = RecordFetcher::new(self.backend.clone(), cfg, history)?;
        match fetcher.fetch(self.data.checkpoint)? {
            Some((end, rec)) if is_checkpoint(&rec) => Ok(end),
            _ => Err(RewindError::BadSourceCheckpoint(self.data.checkpoint)),
        }
    }
}

/// What to do besides rewinding.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Only work out what would be copied.
    pub dry_run: bool,
    /// The WAL archive the standby restores segments from (absolute);
    /// `None` keeps the target's, if it was a standby. The rewind also
    /// reads the target's WAL segments a checkpoint removed from it.
    pub archive: Option<String>,
}

/// What a rewind found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Whether data was (or, in a dry run, would be) copied: false when
    /// the target's WAL ends at or before the fork point.
    pub rewound: bool,
    /// The timeline both histories share and the fork point on it
    /// (`Lsn(u64::MAX)` if both are still on it).
    pub common_timeline: u32,
    pub fork: Lsn,
    /// The last common checkpoint and its redo point.
    pub checkpoint: Lsn,
    pub redo: Lsn,
    /// Where the target's WAL ends.
    pub target_end: Lsn,
    pub source_timeline: u32,
    /// Where the target must replay to before it is consistent.
    pub source_end: Lsn,
    pub files_copied: usize,
    pub files_removed: usize,
    pub files_truncated: usize,
    pub pages_copied: u64,
    pub wal_segments: usize,
}

/// What to copy into one relation file of the target.
#[derive(Debug)]
enum FileAction {
    Remove,
    /// The source's file replaces the target's.
    Copy,
    /// Copy these page ranges `(first page, pages)`, then set the length
    /// to the source's if it differs.
    Patch {
        ranges: Vec<(u64, u64)>,
        truncate: Option<u64>,
    },
}

/// Rewinds the target cluster on `target` (whose server must not be
/// running) from `source`. With `opts.dry_run` nothing is written.
pub fn rewind(
    target: Arc<dyn StorageBackend>,
    source: &mut dyn Source,
    cfg: WalConfig,
    opts: &Options,
) -> Result<Report> {
    let fence = Arc::new(FixedFence(FENCE));
    let (mut cf, tdata) = ControlFile::open(target.clone(), fence.clone())?;
    let archive = match &tdata.recovery {
        Some(r) if r.target == RecoveryTarget::Standby => {
            opts.archive.clone().or_else(|| r.archive.clone())
        }
        Some(_) => return Err(RewindError::RecoveryPending),
        None => opts.archive.clone(),
    };
    let sdata = source.info()?;
    let shist = sdata.history.clone();
    let thist = crate::wal::timeline::read(target.as_ref(), tdata.timeline)?;
    let (common_timeline, fork) =
        divergence(&thist, &shist).ok_or(RewindError::NoCommonTimeline {
            target_timeline: tdata.timeline,
            source_timeline: sdata.timeline,
        })?;

    let tcfg = WalConfig {
        timeline: tdata.timeline,
        ..cfg
    };
    // Segments a checkpoint removed are read from the archive (r38).
    let wal = TargetWal {
        backend: target.clone(),
        cfg: tcfg,
        history: thist,
        archive: match &archive {
            Some(path) => Some(
                ArchiveDir::open(path).map_err(|source| RewindError::Archive {
                    path: path.clone(),
                    source,
                })?,
            ),
            None => None,
        },
    };
    let (checkpoint, redo) = common_checkpoint(&wal, tdata.checkpoint, fork)?;
    let scan = scan_target(&wal, checkpoint, redo)?;
    let mut report = Report {
        common_timeline,
        fork,
        checkpoint,
        redo,
        target_end: scan.end,
        source_timeline: sdata.timeline,
        ..Report::default()
    };

    let standby = RecoveryRequest {
        target: RecoveryTarget::Standby,
        archive,
        timeline: None,
    };
    if scan.end <= fork {
        // Behind or at the fork point: the standby follows the source onto
        // its timeline by itself (DESIGN r22).
        if fork == Lsn(u64::MAX) {
            report.source_end = source.end()?;
            if scan.end > report.source_end {
                return Err(RewindError::SourceBehind {
                    target_end: scan.end,
                    source_end: report.source_end,
                });
            }
        }
        if !opts.dry_run && tdata.recovery.as_ref() != Some(&standby) {
            let mut data = tdata;
            data.recovery = Some(standby);
            cf.write(&data);
        }
        return Ok(report);
    }
    report.rewound = true;

    source.hold(fork)?;
    let plan = plan_files(target.as_ref(), source.relations()?, &scan)?;
    for (_, action) in &plan {
        match action {
            FileAction::Remove => report.files_removed += 1,
            FileAction::Copy => report.files_copied += 1,
            FileAction::Patch { ranges, truncate } => {
                report.pages_copied += ranges.iter().map(|r| r.1).sum::<u64>();
                report.files_truncated += usize::from(truncate.is_some());
            }
        }
    }
    if opts.dry_run {
        return Ok(report);
    }

    let mut buf = AlignedBuf::new(CHUNK_PAGES * PAGE_SIZE)?;
    for (rel, action) in &plan {
        let key = FileKey::Relation(*rel);
        match action {
            FileAction::Remove => target.remove(key, FENCE)?,
            FileAction::Copy => {
                empty_file(target.as_ref(), key)?;
                let mut off = 0;
                loop {
                    let n = source.read_relation(*rel, off, &mut buf)?;
                    if n == 0 {
                        break;
                    }
                    target.write_at(key, off, &buf[..n], FENCE)?;
                    report.pages_copied += n as u64 / PAGE;
                    off += n as u64;
                }
                target.sync(key)?;
            }
            FileAction::Patch { ranges, truncate } => {
                for &(first, pages) in ranges {
                    let want = (pages * PAGE) as usize;
                    let n = source.read_relation(*rel, first * PAGE, &mut buf[..want])?;
                    if n > 0 {
                        target.write_at(key, first * PAGE, &buf[..n], FENCE)?;
                    }
                }
                if let Some(len) = truncate {
                    target.truncate(key, *len, FENCE)?;
                }
                target.sync(key)?;
            }
        }
    }

    // After the data: a running source's position covers every page read.
    let end = source.end()?;
    report.source_end = end;
    let seg = cfg.segment_size;
    let last = if end.0.is_multiple_of(seg) {
        end.0 / seg - 1
    } else {
        end.0 / seg
    };
    let mut segbuf = AlignedBuf::new(seg as usize)?;
    for segno in fork.0 / seg..=last {
        let timeline = shist.timeline_of_segment(segno, seg);
        if !source.read_wal(timeline, segno, end, &mut segbuf)? {
            return Err(RewindError::SourceWalMissing(FileKey::wal_name(
                timeline, segno,
            )));
        }
        let key = FileKey::Wal { timeline, segno };
        empty_file(target.as_ref(), key)?;
        target.write_at(key, 0, &segbuf, FENCE)?;
        target.sync(key)?;
        report.wal_segments += 1;
    }
    if !shist.ancestors().is_empty() {
        crate::wal::timeline::write(target.as_ref(), fence.as_ref(), &shist)?;
    }

    let mut data = tdata;
    data.state = DbState::InRecovery;
    data.timeline = sdata.timeline;
    data.checkpoint = checkpoint;
    data.redo = redo;
    data.next_xid = sdata.next_xid;
    data.next_oid = sdata.next_oid;
    data.backup_end = end;
    data.recovery = Some(standby);
    cf.write(&data);
    Ok(report)
}

/// `(timeline, begin, end)` of every timeline in `h`, oldest first; the
/// current one has no end (`Lsn(u64::MAX)`).
fn spans(h: &TimelineHistory) -> Vec<(u32, Lsn, Lsn)> {
    let mut v = Vec::new();
    let mut begin = Lsn::INVALID;
    for e in h.ancestors() {
        v.push((e.timeline, begin, e.end));
        begin = e.end;
    }
    v.push((h.current(), begin, Lsn(u64::MAX)));
    v
}

/// The newest timeline both histories contain, and where the first of
/// them left it.
fn divergence(target: &TimelineHistory, source: &TimelineHistory) -> Option<(u32, Lsn)> {
    let s = spans(source);
    spans(target)
        .into_iter()
        .rev()
        .find_map(|(tl, begin, end)| {
            s.iter()
                .find(|x| x.0 == tl && x.1 == begin)
                .map(|x| (tl, end.min(x.2)))
        })
}

/// The target's WAL: its data directory, then the archive.
struct TargetWal {
    backend: Arc<dyn StorageBackend>,
    cfg: WalConfig,
    history: TimelineHistory,
    archive: Option<ArchiveDir>,
}

impl TargetWal {
    fn reader(&self, start: Lsn) -> Result<WalReader> {
        Ok(WalReader::new(self.backend.clone(), self.cfg, start, None)?
            .with_history(self.history.clone())
            .with_archive_fallback(self.archive.clone()))
    }
}

/// The start and redo point of the latest checkpoint record at or before
/// `from` that ends at or before `fork`.
fn common_checkpoint(wal: &TargetWal, from: Lsn, fork: Lsn) -> Result<(Lsn, Lsn)> {
    let mut lsn = from;
    loop {
        let Some((_, end, d)) = wal.reader(lsn)?.next_record()? else {
            return Err(RewindError::TargetWalMissing(lsn));
        };
        if is_checkpoint(&d.record) && end <= fork {
            let redo = checkpoint_redo(&d.record).ok_or(RewindError::NoCommonCheckpoint(fork))?;
            return Ok((lsn, redo));
        }
        if d.prev_lsn == Lsn::INVALID || d.prev_lsn >= lsn {
            return Err(RewindError::NoCommonCheckpoint(fork));
        }
        lsn = d.prev_lsn;
    }
}

/// The target's WAL from the common checkpoint's redo point on.
#[derive(Debug, Default)]
struct Scan {
    /// Pages referenced, by relation.
    blocks: BTreeMap<RelFileId, BTreeSet<u64>>,
    /// Relation files created.
    created: BTreeSet<RelFileId>,
    end: Lsn,
}

fn scan_target(wal: &TargetWal, checkpoint: Lsn, redo: Lsn) -> Result<Scan> {
    let mut rd = wal.reader(redo)?;
    let mut scan = Scan::default();
    let mut seen_checkpoint = false;
    while let Some((start, _, d)) = rd.next_record()? {
        seen_checkpoint |= start == checkpoint;
        for b in &d.record.blocks {
            scan.blocks
                .entry(b.rel)
                .or_default()
                .insert(u64::from(b.blk.0));
        }
        if d.record.rmgr == RmgrId::Smgr
            && let Some(rel) = rel_from_main(&d.record)
        {
            scan.created.insert(rel);
        }
    }
    if !seen_checkpoint {
        return Err(RewindError::TargetWalMissing(redo));
    }
    scan.end = rd.end_lsn();
    Ok(scan)
}

/// What to do to each relation file of the target.
fn plan_files(
    target: &dyn StorageBackend,
    source: Vec<(RelFileId, u64)>,
    scan: &Scan,
) -> Result<Vec<(RelFileId, FileAction)>> {
    let source: BTreeMap<RelFileId, u64> = source.into_iter().collect();
    let mut plan = Vec::new();
    let mut on_target = BTreeSet::new();
    for key in target.list()? {
        let FileKey::Relation(rel) = key else {
            continue;
        };
        on_target.insert(rel);
        let Some(&slen) = source.get(&rel) else {
            plan.push((rel, FileAction::Remove));
            continue;
        };
        if scan.created.contains(&rel) {
            plan.push((rel, FileAction::Copy));
            continue;
        }
        let tlen = target.file_len(key)?;
        let spages = slen / PAGE;
        let mut pages: BTreeSet<u64> = scan
            .blocks
            .get(&rel)
            .map(|b| b.range(..spages).copied().collect())
            .unwrap_or_default();
        pages.extend(tlen / PAGE..spages);
        let truncate = (tlen > slen).then_some(slen);
        let ranges = coalesce(&pages);
        if !ranges.is_empty() || truncate.is_some() {
            plan.push((rel, FileAction::Patch { ranges, truncate }));
        }
    }
    for rel in source.keys() {
        if !on_target.contains(rel) {
            plan.push((*rel, FileAction::Copy));
        }
    }
    Ok(plan)
}

/// Runs of consecutive pages, at most [`CHUNK_PAGES`] long.
fn coalesce(pages: &BTreeSet<u64>) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = Vec::new();
    for &p in pages {
        match v.last_mut() {
            Some((first, n)) if *first + *n == p && *n < CHUNK_PAGES as u64 => *n += 1,
            _ => v.push((p, 1)),
        }
    }
    v
}

/// Creates `key`, or empties it if it exists.
fn empty_file(backend: &dyn StorageBackend, key: FileKey) -> Result<()> {
    match backend.file_len(key) {
        Ok(_) => backend.truncate(key, 0, FENCE)?,
        Err(e) if crate::wal::is_not_found(&e) => backend.create(key, FENCE)?,
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

mod remote;
pub use remote::RemoteSource;

#[cfg(test)]
mod tests;
