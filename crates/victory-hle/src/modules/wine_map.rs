//! Under Wine: the title's physical pages shown by the host kernel's own
//! `mmap`, not as views (`VICTORY_WINE_MAP=0`: views in placeholders, as on
//! Windows). Read by `xmem`.
//!
//! The title shows its pages one 64 KiB view at a time, 3,000 to 5,500
//! mapping calls a second in the world, with 50,000 and more views there.
//! Wine's server keeps a process's views in a list and walks all of it for
//! every view mapped (`is_valid_view_addr`) and most of it for every view
//! unmapped (`find_mapped_view`), while the calling thread holds the one lock
//! of the address space that every fault, protection change, query and
//! write-watch asking of the process takes too (ntdll's `virtual_mutex`). A
//! map and unmap of one view took 7 microseconds with no other view there,
//! 253 with 60,000 and 498 with 120,000 (`tests/fixtures/wine-bench`); in the
//! title's first scene the calls took 800 to 1,000 ms of every second, the
//! server ran at 80 % of a processor and the whole process at under two
//! (runs 9 and 10, `docs/linux-wine.md`).
//!
//! Here the server is not asked. Where the host would have a placeholder the
//! reservation is a plain one ([`Spaces`]); a page is shown by mapping the
//! section's file there with `mmap` (the descriptor is the server's own, from
//! `wine_server_handle_to_fd`: the same pages as any view of the section)
//! and then committing the range, which under Wine changes its books and the
//! protection and nothing else; it is taken away by decommitting, which maps
//! fresh inaccessible memory there. Protection changes, queries and faults
//! go through Wine as before; a query says such a page is private memory,
//! not a view, so the GPU side is told where these reservations are
//! (`victory_gpu::title_view_space`).
//!
//! `mmap` is the C library's, found in this process: Wine lets system calls
//! through only from there (syscall user dispatch; one made from our own code
//! would be taken for a Windows one).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile, VirtualAlloc, VirtualFree,
    VirtualProtect, VirtualQuery,
};

type Mmap = unsafe extern "sysv64" fn(*mut c_void, usize, i32, i32, i32, i64) -> *mut c_void;
type Close = unsafe extern "sysv64" fn(i32) -> i32;
type Munmap = unsafe extern "sysv64" fn(*mut c_void, usize) -> i32;
type ErrnoLocation = unsafe extern "sysv64" fn() -> *mut i32;
type Mremap = unsafe extern "sysv64" fn(*mut c_void, usize, usize, i32, *mut c_void) -> *mut c_void;
type HandleToFd = unsafe extern "C" fn(HANDLE, u32, *mut i32, *mut u32) -> i32;

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const MAP_FIXED: i32 = 0x10;
const MAP_ANONYMOUS: i32 = 0x20;
const MAP_NORESERVE: i32 = 0x4000;

struct Direct {
    mmap: Mmap,
    close: Close,
    munmap: Munmap,
    errno: ErrnoLocation,
    mremap: Mremap,
    handle_to_fd: HandleToFd,
}

/// What is needed, if all of it is there and a page shown this way reads and
/// writes the section's bytes ([`probe`]).
static DIRECT: LazyLock<Option<Direct>> = LazyLock::new(|| {
    if !super::xmem::on_wine() {
        return None;
    }
    // Read here: `VICTORY_WINE_MAP=0` shows pages as views, through Wine's server.
    if std::env::var_os("VICTORY_WINE_MAP").is_some_and(|v| v == "0") {
        tracing::info!("title pages are shown as views in placeholders (VICTORY_WINE_MAP=0)");
        return None;
    }
    match find().and_then(|direct| probe(&direct).map(|()| direct)) {
        Ok(direct) => {
            tracing::info!(
                "title pages are shown with the host's mmap, beside Wine's server (VICTORY_WINE_MAP=0: as views)"
            );
            Some(direct)
        }
        Err(why) => {
            tracing::warn!(
                why,
                "title pages are shown as views in placeholders: the host's mmap cannot be used"
            );
            None
        }
    }
});

