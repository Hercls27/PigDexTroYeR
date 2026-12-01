//! AMD FSR 4, the PC upscaler (`amd_fidelityfx_upscaler_dx12.dll`), serving
//! the title's FidelityFX upscalings in place of its console FSR 3.1.5 one.
//!
//! The title's textures are our host copies, in the states the title's own
//! upscaler asks for; the dispatch is recorded into the title's own host
//! command list, on the real host device. Nothing of the emulated device
//! reaches AMD's DLL: it sees one device, one list, seven textures.
//!
//! - `VICTORY_FSR4=1`: the route is on.
//! - `VICTORY_FSR4_DIR`: the folder of `amd_fidelityfx_upscaler_dx12.dll` and
//!   `amd_fidelityfx_loader_dx12.dll` (default: `VICTORY_FIDELITYFX_DIR`, else
//!   a `fidelityfx` folder beside our exe).
//! - `VICTORY_FSR4_UNSIGNED=1`: load them without checking their Authenticode
//!   signatures (AMD's builds before signing).
//!
//! Anything missing leaves the title's own upscaling as it was, with a line in
//! the log: [`upscale`] refuses and `victory_hle` runs the title's DLL.

use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::*};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::fsr::{Dims, Floats, Header, Resource, ffx_state, surface_format};
use super::{Library, plan};

const LOADER: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER: &str = "amd_fidelityfx_upscaler_dx12.dll";

// Structure types (`ffx_api.h`, `ffx_upscale.h`, `ffx_api_dx12.h`).
const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
/// High dynamic range, display-resolution motion vectors, their jitter
/// cancellation, inverted and infinite depth, automatic exposure: the create
/// flags the title's own upscaler asked for (it passes the same bits).
const CREATE_FLAGS: u32 = 0x3f;
const OK: u32 = 0;

type Context = *mut c_void;
type Create = unsafe extern "C" fn(context: *mut Context, desc: *mut Header, memory: *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(context: *mut Context, memory: *const c_void) -> u32;
type Dispatch = unsafe extern "C" fn(context: *mut Context, desc: *mut Header) -> u32;

/// `ffxCreateContextDescDx12Backend`.
#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

/// 0x30 bytes: `ffxCreateContextDescUpscale`.
#[repr(C)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: Dims,
    max_output: Dims,
    message: *mut c_void,
}

/// 0x1b0 bytes: `ffxDispatchDescUpscale`.
#[repr(C)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    color: Resource,
    depth: Resource,
    motion_vectors: Resource,
    exposure: Resource,
    reactive: Resource,
    transparency: Resource,
    output: Resource,
    jitter: Floats,
    motion_scale: Floats,
    render: Dims,
    upscale: Dims,
    enable_sharpening: bool,
    sharpness: f32,
    frame_time: f32,
    pre_exposure: f32,
    reset: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov: f32,
    view_space_to_meters: f32,
    flags: u32,
}

/// The loader's exports.
struct Ffx {
    _loader: Library,
    _upscaler: Library,
    create: Create,
    destroy: Destroy,
    dispatch: Dispatch,
}

// SAFETY: module handles and function addresses only.
unsafe impl Send for Ffx {}
// SAFETY: as above.
unsafe impl Sync for Ffx {}

static FFX: OnceLock<Ffx> = OnceLock::new();
static DEVICE: OnceLock<ID3D12Device> = OnceLock::new();

/// What is kept from frame to frame: the context, and the sizes and flags it
/// was made for.
struct Live {
    context: Box<Context>,
    render: [u32; 2],
    output: [u32; 2],
    flags: u32,
}

// SAFETY: the context is used under the lock, on the title's thread.
unsafe impl Send for Live {}

static LIVE: std::sync::Mutex<Option<Live>> = std::sync::Mutex::new(None);

