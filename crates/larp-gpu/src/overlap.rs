//! Compute dispatches that may run beside each other on an Intel card
//! (`LARP_DISPATCH_OVERLAP`).
//!
//! By D4ZH's measurement on an Arc B570 (driver 32.0.101.9261, Windows; not
//! repeated here), the direct queue runs `Dispatch` calls one after the other
//! whether or not a barrier stands between them: 1,500 dispatches of 5 groups
//! took 59 us each, as long as with a barrier ahead of each. The same work as
//! an `ExecuteIndirect` of one dispatch each took 1.3 us. The title's render
//! phase 58 records 2,000 to 3,700 small dispatches a frame with about 14
//! barriers among them, and cost 14.6 us a dispatch. That it is the skinning is
//! D4ZH's reading; the phase names of `larp_game::hooks` have none for it until
//! that is checked here.
//!
//! So such a dispatch is recorded as an indirect one, its group counts in the
//! list's scratch memory. Nothing about the order changes by D3D12's rules: an
//! indirect dispatch is compute work like a direct one, every barrier recorded
//! around it stays where it was and covers it, and two dispatches with no
//! barrier between them had no order before either. What changes is that the
//! driver then uses that freedom. A pair the title (or the layer) left without
//! a barrier it needs would show as wrong output (`crate::barriers`'s exposure
//! pair was one), so this is a switch, and `skinning` is the narrow form.
//!
//! The layer's own passes over the inputs of ray-tracing builds (`crate::rt`: one
//! dispatch a geometry, each writing a place of its own) go the same way in
//! every mode, and alone with `layer` ([`OwnPass`]).
//!
//! A dispatch too large for the host, which the layer records in parts with a
//! group base each, stays direct: it is no small one.
//!
//! Only a direct list is recorded so: a compute list's scratch may stand in a
//! state without the indirect-argument one (`HostList::prelude`). A list
//! translated on a thread of the layer's (`LARP_DEFER_LISTS`) has no phase, so
//! `skinning` leaves its dispatches as they are.
//!
//! Unless the adapter is known to be Xe2 (`crate::host::is_intel_battlemage`), `all` is run
//! as `skinning`. The Arc VI
//! fork had both on an A580 (their measurement, not repeated here): `skinning` ran through,
//! `all` cost 5.25 ms a frame and hung the card.
//!
//! Off by default until a run on a B-series card has compared both; then it
//! becomes the default on Intel cards or goes.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12CommandSignature;

use crate::host::{HostList, ScratchCursor};

const NAME: &str = "LARP_DISPATCH_OVERLAP";

/// The title's render phase whose dispatches [`Mode::Skinning`] takes.
const SKINNING: u32 = 58;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    /// The layer's own passes ([`OwnPass`]), none of the title's.
    Layer,
    /// Those, and the dispatches of the phase [`SKINNING`].
    Skinning,
    /// Those, and every direct dispatch of the title's.
    All,
}

/// What `asked` (one of [`asked`]'s words) means on a card that is Intel's or not, and with
/// `battlemage` a positively identified Xe2 adapter. Missing identity must not permit full overlap.
fn mode_for(asked: Option<&str>, intel: bool, battlemage: bool) -> Mode {
    match asked {
        Some("skinning" | "1" | "on" | "true" | "yes") if intel => Mode::Skinning,
        Some("layer") if intel => Mode::Layer,
        Some("all") if intel && battlemage => Mode::All,
        Some("all") if intel => Mode::Skinning,
        _ => Mode::Off,
    }
}

/// The word the switch is set to, read once.
fn asked() -> Option<&'static str> {
    static ASKED: OnceLock<Option<&str>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        larp_core::switch::word(
            NAME,
            &["layer", "skinning", "all", "1", "on", "true", "yes", "0", "off", "false", "no"],
        )
    })
}

/// The mode of this run. Asked first at a dispatch, so after the host device is made.
#[inline]
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_for(asked(), crate::host::is_intel(), crate::host::is_intel_battlemage());
        if asked() == Some("all") && mode == Mode::Skinning {
            tracing::warn!("{NAME}=all is run as skinning without a positively identified Xe2 adapter: all hung an A580");
        }
        if mode != Mode::Off {
            tracing::info!(?mode, "compute dispatches are recorded as indirect ones, so that they may overlap ({NAME})");
        }
        mode
    })
}

/// Whether the title's render phases must be told ([`phase`]). Asked before
/// there is a host device, so by the switch alone.
pub fn wants_phases() -> bool {
    needs_phases(asked())
}

