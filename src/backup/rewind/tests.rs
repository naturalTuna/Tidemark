use super::*;
use crate::access::heap::HeapFile;
use crate::access::tuple::{TupleDesc, deform_tuple, form_tuple};
use crate::backup::base::copy_cluster;
use crate::buffer::SingleModeFlush;
use crate::storage::mem::MemBackend;
use crate::txn::{CommandId, Xid};
use crate::types::{DataType, Value};
use crate::wal::{Engine, StartOptions, initdb};

const HEAP: RelFileId = RelFileId(100);
/// Created by the old primary after the fork only.
const OLD_ONLY: RelFileId = RelFileId(200);
/// Created by both after the fork, with different rows.
const BOTH: RelFileId = RelFileId(300);
/// Created by the new primary after the fork only.
const NEW_ONLY: RelFileId = RelFileId(400);
const SEG: u64 = 64 * 1024;

/// Big enough that no checkpoint of a test removes a segment.
const BIG_SEG: u64 = 4 << 20;

fn cfg() -> WalConfig {
    seg_cfg(SEG)
}

fn seg_cfg(segment_size: u64) -> WalConfig {
    WalConfig {
        timeline: 1,
        segment_size,
    }
}

fn start(mem: &Arc<MemBackend>, frames: usize) -> Engine {
    start_cfg(mem, frames, cfg())
}

fn start_cfg(mem: &Arc<MemBackend>, frames: usize, cfg: WalConfig) -> Engine {
    Engine::start_with(
        mem.clone(),
        Arc::new(SingleModeFlush::new(FENCE)),
        cfg,
        frames,
        StartOptions::default(),
    )
    .unwrap()
}

fn desc() -> TupleDesc {
    TupleDesc::new(vec![DataType::Int8, DataType::Text]).unwrap()
}

fn insert(e: &Engine, rel: RelFileId, ids: impl IntoIterator<Item = i64>) {
    let heap = HeapFile::open(rel, e.pool().clone()).unwrap();
    for id in ids {
        let t = form_tuple(
            &desc(),
            &[Value::Int8(id), Value::Text("r".repeat(300))],
            Xid(7),
            CommandId(0),
        )
        .unwrap();
        heap.insert(&t).unwrap();
    }
}

fn ids(e: &Engine, rel: RelFileId) -> Vec<i64> {
    let heap = HeapFile::open(rel, e.pool().clone()).unwrap();
    let mut v: Vec<i64> = heap
        .scan()
        .unwrap()
        .map(|r| match deform_tuple(&desc(), &r.unwrap().1).unwrap()[0] {
            Value::Int8(i) => i,
            ref other => panic!("{other:?}"),
        })
        .collect();
    v.sort_unstable();
    v
}

/// An old primary and the new primary made from its base backup, which
/// both went on writing after the fork. Returns the old primary's
/// storage (shut down unless `crash`), the new primary's (shut down) and
/// the fork point.
fn diverged(crash: bool, cfg: WalConfig) -> (Arc<MemBackend>, Arc<MemBackend>, Lsn) {
    diverged_archived(crash, cfg, None)
}

