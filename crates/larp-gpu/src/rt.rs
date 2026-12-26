//! Host ray-tracing structures, the only ones the title's structures are made as.
//!
//! The title builds its structures through `XboxBvhBuilder.dll` ([`crate::bvh`] hooks the
//! calls). The DLL's prebuild, build, rehydrate and copy are not called: the prebuild is
//! answered with the host device's, and each other call is recorded on the host list of the
//! title's list as host D3D12 work in its place:
//!
//! - **prebuild** ([`prebuild`]): the host's sizes of the same inputs, translated as the build
//!   translates them ([`header`], [`describe`]: levels, counts, formats, flags, which buffers
//!   are present; no buffer is read, as D3D12's prebuild reads none), asked of the device at
//!   every ask, or with `LARP_RT_SIZES_CACHE` on (off by default) once for each distinct inputs
//!   and kept ([`host_sizes`]). Every size the title has
//!   for a structure and its scratch comes from this call, so its arena, budget and caps count
//!   the host's bytes. Inputs the layer does not build by their description (procedural, a
//!   format or layout it does not take) are answered 0, the title's own word for no
//!   structure: it allocates and builds nothing for them;
//! - **build**: a bottom level from the call's geometry descriptions (vertex and index
//!   buffers from their host copies, each geometry's 3x4 transform as the title's bytes at the
//!   call ([`Job::transforms`]); the console's packed index format 53, as 16-bit indices, and
//!   its quantised vertex format 16 decoded by passes of ours first), a top level from its
//!   instance descriptions with every prebuilt bottom level's title address replaced by its
//!   host structure's (a pass of ours; an instance naming no host structure gets mask 0 and no
//!   structure, and is counted). An update needs the structure it updates; without one it is
//!   a full build, counted. A missing bottom level can use bounded layer scratch if the
//!   title's range ([`title_scratch`]) is too short for the full build;
//! - **rehydrate**: a full build from the call's geometry descriptions (the build does not
//!   read the dehydrated bytes; diagnostics builds count their leaves' opaque bits), with
//!   scratch of the layer's own (the title gives a rehydrate none);
//! - **copy**: a clone of the source's host structure, or a compaction of it (below).
//!
//! **The title's structure memory is the layer's buffers.** Every block of it the title asks
//! for (`xmem_alloc_wc_256_or_break`: its arena's block, each top level's, the cube's and the
//! quad's) is a host buffer in the structures' state (reserved, below), and the title is
//! given its card address ([`block`]); the title's own allocator hands out ranges of the
//! arena's block as offsets from that address. So a structure the title allocates is named
//! by its card address: a build's or a copy's destination is used as it is, inside the block
//! it lies in, and an update is in place. A build or copy is refused, and counted, when the host's size is
//! larger than the range the title gave it (the arena's size entry for a range it handed out,
//! the block's size for a block) or when the address is in no such range ([`range_at`]). The
//! title's free (`xmem_free_bvh`, [`freed`]) of an arena range ends the layer's record of the
//! structure there and lets the arena have it back; of a block, releases the buffer once the
//! submissions in flight have run, and every record in it ends. The title's order (the fills
//! it waits before a free, its barriers) keeps a range from being written while a list that
//! reads what was there may run, as on the console.
//!
//! **Prebuilt structures** (a rehydrate's: the console builder's output inside a drawable's
//! streamed resource) are the one kind named by a title address, an address of streamed
//! memory. Each lies in a range on 256 bytes of a buffer of the layer's that several share
//! ([`Slab`], [`Lease`]); a rehydrate at a mapped address builds into the same range when it
//! is large enough, else into a new one (always into a new one where [`compact`] may copy the
//! one that stands there). One ends when the streamed memory its address lies
//! in is taken back ([`released`]), as on the console, where it is bytes of that memory; its
//! range is free again once no top level built while it was alive can name it ([`Lease`]).
//! No buffer of the layer's that holds structures has a card range that meets streamed
//! memory's address range ([`structure_buffer`]), so a name is one kind or the other.
//!
//! The layer's record of a structure ([`Structure`], [`MAP`], by its name) says what it built
//! there: its level and flags (an update and a compaction need them), where the card writes
//! its compacted size, its copy of positions, and the buffer it lies in (held by the lists that
//! use it). Lifetime: a buffer is released only when the title frees it (a block) or its last
//! range goes (a slab), and no top level built from it and no list that used it (until that
//! list is reset) holds it. A top level holds the buffers its bottom levels lie in ([`Holds`]):
//! the arena's block and the slabs.
//!
//! Translated programs that query a structure view (`larp_shader::emit::sites`) are bound
//! the host top level of the view's address ([`structure`]), or an empty top level of ours
//! when none was built there.
//!
//! The title's compacted-size asks are answered from the host structure's own post-build
//! information (emitted into a layer buffer at the build, copied into the title's destination
//! on the same list, which the layer puts back into title memory after the submission), and a
//! compaction copy compacts the host structure to the size in that layer buffer. On NVIDIA under
//! Wine a structure built with `ALLOW_UPDATE` is kept whole instead ([`kept_whole`]): its
//! compacted size is its full size, written by the CPU, and its compaction copy is a clone.
//! Without host ray tracing ([`ready`]: no hooks, or a device below tier 1.1) the calls make
//! nothing, the prebuild is the console library's own and the title's memory functions run as
//! they were ([`crate::bvh`]).
//!
//! Each host bottom level also has a copy of its triangles' positions in one pool buffer
//! ([`Range`]), written by a pass of ours ([`TRIANGLES`]) from the inputs its build reads, and
//! each host top level an array of one dword an instance: the pool offset of the copy of the
//! bottom level the instance names, or [`NONE`]. A replacement shader that declares them
//! (`shader_replace`, `positions` in its `.views`) reads both through root UAVs
//! ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
//!
//! **Memory where it is used.** The blocks of the title's structure memory and the positions'
//! pool are named by addresses that must not change, and are used in a small part of their
//! size: each is a reserved buffer whose memory is mapped chunk by chunk where it is used
//! (`crate::sparse`), made whole where that cannot be. What names bytes of one holds the span
//! of those bytes for as long as it does, so a chunk is not unmapped under it: a structure's
//! record ([`Structure`]), the top levels built over it ([`Holds`]), every list that builds into
//! it, copies from or into it, or binds a top level (the list's holds, until its reset), and a
//! view-heap slot that shows a top level ([`Shown`]); a range of the pool, which its holders
//! hold ([`Range`]). A list recorded before a fill's builds and run behind them traces
//! structures it holds no span of ([`structure`] binds the record of the build before): such a
//! list is of the frame of that fill, and the title gives a structure's memory back two fills
//! after its last request at the earliest,
//! so by then it has been submitted, and an unmapping goes behind everything
//! submitted. A chunk mapped again holds anything: every taker writes its bytes before anything
//! reads them (a build, a structure copy, the passes that write a copy of positions or an
//! instance array).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::askwhy::{Ask, Who};
use crate::host::{HostList, RtResource, host, transition, uav_barrier_for};
use crate::sparse::{Class, Span, Sparse};

mod compact;

/// The pool's size, `LARP_RT_POSITIONS_MB` (MiB, 1 to 4095: a pool offset is a dword),
/// default [`POOL_MB`]. The triangles alive are not known before a run counts them; the report
/// says the pool's most used.
fn pool_bytes() -> u64 {
    let mb = std::env::var("LARP_RT_POSITIONS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| (1..4096).contains(&mb))
        .unwrap_or(POOL_MB);
    mb << 20
}

/// [`pool_bytes`] by default. Not measured: the triangles alive (a copy is 36 bytes a
/// triangle). Host structures were 144.1 MB in one run and 229.4 MB in another.
const POOL_MB: u64 = 512;

/// The default pool chunk where it is a reserved buffer ([`Sparse`]): its ranges are taken first fit
/// ([`Runs`]), so what is in use lies low, and a chunk of several tiles is mapped in one go.
const POOL_CHUNK: u64 = 1 << 20;
/// Whole-tile backing steps for the same logical positions pool.
const POSITION_STEPS: [u64; 5] = [64 << 10, 128 << 10, 256 << 10, 512 << 10, POOL_CHUNK];

fn position_chunk_of(asked: Option<u64>) -> u64 {
    asked.and_then(|kb| kb.checked_mul(1 << 10))
        .filter(|bytes| POSITION_STEPS.contains(bytes))
        .unwrap_or(POOL_CHUNK)
}

/// The run's selected sparse backing granularity, not its logical pool capacity.
fn position_chunk() -> u64 {
    static CHOSEN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CHOSEN.get_or_init(|| {
        let asked = larp_core::switch::number::<u64>("LARP_RT_POSITIONS_STEP_KB");
        let chosen = position_chunk_of(asked);
        match asked {
            Some(kb) if chosen >> 10 == kb => {
                tracing::info!(step_kb = kb, "host ray tracing: requested sparse positions step (LARP_RT_POSITIONS_STEP_KB)");
            }
            Some(kb) => tracing::warn!(
                asked_kb = kb,
                step_kb = chosen >> 10,
                "LARP_RT_POSITIONS_STEP_KB: use a power of two from 64 to 1024; the default is kept"
            ),
            None => {}
        }
        chosen
    })
}

/// A chunk of a block of the title's structure memory where it is a reserved buffer: one tile
/// (where the title's allocators put a structure in a block was not read).
const BLOCK_CHUNK: u64 = 64 << 10;

/// The root UAV `u<SLOT_POOL> space1` of a replacement that declares positions: the pool
/// ([`Range`]), read only.
pub(crate) const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_INSTANCES + k> space1`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>` (in the pool, read only), beside the structure view `k`.
pub(crate) const SLOT_INSTANCES: u8 = larp_shader::emit::sites::SLOT_RTAS;

/// The structure view whose instance array root UAV `slot` is.
pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(SLOT_INSTANCES)?;
    (k < larp_shader::emit::sites::RTAS_VIEWS).then_some(usize::from(k))
}

/// Whether root UAV `slot` is one of the positions' ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

/// An instance array's dword for an instance whose bottom level has no copy.
const NONE: u32 = u32::MAX;

/// What the host side needs, made once: the device's ray-tracing interface, our passes,
/// the empty top level and the counters' buffer.
struct Ready {
    device: ID3D12Device5,
    decoded: Mutex<Vec<DecodeSlot<ID3D12Resource>>>,
    decode: Pass,
    positions: Pass,
    /// The empty top level (built and run before anything could bind it),
    /// and its cached GPU virtual address.
    empty: ID3D12Resource,
    empty_gpu: u64,
    /// The sites' counters (`larp_shader::emit::sites::RT_COUNTS` dwords), then the
    /// instance misses: written by shaders, read here, plus its cached GPU address.
    counts: ID3D12Resource,
    counts_gpu: u64,
    #[cfg(feature = "diagnostics")]
    counts_data: usize,
    copies: Copies,
}

/// The positions' pool and passes.
struct Copies {
    /// The pool, held for the process's life (the passes and binds use `gpu`): a reserved
    /// buffer mapped where its ranges lie ([`Range`]), or one made whole.
    pool: ID3D12Resource,
    gpu: u64,
    /// Our pass that writes a bottom level's copy ([`TRIANGLES`]).
    triangles: Pass,
    /// Our pass that copies a range of the pool to another ([`COPY`]).
    copy: Pass,
    /// [`INSTANCES`], which also writes the instance array.
    instances: Pass,
}

// SAFETY: D3D12 objects are free-threaded; `counts_data` is a persistent mapping only read.
unsafe impl Send for Ready {}
// SAFETY: as above.
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

/// [`Ready`], made at the first ask (from a builder hook, the prebuild's or the structure
/// memory's detour: no lock of the layer is held there, and making it runs a list of ours);
/// `None` without the builder's hooks or below ray-tracing tier 1.1.
fn ready() -> Option<&'static Ready> {
    if !crate::bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            let r = make_ready();
            if r.is_none() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            r
        })
        .as_ref()
}

/// [`Ready`] if it is made, without making it.
fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn make_ready() -> Option<Ready> {
    let _zone = larp_tracy::zone!("ray tracing: set-up");
    let host = host()?;
    let tier = crate::host::raytracing_tier(&host.device).unwrap_or(0);
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(tier = %crate::host::tier_text(tier), "host ray tracing: the device's ray-tracing tier");
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!("host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)");
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(&host.device, "quantised positions", POSITIONS, &POSITIONS_ROOT)?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: LARP_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(mb = size >> 20, "host ray tracing: on, the triangles' positions are copied into a pool");
    #[cfg(feature = "diagnostics")]
    let (counts, counts_data) = match counts_heap_for(true) {
        CountsHeap::CpuShared => {
            let (counts, data) = host.shared_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?;
            // SAFETY: the mapping of a buffer of that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, COUNTS_BYTES as usize) };
            (counts, data as usize)
        }
        CountsHeap::DeviceLocal => unreachable!(),
    };
    #[cfg(not(feature = "diagnostics"))]
    let counts = match counts_heap_for(false) {
        CountsHeap::DeviceLocal => host.uav_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?,
        CountsHeap::CpuShared => unreachable!(),
    };
    crate::host::name(&counts, || "host ray tracing counts".into());
    let empty = make_empty(host, &device)?;
    // SAFETY: live buffers owned by `Ready` for the process lifetime.
    let empty_gpu = unsafe { empty.GetGPUVirtualAddress() };
    let counts_gpu = unsafe { counts.GetGPUVirtualAddress() };
    Some(Ready {
        device,
        decoded: Mutex::new(Vec::new()),
        decode,
        positions,
        empty,
        empty_gpu,
        counts,
        counts_gpu,
        #[cfg(feature = "diagnostics")]
        counts_data,
        copies,
    })
}

/// The pool (in unordered access for good: it is written on some lists and read on others,
/// on both queues, and no list knows at its recording what state another left it in; a buffer
/// is promoted to it from the common state at its first use in a list) and its passes. The
/// pool is a reserved buffer ([`Sparse`], chunks of [`position_chunk`]): a run uses what its
/// triangles need of it, and its offsets stay where they are. Where one cannot be made it is
/// made whole.
fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let triangles = pass(device, "triangle positions", TRIANGLES, &TRIANGLES_ROOT)?;
    let copy = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(device, "instances with their copies", INSTANCES, &INSTANCES_ROOT)?;
    let sparse = Sparse::new(size, position_chunk(), D3D12_RESOURCE_STATE_COMMON, Class::Positions);
    let pool = match &sparse {
        Some(s) => {
            crate::host::note_buffer(BufferUse::Positions.name(), s.resource(), size);
            s.resource().clone()
        }
        None => {
            crate::sparse::whole(Class::Positions);
            buffer(size, BufferUse::Positions)?
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies { pool, gpu, triangles, copy, instances })
}

/// The first dwords of the counts buffer: the sites' counters, the instance misses, then the
/// samples of the committed hits (`larp_shader::emit::sites::SAMPLES_AT`).
const COUNT_DWORDS: u32 = larp_shader::emit::sites::SAMPLES_AT + larp_shader::emit::sites::SAMPLES;

/// The counts buffer has [`POSITION_COUNTS`] dwords from here: what a
/// replacement that reads positions counts (`shaders/replace/README.md`, "Ray tracing"): per
/// block b (0 to 3) at 3b lanes at the block's position test, lanes with positions, normals of
/// length 0; at 12 lanes at the facing test, lanes passing it. The replacement writes them at
/// byte 4 x this (34000), which its sources state (`RT_COUNTS_AT`); the dwords between
/// [`COUNT_DWORDS`] and it are unused.
pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

/// Dwords of the counts buffer.
const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;

/// Byte size of the counts buffer (`u252`).
const COUNTS_BYTES: u64 = (COUNTS_DWORDS as u64) * 4;

/// Heap selection for `Ready::counts` (`u252`).
///
/// Only `diagnostics` builds read `counts_data` on the CPU (every 5 s). Non-diagnostics
/// builds bind `counts` exclusively as a GPU root UAV, so allocating it in device-local
/// `DEFAULT` VRAM avoids PCIe L0 atomic serialization when full-screen RT replacement
/// shaders (6 V-buffer passes) and `INSTANCES` execute `InterlockedAdd` on `u252`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountsHeap {
    DeviceLocal,
    CpuShared,
}

const fn counts_heap_for(diagnostics: bool) -> CountsHeap {
    if diagnostics {
        CountsHeap::CpuShared
    } else {
        CountsHeap::DeviceLocal
    }
}

// ---- the pool ----

/// A range of the pool: a bottom level's copy of its triangles' positions, or a top level's
/// instance array. Its bytes go back to the pool when the last holder lets it go: the host
/// structure it belongs to, the top levels built while it was alive, and each list that wrote
/// or bound it (until that list is reset), as for a structure's buffer. Those are every list
/// that names its bytes (a pass that writes it, a copy from or into it, a bind of the top level
/// whose array it is or whose instances' copies it holds), so the range holds the span of its
/// bytes in a reserved pool ([`Span`]): they are mapped while it lives. A pass writes a copy or
/// an array before anything reads it, so a chunk mapped anew holds nothing that is read.
///
/// A copy: dword 0 the geometries G, dwords 1 to G the first triangle of each geometry, dword
/// G + 1 the triangles; from byte 4 (G + 2) 36 bytes a triangle, its three vertices' float3 in
/// the order of its indices, after the geometry's Transform3x4 (the bottom level's space). An
/// array: one dword an instance, in the top level's instance order: the pool offset of the
/// copy of the bottom level the instance names, or [`NONE`].
pub(crate) struct Range {
    at: u64,
    len: u64,
    /// A copy's triangles; 0 for an array.
    triangles: u64,
    array: bool,
    /// Its bytes' memory in a reserved pool ([`allocate`]); `None` in a whole one.
    span: Option<Span>,
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

/// Free runs of a range of bytes, taken first fit: offset to length, none touching another. The
/// positions' pool ([`Pool`]) and each buffer of the prebuilt structures ([`Slab`]) are one.
struct Runs(BTreeMap<u64, u64>);

impl Runs {
    /// `len` bytes, all free.
    fn new(len: u64) -> Runs {
        Runs(BTreeMap::from([(0, len)]))
    }

    /// The first free run of `len` bytes.
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &free) = self.0.iter().find(|e| *e.1 >= len)?;
        self.0.remove(&at);
        if free > len {
            self.0.insert(at + len, free - len);
        }
        Some(at)
    }

    /// `len` bytes at `at` free again, joined with the free runs beside them.
    fn give(&mut self, at: u64, len: u64) {
        let (mut from, mut n) = (at, len);
        if let Some((&before, &l)) = self.0.range(..at).next_back()
            && before + l == at
        {
            self.0.remove(&before);
            from = before;
            n += l;
        }
        if let Some(l) = self.0.remove(&(at + len)) {
            n += l;
        }
        self.0.insert(from, n);
    }

    /// Whole chunks touched by the live logical ranges, inferred from chunks entirely free.
    /// This does not include sparse idle retention or predict physical heap occupancy.
    #[cfg(any(test, feature = "diagnostics"))]
    fn live_chunk_bytes(&self, size: u64, step: u64) -> u64 {
        let chunks = size.div_ceil(step);
        let free: u64 = self.0.iter().map(|(&at, &len)| {
            let end = at + len;
            let first = at.div_ceil(step);
            let after = if end == size { chunks } else { end / step };
            after.saturating_sub(first)
        }).sum();
        (chunks - free) * step
    }
}

#[cfg(test)]
mod position_step_tests {
    use super::*;

    #[test]
    fn positions_step_accepts_only_documented_whole_tile_sizes() {
        assert_eq!(position_chunk_of(None), POOL_CHUNK);
        assert_eq!([64, 128, 256, 512, 1024].map(|kb| position_chunk_of(Some(kb))), POSITION_STEPS);
        for kb in [0, 1, 32, 63, 96, 1000, 1025, 2048, u64::MAX] {
            assert_eq!(position_chunk_of(Some(kb)), POOL_CHUNK, "{kb}");
        }
    }

    #[test]
    fn positions_live_footprint_dense_and_fragmented_aligned_ranges() {
        const MIB: u64 = 1 << 20;
        const TILE: u64 = 64 << 10;
        let size = 8 * MIB;
        let mut free = Runs::new(size);
        for i in 0..8 {
            assert_eq!(free.take(TILE), Some(i * MIB));
            assert_eq!(free.take(MIB - TILE), Some(i * MIB + TILE));
        }
        assert_eq!(POSITION_STEPS.map(|s| free.live_chunk_bytes(size, s)), [size; 5]);
        for i in 0..8 {
            free.give(i * MIB + TILE, MIB - TILE);
        }
        assert_eq!(POSITION_STEPS.map(|s| free.live_chunk_bytes(size, s)),
            [8 * TILE, 16 * TILE, 32 * TILE, 64 * TILE, 128 * TILE]);
        // All the survivors keep their coarse chunks live; releasing the rest only changes
        // the finer live footprint. Returning a range entirely frees its chunk(s).
        free.give(3 * MIB, TILE);
        assert_eq!(POSITION_STEPS.map(|s| free.live_chunk_bytes(size, s)),
            [7 * TILE, 14 * TILE, 28 * TILE, 56 * TILE, 112 * TILE]);
        // First fit reuses the lowest hole at its original start; no offset or pool limit
        // depends on the chosen sparse step. It can share the original coarse chunk again.
        assert_eq!(free.take(TILE), Some(TILE));
        assert_eq!(POSITION_STEPS.map(|s| free.live_chunk_bytes(size, s)),
            [8 * TILE, 14 * TILE, 28 * TILE, 56 * TILE, 112 * TILE]);
    }

    #[test]
    fn positions_live_footprint_matches_independent_tile_oracle() {
        const TILE: u64 = 64 << 10;
        const CELLS: u64 = 12;
        let size = 16 * TILE;
        for mask in 0u32..1 << CELLS {
            let mut free = Runs::new(size);
            for cell in 0..CELLS {
                assert_eq!(free.take(TILE), Some(cell * TILE));
            }
            for cell in 0..CELLS {
                if mask & (1 << cell) == 0 {
                    free.give(cell * TILE, TILE);
                }
            }
            for step in POSITION_STEPS {
                let touched = (0..size / step).filter(|chunk| {
                    (0..CELLS).any(|cell| mask & (1 << cell) != 0 && cell * TILE / step == *chunk)
                }).count() as u64;
                assert_eq!(free.live_chunk_bytes(size, step), touched * step, "mask {mask:#x}, step {step}");
            }
        }
        // Split a live logical range within a tile: a free subrange does not free
        // a chunk shared by another live range.
        let mut free = Runs::new(TILE);
        assert_eq!(free.take(16), Some(0));
        assert_eq!(free.take(16), Some(16));
        free.give(0, 16);
        assert_eq!(free.live_chunk_bytes(TILE, TILE), TILE);
        free.give(16, 16);
        assert_eq!(free.live_chunk_bytes(TILE, TILE), 0);
        assert_eq!(free.take(16), Some(0));
        assert_eq!(free.live_chunk_bytes(TILE, TILE), TILE);
    }
}

/// The pool's ranges: free ones by offset, and what is in use (for the report).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Pool {
    size: u64,
    /// The pool's buffer where it is reserved.
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    used: u64,
    most: u64,
    copies: u64,
    copy_bytes: u64,
    triangles: u64,
    arrays: u64,
    array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    /// The first free range of `len` bytes (a multiple of 16).
    fn take(&mut self, len: u64, triangles: u64, array: bool) -> Option<Range> {
        let at = self.free.take(len)?;
        self.used += len;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += len;
        } else {
            self.copies += 1;
            self.copy_bytes += len;
            self.triangles += triangles;
        }
        Some(Range { at, len, triangles, array, span: None })
    }

    /// `r`'s bytes free again, joined with the free ranges beside them.
    fn give(&mut self, r: &Range) {
        self.free.give(r.at, r.len);
        self.used -= r.len;
        if r.array {
            self.arrays -= 1;
            self.array_bytes -= r.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= r.len;
            self.triangles -= r.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// The pool's ranges (taken inside [`map`]'s lock where both are held, never the reverse; the
/// reserved pool's lock, `crate::sparse`, is taken after this one, never before).
fn ranges() -> std::sync::MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A range of `len` bytes (on 16), or `None` when the pool has no room. In a reserved pool the
/// range takes the span of its bytes now (memory for its chunks that have none): where no heap
/// memory can be had it is refused as with no room.
fn allocate(len: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let len = len.max(16).next_multiple_of(16);
    let (taken, sparse) = {
        let mut p = ranges();
        let p = p.as_mut()?;
        (p.take(len, triangles, array), p.sparse.clone())
    };
    // (a range refused here drops, outside the pool's lock, and gives its bytes back)
    let r = taken.and_then(|mut r| {
        if let Some(s) = &sparse {
            r.span = Some(s.span(r.at, r.len)?);
        }
        Some(Arc::new(r))
    });
    if r.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    r
}

/// The triangles of a geometry as the host builds it (D3D12's primitive indices run below it).
fn triangles_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { d.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

/// The bytes of a copy of `geometries`, with their triangles.
fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries.iter().map(|g| u64::from(triangles_of(g))).sum();
    (4 * (geometries.len() as u64 + 2) + 36 * triangles, triangles)
}

/// Positions' counts ([`POS`]): copies written (and of them in their own range again), their
/// triangles, copies refused (no room), copies of a copy, instance arrays written, arrays
/// refused (no room: the top level gets no host structure), and (diagnostics builds, counted
/// on the CPU from the instance descriptions the call read) instances whose bottom level has a
/// copy and instances whose bottom level has a host structure without one.
const X_WRITTEN: usize = 0;
const X_IN_PLACE: usize = 1;
const X_TRIANGLES: usize = 2;
const X_REFUSED: usize = 3;
const X_COPIED: usize = 4;
const X_ARRAYS: usize = 5;
const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
const X_WITHOUT: usize = 8;
/// Instance arrays made anew at another place for a top level that had one ([`instance_array`]).
const X_ARRAYS_MOVED: usize = 9;
static POS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The empty top level, built on a list of ours and run now.
///
/// On an Intel card under Windows (`crate::host::is_intel`) it and its scratch are committed
/// buffers of their own, not places in a heap of ours; a UAV barrier follows the build, the
/// list holds the structure too, and the build has run before this returns
/// (`crate::host::settle_for_fence`): every query that finds no top level of the title's
/// traces this one, from the first world frame on. From MaxiMaster3557's cnf-larp-arc-b580
/// (`1474ba18`), one of the changes a B580 no longer hung with (#2246). Every other host
/// makes and builds it as before.
fn make_empty(host: &'static crate::host::Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let intel = crate::host::is_intel();
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: plain inputs, no descriptions.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    let (structure, scratch) = if intel {
        (
            committed_buffer(
                info.ResultDataMaxSizeInBytes,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                "ray tracing structure",
            )?,
            committed_buffer(
                info.ScratchDataSizeInBytes.max(256),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "ray tracing scratch",
            )?,
        )
    } else {
        let structure = buffer(info.ResultDataMaxSizeInBytes, BufferUse::Structure("ray tracing structure"))?;
        let scratch = buffer(info.ScratchDataSizeInBytes.max(256), BufferUse::Scratch)?;
        (structure, scratch)
    };
    crate::host::name(&structure, || "host ray tracing: the empty top level".into());
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    // SAFETY: an open list of ours and live buffers.
    unsafe {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&desc, None);
        if intel {
            list.list.ResourceBarrier(&[uav_barrier_for(&structure)]);
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(&list);
        }
    }
    list.keep(&scratch);
    if intel {
        list.keep(&structure);
    }
    list.close();
    host.execute(&[&list]);
    if intel {
        crate::host::settle_for_fence();
    }
    Some(structure)
}

#[derive(Clone, Copy)]
enum BufferUse {
    Structure(&'static str),
    Positions,
    KeptIndices,
    Scratch,
    DecodedInputs,
    Instances,
}

impl BufferUse {
    fn kind(self, split: bool) -> crate::heaps::Kind {
        use crate::heaps::Kind;
        match self {
            Self::Scratch | Self::DecodedInputs | Self::Instances if split => Kind::Brief,
            _ => Kind::Card,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Structure(what) => what,
            Self::Positions => "ray tracing positions' pool",
            Self::KeptIndices => "ray tracing kept indices",
            Self::Scratch => "ray tracing scratch",
            Self::DecodedInputs => "ray tracing decoded inputs",
            Self::Instances => "ray tracing instances",
        }
    }
}

#[cfg(test)]
mod card_split_tests {
    use super::BufferUse;
    use crate::heaps::Kind;

    #[test]
    fn card_split_only_separates_per_build_buffers_when_enabled() {
        for (split, expected) in [(false, Kind::Card), (true, Kind::Brief)] {
            for usage in [BufferUse::Scratch, BufferUse::DecodedInputs, BufferUse::Instances] {
                assert_eq!(usage.kind(split), expected, "{}", usage.name());
            }
            for usage in [BufferUse::Structure("AS"), BufferUse::Positions, BufferUse::KeptIndices] {
                assert_eq!(usage.kind(split), Kind::Card, "{}", usage.name());
            }
        }
    }
}

/// A device-local RT buffer, committed if placement fails or it exceeds the piece limit.
#[track_caller]
fn buffer(size: u64, usage: BufferUse) -> Option<ID3D12Resource> {
    let host = host()?;
    let kind = usage.kind(crate::heaps::card_split());
    let what = usage.name();
    let requested_state = match usage {
        BufferUse::Structure(_) => D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        _ => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    };
    let state = crate::heaps::placed_buffer_initial_state(kind, requested_state);
    // A piece of a heap of ours (`crate::heaps`): a build writes its
    // structure and uses its scratch as it likes, and the decoded inputs and
    // instance arrays are written before the build reads them.
    if let Some(made) = crate::heaps::buffer(
        &host.device,
        kind,
        crate::hostmem::Pool::RayTracing,
        size.max(256).next_multiple_of(256),
        state,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    ) {
        crate::host::note_buffer(what, &made, size);
        return Some(made);
    }
    committed_buffer(size, state, what)
}

/// A committed device-local buffer for ray tracing (`crate::hostmem::Pool::RayTracing`).
#[track_caller]
fn committed_buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    let host = host()?;
    crate::made::at(what, size);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    let r = unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    };
    match r {
        Ok(()) => made.inspect(|b| {
            crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, b);
            crate::host::note_buffer(what, b, size);
        }),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}

// ---- counts ----

static TIER: AtomicU64 = AtomicU64::new(0);

const C_BUILDS: usize = 0;
const C_UPDATES: usize = 1;
const C_REHYDRATES: usize = 2;
const C_COPIES: usize = 3;
const C_UPDATE_WITHOUT: usize = 4;
const C_TOPS: usize = 5;
const C_FREED: usize = 6;
const C_FREED_OTHER: usize = 7;
const C_COPY_WITHOUT: usize = 8;
const C_NO_MEMORY: usize = 9;
const C_NO_LIST: usize = 10;
const C_IN_PLACE: usize = 11;
const C_DECODED: usize = 12;
/// Geometries of vertex format 16 decoded, and their vertices.
const C_POSITIONS: usize = 13;
const C_POSITION_VERTICES: usize = 14;
/// The title's build, rehydrate and copy calls.
const C_CALL_BUILDS: usize = 15;
const C_CALL_REHYDRATES: usize = 16;
const C_CALL_COPIES: usize = 17;
/// Copies in the compacting mode made as host compactions, and their bytes before
/// and after; such copies made as clones because the source was built without
/// ALLOW_COMPACTION, or because its compacted size was not read back yet; copies of a mode
/// other than clone and compact (made as clones).
const C_COMPACTED: usize = 18;
const C_COMPACTED_FROM: usize = 19;
const C_COMPACTED_TO: usize = 20;
const C_COMPACT_UNFLAGGED: usize = 21;
const C_COMPACT_UNREAD: usize = 22;
const C_COPY_OTHER_MODE: usize = 23;
/// The title's post-build asks for a compacted size, the ones given (copied into
/// its destination), the ones of a structure built without ALLOW_COMPACTION, the ones whose
/// destination has no copy the title reads back (none, the GPU's own memory, a buffer
/// object's upload); asks of another info type.
const C_POST_ASKED: usize = 24;
const C_POST_GIVEN: usize = 25;
const C_POST_UNFLAGGED: usize = 26;
const C_POST_NO_COPY: usize = 27;
const C_POST_OTHER_TYPE: usize = 28;
/// Compacted-size asks of a structure built with ALLOW_COMPACTION whose call's
/// post-build buffer could not be made.
const C_POST_NO_BUFFER: usize = 29;
/// Geometry transforms put in lists' upload memory at the title's call ([`place_transforms`]).
const C_TRANSFORMS: usize = 30;
/// The title's prebuilds answered with the host's sizes, of a bottom level and of a top level;
/// answered by the console library (no host ray tracing); given a stream description.
const C_PREBUILD_BOTTOM: usize = 31;
const C_PREBUILD_TOP: usize = 32;
const C_PREBUILD_CONSOLE: usize = 33;
const C_PREBUILD_STREAM: usize = 34;
/// Structures ended with the streamed memory their title address lies in ([`released`]), and
/// of them those that lay in no [`Slab`] (made by no rehydrate: none is expected there);
/// rehydrates at an address where a structure stands ([`rehydrated`]); instances of a top-level
/// build naming a structure ended with its memory (diagnostics builds, [`count_instances`]);
/// [`Slab`]s made and released.
const C_ENDED_WITH_MEMORY: usize = 35;
const C_ENDED_UNLEASED: usize = 36;
const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
const C_NAMED_ENDED: usize = 38;
const C_SLABS_MADE: usize = 39;
const C_SLABS_RELEASED: usize = 40;
/// The title's structure memory ([`block`], [`freed`]): blocks made as host buffers,
/// released at the title's free, made by the title's own function (no buffer could be made);
/// builds and copies refused because the host's size is larger than the range the title gave
/// them, and because their address is in no range the title handed out of a block of ours;
/// frees of an address that is neither a range the arena handed out nor a block; buffers kept
/// aside for meeting streamed memory's range.
const C_BLOCKS_MADE: usize = 41;
const C_BLOCKS_RELEASED: usize = 42;
const C_BLOCKS_TITLE: usize = 43;
const C_LARGER: usize = 44;
const C_UNPLACED: usize = 45;
const C_FREED_NEITHER: usize = 46;
const C_ASIDE: usize = 47;
/// Builds refused for their scratch ([`title_scratch`]): the description names none, the
/// address is in no memory the card owns, the range is smaller than the host's need, the host
/// address is not on 256 bytes.
const C_SCRATCH_NONE: usize = 48;
const C_SCRATCH_NOT_OWNED: usize = 49;
const C_SCRATCH_SHORT: usize = 50;
const C_SCRATCH_UNALIGNED: usize = 51;
/// Updates of a structure whose update before left another compacted size than its full
/// build's ([`Structure::resized`]).
const C_UPDATE_RESIZED: usize = 52;
/// Copies in the compacting mode made as clones because the source is kept whole
/// ([`kept_whole`]).
const C_COMPACT_WHOLE: usize = 53;
/// Packed index buffers an update took from its structure's full build ([`Kept`]), not decoded.
const C_DECODES_KEPT: usize = 54;
/// Updates given no compacted size: their structure is not compacted again and the title asks
/// none ([`takes_size`]).
const C_UPDATE_UNSIZED: usize = 55;
#[cfg(feature = "diagnostics")]
const C_REBUILD_SCRATCH: usize = 56;
/// Refusals of a build by [`Refusal`], from here; then prebuilds answered 0, by [`Refusal`],
/// from [`C_PREBUILD_ZERO`].
const C_REFUSED: usize = 57;
/// Structure buffers made before streamed memory's range was reserved that meet it
/// ([`window_opened`]; a total, not a count since the last report).
static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] = [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

/// Per program of the site table (`larp_shader::emit::sites::program`): its structure
/// views bound to a host top level, to the empty one, its dispatches dropped before the host
/// side was ready, and its dispatches bound with its walks.
const P_BOUND_HOST: usize = 0;
const P_BOUND_EMPTY: usize = 1;
const P_DROPPED: usize = 2;
const P_WALKS_BOUND: usize = 3;
static P: [[AtomicU64; 4]; larp_shader::emit::sites::PROGRAMS] =
    [const { [const { AtomicU64::new(0) }; 4] }; larp_shader::emit::sites::PROGRAMS];

/// The same counts (the first three) for each program outside the table whose structure
/// views its replacement declares (`shader_replace`, `<hash>.<stage>.views`), by hash, since
/// the last report.
#[cfg(feature = "diagnostics")]
static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

/// Counts `what` for the program with this hash (as logs name it): in [`P`] if it is in the
/// table, else (diagnostics builds) in [`DECLARED`]: a structure slot outside the table is
/// one a replacement declares.
fn count(hash: &str, what: usize) {
    if let Some(k) = u64::from_str_radix(hash, 16).ok().and_then(larp_shader::emit::sites::program) {
        P[k][what].fetch_add(1, Ordering::Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if what < 3 {
        let mut d = DECLARED.lock().unwrap_or_else(|e| e.into_inner());
        match d.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1[what] += 1,
            None => {
                let mut n = [0; 3];
                n[what] = 1;
                d.push((hash.to_owned(), n));
            }
        }
    }
}
/// Peak bytes of layer scratch in one call, including bottom-level rebuilds.
static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);

/// Why a structure gets no host structure. Those [`header`] and [`describe`] find (a format, a
/// stride, procedural, the layout, a description that cannot be read) are of the description
/// alone, and the prebuild answers 0 for them; the others only a build's buffers show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    VertexFormat,
    IndexFormat,
    /// A stride that is not a multiple of the vertex format's component (the description), or
    /// a buffer's host address that is not on its element's size (the build).
    Alignment,
    /// A vertex, index or instance buffer with no host copy.
    NoCopy,
    Procedural,
    /// Descriptions through an array of pointers.
    Layout,
    /// A description that cannot be read.
    Unreadable,
    /// Vertex format 16 whose header (the 32 bytes before the vertex buffer) is not readable
    /// title memory.
    Header,
}

impl Refusal {
    const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }

    /// A build refused.
    fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// A prebuild answered 0.
    fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}

// ---- the map ----

/// The layer's record of a host structure, by its name in [`MAP`].
struct Structure {
    /// The buffer it lies in: the [`Block`] of the title's structure memory its name lies in, or
    /// its [`Slab`]'s ([`lease`](Structure::lease)).
    resource: ID3D12Resource,
    /// Its card address: its name for one the title allocates, its range's for a prebuilt one.
    gpu: u64,
    /// The host's size of it.
    size: u64,
    /// Its range of a [`Slab`]: a prebuilt structure's (made by a rehydrate). `None`: one the
    /// title allocates.
    lease: Option<Arc<Lease>>,
    /// One the title allocates in a reserved [`Block`]: the span of its bytes ([`placed`]), held
    /// by the record, the top levels built over it ([`Holds`]) and every list and heap slot that
    /// names it. `None` in a slab or a block made whole.
    span: Option<Arc<Span>>,
    top: bool,
    /// Built with `ALLOW_UPDATE`.
    updatable: bool,
    /// Host build flags (without `PERFORM_UPDATE`) used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    build_flags: u32,
    /// Stable signature of the geometry/instance layout used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    geom_sig: u64,
    /// A top level: the bottom levels alive when it was built (what its instances may name).
    holds: Option<Arc<Holds>>,
    /// A bottom level's copy of its positions, a top level's instance
    /// array (none for a bottom level whose copy was refused, or with no triangles).
    range: Option<Arc<Range>>,
    /// A top level: the copies of the bottom levels alive when it was built.
    ranges: Option<Arc<Ranges>>,
    /// Built with `ALLOW_COMPACTION` (a clone keeps the flag; a compacted structure is not
    /// compacted again).
    compactable: bool,
    /// Where the card (the CPU for one kept whole, [`kept_whole`]) writes the compacted size of
    /// the full build it stands on (a [`PostBuild`] and its qword), kept through its updates:
    /// the size the title is given (only a full build asks) and sizes a compaction copy's
    /// destination from.
    compacted: Option<(Arc<PostBuild>, u32)>,
    /// An updated structure: where the card (or the CPU) writes its newest update's compacted
    /// size.
    updated: Option<(Arc<PostBuild>, u32)>,
    /// A bottom level built with `ALLOW_UPDATE`: its packed index buffers as its full build
    /// decoded them, which its updates take ([`Kept`]). A copy keeps its source's.
    indices: Option<Arc<Kept>>,
}

/// A bottom level's packed index buffers decoded at its full build, kept for its updates: an
/// update's indices are its build's (D3D12 lets an update change positions, transforms and
/// instances only; Vulkan, which vkd3d builds through, requires the same index values), so an
/// update reads these instead of decoding the same indices again every time.
struct Kept<R = ID3D12Resource> {
    resource: R,
    /// Each decoded geometry: (geometry, card address of its indices, triangles, corner swap).
    at: Vec<(usize, u64, u32, bool)>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}
// SAFETY: as above.
unsafe impl Sync for Kept {}

impl Kept {
    /// Whether these are the indices `decodes` would make: the same geometries, triangle
    /// counts and corner swaps (the indices themselves are the title's promise for an update).
    fn takes(&self, decodes: &[(usize, (u64, u64), u32, bool, u32)]) -> bool {
        same_decodes(&self.at, decodes)
    }
}

/// [`Kept::takes`] of kept indices `at`.
fn same_decodes(at: &[(usize, u64, u32, bool)], decodes: &[(usize, (u64, u64), u32, bool, u32)]) -> bool {
    at.len() == decodes.len() && at.iter().zip(decodes).all(|(k, d)| k.0 == d.0 && k.2 == d.2 && k.3 == d.3)
}

impl Structure {
    /// The qword of `slot` as the card wrote it (the CPU, for one kept whole: [`kept_whole`]);
    /// 0 until then (volatile: the card writes it behind the CPU's back).
    fn qword(slot: &(Arc<PostBuild>, u32)) -> u64 {
        // SAFETY: the mapping of a buffer of at least `slot + 1` qwords, alive while `post` is;
        // the card, or the CPU before the structure is put, writes it whole.
        unsafe { std::ptr::read_volatile(slot.0.data.cast::<u64>().add(slot.1 as usize)) }
    }

    /// The size a compaction copy recorded now compacts it to, if the card has written it: not
    /// 0 and no more than the structure. The copy reads the structure as its newest update left
    /// it: that update's compacted size once the card has run the update, else its full
    /// build's. The title compacts two fills after the build and updates the structure every
    /// fill in between, so the copy is recorded before the card has run the last update; the
    /// build's size is written whenever the title has read it (its readback is that qword, put
    /// into title memory after the list that wrote it has run, [`size_copied`]). D3D12 keeps an
    /// update's bytes ("the memory requirement for the output acceleration structure is the
    /// same as in the input") and does not say an update keeps the compacted size; the title
    /// takes it to, sizing the copy's destination from the build's. An update's size, written,
    /// that is larger than that range refuses the copy, counted ([`placed`]); one the card
    /// writes after the copy's recording is not seen here, and the card's copy takes that size:
    /// whether updates change it at all is counted ([`Structure::resized`]). Not read for one
    /// kept whole ([`kept_whole`]): its compaction copy is a clone.
    fn compacted_size(&self) -> Option<u64> {
        let n = [&self.updated, &self.compacted].into_iter().flatten().map(Self::qword).find(|&n| n != 0)?;
        (n <= self.size).then_some(n)
    }

    /// Its newest update's compacted size, written, is not its full build's.
    fn resized(&self) -> bool {
        let written = |slot: &Option<(Arc<PostBuild>, u32)>| slot.as_ref().map(Self::qword).filter(|&n| n != 0);
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

/// A layer buffer the host builds of one call write their compacted sizes into
/// (D3D12 post-build information), a qword a structure built with `ALLOW_COMPACTION`: mapped,
/// zero until the card has written it (or the CPU, for one kept whole: [`kept_whole`]). Held
/// by the structures whose sizes it has (read at a compaction copy) and by the list that
/// writes it.
struct PostBuild {
    resource: ID3D12Resource,
    data: *mut u8,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping, read volatile: the
// CPU zeroes it before it is shared ([`post_build`]), the card writes the qwords it is asked
// for, and the CPU a qword under the map's lock before its structure is put ([`record_jobs`]).
unsafe impl Send for PostBuild {}
// SAFETY: as above.
unsafe impl Sync for PostBuild {}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Structure {}

/// The host structures by name, in address order: a card address in a [`Block`] for one the
/// title allocates, a title address of streamed memory for a prebuilt one (the two never meet:
/// [`structure_buffer`]). A range of streamed memory taken back finds the prebuilt structures
/// named in it ([`released`]); a block released, the structures in it ([`freed`]).
static MAP: std::sync::RwLock<Option<BTreeMap<u64, Structure>>> = std::sync::RwLock::new(None);

/// The last answer of each post-build slot of the title's staging buffer (its
/// address): the layer buffer holding the compacted size and where in its mapping. The title
/// numbers the slots from 0 in every build call, so at most its per-call limit of them exist.
static SLOTS: Mutex<BTreeMap<u64, (Arc<PostBuild>, usize)>> = Mutex::new(BTreeMap::new());

/// The title copies `len` bytes from `from` to `to` on `l` (its `CopyBufferRegion`). True if
/// `from` is a post-build slot the host answered ([`give_sizes`]): the title's copy of a
/// compacted size into the entry's readback buffer, which its CPU reads through `Map`
/// (`tex_readback_first_qword_q`). The host's size is stored at `to` when this list has run, in
/// place of the copy (the slot's bytes in title memory are not the answer when the copy is
/// recorded).
pub(crate) fn size_copied(l: &HostList, to: usize, from: usize, len: u64) -> bool {
    if len != 8 {
        return false;
    }
    let Some((post, at)) = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get(&(from as u64)).cloned() else {
        return false;
    };
    l.defer_write(to as *mut u8, crate::queue::Written::Mapped(at), 8);
    l.hold(Box::new(post));
    C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
    true
}

fn map() -> std::sync::RwLockWriteGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn map_read() -> std::sync::RwLockReadGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.read().unwrap_or_else(|e| e.into_inner())
}

/// Changes of what a top level's instance pass reads of the bottom levels in [`MAP`] (their
/// name, card address, buffer and copy), counted under the map's lock: [`live`] makes its
/// table again only after one.
static BOTTOMS: AtomicU64 = AtomicU64::new(1);

/// What the instance pass reads of a bottom level, with the chunks of its span (what a top
/// level built over it holds of its memory); `None` for a top level.
#[allow(clippy::type_complexity)]
fn bottom(s: &Structure) -> Option<(u64, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!s.top).then(|| {
        (
            s.gpu,
            s.resource.as_raw() as usize,
            s.range.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
            s.span.as_ref().map(|p| p.chunks()),
        )
    })
}

/// Maps `s` at `at`.
fn put(m: &mut BTreeMap<u64, Structure>, at: u64, s: Structure) {
    let new = bottom(&s);
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&at));
    let old = m.insert(at, s);
    if new != old.as_ref().and_then(bottom) {
        bottom_changed(at);
    }
}

/// Takes the structure mapped at `at` out.
fn gone(m: &mut BTreeMap<u64, Structure>, at: u64) -> Option<Structure> {
    m.remove(&at).inspect(|s| note_removed(at, s))
}

fn note_removed(at: u64, s: &Structure) {
    if !s.top {
        bottom_changed(at);
    }
}

/// The title addresses that [`live`] makes the table of at once. The title
/// streams a bottom level in or out in most frames of a drive, and making the
/// whole table again for it walked every bottom level of the world and took a
/// reference on what each holds.
const LIVE_PAGE: u64 = 4 << 20;

/// The pages ([`LIVE_PAGE`]) with a bottom level that changed since [`live`]
/// last made its table, marked under the map's write lock.
static CHANGED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// What the instance pass reads of the bottom level at `at` changed, or it
/// came or went. The caller holds the map's write lock.
fn bottom_changed(at: u64) {
    CHANGED.lock().unwrap_or_else(|e| e.into_inner()).insert(at / LIVE_PAGE);
    BOTTOMS.fetch_add(1, Ordering::Relaxed);
}

/// Makes the pages `changed` of `made` again from the map `m`, by `make`. A
/// page that `make` finds nothing in is left out.
fn remake_pages<V, P>(
    made: &mut BTreeMap<u64, P>,
    m: &BTreeMap<u64, V>,
    changed: BTreeSet<u64>,
    make: impl Fn(std::collections::btree_map::Range<'_, u64, V>) -> Option<P>,
) {
    for page in changed {
        let first = page * LIVE_PAGE;
        match make(m.range(first..=first + (LIVE_PAGE - 1))) {
            Some(p) => made.insert(page, p),
            None => made.remove(&page),
        };
    }
}

fn take_structures(m: &mut BTreeMap<u64, Structure>, range: std::ops::Range<u64>) -> Vec<(u64, Structure)> {
    m.extract_if(range, |_, _| true).inspect(|(at, s)| note_removed(*at, s)).collect()
}

/// Appends bottom-level entries and their optional holds. The table and offsets have one
/// item per bottom level; the hold lists and ranges contain only present values.
fn live_parts<'a, I, B, L, S, R>(
    items: I,
    count: usize,
    buffer_key: impl Fn(&B) -> usize,
) -> (Vec<u64>, Vec<u32>, Vec<B>, Vec<L>, Vec<S>, Vec<R>)
where
    I: IntoIterator<
        Item = (
            bool,
            u64,
            u64,
            u32,
            &'a B,
            Option<&'a L>,
            Option<&'a S>,
            Option<&'a R>,
        ),
    >,
    B: Clone + 'a,
    L: Clone + 'a,
    S: Clone + 'a,
    R: Clone + 'a,
{
    let mut table = Vec::with_capacity(count * 2);
    let mut offsets = Vec::with_capacity(count);
    let mut buffers = Vec::new();
    let mut held_buffers = crate::host::FastSet::with_capacity_and_hasher(count, Default::default());
    let mut leases = Vec::with_capacity(count);
    let mut spans = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for (top, address, gpu, offset, buffer, lease, span, range) in items {
        if top {
            continue;
        }
        table.extend_from_slice(&[address, gpu]);
        offsets.push(offset);
        // Hold a buffer shared by several BLASes (a slab, or the arena's block) once,
        // without AddRef/Release for each BLAS in it.
        if held_buffers.insert(buffer_key(buffer)) {
            buffers.push(buffer.clone());
        }
        if let Some(lease) = lease {
            leases.push(lease.clone());
        }
        if let Some(span) = span {
            spans.push(span.clone());
        }
        if let Some(range) = range {
            ranges.push(range.clone());
        }
    }
    (table, offsets, buffers, leases, spans, ranges)
}

/// The bottom levels alive, as a top level's instance pass reads them: the table of (name,
/// card address) in the order of the names (the two equal for a structure the title
/// allocates; the pass puts a prebuilt one's card address in place of its title address),
/// beside each entry the pool offset of its copy, what a top level built from the table holds
/// ([`Holds`]), and the copies' ranges.
struct Live {
    table: Vec<u64>,
    offsets: Vec<u32>,
    holds: Arc<Holds>,
    ranges: Arc<Ranges>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Live {}
// SAFETY: as above.
unsafe impl Sync for Live {}

/// The copies' ranges of the bottom levels, by [`LivePage`].
type Ranges = Vec<Arc<Vec<Arc<Range>>>>;

/// The part of [`Live`] of one [`LIVE_PAGE`] of title addresses.
struct LivePage {
    table: Vec<u64>,
    offsets: Vec<u32>,
    holds: Arc<PageHolds>,
    ranges: Arc<Vec<Arc<Range>>>,
}

impl LivePage {
    /// Of the structures of one page, in the order of title addresses; `None`
    /// where no bottom level is among them.
    fn of(entries: std::collections::btree_map::Range<'_, u64, Structure>) -> Option<LivePage> {
        let count = entries.clone().filter(|(_, s)| !s.top).count();
        if count == 0 {
            return None;
        }
        let items = entries.map(|(&address, s)| {
            (
                s.top,
                address,
                s.gpu,
                s.range.as_ref().map_or(NONE, |r| r.at as u32),
                &s.resource,
                s.lease.as_ref(),
                s.span.as_ref(),
                s.range.as_ref(),
            )
        });
        let (table, offsets, buffers, leases, spans, ranges) = live_parts(items, count, |r| r.as_raw() as usize);
        Some(LivePage { table, offsets, holds: Arc::new(PageHolds { buffers, leases, spans }), ranges: Arc::new(ranges) })
    }
}

/// The last [`Live`] made, the count of [`BOTTOMS`] it was made at, and its pages.
struct KeptLive {
    live: Option<(u64, Arc<Live>)>,
    pages: BTreeMap<u64, LivePage>,
}

/// [`Live`]s made, for the report.
static TABLES: AtomicU64 = AtomicU64::new(0);

static LIVE: Mutex<KeptLive> = Mutex::new(KeptLive { live: None, pages: BTreeMap::new() });

/// The bottom levels alive now ([`Live`]): the one made last while no bottom level changed
/// since, else joined here from its pages, of which those that changed are made again (the
/// map is locked for the reading of their entries only).
fn live() -> Arc<Live> {
    let mut kept = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let kept = &mut *kept;
    let at = {
        let m = map_read();
        let at = BOTTOMS.load(Ordering::Relaxed);
        if let Some((made_at, live)) = kept.live.as_ref()
            && *made_at == at
        {
            return live.clone();
        }
        // The map's lock is held, so no change is marked between the count and this.
        let changed = std::mem::take(&mut *CHANGED.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(m) = m.as_ref() {
            remake_pages(&mut kept.pages, m, changed, LivePage::of);
        }
        at
    };
    let count = kept.pages.values().map(|p| p.offsets.len()).sum();
    let (mut table, mut offsets) = (Vec::with_capacity(count * 2), Vec::with_capacity(count));
    for page in kept.pages.values() {
        table.extend_from_slice(&page.table);
        offsets.extend_from_slice(&page.offsets);
    }
    let live = Arc::new(Live {
        table,
        offsets,
        ranges: Arc::new(kept.pages.values().map(|p| p.ranges.clone()).collect()),
        holds: Arc::new(Holds { pages: kept.pages.values().map(|p| p.holds.clone()).collect() }),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    kept.live = Some((at, live.clone()));
    live
}

/// What a top level holds of the bottom levels alive when it was built ([`Live`]): the buffers
/// they lie in, each once (the arena's [`Block`], the [`Slab`]s), the prebuilt ones'
/// ranges ([`Lease`]) and the spans of the others' bytes in a reserved block ([`Span`]), so
/// that no buffer a top level's instances may name is released, no slab range is another
/// structure's, and no chunk of a bottom level's memory is unmapped, while the top level stands
/// or a list that built or used it is not reset (a top-level build may read its bottom levels).
/// (A range of the arena is the title's to hand out again, by its own order.)
struct Holds {
    #[allow(dead_code)]
    pages: Vec<Arc<PageHolds>>,
}

/// The [`Holds`] of the bottom levels of one [`LIVE_PAGE`].
struct PageHolds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PageHolds {}
// SAFETY: as above.
unsafe impl Sync for PageHolds {}

/// What a top level holds, held by a list as one thing.
struct Held(#[allow(dead_code)] Arc<Holds>);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Held {}

/// `list` keeps what a top level holds until it is reset: the set once, whatever its
/// length. With it the list notes, for the order between the host queues, that it reads the
/// buffers of the bottom levels ([`keep_holds_noting`]).
fn keep_holds(list: &HostList, holds: &Arc<Holds>) {
    keep_holds_noting(list, holds, crate::host::narrow_rt_order());
}

/// [`keep_holds`]. `narrow` ([`crate::host::narrow_rt_order`]): the list notes the buffers
/// as read, at its first sight of the set like the hold (both last until the list is reset).
/// The set is of all the bottom levels alive when the top level's instance pass made its
/// instances' addresses ([`Live`]; an instance that names any other is given none). For the
/// top level's build, which reads the bottom levels at those addresses, it is all it reads.
/// For a trace it is not: the list traces the top level as it is when it runs
/// ([`RtResource::BottomLevels`], which [`note_top_bound`] names).
fn keep_holds_noting(list: &HostList, holds: &Arc<Holds>, narrow: bool) {
    if list.first(Arc::as_ptr(holds) as usize) {
        list.hold(Box::new(Held(holds.clone())));
        if narrow {
            let mut buffers: Vec<RtResource> =
                holds.pages.iter().flat_map(|p| p.buffers.iter()).map(rt_id).collect();
            buffers.sort_unstable();
            buffers.dedup();
            list.note_rt_resources(&buffers, &[]);
        }
    }
}

/// Notes a bind of the top level in buffer `top` on `list`, for the order between the host
/// queues. A trace reads the structure and, through the address bound beside it, the pool:
/// the top level's instance array and its instances' copies of their positions lie there, so
/// the pool is named for every top level, with or without instances. A program compiled with
/// counters adds to `counts`, bound with no note of its own: its adds are atomic and need
/// no order among traces, so the counters are named as read, which orders a trace against
/// the instance pass that writes them as an order of all ray-tracing work does. The bottom
/// levels it reaches are those the top level names when the list runs, which what the top
/// level holds now does not bound: every bottom level is named
/// ([`RtResource::BottomLevels`]). The top level itself is rebuilt in place, in the buffer
/// named here. The pool and the counters live as long as the process; the caller has the
/// list keep `top`.
fn note_top_bound(list: &HostList, top: &ID3D12Resource, pool: &ID3D12Resource, counts: &ID3D12Resource) {
    list.note_rt_resources(&[rt_id(top), rt_id(pool), rt_id(counts), RtResource::BottomLevels], &[]);
}

/// Notes an instance pass dispatched on `l`, for the order between the host queues: it
/// writes the top level's instance array, a range of the pool, and adds its misses to the
/// counters. Noted at the dispatch, ahead of every way out of [`record_jobs`]: the pass has
/// written both when its top level's build is refused afterwards, and when the call ends
/// with no build at all. Only `narrow` ([`crate::host::narrow_rt_order`]): otherwise the
/// call's one bare write is noted where its builds are recorded, and a call that ends before
/// them notes nothing.
fn note_instance_pass(l: &HostList, narrow: bool, pool: &ID3D12Resource, counts: &ID3D12Resource) {
    if narrow {
        l.note_rt_resources(&[], &[rt_id(pool), rt_id(counts)]);
    }
}

/// `resource` as the order of ray-tracing work between the host queues names it. Whoever
/// notes it on a list has the list keep the buffer ([`RtResource::Buffer`]).
fn rt_id(resource: &ID3D12Resource) -> RtResource {
    RtResource::Buffer(resource.as_raw() as usize)
}

/// `list` keeps the span of a structure's bytes (if it has one) until it is reset: once.
fn keep_span(list: &HostList, span: &Option<Arc<Span>>) {
    if let Some(span) = span
        && list.first(Arc::as_ptr(span) as usize)
    {
        list.hold(Box::new(span.clone()));
    }
}

/// Keeps a structure's own backing through a recording, not only the buffer it lies in.
fn keep_storage(
    list: &HostList,
    resource: &ID3D12Resource,
    lease: &Option<Arc<Lease>>,
    span: &Option<Arc<Span>>,
) {
    list.keep(resource);
    keep_span(list, span);
    if let Some(lease) = lease
        && list.first(Arc::as_ptr(lease) as usize)
    {
        list.hold(Box::new(lease.clone()));
    }
}

/// The record at `at` ends, as the title gives the memory there back (counted: a structure
/// was there, or none was).
fn end_at(at: u64) {
    let gone = map().as_mut().and_then(|m| gone(m, at));
    C[if gone.is_some() { C_FREED } else { C_FREED_OTHER }].fetch_add(1, Ordering::Relaxed);
    ended(at, gone);
}

/// The structure at `at`, taken out of the map, ends: the heap slots that show it stop, and the
/// diagnostics' records of it. Dropped here, with no lock of this module held: its buffer, and
/// its range of a [`Slab`], live on while a top level or a list holds them.
fn ended(at: u64, gone: Option<Structure>) {
    // The heap slots that show it keep it until the title writes them again.
    let old = heap_slots().as_mut().and_then(|s| s.built.remove(&at));
    if let Some(old) = old {
        old.retire();
    }
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&at));
        with(&TOPS, |m| m.remove(&at));
    }
    drop(gone);
}

/// The streaming allocator takes back `[at, at + len)` of its arena (`crate::pager`, a block or
/// a small page's slots, beside `crate::pieces::released`): the structures named in it end, as
/// [`freed`] ends one. On the console a prebuilt structure is bytes of its resource's memory
/// and goes with it; the title frees none. A structure the title
/// allocates is named by a card address, which never lies in streamed memory's range
/// ([`structure_buffer`]), so only prebuilt ones are found here (any other is counted).
///
/// Called under the title's pager lock and the allocator's, from a title thread: this module's
/// locks are taken one at a time here ([`MAP`], then [`HEAP_SLOTS`], the diagnostics' maps, and
/// [`SLABS`] and the positions' pool as the structures drop), and no lock of this module is held
/// where the pager's are taken.
pub(crate) fn released(at: usize, len: usize) {
    if made().is_none() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at as u64 + len as u64);
    let ended_here: Vec<(u64, Structure)> = {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        take_structures(m, from..to)
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

/// The host GPU address of the top level a structure view names, for a translated query
/// (`draw.rs`): the host structure mapped at `title`, else our empty one; kept alive with
/// what it holds until `list` is reset. `None` before [`Ready`] is made: the dispatch is
/// dropped. Counted for the program `hash` (as logs name it), whose structure view `view`
/// (its slot: `sites::view_slot` for a program of the table, the `k` a replacement's
/// declaration gives otherwise) this is.
///
/// Beside it, from the same look-up, the address of that top level's instance array
/// ([`SLOT_INSTANCES`]): for the empty top level, or one with no instances, the pool's start
/// (a top level with no instances has no hit, so it is not read).
pub(crate) fn structure(list: &HostList, title: Option<u64>, hash: &str, view: u32) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (title, u64::from_str_radix(hash, 16).ok().and_then(larp_shader::emit::sites::program)) {
        with(&BOUND_TOPS, |m| m.insert((k, view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
    let ready = made();
    let Some(ready) = ready else {
        count(hash, P_DROPPED);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is"
            );
        });
        return None;
    };
    // Not narrowed, a read is noted as one of any ray-tracing resource, whatever is bound.
    let narrow = crate::host::narrow_rt_order();
    if !narrow {
        list.note_rt_read();
    }
    let pool = ready.copies.gpu;
    if let Some(title) = title
        && let Some(s) = map_read().as_ref().and_then(|m| m.get(&title)).filter(|s| s.top)
    {
        if narrow {
            note_top_bound(list, &s.resource, &ready.copies.pool, &ready.counts);
        }
        keep_storage(list, &s.resource, &s.lease, &s.span);
        if let Some(holds) = &s.holds {
            keep_holds(list, holds);
        }
        if let Some(r) = &s.ranges {
            list.hold(Box::new(r.clone()));
        }
        let array = match &s.range {
            Some(r) => {
                list.hold(Box::new(r.clone()));
                pool + r.at
            }
            None => pool,
        };
        count(hash, P_BOUND_HOST);
        return Some((s.gpu, array));
    }
    if narrow {
        list.note_rt_read();
    }
    list.keep(&ready.empty);
    count(hash, P_BOUND_EMPTY);
    Some((ready.empty_gpu, pool))
}

// ---- the prebuilt structures' buffers ----

/// The size of a [`Slab`]. Structures are ranges of it on 256 bytes, so a structure costs its
/// own bytes and not the 64 KiB a buffer of its own is placed on; one slab is one piece of a heap of
/// `crate::heaps` (made and released without the kernel's allocation). Not measured: the sizes
/// of the prebuilt structures alive (the report gives their bytes against the slabs').
const SLAB: u64 = 4 << 20;

/// A structure over this many bytes has a slab of its own, of its size: one over half a slab
/// would leave the rest of it to smaller ones only (as `crate::pieces` gives a piece over half
/// a large buffer a buffer of its own).
const SLAB_OWN: u64 = SLAB / 2;

/// A buffer of the layer's in the structures' state that prebuilt structures lie in, several to
/// it, each in a range on 256 bytes (D3D12's alignment of a structure's address) ([`Lease`]).
struct Slab {
    resource: ID3D12Resource,
    sparse: Option<Arc<Sparse>>,
    gpu: u64,
    len: u64,
    free: Runs,
    /// Bytes leased.
    used: u64,
}

/// The slabs by the order they were made in, which is the order a range is looked for in: the
/// oldest fill first, and the newest are the first to empty and go.
struct Slabs {
    by_id: BTreeMap<u64, Slab>,
    next: u64,
    /// Leases alive and their bytes, for the report.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leases: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leased: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slabs {}

static SLABS: Mutex<Slabs> = Mutex::new(Slabs { by_id: BTreeMap::new(), next: 0, leases: 0, leased: 0 });

fn slabs() -> std::sync::MutexGuard<'static, Slabs> {
    SLABS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A structure's range of a [`Slab`]: its bytes are free again when its last holder drops it.
/// The holders are the structure and every top level built while the structure was alive
/// ([`Holds`]), with the lists that built or bound such a top level until their reset. So a
/// range is another structure's only once no top level that could name the first stands or is
/// in a list not yet run: when the title takes a resource's memory back relative to the last
/// top level that named its structure was not read in the title, so the layer does not rest on
/// it (the positions' copies are held the same way, [`Range`]).
///
/// A slab whose last range is given back leaves [`SLABS`] and its buffer is let go once the
/// submissions in flight have run (`crate::host::retire`).
struct Lease {
    slab: u64,
    at: u64,
    len: u64,
    /// The range's card address.
    gpu: u64,
    /// A sparse range's tile users live as long as every holder of the lease.
    _span: Option<Span>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Lease {}

/// A logical range and its resource, not exposed to a recording before its backing is acquired.
struct ReservedLease {
    lease: Lease,
    resource: ID3D12Resource,
    sparse: Option<Arc<Sparse>>,
}

impl ReservedLease {
    fn backed(self) -> Option<(Lease, ID3D12Resource)> {
        let Self { lease, resource, sparse } = self;
        let lease = match sparse {
            Some(sparse) => lease.with_backing(|at, len| sparse.span(at, len))?,
            None => lease,
        };
        Some((lease, resource))
    }
}

impl Slabs {
    /// A range of the first slab with room; without `sparse`, of the first with memory of its own.
    fn existing(&mut self, len: u64, sparse: bool) -> Option<ReservedLease> {
        if len > SLAB_OWN {
            return None;
        }
        let (id, at) = self
            .by_id
            .iter_mut()
            .filter(|(_, b)| sparse || b.sparse.is_none())
            .find_map(|(&id, b)| b.free.take(len).map(|at| (id, at)))?;
        self.reserved(id, at, len)
    }

    fn reserved(&mut self, id: u64, at: u64, len: u64) -> Option<ReservedLease> {
        let b = self.by_id.get_mut(&id)?;
        b.used += len;
        let (resource, gpu, sparse) = (b.resource.clone(), b.gpu + at, b.sparse.clone());
        self.leases += 1;
        self.leased += len;
        Some(ReservedLease { lease: Lease { slab: id, at, len, gpu, _span: None }, resource, sparse })
    }
}

/// Shared prebuilt slabs are reserved where supported only when explicitly requested.
fn sparse_prebuilt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sparse_prebuilt_value(std::env::var_os("LARP_RT_SPARSE_PREBUILT").as_deref()))
}

fn sparse_prebuilt_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_RT_SPARSE_PREBUILT", value).unwrap_or(false)
}

impl Lease {
    /// A range for a structure: in the first slab with room, else in a new one;
    /// over SLAB_OWN bytes, a slab of its own. None when backing could not be made.
    ///
    /// Where a tile range gets no memory (no heap for its chunk), the range is taken in a slab
    /// with memory of its own, as without the switch: refused, the structure would be missing
    /// from every trace until the title loads it again.
    fn take(size: u64) -> Option<(Lease, ID3D12Resource)> {
        let len = size.max(1).checked_next_multiple_of(256)?;
        let sparse = len <= SLAB_OWN && sparse_prebuilt();
        if sparse && let Some(range) = Self::take_in(len, true) {
            return Some(range);
        }
        Self::take_in(len, false)
    }

    /// [`Self::take`] once: with `sparse` in any slab, a new one being of tiles; without, only
    /// in a slab with memory of its own.
    fn take_in(len: u64, sparse: bool) -> Option<(Lease, ID3D12Resource)> {
        let existing = slabs().existing(len, sparse);
        if let Some(range) = existing {
            return range.backed();
        }

        // Driver allocation and tile acquisition are outside SLABS. Another thread can give
        // a range back, or install a slab, while the driver allocates; check again before use.
        let whole = if len <= SLAB_OWN { SLAB } else { len };
        let candidate = structure_buffer(whole, "ray tracing prebuilt structures", sparse);
        let candidate = candidate.map(|(resource, sparse)| {
            crate::host::name(&resource, || "host ray tracing: prebuilt structures".into());
            // SAFETY: a live buffer.
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            (resource, sparse, gpu)
        });
        let range = {
            let mut s = slabs();
            if let Some(range) = s.existing(len, sparse) {
                range
            } else {
                let (resource, sparse, gpu) = candidate?;
                let mut free = Runs::new(whole);
                let at = free.take(len)?;
                let id = s.next;
                s.next += 1;
                s.by_id.insert(id, Slab { resource, sparse, gpu, len: whole, free, used: 0 });
                C[C_SLABS_MADE].fetch_add(1, Ordering::Relaxed);
                s.reserved(id, at, len)?
            }
        };
        range.backed()
    }

    /// On failure the logical reservation is returned by Drop, before any caller sees it.
    fn with_backing(mut self, acquire: impl FnOnce(u64, u64) -> Option<Span>) -> Option<Lease> {
        self._span = Some(acquire(self.at, self.len)?);
        Some(self)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let emptied = {
            let mut s = slabs();
            s.leases -= 1;
            s.leased -= self.len;
            match s.by_id.get_mut(&self.slab) {
                Some(b) => {
                    b.free.give(self.at, self.len);
                    b.used -= self.len;
                    if b.used == 0 { s.by_id.remove(&self.slab) } else { None }
                }
                None => None,
            }
        };
        if let Some(b) = emptied {
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            if let Some(sparse) = b.sparse {
                // Its last mapped tiles are unmapped by the sparse registry after retirement.
                crate::host::retire_held((b.resource, sparse), crate::host::retire);
            } else {
                crate::host::retire_held(b.resource, crate::host::retire_reference);
            }
        }
    }
}

/// The slabs now: (leases, their bytes, slabs, their bytes, slabs of one structure each).
#[cfg(feature = "diagnostics")]
fn slab_counts() -> (u64, u64, usize, u64, usize) {
    let s = slabs();
    let own = s.by_id.values().filter(|b| b.len != SLAB).count();
    (s.leases, s.leased, s.by_id.len(), s.by_id.values().map(|b| b.len).sum(), own)
}

// ---- the title's structure memory ----
//
// Lock order: the title's arena lock (taken inside its size and owns entries, `crate::bvh`)
// is never taken while a lock of this module is held; [`BLOCKS`] is taken alone, or before
// [`MAP`]'s ([`range_at`] lets it go first; [`freed`] takes them one after the other); the
// slabs' lock ([`SLABS`]) only reserves a range; driver allocation and sparse backing are
// acquired after letting it go. A structure dropped under [`MAP`]'s lock gives its range back ([`SLABS`], the
// positions' pool): those are taken after [`MAP`]'s there and never before it. The reserved
// buffers' lock (`crate::sparse`) comes after every lock of this module: a span is taken or
// dropped under any of them or none (a record, a range, what a top level holds or a heap slot
// shows dropped under its lock; [`placed`] takes one with [`BLOCKS`] let go), and that module
// takes none of this one's.

/// A block of structure memory the title asked for (`xmem_alloc_wc_256_or_break`): a host
/// buffer in the structures' state, named by its card address ([`BLOCKS`]). It is a reserved
/// buffer ([`Sparse`], chunks of [`BLOCK_CHUNK`]) mapped where structures lie ([`placed`]):
/// the title sizes the arena's block for all it may hold and a top level's for its capacity,
/// not its instance count, and a structure in it is named by its address there. Where a
/// reserved buffer cannot be made the block is made whole.
struct Block {
    resource: ID3D12Resource,
    /// The reserved buffer it is; `None` for a block made whole.
    sparse: Option<Arc<Sparse>>,
    /// The size the title asked for.
    len: u64,
    /// The buffer's bytes (the size on D3D12's or a heap piece's step, or on a reserved
    /// buffer's chunk).
    width: u64,
    /// The title's arena lies over it (seen when a build or copy was given a range of it).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    arena: bool,
}

/// The blocks alive by card address, and the addresses of blocks the title's own function made
/// where no buffer could be made (title memory: no structure is built there, and their free is
/// the title's).
struct Blocks {
    by_gpu: BTreeMap<u64, Block>,
    title: BTreeSet<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Blocks {}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks { by_gpu: BTreeMap::new(), title: BTreeSet::new() });

fn blocks() -> std::sync::MutexGuard<'static, Blocks> {
    BLOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Buffers made one after another that met streamed memory's range, at most, before the
/// making is given up (a block or slab then has no buffer).
const ASIDE_MOST: usize = 16;

/// A device-local buffer of `size` bytes in the structures' state (`what` it is for, as
/// [`buffer`] logs it) whose card range does not meet the address range of streamed memory
/// (`crate::pager::meets_window`): one that does is kept aside until another is made, then
/// released (never named by anything, it goes at once), so that the next is not the same
/// range again. A structure in such a buffer is named by its card address, a prebuilt one by
/// its address in streamed memory: so no name is both, and the title's window test on a top
/// level's view address (`xmem_bvh_tlas_srv_init_q`, which rebases an address inside window
/// A) is never true. With `reserved`, a reserved buffer ([`Sparse`], chunks of
/// [`BLOCK_CHUNK`]; its card range is its whole size, and one set aside costs no memory) where
/// one can be made, else a whole one. `None` when no buffer could be made, or every one tried
/// met the range.
fn structure_buffer(size: u64, what: &'static str, reserved: bool) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    const STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let mut aside = Vec::new();
    loop {
        let sparse = if reserved { Sparse::new(size, BLOCK_CHUNK, STATE, Class::Structures) } else { None };
        let made = match sparse {
            Some(s) => {
                crate::host::note_buffer(what, s.resource(), size);
                (s.resource().clone(), Some(s))
            }
            None => {
                if reserved {
                    crate::sparse::whole(Class::Structures);
                }
                (buffer(size, BufferUse::Structure(what))?, None)
            }
        };
        // SAFETY: a live buffer.
        let (gpu, width) = unsafe { (made.0.GetGPUVirtualAddress(), made.0.GetDesc().Width) };
        if !crate::pager::meets_window(gpu, width) {
            return Some(made);
        }
        C[C_ASIDE].fetch_add(1, Ordering::Relaxed);
        if aside.len() >= ASIDE_MOST {
            tracing::warn!(
                tries = ASIDE_MOST + 1,
                size,
                "host ray tracing: every structure buffer made met streamed memory's address range; none is made"
            );
            return None;
        }
        aside.push(made);
    }
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer of `size` bytes in the
/// structures' state ([`structure_buffer`]), and its card address, the name the title uses for
/// the block from now on. The title's own function (`title`) makes it without host ray tracing
/// ([`ready`]), and where no buffer could be made: rather than a null the title breaks on,
/// title memory, in which every build is then refused as in no block of ours (counted, said
/// once), and whose free is the title's.
pub(crate) fn block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    if ready().is_none() {
        return title(size);
    }
    let Some((resource, sparse)) = structure_buffer(size, "ray tracing structure memory", true) else {
        C[C_BLOCKS_TITLE].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                size,
                "host ray tracing: no buffer for a block of the title's structure memory; the title's function makes it \
                 in title memory, and no structure is built in it"
            );
        });
        let at = title(size);
        if at != 0 {
            blocks().title.insert(at);
        }
        return at;
    };
    crate::host::name(&resource, || format!("host ray tracing: structure memory, {size} bytes"));
    // SAFETY: a live buffer.
    let (gpu, width) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc().Width) };
    blocks().by_gpu.insert(gpu, Block { resource, sparse, len: size, width, arena: false });
    C[C_BLOCKS_MADE].fetch_add(1, Ordering::Relaxed);
    tracing::trace!(at = format_args!("{gpu:#x}"), size, "host ray tracing: a block of the title's structure memory made");
    gpu
}

/// In place of `xmem_free_bvh(at)`: what the title gives back. True: the title's own function
/// runs after (it gives the address to the arena or the write-combined heap).
///
/// - A range the title's arena handed out (its owns entry, then its size entry not 0): the
///   record there ends, and the arena has the range back by the title's own free.
/// - A block of ours: the records in it end and its buffer is released once the submissions in
///   flight have run (`crate::host::retire`; a list or top level holding it keeps it until
///   then). The arena's block has the address of the first range the arena can hand out: the
///   arena's size entry tells them apart, 0 for its base when nothing is handed out there,
///   which is so whenever the title frees the block (at a re-creation after everything was
///   evicted, while the old arena is current; at the device's end, with the arena gone).
/// - A block the title's function made (no buffer): the title's.
/// - Anything else (no caller was found to pass one: a prebuilt entry's +0x20 is freed only
///   when the write-combined heap owns it, `xmem_bvh_deferred_free_list_flush_q`): counted,
///   its record (if any) ends, and the title's function does what it does with it.
///
/// Without host ray tracing nothing here was made, and the title's function runs.
pub(crate) fn freed(at: u64) -> bool {
    if at == 0 || made().is_none() {
        return true;
    }
    // The title's arena first: its entries take a lock of the title's.
    if crate::bvh::arena_place(at).is_some_and(|handed| handed != 0) {
        end_at(at);
        arrays_end(at, 1);
        return true;
    }
    let (block, title) = {
        let mut b = blocks();
        match b.by_gpu.remove(&at) {
            Some(block) => (Some(block), false),
            None => (None, b.title.remove(&at)),
        }
    };
    if let Some(block) = block {
        let ended_here: Vec<(u64, Structure)> = {
            let mut m = map();
            m.as_mut().map_or_else(Vec::new, |m| take_structures(m, at..at + block.len))
        };
        for (name, s) in ended_here {
            ended(name, Some(s));
        }
        arrays_end(at, block.len);
        C[C_BLOCKS_RELEASED].fetch_add(1, Ordering::Relaxed);
        // (a reserved block's memory goes once no span of it is left either)
        if let Some(sparse) = block.sparse {
            // Dropping Sparse schedules tile unmaps for the next submission.
            crate::host::retire_held((block.resource, sparse), crate::host::retire);
        } else {
            crate::host::retire_held(block.resource, crate::host::retire_reference);
        }
        return false;
    }
    if !title {
        C[C_FREED_NEITHER].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: the title frees structure memory at an address that is neither a range its arena \
                 handed out nor a block; the title's function frees it (the first 8 are said)"
            );
        }
        end_at(at);
        arrays_end(at, 1);
    }
    true
}

struct BlockRange {
    resource: ID3D12Resource,
    range: u64,
    sparse: Option<(Arc<Sparse>, u64)>,
}

impl BlockRange {
    /// Acquire backing at the original sparse block and offset without calling the title's arena.
    fn sparse_span(&self, bytes: u64) -> Option<Arc<Span>> {
        let (sparse, offset) = self.sparse.as_ref()?;
        sparse.span(*offset, bytes).map(Arc::new)
    }
}

/// The block a structure the title allocated at `dest` lies in, and the size of the range the
/// title gave it: the arena's size entry for an address in the arena's block (0 for one it did
/// not hand out), the block's size for a block's own address, else 0; with the block's
/// reserved buffer and `dest`'s offset in it. `None`: in no block of ours. Calls the arena's
/// entries, which take a lock of the title's: with no lock of the layer held.
fn range_at(dest: u64) -> Option<BlockRange> {
    let arena_handed = crate::bvh::arena_place(dest);
    let mut b = blocks();
    let (&base, block) = b.by_gpu.range_mut(..=dest).next_back()?;
    if dest >= base + block.len {
        return None;
    }
    let range = if let Some(handed) = arena_handed {
        block.arena = true;
        handed
    } else if dest == base {
        block.len
    } else {
        0
    };
    Some(BlockRange { resource: block.resource.clone(), range, sparse: block.sparse.clone().map(|s| (s, dest - base)) })
}

/// Where a build or copy of the title's at `dest` goes: its block's buffer, when the host's
/// size `need` fits the range the title gave it ([`range_at`]), with the span of its `need`
/// bytes in a reserved block: taken here, so that they are mapped before the list that writes
/// them runs (a chunk is mapped before the first build into it: mapping a tile into an
/// acceleration structure invalidates its contents). Else refused and counted. The caller ends
/// the record at `dest` in submission order. Refused too where no heap memory can
/// be had for the span (counted by `crate::sparse`). `what`: the kind of call, for the line.
/// With the block and the span, the range itself: a build is checked against it again where it
/// is recorded ([`build_room`]), with no lock of the title's taken there.
fn placed(
    dest: u64,
    need: u64,
    what: &'static str,
) -> Option<(BlockRange, Option<Arc<Span>>)> {
    let refuse = |why: Option<usize>| {
        if let Some(why) = why {
            C[why].fetch_add(1, Ordering::Relaxed);
        }
        None
    };
    match range_at(dest) {
        None | Some(BlockRange { range: 0, .. }) => refuse(Some(C_UNPLACED)),
        Some(block) if need > block.range => {
            let range = block.range;
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{dest:#x}"),
                    host = need,
                    range,
                    what,
                    "host ray tracing: a structure's host size is larger than the range the title gave it; refused \
                     (the first 8 are said)"
                );
            }
            refuse(Some(C_LARGER))
        }
        Some(block) if block.sparse.is_none() => Some((block, None)),
        Some(block) => match block.sparse_span(need) {
            Some(span) => Some((block, Some(span))),
            None => refuse(None),
        },
    }
}

/// Streamed memory's range `[base, base + len)` was reserved (`crate::pager::open`): a
/// structure buffer made before it, whose card range meets it, is counted and said (none is
/// expected: the title makes its structure memory after its pager's).
pub(crate) fn window_opened(base: u64, len: u64) {
    let meets = |gpu: u64, width: u64| gpu < base + len && base < gpu + width;
    let blocks = blocks().by_gpu.iter().filter(|(g, b)| meets(**g, b.width)).count();
    let slabs = slabs().by_id.values().filter(|b| meets(b.gpu, b.len)).count();
    let n = (blocks + slabs) as u64;
    if n > 0 {
        MET_AT_OPEN.fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            n,
            "host ray tracing: structure buffers made before streamed memory's range was reserved meet it"
        );
    }
}

/// The blocks alive: (the arena's: blocks, bytes; the others': blocks, bytes).
#[cfg(feature = "diagnostics")]
fn block_counts() -> (u64, u64, u64, u64) {
    let b = blocks();
    let (arena, other): (Vec<&Block>, Vec<&Block>) = b.by_gpu.values().partition(|b| b.arena);
    let bytes = |v: &[&Block]| v.iter().map(|b| b.width).sum::<u64>();
    (arena.len() as u64, bytes(&arena), other.len() as u64, bytes(&other))
}

// ---- heap slots ----
//
// Title view-heap slots that hold a structure view show, at the same host index, the host top
// level at that view's address: for programs that pick their structure from the heap by an
// index they read from memory. A top level's name is its card address and never changes, so
// a slot shows our empty top level until the first build there has run ([`Remake`], once per
// top level), and that address from then on; a build afterwards is in place and changes only
// what the slot keeps ([`shown_built`]). (Before the first build the address holds no
// structure D3D12 may trace; the title's window test leaves the view's address as it is.)

/// A top level, as a heap slot shows it and keeps it: its buffer, its own lease or span,
/// and the bottom levels it holds.
#[derive(Clone)]
struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    lease: Option<Arc<Lease>>,
    span: Option<Arc<Span>>,
    holds: Option<Arc<Holds>>,
}

impl Shown {
    fn new(
        resource: &ID3D12Resource,
        gpu: u64,
        lease: &Option<Arc<Lease>>,
        span: &Option<Arc<Span>>,
        holds: &Option<Arc<Holds>>,
    ) -> Shown {
        Shown { resource: resource.clone(), gpu, lease: lease.clone(), span: span.clone(), holds: holds.clone() }
    }

    fn keep_storage(&self, list: &HostList) {
        keep_storage(list, &self.resource, &self.lease, &self.span);
    }

    fn retire(self) {
        // Own leases, spans and bottom-level holds return ranges or schedule unmaps
        // at completion. Only a bare view reference is release-only.
        if self.lease.is_some() || self.span.is_some() || self.holds.is_some() {
            crate::host::retire_held(self, crate::host::retire);
        } else {
            crate::host::retire_held(self.resource, crate::host::retire_reference);
        }
    }
}

/// The slots, by the title slot's handle: the title address of the top level its view names,
/// and what it shows (`None`: a null view, made before [`Ready`]).
#[derive(Default)]
struct Slots {
    by_handle: HashMap<u64, (u64, Option<Shown>)>,
    /// By title address, the newest top level whose build has finished: what a slot shows.
    built: HashMap<u64, Shown>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

impl Slots {
    fn remove_stale(&mut self, stale: &[u64]) -> Vec<Shown> {
        stale.iter().filter_map(|h| self.by_handle.remove(h)?.1).collect()
    }
}

fn heap_slots() -> std::sync::MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts: remakes retired (at a build's submission), remakes run (when it finished), slots made
/// while the host side was not ready, dispatches of programs that read heap structures, those
/// dispatched while no slot showed a structure.
const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
const H_UNREADY: usize = 2;
const H_DISPATCHES: usize = 3;
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Makes the host slot at `at` for the title slot `handle`, which holds a structure view of the
/// top level at `title`: a structure view of the newest top level built there, else of our empty
/// one. What the slot keeps; `None` before [`Ready`] is made (the slot is made null, and made
/// again at the first bind of a program that reads it).
pub(crate) fn show(handle: u64, title: u64, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    let mut slots = heap_slots();
    let s = slots.get_or_insert_with(Slots::default);
    let shown = s.built.get(&title).cloned().or_else(|| {
        made().map(|r| Shown {
            resource: r.empty.clone(),
            gpu: r.empty_gpu,
            lease: None,
            span: None,
            holds: None,
        })
    });
    let Some(shown) = shown else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
        let old = s.by_handle.insert(handle, (title, None));
        drop(slots);
        if let Some((_, Some(old))) = old {
            old.retire();
        }
        return None;
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: shown.gpu },
        },
    };
    let host = host()?;
    // SAFETY: a slot of our heap; a structure view names no resource.
    unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
    crate::shows::wrote(at, None, "as a structure's view");
    let resource = shown.resource.clone();
    // What it showed before goes once the submissions running now have finished.
    let old = s.by_handle.insert(handle, (title, Some(shown)));
    drop(slots);
    if let Some((_, Some(old))) = old {
        old.retire();
    }
    Some(resource)
}

/// The top level at `dest` was built on `l` into `shown`'s backing: if
/// the slots of `dest` do not show it yet (its first build), they show it once `l`'s
/// submission has finished ([`Remake`]), the empty top level until then; else they keep what
/// it holds now.
fn shown_built(l: &HostList, dest: u64, shown: Shown) {
    let gpu = shown.gpu;
    {
        let mut slots = heap_slots();
        if let Some(s) = slots.as_mut()
            && s.built.get(&dest).is_some_and(|b| b.gpu == gpu)
        {
            // Built in place: the slots show this buffer already, and keep what it holds now
            // (the bottom levels of before go once the submissions running now have finished;
            // a list that binds the slots keeps them too, `heap_structures`).
            let views = s.built.get_mut(&dest).into_iter().chain(
                s.by_handle.values_mut().filter(|(t, _)| *t == dest).filter_map(|(_, now)| now.as_mut()),
            );
            let mut retired = Vec::new();
            for now in views.filter(|n| n.gpu == gpu) {
                let holds = std::mem::replace(&mut now.holds, shown.holds.clone());
                let span = std::mem::replace(&mut now.span, shown.span.clone());
                // A rehydrate into its standing range already keeps this lease.
                let lease = if now.lease.as_ref().zip(shown.lease.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b)) {
                    None
                } else {
                    std::mem::replace(&mut now.lease, shown.lease.clone())
                };
                if holds.is_some() || span.is_some() || lease.is_some() {
                    retired.push((holds, span, lease));
                }
            }
            drop(slots);
            if !retired.is_empty() {
                crate::host::retire_held(retired, crate::host::retire);
            }
            return;
        }
    }
    l.defer_host(move || {
        H[H_RETIRED].fetch_add(1, Ordering::Relaxed);
        crate::host::retire(Remake { dest, shown: Some(shown.clone()) });
    });
}

/// Dropped when the submission that builds a top level has finished: the slots of `dest` show it.
struct Remake {
    dest: u64,
    shown: Option<Shown>,
}

impl Drop for Remake {
    fn drop(&mut self) {
        let Some(shown) = self.shown.take() else { return };
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        let old;
        let handles: Vec<u64> = {
            let mut s = heap_slots();
            let s = s.get_or_insert_with(Slots::default);
            let gpu = shown.gpu;
            old = s.built.insert(self.dest, shown);
            s.by_handle
                .iter()
                .filter(|(_, (title, now))| *title == self.dest && now.as_ref().is_none_or(|n| n.gpu != gpu))
                .map(|(&h, _)| h)
                .collect()
        };
        if let Some(old) = old {
            old.retire();
        }
        // Only a slot that still holds a view of this top level: one the title wrote with
        // another view since leaves the registry.
        let (now, stale): (Vec<u64>, Vec<u64>) =
            handles.into_iter().partition(|&h| crate::descriptor::structure_view_at(h) == Some(self.dest));
        if !stale.is_empty() {
            let removed = heap_slots().as_mut().map(|s| s.remove_stale(&stale));
            removed.into_iter().flatten().for_each(Shown::retire);
        }
        for handle in now {
            crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
        }
    }
}

/// At a bind of a program that picks structures from the view heap (`shader_replace`, a
/// `.views` file's `heap` line) on `list`: the slots made before the host side was ready are
/// made, and the list keeps what every slot shows and the structure at its title address now
/// (an in-place rebuild changes what a top level holds). False before [`Ready`] is made: the
/// dispatch is dropped (counted for `hash`).
pub(crate) fn heap_structures(list: &HostList, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    list.note_rt_read();
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    // A slot the title wrote with another view since is let go of here.
    let entries: Vec<(u64, u64)> = heap_slots()
        .as_ref()
        .map(|s| s.by_handle.iter().map(|(&h, &(t, _))| (h, t)).collect())
        .unwrap_or_default();
    let stale: Vec<u64> = entries
        .iter()
        .filter(|&&(h, t)| crate::descriptor::structure_view_at(h) != Some(t))
        .map(|&(h, _)| h)
        .collect();
    let removed;
    let unmade: Vec<u64> = {
        let mut s = heap_slots();
        let s = s.get_or_insert_with(Slots::default);
        removed = s.remove_stale(&stale);
        s.by_handle.iter().filter(|(_, (_, now))| now.is_none()).map(|(&h, _)| h).collect()
    };
    removed.into_iter().for_each(Shown::retire);
    for handle in unmade {
        crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
    }
    let mut titles: Vec<u64> = Vec::new();
    let mut shown = 0usize;
    if let Some(s) = heap_slots().as_ref() {
        for (title, now) in s.by_handle.values() {
            if let Some(now) = now {
                shown += 1;
                now.keep_storage(list);
                if let Some(holds) = &now.holds {
                    keep_holds(list, holds);
                }
            }
            if !titles.contains(title) {
                titles.push(*title);
            }
        }
    }
    if let Some(m) = map_read().as_ref() {
        for title in &titles {
            if let Some(s) = m.get(title).filter(|s| s.top) {
                keep_storage(list, &s.resource, &s.lease, &s.span);
                if let Some(holds) = &s.holds {
                    keep_holds(list, holds);
                }
            }
        }
    }
    if shown == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

/// The slots showing a host top level and the empty one, and the [`H`] counts.
#[cfg(feature = "diagnostics")]
fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|r| r.empty_gpu);
    if let Some(s) = heap_slots().as_ref() {
        for (_, now) in s.by_handle.values() {
            match now {
                Some(n) if Some(n.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let h = |i: usize| H[i].load(Ordering::Relaxed);
    [host, empty, h(H_RETIRED), h(H_RUN), h(H_UNREADY), h(H_DISPATCHES), h(H_NONE_SHOWN)]
}

/// The pool's address ([`SLOT_POOL`]); `None` before [`Ready`] is made.
pub(crate) fn pool() -> Option<u64> {
    Some(made()?.copies.gpu)
}

/// The host address of the sites' counters (`larp_shader::emit::sites::SLOT_RT_COUNTS`).
pub(crate) fn counters() -> Option<u64> {
    made().map(|r| r.counts_gpu)
}

/// A listed program bound with its walks (its translation without queries).
pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|h| h == hash) {
        said.push(hash.to_owned());
        tracing::warn!(hash, "host ray tracing: a program with query sites runs with its walks (its translation says why)");
    }
}

/// A program that reads title memory by address and traces no host structure is bound for a
/// dispatch: one of the title's programs with a node test that is neither in the site table
/// nor replaced, whose walks read title memory where nothing
/// builds a structure. The first of each program is said once; diagnostics builds count the
/// dispatches by program for the report.
pub(crate) fn walks_unbuilt(hash: &str) {
    {
        static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.iter().any(|h| h == hash) {
            said.push(hash.to_owned());
            tracing::warn!(
                hash,
                "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut u = UNBUILT.lock().unwrap_or_else(|e| e.into_inner());
        match u.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1 += 1,
            None => u.push((hash.to_owned(), 1)),
        }
    }
}

/// [`walks_unbuilt`]'s dispatches since the last report: program, count.
#[cfg(feature = "diagnostics")]
static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

// ---- the hooks ----

/// # Safety
/// Implementors must be plain old data with no invalid bit patterns and no
/// padding gaps relied upon as initialized bytes.
unsafe trait PlainBytes: Copy {}
unsafe impl PlainBytes for u32 {}
unsafe impl PlainBytes for u64 {}
unsafe impl<const N: usize> PlainBytes for [u8; N] {}
unsafe impl<const N: usize> PlainBytes for [u32; N] {}
unsafe impl PlainBytes for RawInputsHeader {}
unsafe impl PlainBytes for RawGeometryDesc {}
unsafe impl PlainBytes for RawBuildDescPrefix {}
unsafe impl PlainBytes for RawBuildDesc {}
unsafe impl PlainBytes for RawPostBuildDesc {}
unsafe impl PlainBytes for RawRehydrateDesc {}

#[inline]
fn read_title_bytes(at: u64, dst: &mut [u8]) -> bool {
    crate::host::read_into(at as *const u8, dst)
}

fn read_with<T: PlainBytes + Default>(
    at: u64,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> Option<T> {
    if at == 0 || at.checked_add(size_of::<T>() as u64).is_none() {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `T: PlainBytes` accepts any initialized bit pattern across `size_of::<T>()` bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    read_bytes(at, bytes).then_some(v)
}

fn read_slice_with<T: PlainBytes>(
    at: u64,
    dst: &mut [T],
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> bool {
    if at == 0 || dst.is_empty() {
        return false;
    }
    let byte_len = std::mem::size_of_val(dst);
    if u64::try_from(byte_len).ok().and_then(|n| at.checked_add(n)).is_none() {
        return false;
    }
    // SAFETY: `T: PlainBytes` accepts any byte pattern and `dst` spans `byte_len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut(dst.as_mut_ptr().cast::<u8>(), byte_len) };
    read_bytes(at, bytes)
}

/// Reads a `T` of title memory.
fn read<T: PlainBytes + Default>(at: u64) -> Option<T> {
    read_with(at, &mut read_title_bytes)
}

/// Wire layout of the 24-byte `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS` header.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawInputsHeader {
    kind: u32,
    flags: u32,
    count: u32,
    layout: u32,
    descs: u64,
}
const _: () = assert!(size_of::<RawInputsHeader>() == 24);
const _: () = assert!(std::mem::offset_of!(RawInputsHeader, kind) == 0);
const _: () = assert!(std::mem::offset_of!(RawInputsHeader, flags) == 4);
const _: () = assert!(std::mem::offset_of!(RawInputsHeader, count) == 8);
const _: () = assert!(std::mem::offset_of!(RawInputsHeader, layout) == 12);
const _: () = assert!(std::mem::offset_of!(RawInputsHeader, descs) == 16);

/// Wire layout of the 56-byte `D3D12_RAYTRACING_GEOMETRY_DESC` (triangles arm).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawGeometryDesc {
    kind: u32,
    flags: u32,
    transform: u64,
    index_format: u32,
    vertex_format: u32,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride_word: u64,
}
const _: () = assert!(size_of::<RawGeometryDesc>() == 56);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, kind) == 0);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, flags) == 4);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, transform) == 8);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, index_format) == 16);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, vertex_format) == 20);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, indices) == 24);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, vertices) == 28);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, ib) == 32);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, vb) == 40);
const _: () = assert!(std::mem::offset_of!(RawGeometryDesc, stride_word) == 48);

/// Accessed 64-byte prefix (`+0x00..+0x40`) of an 80-byte batched build description.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawBuildDescPrefix {
    dest: u64,
    inputs: RawInputsHeader,
    source: u64,
    scratch: u64,
    post_count: u32,
    _pad_34: u32,
    post_at: u64,
}
const _: () = assert!(size_of::<RawBuildDescPrefix>() == 64);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, dest) == 0x00);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, inputs) == 0x08);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, source) == 0x20);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, scratch) == 0x28);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, post_count) == 0x30);
const _: () = assert!(std::mem::offset_of!(RawBuildDescPrefix, post_at) == 0x38);

/// Full 80-byte (`0x50`) batched build description in `BuildRaytracingAccelerationStructureBatched2X`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawBuildDesc {
    prefix: RawBuildDescPrefix,
    _tail: [u64; 2],
}
const _: () = assert!(size_of::<RawBuildDesc>() == 80);
const _: () = assert!(std::mem::offset_of!(RawBuildDesc, prefix) == 0);

/// 16-byte `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC` (12 active bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawPostBuildDesc {
    dest: u64,
    kind: u32,
    _pad: u32,
}
const POST_BUILD_ACTIVE_BYTES: usize = 12;
const _: () = assert!(size_of::<RawPostBuildDesc>() == 16);
const _: () = assert!(std::mem::offset_of!(RawPostBuildDesc, dest) == 0);
const _: () = assert!(std::mem::offset_of!(RawPostBuildDesc, kind) == 8);

/// 48-byte (`0x30`) batched rehydrate description in `RehydrateRaytracingAccelerationStructureBatched2X`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawRehydrateDesc {
    dest: u64,
    inputs: RawInputsHeader,
    _tail: [u64; 2],
}
const _: () = assert!(size_of::<RawRehydrateDesc>() == 48);
const _: () = assert!(std::mem::offset_of!(RawRehydrateDesc, dest) == 0x00);
const _: () = assert!(std::mem::offset_of!(RawRehydrateDesc, inputs) == 0x08);

/// Decodes a 12-byte post-build descriptor entry `(dest, kind)`; `None` on a short slice.
fn decode_post_build_entry(bytes: &[u8]) -> Option<(u64, u32)> {
    let b: &[u8; POST_BUILD_ACTIVE_BYTES] = bytes.get(..POST_BUILD_ACTIVE_BYTES)?.try_into().ok()?;
    let dest = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let kind = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
    Some((dest, kind))
}

#[cfg(test)]
fn decode_build_prefix_bytes(bytes: &[u8]) -> Option<RawBuildDescPrefix> {
    let b: &[u8; 64] = bytes.get(..64)?.try_into().ok()?;
    let u32_at = |off: usize| u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
    let u64_at = |off: usize| {
        u64::from_le_bytes([
            b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7],
        ])
    };
    Some(RawBuildDescPrefix {
        dest: u64_at(0x00),
        inputs: RawInputsHeader {
            kind: u32_at(0x08),
            flags: u32_at(0x0C),
            count: u32_at(0x10),
            layout: u32_at(0x14),
            descs: u64_at(0x18),
        },
        source: u64_at(0x20),
        scratch: u64_at(0x28),
        post_count: u32_at(0x30),
        _pad_34: u32_at(0x34),
        post_at: u64_at(0x38),
    })
}

#[cfg(test)]
fn decode_rehydrate_bytes(bytes: &[u8]) -> Option<RawRehydrateDesc> {
    let b: &[u8; 32] = bytes.get(..32)?.try_into().ok()?;
    let u32_at = |off: usize| u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
    let u64_at = |off: usize| {
        u64::from_le_bytes([
            b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7],
        ])
    };
    Some(RawRehydrateDesc {
        dest: u64_at(0x00),
        inputs: RawInputsHeader {
            kind: u32_at(0x08),
            flags: u32_at(0x0C),
            count: u32_at(0x10),
            layout: u32_at(0x14),
            descs: u64_at(0x18),
        },
        _tail: [0; 2],
    })
}

/// One structure of a call, as the host builds it.
#[derive(Default)]
struct Job {
    dest: u64,
    /// An ordered removal only. No inputs or resources are prepared for this entry.
    refused: bool,
    top: bool,
    flags: u32,
    count: u32,
    /// Bottom level: the geometry descriptions (host addresses).
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// Bottom level: packed index buffers to decode (geometry, source, triangles, corner swap, ib bytes).
    decodes: Vec<(usize, (u64, u64), u32, bool, u32)>,
    /// Snapshot of an update source's packed indices. Install only after revalidating the source.
    cached: Option<Arc<Kept>>,
    /// The indices this job actually records and publishes for later updates.
    kept: Option<Arc<Kept>>,
    /// Bottom level: quantised positions (vertex format 16) to decode (geometry, source of the
    /// header and vertices, vertices, stride).
    positions: Vec<(usize, (u64, u64), u32, u32)>,
    /// Bottom level: each geometry's 3x4 transform (geometry, title address, its 48 bytes as
    /// read at the call), put in the list's upload memory where the build reads it
    /// ([`place_transforms`]). The title writes a transform only where it makes the record
    /// that holds it (`rt_MakeBvhRecord_Prebuild`, `rt_make_blob_bvh_record`,
    /// `rt_bvh_record_copy`), before it hands the record to the call, in memory of the
    /// coherent heap no object holds; nothing on the GPU but the builder reads it.
    transforms: Vec<(usize, u64, [u32; 12])>,
    /// Top level: the title's instance array (host address, its bias from 16 bytes).
    instances: Option<(u64, u32)>,
    /// Top level: its instance array's range ([`instance_array`]).
    array: Option<Arc<Range>>,
    /// The host's sizes of the structure, built in full ([`size_job`]).
    info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    /// Signature of the prebuild inputs, including transforms awaiting upload.
    geom_sig: u64,
    /// A build's: the [`Block`] its destination lies in ([`placed`]). `None` for a rehydrate's
    /// (a prebuilt structure, in a [`Slab`]).
    block: Option<BlockRange>,
    /// A build's in a reserved block: the span of its destination's bytes ([`placed`]).
    span: Option<Arc<Span>>,
    /// Bytes reserved for this job, including when a later job in the batch updates it.
    placed_bytes: u64,
    /// A build's: its range of the title's scratch buffer, the host address and the bytes
    /// ([`title_scratch`]). `None` for a rehydrate's: the title gives a rehydrate no scratch,
    /// and the layer's own is used.
    scratch: Option<(u64, u64)>,
    /// The non-aliased host scratch resource backing [`Self::scratch`] when
    /// `LARP_SCOPED_RT_BARRIERS=1`; `None` when off, for rehydrates, or when the
    /// scratch backing is aliased/ineligible (forcing the conservative global UAV fallback).
    scratch_resource: Option<ID3D12Resource>,
    /// Where the title asks for the structure's compacted size (its post-build
    /// descriptions' destinations).
    posts: Vec<u64>,
    /// Where its entries in [`COPIES`] end; they start where the job's before it end.
    copies_end: usize,
    /// A rehydrate's: built with `ALLOW_COMPACTION`, which the title did not ask for, for the
    /// layer to compact ([`compact`]).
    compacts: bool,
    /// Top level: the title's instance descriptions as read at the call, for the report.
    #[cfg(feature = "diagnostics")]
    described: Vec<[u32; 16]>,
    /// Bottom level: where each geometry's triangles are in title memory, for the report.
    #[cfg(feature = "diagnostics")]
    sources: Vec<Source>,
}

impl Job {
    fn refusal(dest: u64) -> Self {
        Self { dest, refused: true, ..Default::default() }
    }

    fn index_len(&self) -> u64 {
        if self.decodes.is_empty() {
            return 0;
        }
        // Even an all-empty indexed build needs a live, aligned index buffer.
        self.decodes.iter().map(|d| decoded_indices(d.2)).sum::<u64>().max(256)
    }

    /// An earlier build at this destination supersedes the map snapshot for this reservation.
    fn reservation(&self, earlier: &[Job], mapped: impl FnOnce() -> Option<BuildSource>) -> BuildPlan {
        let current = if self.flags & 0x20 == 0 {
            None
        } else if let Some(prior) = earlier.iter().rev().find(|j| j.dest == self.dest) {
            (!prior.refused).then_some(BuildSource {
                layout: (prior.top, prior.flags & ALLOW_UPDATE != 0, prior.flags & !0x20, prior.geom_sig),
                bytes: prior.placed_bytes,
                gpu: self.dest,
            })
        } else {
            mapped()
        };
        self.plan(current, self.dest)
    }

    fn plan(&self, current: Option<BuildSource>, gpu: u64) -> BuildPlan {
        plan_build(current, self.top, self.flags, self.geom_sig, gpu, self.info.ResultDataMaxSizeInBytes)
    }
}

fn clear_destination(dest: u64) {
    map().as_mut().and_then(|m| gone(m, dest));
}

/// A later refusal must not evict an earlier update's source or a bottom level
/// an earlier instance table may still name.
fn refuse_build(jobs: &mut Vec<Job>, dest: u64, clear: impl FnOnce(u64)) {
    if jobs.iter().any(|j| j.dest == dest || j.instances.is_some()) {
        jobs.push(Job::refusal(dest));
    } else {
        clear(dest);
    }
}

/// The structures the updates of one build call stand on, by the place of the
/// build in the call, read from [`MAP`] under one lock for the whole call. Only
/// what the call's space is reserved by: [`record_jobs`] looks each up again
/// where it records the build.
#[derive(Default)]
struct UpdateSources(smallvec::SmallVec<[Option<(u64, BuildSource)>; 8]>);

impl UpdateSources {
    /// `builds`: each build's destination and whether it is an update. `lock`
    /// is not called for a call with no update.
    fn read<M>(
        builds: impl Iterator<Item = (u64, bool)> + Clone,
        lock: impl FnOnce() -> M,
        find: impl Fn(&M, u64) -> Option<BuildSource>,
    ) -> Self {
        if !builds.clone().any(|(_, update)| update) {
            return Self::default();
        }
        let map = lock();
        Self(builds.map(|(dest, update)| update.then(|| find(&map, dest)).flatten().map(|s| (dest, s))).collect())
    }

    fn of(&self, build: usize) -> Option<BuildSource> {
        self.0.get(build).copied().flatten().map(|(_, s)| s)
    }

    /// `clear` takes the structure at `dest` out of the map: the call's later
    /// updates of it have none to stand on either.
    fn clear(&mut self, dest: u64, clear: impl FnOnce(u64)) {
        clear(dest);
        self.0.iter_mut().filter(|s| s.is_some_and(|(at, _)| at == dest)).for_each(|s| *s = None);
    }
}

fn recording_job(job: &Job, clear: impl FnOnce(u64)) -> bool {
    if job.refused {
        clear(job.dest);
    }
    !job.refused
}

const BUILD_SCRATCH_INLINE: usize = 16;
type BuildScratches = smallvec::SmallVec<[u64; BUILD_SCRATCH_INLINE]>;

fn collect_build_scratches(addresses: impl ExactSizeIterator<Item = u64>) -> BuildScratches {
    if addresses.len() <= BUILD_SCRATCH_INLINE {
        addresses.collect()
    } else {
        // Preserve the Vec collection path for large batches; the SmallVec
        // takes over its allocation rather than growing an inline list.
        BuildScratches::from_vec(addresses.collect())
    }
}

/// In place of the DLL's `BuildRaytracingAccelerationStructureBatched2X(list, count, descs)`:
/// the title's asks for compacted sizes (the descriptions' post-build information) are
/// answered from the host structures.
///
/// Each structure is built at its destination, in the block of the title's structure memory
/// it lies in, when its host size fits the range the title gave it ([`placed`], decided here,
/// where no lock of the layer is held: the arena's entries take a lock of the title's), with
/// the scratch the title gave it ([`title_scratch`]).
fn read_build_batch_with(
    base: u64,
    count: usize,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> (BuildScratches, Vec<(usize, u64, Result<Header, Refusal>, Vec<u64>)>) {
    if count == 0 || base == 0 {
        return (BuildScratches::new(), Vec::new());
    }
    // Batch-read all 80-byte build descriptions in one call when contiguous and readable;
    // fall back to per-entry reads if the batch spans an unreadable boundary.
    let batch: Option<Vec<RawBuildDesc>> = count
        .checked_mul(size_of::<RawBuildDesc>())
        .and_then(|bytes| u64::try_from(bytes).ok())
        .and_then(|bytes| base.checked_add(bytes))
        .and_then(|_| {
            let mut raw = vec![RawBuildDesc::default(); count];
            read_slice_with(base, &mut raw, read_bytes).then_some(raw)
        });
    let scratches = match &batch {
        Some(raw) => collect_build_scratches(raw.iter().map(|r| r.prefix.scratch)),
        None => collect_build_scratches((0..count).map(|i| {
            (i as u64)
                .checked_mul(80)
                .and_then(|off| base.checked_add(off))
                .and_then(|d| d.checked_add(0x28))
                .and_then(|a| read_with::<u64>(a, read_bytes))
                .unwrap_or(0)
        })),
    };
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let entry = if let Some(raw) = &batch {
            let p = raw[i].prefix;
            if p.dest == 0 {
                continue;
            }
            (p.dest, decode_header(p.inputs), post_asks_from_with(p.post_count, p.post_at, read_bytes))
        } else {
            let Some(d) = (i as u64).checked_mul(80).and_then(|off| base.checked_add(off)) else {
                continue;
            };
            if let Some(p) = read_with::<RawBuildDescPrefix>(d, read_bytes) {
                if p.dest == 0 {
                    continue;
                }
                (p.dest, decode_header(p.inputs), post_asks_from_with(p.post_count, p.post_at, read_bytes))
            } else {
                let Some(dest) = read_with::<u64>(d, read_bytes).filter(|&a| a != 0) else { continue };
                let posts = match (
                    d.checked_add(0x30).and_then(|a| read_with::<u32>(a, read_bytes)),
                    d.checked_add(0x38).and_then(|a| read_with::<u64>(a, read_bytes)),
                ) {
                    (Some(n), Some(at)) => post_asks_from_with(n, at, read_bytes),
                    _ => Vec::new(),
                };
                let hdr = d
                    .checked_add(8)
                    .map_or(Err(Refusal::Unreadable), |a| header_with(a, read_bytes));
                (dest, hdr, posts)
            }
        };
        entries.push((i, entry.0, entry.1, entry.2));
    }
    (scratches, entries)
}

pub(crate) fn built(list: usize, count: u32, descs: *const u8) {
    let Some(ready) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let count = count.min(4096) as usize;
    // Every description's scratch address (+0x28): each build's range ends where the next of
    // the call begins.
    let (scratches, entries) = read_build_batch_with(descs as u64, count, &mut read_title_bytes);
    let mut sources = UpdateSources::read(
        entries.iter().map(|(_, dest, hdr, _)| (*dest, hdr.is_ok_and(|h| h.flags & 0x20 != 0))),
        map_read,
        |m, dest| m.as_ref().and_then(|m| m.get(&dest)).map(BuildSource::from),
    );
    let mut jobs: Vec<Job> = Vec::new();
    for (k, (i, dest, hdr, posts)) in entries.into_iter().enumerate() {
        if let Some(mut job) = job_with_header(dest, hdr) {
            job.posts = posts;
            size_job(ready, &mut job);
            // An update writes where its source stands and needs the source's bytes (D3D12: "the
            // memory requirement for the output acceleration structure is the same as in the
            // input"), not a full build's: the title updates a compacted structure in the range
            // it allocated at the compacted size. An update with no structure to update is made
            // a full build ([`record_jobs`]) and needs a full build's.
            let plan = job.reservation(&jobs, || sources.of(k));
            let need = plan.bytes;
            let what = match (plan.updating(), job.flags & 0x20 != 0) {
                (true, _) => "an update",
                (_, true) => "an incompatible update, a full build",
                _ => "a build",
            };
            let Some((block, span)) = placed(dest, need, what) else {
                refuse_build(&mut jobs, dest, |dest| sources.clear(dest, clear_destination));
                continue;
            };
            let Some((scratch, scratch_resource)) = title_scratch(scratches[i], &scratches) else {
                refuse_build(&mut jobs, dest, |dest| sources.clear(dest, clear_destination));
                continue;
            };
            job.block = Some(block);
            job.span = span;
            job.placed_bytes = need;
            job.scratch = Some(scratch);
            job.copies_end = copies_asked();
            job.scratch_resource = scratch_resource;
            jobs.push(job);
        } else {
            refuse_build(&mut jobs, dest, |dest| sources.clear(dest, clear_destination));
        }
    }
    record(list, jobs, false);
}

/// The scratch the title gave the build: its address `at` in the
/// title's scratch buffer (`rt_BuildBvhBatch_dup` hands each build of a batch the next range
/// of it, on 256 bytes, of the size its prebuild returned, the host's), as the host address
/// of the buffer's copy, and the bytes to the next build's range in the same call (`all`, the
/// call's scratch addresses) or to the buffer's end. The title's buffer is memory the card
/// owns (`gbuf_new_rw_transient`: the alias pool or the write-combined heap), whose copy is a
/// buffer in the card's memory with unordered access that nothing copies in or out
/// (`crate::shadow`, `owned_copy`), kept by the list it is used on; between batches that
/// reuse the buffer the title puts an unordered access barrier, as on the console. Refused,
/// counted, when the description names no scratch, the address
/// is in no memory the card owns, or its host address is not on 256 bytes.
fn title_scratch(at: u64, all: &[u64]) -> Option<((u64, u64), Option<ID3D12Resource>)> {
    let refuse = |why: usize| {
        C[why].fetch_add(1, Ordering::Relaxed);
        None
    };
    if at == 0 {
        return refuse(C_SCRATCH_NONE);
    }
    let Some(copy) = crate::shadow::find(at, 1).filter(|c| c.owned()) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: a build's scratch is not in memory the card owns; refused"
            );
        });
        return refuse(C_SCRATCH_NOT_OWNED);
    };
    let left = copy.left(at);
    let range = all.iter().filter(|&&s| s > at).min().map_or(left, |&next| (next - at).min(left));
    let gpu = copy.gpu(at);
    // D3D12 wants a build's scratch on 256 bytes; the title's are (its cursor steps by 256 from
    // its buffer's start), so the host's are when the copy begins where the title's buffer does.
    if !gpu.is_multiple_of(256) {
        return refuse(C_SCRATCH_UNALIGNED);
    }
    let scratch_resource = if crate::barriers::scoped_rt_barriers()
        && !copy.uploaded()
        && !copy.aliased_pool()
        && !copy.has_grids()
        && !copy.pieces_buffer()
        && !copy.window()
    {
        Some(copy.buffer.clone())
    } else {
        None
    };
    COPIES.with(|c| c.borrow_mut().push((copy, at, range)));
    Some(((gpu, range), scratch_resource))
}

fn post_asks_from_with(
    n: u32,
    at: u64,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> Vec<u64> {
    let entries = n.min(16) as usize;
    if entries == 0 || at == 0 {
        return Vec::new();
    }
    // Read all `entries` descriptors in one stack-buffered call (up to 16 * 16 = 256 bytes,
    // stopping after the last entry's 12 active bytes so trailing padding never touches an
    // adjacent page); fall back to one 12-byte read per entry if the batch read fails.
    let mut buf = [0u8; 16 * size_of::<RawPostBuildDesc>()];
    let span = (entries - 1) * size_of::<RawPostBuildDesc>() + POST_BUILD_ACTIVE_BYTES;
    let batch_ok = at.checked_add(span as u64).is_some() && read_bytes(at, &mut buf[..span]);
    let mut asks = Vec::new();
    for p in 0..entries {
        let entry = if batch_ok {
            let off = p * size_of::<RawPostBuildDesc>();
            decode_post_build_entry(&buf[off..off + POST_BUILD_ACTIVE_BYTES])
        } else {
            at.checked_add((p as u64) * 16)
                .and_then(|addr| read_with::<[u8; POST_BUILD_ACTIVE_BYTES]>(addr, read_bytes))
                .and_then(|raw| decode_post_build_entry(&raw))
        };
        let Some((dest, kind)) = entry else { continue };
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

/// The compacted-size asks of a build description's post-build descriptions (`n` entries at
/// `at`, each D3D12's 16 bytes: destination then info type). Asks of another type are counted
/// and not answered (the first of each type said once).
#[cfg_attr(not(test), allow(dead_code))]
fn post_asks_from(n: u32, at: u64) -> Vec<u64> {
    post_asks_from_with(n, at, &mut read_title_bytes)
}

fn read_rehydrate_batch_with(
    base: u64,
    count: usize,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> Vec<(u64, u64, u64, Result<Header, Refusal>)> {
    if count == 0 || base == 0 {
        return Vec::new();
    }
    let batch: Option<Vec<RawRehydrateDesc>> = count
        .checked_mul(size_of::<RawRehydrateDesc>())
        .and_then(|bytes| u64::try_from(bytes).ok())
        .and_then(|bytes| base.checked_add(bytes))
        .and_then(|_| {
            let mut raw = vec![RawRehydrateDesc::default(); count];
            read_slice_with(base, &mut raw, read_bytes).then_some(raw)
        });
    match &batch {
        Some(raw) => raw
            .iter()
            .enumerate()
            .filter(|(_, r)| r.dest != 0)
            .filter_map(|(i, r)| {
                let d = (i as u64).checked_mul(48).and_then(|off| base.checked_add(off))?;
                Some((i as u64, d, r.dest, decode_header(r.inputs)))
            })
            .collect(),
        None => (0..count as u64)
            .filter_map(|i| {
                let d = i.checked_mul(48).and_then(|off| base.checked_add(off))?;
                if let Some(r) = read_with::<RawRehydrateDesc>(d, read_bytes) {
                    (r.dest != 0).then(|| (i, d, r.dest, decode_header(r.inputs)))
                } else {
                    let dest = read_with::<u64>(d, read_bytes).filter(|&a| a != 0)?;
                    let hdr = d
                        .checked_add(8)
                        .map_or(Err(Refusal::Unreadable), |a| header_with(a, read_bytes));
                    Some((i, d, dest, hdr))
                }
            })
            .collect(),
    }
}

/// In place of the DLL's `RehydrateRaytracingAccelerationStructureBatched2X(list, count, descs,
/// cpu)`: full builds from the descriptions' inputs. Diagnostics builds also count the opaque
/// bits of the dehydrated leaves against the geometries' flags ([`leaf_flags`]).
pub(crate) fn rehydrated(list: usize, count: u32, descs: *const u8, cpu: *const u64) {
    let Some(ready) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let count = count.min(4096) as usize;
    let mut jobs = Vec::new();
    // (the description's index, its address, its destination, its pre-decoded inputs header)
    let dests = read_rehydrate_batch_with(descs as u64, count, &mut read_title_bytes);
    // A rehydrate where a structure stands: the title rehydrates a blob again while its
    // resource is loaded (or names one where its memory was not seen taken back).
    let over = map_read().as_ref().map_or(0, |m| dests.iter().filter(|e| m.contains_key(&e.2)).count());
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    for (i, d, dest, hdr) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = (i, d);
        if let Some(mut job) = job_with_header(dest, hdr) {
            job.flags &= !0x20;
            if compact::on() && compact::takes(job.top, job.count, job.flags) {
                job.flags |= ALLOW_COMPACTION;
                job.compacts = true;
            }
            size_job(ready, &mut job);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&job, d, cpu as u64, i);
            job.copies_end = copies_asked();
            jobs.push(job);
        } else {
            refuse_build(&mut jobs, dest, clear_destination);
        }
    }
    record(list, jobs, true);
}

/// In place of the DLL's `CopyRaytracingAccelerationStructure(list, dest, source, mode)`: a
/// copy in the compacting mode (D3D12's, 1) of a source built with `ALLOW_COMPACTION`, not kept
/// whole ([`kept_whole`]), whose compacted size the card has written compacts the host
/// structure to that size; any other copy is a clone, counted by why. The copy is made at its
/// destination, in its block, when its size fits the range the title gave it ([`placed`]).
pub(crate) fn copied(list: usize, dest: u64, source: u64, mode: u32) {
    let Some(ready) = ready() else { return };
    const COMPACT: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32;
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    if mode != COMPACT && mode != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE.0 as u32 {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&mode) {
            said.push(mode);
            tracing::warn!(
                mode,
                "host ray tracing: a structure copy of a mode other than clone and compact; made as a clone"
            );
        }
    }
    // Snapshot the source for placement. The map is not held over the
    // title's arena entries ([`placed`]), so validate again before recording.
    let sized = map_read().as_ref().and_then(|m| m.get(&source)).map(|from| {
        let compact = (mode == COMPACT)
            .then(|| {
                if let Some(why) = AsClone::of(from.compactable, || keeps_whole(from.updatable)) {
                    why.count();
                    return None;
                }
                let n = from.compacted_size();
                if n.is_none() {
                    C[C_COMPACT_UNREAD].fetch_add(1, Ordering::Relaxed);
                }
                n
            })
            .flatten();
        (compact, (from.gpu, from.size, from.top))
    });
    let Some((compact, source_layout)) = sized else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        map().as_mut().and_then(|m| gone(m, dest));
        return;
    };
    let size = compact.unwrap_or(source_layout.1);
    // At the destination, in its block, when it fits the range the title gave it.
    let Some((placement, span)) = placed(dest, size, if compact.is_some() { "a compaction copy" } else { "a copy" }) else {
        clear_destination(dest);
        return;
    };
    let block = placement.resource;
    let done = crate::list::with_recording(list as crate::object::This, 4, |l| {
        let mut guard = map();
        let m = guard.get_or_insert_with(BTreeMap::new);
        let Some(from) = m.get(&source) else {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            gone(m, dest);
            return false;
        };
        // A replacement may need a larger destination or a different
        // source interval. A compact destination cannot hold a full clone.
        // (its compacted copy may have taken a prebuilt one's place since: smaller, so a clone
        // of it fits as well)
        let compacted_since = compact.is_none()
            && from.lease.is_some()
            && compact::stands_in(compact::on(), (from.size, from.top), (source_layout.1, source_layout.2));
        if ((from.gpu, from.size, from.top) != source_layout && !compacted_since)
            || (compact.is_some()
                && (!from.compactable || keeps_whole(from.updatable) || from.compacted_size() != compact))
        {
            gone(m, dest);
            return false;
        }
        let from_size = from.size;
        let from_lease = from.lease.clone();
        let (from_gpu, top, holds) = (from.gpu, from.top, from.holds.clone());
        let (build_flags, geom_sig) = (from.build_flags, from.geom_sig);
        // A compacted structure takes updates as its source did (D3D12 keeps in it what an
        // update needs while ALLOW_UPDATE is set, and an update's output needs its input's
        // bytes: the title updates it in place, in the range of the compacted size) and is not
        // compacted again; a clone keeps the source's flags and compacted size.
        let (updatable, compactable, compacted, updated) = match compact {
            Some(_) => (from.updatable, false, None, None),
            None => (from.updatable, from.compactable, from.compacted.clone(), from.updated.clone()),
        };
        if let Some(n) = compact {
            C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
            C[C_COMPACTED_FROM].fetch_add(from.size, Ordering::Relaxed);
            C[C_COMPACTED_TO].fetch_add(n, Ordering::Relaxed);
        }
        let (from_resource, from_span) = (from.resource.clone(), from.span.clone());
        let from_indices = from.indices.clone();
        let (from_range, ranges) = (from.range.clone(), from.ranges.clone());
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            gone(m, dest);
            return false;
        };
        let (resource, gpu) = (block, dest);
        // The copy's positions: the destination's own range again where it holds them, else a
        // new one.
        let fits = |s: &Structure| s.range.as_ref().zip(from_range.as_ref()).is_some_and(|(d, f)| d.len >= f.len);
        let range = from_range.as_ref().and_then(|f| {
            let own = m.get(&dest).filter(|s| s.top == top && fits(s)).and_then(|s| s.range.clone());
            own.or_else(|| allocate(f.len, f.triangles, f.array))
        });
        if top && from_range.is_some() && range.is_none() {
            // No room for the instance array: no host structure.
            gone(m, dest);
            return false;
        }
        let how = if compact.is_some() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        l.keep(&from_resource);
        l.keep(&resource);
        keep_span(l, &from_span);
        keep_span(l, &span);
        put(
            m,
            dest,
            Structure {
                resource: resource.clone(),
                gpu,
                size,
                lease: None,
                span,
                top,
                updatable,
                build_flags,
                geom_sig,
                holds,
                range: range.clone(),
                ranges,
                compactable,
                compacted,
                updated,
                indices: from_indices,
            },
        );
        // Publish under the same lock as the source snapshot, as for builds.
        // Retain both placements independently of subsequent map changes.
        drop(guard);
        if let Some(lease) = from_lease {
            l.hold(Box::new(lease));
        }
        let copy_positions = from_range.is_some() && range.is_some();
        let structures = [rt_interval(from_gpu, from_size), rt_interval(gpu, size)];
        let positions = from_range.iter().chain(range.iter()).map(|r| pool_interval(&ready.copies, r));
        let on_wine = crate::host::on_wine();
        record_structure_copy_before_with_wine(
            l,
            &from_resource,
            &resource,
            &ready.copies.pool,
            copy_positions,
            top,
            structures.into_iter().chain(positions),
            on_wine,
        );
        // SAFETY: both structures and their backing are retained on the open list.
        unsafe { l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how) };
        crate::barriers::mark_dirty(l, crate::barriers::DIRTY_ALL);
        if let (Some(f), Some(r)) = (&from_range, &range) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        }
        record_structure_copy_after_with_wine(l, &resource, &ready.copies.pool, copy_positions, on_wine);
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(dest, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m.get(&source).map(|f| f.geometries.clone()).unwrap_or_default();
                m.insert(dest, Made { how: format!("copied from {source:#x}"), geometries });
            });
        }
        from_range.is_some() && range.is_some()
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// The host form of a structure's pre-decoded D3D12 inputs header at `dest`; on refusal the
/// caller clears the destination in batch order.
fn job_with_header(dest: u64, hdr: Result<Header, Refusal>) -> Option<Job> {
    let refuse = |r: Refusal| -> Option<Job> {
        r.count();
        None
    };
    let Header { top, flags, count, descs: at } = match hdr {
        Ok(h) => h,
        Err(r) => return refuse(r),
    };
    let mut job = Job { dest, top, flags, count, ..Default::default() };
    if count == 0 {
        return Some(job);
    }
    if top {
        // 64-byte instance descriptions in title memory.
        let len = u64::from(count) * 64;
        let Some(copy) = crate::shadow::find(at, len).filter(|c| c.left(at) >= len) else {
            return refuse(Refusal::NoCopy);
        };
        let gpu = copy.gpu(at);
        if gpu % 4 != 0 {
            return refuse(Refusal::Alignment);
        }
        job.instances = Some((gpu, (gpu & 15) as u32));
        #[cfg(feature = "diagnostics")]
        {
            let mut d = vec![[0u32; 16]; count.min(1 << 16) as usize];
            // SAFETY: plain data of that many bytes.
            let bytes = unsafe { std::slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64) };
            // Title memory holds the descriptions as the CPU wrote them, which is
            // what the build reads, also when the ring member is a buffer the GPU
            // owns (its shader writes come after the build): not a stale read.
            if crate::host::read_title(at as *const u8, bytes) {
                job.described = d;
            }
        }
        COPIES.with(|c| c.borrow_mut().push((copy, at, len)));
        return Some(job);
    }
    let mut copies = Vec::new();
    let res = for_each_geometry_desc(at, count.min(MOST_GEOMETRIES), 0, |described| {
        let (g, decode, positions, transform, seen) = geometry_from_described(described, &mut copies)?;
        if let Some((source, triangles, swap, ib_bytes)) = decode {
            job.decodes.push((job.geometries.len(), source, triangles, swap, ib_bytes));
        }
        if let Some((source, stride)) = positions {
            // SAFETY: triangle descriptions (`geometry_from_described` makes only those).
            let vertices = unsafe { g.Anonymous.Triangles.VertexCount };
            job.positions.push((job.geometries.len(), source, vertices, stride));
        }
        if let Some((at, bytes)) = transform {
            job.transforms.push((job.geometries.len(), at, bytes));
        }
        job.geometries.push(g);
        #[cfg(feature = "diagnostics")]
        job.sources.push(seen);
        #[cfg(not(feature = "diagnostics"))]
        let () = seen;
        Ok(())
    });
    if let Err(r) = res {
        return refuse(r);
    }
    COPIES.with(|c| c.borrow_mut().extend(copies));
    Some(job)
}

/// The host's sizes of `job` built in full (an update's scratch beside them), into
/// [`Job::info`]: the prebuild of the inputs the build will take, with the addresses the
/// build sets later (transforms, decoded indices and positions, the instances) present.
fn size_job(ready: &Ready, job: &mut Job) {
    let stand_in = ready.empty_gpu;
    let mut geometries = job.geometries.clone();
    for g in job.transforms.iter().map(|t| t.0) {
        geometries[g].Anonymous.Triangles.Transform3x4 = stand_in;
    }
    for g in job.decodes.iter().map(|d| d.0) {
        geometries[g].Anonymous.Triangles.IndexBuffer = stand_in;
    }
    for g in job.positions.iter().map(|p| p.0) {
        geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = stand_in;
    }
    let instances = if job.top && job.count > 0 { stand_in } else { 0 };
    job.geom_sig = geom_signature(job.top, job.count, &geometries);
    let inputs = host_inputs(job.top, job.flags & !0x20, job.count, &geometries, instances);
    job.info = host_sizes(&ready.device, &inputs, &geometries);
}

thread_local! {
    /// Host copies the jobs being made read, with the title range: brought up to date on the
    /// list the jobs are recorded on.
    static COPIES: std::cell::RefCell<Vec<(Arc<crate::shadow::Shadow>, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn copies_asked() -> usize {
    COPIES.with(|c| c.borrow().len())
}

/// The component bytes of a vertex format the host builds from (tier 1.1), `None` for
/// others.
fn component(format: u32) -> Option<u64> {
    match format {
        6 | 16 | 24 => Some(4),
        10 | 34 | 13 | 37 | 11 | 35 => Some(2),
        28 | 31 | 49 | 51 => Some(1),
        _ => None,
    }
}

/// The bytes of one vertex of a format [`component`] takes.
fn vertex_bytes(format: u32) -> u64 {
    match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        _ => 2,
    }
}

/// What [`geometry`] says of the title's side of a geometry: its [`Source`] in diagnostics
/// builds, nothing in others.
#[cfg(feature = "diagnostics")]
type Seen = Source;
#[cfg(not(feature = "diagnostics"))]
type Seen = ();

/// Geometries of one bottom level the host builds and sizes at most (the rest of a longer
/// list are not built).
const MOST_GEOMETRIES: u32 = 1 << 16;

/// The 24-byte D3D12 inputs at `at` (type, flags, count, layout, pointer) as the host takes
/// them: the level, the D3D12 build flags (the title's bits above them dropped), the count, the
/// title address of the instance or geometry descriptions. A layout other than an array is
/// refused (with descriptions to read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    top: bool,
    flags: u32,
    count: u32,
    descs: u64,
}

fn decode_header(raw: RawInputsHeader) -> Result<Header, Refusal> {
    if raw.count > 0 && raw.layout != 0 {
        return Err(Refusal::Layout);
    }
    Ok(Header { top: raw.kind == 0, flags: raw.flags & 0x3F, count: raw.count, descs: raw.descs })
}

#[cfg(test)]
fn decode_header_bytes(bytes: &[u8]) -> Result<Header, Refusal> {
    let b: &[u8; 24] = bytes.get(..24).and_then(|s| s.try_into().ok()).ok_or(Refusal::Unreadable)?;
    decode_header(RawInputsHeader {
        kind: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        flags: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        count: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        layout: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        descs: u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]),
    })
}

fn header_with(
    at: u64,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<Header, Refusal> {
    let raw = read_with::<RawInputsHeader>(at, read_bytes).ok_or(Refusal::Unreadable)?;
    decode_header(raw)
}

fn header(at: u64) -> Result<Header, Refusal> {
    header_with(at, &mut read_title_bytes)
}

/// A geometry description as the host builds it, from its 56 bytes alone ([`describe`]), and
/// the title's side of it that the build reads buffers by.
struct Described {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    /// The title's index and vertex formats, the description's transform field (an address, or
    /// at a prebuild a marker: 0 none, else one), index and vertex counts, index and vertex
    /// buffers (title addresses), stride (the low 15 bits), corner swap (stride bit 15).
    index_format: u32,
    vertex_format: u32,
    transform: u64,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride: u64,
    swap: bool,
}

fn decode_geometry(raw: RawGeometryDesc, stand_in: u64) -> Result<Described, Refusal> {
    if raw.kind != 0 {
        return Err(Refusal::Procedural);
    }
    let flags = raw.flags;
    let transform = raw.transform;
    let (index_format, vertex_format) = (raw.index_format, raw.vertex_format);
    let (indices, vertices) = (raw.indices, raw.vertices);
    let (ib, vb) = (raw.ib, raw.vb);
    let stride_word = raw.stride_word;
    // The console's stride is the low 15 bits; bit 15 swaps corners 0 and 2 of a packed
    // index buffer's triangles.
    let stride = stride_word & 0x7FFF;
    let swap = stride_word & 0x8000 != 0;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    if vertices > 0 && !stride.is_multiple_of(comp) {
        return Err(Refusal::Alignment);
    }
    // What the build reads: the decoded positions of format 16, else the title's vertices.
    let (vertex_host, stride_host) =
        if vertex_format == 16 { (DXGI_FORMAT_R32G32B32_FLOAT, 12) } else { (DXGI_FORMAT(vertex_format as i32), stride) };
    let (index_host, count_host) = match index_format {
        0 => (DXGI_FORMAT_UNKNOWN, indices),
        57 | 42 => (DXGI_FORMAT(index_format as i32), indices),
        53 => (DXGI_FORMAT_R16_UINT, indices / 3 * 3),
        _ => return Err(Refusal::IndexFormat),
    };
    let present = |yes: bool| if yes { stand_in } else { 0 };
    let desc = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32 & 3),
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: present(transform != 0),
                IndexFormat: index_host,
                VertexFormat: vertex_host,
                IndexCount: count_host,
                VertexCount: vertices,
                IndexBuffer: present(index_format != 0),
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: present(vertices > 0),
                    StrideInBytes: stride_host,
                },
            },
        },
    };
    Ok(Described { desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap })
}

#[cfg(test)]
fn decode_geometry_bytes(bytes: &[u8], stand_in: u64) -> Result<Described, Refusal> {
    if bytes.len() < size_of::<RawGeometryDesc>() {
        if let Some(kind_bytes) = bytes.get(..4) {
            let kind = u32::from_le_bytes([kind_bytes[0], kind_bytes[1], kind_bytes[2], kind_bytes[3]]);
            if kind != 0 {
                return Err(Refusal::Procedural);
            }
        }
        return Err(Refusal::Unreadable);
    }
    let u32_at = |off: usize| u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    let u64_at = |off: usize| {
        u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ])
    };
    decode_geometry(
        RawGeometryDesc {
            kind: u32_at(0),
            flags: u32_at(4),
            transform: u64_at(8),
            index_format: u32_at(16),
            vertex_format: u32_at(20),
            indices: u32_at(24),
            vertices: u32_at(28),
            ib: u64_at(32),
            vb: u64_at(40),
            stride_word: u64_at(48),
        },
        stand_in,
    )
}

fn describe_with(
    g: u64,
    stand_in: u64,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<Described, Refusal> {
    let Some(raw) = read_with::<RawGeometryDesc>(g, read_bytes) else {
        // Preserve legacy error precedence when a procedural descriptor's type dword is
        // readable at a page boundary even though the full 56-byte triangle layout is not.
        if read_with::<u32>(g, read_bytes).is_some_and(|kind| kind != 0) {
            return Err(Refusal::Procedural);
        }
        return Err(Refusal::Unreadable);
    };
    decode_geometry(raw, stand_in)
}

/// The geometry description (56 bytes: type, flags, transform, index format, vertex format,
/// index count, vertex count, index buffer, vertex buffer, stride) at `g` in host form, reading
/// no buffer: what the build takes ([`geometry_from_described`] sets its addresses) and the
/// prebuild sizes ([`prebuild`]), so that the title is told the sizes of what the host builds.
/// The host's formats: format 16 (quantised positions) decoded to R32G32B32_FLOAT with a stride
/// of 12, the packed index format 53 decoded to R16_UINT, three indices a triangle (what the
/// title tells its prebuilds: 57 and that count). D3D12's prebuild may look at whether an
/// address is null and at nothing behind it: each address the build will have (a transform where
/// the field is not 0, an index buffer where there is an index format, a vertex buffer where
/// there are vertices) is `stand_in` here, the others 0.
#[cfg_attr(not(test), allow(dead_code))]
fn describe(g: u64, stand_in: u64) -> Result<Described, Refusal> {
    describe_with(g, stand_in, &mut read_title_bytes)
}

fn for_each_geometry_desc_with(
    at: u64,
    count: u32,
    stand_in: u64,
    read_bytes: &mut impl FnMut(u64, &mut [u8]) -> bool,
    mut f: impl FnMut(Described) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    const CHUNK: usize = 64;
    let total = count as usize;
    let mut buf = [RawGeometryDesc::default(); CHUNK];
    let mut done = 0usize;
    while done < total {
        let take = (total - done).min(CHUNK);
        if at == 0 {
            return Err(Refusal::Unreadable);
        }
        let Some(chunk_at) = (done as u64).checked_mul(56).and_then(|off| at.checked_add(off)) else {
            return Err(Refusal::Unreadable);
        };
        let chunk_ok = chunk_at.checked_add((take as u64) * 56).is_some()
            && read_slice_with(chunk_at, &mut buf[..take], read_bytes);
        if chunk_ok {
            for &raw in &buf[..take] {
                f(decode_geometry(raw, stand_in)?)?;
            }
        } else {
            for j in 0..take {
                let Some(entry_at) = chunk_at.checked_add((j as u64) * 56) else {
                    return Err(Refusal::Unreadable);
                };
                f(describe_with(entry_at, stand_in, read_bytes)?)?;
            }
        }
        done += take;
    }
    Ok(())
}

/// Reads and decodes `count` contiguous 56-byte geometry descriptions at `at` in stack-buffered
/// chunks of up to 64, falling back to per-entry [`describe`] if a chunk read fails.
fn for_each_geometry_desc(
    at: u64,
    count: u32,
    stand_in: u64,
    f: impl FnMut(Described) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    for_each_geometry_desc_with(at, count, stand_in, &mut read_title_bytes, f)
}

/// D3D12 inputs of a structure: `count` instances at `instances` for a top level, `geometries`
/// for a bottom level. The prebuild and the build make theirs here.
fn host_inputs(
    top: bool,
    flags: u32,
    count: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: if top {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
        },
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: if top { count } else { geometries.len() as u32 },
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if top {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometries.as_ptr() }
        },
    }
}

// ---- the host's sizes, kept by the inputs they are of ----

/// The dwords of keys [`SIZES`] keeps at most (1 MiB of them): a bottom level of one geometry is
/// [`SIZES_HEAD`] + [`SIZES_GEOMETRY`] dwords, so some 20,000 of those. Not measured: the
/// distinct inputs of a run (the report counts the times the bound emptied it).
const SIZES_WORDS: usize = 1 << 18;
/// Dwords of a key before its geometries, and for each geometry ([`sizes_key`]).
const SIZES_HEAD: usize = 5;
const SIZES_GEOMETRY: usize = 8;

/// Asks of the host's sizes since the last report ([`host_sizes`]; diagnostics builds, which
/// ask the device every time and compare): the device's answer was the one kept, was another
/// than the one kept, was asked for inputs with none kept and kept, was asked for inputs with
/// no key; and the times the bound emptied the kept ones.
#[cfg(feature = "diagnostics")]
const SIZED_KEPT: usize = 0;
#[cfg(feature = "diagnostics")]
const SIZED_DIFFERENT: usize = 1;
#[cfg(feature = "diagnostics")]
const SIZED_ASKED: usize = 2;
#[cfg(feature = "diagnostics")]
const SIZED_UNKEYED: usize = 3;
#[cfg(feature = "diagnostics")]
const SIZED_EMPTIED: usize = 4;
#[cfg(feature = "diagnostics")]
static SIZED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The host device's sizes (result, scratch, update scratch) by [`sizes_key`]. D3D12 sizes a
/// structure from its inputs' CPU parameters alone ("It may not inspect/dereference any GPU
/// virtual addresses, other than to check to see if a pointer is NULL or not"), and the sizes
/// it reports hold for every later build with those inputs. The layer already takes one answer
/// for another's: the title sizes a structure's memory by its prebuild, and the build is sized
/// by an ask of its own ([`size_job`]) of the same inputs. So the answer kept for a key is given
/// to every ask with that key. D3D12 does not say in so many words that two asks answer alike:
/// diagnostics builds ask every time and count an answer that differs. The process has one
/// device ([`READY`]), so a key names none.
#[derive(Default)]
struct Sizes {
    by_key: HashMap<Box<[u32]>, [u64; 3]>,
    /// Dwords of the keys kept.
    words: usize,
}

impl Sizes {
    fn get(&self, key: &[u32]) -> Option<[u64; 3]> {
        self.by_key.get(key).copied()
    }

    /// Keeps `sizes` for `key` within `most` dwords of keys. Where that takes the room of the
    /// ones kept before, they are taken out and returned, for the caller to drop outside the
    /// lock this is under. A key longer than `most` is not kept.
    fn keep(&mut self, key: &[u32], sizes: [u64; 3], most: usize) -> Option<Sizes> {
        if let Some(kept) = self.by_key.get_mut(key) {
            *kept = sizes;
            return None;
        }
        if key.len() > most {
            return None;
        }
        let emptied = (self.words + key.len() > most).then(|| std::mem::take(self));
        self.by_key.insert(key.into(), sizes);
        self.words += key.len();
        emptied
    }
}

static SIZES: std::sync::RwLock<Option<Sizes>> = std::sync::RwLock::new(None);

thread_local! {
    /// The key of the ask being answered ([`host_sizes`]), kept for its capacity.
    static SIZES_KEY: std::cell::Cell<Vec<u32>> = const { std::cell::Cell::new(Vec::new()) };
}

/// Everything D3D12 may size a structure from, as dwords in `key` (emptied first): the level,
/// the build flags, the count, the layout and whether a top level has instances; for a bottom
/// level, each geometry's flags, which of its transform, index buffer and vertex buffer it has,
/// its formats, counts and stride. An address is in it only as there or not. False for inputs
/// it does not take: a geometry that is not triangles ([`decode_geometry`] makes no other), or a
/// count that is not `geometries`, or a key larger than the bound; their sizes are asked of the device every time.
fn sizes_key(
    key: &mut Vec<u32>,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> bool {
    key.clear();
    let top = inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
    // SAFETY: a top level's inputs hold its instances' address (`host_inputs`), read as a
    // number.
    let instances = top && unsafe { inputs.Anonymous.InstanceDescs } != 0;
    key.extend_from_slice(&[
        inputs.Type.0 as u32,
        inputs.Flags.0 as u32,
        inputs.NumDescs,
        inputs.DescsLayout.0 as u32,
        u32::from(instances),
    ]);
    debug_assert_eq!(key.len(), SIZES_HEAD);
    if top {
        return true;
    }
    if inputs.NumDescs as usize != geometries.len() {
        return false;
    }
    // The scratch key is thread-local and retained for reuse. Do not build an uncacheable
    // key: a huge BLAS would otherwise allocate and retain an unbounded Vec on each worker.
    if geometries.len() > (SIZES_WORDS - SIZES_HEAD) / SIZES_GEOMETRY {
        return false;
    }
    key.reserve(geometries.len() * SIZES_GEOMETRY);
    for d in geometries {
        if d.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            return false;
        }
        // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
        let t = unsafe { d.Anonymous.Triangles };
        let present = u32::from(t.Transform3x4 != 0)
            | u32::from(t.IndexBuffer != 0) << 1
            | u32::from(t.VertexBuffer.StartAddress != 0) << 2;
        let stride = t.VertexBuffer.StrideInBytes;
        key.extend_from_slice(&[
            d.Flags.0 as u32,
            present,
            t.IndexFormat.0 as u32,
            t.VertexFormat.0 as u32,
            t.IndexCount,
            t.VertexCount,
            stride as u32,
            (stride >> 32) as u32,
        ]);
    }
    debug_assert_eq!(key.len(), SIZES_HEAD + geometries.len() * SIZES_GEOMETRY);
    true
}

/// How [`sizes_with`] answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answered {
    /// With the sizes kept for the key (`check`: which the device gave again).
    Kept,
    /// With the device's, where the sizes kept for the key were others (`check` only).
    Different,
    /// With the device's, now kept for the key; `emptied`: the bound emptied the ones kept
    /// before.
    Asked { emptied: bool },
    /// With the device's, for inputs with no key.
    Unkeyed,
}

/// The sizes of the inputs of `key` (`None`: inputs [`sizes_key`] does not take): those `kept`
/// for it, else the device's (`ask`), kept for the next ask within `most` dwords of keys. With
/// `check` the device is asked every time and its answer taken, compared with the one kept.
/// `ask` runs with no lock held.
fn sizes_with(
    kept: &std::sync::RwLock<Option<Sizes>>,
    key: Option<&[u32]>,
    most: usize,
    check: bool,
    ask: impl FnOnce() -> [u64; 3],
) -> ([u64; 3], Answered) {
    let Some(key) = key else { return (ask(), Answered::Unkeyed) };
    let found = {
        let guard = kept.read().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|s| s.get(key))
    };
    if let Some(sizes) = found {
        if !check {
            return (sizes, Answered::Kept);
        }
        let now = ask();
        return (now, if now == sizes { Answered::Kept } else { Answered::Different });
    }
    let sizes = ask();
    // (the ones emptied are dropped after the lock is: the statement's guard goes first)
    let emptied =
        kept.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Sizes::default).keep(key, sizes, most);
    (sizes, Answered::Asked { emptied: emptied.is_some() })
}

/// [`sizes_cache_on`] of a value already read: `LARP_RT_SIZES_CACHE`, on only for an on word.
/// Unset, empty, an off word or any other value (that one with a warning) is off.
fn sizes_cache_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_RT_SIZES_CACHE", value).unwrap_or(false)
}

/// Whether the host's sizes are kept by their inputs ([`Sizes`]): `LARP_RT_SIZES_CACHE`, off by
/// default until a matched main-against-this measurement shows the kept sizes pay for their key
/// and lock. Read once.
fn sizes_cache_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = sizes_cache_value(std::env::var_os("LARP_RT_SIZES_CACHE").as_deref());
        tracing::info!(on, "host ray tracing: structure sizes kept by their inputs (LARP_RT_SIZES_CACHE)");
        on
    })
}

/// The host device's sizes of a structure of `inputs` (a bottom level's descriptions
/// `geometries`, as `inputs` points at them): what
/// `GetRaytracingAccelerationStructurePrebuildInfo` answers. With `LARP_RT_SIZES_CACHE` off (the
/// default) the device is asked at every prebuild, build and update, as before the sizes were
/// kept. With it on, the device is asked once for each distinct inputs ([`Sizes`]); diagnostics
/// builds then ask every time and count a kept answer that differs (said, the first 8).
fn host_sizes(
    device: &ID3D12Device5,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
    let ask = || {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: inputs whose descriptions live through the call; D3D12 reads no address.
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
        [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes]
    };
    let sizes = sizes_kept_or_asked(&SIZES, sizes_cache_on(), inputs, geometries, ask);
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
        ResultDataMaxSizeInBytes: sizes[0],
        ScratchDataSizeInBytes: sizes[1],
        UpdateScratchDataSizeInBytes: sizes[2],
    }
}

/// [`host_sizes`] with the kept sizes `kept`, the switch `on` and the device's answer `ask`
/// given. Off: `ask`, with no key made, nothing looked up and nothing kept. On: [`sizes_with`]
/// by the inputs' [`sizes_key`].
fn sizes_kept_or_asked(
    kept: &std::sync::RwLock<Option<Sizes>>,
    on: bool,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    ask: impl FnOnce() -> [u64; 3],
) -> [u64; 3] {
    if !on {
        return ask();
    }
    // (taken out for the ask, so the thread's key is not borrowed across the device's call)
    let mut key = SIZES_KEY.take();
    let keyed = sizes_key(&mut key, inputs, geometries);
    let (sizes, how) =
        sizes_with(kept, keyed.then_some(&key[..]), SIZES_WORDS, cfg!(feature = "diagnostics"), ask);
    #[cfg(feature = "diagnostics")]
    count_sizes(how, &key, sizes);
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    SIZES_KEY.set(key);
    sizes
}

/// Counts how an ask of [`host_sizes`] was answered, for the report; a kept answer that was
/// not the device's is said (the first 8), with the start of its key.
#[cfg(feature = "diagnostics")]
fn count_sizes(how: Answered, key: &[u32], sizes: [u64; 3]) {
    let counted = match how {
        Answered::Kept => SIZED_KEPT,
        Answered::Different => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    key = ?&key[..key.len().min(SIZES_HEAD + 2 * SIZES_GEOMETRY)],
                    now = ?sizes,
                    "host ray tracing: the device's sizes of a structure's inputs are not those it gave the same \
                     inputs before (the first 8 are said)"
                );
            }
            SIZED_DIFFERENT
        }
        Answered::Asked { emptied } => {
            if emptied {
                SIZED[SIZED_EMPTIED].fetch_add(1, Ordering::Relaxed);
            }
            SIZED_ASKED
        }
        Answered::Unkeyed => SIZED_UNKEYED,
    };
    SIZED[counted].fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod host_sizes_tests {
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc, Barrier, Mutex, RwLock};

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{
        Answered, SIZES_GEOMETRY, SIZES_HEAD, SIZES_WORDS, Sizes, host_inputs, sizes_cache_value, sizes_key,
        sizes_kept_or_asked, sizes_with,
    };

    /// What a triangle geometry gives D3D12's prebuild: its numbers and its three addresses.
    #[derive(Clone, Copy)]
    struct Triangles {
        flags: i32,
        transform: u64,
        index_format: DXGI_FORMAT,
        vertex_format: DXGI_FORMAT,
        indices: u32,
        vertices: u32,
        index_buffer: u64,
        vertex_buffer: u64,
        stride: u64,
    }

    const BASE: Triangles = Triangles {
        flags: 1,
        transform: 0x1000,
        index_format: DXGI_FORMAT_R16_UINT,
        vertex_format: DXGI_FORMAT_R32G32B32_FLOAT,
        indices: 300,
        vertices: 100,
        index_buffer: 0x2000,
        vertex_buffer: 0x3000,
        stride: 12,
    };

    fn desc(t: Triangles) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(t.flags),
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: t.transform,
                    IndexFormat: t.index_format,
                    VertexFormat: t.vertex_format,
                    IndexCount: t.indices,
                    VertexCount: t.vertices,
                    IndexBuffer: t.index_buffer,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: t.vertex_buffer,
                        StrideInBytes: t.stride,
                    },
                },
            },
        }
    }

    /// The key of a bottom level of `geometries` built with `flags`, as [`host_inputs`] makes its
    /// inputs.
    fn bottom(flags: u32, geometries: &[Triangles]) -> Option<Vec<u32>> {
        let descs: Vec<_> = geometries.iter().copied().map(desc).collect();
        let inputs = host_inputs(false, flags, descs.len() as u32, &descs, 0);
        let mut key = vec![0xDEAD_BEEF];
        sizes_key(&mut key, &inputs, &descs).then_some(key)
    }

    /// The key of a top level of `count` instances at `instances`.
    fn top(flags: u32, count: u32, instances: u64) -> Option<Vec<u32>> {
        let inputs = host_inputs(true, flags, count, &[], instances);
        let mut key = vec![0xDEAD_BEEF];
        sizes_key(&mut key, &inputs, &[]).then_some(key)
    }

    /// D3D12 may size a structure from every CPU parameter of its inputs, and from an address
    /// only as null or not ("It may not inspect/dereference any GPU virtual addresses, other
    /// than to check to see if a pointer is NULL or not"): a key must tell apart inputs that
    /// differ in any of the former, and must not tell apart inputs that differ only in what a
    /// present address is.
    #[test]
    fn a_key_holds_every_number_d3d12_sizes_from_and_an_address_only_as_present() {
        const FLAGS: u32 = 0x14;
        let base = bottom(FLAGS, &[BASE]).expect("triangles have a key");
        assert_eq!(base.len(), SIZES_HEAD + SIZES_GEOMETRY, "the key is emptied first, then one geometry");
        // Other addresses, each still present: the same inputs to the device.
        let moved = Triangles { transform: 0xAAAA_0000, index_buffer: 0xBBBB_0000, vertex_buffer: 0xCCCC_0000, ..BASE };
        assert_eq!(bottom(FLAGS, &[moved]), Some(base.clone()), "a present address is not part of the key");
        // Each of these is other inputs to the device.
        let others = [
            ("build flags", bottom(FLAGS | 0x01, &[BASE])),
            ("geometry flags", bottom(FLAGS, &[Triangles { flags: 0, ..BASE }])),
            ("index format", bottom(FLAGS, &[Triangles { index_format: DXGI_FORMAT_R32_UINT, ..BASE }])),
            (
                "vertex format",
                bottom(FLAGS, &[Triangles { vertex_format: DXGI_FORMAT_R16G16B16A16_FLOAT, ..BASE }]),
            ),
            ("index count", bottom(FLAGS, &[Triangles { indices: 303, ..BASE }])),
            ("vertex count", bottom(FLAGS, &[Triangles { vertices: 101, ..BASE }])),
            ("stride", bottom(FLAGS, &[Triangles { stride: 16, ..BASE }])),
            ("stride, high dword", bottom(FLAGS, &[Triangles { stride: 12 | 1 << 32, ..BASE }])),
            ("no transform", bottom(FLAGS, &[Triangles { transform: 0, ..BASE }])),
            ("no index buffer", bottom(FLAGS, &[Triangles { index_buffer: 0, ..BASE }])),
            ("no vertex buffer", bottom(FLAGS, &[Triangles { vertex_buffer: 0, ..BASE }])),
            ("a second geometry", bottom(FLAGS, &[BASE, BASE])),
            ("no geometry", bottom(FLAGS, &[])),
            ("a top level of one instance", top(FLAGS, 1, 0x4000)),
            ("a top level of two instances", top(FLAGS, 2, 0x4000)),
            ("a top level with other build flags", top(FLAGS | 0x01, 1, 0x4000)),
            ("a top level with no instance address", top(FLAGS, 1, 0)),
        ];
        let mut seen = HashSet::from([base]);
        for (what, key) in others {
            let key = key.unwrap_or_else(|| panic!("{what}: these inputs have a key"));
            assert!(seen.insert(key), "{what}: other inputs to the device must have a key of their own");
        }
        assert_eq!(top(FLAGS, 1, 0x4000), top(FLAGS, 1, 0x8_0000), "a present instance address is not part of the key");
    }

    /// The layer builds triangles only; anything else is not put into a key (and so is asked of
    /// the device every time), as are inputs whose count is not their descriptions'.
    #[test]
    fn inputs_a_key_does_not_take_have_none() {
        let boxes = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                    AABBCount: 4,
                    AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: 0x1000, StrideInBytes: 24 },
                },
            },
        };
        let mut key = Vec::new();
        let mixed = [desc(BASE), boxes];
        assert!(!sizes_key(&mut key, &host_inputs(false, 0, 2, &mixed, 0), &mixed));
        // Positive control: the triangles alone have one.
        let triangles = [desc(BASE)];
        assert!(sizes_key(&mut key, &host_inputs(false, 0, 1, &triangles, 0), &triangles));
        let mut short = host_inputs(false, 0, 1, &triangles, 0);
        short.NumDescs = 2;
        assert!(!sizes_key(&mut key, &short, &triangles));
    }

    #[test]
    fn bottom_levels_larger_than_the_key_bound_are_not_keyed() {
        let max = (SIZES_WORDS - SIZES_HEAD) / SIZES_GEOMETRY;
        let geometries = vec![desc(BASE); max + 1];
        let inputs = host_inputs(false, 0, geometries.len() as u32, &geometries, 0);
        let mut key = Vec::new();
        assert!(!sizes_key(&mut key, &inputs, &geometries));
        assert_eq!(key.len(), SIZES_HEAD);
        assert!(
            key.capacity() <= 32,
            "oversized geometry lists must not allocate a full key"
        );
    }

    #[test]
    fn the_device_is_asked_once_for_the_same_inputs() {
        let kept = RwLock::new(None);
        let asked = Cell::new(0u32);
        let ask = |sizes: [u64; 3]| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                sizes
            }
        };
        let (a, b) = ([1u32, 2, 3], [1u32, 2, 4]);
        let fresh = Answered::Asked { emptied: false };
        assert_eq!(sizes_with(&kept, Some(&a), 64, false, ask([100, 200, 300])), ([100, 200, 300], fresh));
        assert_eq!(asked.get(), 1);
        // Other inputs: asked, and given their own sizes.
        assert_eq!(sizes_with(&kept, Some(&b), 64, false, ask([7, 8, 9])), ([7, 8, 9], fresh));
        assert_eq!(asked.get(), 2);
        // The same inputs again: the sizes the device gave them, not asked again (the device
        // would say 0 0 0 here) and not the other inputs' sizes.
        for _ in 0..3 {
            assert_eq!(sizes_with(&kept, Some(&a), 64, false, ask([0; 3])), ([100, 200, 300], Answered::Kept));
            assert_eq!(sizes_with(&kept, Some(&b), 64, false, ask([0; 3])), ([7, 8, 9], Answered::Kept));
        }
        assert_eq!(asked.get(), 2, "kept sizes are answered without the device");
    }

    #[test]
    fn simultaneous_cold_misses_query_without_holding_the_cache_lock() {
        let kept = Arc::new(RwLock::new(None));
        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let probe = Arc::new(Mutex::new(()));
        let lock_free = Arc::new(AtomicBool::new(true));
        let asked = Arc::new(AtomicUsize::new(0));
        let key = Arc::new(vec![1u32, 2, 3]);

        let threads: Vec<_> = (0..2)
            .map(|_| {
                let kept = Arc::clone(&kept);
                let entered = Arc::clone(&entered);
                let checked = Arc::clone(&checked);
                let probe = Arc::clone(&probe);
                let lock_free = Arc::clone(&lock_free);
                let asked = Arc::clone(&asked);
                let key = Arc::clone(&key);
                let query_kept = Arc::clone(&kept);
                std::thread::spawn(move || {
                    sizes_with(&kept, Some(&key), 64, false, || {
                        asked.fetch_add(1, Ordering::Relaxed);
                        let _ = entered.wait();
                        {
                            let _probe = probe.lock().unwrap();
                            if let Ok(guard) = query_kept.try_write() {
                                drop(guard);
                            } else {
                                lock_free.store(false, Ordering::Relaxed);
                            }
                        }
                        let _ = checked.wait();
                        [100, 200, 300]
                    })
                })
            })
            .collect();

        for thread in threads {
            assert_eq!(
                thread.join().expect("cache worker"),
                ([100, 200, 300], Answered::Asked { emptied: false })
            );
        }
        assert!(lock_free.load(Ordering::Relaxed), "the device query must run without the cache lock");
        assert_eq!(asked.load(Ordering::Relaxed), 2, "both cold misses query the device");
        let kept = kept.read().unwrap();
        let sizes = kept.as_ref().expect("the raced misses keep their answer");
        assert_eq!(sizes.get(&key), Some([100, 200, 300]));
        assert_eq!(sizes.words, key.len(), "the same key is kept only once");
    }

    #[test]
    fn a_check_asks_every_time_and_answers_with_the_devices_sizes() {
        let kept = RwLock::new(None);
        let key = [5u32, 6];
        let fresh = Answered::Asked { emptied: false };
        assert_eq!(sizes_with(&kept, Some(&key), 64, true, || [10, 20, 30]), ([10, 20, 30], fresh));
        let asked = Cell::new(false);
        let again = sizes_with(&kept, Some(&key), 64, true, || {
            asked.set(true);
            [10, 20, 30]
        });
        assert_eq!(again, ([10, 20, 30], Answered::Kept));
        assert!(asked.get(), "a check asks the device also where sizes are kept");
        // A device that sizes the same inputs otherwise is found out, and its answer is the one
        // given, as before sizes were kept.
        assert_eq!(sizes_with(&kept, Some(&key), 64, true, || [10, 20, 31]), ([10, 20, 31], Answered::Different));
    }

    #[test]
    fn inputs_with_no_key_are_asked_every_time_and_not_kept() {
        let kept = RwLock::new(None);
        assert_eq!(sizes_with(&kept, None, 64, false, || [1, 2, 3]), ([1, 2, 3], Answered::Unkeyed));
        assert_eq!(sizes_with(&kept, None, 64, false, || [4, 5, 6]), ([4, 5, 6], Answered::Unkeyed));
        assert!(kept.read().unwrap().is_none(), "nothing is kept for inputs with no key");
    }

    #[test]
    fn the_bound_empties_the_kept_sizes_and_a_longer_key_is_not_kept() {
        let mut sizes = Sizes::default();
        let (a, b, c) = ([1u32; 4], [2u32; 4], [3u32; 4]);
        assert!(sizes.keep(&a, [1; 3], 10).is_none());
        assert!(sizes.keep(&b, [2; 3], 10).is_none());
        assert_eq!((sizes.get(&a), sizes.get(&b), sizes.words), (Some([1; 3]), Some([2; 3]), 8));
        // Kept again: no more dwords, nothing emptied.
        assert!(sizes.keep(&a, [1; 3], 10).is_none());
        assert_eq!(sizes.words, 8);
        // A third key of 4 dwords does not fit in 10: the others go (handed back), it stays.
        let emptied = sizes.keep(&c, [3; 3], 10).expect("the bound empties the ones kept");
        assert_eq!((emptied.get(&a), emptied.get(&b), emptied.get(&c)), (Some([1; 3]), Some([2; 3]), None));
        assert_eq!((sizes.get(&a), sizes.get(&b), sizes.get(&c), sizes.words), (None, None, Some([3; 3]), 4));
        // A key longer than the bound is not kept, and empties nothing.
        let long = [9u32; 11];
        assert!(sizes.keep(&long, [9; 3], 10).is_none());
        assert_eq!((sizes.get(&long), sizes.get(&c), sizes.words), (None, Some([3; 3]), 4));
        // Through `sizes_with`, the emptying is reported and the new sizes are kept.
        let kept = RwLock::new(Some(sizes));
        assert_eq!(sizes_with(&kept, Some(&a), 10, false, || [1; 3]), ([1; 3], Answered::Asked { emptied: false }));
        assert_eq!(sizes_with(&kept, Some(&b), 10, false, || [2; 3]), ([2; 3], Answered::Asked { emptied: true }));
        assert_eq!(sizes_with(&kept, Some(&b), 10, false, || [0; 3]), ([2; 3], Answered::Kept));
        assert_eq!(sizes_with(&kept, Some(&c), 10, false, || [5; 3]), ([5; 3], Answered::Asked { emptied: false }));
    }

    /// `LARP_RT_SIZES_CACHE` is opt-in: unset, empty, an off word or an unknown value keeps the
    /// sizes unkept; only an on word keeps them.
    #[test]
    fn the_sizes_cache_switch_is_off_unless_an_on_word() {
        use std::ffi::OsStr;
        let on = |value: Option<&str>| sizes_cache_value(value.map(OsStr::new));
        for off in [None, Some(""), Some("  "), Some("\"\""), Some("0"), Some("off"), Some("No"), Some("maybe")] {
            assert!(!on(off), "{off:?} must leave the sizes cache off");
        }
        for word in ["1", " 1 ", "on", "ON", "true", "yes", "\"1\""] {
            assert!(on(Some(word)), "{word:?} must turn the sizes cache on");
        }
    }

    /// With the switch off every ask is the device's, as before sizes were kept: nothing is
    /// looked up and nothing kept. On, the same inputs are kept (positive control).
    #[test]
    fn with_the_switch_off_the_device_is_asked_every_time_and_nothing_is_kept() {
        let descs = [desc(BASE)];
        let inputs = host_inputs(false, 0, 1, &descs, 0);
        let kept = RwLock::new(None);
        let asked = Cell::new(0u32);
        let ask = |sizes: [u64; 3]| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                sizes
            }
        };
        assert_eq!(sizes_kept_or_asked(&kept, false, &inputs, &descs, ask([1, 2, 3])), [1, 2, 3]);
        assert_eq!(sizes_kept_or_asked(&kept, false, &inputs, &descs, ask([4, 5, 6])), [4, 5, 6]);
        assert_eq!(asked.get(), 2, "off: the device is asked at every ask");
        assert!(kept.read().unwrap().is_none(), "off: no sizes are kept");

        assert_eq!(sizes_kept_or_asked(&kept, true, &inputs, &descs, ask([7, 8, 9])), [7, 8, 9]);
        let again = sizes_kept_or_asked(&kept, true, &inputs, &descs, ask([7, 8, 9]));
        assert_eq!(again, [7, 8, 9]);
        // Diagnostics builds ask every time, also where sizes are kept.
        assert_eq!(asked.get(), if cfg!(feature = "diagnostics") { 4 } else { 3 }, "on: kept sizes answer a repeat");
        let guard = kept.read().unwrap();
        let sizes = guard.as_ref().expect("on: the sizes are kept");
        assert_eq!(sizes.by_key.len(), 1, "on: one key for the same inputs");
    }

    /// A device on the default adapter that builds ray-tracing structures; without one, `None`
    /// and why is said.
    fn structures_device() -> Option<ID3D12Device5> {
        use windows::core::Interface;

        let mut created: Option<ID3D12Device> = None;
        // SAFETY: plain creation of a device on the default adapter.
        let made = unsafe {
            D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut created)
        };
        let device = match (made, created) {
            (Ok(()), Some(device)) => device,
            (made, _) => {
                eprintln!("skipped: no D3D12 device to ask sizes of: {made:?}");
                return None;
            }
        };
        let tier = crate::host::raytracing_tier(&device).unwrap_or(0);
        let device = device.cast::<ID3D12Device5>().ok().filter(|_| tier >= D3D12_RAYTRACING_TIER_1_0.0);
        if device.is_none() {
            eprintln!("skipped: the device builds no ray-tracing structures (tier {tier})");
        }
        device
    }

    /// The device's own answer for `inputs`, as [`super::host_sizes`] asks it.
    fn device_sizes(
        device: &ID3D12Device5,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> [u64; 3] {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: inputs whose descriptions live through the call; D3D12 reads no address.
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
        [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes]
    }

    /// What keeping sizes rests on, asked of the device this runs on: the same inputs are sized
    /// the same at every ask, whatever addresses they hold. Skipped without a device that
    /// builds structures.
    #[test]
    fn the_device_sizes_the_same_inputs_the_same_whatever_their_addresses() {
        let Some(device) = structures_device() else { return };
        let ask = |inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS| device_sizes(&device, inputs);
        let moved = |t: Triangles| Triangles {
            transform: t.transform * 0x10,
            index_buffer: t.index_buffer * 0x10,
            vertex_buffer: t.vertex_buffer * 0x10,
            ..t
        };
        let plain = Triangles { transform: 0, ..BASE };
        let unindexed =
            Triangles { index_format: DXGI_FORMAT_UNKNOWN, indices: 0, index_buffer: 0, vertices: 300, ..BASE };
        for flags in [0x00, 0x01, 0x03, 0x04, 0x08, 0x15] {
            for geometries in [vec![BASE], vec![plain], vec![unindexed], vec![BASE, plain, unindexed]] {
                let here: Vec<_> = geometries.iter().copied().map(desc).collect();
                let there: Vec<_> = geometries.iter().copied().map(moved).map(desc).collect();
                let inputs = host_inputs(false, flags, here.len() as u32, &here, 0);
                let others = host_inputs(false, flags, there.len() as u32, &there, 0);
                let (mut key, mut other) = (Vec::new(), Vec::new());
                assert!(sizes_key(&mut key, &inputs, &here) && sizes_key(&mut other, &others, &there));
                assert_eq!(key, other);
                let first = ask(&inputs);
                assert!(first[0] > 0, "the device sizes these inputs: {first:?}");
                assert_eq!(ask(&inputs), first, "asked again, flags {flags:#x}");
                assert_eq!(ask(&others), first, "other addresses, flags {flags:#x}");
            }
            for count in [0, 1, 1000] {
                let (inputs, others) =
                    (host_inputs(true, flags, count, &[], 0x4000), host_inputs(true, flags, count, &[], 0x8_0000));
                let first = ask(&inputs);
                assert_eq!(ask(&inputs), first, "a top level asked again, flags {flags:#x}");
                assert_eq!(ask(&others), first, "a top level at another address, flags {flags:#x}");
            }
        }
    }

    /// What one ask costs on the device this runs on, with the sizes kept and not, where no
    /// inputs repeat and where all do. Three ways, by the structure asked about (the key and the
    /// device's own walk both grow with a bottom level's geometries) and by the threads asking
    /// at once (the kept sizes are behind one lock):
    /// - the device alone: [`sizes_kept_or_asked`] with the switch off, as before sizes were kept;
    /// - on, no inputs repeat: every ask makes its key, finds nothing, asks the device and keeps
    ///   the answer (and the bound empties the kept ones as often as it comes to);
    /// - on, all inputs repeat: every ask makes its key and is answered with the sizes kept.
    ///
    /// Prints nanoseconds an ask, the median of the rounds with the three taken in turn, and the
    /// share of asks that must repeat for the kept sizes to cost no more than the device alone.
    /// The figures are the result. Asserted is only what they stand on: which asks reached the
    /// device, and that all three answer with the device's sizes. The asks are a loop's, not the
    /// title's: how many of a route's asks repeat, and of what structures, is not found here, and
    /// the threads ask back to back, so theirs are figures of the lock at its most contended and
    /// of a device with nothing else to do.
    ///
    /// `cargo test --release -p larp-gpu --lib rt::host_sizes_tests::figures_of_an_ask_with_the_sizes_kept_and_not -- --ignored --nocapture`
    #[test]
    #[ignore = "requires a D3D12 device that builds ray-tracing structures; prints figures, to be run optimised"]
    fn figures_of_an_ask_with_the_sizes_kept_and_not() {
        use std::hint::black_box;
        use std::time::{Duration, Instant};

        #[derive(Clone, Copy, PartialEq)]
        enum Way {
            Device,
            NoneRepeat,
            AllRepeat,
        }
        const WAYS: [Way; 3] = [Way::Device, Way::NoneRepeat, Way::AllRepeat];
        const ROUNDS: usize = 9;
        const FLAGS: u32 = 0x14;
        /// The one inputs [`Way::AllRepeat`] asks about; the others' are all greater.
        const REPEATED: u32 = 1;

        if cfg!(feature = "diagnostics") {
            eprintln!("skipped: a diagnostics build asks the device at every ask, kept or not");
            return;
        }
        let Some(device) = structures_device() else { return };
        let most_threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as u32;
        let fold = |sizes: [u64; 3]| sizes[0] ^ sizes[1].rotate_left(21) ^ sizes[2].rotate_left(42);

        // One thread's asks: `asks` of them timed, after one that is not (it makes the thread's
        // key, and keeps the repeated inputs' sizes). `geometries` 0 is a top level. The inputs
        // of ask `i` are number `first + i` of this thread's, each asked about once in a run
        // but by `Way::Device` and `Way::NoneRepeat` alike. Returns the time taken, the timed
        // asks that reached the device and the sum of the timed answers.
        let asks_of = |way: Way,
                       kept: &RwLock<Option<Sizes>>,
                       geometries: usize,
                       thread: u32,
                       first: u32,
                       asks: u32,
                       start: &Barrier| {
            let mut descs = vec![desc(BASE); geometries];
            let asked = Cell::new(0u32);
            let mut ask = |i: u32| {
                let number = if way == Way::AllRepeat { REPEATED } else { 2 + (first + i) * most_threads + thread };
                let inputs = if geometries == 0 {
                    host_inputs(true, FLAGS, number, &[], 0x4000)
                } else {
                    descs[0] = desc(Triangles { vertices: number, ..BASE });
                    host_inputs(false, FLAGS, descs.len() as u32, &descs, 0)
                };
                sizes_kept_or_asked(kept, way != Way::Device, &inputs, &descs, || {
                    asked.set(asked.get() + 1);
                    device_sizes(&device, &inputs)
                })
            };
            let warmed = ask(0);
            start.wait();
            let before = asked.get();
            let began = Instant::now();
            let mut sum = 0u64;
            for i in 1..=asks {
                sum = sum.wrapping_add(fold(ask(i)));
            }
            let took = began.elapsed();
            if way == Way::AllRepeat {
                assert_eq!(sum, fold(warmed).wrapping_mul(u64::from(asks)), "a repeat's sizes are the first ask's");
            }
            (took, asked.get() - before, black_box(sum))
        };

        let mut first = 0u32;
        for threads in [1, most_threads] {
            println!(
                "\nns an ask, {threads} thread(s) asking at once (median of {ROUNDS} rounds); \
                 against the device alone in brackets"
            );
            println!(
                "{:<24}{:>10}{:>24}{:>24}{:>26}",
                "structure", "device", "on, none repeat", "on, all repeat", "repeats to break even"
            );
            for geometries in [0usize, 1, 4, 16, 64, 256, 1024, 8192] {
                let asks = (8192 / geometries.max(1) as u32).clamp(32, 2048);
                // (kept apart: the bound emptying the first must not take the second's one key)
                let (fresh, repeated) = (RwLock::new(None), RwLock::new(None));
                let mut ns = [Vec::new(), Vec::new(), Vec::new()];
                for round in 0..ROUNDS {
                    let mut sums = [Vec::new(), Vec::new(), Vec::new()];
                    for turn in 0..WAYS.len() {
                        let w = (round + turn) % WAYS.len();
                        let way = WAYS[w];
                        let kept = if way == Way::AllRepeat { &repeated } else { &fresh };
                        let start = Barrier::new(threads as usize);
                        let done: Vec<(Duration, u32, u64)> = std::thread::scope(|scope| {
                            let asking: Vec<_> = (0..threads)
                                .map(|thread| {
                                    let (asks_of, start) = (&asks_of, &start);
                                    scope.spawn(move || asks_of(way, kept, geometries, thread, first, asks, start))
                                })
                                .collect();
                            asking.into_iter().map(|t| t.join().expect("an asking thread")).collect()
                        });
                        let reached = if way == Way::AllRepeat { 0 } else { asks };
                        for (_, asked, _) in &done {
                            assert_eq!(*asked, reached, "timed asks that reached the device, {geometries} geometries");
                        }
                        let took: Duration = done.iter().map(|d| d.0).sum();
                        ns[w].push(took.as_nanos() as f64 / f64::from(asks * threads));
                        sums[w] = done.iter().map(|d| d.2).collect();
                    }
                    assert_eq!(sums[0], sums[1], "asked and kept, the sizes are the device's, {geometries} geometries");
                    first += asks + 1;
                }
                let median = |v: &mut Vec<f64>| {
                    v.sort_by(f64::total_cmp);
                    v[v.len() / 2]
                };
                let [alone, none, all] = ns.each_mut().map(median);
                let (dearer, cheaper) = (none - alone, alone - all);
                let even = match (dearer > 0.0, cheaper > 0.0) {
                    (false, _) => "any share".to_owned(),
                    (true, false) => "never".to_owned(),
                    (true, true) => format!("{:.1}%", 100.0 * dearer / (dearer + cheaper)),
                };
                let against = |ns: f64| format!("{ns:.0} ({:+.1}%)", 100.0 * (ns - alone) / alone);
                let structure = match geometries {
                    0 => "top level".to_owned(),
                    1 => "bottom, 1 geometry".to_owned(),
                    n => format!("bottom, {n} geometries"),
                };
                println!("{structure:<24}{alone:>10.0}{:>24}{:>24}{even:>26}", against(none), against(all));
            }
        }
    }
}

/// In place of the DLL's `GetRaytracingAccelerationStructurePrebuildInfo(inputs, stream,
/// info)`: the sizes (result, scratch, update scratch) the title is told for a structure of the
/// 24-byte D3D12 inputs at `inputs` (descriptions as the build's, [`header`] and [`describe`]),
/// the host device's prebuild of them; 0 for inputs the layer does not build by their
/// description (counted by why), which the title takes as no structure. `None` without host
/// ray tracing ([`ready`]): the console library answers ([`crate::bvh`]). The stream
/// description (the console's, of a dehydrated structure) is null at every call the title
/// makes; one that is not is said once, counted and not read.
pub(crate) fn prebuild(inputs: u64, stream: u64) -> Option<[u64; 3]> {
    let Some(ready) = ready() else {
        C[C_PREBUILD_CONSOLE].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if stream != 0 {
        C[C_PREBUILD_STREAM].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                stream = format_args!("{stream:#x}"),
                "host ray tracing: a prebuild with a stream description; answered with the host's sizes of its \
                 inputs, the description not read"
            );
        });
    }
    let stand_in = ready.empty_gpu;
    let sized = header(inputs).and_then(|h| {
        let mut geometries = Vec::new();
        if !h.top {
            let n = h.count.min(MOST_GEOMETRIES);
            geometries.reserve(n as usize);
            for_each_geometry_desc(h.descs, n, stand_in, |d| {
                geometries.push(d.desc);
                Ok(())
            })?;
        }
        let instances = if h.top && h.count > 0 { stand_in } else { 0 };
        let inputs = host_inputs(h.top, h.flags & !0x20, h.count, &geometries, instances);
        let info = host_sizes(&ready.device, &inputs, &geometries);
        Ok((h.top, h.top.then_some(h.count), info))
    });
    match sized {
        Ok((top, top_count, info)) => {
            C[if top { C_PREBUILD_TOP } else { C_PREBUILD_BOTTOM }].fetch_add(1, Ordering::Relaxed);
            if let Some(count) = top_count.filter(|_| info.ResultDataMaxSizeInBytes > 0) {
                let mut asked = top_asks();
                let most = asked.entry(info.ResultDataMaxSizeInBytes).or_insert(0);
                *most = (*most).max(count);
            }
            // A scratch of 0 is the title's word for no structure as much as a result of 0;
            // D3D12 may need none for a structure it builds: the title is told 256 bytes (the
            // scratch's alignment) for it.
            let result = info.ResultDataMaxSizeInBytes;
            let scratch = if result > 0 { info.ScratchDataSizeInBytes.max(256) } else { info.ScratchDataSizeInBytes };
            Some([result, scratch, info.UpdateScratchDataSizeInBytes])
        }
        Err(r) => {
            r.zero();
            Some([0; 3])
        }
    }
}

/// Resolves a decoded [`Described`] geometry into host build addresses, packed index decode
/// inputs, quantised position decode inputs, its 48-byte transform snapshot, and its title side.
#[allow(clippy::type_complexity)]
fn geometry_from_described(
    described: Described,
    copies: &mut Vec<(Arc<crate::shadow::Shadow>, u64, u64)>,
) -> Result<
    (
        D3D12_RAYTRACING_GEOMETRY_DESC,
        Option<((u64, u64), u32, bool, u32)>,
        Option<((u64, u64), u32)>,
        Option<(u64, [u32; 12])>,
        Seen,
    ),
    Refusal,
> {
    let Described { mut desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap } =
        described;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    let mut copy_of = |at: u64, len: u64| -> Result<u64, Refusal> {
        let c = crate::shadow::find(at, len).ok_or(Refusal::NoCopy)?;
        if c.left(at) < len {
            return Err(Refusal::NoCopy);
        }
        let gpu = c.gpu(at);
        copies.push((c, at, len));
        Ok(gpu)
    };
    // The title's bytes now: it wrote them before the call and does not again while the
    // record is in use ([`Job::transforms`]).
    let transform_bytes = if transform != 0 {
        Some((transform, read::<[u32; 12]>(transform).ok_or(Refusal::Unreadable)?))
    } else {
        None
    };
    // Vertex format 16, the console's quantised position ([`POSITIONS`]): its header, before
    // the vertex buffer, is read with the vertices from the same host copy.
    let quantised = vertex_format == 16;
    let mut positions = None;
    let vertex_gpu = if vertices > 0 {
        let len = u64::from(vertices - 1) * stride + vertex_bytes(vertex_format);
        let gpu = if quantised {
            let header = vb.checked_sub(HEADER).ok_or(Refusal::Header)?;
            // Readable title memory: a page that is not reads as zeros in a
            // copy. A piece's address is not memory: its system copy is
            // read (`crate::pieces`), and a header outside the vertex
            // buffer's piece is counted.
            crate::pieces::header(header, vb);
            read::<[u32; 8]>(crate::pieces::readable(header, HEADER, crate::pieces::Reader::Header)).ok_or(Refusal::Header)?;
            copy_of(header, HEADER + len)? + HEADER
        } else {
            copy_of(vb, len)?
        };
        if gpu % comp != 0 {
            return Err(Refusal::Alignment);
        }
        if quantised {
            let header = gpu - HEADER;
            // (the decoded buffer's address is set when it is made)
            positions = Some(((header & !15, header & 15), stride as u32));
            0
        } else {
            gpu
        }
    } else {
        0
    };
    let (index_gpu, decode) = match index_format {
        0 => (0, None),
        57 | 42 => {
            let size = if index_format == 57 { 2 } else { 4 };
            let gpu = copy_of(ib, u64::from(indices) * size)?;
            if gpu % size != 0 {
                return Err(Refusal::Alignment);
            }
            (gpu, None)
        }
        // 53 ([`describe`] takes no other)
        _ => {
            let len = crate::bvh::packed_indices(ib);
            if len == 0 {
                return Err(Refusal::Unreadable);
            }
            let ib_bytes = u32::try_from(len)
                .ok()
                .filter(|&n| n <= u32::MAX - 16)
                .ok_or(Refusal::Unreadable)?;
            let gpu = copy_of(ib, len)?;
            if gpu % 4 != 0 {
                return Err(Refusal::Alignment);
            }
            // (the decoded buffer's address is set when it is made)
            (0, Some(((gpu & !15, gpu & 15), indices / 3, swap, ib_bytes)))
        }
    };
    // SAFETY: triangle descriptions (`describe` makes only those).
    unsafe {
        let t = &mut desc.Anonymous.Triangles;
        t.Transform3x4 = 0;
        t.IndexBuffer = index_gpu;
        t.VertexBuffer.StartAddress = vertex_gpu;
    }
    #[cfg(feature = "diagnostics")]
    let seen = Source {
        vertices_at: vb,
        indices_at: ib,
        transform_at: transform,
        stride,
        vertex_format,
        index_format,
        swap,
        vertices,
        indices,
    };
    #[cfg(not(feature = "diagnostics"))]
    let seen = ();
    Ok((desc, decode, positions, transform_bytes, seen))
}

/// Puts the jobs' transforms ([`Job::transforms`]) in `l`'s upload memory, 48 bytes each (on
/// 16 bytes, as D3D12 asks), and points their geometries' `Transform3x4` there. Without
/// upload memory the jobs that have transforms are refused (counted: no buffer) and their
/// structures lose any host structure. In diagnostics builds the title's bytes are read again when the list is submitted, where the mirror read
/// them before, and compared ([`transforms_checked`]).
fn place_transforms(l: &HostList, jobs: &mut [Job]) {
    let n: usize = jobs.iter().map(|j| j.transforms.len()).sum();
    if n == 0 {
        return;
    }
    let Some((gpu, data)) = l.scratch(48 * n as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        for job in jobs {
            if !job.transforms.is_empty() {
                *job = Job::refusal(job.dest);
            }
        }
        return;
    };
    let mut at = 0u64;
    for job in jobs.iter_mut() {
        for &(g, _, bytes) in &job.transforms {
            // SAFETY: `data` maps `48 * n` bytes of upload memory the list holds until it is
            // reset; `at` stays below that.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(), data.add(at as usize), 48) };
            job.geometries[g].Anonymous.Triangles.Transform3x4 = gpu + at;
            at += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(n as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let kept: Vec<(u64, [u32; 12])> =
            jobs.iter().flat_map(|j| j.transforms.iter().map(|&(_, at, bytes)| (at, bytes))).collect();
        l.defer_host(move || transforms_checked(&kept));
    }
}

/// The transforms' check (diagnostics builds), at the
/// submission of the list a call's builds were recorded on: the title's 48 bytes at each
/// transform's address against those read at the call ([`TRANSFORM_CHECK`]).
#[cfg(feature = "diagnostics")]
fn transforms_checked(kept: &[(u64, [u32; 12])]) {
    for &(at, bytes) in kept {
        let mut now = [0u32; 12];
        // SAFETY: plain data of 48 bytes.
        let to = unsafe { std::slice::from_raw_parts_mut(now.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_title(at as *const u8, to) {
            T_UNREADABLE
        } else if now != bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// The transforms' check since the last report: the same at the submission, changed, not
/// readable.
#[cfg(feature = "diagnostics")]
static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
const T_UNREADABLE: usize = 2;

/// Each run snapshots its instance tables before recording its builds. Finish
/// preceding bottom-level builds and refusals first so those snapshots see the
/// published addresses, offsets and holds. Refusal markers have `top == false`.
fn build_runs(jobs: &mut [Job]) -> impl Iterator<Item = &mut [Job]> {
    jobs.chunk_by_mut(|a, b| a.top == b.top)
}

/// The dispatches [`record_jobs`] makes for `job`, at most: its decodes and the copy of its
/// positions, one a geometry ([`write_copies`]), or its instance pass.
fn dispatches_of(job: &Job) -> usize {
    if job.top {
        usize::from(job.instances.is_some())
    } else {
        job.decodes.len() + job.positions.len() + job.geometries.len()
    }
}

/// The compacted sizes [`record_jobs`] asks of the card for `job`, at most: the title's, and the
/// layer's own ([`compact`]).
fn sizes_of(job: &Job) -> usize {
    job.posts.len() + usize::from(job.compacts)
}

/// The first of `jobs` to record at once, of `most` units together (`crate::list::build_units`)
/// or one job of more, and their units.
fn build_part(jobs: &[Job], most: u32) -> (usize, u32) {
    let mut units = 0u32;
    for (i, job) in jobs.iter().enumerate() {
        let mut more = if job.refused { 0 } else { crate::list::build_units(dispatches_of(job), sizes_of(job)) };
        if i == 0 || jobs[i - 1].top != job.top {
            more = more.saturating_add(crate::list::BUILD_RUN_UNITS);
        }
        let next = units.saturating_add(more);
        if i > 0 && next > most {
            return (i, units);
        }
        units = next;
    }
    (jobs.len(), units)
}

/// Where the entries of `part`'s jobs end in the batch's `all` copies, those before it ending at
/// `from`. (The entries of a refused job go with the next one's, or with the last part's.)
fn part_copies(part: &[Job], last: bool, from: usize, all: usize) -> usize {
    if last { all } else { part.iter().map(|j| j.copies_end).max().unwrap_or(0).max(from) }
}

/// Records each run on the host list of the title's list `list`: the decodes and
/// instance passes, then the builds and the compacted sizes.
///
/// Where the title's lists are cut (`LARP_LIST_CUT`), a batch of more than a list should take at
/// once is recorded in parts ([`build_part`]), as if the title had made a call for each. That
/// keeps the batch's order. [`record_jobs`] starts its builds with a barrier for the unordered
/// access writes before them and ends with one for its own (or leaves it pending on the list,
/// whose close records it), so a part's builds find the structures of the parts before finished,
/// and may use their scratch again. A part publishes its structures before the next is planned,
/// as a run does. No barrier is begun in one part and ended in another. Each part's list asks
/// for, and holds, the copies its own jobs read. A single build is never divided.
fn record(list: usize, mut jobs: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if jobs.is_empty() {
        return;
    }
    let Some(ready) = made() else { return };
    let most = crate::list::builds_most();
    let mut rebuild_budget = 0u64;
    let mut batch_scratch = 0u64;
    let mut copies_from = 0;
    let mut rest = jobs.as_mut_slice();
    while !rest.is_empty() {
        let (n, units) = build_part(rest, most);
        let (part, later) = std::mem::take(&mut rest).split_at_mut(n);
        let copies_to = part_copies(part, later.is_empty(), copies_from, copies.len());
        let done = crate::list::with_recording(list as crate::object::This, units, |l| {
            for (copy, at, len) in &copies[copies_from..copies_to] {
                copy.refresh(l, *at, *len, Ask::sized(Who::RtRange, *len));
            }
            let mut passes = false;
            for run in build_runs(part) {
                passes |= record_jobs(
                    ready,
                    l,
                    run,
                    rehydrate,
                    &mut rebuild_budget,
                    &mut batch_scratch,
                );
            }
            passes
        });
        if done.is_none() {
            C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
            clear_refusals(part);
            clear_refusals(later);
            return;
        }
        copies_from = copies_to;
        rest = later;
    }
    // (A recording of its own, after every part: it may go on on a fresh host list too.)
    if compact::due() {
        let (copies, units) = compact::share(most);
        crate::list::with_recording(list as crate::object::This, units, |l| {
            compact::step(l, copies);
            false
        });
    }
    SCRATCH_MOST.fetch_max(batch_scratch, Ordering::Relaxed);
}

/// No list to record the preceding builds on. The refused destinations still end.
fn clear_refusals(jobs: &[Job]) {
    for job in jobs.iter().filter(|j| j.refused) {
        clear_destination(job.dest);
    }
}

/// Takes the next entry for a job index from an index-sorted table list.
#[inline]
fn next_indexed<'a, T>(items: &'a [(usize, T)], cursor: &mut usize, index: usize) -> Option<&'a T> {
    while items.get(*cursor).is_some_and(|(at, _)| *at < index) {
        *cursor += 1;
    }
    let (at, item) = items.get(*cursor)?;
    if *at != index {
        return None;
    }
    *cursor += 1;
    Some(item)
}

#[cfg(test)]
mod indexed_table_tests {
    use super::next_indexed;

    #[test]
    fn sorted_cursor_matches_linear_lookup_for_sparse_indices() {
        let tables = [(1usize, 10usize), (4, 40), (7, 70)];
        let mut cursor = 0;

        for index in 0..9 {
            let expected = tables
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, value)| value);
            assert_eq!(next_indexed(&tables, &mut cursor, index), expected);
        }
        assert_eq!(cursor, tables.len());
    }

    #[test]
    #[ignore = "microbenchmark; run in release mode with --ignored --nocapture"]
    fn benchmark_sorted_table_cursor() {
        use std::{hint::black_box, time::Instant};

        for (jobs, rounds) in [(64usize, 1_000usize), (256, 250), (1_024, 50), (4_096, 5)] {
            // Half the jobs have a table, matching a sparse set of top-level builds.
            let tables: Vec<(usize, usize)> =
                (0..jobs).step_by(2).map(|index| (index, index)).collect();

            let begin = Instant::now();
            for _ in 0..rounds {
                for job in 0..jobs {
                    black_box(
                        tables
                            .iter()
                            .find(|(at, _)| *at == job)
                            .map(|(_, value)| value),
                    );
                }
            }
            let linear = begin.elapsed();

            let begin = Instant::now();
            for _ in 0..rounds {
                let mut cursor = 0;
                for job in 0..jobs {
                    black_box(next_indexed(&tables, &mut cursor, job));
                }
            }
            let sorted = begin.elapsed();

            println!(
                "rt_table_lookup jobs={jobs} tables={} rounds={rounds} linear_find={:.2} ms sorted_cursor={:.2} ms speedup={:.2}x",
                tables.len(),
                linear.as_secs_f64() * 1_000.0,
                sorted.as_secs_f64() * 1_000.0,
                linear.as_secs_f64() / sorted.as_secs_f64().max(1e-9),
            );
        }
    }
}

/// Decode the job's packed indices into the bound pass's output and install the addresses it wrote.
fn record_indices(
    l: &HostList,
    apart: &mut crate::overlap::OwnPass,
    job: &mut Job,
    output: &mut (u64, u64),
    keep: Option<&ID3D12Resource>,
) -> Option<Arc<Kept>> {
    decode_indices(job, output, keep, |constants, source, to| {
        // SAFETY: geometry() supplied this triangle and its live input. The output has
        // decoded_indices(triangles) bytes reserved, and both buffers are kept by the list.
        unsafe {
            l.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
            l.list.SetComputeRootShaderResourceView(1, source);
            l.list.SetComputeRootUnorderedAccessView(2, to);
            apart.dispatch(constants[0].div_ceil(2).div_ceil(64));
        }
        C[C_DECODED].fetch_add(1, Ordering::Relaxed);
    })
}

fn decode_indices<R: Clone>(
    job: &mut Job,
    (base, offset): &mut (u64, u64),
    keep: Option<&R>,
    mut dispatch: impl FnMut([u32; 5], u64, u64),
) -> Option<Arc<Kept<R>>> {
    let mut at_kept = Vec::new();
    for &(g, (source, bias), triangles, swap, ib_bytes) in &job.decodes {
        // A trailing empty geometry may sit exactly at the end of the buffer. Its
        // zero-count indexed description and copy SRV can share the live base.
        let to = if triangles == 0 {
            *base
        } else {
            let to = *base + *offset;
            // SAFETY: geometry() makes only triangle descriptions.
            let vertex_count = unsafe { job.geometries[g].Anonymous.Triangles.VertexCount };
            let constants = [triangles, u32::from(swap), bias as u32, vertex_count, ib_bytes];
            dispatch(constants, source, to);
            *offset += decoded_indices(triangles);
            to
        };
        job.geometries[g].Anonymous.Triangles.IndexBuffer = to;
        if keep.is_some() {
            at_kept.push((g, to, triangles, swap));
        }
    }
    keep.map(|r| Arc::new(Kept { resource: r.clone(), at: at_kept }))
}

fn post_slot<T: Clone>(post: Option<&T>, sizes: bool, slots: &mut u32) -> Option<(T, u32)> {
    post.filter(|_| sizes).map(|p| {
        *slots += 1;
        (p.clone(), *slots - 1)
    })
}

// The dispatches write separate output buffers, disjoint pool allocations
// and one atomic counter. Reusing an array in place still needs ordering.
fn instance_barrier(previous: impl DoubleEndedIterator<Item = u64> + ExactSizeIterator, array: u64) -> bool {
    // Start each group with a global instance wait. Only the arrays in
    // this group can still have outstanding writes.
    let pending = previous.len() % crate::barriers::MAX_RT_RANGES;
    pending == 0 || previous.rev().take(pending).any(|at| at == array)
}

// An unrepresentable interval must conflict with every later batch.
fn rt_interval(start: u64, bytes: u64) -> (u64, u64) {
    start.checked_add(bytes.max(1)).map_or((0, u64::MAX), |end| (start, end))
}

fn pool_interval(copies: &Copies, range: &Range) -> (u64, u64) {
    copies.gpu.checked_add(range.at).map_or((0, u64::MAX), |start| rt_interval(start, range.len))
}

// One page per run: the UAV -> SRV transition covers the entire resource.
// Buffers decay to COMMON after execution and promote on the next UAV write.
// Bound retained memory to 64 MiB. Larger or excess runs remain list-owned.
const DECODE_PAGE_LIMIT: u64 = 8 << 20;
const DECODE_SLOTS: usize = 8;

struct DecodePage<R> {
    bytes: u64,
    resource: R,
}

/// Cache ownership and the first sweep that found the page solely cache-owned.
/// Checkout clears the observation while holding the same mutex.
struct DecodeSlot<R> {
    page: Arc<DecodePage<R>>,
    idle_since: Option<u64>,
}

impl<R> DecodeSlot<R> {
    fn new(page: Arc<DecodePage<R>>) -> Self {
        Self { page, idle_since: None }
    }

    fn idle(&self) -> bool {
        Arc::strong_count(&self.page) == 1
    }
}

const DECODE_IDLE_MS: u64 = 5000;

fn decode_trim_debt(figures: Option<crate::cardmem::Figures>) -> u64 {
    figures
        .filter(|f| f.budget != 0 && f.budget < crate::cardmem::SMALL_CARD)
        .map_or(0, |f| f.used.saturating_sub(f.target()))
}

fn trim_decode_pages<R>(
    pool: &Mutex<Vec<DecodeSlot<R>>>,
    now: u64,
    mut debt: u64,
) -> u64 {
    let Ok(mut slots) = pool.try_lock() else { return 0 };
    // The slot is the only source of new leases. A sole owner under this lock
    // implies no recording or submitted list holds this page. Start aging at
    // the first observation of that condition, not when it was recorded.
    let mut bytes = 0u64;
    let released: Vec<_> = slots
        .extract_if(.., |slot| {
            if !slot.idle() {
                slot.idle_since = None;
                return false;
            }
            let since = *slot.idle_since.get_or_insert(now);
            if debt == 0 || now.saturating_sub(since) < DECODE_IDLE_MS {
                return false;
            }
            bytes = bytes.saturating_add(slot.page.bytes);
            debt = debt.saturating_sub(slot.page.bytes);
            true
        })
        .collect();
    drop(slots);
    // No pool or submission lock covers the final COM release.
    drop(released);
    bytes
}

/// On the existing host sweep, reclaim only idle decoded-input cache pages
/// after a grace period and under positive sampled local memory debt.
pub(crate) fn reclaim_idle_decode_pages(now: u64) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| larp_core::switch::asked("LARP_RT_DECODE_IDLE_TRIM").unwrap_or(false)) {
        return;
    }
    let Some(ready) = made() else { return };
    let bytes = trim_decode_pages(&ready.decoded, now, decode_trim_debt(crate::cardmem::last_figures()));
    if bytes != 0 {
        tracing::debug!("ray tracing: idle decoded input cache reclaimed {bytes} bytes");
    }
}

fn decode_page<R>(
    pool: &Mutex<Vec<DecodeSlot<R>>>,
    bytes: u64,
    pressure: crate::commit_pressure::CommitPressure,
    mut make: impl FnMut(u64) -> Option<R>,
) -> Option<Arc<DecodePage<R>>> {
    use crate::commit_pressure::CommitPressure;
    let limit = match pressure {
        CommitPressure::Normal => DECODE_SLOTS,
        CommitPressure::Tight => DECODE_SLOTS / 2,
        CommitPressure::Critical => 0,
    };
    let bytes = bytes.checked_next_multiple_of(256)?;
    let mut pages = pool.lock().unwrap_or_else(|e| e.into_inner());
    // Reset drops the list's lease under its deferred mutex. Keep a pool
    // reference to every busy page so reset cannot run its COM destructor.
    let excess = pages.len().saturating_sub(limit);
    let trimmed: Vec<_> = pages.extract_if(.., |slot| slot.idle())
        .take(excess)
        .collect();
    // The pool is the only source of new leases. A recorded list holds its
    // Arc until reset after completion or discard, including on early exits.
    let hit = pages.iter_mut().take(limit)
        .filter(|slot| slot.page.bytes >= bytes && slot.idle())
        .min_by_key(|slot| slot.page.bytes)
        .map(|slot| {
            slot.idle_since = None;
            slot.page.clone()
        });
    drop(pages);
    drop(trimmed);
    if hit.is_some() {
        return hit;
    }
    // The card budget can run out even when system commit is normal.
    let resource = make(bytes).or_else(|| {
        let mut pages = pool.lock().unwrap_or_else(|e| e.into_inner());
        let evicted: Vec<_> = pages.extract_if(.., |slot| slot.idle()).collect();
        drop(pages);
        if evicted.is_empty() {
            return None;
        }
        drop(evicted);
        make(bytes)
    })?;
    let page = Arc::new(DecodePage { bytes, resource });
    if limit != 0 && bytes <= DECODE_PAGE_LIMIT {
        let mut pages = pool.lock().unwrap_or_else(|e| e.into_inner());
        if pages.len() < limit {
            pages.push(DecodeSlot::new(page.clone()));
        } else if let Some(slot) = pages.iter_mut().find(|slot| slot.page.bytes < bytes && slot.idle()) {
            let old = std::mem::replace(slot, DecodeSlot::new(page.clone()));
            drop(pages);
            drop(old);
        }
    }
    Some(page)
}

fn finish_decodes(
    l: &HostList,
    decoded: Option<&ID3D12Resource>,
    written: &[ID3D12Resource],
    instances: Option<(&ID3D12Resource, &ID3D12Resource)>,
) {
    if decoded.is_none() && written.is_empty() {
        return;
    }
    // Disjoint index and position slices share one transition. Only instance
    // dispatches write the pool and counts. The build pre-barrier still orders
    // earlier shader writes before position copies and builds.
    let mut barriers = Vec::with_capacity(written.len() + usize::from(decoded.is_some()) + 2);
    if let Some((pool, counts)) = instances {
        barriers.push(uav_barrier_for(pool));
        barriers.push(uav_barrier_for(counts));
    }
    barriers.extend(decoded.into_iter().chain(written).map(|w| {
        transition(w, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
    }));
    // SAFETY: an open list, live buffers in unordered access.
    unsafe { l.list.ResourceBarrier(&barriers) };
    #[cfg(feature = "diagnostics")]
    crate::barriers::other_barrier(l);
    for w in written {
        l.keep(w);
    }
}

// Two u64 table words (guest and host address) per bottom level. Below this size,
// constantly changing snapshots can cost more to track than the copies they avoid.
const REUSE_INSTANCE_TABLE_WORDS: usize = 2 * 1024;

/// Scratch addresses for the last immutable snapshot in this recording run. Holding the
/// snapshot prevents pointer recycling; its reference comes from `live`, not another clone.
struct InstanceUploads<T> {
    last: Option<(Arc<T>, [u64; 2])>,
}

impl<T> InstanceUploads<T> {
    #[inline]
    fn resolve(
        &self,
        snapshot: &Arc<T>,
        reusable: bool,
        upload: impl FnOnce() -> Option<[u64; 2]>,
    ) -> Option<([u64; 2], bool)> {
        if reusable
            && let Some((previous, pair)) = &self.last
            && Arc::ptr_eq(previous, snapshot)
        {
            return Some((*pair, false));
        }
        // A failed/partial upload is not a new pair and cannot replace the last successful one.
        Some((upload()?, reusable))
    }

    #[inline]
    fn remember(&mut self, snapshot: Arc<T>, pair: [u64; 2]) {
        self.last = Some((snapshot, pair));
    }
}

/// Successful instance dispatches in one report window, not hardware transfer counters.
/// Collect locally and publish once per non-empty run so the numerator, denominator and
/// bytes from any given recording run reach the same reporting interval.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct InstanceUploadStats {
    jobs: u64,
    eligible: u64,
    reused: u64,
    skipped_bytes: u64,
}

#[cfg(feature = "diagnostics")]
impl InstanceUploadStats {
    fn job(&mut self, eligible: bool, hit: bool, size: usize) {
        self.jobs += 1;
        self.eligible += u64::from(eligible);
        if hit {
            self.reused += 1;
            self.skipped_bytes += size as u64;
        }
    }

    fn add_run(&mut self, run: Self) {
        self.jobs += run.jobs;
        self.eligible += run.eligible;
        self.reused += run.reused;
        self.skipped_bytes += run.skipped_bytes;
    }
}

#[cfg(feature = "diagnostics")]
static INSTANCE_UPLOADS: Mutex<InstanceUploadStats> = Mutex::new(InstanceUploadStats {
    jobs: 0, eligible: 0, reused: 0, skipped_bytes: 0,
});

#[cfg(test)]
#[path = "rt/instance_upload_tests.rs"]
mod instance_upload_tests;

/// [`record`] on the host list `l`; whether a pass of ours ran.
fn record_jobs(
    ready: &Ready,
    l: &HostList,
    jobs: &mut [Job],
    rehydrate: bool,
    rebuild_budget: &mut u64,
    batch_scratch: &mut u64,
) -> bool {
    let _zone = larp_tracy::zone!("ray tracing: host structure builds recorded");
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
        clear_refusals(jobs);
        return false;
    };
    place_transforms(l, jobs);
    // Defer decoding when a compatible source kept its indices. The final locked plan
    // checks this exact cache before installing any of its GPU addresses.
    {
        let m = map_read();
        for i in 0..jobs.len() {
            let job = &jobs[i];
            if job.decodes.is_empty() || job.flags & 0x20 == 0 {
                continue;
            }
            let kept = m.as_ref()
                .and_then(|m| m.get(&job.dest))
                .filter(|s| standing(job, &jobs[..i], BuildSource::from(*s)))
                .and_then(|s| s.indices.as_ref())
                .filter(|k| k.takes(&job.decodes))
                .cloned();
            jobs[i].cached = kept;
        }
    }
    // A full build of a bottom level that takes updates decodes its indices into a buffer of
    // their own, kept with the structure for those updates; the rest of the call's decoded
    // indices ([`decoded_indices`]) and positions (12 bytes a vertex) go in one buffer for the
    // call, which only the list holds.
    let keeps = |j: &Job| j.cached.is_none() && !j.top && j.flags & ALLOW_UPDATE != 0 && !j.decodes.is_empty();
    let keeping: u64 = jobs.iter().filter(|j| keeps(j)).map(Job::index_len).sum();
    let kept_out = (keeping > 0).then(|| buffer(keeping, BufferUse::KeptIndices)).flatten();
    // (without that buffer, a structure's decoded indices are not kept: the call's buffer has them)
    let in_call = |j: &Job| j.cached.is_none() && !(kept_out.is_some() && keeps(j));
    let decoded: u64 = jobs
        .iter()
        .map(|j| {
            let indices = if in_call(j) { j.index_len() } else { 0 };
            indices + j.positions.iter().map(|p| (u64::from(p.2) * 12).next_multiple_of(256)).sum::<u64>()
        })
        .sum();
    let out = if decoded > 0 {
        decode_page(&ready.decoded, decoded, crate::commit_pressure::current(), |size| {
            buffer(size, BufferUse::DecodedInputs)
        })
    } else {
        None
    };
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0 && out.is_none() {
        // No buffer: the structures with indices or quantised positions to decode in it get none.
        for job in jobs.iter_mut() {
            if (in_call(job) && !job.decodes.is_empty()) || !job.positions.is_empty() {
                *job = Job::refusal(job.dest);
            }
        }
    }
    // (a buffer and the next byte of it to write)
    let mut call = out.as_ref().map(|o| {
        // SAFETY: a live buffer.
        (unsafe { o.resource.GetGPUVirtualAddress() }, 0u64)
    });
    let mut own = kept_out.as_ref().map(|o| {
        // SAFETY: a live buffer.
        (unsafe { o.GetGPUVirtualAddress() }, 0u64)
    });
    // The call's one global UAV barrier ahead of its passes ([`PassWait`]).
    let mut pass_wait = PassWait::default();
    if jobs.iter().any(|j| j.cached.is_none() && !j.decodes.is_empty()) {
        pass_wait.before_pass(l);
        ready.decode.bind(l);
        passes = true;
    }
    // Index and position decodes each write a slice of their own (`at` only grows), behind the
    // one barrier of `pass_wait` and ahead of [`finish_decodes`]'s.
    let mut apart = crate::overlap::OwnPass::new(l, || true);
    for job in jobs.iter_mut() {
        if let Some(cache) = &job.cached {
            l.keep(&cache.resource);
            continue;
        }
        if job.decodes.is_empty() {
            continue;
        }
        let keep = kept_out.as_ref().filter(|_| keeps(job));
        if let Some(output) = if keep.is_some() { own.as_mut() } else { call.as_mut() } {
            job.kept = record_indices(l, &mut apart, job, output, keep);
        }
    }
    if let Some((base, at)) = call.as_mut() {
        if jobs.iter().any(|j| !j.positions.is_empty()) {
            pass_wait.before_pass(l);
            ready.positions.bind(l);
            passes = true;
        }
        for job in jobs.iter_mut() {
            let zeros = u32::from(zeros_while_loading(job.flags));
            for &(g, (source, bias), vertices, stride) in &job.positions {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [vertices, stride, bias as u32, zeros];
                    l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, *base + *at);
                    apart.dispatch(vertices.div_ceil(64).max(1));
                    job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = *base + *at;
                }
                *at += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
    }
    drop(apart);
    written.extend(kept_out);
    // Top levels: the instances with host addresses, and each instance's copy in the top
    // level's instance array. Entries stay in job-index order for the cursor below.
    struct InstanceTable {
        buffer: ID3D12Resource,
        holds: Arc<Holds>,
        ranges: Arc<Ranges>,
        array: u64,
    }
    let rt_mode = RtBarrierMode::for_list(l);
    let mut tables: Vec<(usize, InstanceTable)> = Vec::new();
    flush_before_tlas_instances(l, jobs.iter().any(|j| j.top));
    let mut uploads = InstanceUploads { last: None };
    let several = jobs.len() > 1;
    #[cfg(feature = "diagnostics")]
    let mut upload_stats = InstanceUploadStats::default();
    for (k, job) in jobs.iter_mut().enumerate() {
        // (an empty top level has its array too: a list recorded while it was empty binds it, and
        // may run after a build with instances)
        if job.top {
            job.array = instance_array(job);
        }
        let Some((source, bias)) = job.instances else { continue };
        let Some(array) = job.array.clone() else {
            // No room for its instance array: the top level gets no host structure.
            continue;
        };
        let Some(out) = buffer(u64::from(job.count) * 64, BufferUse::Instances) else {
            continue;
        };
        let live = live();
        let (table, offsets, holds) = (&live.table, &live.offsets, live.holds.clone());
        let ranges = live.ranges.clone();
        // A list owns its scratch until reset. Each job still fetched the current snapshot,
        // as a different recording thread may have changed the bottom-level map in between.
        // On small tables an identity miss may cost more than the copies it would avoid.
        let reusable = several && table.len() >= REUSE_INSTANCE_TABLE_WORDS;
        let Some(([table_gpu, offsets_gpu], remember)) = uploads.resolve(&live, reusable, || {
            let bytes = (table.len() as u64 * 8).max(16);
            let (table_gpu, data) = l.scratch(bytes)?;
            // SAFETY: `bytes` of upload memory the list holds; the table fits.
            unsafe { std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), data, table.len() * 8) };
            let bytes = (offsets.len() as u64 * 4).max(16);
            let (offsets_gpu, data) = l.scratch(bytes)?;
            // SAFETY: `bytes` of upload memory the list holds; the offsets fit.
            unsafe { std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), data, offsets.len() * 4) };
            Some([table_gpu, offsets_gpu])
        }) else { continue };
        ready.copies.instances.bind(l);
        l.hold(Box::new(array.clone()));
        #[cfg(feature = "diagnostics")]
        count_instances(&job.described, table, offsets);
        let array_gpu = ready.copies.gpu + array.at;
        // SAFETY: an open list, live buffers.
        unsafe {
            let constants = [job.count, (table.len() / 2) as u32, bias, 0];
            l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.list.SetComputeRootShaderResourceView(1, source - u64::from(bias));
            l.list.SetComputeRootShaderResourceView(2, table_gpu);
            l.list.SetComputeRootShaderResourceView(3, offsets_gpu);
            l.list.SetComputeRootUnorderedAccessView(4, out.GetGPUVirtualAddress());
            l.list.SetComputeRootUnorderedAccessView(
                5,
                ready.counts_gpu + u64::from(larp_shader::emit::sites::RT_COUNTS) * 4,
            );
            l.list.SetComputeRootUnorderedAccessView(6, array_gpu);
            record_instance_pre_barrier(
                l,
                &mut pass_wait,
                tables.iter().map(|(_, t)| t.array),
                array.at,
                &ready.copies.pool,
                &ready.counts,
            );
            l.list.Dispatch(job.count.div_ceil(64), 1, 1);
        }
        note_instance_pass(l, crate::host::narrow_rt_order(), &ready.copies.pool, &ready.counts);
        l.keep(&ready.counts);
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        passes = true;
        tables.push((k, InstanceTable { buffer: out.clone(), holds, ranges, array: array.at }));
        #[cfg(feature = "diagnostics")]
        upload_stats.job(reusable, reusable && !remember, table.len() * 8 + offsets.len() * 4);
        if remember {
            uploads.remember(live, [table_gpu, offsets_gpu]);
        }
        written.push(out);
    }
    #[cfg(feature = "diagnostics")]
    if upload_stats.jobs != 0 {
        INSTANCE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner()).add_run(upload_stats);
    }
    finish_decodes(
        l,
        out.as_ref().map(|p| &p.resource),
        &written,
        rt_mode.needs_instance_wait(!tables.is_empty()).then_some((&ready.copies.pool, &ready.counts)),
    );
    if let Some(page) = out {
        match Arc::try_unwrap(page) {
            // Uncached overflow follows the normal transient resource path.
            Ok(page) => l.keep(&page.resource),
            Err(lease) => l.hold(Box::new(lease)),
        }
    }
    // The builds.
    let scoped_rt = crate::barriers::scoped_rt_barriers();
    let mut descs = Vec::new();
    let mut dest_resources: Vec<ID3D12Resource> = Vec::new();
    // What the descriptors write, for the order between the host queues ([`BuildNotes`]).
    let mut notes = crate::host::narrow_rt_order().then(BuildNotes::default);
    // Each built structure's scratch position (Ok(title_gpu) or Err(layer_offset)),
    // scratch byte size, and destination byte size, paired with `descs`.
    let mut scratch_at: Vec<(Result<u64, u64>, u64, u64)> = Vec::new();
    let mut scratch_len = 0u64;
    // The bottom levels' copies to write (job, range).
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    let mut cpu_sizes: Vec<(usize, u32, u64)> = Vec::new();
    // Reserve room for every possible full-build fallback, but allocate only when a
    // recorded build actually needs a slot (compacted updates usually need none).
    let mut post_capacity = Some(jobs.iter().filter(|j| j.flags & ALLOW_COMPACTION != 0).count() as u64);
    let mut post = None;
    let mut slots = 0u32;
    // The top levels built (dest, buffer, address, span, holds): the heap slots that show them
    // ([`shown_built`]), once the builds are recorded.
    let mut pending = PendingBuilds::<Structure>::new();
    // The structures the layer is to compact (job, name, range, compacted size's qword).
    let mut to_compact: Vec<(usize, u64, Arc<Lease>, (Arc<PostBuild>, u32))> = Vec::new();
    let mut tops: Vec<(usize, Shown)> = Vec::new();
    {
        let mut table_cursor = 0;
        'jobs: for (k, job) in jobs.iter_mut().enumerate() {
            if !recording_job(job, |dest| pending.clear(dest, clear_destination)) {
                continue;
            }
            let instances = next_indexed(&tables, &mut table_cursor, k);
            if job.top && job.array.is_none() {
                // No room for its instance array (counted). An empty top can still build.
                pending.clear(job.dest, clear_destination);
                if job.count > 0 {
                    continue;
                }
            }
            if job.top && job.count > 0 && instances.is_none() {
                Refusal::NoCopy.count();
                pending.clear(job.dest, clear_destination);
                continue;
            }
            // SAFETY: the instance table owns a live buffer.
            let instance_descs = instances.map_or(0, |t| unsafe { t.buffer.GetGPUVirtualAddress() });
            let info = job.info;
            // (buffer, address, the structure's range of a slab) it is built into. One the
            // title allocated: at its destination, in its block ([`placed`]), the console's
            // structure the same bytes; an update is in place there. A rehydrate's (a prebuilt
            // structure, [`Lease`]): into the mapped one's range where that is one and large
            // enough (the console's rehydrate is in place too, at the same address), else into
            // a new range, and the mapped one's goes back when the new one replaces it.
            let prior = pending.get(job.dest);
            let destination = match &job.block {
                Some(block) => Some((block.resource.clone(), job.dest, None)),
                None => {
                    let mapped = {
                        let m = map_read();
                        prior.or_else(|| m.as_ref().and_then(|m| m.get(&job.dest))).and_then(|s| {
                            let lease = s.lease.as_ref()?;
                            (s.top == job.top
                                && s.size >= info.ResultDataMaxSizeInBytes
                                && compact::in_place(compact::on(), s.updatable))
                                .then(|| (s.resource.clone(), s.gpu, Some(lease.clone())))
                        })
                    };
                    if mapped.is_some() {
                        C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    }
                    mapped.or_else(|| {
                        Lease::take(info.ResultDataMaxSizeInBytes).map(|(l, resource)| (resource, l.gpu, Some(Arc::new(l))))
                    })
                }
            };
            let Some((resource, gpu, lease)) = destination else {
                pending.clear(job.dest, clear_destination);
                continue;
            };
            // A private predecessor takes precedence even when span growth releases the lock.
            let mut span = job.span.take();
            let mut span_bytes = job.placed_bytes;
            let range = job.block.as_ref().map(|b| b.range);
            let mut may_grow = true;
            let (mut guard, plan, compactable, sizes) = loop {
                let Some((m, plan)) = lock_for_span(
                    || {
                        let m = map();
                        let source = prior.or_else(|| m.as_ref().and_then(|m| m.get(&job.dest))).map(BuildSource::from);
                        let plan = job.plan(source, gpu);
                        (m, plan)
                    },
                    span.as_ref().map(|_| span_bytes),
                    range,
                    &mut may_grow,
                    |bytes| {
                        let Some(grown) = job.block.as_ref().and_then(|b| b.sparse_span(bytes)) else { return false };
                        span = Some(grown);
                        span_bytes = bytes;
                        true
                    },
                ) else {
                    pending.clear(job.dest, clear_destination);
                    continue 'jobs;
                };
                let current = prior.or_else(|| m.as_ref().and_then(|m| m.get(&job.dest)));
                let standing = current.filter(|_| plan.updating()).map(|s| s.compactable);
                let compactable = plan.flags & ALLOW_COMPACTION != 0 && standing.unwrap_or(true);
                let sizes = takes_size(plan.flags, standing, !job.posts.is_empty());
                if sizes && let Some(capacity) = post_capacity.take() {
                    drop(m);
                    post = post_build(capacity);
                    continue;
                }
                if let Some(snapshot) = job.cached.take() {
                    let standing_indices = current.and_then(|s| s.indices.as_ref());
                    if plan.install_cached_indices(&snapshot, standing_indices, &mut job.geometries) {
                        C[C_DECODES_KEPT].fetch_add(snapshot.at.len() as u64, Ordering::Relaxed);
                        job.kept = Some(snapshot);
                    } else {
                        // This job skipped the batch decode. Its source changed, so decode its own
                        // inputs outside the lock and select the build again before publishing it.
                        drop(m);
                        let Some(out) = buffer(job.index_len(), BufferUse::KeptIndices) else {
                            pending.clear(job.dest, clear_destination);
                            continue 'jobs;
                        };
                        pass_wait.before_pass(l);
                        ready.decode.bind(l);
                        // SAFETY: out is a live UAV buffer sized for every decode in this job.
                        let mut output = (unsafe { out.GetGPUVirtualAddress() }, 0);
                        let mut apart = crate::overlap::OwnPass::new(l, || true);
                        job.kept = record_indices(l, &mut apart, job, &mut output, Some(&out));
                        drop(apart);
                        let barrier = transition(
                            &out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        );
                        // SAFETY: the decode pass wrote out on this open list. The build reads it after this transition.
                        unsafe { l.list.ResourceBarrier(&[barrier]) };
                        #[cfg(feature = "diagnostics")]
                        crate::barriers::other_barrier(l);
                        l.keep(&out);
                        passes = true;
                        continue;
                    }
                }
                break (m, plan, compactable, sizes);
            };
            let m = guard.get_or_insert_with(BTreeMap::new);
            let flags = plan.flags;
            let updating = plan.updating();
            if flags != job.flags {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
            }
            if updating && !sizes && flags & ALLOW_COMPACTION != 0 {
                C[C_UPDATE_UNSIZED].fetch_add(1, Ordering::Relaxed);
            }
            let inputs = host_inputs(job.top, flags, job.count, &job.geometries, instance_descs);
            // The bytes a build writes must fit the range the title gave its destination, with or
            // without a span, and in a reserved block the span actually acquired as well
            // ([`plan_build`], [`build_room`]). An update the structure there no longer takes
            // is a full build here and may be larger than the range of a compacted structure.
            {
                let writes = plan.bytes;
                let room = build_room(span.as_ref().map(|_| span_bytes), range);
                if writes > room {
                    C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                        tracing::warn!(
                            at = format_args!("{:#x}", job.dest),
                            writes,
                            room,
                            update_asked = job.flags & 0x20 != 0,
                            updating,
                            "host ray tracing: a build larger than the range the title gave the structure; refused \
                             (an update made a full build; the first 16 are said)"
                        );
                    }
                    pending.clear(job.dest, |dest| { gone(m, dest); });
                    continue;
                }
            }
            let Some((scratch_pos, need)) =
                plan.scratch(job, &mut scratch_len, rebuild_budget, || prior.is_none() && !m.contains_key(&job.dest))
            else {
                C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
                pending.clear(job.dest, |dest| { gone(m, dest); });
                continue;
            };
            #[cfg(feature = "diagnostics")]
            if scratch_pos.is_err() && job.scratch.is_some() {
                C[C_REBUILD_SCRATCH].fetch_add(1, Ordering::Relaxed);
            }
            // (a range of a slab keeps its size; an update keeps the structure's)
            let size = lease.as_ref().map_or(plan.bytes, |l| l.len);
            scratch_at.push((scratch_pos, need.max(1), size.max(1)));
            l.keep(&resource);
            keep_span(l, &span);
            // (a prebuilt structure's range: not handed out again before this list has run,
            // should its memory be taken back first)
            if let Some(lease) = &lease {
                l.hold(Box::new(lease.clone()));
            }
            let holds = instances.map(|t| t.holds.clone());
            if let Some(h) = &holds {
                keep_holds(l, h);
            }
            let ranges = instances.map(|t| t.ranges.clone());
            if let Some(r) = &ranges {
                l.hold(Box::new(r.clone()));
            }
            // A bottom level's copy: in its own range again where its structure is built in
            // place (an update always is) and the range is large enough, else in a new one. A
            // top level built before keeps the range it was built with, so a structure built
            // in place whose copy moved is read through its old copy until the next top-level
            // build: positions of before, bounded by that copy's own counts.
            let current = prior.or_else(|| m.get(&job.dest));
            let range = if job.top {
                job.array.clone()
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = current
                    .filter(|s| s.gpu == gpu)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= len);
                let range = if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else {
                    allocate(len, triangles, false)
                };
                if let Some(r) = &range {
                    writes.push((k, r.clone()));
                }
                range
            };
            // Its compacted size's qword.
            let slot = post_slot(post.as_ref(), sizes, &mut slots);
            let at = slot.as_ref().map(|s| s.1);
            // Defer CPU-side compacted-size writes until after layer scratch
            // allocation succeeds so a dropped build never publishes a size.
            if let (true, Some((_, s))) = (sized_here(slot.is_some(), flags, keeps_whole), &slot) {
                cpu_sizes.push((k, *s, info.ResultDataMaxSizeInBytes));
            }
            if job.compacts && let (Some(lease), Some(slot)) = (&lease, &slot) {
                to_compact.push((k, job.dest, lease.clone(), slot.clone()));
            }
            if job.top {
                tops.push((k, Shown::new(&resource, gpu, &lease, &span, &holds)));
            }
            // (an update keeps the full build's qword of the structure it updates, and its own
            // is its newest update's, [`Structure::compacted_size`])
            if updating && current.is_some_and(Structure::resized) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated) = if updating {
                (current.and_then(|s| s.compacted.clone()), slot)
            } else {
                // (the title did not ask for a structure it can compact)
                (slot.filter(|_| !job.compacts), None)
            };
            if scoped_rt {
                dest_resources.push(resource.clone());
            }
            if let Some(notes) = &mut notes {
                notes.desc(
                    rt_id(&resource),
                    job.kept.as_ref().map(|k| rt_id(&k.resource)),
                    scratch_pos.is_ok(),
                    if job.top { Level::Top } else { Level::Bottom { positions: range.is_some() } },
                );
            }
            let structure = Structure {
                resource,
                gpu,
                size,
                lease,
                span,
                top: job.top,
                updatable: flags & ALLOW_UPDATE != 0,
                build_flags: flags & !0x20,
                geom_sig: job.geom_sig,
                holds,
                range,
                ranges,
                compactable: compactable && !job.compacts,
                compacted,
                updated,
                indices: job.kept.clone(),
            };
            pending.stage(k, job.dest, scratch_pos, updating, structure, |s| put(m, job.dest, s));
            descs.push((
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: plan.source,
                    ScratchAccelerationStructureData: 0,
                },
                k,
                at,
            ));
        }
    }
    if descs.is_empty() {
        return passes;
    }
    // Disjoint layer scratch for rehydrates or missing bottom levels.
    // Count only successfully allocated bytes toward SCRATCH_MOST.
    let scratch = if pending.pending_puts.is_empty() {
        None
    } else {
        let (scratch, failed) = pending.allocate(
            || (scratch_len != 0).then(|| buffer(scratch_len, BufferUse::Scratch)).flatten(),
            |entries, allocated| {
                let mut guard = map();
                let m = guard.get_or_insert_with(BTreeMap::new);
                publish_builds(m, entries, allocated, put);
            },
        );
        if scratch.is_some() {
            *batch_scratch = batch_scratch.saturating_add(scratch_len);
        } else if !failed.is_empty() {
            // A failed rehydrate leaves the standing entry alone. Removing it
            // could erase a replacement installed by another list during allocation.
            if !dest_resources.is_empty() {
                let mut jobs_iter = descs.iter();
                dest_resources
                    .retain(|_| jobs_iter.next().is_some_and(|(_, k, _)| failed.binary_search(k).is_err()));
            }
            drop_unallocated_scratch(&mut descs, &mut scratch_at, &mut writes, &mut cpu_sizes, &failed);
            tops.retain(|(k, ..)| failed.binary_search(k).is_err());
            to_compact.retain(|(k, ..)| failed.binary_search(k).is_err());
            if descs.is_empty() {
                return passes;
            }
        }
        scratch
    };
    for (desc, k, _) in &descs {
        let job = &mut jobs[*k];
        let updating = desc.Inputs.Flags.0 as u32 & 0x20 != 0;
        let counter = match (rehydrate, job.top, updating) {
            (true, ..) => C_REHYDRATES,
            (_, true, _) => C_TOPS,
            (_, _, true) => C_UPDATES,
            _ => C_BUILDS,
        };
        C[counter].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if job.top {
            let described = Arc::new(std::mem::take(&mut job.described));
            with(&TOPS, |m| {
                let builds = m.entry(job.dest).or_default();
                builds.push_front(described);
                builds.truncate(KEPT_BUILDS);
            });
        } else {
            let how = match (rehydrate, updating, job.flags & 0x20 != 0) {
                (true, ..) => "rehydrated",
                (_, true, _) => "updated",
                (_, false, true) => "built (an update without a structure)",
                _ => "built",
            };
            let geometries = job
                .geometries
                .iter()
                .enumerate()
                .map(|(g, d)| {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let t = unsafe { d.Anonymous.Triangles };
                    Geometry {
                        vertex_format: t.VertexFormat.0 as u32,
                        stride: t.VertexBuffer.StrideInBytes,
                        vertices: t.VertexCount,
                        index_format: t.IndexFormat.0 as u32,
                        indices: t.IndexCount,
                        transform: t.Transform3x4 != 0,
                        packed: job.decodes.iter().any(|x| x.0 == g),
                        quantised: job.positions.iter().any(|x| x.0 == g),
                        opaque: d.Flags.0 & 1 != 0,
                        source: job.sources[g],
                    }
                })
                .collect();
            with(&MADE, |m| m.insert(job.dest, Made { how: how.to_owned(), geometries }));
        }
    }
    if !cpu_sizes.is_empty()
        && let Some(p) = post.as_ref()
    {
        let _m = map();
        for &(_, s, size) in &cpu_sizes {
            // SAFETY: persistent mapping of this call's post-build buffer;
            // no GPU query writes `sized_here` slots, and only surviving builds remain.
            unsafe { std::ptr::write_volatile(p.data.cast::<u64>().add(s as usize), size) };
        }
    }
    // SAFETY: a live buffer.
    let base = scratch.as_ref().map_or(0, |s| unsafe { s.GetGPUVirtualAddress() });
    for ((desc, _, _), &(at, _, _)) in descs.iter_mut().zip(&scratch_at) {
        desc.ScratchAccelerationStructureData = match at {
            Ok(title) => title,
            Err(offset) => base + offset,
        };
    }
    // build_runs splits at level changes. Updates read their destination
    // in place, and the positions dispatch writes a separate pool range.
    let ranges = descs.iter().zip(&scratch_at).flat_map(|((desc, _, _), &(_, need, size))| {
        [rt_interval(desc.ScratchAccelerationStructureData, need), rt_interval(desc.DestAccelerationStructureData, size)]
    });
    let positions = writes.iter().map(|(_, r)| pool_interval(&ready.copies, r));
    let copied = !writes.is_empty();
    let mut uav_targets: Vec<&ID3D12Resource> = Vec::new();
    // Narrow the pre-build UAV barrier only when `PassWait::before_pass` already
    // ordered earlier title UAV writes (e.g. skinned vertex buffers whose host
    // resources are unknown) and every build's dest + scratch resource is known.
    let pre_targets = (pass_wait.recorded
        && collect_build_uav_targets(
            scoped_rt,
            &dest_resources,
            &descs,
            &scratch_at,
            jobs,
            scratch.as_ref(),
            copied.then_some(&ready.copies.pool),
            &mut uav_targets,
        ))
    .then_some(uav_targets.as_slice());
    record_build_pre_barriers_scoped(
        l,
        post.as_ref().map(|p| &p.resource),
        !tops.is_empty(),
        ranges.chain(positions),
        pre_targets,
    );
    match &notes {
        Some(notes) => notes.note(l, scratch.as_ref().map(rt_id), rt_id(&ready.copies.pool)),
        None => l.note_rt_write(),
    }
    l.used_pipeline("[layer: host ray-tracing builds]");
    // The copies of the positions, from what the builds read.
    if copied {
        write_copies(&ready.copies, l, jobs, &writes);
        passes = true;
    }
    // A workaround for the driver, not a D3D12 hazard ([`barrier_after_copies`]).
    // Kept as a global UAV barrier even under `LARP_SCOPED_RT_BARRIERS=1`: the builds do not
    // read `ready.copies.pool`, so a single-resource barrier on the pool would not guarantee
    // stalling independent RTAS builds behind `write_copies` on NVIDIA under vkd3d-proton.
    if barrier_here(copied) {
        // SAFETY: an open list.
        unsafe { l4.ResourceBarrier(&[uav_barrier()]) };
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(l);
    }
    crate::cardzones::own(l, "layer: ray-tracing structure builds");
    // SAFETY: an open list; the structures, scratch and inputs live while the list holds
    // them; the geometry descriptions live through the calls.
    unsafe {
        // (the post-build buffer's GPU address: a live buffer)
        let post_gpu = post.as_ref().map_or(0, |p| p.resource.GetGPUVirtualAddress());
        // Track scratch and destination intervals written since the last barrier in this
        // batch. When the title supplies overlapping scratch ranges (or two builds in one batch
        // target overlapping destinations), insert a barrier so back-to-back AS builds do not
        // race on shared scratch or BVH memory. Disjoint builds emit zero extra barriers.
        let mut active_scratch: Vec<(u64, u64)> = Vec::new();
        let mut active_dest: Vec<(u64, u64)> = Vec::new();
        let mut sub_batch_start = 0usize;
        for (idx, ((desc, _, slot), &(_, need, dest_size))) in descs.iter().zip(&scratch_at).enumerate() {
            let scratch_range = build_batch_range(rt_mode, desc.ScratchAccelerationStructureData, need);
            let dest_range = build_batch_range(rt_mode, desc.DestAccelerationStructureData, dest_size);
            if batch_needs_barrier(rt_mode, &mut active_scratch, &mut active_dest, scratch_range, dest_range) {
                let overlap_targets = collect_build_uav_targets(
                    scoped_rt,
                    dest_resources.get(sub_batch_start..idx).unwrap_or(&[]),
                    &descs[sub_batch_start..idx],
                    &scratch_at[sub_batch_start..idx],
                    jobs,
                    scratch.as_ref(),
                    None,
                    &mut uav_targets,
                )
                .then_some(uav_targets.as_slice());
                record_build_overlap_barrier_scoped(l, overlap_targets);
                sub_batch_start = idx;
            }
            let info = slot
                .filter(|_| !sized_here(true, desc.Inputs.Flags.0 as u32, keeps_whole))
                .map(
                    |s| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: post_gpu + 8 * u64::from(s),
                        InfoType:
                            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                    },
                );
            l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref));
        }
        crate::barriers::mark_dirty(l, crate::barriers::DIRTY_ALL);
        let post_targets = collect_build_uav_targets(
            scoped_rt,
            &dest_resources,
            &descs,
            &scratch_at,
            jobs,
            scratch.as_ref(),
            copied.then_some(&ready.copies.pool),
            &mut uav_targets,
        )
        .then_some(uav_targets.as_slice());
        record_build_post_barrier_scoped(l, post_targets);
    }
    for (k, shown) in tops {
        shown_built(l, jobs[k].dest, shown);
    }
    give_sizes(l, post.as_ref(), jobs, &descs);
    compact::built(l, to_compact.into_iter().map(|(_, name, range, slot)| (name, range, slot)).collect());
    if let Some(scratch) = &scratch {
        l.keep(scratch);
    }
    passes
}

/// What the builds of one [`record_jobs`] call write, as the order between the host queues
/// names it ([`crate::host::narrow_rt_order`]): taken from each build descriptor where it is
/// made, never looked up afterwards. The record at a build's name is not what the descriptor
/// writes: it is staged until the layer's scratch is made, another list or a second job of
/// the call for the same name can replace it, and a refusal later in the call removes it.
///
/// A descriptor dropped afterwards (no scratch for it) stays noted: more order, never less.
///
/// What a call's commands touch besides, and why it is not named here:
/// - the decode and positions passes and the builds read title buffers (indices, vertices,
///   instance descriptions), which the title orders between its queues and whose host copies
///   have their own rule; they write the call's decode page, leased to this list alone until
///   it is reset;
/// - the instance pass writes an instance buffer and the builds post-build sizes, each into a
///   buffer made for this call; the pass also writes the pool and the counters, noted where
///   it is dispatched ([`note_instance_pass`]);
/// - a top level's build reads its bottom levels: noted with what it holds ([`keep_holds`]);
/// - an update reads the structure it writes: one buffer, named as written.
#[derive(Default)]
struct BuildNotes {
    /// The buffers written: each destination's (a block of the title's structure memory or a
    /// slab), and the kept indices a bottom level builds from, which its full build's list
    /// writes and its updates' lists read (named as written by both: a read counted as a
    /// write orders more).
    writes: Vec<RtResource>,
    /// A descriptor writes scratch of the title's ([`title_scratch`]): ranges of its transient
    /// buffers, which can overlap at different addresses (the alias pool). None is named: the
    /// call is then a write of unknown resources.
    title_scratch: bool,
    /// A bottom level's copy of its positions is written into the pool.
    positions: bool,
    /// A bottom level is built: a write every trace is ordered against, whatever buffers the
    /// trace's list named ([`RtResource::BottomLevels`]).
    bottoms: bool,
}

/// What a build descriptor builds, for [`BuildNotes`].
#[derive(Clone, Copy)]
enum Level {
    Top,
    /// A bottom level, with a copy of its positions to write into the pool or none (no
    /// triangles, or no room in the pool).
    Bottom { positions: bool },
}

impl BuildNotes {
    /// A descriptor is made: it builds a `level` into buffer `dest`, from kept indices in
    /// `indices`, with scratch of the title's (`title_scratch`) or the layer's.
    fn desc(&mut self, dest: RtResource, indices: Option<RtResource>, title_scratch: bool, level: Level) {
        // (a call's structures mostly share a block or a slab)
        for id in [Some(dest), indices].into_iter().flatten() {
            if self.writes.last() != Some(&id) {
                self.writes.push(id);
            }
        }
        self.title_scratch |= title_scratch;
        if let Level::Bottom { positions } = level {
            self.bottoms = true;
            self.positions |= positions;
        }
    }

    /// Notes the call's builds on `l`, where its first build is recorded: what the
    /// descriptors write, the layer's scratch buffer of the call (`layer_scratch`) and the
    /// pool (`pool`) where positions are copied. With the title's scratch in use, or nothing
    /// named, the bare write that orders the list against all ray-tracing work.
    fn note(&self, l: &HostList, layer_scratch: Option<RtResource>, pool: RtResource) {
        l.note_rt_resources(&[], &self.writes);
        let own = [
            layer_scratch,
            self.positions.then_some(pool),
            self.bottoms.then_some(RtResource::BottomLevels),
        ];
        for id in own.into_iter().flatten() {
            l.note_rt_resources(&[], &[id]);
        }
        if self.title_scratch || self.writes.is_empty() {
            l.note_rt_write();
        }
    }
}

struct PendingBuild<T> {
    job: usize,
    dest: u64,
    needs_layer_scratch: bool,
    cleared: bool,
    value: T,
}

fn publish_builds<T>(
    m: &mut BTreeMap<u64, T>,
    mut entries: Vec<PendingBuild<T>>,
    allocated: bool,
    put: impl Fn(&mut BTreeMap<u64, T>, u64, T),
) {
    if !allocated {
        // Give the last surviving update first claim on an empty destination.
        entries.reverse();
    }
    for PendingBuild { dest, value, .. } in entries {
        // Fallback requires a missing key and clear removes it. On failure,
        // preserve any entry another list published during allocation.
        if allocated || !m.contains_key(&dest) {
            put(m, dest, value);
        }
    }
}

/// Keep the recording list's view separate from copy lookups on other lists.
/// The index avoids scanning every earlier rehydrate for each destination.
struct PendingBuilds<T> {
    pending_puts: Vec<PendingBuild<T>>,
    latest: BTreeMap<u64, Option<usize>>,
}

impl<T> PendingBuilds<T> {
    fn new() -> Self {
        Self { pending_puts: Vec::new(), latest: BTreeMap::new() }
    }

    fn get(&self, dest: u64) -> Option<&T> {
        let index = (*self.latest.get(&dest)?)?;
        Some(&self.pending_puts[index].value)
    }

    fn clear(&mut self, dest: u64, clear: impl FnOnce(u64)) {
        // Keep job indices for failure filtering even after a refusal.
        if self.latest.insert(dest, None).flatten().is_some() {
            for entry in &mut self.pending_puts {
                if entry.dest == dest {
                    entry.cleared = true;
                }
            }
        }
        clear(dest);
    }

    fn stage(
        &mut self,
        job: usize,
        dest: u64,
        scratch: Result<u64, u64>,
        updating: bool,
        value: T,
        put: impl FnOnce(T),
    ) {
        if scratch.is_err() || self.latest.contains_key(&dest) {
            // Only an update inherits its predecessor's scratch dependency.
            let previous = self.latest.get(&dest).copied().flatten();
            let needs_layer_scratch = scratch.is_err()
                || (updating && previous.is_some_and(|i| self.pending_puts[i].needs_layer_scratch));
            self.latest.insert(dest, Some(self.pending_puts.len()));
            self.pending_puts.push(PendingBuild { job, dest, needs_layer_scratch, cleared: false, value });
        } else {
            put(value);
        }
    }

    fn allocate<S>(
        mut self,
        allocate: impl FnOnce() -> Option<S>,
        publish: impl FnOnce(Vec<PendingBuild<T>>, bool),
    ) -> (Option<S>, Vec<usize>) {
        let scratch = allocate();
        let allocated = scratch.is_some();
        let mut entries = std::mem::take(&mut self.pending_puts);
        // Staging follows job order, so failed indices stay sorted for binary search.
        let mut failed = Vec::new();
        entries.retain(|p| {
            if !allocated && p.needs_layer_scratch {
                failed.push(p.job);
                false
            } else {
                !p.cleared
            }
        });
        if !entries.is_empty() {
            publish(entries, allocated);
        }
        (scratch, failed)
    }
}

/// Keep each surviving descriptor aligned with its scratch, copies and size writes.
fn drop_unallocated_scratch<T, W>(
    descs: &mut Vec<(T, usize, Option<u32>)>,
    scratch_at: &mut Vec<(Result<u64, u64>, u64, u64)>,
    writes: &mut Vec<(usize, W)>,
    cpu_sizes: &mut Vec<(usize, u32, u64)>,
    failed: &[usize],
) {
    let mut jobs = descs.iter();
    scratch_at.retain(|_| jobs.next().is_some_and(|(_, k, _)| failed.binary_search(k).is_err()));
    descs.retain(|(_, k, _)| failed.binary_search(k).is_err());
    writes.retain(|(k, _)| failed.binary_search(k).is_err());
    cpu_sizes.retain(|(k, _, _)| failed.binary_search(k).is_err());
}

/// D3D12's (and the title's build descriptions') `ALLOW_COMPACTION` build flag.
const ALLOW_COMPACTION: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
/// D3D12's (and the title's build descriptions') `ALLOW_UPDATE` build flag.
const ALLOW_UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;

/// Whether a build call puts a UAV barrier between its copies of the positions
/// ([`write_copies`]) and its first build: on an NVIDIA card under Wine, when the call recorded
/// copies.
///
/// D3D12 needs none there: the copies and the builds share no memory but their inputs
/// (vertices, indices, transforms), which both only read; the copies write only the pool, which
/// no build reads, and the builds write only their structures, scratch and compacted sizes.
///
/// The barrier is for the driver: on NVIDIA under vkd3d-proton, builds recorded right after the
/// copies' dispatches with no barrier between them can hang the card (Xid 109 CTX SWITCH
/// TIMEOUT), and making the copies finish first avoids that hang. Native Windows records none,
/// and other vendors none until such a hang is shown there. It is gated on Wine because
/// vkd3d-proton is the D3D12 there, and no vkd3d-proton or driver release is known to fix the
/// hang, so there is no version to test instead.
///
/// To retire it: on a vkd3d-proton or driver release that names a fix, make this false and run
/// a spot that hung every time without it (a scene with a burst of structure builds, such as
/// an explosion) several times on NVIDIA under vkd3d-proton; with no Xid through them, remove
/// this, [`barrier_here`], their tests and the call in `record_jobs`, and [`host_facts`] and
/// [`HostFacts`] when nothing else asks them.
fn barrier_after_copies(copied: bool, wine: bool, nvidia: bool) -> bool {
    copied && wine && nvidia
}

/// [`barrier_after_copies`] on this host; said once.
fn barrier_here(copied: bool) -> bool {
    let HostFacts { wine, nvidia } = host_facts();
    let barrier = barrier_after_copies(copied, wine, nvidia);
    if barrier {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "host ray tracing: builds wait for the position copies (NVIDIA under Wine)"
            );
        });
    }
    barrier
}

/// What host workarounds ask of this host: Wine, and the card's vendor.
#[derive(Clone, Copy)]
struct HostFacts {
    /// It runs under Wine.
    wine: bool,
    /// Its card is a discrete NVIDIA one.
    nvidia: bool,
}

/// This host's [`HostFacts`]; asked once.
fn host_facts() -> HostFacts {
    static FACTS: OnceLock<HostFacts> = OnceLock::new();
    *FACTS.get_or_init(|| HostFacts {
        wine: crate::host::on_wine(),
        nvidia: host().is_some_and(|h| h.is_discrete_nvidia()),
    })
}

/// Whether a structure is kept whole: on an NVIDIA card under Wine, one built with
/// `ALLOW_UPDATE`. Its compacted size is answered as its full size (written by the CPU, no
/// post-build query, for its full build and its updates alike) and a compaction copy of it is
/// a clone, so no compacted structure is ever updated in place. D3D12 allows such updates, but
/// on NVIDIA under vkd3d-proton they fault (Xid 13 / 109 with reads of never-bound addresses)
/// once the title updates its compacted skinned structures every frame; other vendors keep the
/// memory compaction saves until the fault is shown there. It is gated on Wine because
/// vkd3d-proton is the D3D12 there, and no vkd3d-proton or driver release is known to fix the
/// fault, so there is no version to test instead. To retire it: on a vkd3d-proton or
/// driver release that names a fix, make this false and run a scene that faulted every time
/// without it (a cutscene whose skinned structures the title updates every frame) several times
/// on NVIDIA under vkd3d-proton; with no Xid through it, remove `kept_whole`, [`keeps_whole`],
/// [`sized_here`], [`AsClone::Whole`], `C_COMPACT_WHOLE` and their uses.
fn kept_whole(updatable: bool, wine: bool, nvidia: bool) -> bool {
    updatable && wine && nvidia
}

/// Whether a build with these flags has its compacted size written by the CPU, so no
/// post-build query is attached to it: one with a compacted size's qword (`slot`) that is kept
/// whole (`whole`, given whether it takes updates: [`keeps_whole`]).
fn sized_here(slot: bool, flags: u32, whole: impl FnOnce(bool) -> bool) -> bool {
    slot && whole(flags & ALLOW_UPDATE != 0)
}

/// Why a compaction copy is made as a clone, each counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsClone {
    /// Its source was built without `ALLOW_COMPACTION`.
    Unflagged,
    /// Its source is kept whole ([`kept_whole`]).
    Whole,
}

impl AsClone {
    /// Why a compaction copy of a source is made as a clone (`compactable`: built with
    /// `ALLOW_COMPACTION`; `whole`: whether it is kept whole, [`keeps_whole`]); `None`: it
    /// compacts, to the size the card wrote.
    fn of(compactable: bool, whole: impl FnOnce() -> bool) -> Option<Self> {
        if !compactable {
            Some(Self::Unflagged)
        } else if whole() {
            Some(Self::Whole)
        } else {
            None
        }
    }

    /// A compaction copy made as a clone for this reason.
    fn count(self) {
        let at = match self {
            Self::Unflagged => C_COMPACT_UNFLAGGED,
            Self::Whole => C_COMPACT_WHOLE,
        };
        C[at].fetch_add(1, Ordering::Relaxed);
    }
}

/// [`kept_whole`] on this host; said once.
fn keeps_whole(updatable: bool) -> bool {
    let HostFacts { wine, nvidia } = host_facts();
    let whole = kept_whole(updatable, wine, nvidia);
    if whole {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "host ray tracing: NVIDIA under Wine, structures that take updates are not compacted"
            );
        });
    }
    whole
}

/// A [`PostBuild`] of `qwords` qwords, zeroed; `None` (counted: no buffer) when it cannot be
/// made, and then the call's structures have no compacted size.
fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, data) = host()?.shared_scratch(crate::hostmem::Pool::RayTracing, qwords * 8).or_else(|| {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        None
    })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { std::ptr::write_bytes(data, 0, qwords as usize * 8) };
    Some(Arc::new(PostBuild { resource, data }))
}

/// After the builds of [`record_jobs`] on `l` (their post-build information
/// written into `post`, in unordered access), each title ask for a compacted size of a
/// structure built here is answered: the qword copied from `post` into the host copy of the
/// title's destination, declared written, so that the layer puts it back into title memory
/// after the submission, where the title reads it (`gbuf_readback_size_qword_then_alloc_q`,
/// two BVH frames later). As a title copy into that memory is (`list.rs` `copy_owned`): a
/// buffer object there leaves its class first; a destination whose copy is the GPU's own
/// memory, or that has no copy, is not answered (counted).
fn give_sizes(
    l: &HostList,
    post: Option<&Arc<PostBuild>>,
    jobs: &[Job],
    descs: &[(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>)],
) {
    if let Some(post) = post {
        crate::barriers::flush(l);
        // SAFETY: the build writes are ordered on this open list and the
        // post-build resource is still in unordered access.
        unsafe {
            l.list.ResourceBarrier(&[transition(
                &post.resource,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(l);
        l.keep(&post.resource);
    }
    let mut post_barriers = PostCopyBarriers::new(uav_barrier);
    for (_, k, slot) in descs {
        let job = &jobs[*k];
        if job.posts.is_empty() {
            continue;
        }
        let (Some(post), Some(slot)) = (post, slot) else {
            // Built without ALLOW_COMPACTION, or the call's post-build buffer could not be
            // made.
            let why = if job.flags & ALLOW_COMPACTION == 0 { C_POST_UNFLAGGED } else { C_POST_NO_BUFFER };
            C[why].fetch_add(job.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &job.posts {
            // At a piece's address (`crate::pieces`): not memory; refused.
            if crate::pieces::holds(dest, 8) {
                crate::pieces::refused(crate::pieces::Refused::PostBuild, dest, 8);
                continue;
            }
            crate::bufobj::destination(dest as usize, 8);
            // The destination is a slot of the title's staging buffer, memory the GPU owns
            // (the write-combined heap): the size is stored there when the list has run, and
            // the slot remembers its answer for the title's own copy of it into the entry's
            // readback buffer ([`size_copied`]), which is what its CPU reads.
            if crate::regions::owned(dest as usize, 8) {
                let from = post.data as usize + 8 * *slot as usize;
                l.defer_write(dest as *mut u8, crate::queue::Written::Mapped(from), 8);
                SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(dest, (post.clone(), from));
                continue;
            }
            let Some(copy) = crate::shadow::find(dest, 8).filter(|c| c.left(dest) >= 8 && !c.owned() && !c.uploaded())
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            copy.refresh(l, dest, 8, Ask::sized(Who::RtRange, 8));
            copy.gpu_writes(l, dest, 8);
            // SAFETY: an open list; both buffers live while the list holds them (the copy is
            // kept by its refresh).
            unsafe { l.list.CopyBufferRegion(&copy.buffer, copy.offset(dest), &post.resource, 8 * u64::from(*slot), 8) };
            post_barriers.push(
                copy.buffer.as_raw() as usize,
                || uav_barrier_for(&copy.buffer),
                uav_barrier,
            );
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
        }
    }
    let barriers = post_barriers.as_slice();
    if !barriers.is_empty() {
        // SAFETY: an open list; every destination buffer is kept alive for the command list's
        // lifetime via its `Arc<Shadow>` in `copy.refresh` / `copy.gpu_writes`, and
        // `uav_barrier_for` borrows its raw pointer without taking ownership.
        unsafe { l.list.ResourceBarrier(barriers) };
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(l);
    }
}

struct PostCopyBarriers<B> {
    inline_keys: [usize; 8],
    inline_len: usize,
    overflow_keys: Option<HashSet<usize>>,
    inline_barriers: [B; 8],
    overflow_barriers: Vec<B>,
}

impl<B> PostCopyBarriers<B> {
    fn new(mut make_empty: impl FnMut() -> B) -> Self {
        Self {
            inline_keys: [0; 8],
            inline_len: 0,
            overflow_keys: None,
            inline_barriers: std::array::from_fn(|_| make_empty()),
            overflow_barriers: Vec::new(),
        }
    }

    fn push(
        &mut self,
        key: usize,
        make_barrier: impl FnOnce() -> B,
        mut make_empty: impl FnMut() -> B,
    ) {
        if let Some(set) = self.overflow_keys.as_mut() {
            if set.insert(key) {
                self.overflow_barriers.push(make_barrier());
            }
            return;
        }
        if self.inline_keys[..self.inline_len].contains(&key) {
            return;
        }
        if self.inline_len < self.inline_keys.len() {
            self.inline_keys[self.inline_len] = key;
            self.inline_barriers[self.inline_len] = make_barrier();
            self.inline_len += 1;
            return;
        }
        let mut keys = HashSet::with_capacity(16);
        let mut barriers = Vec::with_capacity(16);
        for i in 0..self.inline_len {
            keys.insert(self.inline_keys[i]);
            barriers.push(std::mem::replace(&mut self.inline_barriers[i], make_empty()));
        }
        keys.insert(key);
        barriers.push(make_barrier());
        self.overflow_keys = Some(keys);
        self.overflow_barriers = barriers;
    }

    fn as_slice(&self) -> &[B] {
        if self.overflow_keys.is_some() {
            &self.overflow_barriers
        } else {
            &self.inline_barriers[..self.inline_len]
        }
    }
}

/// Thread groups a pass of ours dispatches at most in x; its threads step by the threads
/// dispatched (D3D12's limit is 65535).
const MOST_GROUPS: u32 = 65535;

/// The instance counts the title asked top-level sizes for ([`prebuild`]): the host's size to
/// the largest count answered with it. The title sizes a top level's memory once, by a
/// prebuild of its capacity (`xmem_bvh_tlas_prebuild`), and builds any count up to that there.
static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn top_asks() -> std::sync::MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The top levels' instance arrays by the structure's name, from its first build until the
/// title gives the memory at that name back ([`arrays_end`]). Taken with no other lock of this
/// module held but the pool's inside it.
static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> std::sync::MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title gives `len` bytes of structure memory at `at` back: the instance arrays of the
/// top levels named there go (a list or record that holds one keeps it until it is reset or
/// replaced).
fn arrays_end(at: u64, len: u64) {
    let ended: Vec<Arc<Range>> = {
        let mut a = arrays();
        a.extract_if(at..at + len.max(1), |_, _| true).map(|(_, array)| array).collect()
    };
    drop(ended);
}

/// The range of top-level `job`'s instance array: one for the structure's name, at one place
/// from its first build on. The structure is built in place at its name, so a list recorded
/// before a build and run after it traces the new structure: the array it bound when it was
/// recorded ([`structure`]) must be the one that build writes, in the same list order. So the
/// array is made for every count the title can build there: the largest count it asked a
/// top-level size for that fits the range it gave the structure ([`TOP_ASKS`]: its capacity),
/// and no less than this build's. A build of more instances than the array holds gets a new
/// one at another place (counted: must be 0; a list recorded before then reads the old one,
/// which is short of the new structure's instances). `None` when the pool has no room
/// (counted): only an empty top level can still build.
/// Flush any pending RT batch once before a TLAS pass (including an empty TLAS
/// whose `instance_array` is prepared even when `job.instances` is `None`).
fn flush_before_tlas_instances(l: &crate::host::HostList, has_top: bool) {
    if has_top {
        crate::barriers::flush(l);
    }
}

fn instance_array(job: &Job) -> Option<Arc<Range>> {
    let len = u64::from(job.count) * 4;
    if let Some(r) = arrays().get(&job.dest).filter(|r| r.len >= len) {
        return Some(r.clone());
    }
    // (the title's arena entries take a lock of its own: with none of ours held)
    let given = range_at(job.dest).map_or(0, |r| r.range);
    let most = top_asks().range(..=given).map(|(_, &count)| count).max().unwrap_or(0);
    let made = allocate(u64::from(most.max(job.count)) * 4, 0, true)?;
    if arrays().insert(job.dest, made.clone()).is_some() {
        POS[X_ARRAYS_MOVED].fetch_add(1, Ordering::Relaxed);
    }
    Some(made)
}

fn copy_view(address: u64) -> (u64, u32) {
    (address & !15, (address & 15) as u32)
}

/// Whether no range of the pool is written twice in a call: ranges alive do not meet, so two
/// are one only at the same place (a structure built twice in the call has its own again).
fn ranges_apart(at: impl Iterator<Item = u64>) -> bool {
    let mut seen = HashSet::new();
    at.into_iter().all(|at| seen.insert(at))
}

#[cfg(test)]
#[test]
fn a_range_written_twice_is_not_apart() {
    assert!(ranges_apart([].into_iter()));
    assert!(ranges_apart([0, 256, 512].into_iter()));
    assert!(!ranges_apart([0, 256, 0].into_iter()));
}

/// Records [`TRIANGLES`] for each bottom level of `writes` (its job in `jobs`, its range):
/// one dispatch a geometry, from the geometry descriptions as the build takes them (the
/// decoded indices and positions in place of the console's formats). A geometry's dispatch
/// writes its own entry (the last one the end too) and its own triangles of the range, so all
/// of them may overlap unless a range is written twice ([`ranges_apart`]).
fn write_copies(copies: &Copies, l: &HostList, jobs: &[Job], writes: &[(usize, Arc<Range>)]) {
    l.used_pipeline("[layer: position copies]");
    crate::cardzones::own(l, "layer: position copies for the builds");
    copies.triangles.bind(l);
    let mut apart = crate::overlap::OwnPass::new(l, || ranges_apart(writes.iter().map(|(_, r)| r.at)));
    for (k, range) in writes {
        let job = &jobs[*k];
        let geometries = job.geometries.len() as u32;
        let mut first = 0u32;
        for (g, d) in job.geometries.iter().enumerate() {
            let triangles = triangles_of(d);
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { d.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            // (a view nothing reads, where a geometry has no such buffer: the vertices', or the
            // pool's)
            let any = if t.VertexBuffer.StartAddress != 0 { t.VertexBuffer.StartAddress } else { copies.gpu };
            let (vb, vbias) = copy_view(any);
            let (ib, ibias) = copy_view(if index_size != 0 && t.IndexBuffer != 0 { t.IndexBuffer } else { any });
            let (tf, tbias) = copy_view(if t.Transform3x4 != 0 { t.Transform3x4 } else { any });
            let groups = triangles.div_ceil(64).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                g as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 64,
                0,
                0,
                0,
            ];
            // SAFETY: an open list; the inputs live while the list holds them (their copies, the
            // call's decode buffer), the pool as long as the process.
            unsafe {
                l.list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootShaderResourceView(1, vb);
                l.list.SetComputeRootShaderResourceView(2, ib);
                l.list.SetComputeRootShaderResourceView(3, tf);
                l.list.SetComputeRootUnorderedAccessView(4, copies.gpu + range.at);
                apart.dispatch(groups);
            }
            first += triangles;
        }
        l.hold(Box::new(range.clone()));
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

/// Counts (diagnostics) the instances of a top-level build (`described`, as the call read them)
/// whose bottom level has a copy, and those whose bottom level has a host structure without
/// one, by the instance pass's table of (title, host) pairs and the copies' offsets beside it;
/// and those that name no host structure at an address whose structure ended with its memory
/// ([`ENDED`]).
#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for d in described {
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        if bottom == 0 {
            continue;
        }
        // (the table's title addresses are sorted, as the pass searches them)
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if table[2 * mid] < bottom {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < offsets.len() && table[2 * lo] == bottom {
            if offsets[lo] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let n = self::with(&ENDED, |e| unnamed.iter().filter(|a| e.contains_key(a)).count());
        C[C_NAMED_ENDED].fetch_add(n as u64, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RtBarrierMode {
    Legacy,
    Deferred,
}

impl RtBarrierMode {
    fn needs_instance_wait(self, has_tables: bool) -> bool {
        match self {
            Self::Legacy | Self::Deferred => has_tables,
        }
    }

    #[inline]
    fn for_list(list: &HostList) -> Self {
        if list.pending_barriers.is_enabled() { Self::Deferred } else { Self::Legacy }
    }
}

#[inline]
fn build_batch_range(mode: RtBarrierMode, addr: u64, bytes: u64) -> (u64, u64) {
    match mode {
        RtBarrierMode::Legacy => (addr, addr.saturating_add(bytes)),
        RtBarrierMode::Deferred => rt_interval(addr, bytes),
    }
}

/// Whether two half-open GPU address ranges share at least one byte.
#[inline]
pub(crate) fn ranges_overlap((a0, a1): (u64, u64), (b0, b1): (u64, u64)) -> bool {
    a0 < b1 && b0 < a1
}

/// Order the next build on overlap (and in [`RtBarrierMode::Deferred`], across scratch/dest
/// cross-overlap or when the active ranges fill the scan budget). The new build starts the next group.
fn batch_needs_barrier(
    mode: RtBarrierMode,
    active_scratch: &mut Vec<(u64, u64)>,
    active_dest: &mut Vec<(u64, u64)>,
    scratch: (u64, u64),
    dest: (u64, u64),
) -> bool {
    let needs_barrier = match mode {
        RtBarrierMode::Legacy => {
            active_scratch.iter().any(|&r| ranges_overlap(scratch, r))
                || active_dest.iter().any(|&r| ranges_overlap(dest, r))
        }
        RtBarrierMode::Deferred => {
            active_scratch.len() + active_dest.len() >= crate::barriers::MAX_RT_RANGES
                || active_scratch
                    .iter()
                    .chain(active_dest.iter())
                    .any(|&r| ranges_overlap(scratch, r) || ranges_overlap(dest, r))
        }
    };
    if needs_barrier {
        active_scratch.clear();
        active_dest.clear();
    }
    active_scratch.push(scratch);
    active_dest.push(dest);
    needs_barrier
}

/// Checks whether an existing structure `(top, updatable, build_flags, geom_sig)` can legally be
/// updated in place with `PERFORM_UPDATE` (`flags` and `geom_sig`).
///
/// D3D12 and Vulkan (`VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR`, including
/// `VUID-vkCmdBuildAccelerationStructuresKHR-primitiveCount-03769`) require the non-update build
/// flags, level, geometry count/types/flags/formats/counts, transform presence, and primitive or
/// instance counts to match the original build.
#[inline]
fn update_compatible(existing: (bool, bool, u32, u64), top: bool, flags: u32, geom_sig: u64) -> bool {
    existing.0 == top && existing.1 && existing.2 == (flags & !0x20) && existing.3 == geom_sig
}

#[derive(Clone, Copy)]
struct BuildSource {
    layout: (bool, bool, u32, u64),
    bytes: u64,
    gpu: u64,
}

impl From<&Structure> for BuildSource {
    fn from(s: &Structure) -> Self {
        Self { layout: (s.top, s.updatable, s.build_flags, s.geom_sig), bytes: s.size, gpu: s.gpu }
    }
}

impl BuildSource {
    fn can_update(self, top: bool, flags: u32, sig: u64, gpu: u64) -> bool {
        flags & 0x20 != 0 && self.gpu == gpu && update_compatible(self.layout, top, flags, sig)
    }
}

struct BuildPlan {
    flags: u32,
    source: u64,
    bytes: u64,
}

impl BuildPlan {
    fn updating(&self) -> bool {
        self.flags & 0x20 != 0
    }

    /// A matching layout permits an update, but only this immutable cache carries its index values.
    fn install_cached_indices<R>(
        &self,
        snapshot: &Arc<Kept<R>>,
        standing: Option<&Arc<Kept<R>>>,
        geometries: &mut [D3D12_RAYTRACING_GEOMETRY_DESC],
    ) -> bool {
        if !self.updating() || !standing.is_some_and(|s| Arc::ptr_eq(s, snapshot)) {
            return false;
        }
        for &(g, at, ..) in &snapshot.at {
            geometries[g].Anonymous.Triangles.IndexBuffer = at;
        }
        true
    }

    /// Return the title address or reserve a disjoint layer offset. Only check for a
    /// missing source on a short range, under the same lock that selected this plan.
    fn scratch(
        &self,
        job: &Job,
        reserved: &mut u64,
        rebuild_budget: &mut u64,
        missing: impl FnOnce() -> bool,
    ) -> Option<(Result<u64, u64>, u64)> {
        const MAX_REBUILD: u64 = 16 * 1024 * 1024;
        const MAX_BATCH: u64 = 64 * 1024 * 1024;
        let info = &job.info;
        let bytes = if self.updating() { info.UpdateScratchDataSizeInBytes } else { info.ScratchDataSizeInBytes };
        if let Some((gpu, range)) = job.scratch {
            if bytes <= range {
                return Some((Ok(gpu), bytes));
            }
            if self.updating() || job.flags & 0x20 == 0 || job.top || gpu == 0 || !gpu.is_multiple_of(256)
                || range == 0 || bytes > MAX_REBUILD || !missing()
            {
                return None;
            }
        }
        let aligned = bytes.max(1).checked_next_multiple_of(256)?;
        let next_budget = if job.scratch.is_some() {
            let next = rebuild_budget.checked_add(aligned)?;
            if next > MAX_BATCH {
                return None;
            }
            Some(next)
        } else {
            None
        };
        let offset = *reserved;
        let next = offset.checked_add(aligned)?;
        if let Some(next_budget) = next_budget {
            *rebuild_budget = next_budget;
        }
        *reserved = next;
        Some((Err(offset), bytes))
    }
}

/// Select under the map lock. Retake the lock after acquiring a larger span. One attempt per
/// job bounds concurrent changes even if allocating a post-build slot or decoding also retries.
fn lock_for_span<G>(
    mut select: impl FnMut() -> (G, BuildPlan),
    span: Option<u64>,
    range: Option<u64>,
    may_grow: &mut bool,
    grow: impl FnOnce(u64) -> bool,
) -> Option<(G, BuildPlan)> {
    let (guard, plan) = select();
    if *may_grow && span.is_some_and(|bytes| plan.bytes > bytes) && range.is_some_and(|bytes| plan.bytes <= bytes) {
        drop(guard);
        *may_grow = false;
        return grow(plan.bytes).then(select);
    }
    Some((guard, plan))
}

/// The command mode and destination extent for the source currently at this address.
fn plan_build(current: Option<BuildSource>, top: bool, flags: u32, sig: u64, gpu: u64, full: u64) -> BuildPlan {
    match current {
        Some(s) if s.can_update(top, flags, sig, gpu) => BuildPlan { flags, source: gpu, bytes: s.bytes },
        _ => BuildPlan { flags: flags & !0x20, source: 0, bytes: full },
    }
}

/// The most bytes a build may write at its destination: the span taken for it in a reserved
/// block (`span`) and the range the title gave the destination (`range`, a build into a block),
/// whichever is smaller. Neither (a rehydrate's): not limited here, its lease's size is.
#[inline]
fn build_room(span: Option<u64>, range: Option<u64>) -> u64 {
    span.unwrap_or(u64::MAX).min(range.unwrap_or(u64::MAX))
}

/// Can the job take a cached update source before the batch records? A preceding build at
/// this destination supersedes the snapshot. The GPU address must equal the title destination:
/// a slab lease can map that same title address to different host storage.
fn standing(job: &Job, earlier: &[Job], source: BuildSource) -> bool {
    source.can_update(job.top, job.flags, job.geom_sig, job.dest) && !earlier.iter().any(|j| j.dest == job.dest)
}

/// Whether a build with `flags` writes its compacted size (D3D12 post-build information) into
/// a qword of the call's [`PostBuild`]: built with `ALLOW_COMPACTION`, and, for an update
/// (`standing`: whether the structure it updates may still be compacted), only while that
/// structure may be compacted, whose copy reads its newest size ([`Structure::compacted_size`]),
/// or where the title asks. A compacted structure the title updates every frame asks for
/// nothing: each size it wrote was a query and a copy on the card for no reader.
fn takes_size(flags: u32, standing: Option<bool>, asked: bool) -> bool {
    flags & ALLOW_COMPACTION != 0 && (standing.unwrap_or(true) || asked)
}

/// Stable signature of an RT structure's geometry/instance layout for validating in-place
/// `PERFORM_UPDATE` compatibility.
fn geom_signature(top: bool, count: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    top.hash(&mut h);
    count.hash(&mut h);
    if !top {
        geometries.len().hash(&mut h);
        for d in geometries {
            d.Type.0.hash(&mut h);
            d.Flags.0.hash(&mut h);
            if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
                let t = unsafe { d.Anonymous.Triangles };
                t.VertexFormat.0.hash(&mut h);
                t.VertexCount.hash(&mut h);
                t.IndexFormat.0.hash(&mut h);
                t.IndexCount.hash(&mut h);
                (t.Transform3x4 != 0).hash(&mut h);
            } else if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS`.
                let a = unsafe { d.Anonymous.AABBs };
                a.AABBCount.hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Records the wait `wait` on one side of a structure copy, under Wine only.
/// vkd3d-proton turns the UAV barriers around the copy into a barrier on the
/// build and trace stages. The Vulkan spec allows that, but on NVIDIA's
/// driver it did not hold the copy back: loads that compact many structures
/// faulted the card (an MMU fault at an address never mapped) until a barrier
/// named the copy stage. On Windows the UAV barriers are enough, and nothing
/// is recorded.
fn structure_copy_wait_if(l: &HostList, wait: crate::barriers::Wait, on_wine: bool) {
    if on_wine {
        crate::barriers::wait(l, wait);
    }
}

// Only structure copies have a complete target set. Finish a pending
// build batch first. Wine still needs explicit COPY_RTAS ordering.
fn structure_mode(l: &HostList, wine: bool) -> RtBarrierMode {
    if crate::barrier_compiler::scope_structure(
        l.pending_barriers.compiler,
        l.pending_barriers.is_enabled(),
        wine,
    ) {
        crate::barriers::flush(l);
        RtBarrierMode::Legacy
    } else {
        RtBarrierMode::for_list(l)
    }
}

/// Notes a structure copy on `l` for the order between the host queues: it reads the
/// structure in `from` and writes the one in `dest`, and where the positions are copied too
/// (`pool`) the dispatch reads one range of the pool and writes another. These are all a
/// copy touches (a clone of a top level reads no bottom level), each kept by the list. A
/// copy of a bottom level (not `top`) is a write of a bottom level besides, which every trace
/// is ordered against ([`RtResource::BottomLevels`]).
/// Not `narrow` ([`crate::host::narrow_rt_order`]): a write of no named resource.
fn note_structure_copy(
    l: &HostList,
    narrow: bool,
    from: &ID3D12Resource,
    dest: &ID3D12Resource,
    pool: Option<&ID3D12Resource>,
    top: bool,
) {
    if !narrow {
        l.note_rt_write();
        return;
    }
    let writes = [Some(rt_id(dest)), pool.map(rt_id), (!top).then_some(RtResource::BottomLevels)];
    let mut named = [RtResource::BottomLevels; 3];
    let mut n = 0;
    for id in writes.into_iter().flatten() {
        named[n] = id;
        n += 1;
    }
    l.note_rt_resources(&[rt_id(from)], &named[..n]);
}

fn record_structure_copy_before_with_wine(
    l: &HostList,
    from_resource: &ID3D12Resource,
    dest_resource: &ID3D12Resource,
    pool: &ID3D12Resource,
    copy_positions: bool,
    top: bool,
    ranges: impl Iterator<Item = (u64, u64)> + Clone,
    on_wine: bool,
) {
    note_structure_copy(
        l,
        crate::host::narrow_rt_order(),
        from_resource,
        dest_resource,
        copy_positions.then_some(pool),
        top,
    );
    match structure_mode(l, on_wine) {
        RtBarrierMode::Legacy => {
            l.noted_barrier();
            structure_copy_wait_if(l, crate::barriers::Wait::StructureCopyBefore, on_wine);
            let (pre_targets, pre_len) =
                pre_copy_uav_targets(from_resource, dest_resource, copy_positions.then_some(pool));
            let pre_barriers = pre_targets.map(uav_barrier_for);
            // SAFETY: an open list; both structures (and the process-lifetime positions pool)
            // live while the list holds them.
            unsafe { l.list.ResourceBarrier(&pre_barriers[..pre_len]) };
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(l);
        }
        RtBarrierMode::Deferred => {
            crate::barriers::begin_rt(l, top, ranges);
        }
    }
}

fn record_structure_copy_after_with_wine(
    l: &HostList,
    dest_resource: &ID3D12Resource,
    pool: &ID3D12Resource,
    copy_positions: bool,
    on_wine: bool,
) {
    match structure_mode(l, on_wine) {
        RtBarrierMode::Legacy => {
            // SAFETY: an open list; targeted UAV barriers on the written AS (and positions pool if copied).
            unsafe {
                if copy_positions {
                    l.list.ResourceBarrier(&[uav_barrier_for(dest_resource), uav_barrier_for(pool)]);
                } else {
                    l.list.ResourceBarrier(&[uav_barrier_for(dest_resource)]);
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(l);
            structure_copy_wait_if(l, crate::barriers::Wait::StructureCopyAfter, on_wine);
        }
        RtBarrierMode::Deferred => {
            // vkd3d-proton needs explicit copy-stage ordering, even between
            // adjacent copies. The enhanced post barrier names COPY_RTAS.
            if on_wine {
                crate::barriers::flush(l);
            }
        }
    }
}

/// The global UAV barrier ahead of the layer's own compute passes in one [`record_jobs`] call:
/// the index and position decoders and the instance pass.
///
/// These passes read what the title wrote just before its build call: index and vertex buffers
/// (skinned or deformed geometry) and the top levels' instance descriptions (`source`). The
/// title orders those writes with its own barriers, passed through with its syncs
/// (`crate::barriers`), and they name BUILD_RAYTRACING_ACCELERATION_STRUCTURE as what follows,
/// while the passes are COMPUTE_SHADING dispatches recorded at the build call. No one host
/// resource stands for a title buffer, so a barrier naming the layer's buffers (the decode page,
/// the instance pool and counts) does not order those writes either. AMD drivers honour the
/// scoped syncs strictly, and a pass can then read geometry or instances still being written:
/// device-hung errors in the builds that take them on AMD point here. A UAV barrier of no one
/// resource orders every earlier unordered access write ahead of the passes.
///
/// One a call, before the first dispatch of whichever pass runs first, and none when no pass
/// runs. Later passes of the same call need no other: no title write comes between them.
#[derive(Default)]
struct PassWait {
    recorded: bool,
}

impl PassWait {
    /// Records the barrier before a pass's first dispatch unless this call already has it;
    /// whether it recorded it now.
    fn before_pass(&mut self, l: &HostList) -> bool {
        // A deferred ray-tracing post barrier (`LARP_D3D12_DEFERRED_RT_BARRIERS`) goes first,
        // as before any of the layer's dispatches.
        crate::barriers::flush(l);
        if std::mem::replace(&mut self.recorded, true) {
            return false;
        }
        l.noted_barrier();
        // SAFETY: an open list.
        unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(l);
        true
    }
}

fn record_instance_pre_barrier(
    l: &HostList,
    pass_wait: &mut PassWait,
    previous: impl DoubleEndedIterator<Item = u64> + ExactSizeIterator,
    array: u64,
    pool: &ID3D12Resource,
    counts: &ID3D12Resource,
) {
    // The first instance dispatch of a call with no decode pass: the global barrier also
    // orders the earlier writes of the pool and counts.
    if pass_wait.before_pass(l) {
        return;
    }
    match RtBarrierMode::for_list(l) {
        RtBarrierMode::Legacy => {
            // The array and counts may be written again in place: order the call's earlier
            // dispatches' writes into `ready.copies.pool` and `ready.counts`.
            // SAFETY: an open list and live process-lifetime pool and counts buffers.
            unsafe {
                l.list.ResourceBarrier(&[uav_barrier_for(pool), uav_barrier_for(counts)]);
            }
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(l);
        }
        RtBarrierMode::Deferred => {
            if instance_barrier(previous, array) {
                crate::barriers::instance_wait(l);
            }
        }
    }
}

/// Collects the deduplicated host `ID3D12Resource`s written by `descs`
/// (destination AS buffers, scratch buffers, and optionally the positions pool)
/// when `scoped` is enabled and every build has a known, non-aliased scratch
/// resource. Returns `false` if any resource is unknown/aliased or empty,
/// signalling a conservative global UAV barrier fallback.
#[allow(clippy::too_many_arguments)]
fn collect_build_uav_targets<'a>(
    scoped: bool,
    dest_resources: &'a [ID3D12Resource],
    descs: &[(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<u32>)],
    scratch_at: &[(Result<u64, u64>, u64, u64)],
    jobs: &'a [Job],
    layer_scratch: Option<&'a ID3D12Resource>,
    pool: Option<&'a ID3D12Resource>,
    out: &mut Vec<&'a ID3D12Resource>,
) -> bool {
    out.clear();
    if !scoped || dest_resources.len() != descs.len() {
        return false;
    }
    let mut push_unique = |res: &'a ID3D12Resource| {
        let raw = res.as_raw();
        if !out.iter().any(|existing| existing.as_raw() == raw) {
            out.push(res);
        }
    };
    for ((dest_res, (_, k, _)), &(at, _, _)) in dest_resources.iter().zip(descs).zip(scratch_at) {
        let scratch_res = match at {
            Ok(_) => jobs[*k].scratch_resource.as_ref(),
            Err(_) => layer_scratch,
        };
        let Some(scratch_res) = scratch_res else {
            out.clear();
            return false;
        };
        push_unique(dest_res);
        push_unique(scratch_res);
    }
    if let Some(pool) = pool {
        push_unique(pool);
    }
    !out.is_empty()
}

#[cfg(test)]
fn record_build_pre_barriers(
    l: &HostList,
    post_resource: Option<&ID3D12Resource>,
    top: bool,
    ranges: impl Iterator<Item = (u64, u64)> + Clone,
) {
    record_build_pre_barriers_scoped(l, post_resource, top, ranges, None);
}

fn record_build_pre_barriers_scoped(
    l: &HostList,
    post_resource: Option<&ID3D12Resource>,
    top: bool,
    ranges: impl Iterator<Item = (u64, u64)> + Clone,
    scoped_targets: Option<&[&ID3D12Resource]>,
) {
    match RtBarrierMode::for_list(l) {
        RtBarrierMode::Legacy => {
            // One barrier for the builds and the copies of the positions: both read what shaders
            // wrote earlier on this list (skinned vertices), and a copy written again in place may
            // have been read by a dispatch before it. When `scoped_targets` is provided
            // (`LARP_SCOPED_RT_BARRIERS=1` after `PassWait` already ordered title shaders and
            // all build resources are known), emit targeted resource UAV barriers instead of a
            // global `pResource=null` UAV barrier.
            let targets = scoped_targets.filter(|t| !t.is_empty());
            let mut before = Vec::with_capacity(
                targets.map_or(1, <[&ID3D12Resource]>::len) + usize::from(post_resource.is_some()),
            );
            if let Some(targets) = targets {
                before.extend(targets.iter().map(|res| uav_barrier_for(res)));
                #[cfg(feature = "diagnostics")]
                crate::barriers::stats::note_rt_global_uav_narrowed();
            } else {
                before.push(uav_barrier());
            }
            if let Some(res) = post_resource {
                before.push(transition(
                    res,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ));
            }
            // SAFETY: an open list; targeted resources are kept on the list through submission,
            // and any post-build buffer is new, in the common state.
            unsafe { l.list.ResourceBarrier(&before) };
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(l);
        }
        RtBarrierMode::Deferred => {
            if let Some(res) = post_resource {
                crate::barriers::flush(l);
                let barrier = transition(
                    res,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                // SAFETY: the post-build buffer is new, in the common state.
                unsafe { l.list.ResourceBarrier(&[barrier]) };
                #[cfg(feature = "diagnostics")]
                crate::barriers::other_barrier(l);
            }
            crate::barriers::begin_rt(l, top, ranges);
        }
    }
}

#[cfg(test)]
fn record_build_overlap_barrier(l: &HostList) {
    record_build_overlap_barrier_scoped(l, None);
}

fn record_build_overlap_barrier_scoped(l: &HostList, scoped_targets: Option<&[&ID3D12Resource]>) {
    match RtBarrierMode::for_list(l) {
        RtBarrierMode::Legacy => {
            if let Some(targets) = scoped_targets.filter(|t| !t.is_empty()) {
                let barriers: smallvec::SmallVec<[D3D12_RESOURCE_BARRIER; 8]> =
                    targets.iter().map(|res| uav_barrier_for(res)).collect();
                // SAFETY: an open list; all targeted AS/scratch resources are kept on the list.
                unsafe { l.list.ResourceBarrier(&barriers) };
                #[cfg(feature = "diagnostics")]
                crate::barriers::stats::note_rt_global_uav_narrowed();
            } else {
                // SAFETY: an open list.
                unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
            }
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(l);
        }
        RtBarrierMode::Deferred => {
            crate::barriers::rt_before(l);
        }
    }
}

#[cfg(test)]
fn record_build_post_barrier(l: &HostList) {
    record_build_post_barrier_scoped(l, None);
}

fn record_build_post_barrier_scoped(l: &HostList, scoped_targets: Option<&[&ID3D12Resource]>) {
    if RtBarrierMode::for_list(l) == RtBarrierMode::Legacy {
        if let Some(targets) = scoped_targets.filter(|t| !t.is_empty()) {
            let barriers: smallvec::SmallVec<[D3D12_RESOURCE_BARRIER; 8]> =
                targets.iter().map(|res| uav_barrier_for(res)).collect();
            // SAFETY: an open list; all targeted AS/scratch/pool resources are kept on the list.
            unsafe { l.list.ResourceBarrier(&barriers) };
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::note_rt_global_uav_narrowed();
        } else {
            // SAFETY: an open list.
            unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(l);
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

/// Deduplicated resources that need a UAV barrier ahead of
/// `CopyRaytracingAccelerationStructure` and its accompanying positions-pool
/// copy dispatch in [`copied`]: always `from`, `dest` when distinct from `from`
/// (ordering against prior reads/writes to a reused destination buffer on the
/// same list), and `pool` when the positions copy dispatch runs (RAW/WAR on
/// `ready.copies.pool`).
fn pre_copy_uav_targets<T: Copy + Eq>(from: T, dest: T, pool: Option<T>) -> ([T; 3], usize) {
    let mut out = [from; 3];
    let mut len = 1;
    if dest != from {
        out[len] = dest;
        len += 1;
    }
    if let Some(p) = pool
        && !out[..len].contains(&p)
    {
        out[len] = p;
        len += 1;
    }
    (out, len)
}

// ---- our passes ----

/// A compute pass of ours.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pass {
    fn bind(&self, l: &HostList) {
        // SAFETY: an open list; the objects live as long as the process.
        unsafe {
            l.list.SetComputeRootSignature(&self.root);
            l.list.SetPipelineState(&self.pso);
        }
    }
}

/// Root parameters: `constants` constants at b0, then root SRVs and UAVs from register 0 each.
struct RootShape {
    constants: u32,
    srvs: u32,
    uavs: u32,
}

const DECODE_ROOT: RootShape = RootShape { constants: 5, srvs: 1, uavs: 1 };
const POSITIONS_ROOT: RootShape = RootShape { constants: 4, srvs: 1, uavs: 1 };
/// [`INSTANCES`]: the copies' offsets beside the table (t2), the instance array (u2).
const INSTANCES_ROOT: RootShape = RootShape { constants: 4, srvs: 3, uavs: 3 };
const TRIANGLES_ROOT: RootShape = RootShape { constants: 16, srvs: 3, uavs: 1 };
const COPY_ROOT: RootShape = RootShape { constants: 4, srvs: 0, uavs: 1 };

/// Whether a failed compile of a pass of ours, `errors` its error text, is the compiler's
/// failing and not our source's. Microsoft's 2013 compiler says `unrecognized compiler target`
/// (it does not know `cs_5_1`). A Wine builtin (vkd3d-shader) lacks `RWByteAddressBuffer`
/// methods and says `Method 'Load4' is not defined on type …` or `Method 'InterlockedAdd' is not
/// defined on type …`: the `is not defined on type` match catches both, and `Load4` is also
/// matched by name. Wine 9's builtin fails every compile with E_NOTIMPL and no error text.
fn compiler_hint(errors: Option<&str>) -> bool {
    errors.is_none_or(|e| {
        e.trim().is_empty()
            || e.contains("unrecognized compiler target")
            || e.contains("is not defined on type")
            || e.contains("Load4")
    })
}

/// One of our passes, `source` compiled for a root signature of `shape`.
fn pass(device: &ID3D12Device, what: &str, source: &str, shape: &RootShape) -> Option<Pass> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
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
    if compiled.is_err() {
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            let b = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
            String::from_utf8_lossy(b).into_owned()
        });
        if compiler_hint(text.as_deref()) && crate::host::on_wine() {
            tracing::warn!(
                what,
                errors = text.unwrap_or_default(),
                "host ray tracing: a pass of ours does not compile (run `linux/setup.sh` to install or update the compiler. If this error persists with a Wine builtin, retry with `--force-d3dcompiler`)"
            );
        } else {
            tracing::warn!(what, errors = text.unwrap_or_default(), "host ray tracing: a pass of ours does not compile");
        }
        return None;
    }
    let code = code?;
    let mut params = vec![crate::host::root_param_constants(0, shape.constants)];
    params.extend((0..shape.srvs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, r)));
    params.extend((0..shape.uavs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, r)));
    let root = crate::host::root_signature_from_params(device, &params).ok()?;
    // SAFETY: the blob's own bytes; the root signature outlives the call.
    let pso = unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })
    };
    match pso {
        Ok(pso) => Some(Pass { root, pso }),
        Err(e) => {
            tracing::warn!(what, error = %e, "host ray tracing: a pass of ours has no pipeline");
            None
        }
    }
}

/// The bytes [`DECODE`] writes for `triangles` triangles, on 256 bytes: 12 a pair.
fn decoded_indices(triangles: u32) -> u64 {
    (u64::from(triangles.div_ceil(2)) * 12).next_multiple_of(256)
}

/// The console's packed index buffer (DXGI format 53) as 16-bit
/// indices (R16_UINT, what the title's prebuilds are told; an index is one of the buffer's
/// 16-bit values), in triangle order, one pair of triangles a thread: the pair's six indices are
/// three whole dwords at 12 bytes a pair, so no two threads write one dword (a store to a
/// `RWStructuredBuffer<uint>` is of dwords). The last pair of an odd count has a second triangle of
/// 0 0 0, past the build's index count. At `bias` bytes into t0: a 12-byte header (dword 0 bits
/// 16:0 the block records, dword 1 the triangle dwords), the 16-byte block records, a dword per
/// triangle (corners in bits 6:0, 13:7, 20:14, block in 31:21), then the 16-bit indices; a
/// block's base in indices is its record's dword 0 bit 14 << 16 | dword 1 bits 15:0. A triangle
/// past the triangle dwords is 0 0 0. `swap`: corners 0 and 2 change places (the geometry's
/// stride bit 15).
///
/// Uses `StructuredBuffer<uint>`/`RWStructuredBuffer<uint>` (like `COPY`, `indirect.rs`, and
/// `host.rs`) so Wine's builtin `d3dcompiler_47.dll` (vkd3d-shader) can compile all RT helper
/// passes without requiring a native Microsoft `d3dcompiler_47.dll` override.
const DECODE: &str = r"
cbuffer C : register(b0) { uint triangles; uint swap; uint bias; uint vertex_count; uint ib_bytes; };
StructuredBuffer<uint> ib : register(t0);
RWStructuredBuffer<uint> outb : register(u0);
uint u16at(uint o) {
    uint a = bias + o;
    uint w = ib[a >> 2u];
    return (w >> ((a & 2u) * 8u)) & 0xFFFFu;
}
uint3 corners(uint t, uint first, uint words, uint blocks, uint at) {
    if (t >= triangles || t >= words) return uint3(0u, 0u, 0u);
    uint tri = ib[(bias + first + 4u * t) >> 2u];
    uint id = tri >> 21;
    if (id >= blocks) return uint3(0u, 0u, 0u);
    uint rw = (bias + 12u + 16u * id) >> 2u;
    uint2 rec = uint2(ib[rw], ib[rw + 1u]);
    uint base = (((rec.x >> 14) & 1u) << 16) | (rec.y & 0xFFFFu);
    uint c0 = tri & 0x7Fu;
    uint c1 = (tri >> 7) & 0x7Fu;
    uint c2 = (tri >> 14) & 0x7Fu;
    if (swap != 0u) { uint c = c0; c0 = c2; c2 = c; }
    uint max_c = max(c0, max(c1, c2));
    uint max_off = 2u * (base + max_c);
    uint stream_bytes = ib_bytes - at;
    if (stream_bytes < 4u || (max_off & ~3u) > stream_bytes - 4u) return uint3(0u, 0u, 0u);
    uint3 v = uint3(u16at(at + 2u * (base + c0)), u16at(at + 2u * (base + c1)), u16at(at + 2u * (base + c2)));
    if (v.x >= vertex_count || v.y >= vertex_count || v.z >= vertex_count) {
        return uint3(0u, 0u, 0u);
    }
    return v;
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint p = id.x;
    if (2u * p >= triangles) return;
    uint bw = bias >> 2u;
    uint blocks = ib[bw] & 0x1FFFFu;
    uint words = ib[bw + 1u];
    uint first = 12u + 16u * blocks;
    uint ow = 3u * p;
    if (vertex_count == 0u || first > ib_bytes || words > ((ib_bytes - first) >> 2)) {
        outb[ow] = 0u;
        outb[ow + 1u] = 0u;
        outb[ow + 2u] = 0u;
        return;
    }
    uint at = first + 4u * words;
    uint3 a = corners(2u * p, first, words, blocks, at);
    uint3 b = corners(2u * p + 1u, first, words, blocks, at);
    outb[ow] = a.x | (a.y << 16);
    outb[ow + 1u] = a.z | (b.x << 16);
    outb[ow + 2u] = b.y | (b.z << 16);
}
";

/// Whether a structure built with `flags` gets corners of 0 where its positions are no numbers
/// yet, in place of NaN ([`POSITIONS`]): on AMD cards if it takes updates, `LARP_RT_LOADING_ZEROS`
/// decides for every card.
///
/// A triangle with a NaN corner is switched off, and D3D12 forbids an update of the structure to
/// switch a triangle on or off. That is what the update behind such a build does, once the header
/// is there. With its corners at 0 the triangle is on and has no area, so no ray meets it, and the
/// update only moves it. A structure built once keeps the NaN, which leaves the triangle out.
///
/// The Coroq contributors found it on an RX 6000 card.
fn zeros_while_loading(flags: u32) -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| larp_core::switch::asked("LARP_RT_LOADING_ZEROS"));
    zeros_for(asked, crate::host::host_vendor(), flags)
}

/// [`zeros_while_loading`] for a value of the switch and a card's vendor id.
fn zeros_for(asked: Option<bool>, vendor: u32, flags: u32) -> bool {
    const AMD: u32 = 0x1002;
    flags & ALLOW_UPDATE != 0 && asked.unwrap_or(vendor == AMD)
}

#[cfg(test)]
#[test]
fn only_a_structure_that_takes_updates_gets_zeros_and_only_amd_by_itself() {
    // PREFER_FAST_TRACE | ALLOW_UPDATE, the same with PERFORM_UPDATE, and without either.
    let (updates, update, once) = (0x05, 0x25, 0x04);
    for (vendor, by_itself) in [(0x1002, true), (0x10de, false), (0x8086, false), (0, false)] {
        for flags in [updates, update] {
            assert_eq!(zeros_for(None, vendor, flags), by_itself, "{vendor:#x} {flags:#x}");
            assert!(zeros_for(Some(true), vendor, flags), "{vendor:#x} {flags:#x}: asked for");
            assert!(!zeros_for(Some(false), vendor, flags), "{vendor:#x} {flags:#x}: switched off");
        }
        for asked in [None, Some(true), Some(false)] {
            assert!(!zeros_for(asked, vendor, once), "{vendor:#x} {asked:?}: built once");
        }
    }
}

/// Bytes of vertex format 16's header before the vertex buffer ([`POSITIONS`]).
const HEADER: u64 = 32;

/// [`POSITIONS`] on the CPU, for the report: one vertex (dwords `d0`, `d1`) with its geometry's
/// header (8 dwords).
#[cfg(feature = "diagnostics")]
fn quantised(header: &[u32; 8], d0: u32, d1: u32) -> [f64; 3] {
    let q = [d0 >> 8, ((d1 & 0xFFFF) << 8) | (d0 & 0xFF), d1 >> 16];
    let p: [f32; 3] = std::array::from_fn(|i| q[i] as f32 * f32::from_bits(header[4 + i]) + f32::from_bits(header[i]));
    let p = p.map(f64::from);
    match header[3] {
        0 => [p[2], p[1], p[0]],
        1 => [p[1], p[2], p[0]],
        _ => p,
    }
}

/// The console's vertex format 16, a quantised position of 8 bytes, as the console's builder
/// decodes it (`LeafRehydration` block 404), written as R32G32B32_FLOAT
/// for every vertex of a geometry, one vertex a thread. [`HEADER`] bytes before the vertex
/// buffer (at `bias` bytes into t0): the offset (3 floats) and a mode dword, then the scale (3
/// floats) at -16. A vertex is two dwords d0, d1 at the stride's step: a = d0 bits 31:8, b = d1
/// bits 15:0 << 8 | d0 bits 7:0, c = d1 bits 31:16, as unsigned integers;
/// p = (a, b, c) * scale + offset per component. The mode orders p's components as x, y, z:
/// 0 (p2, p1, p0), 1 (p1, p2, p0), any other (p0, p1, p2).
///
/// A header that is still loading gives positions that are no numbers. `zeros` 0 writes them as
/// quiet NaN, which switches the triangle off, and `zeros` 1 as 0 ([`zeros_while_loading`]).
const POSITIONS: &str = r"
cbuffer C : register(b0) { uint vertices; uint stride; uint bias; uint zeros; };
StructuredBuffer<uint> vb : register(t0);
RWStructuredBuffer<uint> outb : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint v = id.x;
    if (v >= vertices) return;
    uint hw = bias >> 2u;
    uint4 head = uint4(vb[hw], vb[hw + 1u], vb[hw + 2u], vb[hw + 3u]);
    float3 offset = asfloat(head.xyz);
    uint sw = (bias + 16u) >> 2u;
    float3 scale = asfloat(uint3(vb[sw], vb[sw + 1u], vb[sw + 2u]));
    uint dw = (bias + 32u + stride * v) >> 2u;
    uint2 d = uint2(vb[dw], vb[dw + 1u]);
    float3 q = float3(float(d.x >> 8), float(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), float(d.y >> 16));
    float3 p = q * scale + offset;
    float3 o = head.w == 0u ? p.zyx : (head.w == 1u ? p.yzx : p);
    uint3 u = asuint(o);
    uint3 m = u & 0x7FFFFFFFu;
    // Map NaN, +/-Inf, or |coord| > 1e10 (0x501502F9) to quiet NaN (DXR inactive triangle) or 0.
    if (m.x > 0x501502F9u || m.y > 0x501502F9u || m.z > 0x501502F9u) {
        uint none = zeros != 0u ? 0u : 0x7FC00000u;
        u = uint3(none, none, none);
    }
    uint ow = 3u * v;
    outb[ow] = u.x;
    outb[ow + 1u] = u.y;
    outb[ow + 2u] = u.z;
}
";

/// The title's instance descriptions (64 bytes, the bottom level's title address at +56) with
/// that address replaced by its host structure's, found in the table of (title, host) pairs
/// sorted by title address, and with the flags byte (+55) cut to the four D3D12 instance flags
/// (the title's `rt_instance_flags_to_d3d12` can set 0xC0 there, which is no D3D12 flag). An instance whose structure is not there gets mask 0 and no
/// structure (it stays in its place, so instance indices do not move), and is counted.
///
/// Beside the table, a dword an entry (t2), the pool
/// offset of the entry's copy or [`NONE`]; instance i's goes to dword i of the instance array
/// (u2), [`NONE`] for an instance that names no bottom level or one with no host structure.
const INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint entries; uint bias; uint unused; };
StructuredBuffer<uint> src : register(t0);
StructuredBuffer<uint> table : register(t1);
RWStructuredBuffer<uint> outb : register(u0);
RWStructuredBuffer<uint> misses : register(u1);
StructuredBuffer<uint> copies : register(t2);
RWStructuredBuffer<uint> arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint sw = (bias + 64u * i) >> 2u;
    uint4 d0 = uint4(src[sw], src[sw + 1u], src[sw + 2u], src[sw + 3u]);
    uint4 d1 = uint4(src[sw + 4u], src[sw + 5u], src[sw + 6u], src[sw + 7u]);
    uint4 d2 = uint4(src[sw + 8u], src[sw + 9u], src[sw + 10u], src[sw + 11u]);
    uint4 d3 = uint4(src[sw + 12u], src[sw + 13u], src[sw + 14u], src[sw + 15u]);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            uint tw = 4u * mid;
            if (before(uint2(table[tw], table[tw + 1u]), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        if (lo < entries) {
            uint tw = 4u * lo;
            uint2 k = uint2(table[tw], table[tw + 1u]);
            found = k.x == blas.x && k.y == blas.y;
        }
        if (found) {
            uint tw = 4u * lo;
            d3.zw = uint2(table[tw + 2u], table[tw + 3u]);
            copy = copies[lo];
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            InterlockedAdd(misses[0], 1u, was);
        }
    }
    uint ow = 16u * i;
    outb[ow] = d0.x; outb[ow + 1u] = d0.y; outb[ow + 2u] = d0.z; outb[ow + 3u] = d0.w;
    outb[ow + 4u] = d1.x; outb[ow + 5u] = d1.y; outb[ow + 6u] = d1.z; outb[ow + 7u] = d1.w;
    outb[ow + 8u] = d2.x; outb[ow + 9u] = d2.y; outb[ow + 10u] = d2.z; outb[ow + 11u] = d2.w;
    outb[ow + 12u] = d3.x; outb[ow + 13u] = d3.y; outb[ow + 14u] = d3.z; outb[ow + 15u] = d3.w;
    arrayb[i] = copy;
}
";

/// A bottom level's copy of its triangles' positions ([`Range`]), one geometry a dispatch,
/// from the inputs its build reads: vertices at `vbias` bytes into t0 (stride, count, the DXGI
/// format the build takes: the decoded format 16 is R32G32B32_FLOAT), indices at `ibias` into
/// t1 (2 or 4 bytes; 0: none, the vertices in threes), the Transform3x4 at `tbias` into t2
/// (when `transform`), into u0 from the range's start. A vertex is decoded as D3D12 reads it:
/// UNORM n / (2^b - 1), SNORM max(n / (2^(b-1) - 1), -1), a two-component format's z 0, a
/// fourth component not read. An index past the vertices reads the last vertex (a root view
/// has no bounds). Thread 0 writes the geometry's dword of the header (and the first
/// geometry's the count, the last's the total); the threads step by `threads`.
const TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
StructuredBuffer<uint> vb : register(t0);
StructuredBuffer<uint> ib : register(t1);
StructuredBuffer<uint> tf : register(t2);
RWStructuredBuffer<uint> outb : register(u0);
uint byte_at(uint a) { return (vb[a >> 2u] >> ((a & 3u) * 8u)) & 0xFFu; }
uint half_at(uint a) { return (vb[a >> 2u] >> ((a & 2u) * 8u)) & 0xFFFFu; }
float unorm16(uint h) { return float(h) / 65535.0; }
float snorm16(uint h) { return max(float(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float unorm8(uint b) { return float(b) / 255.0; }
float snorm8(uint b) { return max(float(asint(b << 24u) >> 24) / 127.0, -1.0); }
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) {
        uint w = a >> 2u;
        return asfloat(uint3(vb[w], vb[w + 1u], vb[w + 2u]));
    }
    if (format == 10u) return f16tof32(uint3(half_at(a), half_at(a + 2u), half_at(a + 4u)));
    if (format == 34u) return float3(f16tof32(uint2(half_at(a), half_at(a + 2u))), 0.0);
    if (format == 13u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), snorm16(half_at(a + 4u)));
    if (format == 37u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), 0.0);
    if (format == 11u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), unorm16(half_at(a + 4u)));
    if (format == 35u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), 0.0);
    if (format == 24u) {
        uint w = vb[a >> 2u];
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
    }
    if (format == 28u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), unorm8(byte_at(a + 2u)));
    if (format == 31u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), snorm8(byte_at(a + 2u)));
    if (format == 49u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), 0.0);
    if (format == 51u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), 0.0);
    return float3(0.0, 0.0, 0.0);
}
uint index_of(uint k) {
    if (index_size == 0u) return k;
    if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return (ib[a >> 2u] >> ((a & 2u) * 8u)) & 0xFFFFu;
    }
    return ib[(ibias + 4u * k) >> 2u];
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb[0u] = geometries;
        outb[1u + geometry] = first;
        if (geometry + 1u == geometries) outb[2u + geometry] = first + triangles;
    }
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u && id.x < triangles) {
        uint tw = tbias >> 2u;
        r0 = asfloat(uint4(tf[tw], tf[tw + 1u], tf[tw + 2u], tf[tw + 3u]));
        r1 = asfloat(uint4(tf[tw + 4u], tf[tw + 5u], tf[tw + 6u], tf[tw + 7u]));
        r2 = asfloat(uint4(tf[tw + 8u], tf[tw + 9u], tf[tw + 10u], tf[tw + 11u]));
    }
    uint area = geometries + 2u;
    for (uint t = id.x; t < triangles; t += threads) {
        float3 p0 = placed(vertex(index_of(3u * t)), r0, r1, r2);
        float3 p1 = placed(vertex(index_of(3u * t + 1u)), r0, r1, r2);
        float3 p2 = placed(vertex(index_of(3u * t + 2u)), r0, r1, r2);
        uint ow = area + 9u * (first + t);
        uint3 u0 = asuint(p0);
        uint3 u1 = asuint(p1);
        uint3 u2 = asuint(p2);
        outb[ow] = u0.x; outb[ow + 1u] = u0.y; outb[ow + 2u] = u0.z;
        outb[ow + 3u] = u1.x; outb[ow + 4u] = u1.y; outb[ow + 5u] = u1.z;
        outb[ow + 6u] = u2.x; outb[ow + 7u] = u2.y; outb[ow + 8u] = u2.z;
    }
}
";

/// A range of the pool copied to another: `quads` 16-byte units from byte `source` to byte
/// `dest` of u0, the threads stepping by `threads`.
///
/// Uses `RWStructuredBuffer<uint>` (like `indirect.rs` and `host.rs`) instead of
/// `RWByteAddressBuffer::Load4`: Wine's builtin `d3dcompiler_47` (vkd3d-shader) does not
/// implement `Load4` on `RWByteAddressBuffer`, which otherwise fails compilation and disables
/// host ray tracing on Linux/Proton unless native Microsoft `d3dcompiler_47.dll` is installed.
const COPY: &str = r"
cbuffer C : register(b0) { uint source; uint dest; uint quads; uint threads; };
RWStructuredBuffer<uint> pool : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint s = source >> 2;
    uint d = dest >> 2;
    for (uint q = id.x; q < quads; q += threads) {
        uint off = 4u * q;
        pool[d + off]      = pool[s + off];
        pool[d + off + 1u] = pool[s + off + 1u];
        pool[d + off + 2u] = pool[s + off + 2u];
        pool[d + off + 3u] = pool[s + off + 3u];
    }
}
";

// ---- what the report says of the structures the committed hits' samples name ----

/// A bottom level's geometry as the host built it.
#[cfg(feature = "diagnostics")]
#[derive(Clone)]
struct Geometry {
    vertex_format: u32,
    stride: u64,
    vertices: u32,
    /// The host's (a packed buffer: R16 after the decode).
    index_format: u32,
    indices: u32,
    transform: bool,
    /// From the title's packed format 53, decoded.
    packed: bool,
    /// From the title's quantised vertex format 16, decoded.
    quantised: bool,
    opaque: bool,
    source: Source,
}

/// Where a geometry's triangles are in title memory, as its build named them: what the report
/// needs to read one triangle again.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Source {
    vertices_at: u64,
    indices_at: u64,
    /// 0: none.
    transform_at: u64,
    /// The low 15 bits, as the build masks it (bit 15 is `swap`).
    stride: u64,
    vertex_format: u32,
    /// The title's: 0 none, 57 R16, 42 R32, 53 packed.
    index_format: u32,
    /// Packed indices: corners 0 and 2 change places.
    swap: bool,
    vertices: u32,
    indices: u32,
}

/// How a bottom level's host structure was last made, and its geometries.
#[cfg(feature = "diagnostics")]
struct Made {
    how: String,
    geometries: Vec<Geometry>,
}

#[cfg(feature = "diagnostics")]
static MADE: Mutex<Option<HashMap<u64, Made>>> = Mutex::new(None);
/// Title addresses whose structure ended with its memory ([`released`]) and where none was
/// made since ([`put`]): an instance that names one ([`count_instances`]) is the title naming a
/// prebuilt structure after its resource's memory was taken back.
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<Option<HashMap<u64, ()>>> = Mutex::new(None);
/// Top levels by title address: the instance descriptions as each of their last
/// [`KEPT_BUILDS`] builds read them, the last first. A top level is built every frame from
/// another instance list, so a sample's instance is looked for by its ID among these. The
/// samples are the first lanes after the report before cleared them, so their build is a
/// whole report interval back: about 65 frames in one run (a report every 5 s at 13 frames a
/// second), one build of a top level a frame.
#[cfg(feature = "diagnostics")]
static TOPS: Mutex<Option<HashMap<u64, std::collections::VecDeque<Arc<Vec<[u32; 16]>>>>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
const KEPT_BUILDS: usize = 192;
/// The top level last bound to each (program, structure view).
#[cfg(feature = "diagnostics")]
static BOUND_TOPS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

/// Opaque bits of rehydrated leaves, by [`leaf_flags`]:
/// structures read, their leaves, leaves whose opaque bit is set, leaves opaque whose geometry
/// is not, leaves not opaque whose geometry is, leaves naming a geometry past the call's,
/// structures not readable, structures whose leaf arrays lie in a buffer the card owns.
#[cfg(feature = "diagnostics")]
const L_STRUCTURES: usize = 0;
#[cfg(feature = "diagnostics")]
const L_LEAVES: usize = 1;
#[cfg(feature = "diagnostics")]
const L_OPAQUE: usize = 2;
#[cfg(feature = "diagnostics")]
const L_LEAF_ONLY: usize = 3;
#[cfg(feature = "diagnostics")]
const L_GEOMETRY_ONLY: usize = 4;
#[cfg(feature = "diagnostics")]
const L_NO_GEOMETRY: usize = 5;
#[cfg(feature = "diagnostics")]
const L_UNREADABLE: usize = 6;
#[cfg(feature = "diagnostics")]
const L_TAKEN: usize = 7;
/// [`L_STRUCTURES`].. since the last report (the report takes them) and since the start.
#[cfg(feature = "diagnostics")]
static LEAVES: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
/// One line for each of the first [`MISMATCHED_KEPT`] structures with a leaf whose opaque bit
/// differs from its geometry's flag, and how many of them the report has said.
#[cfg(feature = "diagnostics")]
static MISMATCHED: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));
#[cfg(feature = "diagnostics")]
const MISMATCHED_KEPT: usize = 8;
/// A leaf count above this is taken as a header misread.
#[cfg(feature = "diagnostics")]
const MOST_LEAVES: u32 = 1 << 22;

/// Counts the opaque bits of the leaves of the dehydrated source of the rehydrate description
/// at `desc` (the `i`th of its call; `cpu` the call's array of header CPU addresses, or 0)
/// against `job`'s geometries' flags as the host build takes them (`D3D12_RAYTRACING_GEOMETRY_
/// FLAG_OPAQUE`, [`geometry`]). The console's `LeafRehydration` stores each leaf's flags byte
/// as its node's flags, and its bit 0 is the node's opaque bit.
/// Where the DLL's Rehydrate takes them: the header at
/// `cpu[i]`, else at the source (desc +0x20); its +0xC the leaf count, its +0x34 the offset of
/// the leaf arrays from the source. Leaves in groups of 2048: group g's arrays at source +
/// [+0x34] + g * 0x20000, for n leaves: the geometry index (24 bits) of leaf l at 3l, its
/// flags byte at 3n + l. Read with [`peek`]'s reader: the report's reads, not the layer's.
#[cfg(feature = "diagnostics")]
fn leaf_flags(job: &Job, desc: u64, cpu: u64, i: u64) {
    let add = |k: usize, v: u64| {
        for c in &LEAVES {
            c[k].fetch_add(v, Ordering::Relaxed);
        }
    };
    let taken = |at: u64, len: usize| crate::regions::touches_taken(at as usize, len);
    let geometry_opaque: Vec<bool> = job.geometries.iter().map(|g| g.Flags.0 & 1 != 0).collect();
    let source = peek::<u64>(desc + 0x20).unwrap_or(0);
    let header = if cpu != 0 { peek::<u64>(cpu + 8 * i).unwrap_or(0) } else { source };
    if header != 0 && taken(header, 0x38) {
        add(L_TAKEN, 1);
        return;
    }
    let Some(h) = peek::<[u32; 14]>(header) else {
        add(L_UNREADABLE, 1);
        return;
    };
    let (leaves, base) = (h[3], h[13]);
    if source == 0 || leaves > MOST_LEAVES {
        add(L_UNREADABLE, 1);
        return;
    }
    let mut bytes = Vec::new();
    let (mut opaque, mut leaf_only, mut geometry_only, mut none) = (0u64, 0u64, 0u64, 0u64);
    for g in 0..leaves.div_ceil(2048) {
        let n = (leaves - g * 2048).min(2048) as usize;
        let at = source + u64::from(base) + u64::from(g) * 0x20000;
        if taken(at, 4 * n) {
            add(L_TAKEN, 1);
            return;
        }
        bytes.resize(4 * n, 0);
        if !crate::host::read_title(at as *const u8, &mut bytes) {
            add(L_UNREADABLE, 1);
            return;
        }
        for l in 0..n {
            let geometry = u32::from_le_bytes([bytes[3 * l], bytes[3 * l + 1], bytes[3 * l + 2], 0]);
            let leaf = bytes[3 * n + l] & 1 != 0;
            opaque += u64::from(leaf);
            match geometry_opaque.get(geometry as usize) {
                None => none += 1,
                Some(&g) if g != leaf => {
                    if leaf {
                        leaf_only += 1;
                    } else {
                        geometry_only += 1;
                    }
                }
                Some(_) => {}
            }
        }
    }
    add(L_STRUCTURES, 1);
    add(L_LEAVES, u64::from(leaves));
    add(L_OPAQUE, opaque);
    add(L_LEAF_ONLY, leaf_only);
    add(L_GEOMETRY_ONLY, geometry_only);
    add(L_NO_GEOMETRY, none);
    if leaf_only + geometry_only > 0 {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.0.len() < MISMATCHED_KEPT {
            m.0.push(format!(
                "    structure {:#x}: {} geometries ({} opaque), {leaves} leaves ({opaque} opaque), {} differ from their \
                 geometry's flag: {leaf_only} leaf opaque and geometry not, {geometry_only} geometry opaque and leaf \
                 not; {none} name no geometry",
                job.dest,
                geometry_opaque.len(),
                geometry_opaque.iter().filter(|&&o| o).count(),
                leaf_only + geometry_only,
            ));
        }
    }
}

/// `f` on one of the maps above (taken after [`map`]'s lock where both are held).
#[cfg(feature = "diagnostics")]
fn with<K, V, R>(m: &Mutex<Option<HashMap<K, V>>>, f: impl FnOnce(&mut HashMap<K, V>) -> R) -> R {
    f(m.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

/// The samples of the committed hits of site `n` (ordinal, a site with a candidate body; `k`
/// its view's place in program `program`, `label` its name in the report) as report lines,
/// from the counts buffer's mapping `counts` (whose sample count it clears). Under each hit:
/// the instance it names, found by its ID among the kept top-level builds ([`find`]), and its
/// triangle checked against title memory ([`check`]); then what the layer knows of each
/// instance found.
#[cfg(feature = "diagnostics")]
fn samples(counts: *mut u32, program: usize, hash: u64, n: usize, k: usize, label: &str) -> Vec<String> {
    use larp_shader::emit::sites::{SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES};
    if n as u32 >= SAMPLE_SITES {
        return Vec::new();
    }
    let area = (SAMPLES_AT + n as u32 * SITE_SAMPLES) as usize;
    // SAFETY: the mapping holds COUNT_DWORDS dwords, the site's area among them.
    let dword = |i: usize| unsafe { counts.add(i).read_volatile() };
    let f = |w: u32| f32::from_bits(w);
    let bound = with(&BOUND_TOPS, |m| m.get(&(program, k as u32)).copied());
    let mut lines = Vec::new();
    // The instances found, with the geometry the sample names.
    let mut named: Vec<(Found, u32)> = Vec::new();
    let first = area + 1;
    let seen = dword(area);
    let records = seen.min(SAMPLES_KEPT) as usize;
    if seen > 0 {
        lines.push(format!("    {hash:016x} {label}, committed hit: {seen} lanes, the first {records}:"));
    }
    for r in 0..records {
        let w: Vec<u32> = (0..SAMPLE_DWORDS as usize).map(|i| dword(first + r * SAMPLE_DWORDS as usize + i)).collect();
        lines.push(format!(
            "      origin ({}, {}, {}) direction ({}, {}, {}) t min {} t max {}; query: t {} instance index {} ID {} \
             geometry {} primitive {} {} face",
            f(w[0]),
            f(w[1]),
            f(w[2]),
            f(w[3]),
            f(w[4]),
            f(w[5]),
            f(w[6]),
            f(w[7]),
            f(w[8]),
            w[9],
            w[10],
            w[11],
            w[12],
            if w[13] != 0 { "front" } else { "back" }
        ));
        let (index, id, geometry) = (w[9], w[10], w[11]);
        let Some(found) = find(bound, index, id) else {
            lines.push(format!("        instance index {index} ID {id}: no kept build of a top level has that ID at that index"));
            continue;
        };
        lines.push(format!("        instance index {index} ID {id}: {}; {}", found.at(), check(&found, &w)));
        if !named.iter().any(|(n, g)| n.top == found.top && n.back == found.back && n.index == index && *g == geometry) {
            named.push((found, geometry));
        }
    }
    // (a count of 0 again: the next lanes are kept)
    // SAFETY: as above.
    unsafe { counts.add(area).write_volatile(0) };
    if named.is_empty() {
        return lines;
    }
    lines.push(match bound {
        Some(top) => format!("      top level last bound to this view: {top:#x}"),
        None => "      (no top level bound to this site's view is known)".to_owned(),
    });
    for (found, geometry) in named {
        let d = found.d;
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        let rows: Vec<String> = (0..3)
            .map(|r| format!("({}, {}, {}, {})", f(d[4 * r]), f(d[4 * r + 1]), f(d[4 * r + 2]), f(d[4 * r + 3])))
            .collect();
        lines.push(format!(
            "      instance {} ({}): transform {}; ID {} mask {:#x} contribution {} flags {:#x}; bottom level {bottom:#x}",
            found.index,
            found.at(),
            rows.join(" "),
            d[12] & 0xFF_FFFF,
            d[12] >> 24,
            d[13] & 0xFF_FFFF,
            d[13] >> 24,
        ));
        let Some(m) = with(&MADE, |m| m.get(&bottom).map(|m| (m.how.clone(), m.geometries.clone()))) else {
            lines.push("        bottom level: no host structure is known at that address".to_owned());
            continue;
        };
        let m = Made { how: m.0, geometries: m.1 };
        let g = match m.geometries.get(geometry as usize) {
            Some(g) => format!(
                "geometry {geometry}: vertex format {}{} stride {} vertices {}, index format {}{} indices {}, {}, {}; in \
                 title memory: vertices at {:#x}, indices at {:#x} (format {}{}), transform {}",
                g.vertex_format,
                if g.quantised { " (decoded from the quantised format 16)" } else { "" },
                g.stride,
                g.vertices,
                g.index_format,
                if g.packed { " (decoded from the packed format)" } else { "" },
                g.indices,
                if g.transform { "a Transform3x4" } else { "no transform" },
                if g.opaque { "opaque" } else { "not opaque" },
                g.source.vertices_at,
                g.source.indices_at,
                g.source.index_format,
                if g.source.swap { ", corners 0 and 2 swapped" } else { "" },
                if g.source.transform_at != 0 { format!("at {:#x}", g.source.transform_at) } else { "none".to_owned() },
            ),
            None => format!("geometry {geometry}: not among them"),
        };
        lines.push(format!("        bottom level: {}, {} geometries; {g}", m.how, m.geometries.len()));
    }
    lines
}

/// A sample's instance as a kept top-level build describes it.
#[cfg(feature = "diagnostics")]
struct Found {
    top: u64,
    /// Builds before the top level's last (0: the last).
    back: usize,
    /// Of the top level's kept builds, those with the sample's ID at that index.
    with_id: usize,
    /// Those all describe the instance alike, so which of them the sample saw does not matter.
    alike: bool,
    kept: usize,
    index: u32,
    /// The top level is the one last bound to the sample's view.
    bound: bool,
    /// The instance's description as that build read it.
    d: [u32; 16],
}

#[cfg(feature = "diagnostics")]
impl Found {
    /// Which build it is, for the report.
    fn at(&self) -> String {
        format!(
            "{} of top level {:#x}{} ({} of its {} kept builds have that ID there{})",
            if self.back == 0 { "the last build".to_owned() } else { format!("{} builds before the last", self.back) },
            self.top,
            if self.bound { "" } else { ", not the one last bound to this view" },
            self.with_id,
            self.kept,
            if self.with_id < 2 {
                ""
            } else if self.alike {
                ", all with the same description"
            } else {
                ", not all with the same description"
            },
        )
    }
}

/// The latest kept build with instance ID `id` at instance index `index`: among the builds of
/// the top level last bound to the view (`bound`) first, then among the other top levels'.
#[cfg(feature = "diagnostics")]
fn find(bound: Option<u64>, index: u32, id: u32) -> Option<Found> {
    with(&TOPS, |m| {
        let mut others: Vec<u64> = m.keys().copied().filter(|&t| Some(t) != bound).collect();
        others.sort_unstable();
        bound.into_iter().chain(others).find_map(|top| {
            let builds = m.get(&top)?;
            let at = |b: &Arc<Vec<[u32; 16]>>| b.get(index as usize).filter(|d| d[12] & 0xFF_FFFF == id).copied();
            let (back, d) = builds.iter().enumerate().find_map(|(i, b)| at(b).map(|d| (i, d)))?;
            Some(Found {
                top,
                back,
                with_id: builds.iter().filter(|b| at(*b).is_some()).count(),
                alike: builds.iter().filter_map(at).all(|other| other == d),
                kept: builds.len(),
                index,
                bound: Some(top) == bound,
                d,
            })
        })
    })
}

/// A query hit's triangle (sample record `w`) read from title memory, placed by its geometry's
/// Transform3x4 and by the found instance's transform, and the sample's ray intersected with
/// it on the CPU in double precision, beside the query's t and face. Title memory now is not
/// necessarily what the build read (a structure may have been rebuilt since, or its buffers
/// reused); the bottom level's geometries are those of its last build.
#[cfg(feature = "diagnostics")]
fn check(found: &Found, w: &[u32]) -> String {
    let f = |i: usize| f64::from(f32::from_bits(w[i]));
    let (geometry, primitive) = (w[11], w[12]);
    let bottom = u64::from(found.d[14]) | u64::from(found.d[15]) << 32;
    let source = with(&MADE, |m| m.get(&bottom).map(|m| m.geometries.get(geometry as usize).map(|g| g.source)));
    let source = match source {
        None => return format!("triangle: no host structure is known at the bottom level's address {bottom:#x}"),
        Some(None) => return format!("triangle: geometry {geometry} is not among the bottom level's"),
        Some(Some(s)) => s,
    };
    let (indices, v) = match triangle(&source, primitive) {
        Ok(t) => t,
        Err(e) => return format!("triangle (geometry {geometry} primitive {primitive}): {e}"),
    };
    let instance: [f64; 12] = std::array::from_fn(|i| f64::from(f32::from_bits(found.d[i])));
    let world = v.map(|p| apply(&instance, p));
    let (o, d, t_min, t_max) = ([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7));
    let cpu = match intersect(o, d, world) {
        None => "no intersection".to_owned(),
        Some((t, b1, b2, clockwise)) => {
            // D3D12 decides the face in object space: an instance transform that mirrors does
            // not turn it round; the instance flag TRIANGLE_FRONT_COUNTERCLOCKWISE (0x2) does.
            let front = clockwise ^ (det3(&instance) < 0.0) ^ (found.d[13] >> 24 & 2 != 0);
            format!(
                "t {t:.6}{} (barycentrics {b1:.4}, {b2:.4}) {} face",
                if t < t_min || t > t_max { ", outside t min..t max" } else { "" },
                if front { "front" } else { "back" }
            )
        }
    };
    let p = |p: [f64; 3]| format!("({:.4}, {:.4}, {:.4})", p[0], p[1], p[2]);
    format!(
        "triangle (geometry {geometry} primitive {primitive}, indices {} {} {}; world-space vertices from title memory \
         as it holds them now) {} {} {}; CPU: {cpu}; query: t {} {} face",
        indices[0],
        indices[1],
        indices[2],
        p(world[0]),
        p(world[1]),
        p(world[2]),
        f32::from_bits(w[8]),
        if w[13] != 0 { "front" } else { "back" },
    )
}

/// Reads a `T` of title memory for the report, with no count of a read inside a buffer the
/// card owns: the count is of the layer's reads, and this one is the report's.
#[cfg(feature = "diagnostics")]
fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

/// Triangle `p` of a geometry from title memory: its three indices and its vertices in the
/// bottom level's space (the geometry's Transform3x4 applied), or what failed.
#[cfg(feature = "diagnostics")]
fn triangle(s: &Source, p: u32) -> Result<([u32; 3], [[f64; 3]; 3]), String> {
    let triangles = if s.index_format == 0 { s.vertices / 3 } else { s.indices / 3 };
    if p >= triangles {
        return Err(format!("primitive {p} is past the geometry's {triangles} triangles"));
    }
    let unreadable = |at: u64| format!("indices at {at:#x} not readable");
    let i: [u32; 3] = match s.index_format {
        0 => [3 * p, 3 * p + 1, 3 * p + 2],
        57 => {
            let at = s.indices_at + 6 * u64::from(p);
            peek::<[u16; 3]>(at).ok_or_else(|| unreadable(at))?.map(u32::from)
        }
        42 => {
            let at = s.indices_at + 12 * u64::from(p);
            peek::<[u32; 3]>(at).ok_or_else(|| unreadable(at))?
        }
        53 => packed(s, p)?,
        other => return Err(format!("index format {other} not decoded")),
    };
    if component(s.vertex_format).is_none() {
        return Err(format!("vertex format {} not decoded", s.vertex_format));
    }
    // Format 16: its header, before the vertices ([`POSITIONS`]).
    let header = if s.vertex_format == 16 {
        let at = s.vertices_at.saturating_sub(HEADER);
        Some(peek::<[u32; 8]>(at).ok_or_else(|| format!("the format 16 header at {at:#x} not readable"))?)
    } else {
        None
    };
    let mut v = [[0.0; 3]; 3];
    for (c, &x) in i.iter().enumerate() {
        if x >= s.vertices {
            return Err(format!("indices {i:?}: {x} is past the geometry's {} vertices", s.vertices));
        }
        let at = s.vertices_at + s.stride * u64::from(x);
        let mut b = [0u8; 12];
        if at == 0 || !crate::host::read_title(at as *const u8, &mut b[..vertex_bytes(s.vertex_format) as usize]) {
            return Err(format!("indices {i:?}: vertex {x} at {at:#x} not readable"));
        }
        v[c] = match &header {
            Some(h) => {
                let d = |k: usize| u32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]);
                quantised(h, d(0), d(1))
            }
            None => position(s.vertex_format, &b)
                .ok_or_else(|| format!("vertex format {} not decoded", s.vertex_format))?,
        };
    }
    if s.transform_at != 0 {
        let t = peek::<[f32; 12]>(s.transform_at)
            .ok_or_else(|| format!("the Transform3x4 at {:#x} not readable", s.transform_at))?;
        let m = t.map(f64::from);
        v = v.map(|x| apply(&m, x));
    }
    Ok((i, v))
}

/// Triangle `p` of a packed index buffer (format 53) from title memory, decoded as [`DECODE`]
/// decodes it, with the corner swap.
#[cfg(feature = "diagnostics")]
fn packed(s: &Source, p: u32) -> Result<[u32; 3], String> {
    let ib = s.indices_at;
    let unreadable = |at: u64| format!("packed indices: {at:#x} not readable");
    let [head, words] = peek::<[u32; 2]>(ib).ok_or_else(|| unreadable(ib))?;
    if p >= words {
        return Err(format!(
            "primitive {p} is past the packed buffer's {words} triangle dwords (decoded as 0 0 0, an inactive triangle)"
        ));
    }
    let first = ib + 12 + 16 * u64::from(head & 0x1_FFFF);
    let tri_at = first + 4 * u64::from(p);
    let tri = peek::<u32>(tri_at).ok_or_else(|| unreadable(tri_at))?;
    let record_at = ib + 12 + 16 * u64::from(tri >> 21);
    let record = peek::<[u32; 2]>(record_at).ok_or_else(|| unreadable(record_at))?;
    let base = u64::from((((record[0] >> 14) & 1) << 16) | (record[1] & 0xFFFF));
    let at = first + 4 * u64::from(words);
    let mut c = [tri & 0x7F, (tri >> 7) & 0x7F, (tri >> 14) & 0x7F];
    if s.swap {
        c.swap(0, 2);
    }
    let mut i = [0u32; 3];
    for (k, corner) in c.into_iter().enumerate() {
        let a = at + 2 * (base + u64::from(corner));
        i[k] = u32::from(peek::<u16>(a).ok_or_else(|| unreadable(a))?);
    }
    Ok(i)
}

/// A vertex position of a format [`component`] takes but 16 ([`quantised`]), from its bytes: x,
/// y, z, with D3D12's third component 0 for a two-component format (a fourth is not read).
#[cfg(feature = "diagnostics")]
fn position(format: u32, b: &[u8; 12]) -> Option<[f64; 3]> {
    let u16at = |i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let float = |i: usize| f64::from(f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]));
    let float16 = |i: usize| half(u16at(i));
    let unorm16 = |i: usize| f64::from(u16at(i)) / 65535.0;
    let snorm16 = |i: usize| (f64::from(u16at(i) as i16) / 32767.0).max(-1.0);
    let unorm8 = |i: usize| f64::from(b[i]) / 255.0;
    let snorm8 = |i: usize| (f64::from(b[i] as i8) / 127.0).max(-1.0);
    let (n, c): (usize, &dyn Fn(usize) -> f64) = match format {
        6 => (3, &float),
        10 => (3, &float16),
        34 => (2, &float16),
        13 => (3, &snorm16),
        37 => (2, &snorm16),
        11 => (3, &unorm16),
        35 => (2, &unorm16),
        28 => (3, &unorm8),
        49 => (2, &unorm8),
        31 => (3, &snorm8),
        51 => (2, &snorm8),
        24 => {
            let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            return Some([0, 10, 20].map(|s| f64::from((w >> s) & 0x3FF) / 1023.0));
        }
        _ => return None,
    };
    Some(std::array::from_fn(|i| if i < n { c(i) } else { 0.0 }))
}

/// An IEEE half.
#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1F);
    let mantissa = f64::from(h & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f64.powi(-24),
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + mantissa / 1024.0) * 2f64.powi(e - 15),
    }
}

/// A 3x4 row-major affine transform applied to `p`.
#[cfg(feature = "diagnostics")]
fn apply(m: &[f64; 12], p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3])
}

/// The determinant of a 3x4 transform's 3x3 part.
#[cfg(feature = "diagnostics")]
fn det3(m: &[f64; 12]) -> f64 {
    dot([m[0], m[1], m[2]], cross([m[4], m[5], m[6]], [m[8], m[9], m[10]]))
}

#[cfg(feature = "diagnostics")]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[cfg(feature = "diagnostics")]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(feature = "diagnostics")]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The ray `o + t d` against triangle `v` (Moller-Trumbore): t, the barycentrics of vertices
/// 1 and 2, and whether the corners run clockwise seen along the ray (D3D12's front face, in
/// its left-handed space, before the instance's flags); `None` where the ray's line passes
/// outside the triangle or along its plane.
#[cfg(feature = "diagnostics")]
fn intersect(o: [f64; 3], d: [f64; 3], v: [[f64; 3]; 3]) -> Option<(f64, f64, f64, bool)> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det == 0.0 {
        return None;
    }
    let s = sub(o, v[0]);
    let b1 = dot(s, p) / det;
    let q = cross(s, e1);
    let b2 = dot(d, q) / det;
    if !(0.0..=1.0).contains(&b1) || b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    // det = -d . (e1 x e2): positive when the corners run clockwise seen along d.
    Some((dot(e2, q) / det, b1, b2, det > 0.0))
}

// ---- the report ----

/// The positions' line of the report: the pool, the copies and arrays in
/// it, what was written, and what a replacement that reads positions counted
/// ([`POSITION_COUNTS_AT`], `delta` the counts buffer's dwords since the last report).
#[cfg(feature = "diagnostics")]
fn positions_report(frames: f64, delta: &[u32]) {
    let x: Vec<u64> = POS.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| x[i] as f64 / frames;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let Some((size, used, most, copies, copy_bytes, triangles, arrays, array_bytes, footprints)) = ranges()
        .as_ref()
        .map(|p| {
            let footprints = p.sparse.as_ref().map(|_| POSITION_STEPS.map(|step| p.free.live_chunk_bytes(p.size, step)));
            (p.size, p.used, p.most, p.copies, p.copy_bytes, p.triangles, p.arrays, p.array_bytes, footprints)
        })
    else {
        return;
    };
    let d = |i: u32| delta.get((POSITION_COUNTS_AT + i) as usize).copied().unwrap_or(0);
    // Only the replacements built with their counters (`rt-counts/`) write these dwords; with
    // `LARP_RT_COUNTS` off they stay 0, which would read as "no lane reached the test".
    let read_by_replacements = if crate::shader_replace::rt_counts_wanted() {
        let blocks: Vec<String> = ["site 1", "sites 2 and 5", "site 3", "sites 4 and 6"]
            .iter()
            .enumerate()
            .map(|(b, name)| {
                let b = 3 * b as u32;
                format!(
                    "{name}: lanes {:.0}, with positions {:.0}, normals of length 0 {:.0}",
                    f64::from(d(b)) / frames,
                    f64::from(d(b + 1)) / frames,
                    f64::from(d(b + 2)) / frames
                )
            })
            .collect();
        format!(
            "lanes per frame: {}; at the facing test {:.0}, passing it {:.0}",
            blocks.join("; "),
            f64::from(d(12)) / frames,
            f64::from(d(13)) / frames,
        )
    } else {
        "not counted (the replacements' counters are off; set LARP_RT_COUNTS=1)".to_owned()
    };
    tracing::debug!(
        "  host ray tracing, vertex positions: pool {:.0} MB, {:.1} MB in use, at most {:.1} \
         MB; copies alive {copies} ({:.1} MB, {triangles} triangles), instance arrays alive {arrays} ({:.2} MB); per \
         frame: copies written {:.2} (in their own range again {:.2}) with {:.0} triangles, copies of a copy {:.2}, \
         copies refused (no room) {:.2}, instance arrays written {:.2}, arrays refused (no room: no host top level) \
         {:.2}, arrays made anew at another place for a top level that had one {:.2} (must be 0); instances whose bottom level has a copy {:.1}, whose bottom level has a host structure without one \
         {:.1}; read by replacements, {}",
        mb(size),
        mb(used),
        mb(most),
        mb(copy_bytes),
        mb(array_bytes),
        per(X_WRITTEN),
        per(X_IN_PLACE),
        per(X_TRIANGLES),
        per(X_COPIED),
        per(X_REFUSED),
        per(X_ARRAYS),
        per(X_ARRAYS_REFUSED),
        per(X_ARRAYS_MOVED),
        per(X_WITH),
        per(X_WITHOUT),
        read_by_replacements,
    );
    if let Some([k64, k128, k256, k512, k1024]) = footprints {
        tracing::debug!(
            "  host ray tracing, vertex positions: live logical ranges would hold {:.2} MiB in steps of 64 KiB, \
             {:.2} of 128 KiB, {:.2} of 256 KiB, {:.2} of 512 KiB, {:.2} of 1024 KiB; \
             current step {} KiB (logical reservations only; excludes unused idle backing and heap overhead)",
            mb(k64), mb(k128), mb(k256), mb(k512), mb(k1024), position_chunk() >> 10,
        );
    }
}

/// Counter values at the last report: the sites' cells, instance misses.
#[cfg(feature = "diagnostics")]
static LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The title's failed allocations of structure memory at the last report.
#[cfg(feature = "diagnostics")]
static FAILURES_SEEN: AtomicU64 = AtomicU64::new(0);

/// The report's lines (diagnostics): what the hooks built, refused and bound, and the counts
/// of the sites with a candidate body.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let pc: Vec<Vec<u64>> = P.iter().map(|p| p.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect()).collect();
    let declared = std::mem::take(&mut *DECLARED.lock().unwrap_or_else(|e| e.into_inner()));
    let per = |i: usize| c[i] as f64 / frames;
    let tier = TIER.load(Ordering::Relaxed);
    let Some(ready) = made() else {
        tracing::debug!(
            "  host ray tracing: not running (builder hooked {}, tier {}.{}); prebuilds answered by the console \
             library per frame {:.2}",
            crate::bvh::hooked(),
            tier / 10,
            tier % 10,
            per(C_PREBUILD_CONSOLE),
        );
        return;
    };
    let uploads = std::mem::take(&mut *INSTANCE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner()));
    if uploads.jobs != 0 {
        tracing::debug!(
            "  host ray tracing instance-table uploads: {} jobs, {} eligible, {} reused, {} CPU-copy bytes skipped",
            uploads.jobs, uploads.eligible, uploads.reused, uploads.skipped_bytes,
        );
    }
    let (alive, bytes, tops) = map_read().as_ref().map_or((0, 0, 0), |m| {
        (m.len(), m.values().map(|s| s.size).sum::<u64>(), m.values().filter(|s| s.top).count())
    });
    let refused: Vec<String> = Refusal::ALL
        .iter()
        .enumerate()
        .filter(|(i, _)| c[C_REFUSED + i] > 0)
        .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_REFUSED + i)))
        .collect();
    // SAFETY: the counts buffer's mapping, COUNTS_DWORDS dwords; shaders add to it while it
    // is read (a count may be one behind).
    let now: Vec<u32> = unsafe {
        std::slice::from_raw_parts(ready.counts_data as *const u32, COUNTS_DWORDS as usize).to_vec()
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.len() != now.len() {
        *last = vec![0; now.len()];
    }
    let delta: Vec<u32> = now.iter().zip(last.iter()).map(|(n, l)| n.wrapping_sub(*l)).collect();
    *last = now;
    let misses = delta[larp_shader::emit::sites::RT_COUNTS as usize];
    let leaves: Vec<u64> = LEAVES[0].iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let all: Vec<u64> = LEAVES[1].iter().map(|v| v.load(Ordering::Relaxed)).collect();
    let lp = |k: usize| format!("{:.1} ({})", leaves[k] as f64 / frames, all[k]);
    tracing::debug!(
        "  host ray tracing (tier {}.{}), per frame: builds {:.2}, updates {:.2}, top-level builds \
         {:.2} (the table of the bottom levels made again {:.2} times), rehydrates {:.2}, copies {:.2}, rehydrates in the range of the structure they replace {:.2}, packed index buffers decoded {:.2} (taken from their full build by updates {:.2}), quantised \
         (format 16) geometries decoded {:.2} with {:.0} vertices; updates without a structure (full builds) {:.2}, \
         bottom-level rebuilds reserving layer scratch {:.2}, updates given no compacted size (not compacted again, not asked) {:.2}, \
         copies without a source {:.2}; refused: {}; instances naming no host structure {:.1}; structures alive \
         {alive} ({tops} top levels), {:.1} MB; the layer's scratch at most {:.1} MB a call; frees {:.2} of a structure, {:.2} \
         of other memory; no buffer {:.2}, not one of our lists {:.2}; rehydrated leaves' opaque bit against \
         their geometry's flag, per frame (since the start): structures read {}, leaves {}, opaque {}, differing \
         {} of which leaf opaque and geometry not {} and geometry opaque and leaf not {}, naming no geometry {}; \
         structures not read: unreadable {}, in a buffer the card owns {}",
        tier / 10,
        tier % 10,
        per(C_BUILDS),
        per(C_UPDATES),
        per(C_TOPS),
        TABLES.swap(0, Ordering::Relaxed) as f64 / frames,
        per(C_REHYDRATES),
        per(C_COPIES),
        per(C_IN_PLACE),
        per(C_DECODED),
        per(C_DECODES_KEPT),
        per(C_POSITIONS),
        per(C_POSITION_VERTICES),
        per(C_UPDATE_WITHOUT),
        per(C_REBUILD_SCRATCH),
        per(C_UPDATE_UNSIZED),
        per(C_COPY_WITHOUT),
        if refused.is_empty() { "none".to_owned() } else { refused.join(", ") },
        f64::from(misses) / frames,
        bytes as f64 / (1 << 20) as f64,
        SCRATCH_MOST.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
        per(C_FREED),
        per(C_FREED_OTHER),
        per(C_NO_MEMORY),
        per(C_NO_LIST),
        lp(L_STRUCTURES),
        lp(L_LEAVES),
        lp(L_OPAQUE),
        format!(
            "{:.1} ({})",
            (leaves[L_LEAF_ONLY] + leaves[L_GEOMETRY_ONLY]) as f64 / frames,
            all[L_LEAF_ONLY] + all[L_GEOMETRY_ONLY]
        ),
        lp(L_LEAF_ONLY),
        lp(L_GEOMETRY_ONLY),
        lp(L_NO_GEOMETRY),
        lp(L_UNREADABLE),
        lp(L_TAKEN),
    );
    {
        let (leases, leased, slabs, slab_bytes, own) = slab_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, prebuilt structures (rehydrated, ended with their memory): ranges held {leases} ({:.1} MB) \
             in {slabs} buffers of the layer's ({:.1} MB address ranges; of them {own} of one structure); per frame: buffers made \
             {:.2}, released {:.2}; structures ended with their memory {:.2} (of them in no such buffer {:.2}); \
             rehydrates at an address where a structure stands {:.2}; instances of top-level builds naming a \
             structure ended with its memory {:.2} (must be 0)",
            mb(leased),
            mb(slab_bytes),
            per(C_SLABS_MADE),
            per(C_SLABS_RELEASED),
            per(C_ENDED_WITH_MEMORY),
            per(C_ENDED_UNLEASED),
            per(C_REHYDRATE_OVER),
            per(C_NAMED_ENDED),
        );
    }
    {
        let t: [u64; 3] = std::array::from_fn(|i| TRANSFORM_CHECK[i].swap(0, Ordering::Relaxed));
        let check = format!(
            "checked at the list's submission: the same as at the call {:.1}, changed since the call {:.1} (must be \
             0), not readable {:.1}",
            t[T_SAME] as f64 / frames,
            t[T_CHANGED] as f64 / frames,
            t[T_UNREADABLE] as f64 / frames
        );
        tracing::debug!(
            "  host ray tracing, geometry transforms per frame: {:.1} put in the lists' upload memory as the title's \
             bytes at its build and rehydrate calls ({:.1} KB); {check}",
            per(C_TRANSFORMS),
            per(C_TRANSFORMS) * 48.0 / 1024.0,
        );
    }
    let [host_slots, empty_slots, retired, run, unready, dispatches, none_shown] = heap_counts();
    tracing::debug!(
        "  host ray tracing: structures in view-heap slots (since the start): slots showing a host top level \
         {host_slots}, the empty one {empty_slots}; made while the host side was not ready {unready}; remakes after \
         a build retired {retired}, run {run}; dispatches of programs that pick structures from the heap \
         {dispatches}, with no slot showing one {none_shown}"
    );
    {
        let mut unbuilt = std::mem::take(&mut *UNBUILT.lock().unwrap_or_else(|e| e.into_inner()));
        unbuilt.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let walks = {
            let text: Vec<String> = unbuilt.iter().map(|u| format!("{} {:.2}", u.0, u.1 as f64 / frames)).collect();
            if text.is_empty() { "none".to_owned() } else { text.join(", ") }
        };
        let mb = |i: usize| c[i] as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, the title's calls per frame: builds {:.2}, rehydrates {:.2}, copies {:.2}; \
             compaction copies {:.2} \
             ({:.2} MB compacted to {:.2} MB over these frames), compaction copies made as clones: source without \
             ALLOW_COMPACTION {:.2}, its compacted size not read back yet {:.2}, source kept whole (NVIDIA, Wine) \
             {:.2}; updates of a structure whose update before left another compacted size than its build's {:.2} \
             (taken to be 0); copies of another mode {:.2}; the \
             title's asks for a compacted size {:.2}, given (copied into its readback) {:.2}, not given: structure \
             without ALLOW_COMPACTION {:.2}, no post-build buffer {:.2}, destination with no copy the title reads \
             {:.2}, the rest (no host structure built) {:.2}; asks of another type {:.2}; dispatches of programs \
             that walk the console's structures, which nothing builds: {}",
            per(C_CALL_BUILDS),
            per(C_CALL_REHYDRATES),
            per(C_CALL_COPIES),
            per(C_COMPACTED),
            mb(C_COMPACTED_FROM),
            mb(C_COMPACTED_TO),
            per(C_COMPACT_UNFLAGGED),
            per(C_COMPACT_UNREAD),
            per(C_COMPACT_WHOLE),
            per(C_UPDATE_RESIZED),
            per(C_COPY_OTHER_MODE),
            per(C_POST_ASKED),
            per(C_POST_GIVEN),
            per(C_POST_UNFLAGGED),
            per(C_POST_NO_BUFFER),
            per(C_POST_NO_COPY),
            c[C_POST_ASKED]
                .saturating_sub(c[C_POST_GIVEN] + c[C_POST_UNFLAGGED] + c[C_POST_NO_BUFFER] + c[C_POST_NO_COPY])
                as f64
                / frames,
            per(C_POST_OTHER_TYPE),
            walks,
        );
    }
    {
        let zero: Vec<String> = Refusal::ALL
            .iter()
            .enumerate()
            .filter(|(i, _)| c[C_PREBUILD_ZERO + i] > 0)
            .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_PREBUILD_ZERO + i)))
            .collect();
        tracing::debug!(
            "  host ray tracing, the title's prebuilds per frame: answered with the host's sizes, bottom levels \
             {:.2}, top levels {:.2}; answered 0 (the title allocates and builds nothing): {}; by the console \
             library {:.2}; with a stream description {:.2}",
            per(C_PREBUILD_BOTTOM),
            per(C_PREBUILD_TOP),
            if zero.is_empty() { "none".to_owned() } else { zero.join(", ") },
            per(C_PREBUILD_CONSOLE),
            per(C_PREBUILD_STREAM),
        );
        let sized: Vec<u64> = SIZED.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  host ray tracing, the host's sizes of a structure's inputs (the title's prebuilds and each build's \
             own) per frame: the sizes kept for the same inputs {:.2} (not asked of the device outside this build, \
             which asks every time and compares), asked and kept {:.2}, asked for inputs with no key {:.2}; kept \
             sizes that were not the device's {} (must be 0); the kept ones emptied at their bound {} times; \
             LARP_RT_SIZES_CACHE {}",
            sized[SIZED_KEPT] as f64 / frames,
            sized[SIZED_ASKED] as f64 / frames,
            sized[SIZED_UNKEYED] as f64 / frames,
            sized[SIZED_DIFFERENT],
            sized[SIZED_EMPTIED],
            if sizes_cache_on() { "on" } else { "off (none kept or counted: every ask is the device's)" },
        );
    }
    {
        let (arena, arena_bytes, other, other_bytes) = block_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let failed = crate::bvh::alloc_failures();
        let failed_delta = failed.map(|n| n.saturating_sub(FAILURES_SEEN.swap(n, Ordering::Relaxed)));
        tracing::debug!(
            "  host ray tracing, the title's structure memory (host buffers named by their card address): blocks \
             alive, the arena's {arena} ({:.1} MB), the others' (top levels, cube, quad) {other} ({:.1} MB); per \
             frame: blocks made {:.2}, released {:.2}, made by the title's function for want of a buffer {:.2}; \
             builds and copies refused: the host's size larger than the range the title gave {:.2} (must be 0), at an \
             address in no range the title handed out {:.2}; frees of an address neither a range of the arena nor \
             a block {:.2}; structure buffers kept aside for meeting streamed memory's range {:.2}, met it when it \
             was reserved {} (must be 0); the title's failed allocations {}; builds refused for their scratch in \
             the title's buffer: none named {:.2}, not memory the card owns {:.2}, smaller than the host's need \
             {:.2}, a host address not on 256 bytes {:.2} (all must be 0)",
            mb(arena_bytes),
            mb(other_bytes),
            per(C_BLOCKS_MADE),
            per(C_BLOCKS_RELEASED),
            per(C_BLOCKS_TITLE),
            per(C_LARGER),
            per(C_UNPLACED),
            per(C_FREED_NEITHER),
            per(C_ASIDE),
            MET_AT_OPEN.load(Ordering::Relaxed),
            match (failed, failed_delta) {
                (Some(n), Some(d)) => format!("{:.2} per frame ({n} since the start)", d as f64 / frames),
                _ => "not known for this build".to_owned(),
            },
            per(C_SCRATCH_NONE),
            per(C_SCRATCH_NOT_OWNED),
            per(C_SCRATCH_SHORT),
            per(C_SCRATCH_UNALIGNED),
        );
    }
    for (class, what) in [(Class::Positions, "the positions' pool"), (Class::Structures, "title and prebuilt structure memory")] {
        let n = crate::sparse::counts(class);
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, {what} as reserved buffers mapped where they are used (tiled resources tier {}): \
             reserved buffers alive {} ({:.1} MB reserved, {:.1} MB with memory, {} chunks mapped); per frame: \
             chunks mapped {:.2}, unmapped {:.2}; since the start: spans refused for want of heap memory {} (must \
             be 0), buffers made whole in place of reserved ones {}",
            n.tier,
            n.buffers,
            mb(n.reserved),
            mb(n.held),
            n.mapped,
            n.maps as f64 / frames,
            n.unmaps as f64 / frames,
            n.refused,
            n.whole,
        );
    }
    positions_report(frames, &delta);
    {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        let said = m.1;
        if m.0.len() > said {
            tracing::debug!(
                "  host ray tracing, rehydrated structures whose leaves' opaque bit differs from their geometry's \
                 flag (the first {MISMATCHED_KEPT}):\n{}",
                m.0[said..].join("\n")
            );
            m.1 = m.0.len();
        }
    }
    // Per program: its bindings, then each site's agreement.
    let mut programs = Vec::new();
    let mut examples: Vec<String> = Vec::new();
    for (k, n) in pc.iter().enumerate() {
        let Some(hash) = larp_shader::emit::sites::program_hash(k) else { break };
        let mut sites = Vec::new();
        for s in 0..larp_shader::emit::sites::sites_listed() {
            let Some((h, site, of, entry)) = larp_shader::emit::sites::counter_site(s) else { break };
            if h != hash {
                continue;
            }
            // Numbered from 1, as the design numbers them, with the entry offset.
            let label = format!("site {} of {of} (E {entry:#x})", site + 1);
            let cell = |i: usize| delta.get(4 * s + i).copied().unwrap_or(0);
            // (a site without a candidate body counts nothing)
            if !larp_shader::emit::sites::has_body(s) {
                continue;
            }
            // The structure slot the site's view is bound at (`structure` keys by it).
            let view = larp_shader::emit::sites::view_slot(s as u32).unwrap_or(0) as usize;
            // (lanes traced, candidates, commits, committed hits)
            let lanes = cell(0);
            if lanes == 0 {
                continue;
            }
            let per = |i: usize| f64::from(cell(i)) / f64::from(lanes);
            sites.push(format!(
                "{label} (candidate body): {lanes} lanes traced, {} candidates ({:.2} per lane), {} commits ({:.2} per lane), committed hits {:.2}%",
                cell(1),
                per(1),
                cell(2),
                per(2),
                100.0 * per(3)
            ));
            examples.extend(samples(ready.counts_data as *mut u32, k, hash, s, view, &label));
        }
        if n.iter().all(|&v| v == 0) && sites.is_empty() {
            continue;
        }
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash:016x}: structure views bound to a host top level {:.2}, to the empty one {:.2}, dispatches \
             dropped before the host side was ready {:.2}, bound with its walks {:.2}; sites with a candidate \
             body (lanes over these frames): {}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
            per(P_WALKS_BOUND),
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") }
        ));
    }
    for (hash, n) in &declared {
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash}: (a replacement with declared structure views) structure views bound to a host top level \
             {:.2}, to the empty one {:.2}, dispatches dropped before the host side was ready {:.2}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
        ));
    }
    tracing::debug!(
        "  host ray tracing, query programs per frame: {}",
        if programs.is_empty() { "none".to_owned() } else { programs.join(" | ") }
    );
    if !examples.is_empty() {
        tracing::debug!("  host ray tracing, committed hits' samples (lanes since the last report):\n{}", examples.join("\n"));
    }
}

#[cfg(test)]
mod helper_shader_gpu_tests {
    #[test]
    fn decode_and_positions_shaders_compile() {
        use super::{D3DCompile, DECODE, ID3DBlob, PCSTR, POSITIONS, s};

        for (name, src) in [("DECODE", DECODE), ("POSITIONS", POSITIONS)] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            // SAFETY: static source string and entry/target literals live for the call.
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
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
            assert!(res.is_ok(), "{name} shader failed to compile: {res:?}");
            let blob = code.expect("compiled DXBC blob");
            // SAFETY: valid COM blob returned by D3DCompile.
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }

    #[test]
    fn rt_helper_shaders_dispatch_and_read_back_on_gpu() {
        use super::{
            COPY, COPY_ROOT, DECODE, DECODE_ROOT, INSTANCES, INSTANCES_ROOT, POSITIONS,
            POSITIONS_ROOT, TRIANGLES, TRIANGLES_ROOT, Pass, pass,
        };
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        // Avoid host() here: it rejects lavapipe for missing mesh-shader features,
        // while these compute-only helper kernels need only a D3D12 device.
        let mut created: Option<ID3D12Device> = None;
        let device_result = unsafe {
            D3D12CreateDevice(
                None,
                windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
                &mut created,
            )
        };
        if let Err(error) = device_result {
            if std::env::var_os("REQUIRE_RT_HELPER_GPU_TEST").is_some() {
                panic!("required D3D12 helper-test device unavailable: {error:?}");
            }
            eprintln!("skipped: no D3D12 device for helper shaders: {error:?}");
            return;
        }
        let device = created.expect("D3D12CreateDevice returned no device");

        let decode = pass(&device, "test decode", DECODE, &DECODE_ROOT)
            .expect("DECODE PSO");
        let positions = pass(&device, "test positions", POSITIONS, &POSITIONS_ROOT)
            .expect("POSITIONS PSO");
        let instances = pass(&device, "test instances", INSTANCES, &INSTANCES_ROOT)
            .expect("INSTANCES PSO");
        let triangles = pass(&device, "test triangles", TRIANGLES, &TRIANGLES_ROOT)
            .expect("TRIANGLES PSO");
        let copy = pass(&device, "test copy", COPY, &COPY_ROOT).expect("COPY PSO");

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        // SAFETY: standalone D3D12 objects created on the test device.
        let (queue, alloc, list, fence): (
            ID3D12CommandQueue,
            ID3D12CommandAllocator,
            ID3D12GraphicsCommandList,
            ID3D12Fence,
        ) = unsafe {
            let q = device.CreateCommandQueue(&queue_desc).unwrap();
            let a = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let l: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)
                .unwrap();
            l.Close().unwrap();
            let f = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            (q, a, l, f)
        };

        let make_buf = |heap_type: D3D12_HEAP_TYPE,
                        size: u64,
                        flags: D3D12_RESOURCE_FLAGS,
                        state: D3D12_RESOURCE_STATES|
         -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: valid buffer creation parameters.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                    .unwrap();
            }
            out.unwrap()
        };

        let mut fence_val = 0u64;
        let mut run_pass = |p: &Pass, input: &[u8], constants: &[u32], out_len: usize| -> Vec<u8> {
            let in_size = input.len().max(256) as u64;
            let out_size = out_len.max(256) as u64;
            let upload = make_buf(
                D3D12_HEAP_TYPE_UPLOAD,
                in_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let poison = make_buf(
                D3D12_HEAP_TYPE_UPLOAD,
                out_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let output = make_buf(
                D3D12_HEAP_TYPE_DEFAULT,
                out_size,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let readback = make_buf(
                D3D12_HEAP_TYPE_READBACK,
                out_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // SAFETY: mapped CPU pointers match buffer sizes; command list submitted and awaited before readback.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).unwrap();
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, in_size as usize);
                std::ptr::copy_nonoverlapping(input.as_ptr(), ptr.cast::<u8>(), input.len());
                upload.Unmap(0, None);

                let mut pptr = std::ptr::null_mut();
                poison.Map(0, None, Some(&mut pptr)).unwrap();
                std::ptr::write_bytes(pptr.cast::<u8>(), 0xEE, out_size as usize);
                poison.Unmap(0, None);

                alloc.Reset().unwrap();
                list.Reset(&alloc, Some(&p.pso)).unwrap();
                list.CopyBufferRegion(&output, 0, &poison, 0, out_size);
                list.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetComputeRootSignature(&p.root);
                list.SetComputeRoot32BitConstants(
                    0,
                    constants.len() as u32,
                    constants.as_ptr().cast(),
                    0,
                );
                list.SetComputeRootShaderResourceView(1, upload.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&readback, 0, &output, 0, out_size);
                list.Close().unwrap();

                let cmd: ID3D12CommandList = windows::core::Interface::cast(&list).unwrap();
                queue.ExecuteCommandLists(&[Some(cmd)]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).unwrap();
                while fence.GetCompletedValue() < fence_val {
                    std::thread::yield_now();
                }

                let mut rptr = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut rptr)).unwrap();
                let mut res = vec![0u8; out_len];
                std::ptr::copy_nonoverlapping(rptr.cast::<u8>(), res.as_mut_ptr(), out_len);
                readback.Unmap(0, None);
                res
            }
        };

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        // A separate command stream keeps the single-buffer and multi-buffer helpers isolated.
        let (multi_queue, multi_alloc, multi_list, multi_fence): (
            ID3D12CommandQueue,
            ID3D12CommandAllocator,
            ID3D12GraphicsCommandList,
            ID3D12Fence,
        ) = unsafe {
            let q = device.CreateCommandQueue(&queue_desc).unwrap();
            let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
            l.Close().unwrap();
            let f = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            (q, a, l, f)
        };
        let mut multi_fence_val = 0u64;
        let mut run_multi_pass = |p: &Pass,
                                  inputs: &[&[u8]],
                                  constants: &[u32],
                                  output_initials: &[&[u8]],
                                  groups: u32|
         -> Vec<Vec<u8>> {
            let input_sizes: Vec<u64> = inputs
                .iter()
                .map(|bytes| bytes.len().max(256) as u64)
                .collect();
            let output_sizes: Vec<u64> = output_initials
                .iter()
                .map(|bytes| bytes.len().max(256) as u64)
                .collect();
            let uploads: Vec<ID3D12Resource> = inputs
                .iter()
                .zip(&input_sizes)
                .map(|(bytes, &size)| {
                    let upload = make_buf(
                        D3D12_HEAP_TYPE_UPLOAD,
                        size,
                        D3D12_RESOURCE_FLAG_NONE,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    );
                    // SAFETY: mapped upload memory covers the committed buffer.
                    unsafe {
                        let mut ptr = std::ptr::null_mut();
                        upload.Map(0, None, Some(&mut ptr)).unwrap();
                        std::ptr::write_bytes(ptr.cast::<u8>(), 0, size as usize);
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
                        upload.Unmap(0, None);
                    }
                    upload
                })
                .collect();
            let seeds: Vec<ID3D12Resource> = output_initials
                .iter()
                .zip(&output_sizes)
                .map(|(bytes, &size)| {
                    let seed = make_buf(
                        D3D12_HEAP_TYPE_UPLOAD,
                        size,
                        D3D12_RESOURCE_FLAG_NONE,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    );
                    // SAFETY: mapped upload memory covers the committed buffer.
                    unsafe {
                        let mut ptr = std::ptr::null_mut();
                        seed.Map(0, None, Some(&mut ptr)).unwrap();
                        std::ptr::write_bytes(ptr.cast::<u8>(), 0xEE, size as usize);
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
                        seed.Unmap(0, None);
                    }
                    seed
                })
                .collect();
            let outputs: Vec<ID3D12Resource> = output_sizes
                .iter()
                .map(|&size| {
                    make_buf(
                        D3D12_HEAP_TYPE_DEFAULT,
                        size,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )
                })
                .collect();
            let readbacks: Vec<ID3D12Resource> = output_sizes
                .iter()
                .map(|&size| {
                    make_buf(
                        D3D12_HEAP_TYPE_READBACK,
                        size,
                        D3D12_RESOURCE_FLAG_NONE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )
                })
                .collect();

            // SAFETY: buffers remain alive through submission; each readback is mapped only after the fence.
            unsafe {
                multi_alloc.Reset().unwrap();
                multi_list.Reset(&multi_alloc, Some(&p.pso)).unwrap();
                for ((output, seed), &size) in outputs.iter().zip(&seeds).zip(&output_sizes) {
                    multi_list.CopyBufferRegion(output, 0, seed, 0, size);
                }
                let to_uav: Vec<_> = outputs
                    .iter()
                    .map(|output| {
                        crate::host::transition(
                            output,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )
                    })
                    .collect();
                multi_list.ResourceBarrier(&to_uav);
                multi_list.SetComputeRootSignature(&p.root);
                multi_list.SetComputeRoot32BitConstants(
                    0,
                    constants.len() as u32,
                    constants.as_ptr().cast(),
                    0,
                );
                for (i, upload) in uploads.iter().enumerate() {
                    multi_list.SetComputeRootShaderResourceView(
                        1 + i as u32,
                        upload.GetGPUVirtualAddress(),
                    );
                }
                for (i, output) in outputs.iter().enumerate() {
                    multi_list.SetComputeRootUnorderedAccessView(
                        1 + inputs.len() as u32 + i as u32,
                        output.GetGPUVirtualAddress(),
                    );
                }
                multi_list.Dispatch(groups, 1, 1);
                let to_copy: Vec<_> = outputs
                    .iter()
                    .map(|output| {
                        crate::host::transition(
                            output,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )
                    })
                    .collect();
                multi_list.ResourceBarrier(&to_copy);
                for ((output, readback), &size) in outputs
                    .iter()
                    .zip(&readbacks)
                    .zip(&output_sizes)
                {
                    multi_list.CopyBufferRegion(readback, 0, output, 0, size);
                }
                multi_list.Close().unwrap();
                let cmd: ID3D12CommandList = windows::core::Interface::cast(&multi_list).unwrap();
                multi_queue.ExecuteCommandLists(&[Some(cmd)]);
                multi_fence_val += 1;
                multi_queue.Signal(&multi_fence, multi_fence_val).unwrap();
                while multi_fence.GetCompletedValue() < multi_fence_val {
                    std::thread::yield_now();
                }

                readbacks
                    .iter()
                    .zip(output_initials)
                    .map(|(readback, initial)| {
                        let mut ptr = std::ptr::null_mut();
                        readback.Map(0, None, Some(&mut ptr)).unwrap();
                        let mut bytes = vec![0u8; initial.len()];
                        std::ptr::copy_nonoverlapping(
                            ptr.cast::<u8>(),
                            bytes.as_mut_ptr(),
                            bytes.len(),
                        );
                        readback.Unmap(0, None);
                        bytes
                    })
                    .collect()
            }
        };

        let run_decode = |run: &mut dyn FnMut(&Pass, &[u8], &[u32], usize) -> Vec<u8>,
                          ib: &[u8],
                          ib_bytes: u32,
                          bias: u32,
                          triangles: u32,
                          swap: bool,
                          vertex_count: u32|
         -> Vec<u16> {
            let bytes = run(
                &decode,
                ib,
                &[triangles, u32::from(swap), bias, vertex_count, ib_bytes],
                12,
            );
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect()
        };

        let pack_tri = |block: u32, c0: u32, c1: u32, c2: u32| -> u32 {
            (block << 21) | (c2 << 14) | (c1 << 7) | c0
        };
        let build_meshlet = |bias: usize,
                             blocks: u32,
                             words: u32,
                             base: u32,
                             tris: &[u32],
                             indices: &[u16]|
         -> (Vec<u8>, u32) {
            let mut buf = vec![0u8; bias];
            buf.extend_from_slice(&blocks.to_le_bytes());
            buf.extend_from_slice(&words.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            // 16-byte block record: dword0 bit14 = base>>16, dword1 low16 = base & 0xFFFF.
            let r0 = ((base >> 16) & 1) << 14;
            let r1 = base & 0xFFFF;
            buf.extend_from_slice(&r0.to_le_bytes());
            buf.extend_from_slice(&r1.to_le_bytes());
            buf.extend_from_slice(&0u64.to_le_bytes());
            for &t in tris {
                buf.extend_from_slice(&t.to_le_bytes());
            }
            for &idx in indices {
                buf.extend_from_slice(&idx.to_le_bytes());
            }
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            let ib_bytes = (buf.len() - bias) as u32;
            // Append non-zero sentinel indices past ib_bytes so an unchecked OOB read
            // would decode non-zero values rather than zeros.
            for sentinel in 1u16..=64 {
                buf.extend_from_slice(&sentinel.to_le_bytes());
            }
            (buf, ib_bytes)
        };

        // 1. Valid 2-triangle decode with bias=4, both unswapped and swapped.
        let tris = [pack_tri(0, 0, 1, 2), pack_tri(0, 1, 2, 3)];
        let (valid_buf, valid_len) = build_meshlet(4, 1, 2, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 50),
            vec![10, 20, 30, 20, 30, 40]
        );
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, true, 50),
            vec![30, 20, 10, 40, 30, 20]
        );

        // 2. Hostile header: blocks exceeds ib_bytes.
        let (hostile_blocks, hb_len) = build_meshlet(0, 1000, 2, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_blocks, hb_len, 0, 2, false, 50),
            vec![0; 6]
        );

        // 3. Hostile header: words = u32::MAX (overflows 4 * words without subtraction check).
        let (hostile_overflow, ho_len) =
            build_meshlet(0, 1, u32::MAX, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_overflow, ho_len, 0, 2, false, 50),
            vec![0; 6]
        );

        // 4. Hostile header: words fits u32 multiply but exceeds ib_bytes.
        let (hostile_words, hw_len) = build_meshlet(0, 1, 64, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_words, hw_len, 0, 2, false, 50),
            vec![0; 6]
        );

        // 5. Hostile block base pointing past ib_bytes into trailing sentinel indices.
        let (hostile_base, base_len) = build_meshlet(0, 1, 2, 16, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_base, base_len, 0, 2, false, 50),
            vec![0; 6]
        );

        // 6. Hostile triangle referencing block id >= blocks.
        let bad_id_tris = [pack_tri(1, 0, 1, 2), pack_tri(0, 1, 2, 3)];
        let (bad_id_buf, bad_id_len) = build_meshlet(0, 1, 2, 0, &bad_id_tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &bad_id_buf, bad_id_len, 0, 2, false, 50),
            vec![0, 0, 0, 20, 30, 40]
        );

        // 7. VertexCount guard: index 40 >= 35 turns tri 1 degenerate; vertex_count == 0 turns all degenerate.
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 35),
            vec![10, 20, 30, 0, 0, 0]
        );
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 0),
            vec![0; 6]
        );

        // 8. Truncated header (ib_bytes < 12).
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, 8, 4, 2, false, 50),
            vec![0; 6]
        );

        // 9. POSITIONS sanitization: finite passes through; NaN, Inf, and |coord| > 1e10 map to quiet
        // NaN, or to 0 where the structure takes updates.
        let build_pos = |offset: [f32; 3], scale: [f32; 3]| -> Vec<u8> {
            let mut b = Vec::with_capacity(40);
            for f in offset {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&2u32.to_le_bytes()); // mode 2: identity xyz
            for f in scale {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&0u32.to_le_bytes());
            // Vertex 0: q = (1, 1, 1) -> d0 = (1<<8) | 1, d1 = 1<<16.
            b.extend_from_slice(&((1u32 << 8) | 1u32).to_le_bytes());
            b.extend_from_slice(&(1u32 << 16).to_le_bytes());
            b
        };
        let to_u32s = |bytes: Vec<u8>| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        };
        for zeros in [0, 1] {
            let ok_pos = to_u32s(run_pass(
                &positions,
                &build_pos([1.0, 2.0, 3.0], [0.5, 0.5, 0.5]),
                &[1, 8, 0, zeros],
                12,
            ));
            assert_eq!(
                ok_pos,
                vec![1.5f32.to_bits(), 2.5f32.to_bits(), 3.5f32.to_bits()],
                "zeros {zeros}"
            );
        }
        for bad_offset in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, -2.0e10],
        ] {
            for (zeros, expected) in [(0, 0x7FC0_0000), (1, 0)] {
                let out = to_u32s(run_pass(
                    &positions,
                    &build_pos(bad_offset, [1.0, 1.0, 1.0]),
                    &[1, 8, 0, zeros],
                    12,
                ));
                assert_eq!(out, vec![expected; 3], "failed to sanitize {bad_offset:?}, zeros {zeros}");
            }
        }

        // Exercise the remaining structured-buffer helpers on the same D3D12 path.
        let words_bytes = |words: &[u32]| -> Vec<u8> {
            words.iter().flat_map(|word| word.to_le_bytes()).collect()
        };

        // TRIANGLES reads vertex, index, and transform streams through t0-t2.
        let tri_vertices = words_bytes(&[
            0.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
            1.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
            0.0f32.to_bits(), 1.0f32.to_bits(), 0.0f32.to_bits(),
        ]);
        let tri_indices = [0u16, 1, 2, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let tri_transform = words_bytes(&[
            1.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
            0.0f32.to_bits(), 1.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
            0.0f32.to_bits(), 0.0f32.to_bits(), 1.0f32.to_bits(), 0.0f32.to_bits(),
        ]);
        let tri_initial = vec![0xEE; 12 * 4];
        let tri_result = run_multi_pass(
            &triangles,
            &[&tri_vertices, &tri_indices, &tri_transform],
            &[1, 0, 0, 1, 6, 12, 3, 0, 2, 0, 1, 0, 1, 0, 0, 0],
            &[&tri_initial],
            1,
        );
        let tri_words = to_u32s(tri_result.into_iter().next().unwrap());
        assert_eq!(&tri_words[..3], &[1, 0, 1]);
        assert_eq!(
            &tri_words[3..12],
            &[
                0.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
                1.0f32.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits(),
                0.0f32.to_bits(), 1.0f32.to_bits(), 0.0f32.to_bits(),
            ],
            "TRIANGLES must read structured vertex/index/transform buffers and write transformed vertices",
        );

        // INSTANCES resolves one BLAS title address and counts a missing one.
        let first_instance = [
            0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444,
            0x5555_5555, 0x6666_6666, 0x7777_7777, 0x8888_8888,
            0x9999_9999, 0xAAAA_AAAA, 0xBBBB_BBBB, 0xCCCC_CCCC,
            0xAB12_3456, 0xF123_4567, 0x5566_7788, 0x1122_3344,
        ];
        let second_instance = [
            0x0101_0101, 0x0202_0202, 0x0303_0303, 0x0404_0404,
            0x0505_0505, 0x0606_0606, 0x0707_0707, 0x0808_0808,
            0x0909_0909, 0x0A0A_0A0A, 0x0B0B_0B0B, 0x0C0C_0C0C,
            0xCD65_4321, 0xA765_4321, 0xEEFF_0011, 0xAABB_CCDD,
        ];
        let mut instance_words = first_instance.to_vec();
        instance_words.extend_from_slice(&second_instance);
        let instance_src = words_bytes(&instance_words);
        let instance_table = words_bytes(&[
            0x5566_7788,
            0x1122_3344,
            0x4433_2211,
            0x8877_6655,
        ]);
        let instance_copies = words_bytes(&[0x1234]);
        let instance_out_initial = vec![0xEE; 32 * 4];
        let misses_initial = 0u32.to_le_bytes();
        let array_initial = vec![0xEE; 2 * 4];
        let instance_result = run_multi_pass(
            &instances,
            &[&instance_src, &instance_table, &instance_copies],
            &[2, 1, 0, 0],
            &[&instance_out_initial, &misses_initial, &array_initial],
            1,
        );
        let instance_out = to_u32s(instance_result[0].clone());
        let mut expected_first = first_instance;
        expected_first[13] &= 0x0FFF_FFFF;
        expected_first[14] = 0x4433_2211;
        expected_first[15] = 0x8877_6655;
        let mut expected_second = second_instance;
        expected_second[12] &= 0x00FF_FFFF;
        expected_second[13] &= 0x0FFF_FFFF;
        expected_second[14] = 0;
        expected_second[15] = 0;
        let mut expected_instances = expected_first.to_vec();
        expected_instances.extend_from_slice(&expected_second);
        assert_eq!(instance_out, expected_instances);
        assert_eq!(to_u32s(instance_result[1].clone()), vec![1]);
        assert_eq!(to_u32s(instance_result[2].clone()), vec![0x1234, u32::MAX]);

        // COPY reads and writes the same structured UAV without overlapping its ranges.
        let pool_initial = words_bytes(&[
            1,
            2,
            3,
            4,
            0xDEAD_BEEF,
            0xFEED_CAFE,
            0x1234_5678,
            0x8765_4321,
        ]);
        let copy_result = run_multi_pass(&copy, &[], &[0, 16, 1, 1], &[&pool_initial], 1);
        assert_eq!(
            to_u32s(copy_result.into_iter().next().unwrap()),
            vec![1, 2, 3, 4, 1, 2, 3, 4],
        );
    }
}

#[cfg(test)]
mod live_pages_tests {
    use super::*;

    /// The table joined from pages made again only where something changed is
    /// the table of the whole map, as structures come, go and turn from top
    /// level to bottom level, and pages fill and empty.
    #[test]
    fn pages_remade_where_changed_join_to_the_whole_table() {
        // Title address -> whether it is a top level.
        let mut m: BTreeMap<u64, bool> = BTreeMap::new();
        let make = |r: std::collections::btree_map::Range<'_, u64, bool>| {
            let page: Vec<u64> = r.filter(|(_, top)| !**top).map(|(&at, _)| at).collect();
            (!page.is_empty()).then_some(page)
        };
        let mut pages = BTreeMap::new();
        let mut changed = BTreeSet::new();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for step in 0..4000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let page = seed % 16;
            // Often the first or last address of a page.
            let at = page * LIVE_PAGE + [0, LIVE_PAGE - 256, (seed >> 8) % LIVE_PAGE & !0xFF][(seed >> 40) as usize % 3];
            let was_bottom = if seed >> 32 & 1 == 0 {
                m.remove(&at) == Some(false)
            } else {
                let top = seed >> 33 & 3 == 0;
                m.insert(at, top) == Some(false) || !top
            };
            if was_bottom {
                changed.insert(at / LIVE_PAGE);
            }
            if step % 7 == 0 {
                remake_pages(&mut pages, &m, std::mem::take(&mut changed), make);
                let whole: Vec<u64> = m.iter().filter(|(_, top)| !**top).map(|(&at, _)| at).collect();
                assert_eq!(pages.values().flatten().copied().collect::<Vec<_>>(), whole, "step {step}");
                assert!(pages.values().all(|p| !p.is_empty()));
            }
        }
    }

    /// Only the page that changed is read again.
    #[test]
    fn an_unchanged_page_is_kept() {
        let m: BTreeMap<u64, u32> = [(0, 1), (LIVE_PAGE, 2), (3 * LIVE_PAGE, 3)].into();
        let read = std::cell::RefCell::new(Vec::new());
        let make = |r: std::collections::btree_map::Range<'_, u64, u32>| {
            let page: Vec<u32> = r.map(|(_, &v)| v).collect();
            read.borrow_mut().extend(page.iter().copied());
            (!page.is_empty()).then_some(page)
        };
        let mut pages = BTreeMap::new();
        remake_pages(&mut pages, &m, [0, 1, 3].into(), make);
        assert_eq!(read.take(), [1, 2, 3]);
        remake_pages(&mut pages, &m, [1, 2].into(), make);
        assert_eq!(read.take(), [2]);
        assert_eq!(pages.into_values().flatten().collect::<Vec<_>>(), [1, 2, 3]);
    }
}

#[cfg(test)]
mod live_parts_tests {
    use super::live_parts;

    #[test]
    fn live_parts_keeps_entry_arrays_aligned_and_filters_optional_holds() {
        let buffers = [1u8, 2, 3, 4];
        let leases = [10u8];
        let spans = [20u8];
        let ranges = [30u8, 40];
        let items = [
            (
                true,
                0x01,
                0x101,
                99,
                &buffers[0],
                Some(&leases[0]),
                Some(&spans[0]),
                Some(&ranges[0]),
            ),
            (false, 0x10, 0x110, 1, &buffers[1], None, None, None),
            (
                false,
                0x20,
                0x220,
                2,
                &buffers[2],
                Some(&leases[0]),
                None,
                Some(&ranges[0]),
            ),
            (
                false,
                0x30,
                0x330,
                3,
                &buffers[3],
                None,
                Some(&spans[0]),
                Some(&ranges[1]),
            ),
        ];
        let (table, offsets, buffers, leases, spans, ranges) = live_parts(items, 3, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220, 0x30, 0x330]);
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(buffers, [2, 3, 4]);
        assert_eq!(leases, [10]);
        assert_eq!(spans, [20]);
        assert_eq!(ranges, [30, 40]);
    }

    /// What four compilers said of our passes and of two broken shaders.
    #[test]
    fn compiler_hint_blames_the_compiler_and_not_our_source() {
        use super::compiler_hint;

        let compiler = [
            // Microsoft's 2013 d3dcompiler_47, every shader.
            Some("error X3506: unrecognized compiler target 'cs_5_1'"),
            // Proton Experimental 11's builtin, COPY (INSTANCES has its own test below).
            Some(
                "<anonymous>:7:41: E5005: Method 'Load4' is not defined on type 'RWByteAddressBuffer'.",
            ),
            // Ubuntu Wine 9.0's builtin, every shader: E_NOTIMPL and no error blob.
            None,
            Some(""),
        ];
        let source = [
            // SDK 10.0.28000's d3dcompiler_47.
            "(2,88): error X3000: syntax error: unexpected token '}'",
            "(2,74-87): error X3004: undeclared identifier 'undefined_name'",
            // Proton Experimental 11's builtin.
            "<anonymous>:2:110: E5000: syntax error, unexpected '}', expecting ';'",
            "<anonymous>:2:91: E5005: Identifier \"undefined_name\" is not declared.",
        ];
        for errors in compiler {
            assert!(compiler_hint(errors), "{errors:?}");
        }
        for errors in source {
            assert!(!compiler_hint(Some(errors)), "{errors}");
        }
    }

    /// INSTANCES fails on `misses.InterlockedAdd` under a Wine builtin, in the same words from
    /// Proton Experimental 11, GE-Proton11-11 and GE-Proton9-25. Only the `is not defined on
    /// type` match catches it. The SDK compiler, given a real misuse (`misses` declared
    /// read-only), must not get the hint: the method's name alone does not blame the compiler.
    #[test]
    fn compiler_hint_blames_the_compiler_for_a_missing_interlocked_add() {
        use super::compiler_hint;

        assert!(compiler_hint(Some(
            "<anonymous>:42:10: E5005: Method 'InterlockedAdd' is not defined on type 'RWByteAddressBuffer'."
        )));
        assert!(!compiler_hint(Some(
            "(42,13-45): error X3088: ByteAddressBuffer<uint> object does not have method 'InterlockedAdd'"
        )));
    }

    #[test]
    fn live_parts_holds_shared_slab_once_without_dropping_ranges() {
        let slab = 7u8;
        let ranges = [10u8, 20];
        let items = [
            (false, 0x10, 0x110, 1, &slab, None::<&u8>, None::<&u8>, Some(&ranges[0])),
            (false, 0x20, 0x220, 2, &slab, None, None, Some(&ranges[1])),
        ];
        let (table, offsets, buffers, _, _, ranges) = live_parts(items, 2, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220]);
        assert_eq!(offsets, [1, 2]);
        assert_eq!(buffers, [7]);
        assert_eq!(ranges, [10, 20]);
    }

    fn compile_cs_5_1(name: &str, source: &str) {
        use super::{D3DCompile, ID3DBlob, PCSTR, s};

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source string and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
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
        if let Err(e) = res {
            let msg = errors
                .map(|b| unsafe {
                    let s = std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize());
                    String::from_utf8_lossy(s).into_owned()
                })
                .unwrap_or_default();
            panic!("{name} shader failed to compile ({e}): {msg}");
        }
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0, "{name} produced empty bytecode");
    }

    #[test]
    fn triangles_shader_hoists_transform_loads_and_compiles() {
        use super::TRIANGLES;

        let loop_pos = TRIANGLES.find("for (uint t = id.x;").expect("triangle loop present");
        let (before_loop, in_loop) = TRIANGLES.split_at(loop_pos);
        assert!(before_loop.contains("if (transform != 0u && id.x < triangles)"));
        assert_eq!(before_loop.matches("tf[tw").count(), 12);
        assert_eq!(in_loop.matches("tf[tw").count(), 0);

        compile_cs_5_1("rt::TRIANGLES", TRIANGLES);
    }

    #[test]
    fn copy_shader_uses_structured_uav_and_compiles() {
        use super::COPY;

        assert!(COPY.contains("RWStructuredBuffer<uint>"));
        assert!(!COPY.contains("RWByteAddressBuffer"));
        assert!(!COPY.contains(".Load4("));

        compile_cs_5_1("rt::COPY", COPY);
    }

    #[test]
    fn all_rt_helper_shaders_use_structured_buffers_and_compile() {
        use super::{COPY, DECODE, INSTANCES, POSITIONS, TRIANGLES};

        for (name, src) in [
            ("rt::DECODE", DECODE),
            ("rt::POSITIONS", POSITIONS),
            ("rt::INSTANCES", INSTANCES),
            ("rt::TRIANGLES", TRIANGLES),
            ("rt::COPY", COPY),
        ] {
            assert!(!src.contains("ByteAddressBuffer"), "{name} must not use ByteAddressBuffer");
            assert!(!src.contains("RWByteAddressBuffer"), "{name} must not use RWByteAddressBuffer");
            compile_cs_5_1(name, src);
        }
    }

    #[test]
    fn updates_of_compacted_structures_write_no_compacted_size() {
        use super::{ALLOW_COMPACTION, ALLOW_UPDATE, takes_size};
        let flags = ALLOW_UPDATE | ALLOW_COMPACTION;
        // A full build, and an update of a structure that may still be compacted: sized.
        assert!(takes_size(flags, None, false));
        assert!(takes_size(flags | 0x20, Some(true), false));
        // An update of a compacted structure: no size, unless the title asks for one.
        assert!(!takes_size(flags | 0x20, Some(false), false));
        assert!(takes_size(flags | 0x20, Some(false), true));
        // Never without ALLOW_COMPACTION.
        assert!(!takes_size(ALLOW_UPDATE, None, true));
    }

    #[test]
    fn kept_indices_serve_only_the_same_decodes() {
        use super::same_decodes;
        let kept = [(0usize, 0x1000u64, 64u32, false), (2, 0x1100, 9, true)];
        let decodes = [(0usize, (0xa000u64, 12u64), 64u32, false, 384u32), (2, (0xb000, 12), 9, true, 384)];
        // The source's address may change between build and update: the same decodes.
        let moved = [(0usize, (0xc000u64, 4u64), 64u32, false, 384u32), (2, (0xd000, 4), 9, true, 384)];
        assert!(same_decodes(&kept, &decodes));
        assert!(same_decodes(&kept, &moved));
        // Another geometry, triangle count, corner swap or number of decodes: not these indices.
        assert!(!same_decodes(&kept, &[(1, (0xa000, 12), 64, false, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &[(0, (0xa000, 12), 63, false, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &[(0, (0xa000, 12), 64, true, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &decodes[..1]));
    }

    #[test]
    fn instance_barrier_once_for_distinct_arrays_and_again_on_reuse() {
        let arrays = [100, 200, 300, 400, 500, 300];
        let waits: Vec<_> = arrays.iter().enumerate().filter_map(|(i, &at)| {
            super::instance_barrier(arrays[..i].iter().copied(), at).then_some(i)
        }).collect();
        assert_eq!(waits, [0, 5]);
    }

    #[test]
    fn distinct_instance_arrays_wait_at_the_scan_limit() {
        let limit = crate::barriers::MAX_RT_RANGES;
        let arrays: Vec<_> = (0..=limit as u64).collect();
        let waits: Vec<_> = arrays.iter().enumerate().filter_map(|(i, &at)| {
            super::instance_barrier(arrays[..i].iter().copied(), at).then_some(i)
        }).collect();
        assert_eq!(waits, [0, limit]);
        assert!(super::instance_barrier(arrays.iter().copied(), arrays[limit]));
        assert!(!super::instance_barrier(arrays.iter().copied(), arrays[0]));
    }

    #[test]
    fn disjoint_builds_reset_both_range_sets_at_the_scan_limit() {
        use super::{RtBarrierMode, batch_needs_barrier};
        let mut scratch = Vec::new();
        let mut dest = Vec::new();
        let builds = crate::barriers::MAX_RT_RANGES as u64 / 2;
        for i in 0..=builds {
            let at = 2 * i;
            let wait = batch_needs_barrier(
                RtBarrierMode::Deferred,
                &mut scratch,
                &mut dest,
                (at, at + 1),
                (at + 1, at + 2),
            );
            assert_eq!(wait, i == builds, "build {i}");
        }
        assert_eq!(scratch.len(), 1);
        assert_eq!(dest.len(), 1);
    }

    #[test]
    fn batch_needs_barrier_on_scratch_or_dest_overlap() {
        use super::{RtBarrierMode, batch_needs_barrier};

        let mut scratch = Vec::new();
        let mut dest = Vec::new();

        // Disjoint scratch and destination ranges emit zero barriers.
        assert!(!batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut scratch,
            &mut dest,
            (0x1000, 0x2000),
            (0x10000, 0x11000),
        ));
        assert!(!batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut scratch,
            &mut dest,
            (0x2000, 0x3000),
            (0x11000, 0x12000),
        ));
        assert_eq!(scratch.len(), 2);
        assert_eq!(dest.len(), 2);

        // Overlapping title-supplied scratch range triggers a barrier and resets active sets.
        assert!(batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut scratch,
            &mut dest,
            (0x1800, 0x2800),
            (0x12000, 0x13000),
        ));
        assert_eq!(scratch, vec![(0x1800, 0x2800)]);
        assert_eq!(dest, vec![(0x12000, 0x13000)]);

        // Previous ranges before the barrier no longer collide.
        assert!(!batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut scratch,
            &mut dest,
            (0x1000, 0x1800),
            (0x10000, 0x11000),
        ));

        // Overlapping destination range (e.g. build + update on same AS) triggers a barrier.
        assert!(batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut scratch,
            &mut dest,
            (0x4000, 0x5000),
            (0x12800, 0x13800),
        ));
        assert_eq!(scratch, vec![(0x4000, 0x5000)]);
        assert_eq!(dest, vec![(0x12800, 0x13800)]);
    }

    #[test]
    fn batch_needs_barrier_legacy_matches_main_without_cross_check_or_range_cap() {
        use super::{RtBarrierMode, batch_needs_barrier, build_batch_range};

        let mut scratch = Vec::new();
        let mut dest = Vec::new();
        let limit_builds = crate::barriers::MAX_RT_RANGES;
        for i in 0..=limit_builds as u64 {
            // Put each build's destination at the prior build's scratch interval to prove Legacy
            // checks scratch-vs-scratch and dest-vs-dest independently, with no 64-range reset.
            let s = (0x1_0000 + i * 0x100, 0x1_0000 + (i + 1) * 0x100);
            let d = if i == 0 {
                (0x2_0000, 0x2_0100)
            } else {
                (0x1_0000 + (i - 1) * 0x100, 0x1_0000 + i * 0x100)
            };
            assert!(!batch_needs_barrier(RtBarrierMode::Legacy, &mut scratch, &mut dest, s, d));
        }
        assert_eq!(scratch.len(), limit_builds + 1);
        assert_eq!(dest.len(), limit_builds + 1);

        // Scratch overlap and destination overlap still trigger barriers and reset active sets.
        assert!(batch_needs_barrier(
            RtBarrierMode::Legacy,
            &mut scratch,
            &mut dest,
            (0x1_0080, 0x1_0180),
            (0x3_0000, 0x3_0100),
        ));
        assert_eq!(scratch, vec![(0x1_0080, 0x1_0180)]);
        assert_eq!(dest, vec![(0x3_0000, 0x3_0100)]);

        assert!(batch_needs_barrier(
            RtBarrierMode::Legacy,
            &mut scratch,
            &mut dest,
            (0x4_0000, 0x4_0100),
            (0x3_0080, 0x3_0180),
        ));
        assert_eq!(scratch, vec![(0x4_0000, 0x4_0100)]);
        assert_eq!(dest, vec![(0x3_0080, 0x3_0180)]);

        // Deferred mode still treats scratch-vs-dest cross overlap as requiring a barrier.
        let mut d_scratch = vec![(0x1_0000, 0x1_0100)];
        let mut d_dest = vec![(0x2_0000, 0x2_0100)];
        assert!(batch_needs_barrier(
            RtBarrierMode::Deferred,
            &mut d_scratch,
            &mut d_dest,
            (0x3_0000, 0x3_0100),
            (0x1_0000, 0x1_0100),
        ));

        // Zero-byte intervals match main `(addr, addr)` on Legacy and 1-byte sentinel on Deferred.
        assert_eq!(build_batch_range(RtBarrierMode::Legacy, 0x5000, 0), (0x5000, 0x5000));
        assert_eq!(build_batch_range(RtBarrierMode::Deferred, 0x5000, 0), (0x5000, 0x5001));
    }

    fn compacted_job() -> super::Job {
        let mut job = super::Job { dest: 0x10000, flags: 0x21, geom_sig: 17, ..Default::default() };
        job.info.ResultDataMaxSizeInBytes = 8192;
        job
    }

    fn update_batch(range: u64, sparse: bool, order: &[u32]) -> (Vec<(usize, u64, Option<u32>)>, Option<u64>) {
        use super::{
            BuildSource, build_room, geom_signature, lock_for_span, post_slot, recording_job,
            refuse_build, takes_size,
        };
        use std::{cell::RefCell, collections::BTreeMap};

        let make = |triangles| {
            let mut job = compacted_job();
            job.flags = 0x23;
            job.count = 1;
            let mut geometry = super::D3D12_RAYTRACING_GEOMETRY_DESC::default();
            geometry.Anonymous.Triangles.IndexFormat = super::DXGI_FORMAT_R16_UINT;
            geometry.Anonymous.Triangles.IndexCount = triangles * 3;
            job.geometries.push(geometry);
            job.geom_sig = geom_signature(false, 1, &job.geometries);
            if triangles == 2 && range == 8192 {
                job.info.ResultDataMaxSizeInBytes = 12288;
            }
            if range == 4096 && triangles == 1 {
                job.posts.push(0x30000);
            }
            job
        };
        let a = make(1);
        let compacted = BuildSource { layout: (false, true, 3, a.geom_sig), bytes: 4096, gpu: a.dest };
        let entries = RefCell::new(BTreeMap::from([(a.dest, compacted)]));
        let clear = |dest| {
            entries.borrow_mut().remove(&dest);
        };
        let current = || entries.borrow().get(&a.dest).copied();
        let mut jobs = Vec::new();
        for &triangles in order {
            let mut job = make(triangles);
            let need = job.reservation(&jobs, current).bytes;
            if need > range {
                refuse_build(&mut jobs, job.dest, clear);
            } else {
                job.placed_bytes = need;
                jobs.push(job);
            }
        }

        let mut recorded = Vec::new();
        let mut slots = 0;
        for (k, job) in jobs.iter_mut().enumerate() {
            if !recording_job(job, clear) { continue; }
            let mut span = sparse.then_some(job.placed_bytes);
            let mut may_grow = true;
            let (_, plan) = lock_for_span(
                || ((), job.plan(current(), job.dest)),
                span,
                Some(range),
                &mut may_grow,
                |bytes| {
                    span = Some(bytes);
                    true
                },
            ).unwrap();
            if plan.bytes > build_room(span, Some(range)) {
                clear(job.dest);
                continue;
            }
            let sizes = takes_size(plan.flags, plan.updating().then_some(false), !job.posts.is_empty());
            let slot = post_slot(Some(&()), sizes, &mut slots).map(|s| s.1);
            recorded.push((k, plan.source, slot));
            entries.borrow_mut().insert(job.dest, BuildSource {
                layout: (false, true, 3, job.geom_sig), bytes: plan.bytes, gpu: job.dest,
            });
        }
        (recorded, current().map(|s| s.bytes))
    }

    #[test]
    fn batch_refusal_preserves_update_then_clears_destination() {
        let run = |sparse| update_batch(8192, sparse, &[1, 2]);
        let expected = (vec![(0, 0x10000, None)], None);
        assert_eq!([run(false), run(true)], [expected.clone(), expected]);
    }

    #[test]
    fn batch_refusal_allows_a_later_build_to_publish() {
        let run = |sparse| update_batch(8192, sparse, &[1, 2, 1]);
        let expected = (vec![(0, 0x10000, None), (2, 0, Some(0))], Some(8192));
        assert_eq!([run(false), run(true)], [expected.clone(), expected]);
    }

    #[test]
    fn batch_refusal_preserves_compacted_update_post_slot() {
        let run = |sparse| update_batch(4096, sparse, &[1, 2]);
        let expected = (vec![(0, 0x10000, Some(0))], None);
        assert_eq!([run(false), run(true)], [expected.clone(), expected]);
    }

    /// One lock for all updates of a call, none for a call without any, and a
    /// build refused before an update of the same structure leaves it none.
    #[test]
    fn the_updates_of_a_call_are_looked_up_under_one_lock() {
        use super::{BuildSource, UpdateSources, refuse_build};
        use std::{cell::{Cell, RefCell}, collections::BTreeMap};

        let update = |dest| {
            let mut job = compacted_job();
            (job.dest, job.flags) = (dest, 0x23);
            job
        };
        let at = |dest| BuildSource { layout: (false, true, 3, 17), bytes: 4096, gpu: dest };
        let map = RefCell::new(BTreeMap::from([0x10000, 0x20000, 0x30000].map(|dest| (dest, at(dest)))));
        let locks = Cell::new(0);
        let read = |builds: &[(u64, bool)]| {
            let lock = || {
                locks.set(locks.get() + 1);
                map.borrow()
            };
            UpdateSources::read(builds.iter().copied(), lock, |m, dest| m.get(&dest).copied())
        };

        assert!(read(&[(0x10000, false), (0x20000, false)]).of(0).is_none(), "a full build stands on nothing");
        assert_eq!(locks.get(), 0);

        // An update, a full build, an update of nothing, and two of one structure.
        let builds = [(0x10000, true), (0x20000, false), (0x40000, true), (0x30000, true), (0x30000, true)];
        let mut sources = read(&builds);
        assert_eq!(locks.get(), 1);
        let bytes = |sources: &UpdateSources, k: usize| update(builds[k].0).reservation(&[], || sources.of(k)).bytes;
        assert_eq!([0, 2, 3, 4].map(|k| bytes(&sources, k)), [4096, 8192, 4096, 4096]);
        assert!(sources.of(1).is_none());

        // The first of the two is refused, with nothing before it in the call.
        let mut jobs = Vec::new();
        refuse_build(&mut jobs, 0x30000, |dest| sources.clear(dest, |dest| {
            map.borrow_mut().remove(&dest);
        }));
        assert!(jobs.is_empty() && !map.borrow().contains_key(&0x30000));
        assert_eq!([0, 4].map(|k| bytes(&sources, k)), [4096, 8192]);
    }

    #[test]
    fn batch_refusal_alone_clears_destination() {
        for sparse in [false, true] {
            assert_eq!(update_batch(8192, sparse, &[2]), (vec![], None));
            assert_eq!(update_batch(8192, sparse, &[1]), (vec![(0, 0x10000, None)], Some(4096)));
        }
    }

    fn mixed_batch(order: impl IntoIterator<Item = super::Job>) -> (Vec<u64>, Vec<Vec<u64>>) {
        use super::{BuildSource, recording_job, refuse_build};
        use std::{cell::RefCell, collections::BTreeMap};

        let a = compacted_job();
        let compacted = BuildSource { layout: (false, true, 1, a.geom_sig), bytes: 4096, gpu: a.dest };
        let control = BuildSource { gpu: 0x90000, ..compacted };
        let entries = RefCell::new(BTreeMap::from([(a.dest, compacted), (0x20000, control)]));
        let clear = |dest| {
            entries.borrow_mut().remove(&dest);
        };
        let mut jobs = Vec::new();
        for job in order {
            if job.refused {
                refuse_build(&mut jobs, job.dest, clear);
            } else {
                jobs.push(job);
            }
        }

        let mut sources = Vec::new();
        let mut tables = Vec::new();
        // As in record_jobs, snapshot the instance tables before recording the builds.
        for batch in super::build_runs(&mut jobs) {
            for _ in batch.iter().filter(|j| j.instances.is_some()) {
                let map = entries.borrow();
                let items = map.iter().map(|(&at, s)| {
                    (false, at, s.gpu, 0, &(), None::<&()>, None::<&()>, None::<&()>)
                });
                tables.push(live_parts(items, map.len(), |_| 0).0);
            }
            for job in batch {
                if !recording_job(job, clear) { continue; }
                if job.top {
                    continue;
                }
                let plan = job.plan(entries.borrow().get(&job.dest).copied(), job.dest);
                sources.push(plan.source);
                entries.borrow_mut().insert(job.dest, BuildSource { bytes: plan.bytes, ..compacted });
            }
        }
        (sources, tables)
    }

    fn top_job() -> super::Job {
        super::Job { dest: 0x30000, top: true, count: 2, instances: Some((0x40000, 0)), ..Default::default() }
    }

    #[test]
    fn mixed_batch_refusal_hides_only_the_refused_bottom() {
        let (sources, tables) = mixed_batch([compacted_job(), super::Job::refusal(0x10000), top_job()]);
        assert_eq!(sources, [0x10000]);
        assert_eq!(tables, [vec![0x20000, 0x90000]]);
    }

    #[test]
    fn mixed_batch_refusal_preserves_the_earlier_table() {
        let (_, tables) = mixed_batch([top_job(), super::Job::refusal(0x10000), top_job()]);
        assert_eq!(tables, [vec![0x10000, 0x10000, 0x20000, 0x90000], vec![0x20000, 0x90000]]);
    }

    #[test]
    fn mixed_batch_refusal_allows_republication_before_the_top() {
        let refused = || super::Job::refusal(0x10000);
        let (sources, tables) = mixed_batch([compacted_job(), refused(), compacted_job(), top_job()]);
        assert_eq!(sources, [0x10000, 0]);
        assert_eq!(tables, [vec![0x10000, 0x10000, 0x20000, 0x90000]]);

        // A table between refusal and republication distinguishes a fresh entry from a stale one.
        let (sources, tables) = mixed_batch([compacted_job(), refused(), top_job(), compacted_job(), top_job()]);
        assert_eq!(sources, [0x10000, 0]);
        assert_eq!(tables, [vec![0x20000, 0x90000], vec![0x10000, 0x10000, 0x20000, 0x90000]]);
    }

    /// `jobs` as [`super::record`] divides them: each part's jobs, units and copies.
    fn parts_of(jobs: &[super::Job], most: u32, copies: usize) -> Vec<(std::ops::Range<usize>, u32, std::ops::Range<usize>)> {
        let (mut at, mut from, mut parts) = (0, 0, Vec::new());
        while at < jobs.len() {
            let (n, units) = super::build_part(&jobs[at..], most);
            let to = super::part_copies(&jobs[at..at + n], at + n == jobs.len(), from, copies);
            parts.push((at..at + n, units, from..to));
            (at, from) = (at + n, to);
        }
        parts
    }

    /// The most builds a title call is read for (`built`, `rehydrated`).
    #[test]
    fn a_batch_of_the_most_builds_is_recorded_in_parts_that_each_fit_a_list() {
        const BUILDS: usize = 4096;
        let (limit, _, most) = crate::list::TEST_LIMITS;
        // Two copies a job: its input's and its scratch's.
        let packed = |i: usize| super::Job { copies_end: 2 * (i + 1), ..packed_job(&[1]) };
        let top = |i: usize| super::Job { copies_end: 2 * (i + 1), ..top_job() };
        let bottoms: Vec<_> = (0..BUILDS).map(packed).collect();
        let mixed: Vec<_> = (0..BUILDS).map(|i| if i % 2 == 0 { packed(i) } else { top(i) }).collect();
        for jobs in [bottoms, mixed] {
            let parts = parts_of(&jobs, most, 2 * BUILDS);
            // Every job once, in order, with the copies it reads.
            assert!(parts.iter().zip(&parts[1..]).all(|(a, b)| a.0.end == b.0.start && a.2.end == b.2.start));
            assert_eq!((parts[0].0.start, parts.last().unwrap().0.end), (0, BUILDS));
            for (range, units, copies) in &parts {
                assert_eq!(*copies, 2 * range.start..2 * range.end);
                // The work itself: 4 a build and a dispatch, 16 a run.
                let part = &jobs[range.clone()];
                let runs = 1 + part.windows(2).filter(|w| w[0].top != w[1].top).count();
                let work: usize = part.iter().map(|j| 4 + 4 * super::dispatches_of(j)).sum();
                assert_eq!(*units as usize, 16 * runs + work);
                assert!(*units <= most);
            }
            // Also behind a list that has room for no more.
            let lists = crate::list::lists_of(limit - 1, parts.iter().map(|p| p.1));
            assert!(lists.iter().all(|&units| units < limit), "{lists:?}");
            // Where lists are not cut: one part, as before.
            let whole = parts_of(&jobs, u32::MAX, 2 * BUILDS);
            assert_eq!(whole.len(), 1);
            assert_eq!((whole[0].0.clone(), whole[0].2.clone()), (0..BUILDS, 0..2 * BUILDS));
        }
    }

    #[test]
    fn a_build_over_a_parts_units_is_alone_and_charged_in_full() {
        let (_, _, most) = crate::list::TEST_LIMITS;
        let large = packed_job(&[1; 100]);
        let units = 16 + 4 + 4 * 200;
        let jobs = [packed_job(&[1]), large, super::Job::refusal(0x10000), packed_job(&[1])];
        let parts = parts_of(&jobs, most, 5);
        assert_eq!(parts.iter().map(|p| (p.0.clone(), p.1)).collect::<Vec<_>>(), [(0..1, 28), (1..2, units), (2..4, 28)]);
        // The copies a refused job had asked for are still brought up to date.
        assert_eq!(parts.last().unwrap().2.end, 5);
        // The size the layer asks for, to compact a prebuilt structure, counts as the title's does.
        let compacts = super::Job { compacts: true, ..packed_job(&[1]) };
        let asks = super::Job { posts: vec![0x50000], ..packed_job(&[1]) };
        assert_eq!([compacts, asks].map(|j| super::build_part(&[j], most)), [(1, 29); 2]);
    }

    pub(super) fn packed_job(counts: &[u32]) -> super::Job {
        let mut job = compacted_job();
        job.count = counts.len() as u32;
        for (g, &n) in counts.iter().enumerate() {
            let mut geometry = super::D3D12_RAYTRACING_GEOMETRY_DESC::default();
            geometry.Anonymous.Triangles.IndexFormat = super::DXGI_FORMAT_R16_UINT;
            geometry.Anonymous.Triangles.IndexCount = n * 3;
            geometry.Anonymous.Triangles.VertexCount = 3;
            geometry.Anonymous.Triangles.VertexBuffer.StartAddress = 0x8000;
            job.geometries.push(geometry);
            job.decodes.push((g, (0x9000, 0), n, false, 65536));
        }
        job.geom_sig = super::geom_signature(false, job.count, &job.geometries);
        job
    }

    fn check_packed_retry(counts: &[u32], expected_bytes: u64, expected_dispatches: &[(u32, u64)]) {
        use super::{BuildSource, Kept, copy_view, decode_indices, same_decodes};
        use std::sync::Arc;

        // A second job's single triangle gives the original shared buffer another 256 bytes.
        let mut job = packed_job(counts);
        let mut other = packed_job(&[1]);
        let capacity = job.index_len() + other.index_len();
        let mut shared = (0x100000, 0);
        let snapshot = decode_indices(&mut job, &mut shared, Some(&()), |_, _, _| {}).unwrap();
        let next = decode_indices(&mut other, &mut shared, Some(&()), |_, _, _| {}).unwrap();
        assert_eq!(next.at[0].1, shared.0 + shared.1 - 256);
        assert!(shared.1 <= capacity);
        assert!(snapshot.at.iter().all(|&(_, at, ..)| (shared.0..shared.0 + capacity).contains(&at)));
        let replacement = Arc::new(Kept { resource: (), at: snapshot.at.clone() });
        assert!(same_decodes(&snapshot.at, &job.decodes));
        let source = BuildSource { layout: (false, true, 1, job.geom_sig), bytes: 4096, gpu: job.dest };
        let plan = job.plan(Some(source), job.dest);
        assert!(plan.updating());
        assert!(!plan.install_cached_indices(&snapshot, Some(&replacement), &mut job.geometries));

        let bytes = job.index_len();
        let base = 0x200000;
        let mut dispatches = Vec::new();
        let kept = decode_indices(&mut job, &mut (base, 0), Some(&()), |constants, _, to| {
            dispatches.push((constants[0], to - base));
        }).unwrap();
        assert_eq!(bytes, expected_bytes);
        assert_eq!(dispatches, expected_dispatches);
        assert!(same_decodes(&kept.at, &job.decodes));
        let mut reused = packed_job(counts);
        assert!(plan.install_cached_indices(&kept, Some(&kept), &mut reused.geometries));
        for &(g, address, n, _) in &kept.at {
            assert!((base..base + bytes).contains(&address));
            for build in [&job, &reused] {
                // SAFETY: the fixture initialized every geometry as indexed triangles.
                let t = unsafe { build.geometries[g].Anonymous.Triangles };
                assert_eq!((t.IndexCount, t.IndexBuffer), (n * 3, address));
                assert_eq!(copy_view(t.IndexBuffer), (address, 0));
            }
        }
    }

    #[test]
    fn packed_retry_mixed_keeps_trailing_empty_indices_in_range() {
        check_packed_retry(&[10881, 0], 65536, &[(10881, 0)]);
        check_packed_retry(&[1, 0, 1], 512, &[(1, 0), (1, 256)]);
    }

    #[test]
    fn packed_retry_empty_has_a_live_index_binding() {
        check_packed_retry(&[0], 256, &[]);
    }

    #[test]
    fn packed_retry_all_empty_shares_one_live_index_binding() {
        check_packed_retry(&[0, 0], 256, &[]);
    }

    #[test]
    fn only_a_missing_bottom_level_can_replace_short_update_scratch() {
        let mut job = compacted_job();
        job.info.ScratchDataSizeInBytes = 1025;
        job.info.UpdateScratchDataSizeInBytes = 256;
        job.scratch = Some((0x20000, 256));
        let source = super::BuildSource { layout: (false, true, 1, 17), bytes: 4096, gpu: job.dest };
        let mut reserved = 0;
        let mut budget = 0;
        let update = job.plan(Some(source), job.dest);
        assert_eq!(update.scratch(&job, &mut reserved, &mut budget, || panic!("update fits")), Some((Ok(0x20000), 256)));
        let rebuild = job.plan(None, job.dest);
        assert_eq!(rebuild.scratch(&job, &mut reserved, &mut budget, || false), None);
        job.top = true;
        assert_eq!(job.plan(None, job.dest).scratch(&job, &mut reserved, &mut budget, || true), None);
        job.top = false;
        job.flags = 1;
        assert_eq!(job.plan(None, job.dest).scratch(&job, &mut reserved, &mut budget, || true), None);
        job.flags = 0x21;
        job.scratch = Some((0, 256));
        assert_eq!(job.plan(None, job.dest).scratch(&job, &mut reserved, &mut budget, || true), None);
        job.scratch = Some((0x20004, 256));
        assert_eq!(job.plan(None, job.dest).scratch(&job, &mut reserved, &mut budget, || true), None);
        job.scratch = Some((0x20000, 0));
        assert_eq!(job.plan(None, job.dest).scratch(&job, &mut reserved, &mut budget, || true), None);
        assert_eq!((reserved, budget), (0, 0));
        job.scratch = Some((0x20000, 256));
        let rebuild = job.plan(None, job.dest);
        assert_eq!(rebuild.scratch(&job, &mut reserved, &mut budget, || true), Some((Err(0), 1025)));
        assert_eq!(rebuild.scratch(&job, &mut reserved, &mut budget, || true), Some((Err(1280), 1025)));
        assert_eq!((reserved, budget), (2560, 2560));
    }

    #[test]
    fn rebuild_scratch_refuses_excess_without_consuming_the_budget() {
        let mut job = compacted_job();
        job.scratch = Some((0x20000, 256));
        let plan = job.plan(None, job.dest);
        let mut reserved = 0;
        let mut budget = 0;
        const MIB: u64 = 1024 * 1024;
        job.info.ScratchDataSizeInBytes = 16 * MIB + 1;
        assert_eq!(plan.scratch(&job, &mut reserved, &mut budget, || true), None);
        job.info.ScratchDataSizeInBytes = 16 * MIB;
        for i in 0..4 {
            assert_eq!(plan.scratch(&job, &mut reserved, &mut budget, || true), Some((Err(i * 16 * MIB), 16 * MIB)));
        }
        assert_eq!(plan.scratch(&job, &mut reserved, &mut budget, || true), None);
        assert_eq!((reserved, budget), (64 * MIB, 64 * MIB));
    }

    #[test]
    fn rebuild_scratch_batch_budget_persists_across_split_runs() {
        const MIB: u64 = 1024 * 1024;
        let mut job = compacted_job();
        job.flags = 0x21;
        job.info.ScratchDataSizeInBytes = 16 * MIB;
        job.scratch = Some((0x20000, 256));
        let plan = job.plan(None, job.dest);
        let mut budget = 0;
        let mut reserved_a = 0;
        for i in 0..3 {
            assert_eq!(plan.scratch(&job, &mut reserved_a, &mut budget, || true), Some((Err(i * 16 * MIB), 16 * MIB)));
        }
        let mut reserved_b = 0;
        assert_eq!(plan.scratch(&job, &mut reserved_b, &mut budget, || true), Some((Err(0), 16 * MIB)));
        assert_eq!(plan.scratch(&job, &mut reserved_b, &mut budget, || true), None);
        assert_eq!((reserved_a, reserved_b, budget), (48 * MIB, 16 * MIB, 64 * MIB));
        // A rehydrate without title scratch is not bounded by the fallback budget.
        job.scratch = None;
        assert_eq!(plan.scratch(&job, &mut reserved_b, &mut budget, || true), Some((Err(16 * MIB), 16 * MIB)));
        assert_eq!((reserved_b, budget), (32 * MIB, 64 * MIB));
    }

    #[test]
    fn scratch_publication_waits_for_allocation() {
        use std::{cell::RefCell, collections::BTreeMap};
        for succeeds in [false, true] {
            let shared = RefCell::new(BTreeMap::new());
            let lookup = |dest| shared.borrow().get(&dest).copied();
            let mut pending = super::PendingBuilds::new();
            for (k, dest, scratch, value) in [
                (0, 10, Err(0), "fallback"),
                (1, 20, Ok(256), "independent"),
                (2, 30, Err(512), "base"),
                (3, 30, Ok(768), "update"),
                (4, 40, Err(1024), "fallback"),
                (5, 40, Ok(1280), "refused later"),
                (6, 50, Err(1536), "fallback"),
                (7, 50, Ok(1792), "full build"),
                (8, 50, Ok(2048), "surviving update"),
            ] {
                if k == 3 {
                    assert_eq!(pending.get(dest), Some(&"base"));
                }
                pending.stage(k, dest, scratch, k == 3 || k == 8, value, |s| {
                    shared.borrow_mut().insert(dest, s);
                });
            }
            pending.clear(40, |_| {});
            assert_eq!(pending.get(30), Some(&"update"));
            assert_eq!(pending.get(40), None);
            let (result, failed) = pending.allocate(
                || {
                    assert_eq!(lookup(10), None);
                    assert_eq!(lookup(20), Some("independent"));
                    assert_eq!(lookup(30), None);
                    assert_eq!(lookup(40), None);
                    shared.borrow_mut().insert(30, "other list");
                    assert_eq!(lookup(50), None);
                    shared.borrow_mut().insert(50, "other list");
                    succeeds.then_some(())
                },
                |entries, allocated| {
                    super::publish_builds(&mut shared.borrow_mut(), entries, allocated, |m, dest, value| {
                        m.insert(dest, value);
                    });
                },
            );
            assert_eq!(failed, if succeeds { vec![] } else { vec![0, 2, 3, 4, 6] });
            assert_eq!(result.is_some(), succeeds);
            assert_eq!(lookup(10), succeeds.then_some("fallback"));
            assert_eq!(lookup(20), Some("independent"));
            assert_eq!(lookup(30), Some(if succeeds { "update" } else { "other list" }));
            assert_eq!(lookup(40), None);
            assert_eq!(lookup(50), Some(if succeeds { "surviving update" } else { "other list" }));
        }
    }

    #[test]
    fn cleared_destination_accepts_a_full_build_without_layer_scratch() {
        let mut pending = super::PendingBuilds::new();
        pending.clear(10, |_| {});
        let mut published = Vec::new();
        pending.stage(1, 10, Ok(256), false, 1, |job| published.push(job));
        let (_, failed) = pending.allocate(
            || None::<()>,
            |entries, _| published.extend(entries.into_iter().map(|p| p.value)),
        );
        assert!(failed.is_empty());
        assert_eq!(published, [1]);
    }

    #[test]
    fn unallocated_scratch_drops_only_fallback_and_dependent_builds() {
        use super::drop_unallocated_scratch;
        let dests = [0x1000u64, 0x2000, 0x1000, 0x3000, 0x3000, 0x3000, 0x3000];
        let mut descs = vec![
            (false, 0usize, None),
            (false, 1, None),
            (true, 2, None),
            (false, 3, None),
            (false, 4, None),
            (true, 5, None),
            (false, 6, None),
        ];
        let mut scratch_at = vec![
            (Err(0), 1024, 4096),
            (Ok(0x20000), 256, 4096),
            (Ok(0x30000), 256, 4096),
            (Err(1024), 1024, 4096),
            (Ok(0x40000), 512, 4096),
            (Ok(0x50000), 256, 4096),
            (Err(2048), 1024, 4096),
        ];
        let mut writes = vec![(0usize, "a"), (1, "b"), (2, "c"), (3, "d"), (4, "e"), (5, "f"), (6, "g")];
        let mut cpu_sizes = vec![
            (0usize, 0u32, 111u64), (1, 1, 222), (2, 2, 333), (3, 3, 444),
            (4, 4, 555), (5, 5, 666), (6, 6, 777),
        ];
        let mut shared = std::collections::BTreeMap::new();
        let mut pending = super::PendingBuilds::new();
        for (k, &(scratch, ..)) in scratch_at.iter().enumerate() {
            pending.stage(k, dests[k], scratch, descs[k].0, k, |job| {
                shared.insert(dests[k], job);
            });
        }
        assert_eq!(shared.get(&0x3000), None);
        let (_, failed) = pending.allocate(
            || None::<()>,
            |entries, allocated| {
                assert_eq!(entries.iter().map(|p| p.job).collect::<Vec<_>>(), [4, 5]);
                super::publish_builds(&mut shared, entries, allocated, |m, dest, value| {
                    m.insert(dest, value);
                });
            },
        );
        assert_eq!(failed, [0, 2, 3, 6]);
        assert_eq!(shared, std::collections::BTreeMap::from([(0x2000, 1), (0x3000, 5)]));
        drop_unallocated_scratch(&mut descs, &mut scratch_at, &mut writes, &mut cpu_sizes, &failed);
        assert_eq!(descs.iter().map(|d| d.1).collect::<Vec<_>>(), [1, 4, 5]);
        assert_eq!(scratch_at, [(Ok(0x20000), 256, 4096), (Ok(0x40000), 512, 4096), (Ok(0x50000), 256, 4096)]);
        assert_eq!(writes, [(1, "b"), (4, "e"), (5, "f")]);
        let mut published = [0u64; 7];
        for &(_, slot, size) in &cpu_sizes {
            published[slot as usize] = size;
        }
        assert_eq!(published, [0, 222, 0, 0, 555, 666, 0]);
        let mut all_fallback = vec![(false, 0usize, None)];
        let mut all_scratch = vec![(Err(0), 1024, 4096)];
        let mut all_writes = vec![(0usize, "x")];
        let mut all_sizes = vec![(0usize, 0u32, 999u64)];
        drop_unallocated_scratch(&mut all_fallback, &mut all_scratch, &mut all_writes, &mut all_sizes, &failed);
        assert!(all_fallback.is_empty());
        assert!(all_scratch.is_empty());
        assert!(all_writes.is_empty());
        assert!(all_sizes.is_empty());
    }

    #[test]
    fn recording_reacquires_span_after_prior_job_clears_destination() {
        use super::{BuildSource, lock_for_span};
        use std::{collections::BTreeMap, sync::RwLock};

        let mut prior = compacted_job();
        let job = compacted_job();
        let compacted = BuildSource { layout: (false, true, 1, 17), bytes: 4096, gpu: job.dest };
        let entries = RwLock::new(BTreeMap::from([(job.dest, compacted)]));
        prior.placed_bytes = prior.reservation(&[], || entries.read().unwrap().get(&job.dest).copied()).bytes;
        let reserved = job.reservation(std::slice::from_ref(&prior), || {
            panic!("earlier same-destination job takes precedence")
        }).bytes;
        assert_eq!(reserved, 4096);
        // The earlier job's actual scratch refusal removes the compacted source.
        prior.info.UpdateScratchDataSizeInBytes = 2048;
        prior.scratch = Some((0x20000, 1024));
        let short = prior.plan(Some(compacted), prior.dest).scratch(&prior, &mut 0, &mut 0, || false);
        if short.is_none() {
            entries.write().unwrap().remove(&job.dest);
        }
        assert!(short.is_none());
        let mut acquired = Vec::new();
        let mut may_grow = true;
        let (locked, plan) = lock_for_span(
            || {
                let m = entries.write().unwrap();
                let plan = job.plan(m.get(&job.dest).copied(), job.dest);
                (m, plan)
            },
            Some(reserved), Some(8192), &mut may_grow,
            |bytes| {
                // A fresh snapshot is required even if a source reappears during placement.
                entries.try_write().expect("map released for placement").insert(job.dest, compacted);
                acquired.push(bytes);
                true
            },
        ).unwrap();
        assert_eq!(acquired, [8192]);
        assert_eq!((plan.source, plan.bytes), (job.dest, 4096));
        assert!(locked.contains_key(&job.dest));
        assert!(!may_grow);
    }

    #[test]
    fn recording_grows_for_a_full_build_only_within_the_title_range() {
        use super::lock_for_span;
        for (range, expected) in [(8192, Some(8192)), (4096, None)] {
            let mut job = compacted_job();
            job.info.ScratchDataSizeInBytes = 4096;
            job.scratch = Some((0x20000, 4096));
            let mut may_grow = true;
            let mut acquired = None;
            let (_, plan) = lock_for_span(
                || ((), job.plan(None, job.dest)), Some(4096), Some(range), &mut may_grow,
                |bytes| { acquired = Some(bytes); true },
            ).unwrap();
            assert_eq!(plan.scratch(&job, &mut 0, &mut 0, || panic!("full scratch fits")), Some((Ok(0x20000), 4096)));
            assert_eq!(acquired, expected);
            assert_eq!((plan.flags, plan.source, plan.bytes), (1, 0, 8192));
            assert_eq!(plan.bytes <= super::build_room(acquired.or(Some(4096)), Some(range)), expected.is_some());
        }
    }

    #[test]
    fn recording_bounds_retries_and_stops_if_sparse_backing_is_unavailable() {
        use super::lock_for_span;
        let job = compacted_job();
        let mut may_grow = true;
        assert!(lock_for_span(
            || ((), job.plan(None, job.dest)), Some(4096), Some(8192), &mut may_grow, |_| false,
        ).is_none());
        let (_, plan) = lock_for_span(
            || ((), job.plan(None, job.dest)), Some(4096), Some(8192), &mut may_grow,
            |_| panic!("growth budget already consumed"),
        ).unwrap();
        assert!(plan.bytes > super::build_room(Some(4096), Some(8192)));
    }

    #[test]
    fn recording_selects_cached_indices_only_from_the_locked_update() {
        use std::sync::Arc;
        use super::{BuildSource, D3D12_RAYTRACING_GEOMETRY_DESC, Kept, standing};
        let job = compacted_job();
        let current = BuildSource { layout: (false, true, 1, 17), bytes: 4096, gpu: job.dest };
        assert!(standing(&job, &[], current));
        assert!(!standing(&job, &[compacted_job()], current));
        assert!(!standing(&job, &[], BuildSource { gpu: job.dest + 4096, ..current }));
        let update = job.plan(Some(current), job.dest);
        let snapshot = Arc::new(Kept { resource: (), at: vec![(0, 0x3000, 1, false)] });
        let replacement = Arc::new(Kept { resource: (), at: vec![(0, 0x4000, 1, false)] });
        let decodes = [(0, (0x9000, 0), 1, false, 6)];
        assert!(super::same_decodes(&snapshot.at, &decodes));
        assert!(super::same_decodes(&replacement.at, &decodes));
        let select = |plan: &super::BuildPlan, source| {
            let mut geometry = [D3D12_RAYTRACING_GEOMETRY_DESC::default()];
            let reused = plan.install_cached_indices(&snapshot, source, &mut geometry);
            // SAFETY: this fixture describes one triangle geometry.
            (reused, unsafe { geometry[0].Anonymous.Triangles.IndexBuffer })
        };
        assert_eq!(select(&update, Some(&snapshot)), (true, 0x3000));
        assert_eq!(select(&update, Some(&replacement)), (false, 0));
        assert_eq!(select(&update, None), (false, 0));
        assert_eq!(select(&job.plan(None, job.dest), Some(&snapshot)), (false, 0));
    }

    #[test]
    fn non_update_reserves_full_bytes_with_an_earlier_compacted_job() {
        let mut prior = compacted_job();
        prior.placed_bytes = 4096;
        let mut job = compacted_job();
        job.flags &= !0x20;
        let plan = job.reservation(&[prior], || panic!("full build needs no map lookup"));
        assert_eq!((plan.flags, plan.source, plan.bytes), (1, 0, 8192));
    }

    #[test]
    fn update_fallback_uses_the_source_standing_at_record_time() {
        use super::{BuildSource, plan_build};

        let gpu = 0x10000;
        let source = BuildSource { layout: (false, true, 3, 17), bytes: 4096, gpu };
        let plan = |current| plan_build(current, false, 0x23, 17, gpu, 8192);
        let before = plan(Some(source));
        assert_eq!((before.flags, before.source, before.bytes), (0x23, gpu, 4096));
        for current in [
            None,
            Some(BuildSource { layout: (false, true, 1, 17), ..source }),
            Some(BuildSource { layout: (false, true, 3, 18), ..source }),
            Some(BuildSource { gpu: gpu + 4096, ..source }),
        ] {
            let after = plan(current);
            assert_eq!((after.flags, after.source, after.bytes), (3, 0, 8192));
        }
        let replaced = plan(Some(BuildSource { bytes: 6144, ..source }));
        assert_eq!((replaced.flags, replaced.source, replaced.bytes), (0x23, gpu, 6144));
    }

    #[test]
    fn update_fallback_reserves_full_bytes_for_incompatible_layouts() {
        use super::{BuildSource, D3D12_RAYTRACING_GEOMETRY_DESC, geom_signature, plan_build};

        let mut triangle = D3D12_RAYTRACING_GEOMETRY_DESC::default();
        let bare = geom_signature(false, 1, &[triangle]);
        triangle.Anonymous.Triangles.Transform3x4 = 0x1000;
        let transformed = geom_signature(false, 1, &[triangle]);
        let current = BuildSource { layout: (false, true, 3, transformed), bytes: 4096, gpu: 0x10000 };
        let reserve = |s, flags, sig| plan_build(Some(s), false, flags, sig, 0x10000, 8192).bytes;
        assert_eq!(reserve(current, 0x23, transformed), 4096);
        for bytes in [4096, 12288] {
            let s = BuildSource { bytes, ..current };
            assert_eq!(reserve(s, 0x21, transformed), 8192, "different build flags");
            assert_eq!(reserve(s, 0x23, bare), 8192, "different transform presence");
            assert_eq!(reserve(s, 0x23, geom_signature(false, 2, &[triangle, triangle])), 8192, "different geometry count");
        }
    }

    #[test]
    fn update_compatible_rejects_flag_and_geometry_mismatches() {
        use super::{
            D3D12_RAYTRACING_GEOMETRY_DESC, D3D12_RAYTRACING_GEOMETRY_DESC_0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
            geom_signature, update_compatible,
        };

        let make_tri = |vcount, icount, ifmt, transform, flags| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: flags,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: transform,
                    IndexFormat: ifmt,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: icount,
                    VertexCount: vcount,
                    IndexBuffer: 0,
                    VertexBuffer: Default::default(),
                },
            },
        };

        let base_geom = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let sig_base = geom_signature(false, 1, &base_geom);
        let existing = (false, true, 0x05, sig_base); // ALLOW_UPDATE | PREFER_FAST_TRACE

        // Exact match with PERFORM_UPDATE (0x20) set is allowed.
        assert!(update_compatible(existing, false, 0x25, sig_base));
        // Moving vertex/index addresses (not hashed) with identical topology stays compatible.
        assert!(update_compatible(existing, false, 0x25, geom_signature(false, 1, &base_geom)));
        // Mismatched non-update build flags (e.g. PREFER_FAST_BUILD vs PREFER_FAST_TRACE) rejected.
        assert!(!update_compatible(existing, false, 0x29, sig_base));
        // Mismatched level or non-updatable structure rejected.
        assert!(!update_compatible(existing, true, 0x25, sig_base));
        assert!(!update_compatible((false, false, 0x05, sig_base), false, 0x25, sig_base));
        // Any topology/format/flag/transform-presence change invalidates the signature.
        let diff_vcount = [make_tri(101, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_icount = [make_tri(100, 303, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_ifmt = [make_tri(100, 300, DXGI_FORMAT_R32_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_xform = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0x1000, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_gflag = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE)];
        for alt in [&diff_vcount, &diff_icount, &diff_ifmt, &diff_xform, &diff_gflag] {
            let sig = geom_signature(false, 1, alt);
            assert!(!update_compatible(existing, false, 0x25, sig));
        }
        // TLAS instance count mismatch also rejected (VUID-vkCmdBuildAccelerationStructuresKHR-primitiveCount-03769).
        let tlas_sig_10 = geom_signature(true, 10, &[]);
        let tlas_sig_11 = geom_signature(true, 11, &[]);
        assert!(update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_10));
        assert!(!update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_11));
    }

    /// The size check `record_jobs` makes before a build is recorded: `plan_build` decides
    /// what the build writes, `build_room` how many bytes it may write. With no span (`LARP_WINE_NO_SPARSE`, whole buffers) the title's range
    /// alone must still bound it.
    #[test]
    fn a_build_never_writes_past_the_range_the_title_gave_it() {
        use super::{BuildSource, build_room, geom_signature, plan_build};

        // (existing structure, flags asked, geometry signature, standing size, full build size,
        // span bytes, the title's range) -> recorded or refused, as `record_jobs` decides it.
        let decide = |existing: (bool, bool, u32, u64),
                      flags: u32,
                      sig: u64,
                      standing: u64,
                      full: u64,
                      span: Option<u64>,
                      range: Option<u64>| {
            let source = BuildSource { layout: existing, bytes: standing, gpu: 4096 };
            plan_build(Some(source), false, flags, sig, 4096, full).bytes <= build_room(span, range)
        };
        let sig = geom_signature(false, 3, &[]);
        let other = geom_signature(false, 4, &[]);
        let existing = (false, true, 0x05, sig);
        const KIB4: u64 = 4096;
        const KIB8: u64 = 8192;

        // No span, 4 KiB of range, a 4 KiB standing structure, an 8 KiB full build: an update in
        // place fits exactly.
        assert!(decide(existing, 0x25, sig, KIB4, KIB8, None, Some(KIB4)));
        // The geometry changed: the update is a full build, 8 KiB into 4 KiB of range: refused.
        assert!(!decide(existing, 0x25, other, KIB4, KIB8, None, Some(KIB4)));
        // A smaller span wins over the title's range.
        assert_eq!(build_room(Some(2048), Some(KIB4)), 2048);
        assert!(!decide(existing, 0x25, sig, KIB4, KIB8, Some(2048), Some(KIB4)));
        // No block and no span (a rehydrate's): not limited by this check.
        assert_eq!(build_room(None, None), u64::MAX);
        assert!(decide(existing, 0x05, sig, KIB4, KIB8, None, None));

        // The reported case: a 64,896-byte rebuild of a structure the title compacted into
        // 42,112 bytes. Refused with no span, and with a 65,536-byte span that would let it in.
        const COMPACTED: u64 = 42_112;
        const REBUILD: u64 = 64_896;
        assert!(!decide(existing, 0x25, other, COMPACTED, REBUILD, None, Some(COMPACTED)));
        assert!(!decide(existing, 0x25, other, COMPACTED, REBUILD, Some(65_536), Some(COMPACTED)));
        // Control: the compatible update writes the compacted size, an exact fit.
        assert!(decide(existing, 0x25, sig, COMPACTED, REBUILD, None, Some(COMPACTED)));
        assert!(decide(existing, 0x25, sig, COMPACTED, REBUILD, Some(65_536), Some(COMPACTED)));
        // An update with nothing standing there is a full build's size.
        assert_eq!(plan_build(None, false, 0x25, sig, 4096, REBUILD).bytes, REBUILD);
    }

    /// The range the title gave a structure bounds a full build on every host, not on one
    /// vendor's adapter: the decision takes the span and the range and nothing of the host. The
    /// reported case is NVIDIA under Wine, whole buffers with no span, where an update the
    /// structure no longer takes became a full build larger than the compacted range.
    #[test]
    fn the_title_range_bounds_a_full_build_with_no_span_on_every_host() {
        use super::{BuildSource, build_room, plan_build};

        const COMPACTED: u64 = 42_112;
        const REBUILD: u64 = 64_896;
        let source = BuildSource { layout: (false, true, 1, 17), bytes: COMPACTED, gpu: 4096 };
        let writes = |current, sig| plan_build(current, false, 0x21, sig, 4096, REBUILD).bytes;
        // A build into a block with no span: the room is the title's range, whatever the adapter.
        assert_eq!(build_room(None, Some(COMPACTED)), COMPACTED);
        // The update became a full build: more than the range, so `record_jobs` refuses it.
        assert!(writes(Some(source), 18) > build_room(None, Some(COMPACTED)));
        // The update that is still an update writes the standing size and fits.
        assert!(writes(Some(source), 17) <= build_room(None, Some(COMPACTED)));
        // A range the title's arena no longer has (0) admits no build.
        assert!(writes(None, 17) > build_room(None, Some(0)));
    }

    #[test]
    fn counts_buffer_uses_device_local_vram_without_diagnostics_and_covers_all_slots() {
        use super::{
            COUNT_DWORDS, COUNTS_BYTES, COUNTS_DWORDS, CountsHeap, POSITION_COUNTS, POSITION_COUNTS_AT,
            counts_heap_for,
        };

        assert_eq!(counts_heap_for(false), CountsHeap::DeviceLocal);
        assert_eq!(counts_heap_for(true), CountsHeap::CpuShared);
        #[cfg(not(feature = "diagnostics"))]
        assert_eq!(counts_heap_for(cfg!(feature = "diagnostics")), CountsHeap::DeviceLocal);
        #[cfg(feature = "diagnostics")]
        assert_eq!(counts_heap_for(cfg!(feature = "diagnostics")), CountsHeap::CpuShared);

        // Buffer must cover both translated-site + instance-miss counters and the 16 replacement
        // position counters starting at byte 34000 (RT_COUNTS_AT).
        assert_eq!(COUNTS_BYTES, u64::from(COUNTS_DWORDS) * 4);
        assert!(COUNTS_BYTES >= u64::from(COUNT_DWORDS) * 4);
        assert!(COUNTS_BYTES >= 34000 + u64::from(POSITION_COUNTS) * 4);
        assert_eq!(POSITION_COUNTS_AT * 4, 34000);
    }

    #[test]
    fn structure_ranges_are_half_open_and_overflow_conflicts_with_everything() {
        assert_eq!(super::rt_interval(128, 256), (128, 384));
        assert_eq!(super::rt_interval(u64::MAX - 4, 8), (0, u64::MAX));
    }

    #[test]
    fn pre_copy_uav_targets_includes_dest_and_positions_pool_without_duplicates() {
        use super::pre_copy_uav_targets;

        // Distinct AS buffers + positions copy: barriers all three in one batch.
        let (targets, len) = pre_copy_uav_targets(1u32, 2, Some(3));
        assert_eq!(&targets[..len], &[1, 2, 3]);

        // Distinct AS buffers without positions copy: barriers source and destination.
        let (targets, len) = pre_copy_uav_targets(1u32, 2, None);
        assert_eq!(&targets[..len], &[1, 2]);

        // Suballocated source and destination in the same buffer + positions copy: deduplicates AS buffer.
        let (targets, len) = pre_copy_uav_targets(1u32, 1, Some(3));
        assert_eq!(&targets[..len], &[1, 3]);

        // Same AS buffer and no positions copy: single barrier.
        let (targets, len) = pre_copy_uav_targets(1u32, 1, None);
        assert_eq!(&targets[..len], &[1]);
    }
}

#[cfg(test)]
mod kept_whole_tests {
    use std::cell::Cell;

    use super::{ALLOW_UPDATE, AsClone, kept_whole, sized_here};

    #[test]
    fn a_compaction_copy_of_a_source_kept_whole_is_a_clone_and_of_one_not_it_compacts() {
        assert_eq!(AsClone::of(true, || true), Some(AsClone::Whole));
        assert_eq!(AsClone::of(true, || false), None);
    }

    #[test]
    fn an_unflagged_source_is_counted_unflagged_kept_whole_or_not() {
        assert_eq!(AsClone::of(false, || false), Some(AsClone::Unflagged));
        assert_eq!(AsClone::of(false, || true), Some(AsClone::Unflagged));
    }

    #[test]
    fn a_compaction_copy_of_an_unflagged_source_never_asks_whether_it_is_kept_whole() {
        let asked = Cell::new(false);
        let whole = || {
            asked.set(true);
            true
        };
        assert_eq!(AsClone::of(false, whole), Some(AsClone::Unflagged));
        assert!(!asked.get());
    }

    #[test]
    fn a_build_with_no_compacted_size_qword_never_asks_whether_it_is_kept_whole() {
        let asked = Cell::new(false);
        let whole = |_| {
            asked.set(true);
            true
        };
        assert!(!sized_here(false, ALLOW_UPDATE, whole));
        assert!(!asked.get());
    }

    #[test]
    fn a_build_with_a_qword_is_sized_here_exactly_when_it_is_kept_whole() {
        assert!(sized_here(true, ALLOW_UPDATE, |updatable| updatable));
        assert!(!sized_here(true, 0, |updatable| updatable));
        assert!(!sized_here(true, ALLOW_UPDATE, |_| false));
    }

    #[test]
    fn on_nvidia_under_wine_a_structure_that_takes_updates_is_kept_whole() {
        assert!(kept_whole(true, true, true));
    }

    #[test]
    fn static_structures_native_windows_and_other_vendors_keep_compaction() {
        assert!(!kept_whole(false, true, true));
        assert!(!kept_whole(true, false, true));
        assert!(!kept_whole(true, true, false));
        assert!(!kept_whole(false, false, false));
    }
}

#[cfg(test)]
mod barrier_after_copies_tests {
    use super::barrier_after_copies;

    #[test]
    fn on_nvidia_under_wine_a_call_with_copies_asks_for_a_barrier() {
        assert!(barrier_after_copies(true, true, true));
    }

    #[test]
    fn calls_without_copies_put_none() {
        assert!(!barrier_after_copies(false, true, true));
        assert!(!barrier_after_copies(false, false, false));
    }

    #[test]
    fn native_windows_puts_none() {
        assert!(!barrier_after_copies(true, false, true));
        assert!(!barrier_after_copies(true, false, false));
    }

    #[test]
    fn other_vendors_under_wine_put_none() {
        assert!(!barrier_after_copies(true, true, false));
    }
}

#[cfg(test)]
mod give_sizes_barrier_tests {
    use super::PostCopyBarriers;

    #[test]
    fn empty_targets_produce_no_barriers() {
        let barriers = PostCopyBarriers::new(|| 0usize);
        assert!(barriers.as_slice().is_empty());
    }

    #[test]
    fn duplicate_keys_within_inline_capacity_preserve_order_and_evaluate_once() {
        let mut barriers = PostCopyBarriers::new(|| 0usize);
        let mut calls = 0usize;
        for key in [7usize, 3, 7, 9, 3, 7] {
            barriers.push(
                key,
                || {
                    calls += 1;
                    key * 10
                },
                || 0usize,
            );
        }
        assert_eq!(calls, 3);
        assert_eq!(barriers.as_slice(), [70, 30, 90]);
    }

    #[test]
    fn overflow_past_inline_capacity_deduplicates_preserving_order() {
        let mut barriers = PostCopyBarriers::new(|| 0usize);
        let mut calls = 0usize;
        for key in (0usize..256).chain((0usize..256).rev()) {
            barriers.push(
                key,
                || {
                    calls += 1;
                    key * 10
                },
                || 0usize,
            );
        }
        assert_eq!(calls, 256);
        let expected: Vec<usize> = (0..256).map(|k| k * 10).collect();
        assert_eq!(barriers.as_slice(), expected.as_slice());
    }
}

#[cfg(test)]
mod tlas_flush_tests {
    use super::flush_before_tlas_instances;
    use crate::barriers::begin_rt;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

    #[test]
    fn tlas_pass_flushes_pending_rt_before_first_job_and_blas_defers_it() {
        let (off_list, off_log) = mock_host_list();
        assert!(!off_list.pending_barriers.is_enabled());
        begin_rt(&off_list, false, [(10, 20)].into_iter());
        flush_before_tlas_instances(&off_list, true);
        assert!(off_log.ops.lock().unwrap().is_empty());
        off_list.close();
        off_log.assert_no_failures();
        assert_eq!(off_log.ops.lock().unwrap().as_slice(), &[MockListPixOp::Close]);

        let (mut top_list, top_log) = mock_host_list();
        top_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        begin_rt(&top_list, false, [(10, 20)].into_iter());
        assert_eq!(top_log.ops.lock().unwrap().len(), 1);
        flush_before_tlas_instances(&top_list, true);
        assert_eq!(top_log.ops.lock().unwrap().len(), 2);
        top_list.close();
        top_log.assert_no_failures();
        assert_eq!(top_log.ops.lock().unwrap().len(), 3);
        assert_eq!(top_log.ops.lock().unwrap()[2], MockListPixOp::Close);

        let (mut blas_list, blas_log) = mock_host_list();
        blas_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        begin_rt(&blas_list, false, [(10, 20)].into_iter());
        assert_eq!(blas_log.ops.lock().unwrap().len(), 1);
        flush_before_tlas_instances(&blas_list, false);
        assert_eq!(blas_log.ops.lock().unwrap().len(), 1);
        blas_list.close();
        blas_log.assert_no_failures();
        assert_eq!(blas_log.ops.lock().unwrap().len(), 3);
        assert_eq!(blas_log.ops.lock().unwrap()[2], MockListPixOp::Close);
    }
}

#[cfg(test)]
mod rt_barrier_mode_tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    use super::{
        Job, collect_build_uav_targets, record_build_overlap_barrier,
        record_build_overlap_barrier_scoped, record_build_post_barrier,
        record_build_post_barrier_scoped, record_build_pre_barriers,
        record_build_pre_barriers_scoped, record_instance_pre_barrier,
        record_structure_copy_after_with_wine, record_structure_copy_before_with_wine,
    };
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list, mock_resource};

    #[test]
    fn scoped_rt_build_barriers_narrow_known_resources_and_fallback_when_unknown() {
        let dest_a = mock_resource();
        let dest_b = mock_resource();
        let layer_scratch = mock_resource();
        let title_scratch = mock_resource();
        let pool = mock_resource();
        let post = mock_resource();

        let mut job0 = Job::default();
        job0.scratch_resource = Some(title_scratch.clone());
        let job1 = Job::default();
        let jobs = [job0, job1];
        let descs = [
            (D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC::default(), 0usize, None),
            (D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC::default(), 1usize, None),
        ];
        let dest_resources = [dest_a.clone(), dest_b.clone()];
        let scratch_known = [(Ok(0x1000), 256, 256), (Err(0), 256, 256)];
        let mut out = Vec::new();

        // OFF parity: returns false and leaves target list empty.
        assert!(!collect_build_uav_targets(
            false,
            &dest_resources,
            &descs,
            &scratch_known,
            &jobs,
            Some(&layer_scratch),
            Some(&pool),
            &mut out,
        ));
        assert!(out.is_empty());

        // ON with all resources known: deduplicates dest + scratch + pool.
        assert!(collect_build_uav_targets(
            true,
            &dest_resources,
            &descs,
            &scratch_known,
            &jobs,
            Some(&layer_scratch),
            Some(&pool),
            &mut out,
        ));
        let raw_out: Vec<usize> = out.iter().map(|r| r.as_raw() as usize).collect();
        assert_eq!(
            raw_out,
            vec![
                dest_a.as_raw() as usize,
                title_scratch.as_raw() as usize,
                dest_b.as_raw() as usize,
                layer_scratch.as_raw() as usize,
                pool.as_raw() as usize,
            ]
        );

        // ON with an unknown/aliased title scratch (job1 has scratch_resource = None):
        // must fall back cleanly instead of emitting an incomplete barrier set.
        let scratch_unknown = [(Ok(0x1000), 256, 256), (Ok(0x2000), 256, 256)];
        assert!(!collect_build_uav_targets(
            true,
            &dest_resources,
            &descs,
            &scratch_unknown,
            &jobs,
            Some(&layer_scratch),
            Some(&pool),
            &mut out,
        ));
        assert!(out.is_empty());

        // Verify actual recorded D3D12_RESOURCE_BARRIERs on mock_host_list:
        let (list, log) = mock_host_list();
        let targets: [&ID3D12Resource; 2] = [&dest_a, &layer_scratch];
        #[cfg(feature = "diagnostics")]
        let before_count = crate::barriers::stats::count(crate::barriers::stats::RT_GLOBAL_UAV_NARROWED);

        record_build_pre_barriers_scoped(&list, Some(&post), false, std::iter::empty(), Some(&targets));
        record_build_overlap_barrier_scoped(&list, Some(&targets));
        record_build_post_barrier_scoped(&list, Some(&targets));

        #[cfg(feature = "diagnostics")]
        assert_eq!(
            crate::barriers::stats::count(crate::barriers::stats::RT_GLOBAL_UAV_NARROWED),
            before_count + 3,
        );

        let ops = log.ops.lock().unwrap().clone();
        assert!(
            !ops.contains(&MockListPixOp::UavBarrier(0)),
            "targeted RT barriers must not emit global pResource=null UAV barrier: {ops:?}"
        );
        assert_eq!(
            ops,
            vec![
                MockListPixOp::UavBarrier(dest_a.as_raw() as usize),
                MockListPixOp::UavBarrier(layer_scratch.as_raw() as usize),
                MockListPixOp::Transition(
                    post.as_raw() as usize,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0,
                ),
                MockListPixOp::UavBarrier(dest_a.as_raw() as usize),
                MockListPixOp::UavBarrier(layer_scratch.as_raw() as usize),
                MockListPixOp::UavBarrier(dest_a.as_raw() as usize),
                MockListPixOp::UavBarrier(layer_scratch.as_raw() as usize),
            ]
        );

        // Fallback (None): emits global pResource=null UAV barriers and does not bump narrowed counter.
        let (fallback_list, fallback_log) = mock_host_list();
        #[cfg(feature = "diagnostics")]
        let before_fallback = crate::barriers::stats::count(crate::barriers::stats::RT_GLOBAL_UAV_NARROWED);
        record_build_pre_barriers_scoped(&fallback_list, None, false, std::iter::empty(), None);
        record_build_overlap_barrier_scoped(&fallback_list, None);
        record_build_post_barrier_scoped(&fallback_list, None);
        #[cfg(feature = "diagnostics")]
        assert_eq!(
            crate::barriers::stats::count(crate::barriers::stats::RT_GLOBAL_UAV_NARROWED),
            before_fallback,
        );
        assert_eq!(
            fallback_log.ops.lock().unwrap().as_slice(),
            &[
                MockListPixOp::UavBarrier(0),
                MockListPixOp::UavBarrier(0),
                MockListPixOp::UavBarrier(0),
            ]
        );
    }

    #[test]
    fn decode_trim_ages_only_sole_cache_owners_and_forgets_checkout() {
        use crate::commit_pressure::CommitPressure::Normal;
        let pool = super::Mutex::new(Vec::new());
        let busy = super::decode_page(&pool, 256, Normal, |_| Some(1)).unwrap();
        let other = super::decode_page(&pool, 512, Normal, |_| Some(2)).unwrap();
        drop(other);
        assert_eq!(super::trim_decode_pages(&pool, 0, u64::MAX), 0);
        assert_eq!(super::trim_decode_pages(&pool, 4999, u64::MAX), 0);
        // Checkout between sweeps must cancel the old idle observation.
        let reused = super::decode_page(&pool, 512, Normal, |_| None).unwrap();
        assert_eq!(reused.resource, 2);
        drop(reused);
        assert_eq!(super::trim_decode_pages(&pool, 5000, u64::MAX), 0);
        assert_eq!(super::trim_decode_pages(&pool, 9999, u64::MAX), 0);
        // Zero debt cannot release, even at sufficient idle age.
        assert_eq!(super::trim_decode_pages(&pool, 10000, 0), 0);
        assert_eq!(super::trim_decode_pages(&pool, 10000, 1), 512);
        assert_eq!(pool.lock().unwrap().len(), 1);
        assert_eq!(busy.resource, 1);
        drop(busy);
        assert_eq!(super::trim_decode_pages(&pool, 10000, u64::MAX), 0);
        assert_eq!(super::trim_decode_pages(&pool, 15000, u64::MAX), 256);
        assert!(pool.lock().unwrap().is_empty());
    }

    #[test]
    fn decode_trim_full_cache_releases_only_sampled_logical_debt() {
        use crate::commit_pressure::CommitPressure::Normal;
        let pool = super::Mutex::new(Vec::new());
        let pages: Vec<_> = (0..super::DECODE_SLOTS).map(|id| {
            super::decode_page(&pool, super::DECODE_PAGE_LIMIT, Normal, |_| Some(id)).unwrap()
        }).collect();
        drop(pages);
        let kept = || pool.lock().unwrap().iter().map(|slot| slot.page.bytes).sum::<u64>();
        assert_eq!(kept(), 64 << 20);
        assert_eq!(super::trim_decode_pages(&pool, 0, 17 << 20), 0);
        assert_eq!(super::trim_decode_pages(&pool, 5000, 17 << 20), 24 << 20);
        assert_eq!(kept(), 40 << 20);
        assert_eq!(super::trim_decode_pages(&pool, 5001, 0), 0);
        assert_eq!(super::trim_decode_pages(&pool, 5002, u64::MAX), 40 << 20);
        assert_eq!(kept(), 0);
    }

    #[test]
    fn decode_trim_is_bounded_and_drops_pages_outside_pool_lock() {
        use crate::commit_pressure::CommitPressure::Normal;
        use std::sync::{Arc, Weak};
        struct Probe {
            pool: Weak<super::Mutex<Vec<super::DecodeSlot<Probe>>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                if let Some(pool) = self.pool.upgrade() {
                    assert!(pool.try_lock().is_ok(), "page destructor under pool lock");
                }
            }
        }
        let pool = Arc::new(super::Mutex::new(Vec::new()));
        let pages: Vec<_> = [256, 512, 1024].into_iter().map(|size| {
            super::decode_page(&pool, size, Normal, |_| Some(Probe { pool: Arc::downgrade(&pool) })).unwrap()
        }).collect();
        drop(pages);
        {
            let _guard = pool.lock().unwrap();
            assert_eq!(super::trim_decode_pages(&pool, 1, u64::MAX), 0);
        }
        assert_eq!(super::trim_decode_pages(&pool, 1, 0), 0);
        assert_eq!(super::trim_decode_pages(&pool, 5001, 257), 768);
        assert_eq!(pool.lock().unwrap().len(), 1);
        assert_eq!(super::trim_decode_pages(&pool, 5001, 1), 1024);
    }

    #[test]
    fn decode_trim_uses_known_positive_small_local_debt() {
        use crate::cardmem::{Figures, SMALL_CARD};
        let sample = |budget, used| Some(Figures { budget, system: budget, used });
        let f = sample(4 << 30, 0).unwrap();
        assert_eq!(super::decode_trim_debt(None), 0);
        assert_eq!(super::decode_trim_debt(sample(0, 1)), 0);
        assert_eq!(super::decode_trim_debt(sample(SMALL_CARD, u64::MAX)), 0);
        assert_eq!(super::decode_trim_debt(sample(f.budget, f.target())), 0);
        assert_eq!(super::decode_trim_debt(sample(f.budget, f.target() + 1)), 1);
    }

    #[test]
    fn decode_pages_are_aligned_and_exclusive_until_list_release() {
        use crate::commit_pressure::CommitPressure::Normal;
        let pool = super::Mutex::new(Vec::new());
        let first = super::decode_page(&pool, 257, Normal, |_| Some(1)).unwrap();
        assert_eq!(first.bytes, 512);
        let (list, _) = mock_host_list();
        list.hold(Box::new(first));
        let second = super::decode_page(&pool, 256, Normal, |_| Some(2)).unwrap();
        assert_eq!(second.resource, 2);
        drop(list);
        let reused = super::decode_page(&pool, 512, Normal, |_| None).unwrap();
        assert_eq!(reused.resource, 1);
        assert!(super::decode_page(&pool, u64::MAX, Normal, |_| Some(3)).is_none());
    }

    #[test]
    fn decode_page_releases_idle_pages_before_retrying_allocation() {
        use crate::commit_pressure::CommitPressure::Normal;
        use std::sync::Arc;
        let pool = super::Mutex::new(Vec::new());
        let busy = super::decode_page(&pool, 256, Normal, |_| Some(1)).unwrap();
        let idle = [2, 3].map(|id| super::decode_page(&pool, 256, Normal, |_| Some(id)).unwrap());
        let released = idle.each_ref().map(Arc::downgrade);
        drop(idle);
        let mut calls = 0;
        let page = super::decode_page(&pool, 512, Normal, |bytes| {
            calls += 1;
            assert_eq!(bytes, 512);
            if calls == 1 {
                assert!(released.iter().all(|p| p.upgrade().is_some()));
                return None;
            }
            assert!(released.iter().all(|p| p.upgrade().is_none()));
            let pages = pool.try_lock().unwrap();
            assert_eq!(pages.len(), 1);
            assert!(Arc::ptr_eq(&pages[0].page, &busy));
            Some(4)
        });
        assert_eq!(calls, 2);
        assert_eq!(page.unwrap().resource, 4);
    }

    #[test]
    fn decode_page_does_not_retry_with_only_busy_pages() {
        use crate::commit_pressure::CommitPressure::Normal;
        let pool = super::Mutex::new(Vec::new());
        let busy = super::decode_page(&pool, 256, Normal, |_| Some(1)).unwrap();
        let mut calls = 0;
        let page = super::decode_page(&pool, 256, Normal, |_| {
            calls += 1;
            None
        });
        assert!(page.is_none());
        assert_eq!(calls, 1);
        let pages = pool.lock().unwrap();
        assert_eq!(pages.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&pages[0].page, &busy));
    }

    #[test]
    fn decode_instance_wait_requires_tables_in_both_modes() {
        use super::RtBarrierMode::{Deferred, Legacy};
        for mode in [Legacy, Deferred] {
            assert!(!mode.needs_instance_wait(false), "{mode:?} without tables");
            assert!(mode.needs_instance_wait(true), "{mode:?} with tables");
        }
    }

    #[test]
    fn decode_pages_grow_within_budget_and_trim_without_invalidating_leases() {
        use crate::commit_pressure::CommitPressure::{Normal, Tight, Critical};
        let pool = super::Mutex::new(Vec::new());
        let mut leases: Vec<_> = (0..super::DECODE_SLOTS)
            .map(|i| super::decode_page(&pool, 256, Normal, |_| Some(i)).unwrap())
            .collect();
        leases.pop();
        let grown = super::decode_page(&pool, 1024, Normal, |_| Some(99)).unwrap();
        assert_eq!(grown.bytes, 1024);
        drop(grown);
        let grown = super::decode_page(&pool, 768, Normal, |_| None).unwrap();
        assert_eq!(pool.lock().unwrap().len(), super::DECODE_SLOTS);
        drop(leases);
        assert!(super::decode_page(&pool, 256, Tight, |_| None).is_some());
        assert_eq!(pool.lock().unwrap().len(), super::DECODE_SLOTS / 2);
        let one_off = super::decode_page(&pool, 256, Critical, |_| Some(100)).unwrap();
        assert_eq!((grown.resource, one_off.resource), (99, 100));
        assert_eq!(pool.lock().unwrap().len(), 1);
        drop(grown);
        assert!(super::decode_page(&pool, 256, Critical, |_| None).is_none());
        assert!(pool.lock().unwrap().is_empty());
        drop(super::decode_page(&pool, super::DECODE_PAGE_LIMIT + 1, Normal, |_| Some(101)));
        assert!(pool.lock().unwrap().is_empty());
    }

    #[test]
    fn decode_slices_share_a_transition_and_one_build_wait() {
        let mut job = super::live_parts_tests::packed_job(&[1, 3]);
        let mut slices = Vec::new();
        super::decode_indices::<()>(&mut job, &mut (0x1000, 0), None, |_, _, to| slices.push(to));
        assert_eq!(slices, [0x1000, 0x1100]);
        let (list, log) = mock_host_list();
        let page = mock_resource();
        let pool = mock_resource();
        let counts = mock_resource();
        super::finish_decodes(&list, Some(&page), &[], None);
        record_build_pre_barriers(&list, None, false, std::iter::empty());
        let instances = mock_resource();
        super::finish_decodes(&list, None, std::slice::from_ref(&instances), Some((&pool, &counts)));
        log.assert_no_failures();
        let read = |r: &ID3D12Resource| MockListPixOp::Transition(
            r.as_raw() as usize,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
        );
        assert_eq!(log.ops.lock().unwrap().as_slice(), &[
            read(&page),
            MockListPixOp::UavBarrier(0),
            MockListPixOp::UavBarrier(pool.as_raw() as usize),
            MockListPixOp::UavBarrier(counts.as_raw() as usize),
            read(&instances),
        ]);
    }

    #[test]
    fn decode_wait_does_not_replace_overlapping_build_waits() {
        use super::{RtBarrierMode, batch_needs_barrier};
        for mode in [RtBarrierMode::Legacy, RtBarrierMode::Deferred] {
            let mut scratch = Vec::new();
            let mut dest = Vec::new();
            let mut needs = |s, d| batch_needs_barrier(mode, &mut scratch, &mut dest, s, d);
            assert!(!needs((0, 256), (1024, 2048)));
            assert!(!needs((256, 512), (2048, 3072)));
            // An in-place update reads the first build's destination.
            assert!(needs((512, 768), (1024, 2048)));
            assert!(needs((767, 1024), (3072, 4096)));
        }
    }

    #[test]
    fn build_run_barriers_off_uses_legacy_uav_and_on_uses_enhanced_deferred() {
        let post = mock_resource();
        let post_ptr = post.as_raw() as usize;

        // Default OFF: exact main legacy global UAV barriers + COMMON->UAV transition, no enhanced barriers.
        let (off_list, off_log) = mock_host_list();
        assert!(!off_list.pending_barriers.is_enabled());
        record_build_pre_barriers(&off_list, Some(&post), false, [(0x1000, 0x2000)].into_iter());
        record_build_overlap_barrier(&off_list);
        record_build_post_barrier(&off_list);
        off_list.close();
        off_log.assert_no_failures();
        assert_eq!(
            off_log.ops.lock().unwrap().as_slice(),
            &[
                MockListPixOp::UavBarrier(0),
                MockListPixOp::Transition(
                    post_ptr,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0,
                ),
                MockListPixOp::UavBarrier(0),
                MockListPixOp::UavBarrier(0),
                MockListPixOp::Close,
            ]
        );

        // Opt-in ON: enhanced rt_before on entry and overlap, and deferred rt_post_global at close.
        let (mut on_list, on_log) = mock_host_list();
        on_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        record_build_pre_barriers(&on_list, Some(&post), false, [(0x1000, 0x2000)].into_iter());
        record_build_overlap_barrier(&on_list);
        record_build_post_barrier(&on_list);
        assert_eq!(on_log.ops.lock().unwrap().len(), 3);
        on_list.close();
        on_log.assert_no_failures();
        let ops = on_log.ops.lock().unwrap();
        assert_eq!(ops.len(), 5);
        assert_eq!(
            ops[0],
            MockListPixOp::Transition(
                post_ptr,
                D3D12_RESOURCE_STATE_COMMON.0,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0,
            )
        );
        assert!(matches!(ops[1], MockListPixOp::Global(_)));
        assert_eq!(ops[2], ops[1]);
        assert!(matches!(ops[3], MockListPixOp::Global(_)));
        assert_ne!(ops[3], ops[1]);
        assert_eq!(ops[4], MockListPixOp::Close);
    }

    /// A [`super::PassWait`] that a decode pass of the call has already used.
    fn decoded() -> super::PassWait {
        super::PassWait { recorded: true }
    }

    #[test]
    fn passes_of_a_call_share_one_global_uav_barrier_in_both_modes() {
        for deferred in [false, true] {
            let pool = mock_resource();
            let counts = mock_resource();
            let (pool_ptr, counts_ptr) = (pool.as_raw() as usize, counts.as_raw() as usize);

            // Decoders, positions, then two instance dispatches: one global barrier ahead
            // of the decoders, nothing more for the positions, and the instance pass's own
            // waits after it.
            let (mut list, log) = mock_host_list();
            list.pending_barriers = crate::barriers::Pending::with_deferred(deferred);
            let mut wait = super::PassWait::default();
            assert!(wait.before_pass(&list));
            assert!(!wait.before_pass(&list));
            for (i, at) in [100u64, 200].into_iter().enumerate() {
                record_instance_pre_barrier(&list, &mut wait, [100u64, 200][..i].iter().copied(), at, &pool, &counts);
            }
            list.close();
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            assert_eq!(ops[0], MockListPixOp::UavBarrier(0), "deferred {deferred}: {ops:?}");
            assert_eq!(ops.iter().filter(|op| **op == MockListPixOp::UavBarrier(0)).count(), 1);
            if deferred {
                // The first instance dispatch starts a group: its compute wait.
                assert!(matches!(ops[1], MockListPixOp::Global(_)), "{ops:?}");
                assert_eq!(ops[2..], [MockListPixOp::Close]);
            } else {
                assert_eq!(ops[1..], [
                    MockListPixOp::UavBarrier(pool_ptr),
                    MockListPixOp::UavBarrier(counts_ptr),
                    MockListPixOp::UavBarrier(pool_ptr),
                    MockListPixOp::UavBarrier(counts_ptr),
                    MockListPixOp::Close,
                ]);
            }
            drop(ops);

            // Instances alone: the global barrier ahead of the first dispatch stands for
            // its pool and counts barrier.
            let (mut list, log) = mock_host_list();
            list.pending_barriers = crate::barriers::Pending::with_deferred(deferred);
            let mut wait = super::PassWait::default();
            for (i, at) in [100u64, 200].into_iter().enumerate() {
                record_instance_pre_barrier(&list, &mut wait, [100u64, 200][..i].iter().copied(), at, &pool, &counts);
            }
            list.close();
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            let expected: &[MockListPixOp] = if deferred {
                &[MockListPixOp::UavBarrier(0), MockListPixOp::Close]
            } else {
                &[
                    MockListPixOp::UavBarrier(0),
                    MockListPixOp::UavBarrier(pool_ptr),
                    MockListPixOp::UavBarrier(counts_ptr),
                    MockListPixOp::Close,
                ]
            };
            assert_eq!(ops.as_slice(), expected, "deferred {deferred}");
        }
    }

    #[test]
    fn pass_wait_follows_a_pending_deferred_rt_barrier() {
        let (mut list, log) = mock_host_list();
        list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        crate::barriers::begin_rt(&list, false, [(0x1000, 0x2000)].into_iter());
        assert!(super::PassWait::default().before_pass(&list));
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        // rt_before, the batch's post barrier drained, then the pass's barrier.
        assert_eq!(ops.len(), 4, "{ops:?}");
        assert!(matches!(ops[0], MockListPixOp::Global(_)));
        assert!(matches!(ops[1], MockListPixOp::Global(_)));
        assert_ne!(ops[0], ops[1]);
        assert_eq!(ops[2..], [MockListPixOp::UavBarrier(0), MockListPixOp::Close]);
    }

    #[test]
    fn instance_array_barriers_off_emits_pool_and_counts_uav_every_dispatch_and_on_batches_instance_wait() {
        let pool = mock_resource();
        let counts = mock_resource();
        let pool_ptr = pool.as_raw() as usize;
        let counts_ptr = counts.as_raw() as usize;

        // Default OFF: targeted [pool, counts] UAV barrier before every instance dispatch.
        let (off_list, off_log) = mock_host_list();
        let arrays = [100u64, 200, 100];
        for (i, &at) in arrays.iter().enumerate() {
            record_instance_pre_barrier(&off_list, &mut decoded(), arrays[..i].iter().copied(), at, &pool, &counts);
        }
        off_list.close();
        off_log.assert_no_failures();
        assert_eq!(
            off_log.ops.lock().unwrap().as_slice(),
            &[
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(counts_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(counts_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(counts_ptr),
                MockListPixOp::Close,
            ]
        );

        // Opt-in ON: compute global instance_wait only at group start, array repeat, and 64-array boundary.
        let (mut on_list, on_log) = mock_host_list();
        on_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        let limit = crate::barriers::MAX_RT_RANGES;
        let mut seq: Vec<u64> = (0..limit as u64).collect();
        seq.push(5); // repeats an array in the first 64-array group
        seq.push(999); // crosses the 64-array group boundary (previous.len() == 65 -> wait after next reset)
        for (i, &at) in seq.iter().enumerate() {
            record_instance_pre_barrier(&on_list, &mut decoded(), seq[..i].iter().copied(), at, &pool, &counts);
        }
        on_list.close();
        on_log.assert_no_failures();
        let ops = on_log.ops.lock().unwrap();
        let expected_wait = MockListPixOp::Global(crate::barriers::Global {
            sync: [D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32; 2],
            access: [
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32,
                (D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS).0 as u32,
            ],
        });
        // Waits fire at index 0 (first dispatch), index `limit` (repeat of 5? No: limit is index 64 -> 64 % 64 == 0,
        // wait at i=0, i=limit (64) where seq[64]=5 repeats 5 AND i % 64 == 0). Use non-aligned repeat to verify both.
        assert_eq!(ops.as_slice(), &[expected_wait.clone(), expected_wait, MockListPixOp::Close]);

        let (mut on_repeat_list, on_repeat_log) = mock_host_list();
        on_repeat_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        let seq_repeat = [10u64, 20, 30, 20, 40];
        for (i, &at) in seq_repeat.iter().enumerate() {
            record_instance_pre_barrier(
                &on_repeat_list,
                &mut decoded(),
                seq_repeat[..i].iter().copied(),
                at,
                &pool,
                &counts,
            );
        }
        on_repeat_list.close();
        on_repeat_log.assert_no_failures();
        let repeat_ops = on_repeat_log.ops.lock().unwrap();
        assert_eq!(repeat_ops.len(), 3, "expected waits only at index 0 and repeat index 3: {repeat_ops:?}");
    }

    #[test]
    fn barrier_compiler_scopes_deferred_structure_copy_after_pending_build() {
        let (mut list, log) = mock_host_list();
        list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        list.pending_barriers.compiler = true;
        let (src, dst, pool) = (mock_resource(), mock_resource(), mock_resource());
        crate::barriers::begin_rt(&list, false, [(1, 2)].into_iter());
        record_structure_copy_before_with_wine(
            &list,
            &src,
            &dst,
            &pool,
            true,
            false,
            [(3, 4)].into_iter(),
            false,
        );
        record_structure_copy_after_with_wine(&list, &dst, &pool, true, false);
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert!(matches!(ops[..2], [MockListPixOp::Global(_), MockListPixOp::Global(_)]));
        assert_eq!(
            &ops[2..],
            &[
                MockListPixOp::UavBarrier(src.as_raw() as usize),
                MockListPixOp::UavBarrier(dst.as_raw() as usize),
                MockListPixOp::UavBarrier(pool.as_raw() as usize),
                MockListPixOp::UavBarrier(dst.as_raw() as usize),
                MockListPixOp::UavBarrier(pool.as_raw() as usize),
                MockListPixOp::Close,
            ]
        );

        // Under Wine, explicit COPY_RTAS enhanced ordering is preserved.
        let (mut wine_list, wine_log) = mock_host_list();
        wine_list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        wine_list.pending_barriers.compiler = true;
        record_structure_copy_before_with_wine(
            &wine_list,
            &src,
            &dst,
            &pool,
            true,
            false,
            [(3, 4)].into_iter(),
            true,
        );
        record_structure_copy_after_with_wine(&wine_list, &dst, &pool, true, true);
        wine_list.close();
        wine_log.assert_no_failures();
        let wine_ops = wine_log.ops.lock().unwrap();
        assert!(matches!(
            wine_ops.as_slice(),
            [MockListPixOp::Global(_), MockListPixOp::Global(_), MockListPixOp::Close]
        ));
    }

    #[test]
    fn structure_copy_barriers_off_uses_legacy_uav_and_wine_only_waits_and_on_uses_enhanced() {
        let from = mock_resource();
        let dest = mock_resource();
        let pool = mock_resource();
        let from_ptr = from.as_raw() as usize;
        let dest_ptr = dest.as_raw() as usize;
        let pool_ptr = pool.as_raw() as usize;

        // 1. Default OFF + Windows: targeted legacy UAV barriers only (deduplicating from==dest when equal).
        let (off_win, off_win_log) = mock_host_list();
        record_structure_copy_before_with_wine(
            &off_win,
            &from,
            &dest,
            &pool,
            true,
            false,
            [(0x1000, 0x1100)].into_iter(),
            false,
        );
        record_structure_copy_after_with_wine(&off_win, &dest, &pool, true, false);
        record_structure_copy_before_with_wine(
            &off_win,
            &from,
            &from,
            &pool,
            false,
            false,
            [(0x2000, 0x2100)].into_iter(),
            false,
        );
        record_structure_copy_after_with_wine(&off_win, &from, &pool, false, false);
        off_win.close();
        off_win_log.assert_no_failures();
        assert_eq!(
            off_win_log.ops.lock().unwrap().as_slice(),
            &[
                MockListPixOp::UavBarrier(from_ptr),
                MockListPixOp::UavBarrier(dest_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(dest_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(from_ptr),
                MockListPixOp::UavBarrier(from_ptr),
                MockListPixOp::Close,
            ]
        );

        // 2. Default OFF + Wine: exact main Wine-only StructureCopyBefore / StructureCopyAfter around legacy UAVs.
        let (off_wine, off_wine_log) = mock_host_list();
        record_structure_copy_before_with_wine(
            &off_wine,
            &from,
            &dest,
            &pool,
            true,
            false,
            [(0x1000, 0x1100)].into_iter(),
            true,
        );
        record_structure_copy_after_with_wine(&off_wine, &dest, &pool, true, true);
        off_wine.close();
        off_wine_log.assert_no_failures();
        let expected_wine_before = MockListPixOp::Global(crate::barriers::Global {
            sync: [
                (D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                    | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE)
                    .0 as u32,
                D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32,
            ],
            access: [
                D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32,
                D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32,
            ],
        });
        let expected_wine_after = MockListPixOp::Global(crate::barriers::Global {
            sync: [
                (D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                    | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE)
                    .0 as u32,
                D3D12_BARRIER_SYNC_ALL.0 as u32,
            ],
            access: [
                D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32,
                D3D12_BARRIER_ACCESS_COMMON.0 as u32,
            ],
        });
        assert_eq!(
            off_wine_log.ops.lock().unwrap().as_slice(),
            &[
                expected_wine_before,
                MockListPixOp::UavBarrier(from_ptr),
                MockListPixOp::UavBarrier(dest_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                MockListPixOp::UavBarrier(dest_ptr),
                MockListPixOp::UavBarrier(pool_ptr),
                expected_wine_after,
                MockListPixOp::Close,
            ]
        );

        // 3. Opt-in ON + Windows: enhanced begin_rt coalesces disjoint copies behind one post barrier at close.
        let (mut on_win, on_win_log) = mock_host_list();
        on_win.pending_barriers = crate::barriers::Pending::with_deferred(true);
        record_structure_copy_before_with_wine(
            &on_win,
            &from,
            &dest,
            &pool,
            false,
            false,
            [(0x1000, 0x1100)].into_iter(),
            false,
        );
        record_structure_copy_after_with_wine(&on_win, &dest, &pool, false, false);
        record_structure_copy_before_with_wine(
            &on_win,
            &from,
            &dest,
            &pool,
            false,
            false,
            [(0x2000, 0x2100)].into_iter(),
            false,
        );
        record_structure_copy_after_with_wine(&on_win, &dest, &pool, false, false);
        assert_eq!(on_win_log.ops.lock().unwrap().len(), 1);
        on_win.close();
        on_win_log.assert_no_failures();
        let on_win_ops = on_win_log.ops.lock().unwrap();
        assert_eq!(on_win_ops.len(), 3);
        assert!(matches!(on_win_ops[0], MockListPixOp::Global(_)));
        assert!(matches!(on_win_ops[1], MockListPixOp::Global(_)));
        assert_eq!(on_win_ops[2], MockListPixOp::Close);

        // 4. Opt-in ON + Wine: enhanced pair flushes immediately so copy-stage bits isolate each copy.
        let (mut on_wine, on_wine_log) = mock_host_list();
        on_wine.pending_barriers = crate::barriers::Pending::with_deferred(true);
        record_structure_copy_before_with_wine(
            &on_wine,
            &from,
            &dest,
            &pool,
            false,
            false,
            [(0x1000, 0x1100)].into_iter(),
            true,
        );
        record_structure_copy_after_with_wine(&on_wine, &dest, &pool, false, true);
        assert_eq!(on_wine_log.ops.lock().unwrap().len(), 2);
        on_wine.close();
        on_wine_log.assert_no_failures();
        let on_wine_ops = on_wine_log.ops.lock().unwrap();
        assert_eq!(on_wine_ops.len(), 3);
        assert!(matches!(on_wine_ops[0], MockListPixOp::Global(_)));
        assert!(matches!(on_wine_ops[1], MockListPixOp::Global(_)));
        assert_eq!(on_wine_ops[2], MockListPixOp::Close);
    }
}

/// What the recordings note for the order of ray-tracing work between the host queues
/// (`crate::host::meet_rt`).
#[cfg(test)]
mod queue_order_notes_tests {
    use std::sync::Arc;

    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    use super::{
        BuildNotes, Holds, Level, PageHolds, keep_holds_noting, note_instance_pass, note_structure_copy,
        note_top_bound, rt_id,
    };
    use crate::host::pix_test_support::{mock_host_list, mock_resource};
    use crate::host::{RtResource, rt_ordered_for_test};

    /// `resources` as a list's notes name them, in the order `rt_notes_for_test` gives.
    fn ids(resources: &[&ID3D12Resource]) -> Vec<RtResource> {
        let mut ids: Vec<RtResource> = resources.iter().map(|r| rt_id(r)).collect();
        ids.sort();
        ids
    }

    /// [`ids`] and the bottom levels, which sort behind every buffer.
    fn ids_and_bottoms(resources: &[&ID3D12Resource]) -> Vec<RtResource> {
        let mut ids = ids(resources);
        ids.push(RtResource::BottomLevels);
        ids
    }

    const TOP: Level = Level::Top;
    const BOTTOM: Level = Level::Bottom { positions: false };
    const BOTTOM_COPIED: Level = Level::Bottom { positions: true };

    fn holds_of(buffers: &[&ID3D12Resource]) -> Arc<Holds> {
        Arc::new(Holds {
            pages: vec![Arc::new(PageHolds {
                buffers: buffers.iter().map(|b| (*b).clone()).collect(),
                leases: Vec::new(),
                spans: Vec::new(),
            })],
        })
    }

    /// Switched off, a structure copy notes the one bare write it noted before resources were
    /// named, and what a top level holds notes nothing: no flag and no resource more. The
    /// same calls narrowed name each resource (the control).
    #[test]
    fn switched_off_a_copy_notes_a_bare_write_and_holds_note_nothing() {
        let [from, dest, pool, bottom] = std::array::from_fn(|_| mock_resource());
        let holds = holds_of(&[&bottom]);

        let (off, _log) = mock_host_list();
        note_structure_copy(&off, false, &from, &dest, Some(&pool), false);
        keep_holds_noting(&off, &holds, false);
        assert_eq!(off.rt_notes_for_test(), ([false, true, false, true], vec![], vec![]));

        let (on, _log) = mock_host_list();
        note_structure_copy(&on, true, &from, &dest, Some(&pool), false);
        keep_holds_noting(&on, &holds, true);
        assert_eq!(
            on.rt_notes_for_test(),
            ([true, true, false, false], ids(&[&from, &bottom]), ids_and_bottoms(&[&dest, &pool]))
        );
    }

    /// Two builds of one call into different buffers A and B at one name (a second rehydrate
    /// too large for the first's range of a slab): the record at the name is the second's
    /// when the builds are noted, so a look-up there names B twice and A never, though the
    /// first descriptor writes A. The notes come from the descriptors: a trace on the other
    /// queue through a top level that holds A is ordered against the call.
    #[test]
    fn builds_note_the_buffers_their_descriptors_write() {
        let [a, b, scratch, pool, top, elsewhere] = std::array::from_fn(|_| mock_resource());
        let (tracing, _log) = mock_host_list();
        tracing.note_rt_resources(&[rt_id(&top)], &[]);
        keep_holds_noting(&tracing, &holds_of(&[&a]), true);

        // What the look-up noted (the fault): the trace is not ordered behind the build into A.
        let (looked_up, _log) = mock_host_list();
        looked_up.note_rt_resources(&[], &[rt_id(&b), rt_id(&b), rt_id(&scratch)]);
        assert!(!rt_ordered_for_test(&[&looked_up], &[&tracing], true));

        let mut notes = BuildNotes::default();
        notes.desc(rt_id(&a), None, false, BOTTOM);
        notes.desc(rt_id(&b), None, false, BOTTOM);
        let (built, _log) = mock_host_list();
        notes.note(&built, Some(rt_id(&scratch)), rt_id(&pool));
        assert_eq!(
            built.rt_notes_for_test(),
            ([false, true, false, false], vec![], ids_and_bottoms(&[&a, &b, &scratch]))
        );
        assert!(rt_ordered_for_test(&[&built], &[&tracing], true));

        // The narrowing itself stands: a trace that names none of the call's buffers is not
        // ordered, and is whenever the order is not narrowed.
        let (apart, _log) = mock_host_list();
        apart.note_rt_resources(&[rt_id(&elsewhere)], &[]);
        assert!(!rt_ordered_for_test(&[&built], &[&apart], true));
        assert!(rt_ordered_for_test(&[&built], &[&apart], false));
    }

    /// The title's scratch is not named, so a call that uses it is a write of unknown
    /// resources: ordered against every trace, as before the narrowing. Kept indices and the
    /// pool are named with the descriptors that use them.
    #[test]
    fn builds_with_title_scratch_stay_unknown_and_indices_and_pool_are_named() {
        let [block, indices, pool, elsewhere] = std::array::from_fn(|_| mock_resource());
        let (apart, _log) = mock_host_list();
        apart.note_rt_resources(&[rt_id(&elsewhere)], &[]);

        let mut title = BuildNotes::default();
        title.desc(rt_id(&block), Some(rt_id(&indices)), true, BOTTOM_COPIED);
        title.desc(rt_id(&block), Some(rt_id(&indices)), true, BOTTOM);
        let (updates, _log) = mock_host_list();
        title.note(&updates, None, rt_id(&pool));
        assert_eq!(
            updates.rt_notes_for_test(),
            ([false, true, false, true], vec![], ids_and_bottoms(&[&block, &indices, &pool]))
        );
        assert!(rt_ordered_for_test(&[&updates], &[&apart], true));

        // A call with the layer's scratch and no positions names neither the pool nor more.
        let mut own = BuildNotes::default();
        own.desc(rt_id(&block), None, false, BOTTOM);
        let (rehydrate, _log) = mock_host_list();
        own.note(&rehydrate, None, rt_id(&pool));
        assert_eq!(rehydrate.rt_notes_for_test(), ([false, true, false, false], vec![], ids_and_bottoms(&[&block])));
        assert!(!rt_ordered_for_test(&[&rehydrate], &[&apart], true));
    }

    /// A call of top levels only copies no positions, so its builds do not name the pool,
    /// but its instance passes wrote it. One pass wrote top level A's instance array and A's
    /// build was refused afterwards; top level B was built. A trace of A recorded on the
    /// other queue reads that array: it is ordered against the call by the pass's own note,
    /// also when the call ends after the pass with no build at all. Switched off the pass
    /// notes nothing, as before the narrowing.
    #[test]
    fn an_instance_pass_orders_its_list_against_traces_whatever_follows_it() {
        let [pool, counts, top_a, top_b, scratch, bottoms] = std::array::from_fn(|_| mock_resource());
        let (tracing, _log) = mock_host_list();
        note_top_bound(&tracing, &top_a, &pool, &counts);
        keep_holds_noting(&tracing, &holds_of(&[&bottoms]), true);
        assert_eq!(
            tracing.rt_notes_for_test(),
            ([true, false, false, false], ids_and_bottoms(&[&top_a, &pool, &counts, &bottoms]), vec![])
        );

        let mut b_built = BuildNotes::default();
        b_built.desc(rt_id(&top_b), None, false, TOP);

        // The builds' notes alone (the fault): the trace of A is not ordered behind the pass.
        let (builds_only, _log) = mock_host_list();
        b_built.note(&builds_only, Some(rt_id(&scratch)), rt_id(&pool));
        assert!(!rt_ordered_for_test(&[&builds_only], &[&tracing], true));

        let (call, _log) = mock_host_list();
        note_instance_pass(&call, true, &pool, &counts);
        b_built.note(&call, Some(rt_id(&scratch)), rt_id(&pool));
        assert_eq!(
            call.rt_notes_for_test(),
            ([false, true, false, false], vec![], ids(&[&pool, &counts, &top_b, &scratch]))
        );
        assert!(rt_ordered_for_test(&[&call], &[&tracing], true));

        // The call ends after the pass: no build is noted, the pass is.
        let (pass_only, _log) = mock_host_list();
        note_instance_pass(&pass_only, true, &pool, &counts);
        assert_eq!(pass_only.rt_notes_for_test(), ([false, true, false, false], vec![], ids(&[&pool, &counts])));
        assert!(rt_ordered_for_test(&[&pass_only], &[&tracing], true));

        let (off, _log) = mock_host_list();
        note_instance_pass(&off, false, &pool, &counts);
        assert_eq!(off.rt_notes_for_test(), ([false; 4], vec![], vec![]));
    }

    /// A copy with no positions to copy does not name the pool.
    #[test]
    fn a_copy_without_positions_leaves_the_pool_out() {
        let [from, dest] = std::array::from_fn(|_| mock_resource());
        let (list, _log) = mock_host_list();
        note_structure_copy(&list, true, &from, &dest, None, true);
        assert_eq!(list.rt_notes_for_test(), ([true, true, false, false], ids(&[&from]), ids(&[&dest])));
    }

    /// A list that traces is recorded with the bottom levels its top level held at the bind,
    /// and runs with those the top level names then: a rebuild in place, by a list sent in
    /// between, can name a bottom level in a slab made since. A rehydrate into that slab
    /// that copies no positions (no room in the pool) names no buffer the trace's list named,
    /// yet the trace may reach it: every bottom-level write is ordered against every trace.
    /// What writes no bottom level and none of the trace's buffers still runs beside it.
    #[test]
    fn a_trace_is_ordered_against_every_bottom_level_write() {
        let [top, held_slab, new_slab, pool, counts, other_top, other_block] =
            std::array::from_fn(|_| mock_resource());
        let (tracing, _log) = mock_host_list();
        note_top_bound(&tracing, &top, &pool, &counts);
        keep_holds_noting(&tracing, &holds_of(&[&held_slab]), true);

        // The buffers alone (the fault): the rehydrate is not ordered against the trace.
        let (buffers_only, _log) = mock_host_list();
        buffers_only.note_rt_resources(&[], &[rt_id(&new_slab)]);
        assert!(!rt_ordered_for_test(&[&buffers_only], &[&tracing], true));

        let mut notes = BuildNotes::default();
        notes.desc(rt_id(&new_slab), None, false, BOTTOM);
        let (rehydrate, _log) = mock_host_list();
        notes.note(&rehydrate, None, rt_id(&pool));
        assert!(rt_ordered_for_test(&[&rehydrate], &[&tracing], true));

        // A copy of a bottom level whose source has no copy of its positions.
        let (copy, _log) = mock_host_list();
        note_structure_copy(&copy, true, &new_slab, &other_block, None, false);
        assert!(rt_ordered_for_test(&[&copy], &[&tracing], true));

        // A clone of another top level, one with no instance array: not ordered against the
        // trace, nor against the rehydrate.
        let (clone, _log) = mock_host_list();
        note_structure_copy(&clone, true, &other_top, &other_block, None, true);
        assert!(!rt_ordered_for_test(&[&clone], &[&tracing], true));
        assert!(!rt_ordered_for_test(&[&clone], &[&rehydrate], true));
        assert!(rt_ordered_for_test(&[&clone], &[&tracing], false));
    }

    /// The buffers a top level holds are noted at the list's first sight of the set, with the
    /// hold, and both last until the list is reset: a second bind adds nothing and loses
    /// nothing.
    #[test]
    fn what_a_top_level_holds_is_noted_once_a_list() {
        let [slab, block, other] = std::array::from_fn(|_| mock_resource());
        let holds = Arc::new(Holds {
            pages: vec![
                Arc::new(PageHolds {
                    buffers: vec![slab.clone(), block.clone()],
                    leases: Vec::new(),
                    spans: Vec::new(),
                }),
                Arc::new(PageHolds {
                    buffers: vec![block.clone(), other.clone()],
                    leases: Vec::new(),
                    spans: Vec::new(),
                }),
            ],
        });
        let (list, _log) = mock_host_list();
        keep_holds_noting(&list, &holds, true);
        let first = list.rt_notes_for_test();
        assert_eq!(first, ([true, false, false, false], ids(&[&slab, &block, &other]), vec![]));
        keep_holds_noting(&list, &holds, true);
        assert_eq!(list.rt_notes_for_test(), first);
    }
}

#[cfg(test)]
mod batched_read_tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{
        Described, Header, POST_BUILD_ACTIVE_BYTES, RawBuildDesc, RawBuildDescPrefix, RawGeometryDesc,
        RawInputsHeader, RawPostBuildDesc, RawRehydrateDesc, Refusal, decode_build_prefix_bytes,
        decode_geometry, decode_geometry_bytes, decode_header, decode_header_bytes,
        decode_post_build_entry, decode_rehydrate_bytes, describe, describe_with,
        for_each_geometry_desc, for_each_geometry_desc_with, header, post_asks_from,
        post_asks_from_with, read_build_batch_with, read_rehydrate_batch_with,
    };

    #[test]
    fn short_build_batches_keep_order_and_unreadable_scratch_slots_inline() {
        for count in [0, 1, 16, 17, 64] {
            let input = |i| if i % 3 == 0 { 0 } else { 0x1000 * (i as u64 + 1) };
            let scratches = super::collect_build_scratches((0..count).map(input));
            let expected: Vec<_> = (0..count).map(input).collect();
            assert_eq!(scratches.as_slice(), expected.as_slice());
            assert_eq!(scratches.spilled(), count > 16);
        }
    }

    fn bounded_reader<'a>(base: u64, backing: &'a [u8]) -> impl FnMut(u64, &mut [u8]) -> bool + 'a {
        move |at, dst| {
            let Some(off) = at.checked_sub(base) else { return false };
            let Ok(off) = usize::try_from(off) else { return false };
            let Some(end) = off.checked_add(dst.len()) else { return false };
            let Some(src) = backing.get(off..end) else { return false };
            dst.copy_from_slice(src);
            true
        }
    }

    fn legacy_decode_header(bytes: &[u8]) -> Result<Header, Refusal> {
        let r32 = |off: usize| -> Option<u32> {
            let s = bytes.get(off..off + 4)?;
            Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        };
        let r64 = |off: usize| -> Option<u64> {
            let s = bytes.get(off..off + 8)?;
            Some(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
        };
        let (Some(kind), Some(flags), Some(count), Some(layout), Some(descs)) =
            (r32(0), r32(4), r32(8), r32(12), r64(16))
        else {
            return Err(Refusal::Unreadable);
        };
        if count > 0 && layout != 0 {
            return Err(Refusal::Layout);
        }
        Ok(Header { top: kind == 0, flags: flags & 0x3F, count, descs })
    }

    fn assert_described_eq(a: &Described, b: &Described) {
        assert_eq!(a.index_format, b.index_format);
        assert_eq!(a.vertex_format, b.vertex_format);
        assert_eq!(a.transform, b.transform);
        assert_eq!(a.indices, b.indices);
        assert_eq!(a.vertices, b.vertices);
        assert_eq!(a.ib, b.ib);
        assert_eq!(a.vb, b.vb);
        assert_eq!(a.stride, b.stride);
        assert_eq!(a.swap, b.swap);
        assert_eq!(a.desc.Type, b.desc.Type);
        assert_eq!(a.desc.Flags, b.desc.Flags);
        // SAFETY: `decode_geometry` always populates the `Triangles` union arm.
        let (ta, tb) = unsafe { (a.desc.Anonymous.Triangles, b.desc.Anonymous.Triangles) };
        assert_eq!(ta.Transform3x4, tb.Transform3x4);
        assert_eq!(ta.IndexFormat, tb.IndexFormat);
        assert_eq!(ta.VertexFormat, tb.VertexFormat);
        assert_eq!(ta.IndexCount, tb.IndexCount);
        assert_eq!(ta.VertexCount, tb.VertexCount);
        assert_eq!(ta.IndexBuffer, tb.IndexBuffer);
        assert_eq!(ta.VertexBuffer.StartAddress, tb.VertexBuffer.StartAddress);
        assert_eq!(ta.VertexBuffer.StrideInBytes, tb.VertexBuffer.StrideInBytes);
    }

    fn make_raw_geometry_bytes(
        kind: u32,
        flags: u32,
        transform: u64,
        index_format: u32,
        vertex_format: u32,
        indices: u32,
        vertices: u32,
        ib: u64,
        vb: u64,
        stride_word: u64,
    ) -> [u8; 56] {
        let mut buf = [0u8; 56];
        buf[0..4].copy_from_slice(&kind.to_le_bytes());
        buf[4..8].copy_from_slice(&flags.to_le_bytes());
        buf[8..16].copy_from_slice(&transform.to_le_bytes());
        buf[16..20].copy_from_slice(&index_format.to_le_bytes());
        buf[20..24].copy_from_slice(&vertex_format.to_le_bytes());
        buf[24..28].copy_from_slice(&indices.to_le_bytes());
        buf[28..32].copy_from_slice(&vertices.to_le_bytes());
        buf[32..40].copy_from_slice(&ib.to_le_bytes());
        buf[40..48].copy_from_slice(&vb.to_le_bytes());
        buf[48..56].copy_from_slice(&stride_word.to_le_bytes());
        buf
    }

    #[test]
    fn header_contiguous_read_matches_legacy_reads_across_valid_error_and_short_cases() {
        let cases = [
            // Top level with high title flag bits masked to 0x3F.
            (0u32, 0xFFFF_FF3Fu32, 128u32, 0u32, 0x0000_1234_5678_9ABCu64),
            // Bottom level with array layout.
            (1u32, 0x15u32, 17u32, 0u32, 0x0000_DEAD_BEEF_0000u64),
            // Count == 0 ignores non-zero layout.
            (1u32, 0x04u32, 0u32, 1u32, 0u64),
            // Count > 0 with non-zero layout -> Refusal::Layout.
            (0u32, 0x01u32, 4u32, 1u32, 0x1000u64),
        ];
        for (kind, flags, count, layout, descs) in cases {
            let mut raw_bytes = [0u8; 24];
            raw_bytes[0..4].copy_from_slice(&kind.to_le_bytes());
            raw_bytes[4..8].copy_from_slice(&flags.to_le_bytes());
            raw_bytes[8..12].copy_from_slice(&count.to_le_bytes());
            raw_bytes[12..16].copy_from_slice(&layout.to_le_bytes());
            raw_bytes[16..24].copy_from_slice(&descs.to_le_bytes());

            let expected = legacy_decode_header(&raw_bytes);
            assert_eq!(decode_header_bytes(&raw_bytes), expected);

            let raw_struct = RawInputsHeader { kind, flags, count, layout, descs };
            assert_eq!(decode_header(raw_struct), expected);
            assert_eq!(header(&raw_struct as *const RawInputsHeader as usize as u64), expected);
        }

        // Null pointer and every short slice 0..24 fail with Refusal::Unreadable.
        assert_eq!(header(0), Err(Refusal::Unreadable));
        let full = [0u8; 24];
        for short in 0..24 {
            assert_eq!(decode_header_bytes(&full[..short]), Err(Refusal::Unreadable));
            assert_eq!(legacy_decode_header(&full[..short]), Err(Refusal::Unreadable));
        }
    }

    #[test]
    fn geometry_contiguous_read_matches_field_offsets_and_error_precedence() {
        let stand_in = 0x0000_0000_CAFE_0000u64;

        // Quantised positions (format 16 -> R32G32B32_FLOAT, stride 12) + packed indices
        // (format 53 -> R16_UINT, count rounded down to multiple of 3) + corner swap bit 15.
        let raw_bytes = make_raw_geometry_bytes(
            0,
            0xFFFF_FF03, // masked to & 3
            0x0000_0010_0000_1000,
            53,
            16,
            101, // 101 / 3 * 3 == 99
            42,
            0x0000_0020_0000_2000,
            0x0000_0030_0000_3000,
            0xFFFF_8008, // stride = 8 (aligned to 4), swap = true
        );
        let by_bytes = decode_geometry_bytes(&raw_bytes, stand_in).expect("valid quantised+packed geometry");
        let by_mem = describe(raw_bytes.as_ptr() as usize as u64, stand_in).expect("live memory read");
        assert_described_eq(&by_bytes, &by_mem);
        assert_eq!(by_bytes.stride, 8);
        assert!(by_bytes.swap);
        assert_eq!(by_bytes.desc.Flags, D3D12_RAYTRACING_GEOMETRY_FLAGS(3));
        // SAFETY: triangles arm.
        let tri = unsafe { by_bytes.desc.Anonymous.Triangles };
        assert_eq!(tri.Transform3x4, stand_in);
        assert_eq!(tri.IndexFormat, DXGI_FORMAT_R16_UINT);
        assert_eq!(tri.VertexFormat, DXGI_FORMAT_R32G32B32_FLOAT);
        assert_eq!(tri.IndexCount, 99);
        assert_eq!(tri.VertexCount, 42);
        assert_eq!(tri.IndexBuffer, stand_in);
        assert_eq!(tri.VertexBuffer.StartAddress, stand_in);
        assert_eq!(tri.VertexBuffer.StrideInBytes, 12);

        // Non-indexed R32G32B32_FLOAT (format 6), zero transform and zero vertices.
        let plain_bytes = make_raw_geometry_bytes(0, 1, 0, 0, 6, 0, 0, 0, 0x4000, 16);
        let plain = decode_geometry_bytes(&plain_bytes, stand_in).expect("valid empty plain geometry");
        assert!(!plain.swap);
        assert_eq!(plain.stride, 16);
        // SAFETY: triangles arm.
        let ptri = unsafe { plain.desc.Anonymous.Triangles };
        assert_eq!(ptri.Transform3x4, 0);
        assert_eq!(ptri.IndexFormat, DXGI_FORMAT_UNKNOWN);
        assert_eq!(ptri.VertexFormat, DXGI_FORMAT_R32G32B32_FLOAT);
        assert_eq!(ptri.IndexBuffer, 0);
        assert_eq!(ptri.VertexBuffer.StartAddress, 0);
        assert_eq!(ptri.VertexBuffer.StrideInBytes, 16);

        // Refusal cases match legacy checks.
        let proc_bytes = make_raw_geometry_bytes(1, 0, 0, 0, 6, 0, 3, 0, 0, 12);
        assert!(matches!(decode_geometry_bytes(&proc_bytes, stand_in), Err(Refusal::Procedural)));
        // Procedural error precedence preserved even on a short slice (>= 4 bytes).
        assert!(matches!(decode_geometry_bytes(&proc_bytes[..4], stand_in), Err(Refusal::Procedural)));
        assert!(matches!(decode_geometry_bytes(&proc_bytes[..3], stand_in), Err(Refusal::Unreadable)));

        let bad_vfmt = make_raw_geometry_bytes(0, 0, 0, 0, 999, 0, 3, 0, 0, 12);
        assert!(matches!(decode_geometry_bytes(&bad_vfmt, stand_in), Err(Refusal::VertexFormat)));

        let bad_align = make_raw_geometry_bytes(0, 0, 0, 0, 6, 0, 3, 0, 0, 10); // comp=4, stride=10
        assert!(matches!(decode_geometry_bytes(&bad_align, stand_in), Err(Refusal::Alignment)));

        let bad_ifmt = make_raw_geometry_bytes(0, 0, 0, 99, 6, 3, 3, 0, 0, 12);
        assert!(matches!(decode_geometry_bytes(&bad_ifmt, stand_in), Err(Refusal::IndexFormat)));

        // Every short triangle slice 0..56 returns Refusal::Unreadable.
        for short in 0..56 {
            assert!(
                matches!(decode_geometry_bytes(&raw_bytes[..short], stand_in), Err(Refusal::Unreadable)),
                "short geometry len {short} must fail"
            );
        }
        assert!(matches!(describe(0, stand_in), Err(Refusal::Unreadable)));
    }

    #[test]
    fn for_each_geometry_desc_spans_multiple_64_entry_chunks_with_exact_parity() {
        let count = 135usize; // > 2 chunks of 64
        let raw_list: Vec<RawGeometryDesc> = (0..count)
            .map(|i| RawGeometryDesc {
                kind: 0,
                flags: (i as u32) & 3,
                transform: if i % 3 == 0 { 0x1000 + i as u64 } else { 0 },
                index_format: if i % 2 == 0 { 57 } else { 42 },
                vertex_format: 6,
                indices: (i as u32 + 1) * 3,
                vertices: (i as u32 + 1) * 3,
                ib: 0x2000 + (i as u64) * 64,
                vb: 0x3000 + (i as u64) * 128,
                stride_word: 12,
            })
            .collect();

        let stand_in = 0xABCD_0000u64;
        let mut collected = Vec::new();
        for_each_geometry_desc(raw_list.as_ptr() as usize as u64, count as u32, stand_in, |d| {
            collected.push(d);
            Ok(())
        })
        .expect("multi-chunk geometry batch succeeds");

        assert_eq!(collected.len(), count);
        for (i, d) in collected.iter().enumerate() {
            let expected = decode_geometry(raw_list[i], stand_in).unwrap();
            assert_described_eq(d, &expected);
        }
    }

    #[test]
    fn build_postbuild_and_rehydrate_layouts_match_offsets_and_reject_short_slices() {
        // 80-byte RawBuildDesc layout parity.
        let mut build_bytes = [0u8; 80];
        build_bytes[0x00..0x08].copy_from_slice(&0x1111_2222_3333_4444u64.to_le_bytes());
        build_bytes[0x08..0x0C].copy_from_slice(&1u32.to_le_bytes()); // kind = bottom
        build_bytes[0x0C..0x10].copy_from_slice(&0x05u32.to_le_bytes()); // flags
        build_bytes[0x10..0x14].copy_from_slice(&7u32.to_le_bytes()); // count
        build_bytes[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // layout
        build_bytes[0x18..0x20].copy_from_slice(&0x5555_6666_7777_8888u64.to_le_bytes()); // descs
        build_bytes[0x20..0x28].copy_from_slice(&0x9999_AAAA_BBBB_CCCCu64.to_le_bytes()); // source
        build_bytes[0x28..0x30].copy_from_slice(&0xDDDD_EEEE_0000_1000u64.to_le_bytes()); // scratch
        build_bytes[0x30..0x34].copy_from_slice(&2u32.to_le_bytes()); // post_count
        build_bytes[0x38..0x40].copy_from_slice(&0x0000_0000_FEED_F000u64.to_le_bytes()); // post_at

        let p = decode_build_prefix_bytes(&build_bytes).expect("valid 80-byte build desc");
        assert_eq!(p.dest, 0x1111_2222_3333_4444);
        assert_eq!(p.inputs.kind, 1);
        assert_eq!(p.inputs.flags, 0x05);
        assert_eq!(p.inputs.count, 7);
        assert_eq!(p.inputs.layout, 0);
        assert_eq!(p.inputs.descs, 0x5555_6666_7777_8888);
        assert_eq!(p.source, 0x9999_AAAA_BBBB_CCCC);
        assert_eq!(p.scratch, 0xDDDD_EEEE_0000_1000);
        assert_eq!(p.post_count, 2);
        assert_eq!(p.post_at, 0x0000_0000_FEED_F000);
        assert!(decode_build_prefix_bytes(&build_bytes[..63]).is_none());
        assert_eq!(size_of::<RawBuildDesc>(), 80);
        assert_eq!(size_of::<RawBuildDescPrefix>(), 64);

        // 16-byte post-build descriptor entry decoding (12 active bytes) and live batch read.
        let compact_kind = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32;
        let mut pb_entry = [0u8; 16];
        pb_entry[0..8].copy_from_slice(&0x0000_0001_0000_0200u64.to_le_bytes());
        pb_entry[8..12].copy_from_slice(&compact_kind.to_le_bytes());
        assert_eq!(decode_post_build_entry(&pb_entry), Some((0x0000_0001_0000_0200, compact_kind)));
        assert_eq!(
            decode_post_build_entry(&pb_entry[..POST_BUILD_ACTIVE_BYTES]),
            Some((0x0000_0001_0000_0200, compact_kind))
        );
        for short in 0..POST_BUILD_ACTIVE_BYTES {
            assert_eq!(decode_post_build_entry(&pb_entry[..short]), None);
        }

        let pb_array = [
            RawPostBuildDesc { dest: 0x1000, kind: compact_kind, _pad: 0xDEAD_BEEF },
            RawPostBuildDesc { dest: 0, kind: compact_kind, _pad: 0 }, // zero dest skipped
            RawPostBuildDesc { dest: 0x2000, kind: compact_kind, _pad: 0xCAFE_BABE },
        ];
        let asks = post_asks_from(pb_array.len() as u32, pb_array.as_ptr() as usize as u64);
        assert_eq!(asks, vec![0x1000, 0x2000]);
        assert!(post_asks_from(0, pb_array.as_ptr() as usize as u64).is_empty());
        assert!(post_asks_from(3, 0).is_empty());

        // 48-byte RawRehydrateDesc layout parity.
        let mut reh_bytes = [0u8; 48];
        reh_bytes[0x00..0x08].copy_from_slice(&0x0000_ABCD_0000_1234u64.to_le_bytes());
        reh_bytes[0x08..0x0C].copy_from_slice(&1u32.to_le_bytes());
        reh_bytes[0x0C..0x10].copy_from_slice(&0x24u32.to_le_bytes());
        reh_bytes[0x10..0x14].copy_from_slice(&3u32.to_le_bytes());
        reh_bytes[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
        reh_bytes[0x18..0x20].copy_from_slice(&0x0000_0000_8888_0000u64.to_le_bytes());
        let r = decode_rehydrate_bytes(&reh_bytes).expect("valid 48-byte rehydrate desc");
        assert_eq!(r.dest, 0x0000_ABCD_0000_1234);
        assert_eq!(
            decode_header(r.inputs),
            Ok(Header { top: false, flags: 0x24, count: 3, descs: 0x0000_0000_8888_0000 })
        );
        assert!(decode_rehydrate_bytes(&reh_bytes[..31]).is_none());
        assert_eq!(size_of::<RawRehydrateDesc>(), 48);
    }

    #[test]
    fn production_describe_with_and_chunk_fallback_preserve_procedural_precedence_and_order() {
        const BASE: u64 = 0x10_0000;
        let stand_in = 0xABCD_0000u64;
        let valid_bytes = make_raw_geometry_bytes(0, 1, 0, 57, 6, 3, 3, 0x2000, 0x3000, 12);
        let proc_bytes = make_raw_geometry_bytes(1, 0, 0, 0, 6, 0, 3, 0, 0, 12);

        // Production describe_with at page boundary: 4 readable bytes with kind=1 -> Procedural,
        // 3 readable bytes -> Unreadable; 55-byte valid triangle -> Unreadable.
        assert!(matches!(
            describe_with(BASE, stand_in, &mut bounded_reader(BASE, &proc_bytes[..4])),
            Err(Refusal::Procedural)
        ));
        assert!(matches!(
            describe_with(BASE, stand_in, &mut bounded_reader(BASE, &proc_bytes[..3])),
            Err(Refusal::Unreadable)
        ));
        assert!(matches!(
            describe_with(BASE, stand_in, &mut bounded_reader(BASE, &valid_bytes[..55])),
            Err(Refusal::Unreadable)
        ));

        // 3-entry chunk truncated at 56 + 4 bytes (entry 0 valid, entry 1 kind=1 4 bytes, entry 2 unreadable):
        // chunk read fails and per-entry fallback must visit entry 0 then stop on entry 1 with Procedural.
        let mut backing = Vec::with_capacity(60);
        backing.extend_from_slice(&valid_bytes);
        backing.extend_from_slice(&proc_bytes[..4]);
        let mut visited = 0usize;
        let res = for_each_geometry_desc_with(
            BASE,
            3,
            stand_in,
            &mut bounded_reader(BASE, &backing),
            |d| {
                visited += 1;
                assert_eq!(d.indices, 3);
                Ok(())
            },
        );
        assert_eq!(visited, 1);
        assert!(matches!(res, Err(Refusal::Procedural)));

        // Address overflow returns Err(Refusal::Unreadable) rather than wrapping around 0.
        let mut zero_reader = |_: u64, dst: &mut [u8]| {
            dst.fill(0);
            true
        };
        assert!(matches!(
            for_each_geometry_desc_with(u64::MAX - 16, 3, stand_in, &mut zero_reader, |_| Ok(())),
            Err(Refusal::Unreadable)
        ));
        assert!(matches!(
            for_each_geometry_desc_with(u64::MAX - 2, 1, stand_in, &mut zero_reader, |_| Ok(())),
            Err(Refusal::Unreadable)
        ));
    }

    #[test]
    fn production_build_rehydrate_and_postbuild_fallbacks_handle_page_boundaries() {
        const BASE: u64 = 0x20_0000;
        const POST_BASE: u64 = 0x30_0000;
        let compact_kind = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32;

        let make_build_entry = |dest: u64, kind: u32, count: u32, scratch: u64, post_count: u32, post_at: u64| {
            let mut b = [0u8; 80];
            b[0x00..0x08].copy_from_slice(&dest.to_le_bytes());
            b[0x08..0x0C].copy_from_slice(&kind.to_le_bytes());
            b[0x0C..0x10].copy_from_slice(&0x05u32.to_le_bytes());
            b[0x10..0x14].copy_from_slice(&count.to_le_bytes());
            b[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
            b[0x18..0x20].copy_from_slice(&0x5555_0000u64.to_le_bytes());
            b[0x28..0x30].copy_from_slice(&scratch.to_le_bytes());
            b[0x30..0x34].copy_from_slice(&post_count.to_le_bytes());
            b[0x38..0x40].copy_from_slice(&post_at.to_le_bytes());
            b
        };

        // Post-build batch of 2 entries truncated after 16 bytes (entry 0's 12 active bytes + 4 pad,
        // entry 1 unmapped): batch fails, per-entry 12-byte fallback recovers entry 0.
        let mut pb_backing = [0u8; 16];
        pb_backing[0..8].copy_from_slice(&0x9000_1000u64.to_le_bytes());
        pb_backing[8..12].copy_from_slice(&compact_kind.to_le_bytes());
        assert_eq!(
            post_asks_from_with(2, POST_BASE, &mut bounded_reader(POST_BASE, &pb_backing)),
            vec![0x9000_1000]
        );

        // Case A: 2 build entries where entry 1 ends right after its 64-byte RawBuildDescPrefix.
        let e0 = make_build_entry(0x1111_0000, 1, 4, 0xA000, 2, POST_BASE);
        let e1 = make_build_entry(0x2222_0000, 0, 2, 0xB000, 0, 0);
        let mut build_backing = Vec::with_capacity(144);
        build_backing.extend_from_slice(&e0);
        build_backing.extend_from_slice(&e1[..64]);
        let mut combined_reader = |at: u64, dst: &mut [u8]| -> bool {
            bounded_reader(BASE, &build_backing)(at, dst)
                || bounded_reader(POST_BASE, &pb_backing)(at, dst)
        };
        let (scratches, entries) = read_build_batch_with(BASE, 2, &mut combined_reader);
        assert_eq!(scratches.as_slice(), [0xA000, 0xB000]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 0);
        assert_eq!(entries[0].1, 0x1111_0000);
        assert_eq!(entries[0].2, Ok(Header { top: false, flags: 5, count: 4, descs: 0x5555_0000 }));
        assert_eq!(entries[0].3, vec![0x9000_1000]);
        assert_eq!(entries[1].0, 1);
        assert_eq!(entries[1].1, 0x2222_0000);
        assert_eq!(entries[1].2, Ok(Header { top: true, flags: 5, count: 2, descs: 0x5555_0000 }));
        assert!(entries[1].3.is_empty());

        // Case B: 32-byte partial prefix (dest + 24-byte inputs readable, post/scratch unreadable).
        let (scratches_short, entries_short) =
            read_build_batch_with(BASE, 1, &mut bounded_reader(BASE, &e0[..32]));
        assert_eq!(scratches_short.as_slice(), [0]);
        assert_eq!(entries_short.len(), 1);
        assert_eq!(entries_short[0].1, 0x1111_0000);
        assert_eq!(entries_short[0].2, Ok(Header { top: false, flags: 5, count: 4, descs: 0x5555_0000 }));
        assert!(entries_short[0].3.is_empty());

        // Rehydrate: 2 entries where entry 1 ends after 32 bytes (dest + 24-byte inputs, _tail unmapped).
        const REH_BASE: u64 = 0x40_0000;
        let make_reh_entry = |dest: u64, count: u32| {
            let mut r = [0u8; 48];
            r[0x00..0x08].copy_from_slice(&dest.to_le_bytes());
            r[0x08..0x0C].copy_from_slice(&1u32.to_le_bytes());
            r[0x0C..0x10].copy_from_slice(&0x24u32.to_le_bytes());
            r[0x10..0x14].copy_from_slice(&count.to_le_bytes());
            r[0x18..0x20].copy_from_slice(&0x8888_0000u64.to_le_bytes());
            r
        };
        let r0 = make_reh_entry(0xCAFE_0000, 3);
        let r1 = make_reh_entry(0xBEEF_0000, 9);
        let mut reh_backing = Vec::with_capacity(80);
        reh_backing.extend_from_slice(&r0);
        reh_backing.extend_from_slice(&r1[..32]);
        let reh = read_rehydrate_batch_with(REH_BASE, 2, &mut bounded_reader(REH_BASE, &reh_backing));
        assert_eq!(
            reh,
            vec![
                (0, REH_BASE, 0xCAFE_0000, Ok(Header { top: false, flags: 0x24, count: 3, descs: 0x8888_0000 })),
                (1, REH_BASE + 48, 0xBEEF_0000, Ok(Header { top: false, flags: 0x24, count: 9, descs: 0x8888_0000 })),
            ]
        );
    }
}

#[cfg(test)]
mod top_lease_tests {
    use super::*;
    use crate::host::pix_test_support::{mock_host_list, mock_resource};

    fn seed() {
        // A sentinel keeps the mock slab from retiring a host resource.
        slabs().by_id.insert(
            0,
            Slab { resource: mock_resource(), sparse: None, gpu: 1 << 40, len: SLAB, free: Runs::new(SLAB), used: 256 },
        );
    }

    fn take() -> (Option<Arc<Lease>>, ID3D12Resource) {
        let (lease, resource) = Lease::take(4096).expect("mock slab has room");
        (Some(Arc::new(lease)), resource)
    }

    #[test]
    fn prebuilt_sparse_enables_only_recognized_on_words() {
        use std::ffi::OsStr;
        for value in ["1", "on", "true", "yes", " YES ", "\"1\""] {
            assert!(sparse_prebuilt_value(Some(OsStr::new(value))), "{value:?}");
        }
        for value in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"),
            Some("0 "), Some("\"0\""), Some("maybe"), Some("2"), Some("disabled"),
        ] {
            assert!(!sparse_prebuilt_value(value.map(OsStr::new)), "{value:?}");
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let value = std::ffi::OsString::from_wide(&[0x31, 0xD800]);
            assert!(!sparse_prebuilt_value(Some(&value)), "invalid UTF-16 must stay off");
        }
    }

    #[test]
    fn prebuilt_sparse_backing_failure_returns_range_and_span_lives_with_lease() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "prebuilt_sparse_backing_failure_returns_range_and_span_lives_with_lease",
            &[],
            || {
                seed();
                let (lease, _) = Lease::take(4096).expect("mock slab has room");
                let at = lease.at;
                assert!(lease.with_backing(|offset, len| {
                    assert_eq!((offset, len), (at, 4096));
                    None
                }).is_none());
                let (lease, _) = Lease::take(4096).expect("range returns after failure");
                assert_eq!(lease.at, at);
                let (span, weak) = Span::unregistered();
                let lease = Arc::new(lease.with_backing(|_, _| Some(span)).expect("mock tile span"));
                let list_holder = lease.clone();
                drop(lease);
                assert_eq!(weak.strong_count(), 1);
                drop(list_holder);
                assert_eq!(weak.strong_count(), 0);
                assert_eq!(take().0.as_ref().unwrap().at, at);
            },
        );
    }

    /// The older slab is of tiles and has room, but no memory can be had for them (its buffer
    /// is in no registry): the structure lies in the slab with memory of its own, and the room
    /// asked for in the first is free again.
    #[test]
    fn prebuilt_range_without_tiles_lies_in_a_slab_with_memory_of_its_own() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "prebuilt_range_without_tiles_lies_in_a_slab_with_memory_of_its_own",
            &[("LARP_RT_SPARSE_PREBUILT", "1")],
            || {
                let (_span, tiles) = Span::unregistered();
                let slab = |sparse, gpu| Slab {
                    resource: mock_resource(),
                    sparse,
                    gpu,
                    len: SLAB,
                    free: Runs::new(SLAB),
                    // (a sentinel, as in `seed`)
                    used: 256,
                };
                {
                    let mut s = slabs();
                    s.by_id.insert(0, slab(tiles.upgrade(), 1 << 40));
                    s.by_id.insert(1, slab(None, 2 << 40));
                }
                let (first, _) = Lease::take(4096).expect("the slab with memory has room");
                let (second, _) = Lease::take(4096).expect("and room for another");
                for lease in [&first, &second] {
                    assert_eq!(lease.slab, 1);
                    assert!(lease._span.is_none());
                }
                assert_ne!(first.at, second.at);
                {
                    let s = slabs();
                    assert_eq!((s.by_id[&0].used, s.by_id[&1].used), (256, 256 + 2 * 4096));
                    assert_eq!((s.leases, s.leased), (2, 2 * 4096));
                }
                // (a statement of its own: the range's drop takes the lock again)
                let wide = slabs().existing(SLAB_OWN, true);
                assert_eq!(wide.expect("the first slab's room is free again").lease.at, 0);
            },
        );
    }

    #[test]
    fn prebuilt_top_range_lives_through_direct_binding() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "prebuilt_top_range_lives_through_direct_binding",
            &[],
            || {
                seed();
                let (owner, resource) = take();
                let lease = owner.as_ref().unwrap();
                let at = lease.at;
                let weak = Arc::downgrade(lease);
                let (direct, _log) = mock_host_list();
                keep_storage(&direct, &resource, &owner, &None);
                keep_storage(&direct, &resource, &owner, &None);
                drop(owner);
                assert_eq!(weak.strong_count(), 1, "a direct binding keeps its own range once");
                let (other, _) = take();
                assert_ne!(other.as_ref().unwrap().at, at, "the recorded list still owns its range");
                drop(other);
                drop(direct);
                assert_eq!(weak.strong_count(), 0, "the range returns when the list is gone");
                assert_eq!(take().0.as_ref().unwrap().at, at, "the range can be handed out again");
            },
        );
    }

    #[test]
    fn prebuilt_top_range_lives_through_heap_view_and_binding() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "prebuilt_top_range_lives_through_heap_view_and_binding",
            &[],
            || {
                seed();
                let (owner, resource) = take();
                let lease = owner.as_ref().unwrap();
                let (gpu, at) = (lease.gpu, lease.at);
                let weak = Arc::downgrade(lease);
                let built = Shown::new(&resource, gpu, &owner, &None, &None);
                let slot = built.clone();
                drop(owner);
                drop(built);
                assert_eq!(weak.strong_count(), 1, "a view keeps the top's lease after its map record");
                let (heap, _log) = mock_host_list();
                slot.keep_storage(&heap);
                drop(slot);
                assert_eq!(weak.strong_count(), 1, "the recorded heap binding keeps its own range");
                let (other, _) = take();
                assert_ne!(other.as_ref().unwrap().at, at);
                drop(other);
                drop(heap);
                assert_eq!(weak.strong_count(), 0);
                assert_eq!(take().0.as_ref().unwrap().at, at, "the range can be handed out again");
            },
        );
    }
}
