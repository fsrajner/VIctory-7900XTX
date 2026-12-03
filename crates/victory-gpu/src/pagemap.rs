//! Written pages of write-watched memory asked of Linux directly
//! (`VICTORY_LINUX_SCAN=1`, under Wine with native calls, [`crate::wine`]).
//!
//! Proton keeps `MEM_WRITE_WATCH` memory write-protected with userfaultfd
//! (asynchronous: a write unprotects its page in the kernel and marks it
//! written) and answers `GetWriteWatch` with the `PAGEMAP_SCAN` ioctl, under
//! Wine's one lock over all virtual memory: ~20 ms a GB in the world where
//! the walk alone costs ~0.2 ms. The same ioctl from here asks and protects
//! again in one step without that lock. Only ranges inside one reservation
//! the runtime made write-watched are asked ([`watched`]): elsewhere the
//! scan would stop part way, after protecting what it had found.

use std::collections::BTreeMap;
use std::sync::RwLock;

/// Write-watched reservations, by address: start -> end.
static WATCHED: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

/// `[at, at + len)` was reserved write-watched (`MEM_WRITE_WATCH`).
pub fn memory_watched(at: usize, len: usize) {
    crate::memory::title_memory_moved(at, len);
    if len != 0 {
        WATCHED.write().unwrap_or_else(|e| e.into_inner()).insert(at, at.saturating_add(len));
    }
}

/// The reservations in `[at, at + len)` (`len` 0: the one at `at`) are gone.
pub fn memory_released(at: usize, len: usize) {
    let mut w = WATCHED.write().unwrap_or_else(|e| e.into_inner());
    let end = if len == 0 { w.get(&at).copied().unwrap_or(at + 1) } else { at.saturating_add(len) };
    let gone: Vec<usize> = w.range(..end).rev().take_while(|&(_, &e)| e > at).map(|(&s, _)| s).collect();
    for s in gone {
        w.remove(&s);
    }
}

/// Whether `[start, end)` lies in one write-watched reservation.
fn watched(start: usize, end: usize) -> bool {
    WATCHED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .range(..=start)
        .next_back()
        .is_some_and(|(_, &e)| e >= end)
}

/// Whether the ioctl way is on.
fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_LINUX_SCAN").is_some_and(|v| v == "1") && fd().is_some();
        if on {
            tracing::info!("written pages of write-watched memory asked of Linux directly (VICTORY_LINUX_SCAN)");
        }
        on
    })
}

/// `/proc/self/pagemap`, opened with a native call.
fn fd() -> Option<usize> {
    static FD: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *FD.get_or_init(|| {
        const SYS_OPENAT: usize = 257;
        let path = c"/proc/self/pagemap";
        let fd = crate::wine::linux_syscall(SYS_OPENAT, [-100isize as usize, path.as_ptr() as usize, 0o2000000, 0, 0, 0])?;
        (fd >= 0).then_some(fd as usize)
    })
}

