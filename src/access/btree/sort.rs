//! Puts the entries of an index to be built in order, on disk once they
//! take more than a given memory.
//!
//! Entries are sorted in memory as bytes in one buffer. Each time it is full
//! its entries are written to a temporary file as a sorted run, and the runs
//! are merged at the end, all at once: a run is as large as the memory, so
//! that there are few.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;

use super::tree::entry_key_into;
use super::{BTreeError, Result};
use crate::access::tuple::Tid;
use crate::storage::temp::unnamed_file;

/// What sorting may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSpace {
    /// Bytes of memory.
    pub memory: usize,
    /// Where the temporary file is made.
    pub directory: PathBuf,
    /// Bytes on disk at which it fails (`None`: no limit).
    pub limit: Option<u64>,
}

impl Default for SortSpace {
    fn default() -> Self {
        Self {
            // PostgreSQL's maintenance_work_mem.
            memory: 64 << 20,
            directory: std::env::temp_dir(),
            limit: None,
        }
    }
}

/// How much of a run is read or written at a time.
const CHUNK: usize = 256 << 10;

/// An entry in the buffer.
#[derive(Debug, Clone, Copy)]
struct Item {
    /// Its first bytes, which mostly tell its place.
    prefix: u64,
    at: usize,
    len: u16,
    counts: bool,
}

fn prefix(entry: &[u8]) -> u64 {
    match entry.first_chunk() {
        Some(b) => u64::from_be_bytes(*b),
        None => {
            let mut b = [0; 8];
            b[..entry.len()].copy_from_slice(entry);
            u64::from_be_bytes(b)
        }
    }
}

/// Collects entries in any order.
#[derive(Debug)]
pub struct EntrySorter {
    space: SortSpace,
    bytes: Vec<u8>,
    items: Vec<Item>,
    disk: Option<Disk>,
}

/// The runs written so far.
#[derive(Debug)]
struct Disk {
    file: File,
    end: u64,
    /// Where each begins and ends.
    runs: Vec<(u64, u64)>,
}

impl EntrySorter {
    pub fn new(space: SortSpace) -> Self {
        Self {
            space,
            bytes: Vec::new(),
            items: Vec::new(),
            disk: None,
        }
    }

    /// Adds `key || tid`. The same entry may be added again; it `counts` if
    /// it does so once (see [`Sorted::next`]).
    pub fn add(&mut self, key: &[u8], tid: Tid, counts: bool) -> Result<()> {
        let at = self.bytes.len();
        entry_key_into(key, tid, &mut self.bytes)?;
        let entry = &self.bytes[at..];
        self.items.push(Item {
            prefix: prefix(entry),
            at,
            // No longer than an item of a page.
            len: entry.len() as u16,
            counts,
        });
        if self.bytes.len() + self.items.len() * size_of::<Item>() >= self.space.memory {
            self.write_run()?;
        }
        Ok(())
    }

    fn sort(&mut self) {
        let bytes = &self.bytes;
        let entry = |i: &Item| &bytes[i.at..i.at + usize::from(i.len)];
        self.items.sort_unstable_by(|a, b| {
            (a.prefix.cmp(&b.prefix)).then_with(|| entry(a).cmp(entry(b)))
        });
    }

    fn write_run(&mut self) -> Result<()> {
        self.sort();
        if self.disk.is_none() {
            self.disk = Some(Disk {
                file: unnamed_file(&self.space.directory).map_err(BTreeError::SortFile)?,
                end: 0,
                runs: Vec::new(),
            });
        }
        let Some(disk) = &mut self.disk else {
            return Ok(());
        };
        let start = disk.end;
        let mut out = Vec::with_capacity(CHUNK + usize::from(u16::MAX));
        for (n, i) in self.items.iter().enumerate() {
            out.extend_from_slice(&i.len.to_le_bytes());
            out.push(u8::from(i.counts));
            out.extend_from_slice(&self.bytes[i.at..i.at + usize::from(i.len)]);
            if out.len() >= CHUNK || n + 1 == self.items.len() {
                let end = disk.end + out.len() as u64;
                if let Some(limit) = self.space.limit.filter(|&l| end > l) {
                    return Err(BTreeError::SortLimit { limit });
                }
                (disk.file.write_all_at(&out, disk.end)).map_err(BTreeError::SortFile)?;
                disk.end = end;
                out.clear();
            }
        }
        disk.runs.push((start, disk.end));
        self.bytes.clear();
        self.items.clear();
        Ok(())
    }

