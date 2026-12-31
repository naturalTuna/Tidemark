//! Lists of TIDs: the entries of one key in one item.
//!
//! ```text
//! key | first tid (6) | gaps to the next ones | length of the gaps u16
//! ```
//!
//! The front of a list is the entry of its first TID, so a list has the
//! place of that entry among the items of a leaf. A gap is the difference of
//! two [`ordinal`]s as a varint (7 bits a byte, low bits first): one byte
//! for a row of the same page, two for one of the next pages. PostgreSQL's
//! GIN packs its TIDs the same way; its B-tree keeps six bytes for each.
//!
//! What makes an item a list is its line pointer, so other entries take no
//! more room than before.

use super::key::{TID_LEN, decode_tid, encode_tid};
use super::{BTreeError, Result};
use crate::access::tuple::Tid;
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;

/// Longest list. An insert among the TIDs of a list writes all of it anew,
/// and a page cannot be split within one.
pub const MAX_LIST: usize = 1296;

/// Entries longer than this stay by themselves: a list has room for more
/// than its key.
const MAX_LISTED: usize = MAX_LIST / 2;

/// Bytes at the end of a list that tell the length of its gaps.
const TAIL: usize = 2;

/// Bits of an ordinal for the slot. A page has room for 2042 line pointers.
const SLOT_BITS: u32 = 11;

/// An item of a page, and whether it is a list.
pub type Item = (Vec<u8>, bool);

/// The place of `t` among all TIDs; `None` for a slot no page has.
fn ordinal(t: Tid) -> Option<u64> {
    (t.slot.0 < 1 << SLOT_BITS).then(|| u64::from(t.blk.0) << SLOT_BITS | u64::from(t.slot.0))
}

fn tid_of(ordinal: u64) -> Result<Tid> {
    let blk = u32::try_from(ordinal >> SLOT_BITS)
        .map_err(|_| BTreeError::Corrupt("tid list beyond the last block"))?;
    Ok(Tid {
        blk: BlockNumber(blk),
        slot: SlotId((ordinal & ((1 << SLOT_BITS) - 1)) as u16),
    })
}

fn put_gap(mut gap: u64, out: &mut Vec<u8>) {
    while gap >= 0x80 {
        out.push(gap as u8 | 0x80);
        gap >>= 7;
    }
    out.push(gap as u8);
}

fn gap_len(gap: u64) -> usize {
    (64 - gap.max(1).leading_zeros()).div_ceil(7) as usize
}

/// The TIDs of a leaf item, in order.
#[derive(Debug, Clone)]
pub struct Tids<'a> {
    first: Option<Tid>,
    at: u64,
    gaps: &'a [u8],
}

impl Tids<'_> {
    /// Goes on to the first TID after the first one whose ordinal is not
    /// below `target`, and returns the place before it; `None` if there is
    /// none.
    fn skip_to(&mut self, target: u64) -> Result<Option<Self>> {
        self.first = None;
        let gaps = self.gaps;
        let (mut at, mut i) = (self.at, 0);
        while i < gaps.len() {
            let start = i;
            let (mut gap, mut shift) = (0u64, 0);
            loop {
                let b = match gaps.get(i) {
                    Some(b) if shift <= 56 => *b,
                    _ => return Err(BTreeError::Corrupt("tid list cut off")),
                };
                i += 1;
                gap |= u64::from(b & 0x7F) << shift;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            let next = (at.checked_add(gap))
                .filter(|n| *n > at)
                .ok_or(BTreeError::Corrupt("tid list out of order"))?;
            if next >= target {
                let before = Self {
                    first: None,
                    at,
                    gaps: &gaps[start..],
                };
                (self.at, self.gaps) = (next, &gaps[i..]);
                return Ok(Some(before));
            }
            at = next;
        }
        (self.at, self.gaps) = (at, &[]);
        Ok(None)
    }
}

impl Iterator for Tids<'_> {
    type Item = Result<Tid>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(t) = self.first.take() {
            return Some(Ok(t));
        }
        if self.gaps.is_empty() {
            return None;
        }
        let (mut gap, mut shift) = (0u64, 0);
        while let Some((&b, rest)) = self.gaps.split_first() {
            self.gaps = rest;
            gap |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Some(match self.at.checked_add(gap) {
                    Some(at) if gap > 0 => {
                        self.at = at;
                        tid_of(at)
                    }
                    _ => Err(BTreeError::Corrupt("tid list out of order")),
                });
            }
            shift += 7;
            if shift > 56 {
                break;
            }
        }
        self.gaps = &[];
        Some(Err(BTreeError::Corrupt("tid list cut off")))
    }
}

