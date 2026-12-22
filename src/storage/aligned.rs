//! Heap buffers aligned for Direct I/O.
//!
//! `O_DIRECT` requires the buffer address, file offset and transfer length to
//! be multiples of the device logical block size. We fix that unit at
//! [`IO_ALIGN`] (4096) and refuse to start on devices with a larger block size.

use std::alloc::{self, Layout};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::Arc;

use super::{Result, StorageError};

/// Alignment unit for Direct I/O: buffer address, offset and length.
pub const IO_ALIGN: usize = 4096;

/// A zero-initialized, heap-allocated byte buffer whose address is aligned to
/// [`IO_ALIGN`] and whose length is a non-zero multiple of [`IO_ALIGN`].
pub struct AlignedBuf {
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: `AlignedBuf` uniquely owns its allocation (like `Box<[u8]>`); no
// aliasing pointers exist, so moving it to another thread is sound.
unsafe impl Send for AlignedBuf {}
// SAFETY: shared access only yields `&[u8]`; mutation requires `&mut self`.
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    /// Allocates a zeroed buffer of `len` bytes.
    ///
    /// `len` must be a non-zero multiple of [`IO_ALIGN`].
    pub fn new(len: usize) -> Result<Self> {
        if len == 0 || !len.is_multiple_of(IO_ALIGN) {
            return Err(StorageError::InvalidBufferSize { len });
        }
        let layout = Layout::from_size_align(len, IO_ALIGN)
            .map_err(|_| StorageError::InvalidBufferSize { len })?;
        // SAFETY: `layout` has non-zero size (checked above).
        let raw = unsafe { alloc::alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            // Same behavior as `Vec`/`Box` on allocation failure.
            alloc::handle_alloc_error(layout);
        };
        Ok(Self { ptr, layout })
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.layout.size()
    }

