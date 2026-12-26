use super::*;
use crate::{barriers, copyback, hostmem::Pool, regions, shadow, wcheap};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
    IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

const SIZE: usize = 64 * 1024;
const TAIL: usize = SIZE - 4;
const HEADWORD: [u8; 4] = 0x1122_3344u32.to_le_bytes();
const TAILWORD: [u8; 4] = 0x5566_7788u32.to_le_bytes();

#[test]
fn each_copied_buffer_is_named_once_and_an_unknown_writer_asks_for_everything() {
    let a = crate::resource::copyback_tests::resource_interface();
    let b = crate::resource::copyback_tests::resource_interface();
    let mut batch = Vec::new();
    // (true: all writers known, memory of its own)
    for (copied, known) in [
        ([(true, &a), (true, &b), (true, &a)], true),
        ([(false, &a), (true, &b), (true, &b)], false),
        ([(true, &a), (true, &b), (false, &b)], false),
    ] {
        assert_eq!(plan_barriers(copied.into_iter(), &mut batch), known);
        assert_eq!(batch.len(), 2);
        for (barrier, expected) in batch.iter().zip([&a, &b]) {
            // Any access before, the copy's read after: the whole buffer.
            assert_eq!((barrier.SyncBefore, barrier.SyncAfter), (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY));
            assert_eq!(
                (barrier.AccessBefore, barrier.AccessAfter),
                (D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_SOURCE)
            );
            assert_eq!(barrier.pResource.as_ref(), Some(expected));
            assert_eq!((barrier.Offset, barrier.Size), (0, u64::MAX));
        }
    }
}

struct Guest(*mut [u8]);

impl Guest {
    fn new() -> Self {
        let guest = Self(Box::into_raw(vec![0; SIZE].into_boxed_slice()));
        // Model the coherent heap's reservation without marking the simulated
        // heap as permanently committed memory in the process-wide copier.
        regions::reserved(guest.address(), SIZE, 0x2000, 0x183, 0x22004, false);
        guest
    }

    fn pointer(&self) -> *mut u8 {
        self.0.cast()
    }

    fn address(&self) -> usize {
        self.pointer() as usize
    }

    fn fill(&mut self, range: std::ops::Range<usize>, value: u8) {
        assert!(range.start <= range.end && range.end <= SIZE);
        // SAFETY: this fixture owns SIZE bytes and all guest access is
        // performed on this thread through the original pointer.
        unsafe {
            self.pointer()
                .add(range.start)
                .write_bytes(value, range.len())
        };
    }

    fn create(&self) -> Arc<Shadow> {
        let address = self.address();
        wcheap::creating(0x80, 0x10, true, false);
        shadow::register(1, address as u64, SIZE as u64);
        wcheap::create_ended(true);
        let shadow =
            shadow::find(address as u64, SIZE as u64).expect("GPU copy of the guest object");
        assert!(
            shadow.readback().is_some(),
            "guest buffer must be a readback object"
        );
        shadow
    }

    fn release(&self) {
        wcheap::released(self.address(), 2);
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.release();
        // SAFETY: self owns the original Box allocation until drop.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

fn adapter_and_queue(host: &Host) -> ID3D12CommandQueue {
    // SAFETY: plain queries and creation on the live D3D12 device.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .unwrap();
        let desc = adapter.GetDesc1().unwrap();
        assert_eq!(
            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            0,
            "the D3D12 adapter must be hardware"
        );
        let name = String::from_utf16_lossy(&desc.Description);
        eprintln!("D3D12 adapter: {}", name.trim_end_matches('\0'));
        host.device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap()
    }
}

fn upload(host: &Host, bytes: &[u8]) -> ID3D12Resource {
    let (buffer, data) = host
        .upload_buffer(Pool::Upload, bytes.len() as u64)
        .expect("upload buffer");
    // SAFETY: the upload buffer is mapped and has bytes.len() bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        buffer.Unmap(0, None);
    }
    buffer
}

fn gpu_finished(host: &Host, queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    // SAFETY: all lists are closed; the caller holds the lists and their
    // resources through the wait. The fence and event stay live for the wait.
    unsafe {
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        queue.ExecuteCommandLists(lists);
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        let result = WaitForSingleObject(event, 10_000);
        CloseHandle(event).unwrap();
        assert_eq!(result, WAIT_OBJECT_0, "GPU readback fence wait");
        assert_eq!(fence.GetCompletedValue(), 1);
        host.device.GetDeviceRemovedReason().unwrap();
    }
}

fn run_writes(
    host: &Host,
    queue: &ID3D12CommandQueue,
    shadow: &Arc<Shadow>,
    writes: &[&[(usize, usize)]],
    number: u64,
    after_gpu: impl FnOnce(),
) {
    // The test fixture initializes the GPU gap but declares only the
    // subsequent GPU writes as part of the production readback submission.
    let seed = upload(host, &[0x11; SIZE]);
    let init = host.new_list().unwrap();
    // SAFETY: the open list and both buffers are live and hold SIZE bytes.
    unsafe {
        init.list
            .CopyBufferRegion(&shadow.buffer, 0, &seed, 0, SIZE as u64)
    };
    init.close();
    gpu_finished(host, queue, &[Some(init.list.cast().unwrap())]);

    let mut payload = [0x42; SIZE];
    payload[..4].copy_from_slice(&HEADWORD);
    payload[TAIL..].copy_from_slice(&TAILWORD);
    let source = upload(host, &payload);
    let start = shadow.span().0;
    let lists: Vec<HostList> = writes
        .iter()
        .map(|ranges| {
            let list = host.new_list().unwrap();
            for &(offset, len) in *ranges {
                // SAFETY: the list is open, both buffers live through the
                // submission, and the ranges lie inside the buffers.
                unsafe {
                    list.list.CopyBufferRegion(
                        &shadow.buffer,
                        offset as u64,
                        &source,
                        offset as u64,
                        len as u64,
                    )
                };
                shadow.gpu_writes(&list, start + offset as u64, len as u64);
                barriers::wait(&list, barriers::Wait::CopyAfter);
            }
            list.close();
            list
        })
        .collect();
    let runs: Vec<_> = lists.iter().collect();
    let behind = copyback::behind(host, &runs, number, &mut Vec::new(), None).expect("readback commands");
    let mut commands: Vec<_> = lists.iter().map(|l| Some(l.list.cast().unwrap())).collect();
    commands.push(Some(behind.list));
    gpu_finished(host, queue, &commands);
    after_gpu();
    lists.last().unwrap().land_readbacks_for_test();
}

const COUNTERS: [usize; 6] = [COPY_BYTES, LANDED_BYTES, BUFFERS, COPIES, LANDED, GONE];

fn counts() -> [u64; 6] {
    COUNTERS.map(|i| EVER[i].load(Relaxed))
}

