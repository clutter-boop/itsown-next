#![cfg(all(windows, feature = "host"))]

mod common;

use std::mem::ManuallyDrop;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use larp_shader::RootType;
use larp_shader::emit::{self, HostShader, USER_VIEW_BIAS, host::Host, validator::Validator};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const CHILD: &str = "LARP_TEST_WARP_CHILD";
const CASE_LIMIT: Duration = Duration::from_secs(45);
const FENCE_LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(10);

#[derive(Debug)]
enum ChildResult {
    Exit(ExitStatus),
    Timeout,
}

fn run_child(case: &str, limit: Duration) -> ChildResult {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case, "--nocapture"])
        .env(CHILD, case)
        .env("LARP_WARP", "1")
        .env("LARP_D3D12_DEBUG", "1")
        .spawn()
        .expect("spawn isolated WARP test");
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

fn isolated(case: &str, run: fn()) {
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

#[test]
fn watchdog_terminates_stuck_child() {
    let case = "watchdog_terminates_stuck_child";
    if std::env::var(CHILD).as_deref() == Ok(case) {
        loop {
            thread::park();
        }
    }
    let limit = Duration::from_millis(500);
    let start = Instant::now();
    assert!(matches!(run_child(case, limit), ChildResult::Timeout));
    assert!(start.elapsed() < limit + Duration::from_secs(5));
}

#[test]
fn rtz_exact_bits() {
    isolated("rtz_exact_bits", || {
        assert_eq!(compute(&common::rtz(), [0; 8], 0)[..2], [0x7e01_0000, 0xc000_3e00]);
    });
}

#[test]
fn raw_address_wrap_and_view_shift() {
    isolated("raw_address_wrap_and_view_shift", || {
        let input = [0; 4].into_iter().chain([0x1122_3344, 0xaabb_ccdd, 0, 0])
            .collect::<Vec<_>>().try_into().unwrap();
        let output = compute(&common::raw_wrap(), input, 16);
        assert_eq!(&output[..6], &input[..6]);
        assert_eq!(&output[6..], &input[4..6]);
    });
}

#[test]
fn bounded_loop_and_aliasing() {
    isolated("bounded_loop_and_aliasing", || {
        assert_eq!(compute(&common::loop_alias(), [7; 8], 0), [10, 7, 7, 7, 7, 7, 7, 7]);
    });
}

#[test]
fn mesh_pixel_readback() {
    isolated("mesh_pixel_readback", mesh_pixel);
}

#[test]
fn multi_queue_fence_progress() {
    isolated("multi_queue_fence_progress", fence_stress);
}

fn translated(source: &[u8]) -> HostShader {
    let mut shader = emit::translate(source).expect("translate synthetic shader");
    let path = Validator::default_path();
    let mut validator = Validator::load(path.as_deref()).expect("load SDK dxil.dll");
    validator.validate(&mut shader.dxil).expect("validate and sign translated DXIL");
    shader
}

fn host() -> Host {
    let host = Host::new().expect("create SM 6.6 D3D12 WARP device");
    if host.device.cast::<ID3D12InfoQueue>().is_err() {
        eprintln!("D3D12 Debug Layer unavailable: install Graphics Tools or the matching SDK layers");
    }
    host
}

unsafe fn resource(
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

fn buffer(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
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

fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    }
}

unsafe fn command_queue(device: &ID3D12Device) -> ID3D12CommandQueue {
    unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default()
        }).expect("create direct queue")
    }
}

unsafe fn command_list(device: &ID3D12Device) -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList) {
    unsafe {
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None::<&ID3D12PipelineState>).unwrap();
        (alloc, list)
    }
}

fn shader_heaps(device: &ID3D12Device) -> [Option<ID3D12DescriptorHeap>; 2] {
    [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER].map(|kind| {
        // SAFETY: the heap description is valid for either shader-visible type.
        Some(unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
        }.expect("create shader-visible test heap"))
    })
}

