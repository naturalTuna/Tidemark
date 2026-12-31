//! Shared catalog cache (step 30).
//!
//! One cache per node, shared by all sessions (like Oracle's dictionary
//! cache in the SGA; PostgreSQL keeps one catcache/relcache per backend and
//! invalidates it with shared-invalidation messages). Entries hold the
//! latest committed definitions, read with a fresh catalog snapshot (as
//! PostgreSQL's catalog snapshot), not the transaction's.
//!
//! Invalidation is coarse: every transaction that changes the catalogs
//! advances a generation counter when it ends, after its outcome is
//! visible and before its locks are released. Every entry belongs to the
//! generation it was read in; a lookup under a newer generation empties the
//! cache. DDL is rare next to statements, so dropping everything is cheaper
//! than tracking which entries a change touches.
//!
//! A load that started before a change and finishes after it is dropped:
//! it remembers the generation from before its snapshot and stores nothing
//! if the counter has moved since.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use super::{ConstraintInfo, Grant, IndexInfo, RelationInfo, SequenceDef, UserInfo};

/// Entries above this count empty the cache (bounds memory, including
/// negative entries for names that do not exist).
const MAX_ENTRIES: usize = 10_000;

/// What a cache entry was looked up by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Key {
    RelationByName(String),
    RelationByOid(u32),
    Indexes(u32),
    Constraints(u32),
    Referencing(u32),
    User(String),
    Grants(u32),
    Sequence(u32),
}

/// A cached lookup result (`None`: no such object).
#[derive(Debug, Clone)]
pub(super) enum Entry {
    Relation(Option<RelationInfo>),
    Indexes(Vec<IndexInfo>),
    Constraints(Vec<ConstraintInfo>),
    User(Option<UserInfo>),
    Grants(Vec<Grant>),
    Sequence(SequenceDef),
}

#[derive(Debug, Default)]
struct Inner {
    /// Generation the entries were read in.
    generation: u64,
    map: HashMap<Key, Entry>,
}

/// Hit and miss counts (tests and diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
}

#[derive(Debug, Default)]
pub(super) struct CatalogCache {
    generation: Arc<AtomicU64>,
    inner: Mutex<Inner>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl CatalogCache {
    /// The counter catalog-changing transactions advance when they end.
    pub(super) fn generation(&self) -> &Arc<AtomicU64> {
        &self.generation
    }

    /// The current generation: read it before taking the snapshot of a
    /// load, and pass it to [`CatalogCache::get`] and
    /// [`CatalogCache::put`].
    pub(super) fn current(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The entry for `key` read in generation `generation`, if any.
    pub(super) fn get(&self, generation: u64, key: &Key) -> Option<Entry> {
        let mut inner = self.inner.lock();
        if inner.generation != generation {
            if inner.generation < generation {
                inner.generation = generation;
                inner.map.clear();
            }
            drop(inner);
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let e = inner.map.get(key).cloned();
        drop(inner);
        let counter = if e.is_some() {
            &self.hits
        } else {
            &self.misses
        };
        counter.fetch_add(1, Ordering::Relaxed);
        e
    }

    /// Stores `entry`, read with a snapshot taken after generation `generation`
    /// was current; dropped if the catalogs changed since.
    pub(super) fn put(&self, generation: u64, key: Key, entry: Entry) {
        let mut inner = self.inner.lock();
        // Under the mutex: a change that ends after this check leaves a
        // newer generation, and the next get empties the map.
        if self.generation.load(Ordering::Acquire) != generation || inner.generation > generation {
            return;
        }
        if inner.generation < generation || inner.map.len() >= MAX_ENTRIES {
            inner.generation = generation;
            inner.map.clear();
        }
        inner.map.insert(key, entry);
    }

    pub(super) fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(name: &str) -> Entry {
        Entry::Relation(Some(RelationInfo {
            oid: 1,
            name: name.into(),
            kind: super::super::RelKind::Table,
            toast: None,
            rel: crate::storage::backend::RelFileId(1),
            columns: Vec::new(),
            owner: 10,
            view: None,
        }))
    }

    #[test]
    fn entries_belong_to_their_generation() {
        let c = CatalogCache::default();
        let k = Key::RelationByName("t".into());
        let g = c.current();
        assert!(c.get(g, &k).is_none());
        c.put(g, k.clone(), rel("t"));
        assert!(c.get(g, &k).is_some());
        c.generation().fetch_add(1, Ordering::AcqRel);
        let g2 = c.current();
        assert!(c.get(g2, &k).is_none(), "a change empties the cache");
        // A load that began before the change stores nothing.
        c.put(g, k.clone(), rel("t"));
        assert!(c.get(g2, &k).is_none());
        c.put(g2, k.clone(), rel("t"));
        assert!(c.get(g2, &k).is_some());
        assert_eq!(c.stats(), CacheStats { hits: 2, misses: 3 });
    }
}