/// A leaf item taken apart.
#[derive(Debug, Clone, Copy)]
pub struct Leaf<'a> {
    /// `key || first tid`.
    pub entry: &'a [u8],
    gaps: &'a [u8],
}

impl<'a> Leaf<'a> {
    pub fn of(item: &'a [u8], list: bool) -> Result<Self> {
        let leaf = if list {
            let bad = BTreeError::Corrupt("tid list without its length");
            let Some((rest, tail)) = item.split_last_chunk::<TAIL>() else {
                return Err(bad);
            };
            let cut = rest.len().checked_sub(u16::from_le_bytes(*tail).into());
            let (entry, gaps) = cut.map(|c| rest.split_at(c)).ok_or(bad)?;
            Self { entry, gaps }
        } else {
            Self {
                entry: item,
                gaps: &[],
            }
        };
        if leaf.entry.len() < TID_LEN {
            return Err(BTreeError::Corrupt("leaf entry shorter than tid"));
        }
        Ok(leaf)
    }

    pub fn key(&self) -> &'a [u8] {
        &self.entry[..self.entry.len() - TID_LEN]
    }

    pub fn is_list(&self) -> bool {
        !self.gaps.is_empty()
    }

    pub fn first(&self) -> Result<Tid> {
        Ok(decode_tid(&self.entry[self.entry.len() - TID_LEN..])?)
    }

    pub fn tids(&self) -> Result<Tids<'a>> {
        let first = self.first()?;
        let at = match ordinal(first) {
            Some(at) => at,
            None if self.gaps.is_empty() => 0,
            None => return Err(BTreeError::Corrupt("tid list out of order")),
        };
        Ok(Tids {
            first: Some(first),
            at,
            gaps: self.gaps,
        })
    }

    /// Whether `tid`, which is behind the first, is among the TIDs (true) or
    /// has some of them behind it (false); `None` if it is behind them all.
    pub fn find(&self, tid: Tid) -> Result<Option<bool>> {
        let at = ordinal(tid).ok_or(BTreeError::Corrupt("tid beyond the slots of a page"))?;
        let mut tids = self.tids()?;
        Ok(tids.skip_to(at)?.map(|_| tids.at == at))
    }

    /// Adds the TIDs whose entries are not below `from` and below `to` to
    /// `out`.
    pub fn tids_within(
        &self,
        from: Option<&[u8]>,
        to: Option<&[u8]>,
        out: &mut Vec<Tid>,
    ) -> Result<()> {
        // All entries share the key: a bound that does not go on behind it
        // has all of them on the side of the first.
        let key = self.key();
        let from = from.filter(|f| *f > self.entry);
        let from = match from.map(|f| f.strip_prefix(key)) {
            Some(None) => return Ok(()),
            f => f.flatten(),
        };
        if to.is_some_and(|t| t <= self.entry) {
            return Ok(());
        }
        let to = to.and_then(|t| t.strip_prefix(key));
        if from.is_none() && to.is_none() {
            for t in self.tids()? {
                out.push(t?);
            }
            return Ok(());
        }
        let mut b = Vec::with_capacity(TID_LEN);
        for t in self.tids()? {
            let t = t?;
            b.clear();
            encode_tid(t, &mut b);
            if to.is_some_and(|to| b.as_slice() >= to) {
                break;
            }
            if from.is_none_or(|f| b.as_slice() >= f) {
                out.push(t);
            }
        }
        Ok(())
    }
}

/// Joins entries that come in order into items: neighbours with one key
/// become lists.
#[derive(Debug, Default)]
pub struct Packer {
    /// The item so far, without its tail. Empty: none.
    buf: Vec<u8>,
    /// Length of its first entry.
    entry: usize,
    /// The ordinal of its last TID, if others can follow in a list.
    last: Option<u64>,
}

