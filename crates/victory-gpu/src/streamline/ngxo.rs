//! DLSS interface through the OptiScaler proxy, for cards DLSS does not run
//! on but whose driver answers NGX with FSR 4.1.2 (RDNA2 with the FSR 4.1.2
//! driver component: `amdxcffx64.dll` in the driver's DriverStore). Off by
//! default; `VICTORY_FSR4=1` turns it on.
//!
//! - `VICTORY_OPTISCALER_DLL`: the proxy DLL of the OptiScaler that speaks
//!   the NGX API (`NVSDK_NGX_D3D12_*`) and routes to FSR 4 through the
//!   driver's provider. Default: `OptiScaler.dll` in
//!   `VICTORY_HOME\optiscaler\`.
//!
//! The flow mirrors the frame generation one (`fsr.rs`): the title's upscale
//! dispatch (same textures, same output) is routed here, the OptiScaler
//! proxy runs the FSR 4.1.2 ML upscaler through the driver's provider, and
//! the title receives a sharp picture in the same place its own upscaler
//! would have left it. The frame generation keeps working on top, now
//! interpolating a sharp base (less ghosting).

use std::ffi::{c_void, CStr};
use std::path::PathBuf;
use std::ptr::addr_of;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::Library;
use crate::object::Object;
use crate::resource;

const OK: i32 = 0;

// NGX feature: SuperSampling (DLSS). The proxy routes it to FSR 4.
const FEATURE_SUPER_SAMPLING: u32 = 1;
// The NGX SDK version the proxy speaks (1.5.0).
const VERSION_API: u32 = 0x15;

// Parameter names of the NGX DLSS interface (the proxy reads these; the
// names are the official ones of the NGX SDK).
const P_COLOR: &str = "Color";
const P_DEPTH: &str = "Depth";
const P_MOTION_VECTORS: &str = "MotionVectors";
const P_EXPOSURE: &str = "ExposureTexture";
const P_OUTPUT: &str = "Output";
const P_JITTER_X: &str = "Jitter.Offset.X";
const P_JITTER_Y: &str = "Jitter.Offset.Y";
const P_MOTION_SCALE_X: &str = "Motion.Vectors.Scale.X";
const P_MOTION_SCALE_Y: &str = "Motion.Vectors.Scale.Y";
const P_WIDTH: &str = "Width";
const P_HEIGHT: &str = "Height";
const P_RESET: &str = "Reset";
const P_SHARPNESS: &str = "Sharpness";
const P_PERF_QUALITY: &str = "PerfQualityValue";
const P_OPTISCALER_MARK: &str = "OptiScaler";

// DLSS feature flags of the create parameters: vectors at the scene's size,
// jittered, inverted depth, auto exposure — the same concepts the frame
// generation wrapper carries.
const FLAG_MV_LOW_RES: u32 = 1 << 1;
const FLAG_MV_JITTERED: u32 = 1 << 2;
const FLAG_DEPTH_INVERTED: u32 = 1 << 3;
const FLAG_AUTO_EXPOSURE: u32 = 1 << 6;
// The flag parameter of the create, and its name (the NGX DLSS create).
const P_DLSS_FLAGS: &str = "DLSS.Feature.Flags";

type Parameter = c_void;
type Handle = c_void;

// NGX functions of the proxy (the signatures of the NGX SDK).
type OnInitWithDevice = unsafe extern "system" fn(
    app_id: u64,
    app_data_path: *const u16,
    device: *mut c_void,
    feature_info: *const c_void,
    sdk_version: u32,
) -> i32;
type OnShutdown1 = unsafe extern "system" fn(device: *mut c_void) -> i32;
type OnAllocateParameters = unsafe extern "system" fn(parameters: *mut *mut Parameter) -> i32;
type OnDestroyParameters = unsafe extern "system" fn(parameters: *mut Parameter) -> i32;
type OnCreateFeature = unsafe extern "system" fn(
    cmd_list: *mut c_void,
    feature: u32,
    parameters: *mut Parameter,
    out_handle: *mut *mut Handle,
) -> i32;
type OnReleaseFeature = unsafe extern "system" fn(handle: *mut Handle) -> i32;
type OnEvaluateFeatureC = unsafe extern "system" fn(
    cmd_list: *mut c_void,
    handle: *const Handle,
    parameters: *const Parameter,
    callback: *const c_void,
) -> i32;
type OnSetULL = unsafe extern "system" fn(parameters: *mut Parameter, name: *const u8, value: u64);
type OnSetF = unsafe extern "system" fn(parameters: *mut Parameter, name: *const u8, value: f32);
type OnSetUI = unsafe extern "system" fn(parameters: *mut Parameter, name: *const u8, value: u32);
type OnSetD3d12Resource =
    unsafe extern "system" fn(parameters: *mut Parameter, name: *const u8, value: *mut c_void);