/// Whether some Intel card takes `asked` as [`Mode::Skinning`].
fn needs_phases(asked: Option<&str>) -> bool {
    [false, true].into_iter().any(|battlemage| mode_for(asked, true, battlemage) == Mode::Skinning)
}

thread_local! {
    /// The render phase the title records on this thread ([`phase`]).
    static PHASE: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Says which render phase the title records on this thread from here on, and
/// what was said before, which the hook around the phase puts back.
pub fn phase(id: Option<u32>) -> Option<u32> {
    PHASE.replace(id)
}

/// Whether a dispatch of `groups` recorded in `phase` is to be an indirect
/// one. One of no groups does nothing either way and stays as it is.
fn wanted(mode: Mode, phase: Option<u32>, groups: [u32; 3]) -> bool {
    let named = match mode {
        Mode::Off | Mode::Layer => return false,
        Mode::Skinning => phase == Some(SKINNING),
        Mode::All => true,
    };
    named && !groups.contains(&0)
}

/// One recording thread's counts since the last frame line: the title's dispatches
/// recorded as indirect ones, the layer's own, and those that were wanted so and could
/// not be ([`line`]). Each thread has its own, on a cache line of its own, and only the
/// frame line adds them up. They are in every build, because a tester's log has to show
/// that the switch did something; with it off nothing is counted and no thread has any.
#[repr(align(64))]
struct ThreadCounts([AtomicU64; 3]);

impl Drop for ThreadCounts {
    fn drop(&mut self) {
        for (total, count) in GLOBAL_TOTALS.iter().zip(self.0.iter()) {
            total.fetch_add(count.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        }
    }
}

/// The counts of threads that have ended.
static GLOBAL_TOTALS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

static COUNTS: OnceLock<Mutex<Vec<Weak<ThreadCounts>>>> = OnceLock::new();

thread_local! {
    static LOCAL_COUNTS: Arc<ThreadCounts> = {
        let counts = Arc::new(ThreadCounts([const { AtomicU64::new(0) }; 3]));
        COUNTS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&counts));
        counts
    };
}
const TITLE: usize = 0;
const OWN: usize = 1;
const PLAIN: usize = 2;

#[inline]
fn count(index: usize) {
    LOCAL_COUNTS.with(|counts| {
        counts.0[index].fetch_add(1, Ordering::Relaxed);
    });
}

fn take_counts() -> [u64; 3] {
    let mut totals = [0; 3];
    for (total, global) in totals.iter_mut().zip(GLOBAL_TOTALS.iter()) {
        *total = global.swap(0, Ordering::Relaxed);
    }
    let mut registry = COUNTS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    registry.retain(|weak| {
        let Some(counts) = weak.upgrade() else {
            return false;
        };
        for (total, count) in totals.iter_mut().zip(counts.0.iter()) {
            *total += count.swap(0, Ordering::Relaxed);
        }
        true
    });
    totals
}

/// Logs what was recorded so per frame, alongside the frame-rate line.
pub(crate) fn line(frames: f64) {
    if mode() == Mode::Off {
        return;
    }
    let [title, own, plain] = take_counts().map(|count| count as f64 / frames);
    tracing::info!(
        "compute dispatches per frame ({NAME}={:?}): {title:.1} of the title's and {own:.1} of the layer's recorded as indirect ones, {plain:.1} left plain for want of scratch memory, a signature or a direct list",
        mode()
    );
}

/// Records a dispatch of `groups` into `list`, an open list with everything
/// set: as an indirect one where this module is to, else as it is.
#[inline]
pub(crate) fn dispatch(list: &HostList, cursor: &mut ScratchCursor, groups: [u32; 3]) {
    let mode = mode();
    if matches!(mode, Mode::Off | Mode::Layer) {
        let [x, y, z] = groups;
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        return;
    }
    let phase = if mode == Mode::Skinning { PHASE.get() } else { None };
    if wanted(mode, phase, groups) {
        let done = indirect(list, cursor, crate::draw::split_signature().as_ref(), groups);
        count(if done { TITLE } else { PLAIN });
        if done {
            return;
        }
    }
    let [x, y, z] = groups;
    // SAFETY: an open list with everything set.
    unsafe { list.list.Dispatch(x, y, z) }
}

/// A run of the layer's own dispatches that no barrier stands between and that
/// each write a place none of the others reads or writes.
pub(crate) struct OwnPass<'a> {
    list: &'a HostList,
    cursor: ScratchCursor,
    /// None where the run's dispatches stay direct.
    signature: Option<ID3D12CommandSignature>,
}

