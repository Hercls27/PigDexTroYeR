//! Makes an FSR 4 upscaler context on a real D3D12 device, and optionally
//! dispatches it (a 720p-or-1440p frame of dummy textures, 60 times, timed):
//! whether a PC upscaler DLL runs on this card at all, with no game and none
//! of our device proxy in the way.
//!
//! `cargo run --profile diag -p victory-gpu --features diagnostics --example fsr_probe -- \
//!     <folder> [render_w render_h output_w output_h flags] [dispatch]`

/// A line that is out before the next call (a crash must not eat it).
macro_rules! say {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let mut out = std::io::stdout();
        let _ = writeln!(out, $($t)*);
        let _ = out.flush();
    }};
}

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT,
    DXGI_SAMPLE_DESC,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

const LOADER: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER: &str = "amd_fidelityfx_upscaler_dx12.dll";
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const HOST_BACKEND_DX12: u64 = 0x0002;
const FEATURE_LEVEL_12_0: u32 = 0xc000;

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

impl Header {
    fn new(kind: u64) -> Self {
        Header { kind, next: std::ptr::null_mut() }
    }
}

#[repr(C)]
struct ConfigureGlobalDebug {
    header: Header,
    effect: u64,
    message: *mut c_void,
    level: u32,
}

#[repr(C)]
struct HostBackend {
    header: Header,
    device: *mut c_void,
}

/// 0x30 bytes, the size the PC upscaler's header gives it.
#[repr(C)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ResourceDescription {
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mips: u32,
    flags: u32,
    usage: u32,
}

/// 0x30 bytes: the pointer, the description and the state.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: ResourceDescription,
    state: u32,
}

impl Default for Resource {
    fn default() -> Self {
        Resource { resource: std::ptr::null_mut(), description: ResourceDescription::default(), state: 0 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Floats2 {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Dims2 {
    width: u32,
    height: u32,
}

/// 0x1b0 bytes (ffx_upscale.h, `ffxDispatchDescUpscale`).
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
    jitter: Floats2,
    motion_vector_scale: Floats2,
    render: Dims2,
    upscale: Dims2,
    enable_sharpening: bool,
    sharpness: f32,
    frame_time: f32,
    pre_exposure: f32,
    reset: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov_vertical: f32,
    view_space_to_meters: f32,
    flags: u32,
}

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut c_void, *mut Header) -> u32;

/// `ffxApiMessage`: what the provider says about what it is given.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    let mut units = Vec::new();
    if !text.is_null() {
        let mut i = 0isize;
        // SAFETY: a NUL-terminated wide string of the provider.
        loop {
            let unit = unsafe { *text.offset(i) };
            if unit == 0 {
                break;
            }
            units.push(unit);
            i += 1;
        }
    }
    say!("message        kind={kind} {}", String::from_utf16_lossy(&units));
}
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
/// `ffxDispatch(ffxContext* context, const ffxDispatchDesc* desc)`: a pointer to the handle.
type Dispatch = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;
type CreateDevice = unsafe extern "system" fn(*mut c_void, u32, *const [u8; 16], *mut *mut c_void) -> i32;

const USAGE_READ_ONLY: u32 = 0;
const USAGE_UAV: u32 = 1 << 1;
const USAGE_DEPTHTARGET: u32 = 1 << 2;
const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
const STATE_COMPUTE_READ: u32 = 1 << 2;
const TYPE_TEXTURE2D: u32 = 2;
const FORMAT_R16G16B16A16_FLOAT: u32 = 4;
const FORMAT_R16G16_FLOAT: u32 = 18;
const FORMAT_R32_FLOAT: u32 = 28;

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    units.push(0);
    units
}

fn open(name: &str) -> Result<*mut c_void, String> {
    // A full path: the loader is told to look beside the DLL only.
    let path = std::path::absolute(name).map_err(|e| format!("{name}: {e}"))?;
    let file = wide(&path);
    // SAFETY: a NUL-terminated full path.
    let module = unsafe {
        LoadLibraryExW(
            file.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
    }
    Ok(module.cast())
}

/// A DLL of the system, by bare name (Windows' own folder only).
fn open_system(name: &str) -> Result<*mut c_void, String> {
    let file = wide(Path::new(name));
    // SAFETY: a NUL-terminated name.
    let module = unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
    }
    Ok(module.cast())
}

fn find(module: *mut c_void, name: &CStr) -> Result<*const c_void, String> {
    // SAFETY: a loaded module and a NUL-terminated name.
    unsafe { GetProcAddress(module.cast(), name.as_ptr().cast()) }
        .map(|f| f as *const c_void)
        .ok_or_else(|| format!("{name:?} is not an export"))
}

