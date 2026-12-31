//! Integration tests for `LocalDirBackend` (real O_DIRECT I/O).
//!
//! Uses Cargo's target tmpdir rather than /tmp, which may be tmpfs
//! (no O_DIRECT support on EL9 kernels).

use tidemark::storage::backend::{FenceToken, FileKey, RelFileId, StorageBackend};
use tidemark::storage::local::LocalDirBackend;
use tidemark::storage::{AlignedBuf, IO_ALIGN, StorageError};

const FENCE: FenceToken = FenceToken::new(1);
const REL: FileKey = FileKey::Relation(RelFileId(16384));

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn filled(len: usize, byte: u8) -> AlignedBuf {
    let mut b = AlignedBuf::new(len).unwrap();
    b.fill(byte);
    b
}

#[test]
fn write_read_roundtrip() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(REL, FENCE).unwrap();
    assert_eq!(be.file_len(REL).unwrap(), 0);

    be.write_at(REL, 0, &filled(IO_ALIGN, 0xAA), FENCE).unwrap();
    be.write_at(REL, 2 * IO_ALIGN as u64, &filled(IO_ALIGN, 0xBB), FENCE)
        .unwrap();
    be.sync(REL).unwrap();
    assert_eq!(be.file_len(REL).unwrap(), 3 * IO_ALIGN as u64);

    let mut buf = AlignedBuf::new(3 * IO_ALIGN).unwrap();
    be.read_at(REL, 0, &mut buf).unwrap();
    assert!(buf[..IO_ALIGN].iter().all(|&b| b == 0xAA));
    assert!(buf[IO_ALIGN..2 * IO_ALIGN].iter().all(|&b| b == 0)); // hole
    assert!(buf[2 * IO_ALIGN..].iter().all(|&b| b == 0xBB));
}

#[test]
fn data_survives_reopen() {
    let dir = tempdir();
    {
        let be = LocalDirBackend::open(dir.path()).unwrap();
        be.create(REL, FENCE).unwrap();
        be.write_at(REL, 0, &filled(IO_ALIGN, 7), FENCE).unwrap();
        be.sync(REL).unwrap();
    }
    let be = LocalDirBackend::open(dir.path()).unwrap();
    let mut buf = AlignedBuf::new(IO_ALIGN).unwrap();
    be.read_at(REL, 0, &mut buf).unwrap();
    assert!(buf.iter().all(|&b| b == 7));
    assert!(dir.path().join("rel/16384").is_file());
}

#[test]
fn rejects_misaligned_io() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(REL, FENCE).unwrap();
    let mut buf = AlignedBuf::new(2 * IO_ALIGN).unwrap();
    assert!(matches!(
        be.write_at(REL, 100, &buf[..IO_ALIGN], FENCE),
        Err(StorageError::Misaligned { what: "offset", .. })
    ));
    assert!(matches!(
        be.write_at(REL, 0, &buf[..100], FENCE),
        Err(StorageError::Misaligned { what: "length", .. })
    ));
    assert!(matches!(
        be.read_at(REL, 0, &mut buf[8..8 + IO_ALIGN]),
        Err(StorageError::Misaligned {
            what: "buffer address",
            ..
        })
    ));
    assert!(matches!(
        be.truncate(REL, 100, FENCE),
        Err(StorageError::Misaligned { .. })
    ));
}

#[test]
fn read_past_eof_is_short_read() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(REL, FENCE).unwrap();
    be.write_at(REL, 0, &filled(IO_ALIGN, 1), FENCE).unwrap();
    let mut buf = AlignedBuf::new(2 * IO_ALIGN).unwrap();
    assert!(matches!(
        be.read_at(REL, 0, &mut buf),
        Err(StorageError::ShortRead { offset: 0, .. })
    ));
}

#[test]
fn truncate_and_remove() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(REL, FENCE).unwrap();
    be.write_at(REL, 0, &filled(4 * IO_ALIGN, 1), FENCE)
        .unwrap();
    be.truncate(REL, IO_ALIGN as u64, FENCE).unwrap();
    be.sync(REL).unwrap();
    assert_eq!(be.file_len(REL).unwrap(), IO_ALIGN as u64);

    be.remove(REL, FENCE).unwrap();
    assert!(!dir.path().join("rel/16384").exists());
    assert!(matches!(
        be.file_len(REL),
        Err(StorageError::FileIo { op: "open", .. })
    ));
}

#[test]
fn create_existing_fails() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(REL, FENCE).unwrap();
    assert!(matches!(
        be.create(REL, FENCE),
        Err(StorageError::FileIo { op: "create", .. })
    ));
}

#[test]
fn open_requires_directory() {
    let dir = tempdir();
    assert!(LocalDirBackend::open(dir.path().join("missing")).is_err());
    let file = dir.path().join("plain");
    std::fs::write(&file, b"x").unwrap();
    assert!(LocalDirBackend::open(&file).is_err());
}

