//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`victory_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! A 64 KiB page in a title buffer that holds all of it is in that buffer's
//! copy ([`crate::shadow`]), which every other access uses. A page outside
//! buffers has a page of its own in an **arena**: memory of ours with a copy
//! on the card ([`crate::shadow::by_address`]). The streamed structures lie
//! anywhere between other data (6.6 GB of title memory in 4 MiB windows, run
//! light-1; 8 GB in windows of 256 KiB, light-2), so a page is what is kept.
//!
//! This module keeps what a shader needs to find the pages:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one for all lists, entries only ever go from empty to filled.
//!   The CPU writes it in memory of its own and shaders read a copy of that
//!   on the card, brought up to date as title memory is (over the bus, every
//!   step of every ray waited for it);
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the pages are there from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before one of its dispatches the host makes ready what it can
//! see the dispatch name:
//!
//! - 256 KiB from each root view outside buffers, and where title memory has a
//!   packed ("dehydrated") structure there, all of it: the title ships its
//!   structures packed, and the builder's rehydration stages unpack each in
//!   place once it is streamed in;
//! - 4 MiB from each unordered access view outside buffers (structures built);
//! - the page of each pair of root constants that is a title address and of
//!   each root constant that is one in 256-byte units;
//! - the first page of every structure a list's upload memory names
//!   (a top-level build's instances).
//!
//! **What comes back to title memory**: what the builder stores in title
//! buffers of at most [`BACK`] bytes it names (the sizes the title reads to
//! make a structure smaller). Structures and scratch memory stay on the card
//! (the first whole run of the builder wrote garbage over the title's
//! objects). So an arena's page is the only place a structure is whole, and
//! title memory must not go over it: of a page the title wrote only the
//! dwords that changed since they were last taken go up. A packed structure
//! goes up whole when the builder comes to it, whatever is known of it: the
//! same bytes streamed in again do not differ from those last taken, and the
//! card holds them unpacked (run light-3: a quarter of the structures
//! unpacked a second time, into garbage all over their neighbours).
//!
//! **Stores are bounded**: a structure the builder misreads makes it store
//! anywhere. Pages of title buffers take its stores only once one of its
//! dispatches was given that buffer as an unordered access view (its scratch
//! memory, its results); what else a store reaches is an arena's.
//!
//! A packed structure is gone when title memory has no header of it any more
//! (looked at over [`SWEEP`] frames); the pages it alone has are given back.
//!
//! shortcut: a page held for anything else is kept for the rest of the run.
//! shortcut: pages a list does not name are looked at again in turn, over
//! [`SWEEP`] frames.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY, MEMORY_VA_OFFSET};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer).
const COPIES: u32 = (1 << 12) - 1;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// An arena's bytes.
const ARENA: u64 = 64 << 20;
/// What is compared at a time.
const PIECE: usize = 4096;
/// Pages held, at most (3 GiB).
const MOST: usize = 3 << 14;
/// Pages of title memory with small title buffers in them, at most.
const WINDOWS: usize = 512;
/// The biggest packed structure taken for one.
const PACKED: u64 = 64 << 20;
/// For so many frames what a page holds may still be on its way.
const YOUNG: u64 = 4;
/// Free pages there are, at least, when a list is recorded.
const SPARE: usize = 1024;
/// A packed structure not named for so many frames is another one.
const AGAIN: u64 = 8;
/// From a root view; from one that is written (a structure being built).
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
/// The biggest title buffer whose builder results come back.
const BACK: u64 = 256 << 10;
/// Pages taken from the faults, of one frame and in all, at most: a ray in a
/// structure that is not right goes anywhere, and 2,048 a frame took all the
/// pages there are in the first seconds (run light-4).
const FAULTS: usize = 128;
const FAULTS_ALL: usize = 2048;

/// Pages taken from the faults in all (`VICTORY_BVH_FAULTS_ALL=<n>`; unset:
/// [`FAULTS_ALL`]). With ray tracing the bound is met in the first minute
/// (run play-1126-0921: at 63 s), and from then on 130-500 pages a frame that
/// the walking programs touch have no copy for the rest of the run.
fn faults_all() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_BVH_FAULTS_ALL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(FAULTS_ALL)
    })
}
/// Frames over which every page is looked at once.
const SWEEP: usize = 128;

/// What a draw or dispatch does with title memory by address.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    /// Stores by address, as the structure builder; `back`: its results in
    /// small title buffers come back.
    Builds { back: bool },
}

/// A page of title memory in an arena.
struct Held {
    /// Where in the arena's memory, and the arena's place in `copies`.
    at: usize,
    copy: usize,
    /// The write-watch asking after which it was last taken (0: never).
    taken: u64,
    /// The frame it was last looked at in, and the one it came in.
    looked: u64,
    born: u64,
    /// Packed structures that have bytes in it, and whether it is held for
    /// them alone.
    owners: u32,
    theirs: bool,
}

/// A packed structure the builder came to.
struct Packed {
    /// The frame it last did.
    frame: u64,
    len: u64,
    /// Its first two dwords in title memory.
    header: u64,
}

