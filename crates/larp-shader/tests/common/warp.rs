use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use larp_shader::emit::{HostShader, host::Host, validator::Validator};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

// Agility is private to these two test binaries, not the library or runner.
#[cfg(target_env = "msvc")]
std::arch::global_asm!(
    r#".section .drectve,"yn""#,
    r#".ascii " /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA""#,
);

#[cfg(target_env = "msvc")]
#[unsafe(no_mangle)]
#[used]
static D3D12SDKVersion: u32 = 621;

#[cfg(target_env = "msvc")]
#[repr(transparent)]
struct SdkPath(*const u8);

// SAFETY: the export points to a static, NUL-terminated string.
#[cfg(target_env = "msvc")]
unsafe impl Sync for SdkPath {}

#[cfg(target_env = "msvc")]
#[unsafe(no_mangle)]
#[used]
static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr().cast());

pub const CHILD: &str = "LARP_TEST_WARP_CHILD";
const CASE_LIMIT: Duration = Duration::from_secs(45);
pub const POLL: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub enum ChildResult {
    Exit(ExitStatus),
    Timeout,
}

pub fn run_child(case: &str, limit: Duration) -> ChildResult {
    run_child_with(case, limit, |_| {})
}

pub fn run_child_with(case: &str, limit: Duration, configure: impl FnOnce(&mut Command)) -> ChildResult {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", case, "--nocapture"])
        .env(CHILD, case)
        .env("LARP_WARP", "1")
        .env("LARP_D3D12_DEBUG", "1");
    configure(&mut command);
    let mut child = command.spawn().expect("spawn isolated WARP test");
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("poll isolated WARP test") {
            return ChildResult::Exit(status);
        }
        if start.elapsed() >= limit {
            if let Err(error) = child.kill() {
                if let Some(status) = child.try_wait().expect("poll isolated WARP test") {
                    return ChildResult::Exit(status);
                }
                panic!("could not terminate {case}: {error}");
            }
            child.wait().expect("reap isolated WARP test");
            return ChildResult::Timeout;
        }
        thread::sleep(POLL);
    }
}

pub fn isolated(case: &str, run: fn()) {
    if std::env::var(CHILD).as_deref() == Ok(case) {
        run();
        return;
    }
    let start = Instant::now();
    match run_child(case, CASE_LIMIT) {
        ChildResult::Exit(status) if status.success() => {
            eprintln!("{case}: child elapsed {:?}", start.elapsed());
        }
        result => panic!("{case} failed: {result:?}"),
    }
}

pub fn host() -> Host {
    host_with_gpu_validation(false)
}

pub fn validated_host() -> Host {
    host_with_gpu_validation(true)
}

fn host_with_gpu_validation(gpu_validation: bool) -> Host {
    #[cfg(target_env = "msvc")]
    load_warp();
    if gpu_validation {
        // SAFETY: the isolated child has not created a device yet. D3D12
        // requires both validation settings to be applied before that point.
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok()
                && let Some(debug) = debug
            {
                debug.EnableDebugLayer();
                if let Ok(debug) = debug.cast::<ID3D12Debug1>() {
                    debug.SetEnableGPUBasedValidation(true);
                    eprintln!("WARP: enabled D3D12 debug layer and GPU-based validation");
                } else {
                    eprintln!("WARP: GPU-based validation unavailable");
                }
            }
        }
    }
    let host = Host::new().expect("create SM 6.6 D3D12 WARP device");
    if host.device.cast::<ID3D12InfoQueue>().is_err() {
        eprintln!("D3D12 Debug Layer unavailable: install Graphics Tools or the matching SDK layers");
    }
    host
}

#[cfg(target_env = "msvc")]
fn load_warp() {
    use std::os::windows::ffi::OsStrExt;
    let exe = std::env::current_exe().expect("locate isolated WARP test executable");
    let dir = exe.parent().unwrap();
    let path = dir.join("D3D12").join("d3d10warp.dll");
    assert!(path.is_file(), "missing {}; run tools/install-test-warp.ps1 before running the WARP suites", path.display());
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the absolute path is NUL-terminated. Keep the DLL loaded for
    // the lifetime of this isolated process, before DXGI enumerates WARP.
    let module = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
    assert!(!module.is_null(), "load {}: {}", path.display(), std::io::Error::last_os_error());
}