fn check(
    case: &str,
    ptr: *const u8,
    want: &[u8],
    before: [u64; 6],
    expected_delta: [u64; 6],
    errors: &mut Vec<String>,
) {
    // SAFETY: ptr is the original guest pointer, whose allocation still
    // holds SIZE bytes, and delivery has finished on this thread.
    let got = unsafe { std::slice::from_raw_parts(ptr, SIZE) };
    let mismatch = got.iter().zip(want).position(|(got, want)| got != want);
    let after = counts();
    let actual_delta: [u64; 6] = std::array::from_fn(|i| after[i] - before[i]);
    eprintln!(
        "{case}: COPY_BYTES={}, LANDED_BYTES={}, BUFFERS={}, COPIES={}, LANDED={}, GONE={}, first differing byte={:?}",
        actual_delta[0],
        actual_delta[1],
        actual_delta[2],
        actual_delta[3],
        actual_delta[4],
        actual_delta[5],
        mismatch.map(|i| (i, got[i], want[i])),
    );
    if mismatch.is_some() || actual_delta != expected_delta {
        errors.push(format!(
            "{case}: first differing byte {:?}; counters {:?}, expected {:?}",
            mismatch.map(|i| (i, got[i], want[i])),
            actual_delta,
            expected_delta
        ));
    }
}

#[cfg(feature = "diagnostics")]
fn compare_full_object(
    host: &Host,
    queue: &ID3D12CommandQueue,
    rb: &Readback,
    ptr: *const u8,
    number: u64,
    equal: bool,
) {
    // SAFETY: the live guest object holds SIZE bytes and delivery happens on
    // this thread. Save its contents before recording the diagnostic work.
    let before = unsafe { std::slice::from_raw_parts(ptr, SIZE) }.to_vec();
    let counters = [
        VERIFY_COPIES,
        VERIFY_EQUAL,
        VERIFY_DIFFERENT,
        COPY_BYTES,
        LANDED_BYTES,
    ];
    let start = counters.map(|i| EVER[i].load(Relaxed));
    locked(rb, true);
    let list = host.new_list().unwrap();
    list.close();
    let behind = copyback::behind(host, &[&list], number, &mut Vec::new(), None)
        .expect("full-object diagnostic compare");
    gpu_finished(
        host,
        queue,
        &[Some(list.list.cast().unwrap()), Some(behind.list)],
    );
    list.land_readbacks_for_test();
    // SAFETY: as above, now after delivery, through the same guest pointer.
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr, SIZE) }, before);
    let end = counters.map(|i| EVER[i].load(Relaxed));
    let delta: [u64; 5] = std::array::from_fn(|i| end[i] - start[i]);
    eprintln!(
        "full-object diagnostic compare: equal={}, different={}, COPY_BYTES={}, LANDED_BYTES={}",
        delta[1], delta[2], delta[3], delta[4]
    );
    assert_eq!(delta, [1, u64::from(equal), u64::from(!equal), 0, 0]);
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn readback_write_ranges_on_hardware() {
    let host = crate::host::host().expect("LARP D3D12 host");
    let queue = adapter_and_queue(host);
    let mut guest = Guest::new();
    let ptr = guest.pointer().cast_const();
    let mut errors = Vec::new();
    let gap_expected = {
        let mut bytes = vec![0x7e; SIZE];
        bytes[..4].copy_from_slice(&HEADWORD);
        bytes[TAIL..].copy_from_slice(&TAILWORD);
        bytes
    };

    const HEAD: (usize, usize) = (0, 4);
    const LAST: (usize, usize) = (TAIL, 4);
    let same_list = &[&[LAST, HEAD][..]][..];
    let two_lists = &[&[HEAD][..], &[LAST][..]][..];
    let joined = &[&[(4, 8), (0, 8)][..], &[(12, 4)][..]][..];
    let mut joined_expected = vec![0x7e; SIZE];
    joined_expected[..16].fill(0x42);
    joined_expected[..4].copy_from_slice(&HEADWORD);

    for (i, (name, writes, wanted, cpu_range, bytes)) in [
        (
            "disjoint writes in one list",
            same_list,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "disjoint writes across two lists",
            two_lists,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "overlapping and adjacent writes",
            joined,
            &joined_expected,
            16..SIZE,
            16,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        guest.fill(0..SIZE, 0);
        let shadow = guest.create();
        let rb = shadow.readback().unwrap();
        let seq = rb.seq.load(Relaxed);
        let before = counts();
        let number = 2 * i as u64 + 1;
        run_writes(host, &queue, &shadow, writes, number, || {
            assert_eq!(rb.in_air.lock().unwrap().len(), 1);
            guest.fill(cpu_range, 0x7e)
        });
        check(
            name,
            ptr,
            wanted,
            before,
            [bytes, bytes, 1, 1, 1, 0],
            &mut errors,
        );
        assert!(rb.in_air.lock().unwrap().is_empty());
        assert_eq!(rb.sent.load(Relaxed), 1);
        assert_eq!(rb.seq.load(Relaxed), seq + 2);
        // SAFETY: delivery has ended and ptr still owns SIZE guest bytes.
        let landed = unsafe { std::slice::from_raw_parts(ptr, SIZE) };
        assert_eq!(
            *rb.hash.lock().unwrap(),
            Some(*blake3::hash(landed).as_bytes())
        );
        assert_eq!(rb.landed_sent.load(Relaxed), crate::frame::current() + 1);
        #[cfg(feature = "diagnostics")]
        if i < 2 {
            guest.fill(4..TAIL, 0x11);
            let equal = i == 0;
            if !equal {
                guest.fill(SIZE / 2..SIZE / 2 + 1, 0x7e);
            }
            compare_full_object(host, &queue, rb, ptr, number + 1, equal);
        }
        guest.release();
    }

    guest.fill(0..SIZE, 0);
    let old = guest.create();
    let old_rb = old.readback().unwrap();
    let before = counts();
    let seq = old_rb.seq.load(Relaxed);
    let mut new = None;
    run_writes(host, &queue, &old, same_list, 7, || {
        assert_eq!(old_rb.in_air.lock().unwrap().len(), 1);
        guest.release();
        guest.fill(0..SIZE, 0xa5);
        new = Some(guest.create());
    });
    let new = new.unwrap();
    let new_rb = new.readback().unwrap();
    assert_eq!(new_rb.start, old_rb.start);
    assert!(!Arc::ptr_eq(new_rb, old_rb));
    assert_eq!(new_rb.sent.load(Relaxed), 0);
    assert_eq!(new_rb.landed_sent.load(Relaxed), 0);
    assert!(old_rb.in_air.lock().unwrap().is_empty());
    assert_eq!(old_rb.sent.load(Relaxed), 1);
    assert_eq!(old_rb.landed_sent.load(Relaxed), 0);
    assert_eq!(old_rb.seq.load(Relaxed), seq);
    check(
        "delayed delivery after reuse of the same guest address",
        ptr,
        &[0xa5; SIZE],
        before,
        [8, 0, 1, 1, 0, 1],
        &mut errors,
    );
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

/// Walks a long chain, each step of which needs the one before, and stores its end in the
/// buffer's first and last word: a copy that does not wait for the shader reads the old words.
const LATE_WRITE: &str = r#"
#define ROOT "UAV(u0), RootConstants(num32BitConstants=2, b0)"
RWByteAddressBuffer object : register(u0);
cbuffer Turn : register(b0) { uint steps; uint tail; };
[RootSignature(ROOT)]
[numthreads(1, 1, 1)]
void main() {
    uint word = steps;
    [loop] for (uint i = 0; i < steps; ++i) { word ^= word << 13; word ^= word >> 17; word ^= word << 5; }
    object.Store(0, word);
    object.Store(tail, ~word);
}
"#;

/// In a process of its own: [`Guest`] registers process-wide regions.
#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn a_copy_behind_a_shader_reads_what_it_stored_on_hardware() {
    const NAME: &str = "a_copy_behind_a_shader_reads_what_it_stored_on_hardware";
    crate::host::alone_in_process::alone(module_path!(), NAME, &[], shader_stores_and_copies);
}

fn shader_stores_and_copies() {
    const STEPS: u32 = 1_500_000;
    let host = crate::host::host().expect("LARP D3D12 host");
    let queue = adapter_and_queue(host);
    let code = crate::host::compile(LATE_WRITE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
    // SAFETY: the shader holds its root signature; the code and the signature live through the calls.
    let (root, pipeline) = unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let pipeline = host.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        (root, pipeline.unwrap())
    };
    let guest = Guest::new();
    let shadow = guest.create();
    let start = shadow.span().0;
    // Runs the shader and the copy of what it stored, with `order` around the copy, or with nothing
    // between the two in one list: whether the copy came too early.
    let mut turn = 0u32;
    let mut copied_early = |order: Option<Order>| {
        turn += 1;
        let steps = STEPS + turn;
        let writer = host.new_list().unwrap();
        // SAFETY: an open list; the pipeline and the buffer live through the wait below, and the
        // two words lie inside the buffer.
        unsafe {
            writer.list.SetComputeRootSignature(&root);
            writer.list.SetPipelineState(&pipeline);
            writer.list.SetComputeRootUnorderedAccessView(0, shadow.buffer.GetGPUVirtualAddress());
            writer.list.SetComputeRoot32BitConstants(1, 2, [steps, TAIL as u32].as_ptr().cast(), 0);
            writer.list.Dispatch(1, 1, 1);
        }
        for word in [0, TAIL] {
            shadow.gpu_writes(&writer, start + word as u64, 4);
        }
        let mut copies = copies(host, &[&writer], u64::from(turn));
        assert_eq!(copies.len(), 1);
        assert!(exclusive(&copies), "the fixture's writer is known and its buffer its own");
        if order.is_none() {
            record_regions(&writer.list, &copies);
        }
        writer.close();
        let behind = order.map(|order| {
            copies[0].tracked = order != Order::Unknown;
            let behind = writer.record_behind(false, |list| match order {
                Order::Known | Order::Unknown => record(list, &copies),
                Order::OtherName => barriers::around_copy_reads(list, &mut [], true, || record_regions(list, &copies)),
            });
            behind.expect("a list behind the writer")
        });
        recorded(&writer, copies, crate::frame::current());
        let writers: ID3D12CommandList = writer.list.cast().unwrap();
        let lists: Vec<_> = [Some(writers), behind].into_iter().filter(Option::is_some).collect();
        gpu_finished(host, &queue, &lists);
        writer.land_readbacks_for_test();
        let word = (0..steps).fold(steps, |mut word, _| {
            word ^= word << 13;
            word ^= word >> 17;
            word ^ (word << 5)
        });
        // SAFETY: the landing has ended on this thread, and the guest owns SIZE bytes.
        let landed = unsafe { std::slice::from_raw_parts(guest.pointer(), SIZE) };
        landed[..4] != word.to_le_bytes() || landed[TAIL..] != (!word).to_le_bytes()
    };
    // A card that was idle may keep even a copy that waits for nothing behind the shader for some
    // seconds. So a round counts only if such a copy came too early right before it.
    let orders = [Order::Known, Order::Unknown, Order::OtherName];
    let (mut rounds, mut early) = (0, [0u32; 3]);
    for _ in 0..200 {
        rounds += u32::from(copied_early(None));
        for (order, early) in orders.into_iter().zip(&mut early) {
            *early += u32::from(copied_early(Some(order)));
        }
        if rounds == 24 {
            break;
        }
    }
    eprintln!("a copy that waits for nothing came too early in {rounds} rounds; {orders:?}: {early:?}");
    assert_eq!(early, [0; 3], "copied ahead of the shader's writes: {orders:?}");
}

/// How [`shader_stores_and_copies`] orders a copy behind the shader.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Order {
    /// All writers known.
    Known,
    /// One not.
    Unknown,
    /// As if the shader had written the memory by another buffer's name: the copied one is not named.
    OtherName,
}

