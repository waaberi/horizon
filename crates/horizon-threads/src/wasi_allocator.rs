//! WASI threads share one locked libc heap. Reuse small blocks on the
//! freeing thread, including blocks allocated on another worker. All memory
//! comes from System, so pointers can outlive their originating thread.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    ptr::NonNull,
};

// One bin per multiple of eight bytes through 512. At most 520 KiB of
// payload per worker. Larger or more strictly aligned blocks bypass the bins.
const ALIGN: usize = 8;
const BINS: usize = 64;
const DEPTH: usize = 32;

struct Bin {
    len: Cell<usize>,
    slots: [Cell<Option<NonNull<u8>>>; DEPTH],
}

impl Bin {
    const fn new() -> Self {
        Self {
            len: Cell::new(0),
            slots: [const { Cell::new(None) }; DEPTH],
        }
    }

    fn pop(&self) -> Option<NonNull<u8>> {
        let index = self.len.get().checked_sub(1)?;
        self.len.set(index);
        self.slots.get(index)?.take()
    }

    fn push(&self, ptr: NonNull<u8>) -> Option<()> {
        let index = self.len.get();
        self.slots.get(index)?.set(Some(ptr));
        self.len.set(index + 1);
        Some(())
    }
}

struct Cache([Bin; BINS]);

thread_local! {
    // Constant initialization: looking up the cache must not allocate.
    static CACHE: Cache = const { Cache([const { Bin::new() }; BINS]) };
}

fn small(layout: Layout) -> bool {
    layout.size() <= BINS * ALIGN && layout.align() <= ALIGN
}

fn backing(layout: Layout) -> Layout {
    if small(layout) {
        layout.align_to(ALIGN).unwrap_or(layout).pad_to_align()
    } else {
        layout
    }
}

fn cached<T>(layout: Layout, f: impl FnOnce(&Bin) -> Option<T>) -> Option<T> {
    if !small(layout) {
        return None;
    }
    let index = layout.size().checked_sub(1)? / ALIGN;
    // Other TLS destructors may allocate after this cache was dropped.
    CACHE.try_with(|cache| f(&cache.0[index])).ok().flatten()
}

impl Cache {
    fn clear(&self) {
        for (index, bin) in self.0.iter().enumerate() {
            if let Ok(layout) = Layout::from_size_align((index + 1) * ALIGN, ALIGN) {
                while let Some(ptr) = bin.pop() {
                    // SAFETY: this is the exact backing layout of every block in the bin.
                    unsafe { System.dealloc(ptr.as_ptr(), layout) };
                }
            }
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.clear();
    }
}

/// WebAssembly memory cannot shrink. Make the blocks available to other workers.
pub(super) fn release() {
    let _ = CACHE.try_with(Cache::clear);
}

pub struct WasiAllocator;

// SAFETY: all paths use the same backing layout. A cached pointer belongs
// to one slot until removed, when ownership transfers to the caller.
unsafe impl GlobalAlloc for WasiAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match cached(layout, Bin::pop) {
            Some(ptr) => ptr.as_ptr(),
            // SAFETY: backing covers the requested size and alignment.
            None => unsafe { System.alloc(backing(layout)) },
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if let Some(ptr) = cached(layout, Bin::pop) {
            // SAFETY: the cached block covers the layout and now belongs to us.
            unsafe { ptr.as_ptr().write_bytes(0, layout.size()) };
            return ptr.as_ptr();
        }
        // SAFETY: ask libc for a zeroed block of the same layout as alloc.
        unsafe { System.alloc_zeroed(backing(layout)) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if cached(layout, |bin| bin.push(NonNull::new(ptr)?)).is_none() {
            // SAFETY: the block was not retained and the layout matches alloc.
            unsafe { System.dealloc(ptr, backing(layout)) };
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller supplies a nonzero size valid at this alignment.
        let next = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        if !small(layout) && !small(next) {
            // SAFETY: neither layout is adjusted by this allocator.
            return unsafe { System.realloc(ptr, layout, size) };
        }
        if backing(layout) == backing(next) {
            return ptr;
        }
        // SAFETY: move between bins as in GlobalAlloc's default realloc.
        // The old block remains owned by the caller on allocation failure.
        unsafe {
            let dst = self.alloc(next);
            if !dst.is_null() {
                ptr.copy_to_nonoverlapping(dst, size.min(layout.size()));
                self.dealloc(ptr, layout);
            }
            dst
        }
    }
}