/// [`diverged`], with the old primary's WAL segments copied into
/// `archive` before it stops.
fn diverged_archived(
    crash: bool,
    cfg: WalConfig,
    archive: Option<&ArchiveDir>,
) -> (Arc<MemBackend>, Arc<MemBackend>, Lsn) {
    let old = Arc::new(MemBackend::default());
    initdb(old.clone(), Arc::new(FixedFence(FENCE)), cfg).unwrap();
    let e = start_cfg(&old, 16, cfg);
    e.create_relation(HEAP).unwrap();
    insert(&e, HEAP, 0..200);
    e.checkpoint().unwrap();
    insert(&e, HEAP, 200..250);

    let new = Arc::new(MemBackend::default());
    copy_cluster(&e, new.clone()).unwrap();

    // The old primary's writes the new one never sees: changed pages of a
    // shared file, a file of its own, and one the new primary reuses.
    insert(&e, HEAP, 1000..1300);
    // A page the new primary does not change again: only copying it
    // undoes this.
    let heap = HeapFile::open(HEAP, e.pool().clone()).unwrap();
    let first = heap.scan().unwrap().next().unwrap().unwrap().0;
    heap.delete(first, Xid(9), CommandId(0)).unwrap();
    e.create_relation(OLD_ONLY).unwrap();
    insert(&e, OLD_ONLY, 0..10);
    e.create_relation(BOTH).unwrap();
    insert(&e, BOTH, 5000..5100);
    if let Some(a) = archive {
        e.wal().flush_all();
        for key in old.list().unwrap() {
            if let FileKey::Wal { timeline, segno } = key {
                a.put(timeline, segno, &old.raw(key, 0, cfg.segment_size as usize))
                    .unwrap();
            }
        }
    }
    if crash {
        // Pages written before the crash, ahead of the new primary's.
        e.wal().flush_all();
        e.pool().flush_all().unwrap();
        drop(e);
    } else {
        e.shutdown().unwrap();
    }

    let n = start_cfg(&new, 16, cfg);
    let fork = n.recovery_info().unwrap().stop;
    assert_eq!(n.recovery_info().unwrap().timeline, 2);
    insert(&n, HEAP, 2000..2040);
    e_create(&n, BOTH, 7000..7020);
    e_create(&n, NEW_ONLY, 9000..9005);
    n.shutdown().unwrap();
    (old, new, fork)
}

fn e_create(e: &Engine, rel: RelFileId, ids: std::ops::Range<i64>) {
    e.create_relation(rel).unwrap();
    insert(e, rel, ids);
}

/// Finishes the rewound node's recovery like a promoted standby would:
/// replay to the end of its WAL (which must pass `backup_end`).
fn finish(mem: &Arc<MemBackend>, cfg: WalConfig) -> Engine {
    let fence = Arc::new(FixedFence(FENCE));
    let (mut cf, mut data) = ControlFile::open(mem.clone(), fence).unwrap();
    assert_eq!(
        data.recovery.as_ref().map(|r| r.target),
        Some(RecoveryTarget::Standby)
    );
    let archive = data.recovery.take().and_then(|r| r.archive);
    data.recovery = Some(RecoveryRequest {
        target: RecoveryTarget::End,
        archive,
        timeline: None,
    });
    cf.write(&data);
    start_cfg(mem, 16, cfg)
}

fn rewound_matches_the_new_primary(crash: bool, cfg: WalConfig) {
    let (old, new, fork) = diverged(crash, cfg);
    let mut src = LocalSource::open(new.clone(), cfg).unwrap();
    let r = rewind(old.clone(), &mut src, cfg, &Options::default()).unwrap();
    assert!(r.rewound);
    assert_eq!((r.common_timeline, r.fork, r.source_timeline), (1, fork, 2));
    assert!(r.redo <= r.checkpoint && r.checkpoint < fork && fork < r.target_end);
    assert_eq!((r.files_removed, r.files_copied), (1, 2), "{r:?}");
    assert!(r.pages_copied > 0 && r.wal_segments > 0);

    let n = start_cfg(&new, 16, cfg);
    let o = finish(&old, cfg);
    for rel in [HEAP, BOTH, NEW_ONLY] {
        assert_eq!(ids(&o, rel), ids(&n, rel), "relation {}", rel.0);
    }
    assert!(ids(&o, HEAP).contains(&2039) && !ids(&o, HEAP).contains(&1000));
    assert!(old.file_len(FileKey::Relation(OLD_ONLY)).is_err());
    // Page for page the same as the new primary's.
    o.shutdown().unwrap();
    n.shutdown().unwrap();
    for rel in [HEAP, BOTH, NEW_ONLY, crate::txn::clog::CLOG_REL] {
        let key = FileKey::Relation(rel);
        let len = new.file_len(key).unwrap();
        assert_eq!(old.file_len(key).unwrap(), len, "relation {}", rel.0);
        for blk in 0..len as usize / PAGE_SIZE {
            assert!(
                old.raw(key, blk * PAGE_SIZE, PAGE_SIZE)
                    == new.raw(key, blk * PAGE_SIZE, PAGE_SIZE),
                "relation {} page {blk} differs",
                rel.0
            );
        }
    }
    drop(n);
    let o = start_cfg(&old, 16, cfg);
    // It goes on as the new primary's history: timeline 3 from 2.
    let h = crate::wal::timeline::read(old.as_ref(), 3).unwrap();
    assert_eq!(h.switch_point(1), Some(fork));
    insert(&o, HEAP, [-1]);
    o.shutdown().unwrap();
}