/// Run alone with --ignored --exact, as Guest registers process-wide regions.
#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn direct_stream_ops_readback_waits_for_producer_and_orders_rewrite() {
    let Some(host) = crate::host::host() else {
        eprintln!("no supported D3D12 host");
        return;
    };
    let queue = adapter_and_queue(host);
    let lane = crate::direct_stream_ops::AsyncReadbackCopy::create(&host.device).unwrap();
    let guest = Guest::new();
    let shadow = guest.create();
    let rb = shadow.readback().unwrap();
    let source = upload(host, &HEADWORD);
    let rewrite = upload(host, &TAILWORD);
    let write = |src: &ID3D12Resource| {
        let list = host.new_list().unwrap();
        // SAFETY: both resources have at least four bytes and live through the wait.
        unsafe { list.list.CopyBufferRegion(&shadow.buffer, 0, src, 0, 4) };
        shadow.gpu_writes(&list, shadow.span().0, 4);
        list.close();
        list
    };
    let first = write(&source);
    let second = write(&rewrite);
    let third = write(&source);
    let mut slot = None;
    let behind = copyback::behind(host, &[&first], 1, &mut Vec::new(), Some((&lane, &mut slot)));
    assert!(behind.is_none());
    let ticket = slot.expect("exclusive readback must use the COPY queue");
    let first_allocator = ticket.allocator_raw_for_test();
    let writers = || second.readback_writes().unwrap().map(|w| w.shadow.last_readback.load(Relaxed));
    assert_eq!(lane.dependency(writers()), None);
    // SAFETY: all lists, their allocators and both buffers remain live through
    // gpu_finished. Release the producer gate before asserting the observations.
    unsafe {
        let gate: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        gpu_finished(host, &queue, &[Some(first.list.cast().unwrap())]);
        ticket.send(&gate, 1, &lane).unwrap();
        first.publish_readback(ticket.copy_fence_value);
        assert_eq!(shadow.last_readback.load(Relaxed), ticket.copy_fence_value);
        let dependency = lane.dependency(writers());
        let outstanding = rb.in_air.lock().unwrap().len();
        let completed = lane.fence.GetCompletedValue();
        gate.Signal(1).unwrap();
        queue.Wait(&lane.fence, dependency.unwrap_or(1)).unwrap();
        gpu_finished(host, &queue, &[Some(second.list.cast().unwrap())]);
        assert_eq!((dependency, outstanding, completed), (Some(1), 1, 0));
        assert_eq!(lane.dependency(writers()), None);
        let sent_frame = *rb.in_air.lock().unwrap().front().expect("recorded frame");
        first.land_readbacks_for_test();
        assert_eq!(std::slice::from_raw_parts(guest.pointer(), 4), HEADWORD);
        assert_eq!(rb.landed_sent.load(Relaxed), sent_frame + 1);
        // Drop the completed ticket so its COPY allocator/list pair returns to
        // the lane pool, then record and run a second async readback on it.
        drop(ticket);
        let mut reused_slot = None;
        let reused_behind = copyback::behind(host, &[&second], 2, &mut Vec::new(), Some((&lane, &mut reused_slot)));
        assert!(reused_behind.is_none());
        let reused_ticket = reused_slot.expect("recycled readback must use the COPY queue");
        assert_eq!(
            reused_ticket.allocator_raw_for_test(),
            first_allocator,
            "completed COPY allocator/list pair must be reset and reused"
        );
        reused_ticket.send(&gate, 1, &lane).unwrap();
        second.publish_readback(reused_ticket.copy_fence_value);
        assert_eq!(shadow.last_readback.load(Relaxed), reused_ticket.copy_fence_value);
        queue.Wait(&lane.fence, reused_ticket.copy_fence_value).unwrap();
        gpu_finished(host, &queue, &[Some(third.list.cast().unwrap())]);
        second.land_readbacks_for_test();
        assert_eq!(std::slice::from_raw_parts(guest.pointer(), 4), TAILWORD);
        drop(reused_ticket);

        // Exercise `lane.wait_for` on hardware independently of the producer
        // ordering check above: fast path on an already-completed fence, then
        // two gated COPY completions reusing the persistent Win32 wait event.
        lane.wait_for(2);
        let wait_gate: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        for step in 1u64..=2 {
            let copy_val = 2 + step;
            let wait_ticket = crate::direct_stream_ops::ReadbackTicket::record(
                &host.device,
                &lane,
                copy_val,
                |_| {},
            )
            .unwrap();
            wait_ticket.send(&wait_gate, step, &lane).unwrap();
            let signal_gate = wait_gate.clone();
            let signaler = std::thread::spawn(move || {
                signal_gate.Signal(step).unwrap();
            });
            lane.wait_for(copy_val);
            signaler.join().unwrap();
            assert!(lane.fence.GetCompletedValue() >= copy_val);
            drop(wait_ticket);
        }
    }
    assert!(rb.in_air.lock().unwrap().is_empty());
    let fallback = copyback::behind(host, &[&third], 3, &mut Vec::new(), None)
        .expect("synchronous readback stays on the producer queue");
    gpu_finished(host, &queue, &[Some(fallback.list)]);
    let sent_frame = *rb.in_air.lock().unwrap().front().unwrap();
    third.land_readbacks_for_test();
    assert_eq!(rb.landed_sent.load(Relaxed), sent_frame + 1);
    // SAFETY: both landing writes completed while guest still owns the region.
    assert_eq!(unsafe { std::slice::from_raw_parts(guest.pointer(), 4) }, HEADWORD);
    guest.release();
}

