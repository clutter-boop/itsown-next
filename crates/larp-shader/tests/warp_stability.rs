#![cfg(all(windows, feature = "host"))]

mod common;
#[path = "common/warp.rs"]
mod warp;

use std::mem::ManuallyDrop;
use std::thread;
use std::time::{Duration, Instant};

use larp_shader::RootType;
use larp_shader::emit::{self, HostShader, USER_VIEW_BIAS};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use warp::{
    CHILD, ChildResult, MESH_TARGET, POLL, buffer, command_list, command_queue, debug_errors,
    device_ok, host, isolated, mesh_pipeline, mesh_supported, resource, run_child, shader_heaps, validator,
};

const FENCE_LIMIT: Duration = Duration::from_secs(15);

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
    isolated("mesh_pixel_readback", || mesh_pixel(None));
}

#[test]
fn material_mesh_pixel_indirect_readback() {
    isolated("material_mesh_pixel_indirect_readback", || mesh_pixel(Some(0xba78_6213)));
}

#[test]
fn divergent_material_tile_readback() {
    isolated("divergent_material_tile_readback", material_tile);
}

#[test]
fn multi_queue_fence_progress() {
    isolated("multi_queue_fence_progress", fence_stress);
}

fn translated(source: &[u8]) -> HostShader {
    let mut shader = emit::translate(source).expect("translate synthetic shader");
    validator().validate(&mut shader.dxil).expect("validate and sign translated DXIL");
    shader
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

unsafe fn submit(queue: &ID3D12CommandQueue, list: &ID3D12GraphicsCommandList) {
    unsafe {
        list.Close().expect("close command list");
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
    }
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

fn material_views(dev: &ID3D12Device) -> ([Option<ID3D12DescriptorHeap>; 2], [ID3D12Resource; 2]) {
    let heaps = warp::shader_heaps_with_views(dev, 2);
    // SAFETY: each upload buffer is kept alive by the caller through its
    // submission fence. The heap has a slot for each typed SRV we write.
    let views = unsafe {
        let start = heaps[0].as_ref().unwrap().GetCPUDescriptorHandleForHeapStart();
        let stride = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        std::array::from_fn(|i| {
            let desc = buffer(16 * common::MATERIAL_ELEMENTS as u64, D3D12_RESOURCE_FLAG_NONE);
            let view = resource(dev, &desc, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let data: [[u32; 4]; common::MATERIAL_ELEMENTS] = std::array::from_fn(|element| {
                [common::material_texel(i as u32, element as u32).to_bits(), 0, 0, 0]
            });
            write_upload(&view, data.as_flattened());
            dev.CreateShaderResourceView(&view, Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        NumElements: common::MATERIAL_ELEMENTS as u32,
                        ..Default::default()
                    },
                },
            }), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i * stride as usize });
            view
        })
    };
    (heaps, views)
}

fn material_tile() {
    let host = warp::validated_host();
    let seed = 0x8462_dc13;
    let shader = translated(&common::material_tile(seed));
    let (root, pso) = host.compute_pipeline(&shader).expect("create divergent tile PSO");
    assert_eq!(shader.root_uavs, [0]);
    let user_data = vec![0u32; shader.user_data_dwords() as usize];
    // SAFETY: the heaps, views and buffers outlive the fence. Each lane
    // writes one dword in its own slot of the root UAV.
    unsafe {
        let dev = &host.device;
        let bytes = (common::TILE_THREADS * size_of::<u32>()) as u64;
        let output = resource(dev, &buffer(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let readback = resource(dev, &buffer(bytes, D3D12_RESOURCE_FLAG_NONE),
            D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let (heaps, _views) = material_views(dev);
        let queue = command_queue(dev);
        let (_alloc, list) = command_list(dev);
        list.SetPipelineState(&pso);
        list.SetDescriptorHeaps(&heaps);
        list.SetComputeRootSignature(&root);
        list.SetComputeRoot32BitConstants(0, user_data.len() as u32, user_data.as_ptr().cast(), 0);
        list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&readback, 0, &output, 0, bytes);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        submit(&queue, &list);
        queue.Signal(&fence, 1).unwrap();
        fence_wait(dev, &fence, 1);
        debug_errors(dev);
        let mut words = [0; common::TILE_THREADS];
        read_words(&readback, 0, &mut words);
        for (lane, actual) in words.into_iter().enumerate() {
            assert_eq!(actual, common::tile_reference(seed, lane as u32), "lane {lane}");
        }
    }
}

fn mesh_pixel(material: Option<u32>) {
    let host = if material.is_some() { warp::validated_host() } else { host() };
    let mesh = translated(&material.map_or_else(common::mesh, common::material_mesh));
    let pixel = translated(&material.map_or_else(common::pixel, common::material_pixel));
    let dev = &host.device;
    // SAFETY: the feature struct, resource descriptions and copy locations
    // match the APIs; live resources and the RTV heap outlast execution.
    unsafe {
        if !mesh_supported(dev) {
            assert!(material.is_none(), "the indirect material draw requires mesh-capable WARP");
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
        let (heaps, _views) = if material.is_some() {
            let (heaps, views) = material_views(dev);
            (heaps, Some(views))
        } else {
            (shader_heaps(dev), None)
        };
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
        let _indirect = if material.is_some() {
            let cmd = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, ..Default::default()
            };
            let mut signature: Option<ID3D12CommandSignature> = None;
            dev.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: size_of::<D3D12_DISPATCH_MESH_ARGUMENTS>() as u32,
                NumArgumentDescs: 1,
                pArgumentDescs: &cmd,
                ..Default::default()
            }, None::<&ID3D12RootSignature>, &mut signature).expect("create indirect mesh signature");
            let signature = signature.unwrap();
            let args = resource(dev, &buffer(24, D3D12_RESOURCE_FLAG_NONE),
                D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            write_upload(&args, &[0, 1, 1, 1, 1, 1]);
            list.ExecuteIndirect(&signature, 1, &args, 12, None::<&ID3D12Resource>, 0);
            Some((signature, args))
        } else {
            let mesh_list: ID3D12GraphicsCommandList6 = list.cast().expect("mesh commands on WARP");
            mesh_list.DispatchMesh(1, 1, 1);
            None
        };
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
        let red = material.map_or(1., common::material_red);
        let clear = [0., 1., 0., 1.];
        let shifted_edge = material.map(|_| (2, 12, clear));
        for (x, y, expected) in [(3, 12, [red, 0., 0., 1.]), (15, 0, clear)].into_iter().chain(shifted_edge) {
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