#[repr(C)]
struct ScanArg {
    size: u64,
    flags: u64,
    start: u64,
    end: u64,
    walk_end: u64,
    vec: u64,
    vec_len: u64,
    max_pages: u64,
    category_inverted: u64,
    category_mask: u64,
    category_anyof_mask: u64,
    return_mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Region {
    start: u64,
    end: u64,
    categories: u64,
}

const PAGEMAP_SCAN: usize = 0xc060_6610;
const PM_SCAN_WP_MATCHING: u64 = 1;
const PM_SCAN_CHECK_WPASYNC: u64 = 2;
const PAGE_IS_WRITTEN: u64 = 1 << 1;
const SYS_IOCTL: usize = 16;

/// The 4 KiB pages of `[start, end)` written since last asked, protected
/// again (start addresses, in order); `None` where this way is not taken
/// (off, not one write-watched reservation, or the kernel refused: the
/// caller asks as before).
pub(crate) fn written(start: usize, end: usize) -> Option<Vec<usize>> {
    if !enabled() || !watched(start, end) {
        return None;
    }
    let fd = fd()?;
    scan_fd(fd, start, end)
}

fn scan_fd(fd: usize, start: usize, end: usize) -> Option<Vec<usize>> {
    let mut regions = [Region::default(); 512];
    let mut pages = Vec::new();
    let mut at = start;
    while at < end {
        let mut arg = ScanArg {
            size: size_of::<ScanArg>() as u64,
            flags: PM_SCAN_WP_MATCHING | PM_SCAN_CHECK_WPASYNC,
            start: at as u64,
            end: end as u64,
            walk_end: 0,
            vec: regions.as_mut_ptr() as u64,
            vec_len: regions.len() as u64,
            max_pages: 0,
            category_inverted: 0,
            category_mask: PAGE_IS_WRITTEN,
            category_anyof_mask: 0,
            return_mask: PAGE_IS_WRITTEN,
        };
        let n = crate::wine::linux_syscall(SYS_IOCTL, [fd, PAGEMAP_SCAN, (&raw mut arg) as usize, 0, 0, 0])?;
        if n < 0 {
            static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !TOLD.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(errno = -n, start = format_args!("{start:#x}"), "PAGEMAP_SCAN refused: asked as before");
            }
            return None;
        }
        for r in &regions[..n as usize] {
            pages.extend((r.start as usize..r.end as usize).step_by(4096));
        }
        if arg.walk_end as usize <= at {
            break;
        }
        at = arg.walk_end as usize;
    }
    Some(pages)
}

/// Our own userfaultfd, for view memory (C2, `VICTORY_LINUX_VIEWS=1`):
/// views of sections (memfd under Wine) are not write-watched by Wine; with
/// asynchronous write protection a write marks its page written in the
/// kernel, and [`scan`] asks and protects again in one step: no guards
/// (`VirtualProtect`, faults through Wine's signal path, the guards' lock).
fn uffd() -> Option<usize> {
    static FD: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *FD.get_or_init(|| {
        const SYS_USERFAULTFD: usize = 323;
        const O_CLOEXEC_NONBLOCK: usize = 0o2000000 | 0o4000;
        const UFFD_USER_MODE_ONLY: usize = 1;
        const UFFDIO_API: usize = 0xc018_aa3f;
        const FEATURES: u64 = (1 << 15) | (1 << 13) | (1 << 12); // WP_ASYNC | WP_UNPOPULATED | WP_HUGETLBFS_SHMEM
        let fd = crate::wine::linux_syscall(SYS_USERFAULTFD, [O_CLOEXEC_NONBLOCK | UFFD_USER_MODE_ONLY, 0, 0, 0, 0, 0])?;
        if fd < 0 {
            tracing::warn!(errno = -fd, "userfaultfd refused: view memory stays guarded");
            return None;
        }
        let mut api = [0xAAu64, FEATURES, 0];
        let r = crate::wine::linux_syscall(SYS_IOCTL, [fd as usize, UFFDIO_API, api.as_mut_ptr() as usize, 0, 0, 0])?;
        if r < 0 {
            tracing::warn!(errno = -r, "UFFDIO_API refused: view memory stays guarded");
            return None;
        }
        Some(fd as usize)
    })
}

/// Write-protects `[at, at + len)` (a view) asynchronously with our
/// userfaultfd: from now on [`scan`] tells its written pages. False where
/// the kernel refuses (the caller keeps guarding it).
pub(crate) fn protect_view(at: usize, len: usize) -> bool {
    const UFFDIO_REGISTER: usize = 0xc020_aa00;
    const UFFDIO_WRITEPROTECT: usize = 0xc018_aa06;
    let Some(fd) = uffd() else { return false };
    // struct uffdio_register { range { start, len }, mode, ioctls (out) }
    let mut reg = [at as u64, len as u64, 1 << 1, 0];
    let Some(r) = crate::wine::linux_syscall(SYS_IOCTL, [fd, UFFDIO_REGISTER, reg.as_mut_ptr() as usize, 0, 0, 0]) else {
        return false;
    };
    if r < 0 {
        return false;
    }
    // struct uffdio_writeprotect { range { start, len }, mode }
    let mut wp = [at as u64, len as u64, 1];
    crate::wine::linux_syscall(SYS_IOCTL, [fd, UFFDIO_WRITEPROTECT, wp.as_mut_ptr() as usize, 0, 0, 0]).is_some_and(|r| r >= 0)
}

