//! Dedicated COPY-queue offload for tracked exclusive buffer-only readbacks
//! and optional compute-dispatch buffer copies on direct command lists.
use crate::{
    barriers,
    host::{self, Host, HostList},
    shadow::Shadow,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::CreateEventW;

const MAX_POOLED_COPIES: usize = 32;

/// Reusable COPY command allocator and command list pair.
/// Fields drop in declaration order so the command list releases before its allocator.
struct CopyPair {
    cmd_list: ID3D12CommandList,
    list: ID3D12GraphicsCommandList,
    allocator: ID3D12CommandAllocator,
}

struct PooledCopy<T> {
    retired_fence: u64,
    pair: T,
}

/// Bounded pool of retired COPY allocator/list pairs ordered by ascending
/// `retired_fence` so out-of-order lease drops never block reuse of an earlier
/// completed entry.
struct CopyPool<T> {
    entries: Mutex<VecDeque<PooledCopy<T>>>,
}

impl<T> Default for CopyPool<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
        }
    }
}

impl<T> CopyPool<T> {
    fn take(&self, completed: u64) -> Option<T> {
        // D3D12 reports u64::MAX on device removal; never recycle then.
        if completed == u64::MAX {
            return None;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.front().is_some_and(|e| e.retired_fence <= completed) {
            entries.pop_front().map(|e| e.pair)
        } else {
            None
        }
    }

    fn recycle(&self, retired_fence: u64, pair: T) {
        let rejected = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if entries.len() >= MAX_POOLED_COPIES {
                Some(pair)
            } else {
                // Keep entries sorted by ascending `retired_fence`; monotonic
                // drops hit the tail on the first check.
                let pos = entries
                    .iter()
                    .rposition(|e| e.retired_fence <= retired_fence)
                    .map_or(0, |i| i + 1);
                entries.insert(pos, PooledCopy { retired_fence, pair });
                None
            }
        };
        // Drop surplus COM objects strictly outside the pool lock.
        drop(rejected);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Shared ownership of a leased COPY allocator/list pair held by
/// [`ReadbackTicket`] until the flight lands. Returns the pair to [`CopyPool`]
/// only when the last `Arc<CopyLease>` drops after a successful submission.
struct CopyLease<T> {
    pool: Arc<CopyPool<T>>,
    pair: Option<T>,
    /// `u64::MAX` until `send_readback` succeeds; unsent or failed recordings
    /// are dropped rather than recycled.
    retired_fence: AtomicU64,
}

impl<T> CopyLease<T> {
    fn new(pool: Arc<CopyPool<T>>, pair: T) -> Self {
        Self {
            pool,
            pair: Some(pair),
            retired_fence: AtomicU64::new(u64::MAX),
        }
    }

    fn pair_ref(&self) -> &T {
        self.pair.as_ref().expect("lease pair live until Drop")
    }

    fn mark_sent(&self, fence_value: u64) {
        if fence_value != u64::MAX {
            // Release: pairs with the Acquire load in `Drop` when the last
            // `Arc<CopyLease>` returns the pair to `pool`.
            self.retired_fence.store(fence_value, Ordering::Release);
        }
    }
}

impl<T> Drop for CopyLease<T> {
    fn drop(&mut self) {
        // Acquire: pairs with the Release store in `mark_sent`.
        let retired_fence = self.retired_fence.load(Ordering::Acquire);
        if retired_fence != u64::MAX
            && let Some(pair) = self.pair.take()
        {
            self.pool.recycle(retired_fence, pair);
        }
    }
}

const WAIT_SPIN_ITERS: u32 = 32;

/// Owned auto-reset Win32 event `HANDLE` reused across readback landings.
struct WaitEvent(HANDLE);

// SAFETY: Win32 event handles are process-wide kernel objects valid across
// threads; exclusive ownership per wait is enforced by `PersistentEvent`.
unsafe impl Send for WaitEvent {}

impl WaitEvent {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: creates a private, unnamed, auto-reset, non-signaled event.
        unsafe { CreateEventW(None, false, false, None).map(Self) }
    }

    fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WaitEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is owned solely by
        // this `WaitEvent`.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Keeps one persistent auto-reset event available for `relay_worker` without
/// holding a lock across `SetEventOnCompletion` or `wait_card`. Concurrent
/// callers allocate a temporary fallback event instead of sharing a handle.
struct PersistentEvent {
    slot: Mutex<Option<WaitEvent>>,
}

impl PersistentEvent {
    fn new() -> windows::core::Result<Self> {
        Ok(Self {
            slot: Mutex::new(Some(WaitEvent::new()?)),
        })
    }

    fn acquire(&self) -> windows::core::Result<WaitEvent> {
        if let Some(ev) = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Ok(ev);
        }
        WaitEvent::new()
    }

    fn release(&self, ev: WaitEvent) {
        let surplus = {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(ev);
                None
            } else {
                Some(ev)
            }
        };
        // Close any surplus fallback event strictly outside the mutex.
        drop(surplus);
    }
}