struct Memory {
    /// The CPU's entries (number, offset), and the copy shaders read.
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`.
    copies: Vec<Arc<Shadow>>,
    /// Host GPU virtual address of each copy in `copies` (`copies[n].buffer.GetGPUVirtualAddress()`).
    copy_vas: Vec<u64>,
    /// Places of title buffers' copies among `copies`.
    numbers: HashMap<usize, usize>,
    /// Arenas: place in `copies`, address.
    arenas: Vec<(usize, usize)>,
    /// By title page.
    pages: HashMap<u64, Held>,
    /// Their numbers in the order they came, and where the sweep is.
    order: Vec<u64>,
    sweep: usize,
    /// Windows of title memory itself ([`Memory::map`]).
    windows: usize,
    /// Packed structures the builder came to: the frame it last did.
    packed: HashMap<u64, Packed>,
    /// Their addresses in the order they came, and where the sweep is.
    packed_order: Vec<u64>,
    packed_sweep: usize,
    /// Places of pages that are free: the copy, the address in the arena.
    free: Vec<(usize, usize)>,
    /// Copies of title buffers the builder may store in.
    open: std::collections::HashSet<usize>,
    /// Pages taken from faults.
    faulted: usize,
    /// Per host view heap (by address): the first slot of its run, and how
    /// many copies have their view there.
    heaps: HashMap<usize, (u32, u32)>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Pages asked for that are not the title's memory, and when that was
    /// last cleared: the frame ([`keep_refused`]).
    refused: std::collections::HashSet<u64>,
    refused_since: u64,
    /// Lists of ours one recording was split into, translated at once on
    /// several threads and run in order ([`crate::list::thin`]), by host list:
    /// the recording, the piece's place, and the frame then. Per recording:
    /// work named by a key of [`HostList::first_use`] that is done for all of
    /// them, and the earliest piece that did it ([`Memory::claim`]).
    pieces: HashMap<usize, (usize, usize, u64)>,
    /// Pages `[first, end)` found the title's by one question for the run
    /// ([`Memory::ask_ahead`]), while they are given places.
    known: (u64, u64),
    claimed: HashMap<usize, HashMap<usize, usize>>,
    stats: Stats,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
    #[cfg(feature = "diagnostics")]
    trace: trace::Trace,
}

/// Since the last report.
#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unknown: u64,
    back: u64,
    /// Pages looked at, bytes that changed, packed structures sent.
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    /// Of them, replaced by another one at the same address.
    replaced: u64,
    /// Pages that came for an address in constants, a written view, another
    /// view, a structure named in upload memory.
    came: [u64; 4],
    micros: u64,
    /// Pages found without a copy that were left so because of the bounds on
    /// pages taken from faults, and the different pages faulted.
    left: u64,
    distinct: std::collections::HashSet<u64>,
}

// SAFETY: the mappings are of memory the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// Title memory allocated, mapped, remapped or watched since the frame's
/// looks last took them (up to [`MOVED_MOST`]; more: all pages refused as
/// not the title's are asked about again), and whether there were more.
static MOVED: Mutex<(Vec<(u64, u64)>, bool)> = Mutex::new((Vec::new(), false));
const MOVED_MOST: usize = 4096;

/// The runtime changed what title memory there is at `[at, at + len)`: pages
/// there refused as not the title's are asked about again ([`keep_refused`]).
pub(crate) fn title_memory_moved(at: usize, len: usize) {
    let mut moved = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    if moved.0.len() < MOVED_MOST {
        moved.0.push((at as u64 / PAGE, (at as u64 + len as u64).div_ceil(PAGE)));
    } else {
        moved.1 = true;
    }
}

/// Frames a page refused as not the title's stays refused at most, while no
/// title memory around it changes ([`keep_refused`]).
const REFUSED_FRAMES: u64 = 32;

/// Whether pages refused as not the title's stay refused until title memory
/// there changes ([`title_memory_moved`]), or for [`REFUSED_FRAMES`]
/// (`VICTORY_BVH_KEEP_REFUSED=0`: a frame, as before). 130 a frame were
/// asked about again every frame (each a query of the host's memory and of
/// the write watch, ~30 us under Wine), with title memory by address held:
/// every other list waited meanwhile.
fn keep_refused() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_KEEP_REFUSED").is_none_or(|v| v != "0"))
}

/// Since the last line: calls of [`ready`], nanoseconds waiting for
/// [`MEMORY`] and holding it, the longest wait and hold, and lists that
/// brought every copy up ([`Memory::bring_up`]).
/// Then frames that cleared the pages refused, frames, and work left to an
/// earlier piece of the same recording ([`Memory::claim`]).
static HELD: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

/// Since the last line, of the work held in [`ready`]: questions whether a
/// page is the title's ([`Memory::possible`]) and nanoseconds in its two
/// parts (committed, write-watched); write-watch questions of
/// [`Memory::bring`] and nanoseconds; pages taken from title memory there and
/// nanoseconds; arenas made and nanoseconds (in [`ready`], and off it).
static FINE: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];

fn fine(i: usize, n: u64, since: std::time::Instant) {
    use std::sync::atomic::Ordering::Relaxed;
    FINE[i].fetch_add(n, Relaxed);
    FINE[i + 1].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
}

/// The stages of [`ready`] held, as timed ([`Held_::mark`]).
const STAGE_NAMES: [&str; 11] = [
    "a new frame's looks",
    "new arenas",
    "constants named",
    "whether a page is the title's",
    "a packed structure",
    "every copy brought up for a root view",
    "a written view's 4 MiB",
    "a view's pages",
    "the heap's run of views",
    "every copy brought up",
    "the rest",
];
const REST: usize = 10;

/// Since the last line, per stage of [`ready`]: nanoseconds in all, and the
/// most in one call.
static STAGES: [[std::sync::atomic::AtomicU64; 2]; 11] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 11];

/// Times one [`ready`] from asking for the lock to letting go of it, and the
/// stages held.
#[allow(non_camel_case_types)]
struct Held_ {
    asked: std::time::Instant,
    got: std::time::Instant,
    last: std::time::Instant,
    stages: [u64; 11],
}

impl Held_ {
    fn begin(asked: std::time::Instant) -> Held_ {
        let got = std::time::Instant::now();
        Held_ { asked, got, last: got, stages: [0; 11] }
    }

    /// The time since the last mark was spent in `stage`.
    fn mark(&mut self, stage: usize) {
        let now = std::time::Instant::now();
        self.stages[stage] += now.duration_since(self.last).as_nanos() as u64;
        self.last = now;
    }
}

impl Drop for Held_ {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let waited = self.got.duration_since(self.asked).as_nanos() as u64;
        let held = self.got.elapsed().as_nanos() as u64;
        HELD[0].fetch_add(1, Relaxed);
        HELD[1].fetch_add(waited, Relaxed);
        HELD[2].fetch_add(held, Relaxed);
        HELD[3].fetch_max(waited, Relaxed);
        HELD[4].fetch_max(held, Relaxed);
        self.mark(REST);
        for (s, &ns) in STAGES.iter().zip(&self.stages) {
            if ns != 0 {
                s[0].fetch_add(ns, Relaxed);
                s[1].fetch_max(ns, Relaxed);
            }
        }
    }
}

/// For the frame-rate line: how long title memory by address was waited for
/// and held ([`ready`]).
pub(crate) fn line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let h: Vec<u64> = HELD.iter().map(|s| s.swap(0, Relaxed)).collect();
    if h[0] == 0 {
        return;
    }
    tracing::info!(
        "title memory by address, per frame: {:.0} dispatches made it ready, waiting {:.2} ms for its lock and holding it {:.2} ms (all threads); the longest wait {:.2} ms, hold {:.2} ms; {:.1} lists brought every copy up; the pages refused were cleared in {} of {} frames (VICTORY_BVH_KEEP_REFUSED); {:.0} left to an earlier piece of a split list",
        h[0] as f64 / frames,
        h[1] as f64 / 1e6 / frames,
        h[2] as f64 / 1e6 / frames,
        h[3] as f64 / 1e6,
        h[4] as f64 / 1e6,
        h[5] as f64 / frames,
        h[6],
        h[7],
        h[8] as f64 / frames
    );
    let stages: Vec<String> = STAGES
        .iter()
        .zip(STAGE_NAMES)
        .map(|(s, name)| {
            let (all, most) = (s[0].swap(0, Relaxed), s[1].swap(0, Relaxed));
            format!("{name} {:.2} ({:.1})", all as f64 / 1e6 / frames, most as f64 / 1e6)
        })
        .collect();
    tracing::info!("title memory by address held, ms per frame (the most in one call): {}", stages.join("; "));
    let f: Vec<u64> = FINE.iter().map(|s| s.swap(0, Relaxed)).collect();
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    tracing::info!(
        "title memory by address held, per frame: {:.1} pages asked whether the title's, {:.2} ms committed + {:.2} ms write-watched; \
         {:.1} write-watch questions bringing pages, {:.2} ms; {:.1} pages taken from title memory, {:.2} ms; \
         {:.2} arenas made held, {:.2} ms; {:.2} made ahead, {:.2} ms (VICTORY_BVH_ARENAS_AHEAD)",
        f[0] as f64 / frames,
        ms(f[1]),
        ms(f[11]),
        f[2] as f64 / frames,
        ms(f[3]),
        f[4] as f64 / frames,
        ms(f[5]),
        f[6] as f64 / frames,
        ms(f[7]),
        f[8] as f64 / frames,
        ms(f[9])
    );
}

/// `list` translates piece `index` of `recording` (by address), which is
/// split into lists of ours translated at once and run in order: what an
/// earlier piece made ready is not made ready again ([`Memory::claim`]).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn piece(list: &HostList, recording: usize, index: usize) {
    if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let frame = crate::frame::current();
        m.pieces.insert(std::ptr::from_ref(list) as usize, (recording, index, frame));
    }
}

/// The pieces of `recording` are translated ([`piece`]).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn pieces_done(recording: usize) {
    if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.pieces.retain(|_, &mut (r, ..)| r != recording);
        m.claimed.remove(&recording);
    }
}

/// Frames a split recording's pieces are known at most ([`piece`]).
const PIECE_FRAMES: u64 = 16;

/// Arenas made ahead ([`Memory::ahead`]): their memory and copy. Making one
/// held the lock 20 to 70 ms as the world appeared and at camera cuts, three
/// or four in a row (run h34), with every list that builds waiting.
static AHEAD: Mutex<Vec<(usize, Arc<Shadow>)>> = Mutex::new(Vec::new());
const AHEAD_MOST: usize = 1;
static MAKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_BVH_ARENAS_AHEAD=1`: arenas are made ahead ([`Memory::ahead`]);
/// otherwise when needed, holding the lock. Off: making one elsewhere held
/// Wine's lock over all virtual memory meanwhile, and the questions asked
/// holding ours waited for it (a page's committed question 6 -> 52 us, its
/// write watch 37 -> 108 us in the heaviest frame; no gain, run h35).
fn arenas_ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_ARENAS_AHEAD").is_some_and(|v| v == "1"))
}

