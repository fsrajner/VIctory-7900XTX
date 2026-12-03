//! AMD FidelityFX frame generation on the host's swap chain
//! (`VICTORY_FRAMEGEN=1`; off unless asked): a frame made between every two
//! the title presents, from their depth and motion.
//!
//! The title does not ask for frame generation (its FidelityFX calls are the
//! upscaler's alone), so it is ours: the PC build's frame generation
//! (`amd_fidelityfx_framegeneration_dx12.dll`, from the folder the upscaler
//! is taken from, `VICTORY_FIDELITYFX_DIR`) wraps our swap chain in its own,
//! which presents a generated frame before each of ours and paces both.
//!
//! What it is given. At the title's upscaling ([`inputs`]) its depth and
//! motion vectors are copied into textures of ours, on the title's list right
//! after the upscaling, and its sizes, jitter, frame time and camera are kept
//! for the present that follows in the line of submissions (set when that list
//! is submitted). At the present ([`before_present`], on the presenting
//! thread, which alone calls the library) the frame generation is configured
//! for the frame and its preparation recorded on the list that copies the
//! frame into the back buffer. Frames without an upscaling (menus, loads) are
//! presented without a generated one.
//!
//! shortcut: the title's interface is in the frames it presents; the
//! generated frames warp it with the scene (no interface-free image is given).
//! shortcut: the even pace of presents of ours (`host::pace`) is off with it:
//! the library's swap chain paces.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain4;
use windows::core::Interface;

const DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
const OK: u32 = 0;

// Description types (`ffx_api.h`, `ffx_framegeneration.h`,
// `ffx_api_framegeneration_dx12.h`).
const BACKEND_DX12: u64 = 0x2;
const CREATE: u64 = 0x2_0001;
const CONFIGURE: u64 = 0x2_0002;
const PREPARE_V2: u64 = 0x2_000c;
const VERSION: u64 = 0x2_000e;
const WRAP_DX12: u64 = 0x3_0001;
/// `FFX_FRAMEGENERATION_VERSION`, 4.0.2.
const API_VERSION: u32 = (4 << 22) | 2;
/// `FFX_API_RESOURCE_STATE_COMPUTE_READ`.
const COMPUTE_READ: u32 = 1 << 2;
/// Of the upscaler's creation flags, those frame generation has too, at the
/// same bits: motion vectors at display size, jittered, depth inverted,
/// infinite.
const SHARED_FLAGS: u32 = 0b1_1110;

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

/// A resource: the object, its description (type, format, sizes, mips,
/// flags, usage) and the state it is in (`FfxApiResource`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: [u32; 8],
    pub state: u32,
}

impl Resource {
    const NONE: Resource = Resource { resource: null_mut(), description: [0; 8], state: 0 };
}

#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

#[repr(C)]
struct Wrap {
    header: Header,
    swap_chain: *mut *mut c_void,
    queue: *mut c_void,
}

type Generate = extern "C" fn(*mut Header, *mut c_void) -> u32;

#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present: *const c_void,
    present_context: *mut c_void,
    generate: Option<Generate>,
    generate_context: *mut c_void,
    enabled: bool,
    asynchronous: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    motion: Resource,
    camera: [[f32; 3]; 4],
}

const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<CreateDesc>() == 40);
const _: () = assert!(size_of::<Configure>() == 144);
const _: () = assert!(size_of::<Prepare>() == 232);

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Call = unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32;

struct Api {
    create: Create,
    configure: Call,
    dispatch: Call,
}

/// The title's frame as its upscaling had it ([`inputs`]).
#[derive(Clone, Copy)]
pub struct Frame {
    pub render: [u32; 2],
    pub max_render: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub frame_ms: f32,
    pub reset: bool,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    pub meters: f32,
    /// The upscaler's creation flags.
    pub flags: u32,
    /// The descriptions the title gave its depth and motion vectors.
    pub depth: [u32; 8],
    pub motion: [u32; 8],
}

/// A frame's inputs for the next present: the frame, and our copies.
#[derive(Clone, Copy)]
struct Pending {
    frame: Frame,
    depth: Resource,
    motion: Resource,
}

// SAFETY: the resources named are our copies, which live as long as the
// process; the pointers are only handed to the library.
unsafe impl Send for Pending {}

