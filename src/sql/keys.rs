//! A set of keys that numbers them: the hash table under GROUP BY,
//! DISTINCT, INTERSECT/EXCEPT and hash joins.
//!
//! The keys are the encodings of [`super::exec::group_key`]. They lie one
//! behind the other in one buffer and the table holds only their numbers,
//! so adding a key allocates nothing by itself; what belongs to a key is
//! kept by the caller in a vector, at the key's number. (A
//! `HashMap<Vec<u8>, _>` allocates every key apart.)

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::OnceLock;

/// Numbers in a slot take the low bits, the rest is the top of the hash.
const NUMBER: u64 = (1 << 40) - 1;

#[derive(Debug, Clone)]
pub struct KeySet {
    /// Open addressing with linear probing; the length is a power of two.
    /// 0 is a free slot, else the key's number plus one and the top bits of
    /// its hash, which tell most other keys apart without looking at them.
    slots: Vec<u64>,
    /// Each key's hash and its end in `bytes`.
    keys: Vec<(u64, usize)>,
    bytes: Vec<u8>,
    seed: u64,
}

impl Default for KeySet {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            keys: Vec::new(),
            bytes: Vec::new(),
            // Random, so that nobody can choose keys that collide.
            seed: RandomState::new().hash_one(0u8),
        }
    }
}

impl KeySet {
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// The key with this number.
    pub fn key(&self, number: usize) -> &[u8] {
        let start = match number {
            0 => 0,
            n => self.keys[n - 1].1,
        };
        &self.bytes[start..self.keys[number].1]
    }

    /// The number of `key`, or the free slot where it belongs.
    fn find(&self, hash: u64, key: &[u8]) -> Result<usize, usize> {
        let mask = self.slots.len() - 1;
        let mut at = hash as usize & mask;
        loop {
            let slot = self.slots[at];
            if slot == 0 {
                return Err(at);
            }
            if (slot ^ hash) & !NUMBER == 0 {
                let number = (slot & NUMBER) as usize - 1;
                if self.key(number) == key {
                    return Ok(number);
                }
            }
            at = (at + 1) & mask;
        }
    }

    pub fn get(&self, key: &[u8]) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        self.find(hash(self.seed, key), key).ok()
    }

    /// The number of `key`, and whether it was added just now: the first
    /// key gets 0, each new one the next number.
    pub fn insert(&mut self, key: &[u8]) -> (usize, bool) {
        // At most 3/4 full.
        if (self.keys.len() + 1) * 4 > self.slots.len() * 3 {
            self.grow();
        }
        let hash = hash(self.seed, key);
        match self.find(hash, key) {
            Ok(number) => (number, false),
            Err(at) => {
                let number = self.keys.len();
                self.bytes.extend_from_slice(key);
                self.keys.push((hash, self.bytes.len()));
                self.slots[at] = slot(hash, number);
                (number, true)
            }
        }
    }

    fn grow(&mut self) {
        let len = (self.slots.len() * 2).max(16);
        self.slots.clear();
        self.slots.resize(len, 0);
        for (number, &(hash, _)) in self.keys.iter().enumerate() {
            let mut at = hash as usize & (len - 1);
            while self.slots[at] != 0 {
                at = (at + 1) & (len - 1);
            }
            self.slots[at] = slot(hash, number);
        }
    }
}

fn slot(hash: u64, number: usize) -> u64 {
    (hash & !NUMBER) | (number as u64 + 1)
}

/// Multiplies to 128 bits and folds the halves together (as wyhash and
/// foldhash do): every input bit reaches every output bit.
fn fold(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    (p as u64) ^ ((p >> 64) as u64)
}

/// The memory a key of `len` bytes takes: itself, its entry in `keys` and
/// its share of the slots, which are half to three quarters full.
pub fn key_size(len: usize) -> usize {
    len + 16 + 2 * 24
}

/// A hash of `key` that divides rows into parts, another one at each level.
pub fn partition_hash(level: u32, key: &[u8]) -> u64 {
    static SEED: OnceLock<u64> = OnceLock::new();
    let seed = *SEED.get_or_init(|| RandomState::new().hash_one(1u8));
    hash(
        seed ^ fold(u64::from(level) + 1, 0xa076_1d64_78bd_642f),
        key,
    )
}

fn hash(seed: u64, key: &[u8]) -> u64 {
    const A: u64 = 0x9e37_79b9_7f4a_7c15;
    const B: u64 = 0xd6e8_feb8_6659_fd93;
    let word = |b: &[u8]| {
        let mut w = [0; 8];
        w[..b.len()].copy_from_slice(b);
        u64::from_le_bytes(w)
    };
    let mut h = seed ^ fold(key.len() as u64 ^ A, B);
    let (pairs, rest) = key.as_chunks::<16>();
    for p in pairs {
        h = fold(word(&p[..8]) ^ h, word(&p[8..]) ^ seed ^ A);
    }
    let (a, b) = rest.split_at(rest.len().min(8));
    fold(fold(word(a) ^ h, word(b) ^ seed ^ A) ^ B, seed ^ A)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashMap;

    #[test]
    fn numbers_keys_in_the_order_they_come() {
        let mut s = KeySet::default();
        assert_eq!(s.get(b"a"), None);
        assert_eq!(s.insert(b"a"), (0, true));
        assert_eq!(s.insert(b""), (1, true));
        assert_eq!(s.insert(b"a"), (0, false));
        assert_eq!(s.insert(b"a\0"), (2, true));
        assert_eq!((s.get(b""), s.get(b"b")), (Some(1), None));
        assert_eq!(s.keys.len(), 3);
    }

    #[test]
    fn similar_keys_spread() {
        // Consecutive integers, as ids are: no slot far from its place.
        let mut s = KeySet::default();
        for i in 0..100_000u32 {
            assert_eq!(s.insert(&i.to_le_bytes()), (i as usize, true));
        }
        let mask = s.slots.len() - 1;
        let far = (s.keys.iter().enumerate())
            .map(|(n, &(hash, _))| {
                let home = hash as usize & mask;
                (0..).find(|d| s.slots[(home + d) & mask] == slot(hash, n))
            })
            .max();
        assert!(far < Some(Some(200)), "{far:?}");
    }

    proptest! {
        #[test]
        fn behaves_as_a_map(keys in prop::collection::vec(prop::collection::vec(0u8..3, 0..20), 0..300)) {
            let mut s = KeySet::default();
            let mut map: HashMap<Vec<u8>, usize> = HashMap::new();
            for k in &keys {
                let next = map.len();
                let known = map.get(k).copied();
                prop_assert_eq!(s.get(k), known);
                prop_assert_eq!(s.insert(k), (known.unwrap_or(next), known.is_none()));
                map.entry(k.clone()).or_insert(next);
            }
            prop_assert_eq!(s.keys.len(), map.len());
        }
    }
}