/// `VICTORY_BVH_ASK_RUNS=0`: whether pages are the title's is asked a page
/// at a time ([`Memory::ask_ahead`]).
fn ask_runs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_ASK_RUNS").is_none_or(|v| v != "0"))
}

/// Upload memory for an arena, and its copy.
fn make_arena() -> Option<(usize, Arc<Shadow>)> {
    let at = crate::upload::reserve(ARENA as usize)?;
    let shadow = crate::shadow::by_address(at as u64, ARENA)?;
    Some((at, shadow))
}

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        // 16 MiB [copy, offset] directory + 16 MiB parallel 64-bit host page GPU VA table.
        let bytes = u64::from(MEMORY_PAGES) * 16;
        // Zeroed, and watched for writes as the title's memory is.
        let entries = crate::upload::reserve(bytes as usize)?;
        let directory = crate::shadow::by_address(entries as u64, bytes)?;
        crate::host::name(&directory.buffer, || "title memory by address: directory".into());
        let (faults, data) = host.shared_buffer(u64::from(MEMORY_FAULTS) * 4)?;
        crate::host::name(&faults, || "title memory by address: faults".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, MEMORY_FAULTS as usize * 4) };
        // SAFETY: a live buffer.
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: (entries as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            copies: Vec::new(),
            copy_vas: Vec::new(),
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: HashMap::new(),
            order: Vec::new(),
            sweep: 0,
            windows: 0,
            packed: HashMap::new(),
            packed_order: Vec::new(),
            packed_sweep: 0,
            free: Vec::new(),
            open: Default::default(),
            faulted: 0,
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            refused_since: 0,
            pieces: HashMap::new(),
            claimed: HashMap::new(),
            known: (0, 0),
            stats: Stats::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
            #[cfg(feature = "diagnostics")]
            trace: Default::default(),
        })
    }

    /// The directory's entry of `page`.
    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the directory.
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    /// The parallel 64-bit host GPU VA entry of `page` (at `MEMORY_VA_OFFSET`).
    fn va_entry(&self, page: u64) -> *mut u64 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the second half of the 32 MiB directory buffer.
        unsafe {
            self.directory
                .0
                .cast::<u8>()
                .add(MEMORY_VA_OFFSET as usize)
                .cast::<u64>()
                .add(page as usize)
        }
    }

    /// Writes both the parallel 64-bit host GPU VA entry and the `[copy, offset]`
    /// directory entry for `page`.
    fn set_page(&self, page: u64, n: usize, offset: u64, read_only: bool) {
        let page_va = self.copy_vas[n].wrapping_add(offset);
        // Hardware BVH nodes require 64-byte alignment; bit 0 = 1 signals
        // mapped-but-unaligned so the shader takes its software fallback.
        let encoded_va = if page_va & 63 == 0 { page_va } else { 1 };
        // SAFETY: inside the directory, under the mutex.
        unsafe { self.va_entry(page).write_volatile(encoded_va) };
        if read_only {
            close(self.entry(page), n, offset);
        } else {
            fill(self.entry(page), n, offset);
        }
    }

    /// The place in `copies` of the copy that holds `page`, if one does.
    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        // SAFETY: an entry of the directory.
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    /// Whether the work `key` names ([`HostList::first_use`], asked first) is
    /// to be done for `list`: unless `list` is a piece of a split recording
    /// ([`piece`]) and an earlier piece, or this one's list before a cut, did
    /// it. Those run before it, and the work is of title memory for the
    /// frame, or deferred to their submission.
    fn claim(&mut self, list: &HostList, key: usize) -> bool {
        if self.pieces.is_empty() {
            return true;
        }
        let Some(&(recording, index, _)) = self.pieces.get(&(std::ptr::from_ref(list) as usize)) else {
            return true;
        };
        let claims = self.claimed.entry(recording).or_default();
        match claims.get_mut(&key) {
            Some(by) if *by <= index => {
                HELD[8].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }
            Some(by) => {
                *by = index;
                true
            }
            None => {
                claims.insert(key, index);
                true
            }
        }
    }

    /// Whether `page` can be given a place: in the directory, not turned down
    /// this frame, and the title's GPU memory. (A shader's pointer, or a
    /// constant taken for an address, may be anything.)
    fn possible(&mut self, page: u64) -> bool {
        // Not the last entry: addresses past the directory read it, and it
        // stays empty.
        if page < 0x1_0000 || page >= u64::from(MEMORY_PAGES) - 1 || self.refused.contains(&page) {
            return false;
        }
        if (self.known.0..self.known.1).contains(&page) {
            return true;
        }
        let at = (page * PAGE) as usize;
        let asked = std::time::Instant::now();
        let committed = crate::texture::committed(at as *const u8, PAGE as usize);
        fine(0, 1, asked);
        let watched = std::time::Instant::now();
        let ours = committed && crate::watch::writes(at, at + PAGE as usize, true).is_some();
        FINE[11].fetch_add(watched.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    /// Gives a copy a number, if one is left.
    fn number(&mut self, shadow: Arc<Shadow>) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        if self.copies.len() >= COPIES as usize {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(COPIES, "title memory by address: no number left for another copy; its pages read zeros"));
            return None;
        }
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        // SAFETY: a live buffer.
        let gpu_va = unsafe { shadow.buffer.GetGPUVirtualAddress() };
        self.copies.push(shadow);
        self.copy_vas.push(gpu_va);
        let n = self.copies.len() - 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    /// Gives `page` a place, if it has none and the memory is the title's;
    /// whether it has one then.
    fn map(&mut self, page: u64) -> bool {
        if self.copy_of(page).is_some() {
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return false;
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            let Some(n) = self.number(shadow.clone()) else {
                return false;
            };
            // Every page the copy holds whole, not only the one asked for.
            // shortcut: a page of a title buffer inside this one that has a
            // copy of its own is given this copy too.
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    let p = at / PAGE;
                    // SAFETY: an entry of the directory.
                    if unsafe { self.entry(p).read() } == 0 {
                        self.set_page(p, n, at - first, true);
                    }
                    at += PAGE;
                }
            }
            // SAFETY: as above.
            if unsafe { self.entry(page).read() } == 0 {
                self.set_page(page, n, start - shadow.span().0, true);
            }
            return true;
        }
        // Small title buffers in it: what the builder stores in them comes
        // back, so title memory itself.
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            if let Some(shadow) = crate::shadow::by_address(start, PAGE)
                && let Some(n) = self.number(shadow)
            {
                self.windows += 1;
                self.set_page(page, n, 0, false);
                return true;
            }
            return false;
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, "title memory by address: no more pages are taken; others read zeros"));
            return false;
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        true
    }

    /// Another arena's pages.
    fn another(&mut self) -> bool {
        let ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let (at, shadow) = match ahead {
            Some(made) => made,
            None => {
                let making = std::time::Instant::now();
                let Some(made) = make_arena() else {
                    return false;
                };
                fine(6, 1, making);
                made
            }
        };
        let Some(n) = self.number(shadow) else {
            return false;
        };
        self.arenas.push((n, at));
        // The lowest first.
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    /// With [`AHEAD`]: when it runs low on free pages, another arena is made
    /// on a thread of its own, off the lock.
    fn ahead(&self) {
        use std::sync::atomic::Ordering::{AcqRel, Relaxed};
        let low = self.free.len() < 2 * SPARE && self.pages.len() + self.free.len() + 2 * (ARENA / PAGE) as usize <= MOST;
        if !low || !arenas_ahead() || AHEAD.lock().unwrap_or_else(|e| e.into_inner()).len() >= AHEAD_MOST || MAKING.swap(true, AcqRel) {
            return;
        }
        let spawned = std::thread::Builder::new().name("victory-arenas".into()).spawn(|| {
            let making = std::time::Instant::now();
            if let Some(made) = make_arena() {
                fine(8, 1, making);
                AHEAD.lock().unwrap_or_else(|e| e.into_inner()).push(made);
            }
            MAKING.store(false, std::sync::atomic::Ordering::Release);
        });
        if spawned.is_err() {
            MAKING.store(false, Relaxed);
        }
    }

    /// `page` is held at `at` in the arena that is `copy`.
    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false });
        self.order.push(page);
        let offset = at as u64 - self.copies[copy].span().0;
        self.set_page(page, copy, offset, false);
    }

    /// The packed structure at `address` is gone: the pages it alone had are
    /// given back.
    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            let Some(held) = self.pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            if held.owners == 0 && held.theirs {
                self.free.push((held.copy, held.at));
                self.pages.remove(&page);
                // SAFETY: entries of the directory, under the mutex.
                unsafe {
                    self.va_entry(page).write_volatile(0);
                    self.entry(page).write_volatile(0);
                }
            }
        }
        self.stats.gone += 1;
    }

    /// `VICTORY_BVH_KEEP_REPLACED=1`: the packed structure at `address` gave
    /// way to another one at the same address ([`Memory::land`]): as
    /// [`Memory::gone`], but its pages stay where they are, and the new
    /// structure takes them as they are.
    ///
    /// Given back and placed again, they would go to other places in the
    /// arenas (the free list hands them out last-in first), while the
    /// submission that lands the new structure has asked the write watch
    /// already: the card's directory would still name the old places when
    /// the builder unpacks the new structure there, and its packed bytes
    /// would go up to the new places, where nothing unpacks them again. Rays
    /// then walk packed bytes as nodes. Port of VIctory-NVIDIA `49269a7`.
    fn replaced(&mut self, address: u64) {
        self.stats.replaced += 1;
        if !keep_replaced() {
            return self.gone(address);
        }
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            if let Some(held) = self.pages.get_mut(&page) {
                held.owners = held.owners.saturating_sub(1);
            }
        }
        self.stats.gone += 1;
    }

    /// Whether the packed structure at `address` is still in title memory.
    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    /// Looks at some of the pages and packed structures again.
    fn look_again(&mut self) {
        for _ in 0..self.order.len().div_ceil(SWEEP) {
            self.sweep = (self.sweep + 1) % self.order.len();
            let page = self.order[self.sweep];
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            } else {
                self.order.swap_remove(self.sweep);
                if self.order.is_empty() {
                    break;
                }
            }
        }
        for _ in 0..self.packed_order.len().div_ceil(SWEEP) {
            self.packed_sweep = (self.packed_sweep + 1) % self.packed_order.len();
            let address = self.packed_order[self.packed_sweep];
            if !self.packed.contains_key(&address) {
                self.packed_order.swap_remove(self.packed_sweep);
                if self.packed_order.is_empty() {
                    break;
                }
            } else if !self.there(address) {
                self.gone(address);
            }
        }
    }

    /// A dispatch of the builder was given `address` to write: if it is in a
    /// title buffer's copy, stores by address reach that from here on.
    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        // (Its pages hold what the CPU writes beside the builder's scratch.)
        self.copies[n].keep_stores();
        let (first, len) = self.copies[n].span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if self.copy_of(page) == Some(n) {
                self.set_page(page, n, page * PAGE - first, false);
            }
        }
    }

    /// [`Memory::map`] of the pages of `[address, address + len)`, up to the
    /// first that is not the title's, and what the title wrote there since
    /// they were taken goes into the arenas.
    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let ahead = self.ask_ahead(first, (address + len.max(1)).div_ceil(PAGE));
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.known = (0, 0);
        self.bring_with(first, end, ahead);
    }

    /// Where a page of `[first, end)` has no place yet: one question for the
    /// run whether it is all the title's ([`Memory::possible`] asks a page at
    /// a time), and if it is, the write watch's answer, for
    /// [`Memory::bring_with`] to take the pages by. A page's questions cost 6
    /// to 50 us (committed) and 37 to 110 us (watched) under Wine with the
    /// lock held, and bringing it asked the watch again: 700 to 1,400 pages a
    /// frame as the world appeared, 230 ms (run h35).
    /// `VICTORY_BVH_ASK_RUNS=0`: a page at a time, as before.
    fn ask_ahead(&mut self, first: u64, end: u64) -> Option<(u64, Vec<(usize, u64)>)> {
        if !ask_runs()
            || first < 0x1_0000
            || end <= first
            || end >= u64::from(MEMORY_PAGES) - 1
            || (first..end).all(|page| self.copy_of(page).is_some())
            || (first..end).any(|page| self.refused.contains(&page))
        {
            return None;
        }
        let (at, len) = ((first * PAGE) as usize, ((end - first) * PAGE) as usize);
        let asked = std::time::Instant::now();
        let committed = crate::texture::committed(at as *const u8, len);
        fine(0, 1, asked);
        if !committed {
            return None;
        }
        let watched = std::time::Instant::now();
        let answer = crate::watch::writes(at, at + len, true);
        FINE[11].fetch_add(watched.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        if answer.is_some() {
            self.known = (first, end);
        }
        answer
    }

    /// Takes the pages `[first, end)` that are in arenas from title memory
    /// where it wrote them.
    fn bring(&mut self, first: u64, end: u64) {
        self.bring_with(first, end, None);
    }

    /// [`Memory::bring`], with the write watch's answer for the pages if it
    /// was just asked ([`Memory::ask_ahead`]).
    fn bring_with(&mut self, first: u64, end: u64, ahead: Option<(u64, Vec<(usize, u64)>)>) {
        // Once a frame: the builder names the same pages list after list.
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        let started = std::time::Instant::now();
        let answer = match ahead {
            Some(answer) => Some(answer),
            None => {
                let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
                fine(2, 1, started);
                answer
            }
        };
        let taking = std::time::Instant::now();
        let mut taken = 0;
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            taken += 1;
            let shadow = &self.copies[held.copy];
            let base = held.at - shadow.span().0 as usize;
            let mut title = [0u8; PIECE];
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                // SAFETY: a page of an arena of ours, under the mutex.
                let ours = unsafe { std::slice::from_raw_parts_mut((held.at + piece) as *mut u8, PIECE) };
                self.stats.changed += merge(&title, ours, never) as u64 * 4;
            }
            if never {
                shadow.resend(base, base + PAGE as usize);
            }
        }
        fine(4, taken, taking);
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    /// The bytes of a packed structure title memory has at `address` by now,
    /// and its first two dwords.
    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    /// At the submission of a list whose builder dispatch was given `address`
    /// outside buffers, in the order of its copies: what title memory has
    /// there now goes up. When the dispatch is recorded it may not be there
    /// yet: the title's queue waits for its streaming. (Nothing is asked of
    /// the write watch here: the submission's asking stands.)
    fn land(&mut self, address: u64) {
        let page = address / PAGE;
        if !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize) {
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            // Anything else: what came since its page was first taken.
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false);
                }
            }
            return;
        };
        if let Some(known) = self.packed.get_mut(&address) {
            let soon = known.frame + AGAIN >= self.frame;
            known.frame = self.frame;
            if known.header == header && soon {
                return;
            }
            if known.header != header {
                self.replaced(address);
            }
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            self.packed.insert(address, Packed { frame: self.frame, len, header });
            self.packed_order.push(address);
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                }
            }
            self.stats.packed_bytes += len;
        }
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            self.take(page, from as usize, to as usize, true);
        }
        self.stats.packed += 1;
    }

    /// A place in an arena for a page of committed title memory, at a
    /// submission: only one there is already (the list brings up the arenas
    /// it knew when it was recorded).
    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        crate::watch::wrote(self.entry(page) as usize, 8);
        crate::watch::wrote(self.va_entry(page) as usize, 8);
        self.take(page, 0, PAGE as usize, true);
        true
    }

    /// Bytes `from..to` of `page` from title memory into its arena's page, at
    /// a submission; `whole`: sent whether they differ from those last taken
    /// or not.
    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool) {
        let Some(held) = self.pages.get(&page) else { return };
        let shadow = &self.copies[held.copy];
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut at = from;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), (page as usize * PAGE as usize + at) as *const u8, n, false);
            // SAFETY: a page of an arena of ours, under the mutex.
            let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
            if *ours != title[..n] {
                ours.copy_from_slice(&title[..n]);
                crate::watch::wrote(held.at + at, n);
            }
            at += n;
        }
        if whole {
            shadow.resend(base + from, base + to);
        }
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing,
            // a number missed now is written again next frame.
            let at = unsafe { self.faults.1.add(i) };
            // SAFETY: as above.
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(u64::from(page));
                // SAFETY: as above.
                unsafe { at.write_volatile(0) };
            }
        }
        if pages.is_empty() {
            return;
        }
        pages.sort_unstable();
        let mut made = 0;
        let all = faults_all();
        for &page in &pages {
            self.stats.distinct.insert(page);
            if self.copy_of(page).is_some() {
                continue;
            }
            if made < FAULTS && self.faulted < all {
                if self.map(page) {
                    made += 1;
                    self.faulted += 1;
                    self.bring(page, page + 1);
                }
            } else {
                self.stats.left += 1;
            }
        }
        self.stats.faults += pages.len() as u64;
        // The first frames that leave pages without a copy: all of them, and
        // which of them hold a packed structure's first bytes or lie in a
        // title buffer (to tell walked structures from stray pointers).
        static WHOLE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if made < pages.len() && self.faulted >= faults_all() && WHOLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
            let mut text = String::new();
            for &page in pages.iter().filter(|&&p| self.copy_of(p).is_none()) {
                let at = page * PAGE;
                let committed = crate::texture::committed(at as *const u8, PAGE as usize);
                let buffer = crate::shadow::in_buffer(at, 1).is_some();
                let packed = committed && self.packed_at(at).is_some();
                text += &format!(" {at:#x}{}{}{}", if committed { "" } else { "?" }, if buffer { "b" } else { "" }, if packed { "p" } else { "" });
            }
            tracing::warn!(frame = self.frame, "title memory by address: pages left without a copy by the bounds (?: not committed, b: in a title buffer, p: a packed structure there):{text}");
        }
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if said < 40 || said.is_multiple_of(100) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            tracing::warn!(
                frame = self.frame,
                pages = pages.len(),
                made,
                held = self.pages.len(),
                ?some,
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
            );
        }
    }

    /// The structures named in a list's upload memory around `address`
    /// (instances of a top-level build: a structure's address is their last
    /// 8 bytes): the first page of each.
    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        // SAFETY: the block is handed out and stays mapped; the title wrote
        // it before it recorded the dispatch.
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
            }
        }
    }

    /// A small title buffer whose results come back, if its pages are
    /// windows of title memory itself (or a copy of the buffer's own).
    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copies[k].refresh(list, at, n);
                self.copies[k].gpu_writes(list, at, n);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    /// Every copy is brought up to date when `list` is submitted, after what
    /// it deferred so far (once until a copy of the title's intervenes).
    fn bring_up(&self, list: &HostList) {
        let (start, len) = self.directory.1.span();
        self.directory.1.refresh(list, start, len);
        for shadow in &self.copies {
            let (start, len) = shadow.span();
            shadow.refresh(list, start, len);
        }
    }

    /// Every ten seconds or so, what was used.
    fn report(&mut self) {
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        tracing::info!(
            "title memory by address: {} pages ({} MB) in {} arenas, {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms; {} windows; since the last line {} KB of packed structures came and {} of them went ({} replaced), \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; \
             since the last line {} different pages faulted, {:.1} a frame left without a copy by the bounds ({} in all)",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            self.copies.len(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.replaced,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.faulted,
            s.distinct.len(),
            s.left as f64 / frames,
            faults_all()
        );
        // Where the copies shaders walk lie: a read of the PC's memory
        // crosses the bus.
        let in_pc = |shadow: &Arc<Shadow>| {
            let mut props = D3D12_HEAP_PROPERTIES::default();
            // SAFETY: a live committed buffer.
            unsafe { shadow.buffer.GetHeapProperties(Some(&mut props), None) }.is_ok()
                && props.Type != D3D12_HEAP_TYPE_DEFAULT
                && !(props.Type == D3D12_HEAP_TYPE_CUSTOM && props.MemoryPoolPreference == D3D12_MEMORY_POOL_L1)
        };
        let arena = |n: usize| self.arenas.iter().any(|a| a.0 == n);
        let (mut pc, mut pc_mb, mut pc_arenas) = (0, 0u64, 0);
        for (n, shadow) in self.copies.iter().enumerate() {
            if in_pc(shadow) {
                pc += 1;
                pc_mb += shadow.span().1 >> 20;
                pc_arenas += usize::from(arena(n));
            }
        }
        tracing::info!(
            "title memory by address: of the {} copies, {pc} in the PC's memory ({pc_mb} MB; arenas {pc_arenas} of {})",
            self.copies.len(),
            self.arenas.len()
        );
        self.stats.from = Some((now, self.frame));
    }
}