/// The frame generation by the swap chain: the library's contexts and the
/// frame number.
struct State {
    swap: *mut c_void,
    /// The context (boxed: the library is handed its place), and what it was
    /// made for: display size, largest render size, back buffer format,
    /// flags.
    context: Option<(Box<*mut c_void>, [u32; 6])>,
    frame: u64,
    said: bool,
}

// SAFETY: the library's contexts, used under the mutex by one thread at a
// time.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WRAPPED: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
/// Our copies of the depth and motion vectors, and the descriptions they
/// were made for.
static COPIES: Mutex<Option<(ID3D12Resource, ID3D12Resource, [D3D12_RESOURCE_DESC; 2])>> = Mutex::new(None);

/// Whether frame generation was asked for (`VICTORY_FRAMEGEN=1`).
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRAMEGEN").is_some_and(|v| v == "1"))
}

/// Whether frame generation's work runs on an asynchronous compute queue
/// beside the next frame's (`VICTORY_FRAMEGEN_ASYNC=1`) rather than on the
/// graphics queue before the present.
fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRAMEGEN_ASYNC").is_some_and(|v| v == "1"))
}

/// Whether our swap chain is the library's ([`wrap`]).
pub(crate) fn wrapped() -> bool {
    WRAPPED.load(Ordering::Acquire)
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| match load() {
        Ok(api) => Some(api),
        Err(why) => {
            tracing::warn!(why, "frame generation (VICTORY_FRAMEGEN=1) is off: its library did not load");
            None
        }
    })
    .as_ref()
}

fn load() -> Result<Api, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let dir = std::env::var_os("VICTORY_FIDELITYFX_DIR").ok_or("VICTORY_FIDELITYFX_DIR names no folder")?;
    let path = std::path::absolute(std::path::Path::new(&dir).join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} in {}", path.display()));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated full path; its own folder and System32 only.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{DLL} did not load ({})", std::io::Error::last_os_error()));
    }
    let find = |name: &std::ffi::CStr| {
        // SAFETY: a loaded module (kept for the process) and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the API's exports, with its signatures.
    let api = unsafe {
        Api {
            create: std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?),
            configure: std::mem::transmute::<*const c_void, Call>(find(c"ffxConfigure")?),
            dispatch: std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
        }
    };
    tracing::info!(path = %path.display(), "frame generation: library loaded");
    Ok(api)
}

/// With frame generation asked for: our new swap chain wrapped in the
/// library's, which presents to the window in its place. As it was if that
/// cannot be done.
pub(crate) fn wrap(queue: &ID3D12CommandQueue, swap_chain: IDXGISwapChain4) -> IDXGISwapChain4 {
    if !wanted() {
        return swap_chain;
    }
    let Some(api) = api() else { return swap_chain };
    let mut raw = swap_chain.into_raw();
    let mut desc = Wrap {
        header: Header { kind: WRAP_DX12, next: null_mut() },
        swap_chain: &raw mut raw,
        queue: queue.as_raw(),
    };
    let mut swap: *mut c_void = null_mut();
    // SAFETY: the library's creation with a wrap description of live objects;
    // on success `raw` is its swap chain, whose reference is ours.
    let code = unsafe { (api.create)(&raw mut swap, &raw mut desc.header, std::ptr::null()) };
    // SAFETY: an owned reference: ours as given, or the library's in its place.
    let swap_chain = unsafe { IDXGISwapChain4::from_raw(raw) };
    if code != OK {
        tracing::warn!(code, "frame generation is off: the library did not take the swap chain");
        return swap_chain;
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State { swap, context: None, frame: 0, said: false });
    WRAPPED.store(true, Ordering::Release);
    tracing::info!("frame generation: the swap chain is the library's (VICTORY_FRAMEGEN=1)");
    swap_chain
}