/// The NGX functions of the proxy.
struct Ngx {
    _lib: Library,
    init_with_device: OnInitWithDevice,
    shutdown1: OnShutdown1,
    allocate_parameters: OnAllocateParameters,
    destroy_parameters: OnDestroyParameters,
    create_feature: OnCreateFeature,
    release_feature: OnReleaseFeature,
    evaluate_feature_c: OnEvaluateFeatureC,
    set_ull: OnSetULL,
    set_f: OnSetF,
    set_ui: OnSetUI,
    set_d3d12_resource: OnSetD3d12Resource,
}

static NGX: OnceLock<Option<Ngx>> = OnceLock::new();

/// Whether the FSR 4 route is asked for (`VICTORY_FSR4=1`).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FSR4").is_some_and(|v| v == "1"))
}
static INITIALIZED: AtomicBool = AtomicBool::new(false);
/// The DLSS feature handle the proxy gave us (set by [`create_feature`]).
static HANDLE: AtomicUsize = AtomicUsize::new(0);
/// The state the proxy must be told about: the reset flag of the last
/// evaluate, and the render size it was created for.
static RESET_LAST: AtomicBool = AtomicBool::new(true);
static SIZES: Mutex<Option<([u32; 2], [u32; 2])>> = Mutex::new(None);

/// The proxy DLL of the OptiScaler, looked up in `VICTORY_HOME\optiscaler\`.
fn proxy_dll() -> Option<PathBuf> {
    static DLL: OnceLock<Option<PathBuf>> = OnceLock::new();
    DLL.get_or_init(|| {
        let asked = std::env::var_os("VICTORY_OPTISCALER_DLL").map(PathBuf::from);
        asked.or_else(|| {
            std::env::var_os("VICTORY_HOME")
                .map(|home| PathBuf::from(home).join("optiscaler").join("OptiScaler.dll"))
        })
    })
    .as_ref()
    .filter(|path| path.exists())
    .cloned()
}