/// Whether pages are shown this way.
pub(crate) fn on() -> bool {
    DIRECT.is_some()
}

/// A file of the host's, by its path there.
fn host_file(path: &str) -> std::io::Result<Vec<u8>> {
    // (Wine's name for a host path whatever the prefix's drives; then the usual drive.)
    std::fs::read(format!(r"\\?\unix{}", path.replace('/', "\\")))
        .or_else(|_| std::fs::read(format!("Z:{}", path.replace('/', "\\"))))
}

/// A folder of the host's, by its path there: its entries' names.
fn host_folder(path: &str) -> Vec<String> {
    let names = |folder: String| -> Option<Vec<String>> {
        Some(
            std::fs::read_dir(folder)
                .ok()?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect(),
        )
    };
    names(format!(r"\\?\unix{}", path.replace('/', "\\")))
        .or_else(|| names(format!("Z:{}", path.replace('/', "\\"))))
        .unwrap_or_default()
}

/// This process's memory map as the host has it (`/proc/<pid>/maps`).
///
/// Wine's server opens the files, so `/proc/self` is the server; and nothing
/// tells a Windows program its host process. A file of our own is mapped,
/// and the process that has it in its map is this one.
fn own_maps() -> Result<String, &'static str> {
    own_pid_maps().map(|(_, maps)| maps)
}

/// [`own_maps`], with this process's id on the host.
fn own_pid_maps() -> Result<(String, String), &'static str> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Memory::FILE_MAP_READ;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.subsec_nanos());
    let name = format!("victory-wine-map-{}-{nanos:08x}.tmp", std::process::id());
    let path = std::env::temp_dir().join(&name);
    std::fs::write(&path, [0u8; 4096]).map_err(|_| "the marker file was not written")?;
    let found = (|| {
        let file = std::fs::File::open(&path).map_err(|_| "the marker file was not opened")?;
        // SAFETY: a read-only mapping of a file of ours, and a view of it, both let go below.
        let (section, view) = unsafe {
            let section = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            );
            (
                section,
                if section.is_null() {
                    std::ptr::null_mut()
                } else {
                    MapViewOfFile(section, FILE_MAP_READ, 0, 0, 0).Value
                },
            )
        };
        let own = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let processes: Vec<String> = host_folder("/proc")
            .into_iter()
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        let maps_of = |pid: &String| {
            host_file(&format!("/proc/{pid}/maps"))
                .ok()
                .map(|m| String::from_utf8_lossy(&m).into_owned())
        };
        let ours = |pid: &String| maps_of(pid).filter(|maps| maps.contains(&name)).map(|maps| (pid.clone(), maps));
        // Those that run our program first; then any.
        let named = |pid: &&String| {
            host_file(&format!("/proc/{pid}/cmdline"))
                .is_ok_and(|c| String::from_utf8_lossy(&c).contains(&own))
        };
        let found = if view.is_null() {
            Err("the marker file was not mapped")
        } else {
            processes
                .iter()
                .filter(named)
                .find_map(ours)
                .or_else(|| processes.iter().find_map(ours))
                .ok_or("this process was not found in the host's /proc")
        };
        // SAFETY: ours, from above.
        unsafe {
            if !view.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view });
            }
            if !section.is_null() {
                CloseHandle(section);
            }
        }
        found
    })();
    let _ = std::fs::remove_file(&path);
    found
}

/// One line of `/proc/<pid>/maps`: start, end, executable, file offset, path.
fn mapping(line: &str) -> Option<(usize, usize, bool, usize, &str)> {
    let mut parts = line.splitn(6, ' ');
    let (range, perms, offset) = (parts.next()?, parts.next()?, parts.next()?);
    let path = parts.nth(2)?.trim();
    let (start, end) = range.split_once('-')?;
    Some((
        usize::from_str_radix(start, 16).ok()?,
        usize::from_str_radix(end, 16).ok()?,
        perms.contains('x'),
        usize::from_str_radix(offset, 16).ok()?,
        path,
    ))
}