/// A texture the upscaler can sample (or write), with the state it is made in.
unsafe fn texture(
    device: &ID3D12Device,
    [width, height]: [u32; 2],
    format: DXGI_FORMAT,
    unordered_access: bool,
) -> Result<ID3D12Resource, String> {
    let description = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: if unordered_access {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        },
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 0,
        VisibleNodeMask: 0,
    };
    let state = if unordered_access {
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    } else {
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a description and a heap that live through the call.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &description, state, None, &mut made)
    }
    .map_err(|e| format!("a texture: {e}"))?;
    made.ok_or_else(|| "a texture came back null".to_owned())
}

fn described(resource: &ID3D12Resource, usage: u32, state: u32, format: u32, [width, height]: [u32; 2]) -> Resource {
    Resource {
        resource: unsafe { std::mem::transmute_copy::<ID3D12Resource, *mut c_void>(resource) },
        description: ResourceDescription {
            kind: TYPE_TEXTURE2D,
            format,
            width,
            height,
            depth: 1,
            mips: 1,
            flags: 0,
            usage,
        },
        state,
    }
}

/// A 1x1 `R32_FLOAT` exposure of 1.0, in an upload heap (FSR 4 wants one).
unsafe fn exposure_texture(device: &ID3D12Device) -> Result<ID3D12Resource, String> {
    let description = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: 1,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        // An upload heap only takes row-major textures.
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_UPLOAD,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 0,
        VisibleNodeMask: 0,
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the description and the heap live through the call.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &description,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut made,
        )
    }
    .map_err(|e| format!("an exposure: {e}"))?;
    let resource = made.ok_or_else(|| "an exposure came back null".to_owned())?;
    let mut data: *mut c_void = std::ptr::null_mut();
    // SAFETY: the upload heap of a texture the provider reads.
    unsafe {
        resource.Map(0, None, Some(&mut data)).map_err(|e| format!("exposure map: {e}"))?;
        *data.cast::<f32>() = 1.0;
        resource.Unmap(0, None);
    }
    Ok(resource)
}
fn dispatch(
    device: &ID3D12Device,
    create: Create,
    destroy: Destroy,
    run: Dispatch,
    mut context: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
) -> Result<(), String> {
    let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }) }
        .map_err(|e| format!("a queue: {e}"))?;
    let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
        .map_err(|e| format!("an allocator: {e}"))?;
    let list: ID3D12GraphicsCommandList = unsafe {
        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None::<&ID3D12PipelineState>)
    }
    .map_err(|e| format!("a command list: {e}"))?;
    // A new list is open; close it so the allocator can be reset each round.
    unsafe { list.Close().map_err(|e| format!("list close: {e}"))? };
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(|e| format!("a fence: {e}"))?;
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        return Err("no event".to_owned());
    }
    let _ = &create;
    let color = unsafe { texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, false)? };
    let depth = unsafe { texture(device, render, DXGI_FORMAT_R32_FLOAT, false)? };
    let motion = unsafe { texture(device, render, DXGI_FORMAT_R16G16_FLOAT, false)? };
    let target = unsafe { texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, true)? };
    let _ = &exposure_texture as *const _;
    let mut description = DispatchUpscale {
        header: Header { kind: DISPATCH_UPSCALE, next: std::ptr::null_mut() },
        command_list: unsafe { std::mem::transmute_copy::<ID3D12GraphicsCommandList, *mut c_void>(&list) },
        color: described(&color, USAGE_READ_ONLY, STATE_COMPUTE_READ, FORMAT_R16G16B16A16_FLOAT, render),
        depth: described(&depth, USAGE_DEPTHTARGET, STATE_COMPUTE_READ, FORMAT_R32_FLOAT, render),
        motion_vectors: described(&motion, USAGE_READ_ONLY, STATE_COMPUTE_READ, FORMAT_R16G16_FLOAT, render),
        exposure: Resource::default(),
        reactive: Resource::default(),
        transparency: Resource::default(),
        output: described(&target, USAGE_UAV, STATE_UNORDERED_ACCESS, FORMAT_R16G16B16A16_FLOAT, output),
        jitter: Floats2::default(),
        motion_vector_scale: Floats2 { x: 1.0, y: 1.0 },
        render: Dims2 { width: render[0], height: render[1] },
        upscale: Dims2 { width: output[0], height: output[1] },
        enable_sharpening: true,
        sharpness: 0.2,
        frame_time: 16.6,
        pre_exposure: 1.0,
        reset: true,
        camera_near: 0.1,
        camera_far: 1000.0,
        camera_fov_vertical: 1.0,
        view_space_to_meters: 1.0,
        flags: 0,
    };
    let mut times: Vec<f64> = Vec::new();
    for i in 0..70 {
        // SAFETY: the allocator is only reset after the list was executed and waited on.
        unsafe {
            allocator.Reset().map_err(|e| format!("allocator reset: {e}"))?;
            list.Reset(&allocator, None::<&ID3D12PipelineState>).map_err(|e| format!("list reset: {e}"))?;
        }
        description.reset = i == 0;
        let code = unsafe { run(&raw mut context, (&raw mut description).cast()) };
        if code != 0 {
            return Err(format!("dispatch {i}: code 0x{code:08x}"));
        }
        unsafe { list.Close().map_err(|e| format!("list close: {e}"))? };
        let started = Instant::now();
        let lists = [Some(list.cast::<ID3D12CommandList>().map_err(|e| format!("cast: {e}"))?)];
        unsafe {
            queue.ExecuteCommandLists(&lists);
            queue.Signal(&fence, i + 1).map_err(|e| format!("signal: {e}"))?;
            fence.SetEventOnCompletion(i + 1, HANDLE(event)).map_err(|e| format!("event: {e}"))?;
            WaitForSingleObject(event, INFINITE);
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        if i >= 10 {
            times.push(ms);
        }
        if i == 0 {
            say!("dispatch       first one done (a dispatch the provider accepted)");
        }
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = times[times.len() / 2];
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    say!(
        "timed          n={} min={:.3} ms mediana={:.3} ms media={:.3} ms max={:.3} ms",
        times.len(), times[0], median, mean, times[times.len() - 1]
    );
    let _ = destroy;
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let folder = args.get(1).cloned().unwrap_or_else(|| ".".to_owned());
    let number = |i: usize, default: u32| {
        args.get(i)
            .and_then(|v| match v.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => v.parse().ok(),
            })
            .unwrap_or(default)
    };
    let render = [number(2, 1280), number(3, 720)];
    let output = [number(4, 1920), number(5, 1080)];
    let flags = number(6, 0);
    let dispatch_wanted = args.iter().any(|v| v == "dispatch");
    std::env::set_current_dir(&folder).map_err(|e| format!("{folder}: {e}"))?;
    // The effect first, by its full path: the loader then finds it beside itself.
    let upscaler = open(UPSCALER)?;
    let loader = open(LOADER)?;
    // The upscaler's own exports, not the loader's: the loader crashed inside its own dispatch stub.
    let provider = loader;
    let create: Create = unsafe { std::mem::transmute(find(provider, c"ffxCreateContext")?) };
    let destroy: Destroy = unsafe { std::mem::transmute(find(provider, c"ffxDestroyContext")?) };
    let configure: Configure = unsafe { std::mem::transmute(find(loader, c"ffxConfigure")?) };
    let run: Dispatch = unsafe { std::mem::transmute(find(provider, c"ffxDispatch")?) };
    let d3d12 = open_system("d3d12.dll")?;
    let make_device: CreateDevice = unsafe { std::mem::transmute(find(d3d12, c"D3D12CreateDevice")?) };
    // IID_ID3D12Device, as bytes: 189819f1-1db6-4b57-be54-1821339b85f7.
    let iid: [u8; 16] = [
        0xf1, 0x19, 0x98, 0x18, 0xb6, 0x1d, 0x57, 0x4b, 0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7,
    ];
    let mut device: *mut c_void = std::ptr::null_mut();
    // SAFETY: a real device, the null adapter meaning the default one.
    let hr = unsafe { make_device(std::ptr::null_mut(), FEATURE_LEVEL_12_0, &iid, &mut device) };
    say!("device         0x{hr:08x} 0x{:x}", device as usize);
    if device.is_null() {
        return Err("no device".to_owned());
    }
    let mut backend = HostBackend { header: Header::new(HOST_BACKEND_DX12), device };
    let mut create_desc = CreateUpscale {
        header: Header { kind: CREATE_UPSCALE, next: (&raw mut backend).cast() },
        flags,
        max_render: render,
        max_output: output,
        message: message as *mut c_void,
    };
    say!("sizes          create={} dispatch={}", std::mem::size_of::<CreateUpscale>(), std::mem::size_of::<DispatchUpscale>());
    let mut context: *mut c_void = std::ptr::null_mut();
    say!("asking         render={render:?} output={output:?} flags={flags:#x} upscaler=0x{:x}", upscaler as usize);
    // SAFETY: the structures above live through the call.
    let code = unsafe { create(&mut context, (&raw mut create_desc).cast(), std::ptr::null()) };
    say!("create         code=0x{code:08x} context=0x{:x}", context as usize);
    if code != 0 || context.is_null() {
        return Err("no context".to_owned());
    }
    if dispatch_wanted {
        let real: ID3D12Device = unsafe { std::mem::transmute_copy::<*mut c_void, ID3D12Device>(&device) };
        let result = dispatch(&real, create, destroy, run, context, render, output);
        let code = unsafe { destroy(&mut context, std::ptr::null()) };
        say!("destroy        code=0x{code:08x}");
        result?;
    } else {
        // SAFETY: a context the provider just made.
        let code = unsafe { destroy(&mut context, std::ptr::null()) };
        say!("destroy        code=0x{code:08x}");
    }
    Ok(())
}