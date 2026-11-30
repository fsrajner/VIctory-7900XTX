//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! What the title does (game_scarlett_master.exe, the routine at image
//! +0x1e86440, reached at its start): one `XMemVirtualAlloc` of the five
//! sizes it is given together (kind 0x42000: a reservation of 64 KiB
//! pages, flags 7: graphics memory below 4 GiB, 185 MB at 0x34310000 in
//! every run so far), split into five placeholders (`VirtualFree` with
//! `MEM_PRESERVE_PLACEHOLDER`), each turned into graphics memory of its own
//! protection (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and five
//! `XMemMapPhysicalPages`, in order, each from the next page of that one
//! array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. The title's 174 MB buffer at
//! 0x34e10000 (where its ring of constants lies, and what the skinning
//! passes write through one view of all of it) is in it; it is never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;

/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1"))
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
    /// Where in `heap` the title's `start` is (0 but in a section made of the
    /// card's heaps, `VICTORY_LINUX_GTT_POOL`).
    base: u64,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: regions opened, their bytes; title buffers and windows
/// placed; refused because the memory is not one stretch of a section,
/// not committed, refused by the host; regions forgotten because the title
/// mapped other pages there. Then, since the last line: fills read out of
/// ported memory on the CPU, their bytes, buffer copies on the CPU that
/// touch it, their bytes.
static STATS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

/// `VICTORY_PORT_BUFFERS=1`: also place contiguous-section title buffers above
/// 4 GiB in place (zero watch, zero protect, zero refresh, zero copy-back).
pub(crate) fn buffers_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_BUFFERS").is_ok_and(|v| v.trim() == "1"))
}

/// `VICTORY_PORT_WINDOWS=1` (with `VICTORY_PORT_BUFFERS=1`): windows of title
/// memory outside buffers above 4 GiB are placed too, where their pages are
/// the card's heaps or one stretch of a section; where not, a copy as before.
///
/// Why: with the GTT pool some 950 windows (4.5 GB) at the opening still had
/// copies in the card's memory, and the submitting thread brought them up to
/// date 7,000 times a frame (10-18 ms), 99 % of them finding nothing new.
/// Measured: worse (ab2 3 pairs 46 -> 54 ms a frame): most of those windows
/// are not section views (memory of the title's own, or its GPU address
/// space) and were refused all the same, and the 300 placed cost more than
/// their copies. Off.
pub(crate) fn windows_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_WINDOWS").is_ok_and(|v| v.trim() == "1"))
}

/// Whether `[at, at + len)` may be ported: below 4 GiB with `VICTORY_PORT_CONSTANTS=1`,
/// or contiguous-section title buffers above 4 GiB with `VICTORY_PORT_BUFFERS=1`
/// (windows too with `VICTORY_PORT_WINDOWS=1`).
pub(crate) fn wanted(at: u64, len: u64, window: bool) -> bool {
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    if len == 0 {
        return false;
    }
    if end <= LOW {
        on()
    } else {
        (!window || windows_on()) && buffers_on()
    }
}

fn section_view_coherent(device: &ID3D12Device) -> &'static Result<(), String> {
    static COHERENT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    COHERENT.get_or_init(|| crate::inplace::verify_section_view_coherent(device))
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    // Title memory that is the card's own heap (`VICTORY_LINUX_GTT_*`) is in
    // place whatever it holds and wherever it is: a host copy of it would have
    // nothing to watch it by (the host's write watch cannot follow the
    // driver's mapping) and be copied whole at every refresh.
    let in_heap = on() && crate::inplace::gtt_region(start as usize, len.max(1) as usize).is_some();
    if !in_heap && !wanted(start, len, window) {
        return None;
    }
    let host = crate::host::host()?;
    // Under Wine a heap opened on a section's view is known to get memory of
    // its own (the card reads zeros), so this probe fails there every time;
    // Wine's ways are checked where they are taken instead ([`open_region`]:
    // `open_at_home` asks the card per stretch, a view needs
    // `view_is_shared`). Probing here shut them out too.
    if !crate::pipeline::on_wine()
        && let Err(why) = section_view_coherent(&host.device)
    {
        let n = STATS[5].fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 {
            tracing::warn!(
                why = why.as_str(),
                "renderer port 1: opened section view heap is not coherent with CPU memory, falling back to host copies"
            );
        }
        return None;
    }
    match place_in(&host.device, start, len) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            let n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        // Scattered pages of a section made of the card's heaps
        // (`VICTORY_LINUX_GTT_POOL`): a reserved buffer whose tiles are those
        // pages, in the title's order.
        Err((3, _)) if let Some(placed) = tiled_for(&host.device, host.main_queue(), start, len) => {
            crate::inplace::counted(window, len);
            let n = STATS[13].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    n,
                    "renderer port 1: title memory in place over scattered pages of the card's heaps (VICTORY_LINUX_GTT_POOL, tiles)"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// [`place_for`]'s work: the region holding the pages of `[start, start +
/// len)`, opened if none does, and a buffer placed in it. `Err` with the
/// statistic to count and why.
pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let region = open_region(device, at, end)?;
            regions.push(region);
            let n = regions.len() - 1;
            let r = &regions[n];
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            bounds(&regions);
            n
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, region.base + (at - region.start), end - at).map_err(|e| (6, format!("no buffer placed in the region: {e}")))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap: region.heap.clone(), gpu, bias: start - at })
}