fn wait_for_with(
    value: u64,
    spin_iters: u32,
    mut completed: impl FnMut() -> u64,
    wait_kernel: impl FnOnce(),
) -> bool {
    let done = |v: u64| v >= value || v == u64::MAX;
    if done(completed()) {
        return true;
    }
    for _ in 0..spin_iters {
        std::hint::spin_loop();
        if done(completed()) {
            return true;
        }
    }
    wait_kernel();
    false
}

/// Dedicated timeline so unrelated uploads do not inherit a readback wait.
pub(crate) struct AsyncReadbackCopy {
    copy_queue: ID3D12CommandQueue,
    pub(crate) fence: ID3D12Fence,
    wait_event: PersistentEvent,
    pool: Arc<CopyPool<CopyPair>>,
}

impl AsyncReadbackCopy {
    pub(crate) fn new(device: &ID3D12Device) -> Option<Self> {
        if !larp_core::switch::on("LARP_ASYNC_READBACK_COPY") {
            return None;
        }
        Self::create(device)
            .inspect_err(|e| {
                tracing::warn!(
                    error = %e,
                    "readback: using producer lists after COPY lane creation failed (said once)"
                )
            })
            .ok()
    }

    pub(crate) fn create(device: &ID3D12Device) -> windows::core::Result<Self> {
        let wait_event = PersistentEvent::new()?;
        // SAFETY: a live host device owns the queue and its timeline.
        unsafe {
            let copy_queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self {
                copy_queue,
                fence,
                wait_event,
                pool: Arc::new(CopyPool::default()),
            })
        }
    }

    /// Waits for the COPY timeline to reach `value` (or report device removal
    /// `u64::MAX`). Spin-polls briefly before falling back to the persistent
    /// auto-reset event so `relay_land` avoids per-landing `CreateEventW`/
    /// `CloseHandle` churn and unnecessary kernel waits.
    pub(crate) fn wait_for(&self, value: u64) {
        wait_for_with(
            value,
            WAIT_SPIN_ITERS,
            // SAFETY: a plain query of the host-owned COPY timeline.
            || unsafe { self.fence.GetCompletedValue() },
            || {
                let event = self.wait_event.acquire().unwrap_or_else(|e| {
                    host::fail(format_args!("readback: event creation failed ({e})"))
                });
                // SAFETY: `self.fence` lives on `Host` and `event` is exclusively
                // leased by this waiter until `wait_card` consumes the signal.
                if let Err(e) = unsafe { self.fence.SetEventOnCompletion(value, event.handle()) } {
                    host::fail(format_args!("readback: fence registration failed ({e})"));
                }
                host::wait_card(event.handle(), "readback copies");
                self.wait_event.release(event);
            },
        );
    }

    pub(crate) fn dependency(&self, writers: impl Iterator<Item = u64>) -> Option<u64> {
        let target = writers.max()?;
        if target == 0 {
            return None;
        }
        // SAFETY: a plain query of the host-owned timeline.
        pending(target, unsafe { self.fence.GetCompletedValue() })
    }

    fn acquire_pair(&self, device: &ID3D12Device) -> windows::core::Result<CopyPair> {
        use windows::core::Interface;
        // SAFETY: a plain query of the host-owned COPY timeline.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if let Some(pair) = self.pool.take(completed) {
            // SAFETY: `pair` was retired at `retired_fence <= completed` on
            // `self.fence`, and its previous `CopyLease` dropped completely
            // before returning it to the pool, so no GPU or CPU user holds it.
            let reset = unsafe {
                pair.allocator
                    .Reset()
                    .and_then(|()| pair.list.Reset(&pair.allocator, None::<&ID3D12PipelineState>))
            };
            if reset.is_ok() {
                return Ok(pair);
            }
            // Drop failed pair off-lock and fall back to fresh creation.
            drop(pair);
        }
        // SAFETY: a live host device creates a fresh COPY allocator and open list.
        unsafe {
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COPY,
                &allocator,
                None::<&ID3D12PipelineState>,
            )?;
            let cmd_list: ID3D12CommandList = list.cast()?;
            Ok(CopyPair {
                cmd_list,
                list,
                allocator,
            })
        }
    }
}