/// A crashed old primary needs no recovery first: every page it wrote
/// after the common checkpoint is named by its flushed WAL.
#[test]
fn a_crashed_old_primary_is_rewound() {
    rewound_matches_the_new_primary(true, cfg());
}

/// A cleanly shut down old primary that wrote past the fork point ends up
/// with the new primary's data, files and timeline, if its shutdown
/// checkpoint kept the WAL from the common checkpoint on.
#[test]
fn a_stopped_old_primary_is_rewound() {
    rewound_matches_the_new_primary(false, seg_cfg(BIG_SEG));
}

/// A checkpoint of the old primary after the fork removed the WAL of the
/// common checkpoint: refused, with nothing changed.
#[test]
fn removed_target_wal_is_refused() {
    let (old, new, _) = diverged(false, cfg());
    let control = ControlFile::read(old.as_ref()).unwrap();
    let mut src = LocalSource::open(new, cfg()).unwrap();
    assert!(matches!(
        rewind(old.clone(), &mut src, cfg(), &Options::default()),
        Err(RewindError::TargetWalMissing(_))
    ));
    assert_eq!(ControlFile::read(old.as_ref()).unwrap(), control);
}

/// The same removed WAL read from the archive the old primary wrote: the
/// rewind goes ahead, and the standby restores the segments it lacks from
/// that archive.
#[test]
fn removed_target_wal_is_read_from_the_archive() {
    let t = tempfile::tempdir().unwrap();
    let archive = ArchiveDir::open(t.path()).unwrap();
    let (old, new, fork) = diverged_archived(false, cfg(), Some(&archive));
    let mut src = LocalSource::open(new.clone(), cfg()).unwrap();
    let opts = Options {
        dry_run: false,
        archive: Some(t.path().to_string_lossy().into_owned()),
    };
    let r = rewind(old.clone(), &mut src, cfg(), &opts).unwrap();
    assert!(r.rewound && r.checkpoint < fork && fork < r.target_end);
    // The common checkpoint's segment is not in the data directory.
    let segno = r.redo.0 / SEG;
    assert!(old.file_len(FileKey::Wal { timeline: 1, segno }).is_err());

    let n = start(&new, 16);
    let o = finish(&old, cfg());
    for rel in [HEAP, BOTH, NEW_ONLY] {
        assert_eq!(ids(&o, rel), ids(&n, rel), "relation {}", rel.0);
    }
    assert!(!ids(&o, HEAP).contains(&1000));
    o.shutdown().unwrap();
    n.shutdown().unwrap();
}

/// A dry run reports the same plan and writes nothing.
#[test]
fn a_dry_run_changes_nothing() {
    let (old, new, _) = diverged(true, cfg());
    let before: Vec<_> = old
        .list()
        .unwrap()
        .into_iter()
        .map(|k| (k, old.file_len(k).unwrap()))
        .collect();
    let control = ControlFile::read(old.as_ref()).unwrap();
    let opts = Options {
        dry_run: true,
        ..Options::default()
    };
    let mut src = LocalSource::open(new.clone(), cfg()).unwrap();
    let dry = rewind(old.clone(), &mut src, cfg(), &opts).unwrap();
    let after: Vec<_> = old
        .list()
        .unwrap()
        .into_iter()
        .map(|k| (k, old.file_len(k).unwrap()))
        .collect();
    assert_eq!(before, after);
    assert_eq!(ControlFile::read(old.as_ref()).unwrap(), control);
    assert!(dry.rewound && dry.wal_segments == 0);

    let real = rewind(old, &mut src, cfg(), &Options::default()).unwrap();
    assert_eq!(
        (dry.files_removed, dry.files_copied, dry.files_truncated),
        (real.files_removed, real.files_copied, real.files_truncated)
    );
    assert!(dry.pages_copied <= real.pages_copied);
}

