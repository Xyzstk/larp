//! Live compaction of sparse streamed texture heaps.
//!
//! When VRAM pressure is high (over OS budget, or over `card.target()` with
//! >= 256 MiB of fragmented free space in streamed texture heaps), a 64 MiB
//! D3D12MA block can stay pinned by a handful of live streaming textures.
//! `maintenance.rs` can only evict 100%-cache-only blocks.
//!
//! This module relocates live, immutable streaming textures out of one sparse
//! block at a time into existing free space of other non-draining blocks
//! (`ALLOCATION_FLAG_NEVER_ALLOCATE`), reusing `Host::mips_send`'s `Op::Copy`
//! and `Op::Shows` pipeline:
//!
//! - Phase 1 (under `MIPS` lock, pure CPU): pick or continue one sparse
//!   draining block whose entire `taken` occupancy is accounted for by
//!   relocatable live textures + evictable cache entries + already-retiring
//!   bytes, drop its cache entries, and select a bounded copy batch
//!   (`<= MAX_COPY_BYTES` and `<= MAX_COPY_TEXTURES` per submission).
//! - Phase 2 (no locks held, D3D12): allocate destination placed resources in
//!   non-draining blocks via `texheap::relocate_texture` and wrap each in
//!   `Hosted::for_relocate`. Never creates a new heap.
//! - Phase 3 (under `MIPS` -> `OPS` -> `REGISTRY`, pure CPU): re-verify each
//!   live handle, queue `Op::Copy` + `Op::Shows` via `exchange`, update
//!   `Store::by_name`, and mark the old texture `leaving()` so D3D12MA retires
//!   the block once the GPU fence completes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE3D, ID3D12Device,
};

use super::{
    CopySubresources, Mips, Name, Op, StoreTexture, exchange, handle_of, with_mips,
};
use crate::cardmem::Figures;
use crate::texevents::Hosted;
use crate::texheap::{self, LiveBlock, Placement};

/// Minimum interval between compaction steps under pressure.
const RELOCATE_MS: u64 = 200;
/// Backoff after a batch fails to fit any texture into non-draining blocks.
const NO_FIT_BACKOFF_MS: u64 = 2000;
/// Do not retry a block that cannot fit its live textures until other heaps
/// have had a chance to make progress or this interval has elapsed.
const NO_FIT_RETRY_MS: u64 = 30_000;
/// A block that became pinned during relocation is retried sooner than a
/// block whose textures cannot fit anywhere.
const PINNED_RETRY_MS: u64 = 5_000;
/// Maximum occupancy per-mille of a candidate block to compact (40% = 25.6 MiB of 64 MiB).
const MAX_OCCUPANCY_MILLI: u64 = 400;
/// Minimum fragmented free space in streamed texture heaps to trigger when
/// `used > target()` (but still `<= budget`).
const TARGET_FREE_FLOOR: u64 = 256 << 20;
/// Bounded GPU copy budget per submission so relocation never causes frame hitches.
const MAX_COPY_BYTES: u64 = 16 << 20;
const MAX_COPY_TEXTURES: usize = 16;

/// Maximum consecutive ticks to wait on a temporarily pinned active draining
/// block before undraining it so `maintenance.rs` is never blinded.
const MAX_PINNED_TICKS: u8 = 10;
/// Keep a drained block marked while old GPU references retire; then clear
/// any mark left by a normal allocation that used the block as a last resort.
const MAX_DRAINED_TICKS: u8 = 10;

/// Keep live compaction opt-in until it has soaked on Windows NVIDIA, Windows
/// AMD and Linux/Proton without correctness, pacing or memory regressions.
static ENABLED: LazyLock<bool> =
    LazyLock::new(|| larp_core::switch::on("LARP_LIVE_TEXHEAP_COMPACTION"));

#[derive(Default)]
struct RelocateState {
    next_ms: u64,
    active: Option<(usize, u64)>,
    pinned_ticks: u8,
    drained_ticks: u8,
    failed: HashMap<(usize, u64), u64>,
}

static STATE: LazyLock<Mutex<RelocateState>> =
    LazyLock::new(|| Mutex::new(RelocateState::default()));

fn reset_drained(st: &mut RelocateState) {
    st.drained_ticks = 0;
}

fn drained_tick(st: &mut RelocateState, pool: usize, heap: u64) -> bool {
    if st.active != Some((pool, heap)) {
        reset_drained(st);
        return false;
    }
    st.drained_ticks = st.drained_ticks.saturating_add(1);
    if st.drained_ticks < MAX_DRAINED_TICKS {
        return false;
    }
    st.active = None;
    st.pinned_ticks = 0;
    st.failed.clear();
    reset_drained(st);
    true
}

struct RelocJob {
    old: Arc<Hosted>,
    desc: D3D12_RESOURCE_DESC,
    bytes: u64,
    handles: Vec<u64>,
    store_name: Option<Name>,
}

fn should_compact(card: Figures, streamed_free: u64) -> bool {
    if card.budget == 0 {
        return false;
    }
    card.used > card.budget || (card.used > card.target() && streamed_free >= TARGET_FREE_FLOOR)
}

fn subresource_count(desc: &D3D12_RESOURCE_DESC) -> u32 {
    let mips = u32::from(desc.MipLevels.max(1));
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize.max(1))
    };
    mips.saturating_mul(slices)
}