fn pending(target: u64, completed: u64) -> Option<u64> {
    (target > completed).then_some(target)
}

/// Owned by Sent then Flight, including the allocator until the COPY signal lands.
pub(crate) struct ReadbackTicket {
    lease: Arc<CopyLease<CopyPair>>,
    pub(crate) copy_fence_value: u64,
}

impl ReadbackTicket {
    pub(crate) fn record(
        device: &ID3D12Device,
        lane: &AsyncReadbackCopy,
        copy_fence_value: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> windows::core::Result<Self> {
        let pair = lane.acquire_pair(device)?;
        record(&pair.list);
        // SAFETY: `pair.list` was freshly opened or reset above and is exclusive
        // to this recording; a close failure drops `pair` without pooling it.
        unsafe { pair.list.Close()? };
        Ok(Self {
            lease: Arc::new(CopyLease::new(Arc::clone(&lane.pool), pair)),
            copy_fence_value,
        })
    }

    #[cfg(test)]
    pub(crate) fn allocator_raw_for_test(&self) -> usize {
        use windows::core::Interface;
        self.lease.pair_ref().allocator.as_raw() as usize
    }

    pub(crate) fn send(
        &self,
        producer: &ID3D12Fence,
        value: u64,
        lane: &AsyncReadbackCopy,
    ) -> windows::core::Result<()> {
        let result = send_readback(
            &lane.copy_queue,
            &lane.fence,
            &self.lease.pair_ref().cmd_list,
            self.copy_fence_value,
            producer,
            value,
        );
        if result.is_ok() {
            self.lease.mark_sent(self.copy_fence_value);
        }
        result
    }
}

fn send_readback(
    copy_queue: &ID3D12CommandQueue,
    copy_fence: &ID3D12Fence,
    list: &ID3D12CommandList,
    copy_fence_value: u64,
    producer: &ID3D12Fence,
    value: u64,
) -> windows::core::Result<()> {
    // SAFETY: separate ExecuteCommandLists scopes and the producer wait ensure
    // buffer decay (legacy COMMON) or barrier-free first access (enhanced).
    // No texture layouts or UAV barriers on COPY. Flight retains the allocator
    // and list until the COPY signal lands.
    unsafe {
        copy_queue.Wait(producer, value)?;
        copy_queue.ExecuteCommandLists(&[Some(list.clone())]);
        copy_queue.Signal(copy_fence, copy_fence_value)
    }
}

pub(crate) const COPY: &str = r"
cbuffer Size : register(b0) { uint words; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < words) dst.Store(id.x * 4, src.Load(id.x * 4));
}
";

/// Process-wide compute pipeline used by `LARP_COMPUTE_COPY_DIRECT` to copy
/// disjoint, 16-byte aligned default-heap buffers on a direct list.
pub(crate) struct ComputeCopyEngine {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn dispatch_words(src: u64, dst: u64, bytes: u64, writable: bool) -> Option<u32> {
    // Root raw views start on 16 bytes. The last group masks unused lanes.
    (writable
        && src != 0
        && dst != 0
        && (src | dst) & 15 == 0
        && (4..=256 * 1024).contains(&bytes)
        && bytes.is_multiple_of(4))
    .then_some((bytes / 4) as u32)
}

impl ComputeCopyEngine {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let root = host::root_signature_from_params(
            device,
            &[
                host::root_param_constants(0, 1),
                host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            ],
        )?;
        let pso = crate::indirect::compile_pipeline(device, &root, COPY)?;
        Ok(Self { root, pso })
    }

