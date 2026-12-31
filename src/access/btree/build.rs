//! Builds an index from its entries in order: leaves are filled from left to
//! right, and each finished page adds a downlink to the page above it.
//!
//! No page is searched, split or written twice, and the WAL has an image of
//! each page in place of a record for each entry (as PostgreSQL's nbtsort).
//! Nobody else sees the index before the transaction that builds it commits,
//! so nothing here needs latches in an order, and a crash leaves a file that
//! belongs to no index.

use std::sync::Arc;

use super::list::{Item, Leaf, Packer};
use super::page::{
    CHILD_LEN, Meta, Opaque, P_NONE, USABLE, build_meta, build_page, flags, internal_item,
    item_cost,
};
use super::tree::{BTree, META_BLOCK, image_block, info};
use super::{BTreeError, Result};
use crate::buffer::{BufferPool, BufferTag};
use crate::storage::backend::RelFileId;
use crate::storage::page::{BlockNumber, PAGE_SIZE};
use crate::wal::log_and_stamp;
use crate::wal::record::{Record, RmgrId};

/// How far pages are filled (PostgreSQL's fillfactor of 90): the rest is for
/// entries to come.
const FULL: usize = USABLE * 9 / 10;

/// Pages written at a time.
const BATCH: usize = 32;

/// Pages of one WAL record, pinned at the same time.
const PER_RECORD: usize = 8;

/// The page being filled at one level.
struct Level {
    blk: u32,
    prev: u32,
    items: Vec<Item>,
    /// What `items` take on the page.
    cost: usize,
}

struct Builder<'a> {
    rel: RelFileId,
    pool: &'a BufferPool,
    /// From the leaves up.
    levels: Vec<Level>,
    /// The next block to use. Blocks are appended to the file when pages are
    /// written.
    next: u32,
    done: Vec<(u32, Vec<u8>)>,
}

impl BTree {
    /// Makes the index in the empty file `rel` from the entries that `next`
    /// puts in its argument, in ascending order, until it returns false.
    pub fn build<E: From<BTreeError>>(
        rel: RelFileId,
        pool: Arc<BufferPool>,
        next: &mut dyn FnMut(&mut Vec<u8>) -> std::result::Result<bool, E>,
    ) -> std::result::Result<Self, E> {
        let tree = Self::create(rel, pool.clone())?;
        let mut b = Builder {
            rel,
            pool: &pool,
            levels: Vec::new(),
            // The leaf an empty index has is the first one here.
            next: META_BLOCK + 1,
            done: Vec::new(),
        };
        let (mut entry, mut before) = (Vec::new(), Vec::new());
        let mut packer = Packer::default();
        while next(&mut entry)? {
            if before >= entry {
                return Err(BTreeError::Corrupt("entries out of order").into());
            }
            let leaf = Leaf::of(&entry, false)?;
            if let Some(item) = packer.push(leaf.key(), leaf.first()?) {
                b.add(0, item)?;
            }
            std::mem::swap(&mut entry, &mut before);
            entry.clear();
        }
        if let Some(item) = packer.finish() {
            b.add(0, item)?;
        }
        if let Some(root) = b.finish()? {
            tree.set_root_hint(root);
        }
        Ok(tree)
    }
}