#[derive(Default)]
struct HeapAccounting {
    pinned: bool,
    live_bytes: u64,
    kept_bytes: u64,
    kept_since: Vec<u64>,
    live: HashMap<usize, RelocJob>,
}

/// Collects live and cached-texture accounting only for `target_heaps`.
///
/// Filtering to the candidate sparse heaps (or the single active draining heap)
/// avoids allocating `HashMap` entries, `Vec<u64>` handle lists, and `Arc<Hosted>`
/// clones for the majority of textures that live in non-candidate heaps.
fn collect_heap_accounting(mips: &Mips, target_heaps: &[u64]) -> HashMap<u64, HeapAccounting> {
    if target_heaps.is_empty() {
        return HashMap::new();
    }
    let mut targets: Vec<u64> = target_heaps.iter().copied().filter(|&h| h != 0).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() {
        return HashMap::new();
    }
    let find_target = |heap: u64| -> Option<usize> {
        if heap == 0 {
            return None;
        }
        if targets.len() <= 8 {
            targets.iter().position(|&h| h == heap)
        } else {
            targets.binary_search(&heap).ok()
        }
    };

    let mut accounts: Vec<HeapAccounting> = (0..targets.len()).map(|_| HeapAccounting::default()).collect();

    for (idx, slot) in mips.slots.iter().enumerate() {
        let Some(r) = &slot.record else { continue };

        // Any pending change pins both its in-flight destination and the handle's shown texture.
        let has_changes = !r.changes.is_empty();
        for c in &r.changes {
            if let Some(p) = c.hosted.as_ref().and_then(|h| h.placement())
                && let Some(ti) = find_target(p.heap())
            {
                accounts[ti].pinned = true;
            }
        }

        let Some((_, _, hosted)) = &r.shown else { continue };
        let Some(p) = hosted.placement() else { continue };
        let Some(ti) = find_target(p.heap()) else { continue };

        let acc = &mut accounts[ti];
        if r.loaded.is_some() || has_changes || !hosted.shared_mip_source() {
            acc.pinned = true;
            continue;
        }
        // A shown texture must fit in one copy batch before the heap can
        // ever be emptied by relocation. Moving just its smaller neighbours
        // would spend copy work and discard cache without releasing the heap.
        // This is a fresh live observation, not a blacklist: a texture that
        // leaves on its own can be counted as retiring on the next look.
        if p.bytes() > MAX_COPY_BYTES {
            acc.pinned = true;
            continue;
        }
        let handle = handle_of(idx as u32, slot.generation);
        let ptr = Arc::as_ptr(hosted) as usize;
        let job = acc.live.entry(ptr).or_insert_with(|| {
            acc.live_bytes = acc.live_bytes.saturating_add(p.bytes());
            RelocJob {
                old: hosted.clone(),
                desc: *hosted.desc(),
                bytes: p.bytes(),
                handles: Vec::new(),
                store_name: None,
            }
        });
        job.handles.push(handle);
        if job.store_name.is_none() {
            job.store_name = r.shown_name;
        }
    }

    // Account for cached-but-unused textures (`users == 0`) and pin any
    // non-relocatable `users > 0` store entry not already covered above.
    let mut kept_ptrs: HashSet<usize> = HashSet::new();
    for (&since, name) in &mips.store.kept {
        let Some(entry) = mips.store.by_name.get(name) else { continue };
        let Some(p) = entry.hosted.placement() else { continue };
        let Some(ti) = find_target(p.heap()) else { continue };
        if entry.users == 0 {
            let acc = &mut accounts[ti];
            acc.kept_bytes = acc.kept_bytes.saturating_add(p.bytes());
            acc.kept_since.push(since);
            kept_ptrs.insert(Arc::as_ptr(&entry.hosted) as usize);
        }
    }
    for entry in mips.store.by_name.values() {
        if entry.users == 0 {
            continue;
        }
        let Some(p) = entry.hosted.placement() else { continue };
        let Some(ti) = find_target(p.heap()) else { continue };
        let ptr = Arc::as_ptr(&entry.hosted) as usize;
        if kept_ptrs.contains(&ptr) {
            continue;
        }
        let acc = &mut accounts[ti];
        if !acc.live.contains_key(&ptr) {
            acc.pinned = true;
        }
    }

    let mut map = HashMap::with_capacity(targets.len());
    for (heap, acc) in targets.into_iter().zip(accounts) {
        if acc.pinned || acc.live_bytes != 0 || acc.kept_bytes != 0 {
            map.insert(heap, acc);
        }
    }
    map
}

fn select_block(
    blocks: &[LiveBlock],
    accounting: &HashMap<u64, HeapAccounting>,
    failed: &HashMap<(usize, u64), u64>,
    now: u64,
) -> Option<LiveBlock> {
    let mut best: Option<(u64, LiveBlock)> = None;
    for &b in blocks {
        if failed
            .get(&(b.pool, b.heap))
            .is_some_and(|retry_after| now < *retry_after)
        {
            continue;
        }
        let Some(acc) = accounting.get(&b.heap) else { continue };
        if acc.pinned || acc.live_bytes == 0 {
            continue;
        }
        let accounted = acc
            .live_bytes
            .saturating_add(acc.kept_bytes)
            .saturating_add(b.retiring);
        if accounted != b.taken {
            continue;
        }
        let key = acc.live_bytes;
        if best.is_none_or(|(best_key, best_b)| {
            (key, b.pool, b.heap) < (best_key, best_b.pool, best_b.heap)
        }) {
            best = Some((key, b));
        }
    }
    best.map(|(_, b)| b)
}