    /// Record a direct-list compute copy when both buffers are disjoint,
    /// non-aliased default-heap allocations with 16-byte aligned raw views,
    /// whole 32-bit words up to 256 KiB, and a UAV-writable destination.
    /// Returns `false` when the copy must fall back to `CopyBufferRegion`.
    pub(crate) fn record(
        list: &HostList,
        host: &Host,
        (src, from): (&Shadow, u64),
        (dst, to): (&Shadow, u64),
        bytes: u64,
    ) -> bool {
        let Some((a, b)) = crate::list::buffer_side(src, from, bytes)
            .zip(crate::list::buffer_side(dst, to, bytes))
        else {
            return false;
        };
        if a.meets(&b) || src.uploaded() || dst.uploaded() {
            return false;
        }
        let (s, d) = (src.gpu(from), dst.gpu(to));
        let Some(words) = dispatch_words(
            s,
            d,
            bytes,
            dst.host_shape()
                .1
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
        ) else {
            return false;
        };
        if !barriers::compute_allowed(src, dst) {
            return false;
        }
        static ENGINE: OnceLock<Option<ComputeCopyEngine>> = OnceLock::new();
        let Some(engine) = ENGINE.get_or_init(|| {
            Self::new(&host.device)
                .inspect_err(|e| {
                    tracing::warn!(
                        error = %e,
                        "compute copy: using buffer copies after pipeline failure (said once)"
                    )
                })
                .ok()
        }) else {
            return false;
        };
        barriers::compute_edge(list, src, dst, false);
        list.leave_mesh();
        // SAFETY: copy_owned checked the spans, compute_edge retained both buffers,
        // and the process owns the pipeline. No lane accesses beyond words.
        unsafe {
            list.list.SetComputeRootSignature(&engine.root);
            list.list.SetPipelineState(&engine.pso);
            list.list.SetComputeRoot32BitConstant(0, words, 0);
            list.list.SetComputeRootShaderResourceView(1, s);
            list.list.SetComputeRootUnorderedAccessView(2, d);
            list.list.Dispatch(words.div_ceil(64), 1, 1);
        }
        list.internal_pass_bound();
        crate::barriers::mark_dirty(list, crate::barriers::DIRTY_ALL);
        barriers::compute_edge(list, src, dst, true);
        true
    }
}