/// For tests: whether one mapping of the process's own, with no file behind
/// it, holds all of `[at, at + len)`, by the host's list of mappings (`None`:
/// the list could not be read).
#[cfg(test)]
pub(crate) fn one_own_mapping(at: usize, len: usize) -> Option<bool> {
    let maps = own_maps().ok()?;
    Some(
        maps.lines()
            .filter_map(mapping)
            .any(|(start, end, _, _, path)| start <= at && at + len <= end && path.is_empty()),
    )
}

/// The values of the functions `names` in the dynamic symbols of `elf` (a
/// 64-bit little-endian shared object), in order.
fn symbols(elf: &[u8], names: &[&str]) -> Option<Vec<usize>> {
    let u16_at =
        |at: usize| Some(u16::from_le_bytes(elf.get(at..at + 2)?.try_into().ok()?) as usize);
    let u32_at =
        |at: usize| Some(u32::from_le_bytes(elf.get(at..at + 4)?.try_into().ok()?) as usize);
    let u64_at =
        |at: usize| Some(u64::from_le_bytes(elf.get(at..at + 8)?.try_into().ok()?) as usize);
    if elf.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let (sections, each, count) = (u64_at(0x28)?, u16_at(0x3a)?, u16_at(0x3c)?);
    const DYNSYM: usize = 11;
    let table = (0..count)
        .map(|i| sections + i * each)
        .find(|&s| u32_at(s + 4) == Some(DYNSYM))?;
    let (at, bytes, link, entry) = (
        u64_at(table + 0x18)?,
        u64_at(table + 0x20)?,
        u32_at(table + 0x28)?,
        u64_at(table + 0x38)?,
    );
    let strings = u64_at(sections + link * each + 0x18)?;
    let mut found = vec![0usize; names.len()];
    for symbol in (at..at + bytes).step_by(entry.max(24)) {
        let (name, info, section, value) = (
            u32_at(symbol)?,
            *elf.get(symbol + 4)?,
            u16_at(symbol + 6)?,
            u64_at(symbol + 8)?,
        );
        // A function defined here, global or weak.
        if section == 0 || info & 0xf != 2 || !matches!(info >> 4, 1 | 2) {
            continue;
        }
        let text = elf.get(strings + name..)?;
        let text = &text[..text.iter().position(|&b| b == 0)?];
        if let Some(i) = names.iter().position(|n| n.as_bytes() == text)
            && found[i] == 0
        {
            found[i] = value;
        }
    }
    found.iter().all(|&v| v != 0).then_some(found)
}

/// The C library's `mmap` and `close` in this process, and Wine's way to a
/// handle's file descriptor.
fn find() -> Result<Direct, &'static str> {
    // SAFETY: plain lookups in ntdll, always loaded.
    let handle_to_fd = unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        GetProcAddress(ntdll, c"wine_server_handle_to_fd".as_ptr().cast())
    }
    .ok_or("ntdll has no wine_server_handle_to_fd")?;
    let maps = own_maps()?;
    let of_libc = |path: &str| {
        path.rsplit('/')
            .next()
            .is_some_and(|name| name == "libc.so.6")
    };
    let all: Vec<_> = maps
        .lines()
        .filter_map(mapping)
        .filter(|m| of_libc(m.4))
        .collect();
    let &(base, _, _, _, path) = all
        .iter()
        .find(|m| m.3 == 0)
        .ok_or("no libc.so.6 is mapped in this process")?;
    if all.iter().any(|m| m.4 != path) {
        return Err("more than one libc.so.6 is mapped in this process");
    }
    let file = host_file(path).map_err(|_| "the C library's file cannot be read")?;
    let values =
        symbols(&file, &["mmap", "close", "munmap", "__errno_location", "mremap"]).ok_or("the C library's symbols were not found")?;
    let at = |value: usize| {
        let at = base + value;
        all.iter()
            .any(|m| m.2 && (m.0..m.1).contains(&at))
            .then_some(at)
    };
    let ((((mmap, close), munmap), errno), mremap) = at(values[0])
        .zip(at(values[1]))
        .zip(at(values[2]))
        .zip(at(values[3]))
        .zip(at(values[4]))
        .ok_or("the C library's functions are not where its file says")?;
    // SAFETY: the addresses of the C library's `mmap` and `close`, in its executable mappings,
    // called as the host's calling convention has them; and ntdll's export, of this signature.
    unsafe {
        Ok(Direct {
            mmap: std::mem::transmute::<usize, Mmap>(mmap),
            close: std::mem::transmute::<usize, Close>(close),
            munmap: std::mem::transmute::<usize, Munmap>(munmap),
            errno: std::mem::transmute::<usize, ErrnoLocation>(errno),
            mremap: std::mem::transmute::<usize, Mremap>(mremap),
            handle_to_fd: std::mem::transmute::<unsafe extern "system" fn() -> isize, HandleToFd>(
                handle_to_fd,
            ),
        })
    }
}