/// [`written`] without the reservation check: for ranges the caller knows
/// are protected ([`protect_view`]).
pub(crate) fn scan(start: usize, end: usize) -> Option<Vec<usize>> {
    let fd = fd()?;
    scan_fd(fd, start, end)
}

/// Views protected with our userfaultfd (C2): start -> (end, fresh: mapped
/// since last asked, so all of it counts as written once).
static VIEWS: RwLock<BTreeMap<usize, (usize, bool)>> = RwLock::new(BTreeMap::new());

/// Whether view memory is tracked this way (`VICTORY_LINUX_VIEWS=1`).
pub(crate) fn views_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_LINUX_VIEWS").is_some_and(|v| v == "1") && uffd().is_some() && fd().is_some();
        if on {
            tracing::info!("view memory tracked with userfaultfd write protection (VICTORY_LINUX_VIEWS)");
        }
        on
    })
}

/// The runtime mapped a view at `[at, at + len)` whose pages show nowhere
/// else: tracked from now on (where the kernel lets it).
pub(crate) fn view_mapped(at: usize, len: usize) {
    if views_enabled() && protect_view(at, len) {
        VIEWS.write().unwrap_or_else(|e| e.into_inner()).insert(at, (at + len, true));
    }
}

/// Views in `[at, at + len)` are no longer tracked (unmapped, or their pages
/// show elsewhere too: the guards keep those, aliases and all).
pub(crate) fn views_forget(at: usize, len: usize) {
    if !views_enabled() {
        return;
    }
    let end = at.saturating_add(len);
    let mut v = VIEWS.write().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<usize> = v.range(..end).rev().take_while(|&(_, &(e, _))| e > at).map(|(&s, _)| s).collect();
    for s in gone {
        v.remove(&s);
    }
}

/// The 4 KiB pages of `[start, end)` written since last asked (all of a
/// fresh view's), if tracked views cover it all; `None` otherwise.
pub(crate) fn view_written(start: usize, end: usize) -> Option<Vec<usize>> {
    if !views_enabled() {
        return None;
    }
    let mut fresh: Vec<(usize, usize, bool)> = Vec::new();
    {
        let v = VIEWS.read().unwrap_or_else(|e| e.into_inner());
        let mut reached = start;
        let first = v.range(..=start).next_back().map(|(&s, &x)| (s, x));
        for (s, (e, f)) in first.into_iter().chain(v.range(start.saturating_add(1)..end).map(|(&s, &x)| (s, x))) {
            if e <= reached {
                continue;
            }
            if s > reached {
                return None;
            }
            if f {
                fresh.push((s, e, s >= start && e <= end));
            }
            reached = e;
            if reached >= end {
                break;
            }
        }
        if reached < end {
            return None;
        }
    }
    let mut pages = scan(start, end)?;
    if !fresh.is_empty() {
        let mut v = VIEWS.write().unwrap_or_else(|e| e.into_inner());
        for &(s, e, whole) in &fresh {
            pages.extend((s.max(start)..e.min(end)).step_by(4096));
            if whole && let Some(x) = v.get_mut(&s) {
                x.1 = false;
            }
        }
        pages.sort_unstable();
        pages.dedup();
    }
    Some(pages)
}