fn ngx() -> Option<&'static Ngx> {
    NGX.get_or_init(|| {
        if !on() {
            return None;
        }
        let Some(path) = proxy_dll() else {
            tracing::warn!("FSR4: no OptiScaler proxy DLL found (VICTORY_HOME\\optiscaler\\OptiScaler.dll or VICTORY_OPTISCALER_DLL); the title's own upscaling runs");
            return None;
        };
        let wide: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str().encode_wide().chain(Some(0)).collect()
        };
        // SAFETY: loading the OptiScaler proxy DLL by its path.
        let hmodule = unsafe {
            windows_sys::Win32::System::LibraryLoader::LoadLibraryExW(
                wide.as_ptr() as *mut u16,
                std::ptr::null_mut(),
                0,
            )
        };
        if hmodule.is_null() {
            tracing::warn!("FSR4: the OptiScaler proxy DLL did not load");
            return None;
        }
        let lib = Library(hmodule);
        let get = |name: &str| -> Option<usize> {
            // SAFETY: a live library and a valid name.
            let name_c = std::ffi::CString::new(name).ok()?;
            let addr = unsafe {
                windows_sys::Win32::System::LibraryLoader::GetProcAddress(
                    lib.0,
                    name_c.as_ptr().cast(),
                )
            };
            addr.map(|a| a as usize)
        };
        let missing = |name: &str| {
            tracing::warn!(name, "FSR4: the OptiScaler proxy DLL lacks an NGX export");
        };
        let Some(init_addr) = get("NVSDK_NGX_D3D12_Init") else {
            missing("NVSDK_NGX_D3D12_Init");
            return None;
        };
        let Some(shutdown_addr) = get("NVSDK_NGX_D3D12_Shutdown1") else {
            missing("NVSDK_NGX_D3D12_Shutdown1");
            return None;
        };
        let Some(allocate_addr) = get("NVSDK_NGX_D3D12_AllocateParameters") else {
            missing("NVSDK_NGX_D3D12_AllocateParameters");
            return None;
        };
        let Some(destroy_addr) = get("NVSDK_NGX_D3D12_DestroyParameters") else {
            missing("NVSDK_NGX_D3D12_DestroyParameters");
            return None;
        };
        let Some(create_addr) = get("NVSDK_NGX_D3D12_CreateFeature") else {
            missing("NVSDK_NGX_D3D12_CreateFeature");
            return None;
        };
        let Some(release_addr) = get("NVSDK_NGX_D3D12_ReleaseFeature") else {
            missing("NVSDK_NGX_D3D12_ReleaseFeature");
            return None;
        };
        let Some(evaluate_addr) = get("NVSDK_NGX_D3D12_EvaluateFeature_C") else {
            missing("NVSDK_NGX_D3D12_EvaluateFeature_C");
            return None;
        };
        let Some(set_ull_addr) = get("NVSDK_NGX_Parameter_SetULL") else {
            missing("NVSDK_NGX_Parameter_SetULL");
            return None;
        };
        let Some(set_f_addr) = get("NVSDK_NGX_Parameter_SetF") else {
            missing("NVSDK_NGX_Parameter_SetF");
            return None;
        };
        let Some(set_ui_addr) = get("NVSDK_NGX_Parameter_SetUI") else {
            missing("NVSDK_NGX_Parameter_SetUI");
            return None;
        };
        let Some(set_d3d12_addr) = get("NVSDK_NGX_Parameter_SetD3d12Resource") else {
            missing("NVSDK_NGX_Parameter_SetD3d12Resource");
            return None;
        };
        let init_with_device =
            unsafe { std::mem::transmute::<usize, OnInitWithDevice>(init_addr) };
        let shutdown1 =
            unsafe { std::mem::transmute::<usize, OnShutdown1>(shutdown_addr) };
        let allocate_parameters = unsafe {
            std::mem::transmute::<usize, OnAllocateParameters>(allocate_addr)
        };
        let destroy_parameters = unsafe {
            std::mem::transmute::<usize, OnDestroyParameters>(destroy_addr)
        };
        let create_feature =
            unsafe { std::mem::transmute::<usize, OnCreateFeature>(create_addr) };
        let release_feature =
            unsafe { std::mem::transmute::<usize, OnReleaseFeature>(release_addr) };
        let evaluate_feature_c = unsafe {
            std::mem::transmute::<usize, OnEvaluateFeatureC>(evaluate_addr)
        };
        let set_ull =
            unsafe { std::mem::transmute::<usize, OnSetULL>(set_ull_addr) };
        let set_f = unsafe { std::mem::transmute::<usize, OnSetF>(set_f_addr) };
        let set_ui = unsafe { std::mem::transmute::<usize, OnSetUI>(set_ui_addr) };
        let set_d3d12_resource = unsafe {
            std::mem::transmute::<usize, OnSetD3d12Resource>(set_d3d12_addr)
        };
        Some(Ngx {
            _lib: lib,
            init_with_device,
            shutdown1,
            allocate_parameters,
            destroy_parameters,
            create_feature,
            release_feature,
            evaluate_feature_c,
            set_ull,
            set_f,
            set_ui,
            set_d3d12_resource,
        })
    })
    .as_ref()
}

