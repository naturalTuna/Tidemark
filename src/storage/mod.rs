//! Storage layer: page format, aligned buffers, and file access.

mod aligned;
pub mod backend;
pub mod checksum;
pub mod disk;
mod error;
pub mod local;
#[cfg(test)]
pub(crate) mod mem;
pub mod page;
pub mod slotted;
pub mod temp;

pub use aligned::{AlignedBuf, ArenaBuf, IO_ALIGN, PageArena};
pub use error::{Result, StorageError};