/// Title memory `[start, start + len)` in place over scattered pages
/// (`VICTORY_LINUX_GTT_POOL`): a reserved buffer over its 64 KiB pages, each
/// tile mapped to the page of the card's heaps the title shows there
/// ([`crate::inplace::pool_pages`]), on `queue` (the lists that use it run
/// there later). None if any page is not such a page, or the host refused.
///
/// What the title maps anew there lets the buffer go, as for every placed
/// one (`crate::inplace::title_memory_freeing`).
fn tiled_for(device: &ID3D12Device, queue: &ID3D12CommandQueue, start: u64, len: u64) -> Option<Placed> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let pages = crate::inplace::pool_pages(at as usize, (end - at) as usize)?;
    let mut made: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: end - at,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    // SAFETY: plain creation on a live device.
    unsafe { device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.ok()?;
    let buffer = made?;
    // One call per heap: its pages' tiles, each a region of one tile.
    let mut heaps: Vec<(ID3D12Heap, Vec<(u32, u32)>)> = Vec::new();
    for (i, (heap, tile)) in pages.into_iter().enumerate() {
        match heaps.iter_mut().find(|h| h.0 == heap) {
            Some(h) => h.1.push((i as u32, tile)),
            None => heaps.push((heap, vec![(i as u32, tile)])),
        }
    }
    for (heap, tiles) in &heaps {
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> = tiles.iter().map(|&(i, _)| D3D12_TILED_RESOURCE_COORDINATE { X: i, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes = vec![D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() }; tiles.len()];
        let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; tiles.len()];
        let starts: Vec<u32> = tiles.iter().map(|&(_, t)| t).collect();
        let counts = vec![1u32; tiles.len()];
        // SAFETY: a live reserved buffer and a live heap of ours; as many
        // regions of one tile as ranges of one tile, in arrays that live
        // through the call.
        unsafe {
            queue.UpdateTileMappings(
                &buffer,
                tiles.len() as u32,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                heap,
                tiles.len() as u32,
                Some(flags.as_ptr()),
                Some(starts.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Some(Placed { buffer, heap: heaps[0].0.clone(), gpu, bias: start - at })
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64) -> Result<Region, (usize, String)> {
    // Title memory that is the card's own heap, wherever it is
    // (`VICTORY_LINUX_GTT_HOME`, `VICTORY_LINUX_GTT_PRIVATE`).
    if let Some((title, len, heap)) = crate::inplace::gtt_region(at as usize, (end - at) as usize) {
        return Ok(Region { start: title as u64, end: (title + len) as u64, heap, base: 0 });
    }
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        return Err((3, format!("not one stretch of a section: {:?}", cover(at as usize, (end - at) as usize))));
    };
    // The whole stretch below 4 GiB (kept to what may be ported: the next buffer
    // in it finds the region made). Above 4 GiB, open only the requested buffer's
    // 64 KiB-aligned range so unused pages of a multi-GB section are not locked.
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if at >= LOW {
        offset += at - first;
        (first, bytes) = (at, end - at);
    } else {
        if first < LOW && first + bytes > LOW {
            bytes = LOW.saturating_sub(first);
        }
        if bytes > MOST {
            // Only what was asked for.
            offset += at - first;
            (first, bytes) = (at, end - at);
        }
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    if crate::pipeline::on_wine() {
        // The title's memory is the card's own heap there
        // (`VICTORY_LINUX_GTT_HOME`): nothing to open, nothing to check.
        if let Some((title, len, heap)) = crate::inplace::gtt_region(first as usize, bytes as usize) {
            tracing::info!(
                start = format_args!("{title:#x}"),
                len,
                "renderer port 1: a stretch of the title's graphics memory that is the card's own heap (VICTORY_LINUX_GTT_HOME)"
            );
            return Ok(Region { start: title as u64, end: (title + len) as u64, heap, base: 0 });
        }
        // The section is made of the card's heaps (`VICTORY_LINUX_GTT_POOL`):
        // the stretch is a part of one of them; a buffer placed there is the
        // title's bytes, nothing to open or check.
        if let Some((heap, base)) = crate::inplace::gtt_pool_heap(section, offset, bytes) {
            let n = STATS[0].load(Ordering::Relaxed);
            if n < 16 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{first:#x}"),
                    bytes,
                    base = format_args!("{base:#x}"),
                    "renderer port 1: a stretch of title memory that is a part of the card's heaps (VICTORY_LINUX_GTT_POOL)"
                );
            }
            return Ok(Region { start: first, end: first + bytes, heap, base });
        }
        // Under Wine the host opens a heap on a view with memory of its own
        // and says nothing: the card read zeros there, every frame black
        // (`crate::inplace::title_memory_home`, `docs/linux-wine.md`). The
        // heap is opened where the title has the pages, which the runtime
        // shows as memory of their own for this.
        if crate::inplace::at_home(first as usize, bytes as usize) {
            return open_at_home(device, first, bytes);
        }
        if !crate::inplace::view_is_shared(device) {
            return Err((5, "the host opens a heap on a view with memory of its own, and these pages are not shown as memory of their own (VICTORY_PORT_HOME)".to_owned()));
        }
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err((5, format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{section:#x}"),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{view:#x}"),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            // shortcut: the view stays mapped for good (the heap holds its
            // pages while anything names it).
            Ok(Region { start: first, end: first + bytes, heap, base: 0 })
        }
        Err(e) => {
            unmap();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// Under Wine: opens `[first, first + bytes)`, pages the runtime shows as
/// memory of their own, as a heap right there ([`open_region`]). No view of
/// ours: while the heap stands these pages must stay as they are (the runtime
/// tells before it takes them away, `crate::inplace::title_memory_home`, and
/// the guards leave them alone).
///
/// The host says yes also where it gave the heap memory of its own, so the
/// card is asked what it reads there. It read zeros in 3 launches of 13
/// (runs 42, 44 and 49 of docs/linux-wine.md): the kernel takes memory by
/// address only as one mapping, and the pieces the runtime committed one by
/// one were several (`xmem`'s `whole_home`, which now makes the stretch one
/// mapping first). Should the card read zeros all the same, the heap is let
/// go and opened again, a few times, and then the stretch is given up for
/// good (`crate::inplace::home_given_up`): copied as before, its pages
/// guarded as views are. (Before, its copies were taken whole at every
/// refresh, 7 GB a frame and 2 frames a second: nothing could say what the
/// title had written in pages the guards left alone.)
fn open_at_home(device: &ID3D12Device, first: u64, bytes: u64) -> Result<Region, (usize, String)> {
    const TRIES: u32 = 4;
    if !committed(first as usize, bytes as usize) {
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    for attempt in 1..=TRIES {
        let heap = crate::inplace::open(device, crate::inplace::From::Part(first as usize, bytes as usize)).map_err(|e| (5, format!("refused by the host: {e}")))?;
        let shows = crate::inplace::heap_shows(device, &heap, first as usize, bytes as usize);
        // Diagnostics (`VICTORY_PORT_HOME_FAIL=1`, read here): as if the card
        // had read zeros every time, to see what a stretch given up costs.
        #[cfg(feature = "diagnostics")]
        let shows = if std::env::var_os("VICTORY_PORT_HOME_FAIL").is_some_and(|v| v == "1") { Some(false) } else { shows };
        if shows != Some(false) {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                card_reads_it = ?shows,
                attempt,
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap where the title has it (pages shown as memory of their own, under Wine)"
            );
            return Ok(Region { start: first, end: first + bytes, heap, base: 0 });
        }
        tracing::warn!(
            start = format_args!("{first:#x}"),
            bytes,
            attempt,
            "renderer port 1: the card reads zeros in the heap the host opened on the title's pages (the host gave it memory of its own: the pages are not one mapping of the process's own to the kernel)"
        );
        drop(heap);
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    crate::inplace::home_given_up(first as usize, bytes as usize);
    Err((5, "the card reads zeros in the heap the host opened on the title's pages".to_owned()))
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there)",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under Wine, on the card (nothing is tried elsewhere): a stretch whose
    /// pages are memory of their own is opened where it is, and the card
    /// reads and writes the bytes at that address; a stretch that is a view
    /// is opened through a view of ours only where the card then reads the
    /// view's bytes, and is refused where the host gives such a heap memory
    /// of its own (vkd3d-proton with RADV: `docs/linux-wine.md`).
    #[test]
    fn under_wine_a_stretch_at_home_is_opened_where_it_is_and_a_view_only_if_shared() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        if !crate::pipeline::on_wine() {
            return;
        }
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        let made = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) };
        let Some(device) = device.filter(|_| made.is_ok()) else {
            eprintln!("not tried: no device");
            return;
        };
        let k64 = K64 as usize;
        let bytes = 8 * k64;
        let bytes_at = |at: usize, len: usize| -> &'static [u8] {
            // SAFETY: committed memory of the test's own, never freed before the last look.
            unsafe { std::slice::from_raw_parts(at as *const u8, len) }
        };
        // SAFETY: memory, a section and a view of the test's own.
        unsafe {
            // As the runtime shows pages at home: private memory, told as two
            // views of a section that follow one another.
            let home = mem::VirtualAlloc(std::ptr::null(), bytes, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize;
            let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            let section = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_COMMIT, 0, bytes as u32, std::ptr::null()) as usize;
            assert!(home != 0 && section != 0);
            crate::inplace::title_memory_section(section, bytes as u64, true);
            crate::inplace::title_memory_view(home, bytes / 2, section, 0);
            crate::inplace::title_memory_view(home + bytes / 2, bytes / 2, section, (bytes / 2) as u64);
            crate::inplace::title_memory_home(home, bytes, true);
            for i in 0..bytes {
                ((home + i) as *mut u8).write((i as u8).wrapping_mul(7).wrapping_add(3));
            }
            let region = open_region(&device, home as u64 + K64, home as u64 + 2 * K64).unwrap_or_else(|e| panic!("not opened: {e:?}"));
            assert_eq!((region.start, region.end), (home as u64, (home + bytes) as u64), "the whole stretch, where the title has it");
            let buffer = crate::inplace::place(&device, &region.heap, K64, K64).unwrap();
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            assert!(rig.fetch(&buffer, 0, k64).unwrap() == bytes_at(home + k64, k64), "the card reads the bytes at the title's address");
            ((home + k64 + 5) as *mut u8).write(0x77);
            assert!(rig.fetch(&buffer, 0, k64).unwrap() == bytes_at(home + k64, k64), "and those written afterwards");
            rig.store(&buffer, 16, &[0xa5; 64]).unwrap();
            assert_eq!(bytes_at(home + k64 + 16, 64), [0xa5; 64], "the card's write is at the title's address");
            // A stretch that is a view of the section.
            let view = mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert!(view != 0);
            crate::inplace::title_memory_view(view, bytes, section, 0);
            let shared = crate::inplace::view_is_shared(&device);
            eprintln!("a heap opened on a view is the view's memory to the card: {shared}");
            let opened = open_region(&device, view as u64, view as u64 + K64);
            if shared {
                assert!(opened.is_ok());
            } else {
                assert!(matches!(opened, Err((5, _))), "refused: the card would read zeros");
            }
            drop((opened, buffer, region));
            crate::inplace::title_memory_home(home, bytes, false);
            crate::inplace::views_gone(home, bytes);
            crate::inplace::views_gone(view, bytes);
            assert!(!crate::inplace::at_home(home, 1));
            mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ });
            crate::inplace::title_memory_section_gone(section);
            windows_sys::Win32::Foundation::CloseHandle(section as _);
        }
    }

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000, false));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0xe_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
}