/// Whether the NGX route is serving: `VICTORY_FSR4=1`, the OptiScaler proxy
/// DLL found and loaded, and NGX initialised on the device. The title's
/// resources (`Object`s of ours) go through `crate::resource::host_copy` to
/// become the `ID3D12Resource`s the proxy's FSR 4.1.2 reads — that conversion
/// happens at [`super::upscale`]. The route turns on with `VICTORY_FSR4=1`
/// and the OptiScaler DLL in `VICTORY_HOME\optiscaler\`.
pub(crate) fn serving() -> bool {
    // The PC upscaler (`ffx4`) serves first; this route is opt-in on its own
    // switch: it hands the driver's NGX a command list of ours, which the
    // driver reads as a D3D12 one.
    std::env::var("VICTORY_FSR4_NGX").is_ok_and(|v| v.trim() == "1")
        && INITIALIZED.load(Ordering::Relaxed)
        && ngx().is_some()
}

/// Initializes NGX on the device. Called with the device when the host
/// device is made; the DLSS feature itself is created at the first upscale,
/// when the title's sizes are known ([`upscale`]).
pub(crate) fn init_with_device(device: &ID3D12Device) {
    let Some(ngx) = ngx() else { return };
    if INITIALIZED.swap(true, Relaxed) {
        return;
    }
    // SAFETY: the host device, a null data path and the NGX SDK version the
    // proxy speaks.
    let result = unsafe {
        (ngx.init_with_device)(
            0,
            std::ptr::null(),
            unsafe { std::mem::transmute::<&ID3D12Device, *mut c_void>(device) },
            std::ptr::null(),
            VERSION_API,
        )
    };
    if result != OK as i32 {
        tracing::warn!(result, "FSR4: NGX init failed; the title's own upscaling runs");
        INITIALIZED.store(false, Relaxed);
    }
}

/// Creates the DLSS feature: parameters allocated, sized and flagged, then
/// the create. The handle lands in [`HANDLE`].
fn create_feature(ngx: &Ngx, render: [u32; 2], output: [u32; 2]) -> bool {
    let mut params: *mut Parameter = std::ptr::null_mut();
    // SAFETY: a live proxy of ours.
    let allocated = unsafe { (ngx.allocate_parameters)(&mut params) };
    if allocated != OK || params.is_null() {
        return false;
    }
    let name = |params: *mut Parameter, name: &str| name.as_bytes().as_ptr().cast();
    // SAFETY: a live proxy, parameter block and string names.
    unsafe {
        (ngx.set_ui)(params, name(params, P_WIDTH), render[0]);
        (ngx.set_ui)(params, name(params, P_HEIGHT), render[1]);
        (ngx.set_ui)(params, name(params, P_DLSS_FLAGS), FLAG_MV_LOW_RES | FLAG_MV_JITTERED | FLAG_DEPTH_INVERTED | FLAG_AUTO_EXPOSURE);
    }
    let mut handle: *mut Handle = std::ptr::null_mut();
    // SAFETY: a live proxy and parameter block; the null command list is
    // what NGX asks for at creation time.
    let result = unsafe { (ngx.create_feature)(std::ptr::null_mut(), FEATURE_SUPER_SAMPLING, params, &mut handle) };
    // SAFETY: parameters we allocated.
    unsafe { (ngx.destroy_parameters)(params) };
    if result != OK || handle.is_null() {
        tracing::warn!(result, "FSR4: the DLSS feature creation failed");
        return false;
    }
    HANDLE.store(handle as usize, Relaxed);
    *SIZES.lock().unwrap_or_else(|e| e.into_inner()) = Some((render, output));
    true
}

/// One upscaling, in the frame generation wrapper's terms: the resources of
/// the last upscale the title submitted (colour, depth, motion vectors,
/// exposure, output), the camera bits, and what the frame generation notes.
pub(crate) struct Upscale {
    /// (resource, state), by [`super::COLOUR`] etc.
    pub resources: [(usize, u32); 7],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub render_size: [u32; 2],
    pub output_size: [u32; 2],
    pub frame_ms: f32,
    pub pre_exposure: f32,
    pub reset: bool,
    /// The command list the title recorded its upscaling on: the FSR 4
    /// evaluate is recorded into it too.
    pub list: usize,
}