#[cfg(test)]
mod tests {
    /// With native calls and `VICTORY_LINUX_SCAN=1` under Wine: a page
    /// written is found once, then not again until written again; what
    /// Wine's own `GetWriteWatch` says afterwards does not matter here.
    #[test]
    fn written_pages_are_found_once() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const LEN: usize = 1 << 20;
        // SAFETY: fresh memory of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        super::memory_watched(at, LEN);
        let Some(_) = super::written(at, at + LEN) else {
            assert!(std::env::var_os("VICTORY_LINUX_SCAN").is_none() || !crate::wine::on_wine(), "asked for, but not taken");
            return;
        };
        // SAFETY: inside our memory.
        unsafe { ((at + 3 * 4096 + 7) as *mut u8).write_volatile(1) };
        assert_eq!(super::written(at, at + LEN), Some(vec![at + 3 * 4096]));
        assert_eq!(super::written(at, at + LEN), Some(vec![]));
        unsafe { ((at + 200 * 4096) as *mut u8).write_volatile(2) };
        unsafe { ((at + 201 * 4096) as *mut u8).write_volatile(2) };
        assert_eq!(super::written(at, at + LEN), Some(vec![at + 200 * 4096, at + 201 * 4096]));
        // Not one reservation: not taken.
        assert_eq!(super::written(at, at + 2 * LEN), None);
    }

    /// A view of a section (memfd under Wine) protected with our own
    /// userfaultfd: a write is found, once.
    #[test]
    fn writes_to_a_view_are_found_once() {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        const LEN: usize = 1 << 20;
        // SAFETY: a fresh pagefile section and a view of it, ours.
        let at = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, LEN as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize
        };
        assert_ne!(at, 0);
        if crate::wine::linux_syscall(39, [0; 6]).is_none() {
            return;
        }
        assert!(super::protect_view(at, LEN), "the view could not be write-protected");
        assert_eq!(super::scan(at, at + LEN), Some(vec![]));
        // SAFETY: inside our view.
        unsafe { ((at + 5 * 4096 + 1) as *mut u8).write_volatile(1) };
        assert_eq!(super::scan(at, at + LEN), Some(vec![at + 5 * 4096]));
        assert_eq!(super::scan(at, at + LEN), Some(vec![]));
    }

    /// With `VICTORY_LINUX_VIEWS=1`: a view the runtime maps is tracked; its
    /// first asking finds it all written (fresh), then only what is
    /// written; a second view of its page takes both off this way.
    #[test]
    fn views_the_runtime_maps_are_tracked_until_aliased() {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        if !super::views_enabled() {
            return;
        }
        const LEN: usize = 4 * 65536;
        // SAFETY: a fresh pagefile section and two views of it, ours.
        let (section, at, other) = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, LEN as u32, std::ptr::null());
            assert!(!section.is_null());
            let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize;
            let other = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 65536).Value as usize;
            (section as usize, at, other)
        };
        crate::inplace::title_memory_view(at, LEN, section, 0);
        let pages = |w: Option<(u64, Vec<(usize, u64)>)>, since: u64| -> (u64, Vec<usize>) {
            let (now, w) = w.expect("tracked");
            (now, w.into_iter().filter(|p| p.1 > since).map(|p| p.0 - at / 65536).collect())
        };
        let (first, all) = pages(crate::watch::writes(at, at + LEN, true), 0);
        assert_eq!(all, vec![0, 1, 2, 3], "fresh: all of it");
        // SAFETY: inside our view.
        unsafe { ((at + 2 * 65536 + 9) as *mut u8).write_volatile(1) };
        let (_, again) = pages(crate::watch::writes(at, at + LEN, true), first);
        assert_eq!(again, vec![2]);
        assert!(super::view_written(at, at + LEN).is_some());
        // Its first page shown elsewhere too: no longer this way.
        crate::inplace::title_memory_view(other, 65536, section, 0);
        assert!(super::view_written(at, at + LEN).is_none());
        crate::inplace::views_gone(at, LEN);
        crate::inplace::views_gone(other, 65536);
    }
}