fn test_readback(buf: &[u8]) -> Arc<Readback> {
    let rb = Arc::new(Readback {
        start: buf.as_ptr() as usize,
        len: buf.len(),
        #[cfg(feature = "diagnostics")]
        coherent: true,
        alive: Mutex::new(true),
        #[cfg(feature = "diagnostics")]
        copy: Mutex::new(Weak::new()),
        buffers: Mutex::default(),
        in_air: Mutex::default(),
        landed_sent: AtomicU64::new(0),
        sent: AtomicU64::new(0),
        seq: AtomicU64::new(0),
        hash: Mutex::new(Some(*blake3::hash(buf).as_bytes())),
        resend: AtomicBool::new(false),
        #[cfg(feature = "diagnostics")]
        landings: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        reads: [const { AtomicU64::new(0) }; FOUND],
        #[cfg(feature = "diagnostics")]
        cpu_writes: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        verify: Mutex::new(None),
        #[cfg(feature = "diagnostics")]
        verified: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        checked: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        said: AtomicBool::new(false),
    });
    rb
}

#[test]
fn seqlock_detects_cpu_write_and_rejects_mid_check_landing() {
    let mut buf = vec![0x11u8; 4096];
    let rb = test_readback(&buf);

    // Matching contents -> Equal.
    let hash_initial = *blake3::hash(&buf).as_bytes();
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buf).as_bytes())),
        Compared::Equal(hash_initial, 0)
    );

    // While a landing is in progress (odd seq) -> NotJudged.
    rb.begin_land();
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buf).as_bytes())),
        Compared::NotJudged
    );
    buf.fill(0x22);
    let hash_22 = *blake3::hash(&buf).as_bytes();
    rb.finish_land(Some(hash_22));
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buf).as_bytes())),
        Compared::Equal(hash_22, 2)
    );

    // A concurrent landing completing between `sample()` and `rb.hash.lock()`
    // must be reported as NotJudged rather than a false CPU write.
    let mut next_buf = vec![0x33u8; 4096];
    let hash_33 = *blake3::hash(&next_buf).as_bytes();
    let res = rb.compare_seqlocked(|| {
        let sampled = *blake3::hash(&buf).as_bytes();
        rb.begin_land();
        rb.finish_land(Some(hash_33));
        Some(sampled)
    });
    assert_eq!(res, Compared::NotJudged);

    // Genuine CPU write after landing -> Different.
    next_buf[0] ^= 0xFF;
    let hash_cpu = *blake3::hash(&next_buf).as_bytes();
    assert_eq!(
        rb.compare_seqlocked(|| Some(hash_cpu)),
        Compared::Different { now: hash_cpu, seq: 4, had_hash: true }
    );
}