fn take_batch(acc: &mut HeapAccounting) -> Vec<RelocJob> {
    let mut jobs: Vec<RelocJob> = acc.live.drain().map(|(_, j)| j).collect();
    // Relocate smaller textures first to pack tightly into fragmented holes.
    jobs.sort_unstable_by_key(|j| (j.bytes, j.handles.first().copied().unwrap_or(0)));
    let mut batch = Vec::new();
    let mut bytes = 0u64;
    for job in jobs {
        // A single oversized texture cannot be split across submissions. Do
        // not let it silently exceed the per-step copy budget.
        if job.bytes > MAX_COPY_BYTES {
            // An oversized texture cannot be split; skip it without blocking
            // other jobs if the collection order changes in the future.
            continue;
        }
        if !batch.is_empty()
            && (batch.len() >= MAX_COPY_TEXTURES
                || bytes.saturating_add(job.bytes) > MAX_COPY_BYTES)
        {
            break;
        }
        bytes = bytes.saturating_add(job.bytes);
        batch.push(job);
    }
    batch
}

enum Phase1 {
    Batch((usize, u64), Vec<RelocJob>, Vec<u64>),
    Pinned((usize, u64)),
    Drained((usize, u64)),
    LostDrain((usize, u64)),
    None,
}

/// Destination placement must live in a different heap than the draining source;
/// a normal last-resort allocation can clear `m_LarpDraining` between steps or
/// while Phase 2 runs unlocked, and copying into the same heap would churn
/// without ever freeing the block.
fn is_distinct_destination(source_heap: u64, dest_heap: u64) -> bool {
    dest_heap != 0 && dest_heap != source_heap
}