impl Builder<'_> {
    fn allocate(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// Adds `item` behind the others of `level`.
    fn add(&mut self, level: usize, item: Item) -> Result<()> {
        if level == self.levels.len() {
            let blk = self.allocate();
            self.levels.push(Level {
                blk,
                prev: P_NONE,
                items: Vec::new(),
                cost: 0,
            });
        }
        let cost = item_cost(item.0.len());
        let l = &mut self.levels[level];
        if l.items.is_empty() || l.cost + cost <= FULL {
            l.cost += cost;
            l.items.push(item);
            return Ok(());
        }

        // The page is full. The key of the first item of the next page
        // becomes its high key, for which there may be no room yet.
        let key_len = |(item, list): &Item| {
            Ok::<_, BTreeError>(if level == 0 {
                Leaf::of(item, *list)?.entry.len()
            } else {
                item.len() - CHILD_LEN
            })
        };
        let mut moved = vec![item];
        while l.cost + item_cost(key_len(&moved[moved.len() - 1])?) > USABLE {
            let last = (l.items.pop()).ok_or(BTreeError::Corrupt("page without room"))?;
            l.cost -= item_cost(last.0.len());
            moved.push(last);
        }
        moved.reverse();
        let sep = moved[0].0[..key_len(&moved[0])?].to_vec();
        if level > 0 {
            // Minus infinity, as after a split.
            moved[0].0.drain(..sep.len());
        }
        let blk = self.allocate();
        let l = &mut self.levels[level];
        let full = Level {
            blk,
            prev: l.blk,
            cost: moved.iter().map(|i| item_cost(i.0.len())).sum(),
            items: moved,
        };
        let full = std::mem::replace(l, full);
        let left = full.blk;
        self.page(level, full, Some((blk, &sep)), 0)?;
        if level + 1 == self.levels.len() {
            self.add(level + 1, (internal_item(&[], left), false))?;
        }
        self.add(level + 1, (internal_item(&sep, blk), false))
    }

    /// Finishes a page; `right`: the block to its right, and its high key.
    fn page(
        &mut self,
        level: usize,
        l: Level,
        right: Option<(u32, &[u8])>,
        root: u16,
    ) -> Result<()> {
        let op = Opaque {
            prev: l.prev,
            next: right.map_or(P_NONE, |r| r.0),
            level: level as u32,
            flags: root | if level == 0 { flags::LEAF } else { 0 },
        };
        let mut page = vec![0; PAGE_SIZE];
        let items: Vec<_> = l.items.iter().map(|(i, list)| (&i[..], *list)).collect();
        build_page(&mut page, op, right.map(|r| r.1), &items)?;
        self.done.push((l.blk, page));
        if self.done.len() >= BATCH {
            self.write()?;
        }
        Ok(())
    }

    /// Writes the last page of each level and returns the block of the root;
    /// `None` without any entry.
    fn finish(mut self) -> Result<Option<u32>> {
        let levels = std::mem::take(&mut self.levels);
        let Some(top) = levels.len().checked_sub(1) else {
            return Ok(None);
        };
        let root = levels[top].blk;
        for (level, l) in levels.into_iter().enumerate() {
            let flag = if level == top { flags::ROOT } else { 0 };
            self.page(level, l, None, flag)?;
        }
        self.write()?;
        let mut meta = vec![0; PAGE_SIZE];
        let level = top as u32;
        build_meta(&mut meta, &Meta { root, level })?;
        self.done.push((META_BLOCK, meta));
        self.write()?;
        Ok(Some(root))
    }

    /// Writes the pages done to the buffers and the WAL.
    fn write(&mut self) -> Result<()> {
        let mut end = self.pool.nblocks(self.rel)?;
        while end < self.next {
            end += self.pool.extend_by(self.rel, self.next - end)?.1;
        }
        for batch in self.done.chunks(PER_RECORD) {
            let pins = (batch.iter())
                .map(|(blk, _)| {
                    let blk = BlockNumber(*blk);
                    self.pool.fetch(BufferTag { rel: self.rel, blk })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut pages: Vec<_> = pins.iter().map(|p| p.write()).collect();
            let mut rec = Record::new(RmgrId::Btree, info::BUILD);
            for (page, (blk, image)) in pages.iter_mut().zip(batch) {
                page.copy_from_slice(image);
                page.mark_dirty();
                rec.blocks.push(image_block(self.rel, *blk, image));
            }
            let mut pages: Vec<&mut [u8]> = pages.iter_mut().map(|p| &mut p[..]).collect();
            log_and_stamp(self.pool.wal(), rec, &mut pages);
        }
        self.done.clear();
        Ok(())
    }
}