#[cfg(test)]
#[path = "direct_stream_ops_bench.rs"]
mod bench;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outstanding_readers_delay_rewrites() {
        assert_eq!(pending(0, 0), None);
        assert_eq!(pending(12, 11), Some(12));
        assert_eq!(pending(12, 12), None);
        assert_eq!(pending(12, 13), None);
    }

    #[test]
    fn copy_pool_gates_reuse_on_fence_completion_and_device_removal() {
        let pool = Arc::new(CopyPool::<u32>::default());
        let lease = Arc::new(CopyLease::new(Arc::clone(&pool), 101));
        lease.mark_sent(7);
        drop(lease);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.take(0), None);
        assert_eq!(pool.take(6), None);
        // Device-removed sentinel must never recycle entries.
        assert_eq!(pool.take(u64::MAX), None);
        assert_eq!(pool.len(), 1);
        // Completed fence unlocks reuse.
        assert_eq!(pool.take(7), Some(101));
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn copy_pool_unsent_or_failed_lease_is_dropped_not_recycled() {
        let pool = Arc::new(CopyPool::<u32>::default());
        let unsent = Arc::new(CopyLease::new(Arc::clone(&pool), 201));
        drop(unsent);
        assert_eq!(pool.len(), 0);

        // Explicit u64::MAX fence sentinel is ignored too.
        let sentinel = Arc::new(CopyLease::new(Arc::clone(&pool), 202));
        sentinel.mark_sent(u64::MAX);
        drop(sentinel);
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn copy_pool_shared_lease_recycles_only_after_last_owner_drops() {
        let pool = Arc::new(CopyPool::<u32>::default());
        let ticket_lease = Arc::new(CopyLease::new(Arc::clone(&pool), 301));
        let second_lease = Arc::clone(&ticket_lease);

        // Second owner marks fence and drops its clone; Flight still holds ticket_lease.
        second_lease.mark_sent(15);
        drop(second_lease);
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.take(15), None);

        // Flight finishes and drops ticket_lease -> pair returns to pool.
        drop(ticket_lease);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.take(15), Some(301));
    }

    #[test]
    fn copy_pool_out_of_order_drops_do_not_block_earlier_completed_entries() {
        let pool = Arc::new(CopyPool::<u32>::default());
        let later = Arc::new(CopyLease::new(Arc::clone(&pool), 402));
        let earlier = Arc::new(CopyLease::new(Arc::clone(&pool), 401));
        later.mark_sent(20);
        earlier.mark_sent(10);
        // Drop higher fence first, then lower fence.
        drop(later);
        drop(earlier);
        assert_eq!(pool.len(), 2);
        // At fence 10, the earlier entry must be reusable even though fence 20 dropped first.
        assert_eq!(pool.take(10), Some(401));
        assert_eq!(pool.take(19), None);
        assert_eq!(pool.take(20), Some(402));
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn copy_pool_enforces_cap_of_32_entries() {
        let pool = Arc::new(CopyPool::<u32>::default());
        for i in 1..=(MAX_POOLED_COPIES as u64 + 8) {
            let lease = Arc::new(CopyLease::new(Arc::clone(&pool), i as u32));
            lease.mark_sent(i);
            drop(lease);
        }
        assert_eq!(pool.len(), MAX_POOLED_COPIES);
        for i in 1..=(MAX_POOLED_COPIES as u32) {
            assert_eq!(pool.take(u64::MAX - 1), Some(i));
        }
        assert_eq!(pool.take(u64::MAX - 1), None);
    }

    #[test]
    fn wait_for_spin_poll_and_device_removed_guard() {
        // Already completed: returns immediately without spinning or kernel wait.
        let mut polls = 0;
        let mut kernel_waits = 0;
        assert!(wait_for_with(
            10,
            WAIT_SPIN_ITERS,
            || {
                polls += 1;
                10
            },
            || kernel_waits += 1,
        ));
        assert_eq!((polls, kernel_waits), (1, 0));

        // Device-removed sentinel (u64::MAX) exits immediately on initial check.
        let mut polls = 0;
        let mut kernel_waits = 0;
        assert!(wait_for_with(
            10,
            WAIT_SPIN_ITERS,
            || {
                polls += 1;
                u64::MAX
            },
            || kernel_waits += 1,
        ));
        assert_eq!((polls, kernel_waits), (1, 0));

        // Device-removed sentinel observed mid-spin exits without kernel wait.
        let mut polls = 0;
        let mut kernel_waits = 0;
        assert!(wait_for_with(
            10,
            WAIT_SPIN_ITERS,
            || {
                polls += 1;
                if polls == 5 { u64::MAX } else { 9 }
            },
            || kernel_waits += 1,
        ));
        assert_eq!((polls, kernel_waits), (5, 0));

        // Fence completing within the bounded spin window avoids kernel wait.
        let mut polls = 0;
        let mut kernel_waits = 0;
        assert!(wait_for_with(
            10,
            WAIT_SPIN_ITERS,
            || {
                polls += 1;
                if polls == 12 { 10 } else { 9 }
            },
            || kernel_waits += 1,
        ));
        assert_eq!((polls, kernel_waits), (12, 0));

        // Exhausting all spin iterations falls through to the kernel wait once.
        let mut polls = 0;
        let mut kernel_waits = 0;
        assert!(!wait_for_with(
            10,
            WAIT_SPIN_ITERS,
            || {
                polls += 1;
                9
            },
            || kernel_waits += 1,
        ));
        assert_eq!((polls, kernel_waits), (WAIT_SPIN_ITERS + 1, 1));
    }

    #[test]
    fn persistent_event_reuses_handle_and_handles_concurrent_waiters() {
        let persistent = PersistentEvent::new().expect("CreateEventW");
        let first = persistent.acquire().expect("acquire first");
        let first_raw = first.handle().0 as usize;
        assert_ne!(first_raw, 0);

        // Concurrent second waiter receives a distinct temporary event instead
        // of blocking or sharing the handle.
        let second = persistent.acquire().expect("acquire fallback");
        let second_raw = second.handle().0 as usize;
        assert_ne!(second_raw, 0);
        assert_ne!(first_raw, second_raw);

        // Return primary, then surplus fallback (dropped outside lock).
        persistent.release(first);
        persistent.release(second);

        // Subsequent sequential waits reuse the exact same Win32 HANDLE.
        for _ in 0..4 {
            let ev = persistent.acquire().expect("reacquire persistent");
            assert_eq!(ev.handle().0 as usize, first_raw);
            persistent.release(ev);
        }
    }

    #[test]
    fn mask_tail_and_reject_bad_views() {
        assert_eq!(dispatch_words(16, 512, 260, true), Some(65));
        assert_eq!(dispatch_words(16, 512, 4, true), Some(1));
        assert_eq!(dispatch_words(16, 512, 256 * 1024, true), Some(65_536));
        for (src, dst, len, uav) in [
            (0, 512, 4, true),
            (16, 0, 4, true),
            (20, 512, 4, true),
            (16, 516, 4, true),
            (16, 512, 3, true),
            (16, 512, 0, true),
            (16, 512, 262_148, true),
            (16, 512, 4, false),
        ] {
            assert_eq!(dispatch_words(src, dst, len, uav), None);
        }
    }

    #[test]
    fn reject_shared_storage_and_overlapping_addresses() {
        let side = |id, guest, gpu| barriers::CopySide::buffer(id, guest, gpu, 32).unwrap();
        let a = side(1, 32, 128);
        assert!(a.meets(&side(1, 64, 160)));
        assert!(a.meets(&side(2, 48, 160)));
        assert!(a.meets(&side(2, 64, 144)));
        assert!(!a.meets(&side(2, 64, 160)));
    }

    #[test]
    fn direct_stream_ops_copy_shader_compiles() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::core::{PCSTR, s};

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                COPY.as_ptr().cast(),
                COPY.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "direct_stream_ops COPY shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }
}