/// The frame's upscaling, through the proxy: the resources of the title's
/// upscale dispatch into the NGX parameters, and the evaluate. The DLSS
/// feature is created at the first upscale, with the sizes the title asks.
pub(crate) fn upscale(up: &Upscale) -> bool {
    let Some(ngx) = ngx() else { return false };
    if !INITIALIZED.load(Relaxed) {
        return false;
    }
    let handle = HANDLE.load(Relaxed);
    if handle == 0 {
        // The DLSS feature's first creation, with the sizes the title asks.
        if !create_feature(ngx, up.render_size, up.output_size) {
            return false;
        }
        tracing::info!(
            render = ?up.render_size,
            output = ?up.output_size,
            "FSR4: DLSS feature created through the OptiScaler proxy (FSR 4.1.2 by the driver)"
        );
    }
    let mut params: *mut Parameter = std::ptr::null_mut();
    // SAFETY: a live proxy of ours.
    let allocated = unsafe { (ngx.allocate_parameters)(&mut params) };
    if allocated != OK || params.is_null() {
        return false;
    }
    let name = |name: &str| name.as_bytes().as_ptr().cast();
    // The resources of the title's dispatch: colour, depth, motion vectors,
    // exposure, output — the same textures its own upscaler would use. The
    // resources arrive as our `Object`s; `host_copy` turns them into the real
    // `ID3D12Resource`s the proxy's FSR 4.1.2 reads.
    let set_resource = |name: &str, resource: usize| {
        if resource != 0 {
            let copy = resource::host_copy(resource as *const Object);
            let texture = copy.as_deref().map(|c| addr_of!(c.texture));
            match texture {
                Some(texture) => {
                    // SAFETY: a live proxy and a live resource of ours.
                    unsafe { (ngx.set_d3d12_resource)(params, name.as_bytes().as_ptr().cast(), texture as *const ID3D12Resource as *mut c_void) };
                }
                None => tracing::warn!(name, "FSR4: no host copy for resource; the FSR 4.1.2 evaluate will read nothing"),
            }
        }
    };
    set_resource(P_COLOR, up.resources[0].0);
    set_resource(P_DEPTH, up.resources[1].0);
    set_resource(P_MOTION_VECTORS, up.resources[2].0);
    set_resource(P_EXPOSURE, up.resources[3].0);
    set_resource(P_OUTPUT, up.resources[6].0);
    // SAFETY: a live proxy and string names.
    unsafe {
        (ngx.set_f)(params, name(P_JITTER_X), up.jitter[0]);
        (ngx.set_f)(params, name(P_JITTER_Y), up.jitter[1]);
        (ngx.set_f)(params, name(P_MOTION_SCALE_X), up.motion_scale[0]);
        (ngx.set_f)(params, name(P_MOTION_SCALE_Y), up.motion_scale[1]);
        (ngx.set_ui)(params, name(P_WIDTH), up.render_size[0]);
        (ngx.set_ui)(params, name(P_HEIGHT), up.render_size[1]);
        (ngx.set_ui)(params, name(P_RESET), u32::from(up.reset));
        (ngx.set_f)(params, name(P_SHARPNESS), 0.0);
        (ngx.set_f)(params, name(P_PERF_QUALITY), 0.0);
    }
    let reset_changed = RESET_LAST.swap(up.reset, Relaxed) != up.reset;
    let _ = reset_changed;
    let result = unsafe {
        (ngx.evaluate_feature_c)(up.list as *mut c_void, handle as *const Handle, params, std::ptr::null())
    };
    // SAFETY: parameters we allocated.
    unsafe { (ngx.destroy_parameters)(params) };
    if result != OK {
        tracing::warn!(result, "FSR4: an evaluate failed; the title's own upscaling runs this frame");
        return false;
    }
    true
}

/// The feature and NGX are let go (the device went, or the run ends).
pub(crate) fn shutdown(device: &ID3D12Device) {
    let Some(ngx) = ngx() else { return };
    let handle = HANDLE.swap(0, Relaxed);
    if handle != 0 {
        // SAFETY: a live proxy and a live feature handle of ours.
        unsafe { (ngx.release_feature)(handle as *mut Handle) };
    }
    if INITIALIZED.swap(false, Relaxed) {
        // SAFETY: the host device.
        unsafe { (ngx.shutdown1)(unsafe { std::mem::transmute::<&ID3D12Device, *mut c_void>(device) }) };
    }
}