/// A page of a section of our own shown this way, at the start: read and
/// written through it and through a view, made read-only, taken away.
fn probe(direct: &Direct) -> Result<(), &'static str> {
    const K64: usize = 64 << 10;
    // SAFETY: a section, a view and a reservation of our own, used as the title's are.
    unsafe {
        let section = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE | SEC_COMMIT,
            0,
            (2 * K64) as u32,
            std::ptr::null(),
        );
        if section.is_null() {
            return Err("the probe's section was not made");
        }
        let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * K64).Value as *mut u8;
        let space = VirtualAlloc(std::ptr::null(), 2 * K64, MEM_RESERVE, PAGE_NOACCESS) as *mut u8;
        let fd = direct.fd_of(section);
        let result = (|| {
            if view.is_null() || space.is_null() {
                return Err("the probe's view or reservation was not made");
            }
            let fd = fd.ok_or("the section's file descriptor was not given")?;
            view.add(K64 + 5).write(0x5a);
            let at = space.add(K64);
            if !direct.show(at as usize, K64, fd, K64 as u64) {
                return Err("the probe's page was not shown");
            }
            if at.add(5).read() != 0x5a {
                return Err("the probe's page does not show the section's bytes");
            }
            at.add(6).write(0xa5);
            if view.add(K64 + 6).read() != 0xa5 {
                return Err("a write through the probe's page did not reach the section");
            }
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            let mut old = 0;
            if VirtualQuery(at.cast(), &mut info, size_of_val(&info)) == 0
                || info.State != MEM_COMMIT
                || info.Protect != PAGE_READWRITE
                || info.RegionSize != K64
                || VirtualProtect(at.cast(), K64, PAGE_READONLY, &mut old) == 0
                || old != PAGE_READWRITE
                || VirtualProtect(at.cast(), K64, PAGE_READWRITE, &mut old) == 0
            {
                return Err(
                    "the probe's page is not committed read-write memory to the host, or its protection cannot be changed",
                );
            }
            if !hide(at as usize, K64)
                || VirtualQuery(at.cast(), &mut info, size_of_val(&info)) == 0
                || info.State != MEM_RESERVE
            {
                return Err("the probe's page was not taken away");
            }
            Ok(())
        })();
        if let Some(fd) = fd {
            (direct.close)(fd);
        }
        if !space.is_null() {
            VirtualFree(space.cast(), 0, MEM_RELEASE);
        }
        if !view.is_null() {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
        }
        CloseHandle(section);
        result
    }
}

impl Direct {
    fn fd_of(&self, section: HANDLE) -> Option<i32> {
        let (mut fd, mut options) = (-1, 0);
        // SAFETY: Wine's own call; the descriptor it gives is ours to close.
        let status = unsafe { (self.handle_to_fd)(section, 0, &mut fd, &mut options) };
        (status >= 0 && fd >= 0).then_some(fd)
    }