impl Packer {
    /// Adds an entry; returns the item before it once that is complete.
    pub fn push(&mut self, key: &[u8], tid: Tid) -> Option<Item> {
        let at = ordinal(tid).filter(|_| key.len() + TID_LEN <= MAX_LISTED);
        if let (Some(last), Some(at)) = (self.last, at)
            && at > last
            && self.buf.len() + gap_len(at - last) + TAIL <= MAX_LIST
            && self.buf[..self.entry - TID_LEN] == *key
        {
            put_gap(at - last, &mut self.buf);
            self.last = Some(at);
            return None;
        }
        let done = self.finish();
        self.buf.reserve_exact(key.len() + TID_LEN);
        self.buf.extend_from_slice(key);
        encode_tid(tid, &mut self.buf);
        self.entry = self.buf.len();
        self.last = at;
        done
    }

    /// The item not returned yet.
    pub fn finish(&mut self) -> Option<Item> {
        self.last = None;
        if self.buf.is_empty() {
            return None;
        }
        let mut item = std::mem::take(&mut self.buf);
        let gaps = item.len() - self.entry;
        if gaps > 0 {
            // No longer than a list.
            item.extend_from_slice(&(gaps as u16).to_le_bytes());
        }
        Some((item, gaps > 0))
    }
}

/// The items for `tids`, which are in order, of `key`.
pub fn pack(key: &[u8], tids: &[Tid]) -> Vec<Item> {
    let mut p = Packer::default();
    let mut out: Vec<_> = tids.iter().filter_map(|&t| p.push(key, t)).collect();
    out.extend(p.finish());
    out
}

/// The list `leaf` with `tid`, which lies among its TIDs: one list, or two
/// if one would be too long.
pub fn with_tid(leaf: Leaf<'_>, tid: Tid) -> Result<Vec<Item>> {
    let at = ordinal(tid).ok_or(BTreeError::Corrupt("tid beyond the slots of a page"))?;
    // Only the gap that `tid` lies in changes: it becomes two.
    let mut rest = leaf.tids()?;
    if at > rest.at
        && let Some(before) = rest.skip_to(at)?
        && rest.at > at
    {
        let same = leaf.gaps.len() - before.gaps.len();
        let mut item = Vec::with_capacity(leaf.entry.len() + leaf.gaps.len() + 8);
        item.extend_from_slice(leaf.entry);
        item.extend_from_slice(&leaf.gaps[..same]);
        put_gap(at - before.at, &mut item);
        put_gap(rest.at - at, &mut item);
        item.extend_from_slice(rest.gaps);
        if item.len() + TAIL <= MAX_LIST {
            let gaps = (item.len() - leaf.entry.len()) as u16;
            item.extend_from_slice(&gaps.to_le_bytes());
            return Ok(vec![(item, true)]);
        }
    }
    with_tids(leaf, &[tid])
}