/// At the title's upscaling, recorded on its list `recording` right after
/// it: its depth and motion vectors (host textures in the states given) are
/// copied into ours, and the frame is kept for the present that follows it
/// when the list is submitted.
pub fn inputs(
    recording: &crate::external::Recording<'_>,
    depth: &ID3D12Resource,
    depth_state: u32,
    motion: &ID3D12Resource,
    motion_state: u32,
    frame: Frame,
) {
    if !wrapped() {
        return;
    }
    let Some((depth_copy, motion_copy)) = copies(depth, motion) else { return };
    let list = recording.commands();
    let states = |s: u32| D3D12_RESOURCE_STATES(s as i32);
    let ours = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let copying = [
        crate::host::transition(depth, states(depth_state), D3D12_RESOURCE_STATE_COPY_SOURCE),
        crate::host::transition(motion, states(motion_state), D3D12_RESOURCE_STATE_COPY_SOURCE),
        crate::host::transition(&depth_copy, ours, D3D12_RESOURCE_STATE_COPY_DEST),
        crate::host::transition(&motion_copy, ours, D3D12_RESOURCE_STATE_COPY_DEST),
    ];
    let back = [
        crate::host::transition(depth, D3D12_RESOURCE_STATE_COPY_SOURCE, states(depth_state)),
        crate::host::transition(motion, D3D12_RESOURCE_STATE_COPY_SOURCE, states(motion_state)),
        crate::host::transition(&depth_copy, D3D12_RESOURCE_STATE_COPY_DEST, ours),
        crate::host::transition(&motion_copy, D3D12_RESOURCE_STATE_COPY_DEST, ours),
    ];
    // Barriers from and to the same state are left out.
    let wanted = |b: &D3D12_RESOURCE_BARRIER| {
        // SAFETY: transition barriers, made above.
        let t = unsafe { &b.Anonymous.Transition };
        t.StateBefore != t.StateAfter
    };
    let copying: Vec<_> = copying.into_iter().filter(wanted).collect();
    let back: Vec<_> = back.into_iter().filter(wanted).collect();
    // SAFETY: the title's host list, open for recording; live resources.
    unsafe {
        list.ResourceBarrier(&copying);
        list.CopyResource(&depth_copy, depth);
        list.CopyResource(&motion_copy, motion);
        list.ResourceBarrier(&back);
    }
    let pending = Pending {
        frame,
        depth: Resource { resource: depth_copy.as_raw(), description: frame.depth, state: COMPUTE_READ },
        motion: Resource { resource: motion_copy.as_raw(), description: frame.motion, state: COMPUTE_READ },
    };
    recording.host_list().defer_host(move || {
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(pending);
    });
}

/// Our copies for textures like `depth` and `motion`, made again when they
/// change.
fn copies(depth: &ID3D12Resource, motion: &ID3D12Resource) -> Option<(ID3D12Resource, ID3D12Resource)> {
    // SAFETY: live resources.
    let wanted = unsafe { [depth.GetDesc(), motion.GetDesc()] };
    let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let same = |a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC| {
        (a.Width, a.Height, a.Format, a.DepthOrArraySize, a.MipLevels) == (b.Width, b.Height, b.Format, b.DepthOrArraySize, b.MipLevels)
    };
    if let Some((d, m, made)) = copies.as_ref()
        && same(&made[0], &wanted[0])
        && same(&made[1], &wanted[1])
    {
        return Some((d.clone(), m.clone()));
    }
    let device = &crate::host::host()?.device;
    let make = |desc: &D3D12_RESOURCE_DESC| -> Option<ID3D12Resource> {
        let mut desc = *desc;
        desc.Flags &= !(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE
            | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS);
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a plain committed texture like the title's.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut made,
            )
        }
        .map_err(|e| tracing::warn!(error = %e, format = desc.Format.0, "frame generation: no copy of an input made"))
        .ok()?;
        made
    };
    let (d, m) = (make(&wanted[0])?, make(&wanted[1])?);
    crate::host::name(&d, || "frame generation: depth".into());
    crate::host::name(&m, || "frame generation: motion vectors".into());
    tracing::info!(
        depth = ?(wanted[0].Width, wanted[0].Height, wanted[0].Format.0),
        motion = ?(wanted[1].Width, wanted[1].Height, wanted[1].Format.0),
        "frame generation: copies of the title's depth and motion vectors made"
    );
    *copies = Some((d.clone(), m.clone(), wanted));
    Some((d, m))
}

/// The library's frame generation work, asked for by its swap chain at a
/// present: done on the context it was given.
extern "C" fn generate(params: *mut Header, context: *mut c_void) -> u32 {
    let Some(api) = api() else { return 1 };
    // SAFETY: the context's place we gave with the configuration, and the
    // library's own description.
    unsafe { (api.dispatch)(context.cast(), params) }
}