    fn show(&self, base: usize, len: usize, fd: i32, offset: u64) -> bool {
        // SAFETY: over a range of a reservation of the title's that shows nothing (the caller
        // unmapped it): the file's pages first, then the host's books; nothing but the address
        // the title asked for is touched.
        unsafe {
            let at = (self.mmap)(
                base as *mut c_void,
                len,
                PROT_READ | PROT_WRITE,
                MAP_SHARED | MAP_FIXED,
                fd,
                offset as i64,
            );
            if at as usize != base {
                let errno = *(self.errno)();
                tracing::warn!(base = format_args!("{base:#x}"), len, fd, offset = format_args!("{offset:#x}"), errno, "the host's mmap refused to show pages");
                return false;
            }
            if VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE).is_null() {
                tracing::warn!(base = format_args!("{base:#x}"), len, error = %std::io::Error::last_os_error(), "the host's books refused pages the host's mmap showed");
                VirtualFree(base as *mut c_void, len, MEM_DECOMMIT);
                return false;
            }
        }
        true
    }
}

/// Makes `[base, base + len)`, a stretch of a reservation of [`Spaces`] that
/// shows nothing, committed memory of the process's own in one mapping of the
/// host's: one `mmap` of fresh memory over all of it, then the host's books.
/// (Committed piece by piece, with pages written in between, the host kernel
/// keeps a mapping for each piece: memory of the process's own all the same,
/// but not what its graphics driver takes by address, `xmem`'s `show_home`.)
pub(crate) fn own(base: usize, len: usize) -> bool {
    let Some(direct) = DIRECT.as_ref() else {
        return false;
    };
    // SAFETY: over a range of a reservation of the title's that shows nothing
    // (the caller looked): fresh memory first, then the host's books; nothing
    // but that range is touched.
    unsafe {
        let at = (direct.mmap)(
            base as *mut c_void,
            len,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED | MAP_NORESERVE,
            -1,
            0,
        );
        if at as usize != base {
            return false;
        }
        if VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE).is_null() {
            VirtualFree(base as *mut c_void, len, MEM_DECOMMIT);
            return false;
        }
    }
    true
}

/// Where the CPU mapping the host made of a card's heap at `cpu` (`len`
/// bytes) lies in the graphics driver's file, and a descriptor of this process
/// that maps that place: what maps the same pages a second time
/// (`victory_gpu::title_memory_gtt`). The host gives neither to anybody, so
/// both are read from its books of this process: the place from its memory map,
/// the descriptor from those of its open files that are the graphics driver's,
/// the one that maps that place (a trial at an address the host picks, let go at
/// once).
pub(crate) fn drm_place(cpu: usize, len: usize) -> Option<(i32, u64)> {
    let direct = DIRECT.as_ref()?;
    let (pid, maps) = own_pid_maps().ok()?;
    let Some(place) = maps.lines().filter_map(mapping).find_map(|(lo, hi, _, offset, path)| {
        ((lo..hi).contains(&cpu) && cpu + len <= hi && path.starts_with("/dev/dri/")).then_some(offset + (cpu - lo))
    }) else {
        tracing::warn!(cpu = format_args!("{cpu:#x}"), len, "the card's heap is not one mapping of the graphics driver's file");
        return None;
    };
    let drivers: Vec<i32> = host_folder(&format!("/proc/{pid}/fdinfo"))
        .into_iter()
        .filter_map(|n| n.parse::<i32>().ok())
        .filter(|n| host_file(&format!("/proc/{pid}/fdinfo/{n}")).is_ok_and(|info| String::from_utf8_lossy(&info).contains("drm-driver:")))
        .collect();
    // SAFETY: trial mappings at addresses the host picks, let go at once.
    let fd = drivers.iter().copied().find(|&fd| unsafe {
        let at = (direct.mmap)(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, place as i64);
        let ok = at as isize != -1 && !at.is_null();
        if ok {
            (direct.munmap)(at, len);
        }
        ok
    });
    if fd.is_none() {
        tracing::warn!(place = format_args!("{place:#x}"), descriptors = ?drivers, "no descriptor of the graphics driver's maps the card's heap");
    }
    Some((fd?, place as u64))
}