/// A list with this key ([`HostList::used`]) asks the builder for sizes.
const SIZES: usize = usize::MAX - (9 << 33);

/// Whether a submission that asks for the sizes of structures is waited for,
/// and landed, before the title goes on (`VICTORY_BVH_SIZES_WAIT=1`; off).
///
/// Off: it does not help. In run light-15, with it, 33 of 154 copies had the
/// slot's old size still (all of them recorded one frame after the size was
/// asked for) against 53 of 230 in light-11, 48 of 275 dynamic structures
/// were good, and the title asks in every frame, so every frame waits (109 ms
/// against 90). The title reads the slot before our submission of the asking
/// list is through, or reads it for another purpose; not known.
///
/// The title asks for a new structure's compacted size (a program of one
/// thread stores it into a small buffer), reads it a frame or two later
/// without looking whether it is there, takes memory of that size and copies
/// the structure into it. With submissions that land up to two frames late it
/// read what the slot held before, some other structure's size, and the copy
/// wrote over its neighbours: of 230 such copies of run light-11, 99 were
/// asked for two frames earlier and landed in that frame, none of those with
/// the right size.
fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a dispatch of the builder is its program of a structure's size:
/// one thread, the structure's address and what to store (1: the compacted
/// size) as constants, a small title buffer to store into.
fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1..=3, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