unsafe fn submit(queue: &ID3D12CommandQueue, list: &ID3D12GraphicsCommandList) {
    unsafe {
        list.Close().expect("close command list");
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
    }
}

fn device_ok(device: &ID3D12Device) {
    unsafe { device.GetDeviceRemovedReason() }.expect("D3D12 device was removed");
}

fn fence_wait(device: &ID3D12Device, fence: &ID3D12Fence, value: u64) {
    let start = Instant::now();
    loop {
        let completed = unsafe { fence.GetCompletedValue() };
        device_ok(device);
        assert_ne!(completed, u64::MAX, "fence reports device removal");
        if completed >= value {
            break;
        }
        assert!(start.elapsed() < FENCE_LIMIT, "fence timed out: completed {completed}, expected {value}");
        thread::sleep(POLL);
    }
}

fn debug_errors(device: &ID3D12Device) {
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

unsafe fn write_upload(upload: &ID3D12Resource, words: &[u32]) {
    unsafe {
        let mut data = std::ptr::null_mut();
        upload.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).unwrap();
        data.cast::<u32>().copy_from_nonoverlapping(words.as_ptr(), words.len());
        upload.Unmap(0, None);
    }
}

unsafe fn read_words(readback: &ID3D12Resource, at: usize, words: &mut [u32]) {
    unsafe {
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: at, End: at + size_of_val(words) };
        readback.Map(0, Some(&range), Some(&mut data)).unwrap();
        words.as_mut_ptr().copy_from_nonoverlapping(data.cast::<u8>().add(at).cast(), words.len());
        readback.Unmap(0, Some(&D3D12_RANGE::default()));
    }
}

