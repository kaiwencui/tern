//! Memory taken straight from the operating system and given back to it.
//!
//! Uncompacted history can grow to tens of megabytes during a flood and must
//! give that memory back once it is compacted. Blocks of these
//! sizes freed to the allocator stay in the process: the allocator keeps
//! them, at best marked reusable, and reuses them later without telling the
//! system, so the process's footprint would then under-report what is in use.
//! So the cells of uncompacted lines live in blocks mapped here and unmapped
//! when they go: the footprint counts exactly the pages touched in blocks
//! still mapped.

use std::ptr::NonNull;

use crate::cell::Cell;

/// A block of `len` cells in pages of its own, all zero bits (which is a
/// valid cell) until written; a page takes memory only once touched.
pub(crate) struct CellBlock {
    ptr: NonNull<Cell>,
    len: usize,
}

// SAFETY: the block owns its mapping exclusively; access goes through
// `&self`/`&mut self` like any owned buffer.
unsafe impl Send for CellBlock {}
// SAFETY: as above; shared access is read-only.
unsafe impl Sync for CellBlock {}

impl CellBlock {
    /// A block of `len` cells (at least one). Aborts, as a failed allocation
    /// does, when the system has no address space to give.
    pub(crate) fn new(len: usize) -> CellBlock {
        let len = len.max(1);
        let bytes = len * std::mem::size_of::<Cell>();
        // SAFETY: an anonymous private mapping at an address of the
        // system's choosing has no preconditions; the result is checked.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        let layout =
            std::alloc::Layout::array::<Cell>(len).unwrap_or(std::alloc::Layout::new::<Cell>());
        if ptr == libc::MAP_FAILED {
            std::alloc::handle_alloc_error(layout);
        }
        match NonNull::new(ptr.cast::<Cell>()) {
            Some(ptr) => CellBlock { ptr, len },
            None => std::alloc::handle_alloc_error(layout),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.len * std::mem::size_of::<Cell>()
    }

    pub(crate) fn cells(&self) -> &[Cell] {
        // SAFETY: the mapping holds `len` cells, page-aligned (more than
        // `Cell`'s alignment), initialized (zero bits are a valid cell, and
        // everything written since is a cell), and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    pub(crate) fn cells_mut(&mut self) -> &mut [Cell] {
        // SAFETY: as in `cells`; `&mut self` makes the access exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for CellBlock {
    fn drop(&mut self) {
        // SAFETY: the range is exactly the mapping made in `new`, which
        // nothing refers to any more.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.bytes());
        }
    }
}