/// Runs one bounded live-compaction step before `mips::take()` in `Host::mips_send`.
/// Must be called outside `MIPS`, `OPS`, and `REGISTRY` locks.
pub(crate) fn step(device: &ID3D12Device) {
    if !*ENABLED {
        return;
    }
    let now = crate::host::now_ms();
    let (active, failed) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if now < st.next_ms {
            return;
        }
        st.failed.retain(|_, retry_after| *retry_after > now);
        let Some(snap) = crate::cardmem::snapshot() else {
            return;
        };
        if st.active.is_none() {
            // Fast path under normal memory: avoid taking D3D12MA pool locks.
            if snap.local.budget == 0 || snap.local.used <= snap.local.target() {
                st.next_ms = now.saturating_add(RELOCATE_MS);
                return;
            }
            let streamed_free = texheap::sweep_bytes()
                .map(|[all, taken]| all.saturating_sub(taken))
                .unwrap_or(0);
            if !should_compact(snap.local, streamed_free) {
                st.next_ms = now.saturating_add(RELOCATE_MS);
                return;
            }
        }
        st.next_ms = now.saturating_add(RELOCATE_MS);
        (st.active, st.failed.clone())
    };

    // Avoid scanning every MIPS slot and the whole store when the allocator
    // has no sparse candidates. The pool snapshot is revalidated by drain
    // under the allocator lock after the MIPS accounting is collected.
    let sparse_blocks = if active.is_none() {
        let Some((blocks, _draining)) = texheap::sparse_live(MAX_OCCUPANCY_MILLI) else {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.next_ms = now.saturating_add(NO_FIT_BACKOFF_MS);
            return;
        };
        if blocks.is_empty() {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.next_ms = now.saturating_add(NO_FIT_BACKOFF_MS);
            return;
        }
        if blocks
            .iter()
            .all(|b| failed.contains_key(&(b.pool, b.heap)))
        {
            let retry_at = blocks
                .iter()
                .filter_map(|b| failed.get(&(b.pool, b.heap)).copied())
                .min()
                .unwrap_or_else(|| now.saturating_add(NO_FIT_BACKOFF_MS));
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.next_ms = retry_at.max(now.saturating_add(NO_FIT_BACKOFF_MS));
            return;
        }
        Some(blocks)
    } else {
        None
    };

    // Phase 1 (under MIPS lock, pure CPU): pick/continue one sparse heap and select batch.
    // Return `accounting` out of `with_mips` so unselected jobs, handle Vecs,
    // HashMaps, and Arc<Hosted> clones are dropped strictly after the MIPS lock
    // is released (never extending lock-hold time with teardown).
    let (phase1, accounting_teardown) = with_mips(|mips| {
        if let Some((pool, heap)) = active {
            // If a last-resort normal placement landed in this heap, D3D12MA
            // cleared its drain mark. Stop compacting it without scanning MIPS.
            if !texheap::is_draining(pool, heap) {
                return (Phase1::LostDrain((pool, heap)), None);
            }
            let mut accounting = collect_heap_accounting(mips, &[heap]);
            if let Some(acc) = accounting.get_mut(&heap) {
                if acc.pinned {
                    return (Phase1::Pinned((pool, heap)), Some(accounting));
                }
                if !acc.live.is_empty() {
                    let kept_since = std::mem::take(&mut acc.kept_since);
                    let batch = take_batch(acc);
                    return (Phase1::Batch((pool, heap), batch, kept_since), Some(accounting));
                }
                if !acc.kept_since.is_empty() {
                    let frame = crate::frame::current();
                    for since in std::mem::take(&mut acc.kept_since) {
                        mips.store
                            .drop_kept(frame, since, crate::cardmem::KeptDrop::Target);
                    }
                }
            }
            // Active draining heap has no remaining live or kept textures.
            return (Phase1::Drained((pool, heap)), Some(accounting));
        }

        let Some(blocks) = sparse_blocks.as_deref() else {
            return (Phase1::None, None);
        };
        let target_heaps: Vec<u64> = blocks
            .iter()
            .filter(|b| {
                !failed
                    .get(&(b.pool, b.heap))
                    .is_some_and(|retry_after| now < *retry_after)
            })
            .map(|b| b.heap)
            .collect();
        let mut accounting = collect_heap_accounting(mips, &target_heaps);
        let Some(block) = select_block(blocks, &accounting, &failed, now) else {
            return (Phase1::None, Some(accounting));
        };
        if !texheap::drain(block.as_block()) {
            return (Phase1::None, Some(accounting));
        }
        let Some(acc) = accounting.get_mut(&block.heap) else {
            texheap::undrain(block.pool, block.heap);
            return (Phase1::None, Some(accounting));
        };
        // Keep cached textures until the first live texture has a valid
        // destination. A failed fit must not evict cache without progress.
        let kept_since = std::mem::take(&mut acc.kept_since);
        tracing::info!(
            pool = block.pool,
            taken_mib = block.taken >> 20,
            live_mib = acc.live_bytes >> 20,
            kept_mib = acc.kept_bytes >> 20,
            "texheap: compacting sparse texture heap"
        );
        let batch = take_batch(acc);
        (Phase1::Batch((block.pool, block.heap), batch, kept_since), Some(accounting))
    });
    drop(accounting_teardown);

    let ((pool, heap), batch, mut kept_since) = match phase1 {
        Phase1::Batch(target, batch, kept_since) if !batch.is_empty() => {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            reset_drained(&mut st);
            (target, batch, kept_since)
        }
        Phase1::Batch((pool, heap), _, _) => {
            texheap::undrain(pool, heap);
            let retry_now = crate::host::now_ms();
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.active = None;
            st.pinned_ticks = 0;
            reset_drained(&mut st);
            st.failed
                .insert((pool, heap), retry_now.saturating_add(NO_FIT_RETRY_MS));
            st.next_ms = retry_now.saturating_add(NO_FIT_BACKOFF_MS);
            return;
        }
        Phase1::Pinned((pool, heap)) => {
            let mut undrain = false;
            {
                let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
                reset_drained(&mut st);
                st.pinned_ticks = st.pinned_ticks.saturating_add(1);
                if st.pinned_ticks >= MAX_PINNED_TICKS {
                    st.active = None;
                    st.pinned_ticks = 0;
                    reset_drained(&mut st);
                    let retry_now = crate::host::now_ms();
                    st.failed
                        .insert((pool, heap), retry_now.saturating_add(PINNED_RETRY_MS));
                    st.next_ms = retry_now.saturating_add(NO_FIT_BACKOFF_MS);
                    undrain = true;
                }
            }
            if undrain {
                texheap::undrain(pool, heap);
            }
            return;
        }
        Phase1::Drained((pool, heap)) => {
            // Keep the drain mark while old placements retire. If a new live
            // MIPS texture appears, the Batch path resets this grace counter.
            let should_undrain = {
                let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
                drained_tick(&mut st, pool, heap)
            };
            if should_undrain {
                // A normal allocator allocation may use a draining block as
                // a last resort; clear any mark still present after the grace.
                texheap::undrain(pool, heap);
            }
            return;
        }
        Phase1::LostDrain((pool, heap)) => {
            let retry_now = crate::host::now_ms();
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.active = None;
            st.pinned_ticks = 0;
            reset_drained(&mut st);
            st.failed
                .insert((pool, heap), retry_now.saturating_add(NO_FIT_RETRY_MS));
            st.next_ms = retry_now.saturating_add(NO_FIT_BACKOFF_MS);
            return;
        }
        Phase1::None => {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.next_ms = now.saturating_add(NO_FIT_BACKOFF_MS);
            return;
        }
    };

    // Phase 2 (no locks held, D3D12): allocate destinations in non-draining blocks.
    let mut ready_jobs: Vec<(RelocJob, Arc<Hosted>)> = Vec::with_capacity(batch.len());
    let mut fit_failed = false;
    for job in batch {
        let Some((tex, bytes)) = texheap::relocate_texture(device, &job.desc) else {
            fit_failed = true;
            break;
        };
        let Some(placement) = Placement::of(&tex) else {
            drop(tex);
            fit_failed = true;
            break;
        };
        if !is_distinct_destination(heap, placement.heap()) {
            drop(tex);
            fit_failed = true;
            break;
        }
        let new_hosted = job.old.for_relocate(tex, bytes, placement);
        ready_jobs.push((job, new_hosted));
    }

    if ready_jobs.is_empty() {
        texheap::undrain(pool, heap);
        let retry_now = crate::host::now_ms();
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.active = None;
        st.pinned_ticks = 0;
        reset_drained(&mut st);
        st.failed
            .insert((pool, heap), retry_now.saturating_add(NO_FIT_RETRY_MS));
        st.next_ms = retry_now.saturating_add(NO_FIT_BACKOFF_MS);
        return;
    }

    // Phase 3 (under MIPS -> OPS -> REGISTRY, pure CPU): atomically revalidate
    // every user of each texture before mutating any handle or Store::by_name.
    let mut unused_new: Vec<Arc<Hosted>> = Vec::new();
    let mut relocated_count = 0usize;
    let mut relocated_bytes = 0u64;
    with_mips(|mips| {
        for (job, new_hosted) in ready_jobs {
            // Revalidate all handles still referencing `job.old` without mutating.
            let mut valid_handles: Vec<u64> = Vec::with_capacity(job.handles.len());
            let mut aborted = false;
            for &handle in &job.handles {
                let Ok(r) = super::mip_record(mips, handle) else { continue };
                let Some((_, _, shown)) = &r.shown else { continue };
                if !Arc::ptr_eq(shown, &job.old) {
                    continue;
                }
                if r.loaded.is_some() || !r.changes.is_empty() {
                    aborted = true;
                    break;
                }
                valid_handles.push(handle);
            }
            if aborted || valid_handles.is_empty() {
                unused_new.push(new_hosted);
                continue;
            }
            // If `job.old` is in `Store::by_name`, every live user must be in
            // `valid_handles`; otherwise a concurrent `Store::find` added a user
            // during Phase 2 and swapping `entry.hosted` would leak `entry.users`.
            let store_matches = if let Some(name) = job.store_name
                && let Some(entry) = mips.store.by_name.get(&name)
                && Arc::ptr_eq(&entry.hosted, &job.old)
            {
                if entry.users as usize != valid_handles.len() {
                    unused_new.push(new_hosted);
                    continue;
                }
                true
            } else {
                false
            };

            let subs_n = subresource_count(&job.desc);
            let mut copy_queued = false;
            for handle in valid_handles {
                let Ok(r) = super::mip_record(mips, handle) else { continue };
                let Some((first, shape, _)) = r.shown.clone() else { continue };
                let mut ops = Vec::with_capacity(if copy_queued { 2 } else { 3 });
                if !copy_queued {
                    let mut subresources = CopySubresources::with_capacity(subs_n as usize);
                    for s in 0..subs_n {
                        subresources.push((s, s));
                    }
                    ops.push(Op::Copy {
                        from: job.old.clone(),
                        into: new_hosted.clone(),
                        subresources,
                    });
                    copy_queued = true;
                }
                r.shown = Some((first, shape.clone(), new_hosted.clone()));
                exchange(handle, r, first, shape, new_hosted.clone(), ops);
            }

            if store_matches
                && let Some(name) = job.store_name
                && let Some(entry) = mips.store.by_name.get_mut(&name)
                && Arc::ptr_eq(&entry.hosted, &job.old)
            {
                entry.hosted = new_hosted;
            }
            job.old.leaving();
            mips.store.deferred.push(job.old);
            // Drop this heap's disposable cache only after one live texture
            // has actually been committed to a destination.
            if !kept_since.is_empty() {
                let frame = crate::frame::current();
                for since in kept_since.drain(..) {
                    mips.store
                        .drop_kept(frame, since, crate::cardmem::KeptDrop::Target);
                }
            }
            relocated_count += 1;
            relocated_bytes = relocated_bytes.saturating_add(job.bytes);
        }
    });
    drop(unused_new);

    let abort_drain = fit_failed || relocated_count == 0;
    if abort_drain {
        texheap::undrain(pool, heap);
    }
    let retry_now = crate::host::now_ms();
    {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.active = if abort_drain {
            None
        } else {
            Some((pool, heap))
        };
        st.pinned_ticks = 0;
        if abort_drain {
            reset_drained(&mut st);
            if fit_failed {
                st.failed
                    .insert((pool, heap), retry_now.saturating_add(NO_FIT_RETRY_MS));
            }
            st.next_ms = retry_now.saturating_add(NO_FIT_BACKOFF_MS);
        }
    }
    if relocated_count > 0 {
        tracing::debug!(
            relocated_count,
            relocated_kib = relocated_bytes >> 10,
            fit_failed,
            "texheap: relocated live streaming textures out of sparse heap"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn should_compact_triggers_over_budget_or_over_target_with_fragmented_free_space() {
        let budget = 10 << 30;
        let under_target = Figures { budget, system: budget, used: 7 << 30 };
        assert!(!should_compact(under_target, 512 * MIB));

        let over_target = Figures { budget, system: budget, used: budget - (128 << 20) };
        assert!(!should_compact(over_target, TARGET_FREE_FLOOR - 1));
        assert!(should_compact(over_target, TARGET_FREE_FLOOR));

        let over_budget = Figures { budget, system: budget, used: budget + MIB };
        assert!(should_compact(over_budget, 0));

        let zero_budget = Figures { budget: 0, system: 0, used: 8 << 30 };
        assert!(!should_compact(zero_budget, 1024 * MIB));
    }

    #[test]
    fn select_block_requires_exact_accounting_and_picks_smallest_live_copy_cost() {
        let blocks = [
            LiveBlock { pool: 0, heap: 1, taken: 20 * MIB, retiring: 0 },
            LiveBlock { pool: 0, heap: 2, taken: 18 * MIB, retiring: 2 * MIB },
            LiveBlock { pool: 0, heap: 3, taken: 12 * MIB, retiring: 0 },
            LiveBlock { pool: 2, heap: 4, taken: 10 * MIB, retiring: 0 },
        ];
        let mut acc = HashMap::new();
        // Heap 1: pinned by a loaded texture -> skipped.
        acc.insert(1, HeapAccounting { pinned: true, live_bytes: 4 * MIB, kept_bytes: 16 * MIB, ..Default::default() });
        // Heap 2: 6 MiB live + 10 MiB kept + 2 MiB retiring == 18 MiB -> eligible (live=6 MiB).
        acc.insert(2, HeapAccounting { pinned: false, live_bytes: 6 * MIB, kept_bytes: 10 * MIB, ..Default::default() });
        // Heap 3: unaccounted 4 MiB (e.g. non-mips placed texture) -> skipped.
        acc.insert(3, HeapAccounting { pinned: false, live_bytes: 8 * MIB, kept_bytes: 0, ..Default::default() });
        // Heap 4: 10 MiB live == 10 MiB -> eligible (live=10 MiB), more expensive to copy than heap 2.
        acc.insert(4, HeapAccounting { pinned: false, live_bytes: 10 * MIB, kept_bytes: 0, ..Default::default() });

        let picked =
            select_block(&blocks, &acc, &HashMap::new(), 0).expect("heap 2 should be picked");
        assert_eq!(picked.heap, 2);
    }

    #[test]
    fn a_shown_texture_too_large_to_move_pins_its_heap_until_it_leaves() {
        use super::super::{Kind, Range, Record, Slot};

        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&key, 0).expect("plain 256x256 layout");
        let mut mips = Mips::default();
        // Both heaps fit the 40% occupancy test on 64 MiB blocks.
        // Heap 1 would win by live bytes (24 < 25 MiB), but its 20 MiB
        // texture can never be moved by a 16 MiB batch.
        for (i, (heap, bytes)) in [(1, 4 * MIB), (1, 20 * MIB), (2, MAX_COPY_BYTES), (2, 9 * MIB)].into_iter().enumerate() {
            let hosted = Hosted::test_placed_mip(heap, bytes, 0);
            mips.slots.push(Slot {
                generation: 1,
                record: Some(Record {
                    range: Range {
                        kind: Kind::Whole, texinfo: i + 1, class: 0, desc: key,
                        first: 0, size: bytes, cpu_read: false, shifted: false, content: None,
                    },
                    key,
                    shown: Some((0, shape.clone(), hosted)),
                    shown_name: None,
                    shown_whole: true,
                    shown_hashes: None,
                    target: 0,
                    changes: Default::default(),
                    next_change: 0,
                    short: false,
                    again_failed: 0,
                    cpu_slices: Default::default(),
                    cpu_image: None,
                    loaded: None,
                }),
            });
        }
        let mut blocks = [
            LiveBlock { pool: 0, heap: 1, taken: 24 * MIB, retiring: 0 },
            LiveBlock { pool: 0, heap: 2, taken: 25 * MIB, retiring: 0 },
        ];
        let failed = HashMap::new();
        let accounting = collect_heap_accounting(&mips, &[1, 2]);
        assert!(accounting[&1].pinned, "the current shown oversized job prevents emptying");
        assert_eq!(accounting[&1].live_bytes, 4 * MIB);
        assert_eq!(accounting[&1].live.len(), 1, "do not construct a job for the oversized texture");
        assert!(!accounting[&2].pinned);
        assert_eq!(accounting[&2].live_bytes, 25 * MIB);
        assert_eq!(accounting[&2].live.len(), 2, "the exact batch limit is movable");
        assert!(select_block(&blocks[..1], &accounting, &failed, 0).is_none());
        assert_eq!(select_block(&blocks, &accounting, &failed, 0).expect("all-small heap").heap, 2);

        // The large texture leaves naturally. The allocator can still hold
        // its bytes for a submission; those retiring bytes are not live jobs.
        drop(mips.slots[1].record.take());
        blocks[0].retiring = 20 * MIB;
        let mut accounting = collect_heap_accounting(&mips, &[1, 2]);
        assert!(!accounting[&1].pinned, "recheck from current inventory");
        assert_eq!(select_block(&blocks, &accounting, &failed, 0).expect("retiring heap").heap, 1);
        let batch = take_batch(accounting.get_mut(&1).expect("heap 1"));
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].bytes, 4 * MIB);
    }

    #[test]
    fn select_block_skips_a_recent_no_fit_block_until_its_retry_deadline() {
        let blocks = [
            LiveBlock {
                pool: 0,
                heap: 1,
                taken: 6 * MIB,
                retiring: 0,
            },
            LiveBlock {
                pool: 2,
                heap: 2,
                taken: 10 * MIB,
                retiring: 0,
            },
        ];
        let accounting = HashMap::from([
            (
                1,
                HeapAccounting {
                    live_bytes: 6 * MIB,
                    ..Default::default()
                },
            ),
            (
                2,
                HeapAccounting {
                    live_bytes: 10 * MIB,
                    ..Default::default()
                },
            ),
        ]);
        let failed = HashMap::from([((0, 1), 30_000)]);

        let picked = select_block(&blocks, &accounting, &failed, 0)
            .expect("another eligible block should be tried");
        assert_eq!(picked.heap, 2);

        let retried = select_block(&blocks, &accounting, &failed, 30_000)
            .expect("the failed block should become eligible after its cooldown");
        assert_eq!(retried.heap, 1);
    }

    #[test]
    fn drained_block_waits_for_retirement_and_restarts_when_live_data_returns() {
        let target = (0, 42);
        let mut state = RelocateState {
            active: Some(target),
            ..Default::default()
        };
        state.failed.insert((2, 99), 100);
        for _ in 0..MAX_DRAINED_TICKS - 1 {
            assert!(!drained_tick(&mut state, target.0, target.1));
        }
        assert_eq!(state.active, Some(target));

        // A new live texture observed in Phase1::Batch starts a fresh grace period.
        reset_drained(&mut state);
        for _ in 0..MAX_DRAINED_TICKS - 1 {
            assert!(!drained_tick(&mut state, target.0, target.1));
        }
        assert!(drained_tick(&mut state, target.0, target.1));
        assert_eq!(state.active, None);
        assert!(
            state.failed.is_empty(),
            "a completed compaction allows retries"
        );
    }

    #[test]
    fn take_batch_rejects_a_single_texture_larger_than_copy_budget() {
        let mut acc = HeapAccounting::default();
        acc.live.insert(
            0,
            RelocJob {
                old: Hosted::never_made(),
                desc: D3D12_RESOURCE_DESC::default(),
                bytes: MAX_COPY_BYTES + 1,
                handles: vec![0],
                store_name: None,
            },
        );
        assert!(take_batch(&mut acc).is_empty());
    }

    #[test]
    fn take_batch_skips_oversized_textures_without_starving_fitting_ones() {
        let mut acc = HeapAccounting::default();
        acc.live.insert(
            0,
            RelocJob {
                old: Hosted::never_made(),
                desc: D3D12_RESOURCE_DESC::default(),
                bytes: MAX_COPY_BYTES + 1,
                handles: vec![0],
                store_name: None,
            },
        );
        acc.live.insert(
            1,
            RelocJob {
                old: Hosted::never_made(),
                desc: D3D12_RESOURCE_DESC::default(),
                bytes: 4 * MIB,
                handles: vec![1],
                store_name: None,
            },
        );

        let batch = take_batch(&mut acc);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].bytes, 4 * MIB);
        assert_eq!(batch[0].handles, vec![1]);
    }

    #[test]
    fn take_batch_enforces_copy_bytes_and_texture_count_caps() {
        let mut acc = HeapAccounting::default();
        for i in 0..24usize {
            acc.live.insert(
                i,
                RelocJob {
                    old: Hosted::never_made(),
                    desc: D3D12_RESOURCE_DESC::default(),
                    bytes: 4 * MIB,
                    handles: vec![i as u64],
                    store_name: None,
                },
            );
        }
        let batch = take_batch(&mut acc);
        // 16 MiB cap -> at most 4 textures of 4 MiB each.
        assert_eq!(batch.len(), 4);
        assert_eq!(batch.iter().map(|j| j.bytes).sum::<u64>(), 16 * MIB);
    }

    #[test]
    fn distinct_destination_rejects_source_heap_and_zero() {
        assert!(!is_distinct_destination(0x1000, 0x1000));
        assert!(!is_distinct_destination(0x1000, 0));
        assert!(is_distinct_destination(0x1000, 0x2000));
    }

    #[test]
    #[ignore = "focused CPU benchmark for Phase 1 accounting scan and MIPS lock hold time"]
    fn bench_phase1_accounting_scan_and_mips_lock_hold() {
        use std::collections::{BTreeMap, VecDeque};
        use std::hint::black_box;
        use std::time::Instant;

        use super::super::{Kind, Mips, Name, Range, Record, Slot, Stored};

        const SLOTS: usize = 16_384;
        const LIVE_TEXTURES: usize = 12_000;
        const KEPT_TEXTURES: usize = 4_000;
        const HEAPS: usize = 64;
        const WARMUP: usize = 5;
        const SAMPLES: usize = 50;
        const TEX_BYTES: u64 = 256 << 10; // 256 KiB each

        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&key, 0).expect("plain 256x256 layout");

        let mut mips = Mips::default();
        let mut heap_taken = vec![0u64; HEAPS];

        // Populate 12,000 live textures across 64 heaps + 4,384 empty slots.
        for i in 0..SLOTS {
            if i < LIVE_TEXTURES {
                let heap_idx = i % HEAPS;
                let heap = 0x1000 + heap_idx as u64;
                let pool = if heap_idx % 2 == 0 { 0 } else { 2 };
                let hosted = Hosted::test_placed_mip(heap, TEX_BYTES, pool);
                heap_taken[heap_idx] += TEX_BYTES;
                let name = Name { path: 1, index: i as u32, first: 0 };
                // Put 8,000 of the live textures into `store.by_name` (`users = 1`).
                let shown_name = if i < 8_000 {
                    mips.store.by_name.insert(
                        name,
                        Stored {
                            hosted: hosted.clone(),
                            key,
                            users: 1,
                            since: 0,
                            bytes: TEX_BYTES,
                            seen: 0,
                            hashes: None,
                        },
                    );
                    Some(name)
                } else {
                    None
                };
                mips.slots.push(Slot {
                    generation: 1,
                    record: Some(Record {
                        range: Range {
                            kind: Kind::Whole,
                            texinfo: i + 1,
                            class: 0,
                            desc: key,
                            first: 0,
                            size: TEX_BYTES,
                            cpu_read: false,
                            shifted: false,
                            content: None,
                        },
                        key,
                        shown: Some((0, shape.clone(), hosted)),
                        shown_name,
                        shown_whole: true,
                        shown_hashes: None,
                        target: 0,
                        changes: VecDeque::new(),
                        next_change: 0,
                        short: false,
                        again_failed: 0,
                        cpu_slices: BTreeMap::new(),
                        cpu_image: None,
                        loaded: None,
                    }),
                });
            } else {
                mips.slots.push(Slot { generation: 1, record: None });
                mips.free.push_back(i as u32);
            }
        }

        // Populate 4,000 cached-but-unused textures in `store.kept` + `store.by_name`.
        for j in 0..KEPT_TEXTURES {
            let heap_idx = j % HEAPS;
            let heap = 0x1000 + heap_idx as u64;
            let pool = if heap_idx % 2 == 0 { 0 } else { 2 };
            let hosted = Hosted::test_placed_mip(heap, TEX_BYTES, pool);
            heap_taken[heap_idx] += TEX_BYTES;
            let since = (j + 1) as u64;
            let name = Name { path: 2, index: j as u32, first: 0 };
            mips.store.kept.insert(since, name);
            mips.store.by_name.insert(
                name,
                Stored {
                    hosted,
                    key,
                    users: 0,
                    since,
                    bytes: TEX_BYTES,
                    seen: 0,
                    hashes: None,
                },
            );
        }

        let blocks: Vec<LiveBlock> = (0..HEAPS)
            .map(|h| LiveBlock {
                pool: if h % 2 == 0 { 0 } else { 2 },
                heap: 0x1000 + h as u64,
                taken: heap_taken[h],
                retiring: 0,
            })
            .collect();
        let failed = HashMap::new();

        // Install synthetic Mips into a local mutex matching MIPS lock scope.
        let mips_lock = Mutex::new(mips);

        let summarize = |mut samples: Vec<f64>| {
            samples.sort_by(|a, b| a.total_cmp(b));
            let n = samples.len();
            let min = samples[0];
            let p50 = samples[n / 2];
            let p95 = samples[(n * 95) / 100];
            let max = samples[n - 1];
            let mean = samples.iter().sum::<f64>() / n as f64;
            (min, p50, p95, max, mean)
        };

        eprintln!(
            "bench_phase1_accounting_scan: slots={} live={} kept={} by_name={} heaps={} samples={}",
            SLOTS,
            LIVE_TEXTURES,
            KEPT_TEXTURES,
            LIVE_TEXTURES.min(8_000) + KEPT_TEXTURES,
            HEAPS,
            SAMPLES
        );

        for (label, cand_count) in [("active_1_heap", 1usize), ("sparse_4_heaps", 4usize), ("worst_64_heaps", HEAPS)] {
            let cand_blocks = &blocks[..cand_count];
            let target_heaps: Vec<u64> = cand_blocks.iter().map(|b| b.heap).collect();
            let mut hold_us = Vec::with_capacity(SAMPLES);
            let mut teardown_us = Vec::with_capacity(SAMPLES);
            let mut total_us = Vec::with_capacity(SAMPLES);

            for iter in 0..(WARMUP + SAMPLES) {
                let guard = mips_lock.lock().unwrap();
                let hold_start = Instant::now();
                let mut accounting = collect_heap_accounting(&guard, &target_heaps);
                let picked = select_block(cand_blocks, &accounting, &failed, 0).expect("eligible block");
                let acc = accounting.get_mut(&picked.heap).expect("picked accounting");
                let batch = take_batch(acc);
                drop(guard);
                let hold_elapsed = hold_start.elapsed().as_secs_f64() * 1_000_000.0;

                assert!(!batch.is_empty());
                black_box((picked.heap, batch.len(), accounting.len()));

                let td_start = Instant::now();
                drop(accounting);
                drop(batch);
                let td_elapsed = td_start.elapsed().as_secs_f64() * 1_000_000.0;

                if iter >= WARMUP {
                    hold_us.push(hold_elapsed);
                    teardown_us.push(td_elapsed);
                    total_us.push(hold_elapsed + td_elapsed);
                }
            }

            let (h_min, h_p50, h_p95, h_max, h_mean) = summarize(hold_us);
            let (t_min, t_p50, t_p95, t_max, t_mean) = summarize(teardown_us);
            let (a_min, a_p50, a_p95, a_max, a_mean) = summarize(total_us);
            eprintln!(
                "  [{label}] mips_lock_hold_us:       min={:.1} p50={:.1} mean={:.1} p95={:.1} max={:.1}",
                h_min, h_p50, h_mean, h_p95, h_max
            );
            eprintln!(
                "  [{label}] teardown_after_lock_us:  min={:.1} p50={:.1} mean={:.1} p95={:.1} max={:.1}",
                t_min, t_p50, t_mean, t_p95, t_max
            );
            eprintln!(
                "  [{label}] total_phase1_cpu_us:     min={:.1} p50={:.1} mean={:.1} p95={:.1} max={:.1}",
                a_min, a_p50, a_mean, a_p95, a_max
            );
        }
    }
}