    /// All entries in order.
    pub fn finish(mut self) -> Result<Sorted> {
        if self.disk.is_some() && !self.items.is_empty() {
            self.write_run()?;
        }
        let Some(disk) = self.disk.take() else {
            self.sort();
            return Ok(Sorted {
                from: Source::Memory {
                    bytes: self.bytes,
                    items: self.items.into_iter(),
                },
                ahead: None,
            });
        };
        drop((self.bytes, self.items));
        let file = Arc::new(disk.file);
        let mut runs = Vec::with_capacity(disk.runs.len());
        let mut heads = BinaryHeap::with_capacity(disk.runs.len());
        for (at, end) in disk.runs {
            let mut run = Run {
                file: file.clone(),
                at,
                end,
                buffer: Vec::new(),
                pos: 0,
            };
            let mut entry = Vec::new();
            if let Some(counts) = run.next(&mut entry)? {
                let run = runs.len();
                heads.push(Reverse(Head { entry, run, counts }));
            }
            runs.push(run);
        }
        Ok(Sorted {
            from: Source::Disk { runs, heads },
            ahead: None,
        })
    }
}

/// A run being read.
#[derive(Debug)]
struct Run {
    file: Arc<File>,
    at: u64,
    end: u64,
    buffer: Vec<u8>,
    pos: usize,
}

impl Run {
    /// Makes sure that `n` bytes are in the buffer.
    fn fill(&mut self, n: usize) -> Result<()> {
        if self.buffer.len() - self.pos >= n {
            return Ok(());
        }
        self.buffer.drain(..self.pos);
        self.pos = 0;
        let have = self.buffer.len();
        let more = (self.end - self.at).min(CHUNK as u64) as usize;
        self.buffer.resize(have + more, 0);
        (self.file.read_exact_at(&mut self.buffer[have..], self.at))
            .map_err(BTreeError::SortFile)?;
        self.at += more as u64;
        match self.buffer.len() >= n {
            true => Ok(()),
            false => Err(BTreeError::SortFile(io::ErrorKind::UnexpectedEof.into())),
        }
    }

    /// Reads the next entry into `entry`: whether it counts, `None` at the
    /// end.
    fn next(&mut self, entry: &mut Vec<u8>) -> Result<Option<bool>> {
        if self.pos == self.buffer.len() && self.at == self.end {
            return Ok(None);
        }
        self.fill(3)?;
        let head = &self.buffer[self.pos..self.pos + 3];
        let len = usize::from(u16::from_le_bytes([head[0], head[1]]));
        let counts = head[2] != 0;
        self.fill(3 + len)?;
        let from = self.pos + 3;
        entry.clear();
        entry.extend_from_slice(&self.buffer[from..from + len]);
        self.pos = from + len;
        Ok(Some(counts))
    }
}

/// The first entry left of a run.
#[derive(Debug, PartialEq, Eq)]
struct Head {
    entry: Vec<u8>,
    run: usize,
    counts: bool,
}

impl Ord for Head {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.entry.cmp(&other.entry)).then(self.run.cmp(&other.run))
    }
}

impl PartialOrd for Head {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug)]
enum Source {
    Memory {
        bytes: Vec<u8>,
        items: std::vec::IntoIter<Item>,
    },
    Disk {
        runs: Vec<Run>,
        heads: BinaryHeap<Reverse<Head>>,
    },
}

