//! WAL volume by record type (PostgreSQL's `pg_waldump --stats=record`),
//! for comparing how much WAL a workload writes and where it goes.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::Result;
use super::log::{WalReader, xlog_info};
use super::record::{RmgrId, image_stored_len};
use super::recovery::smgr_info;
use crate::access::btree::info as btree_info;
use crate::access::heap::info as heap_info;
use crate::access::sequence::info as sequence_info;
use crate::storage::page::Lsn;
use crate::txn::clog::xact_info;

/// Totals of one record type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TypeStats {
    pub records: u64,
    /// Whole records, page images included.
    pub bytes: u64,
    /// Full page images and the bytes they take (without the hole).
    pub images: u64,
    pub image_bytes: u64,
}

/// What [`collect`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalStats {
    pub start: Lsn,
    /// Where reading stopped: `end`, or the end of valid WAL.
    pub end: Lsn,
    /// By `(rmgr, info)`.
    pub types: BTreeMap<(u8, u8), TypeStats>,
}

impl WalStats {
    /// All types together.
    pub fn total(&self) -> TypeStats {
        self.types
            .values()
            .fold(TypeStats::default(), |a, t| TypeStats {
                records: a.records + t.records,
                bytes: a.bytes + t.bytes,
                images: a.images + t.images,
                image_bytes: a.image_bytes + t.image_bytes,
            })
    }

    /// A table like `pg_waldump --stats=record`: one row per type, largest
    /// first, then the total.
    pub fn report(&self) -> String {
        let total = self.total();
        let pct = |n: u64, of: u64| {
            if of == 0 {
                0.0
            } else {
                n as f64 * 100.0 / of as f64
            }
        };
        let mut rows: Vec<_> = self.types.iter().collect();
        rows.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then(a.0.cmp(b.0)));
        let mut out = format!("WAL from {} to {}\n", self.start, self.end);
        let _ = writeln!(
            out,
            "{:<24} {:>10} {:>7} {:>13} {:>7} {:>8} {:>13} {:>7} {:>9}",
            "Type", "N", "(%)", "Bytes", "(%)", "FPIs", "FPI bytes", "(%)", "Avg rec"
        );
        let mut line = |name: &str, t: &TypeStats| {
            let _ = writeln!(
                out,
                "{:<24} {:>10} {:>6.2}% {:>13} {:>6.2}% {:>8} {:>13} {:>6.2}% {:>9}",
                name,
                t.records,
                pct(t.records, total.records),
                t.bytes,
                pct(t.bytes, total.bytes),
                t.images,
                t.image_bytes,
                pct(t.image_bytes, total.bytes),
                t.bytes.checked_div(t.records).unwrap_or(0),
            );
        };
        for ((rmgr, info), t) in rows {
            line(&type_name(*rmgr, *info), t);
        }
        line("Total", &total);
        out
    }
}

/// Reads records from `reader` until `end` (or the end of valid WAL) and
/// counts them by type.
pub fn collect(reader: &mut WalReader, start: Lsn, end: Option<Lsn>) -> Result<WalStats> {
    let mut types: BTreeMap<(u8, u8), TypeStats> = BTreeMap::new();
    let mut at = start;
    while let Some((s, e, d)) = reader.next_record()? {
        if end.is_some_and(|end| s >= end) {
            break;
        }
        at = e;
        let r = &d.record;
        let t = types.entry((r.rmgr as u8, r.info)).or_default();
        t.records += 1;
        t.bytes += e.0 - s.0;
        for img in r.blocks.iter().filter_map(|b| b.image.as_deref()) {
            t.images += 1;
            t.image_bytes += image_stored_len(img) as u64;
        }
    }
    Ok(WalStats {
        start,
        end: at,
        types,
    })
}