#[test]
fn seqlock_concurrent_land_and_upload_never_produce_false_different() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    const LEN: usize = 256;
    let storage: Arc<Vec<std::sync::atomic::AtomicU8>> =
        Arc::new((0..LEN).map(|_| std::sync::atomic::AtomicU8::new(0)).collect());
    let init = vec![0u8; LEN];
    let rb = test_readback(&init);
    let done = Arc::new(AtomicBool::new(false));
    let equal_count = Arc::new(AtomicUsize::new(0));
    let not_judged_count = Arc::new(AtomicUsize::new(0));
    let false_diff_count = Arc::new(AtomicUsize::new(0));

    let readers: Vec<_> = (0..2)
        .map(|_| {
            let storage = storage.clone();
            let rb = rb.clone();
            let done = done.clone();
            let equal_count = equal_count.clone();
            let not_judged_count = not_judged_count.clone();
            let false_diff_count = false_diff_count.clone();
            std::thread::spawn(move || {
                let mut local = [0u8; LEN];
                while !done.load(Ordering::Acquire) {
                    let outcome = rb.compare_seqlocked(|| {
                        for (dst, src) in local.iter_mut().zip(storage.iter()) {
                            *dst = src.load(Relaxed);
                        }
                        Some(*blake3::hash(&local).as_bytes())
                    });
                    match outcome {
                        Compared::Equal(_, _) => {
                            equal_count.fetch_add(1, Relaxed);
                        }
                        Compared::NotJudged => {
                            not_judged_count.fetch_add(1, Relaxed);
                        }
                        Compared::Different { .. } => {
                            false_diff_count.fetch_add(1, Relaxed);
                        }
                    }
                }
            })
        })
        .collect();

    let mut scratch = [0u8; LEN];
    for step in 1u32..=20_000 {
        let byte = (step & 0xFF) as u8;
        scratch.fill(byte);
        let hash = *blake3::hash(&scratch).as_bytes();
        rb.begin_land();
        for dst in storage.iter() {
            dst.store(byte, Relaxed);
        }
        rb.finish_land(Some(hash));
        if step % 16 == 0 {
            rb.finish_upload(hash);
        }
    }

    // The writer can starve the readers, so an Equal while it runs is not
    // guaranteed. It has stopped with the hash of the bytes it left
    // published, so every compare from here on is uncontested and must be
    // Equal: wait, bounded, for one before stopping the readers.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while equal_count.load(Relaxed) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    done.store(true, Ordering::Release);
    for r in readers {
        r.join().unwrap();
    }

    assert_eq!(
        false_diff_count.load(Relaxed),
        0,
        "concurrent landings/uploads must never cause false CPU-write detections (equal={}, not_judged={})",
        equal_count.load(Relaxed),
        not_judged_count.load(Relaxed)
    );
    assert!(
        equal_count.load(Relaxed) > 0,
        "readers must judge an uncontested compare Equal (not_judged={})",
        not_judged_count.load(Relaxed)
    );
}

/// A landing between an upload's read of title memory and the publishing of
/// its hash: the card copy and the hash must both be the landed bytes, so
/// the next close finds title memory as the layer left it (no CPU write).
#[test]
fn upload_snapshot_with_a_landing_between_read_and_publish() {
    let title = std::cell::RefCell::new(vec![0x11u8; 4096]);
    let rb = test_readback(&title.borrow());
    let hash = |b: &[u8]| *blake3::hash(b).as_bytes();
    let mut landed = false;
    let mut card = vec![0u8; 4096];
    let retried = EVER[UPLOAD_RETRIED].load(Relaxed);
    rb.snapshot_upload(&mut card, |out| {
        out.copy_from_slice(&title.borrow());
        if !std::mem::replace(&mut landed, true) {
            rb.begin_land();
            title.borrow_mut().fill(0x22);
            rb.finish_land(Some(hash(&title.borrow())));
        }
    });
    assert!(landed);
    assert!(card == *title.borrow(), "the card copy got the bytes from before the landing");
    // What `closing` does.
    let close = rb.compare_seqlocked(|| Some(hash(&title.borrow())));
    assert!(matches!(close, Compared::Equal(..)), "a close after it: {close:?}");
    // (Counts are the process's: other tests may add to them.)
    assert!(EVER[UPLOAD_RETRIED].load(Relaxed) > retried);
    assert!(!rb.resend.load(Relaxed));
}

/// A landing at each of the first tries and none after: the try made once
/// they are spent settles, and nothing is left for the next close.
#[test]
fn upload_snapshot_settles_after_its_tries() {
    let title = std::cell::RefCell::new(vec![0u8; 4096]);
    let rb = test_readback(&title.borrow());
    let hash = |b: &[u8]| *blake3::hash(b).as_bytes();
    let exhausted = EVER[UPLOAD_EXHAUSTED].load(Relaxed);
    let mut reads = 0;
    let mut card = vec![0u8; 4096];
    rb.snapshot_upload(&mut card, |out| {
        out.copy_from_slice(&title.borrow());
        reads += 1;
        if reads <= Readback::TRIES {
            rb.begin_land();
            title.borrow_mut()[0] += 1;
            rb.finish_land(Some(hash(&title.borrow())));
        }
    });
    assert_eq!(reads, Readback::TRIES + 1);
    assert!(EVER[UPLOAD_EXHAUSTED].load(Relaxed) > exhausted);
    assert!(card == *title.borrow());
    assert!(!rb.resend.load(Relaxed));
    let close = rb.compare_seqlocked(|| Some(hash(&title.borrow())));
    assert!(matches!(close, Compared::Equal(..)), "{close:?}");
}

/// A landing at every try, the one after them too: the last read goes up,
/// hashed as sent, and the next close is to send the object again.
#[test]
fn upload_snapshot_unsettled_publishes_what_went_up() {
    let title = std::cell::RefCell::new(vec![0u8; 4096]);
    let rb = test_readback(&title.borrow());
    let hash = |b: &[u8]| *blake3::hash(b).as_bytes();
    let unsettled = EVER[UPLOAD_UNSETTLED].load(Relaxed);
    let mut card = vec![0u8; 4096];
    rb.snapshot_upload(&mut card, |out| {
        out.copy_from_slice(&title.borrow());
        rb.begin_land();
        title.borrow_mut()[0] += 1;
        rb.finish_land(Some(hash(&title.borrow())));
    });
    assert!(EVER[UPLOAD_UNSETTLED].load(Relaxed) > unsettled);
    assert_eq!(*rb.hash.lock().unwrap(), Some(hash(&card)));
    assert!(rb.seq.load(Relaxed).is_multiple_of(2));
    assert!(rb.resend.load(Relaxed));
}

/// A landing that never ends while the upload waits: the upload goes up
/// unsettled, and the next close sends again though title memory is as the
/// landing left it; the close after that does not.
#[test]
fn upload_snapshot_under_a_landing_is_sent_again_at_the_next_close() {
    let title = vec![0x11u8; 4096];
    let rb = test_readback(&title);
    let mut began = false;
    let mut card = vec![0u8; 4096];
    rb.snapshot_upload(&mut card, |out| {
        out.copy_from_slice(&title);
        if !std::mem::replace(&mut began, true) {
            rb.begin_land();
        }
    });
    assert!(rb.resend.load(Relaxed));
    rb.finish_land(Some(*blake3::hash(&title).as_bytes()));
    let resent = EVER[UPLOAD_RESENT].load(Relaxed);
    closing(&rb);
    assert!(!rb.resend.load(Relaxed));
    assert!(EVER[UPLOAD_RESENT].load(Relaxed) > resent);
    // (No card copy of it here: nothing goes up, the flag is what is judged.)
    closing(&rb);
    assert!(!rb.resend.load(Relaxed));
}