/// A target whose WAL ends before the source's on the same timeline needs
/// no copy, only the standby request; a source behind the target is
/// refused.
#[test]
fn a_target_behind_the_source_only_becomes_a_standby() {
    let primary = Arc::new(MemBackend::default());
    initdb(primary.clone(), Arc::new(FixedFence(FENCE)), cfg()).unwrap();
    let e = start(&primary, 16);
    e.create_relation(HEAP).unwrap();
    insert(&e, HEAP, 0..50);
    e.shutdown().unwrap();
    drop(e);
    let behind = Arc::new(primary.duplicate());
    let e = start(&primary, 16);
    insert(&e, HEAP, 50..100);
    e.shutdown().unwrap();
    drop(e);

    let mut src = LocalSource::open(behind.clone(), cfg()).unwrap();
    assert!(matches!(
        rewind(primary.clone(), &mut src, cfg(), &Options::default()),
        Err(RewindError::SourceBehind { .. })
    ));

    let mut src = LocalSource::open(primary.clone(), cfg()).unwrap();
    let r = rewind(behind.clone(), &mut src, cfg(), &Options::default()).unwrap();
    assert!(!r.rewound);
    assert_eq!(r.fork, Lsn(u64::MAX));
    assert!(r.target_end < r.source_end);
    let data = ControlFile::read(behind.as_ref()).unwrap();
    assert_eq!(
        data.recovery.map(|r| r.target),
        Some(RecoveryTarget::Standby)
    );
}

/// A running (or crashed) source directory is refused.
#[test]
fn a_source_directory_must_be_shut_down() {
    let mem = Arc::new(MemBackend::default());
    initdb(mem.clone(), Arc::new(FixedFence(FENCE)), cfg()).unwrap();
    let e = start(&mem, 16);
    assert!(matches!(
        LocalSource::open(mem.clone(), cfg()),
        Err(RewindError::SourceNotShutDown)
    ));
    e.shutdown().unwrap();
    LocalSource::open(mem, cfg()).unwrap();
}

#[test]
fn divergence_of_histories() {
    let h = |current: u32, text: &str| TimelineHistory::parse(current, text).unwrap();
    let one = TimelineHistory::root(1);
    let two = h(2, "1\t0/5000\tx\n");
    let three = h(3, "1\t0/5000\tx\n2\t0/9000\ty\n");
    let other_three = h(3, "1\t0/6000\tx\n");
    assert_eq!(divergence(&one, &two), Some((1, Lsn(0x5000))));
    assert_eq!(divergence(&two, &one), Some((1, Lsn(0x5000))));
    assert_eq!(divergence(&two, &three), Some((2, Lsn(0x9000))));
    assert_eq!(divergence(&one, &one), Some((1, Lsn(u64::MAX))));
    // Two timelines 2 that began at different points are not the same.
    assert_eq!(divergence(&three, &other_three), Some((1, Lsn(0x5000))));
    assert_eq!(
        divergence(&h(2, "1\t0/6000\tx\n"), &two),
        Some((1, Lsn(0x5000)))
    );
    assert_eq!(
        divergence(&TimelineHistory::root(4), &TimelineHistory::root(5)),
        None
    );
}

#[test]
fn page_runs() {
    let set: BTreeSet<u64> = [0, 1, 2, 5, 7, 8].into_iter().collect();
    assert_eq!(coalesce(&set), [(0, 3), (5, 1), (7, 2)]);
    let long: BTreeSet<u64> = (0..CHUNK_PAGES as u64 + 3).collect();
    assert_eq!(
        coalesce(&long),
        [(0, CHUNK_PAGES as u64), (CHUNK_PAGES as u64, 3)]
    );
}