/// Shows `len` bytes of the graphics driver's file at `place` ([`drm_place`])
/// at `[base, base + len)`, a stretch of a reservation that shows nothing (the
/// caller looked), then the host's books, as [`own`] does. False, with the
/// stretch reserved again, if any of it fails.
pub(crate) fn map_drm(base: usize, len: usize, fd: i32, place: u64) -> bool {
    let Some(direct) = DIRECT.as_ref() else {
        return false;
    };
    // SAFETY: over a range of a reservation that shows nothing, with a
    // descriptor that maps that place ([`drm_place`]).
    unsafe {
        let at = (direct.mmap)(base as *mut c_void, len, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, place as i64);
        if at as usize != base {
            return false;
        }
        if VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE).is_null() {
            VirtualFree(base as *mut c_void, len, MEM_DECOMMIT);
            return false;
        }
    }
    true
}

/// Shows `len` bytes from `inside` on of the card's heap of `whole` bytes at
/// `place` in the graphics driver's file ([`drm_place`]) at `[base, base +
/// len)`, a range of a reservation of the title's that shows nothing (the
/// caller unmapped it); then the host's books, as [`show`] does.
///
/// The driver maps such a heap only from its first byte (`drm_gem_mmap` looks
/// its place up exactly): so all of it is mapped at an address the host picks,
/// which costs no memory, the piece wanted is moved to `base` (`mremap`; the
/// pages are found by their place in the file, wherever the mapping goes), and
/// the rest let go.
pub(crate) fn show_drm(base: usize, len: usize, fd: i32, place: u64, whole: usize, inside: usize) -> bool {
    const MREMAP_MAYMOVE: i32 = 1;
    const MREMAP_FIXED: i32 = 2;
    let Some(direct) = DIRECT.as_ref() else {
        return false;
    };
    if inside + len > whole {
        return false;
    }
    // SAFETY: a mapping at an address the host picks, of which one piece is
    // moved over `base` (a range of the title's that shows nothing) and the
    // rest let go; then the host's books for `base`.
    unsafe {
        let all = (direct.mmap)(std::ptr::null_mut(), whole, PROT_READ | PROT_WRITE, MAP_SHARED, fd, place as i64);
        if all as isize == -1 || all.is_null() {
            let errno = *(direct.errno)();
            tracing::warn!(fd, place = format_args!("{place:#x}"), whole, errno, "the card's heap could not be mapped to show a piece of it");
            return false;
        }
        let all = all as usize;
        let at = (direct.mremap)((all + inside) as *mut c_void, len, len, MREMAP_MAYMOVE | MREMAP_FIXED, base as *mut c_void);
        let moved = at as usize == base;
        let errno = *(direct.errno)();
        if moved {
            if inside > 0 {
                (direct.munmap)(all as *mut c_void, inside);
            }
            if inside + len < whole {
                (direct.munmap)((all + inside + len) as *mut c_void, whole - inside - len);
            }
        } else {
            (direct.munmap)(all as *mut c_void, whole);
            tracing::warn!(base = format_args!("{base:#x}"), len, errno, "a piece of the card's heap could not be moved to where the title shows it");
            return false;
        }
        if VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE).is_null() {
            VirtualFree(base as *mut c_void, len, MEM_DECOMMIT);
            return false;
        }
    }
    true
}

/// Makes `[base, base + len)`, a stretch of a reservation of [`Spaces`] that
/// shows nothing, show the pages of the card's heap the host mapped for the CPU
/// at `cpu` (`victory_gpu::title_memory_gtt`): the same place of the graphics
/// driver's file mapped a second time, here ([`drm_place`], [`map_drm`]).
pub(crate) fn own_shared(base: usize, len: usize, cpu: usize) -> bool {
    let Some((fd, place)) = drm_place(cpu, len) else {
        return false;
    };
    if !map_drm(base, len, fd, place) {
        return false;
    }
    tracing::info!(
        at = format_args!("{base:#x}"),
        len,
        fd,
        place = format_args!("{place:#x}"),
        "title memory shown as the card's own heap in the PC's memory (VICTORY_LINUX_GTT_HOME): one memory for both"
    );
    true
}

