//! Submission stress without the title or translated shaders. Run through
//! tools/warp-submit.ps1 to stage the runtime and isolate the two modes.

use std::cell::UnsafeCell;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{Barrier, Mutex, atomic::Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_FORMAT_R32_UINT};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::core::{Interface, PCWSTR, s};

use crate::{descriptor, fence, host, list, object, queue};
use crate::object::{Iid, S_OK, This};

const CASE: &str = "warp_submit::submission_paths";
const CHILD: &str = "LARP_TEST_WARP_SUBMIT_CHILD";
const ROUNDS: usize = 96;
const IN_FLIGHT: usize = 4;
const SIZES: [usize; 3] = [256, 4096, 16_384];
const WATCHDOG: Duration = Duration::from_secs(60);

static PREPARATIONS: Mutex<Vec<(usize, bool, Duration)>> = Mutex::new(Vec::new());
static DISCOVERY: Mutex<Vec<(Duration, usize, usize)>> = Mutex::new(Vec::new());

pub(crate) fn note_preparation(queue: usize, elapsed: Duration) {
    PREPARATIONS.lock().unwrap().push((queue, crate::submitter::here(), elapsed));
}

pub(crate) fn note_discovery(elapsed: Duration, slots: usize, spans: usize) {
    DISCOVERY.lock().unwrap().push((elapsed, slots, spans));
}

#[test]
#[ignore = "requires the staged WARP and Agility runtimes; run tools/warp-submit.ps1"]
fn submission_paths() {
    if let Ok(mode) = std::env::var(CHILD) {
        run(mode == "threaded");
        return;
    }
    for mode in ["threaded", "inline"] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", CASE, "--nocapture"])
            .env(CHILD, mode)
            .env_remove("LARP_GPU_TIMING")
            .env_remove("LARP_ONE_QUEUE")
            .env("LARP_D3D12_DEBUG", "1");
        if mode == "threaded" {
            command.env_remove("LARP_SUBMIT_THREAD");
        } else {
            command.env("LARP_SUBMIT_THREAD", "0");
        }
        let mut child = command.spawn().expect("spawn WARP submission test");
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().expect("poll WARP submission test") {
                assert!(status.success(), "WARP submit {mode} failed: {status}");
                break;
            }
            if start.elapsed() >= WATCHDOG {
                if let Err(error) = child.kill() {
                    if child.try_wait().expect("poll WARP submission test").is_none() {
                        panic!("could not terminate timed-out WARP submit {mode}: {error}");
                    }
                }
                child.wait().expect("reap WARP submission test");
                panic!("WARP submit {mode} timed out after {WATCHDOG:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn init_runtime() -> ID3D12DeviceFactory {
    use std::os::windows::ffi::OsStrExt;
    let exe = std::env::current_exe().unwrap();
    let warp: Vec<_> = exe.with_file_name("WARP").join("d3d10warp.dll")
        .as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: WARP is loaded by full path before any D3D object; the SDK
    // path is relative to this test executable, not the working directory.
    unsafe {
        LoadLibraryW(PCWSTR(warp.as_ptr())).expect("load staged WARP");
        let mut config: Option<ID3D12SDKConfiguration1> = None;
        D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).expect("get Agility SDK configuration");
        let factory: ID3D12DeviceFactory = config.unwrap().CreateDeviceFactory(621, s!(".\\D3D12\\")).expect("create Agility SDK factory");
        match factory.GetConfigurationInterface::<ID3D12Debug>(&CLSID_D3D12Debug) {
            Ok(debug) => debug.EnableDebugLayer(),
            Err(error) => eprintln!("D3D12 debug layer unavailable: {error}"),
        }
        factory
    }
}

struct Title(This);

impl Title {
    fn make<T: Interface>(create: impl FnOnce(*const Iid, *mut This) -> i32) -> Self {
        let g = T::IID;
        let iid = object::guid(g.data1, g.data2, g.data3, g.data4);
        let mut out = null();
        assert_eq!(create(&iid, &mut out), S_OK, "create {}", std::any::type_name::<T>());
        assert!(!out.is_null());
        Self(out)
    }
}

// These slots are the older console layout, not the PC interface vtables.
macro_rules! call {
    ($this:expr, $slot:literal, ($($ty:ty),*) -> $ret:ty $(, $arg:expr)*) => {{
        let this: This = $this;
        // SAFETY: the test uses the live title object and its exact slot signature.
        unsafe {
            let entry = *(*this).table().add($slot);
            let method: extern "system" fn(This, $($ty),*) -> $ret = std::mem::transmute(entry);
            method(this, $($arg),*)
        }
    }};
}

impl Drop for Title {
    fn drop(&mut self) {
        call!(self.0, 2, () -> u32);
    }
}

fn make_queue(kind: u32) -> Title {
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE(kind as i32), ..Default::default() };
    Title::make::<ID3D12CommandQueue>(|iid, out| queue::create(null(), (&raw const desc).cast(), iid, out))
}