impl Source {
    /// The next entry, in place of what `entry` held.
    fn next(&mut self, entry: &mut Vec<u8>) -> Result<Option<bool>> {
        match self {
            Source::Memory { bytes, items } => Ok(items.next().map(|i| {
                entry.clear();
                entry.extend_from_slice(&bytes[i.at..i.at + usize::from(i.len)]);
                i.counts
            })),
            Source::Disk { runs, heads } => {
                let Some(mut head) = heads.peek_mut() else {
                    return Ok(None);
                };
                let h = &mut head.0;
                std::mem::swap(entry, &mut h.entry);
                let counts = h.counts;
                match runs[h.run].next(&mut h.entry)? {
                    Some(c) => h.counts = c,
                    None => drop(std::collections::binary_heap::PeekMut::pop(head)),
                }
                Ok(Some(counts))
            }
        }
    }
}

/// Entries in order, each once.
#[derive(Debug)]
pub struct Sorted {
    from: Source,
    /// The entry behind the last one returned.
    ahead: Option<(Vec<u8>, bool)>,
}

impl Sorted {
    /// Puts the next entry in place of what `entry` held and tells whether
    /// it counts, i.e. was added so at least once; `None` at the end.
    pub fn next(&mut self, entry: &mut Vec<u8>) -> Result<Option<bool>> {
        let (mut ahead, mut counts) = match self.ahead.take() {
            Some((mut e, c)) => {
                std::mem::swap(entry, &mut e);
                (e, c)
            }
            None => match self.from.next(entry)? {
                Some(c) => (Vec::new(), c),
                None => return Ok(None),
            },
        };
        while let Some(c) = self.from.next(&mut ahead)? {
            if ahead != *entry {
                self.ahead = Some((ahead, c));
                break;
            }
            counts |= c;
        }
        Ok(Some(counts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::page::BlockNumber;
    use crate::storage::slotted::SlotId;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    fn sorted(space: SortSpace, added: &[(Vec<u8>, u16, bool)]) -> Result<Vec<(Vec<u8>, bool)>> {
        let mut s = EntrySorter::new(space);
        for (key, slot, counts) in added {
            let tid = Tid {
                blk: BlockNumber(0),
                slot: SlotId(*slot),
            };
            s.add(key, tid, *counts)?;
        }
        let mut s = s.finish()?;
        let (mut out, mut entry) = (Vec::new(), Vec::new());
        while let Some(counts) = s.next(&mut entry)? {
            out.push((entry.clone(), counts));
        }
        Ok(out)
    }

    proptest! {
        #[test]
        fn entries_come_out_in_order_and_once(
            added in prop::collection::vec(
                (prop::collection::vec(0u8..3, 0..12), 0u16..3, any::<bool>()),
                0..200,
            ),
            memory in prop_oneof![Just(1usize), 100usize..3000, Just(1 << 20)],
        ) {
            let mut want: BTreeMap<Vec<u8>, bool> = BTreeMap::new();
            for (key, slot, counts) in &added {
                let mut e = key.clone();
                e.extend_from_slice(&[0, 0, 0, 0]);
                e.extend_from_slice(&slot.to_be_bytes());
                *want.entry(e).or_default() |= counts;
            }
            let space = SortSpace { memory, ..SortSpace::default() };
            prop_assert_eq!(sorted(space, &added).unwrap(), Vec::from_iter(want));
        }
    }

    #[test]
    fn runs_longer_than_a_chunk() {
        let added: Vec<_> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(7919).to_be_bytes().repeat(20), 1, true))
            .collect();
        let space = SortSpace {
            memory: 1 << 20,
            ..SortSpace::default()
        };
        let out = sorted(space.clone(), &added).unwrap();
        assert_eq!(out.len(), added.len());
        assert!(out.is_sorted());
        let space = SortSpace {
            limit: Some(1 << 20),
            ..space
        };
        assert!(matches!(
            sorted(space, &added),
            Err(BTreeError::SortLimit { .. })
        ));
    }
}