/// The file descriptor behind `section`, to show its pages with; `None` if
/// pages are shown as views ([`on`]) or the host gives none.
pub(crate) fn fd_of(section: HANDLE) -> Option<i32> {
    DIRECT.as_ref()?.fd_of(section)
}

/// Closes a descriptor [`fd_of`] gave.
pub(crate) fn close(fd: i32) {
    if let Some(direct) = DIRECT.as_ref() {
        // SAFETY: a descriptor of ours, used by no mapping call any more (those that were made
        // with it keep the file on their own).
        unsafe { (direct.close)(fd) };
    }
}

/// Shows `len` bytes of the file `fd` from `offset` on at `base`, read-write,
/// in a reservation of [`Spaces`] that shows nothing there.
pub(crate) fn show(base: usize, len: usize, fd: i32, offset: u64) -> bool {
    DIRECT
        .as_ref()
        .is_some_and(|direct| direct.show(base, len, fd, offset))
}

/// Takes away what [`show`] put at `[base, base + len)`: reserved, as before.
pub(crate) fn hide(base: usize, len: usize) -> bool {
    // SAFETY: a range of a reservation of the title's; under Wine a decommit maps fresh
    // inaccessible memory over it, whatever was there.
    unsafe { VirtualFree(base as *mut c_void, len, MEM_DECOMMIT) != 0 }
}

/// The reservations that stand for placeholders, in the pieces the title cut
/// them into (it splits, joins and releases placeholders as the host has
/// them): start and bytes.
#[derive(Default)]
pub(crate) struct Spaces(BTreeMap<usize, usize>);

static SPACES: LazyLock<Mutex<Spaces>> = LazyLock::new(Default::default);
/// Whether there is any, for those who ask at every call.
static ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn spaces() -> std::sync::MutexGuard<'static, Spaces> {
    SPACES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `at` lies in a reservation that stands for a placeholder.
pub(crate) fn holds(at: usize) -> bool {
    ANY.load(std::sync::atomic::Ordering::Relaxed) && spaces().piece(at).is_some()
}

impl Spaces {
    /// A reservation made in a placeholder's stead.
    pub(crate) fn made(&mut self, at: usize, len: usize) {
        self.0.insert(at, len);
        ANY.store(true, std::sync::atomic::Ordering::Relaxed);
        victory_gpu::title_view_space(at, len, true);
    }

    /// The piece that holds `at`: its start and bytes.
    pub(crate) fn piece(&self, at: usize) -> Option<(usize, usize)> {
        self.0
            .range(..=at)
            .next_back()
            .map(|(&start, &len)| (start, len))
            .filter(|&(start, len)| at < start + len)
    }

    /// `[at, at + len)` becomes a piece of its own, if it lies in one.
    pub(crate) fn split(&mut self, at: usize, len: usize) -> bool {
        let Some((start, bytes)) = self
            .piece(at)
            .filter(|&(start, bytes)| len != 0 && at + len <= start + bytes)
        else {
            return false;
        };
        if start < at {
            self.0.insert(start, at - start);
        }
        self.0.insert(at, len);
        if at + len < start + bytes {
            self.0.insert(at + len, start + bytes - at - len);
        }
        true
    }

    /// The pieces that make up `[at, at + len)` exactly become one.
    pub(crate) fn join(&mut self, at: usize, len: usize) -> bool {
        let inside: Vec<(usize, usize)> = self
            .0
            .range(at..at + len)
            .map(|(&start, &bytes)| (start, bytes))
            .collect();
        let whole = inside.first().is_some_and(|p| p.0 == at)
            && inside.windows(2).all(|w| w[0].0 + w[0].1 == w[1].0)
            && inside.last().is_some_and(|p| p.0 + p.1 == at + len);
        if whole {
            for (start, _) in inside {
                self.0.remove(&start);
            }
            self.0.insert(at, len);
        }
        whole
    }

