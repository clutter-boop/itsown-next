#![cfg(all(windows, feature = "host"))]

mod common;
#[path = "common/timing.rs"]
mod timing;
#[path = "common/warp.rs"]
mod warp;

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use larp_shader::emit::{self, HostShader, host::Host, validator::Validator};
use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

type Pipeline = (ID3D12RootSignature, ID3D12PipelineState);

const COMPILE_SAMPLES: usize = 9;
const SUBMIT_SAMPLES: usize = 31;
const COMPILE_P95_LIMIT: Duration = Duration::from_secs(5);
const SUBMIT_P95_LIMIT: Duration = Duration::from_secs(1);
const STALL_LIMIT: Duration = Duration::from_secs(10);

#[test]
fn material_pipeline_batch() {
    warp::isolated("material_pipeline_batch", || {
        const GRAPHICS: usize = 48;
        const COMPUTE: usize = 16;
        const MESHES: usize = 8;
        let host = warp::host();
        assert!(warp::mesh_supported(&host.device), "the PSO batch requires mesh-capable WARP");
        let mut validator = warp::validator();
        let wall = Instant::now();
        let mut translation = Duration::ZERO;
        let mut validation = Duration::ZERO;
        let mut prepare = |source: Vec<u8>| {
            let start = Instant::now();
            let mut shader = emit::translate(&source).expect("translate material fixture");
            translation += start.elapsed();
            let start = Instant::now();
            validator.validate(&mut shader.dxil).expect("validate and sign material DXIL");
            validation += start.elapsed();
            shader
        };
        // A graphics batch commonly reuses a mesh program across material
        // variants. The pixel and compute programs vary a live seed; these
        // are distinct PSOs, not repeat lookups of one driver-cache key.
        let meshes: Vec<_> = (0..MESHES).map(|i| prepare(common::material_mesh(100 + i as u32))).collect();
        let pixels: Vec<_> = (0..GRAPHICS).map(|i| prepare(common::material_pixel(200 + i as u32))).collect();
        let computes: Vec<_> = (0..COMPUTE).map(|i| prepare(common::material_tile(300 + i as u32))).collect();
        for shaders in [&meshes, &pixels, &computes] {
            let unique: std::collections::HashSet<_> = shaders.iter().map(|shader| shader.dxil.as_slice()).collect();
            assert_eq!(unique.len(), shaders.len(), "batch shader variants must have distinct bytecode");
        }
        let mut pipelines = Vec::with_capacity(GRAPHICS + COMPUTE);
        let mut samples = Vec::with_capacity(pipelines.capacity());
        let mut measure = |create: &mut dyn FnMut() -> Pipeline| {
            let start = Instant::now();
            let pipeline = create();
            samples.push(start.elapsed());
            pipelines.push(pipeline);
        };
        for (i, pixel) in pixels.iter().enumerate() {
            measure(&mut || warp::mesh_pipeline(&host, &meshes[i % MESHES], pixel));
        }
        for shader in &computes {
            measure(&mut || host.compute_pipeline(shader).expect("create material compute PSO"));
        }
        warp::device_ok(&host.device);
        warp::debug_errors(&host.device);
        assert_eq!(pipelines.len(), GRAPHICS + COMPUTE);
        let total: Duration = samples.iter().sum();
        let [p50, p95, max] = timing::percentiles(&mut samples);
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        println!("warp_perf fixture=material_batch graphics={GRAPHICS} compute={COMPUTE} shaders={} translate_ms={:.3} validate_ms={:.3} create_total_ms={:.3} create_p50_ms={:.3} create_p95_ms={:.3} create_max_ms={:.3} wall_ms={:.3}",
            meshes.len() + pixels.len() + computes.len(), ms(translation), ms(validation), ms(total),
            ms(p50), ms(p95), ms(max), ms(wall.elapsed()));
    });
}

fn report(fixture: &str, phase: &str, samples: &mut [Duration], p95_limit: Duration) {
    let first = samples[0].as_secs_f64() * 1000.;
    let [p50, p95, max] = timing::percentiles(samples);
    let [p50_ms, p95_ms, max_ms] = [p50, p95, max].map(|d| d.as_secs_f64() * 1000.);
    println!("warp_perf fixture={fixture} phase={phase} samples={} first_ms={first:.3} p50_ms={p50_ms:.3} p95_ms={p95_ms:.3} max_ms={max_ms:.3}",
        samples.len());
    assert!(p95 <= p95_limit && max <= STALL_LIMIT,
        "{fixture} {phase}: p95 {p95:?} (limit {p95_limit:?}), max {max:?} (limit {STALL_LIMIT:?})");
}