fn live() -> std::sync::MutexGuard<'static, Option<Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Dispatches served, and dispatches the upscaler refused.
static SERVED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_FSR4=1`.
pub(crate) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_FSR4").is_ok_and(|v| v.trim() == "1"))
}

/// The route is serving: asked for, the DLLs in, and a device.
pub(crate) fn serving() -> bool {
    asked() && FFX.get().is_some() && DEVICE.get().is_some()
}

/// `VICTORY_FSR4_DIR`, else `VICTORY_FIDELITYFX_DIR`, else a `fidelityfx`
/// folder beside our exe.
pub(crate) fn dir_from_env() -> PathBuf {
    match std::env::var_os("VICTORY_FSR4_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => super::fsr::dir_from_env(),
    }
}

/// What AMD's upscaler says of what it is given.
extern "C" fn message(kind: u32, text: *const u16) {
    let mut units = Vec::new();
    if !text.is_null() {
        let mut i = 0isize;
        // SAFETY: a NUL-terminated wide string of the provider, in its memory.
        unsafe {
            loop {
                let unit = *text.offset(i);
                if unit == 0 || units.len() == 1024 {
                    break;
                }
                units.push(unit);
                i += 1;
            }
        }
    }
    tracing::warn!(kind, "FSR 4: {}", String::from_utf16_lossy(&units));
}

/// The host device is made: AMD's DLLs are loaded, and the upscaler is given
/// the device itself (not a proxy of ours: nothing of the emulated device
/// reaches it).
pub(crate) fn device_made(device: &ID3D12Device) {
    if !asked() {
        return;
    }
    let _ = DEVICE.set(device.clone());
    let dir = dir_from_env();
    match load(&dir) {
        Ok(ffx) => {
            let _ = FFX.set(ffx);
            tracing::info!(folder = %dir.display(), "FSR 4: the PC upscaler's DLLs are in; the title's FidelityFX upscalings are served by it");
        }
        Err(why) => tracing::warn!(folder = %dir.display(), "FSR 4: {why}; the title's own upscaling runs"),
    }
}

fn load(dir: &Path) -> Result<Ffx, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let unsigned = std::env::var("VICTORY_FSR4_UNSIGNED").is_ok_and(|v| v.trim() == "1");
    let open = |name: &str| -> Result<Library, String> {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(format!("{} is missing", path.display()));
        }
        if unsigned {
            tracing::warn!(dll = %path.display(), "FSR 4: loaded without its signature checked (VICTORY_FSR4_UNSIGNED=1)");
        } else {
            super::verify_signature(&path)?;
        }
        let file = super::wide(&path);
        // Its own folder and System32 only, never the current folder.
        // SAFETY: a NUL-terminated full path.
        let module = unsafe {
            LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
        }
        Ok(Library(module))
    };
    // The upscaler first, by its full path: the loader then finds it in.
    let upscaler = open(UPSCALER)?;
    let loader = open(LOADER)?;
    let module = loader.0;
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{LOADER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Ffx {
        create: get!(c"ffxCreateContext", Create),
        destroy: get!(c"ffxDestroyContext", Destroy),
        dispatch: get!(c"ffxDispatch", Dispatch),
        _loader: loader,
        _upscaler: upscaler,
    })
}

fn create_context(ffx: &Ffx, device: &ID3D12Device, render: [u32; 2], output: [u32; 2], flags: u32) -> Option<Box<Context>> {
    let mut backend = Backend { header: Header::new(CREATE_BACKEND_DX12), device: device.as_raw() };
    let mut create = CreateUpscale {
        header: Header::new(CREATE_UPSCALE).then((&raw mut backend).cast()),
        flags,
        max_render: render.into(),
        max_output: output.into(),
        message: message as *const () as *mut c_void,
    };
    let mut context: Box<Context> = Box::new(std::ptr::null_mut());
    // SAFETY: filled descriptions that live through the call.
    let code = unsafe { (ffx.create)(&mut *context, (&raw mut create).cast(), std::ptr::null()) };
    if code != OK || context.is_null() {
        tracing::warn!(code, render = ?render, output = ?output, flags, "FSR 4: the upscaler's context was not made; the title's own upscaling runs");
        return None;
    }
    Some(context)
}

fn destroy(ffx: &Ffx, live: Live) {
    let Live { mut context, .. } = live;
    // SAFETY: our own context, still alive.
    let code = unsafe { (ffx.destroy)(&mut *context, std::ptr::null()) };
    if code != OK {
        tracing::warn!(code, "FSR 4: the upscaler's context was not destroyed");
    }
}

/// The title's seven resources as the upscaler's: our host copies, in the
/// states the title's own upscaler asked for (its FidelityFX states turn into
/// D3D12 ones as for DLSS).
fn resources(up: &super::Upscale) -> Result<[Resource; 7], &'static str> {
    let mut copies: [Option<std::sync::Arc<crate::resource::HostTexture>>; 7] = Default::default();
    for (i, &(resource, _)) in up.resources.iter().enumerate() {
        if resource.is_null() {
            continue;
        }
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy");
        };
        copies[i] = Some(copy);
    }
    for &i in &[super::COLOUR, super::DEPTH, super::MOTION, super::OUTPUT] {
        if copies[i].is_none() {
            return Err("a required texture (colour, depth, motion vectors, output) is missing");
        }
    }
    let mut resources = [Resource::ZERO; 7];
    for (i, copy) in copies.iter().enumerate() {
        let Some(copy) = copy else { continue };
        let state = if i == super::OUTPUT { plan::output_state(up.resources[i].1) } else { plan::input_state(up.resources[i].1) };
        resources[i] = Resource::texture(&copy.texture, state);
        if resources[i].format() == 0 {
            // SAFETY: a live resource.
            let desc = unsafe { copy.texture.GetDesc() };
            tracing::warn!(slot = i, dxgi_format = desc.Format.0, "FSR 4: a texture of the upscaling has a format its API does not name; the title's own upscaling runs");
            return Err("a texture of the upscaling has a format FSR 4 does not name");
        }
    }
    Ok(resources)
}

/// One upscaling's inputs, held until its place in the title's list is
/// translated: with `VICTORY_THIN=1` the title's list has no host list on the
/// title's thread, and the upscaling is recorded when it is (the same way
/// DLSS does it, [`crate::list::external`]).
struct Work {
    copies: [Option<std::sync::Arc<crate::resource::HostTexture>>; 7],
    states: [u32; 7],
    camera: super::plan::Camera,
    sharpening: bool,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    render: [u32; 2],
    output: [u32; 2],
    flags: u32,
}

/// One upscaling, on the title's thread: recorded into the title's own host
/// list with the same textures its own upscaler would read and write. `Ok`
/// means the title's own must not run.
pub(crate) fn upscale(up: &super::Upscale) -> Result<(), &'static str> {
    if FFX.get().is_none() {
        return Err("the FSR 4 upscaler is not loaded");
    }
    let render = up.camera.render;
    let output = up.camera.output;
    if render.contains(&0) || output.contains(&0) {
        return Err("an empty render or output size");
    }
    // The textures, their states and their formats are checked here: the
    // title's own upscaling runs for this frame if one is not fit.
    resources(up)?;
    let mut copies: [Option<std::sync::Arc<crate::resource::HostTexture>>; 7] = Default::default();
    let mut states = [0u32; 7];
    for (i, &(resource, state)) in up.resources.iter().enumerate() {
        if resource.is_null() {
            continue;
        }
        copies[i] = crate::resource::host_copy(resource);
        states[i] = if i == super::OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
    }
    let work = Work {
        copies,
        states,
        camera: up.camera,
        sharpening: up.sharpening,
        sharpness: up.sharpness,
        frame_ms: up.frame_ms,
        pre_exposure: up.pre_exposure,
        render,
        output,
        flags: up.camera.flags & CREATE_FLAGS,
    };
    if let Some(host) = crate::list::host_list(up.list) {
        return record(host, work);
    }
    let accepted = crate::list::external(up.list, Box::new(move |host| record(host, work).is_ok()));
    if accepted {
        Ok(())
    } else {
        Err("the title's list records nowhere (no host list yet)")
    }
}

/// Records one upscaling into `host`: `Ok` means the title's own must not run.
fn record(host: &crate::host::HostList, work: Work) -> Result<(), &'static str> {
    let Some(ffx) = FFX.get() else { return Err("the FSR 4 upscaler is not loaded") };
    let Some(device) = DEVICE.get() else { return Err("the FSR 4 upscaler has no device") };
    let Work { copies, states, camera, sharpening, sharpness, frame_ms, pre_exposure, render, output, flags } = work;
    let mut resources = [Resource::ZERO; 7];
    for (i, copy) in copies.iter().enumerate() {
        let Some(copy) = copy else { continue };
        resources[i] = Resource::texture(&copy.texture, states[i]);
    }
    let mut guard = live();
    let stale = guard.as_ref().is_some_and(|live| {
        live.render[0] < render[0] || live.render[1] < render[1] || live.output != output || live.flags != flags
    });
    if stale {
        // Everything sent so far is waited for: what was recorded with the old
        // context has run before it goes.
        crate::host::settle_now(crate::host::WHY_SYNC);
        if let Some(old) = guard.take() {
            destroy(ffx, old);
        }
        tracing::info!(render = ?render, output = ?output, flags, "FSR 4: its context is made again for other sizes");
    }
    if guard.is_none() {
        let Some(context) = create_context(ffx, device, render, output, flags) else {
            return Err("the FSR 4 upscaler's context could not be made");
        };
        tracing::info!(
            render = ?render,
            output = ?output,
            flags,
            near = camera.near,
            far = camera.far,
            fov = camera.fov_y,
            "FSR 4: its context was made (the PC upscaler, on the host device)"
        );
        *guard = Some(Live { context, render, output, flags });
    }
    let Some(live) = guard.as_mut() else { unreachable!() };
    let exposure = if pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    let mut dispatch = DispatchUpscale {
        header: Header::new(DISPATCH_UPSCALE),
        command_list: host.list.as_raw(),
        color: resources[super::COLOUR],
        depth: resources[super::DEPTH],
        motion_vectors: resources[super::MOTION],
        exposure: resources[super::EXPOSURE],
        reactive: resources[super::REACTIVE],
        transparency: resources[5],
        output: resources[super::OUTPUT],
        jitter: camera.jitter.into(),
        motion_scale: camera.motion_scale.into(),
        render: render.into(),
        upscale: output.into(),
        enable_sharpening: sharpening,
        sharpness,
        frame_time: frame_ms,
        pre_exposure: exposure,
        reset: camera.reset,
        camera_near: camera.near,
        camera_far: camera.far,
        camera_fov: camera.fov_y,
        view_space_to_meters: 1.0,
        flags: 0,
    };
    // SAFETY: our own context and a filled description, both live.
    let code = unsafe { (ffx.dispatch)(&mut *live.context, (&raw mut dispatch).cast()) };
    if code != OK {
        let n = REFUSED.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n % 600 == 0 {
            tracing::warn!(code, n, render = ?render, output = ?output, "FSR 4: the upscaler refused a dispatch; the title's own upscaling runs");
        }
        return Err("the FSR 4 upscaler refused this upscaling");
    }
    let n = SERVED.fetch_add(1, Relaxed) + 1;
    if n == 1 {
        tracing::info!(
            render = ?render,
            output = ?output,
            colour = resources[super::COLOUR].format(),
            depth = resources[super::DEPTH].format(),
            motion = resources[super::MOTION].format(),
            output_format = resources[super::OUTPUT].format(),
            sharpening,
            "FSR 4: the first upscaling is its (formats as the FidelityFX API names them)"
        );
    }
    Ok(())
}

/// The context goes (the device went, or the run ends).
pub(crate) fn shutdown() {
    let Some(ffx) = FFX.get() else { return };
    let Some(live) = live().take() else { return };
    destroy(ffx, live);
    tracing::info!(served = SERVED.load(Relaxed), refused = REFUSED.load(Relaxed), "FSR 4: the PC upscaler is let go");
}