    /// The piece that starts at `at` is the title's no more: its bytes.
    pub(crate) fn released(&mut self, at: usize) -> Option<usize> {
        let len = self.0.remove(&at)?;
        victory_gpu::title_view_space(at, len, false);
        Some(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapping_line_is_read() {
        let line = "7f08d7a00000-7f08d7b70000 r-xp 00024000 103:02 1234567                    /usr/lib/libc.so.6";
        assert_eq!(
            mapping(line),
            Some((
                0x7f08_d7a0_0000,
                0x7f08_d7b7_0000,
                true,
                0x24000,
                "/usr/lib/libc.so.6"
            ))
        );
        assert_eq!(
            mapping("7f08d7a00000-7f08d7b70000 rw-p 00000000 00:00 0"),
            None
        );
    }

    #[test]
    fn pieces_are_cut_joined_and_released() {
        let mut spaces = Spaces::default();
        spaces.0.insert(0x10_0000, 0x10_0000);
        assert!(spaces.split(0x14_0000, 0x2_0000));
        assert_eq!(spaces.piece(0x13_ffff), Some((0x10_0000, 0x4_0000)));
        assert_eq!(spaces.piece(0x15_0000), Some((0x14_0000, 0x2_0000)));
        assert_eq!(spaces.piece(0x1f_ffff), Some((0x16_0000, 0xa_0000)));
        assert_eq!(spaces.piece(0x20_0000), None);
        // Not across pieces, and not what is no piece.
        assert!(!spaces.split(0x13_0000, 0x2_0000));
        assert!(!spaces.join(0x10_0000, 0x5_0000));
        assert!(spaces.join(0x10_0000, 0x6_0000));
        assert_eq!(spaces.piece(0x15_0000), Some((0x10_0000, 0x6_0000)));
    }

    #[test]
    fn functions_are_found_in_dynamic_symbols() {
        // Two sections: the dynamic symbols (two of them) and their strings.
        let mut elf = vec![0u8; 0x40];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        let strings = b"\0mmap\0close\0";
        let (symbols_at, strings_at) = (0x40usize, 0x40 + 3 * 24);
        let sections_at = strings_at + strings.len();
        let mut symbol = |name: u32, info: u8, section: u16, value: u64| {
            elf.extend(name.to_le_bytes());
            elf.extend([info, 0]);
            elf.extend(section.to_le_bytes());
            elf.extend(value.to_le_bytes());
            elf.extend(0u64.to_le_bytes());
        };
        symbol(0, 0, 0, 0);
        symbol(6, 0x12, 1, 0x2000);
        symbol(1, 0x22, 1, 0x1000);
        elf.extend(strings);
        let mut section = |kind: u32, at: usize, bytes: usize, link: u32, entry: u64| {
            let mut s = [0u8; 0x40];
            s[4..8].copy_from_slice(&kind.to_le_bytes());
            s[0x18..0x20].copy_from_slice(&(at as u64).to_le_bytes());
            s[0x20..0x28].copy_from_slice(&(bytes as u64).to_le_bytes());
            s[0x28..0x2c].copy_from_slice(&link.to_le_bytes());
            s[0x38..0x40].copy_from_slice(&entry.to_le_bytes());
            elf.extend(s);
        };
        section(11, symbols_at, 3 * 24, 1, 24);
        section(3, strings_at, strings.len(), 0, 0);
        elf[0x28..0x30].copy_from_slice(&(sections_at as u64).to_le_bytes());
        elf[0x3a..0x3c].copy_from_slice(&0x40u16.to_le_bytes());
        elf[0x3c..0x3e].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(
            super::symbols(&elf, &["mmap", "close"]),
            Some(vec![0x1000, 0x2000])
        );
        assert_eq!(super::symbols(&elf, &["mmap", "munmap"]), None);
    }
}