fn compile(
    name: &str,
    host: &Host,
    originals: &[HostShader],
    create: Option<impl Fn(&[HostShader]) -> Pipeline>,
) -> Option<Pipeline> {
    let mut validator: Validator = warp::validator();
    let mut samples = [Duration::ZERO; COMPILE_SAMPLES];
    let mut pipeline = None;
    for sample in &mut samples {
        let mut shaders = originals.to_vec();
        let start = Instant::now();
        for shader in &mut shaders {
            validator.validate(&mut shader.dxil).expect("validate and sign synthetic DXIL");
        }
        let next = create.as_ref().map(|create| create(&shaders));
        *sample = start.elapsed();
        pipeline = next;
        warp::device_ok(&host.device);
    }
    let phase = if create.is_some() { "validate_and_create_pso" } else { "validate_only" };
    report(name, phase, &mut samples, COMPILE_P95_LIMIT);
    warp::debug_errors(&host.device);
    pipeline
}

fn warm_submit(name: &str, device: &ID3D12Device, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
    // SAFETY: recording retains its resources until all work has completed. The
    // closed list is replayed only after the previous submission's fence.
    unsafe {
        let queue = warp::command_queue(device);
        let (_alloc, list) = warp::command_list(device);
        record(&list);
        list.Close().expect("close benchmark list");
        let lists = [Some(list.cast::<ID3D12CommandList>().unwrap())];
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let submit = |value| {
            let start = Instant::now();
            queue.ExecuteCommandLists(&lists);
            queue.Signal(&fence, value).expect("signal benchmark fence");
            // A null event blocks until completion, without adding a polling interval.
            // The isolated parent terminates the child if this call stalls.
            fence.SetEventOnCompletion(value, HANDLE::default()).expect("wait for benchmark fence");
            let elapsed = start.elapsed();
            warp::device_ok(device);
            assert_eq!(fence.GetCompletedValue(), value);
            elapsed
        };
        let warmup = submit(1);
        assert!(warmup <= STALL_LIMIT, "{name}: warmup submission stalled for {warmup:?}");
        let mut samples = std::array::from_fn::<_, SUBMIT_SAMPLES, _>(|i| submit(i as u64 + 2));
        report(name, "warm_submit_to_fence", &mut samples, SUBMIT_P95_LIMIT);
        warp::debug_errors(device);
    }
}

fn compute(name: &str, source: Vec<u8>) {
    let host = warp::host();
    let shader = emit::translate(&source).expect("translate compute fixture");
    assert_eq!(shader.root_uavs, [0]);
    let user_data = vec![0u32; shader.user_data_dwords() as usize];
    let (root, pso) = compile(name, &host, &[shader], Some(|shaders: &[HostShader]| {
        host.compute_pipeline(&shaders[0]).expect("create benchmark compute PSO")
    })).unwrap();
    let device = &host.device;
    let heaps = warp::shader_heaps(device);
    // SAFETY: the UAV is large enough for any of the compute fixtures, and
    // bindings and barrier reference objects retained through warm_submit.
    unsafe {
        let gpu = warp::resource(device, &warp::buffer(32, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        warm_submit(name, device, |list| {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(&root);
            list.SetComputeRoot32BitConstants(0, user_data.len() as u32, user_data.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, gpu.GetGPUVirtualAddress());
            list.SetPipelineState(&pso);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::transmute_copy(&gpu),
                    }),
                },
                ..Default::default()
            }]);
        });
    }
}

#[test]
fn rtz_pipeline_and_dispatch() {
    warp::isolated("rtz_pipeline_and_dispatch", || compute("rtz", common::rtz()));
}

#[test]
fn raw_wrap_pipeline_and_dispatch() {
    warp::isolated("raw_wrap_pipeline_and_dispatch", || compute("raw_wrap", common::raw_wrap()));
}

#[test]
fn loop_alias_pipeline_and_dispatch() {
    warp::isolated("loop_alias_pipeline_and_dispatch", || compute("loop_alias", common::loop_alias()));
}

#[test]
fn mesh_pixel_pipeline_and_draw() {
    warp::isolated("mesh_pixel_pipeline_and_draw", mesh_pixel);
}

fn mesh_pixel() {
    const NAME: &str = "mesh+pixel";
    const SIDE: i32 = 16;
    let host = warp::host();
    let device = &host.device;
    let shaders = [common::mesh(), common::pixel()].map(|source| {
        emit::translate(&source).expect("translate mesh/pixel fixture")
    });
    let supported = warp::mesh_supported(device);
    let pipeline = compile(NAME, &host, &shaders, supported.then_some(|shaders: &[HostShader]| {
        warp::mesh_pipeline(&host, &shaders[0], &shaders[1])
    }));
    let Some((root, pso)) = pipeline else {
        println!("warp_perf fixture={NAME} phase=mesh_pso_and_draw status=skipped reason=no_mesh_shader_tier");
        return;
    };
    let heaps = warp::shader_heaps(device);
    // SAFETY: the RTV and its heap remain live until the timed submissions finish.
    unsafe {
        let target = warp::resource(device, &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIDE as u64,
            Height: SIDE as u32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: warp::MESH_TARGET,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        }, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let rtvs: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default()
        }).unwrap();
        let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(&target, None, rtv);
        warm_submit(NAME, device, |list| {
            let mesh_list: ID3D12GraphicsCommandList6 = list.cast().expect("mesh commands on WARP");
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
        });
    }
}
