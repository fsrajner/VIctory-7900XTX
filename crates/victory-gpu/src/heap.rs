//! The process's allocator: the system's, or mimalloc with
//! `VICTORY_ALLOC=mimalloc` (off until measured here: under Wine the system's
//! heap is Wine's, with locks of its own that the timeline does not see).
//!
//! On a 16 GB laptop the system heap held about 3.96 GB committed for
//! 1.25 GB alive (our many mid-size, short-lived blocks fragment it), and
//! free RAM sat near 0.1 GB; with mimalloc it was about 1.0 GB at the same
//! frame rate (ImTaneax/VIctory-RTX3050-4gb `heap.rs`, GPL-3.0-or-later,
//! from victory-sley; mimalloc is MIT). Their `mi_collect(true)` every 10 s
//! made it much worse (17.5 GB private): it is not called here.
//!
//! After VIctory-LITE-IRON 46ecddfee (Jayopur), opt-in here.
//!
//! The choice is made once, at the first allocation, from the environment
//! read without allocating; every block is freed by the allocator that made
//! it, since the choice never changes after that.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, Ordering};

/// 0: not chosen yet; 1: mimalloc; 2: the system's.
static CHOICE: AtomicU8 = AtomicU8::new(0);

fn mimalloc_asked() -> bool {
    #[cfg(windows)]
    {
        // GetEnvironmentVariableW into a buffer on the stack: no allocation.
        unsafe extern "system" {
            fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
        }
        const NAME: [u16; 14] = {
            let s = b"VICTORY_ALLOC\0";
            let mut w = [0u16; 14];
            let mut i = 0;
            while i < s.len() {
                w[i] = s[i] as u16;
                i += 1;
            }
            w
        };
        let mut buf = [0u16; 16];
        // SAFETY: a NUL-terminated name and a buffer of the size given.
        let n = unsafe { GetEnvironmentVariableW(NAME.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            return false;
        }
        let value = &buf[..n];
        value.len() == 8 && value.iter().zip(b"mimalloc").all(|(&c, &b)| c == u16::from(b) || c == u16::from(b.to_ascii_uppercase()))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn mimalloc_chosen() -> bool {
    match CHOICE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let mi = mimalloc_asked();
            // Racing first allocations all reach the same answer.
            CHOICE.store(if mi { 1 } else { 2 }, Ordering::Relaxed);
            mi
        }
    }
}

/// mimalloc or the system's allocator, as chosen ([`mimalloc_chosen`]).
pub(crate) struct Backend;

// SAFETY: each call goes to one allocator, the same one for a block's whole
// life (the choice is made once).
unsafe impl GlobalAlloc for Backend {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { if mimalloc_chosen() { mimalloc::MiMalloc.alloc(layout) } else { System.alloc(layout) } }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as above.
        unsafe { if mimalloc_chosen() { mimalloc::MiMalloc.alloc_zeroed(layout) } else { System.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { if mimalloc_chosen() { mimalloc::MiMalloc.dealloc(at, layout) } else { System.dealloc(at, layout) } }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: as above.
        unsafe { if mimalloc_chosen() { mimalloc::MiMalloc.realloc(at, layout, size) } else { System.realloc(at, layout, size) } }
    }
}

/// Without the diagnostics feature this is the process's allocator; with it,
/// the counting allocator (`crate::copystat`) forwards here.
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Backend = Backend;