/// Deterministic multi-threaded race: a GPU readback landing on another
/// thread runs both (a) between the uploader's read and publish (stale
/// pre-landing bytes) and (b) mid-read (torn half-landed bytes). Neither
/// case may overwrite the card copy with stale or torn bytes or leave a
/// stale hash that triggers a false CPU write on the next close.
#[test]
fn upload_snapshot_concurrent_landing_never_overwrites_with_stale_bytes() {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicU8;

    const LEN: usize = 4096;
    const HALF: usize = LEN / 2;
    let hash = |b: &[u8]| *blake3::hash(b).as_bytes();

    // Case 1: landing completes on another thread after the uploader's first
    // read finishes and before it publishes the hash.
    {
        let storage: Arc<Vec<AtomicU8>> = Arc::new((0..LEN).map(|_| AtomicU8::new(0x11)).collect());
        let rb = test_readback(&[0x11u8; LEN]);
        let read_done = Arc::new(Barrier::new(2));
        let land_done = Arc::new(Barrier::new(2));

        let lander = {
            let storage = storage.clone();
            let rb = rb.clone();
            let read_done = read_done.clone();
            let land_done = land_done.clone();
            std::thread::spawn(move || {
                read_done.wait();
                rb.begin_land();
                for byte in storage.iter() {
                    byte.store(0x22, Relaxed);
                }
                rb.finish_land(Some(hash(&[0x22u8; LEN])));
                land_done.wait();
            })
        };

        let mut card = vec![0u8; LEN];
        let mut first_read = true;
        rb.snapshot_upload(&mut card, |out| {
            for (dst, src) in out.iter_mut().zip(storage.iter()) {
                *dst = src.load(Relaxed);
            }
            if std::mem::replace(&mut first_read, false) {
                read_done.wait();
                land_done.wait();
            }
        });
        lander.join().unwrap();

        assert_eq!(card, vec![0x22u8; LEN], "upload must retry and send post-landing bytes");
        assert!(!rb.resend.load(Relaxed));
        let close = rb.compare_seqlocked(|| Some(hash(&[0x22u8; LEN])));
        assert!(matches!(close, Compared::Equal(..)), "close after settled upload: {close:?}");
    }

    // Case 2: landing starts mid-read on another thread, producing a torn
    // half-old / half-new snapshot on the first read.
    {
        let storage: Arc<Vec<AtomicU8>> = Arc::new((0..LEN).map(|_| AtomicU8::new(0x22)).collect());
        let rb = test_readback(&[0x22u8; LEN]);
        let first_half_read = Arc::new(Barrier::new(2));
        let mid_land_written = Arc::new(Barrier::new(2));
        let second_half_read = Arc::new(Barrier::new(2));
        let land_finished = Arc::new(Barrier::new(2));

        let lander = {
            let storage = storage.clone();
            let rb = rb.clone();
            let first_half_read = first_half_read.clone();
            let mid_land_written = mid_land_written.clone();
            let second_half_read = second_half_read.clone();
            let land_finished = land_finished.clone();
            std::thread::spawn(move || {
                first_half_read.wait();
                rb.begin_land();
                for byte in &storage[HALF..] {
                    byte.store(0x33, Relaxed);
                }
                mid_land_written.wait();
                second_half_read.wait();
                for byte in &storage[..HALF] {
                    byte.store(0x33, Relaxed);
                }
                rb.finish_land(Some(hash(&[0x33u8; LEN])));
                land_finished.wait();
            })
        };

        let mut card = vec![0u8; LEN];
        let mut first_read = true;
        rb.snapshot_upload(&mut card, |out| {
            if std::mem::replace(&mut first_read, false) {
                for (dst, src) in out[..HALF].iter_mut().zip(&storage[..HALF]) {
                    *dst = src.load(Relaxed);
                }
                first_half_read.wait();
                mid_land_written.wait();
                for (dst, src) in out[HALF..].iter_mut().zip(&storage[HALF..]) {
                    *dst = src.load(Relaxed);
                }
                second_half_read.wait();
                land_finished.wait();
            } else {
                for (dst, src) in out.iter_mut().zip(storage.iter()) {
                    *dst = src.load(Relaxed);
                }
            }
        });
        lander.join().unwrap();

        assert_eq!(card, vec![0x33u8; LEN], "upload must reject torn mid-landing snapshot");
        assert!(!rb.resend.load(Relaxed));
        let close = rb.compare_seqlocked(|| Some(hash(&[0x33u8; LEN])));
        assert!(matches!(close, Compared::Equal(..)), "close after torn-retry upload: {close:?}");
    }
}

/// Multi-threaded contention stress: continuous GPU landings racing with
/// upload snapshots must never publish a torn buffer as settled, and once
/// the lander stops, an uncontested snapshot and close both settle cleanly.
#[test]
fn upload_snapshot_concurrent_stress_never_settles_torn_bytes() {
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize};

    const LEN: usize = 256;
    let storage: Arc<Vec<AtomicU8>> = Arc::new((0..LEN).map(|_| AtomicU8::new(0)).collect());
    let rb = test_readback(&[0u8; LEN]);
    let done = Arc::new(AtomicBool::new(false));
    let settled = Arc::new(AtomicUsize::new(0));
    let torn = Arc::new(AtomicUsize::new(0));

    let uploader = {
        let storage = storage.clone();
        let rb = rb.clone();
        let done = done.clone();
        let settled = settled.clone();
        let torn = torn.clone();
        std::thread::spawn(move || {
            let mut card = [0u8; LEN];
            loop {
                let at_rest = done.load(Ordering::Acquire);
                rb.snapshot_upload(&mut card, |out| {
                    for (dst, src) in out.iter_mut().zip(storage.iter()) {
                        *dst = src.load(Relaxed);
                    }
                });
                let unsettled = rb.resend.swap(false, Ordering::AcqRel);
                if !unsettled {
                    settled.fetch_add(1, Relaxed);
                    if !card.iter().all(|&b| b == card[0]) {
                        torn.fetch_add(1, Relaxed);
                    }
                }
                if at_rest {
                    assert!(!unsettled, "snapshot at rest must settle");
                    assert!(card.iter().all(|&b| b == card[0]), "snapshot at rest must be untorn");
                    break;
                }
            }
        })
    };

    let mut scratch = [0u8; LEN];
    let final_byte = (5_000u32 & 0xFF) as u8;
    for step in 1u32..=5_000 {
        let byte = (step & 0xFF) as u8;
        scratch.fill(byte);
        let h = *blake3::hash(&scratch).as_bytes();
        rb.begin_land();
        for dst in storage.iter() {
            dst.store(byte, Relaxed);
        }
        rb.finish_land(Some(h));
    }
    done.store(true, Ordering::Release);
    uploader.join().unwrap();

    assert_eq!(torn.load(Relaxed), 0, "settled upload snapshots must never be torn");
    assert!(settled.load(Relaxed) > 0, "uploader must settle at least once");
    let final_hash = *blake3::hash(&[final_byte; LEN]).as_bytes();
    let close = rb.compare_seqlocked(|| Some(final_hash));
    assert!(matches!(close, Compared::Equal(..)), "close at rest must be Equal: {close:?}");
}