fn surface(format: DXGI_FORMAT) -> u32 {
    match format.0 {
        10 => 4,  // R16G16B16A16_FLOAT
        24 => 17, // R10G10B10A2_UNORM
        26 => 16, // R11G11B10_FLOAT
        28 => 10, // R8G8B8A8_UNORM
        29 => 12, // R8G8B8A8_UNORM_SRGB
        87 => 14, // B8G8R8A8_UNORM
        91 => 15, // B8G8R8A8_UNORM_SRGB
        _ => 0,
    }
}

/// Before our swap chain presents (on the presenting thread): the frame
/// generation is configured for this frame, and with the title's upscaling
/// since the last present its preparation recorded on `list`, which runs
/// before the present.
pub(crate) fn before_present(list: &ID3D12GraphicsCommandList, swap_chain: *mut c_void, size: (u32, u32), format: DXGI_FORMAT) {
    if !wrapped() {
        return;
    }
    let Some(api) = api() else { return };
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = state.as_mut() else { return };
    let _ = s.swap;
    if let Some(p) = &pending {
        // (`FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT`: bit 0.)
        let flags = (p.frame.flags & SHARED_FLAGS) | u32::from(asynchronous());
        let key = [size.0, size.1, p.frame.max_render[0], p.frame.max_render[1], surface(format), flags];
        if s.context.as_ref().is_none_or(|c| c.1 != key) {
            // shortcut: a context made for other sizes is left as it is
            // (the GPU may still use it); that is a resize, which is rare.
            let Some(device) = crate::host::host().map(|h| h.device.clone()) else { return };
            let mut backend = Backend { header: Header { kind: BACKEND_DX12, next: null_mut() }, device: device.as_raw() };
            let mut version = Version { header: Header { kind: VERSION, next: &raw mut backend.header }, version: API_VERSION };
            let mut create = CreateDesc {
                header: Header { kind: CREATE, next: &raw mut version.header },
                flags: key[5],
                display: [key[0], key[1]],
                max_render: [key[2], key[3]],
                format: key[4],
            };
            let mut context = Box::new(null_mut::<c_void>());
            // SAFETY: the library's creation with a chain of live descriptions.
            let code = unsafe { (api.create)(&raw mut *context, &raw mut create.header, std::ptr::null()) };
            if code != OK {
                if !s.said {
                    s.said = true;
                    tracing::warn!(code, ?key, "frame generation: the library made no context; frames go out without generated ones");
                }
                return;
            }
            tracing::info!(?size, max_render = ?p.frame.max_render, format = format.0, flags = key[5], "frame generation: context made");
            s.context = Some((context, key));
        }
    }
    let frame = s.frame;
    let Some((context, key)) = s.context.as_mut() else { return };
    let place: *mut *mut c_void = &raw mut **context;
    let configure = Configure {
        header: Header { kind: CONFIGURE, next: null_mut() },
        swap_chain,
        present: std::ptr::null(),
        present_context: null_mut(),
        generate: Some(generate),
        generate_context: place.cast(),
        enabled: pending.is_some(),
        asynchronous: asynchronous(),
        hudless: Resource::NONE,
        flags: 0,
        only_generated: false,
        rect: [0, 0, key[0] as i32, key[1] as i32],
        frame,
    };
    // SAFETY: the library's context and a configuration of live objects.
    let code = unsafe { (api.configure)(place, &raw const configure.header) };
    if code != OK {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(code, "frame generation: the library refused the configuration"));
    }
    if let Some(p) = pending {
        let f = p.frame;
        let prepare = Prepare {
            header: Header { kind: PREPARE_V2, next: null_mut() },
            frame,
            flags: 0,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            motion_scale: f.motion_scale,
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.near,
            far: f.far,
            fov: f.fov,
            meters: f.meters,
            depth: p.depth,
            motion: p.motion,
            camera: [[0.0; 3]; 4],
        };
        // SAFETY: the library's context; the list is open, and our copies live.
        let code = unsafe { (api.dispatch)(place, &raw const prepare.header) };
        if code != OK {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(code, "frame generation: the library refused the preparation"));
        } else if frame < 3 || frame.is_power_of_two() {
            tracing::info!(frame, render = ?f.render, "frame generation: a frame prepared");
        }
    }
    s.frame += 1;
}