fn compute(source: &[u8], input: [u32; 8], view_bias: u32) -> [u32; 8] {
    let host = host();
    let shader = translated(source);
    let (root, pso) = host.compute_pipeline(&shader).expect("create compute PSO");
    assert_eq!(shader.root_uavs, [0]);
    let [bias] = shader.user_data.as_slice() else {
        panic!("fixture must use only the root UAV view bias");
    };
    assert_eq!((bias.root, bias.slot, bias.dword), (RootType::Other(USER_VIEW_BIAS), 0, 0));
    let mut user_data = vec![0; shader.user_data_dwords() as usize];
    user_data[bias.index as usize] = view_bias;
    // SAFETY: D3D12 objects stay live through the fence; offsets and copy sizes
    // match the allocations, and mapping uses only CPU-visible heaps.
    unsafe {
        let dev = &host.device;
        let bytes = size_of_val(&input) as u64;
        let staging = buffer(bytes, D3D12_RESOURCE_FLAG_NONE);
        let upload = resource(dev, &staging, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let readback = resource(dev, &staging, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let gpu = resource(dev, &buffer(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST);
        write_upload(&upload, &input);
        let queue = command_queue(dev);
        let (_alloc, list) = command_list(dev);
        let heaps = shader_heaps(dev);
        list.CopyBufferRegion(&gpu, 0, &upload, 0, bytes);
        list.ResourceBarrier(&[transition(&gpu, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetPipelineState(&pso);
        list.SetDescriptorHeaps(&heaps);
        list.SetComputeRootSignature(&root);
        list.SetComputeRoot32BitConstants(0, user_data.len() as u32, user_data.as_ptr().cast(), 0);
        list.SetComputeRootUnorderedAccessView(1, gpu.GetGPUVirtualAddress());
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[transition(&gpu, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&readback, 0, &gpu, 0, bytes);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        submit(&queue, &list);
        queue.Signal(&fence, 1).unwrap();
        fence_wait(dev, &fence, 1);
        debug_errors(dev);
        let mut output = [0; 8];
        read_words(&readback, 0, &mut output);
        output
    }
}

const MESH_TARGET: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;

fn mesh_pipeline(host: &Host, mesh: &HostShader, pixel: &HostShader) -> (ID3D12RootSignature, ID3D12PipelineState) {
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

fn mesh_pixel() {
    let host = host();
    let mesh = translated(&common::mesh());
    let pixel = translated(&common::pixel());
    let dev = &host.device;
    // SAFETY: the feature struct, resource descriptions and copy locations
    // match the APIs; live resources and the RTV heap outlast execution.
    unsafe {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut options).cast(), size_of_val(&options) as u32)
            .expect("query WARP mesh shader tier");
        if options.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED {
            eprintln!("SKIP mesh execution: WARP reports no mesh shader tier (both DXIL blobs validated)");
            return;
        }
        let (root, pso) = mesh_pipeline(&host, &mesh, &pixel);
        const SIDE: i32 = 16;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIDE as u64,
            Height: SIDE as u32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: MESH_TARGET,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let target = resource(dev, &desc, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut copy_size = 0;
        dev.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut copy_size));
        let readback = resource(dev, &buffer(copy_size, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let rtvs: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default()
        }).unwrap();
        let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
        dev.CreateRenderTargetView(&target, None, rtv);
        let queue = command_queue(dev);
        let (_alloc, list) = command_list(dev);
        let heaps = shader_heaps(dev);
        let mesh_list: ID3D12GraphicsCommandList6 = list.cast().expect("mesh commands on WARP");
        list.ClearRenderTargetView(rtv, &[0., 1., 0., 1.], None);
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            Width: SIDE as f32, Height: SIDE as f32, MaxDepth: 1., ..Default::default()
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: SIDE, bottom: SIDE }]);
        list.SetDescriptorHeaps(&heaps);
        list.SetGraphicsRootSignature(&root);
        list.SetGraphicsRoot32BitConstant(0, 0, 0);
        list.SetGraphicsRoot32BitConstant(1, 0, 0);
        list.SetPipelineState(&pso);
        mesh_list.DispatchMesh(1, 1, 1);
        list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&readback),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        submit(&queue, &list);
        queue.Signal(&fence, 1).unwrap();
        fence_wait(dev, &fence, 1);
        debug_errors(dev);
        for (x, y, expected) in [(3, 12, [1., 0., 0., 1.]), (15, 0, [0., 1., 0., 1.])] {
            let at = footprint.Offset as usize + y * footprint.Footprint.RowPitch as usize + 16 * x;
            let mut sample = [0; 4];
            read_words(&readback, at, &mut sample);
            assert_eq!(sample.map(f32::from_bits), expected, "pixel ({x}, {y})");
        }
    }
}

fn fence_stress() {
    const SUBMITS: usize = 64;
    let host = host();
    let dev = &host.device;
    // SAFETY: each list and its allocator stay alive, and the same fence
    // orders both queues' writes to the readback resource.
    unsafe {
        let queues = [command_queue(dev), command_queue(dev)];
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let desc = buffer((4 * SUBMITS) as u64, D3D12_RESOURCE_FLAG_NONE);
        let upload = resource(dev, &desc, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let readback = resource(dev, &desc, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let input: [u32; SUBMITS] = std::array::from_fn(|i| 0xaced_0000 | i as u32);
        write_upload(&upload, &input);
        let mut lists = Vec::with_capacity(SUBMITS);
        for i in 0..SUBMITS {
            let queue = &queues[i % queues.len()];
            let (allocator, list) = command_list(dev);
            queue.Wait(&fence, i as u64).unwrap();
            list.CopyBufferRegion(&readback, (i * 4) as u64, &upload, (i * 4) as u64, 4);
            submit(queue, &list);
            queue.Signal(&fence, i as u64 + 1).unwrap();
            lists.push((allocator, list));
        }
        fence_wait(dev, &fence, SUBMITS as u64);
        debug_errors(dev);
        let mut output = [0; SUBMITS];
        read_words(&readback, 0, &mut output);
        assert_eq!(output, input);
    }
}