const SECRET: &[u8] = b"0123456789abcdef";

/// The replication port of a running engine.
fn serve(e: &Arc<Engine>) -> crate::replication::sender::WalSenders {
    crate::replication::sender::WalSenders::start(
        e,
        crate::replication::sender::SenderConfig {
            addrs: vec!["127.0.0.1:0".parse().unwrap()],
            secret: SECRET.to_vec(),
            max_senders: 2,
            allowed: Vec::new(),
            timeout: std::time::Duration::from_secs(10),
            keepalive: std::time::Duration::from_millis(100),
        },
    )
    .unwrap()
}

/// A running new primary is read over its replication port: pages still
/// only in its buffer pool come from its WAL, and what it writes after
/// the copy is not part of the rewound node.
#[test]
fn a_running_new_primary_is_the_source_over_its_replication_port() {
    let cfg = seg_cfg(BIG_SEG);
    let (old, new, fork) = diverged(true, cfg);
    let n = Arc::new(start_cfg(&new, 16, cfg));
    insert(&n, HEAP, 3000..3100);
    n.wal().flush_all();
    let ws = serve(&n);
    let addr = ws.local_addrs()[0].to_string();
    assert!(matches!(
        RemoteSource::connect(&addr, b"not-the-shared-secret".to_vec(), "old", cfg),
        Err(RewindError::Remote { .. })
    ));
    assert!(matches!(
        RemoteSource::connect(&addr, SECRET.to_vec(), "old", seg_cfg(SEG)),
        Err(RewindError::SegmentSize { .. })
    ));

    let want: Vec<Vec<i64>> = [HEAP, BOTH, NEW_ONLY].map(|r| ids(&n, r)).into();
    let mut src = RemoteSource::connect(&addr, SECRET.to_vec(), "old", cfg).unwrap();
    let r = rewind(old.clone(), &mut src, cfg, &Options::default()).unwrap();
    assert!(r.rewound);
    assert_eq!((r.common_timeline, r.fork, r.source_timeline), (1, fork, 2));
    assert_eq!((r.files_removed, r.files_copied), (1, 2), "{r:?}");
    insert(&n, HEAP, 4000..4010);
    n.wal().flush_all();
    drop(src);
    ws.stop();
    n.shutdown().unwrap();
    drop(n);

    let o = finish(&old, cfg);
    for (rel, want) in [HEAP, BOTH, NEW_ONLY].into_iter().zip(want) {
        assert_eq!(ids(&o, rel), want, "relation {}", rel.0);
    }
    assert!(ids(&o, HEAP).contains(&3099) && !ids(&o, HEAP).contains(&4000));
    assert!(old.file_len(FileKey::Relation(OLD_ONLY)).is_err());
    o.shutdown().unwrap();
}

/// A running source whose checkpoint removed the WAL segment of the fork
/// point is refused before anything is copied.
#[test]
fn a_source_without_the_fork_segment_is_refused() {
    let (old, new, _) = diverged(true, cfg());
    let n = Arc::new(start(&new, 16));
    insert(&n, HEAP, 3000..3400);
    n.checkpoint().unwrap();
    let ws = serve(&n);
    let addr = ws.local_addrs()[0].to_string();
    let control = ControlFile::read(old.as_ref()).unwrap();
    let files = old.list().unwrap();
    let mut src = RemoteSource::connect(&addr, SECRET.to_vec(), "old", cfg()).unwrap();
    match rewind(old.clone(), &mut src, cfg(), &Options::default()) {
        Err(e @ RewindError::Remote { .. }) => {
            assert!(e.to_string().contains("already been removed"), "{e}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ControlFile::read(old.as_ref()).unwrap(), control);
    assert_eq!(old.list().unwrap(), files);
    drop(src);
    ws.stop();
}
