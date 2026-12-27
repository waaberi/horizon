//! The heap's growth, in whole steps ahead of what malloc hands out.
//!
//! wasi-libc's malloc asks `sbrk` for more memory a few pages at a time, and its `sbrk` grows the
//! shared memory by just that much. The memory a thread then writes to can be a block another
//! worker grew a moment before, and a browser may not yet have told every worker the memory is
//! larger: the access traps as "memory access out of bounds". It did so on most 26.4.1 starts
//! with four workers (none with one, none with the heap grown up front), in model and table
//! decoding while the heap went from 400 to 800 MB. This `sbrk` takes the place of libc's (the
//! linker uses the first definition it sees) and grows the memory a whole step at a time once
//! the break comes within a step of its end, so a block is only handed out well after its pages
//! were added.
use core::arch::wasm32::{memory_grow, memory_size};
use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

const PAGE: usize = 65536;
/// What malloc has been given so far: the address its next `sbrk` returns. 0 until the first call.
static BREAK: AtomicUsize = AtomicUsize::new(0);
/// The grown memory kept above the break, and the least the memory grows by.
static STEP: AtomicUsize = AtomicUsize::new(64 << 20);

/// `HORIZON_HEAP_STEP_MB`: the step (a page can lower it where memory is short). Read on the
/// main thread before any other starts.
pub fn configure() {
    if let Some(mb) = std::env::var("HORIZON_HEAP_STEP_MB")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|mb| (1..=1024).contains(mb))
    {
        STEP.store(mb << 20, Ordering::Relaxed);
    }
}

fn end() -> usize {
    memory_size(0).saturating_mul(PAGE)
}

/// Grow the memory so that it reaches at least `needed`, by whole steps beyond `wanted` when it
/// can; false when even `needed` doesn't fit.
fn grow_to(needed: usize, wanted: usize) -> bool {
    let have = end();
    if wanted <= have {
        return true;
    }
    let step = STEP.load(Ordering::Relaxed);
    let pages = (wanted - have).max(step).div_ceil(PAGE);
    if memory_grow(0, pages) != usize::MAX {
        return true;
    }
    // Near the 4 GiB limit or the browser's: what malloc asked for, and no more.
    let have = end();
    needed <= have || memory_grow(0, (needed - have).div_ceil(PAGE)) != usize::MAX
}

/// libc's `sbrk` contract as wasi-libc's malloc uses it: `sbrk(0)` is the break, a positive
/// increment moves it and returns where it was, and -1 cast to a pointer means no memory. The
/// memory never shrinks, so a negative increment always fails.
///
/// # Safety
/// Called by libc's malloc under its lock; nothing else in the browser build calls it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbrk(increment: isize) -> *mut c_void {
    const FAILED: *mut c_void = usize::MAX as *mut c_void;
    let Ok(increment) = usize::try_from(increment) else {
        return FAILED;
    };
    loop {
        let current = match BREAK.load(Ordering::Acquire) {
            0 => end(),
            at => at,
        };
        if increment == 0 {
            // The first call starts the break at the memory's end, as libc's own sbrk does.
            let _ = BREAK.compare_exchange(0, current, Ordering::AcqRel, Ordering::Acquire);
            return current as *mut c_void;
        }
        let Some(next) = current.checked_add(increment) else {
            return FAILED;
        };
        let wanted = next.saturating_add(STEP.load(Ordering::Relaxed));
        if !grow_to(next, wanted) {
            return FAILED;
        }
        let seen = if BREAK.load(Ordering::Relaxed) == 0 {
            0
        } else {
            current
        };
        if BREAK
            .compare_exchange(seen, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return current as *mut c_void;
        }
    }
}