fn make_heap(count: u32) -> Title {
    #[repr(C)]
    struct Desc {
        base: D3D12_DESCRIPTOR_HEAP_DESC,
        placement: [u64; 2],
    }
    let desc = Desc {
        base: D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: count,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        },
        placement: [0; 2],
    };
    Title::make::<ID3D12DescriptorHeap>(|iid, out| descriptor::create_heap(null(), (&raw const desc).cast(), iid, out))
}

fn buffer(device: &ID3D12Device, bytes: usize, readback: bool) -> ID3D12Resource {
    let mut desc = crate::poolheap::buffer_desc(bytes as u64);
    if readback {
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: if readback { D3D12_HEAP_TYPE_READBACK } else { D3D12_HEAP_TYPE_DEFAULT },
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let state = if readback { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_COMMON };
    let mut resource = None;
    // SAFETY: valid buffer description and heap type, with a matching initial state.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource) }.unwrap();
    resource.unwrap()
}

fn record_upload(this: This, heap: This, storage: &ID3D12Resource, cpu: &ID3D12DescriptorHeap, bytes: &[u8], tag: u32) {
    let host = host::host().unwrap();
    let descriptors = descriptor::heap(heap).host().expect("mirror title view heap");
    list::with_state(this, |list, state| {
        // Reserve a list-owned slot just as a table or root view does. Use
        // the descriptor on the GPU so reissuing a slot too early can
        // corrupt the output rather than just change an allocation count.
        let slot = state.single(heap as usize, descriptors).expect("list descriptor slot");
        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: (bytes.len() / 4) as u64, NumElements: 1, ..Default::default() },
            },
        };
        // SAFETY: the CPU descriptor can be rewritten after recording the
        // clear; the shader-visible slot stays with the detached list.
        unsafe {
            let handle = cpu.GetCPUDescriptorHandleForHeapStart();
            host.device.CreateUnorderedAccessView(storage, None, Some(&view), handle);
            host.device.CreateUnorderedAccessView(storage, None, Some(&view), descriptors.cpu(slot));
            list.list.SetDescriptorHeaps(&[Some(descriptors.heap.clone())]);
            list.list.ResourceBarrier(&[host::transition(storage, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.ClearUnorderedAccessViewUint(descriptors.gpu_handle(slot), handle, storage, &[tag; 4], &[]);
            let (upload, offset, _, at) = list.scratch_view(bytes.len() as u64).expect("list upload scratch");
            list.defer_fill(at, bytes.as_ptr(), bytes.len(), host::StepFrom::FillUpload);
            list.list.ResourceBarrier(&[host::transition(storage, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.list.CopyBufferRegion(storage, 0, &*upload, offset, bytes.len() as u64);
            list.list.ResourceBarrier(&[host::transition(storage, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        }
    });
}

struct Lane {
    ready: Title,
    done: Title,
    marks: [UnsafeCell<u64>; IN_FLIGHT],
    slots: [[(ID3D12Resource, ID3D12Resource); SIZES.len()]; IN_FLIGHT],
}

impl Lane {
    fn new(device: &ID3D12Device) -> Self {
        let fence = || Title::make::<ID3D12Fence>(|iid, out| fence::create(null(), 0, 0, iid, out));
        Self {
            ready: fence(),
            done: fence(),
            marks: Default::default(),
            slots: std::array::from_fn(|_| SIZES.map(|size| (buffer(device, size + 4, false), buffer(device, size + 4, true)))),
        }
    }
}

fn batch_size(round: usize) -> usize { round % SIZES.len() + 1 }

fn tag(lane: usize, round: usize, list: usize) -> u32 {
    0x92ac_0000 | (lane as u32) << 12 | (round as u32) << 4 | list as u32
}

fn payload(tag: u32, i: usize) -> u8 {
    ((tag ^ (tag >> 8)).wrapping_add(i as u32 * 37)) as u8
}

fn worker(
    lane: &Lane, index: usize, producer: bool, shared_heap: usize, phases: &Barrier,
) -> Vec<Duration> {
    let device = &host::host().unwrap().device;
    let kind = if producer == (index == 0) { 0 } else { 2 };
    let queue = make_queue(kind);
    let alloc = Title::make::<ID3D12CommandAllocator>(|iid, out| list::create_allocator(null(), kind, iid, out));
    let lists = SIZES.map(|_| Title::make::<ID3D12GraphicsCommandList>(|iid, out|
        list::create_list(null(), 0, kind, alloc.0, null(), iid, out)));
    for list in &lists {
        assert_eq!(call!(list.0, 9, () -> i32), S_OK);
    }
    let cpu_heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 1,
        ..Default::default()
    }) }.unwrap();
    let mut times = Vec::with_capacity(ROUNDS);
    let mut inputs = Vec::new();
    for round in 0..ROUNDS {
        let slot = round % IN_FLIGHT;
        let value = round as u64 + 1;
        let mark = lane.marks[slot].get() as u64;
        let count = batch_size(round);
        for i in 0..count {
            let list = lists[i].0;
            let (storage, readback) = &lane.slots[slot][i];
            assert_eq!(call!(list, 10, (This, This) -> i32, alloc.0, null()), S_OK);
            if producer {
                let tag = tag(index, round, i);
                let data: Box<[u8]> = (0..SIZES[i]).map(|j| payload(tag, j)).collect();
                record_upload(list, shared_heap as This, storage, &cpu_heap, &data, tag);
                inputs.push(data);
                if i + 1 == count && round % 2 != 0 {
                    // Consumer records its wait before we publish the write.
                    // The write itself is recorded below after that barrier.
                    continue;
                }
            } else {
                if round % 2 != 0 {
                    call!(list, 72, (u64, u32, u64) -> (), mark, 7, value);
                }
                // SAFETY: the wait orders the copy after the producer, which
                // leaves the shared buffer in COMMON for this handoff.
                unsafe {
                    let host_list = list::host_list(list).unwrap();
                    host_list.keep(storage);
                    host_list.keep(readback);
                    host_list.list.ResourceBarrier(&[host::transition(storage, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    host_list.list.CopyBufferRegion(readback, 0, storage, 0, SIZES[i] as u64 + 4);
                    host_list.list.ResourceBarrier(&[host::transition(storage, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
            }
            assert_eq!(call!(list, 9, () -> i32), S_OK);
        }
        if producer {
            phases.wait();
            if round % 2 != 0 {
                let last = lists[count - 1].0;
                call!(last, 70, (u64, u64, u32, u32) -> (), mark, value, 0, 0);
                assert_eq!(call!(last, 9, () -> i32), S_OK);
            }
        } else if round % 2 == 0 {
            assert_eq!(call!(queue.0, 15, (This, u64) -> i32, lane.ready.0, value), S_OK);
        }
        let raw = lists.each_ref().map(|list| list.0);
        let at = Instant::now();
        call!(queue.0, 33, (u32, *const This, u64, u32) -> (), count as u32, raw.as_ptr(), value, 0);
        times.push(at.elapsed());
        // The consumer enters this phase with its lists and signal already
        // held. Two independent lanes then open their dependencies together.
        let signal = if producer { lane.ready.0 } else { lane.done.0 };
        assert_eq!(call!(queue.0, 14, (This, u64) -> i32, signal, value), S_OK);
        if !producer {
            assert!(fence::value(lane.done.0) < value, "consumer signal escaped unmet wait");
            phases.wait();
        }
        phases.wait();
        if (round + 1) % IN_FLIGHT == 0 {
            wait_finished(lane, index, round, producer);
            if producer {
                inputs.clear();
            } else {
                for slot in 0..IN_FLIGHT {
                    check_slot(lane, index, round + 1 - IN_FLIGHT + slot);
                }
            }
            // Do not let a producer overwrite a slot while its consumer is
            // checking it, but allow all four epochs above to be in flight.
            phases.wait();
        }
    }
    times
}

fn wait_finished(lane: &Lane, index: usize, round: usize, producer: bool) {
    let wanted = round as u64 + 1;
    let start = Instant::now();
    while fence::value(lane.done.0) < wanted {
        if start.elapsed() >= Duration::from_secs(10) {
            dump_timeout(lane, index, round, producer, wanted);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn dump_timeout(lane: &Lane, index: usize, round: usize, producer: bool, wanted: u64) -> ! {
    use std::sync::atomic::AtomicBool;
    static DUMPING: AtomicBool = AtomicBool::new(false);
    if DUMPING.swap(true, Relaxed) {
        loop {
            thread::park();
        }
    }
    let marks = lane.marks.each_ref().map(|mark| {
        let mut bytes = [0; 8];
        let address = mark.get().cast::<u8>();
        (address as usize, host::read_title(address, &mut bytes).then(|| u64::from_le_bytes(bytes)))
    });
    eprintln!(
        "WARP submit fence timeout: lane {index}, round {round}, producer={producer}, target={wanted}; title ready {:p}={}, done {:p}={}; producer marks {marks:x?}",
        lane.ready.0, fence::value(lane.ready.0), lane.done.0, fence::value(lane.done.0),
    );
    eprintln!("submitter: {}", crate::submitter::warp_status());
    eprintln!("relay: {}", host::warp_relay_status());
    eprintln!("held queues: {:#?}", queue::held_report());
    eprintln!("host fences: {}", host::warp_fence_status());
    std::process::exit(1);
}

fn check_slot(lane: &Lane, index: usize, round: usize) {
    for i in 0..batch_size(round) {
        let (_, readback) = &lane.slots[round % IN_FLIGHT][i];
        let size = SIZES[i];
        let tag = tag(index, round, i);
        let mut data = null_mut();
        // SAFETY: the consumer's terminal fence is complete, and this
        // slot cannot be reused until all four threads pass the barrier.
        unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: size + 4 }), Some(&mut data)).unwrap();
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size + 4);
            let mismatch = bytes[..size].iter().enumerate().find(|&(j, &byte)| byte != payload(tag, j));
            let actual = u32::from_le_bytes(bytes[size..].try_into().unwrap());
            assert!(
                mismatch.is_none() && actual == tag,
                "wrong GPU output: lane {index}, round {round}, list {i}, upload mismatch {mismatch:?}, UAV tag {actual:#x} (expected {tag:#x})",
            );
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}

fn assert_no_debug_errors(device: &ID3D12Device) {
    let Ok(queue) = device.cast::<ID3D12InfoQueue>() else {
        return;
    };
    let mut errors = Vec::new();
    // SAFETY: query each message's size, then supply aligned storage for it.
    unsafe {
        for i in 0..queue.GetNumStoredMessages() {
            let mut size = 0;
            queue.GetMessage(i, None, &mut size).unwrap();
            let mut data = vec![0u64; size.div_ceil(8)];
            let message = data.as_mut_ptr().cast::<D3D12_MESSAGE>();
            queue.GetMessage(i, Some(message), &mut size).unwrap();
            let message = &*message;
            if message.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                let desc = std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength);
                errors.push(String::from_utf8_lossy(desc).trim_end_matches('\0').to_owned());
            }
        }
    }
    assert!(errors.is_empty(), "D3D12 debug layer errors: {errors:#?}");
}

fn heap_pass_case(threaded: bool) {
    const BUFFERS: u32 = 64;
    const VIEWS_PER_BUFFER: u32 = 16;
    const VIEWS: u32 = BUFFERS * VIEWS_PER_BUFFER;
    const PASSES: u64 = 32;

    let host = host::host().unwrap();
    let title_heap = make_heap(VIEWS);
    let heap = descriptor::heap(title_heap.0);
    assert!(heap.owned());
    let descriptors = heap.host().unwrap();
    let properties = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let desc = crate::poolheap::buffer_desc(4096);
    let resources: Vec<_> = (0..BUFFERS).map(|_| Title::make::<ID3D12Resource>(|iid, out| {
        crate::resource::create_committed(
            null(), (&raw const properties).cast(), 0, (&raw const desc).cast(),
            D3D12_RESOURCE_STATE_COMMON.0 as u32, null(), iid, out,
        )
    })).collect();
    let write = |slot: u32, first: u32| {
        // Xbox's buffer SRV words have the host layout, including padding
        // before FirstElement. Each view covers 256 bytes of its buffer.
        let words = [DXGI_FORMAT_R32_UINT.0 as u32, D3D12_SRV_DIMENSION_BUFFER.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, first, 0, 64, 0, 0, 0];
        descriptor::create_srv(null(), resources[(slot / VIEWS_PER_BUFFER) as usize].0,
            &words, heap.handle(slot).unwrap());
    };
    for slot in 0..VIEWS {
        write(slot, (slot % VIEWS_PER_BUFFER) * 64);
    }

    let queue = make_queue(0);
    let alloc = Title::make::<ID3D12CommandAllocator>(|iid, out| list::create_allocator(null(), 0, iid, out));
    let list = Title::make::<ID3D12GraphicsCommandList>(|iid, out|
        list::create_list(null(), 0, 0, alloc.0, null(), iid, out));
    let done = Title::make::<ID3D12Fence>(|iid, out| fence::create(null(), 0, 0, iid, out));
    let source = buffer(&host.device, 256, false);
    let dest = buffer(&host.device, 256, true);
    let mut times = Vec::new();
    for pass in 0..=PASSES {
        if pass != 0 {
            // Alternate a real range change with unchanged re-reads so
            // the case exercises both bookkeeping outcomes.
            write(0, (pass % 2) as u32 * 64);
            descriptors.warp_reread_buffers();
            assert_eq!(call!(list.0, 10, (This, This) -> i32, alloc.0, null()), S_OK);
        }
        let recording = list::host_list(list.0).unwrap();
        if let Some(strides) = descriptors.strides_buffer() {
            recording.keep(strides);
        }
        if threaded {
            recording.defer_heap_pass(pass, heap);
        } else {
            crate::draw::State::run_heap_pass(heap, descriptors, Some(recording));
        }
        // SAFETY: the buffers outlive the fence; the source promotes to
        // COPY_SOURCE and the readback destination stays in COPY_DEST.
        unsafe { recording.list.CopyBufferRegion(&dest, 0, &source, 0, 256) };
        assert_eq!(call!(list.0, 9, () -> i32), S_OK);
        let started = Instant::now();
        call!(queue.0, 33, (u32, *const This, u64, u32) -> (), 1, &list.0, pass + 1, 0);
        let execute = started.elapsed();
        assert_eq!(call!(queue.0, 14, (This, u64) -> i32, done.0, pass + 1), S_OK);
        while fence::value(done.0) <= pass {
            assert!(started.elapsed() < Duration::from_secs(10), "heap-pass submission did not finish");
            thread::sleep(Duration::from_millis(1));
        }
        crate::submitter::drain();
        if pass == 0 {
            DISCOVERY.lock().unwrap().clear();
            PREPARATIONS.lock().unwrap().clear();
        } else {
            times.push(execute);
        }
    }
    let discoveries = std::mem::take(&mut *DISCOVERY.lock().unwrap());
    assert_eq!(discoveries.len(), PASSES as usize);
    assert!(discoveries.iter().all(|&(_, slots, spans)| slots == VIEWS as usize && spans == BUFFERS as usize),
        "heap-pass fixture did not re-read every buffer view or find every span: {discoveries:?}");
    let skipped = crate::draw::HEAP_PASS_UNCHANGED.load(Relaxed);
    let expected = if crate::draw::skip_unchanged_heap_picks() { PASSES * u64::from(VIEWS - 1) } else { 0 };
    assert_eq!(skipped, expected, "only the slot with a new span should need bookkeeping after warmup");
    let preparations = std::mem::take(&mut *PREPARATIONS.lock().unwrap());
    assert_eq!(preparations.len(), PASSES as usize);
    assert!(preparations.iter().all(|&(_, on_thread, _)| on_thread == threaded));
    let p95 = |mut samples: Vec<Duration>| {
        samples.sort_unstable();
        samples[samples.len() * 95 / 100]
    };
    eprintln!(
        "WARP heap pass {}: {PASSES} passes, {VIEWS} slots, span discovery p95 {:?}, CPU prep p95 {:?}, Execute p95 {:?}",
        if threaded { "threaded" } else { "inline" },
        p95(discoveries.into_iter().map(|(elapsed, _, _)| elapsed).collect()),
        p95(preparations.into_iter().map(|(_, _, elapsed)| elapsed).collect()),
        p95(times),
    );
    unsafe { host.device.GetDeviceRemovedReason() }.expect("WARP device survived heap passes");
    assert_no_debug_errors(&host.device);
}

fn transient_tables_case(threaded: bool) {
    const TABLES: u32 = 192;
    const ENTRIES: u32 = 9;
    const LISTS: u64 = 48;

    let host = host::host().unwrap();
    let title_heap = make_heap(TABLES * ENTRIES);
    let heap = descriptor::heap(title_heap.0);
    let descriptors = heap.host().unwrap();
    let properties = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let desc = crate::poolheap::buffer_desc(4096);
    let resource = Title::make::<ID3D12Resource>(|iid, out| {
        crate::resource::create_committed(
            null(), (&raw const properties).cast(), 0, (&raw const desc).cast(),
            D3D12_RESOURCE_STATE_COMMON.0 as u32, null(), iid, out,
        )
    });
    // Consecutive fills share most records. The first four views change
    // from table to table, and the stage doesn't name the last five.
    for i in 0..TABLES {
        for entry in 0..ENTRIES {
            let first = if entry < 4 { (i + entry) % 16 } else { entry };
            let words = [DXGI_FORMAT_R32_UINT.0 as u32, D3D12_SRV_DIMENSION_BUFFER.0 as u32,
                D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, first * 64, 0, 64, 0, 0, 0];
            descriptor::create_srv(null(), resource.0, &words, heap.handle(i * ENTRIES + entry).unwrap());
        }
    }
    let mut layout = [0u32; 6 + ENTRIES as usize];
    layout[2] = ENTRIES | ENTRIES << 24;
    for k in 0..ENTRIES {
        layout[6 + k as usize] = k << 16;
    }
    let layout = layout.as_ptr() as u64;

    let queue = make_queue(0);
    let alloc = Title::make::<ID3D12CommandAllocator>(|iid, out| list::create_allocator(null(), 0, iid, out));
    let list = Title::make::<ID3D12GraphicsCommandList>(|iid, out|
        list::create_list(null(), 0, 0, alloc.0, null(), iid, out));
    let done = Title::make::<ID3D12Fence>(|iid, out| fence::create(null(), 0, 0, iid, out));
    let source = buffer(&host.device, 256, false);
    let dest = buffer(&host.device, 256, true);
    let mut builds = Vec::new();
    let mut executes = Vec::new();
    for pass in 0..=LISTS {
        if pass != 0 {
            assert_eq!(call!(alloc.0, 8, () -> i32), S_OK);
            assert_eq!(call!(list.0, 10, (This, This) -> i32, alloc.0, null()), S_OK);
        }
        list::with_state(list.0, |recording, state| {
            let mut last = 0;
            let started = Instant::now();
            for i in 0..TABLES {
                let table = heap.handle(i * ENTRIES).unwrap();
                crate::tablefill::filled(table, layout);
                state.set_table(false, 0, table);
                let words = state.warp_transient_table(recording, heap, table).expect("build a transient title table");
                assert_eq!(words.len(), ENTRIES as usize);
                last = words[0];
            }
            if pass != 0 {
                builds.push(started.elapsed());
            }
            assert_ne!(last, descriptors.title_null(), "the fixture must build real view slots");
            // SAFETY: the buffers outlive the fence; the source promotes to
            // COPY_SOURCE and the readback destination stays in COPY_DEST.
            unsafe { recording.list.CopyBufferRegion(&dest, 0, &source, 0, 256) };
        });
        assert_eq!(call!(list.0, 9, () -> i32), S_OK);
        let started = Instant::now();
        call!(queue.0, 33, (u32, *const This, u64, u32) -> (), 1, &list.0, pass + 1, 0);
        if pass != 0 {
            executes.push(started.elapsed());
        }
        assert_eq!(call!(queue.0, 14, (This, u64) -> i32, done.0, pass + 1), S_OK);
        while fence::value(done.0) <= pass {
            assert!(started.elapsed() < Duration::from_secs(10), "transient-table submission did not finish");
            thread::sleep(Duration::from_millis(1));
        }
        crate::submitter::drain();
        if pass == 0 {
            PREPARATIONS.lock().unwrap().clear();
        }
    }
    let preparations = std::mem::take(&mut *PREPARATIONS.lock().unwrap());
    assert_eq!(preparations.len(), LISTS as usize);
    assert_eq!(builds.len(), LISTS as usize);
    assert!(preparations.iter().all(|&(_, on_thread, _)| on_thread == threaded));
    let p95 = |mut samples: Vec<Duration>| {
        samples.sort_unstable();
        samples[samples.len() * 95 / 100]
    };
    eprintln!(
        "WARP transient tables {}: {LISTS} lists, {TABLES} tables/list, table build p95 {:?}, CPU prep p95 {:?}, Execute p95 {:?}",
        if threaded { "threaded" } else { "inline" },
        p95(builds),
        p95(preparations.into_iter().map(|(_, _, elapsed)| elapsed).collect()),
        p95(executes),
    );
    unsafe { host.device.GetDeviceRemovedReason() }.expect("WARP device survived the transient tables");
    assert_no_debug_errors(&host.device);
}

fn depth_bounds_case(threaded: bool) {
    const LISTS: u64 = 32;
    const SETS: u32 = 1024;

    let host = host::host().unwrap();
    if !host.depth_bounds() {
        eprintln!("WARP depth bounds: unavailable on this runtime (DepthBoundsTestSupported is false)");
        return;
    }
    let queue = make_queue(0);
    let alloc = Title::make::<ID3D12CommandAllocator>(|iid, out| list::create_allocator(null(), 0, iid, out));
    let list = Title::make::<ID3D12GraphicsCommandList>(|iid, out|
        list::create_list(null(), 0, 0, alloc.0, null(), iid, out));
    let done = Title::make::<ID3D12Fence>(|iid, out| fence::create(null(), 0, 0, iid, out));
    let source = buffer(&host.device, 256, false);
    let dest = buffer(&host.device, 256, true);
    let mut records = Vec::new();
    let mut executes = Vec::new();
    for pass in 0..=LISTS {
        if pass != 0 {
            assert_eq!(call!(alloc.0, 8, () -> i32), S_OK);
            assert_eq!(call!(list.0, 10, (This, This) -> i32, alloc.0, null()), S_OK);
        }
        let recording = list::host_list(list.0).unwrap();
        let started = Instant::now();
        for i in 0..SETS {
            let lower = i as f32 / (2 * SETS) as f32;
            call!(list.0, 68, (f32, f32) -> (), lower, 1.0 - lower);
        }
        let record = started.elapsed();
        // SAFETY: the buffers outlive the fence; the source promotes to COPY_SOURCE.
        unsafe { recording.list.CopyBufferRegion(&dest, 0, &source, 0, 256) };
        assert_eq!(call!(list.0, 9, () -> i32), S_OK);
        let started = Instant::now();
        call!(queue.0, 33, (u32, *const This, u64, u32) -> (), 1, &list.0, pass + 1, 0);
        let execute = started.elapsed();
        assert_eq!(call!(queue.0, 14, (This, u64) -> i32, done.0, pass + 1), S_OK);
        while fence::value(done.0) <= pass {
            assert!(started.elapsed() < Duration::from_secs(10), "depth-bounds submission did not finish");
            thread::sleep(Duration::from_millis(1));
        }
        crate::submitter::drain();
        if pass == 0 {
            PREPARATIONS.lock().unwrap().clear();
        } else {
            records.push(record);
            executes.push(execute);
        }
    }
    let preparations = std::mem::take(&mut *PREPARATIONS.lock().unwrap());
    assert_eq!(preparations.len(), LISTS as usize);
    assert!(preparations.iter().all(|&(_, on_thread, _)| on_thread == threaded));
    let p95 = |mut samples: Vec<Duration>| {
        samples.sort_unstable();
        samples[samples.len() * 95 / 100]
    };
    eprintln!(
        "WARP depth bounds {}: {LISTS} lists, {SETS} sets/list, setter recording p95 {:?}, CPU prep p95 {:?}, Execute p95 {:?}",
        if threaded { "threaded" } else { "inline" },
        p95(records),
        p95(preparations.into_iter().map(|(_, _, elapsed)| elapsed).collect()),
        p95(executes),
    );
    unsafe { host.device.GetDeviceRemovedReason() }.expect("WARP device survived depth-bounds lists");
    assert_no_debug_errors(&host.device);
}

fn run(threaded: bool) {
    let runtime = init_runtime();
    host::init_warp(&runtime).expect("create larp-gpu host on WARP with enhanced barriers");
    assert_eq!(crate::submission_thread(), threaded);
    assert!(host::late());
    assert_ne!(crate::queues::for_kind(0), crate::queues::for_kind(2));
    let host = host::host().unwrap();
    let lanes = [Lane::new(&host.device), Lane::new(&host.device)];
    let heap = make_heap(64);
    let descriptors = descriptor::heap(heap.0).host().expect("mirror shared title view heap");
    let capacity = descriptors.free_dynamic();
    let heap_key = heap.0 as usize;
    let phases = Barrier::new(4);
    let mut times = thread::scope(|scope| {
        let threads: Vec<_> = lanes.iter().enumerate().flat_map(|(index, lane)| {
            // Every fence is atomic and reference-counted; the lane stays
            // alive until all four recording threads have joined.
            let lane = std::ptr::from_ref(lane) as usize;
            let phases = &phases;
            [true, false].map(|producer| scope.spawn(move || {
                // SAFETY: the lane lives for this scope. Workers share its
                // atomics and D3D12 resources, not mutable title lists.
                worker(unsafe { &*(lane as *const Lane) }, index, producer, heap_key, phases)
            }))
        }).collect();
        threads.into_iter().flat_map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
    });
    assert!(crate::queue::held_report().is_empty());
    unsafe { host.device.GetDeviceRemovedReason() }.expect("WARP device survived submissions");
    assert_no_debug_errors(&host.device);
    // Fence completion and recycling are separate: the lander gives back
    // descriptors once it picks up the completed lists.
    let start = Instant::now();
    while descriptors.free_dynamic() != capacity {
        assert!(start.elapsed() < Duration::from_secs(5), "did not recycle all descriptor slots");
        thread::sleep(Duration::from_millis(1));
    }
    times.sort_unstable();
    let p95 = times[times.len() * 95 / 100];
    let copied = host::PREPARING[1].load(Relaxed);
    let expected: usize = (0..ROUNDS).map(|round| SIZES[..batch_size(round)].iter().sum::<usize>() * 2).sum();
    assert_eq!(copied, expected as u64, "submission-time fills went missing");
    let mut preparations = PREPARATIONS.lock().unwrap();
    assert!(preparations.len() >= times.len(), "a title batch did not reach the host");
    assert!(preparations.iter().all(|&(_, on_thread, _)| on_thread == threaded));
    for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
        assert!(preparations.iter().any(|&(q, _, _)| q == queue), "no work on host queue {queue}");
    }
    preparations.sort_unstable_by_key(|&(_, _, time)| time);
    let prep_p95 = preparations[preparations.len() * 95 / 100].2;
    eprintln!(
        "WARP submit {}: {} title batches, {} host submits, {} bytes filled, CPU prep p95 {:?}, Execute p95 {:?} (max {:?})",
        if threaded { "threaded" } else { "inline" }, times.len(), preparations.len(), copied, prep_p95, p95, times.last().unwrap(),
    );
    // These are gross-regression limits for shared virtual runners, not
    // targets for a hardware frame or measures of WARP's GPU throughput.
    assert!(prep_p95 < Duration::from_millis(25), "CPU preparation regressed");
    assert!(p95 < Duration::from_millis(50), "Execute tail latency regressed");
    drop(preparations);
    PREPARATIONS.lock().unwrap().clear();
    heap_pass_case(threaded);
    transient_tables_case(threaded);
    depth_bounds_case(threaded);
}