    /// Always false: zero-length buffers cannot be constructed.
    pub fn is_empty(&self) -> bool {
        false
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points to `layout.size()` initialized (zeroed) bytes
        // owned by `self`, and the returned borrow is tied to `&self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`; `&mut self` guarantees exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl AsRef<[u8]> for AlignedBuf {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl AsMut<[u8]> for AlignedBuf {
    fn as_mut(&mut self) -> &mut [u8] {
        self
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: `ptr` was returned by `alloc_zeroed` with this exact `layout`
        // and has not been freed before.
        unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

impl fmt::Debug for AlignedBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlignedBuf")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

/// One anonymous memory mapping split into equal [`IO_ALIGN`]-aligned
/// buffers: the buffer pool's frames.
///
/// The kernel hands out zero pages on first touch, so making a large pool
/// costs one `mmap` instead of allocating and zeroing every frame (128MB
/// took 120~160ms per pool, and a promotion makes two pools). Memory is
/// committed as frames are used, like PostgreSQL's shared memory segment
/// without huge pages.
pub struct PageArena {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is owned by the arena and only reached through
// `ArenaBuf`s, each of which owns a disjoint range (see `PageArena::split`);
// the arena itself never reads or writes the memory.
unsafe impl Send for PageArena {}
// SAFETY: as above; `&PageArena` gives no access to the bytes.
unsafe impl Sync for PageArena {}

impl PageArena {
    /// Maps `count` zeroed buffers of `len` bytes each and returns them.
    ///
    /// `len` must be a non-zero multiple of [`IO_ALIGN`] and `count`
    /// non-zero.
    pub fn split(count: usize, len: usize) -> Result<Vec<ArenaBuf>> {
        if len == 0 || !len.is_multiple_of(IO_ALIGN) || count == 0 {
            return Err(StorageError::InvalidBufferSize { len });
        }
        let total = count
            .checked_mul(len)
            .ok_or(StorageError::InvalidBufferSize { len })?;
        // SAFETY: an anonymous private mapping of non-zero length at an
        // address the kernel chooses; no existing memory is affected.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(StorageError::Io(std::io::Error::last_os_error()));
        }
        let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
            return Err(StorageError::Io(std::io::Error::other(
                "mmap returned null",
            )));
        };
        // Page aligned (mmap), so every multiple of `len` is IO_ALIGN aligned.
        let arena = Arc::new(PageArena { ptr, len: total });
        Ok((0..count)
            .map(|i| ArenaBuf {
                // SAFETY: `i * len < total`, inside the mapping.
                ptr: unsafe { NonNull::new_unchecked(ptr.as_ptr().add(i * len)) },
                len,
                _arena: arena.clone(),
            })
            .collect())
    }
}

impl Drop for PageArena {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` describe the mapping made in `split`; every
        // `ArenaBuf` holds an `Arc` of the arena, so none is left.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

impl fmt::Debug for PageArena {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageArena")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// One buffer of a [`PageArena`]: zero-initialized, [`IO_ALIGN`]-aligned,
/// owned like [`AlignedBuf`]. Keeps the arena mapped while it lives.
pub struct ArenaBuf {
    ptr: NonNull<u8>,
    len: usize,
    _arena: Arc<PageArena>,
}

// SAFETY: each `ArenaBuf` exclusively owns its range of the mapping (the
// ranges of one arena are disjoint), like `Box<[u8]>`.
unsafe impl Send for ArenaBuf {}
// SAFETY: shared access only yields `&[u8]`; mutation requires `&mut self`.
unsafe impl Sync for ArenaBuf {}

impl Deref for ArenaBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points to `len` bytes of the live mapping (kept by
        // `_arena`) that only this buffer reaches; zero pages read as
        // initialized zeros.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for ArenaBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`; `&mut self` guarantees exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl fmt::Debug for ArenaBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArenaBuf")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_is_aligned_and_zeroed() {
        for pages in [1, 2, 3, 16] {
            let buf = AlignedBuf::new(pages * IO_ALIGN).unwrap();
            assert_eq!(buf.as_ptr() as usize % IO_ALIGN, 0);
            assert_eq!(buf.len(), pages * IO_ALIGN);
            assert!(buf.iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn arena_buffers_are_aligned_zeroed_and_disjoint() {
        let mut bufs = PageArena::split(5, 2 * IO_ALIGN).unwrap();
        for (i, b) in bufs.iter_mut().enumerate() {
            assert_eq!(b.as_ptr() as usize % IO_ALIGN, 0);
            assert_eq!(b.len(), 2 * IO_ALIGN);
            assert!(b.iter().all(|&x| x == 0));
            b.fill(i as u8 + 1);
        }
        // The arena outlives the buffers dropped first.
        let last = bufs.pop().unwrap();
        drop(bufs);
        assert!(last.iter().all(|&x| x == 5));
        assert!(PageArena::split(0, IO_ALIGN).is_err());
        assert!(PageArena::split(1, 100).is_err());
    }

    #[test]
    fn rejects_invalid_sizes() {
        for len in [0, 1, 512, IO_ALIGN - 1, IO_ALIGN + 1] {
            assert!(matches!(
                AlignedBuf::new(len),
                Err(StorageError::InvalidBufferSize { len: l }) if l == len
            ));
        }
    }

    #[test]
    fn contents_are_writable() {
        let mut buf = AlignedBuf::new(IO_ALIGN).unwrap();
        buf[0] = 0xAB;
        buf[IO_ALIGN - 1] = 0xCD;
        assert_eq!(buf[0], 0xAB);
        assert_eq!(buf[IO_ALIGN - 1], 0xCD);
    }

    #[test]
    fn can_move_across_threads() {
        let mut buf = AlignedBuf::new(IO_ALIGN).unwrap();
        buf[7] = 7;
        let buf = std::thread::spawn(move || buf).join().unwrap();
        assert_eq!(buf[7], 7);
    }
}