mod loom_seqlock {
    use loom::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering, fence};
    use loom::sync::{Arc, Mutex};
    use loom::thread;

    const INITIAL: u8 = 0x11;
    const LANDED_BYTE: u8 = 0x22;

    #[derive(Clone, Copy)]
    struct Orderings {
        begin_land_seq: Ordering,
        begin_land_fence: Option<Ordering>,
        finish_land_seq: Ordering,
        finish_upload_seq: Ordering,
        try_snapshot_load: Ordering,
        try_snapshot_cas_ok: Ordering,
        try_snapshot_cas_err: Ordering,
        compare_load: Ordering,
        compare_fence: Option<Ordering>,
        resend_store: Ordering,
        resend_swap: Ordering,
    }

    impl Orderings {
        const PRODUCTION: Self = Self {
            begin_land_seq: Ordering::AcqRel,
            begin_land_fence: Some(Ordering::Release),
            finish_land_seq: Ordering::Release,
            finish_upload_seq: Ordering::Release,
            try_snapshot_load: Ordering::Acquire,
            try_snapshot_cas_ok: Ordering::AcqRel,
            try_snapshot_cas_err: Ordering::Acquire,
            compare_load: Ordering::Acquire,
            compare_fence: Some(Ordering::Acquire),
            resend_store: Ordering::Release,
            resend_swap: Ordering::AcqRel,
        };
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ModelCompared {
        NotJudged,
        Equal([u8; 2], u64),
        Different([u8; 2], u64),
    }

    /// Minimal two-byte loom model mirroring `Readback`'s seqlock (`seq`, `hash`,
    /// `resend`) and exact production atomic orderings.
    struct ModelReadback {
        title: [AtomicU8; 2],
        seq: AtomicU64,
        hash: Mutex<Option<[u8; 2]>>,
        resend: AtomicBool,
        unsettled: AtomicU64,
        ord: Orderings,
    }

    impl ModelReadback {
        fn new(initial: u8, ord: Orderings) -> Self {
            Self {
                title: [AtomicU8::new(initial), AtomicU8::new(initial)],
                seq: AtomicU64::new(0),
                hash: Mutex::new(Some([initial, initial])),
                resend: AtomicBool::new(false),
                unsettled: AtomicU64::new(0),
                ord,
            }
        }

        fn read_title(&self) -> [u8; 2] {
            [
                self.title[0].load(Ordering::Relaxed),
                self.title[1].load(Ordering::Relaxed),
            ]
        }

        fn begin_land(&self) {
            self.seq.fetch_add(1, self.ord.begin_land_seq);
            if let Some(f) = self.ord.begin_land_fence {
                fence(f);
            }
        }

        fn finish_land(&self, hash: Option<[u8; 2]>) {
            let mut slot = self.hash.lock().unwrap();
            *slot = hash;
            self.seq.fetch_add(1, self.ord.finish_land_seq);
        }

        fn finish_upload(&self, hash: [u8; 2]) {
            let mut slot = self.hash.lock().unwrap();
            *slot = Some(hash);
            self.seq.fetch_add(2, self.ord.finish_upload_seq);
        }

        fn try_snapshot(&self) -> Option<([u8; 2], u64)> {
            let seq = self.seq.load(self.ord.try_snapshot_load);
            if !seq.is_multiple_of(2) {
                return None;
            }
            let out = self.read_title();
            let mut slot = self.hash.lock().unwrap();
            if self
                .seq
                .compare_exchange(
                    seq,
                    seq.wrapping_add(2),
                    self.ord.try_snapshot_cas_ok,
                    self.ord.try_snapshot_cas_err,
                )
                .is_err()
            {
                return None;
            }
            *slot = Some(out);
            Some((out, seq.wrapping_add(2)))
        }

        fn snapshot_upload_unsettled_single(&self) -> u8 {
            self.unsettled.store(1, Ordering::Relaxed);
            self.resend.fetch_or(true, self.ord.resend_store);
            let out = self.title[0].load(Ordering::Relaxed);
            self.finish_upload([out, out]);
            out
        }

        fn compare_seqlocked(&self) -> ModelCompared {
            let seq = self.seq.load(self.ord.compare_load);
            if !seq.is_multiple_of(2) {
                return ModelCompared::NotJudged;
            }
            let now = self.read_title();
            if let Some(f) = self.ord.compare_fence {
                fence(f);
            }
            let slot = self.hash.lock().unwrap();
            if self.seq.load(self.ord.compare_load) != seq {
                return ModelCompared::NotJudged;
            }
            match *slot {
                Some(want) if want == now => ModelCompared::Equal(now, seq),
                _ => ModelCompared::Different(now, seq),
            }
        }

        fn compare_seqlocked_single(&self) -> ModelCompared {
            let seq = self.seq.load(self.ord.compare_load);
            if !seq.is_multiple_of(2) {
                return ModelCompared::NotJudged;
            }
            let now = self.title[0].load(Ordering::Relaxed);
            let now = [now, now];
            if let Some(f) = self.ord.compare_fence {
                fence(f);
            }
            let slot = self.hash.lock().unwrap();
            if self.seq.load(self.ord.compare_load) != seq {
                return ModelCompared::NotJudged;
            }
            match *slot {
                Some(want) if want == now => ModelCompared::Equal(now, seq),
                _ => ModelCompared::Different(now, seq),
            }
        }

        fn closing_single(&self) -> (bool, bool, ModelCompared) {
            let resend = self.resend.swap(false, self.ord.resend_swap);
            let compared = self.compare_seqlocked_single();
            let triggered = resend || matches!(compared, ModelCompared::Different(..));
            (resend, triggered, compared)
        }
    }

    fn run_concurrent_land_vs_try_snapshot(ord: Orderings) {
        loom::model(move || {
            let rb = Arc::new(ModelReadback::new(INITIAL, ord));

            let lander_rb = Arc::clone(&rb);
            let lander = thread::spawn(move || {
                lander_rb.begin_land();
                lander_rb.title[0].store(LANDED_BYTE, Ordering::Relaxed);
                lander_rb.title[1].store(LANDED_BYTE, Ordering::Relaxed);
                lander_rb.finish_land(Some([LANDED_BYTE, LANDED_BYTE]));
            });

            let uploader_rb = Arc::clone(&rb);
            let uploader = thread::spawn(move || uploader_rb.try_snapshot());

            lander.join().unwrap();
            let settled = uploader.join().unwrap();

            let final_seq = rb.seq.load(Ordering::Acquire);
            assert!(
                final_seq.is_multiple_of(2),
                "seq must be even after landing finishes, got {final_seq}"
            );

            if let Some((snap, snap_seq)) = settled {
                assert_eq!(
                    snap[0], snap[1],
                    "settled try_snapshot must never be torn: {snap:?} at seq {snap_seq}"
                );
                match snap_seq {
                    // Snapshot committed before begin_land (seq 0 -> 2, land 2 -> 3 -> 4).
                    2 => assert_eq!(
                        snap,
                        [INITIAL, INITIAL],
                        "pre-land snapshot must see initial bytes"
                    ),
                    // Snapshot committed after finish_land (land 0 -> 1 -> 2, snap 2 -> 4).
                    4 => assert_eq!(
                        snap,
                        [LANDED_BYTE, LANDED_BYTE],
                        "post-land snapshot must never be stale relative to committed land"
                    ),
                    other => panic!("unexpected settled seq {other}"),
                }
                assert_eq!(final_seq, 4);
            } else {
                assert_eq!(final_seq, 2);
            }

            // Regardless of whether try_snapshot settled before, after, or
            // failed, the committed hash at rest must match landed title memory.
            assert_eq!(
                *rb.hash.lock().unwrap(),
                Some([LANDED_BYTE, LANDED_BYTE]),
                "committed hash must never be left stale after concurrent land + try_snapshot"
            );
            assert_eq!(
                rb.compare_seqlocked(),
                ModelCompared::Equal([LANDED_BYTE, LANDED_BYTE], final_seq)
            );
        });
    }

    fn run_unsettled_resend_vs_closing_and_finish_land(ord: Orderings) {
        loom::model(move || {
            // Start inside an active landing (odd seq = 1), the state that
            // causes snapshot_upload to exhaust retries and fall back to the
            // unsettled path.
            let rb = Arc::new(ModelReadback {
                seq: AtomicU64::new(1),
                ..ModelReadback::new(INITIAL, ord)
            });

            let lander_rb = Arc::clone(&rb);
            let lander = thread::spawn(move || {
                lander_rb.title[0].store(LANDED_BYTE, Ordering::Relaxed);
                lander_rb.finish_land(Some([LANDED_BYTE, LANDED_BYTE]));
            });

            let uploader_rb = Arc::clone(&rb);
            let uploader = thread::spawn(move || uploader_rb.snapshot_upload_unsettled_single());

            // Run closing() concurrently on the main thread (3 active threads total).
            let (saw_resend, triggered, _compared) = rb.closing_single();
            let seen_unsettled = if saw_resend {
                Some(rb.unsettled.load(Ordering::Relaxed))
            } else {
                None
            };

            lander.join().unwrap();
            let _uploaded = uploader.join().unwrap();

            if let Some(count) = seen_unsettled {
                assert_eq!(
                    count, 1,
                    "Release/AcqRel on resend must make pre-flag unsettled state visible to closing()"
                );
            }

            let final_seq = rb.seq.load(Ordering::Acquire);
            assert!(
                final_seq.is_multiple_of(2),
                "seq must be even after finish_land + finish_upload, got {final_seq}"
            );
            assert_eq!(final_seq, 4);

            // The resend flag is never lost: either the concurrent closing()
            // consumed `true`, or it remains `true` for the next closing().
            let remaining_resend = rb.resend.load(Ordering::Acquire);
            assert_ne!(
                saw_resend, remaining_resend,
                "resend flag must be consumed exactly once (saw_resend={saw_resend}, remaining={remaining_resend})"
            );

            // A follow-up closing() at rest either sees the updated landed hash
            // (Equal) when resend was already consumed, or observes resend == true
            // / Different and triggers a resend.
            let (followup_resend, followup_triggered, followup_cmp) = rb.closing_single();
            assert!(!rb.resend.load(Ordering::Acquire));
            assert!(
                triggered || followup_triggered,
                "unsettled upload must trigger a resend in either the concurrent or follow-up closing()"
            );
            if !followup_resend {
                // Concurrent closing() already consumed resend and triggered a resend.
                assert!(saw_resend && triggered);
                // At rest, if finish_upload overwrote hash with stale/torn bytes,
                // follow-up closing() also detects Different; if hash is updated,
                // follow-up sees Equal([LANDED_BYTE, LANDED_BYTE]).
                match followup_cmp {
                    ModelCompared::Equal(bytes, seq) => {
                        assert_eq!(bytes, [LANDED_BYTE, LANDED_BYTE]);
                        assert_eq!(seq, final_seq);
                    }
                    ModelCompared::Different(bytes, seq) => {
                        assert_eq!(bytes, [LANDED_BYTE, LANDED_BYTE]);
                        assert_eq!(seq, final_seq);
                    }
                    ModelCompared::NotJudged => {
                        panic!("at-rest compare_seqlocked must not return NotJudged");
                    }
                }
            } else {
                assert!(followup_triggered);
            }
        });
    }

    #[test]
    fn loom_concurrent_land_vs_try_snapshot_never_settles_torn_or_stale() {
        run_concurrent_land_vs_try_snapshot(Orderings::PRODUCTION);
    }

    #[test]
    fn loom_unsettled_resend_vs_closing_and_finish_land_never_loses_resend() {
        run_unsettled_resend_vs_closing_and_finish_land(Orderings::PRODUCTION);
    }

    #[test]
    fn loom_concurrent_land_vs_compare_seqlocked_never_false_different() {
        loom::model(|| {
            let rb = Arc::new(ModelReadback::new(INITIAL, Orderings::PRODUCTION));

            let lander_rb = Arc::clone(&rb);
            let lander = thread::spawn(move || {
                lander_rb.begin_land();
                lander_rb.title[0].store(LANDED_BYTE, Ordering::Relaxed);
                lander_rb.title[1].store(LANDED_BYTE, Ordering::Relaxed);
                lander_rb.finish_land(Some([LANDED_BYTE, LANDED_BYTE]));
            });

            let reader_rb = Arc::clone(&rb);
            let reader = thread::spawn(move || reader_rb.compare_seqlocked());

            lander.join().unwrap();
            let outcome = reader.join().unwrap();

            match outcome {
                ModelCompared::Equal(bytes, _) => {
                    assert_eq!(bytes[0], bytes[1], "Equal snapshot must never be torn");
                }
                ModelCompared::NotJudged => {}
                ModelCompared::Different(bytes, seq) => {
                    panic!(
                        "concurrent land must never cause false Different: bytes={bytes:?}, seq={seq}"
                    );
                }
            }
        });
    }

    /// Negative control: weakening `try_snapshot`'s initial `Acquire` load and
    /// `finish_land`'s `Release` increment to `Relaxed` must be caught by loom.
    #[test]
    #[should_panic]
    fn loom_weakened_try_snapshot_orderings_fail() {
        run_concurrent_land_vs_try_snapshot(Orderings {
            finish_land_seq: Ordering::Relaxed,
            try_snapshot_load: Ordering::Relaxed,
            ..Orderings::PRODUCTION
        });
    }

    /// Negative control: weakening `resend` store/swap from `Release`/`AcqRel`
    /// to `Relaxed` must be caught by loom.
    #[test]
    #[should_panic]
    fn loom_weakened_resend_orderings_fail() {
        run_unsettled_resend_vs_closing_and_finish_land(Orderings {
            resend_store: Ordering::Relaxed,
            resend_swap: Ordering::Relaxed,
            ..Orderings::PRODUCTION
        });
    }
}