/// The list `leaf` with `new`, which are in order: as many lists as that
/// takes.
pub fn with_tids(leaf: Leaf<'_>, new: &[Tid]) -> Result<Vec<Item>> {
    let mut tids = leaf.tids()?.collect::<Result<Vec<_>>>()?;
    tids.extend_from_slice(new);
    tids.sort();
    if tids.windows(2).any(|w| w[0] == w[1]) {
        return Err(BTreeError::Duplicate);
    }
    let mut items = pack(leaf.key(), &tids);
    if items.len() > 1 {
        // All with room for more.
        let each = tids.len().div_ceil(items.len());
        items = tids
            .chunks(each)
            .flat_map(|t| pack(leaf.key(), t))
            .collect();
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn tid(blk: u32, slot: u16) -> Tid {
        Tid {
            blk: BlockNumber(blk),
            slot: SlotId(slot),
        }
    }

    fn unpack(items: &[Item]) -> Vec<(Vec<u8>, Tid)> {
        let mut out = Vec::new();
        for (item, list) in items {
            let leaf = Leaf::of(item, *list).unwrap();
            assert_eq!(leaf.is_list(), *list);
            assert!(item.len() <= MAX_LIST || !list);
            for t in leaf.tids().unwrap() {
                out.push((leaf.key().to_vec(), t.unwrap()));
            }
        }
        out
    }

    fn entry(key: &[u8], t: Tid) -> Vec<u8> {
        let mut e = key.to_vec();
        encode_tid(t, &mut e);
        e
    }

    fn tids() -> impl Strategy<Value = Vec<Tid>> {
        let near = (0u32..400, 0u16..60);
        let far = (any::<u32>(), 0u16..2048);
        prop::collection::btree_set(prop_oneof![9 => near, 1 => far], 1..900)
            .prop_map(|s| s.into_iter().map(|(b, l)| tid(b, l)).collect())
    }

    proptest! {
        #[test]
        fn lists_give_back_their_tids(ts in tids(), key in prop::collection::vec(any::<u8>(), 1..700)) {
            let items = pack(&key, &ts);
            let want: Vec<_> = ts.iter().map(|&t| (key.clone(), t)).collect();
            prop_assert_eq!(unpack(&items), want);
            if key.len() + TID_LEN > MAX_LISTED {
                prop_assert_eq!(items.len(), ts.len());
            }
        }

        #[test]
        fn a_tid_joins_a_list(ts in tids(), pick in any::<prop::sample::Index>()) {
            for (item, list) in pack(b"key", &ts).iter().filter(|i| i.1) {
                let leaf = Leaf::of(item, *list).unwrap();
                let mut all: Vec<_> = leaf.tids().unwrap().map(Result::unwrap).collect();
                prop_assume!(all.len() > 2);
                let out = all.remove(1 + pick.index(all.len() - 2));
                let less = pack(b"key", &all);
                prop_assert_eq!(less.len(), 1);
                let less = Leaf::of(&less[0].0, less[0].1).unwrap();
                let more = with_tid(less, out).unwrap();
                all.push(out);
                all.sort();
                let got: Vec<_> = unpack(&more).into_iter().map(|e| e.1).collect();
                prop_assert_eq!(got, all);
                prop_assert!(matches!(with_tid(leaf, out), Err(BTreeError::Duplicate)));
            }
        }

        #[test]
        fn bounds_cut_a_list_as_its_entries(ts in tids(), a in (0u32..400, 0u16..60), b in (0u32..400, 0u16..60), form in 0usize..5) {
            let key = b"key".to_vec();
            let bound = |t: (u32, u16)| match form {
                0 => b"ke".to_vec(),
                1 => b"key".to_vec(),
                2 => b"kez".to_vec(),
                3 => [b"key".as_slice(), &[0xFF; 7]].concat(),
                _ => entry(&key, tid(t.0, t.1)),
            };
            let (a, b) = (bound(a), bound(b));
            for (from, to) in [(Some(&a), None), (None, Some(&b)), (Some(&a), Some(&b)), (None, None)] {
                for (item, list) in &pack(&key, &ts) {
                    let leaf = Leaf::of(item, *list).unwrap();
                    let mut got = Vec::new();
                    leaf.tids_within(from.map(|v| &v[..]), to.map(|v| &v[..]), &mut got).unwrap();
                    let want: Vec<_> = leaf.tids().unwrap().map(Result::unwrap)
                        .filter(|t| {
                            let e = entry(&key, *t);
                            from.is_none_or(|f| e >= *f) && to.is_none_or(|t| e < *t)
                        })
                        .collect();
                    prop_assert_eq!(got, want);
                }
            }
        }

        #[test]
        fn damaged_lists_are_errors_not_panics(b in prop::collection::vec(any::<u8>(), 0..60)) {
            if let Ok(leaf) = Leaf::of(&b, true)
                && let Ok(tids) = leaf.tids()
            {
                let _ = tids.collect::<Result<Vec<_>>>();
            }
        }
    }

    #[test]
    fn neighbours_take_a_byte_and_keys_stay_apart() {
        let ts: Vec<_> = (0..100).map(|s| tid(7, s)).collect();
        let items = pack(b"k", &ts);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0.len(), 1 + TID_LEN + 99 + TAIL);

        let mut p = Packer::default();
        assert_eq!(p.push(b"a", tid(1, 1)), None);
        assert_eq!(
            p.push(b"b", tid(1, 2)),
            Some((entry(b"a", tid(1, 1)), false))
        );
        // A slot no page has: by itself.
        assert_eq!(
            p.push(b"b", tid(1, 5000)),
            Some((entry(b"b", tid(1, 2)), false))
        );
        assert_eq!(
            p.push(b"b", tid(2, 1)),
            Some((entry(b"b", tid(1, 5000)), false))
        );
        assert_eq!(p.finish(), Some((entry(b"b", tid(2, 1)), false)));
        assert_eq!(p.finish(), None);
    }
}