impl<'a> OwnPass<'a> {
    /// `apart`: whether the dispatches are as the type says; asked only where
    /// they would be recorded as indirect ones.
    pub(crate) fn new(list: &'a HostList, apart: impl FnOnce() -> bool) -> Self {
        let signature = (mode() != Mode::Off && apart()).then(crate::draw::split_signature).flatten();
        Self::with(list, signature)
    }

    fn with(list: &'a HostList, signature: Option<ID3D12CommandSignature>) -> Self {
        Self { list, cursor: ScratchCursor::default(), signature }
    }

    /// Records a dispatch of `x` groups; the list has everything set.
    pub(crate) fn dispatch(&mut self, x: u32) {
        if self.signature.is_some() && x != 0 {
            let done = indirect(self.list, &mut self.cursor, self.signature.as_ref(), [x, 1, 1]);
            count(if done { OWN } else { PLAIN });
            if done {
                return;
            }
        }
        // SAFETY: an open list with everything set.
        unsafe { self.list.list.Dispatch(x, 1, 1) }
    }
}

impl Drop for OwnPass<'_> {
    /// Gives the rest of the scratch chunk back to the list.
    fn drop(&mut self) {
        self.cursor.flush(self.list);
    }
}

/// Records a dispatch of `groups` as an `ExecuteIndirect` of one record in the
/// list's scratch. False, with nothing recorded, where it cannot be.
fn indirect(
    list: &HostList,
    cursor: &mut ScratchCursor,
    signature: Option<&ID3D12CommandSignature>,
    groups: [u32; 3],
) -> bool {
    if !list.is_direct {
        return false;
    }
    let Some(signature) = signature else { return false };
    let Some((buffer, at, record)) = cursor.words(list, groups.len()) else { return false };
    // SAFETY: `record` is three words of the list's scratch, this recording's
    // alone and dword aligned, as an indirect argument must be; the scratch
    // lives until the list is reset. On a direct list a scratch buffer is an
    // upload heap's, a GPU upload heap's in the common state (promoted at the
    // read) or in the generic read state behind the prelude: each may be read
    // as an argument. The signature is of one dispatch without root arguments,
    // so what the bind set stays in force.
    unsafe {
        record.cast::<[u32; 3]>().write(groups);
        list.list.ExecuteIndirect(signature, 1, &*buffer, at, None, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_intel_card_that_is_asked_records_them_so() {
        for battlemage in [false, true] {
            for word in [None, Some("0"), Some("off"), Some("false"), Some("no")] {
                assert_eq!(mode_for(word, true, battlemage), Mode::Off);
            }
            for word in ["skinning", "1", "on", "true", "yes"] {
                assert_eq!(mode_for(Some(word), true, battlemage), Mode::Skinning);
            }
            assert_eq!(mode_for(Some("layer"), true, battlemage), Mode::Layer);
        }
        for word in [None, Some("layer"), Some("skinning"), Some("1"), Some("all")] {
            assert_eq!(mode_for(word, false, false), Mode::Off);
        }
    }

    /// An A-series card or unknown generation takes the skinning alone of `all`, so the title's phases must be told:
    /// they are asked for before there is a card.
    #[test]
    fn all_requires_known_xe2_and_otherwise_knows_its_phase() {
        assert_eq!(mode_for(Some("all"), true, false), Mode::Skinning); // A-series or unknown generation
        assert_eq!(mode_for(Some("all"), true, true), Mode::All);
        for (word, needed) in
            [(None, false), (Some("0"), false), (Some("layer"), false), (Some("skinning"), true), (Some("all"), true)]
        {
            assert_eq!(needs_phases(word), needed, "{word:?}");
        }
    }

    #[test]
    fn skinning_takes_its_phase_alone_and_no_empty_dispatch() {
        assert!(wanted(Mode::Skinning, Some(SKINNING), [5, 1, 1]));
        for phase in [None, Some(5), Some(57), Some(59)] {
            assert!(!wanted(Mode::Skinning, phase, [5, 1, 1]));
            assert!(wanted(Mode::All, phase, [5, 1, 1]));
            assert!(!wanted(Mode::Off, phase, [5, 1, 1]));
        }
        assert!(!wanted(Mode::Layer, Some(SKINNING), [5, 1, 1]));
        for groups in [[0, 1, 1], [1, 0, 1], [1, 1, 0]] {
            assert!(!wanted(Mode::All, Some(SKINNING), groups));
        }
    }

    #[test]
    fn a_phase_is_put_back_and_is_the_threads_own() {
        assert_eq!(phase(Some(SKINNING)), None);
        assert_eq!(phase(Some(1)), Some(SKINNING));
        assert_eq!(std::thread::spawn(|| phase(None)).join().unwrap(), None);
        assert_eq!(phase(None), Some(1));
    }

    use crate::host::pix_test_support::MockListPixOp;
    use crate::host::scratch_cursor_tests::fixture;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    /// A COM object to pass on as a signature, never used as one.
    fn no_signature() -> ID3D12CommandSignature {
        // SAFETY: both are one owned interface pointer; the mock list only gets
        // the pointer, and the release goes through IUnknown's slot.
        unsafe { std::mem::transmute(crate::resource::copyback_tests::resource_interface()) }
    }

    #[test]
    fn each_dispatch_is_one_command_with_a_record_of_its_own() {
        let f = fixture();
        let signature = no_signature();
        let mut cursor = ScratchCursor::default();
        assert!(indirect(&f.0, &mut cursor, Some(&signature), [5, 1, 1]));
        assert!(indirect(&f.0, &mut cursor, Some(&signature), [7, 2, 3]));
        assert_eq!(f.1[..6], [5, 1, 1, 7, 2, 3]);
        let buffer = f.first_buffer();
        assert_eq!(
            *f.2.ops.lock().unwrap(),
            [
                MockListPixOp::ExecuteIndirect(1, buffer, 0, false),
                MockListPixOp::ExecuteIndirect(1, buffer, 12, false),
            ]
        );
        f.2.assert_no_failures();
    }

    #[test]
    fn what_cannot_be_indirect_records_nothing_and_a_plain_dispatch_follows() {
        let mut f = fixture();
        let signature = no_signature();
        let mut cursor = ScratchCursor::default();
        assert!(!indirect(&f.0, &mut cursor, None, [5, 1, 1]));
        f.0.is_direct = false;
        assert!(!indirect(&f.0, &mut cursor, Some(&signature), [5, 1, 1]));
        assert!(f.2.ops.lock().unwrap().is_empty());
        // (The switch is off here, as in every test process.)
        dispatch(&f.0, &mut cursor, [5, 4, 3]);
        assert_eq!(*f.2.ops.lock().unwrap(), [MockListPixOp::Dispatch([5, 4, 3])]);
        f.2.assert_no_failures();
    }

    #[test]
    fn a_pass_of_the_layers_gives_the_scratch_back_and_stays_direct_without_a_signature() {
        let _guard = COUNTER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let f = fixture();
        {
            let mut pass = OwnPass::with(&f.0, Some(no_signature()));
            pass.dispatch(9);
            pass.dispatch(4);
            pass.dispatch(0);
        }
        assert_eq!(f.1[..6], [9, 1, 1, 4, 1, 1]);
        // (The next bytes asked for are in the same chunk, behind the two records.)
        assert_eq!(f.0.scratch(1).unwrap().0, 0x1100);
        OwnPass::with(&f.0, None).dispatch(3);
        let buffer = f.first_buffer();
        assert_eq!(
            *f.2.ops.lock().unwrap(),
            [
                MockListPixOp::ExecuteIndirect(1, buffer, 0, false),
                MockListPixOp::ExecuteIndirect(1, buffer, 12, false),
                MockListPixOp::Dispatch([0, 1, 1]),
                MockListPixOp::Dispatch([3, 1, 1]),
            ]
        );
        f.2.assert_no_failures();
    }

    /// On the software adapter: a chain of indirect dispatches, each with its
    /// own root constant and group count and a UAV barrier behind it, writes
    /// what direct ones would: each reads what the one before it wrote.
    #[test]
    fn a_chain_with_barriers_writes_what_direct_dispatches_write() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::s;
        const SOURCE: &str = r#"
cbuffer C : register(b0) { uint step; };
RWStructuredBuffer<uint> words : register(u0);
[RootSignature("RootConstants(num32BitConstants=1, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    // (Both sides of a choice are read: the first step reads its own row.)
    uint before = words[(max(step, 1) - 1) * 4];
    words[step * 4 + id.x] = (step == 0 ? 1 : before) + 1;
}
"#;
        const STEPS: u32 = 40;
        const BYTES: u64 = 4096;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain factory, adapter and device creation; the out pointer is ours.
        let made = unsafe {
            CreateDXGIFactory1::<IDXGIFactory4>()
                .and_then(|f| f.EnumWarpAdapter::<IDXGIAdapter>())
                .and_then(|a| D3D12CreateDevice(&a, D3D_FEATURE_LEVEL_12_0, &mut device))
        };
        let (Ok(()), Some(device)) = (made, device) else {
            eprintln!("no software adapter: not run");
            return;
        };
        let buffer = |kind, page, pool, flags, state| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: kind,
                CPUPageProperty: page,
                MemoryPoolPreference: pool,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: BYTES,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            let mut data = std::ptr::null_mut();
            // SAFETY: a live device, descriptions and out pointers of ours; both
            // heaps may be mapped, and a new buffer's bytes are all writable.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
                    .expect("buffer");
                let made = made.expect("buffer");
                made.Map(0, None, Some(&mut data)).expect("map");
                std::ptr::write_bytes(data.cast::<u8>(), 0, BYTES as usize);
                (made, data.cast())
            }
        };
        let (scratch, scratch_data) = buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            D3D12_MEMORY_POOL_UNKNOWN,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let shared = || buffer(
            D3D12_HEAP_TYPE_CUSTOM,
            D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            D3D12_MEMORY_POOL_L0,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );
        // The direct chain's rows, the control, and the indirect one's.
        let outs = [shared(), shared()];

        let mut f = fixture();
        // SAFETY: live objects throughout; the list is closed before it is
        // sent, and nothing is released or read before the fence says it ran.
        unsafe {
            let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
            D3DCompile(
                SOURCE.as_ptr().cast(),
                SOURCE.len(),
                s!("overlap_test"),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
            .expect("shader");
            let code = code.expect("shader");
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).expect("root signature");
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            };
            desc.pRootSignature = std::mem::transmute_copy(&root);
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&desc).expect("pipeline");
            let argument = [D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                ..Default::default()
            }];
            let mut signature: Option<ID3D12CommandSignature> = None;
            device
                .CreateCommandSignature(
                    &D3D12_COMMAND_SIGNATURE_DESC {
                        ByteStride: crate::indirect::PART_BYTES as u32,
                        NumArgumentDescs: 1,
                        pArgumentDescs: argument.as_ptr(),
                        NodeMask: 0,
                    },
                    None,
                    &mut signature,
                )
                .expect("command signature");
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
                .expect("queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("list");
            f.scratch_in(scratch.clone(), scratch_data.cast(), scratch.GetGPUVirtualAddress(), BYTES);
            f.0.list = list.clone();

            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut cursor = ScratchCursor::default();
            for (chain, (out, _)) in outs.iter().enumerate() {
                list.SetComputeRootUnorderedAccessView(1, out.GetGPUVirtualAddress());
                for step in 0..STEPS {
                    list.SetComputeRoot32BitConstant(0, step, 0);
                    let groups = [step % 4 + 1, 1, 1];
                    if chain == 0 {
                        list.Dispatch(groups[0], groups[1], groups[2]);
                    } else {
                        assert!(indirect(&f.0, &mut cursor, signature.as_ref(), groups));
                    }
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        ..Default::default()
                    }]);
                }
            }
            list.Close().expect("close");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            queue.Signal(&fence, 1).expect("signal");
            let event = CreateEventW(None, false, false, None).expect("event");
            fence.SetEventOnCompletion(1, event).expect("wait");
            assert_eq!(WaitForSingleObject(event, 60_000), WAIT_OBJECT_0, "the list did not finish");
            let _ = CloseHandle(event);
            device.GetDeviceRemovedReason().expect("the device was removed");

            for (chain, (_, words)) in ["direct", "indirect"].into_iter().zip(&outs) {
                for step in 0..STEPS {
                    let row = std::slice::from_raw_parts(words.add(step as usize * 4), 4);
                    let expected: [u32; 4] = std::array::from_fn(|x| if x as u32 <= step % 4 { step + 2 } else { 0 });
                    assert_eq!(row, expected, "{chain} dispatch {step}");
                }
            }
        }
    }

    /// The counts are the process's: held by every test that counts or reads them.
    static COUNTER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_counts_of_a_thread_that_ended_are_not_lost() {
        let _guard = COUNTER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_counts();
        count(TITLE);
        std::thread::spawn(|| {
            count(OWN);
            count(PLAIN);
        })
        .join()
        .unwrap();
        assert_eq!(take_counts(), [1, 1, 1]);
    }
}