/// `VICTORY_BVH_SIZE_COPY=1` (off by default; after VIctory-NVIDIA
/// `1788f11`): the title's small buffer copies out of the builder's compacted
/// sizes take what the builder stored, not what title memory held at
/// submission (`HostList::late_size_copy`, `host/place.rs`). Only with the
/// builder on (`VICTORY_BVH_BUILDER=1`): nothing stores sizes otherwise.
pub(crate) fn size_copies() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_BVH_SIZE_COPY").is_some_and(|v| v == "1")
            && std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")
    })
}

/// The 4 KiB pages the builder's size programs store in ([`size_copies`]).
static SIZE_PAGES: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());

/// Whether `[at, at + len)` lies in pages the builder's size programs store in.
pub(crate) fn in_size_pages(at: u64, len: u64) -> bool {
    let pages = SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    len > 0 && (at / 4096..=(at + len - 1) / 4096).all(|p| pages.contains(&p))
}

/// With [`size_copies`]: small title copies that could not be placed, put
/// behind their list (`late`) or left at submission; a "bvh size copy" line
/// now and then.
pub(crate) fn size_copy_counted(late: bool) {
    static COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
    use std::sync::atomic::Ordering::Relaxed;
    let n = COUNTS[usize::from(late)].fetch_add(1, Relaxed) + 1;
    if late && (n.is_power_of_two() || n.is_multiple_of(5000)) {
        tracing::info!(
            "bvh size copy: {n} small copies out of the builder's sizes done behind their list, {} other small copies left at submission, {} size pages",
            COUNTS[0].load(Relaxed),
            SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner()).len()
        );
    }
}

