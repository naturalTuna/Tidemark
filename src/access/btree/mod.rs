//! B+Tree index (Lehman-Yao: right-links and high keys, no merge).
//!
//! Keys are memcomparable byte strings (see [`key`]); every entry is
//! `key || tid`, so entries are unique and the tree never deals with
//! duplicates. Pages use the slotted layout with ordered line pointers
//! (see [`page`]).

mod build;
pub mod key;
mod list;
pub mod page;
mod sort;
mod tree;

pub use sort::{EntrySorter, SortSpace, Sorted};
pub use tree::{
    BTree, BTreeScan, InsertOutcome, RootHint, ScanCursor, UniqueCheck, entry_key_into, info, redo,
};

use crate::buffer::BufferError;
use crate::storage::StorageError;

/// Errors from B+Tree operations.
#[derive(Debug, thiserror::Error)]
pub enum BTreeError {
    #[error(transparent)]
    Buffer(#[from] BufferError),

    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error(transparent)]
    Key(#[from] key::KeyError),

    #[error("index row size {len} exceeds maximum {max}")]
    KeyTooLarge { len: usize, max: usize },

    #[error("index entry already exists")]
    Duplicate,

    #[error("temporary file of an index build: {0}")]
    SortFile(#[source] std::io::Error),

    #[error("temporary file size exceeds temp_file_limit ({}kB)", limit >> 10)]
    SortLimit { limit: u64 },

    #[error("relation is not a btree index")]
    NotABTree,

    #[error("corrupt btree: {0}")]
    Corrupt(&'static str),

    /// An error from a caller-supplied callback (e.g. a unique check
    /// reading the table).
    #[error(transparent)]
    External(Box<dyn std::error::Error + Send + Sync>),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, BTreeError>;