/// `Rmgr/OPERATION`, as the code names it.
pub fn type_name(rmgr: u8, info: u8) -> String {
    let (r, op) = match rmgr {
        x if x == RmgrId::Xlog as u8 => (
            "Xlog",
            match info {
                xlog_info::CHECKPOINT => "CHECKPOINT",
                xlog_info::FPI_FOR_HINT => "FPI_FOR_HINT",
                xlog_info::NEXTOID => "NEXTOID",
                xlog_info::SWITCH => "SWITCH",
                xlog_info::EPOCH => "EPOCH",
                xlog_info::END_OF_RECOVERY => "END_OF_RECOVERY",
                _ => "",
            },
        ),
        x if x == RmgrId::Smgr as u8 => (
            "Smgr",
            match info {
                smgr_info::CREATE => "CREATE",
                _ => "",
            },
        ),
        x if x == RmgrId::Heap as u8 => (
            "Heap",
            match info {
                heap_info::INSERT => "INSERT",
                heap_info::DELETE => "DELETE",
                heap_info::UPDATE => "UPDATE",
                heap_info::UPDATE_SAME => "UPDATE_SAME",
                heap_info::PRUNE => "PRUNE",
                heap_info::VACUUM => "VACUUM",
                heap_info::HOT_UPDATE => "HOT_UPDATE",
                heap_info::UNDO => "UNDO",
                _ => "",
            },
        ),
        x if x == RmgrId::Btree as u8 => (
            "Btree",
            match info {
                btree_info::INSERT => "INSERT",
                btree_info::DELETE => "DELETE",
                btree_info::SPLIT => "SPLIT",
                btree_info::NEWROOT => "NEWROOT",
                btree_info::CREATE => "CREATE",
                btree_info::BULK_DELETE => "BULK_DELETE",
                btree_info::MARK_HALFDEAD => "MARK_HALFDEAD",
                btree_info::UNLINK => "UNLINK",
                btree_info::BUILD => "BUILD",
                btree_info::EDIT => "EDIT",
                btree_info::PACK => "PACK",
                _ => "",
            },
        ),
        x if x == RmgrId::Xact as u8 => (
            "Xact",
            match info {
                xact_info::COMMIT => "COMMIT",
                xact_info::ABORT => "ABORT",
                xact_info::ZERO_PAGE => "ZERO_PAGE",
                xact_info::RUNNING_XACTS => "RUNNING_XACTS",
                _ => "",
            },
        ),
        x if x == RmgrId::Sequence as u8 => (
            "Sequence",
            match info {
                sequence_info::SET => "SET",
                _ => "",
            },
        ),
        _ => ("?", ""),
    };
    if op.is_empty() {
        format!("{r}/{info}")
    } else {
        format!("{r}/{op}")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::storage::backend::{FenceSource, FenceToken, FixedFence, RelFileId};
    use crate::storage::mem::MemBackend;
    use crate::storage::page::{BlockNumber, PAGE_SIZE};
    use crate::wal::log::{FIRST_LSN, Wal, WalConfig};
    use crate::wal::record::{BlockRef, Record};

    #[test]
    fn records_are_counted_by_type_with_their_page_images() {
        let cfg = WalConfig {
            timeline: 1,
            segment_size: 16 * 1024,
        };
        let mem = Arc::new(MemBackend::default());
        let fence: Arc<dyn FenceSource> = Arc::new(FixedFence(FenceToken::new(5)));
        let wal = Wal::create(mem.clone(), fence, cfg).unwrap();
        let mut ins = Record::new(RmgrId::Heap, heap_info::INSERT);
        ins.main = vec![1; 50];
        let mut img = Record::new(RmgrId::Heap, heap_info::HOT_UPDATE);
        let mut b = BlockRef::new(RelFileId(9), BlockNumber(0));
        // Not a valid page header: stored whole, no hole.
        b.image = Some(vec![7; PAGE_SIZE]);
        img.blocks.push(b);
        let mut lens = Vec::new();
        for r in [&ins, &ins, &img, &ins] {
            let (s, e) = wal.insert(r).unwrap();
            lens.push(e.0 - s.0);
        }
        wal.flush_all();
        let read = |end| {
            let mut rd = WalReader::new(mem.clone(), cfg, FIRST_LSN, None).unwrap();
            collect(&mut rd, FIRST_LSN, end).unwrap()
        };
        let all = read(None);
        let i = all.types[&(RmgrId::Heap as u8, heap_info::INSERT)];
        assert_eq!((i.records, i.bytes, i.images), (3, lens[0] * 3, 0));
        let h = all.types[&(RmgrId::Heap as u8, heap_info::HOT_UPDATE)];
        assert_eq!((h.records, h.bytes), (1, lens[2]));
        assert_eq!((h.images, h.image_bytes), (1, PAGE_SIZE as u64 + 4));
        assert_eq!(all.total().bytes, lens.iter().sum::<u64>());
        assert_eq!(all.end, wal.insert_lsn());
        let report = all.report();
        assert!(report.contains("Heap/HOT_UPDATE"), "{report}");
        assert!(report.contains("Total"), "{report}");
        // Stops before the record that starts at `end`.
        let two = read(Some(Lsn(FIRST_LSN.0 + lens[0] * 2)));
        assert_eq!(two.total().records, 2);
        assert_eq!(type_name(RmgrId::Btree as u8, 99), "Btree/99");
    }
}