pub unsafe fn resource(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    heap: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let mut result = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: heap, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() },
            D3D12_HEAP_FLAG_NONE, desc, state, None, &mut result,
        ).expect("allocate test resource");
    }
    result.unwrap()
}

pub fn buffer(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

pub unsafe fn command_queue(device: &ID3D12Device) -> ID3D12CommandQueue {
    unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default()
        }).expect("create direct queue")
    }
}

pub unsafe fn command_list(device: &ID3D12Device) -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList) {
    unsafe {
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None::<&ID3D12PipelineState>).unwrap();
        (alloc, list)
    }
}

pub fn shader_heaps(device: &ID3D12Device) -> [Option<ID3D12DescriptorHeap>; 2] {
    shader_heaps_with_views(device, 1)
}

pub fn shader_heaps_with_views(device: &ID3D12Device, views: u32) -> [Option<ID3D12DescriptorHeap>; 2] {
    [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER].map(|kind| {
        // SAFETY: the heap description is valid for either shader-visible type.
        Some(unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: if kind == D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER { 1 } else { views },
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
        }.expect("create shader-visible test heap"))
    })
}

pub fn device_ok(device: &ID3D12Device) {
    // SAFETY: the device is a live COM object; this method only queries status.
    let status = unsafe { (device.vtable().GetDeviceRemovedReason)(device.as_raw()) };
    assert_eq!(status, windows::Win32::Foundation::S_OK, "D3D12 device was removed");
}

pub fn debug_errors(device: &ID3D12Device) {
    let Ok(queue) = device.cast::<ID3D12InfoQueue>() else {
        return;
    };
    let mut errors = Vec::new();
    unsafe {
        for i in 0..queue.GetNumStoredMessages() {
            let mut size = 0;
            queue.GetMessage(i, None, &mut size).expect("size of debug message");
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let ptr = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            queue.GetMessage(i, Some(ptr), &mut size).expect("read debug message");
            let msg = &*ptr;
            if msg.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                let text = std::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength);
                errors.push(String::from_utf8_lossy(text).trim_end_matches('\0').to_owned());
            }
        }
    }
    assert!(errors.is_empty(), "D3D12 Debug Layer errors: {errors:#?}");
}

pub const MESH_TARGET: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;

pub fn mesh_pipeline(host: &Host, mesh: &HostShader, pixel: &HostShader) -> (ID3D12RootSignature, ID3D12PipelineState) {
    #[repr(C, align(8))]
    struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        mesh: Sub<D3D12_SHADER_BYTECODE>,
        pixel: Sub<D3D12_SHADER_BYTECODE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        rasterizer: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
    }
    let root = host.root_signature_for(&[
        (mesh, D3D12_SHADER_VISIBILITY_MESH),
        (pixel, D3D12_SHADER_VISIBILITY_PIXEL),
    ]).expect("create mesh/pixel root signature");
    let bytecode = |shader: &HostShader| D3D12_SHADER_BYTECODE {
        pShaderBytecode: shader.dxil.as_ptr().cast(),
        BytecodeLength: shader.dxil.len(),
    };
    let mut targets = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: 1, ..Default::default() };
    targets.RTFormats[0] = MESH_TARGET;
    let mut stream = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        mesh: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode(mesh)),
        pixel: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(pixel)),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE),
        rasterizer: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        }),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, D3D12_DEPTH_STENCIL_DESC::default()),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
    };
    let device: ID3D12Device2 = host.device.cast().expect("query pipeline stream interface");
    // SAFETY: the stream and referenced objects live through pipeline creation.
    let pso = unsafe { device.CreatePipelineState(&D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<Stream>(),
        pPipelineStateSubobjectStream: (&raw mut stream).cast(),
    }) }.unwrap_or_else(|error| {
        eprintln!("create translated mesh/pixel PSO: {error}");
        debug_errors(&host.device);
        panic!("create translated mesh/pixel PSO: {error}");
    });
    (root, pso)
}

pub fn validator() -> Validator {
    Validator::load(Validator::default_path().as_deref()).expect("load SDK dxil.dll")
}

pub fn mesh_supported(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
    // SAFETY: the output points to the matching feature structure.
    unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut options).cast(), size_of_val(&options) as u32)
            .expect("query WARP mesh shader tier");
    }
    options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
}
