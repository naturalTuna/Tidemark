//! What the operators with hash tables share once a table does not fit in
//! the statement's memory: rows are divided by the hash of their key into
//! parts on disk that are dealt with one after the other, each divided
//! again if it is still too large.

use super::error::Result;
use super::exec::{Row, group_key};
use super::keys::{KeySet, key_size};
use super::spill::{Account, Memory, Partitions, Tape, TapeReader};
use crate::types::Value;

/// Finds the first of equal rows.
///
/// While the keys seen fit in memory it answers at once. From then on a row
/// with an unknown key is put aside ([`Seen::Later`]), and
/// [`Dedup::next_deferred`] returns the first ones among those after the
/// last row was offered.
pub(super) struct Dedup {
    /// Rows are compared by this many first columns.
    width: usize,
    memory: Memory,
    keys: KeySet,
    account: Account,
    aside: Option<Partitions>,
    level: u32,
    parts: Vec<(Tape, u32)>,
    reader: Option<TapeReader>,
    key: Vec<u8>,
}

impl Dedup {
    pub fn new(memory: &Memory, width: usize) -> Self {
        Self {
            width,
            memory: memory.clone(),
            keys: KeySet::default(),
            account: memory.account(),
            aside: None,
            level: 0,
            parts: Vec::new(),
            reader: None,
            key: Vec::new(),
        }
    }

    /// Whether `row` is the first of its kind. Not if it was put aside.
    pub fn offer(&mut self, row: &[Value]) -> Result<bool> {
        self.key.clear();
        group_key(&row[..self.width], &mut self.key);
        if let Some(aside) = &mut self.aside {
            if self.keys.get(&self.key).is_none() {
                aside.push(&self.key, row)?;
            }
            return Ok(false);
        }
        let new = self.keys.insert(&self.key).1;
        if new {
            self.account.grow(key_size(self.key.len()))?;
            if self.account.full() {
                self.aside = Some(Partitions::new(&self.memory, self.level));
            }
        }
        Ok(new)
    }

    /// The next row that was put aside and is the first of its kind; false
    /// if there is none left.
    pub fn next_deferred(&mut self, row: &mut Row) -> Result<bool> {
        loop {
            while let Some(r) = &mut self.reader {
                if !r.next_into(row)? {
                    self.reader = None;
                } else if self.offer(row)? {
                    return Ok(true);
                }
            }
            if let Some(aside) = self.aside.take() {
                self.parts.extend(aside.into_parts());
            }
            let Some((part, level)) = self.parts.pop() else {
                return Ok(false);
            };
            self.keys = KeySet::default();
            self.account.clear();
            self.level = level;
            self.reader = Some(part.into_reader());
        }
    }
}