/// `VICTORY_BVH_KEEP_REPLACED=1` (off by default): a packed structure
/// replaced at the same address keeps its pages.
fn keep_replaced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_BVH_KEEP_REPLACED").is_ok_and(|v| v.trim() == "1"))
}

/// Whether one of `lists` asks for sizes.
pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

/// [`fill`] of a page stores by address do not reach.
fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

/// The offset first: a shader that sees the number sees it too.
fn fill(entry: *mut u32, n: usize, offset: u64) {
    // SAFETY: an entry of the directory, under the mutex.
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
}

/// The bytes of a packed structure whose first two dwords these are: the
/// version (6) with the marks of a bottom level and of one that is packed,
/// and its size unpacked in 64-byte nodes.
fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    // The header counts its nodes of 64 bytes without the last one: the
    // builder's own program of a structure's size stores one more.
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

/// Puts what `title` holds into `ours` (what was last taken): the dwords that
/// differ. How many.
fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.chunks_exact(4).zip(ours.chunks_exact_mut(4)) {
        if t != o {
            o.copy_from_slice(t);
            changed += 1;
        }
    }
    changed
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name is made ready (`addresses`: its root views, of them
/// `written` those it writes; `constants`: its root constants, see the
/// module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted. None if the host cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let asked = std::time::Instant::now();
    let locking = crate::timeline::span("memory: waiting for its lock");
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    locking.end();
    let mut timing = Held_::begin(asked);
    let mut stage = crate::timeline::span("memory held: a new frame's looks");
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        let (ranges, overflow) = std::mem::take(&mut *MOVED.lock().unwrap_or_else(|e| e.into_inner()));
        if !keep_refused() || overflow || frame.wrapping_sub(m.refused_since) >= REFUSED_FRAMES {
            m.refused.clear();
            m.refused_since = frame;
            HELD[6].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if !ranges.is_empty() && !m.refused.is_empty() {
            m.refused.retain(|page| !ranges.iter().any(|&(first, end)| (first..end).contains(page)));
        }
        HELD[7].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !m.pieces.is_empty() {
            // (A split whose pieces were never all done: its lists of ours
            // go to other recordings.)
            m.pieces.retain(|_, p| frame.wrapping_sub(p.2) < PIECE_FRAMES);
            let pieces = &m.pieces;
            m.claimed.retain(|r, _| pieces.values().any(|p| p.0 == *r));
        }
        m.take_faults();
        m.look_again();
        m.report();
        #[cfg(feature = "diagnostics")]
        m.trace.look(frame);
    }
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        m.trace.dispatch(frame, list, addresses, written, constants, threads);
    }
    let builds = use_ != Use::Reads;
    if builds && sizes_wait() && asks_size(written, constants, threads) {
        list.first_use(SIZES);
    }
    if builds && size_copies() && asks_size(written, constants, threads) {
        SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner()).insert(written[0] / 4096);
    }
    timing.mark(0);
    stage.next("memory held: new arenas");
    while builds && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {}
    if builds {
        m.ahead();
    }
    timing.mark(1);
    stage.next("memory held: pages named");
    m.stats.uses[usize::from(builds)] += 1;
    // Once per list and page named: the builder dispatches hundreds of times
    // a frame with the same arguments.
    const READ: usize = usize::MAX - 0x6d;
    let named = |m: &mut Memory, kind: usize, at: u64| {
        let key = usize::MAX - (kind << 26) - (at / PAGE) as usize;
        list.first_use(key) && m.claim(list, key)
    };
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units (the builder's alone). A constant that only
    // looks like one names memory nothing reads; one that is not the title's
    // memory is refused.
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    let constants_span = crate::timeline::span("memory held: constants named");
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            let at = u64::from(c) | u64::from(high) << 32;
            if named(m, 1, at) {
                m.ready(at, 1);
            }
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            let at = u64::from(c) << 8;
            if named(m, 1, at) {
                m.ready(at, 1);
            }
        }
    }
    constants_span.end();
    timing.mark(2);
    let mut came = [held(m) - before, 0, 0, 0];
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        timing.mark(REST);
        // (Several structures to a page.)
        let mut packed = false;
        let root_key = usize::MAX - (3 << 33) - (at >> 8) as usize;
        let root = builds && list.first_use(root_key) && crate::shadow::in_buffer(at, 1).is_none();
        if root && m.claim(list, root_key) && {
            let _possible = crate::timeline::span("memory held: whether a page is the title's");
            timing.mark(REST);
            let possible = m.possible(at / PAGE);
            timing.mark(3);
            possible
        } {
            // What it needs, as far as it is known now; the rest when the
            // list is submitted ([`Memory::land`]).
            let packing = crate::timeline::span("memory held: a packed structure");
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                let (first, end) = (at / PAGE, (at + len - 1) / PAGE + 1);
                let ahead = m.ask_ahead(first, end);
                for page in first..end {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && new
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs = true;
                    }
                }
                m.known = (0, 0);
                m.bring_with(first, end, ahead);
            }
            packing.end();
            timing.mark(4);
            list.defer_host(move || {
                if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    m.land(at);
                }
            });
            let _bringing = crate::timeline::span("memory held: every copy brought up, for a root view");
            m.bring_up(list);
            timing.mark(5);
        }
        timing.mark(REST);
        let written_key = usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize;
        if builds && written.contains(&at) && list.first_use(written_key) {
            let _built = crate::timeline::span("memory held: a written view's 4 MiB");
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && list.first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            if m.claim(list, written_key) {
                m.opens(at);
                if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                    #[cfg(feature = "diagnostics")]
                    {
                        let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                        (built.1, built.2) = (frame, built.2 + 1);
                    }
                    let before = held(m);
                    m.ready(at, BUILT);
                    came[1] += held(m).saturating_sub(before);
                }
            }
            timing.mark(6);
        }
        if packed || !named(m, 2, at) {
            continue;
        }
        let _viewed = crate::timeline::span("memory held: a view's pages");
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                m.named_in_upload(at);
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                m.ready(at, if builds { VIEW } else { PAGE });
                came[2] += held(m).saturating_sub(before);
            }
        }
        timing.mark(7);
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    stage.next("memory held: the heap's run of views");
    let key = std::ptr::from_ref(heap) as usize;
    let (base, made) = match m.heaps.get(&key) {
        Some(&run) => run,
        None => {
            // Held for the heap's life: not given back with a list's slots.
            let base = heap.dynamic(COPIES + 1)?;
            // Every slot of the run: a number shows no view of another kind.
            for n in 0..=COPIES {
                heap.null_raw_uav_at(base + n);
            }
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
    }
    m.heaps.insert(key, (base, m.copies.len() as u32));
    timing.mark(8);
    // Every copy by every list that has come to by-address memory, whoever
    // numbered it: an arena another list made while this one was being
    // recorded was brought up to date by that list's submission alone, which
    // may run after this one's (structures unpacked from zeros, and then
    // written over by the arena's first upload: in frames that stream much in
    // half of them, run light-8).
    stage.next("memory held: every copy brought up");
    let first_read = list.first_use(READ);
    if list.first_use(usize::MAX - (6 << 33) - m.copies.len()) {
        m.bring_up(list);
        HELD[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    timing.mark(9);
    stage.next("memory held: the rest");
    if first_read {
        list.keep(&m.faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        {
            let frame = m.frame;
            m.dump.walked(frame, addresses);
        }
    }
    let directory = &m.directory.1;
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        faults: m.faults.2,
        base,
    })
}

/// `VICTORY_BVH_TRACE=1`: the sizes the builder is asked for (its program of
/// one thread that stores a structure's compacted size) and when title memory
/// has them, and the copies to a place of that size.
#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;

    #[derive(Default)]
    pub(super) struct Trace {
        /// Frame, where the size goes, the structure, what title memory had.
        asked: Vec<(u64, u64, u64, u64)>,
        /// By structure, what its size was when last seen to change.
        sizes: HashMap<u64, (u64, u64)>,
        said: u32,
    }

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_TRACE").is_some_and(|v| v == "1"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said < 6000 {
                tracing::info!("bvh trace: {text}");
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut gone = Vec::new();
            for i in 0..self.asked.len() {
                let (then, at, structure, was) = self.asked[i];
                let now = value(at);
                if now != was {
                    self.sizes.insert(structure, (now, frame));
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: {was:#x} -> {now:#x}"));
                } else if frame > then + 60 {
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: still {was:#x}"));
                }
            }
            for i in gone.into_iter().rev() {
                self.asked.swap_remove(i);
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            if !on() {
                return;
            }
            let _ = addresses;
            let list = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say(format!("frame {frame} list {list:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    self.asked.push((frame, at, structure, was));
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                let known = self.sizes.get(&from).copied();
                self.say(format!("frame {frame} list {list:x}: copies {from:#x} to {to:#x} constants {:x?}, its size was {known:x?}", &constants[..constants.len().min(4)]));
            }
        }
    }
}

/// `VICTORY_MEMORY_DUMP=<folder>`: when a file `go` appears there, the arenas
/// as the card holds them are copied out and written (`arena-<n>.bin`), with
/// `pages.txt` (title page, arena, offset) and the structures the walking
/// programs were given: to look at the structures offline.
#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        /// Structures the walking programs were given: the first and the
        /// last frame, how often (to tell the ones walked at the dump).
        walked: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// Views the builder was given to write outside buffers: the first
        /// and the last frame, how often.
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// The frame it is written at, and the copies.
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        done: bool,
    }

    impl Dump {
        pub(super) fn walked(&mut self, frame: u64, addresses: &[u64]) {
            if !self.done || self.due.is_some() {
                for &a in addresses {
                    if a == 0 || !self.walked.contains_key(&a) && self.walked.len() >= 4096 {
                        continue;
                    }
                    let e = self.walked.entry(a).or_insert((frame, frame, 0));
                    e.1 = frame;
                    e.2 += 1;
                }
            }
        }
    }

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer, not counted; the barrier is
                    // used while the buffer lives.
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        /// At a list's first use: the copies are recorded into it.
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for (a, (first, last, n)) in &self.dump.walked {
                    text += &format!("walked {a:#x} {first} {last} {n}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in &self.packed {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in &self.pages {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    // SAFETY: a mapping of an arena's bytes; the copies ran
                    // frames ago.
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                tracing::info!(arenas = copies.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, _) in &self.arenas {
                let buffer = &self.copies[n].buffer;
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                // SAFETY: an open list; live buffers of those sizes. The list
                // has not used the arena yet.
                unsafe {
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, 0, ARENA);
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        // A dword of it.
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        // Unpacked, a top level, another version, no size, too big.
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }
}