#[test]
fn list_returns_known_files_only() {
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    let wal = FileKey::Wal {
        timeline: 3,
        segno: 0x2A,
    };
    be.create(REL, FENCE).unwrap();
    be.create(wal, FENCE).unwrap();
    be.create(FileKey::Control, FENCE).unwrap();
    std::fs::write(dir.path().join("rel").join("16384.tmp"), b"x").unwrap();
    std::fs::write(dir.path().join("wal").join("junk"), b"x").unwrap();
    std::fs::write(dir.path().join("tidemark.conf"), b"").unwrap();
    assert_eq!(be.list().unwrap(), vec![REL, wal, FileKey::Control]);
    be.remove(REL, FENCE).unwrap();
    assert_eq!(be.list().unwrap(), vec![wal, FileKey::Control]);
}

/// Relations that grow a page at a time get their space in larger pieces;
/// nothing but the allocation tells.
#[test]
fn growing_relations_reserve_space_behind_their_end() {
    use std::os::unix::fs::MetadataExt;
    const PAGE: usize = 8192;
    let dir = tempdir();
    let allocated = |rel: u32| {
        let m = std::fs::metadata(dir.path().join(format!("rel/{rel}"))).unwrap();
        (m.len(), m.blocks() * 512)
    };
    let key = |rel| FileKey::Relation(RelFileId(rel));
    let be = LocalDirBackend::open(dir.path()).unwrap();
    be.create(key(1), FENCE).unwrap();
    be.create(key(2), FENCE).unwrap();
    be.create(key(3), FENCE).unwrap();
    let grow = |be: &LocalDirBackend, rel, pages: std::ops::Range<usize>| {
        for p in pages {
            let page = filled(PAGE, p as u8);
            be.write_at(key(rel), (p * PAGE) as u64, &page, FENCE)
                .unwrap();
        }
    };
    for p in 0..100 {
        grow(&be, 1, p..p + 1);
        grow(&be, 2, p..p + 1);
    }
    grow(&be, 3, 0..4);
    for rel in [1, 2] {
        let (len, space) = allocated(rel);
        assert_eq!(len, 100 * PAGE as u64);
        assert!(space > len, "nothing reserved: {space} bytes for {len}");
        assert!(space <= 3 * len, "{space} bytes for {len}");
    }
    // A small file takes what it needs.
    assert_eq!(allocated(3), (4 * PAGE as u64, 4 * PAGE as u64));

    // The reserved space is not part of the file.
    let mut buf = filled(PAGE, 0);
    assert!(matches!(
        be.read_at(key(1), 100 * PAGE as u64, &mut buf),
        Err(StorageError::ShortRead { .. })
    ));
    // Cut, then grown again, also by another process's backend.
    be.truncate(key(1), 50 * PAGE as u64, FENCE).unwrap();
    grow(&be, 1, 50..60);
    be.sync(key(1)).unwrap();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    grow(&be, 1, 60..100);
    assert_eq!(be.file_len(key(1)).unwrap(), 100 * PAGE as u64);
    for p in 0..100 {
        be.read_at(key(1), (p * PAGE) as u64, &mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == p as u8), "page {p}");
    }
}

/// Extending takes the space at once and the new part reads as zeros, also
/// where the file had other bytes before it was cut.
#[test]
fn extending_a_file_adds_zeros_that_have_space() {
    use std::os::unix::fs::MetadataExt;
    const PAGE: usize = 8192;
    let dir = tempdir();
    let be = LocalDirBackend::open(dir.path()).unwrap();
    let key = FileKey::Relation(RelFileId(1));
    be.create(key, FENCE).unwrap();
    let at = |p: usize| (p * PAGE) as u64;
    for p in 0..40 {
        be.extend(key, at(p), PAGE, FENCE).unwrap();
        assert_eq!(be.file_len(key).unwrap(), at(p + 1));
        be.write_at(key, at(p), &filled(PAGE, 7), FENCE).unwrap();
    }
    be.truncate(key, at(20), FENCE).unwrap();
    be.extend(key, at(20), 30 * PAGE, FENCE).unwrap();
    be.sync(key).unwrap();

    let be = LocalDirBackend::open(dir.path()).unwrap();
    assert_eq!(be.file_len(key).unwrap(), at(50));
    let m = std::fs::metadata(dir.path().join("rel/1")).unwrap();
    assert!(m.blocks() * 512 >= at(50), "{} blocks", m.blocks());
    let mut buf = filled(PAGE, 1);
    for p in 0..50 {
        be.read_at(key, at(p), &mut buf).unwrap();
        let byte = if p < 20 { 7 } else { 0 };
        assert!(buf.iter().all(|&b| b == byte), "page {p}");
    }
    assert!(matches!(
        be.extend(key, at(50) + 1, PAGE, FENCE),
        Err(StorageError::Misaligned { .. })
    ));
}
