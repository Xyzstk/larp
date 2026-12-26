//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), a list's indirect arguments, and buffer objects'
//! uploaded copies, whose every byte of the object goes up before their
//! first use (`crate::shadow`'s `Shadow::uploaded_copy`). Other host copies
//! of title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. Keep at
//! most one empty spare heap per kind to avoid frame-boundary churn; any
//! excess empty heap is released immediately in [`put_back`]. `Brief` and isolated geometry spares
//! normally expire after 30 seconds ([`SPARE_IDLE`]) of continuous disuse. Other
//! kinds keep their sole spare indefinitely when `crate::cardmem` reports ample
//! budget and headroom (or when DXGI reports no figures), and expire it after
//! 30 seconds of continuous disuse when local (`Place::Card`) or non-local
//! (`Place::Pc`) budget or headroom is tight. System commit pressure caps
//! this idle time even with ample DXGI room ([`pressure_idle_limit`]).
//! A heap's number stays its own
//! while it lives (pieces name it); a released one's number is taken by the
//! next heap made. Releasing is safe once every piece is free: a buffer's
//! piece is given back when the host destroys the buffer, and a [`Tiles`]
//! only once no tile is mapped to it and no submission may use it.
//!
//! With the opt-in adaptive Card heap policy, a new Card heap near a small
//! card's target for title copies or bind buffers is made in 16 or 32 MiB
//! steps instead of 128 MiB. Ray tracing and geometry can use existing Card
//! capacity as before but do not select smaller growth themselves. The
//! maximum placed piece remains 32 MiB. When both mixed-size heaps become
//! empty, the larger is the spare: ray tracing's scratch asks for its room
//! again within frames, and its growth is 128 MiB. The spare still goes after
//! [`SPARE_IDLE`] on a small card.
//!
//! **Small heaps.** With `LARP_H3_SMALL_HEAPS` on (off when unset) a heap of
//! read-back or shared memory is [`SMALL_PC_HEAP`], not [`HEAP`]: a kind
//! keeps its spare, and any heap one piece still lies in, so what it holds of
//! the PC's memory comes in steps of that size. Upload memory keeps [`HEAP`]:
//! the arenas `crate::staging` cuts from it are as large as the largest
//! piece, so in heaps of that size each would be a heap, and a creation, of
//! its own.
//!
//! **Ray tracing's own heaps.** One piece in use keeps its whole heap, and ray tracing holds many
//! small ones for long among buffers that come and go. On a card with little memory of its own
//! (`LARP_RT_SMALL_HEAPS`) its pieces of at most [`RAYS_MOST`], buffers and tiles, lie in heaps of
//! [`RAYS_HEAP`] apart from the others' ([`Kind::Rays`]), so that an all but empty one costs
//! little. Larger pieces, and any that gets no such heap, lie in the card's as elsewhere. A call's
//! scratch and inputs come back within frames: up to [`RAYS_SPARES`] empty heaps of these stay,
//! each for [`CRITICAL_SPARE_IDLE`].
//!
//! **The locks.** `POOLS` protects the heap table, free pieces and idle spare
//! timestamps. Per-kind `MAKER_GATES` coordinate slow-path creation; their state
//! lock is held only while rechecking/cutting under `POOLS`, never across
//! reclamation, `CreateHeap`, residency calls or heap release. `put_back` drops
//! `POOLS` before notifying the maker gate, so the only nested order is maker
//! state -> `POOLS`. DXGI queries and heap releases happen outside both.
//! [`put_back`] (called from `Piece::release` during any buffer's
//! last `Release`, which may execute under a title lock where
//! `crate::cardmem::room()` forbids taking a look) never calls
//! `crate::cardmem::snapshot()`; budget-checked idle-spare expiry runs only
//! from [`second`] and [`take`]'s growth slow path.
//!
//! The opt-in RT split and timed spare release are adapted under GPL-3.0-or-later
//! from sousanamain/larp (91ab133c); `Brief` always expires after 30 seconds,
//! while the other kinds expire after 30 seconds only under `cardmem` pressure,
//! independent of upload ahead spare expiry.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Capacity of all five established heap kinds, unchanged by geometry isolation.
const HEAP: u64 = 128 << 20;
const SMALL_GEOMETRY_HEAP: u64 = 16 << 20;
const GEOMETRY_HEAP: u64 = 32 << 20;
const SMALL_CARD: u64 = 10 << 30;
const MOST: u64 = 32 << 20;
/// Smaller card/brief heap granularity on <=10 GiB GPUs (vodka#3748):
/// keeps `MOST` (32 MiB) fully placeable while cutting stranded slack.
const SMALL_CARD_HEAP: u64 = 32 << 20;
/// Smallest opt-in heap for regular device-local placed buffers.
const PRESSURED_CARD_HEAP: u64 = 16 << 20;
/// A heap of read-back or shared memory with [`small_pc_heaps`]: [`MOST`],
/// so that the largest piece still fits one.
const SMALL_PC_HEAP: u64 = MOST;
/// Minimum effective card-memory budget to retain idle 128 MiB spare heaps.
const SPARE_BUDGET_MIN: u64 = 10 << 30;

/// Geometry-only backing inspired by skuzadev's Vodka 7132b81 (GPL-3.0-or-later).
/// Per-heap byte accounting is adapted from Logan's LARP commit 136ac87c7.
/// Fixed per-adapter policy, not a headroom-based queue or an FPS claim.
fn geometry_bytes(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD { SMALL_GEOMETRY_HEAP } else { GEOMETRY_HEAP }
}

static GEOMETRY_BYTES: AtomicU64 = AtomicU64::new(GEOMETRY_HEAP);

/// Sizes the heaps that go by the card's own memory, `dedicated` bytes (0: not known): geometry's,
/// and ray tracing's own.
pub(crate) fn set_card_memory(dedicated: u64) {
    GEOMETRY_BYTES.store(geometry_bytes(dedicated), Ordering::Relaxed);
    let rays = rays_heaps_for(larp_core::switch::asked("LARP_RT_SMALL_HEAPS"), dedicated);
    RAYS_HEAPS.store(rays, Ordering::Relaxed);
    if rays {
        tracing::info!(
            "heaps: ray tracing's buffers in heaps of {} MiB of their own (LARP_RT_SMALL_HEAPS; by default on a card with less than {} GiB)",
            RAYS_HEAP >> 20,
            SMALL_CARD >> 30
        );
    }
}

/// A heap of ray tracing's own ([`Kind::Rays`]).
const RAYS_HEAP: u64 = 8 << 20;
/// The largest piece cut from one: a larger one would leave most of a heap that nothing fits in.
const RAYS_MOST: u64 = RAYS_HEAP / 2;
/// The empty ones that stay at once: as many bytes as the one spare of [`HEAP`] that ray tracing
/// has elsewhere.
const RAYS_SPARES: usize = (HEAP / RAYS_HEAP) as usize;

/// Whether ray tracing has heaps of its own ([`rays_heaps_for`]): false before the device is made.
static RAYS_HEAPS: AtomicBool = AtomicBool::new(false);

/// Whether ray tracing has heaps of its own on a card with `dedicated` bytes (0: not known), where
/// `LARP_RT_SMALL_HEAPS` says `asked`.
fn rays_heaps_for(asked: Option<bool>, dedicated: u64) -> bool {
    asked.unwrap_or(dedicated != 0 && dedicated < SMALL_CARD)
}

/// What `take` has for a piece of `len` bytes of `kind` for `pool`, and the kind it is cut from:
/// ray tracing's of the card's memory from its own heaps first, where they are on (`small`) and
/// one holds it, else from `kind`'s, as without them.
fn take_rays_first<T>(
    kind: Kind,
    pool: crate::hostmem::Pool,
    len: u64,
    small: bool,
    mut take: impl FnMut(Kind) -> Option<T>,
) -> Option<(Kind, T)> {
    if small
        && kind == Kind::Card
        && pool == crate::hostmem::Pool::RayTracing
        && len <= RAYS_MOST
        && let Some(piece) = take(Kind::Rays)
    {
        return Some((Kind::Rays, piece));
    }
    take(kind).map(|piece| (kind, piece))
}

fn geometry_heaps() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| larp_core::switch::asked("LARP_GEOMETRY_HEAPS").unwrap_or(false))
}

/// Whether a small card's card and brief heaps are [`SMALL_CARD_HEAP`].
/// To become the default, or go, with the 8 GiB in-game comparison.
fn compact_card_heaps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_COMPACT_CARD_HEAPS"))
}

/// The size of a new card or brief heap on a card with `budget` bytes.
fn card_heap_for(compact: bool, budget: u64) -> u64 {
    if compact && budget < SPARE_BUDGET_MIN { SMALL_CARD_HEAP } else { HEAP }
}

fn card_heap_size() -> u64 {
    if !compact_card_heaps() {
        return HEAP;
    }
    static SIZE: AtomicU64 = AtomicU64::new(0);
    let cached = SIZE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let Some(b) = current_spare_budget() else {
        // Before DXGI snapshot initializes, use HEAP without caching so the
        // first real budget locks in SMALL_CARD_HEAP on <=10 GiB GPUs.
        return HEAP;
    };
    let chosen = card_heap_for(true, b.local.budget);
    if SIZE.compare_exchange(0, chosen, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        && chosen == SMALL_CARD_HEAP
    {
        tracing::info!(
            mib = SMALL_CARD_HEAP >> 20,
            "heaps: using compact card/brief heap size for <=10 GiB GPU budget (vodka#3748)"
        );
    }
    SIZE.load(Ordering::Relaxed)
}

/// Whether heaps of read-back and shared memory are [`SMALL_PC_HEAP`]
/// (`LARP_H3_SMALL_HEAPS`, off when unset). Read once per run.
fn small_pc_heaps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on("LARP_H3_SMALL_HEAPS");
        if on {
            tracing::info!(
                "perf: heaps of {} MiB for placed read-back and shared buffers (LARP_H3_SMALL_HEAPS)",
                SMALL_PC_HEAP >> 20
            );
        }
        on
    })
}

/// The size of a heap of `kind`, in the PC's memory, with `small` heaps or without.
fn pc_heap_for(kind: Kind, small: bool) -> u64 {
    match kind {
        Kind::ReadBack | Kind::Shared if small => SMALL_PC_HEAP,
        _ => HEAP,
    }
}

fn heap_size_of(kind: Kind) -> u64 {
    match kind {
        Kind::Card | Kind::Brief => card_heap_size(),
        Kind::Upload | Kind::ReadBack | Kind::Shared => pc_heap_for(kind, small_pc_heaps()),
        Kind::Geometry => GEOMETRY_BYTES.load(Ordering::Relaxed),
        Kind::Rays => RAYS_HEAP,
    }
}

/// Opt-in growth policy, evaluated only on a Card miss. Unknown figures fall
/// back to the usual size; no DXGI look is taken to make this decision.
fn adaptive_card_heap_size(base: u64, len: u64, room: Option<u64>) -> u64 {
    if room.is_some_and(|room| room < HEAP) {
        // Keep room for another similarly sized piece for small requests,
        // but never refuse a request that fits the existing 32 MiB limit.
        base.min(if len <= PRESSURED_CARD_HEAP / 2 {
            PRESSURED_CARD_HEAP
        } else {
            SMALL_CARD_HEAP
        })
    } else {
        base
    }
}

static ADAPTIVE_CARD_HEAPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn adaptive_card_heaps_in(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_ADAPTIVE_CARD_HEAPS", value).unwrap_or(false)
}

fn adaptive_card_heaps() -> bool {
    *ADAPTIVE_CARD_HEAPS.get_or_init(|| adaptive_card_heaps_in(std::env::var_os("LARP_ADAPTIVE_CARD_HEAPS").as_deref()))
}

fn adaptive_card_room(figures: Option<crate::cardmem::Figures>) -> Option<u64> {
    figures
        .filter(|f| f.budget != 0 && f.budget < SPARE_BUDGET_MIN)
        .map(|f| f.target().saturating_sub(f.used))
}

fn adaptive_card_growth_eligible(kind: Kind, pool: crate::hostmem::Pool) -> bool {
    use crate::hostmem::Pool;
    kind == Kind::Card && matches!(pool, Pool::Copies | Pool::Bind)
}

fn growth_heap_size(kind: Kind, pool: crate::hostmem::Pool, len: u64) -> u64 {
    let base = heap_size_of(kind);
    if !adaptive_card_growth_eligible(kind, pool) || !adaptive_card_heaps() {
        return base;
    }
    let room = adaptive_card_room(crate::cardmem::last_figures());
    adaptive_card_heap_size(base, len, room)
}

#[cfg(feature = "diagnostics")]
/// Temporary measurement switch; set `LARP_LOG_GEOMETRY_HEAPS=1` in a diagnostics build.
static GEOMETRY_HEAP_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
#[cfg(feature = "diagnostics")]
fn geometry_heap_log_enabled_in(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

#[cfg(feature = "diagnostics")]
pub(crate) fn geometry_heap_log_enabled() -> bool {
    *GEOMETRY_HEAP_LOG.get_or_init(|| {
        let value = std::env::var("LARP_LOG_GEOMETRY_HEAPS").ok();
        geometry_heap_log_enabled_in(value.as_deref())
    })
}

/// Emit one opt-in snapshot at a geometry backing-heap decision. This deliberately
/// samples DXGI and D3D12MA only when the diagnostics switch is enabled.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) struct GeometryHeapEvent {
    pub(crate) event: &'static str,
    pub(crate) pool: crate::hostmem::Pool,
    pub(crate) kind: Kind,
    pub(crate) requested_bytes: u64,
    pub(crate) chunk_bytes: Option<u64>,
    /// The capacity of the heap the piece was cut from; `None` where none was.
    pub(crate) heap_size_bytes: Option<u64>,
    pub(crate) created_heap_bytes: u64,
    pub(crate) outcome: &'static str,
    pub(crate) recovered: bool,
    pub(crate) reason: Option<&'static str>,
    pub(crate) vram_bytes: Option<u64>,
    pub(crate) ram_bytes: Option<u64>,
    pub(crate) hresult_code: Option<i32>,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn geometry_heap_log_event(event: GeometryHeapEvent) {
    if !geometry_heap_log_enabled() {
        return;
    }

    let GeometryHeapEvent {
        event,
        pool,
        kind,
        requested_bytes,
        chunk_bytes,
        heap_size_bytes,
        created_heap_bytes,
        outcome,
        recovered,
        reason,
        vram_bytes,
        ram_bytes,
        hresult_code,
    } = event;
    let local = crate::cardmem::snapshot().map(|s| s.local);
    let local_budget_bytes = local.as_ref().map(|s| s.budget);
    let local_used_bytes = local.as_ref().map(|s| s.used);
    let local_headroom_bytes = local.as_ref().map(|s| s.budget.saturating_sub(s.used));
    let local_target_headroom_bytes =
        local.as_ref().map(|s| s.target().saturating_sub(s.used));

    let account = crate::hostmem::now();
    let place = crate::hostmem::Place::Card;
    let geometry_pool_bytes =
        account.pools[crate::hostmem::Pool::Geometry as usize][place as usize];
    let card_heap_free_bytes = account.free[place as usize];
    let pending_card_bytes = crate::admission::pending_bytes(place);

    tracing::info!(
        target: "larp::geometry_heap",
        event,
        pool = pool.name(),
        kind = kind as usize,
        requested_bytes,
        chunk_bytes = ?chunk_bytes,
        heap_size_bytes = ?heap_size_bytes,
        created_heap_bytes,
        outcome,
        recovered,
        reason = ?reason,
        vram_bytes = ?vram_bytes,
        ram_bytes = ?ram_bytes,
        local_budget_bytes = ?local_budget_bytes,
        local_used_bytes = ?local_used_bytes,
        local_headroom_bytes = ?local_headroom_bytes,
        local_target_headroom_bytes = ?local_target_headroom_bytes,
        pending_card_bytes,
        geometry_pool_bytes,
        card_heap_free_bytes,
        hresult_code = ?hresult_code,
        "geometry heaps: backing heap telemetry"
    );
}
/// Treat the last 5% of DXGI non-local (shared) memory as headroom before
/// parking idle host-visible spare heaps, matching `cardmem`'s shared margin.
const NON_LOCAL_MARGIN_DIVISOR: u64 = 20;

/// The piece a buffer of `size` bytes takes (whole 64 KiB steps); `None`
/// where it is larger than [`MOST`] (the caller commits it).
fn piece_len(size: u64) -> Option<u64> {
    let len = size.max(1).next_multiple_of(STEP);
    (len <= MOST).then_some(len)
}
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// Device-local scratch, decoded inputs and instance arrays held by RT lists.
    Brief = 4,
    /// Opt-in, exact streamed geometry tile chunks; never placed RT/regular buffers.
    Geometry = 5,
    /// Ray tracing's pieces of at most [`RAYS_MOST`] on a small card ([`take_rays_first`]).
    Rays = 6,
}

const KINDS: usize = Kind::Rays as usize + 1;
const ALL_KINDS: [Kind; KINDS] =
    [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::Brief, Kind::Geometry, Kind::Rays];
/// Reserve room for the four regular spares (`Card`, `Upload`, `ReadBack`,
/// `Shared`) before retaining spares indefinitely under `cardmem` headroom:
/// what one empty heap of each takes, less with `small` heaps in the PC's
/// memory. The card's counts as [`HEAP`]: a card small enough for
/// [`SMALL_CARD_HEAP`] keeps no spare of it.
fn regular_spare_bytes(small: bool) -> u64 {
    ALL_KINDS
        .iter()
        .filter(|&&kind| !matches!(kind, Kind::Brief | Kind::Geometry | Kind::Rays))
        .map(|&kind| pc_heap_for(kind, small))
        .sum()
}
/// Continuous disuse before a `Brief` spare (always) or a pressured spare
/// (when [`should_retain_spare`] returns `false`) is released.
const SPARE_IDLE: Duration = Duration::from_secs(30);

/// Keep a short reuse window even at critical pressure to avoid creating
/// and releasing the same heap every frame.
const CRITICAL_SPARE_IDLE: Duration = Duration::from_secs(5);

fn local_spare_pressure_trim_in(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_LOCAL_SPARE_PRESSURE_TRIM", value).unwrap_or(false)
}

fn local_spare_pressure_trim_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| local_spare_pressure_trim_in(std::env::var_os("LARP_LOCAL_SPARE_PRESSURE_TRIM").as_deref()))
}

/// Only a known small local budget with a positive shortfall; never host or
/// shared pressure, an absent sample, or equality with the target.
fn local_spare_over_target(figures: Option<crate::cardmem::Figures>) -> bool {
    figures.is_some_and(|f| f.budget != 0 && f.budget < crate::cardmem::SMALL_CARD && f.used > f.target())
}

fn pressure_idle_limit(pressure: crate::commit_pressure::CommitPressure) -> Option<Duration> {
    use crate::commit_pressure::CommitPressure;
    match pressure {
        CommitPressure::Normal => None,
        CommitPressure::Tight => Some(SPARE_IDLE),
        CommitPressure::Critical => Some(CRITICAL_SPARE_IDLE),
    }
}
static CARD_SPLIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn card_split_in(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::word_in("LARP_CARD_SPLIT", value, &["0", "1"]) == Some("1")
}

/// Whether RT lists get their own pool for transient device-local buffers.
pub(crate) fn card_split() -> bool {
    *CARD_SPLIT.get_or_init(|| card_split_in(std::env::var_os("LARP_CARD_SPLIT").as_deref()))
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        match self {
            Kind::Card | Kind::Brief | Kind::Geometry | Kind::Rays => crate::hostmem::Place::Card,
            _ => crate::hostmem::Place::Pc,
        }
    }
}

/// Free-threaded `ID3D12Heap` handle so `Pool<T>` derives `Send` automatically
/// for every `T: Send` without an overly broad `unsafe impl Send for Pool`.
#[derive(Clone)]
struct HostHeap(ID3D12Heap);

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for HostHeap {}

/// Metadata and RAII budget reservation attached to an unused ahead-created
/// spare heap until its first cut, eviction, or teardown.
struct AheadTag<R = crate::ahead::Reservation<'static>> {
    since_ms: u64,
    _reservation: R,
}

struct Heap<T = HostHeap, R = crate::ahead::Reservation<'static>> {
    heap: T,
    free: Free,
    /// Present while this heap is an unused ahead-created spare (`crate::ahead`);
    /// cleared on first cut, or dropped with the heap on eviction/teardown/unwind,
    /// strictly refunding the RAII budget reservation in every path.
    ahead: Option<AheadTag<R>>,
}

impl<T, R> Heap<T, R> {
    fn empty(&self) -> bool {
        self.free.empty(self.free.size)
    }
}

/// A heap's free pieces, apart from the heap (no device needed to test them).
struct Free {
    /// Offset to length, none touching another.
    pieces: BTreeMap<u64, u64>,
    /// Their bytes.
    bytes: u64,
    /// Total capacity of the heap.
    size: u64,
}

impl Free {
    /// A new empty heap of `size` bytes with one free piece spanning `[0, size)`.
    fn empty_heap(size: u64) -> Free {
        let mut pieces = BTreeMap::new();
        if size > 0 {
            pieces.insert(0, size);
        }
        Free { pieces, bytes: size, size }
    }

    /// A new heap of `size` bytes whose first piece, `len` bytes at 0, is taken.
    fn first_taken(size: u64, len: u64) -> Free {
        let mut pieces = BTreeMap::new();
        if size > len {
            pieces.insert(len, size - len);
        }
        Free {
            pieces,
            bytes: size - len,
            size,
        }
    }

    /// The first free piece at least `len` long: its offset and length.
    fn fit(&self, len: u64) -> Option<(u64, u64)> {
        self.pieces
            .iter()
            .find(|&(_, &n)| n >= len)
            .map(|(&at, &n)| (at, n))
    }

    /// `len` bytes taken from the front of the free piece of `n` at `at` ([`Free::fit`]'s).
    fn take(&mut self, at: u64, n: u64, len: u64) {
        self.pieces.remove(&at);
        if n > len {
            self.pieces.insert(at + len, n - len);
        }
        self.bytes -= len;
    }

    /// A piece free again: joined with the free pieces beside it.
    fn give_back(&mut self, mut at: u64, mut len: u64) {
        self.bytes += len;
        if let Some((&before, &n)) = self.pieces.range(..at).next_back()
            && before + n == at
        {
            self.pieces.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.pieces.get(&(at + len)) {
            self.pieces.remove(&(at + len));
            len += n;
        }
        self.pieces.insert(at, len);
    }

    /// Every piece of a heap of `size` bytes is free.
    fn empty(&self, size: u64) -> bool {
        self.bytes == size
    }
}

/// Give memory pressure time to ease before another heap allocation.
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

enum HeapCreation {
    Ready(u64),
    Cooling(u64, Instant),
    Retrying(u64),
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CreationNotice {
    OutOfMemory,
    Refused,
}

impl HeapCreation {
    /// Open one retry after the cooldown. The caller holds the pool lock.
    fn begin(&mut self, now: impl FnOnce() -> Instant) -> Option<u64> {
        match *self {
            Self::Ready(epoch) => Some(epoch),
            Self::Cooling(epoch, until) if now() >= until => {
                *self = Self::Retrying(epoch);
                Some(epoch)
            }
            _ => None,
        }
    }

    fn failed(
        &mut self,
        attempt: u64,
        error: Option<HRESULT>,
        now: impl FnOnce() -> Instant,
    ) -> Option<CreationNotice> {
        if matches!(self, Self::Refused) {
            return None;
        }
        if error != Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        let notice = match *self {
            Self::Ready(epoch) if epoch == attempt => Some(CreationNotice::OutOfMemory),
            Self::Retrying(epoch) if epoch == attempt => None,
            _ => return None,
        };
        // A new epoch leaves outstanding allocations unable to move the
        // deadline or reopen creation, whichever order they finish in.
        *self = Self::Cooling(attempt.wrapping_add(1), now() + HEAP_RETRY_DELAY);
        notice
    }

    fn succeeded(&mut self, attempt: u64) -> bool {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Ready(attempt);
            true
        } else {
            false
        }
    }
}

struct Pool<T = HostHeap, R = crate::ahead::Reservation<'static>> {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap<T, R>>>,
    creation: HeapCreation,
    /// Earliest `now_ms` at which another ahead heap may be requested after an
    /// unused ahead spare was evicted (`crate::ahead::UNUSED_RECLAIM_MS`).
    ahead_rest_until: u64,
    /// Slot and time of the last piece's return when this pool holds a sole
    /// empty spare heap.
    idle_spare: Option<(usize, Instant)>,
    /// The same of each empty heap of a pool that keeps several ([`Pool::put_back_keeping`]).
    empties: Vec<(usize, Instant)>,
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
enum HeapRequest<T> {
    Existing(T, usize, u64),
    Grow(u64),
}

impl<T: Clone, R> Pool<T, R> {
    /// Cuts `len` bytes from the fullest heap with room, first fit within it.
    /// Consuming an unused ahead spare drops its [`AheadTag`] reservation immediately.
    /// Returns `(heap, number, offset, consumed_unused_ahead, heap_size)`.
    fn cut(&mut self, len: u64) -> Option<(T, usize, u64, bool, u64)> {
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.free.fit(len)?;
                Some((h.free.bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        let (_, i, at, n) = fullest?;
        let h = self.heaps[i].as_mut()?;
        h.free.take(at, n, len);
        if self.idle_spare.is_some_and(|(slot, _)| slot == i) {
            self.idle_spare = None;
        }
        self.empties.retain(|&(slot, _)| slot != i);
        let was_ahead = h.ahead.take().is_some();
        Some((h.heap.clone(), i, at, was_ahead, h.free.size))
    }

    /// Take an existing fit before consulting the growth cooldown.
    #[cfg(test)]
    fn request(&mut self, len: u64, now: impl FnOnce() -> Instant) -> Option<HeapRequest<T>> {
        if let Some((heap, i, at, ..)) = self.cut(len) {
            return Some(HeapRequest::Existing(heap, i, at));
        }
        self.creation.begin(now).map(HeapRequest::Grow)
    }

    fn has_empty_spare(&self) -> bool {
        self.heaps.iter().flatten().any(Heap::empty)
    }

    /// Whether this pool wants an upload heap pre-created ahead (`crate::ahead`,
    /// adapted from `ka1qux/clancy-larp` `51d5e554`, GPL-3.0-or-later):
    /// past 75% used across live heaps, no empty spare yet, not in post-eviction
    /// cooldown, and admitted by `may_make` (256 MiB cap + commit headroom).
    fn wants_ahead_with(
        &self,
        now_ms: u64,
        may_make: impl FnOnce(bool, bool, u64) -> bool,
    ) -> bool {
        if now_ms < self.ahead_rest_until {
            return false;
        }
        let (all, free, spare) = self
            .heaps
            .iter()
            .flatten()
            .fold((0u64, 0u64, false), |(all, free, spare), h| {
                (all.saturating_add(h.free.size), free.saturating_add(h.free.bytes), spare || h.empty())
            });
        let used = all.saturating_sub(free);
        may_make(crate::ahead::past(used, all), spare, heap_size_of(Kind::Upload))
    }

    fn install_heap(&mut self, made: Heap<T, R>, attempt: u64) -> (usize, bool) {
        let number = match self.heaps.iter().position(Option::is_none) {
            Some(i) => {
                self.heaps[i] = Some(made);
                i
            }
            None => {
                self.heaps.push(Some(made));
                self.heaps.len() - 1
            }
        };
        let recovered = self.creation.succeeded(attempt);
        (number, recovered)
    }

    /// Installs an ahead-created empty spare unless the pool already has an
    /// empty spare (preventing double spare allocation). Returns `Err` with the
    /// unused heap (still owning its RAII budget reservation) for off-lock drop.
    fn install_ahead_heap(
        &mut self,
        made: Heap<T, R>,
        attempt: u64,
    ) -> Result<(usize, bool), (Heap<T, R>, bool)> {
        if self.has_empty_spare() {
            let recovered = self.creation.succeeded(attempt);
            return Err((made, recovered));
        }
        Ok(self.install_heap(made, attempt))
    }

    /// Removes unused ahead-created empty spares whose age reached `max_idle_ms`
    /// and starts a `max_idle_ms` post-eviction cooldown. Returned heaps retain
    /// their RAII budget reservations and must be dropped outside the pool lock.
    fn take_expired_ahead(&mut self, now_ms: u64, max_idle_ms: u64) -> Vec<Heap<T, R>> {
        let mut expired = Vec::new();
        for slot in &mut self.heaps {
            if let Some(h) = slot.take_if(|h| {
                h.empty()
                    && h.ahead
                        .as_ref()
                        .is_some_and(|tag| now_ms.saturating_sub(tag.since_ms) >= max_idle_ms)
            }) {
                expired.push(h);
            }
        }
        if !expired.is_empty() {
            self.ahead_rest_until = now_ms.saturating_add(max_idle_ms);
        }
        expired
    }

    /// Removes all unused ahead-created empty spares for off-lock drop on teardown.
    fn take_all_unused_ahead(&mut self) -> Vec<Heap<T, R>> {
        let mut unused = Vec::new();
        for slot in &mut self.heaps {
            if let Some(h) = slot.take_if(|h| h.empty() && h.ahead.is_some()) {
                unused.push(h);
            }
        }
        unused
    }
}

/// Card-memory figures used to decide whether to retain an empty spare heap.
#[derive(Clone, Copy, Debug)]
struct SpareBudget {
    local: crate::cardmem::Figures,
    /// `cardmem::spare_bytes(Some(snapshot), 0)`: half the local room under
    /// `target()`, clamped to `[SPARE_LEAST, SPARE_MOST]`, or `SPARE_LEAST`
    /// under combined local + shared spill pressure.
    card_spare_ceiling: u64,
    non_local_budget: u64,
    non_local_used: u64,
}

impl SpareBudget {
    fn from_snapshot(s: crate::cardmem::Snapshot) -> Self {
        Self {
            local: s.local,
            card_spare_ceiling: crate::cardmem::spare_bytes(Some(s), 0),
            non_local_budget: s.non_local_budget,
            non_local_used: s.non_local_used,
        }
    }
}

fn current_spare_budget() -> Option<SpareBudget> {
    crate::cardmem::snapshot().map(SpareBudget::from_snapshot)
}

/// Whether `kind` may keep its sole empty spare heap indefinitely
/// past [`SPARE_IDLE`] under `budget`.
///
/// `Brief`, the opt-in geometry spare and ray tracing's own always expire. Without DXGI figures (`None`),
/// every other kind retains one spare indefinitely. `Card` spares are gated by
/// local budget and `cardmem::spare_bytes` headroom (including combined
/// local+shared spill pressure); otherwise they stay parked for [`SPARE_IDLE`]
/// to avoid per-frame `CreateHeap` churn before expiring. Host-visible kinds
/// (`Upload`, `ReadBack`, `Shared`) use only DXGI non-local budget/headroom.
fn should_retain_spare(kind: Kind, budget: Option<SpareBudget>) -> bool {
    should_retain_spare_with(kind, budget, regular_spare_bytes(small_pc_heaps()))
}

/// [`should_retain_spare`] with the four regular spares taking `spares` bytes.
fn should_retain_spare_with(kind: Kind, budget: Option<SpareBudget>, spares: u64) -> bool {
    if matches!(kind, Kind::Brief | Kind::Geometry | Kind::Rays) {
        return false;
    }
    let Some(b) = budget else {
        return true;
    };
    let place = kind.place();
    if place == crate::hostmem::Place::Card {
        if b.local.budget < SPARE_BUDGET_MIN {
            return false;
        }
        let room = b.local.target().saturating_sub(b.local.used);
        if room < b.local.reserve() || b.card_spare_ceiling < spares {
            return false;
        }
    }
    if place == crate::hostmem::Place::Pc && b.non_local_budget != 0 {
        let non_local_room = b.non_local_budget.saturating_sub(b.non_local_used);
        let non_local_floor = (b.non_local_budget / NON_LOCAL_MARGIN_DIVISOR).max(spares);
        if non_local_room < non_local_floor {
            return false;
        }
    }
    true
}

static POOLS: Mutex<[Pool; KINDS]> = Mutex::new([const { Pool::new() }; KINDS]);

/// Maximum time a same-kind miss waits for a heap maker before using one bounded
/// fallback allocation. The upload-ahead gate keeps its own timeout.
const MAKER_WAIT: Duration = Duration::from_millis(250);
const MAX_MAKERS: usize = 2;

struct MakerState {
    active: usize,
    fallback_used: bool,
    generation: u64,
    #[cfg(test)]
    waiters: usize,
}

/// Per-kind coordination of slow-path heap creation. The single-maker idea
/// (one same-kind creation at a time, `MAKE_LOCK -> POOLS` ordering) is
/// adapted from topangag's upstream PR 3571.
struct MakerGate {
    /// How long a caller waits before it may start the fallback maker: [`MAKER_WAIT`], but in tests.
    wait: Duration,
    state: Mutex<MakerState>,
    maker_active: AtomicBool,
    changed: Condvar,
    #[cfg(test)]
    waiters_changed: Condvar,
}

impl MakerGate {
    const fn new() -> Self {
        Self::with_wait(MAKER_WAIT)
    }

    const fn with_wait(wait: Duration) -> Self {
        Self {
            wait,
            state: Mutex::new(MakerState {
                active: 0,
                fallback_used: false,
                generation: 0,
                #[cfg(test)]
                waiters: 0,
            }),
            maker_active: AtomicBool::new(false),
            changed: Condvar::new(),
            #[cfg(test)]
            waiters_changed: Condvar::new(),
        }
    }

    /// Wake slow-path callers after a returned range becomes available.
    fn notify_return(&self) {
        // Piece returns are common. Skip the gate mutex unless a maker is active.
        // Release pairs with this Acquire: the maker publishes before dropping
        // POOLS, which put_back must acquire before calling notify_return.
        if !self.maker_active.load(Ordering::Acquire) {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.active > 0 {
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
    }

    #[cfg(test)]
    fn wait_until_waiting(&self, count: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.waiters < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self
                .waiters_changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if result.timed_out() && state.waiters < count {
                return false;
            }
        }
        true
    }
}

struct MakerPermit<'a> {
    gate: &'a MakerGate,
}

impl Drop for MakerPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        if state.active == 0 {
            self.gate.maker_active.store(false, Ordering::Release);
            state.fallback_used = false;
        }
        state.generation = state.generation.wrapping_add(1);
        self.gate.changed.notify_all();
    }
}

static MAKER_GATES: [MakerGate; KINDS] = [const { MakerGate::new() }; KINDS];

#[cfg(test)]
pub(crate) static CARD_POOL_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; KINDS]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

fn try_cut_card<T: Clone, R>(pools: &Mutex<[Pool<T, R>; KINDS]>, len: u64) -> Option<(T, usize, u64)> {
    let mut pools = match pools.try_lock() {
        Ok(pools) => pools,
        Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let (heap, number, at, ..) = pools[Kind::Card as usize].cut(len)?;
    Some((heap, number, at))
}

/// Gate name for upload heaps in `crate::ahead`.
const UPLOAD_GATE: &str = "heaps of upload memory";

/// Whether heaps of `kind` use background ahead-of-time creation and
/// single-maker coalescing (`crate::ahead`, `LARP_UPLOAD_AHEAD`).
fn gated(kind: Kind) -> bool {
    kind == Kind::Upload && crate::ahead::on()
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the heap table only. After a miss, reclamation runs with no
/// pool or maker lock held. The per-kind maker state coalesces concurrent misses
/// without holding a mutex across driver calls: waiters recheck `POOLS` after a
/// returned range or maker completion. They wait at most 250 ms before one
/// bounded fallback maker is allowed; past that, with both makers busy, a
/// caller waits for the next returned range or maker exit instead of failing,
/// so `None` still means no memory (a refused or failed creation, or the
/// out-of-memory cooldown). A new heap is installed only after creation
/// succeeds; out-of-memory cooldown still controls retries.
///
/// Upload heaps ([`gated`]) are created one maker at a time and pre-created
/// ahead once past 75% used with no spare (`crate::ahead`, adapted from
/// `ka1qux/clancy-larp` `51d5e554`, GPL-3.0-or-later): concurrent exhaustion
/// waits up to 250 ms for the active maker instead of double-allocating.
struct PoolKindGuard<'a> {
    pools: std::sync::MutexGuard<'a, [Pool; KINDS]>,
    kind: usize,
}

impl std::ops::Deref for PoolKindGuard<'_> {
    type Target = Pool;
    fn deref(&self) -> &Self::Target {
        &self.pools[self.kind]
    }
}

impl std::ops::DerefMut for PoolKindGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pools[self.kind]
    }
}

/// Result of [`take_from_pool_with`].
struct TakenHeap<T> {
    heap: T,
    number: usize,
    at: u64,
    /// The capacity of the heap the piece is in, which may differ from what
    /// a heap made now would have ([`card_heap_size`]).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code, reason = "only the diagnostics log and tests read it"))]
    heap_size: u64,
    made_inline: bool,
    recovered: bool,
}

/// A caller that owns a maker slot performs allocation without either mutex
/// held. Waiters recheck POOLS while holding the gate state, then sleep on its
/// generation; put_back drops POOLS before advancing that generation. This
/// makes a returned range visible without waiting for a slow driver call.
fn take_from_pool_maker<T, R, Guard>(
    len: u64,
    mut lock_pool: impl FnMut() -> Guard,
    gate: &MakerGate,
    make_heap: impl FnOnce(u64) -> Option<(T, u64)>,
) -> Option<TakenHeap<T>>
where
    T: Clone,
    Guard: std::ops::DerefMut<Target = Pool<T, R>>,
{
    let deadline = Instant::now() + gate.wait;
    let mut state = gate.state.lock().unwrap_or_else(|e| e.into_inner());

    loop {
        let mut pool = lock_pool();
        if let Some((heap, number, at, _was_ahead, heap_size)) = pool.cut(len) {
            drop(pool);
            drop(state);
            return Some(TakenHeap {
                heap,
                number,
                at,
                heap_size,
                made_inline: false,
                recovered: false,
            });
        }

        let fallback = Instant::now() >= deadline
            && state.active > 0
            && state.active < MAX_MAKERS
            && !state.fallback_used;
        if state.active == 0 || fallback {
            if state.active == 0 {
                gate.maker_active.store(true, Ordering::Release);
            }
            state.active += 1;
            if fallback {
                state.fallback_used = true;
            }
            let Some(attempt) = pool.creation.begin(Instant::now) else {
                state.active -= 1;
                if state.active == 0 {
                    gate.maker_active.store(false, Ordering::Release);
                    state.fallback_used = false;
                }
                state.generation = state.generation.wrapping_add(1);
                drop(pool);
                gate.changed.notify_all();
                drop(state);
                return None;
            };
            drop(pool);
            drop(state);

            let permit = MakerPermit { gate };
            let Some((heap, heap_size)) = make_heap(attempt) else {
                drop(permit);
                return None;
            };
            let made = Heap {
                heap: heap.clone(),
                free: Free::first_taken(heap_size, len),
                ahead: None,
            };
            let (number, recovered) = {
                let mut pool = lock_pool();
                pool.install_heap(made, attempt)
            };
            drop(permit);
            return Some(TakenHeap {
                heap,
                number,
                at: 0,
                heap_size,
                made_inline: true,
                recovered,
            });
        }

        drop(pool);
        let now = Instant::now();
        let generation = state.generation;
        #[cfg(test)]
        {
            state.waiters += 1;
            gate.waiters_changed.notify_all();
        }
        let unchanged = |state: &mut MakerState| state.generation == generation;
        // Before the deadline, wait at most until it: a fallback maker may
        // start then. Past it, with both makers busy or the fallback spent,
        // wait for the next returned range or maker exit. A running maker
        // always ends with one (`MakerPermit`'s drop, on unwind too), so this
        // cannot hang, and the caller is not failed for a slow `CreateHeap`.
        let next = if now < deadline {
            gate.changed.wait_timeout_while(state, deadline - now, unchanged).unwrap_or_else(|e| e.into_inner()).0
        } else {
            gate.changed.wait_while(state, unchanged).unwrap_or_else(|e| e.into_inner())
        };
        #[cfg(test)]
        let next = {
            let mut next = next;
            next.waiters -= 1;
            next
        };
        state = next;
    }
}

/// Shared production cut-or-create orchestration for take. The pre-make
/// callback runs after the first pool miss but before joining the maker gate,
/// so reclamation and host queries never delay callers waiting for a maker.
fn take_from_pool_with<'g, T, R, Guard>(
    len: u64,
    gated: bool,
    mut lock_pool: impl FnMut() -> Guard,
    mut turn_gate: impl FnMut() -> crate::ahead::Turn<'g>,
    make_heap: impl FnOnce(u64) -> Option<(T, u64)>,
    wants_ahead: impl Fn(&Pool<T, R>) -> bool,
    ask_ahead: impl FnOnce(),
    maker_gate: &MakerGate,
    before_make: impl FnOnce(),
) -> Option<TakenHeap<T>>
where
    T: Clone,
    Guard: std::ops::DerefMut<Target = Pool<T, R>>,
{
    let mut ask_ahead = Some(ask_ahead);
    {
        let mut pool = lock_pool();
        if let Some((heap, number, at, _was_ahead, heap_size)) = pool.cut(len) {
            let want_ahead = gated && wants_ahead(&pool);
            drop(pool);
            if want_ahead {
                ask_ahead.take().expect("ahead callback is present")();
            }
            return Some(TakenHeap {
                heap,
                number,
                at,
                heap_size,
                made_inline: false,
                recovered: false,
            });
        }
    }

    // Reclamation may query DXGI and release heaps. Run it before joining either
    // maker gate, so a waiter can use a range returned during that work.
    before_make();

    if !gated {
        return take_from_pool_maker(len, lock_pool, maker_gate, make_heap);
    }

    let mut turn: Option<Option<crate::ahead::Ticket<'g>>> = None;
    let attempt = loop {
        let mut pool = lock_pool();
        if let Some((heap, number, at, _was_ahead, heap_size)) = pool.cut(len) {
            let want_ahead = wants_ahead(&pool);
            drop(pool);
            drop(turn);
            if want_ahead {
                ask_ahead.take().expect("ahead callback is present")();
            }
            return Some(TakenHeap {
                heap,
                number,
                at,
                heap_size,
                made_inline: false,
                recovered: false,
            });
        }
        if turn.is_some() {
            match pool.creation.begin(Instant::now) {
                Some(attempt) => break attempt,
                None => {
                    drop(pool);
                    drop(turn);
                    return None;
                }
            }
        }
        drop(pool);
        match turn_gate() {
            crate::ahead::Turn::Make(ticket) => turn = Some(ticket),
            crate::ahead::Turn::Again => {}
        }
    };

    let Some((heap, heap_size)) = make_heap(attempt) else {
        drop(turn);
        return None;
    };
    let made = Heap {
        heap: heap.clone(),
        free: Free::first_taken(heap_size, len),
        ahead: None,
    };
    let (number, recovered) = {
        let mut pool = lock_pool();
        pool.install_heap(made, attempt)
    };
    drop(turn);
    Some(TakenHeap {
        heap,
        number,
        at: 0,
        heap_size,
        made_inline: true,
        recovered,
    })
}

#[track_caller]
fn take(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    len: u64,
) -> Option<(ID3D12Heap, usize, u64)> {
    let gated = gated(kind);
    // Geometry and ray tracing's own are smaller classes. A future caller must not
    // install a span larger than its heap, even on an accidental route.
    if matches!(kind, Kind::Geometry | Kind::Rays) && len > heap_size_of(kind) {
        return None;
    }
    let taken = match take_from_pool_with(
        len,
        gated,
        || PoolKindGuard {
            pools: pools(),
            kind: kind as usize,
        },
        || crate::ahead::turn(UPLOAD_GATE),
        |attempt| {
            let heap_size = growth_heap_size(kind, pool, len);
            make_heap(device, kind, attempt, heap_size).map(|h| (HostHeap(h), heap_size))
        },
        |pool| pool.wants_ahead_with(crate::host::now_ms(), crate::ahead::may_make),
        || crate::ahead::ask(upload_heap_ahead),
        &MAKER_GATES[kind as usize],
        || {
            // Reclaim another kind's long-idle spare before joining either maker gate.
            // This may query DXGI and release heaps, so it runs with no pool or
            // maker-state lock held.
            sweep_idle(
                &POOLS,
                Instant::now(),
                Some(kind),
                current_spare_budget,
                release,
            );
        },
    ) {
        Some(taken) => taken,
        None => {
            #[cfg(feature = "diagnostics")]
            if pool == crate::hostmem::Pool::Geometry {
                geometry_heap_log_event(GeometryHeapEvent {
                    event: "heap_take",
                    pool,
                    kind,
                    requested_bytes: len,
                    chunk_bytes: None,
                    heap_size_bytes: None,
                    created_heap_bytes: 0,
                    outcome: "refused",
                    recovered: false,
                    reason: Some("no free heap or creation paused"),
                    vram_bytes: None,
                    ram_bytes: None,
                    hresult_code: None,
                });
            }
            return None;
        }
    };
    #[cfg(feature = "diagnostics")]
    if pool == crate::hostmem::Pool::Geometry {
        geometry_heap_log_event(GeometryHeapEvent {
            event: "heap_take",
            pool,
            kind,
            requested_bytes: len,
            chunk_bytes: None,
            heap_size_bytes: Some(taken.heap_size),
            created_heap_bytes: if taken.made_inline { taken.heap_size } else { 0 },
            outcome: if taken.made_inline { "created" } else { "reused" },
            recovered: taken.recovered,
            reason: None,
            vram_bytes: None,
            ram_bytes: None,
            hresult_code: None,
        });
    }
    if gated && taken.made_inline {
        crate::ahead::made(crate::ahead::What::Heap, false);
    }
    if taken.recovered {
        tracing::info!(kind = kind as usize, "heap creation for placed buffers resumed");
    }
    Some((taken.heap.0, taken.number, taken.at))
}

/// Allocates a D3D12 heap of `kind` and `heap_size` bytes with no pool lock held.
#[track_caller]
fn make_heap(device: &ID3D12Device, kind: Kind, attempt: u64, heap_size: u64) -> Option<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: match kind {
            Kind::Card | Kind::Brief | Kind::Geometry | Kind::Rays => {
                D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
            }
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation with no pool lock held.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        let error = made.err().map(|err| err.code());
        let notice = pools()[kind as usize].creation.failed(attempt, error, Instant::now);
        match notice {
            Some(CreationNotice::OutOfMemory) => tracing::warn!(
                kind = kind as usize,
                cooldown = ?HEAP_RETRY_DELAY,
                "out of memory creating a heap for placed buffers; pausing heap creation of this kind"
            ),
            Some(CreationNotice::Refused) => tracing::warn!(
                kind = kind as usize,
                ?error,
                "no heap for placed buffers; disabling heap creation of this kind"
            ),
            None => (),
        }
        return None;
    };
    crate::made::at("heap of placed buffers", heap_size);
    crate::hostmem::heap_of_pieces(kind.place(), heap_size);
    crate::residency::set_heap(
        device,
        &heap,
        if kind.place() == crate::hostmem::Place::Card {
            crate::residency::Priority::Critical
        } else {
            crate::residency::Priority::Low
        },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    Some(heap)
}

/// Background worker job (`crate::ahead`): pre-creates one 128 MiB upload heap
/// off-lock when the upload pool is still past 75% with no spare and budget +
/// commit headroom allow it.
fn upload_heap_ahead() {
    if crate::ahead::is_shutdown() || crate::host::device_removed() {
        return;
    }
    let Some(host) = crate::host::host_if_initialized() else { return };
    let Some(ticket) = crate::ahead::try_ticket(UPLOAD_GATE) else { return };
    let size = heap_size_of(Kind::Upload);
    let now = crate::host::now_ms();
    let (attempt, reservation) = {
        let mut pools = pools();
        let pool = &mut pools[Kind::Upload as usize];
        if !pool.wants_ahead_with(now, crate::ahead::may_make) {
            drop(pools);
            drop(ticket);
            return;
        }
        let Some(reservation) = crate::ahead::try_reserve(size) else {
            drop(pools);
            drop(ticket);
            return;
        };
        let Some(attempt) = pool.creation.begin(Instant::now) else {
            drop(pools);
            drop(reservation);
            drop(ticket);
            return;
        };
        (attempt, reservation)
    };
    let Some(heap) = make_heap(&host.device, Kind::Upload, attempt, HEAP) else {
        drop(reservation);
        drop(ticket);
        return;
    };
    let installed_at = crate::host::now_ms();
    let made = Heap {
        heap: HostHeap(heap),
        free: Free::empty_heap(size),
        ahead: Some(AheadTag {
            since_ms: installed_at,
            _reservation: reservation,
        }),
    };
    let (discarded, recovered) = {
        let mut pools = pools();
        match pools[Kind::Upload as usize].install_ahead_heap(made, attempt) {
            Ok((_, recovered)) => (None, recovered),
            Err((discarded, recovered)) => (Some(discarded), recovered),
        }
    };
    if let Some(discarded) = discarded {
        drop(ticket);
        // Dropping `discarded` also drops its RAII `Reservation`, refunding the budget.
        release(Kind::Upload, discarded);
    } else {
        crate::ahead::made(crate::ahead::What::Heap, true);
        drop(ticket);
    }
    if recovered {
        tracing::info!(
            kind = Kind::Upload as usize,
            "heap creation for placed buffers resumed"
        );
    }
}

/// Evicts unused ahead-created upload heaps idle past `UNUSED_RECLAIM_MS` (60 s),
/// starting a 60 s cooldown and dropping COM heaps (and their RAII budget
/// reservations) outside `POOLS` (`host::sweep`).
pub(crate) fn reclaim_unused_ahead(now_ms: u64) {
    if !crate::ahead::on() {
        return;
    }
    let expired = {
        let Ok(mut pools) = POOLS.try_lock() else { return };
        pools[Kind::Upload as usize].take_expired_ahead(now_ms, crate::ahead::UNUSED_RECLAIM_MS)
    };
    if !expired.is_empty() {
        tracing::debug!(
            heaps = expired.len(),
            heap_mib = heap_size_of(Kind::Upload) >> 20,
            "heaps: evicted unused ahead-created upload heap(s) after 60 s cooldown"
        );
    }
    for heap in expired {
        release(Kind::Upload, heap);
    }
}

/// Drops any unused ahead-created upload heaps (and their RAII budget
/// reservations) outside `POOLS` on device teardown.
pub(crate) fn drop_unused_ahead() {
    let unused = {
        let mut pools = pools();
        pools[Kind::Upload as usize].take_all_unused_ahead()
    };
    for heap in unused {
        release(Kind::Upload, heap);
    }
}

/// Returns which pools (excluding `skip_kind`) currently hold a sole empty
/// spare that has been continuously idle for at least [`SPARE_IDLE`].
fn due_idle_kinds<T, R>(pools: &[Pool<T, R>; KINDS], skip_kind: Option<Kind>, now: Instant) -> [bool; KINDS] {
    let mut due = [false; KINDS];
    for kind in ALL_KINDS {
        if skip_kind == Some(kind) {
            continue;
        }
        let pool = &pools[kind as usize];
        if let Some((slot, since)) = pool.idle_spare
            && now.saturating_duration_since(since) >= SPARE_IDLE
            && pool.heaps.get(slot).and_then(Option::as_ref).is_some_and(Heap::empty)
        {
            due[kind as usize] = true;
        }
    }
    due
}

/// Reclaims sole empty spare heaps whose idle duration has reached [`SPARE_IDLE`]
/// and that are not retained indefinitely under `budget`.
///
/// Called under `POOLS` after sampling `cardmem` outside `POOLS`, re-verifying
/// `idle_spare`, elapsed duration, and `Heap::empty()` so a spare reused in the
/// unlocked window is never dropped.
fn trim_pools<T, R>(
    pools: &mut [Pool<T, R>; KINDS],
    budget: Option<SpareBudget>,
    skip_kind: Option<Kind>,
    now: Instant,
) -> Vec<(Kind, Heap<T, R>)> {
    trim_idle(pools, now, SPARE_IDLE, |kind| {
        skip_kind == Some(kind) || should_retain_spare(kind, budget)
    })
}

fn trim_idle<T, R>(
    pools: &mut [Pool<T, R>; KINDS],
    now: Instant,
    idle: Duration,
    retain: impl Fn(Kind) -> bool,
) -> Vec<(Kind, Heap<T, R>)> {
    let mut released = Vec::new();
    for kind in ALL_KINDS {
        if retain(kind) {
            continue;
        }
        let pool = &mut pools[kind as usize];
        let Some((slot, since)) = pool.idle_spare else {
            continue;
        };
        if now.saturating_duration_since(since) < idle {
            continue;
        }
        if pool.heaps.get(slot).and_then(Option::as_ref).is_some_and(Heap::empty) {
            pool.idle_spare = None;
            if let Some(heap) = pool.heaps[slot].take() {
                released.push((kind, heap));
            }
        } else {
            pool.idle_spare = None;
        }
    }
    released
}

/// Sweeps idle spares that have aged at least [`SPARE_IDLE`].
///
/// Lock order:
/// 1. Briefly lock `table` to inspect the per-kind `idle_spare` timestamps (`O(KINDS)`).
/// 2. Release `table` before calling `read_budget()` (`cardmem::snapshot()` ->
///    `cardmem::LOOK` -> DXGI -> `texheap`), and skip `read_budget()` altogether
///    if no non-`Brief` spare is due.
/// 3. Re-lock `table` only if at least one due kind is not retained, re-checking
///    `idle_spare` and `Heap::empty()` in [`trim_pools`].
/// 4. Release `table` before calling `retire` (dropping heaps or calling
///    `crate::host::retire` outside `POOLS`).
fn sweep_idle<T, R>(
    table: &Mutex<[Pool<T, R>; KINDS]>,
    now: Instant,
    skip_kind: Option<Kind>,
    read_budget: impl FnOnce() -> Option<SpareBudget>,
    mut retire: impl FnMut(Kind, Heap<T, R>),
) {
    let due = {
        let pools = table.lock().unwrap_or_else(|e| e.into_inner());
        due_idle_kinds(&pools, skip_kind, now)
    };
    if !due.iter().any(|&d| d) {
        return;
    }
    let need_budget = ALL_KINDS
        .into_iter()
        .any(|kind| !matches!(kind, Kind::Brief | Kind::Geometry | Kind::Rays) && due[kind as usize]);
    let budget = if need_budget { read_budget() } else { None };
    let any_evictable = ALL_KINDS
        .into_iter()
        .any(|kind| due[kind as usize] && !should_retain_spare(kind, budget));
    if !any_evictable {
        return;
    }
    let released = {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        trim_pools(&mut pools, budget, skip_kind, now)
    };
    // Retirement may drop the heap inline, so keep it outside POOLS.
    for (kind, heap) in released {
        retire(kind, heap);
    }
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: Kind, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. Excess empty
/// heaps (beyond one spare per kind) are released outside `POOLS`; the sole
/// empty heap stays parked with its idle timestamp so [`second`] and [`take`]
/// can expire it after [`SPARE_IDLE`] when `cardmem` disallows indefinite
/// retention. Ray tracing's own heaps stay as [`Pool::put_back_keeping`] says.
///
/// Lock order: never calls `crate::cardmem::snapshot()`. This runs from
/// `Piece::release` during a buffer's last `Release`, which may execute
/// under a title lock where `crate::cardmem::room()` forbids taking a look.
fn put_back(kind: Kind, heap: usize, at: u64, len: u64) {
    let released = if kind == Kind::Rays {
        pools()[kind as usize].put_back_keeping(heap, at, len, Instant::now, RAYS_SPARES)
    } else {
        pools()[kind as usize].put_back_with(heap, at, len, Instant::now, || {
            // This path holds POOLS. Growth initializes the switch before any
            // adaptive heap can exist; never initialize it here.
            kind == Kind::Card && ADAPTIVE_CARD_HEAPS.get().copied().unwrap_or(false)
        })
    };
    // pools()'s guard is dropped at the end of the statement above. Never
    // acquire maker state while POOLS is held.
    MAKER_GATES[kind as usize].notify_return();
    if let Some(h) = released {
        release(kind, h);
    }
}

impl<T, R> Pool<T, R> {
    const fn new() -> Self {
        Self {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ahead_rest_until: 0,
            idle_spare: None,
            empties: Vec::new(),
        }
    }

    /// As [`Self::put_back_with`] for a pool that keeps up to `most` empty heaps, each until
    /// [`Self::take_idle`] finds it unused for long enough. Its heaps are small, so what a frame
    /// takes and gives back lies in several, and one spare would have the others made anew in
    /// every frame.
    fn put_back_keeping(
        &mut self,
        heap: usize,
        at: u64,
        len: u64,
        now: impl FnOnce() -> Instant,
        most: usize,
    ) -> Option<Heap<T, R>> {
        let h = self.heaps.get_mut(heap)?.as_mut()?;
        h.free.give_back(at, len);
        if !h.empty() {
            return None;
        }
        if self.empties.len() >= most {
            return self.heaps[heap].take();
        }
        self.empties.push((heap, now()));
        None
    }

    /// The heaps [`Self::put_back_keeping`] kept that nothing was cut from for `idle`, out of the
    /// pool.
    fn take_idle(&mut self, now: Instant, idle: Duration) -> Vec<Heap<T, R>> {
        let mut gone = Vec::new();
        let heaps = &mut self.heaps;
        self.empties.retain(|&(slot, since)| {
            if now.saturating_duration_since(since) < idle {
                return true;
            }
            gone.extend(heaps.get_mut(slot).and_then(|h| h.take_if(|h| h.empty())));
            false
        });
        gone
    }

    #[cfg(test)]
    fn put_back(&mut self, heap: usize, at: u64, len: u64, now: impl FnOnce() -> Instant) -> Option<Heap<T, R>> {
        self.put_back_with(heap, at, len, now, || false)
    }

    fn put_back_with(
        &mut self,
        heap: usize,
        at: u64,
        len: u64,
        now: impl FnOnce() -> Instant,
        prefer_larger: impl FnOnce() -> bool,
    ) -> Option<Heap<T, R>> {
        let h = self.heaps.get_mut(heap)?.as_mut()?;
        h.free.give_back(at, len);
        if !h.empty() {
            return None;
        }
        let size = h.free.size;
        let ordinary = h.ahead.is_none();
        if let Some((other, spare)) = self.heaps.iter().enumerate().find_map(|(i, h)| {
            let h = h.as_ref()?;
            (i != heap && h.empty()).then_some((i, h))
        }) {
            // Different sizes may coexist when an earlier 128 MiB heap
            // drains after a smaller heap was made under pressure. Whoever
            // empties the larger one each frame would have it made anew each
            // frame if the smaller stayed, so the larger does.
            // Ahead reservations keep their existing lifecycle.
            if ordinary && spare.ahead.is_none() && size > spare.free.size && prefer_larger() {
                self.idle_spare = Some((heap, now()));
                return self.heaps[other].take();
            }
            return self.heaps[heap].take();
        }
        self.idle_spare = Some((heap, now()));
        None
    }
}

/// Called once a second during presentation (never under a title lock).
/// Under commit pressure, reclaims all spares idle for [`pressure_idle_limit`].
/// Opt-in local pressure reclaims only empty card-backed spares idle for five
/// seconds on a known small local budget over target; the cached sample is
/// read before taking POOLS. Otherwise reclaims any sole empty spare heap that has been continuously idle for
/// at least [`SPARE_IDLE`] and is not retained under `cardmem` (plus the
/// opt-in `Brief` and `Geometry` spares unconditionally), and ray tracing's own empty
/// heaps after [`CRITICAL_SPARE_IDLE`]. Inspects only the per-kind `idle_spare`
/// slots under `POOLS`, sampling `cardmem` only if a budget-sensitive spare is due.
pub(crate) fn second(now: Instant) {
    let local_pressure = local_spare_pressure_trim_on()
        && local_spare_over_target(crate::cardmem::last_figures());
    second_in(&POOLS, now, crate::commit_pressure::current(), local_pressure, current_spare_budget, release);
}

fn second_in<T, R>(
    table: &Mutex<[Pool<T, R>; KINDS]>,
    now: Instant,
    pressure: crate::commit_pressure::CommitPressure,
    local_pressure: bool,
    read_budget: impl FnOnce() -> Option<SpareBudget>,
    mut retire: impl FnMut(Kind, Heap<T, R>),
) {
    let rays = {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        pools[Kind::Rays as usize].take_idle(now, CRITICAL_SPARE_IDLE)
    };
    for heap in rays {
        retire(Kind::Rays, heap);
    }
    // The existing critical commit sweep already releases every eligible
    // kind after five seconds. Otherwise shorten the window only for wholly
    // empty local spares. Their pieces already returned through the normal
    // lifetime path, and trim_idle rechecks the empty slot and its own age.
    if local_pressure && pressure != crate::commit_pressure::CommitPressure::Critical {
        let released = {
            let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
            trim_idle(&mut pools, now, CRITICAL_SPARE_IDLE, |kind| kind.place() != crate::hostmem::Place::Card)
        };
        for (kind, heap) in released {
            retire(kind, heap);
        }
    }
    // Under pressure no kind is retained indefinitely, so no DXGI sample
    // or unlocked window is needed. Retire outside POOLS as in sweep_idle.
    if let Some(idle) = pressure_idle_limit(pressure) {
        let released = {
            let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
            trim_idle(&mut pools, now, idle, |_| false)
        };
        for (kind, heap) in released {
            retire(kind, heap);
        }
        return;
    }
    sweep_idle(table, now, None, read_budget, retire);
}

// Keep the bytes charged until retirement, even after the slot has been reused.
struct ReleasedHeap {
    kind: Kind,
    size: u64,
    _heap: Heap,
}

impl Drop for ReleasedHeap {
    fn drop(&mut self) {
        crate::hostmem::heap_of_pieces_gone(self.kind.place(), self.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
    }
}

fn release(kind: Kind, heap: Heap) {
    let size = heap.free.size;
    let released = ReleasedHeap { kind, size, _heap: heap };
    if kind == Kind::Brief {
        // List holds protect individual pieces through completion. The idle
        // timer and budget only select spares. Every Brief heap goes through
        // the submission gate outside POOLS, since retire can drop inline.
        crate::host::retire_release(size as usize, released);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
/// Normalizes a placed buffer's `InitialState` for `CreatePlacedResource`.
///
/// Per D3D12 rules, buffers on `DEFAULT` (`Card` / `Brief` / `Rays`) and `CUSTOM` (`Shared`) heaps
/// always start in `D3D12_RESOURCE_STATE_COMMON` (except `RAYTRACING_ACCELERATION_STRUCTURE`
/// on `DEFAULT` heaps), while `UPLOAD` starts in `GENERIC_READ` and `READBACK` in `COPY_DEST`.
pub(crate) fn placed_buffer_initial_state(
    kind: Kind,
    requested: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_STATES {
    match kind {
        Kind::Upload => D3D12_RESOURCE_STATE_GENERIC_READ,
        Kind::ReadBack => D3D12_RESOURCE_STATE_COPY_DEST,
        Kind::Card | Kind::Brief | Kind::Rays
            if requested == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE =>
        {
            requested
        }
        Kind::Card | Kind::Brief | Kind::Geometry | Kind::Rays | Kind::Shared => D3D12_RESOURCE_STATE_COMMON,
    }
}

#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let small = RAYS_HEAPS.load(Ordering::Relaxed);
    take_rays_first(kind, pool, piece_len(size)?, small, |kind| {
        place_buffer(device, kind, pool, size, state, flags, |len| take(device, kind, pool, len))
    })
    .map(|(_, buffer)| buffer)
}

/// Places an uninitialized buffer in an existing card heap, without waiting
/// for the pool lock or growing the pool. A miss leaves allocation to the caller.
#[track_caller]
pub(crate) fn card_buffer_if_available(
    device: &ID3D12Device,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    place_buffer(device, Kind::Card, pool, size, state, flags, |len| {
        let (heap, number, at) = try_cut_card(&POOLS, len)?;
        Some((heap.0, number, at))
    })
}

#[track_caller]
fn place_buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
    reserve: impl FnOnce(u64) -> Option<(ID3D12Heap, usize, u64)>,
) -> Option<ID3D12Resource> {
    let len = piece_len(size)?;
    let (heap, number, at) = reserve(len)?;
    let initial_state = placed_buffer_initial_state(kind, state);
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, initial_state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
    #[cfg(feature = "diagnostics")]
    fence_retired: bool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    #[cfg(feature = "diagnostics")]
    pub(crate) fn mark_fence_retired(&mut self) {
        self.fence_retired = self.pool == crate::hostmem::Pool::Geometry
            && geometry_heap_log_enabled();
    }

    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        if self.fence_retired {
            tracing::info!(
                target: "larp::geometry_heap",
                event = "fence_release",
                pool = "geometry",
                released_tile_bytes = self.len,

                "geometry heaps: backing tile bytes released after submission fence"
            );
        }
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// Preserve the existing backing on refusal and pin the actual pool in Tiles
/// so its post-fence release never returns a chunk to its preferred pool by mistake.
/// `step` is what a geometry buffer gets at a time (`crate::pieces::chunk`): a power of
/// two that divides these heaps evenly, so they hold no other sizes.
fn take_tiles_with<T>(
    kind: Kind, pool: crate::hostmem::Pool, len: u64, step: u64,
    enabled: impl FnOnce() -> bool, mut take: impl FnMut(Kind) -> Option<T>,
) -> Option<(Kind, T)> {
    if kind == Kind::Card && pool == crate::hostmem::Pool::Geometry
        && len == step && enabled()
        && let Some(backing) = take(Kind::Geometry)
    {
        return Some((Kind::Geometry, backing));
    }
    take(kind).map(|backing| (kind, backing))
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    len: u64,
) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        #[cfg(feature = "diagnostics")]
        if pool == crate::hostmem::Pool::Geometry {
            geometry_heap_log_event(GeometryHeapEvent {
                event: "heap_take",
                pool,
                kind,
                requested_bytes: len,
                chunk_bytes: None,
                heap_size_bytes: None,
                created_heap_bytes: 0,
                outcome: "refused_invalid_piece_size",
                recovered: false,
                reason: Some("piece must be non-zero, 64 KiB aligned and <= 32 MiB"),
                vram_bytes: None,
                ram_bytes: None,
                hresult_code: None,
            });
        }
        return None;
    }
    let small = RAYS_HEAPS.load(Ordering::Relaxed);
    let (_, (kind, (heap, number, at))) = take_rays_first(kind, pool, len, small, |kind| {
        take_tiles_with(kind, pool, len, crate::pieces::chunk(), geometry_heaps, |actual| {
            take(device, actual, pool, len)
        })
    })?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles {
        heap,
        number,
        at,
        len,
        kind,
        pool,
        #[cfg(feature = "diagnostics")]
        fence_retired: false,
    })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));

    #[test]
    #[cfg(feature = "diagnostics")]
    fn geometry_heap_log_switch_is_opt_in() {
        assert!(!geometry_heap_log_enabled_in(None));
        assert!(!geometry_heap_log_enabled_in(Some("0")));
        assert!(!geometry_heap_log_enabled_in(Some("true")));
        assert!(geometry_heap_log_enabled_in(Some("1")));
        assert!(geometry_heap_log_enabled_in(Some(" 1 ")));
    }

    #[test]
    fn card_split_requires_an_explicit_one() {
        assert!(!card_split_in(None));
        for value in ["", "0 ", "on", "2"] {
            assert!(!card_split_in(Some(value.as_ref())), "{value}");
        }
        assert!(card_split_in(Some("1 ".as_ref())));
        assert_eq!(Kind::Brief.place(), crate::hostmem::Place::Card);
    }

    fn test_pools<T>() -> Mutex<[Pool<T>; KINDS]> {
        Mutex::new([const { Pool::new() }; KINDS])
    }

    #[test]
    fn reuse_only_card_cut_never_uses_another_kind_or_grows() {
        let pools = test_pools();
        let card = Kind::Card as usize;
        let brief = Kind::Brief as usize;
        {
            let mut table = pools.lock().unwrap();
            table[brief].heaps.push(Some(Heap { heap: 7u8, free: Free::empty_heap(HEAP), ahead: None }));
        }
        assert_eq!(try_cut_card(&pools, STEP), None);
        {
            let mut table = pools.lock().unwrap();
            assert!(table[card].heaps.is_empty());
            table[card].heaps.push(Some(Heap { heap: 9, free: Free::first_taken(HEAP, HEAP - STEP), ahead: None }));
        }
        assert_eq!(try_cut_card(&pools, STEP), Some((9, 0, HEAP - STEP)));
        assert_eq!(try_cut_card(&pools, STEP), None);
        let table = pools.lock().unwrap();
        assert_eq!(table[card].heaps.len(), 1);
        assert!(table[brief].heaps[0].as_ref().unwrap().empty());
    }

    #[test]
    fn card_split_spare_ages_only_after_the_last_return_and_restarts_on_reuse() {
        let pools = test_pools();
        let start = Instant::now();
        let due = start + Duration::from_secs(30);
        let brief = Kind::Brief as usize;
        {
            let mut table = pools.lock().unwrap();
            for kind in [Kind::Card, Kind::Brief] {
                let pool = &mut table[kind as usize];
                pool.heaps.push(Some(Heap { heap: 7u8, free: Free::first_taken(HEAP, 2 * STEP), ahead: None }));
                assert!(pool.put_back(0, 0, STEP, unexpected_clock).is_none());
            }
        }
        let sweep = |now| {
            let mut retired = None;
            sweep_idle(&pools, now, None, || None, |kind, h| {
                assert_eq!(kind, Kind::Brief);
                retired = Some(h.heap);
            });
            retired
        };
        assert_eq!(sweep(due), None, "one piece is still held by the list");
        {
            let mut table = pools.lock().unwrap();
            for kind in [Kind::Card, Kind::Brief] {
                assert!(table[kind as usize].put_back(0, STEP, STEP, || due).is_none());
            }
        }
        let expiry = due + Duration::from_secs(30);
        {
            let mut table = pools.lock().unwrap();
            let pool = &mut table[brief];
            pool.heaps.push(Some(Heap { heap: 8, free: Free::first_taken(HEAP, STEP), ahead: None }));
            let surplus = pool.put_back(1, 0, STEP, unexpected_clock);
            assert_eq!(surplus.map(|h| h.heap), Some(8), "only one spare per pool");
        }
        assert_eq!(sweep(expiry - Duration::from_millis(1)), None);
        assert_eq!(pools.lock().unwrap()[brief].request(STEP, unexpected_clock), Some(HeapRequest::Existing(7, 0, 0)));
        assert_eq!(sweep(expiry), None, "spare in use again");
        assert!(pools.lock().unwrap()[brief].put_back(0, 0, STEP, || expiry).is_none());
        assert_eq!(sweep(expiry), None, "old deadline was cancelled");
        assert_eq!(sweep(expiry + Duration::from_secs(30)), Some(7));
        assert_eq!(sweep(expiry + Duration::from_secs(60)), None);
        let table = pools.lock().unwrap();
        assert!(table[brief].heaps[0].is_none());
        assert!(table[Kind::Card as usize].heaps[0].as_ref().unwrap().empty());
    }

    #[test]
    fn card_split_expired_heap_can_drop_immediately_outside_the_pool_lock() {
        use std::sync::{Arc, Weak};
        struct Probe(Weak<Mutex<[Pool<Probe>; KINDS]>>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let Some(pools) = self.0.upgrade() else { return };
                assert!(pools.try_lock().is_ok(), "heap dropped under the pool lock");
            }
        }

        let pools = Arc::new(test_pools());
        let start = Instant::now();
        {
            let mut table = pools.lock().unwrap();
            let pool = &mut table[Kind::Brief as usize];
            pool.heaps.push(Some(Heap { heap: Probe(Arc::downgrade(&pools)), free: Free::first_taken(HEAP, STEP), ahead: None }));
            assert!(pool.put_back(0, 0, STEP, || start).is_none());
        }
        let mut retired = false;
        sweep_idle(
            &pools,
            start + SPARE_IDLE,
            None,
            || panic!("Brief-only expiry must not query cardmem"),
            |kind, heap| {
                assert_eq!(kind, Kind::Brief);
                drop(heap);
                retired = true;
            },
        );
        assert!(retired);
    }

    fn unexpected_clock() -> Instant {
        panic!("this creation state should not need the clock");
    }

    #[test]
    fn out_of_memory_allows_one_retry_per_cooldown_until_recovered() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.begin(unexpected_clock), Some(attempt));
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );

        let due = start + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);

        let failed_at = due + HEAP_RETRY_DELAY;
        assert_eq!(creation.failed(retry, OOM, || failed_at), None);
        let next_due = failed_at + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| next_due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| next_due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));

        let successful = creation.begin(unexpected_clock).unwrap();
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(successful, attempt);
        assert!(!creation.succeeded(successful));
        assert_eq!(
            creation.failed(attempt, OOM, || next_due),
            Some(CreationNotice::OutOfMemory)
        );
    }

    #[test]
    fn outstanding_creations_cannot_change_a_newer_retry_epoch() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        let early_oom = creation.begin(unexpected_clock).unwrap();
        let early_ok = creation.begin(unexpected_clock).unwrap();
        let late_ok = creation.begin(unexpected_clock).unwrap();
        let late_oom = creation.begin(unexpected_clock).unwrap();
        let after_recovery_oom = creation.begin(unexpected_clock).unwrap();
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );
        assert_eq!(creation.failed(early_oom, OOM, unexpected_clock), None);
        assert!(!creation.succeeded(early_ok));

        let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
        assert!(!creation.succeeded(late_ok));
        assert_eq!(creation.failed(late_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));
        assert_eq!(creation.failed(after_recovery_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), Some(retry));
    }

    #[test]
    fn a_freed_range_bypasses_growth_during_cooldown_and_retry() {
        let start = Instant::now();
        let mut pool = Pool {
            heaps: vec![Some(Heap {
                heap: 17u8,
                free: Free::first_taken(HEAP, HEAP),
                ahead: None,
            })],
            ..Pool::new()
        };
        let growth = |pool: &mut Pool<u8>, now| match pool.request(STEP, || now) {
            Some(HeapRequest::Grow(epoch)) => epoch,
            _ => panic!("expected to begin a heap creation"),
        };
        let initial_oom = growth(&mut pool, start);
        let old_oom = growth(&mut pool, start);
        let old_success = growth(&mut pool, start);
        assert_eq!(pool.creation.failed(initial_oom, OOM, || start), Some(CreationNotice::OutOfMemory));

        let first_due = start + HEAP_RETRY_DELAY;
        let failed_retry = growth(&mut pool, first_due);
        assert_eq!(pool.creation.failed(failed_retry, OOM, || first_due), None);
        assert_eq!(pool.creation.failed(old_oom, OOM, unexpected_clock), None);

        let reuse = |pool: &mut Pool<u8>| {
            pool.heaps[0].as_mut().unwrap().free.give_back(STEP, STEP);
            assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Existing(17, 0, STEP)));
        };
        reuse(&mut pool);
        let next_due = first_due + HEAP_RETRY_DELAY;
        assert_eq!(pool.request(STEP, || next_due - Duration::from_millis(1)), None);
        let active = growth(&mut pool, next_due);
        assert!(!pool.creation.succeeded(old_success));
        reuse(&mut pool);
        assert_eq!(pool.request(STEP, unexpected_clock), None);
        assert!(pool.creation.succeeded(active));
        assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Grow(active)));
    }

    #[test]
    fn a_permanent_failure_wins_over_an_outstanding_retry_for_its_kind() {
        let start = Instant::now();
        let invalid = Some(HRESULT(crate::object::E_INVALIDARG));
        for failure in [invalid, None] {
            let [mut creation, mut other_kind] = [HeapCreation::Ready(0), HeapCreation::Ready(0)];
            let attempt = creation.begin(unexpected_clock).unwrap();
            let will_refuse = creation.begin(unexpected_clock).unwrap();
            let second_refusal = creation.begin(unexpected_clock).unwrap();
            assert_eq!(
                creation.failed(attempt, OOM, || start),
                Some(CreationNotice::OutOfMemory)
            );
            let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
            assert_eq!(
                creation.failed(will_refuse, failure, unexpected_clock),
                Some(CreationNotice::Refused)
            );
            assert!(!creation.succeeded(retry));
            assert_eq!(creation.failed(second_refusal, failure, unexpected_clock), None);
            assert_eq!(creation.begin(unexpected_clock), None);
            assert_eq!(other_kind.begin(unexpected_clock), Some(0));
        }
    }

    /// A buffer object's uploaded copy (`crate::shadow`'s
    /// `Shadow::uploaded_copy`) as it asks for it: a card-heap piece in the
    /// copies' pool with unordered access, of the asked width, given back
    /// when the host destroys it and then taken by the next one; a copy past
    /// the largest piece is left to the caller, which commits it. Skipped
    /// without a D3D12 device.
    #[test]
    fn uploaded_copies_are_card_heap_pieces_up_to_the_largest() {
        // Avoid allocating two device heaps at once with the shadow test.
        let _card_pool = super::CARD_POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Trimming visits every pool, and other tests can initialize the
        // host that supplies the budget. Give this test its own pools.
        crate::host::alone_in_process::alone(
            module_path!(),
            "uploaded_copies_are_card_heap_pieces_up_to_the_largest",
            &[],
            check_uploaded_copies,
        );
    }

    fn check_uploaded_copies() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12CreateDevice,
        };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            eprintln!("skipped: no host GPU here");
            return;
        }
        let device = device.expect("a device");
        let copy = |size| {
            buffer(
                &device,
                Kind::Card,
                crate::hostmem::Pool::Copies,
                size,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )
        };
        // An empty heap expires after `SPARE_IDLE` under pressure. Keep a neighbour
        // live so the address comparison tests reuse within the same heap.
        let neighbour = copy(STEP).expect("a live piece in the card heap");
        let tight = Some(spare_budget(8 * GIB, 4 * GIB, 0, 0, false));
        for size in [STEP, 3 * STEP, MOST] {
            let placed = copy(size).expect("placed in a card heap");
            // SAFETY: a live buffer.
            let desc = unsafe { placed.GetDesc() };
            assert_eq!(desc.Width, size);
            assert!(desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
            // SAFETY: as above.
            let at = unsafe { placed.GetGPUVirtualAddress() };
            drop(placed);
            sweep_idle(&POOLS, Instant::now() + SPARE_IDLE, None, || tight, release);
            assert_eq!(live_heap_count(&pools()), 1, "the heap must still be live");
            let again = copy(size).expect("placed again");
            // SAFETY: as above.
            assert_eq!(unsafe { again.GetGPUVirtualAddress() }, at, "the piece given back is taken again");
        }
        assert!(copy(MOST + STEP).is_none(), "past the largest piece: committed by the caller");
        drop(neighbour);
        let (_, idle_since) = pools()[Kind::Card as usize]
            .idle_spare
            .expect("sole empty Card spare recorded");
        sweep_idle(
            &POOLS,
            idle_since + SPARE_IDLE - Duration::from_millis(1),
            None,
            || tight,
            release,
        );
        assert_eq!(live_heap_count(&pools()), 1, "hysteresis retains Card spare before 30s");
        sweep_idle(&POOLS, idle_since + SPARE_IDLE, None, || tight, release);
        assert_eq!(live_heap_count(&pools()), 0, "the idle Card spare expires after 30s under pressure");
    }

    #[test]
    fn a_piece_is_whole_steps_up_to_the_largest() {
        assert_eq!(piece_len(0), Some(STEP));
        assert_eq!(piece_len(STEP + 1), Some(2 * STEP));
        assert_eq!(piece_len(MOST - 1), Some(MOST));
        assert_eq!(piece_len(MOST), Some(MOST));
        // Larger buffers are committed, not placed.
        assert_eq!(piece_len(MOST + 1), None);
    }

    /// A heap as large as its largest piece: that piece fills it and
    /// leaves no free piece behind.
    #[test]
    fn a_heap_filled_by_one_piece_is_empty_once_it_is_back() {
        let mut free = Free::first_taken(MOST, MOST);
        assert!(free.pieces.is_empty());
        assert!(!free.empty(MOST));
        assert_eq!(free.fit(STEP), None);
        free.give_back(0, MOST);
        assert!(free.empty(MOST));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &MOST)]);
    }

    #[test]
    fn a_heap_is_empty_only_after_its_last_piece_is_back() {
        let mut free = Free::first_taken(HEAP, STEP);
        let mut taken = vec![(0, STEP)];
        for len in [3 * STEP, 8 * STEP, 100 * STEP] {
            let (at, n) = free.fit(len).expect("room");
            free.take(at, n, len);
            taken.push((at, len));
        }
        // The rest of the heap, so that no byte is free.
        let (at, n) = free.fit(STEP).expect("room");
        free.take(at, n, n);
        taken.push((at, n));
        assert_eq!(free.bytes, 0);
        // Back out of order, the last one between two free pieces.
        for &i in &[0, 2, 4, 1] {
            let (at, len) = taken[i];
            free.give_back(at, len);
            assert!(!free.empty(HEAP));
        }
        let (at, len) = taken[3];
        free.give_back(at, len);
        assert!(free.empty(HEAP));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &HEAP)]);
    }

    #[test]
    fn placed_buffer_initial_state_normalizes_buffers_to_d3d12_rules() {
        assert_eq!(
            placed_buffer_initial_state(Kind::Card, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Brief, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(
                Kind::Card,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            ),
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(
            placed_buffer_initial_state(
                Kind::Shared,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            ),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Shared, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Upload, D3D12_RESOURCE_STATE_COMMON),
            D3D12_RESOURCE_STATE_GENERIC_READ
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::ReadBack, D3D12_RESOURCE_STATE_COMMON),
            D3D12_RESOURCE_STATE_COPY_DEST
        );
    }

    #[test]
    fn upload_pool_triggers_ahead_past_75_percent_and_skips_with_spare() {
        let allow_all = |full, spare, bytes| {
            crate::ahead::may_make_for(full, spare, 0, bytes, false)
        };
        let budget = crate::ahead::Budget::new(crate::ahead::MOST_HELD);
        // Exactly 75% used (96 MiB of 128 MiB): must NOT trigger ahead creation.
        let mut pool = Pool::<u32, crate::ahead::Reservation<'_>> {
            heaps: vec![Some(Heap {
                heap: 1u32,
                free: Free::first_taken(HEAP, 96 << 20),
                ahead: None,
            })],
            ..Pool::new()
        };
        assert!(!pool.wants_ahead_with(1_000, allow_all));

        // 75% + 64 KiB used: triggers ahead creation.
        let _ = pool.cut(STEP).expect("64 KiB cut fits");
        assert!(pool.wants_ahead_with(1_000, allow_all));

        // Once an empty ahead spare is installed, wants_ahead becomes false and
        // a second spare install is refused (never double-allocate spares) and refunds budget.
        let spare = Heap {
            heap: 2u32,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: budget.try_reserve(HEAP).expect("reserve spare 1"),
            }),
        };
        assert!(pool.install_ahead_heap(spare, 0).is_ok());
        assert_eq!(budget.held(), HEAP);
        assert!(!pool.wants_ahead_with(1_000, allow_all));

        let duplicate = Heap {
            heap: 3u32,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: budget.try_reserve(HEAP).expect("reserve duplicate spare"),
            }),
        };
        assert_eq!(budget.held(), 2 * HEAP);
        let err = pool.install_ahead_heap(duplicate, 0);
        assert!(
            err.is_err(),
            "pool with an existing empty spare must refuse a second ahead spare"
        );
        drop(err);
        assert_eq!(
            budget.held(),
            HEAP,
            "dropping refused duplicate spare must refund its RAII reservation"
        );
    }

    #[test]
    fn unused_ahead_heap_evicts_after_60s_with_60s_cooldown() {
        const REST: u64 = crate::ahead::UNUSED_RECLAIM_MS;
        assert_eq!(REST, 60_000);
        let allow_all = |full, spare, bytes| {
            crate::ahead::may_make_for(full, spare, 0, bytes, false)
        };
        let budget = crate::ahead::Budget::new(crate::ahead::MOST_HELD);
        let mut pool = Pool::<u32, crate::ahead::Reservation<'_>> {
            heaps: vec![
                Some(Heap {
                    heap: 1u32,
                    free: Free::first_taken(HEAP, 100 << 20),
                    ahead: None,
                }),
                Some(Heap {
                    heap: 2u32,
                    free: Free::empty_heap(HEAP),
                    ahead: Some(AheadTag {
                        since_ms: 1_000,
                        _reservation: budget.try_reserve(HEAP).expect("reserve spare"),
                    }),
                }),
            ],
            ..Pool::new()
        };
        assert_eq!(budget.held(), HEAP);

        // 59,999 ms elapsed: still within 60 s window, not evicted.
        assert!(pool.take_expired_ahead(1_000 + REST - 1, REST).is_empty());
        assert_eq!(budget.held(), HEAP);

        // 60,000 ms elapsed: evicted and 60 s post-eviction cooldown starts.
        let evicted = pool.take_expired_ahead(1_000 + REST, REST);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].heap, 2u32);
        assert!(pool.heaps[1].is_none());
        assert_eq!(
            budget.held(),
            HEAP,
            "reservation stays owned by evicted spare until dropped"
        );
        drop(evicted);
        assert_eq!(budget.held(), 0, "dropping evicted spare refunds budget");

        // During cooldown (until 121_000 ms): refuses ahead creation even though > 75% used.
        assert!(!pool.wants_ahead_with(1_000 + REST, allow_all));
        assert!(!pool.wants_ahead_with(1_000 + 2 * REST - 1, allow_all));

        // Cooldown expired: allowed again.
        assert!(pool.wants_ahead_with(1_000 + 2 * REST, allow_all));

        // Positive control: an ahead heap that HAS a piece cut from it drops its
        // `AheadTag` reservation immediately and is NOT evicted as an unused ahead spare later.
        let used_ahead = Heap {
            heap: 4u32,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 200_000,
                _reservation: budget.try_reserve(HEAP).expect("reserve second spare"),
            }),
        };
        assert_eq!(budget.held(), HEAP);
        pool.heaps[0] = None;
        assert!(pool.install_ahead_heap(used_ahead, 0).is_ok());
        let (_, idx, at, was_ahead, _) = pool.cut(STEP).expect("cut from ahead spare");
        assert!(was_ahead, "first cut from ahead spare must report was_ahead");
        assert_eq!(
            budget.held(),
            0,
            "consuming ahead spare must immediately refund its RAII reservation"
        );
        pool.heaps[idx].as_mut().unwrap().free.give_back(at, STEP);
        assert!(pool.heaps[idx].as_ref().unwrap().empty());
        assert!(
            pool.take_expired_ahead(200_000 + REST, REST).is_empty(),
            "a previously used heap must not be evicted as an unused ahead spare"
        );
    }

    #[test]
    fn expired_ahead_heap_unwind_refunds_budget() {
        const REST: u64 = crate::ahead::UNUSED_RECLAIM_MS;
        let budget = crate::ahead::Budget::new(crate::ahead::MOST_HELD);
        let mut pool = Pool::<u32, crate::ahead::Reservation<'_>> {
            heaps: vec![Some(Heap {
                heap: 7u32,
                free: Free::empty_heap(HEAP),
                ahead: Some(AheadTag {
                    since_ms: 1_000,
                    _reservation: budget.try_reserve(HEAP).expect("reserve 128 MiB"),
                }),
            })],
            ..Pool::new()
        };
        assert_eq!(budget.held(), HEAP);

        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let expired = pool.take_expired_ahead(1_000 + REST, REST);
            assert_eq!(expired.len(), 1);
            // Simulate a panic (e.g. from tracing::debug!) after taking expired
            // spares from `POOLS` and before any manual cleanup loop runs.
            panic!("simulated unwind after taking expired ahead spare");
        }));
        assert!(unwound.is_err());
        assert!(pool.heaps[0].is_none());
        assert_eq!(
            budget.held(),
            0,
            "unwinding after taking an expired spare must strictly refund the budget"
        );
    }

    /// A wait that no test reaches, for a [`MakerGate`] or an [`crate::ahead::Gate`]. On a loaded
    /// machine any thread of a test can be off the processor for longer than [`MAKER_WAIT`], and a
    /// waiter then rightly starts the fallback maker. Only the test of the fallback uses that wait.
    const NO_FALLBACK: Duration = Duration::from_secs(600);
    /// How long a test waits for a thread that should answer: far above the delays of a loaded
    /// machine, and below [`NO_FALLBACK`], so that a caller nobody wakes is noticed.
    const HANGS: Duration = Duration::from_secs(60);

    /// Deterministically proves the calling thread does NOT hold `mutex` by
    /// acquiring it on a probe thread with a bounded timeout (avoids racy `try_lock`).
    fn assert_mutex_unlocked<T: Send + 'static>(mutex: &std::sync::Arc<Mutex<T>>, context: &str) {
        let m = std::sync::Arc::clone(mutex);
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = std::thread::spawn(move || {
            let guard = m.lock().unwrap_or_else(|e| e.into_inner());
            drop(guard);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(HANGS).is_ok(),
            "pool mutex was held by caller during {context}"
        );
        probe.join().unwrap();
    }

    /// Proves no thread holds `gate`'s state lock by taking it on a probe
    /// thread with a bounded wait, as [`assert_mutex_unlocked`] does for POOLS.
    fn assert_gate_unlocked(gate: &std::sync::Arc<MakerGate>, context: &str) {
        let gate = std::sync::Arc::clone(gate);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(gate.state.lock().unwrap_or_else(|e| e.into_inner()));
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(HANGS).is_ok(),
            "maker gate state was held during {context}"
        );
    }

    /// A model of the ordering `notify_return` relies on, not of `MakerGate`
    /// itself: POOLS as a mutex and the `maker_active` hint as an atomic. The
    /// gate's mutex, condvar and the permit drop clearing the hint are left
    /// out; the comment in `notify_return` carries that part of the argument.
    #[test]
    fn loom_maker_active_hint_cannot_miss_a_return_after_pool_miss() {
        loom::model(|| {
            use loom::sync::atomic::{AtomicBool, Ordering};
            use loom::sync::{Arc, Mutex};
            use loom::thread;

            let pool = Arc::new(Mutex::new(false));
            let maker_active = Arc::new(AtomicBool::new(false));
            let maker_missed = Arc::new(AtomicBool::new(false));
            let notified = Arc::new(AtomicBool::new(false));

            let maker = {
                let pool = Arc::clone(&pool);
                let maker_active = Arc::clone(&maker_active);
                let maker_missed = Arc::clone(&maker_missed);
                thread::spawn(move || {
                    let free = pool.lock().unwrap();
                    if !*free {
                        maker_active.store(true, Ordering::Release);
                        maker_missed.store(true, Ordering::Relaxed);
                    }
                    drop(free);
                })
            };
            let returner = {
                let pool = Arc::clone(&pool);
                let maker_active = Arc::clone(&maker_active);
                let notified = Arc::clone(&notified);
                thread::spawn(move || {
                    *pool.lock().unwrap() = true;
                    if maker_active.load(Ordering::Acquire) {
                        notified.store(true, Ordering::Relaxed);
                    }
                })
            };

            maker.join().unwrap();
            returner.join().unwrap();
            if maker_missed.load(Ordering::Relaxed) {
                assert!(notified.load(Ordering::Relaxed));
            }
        });
    }

    #[test]
    fn only_the_switch_and_a_small_card_make_compact_heaps() {
        for (compact, budget, size) in [
            (false, 7 << 30, HEAP),
            (false, SPARE_BUDGET_MIN, HEAP),
            (true, 7 << 30, SMALL_CARD_HEAP),
            (true, SPARE_BUDGET_MIN - 1, SMALL_CARD_HEAP),
            (true, SPARE_BUDGET_MIN, HEAP),
        ] {
            assert_eq!(card_heap_for(compact, budget), size, "{compact} {budget}");
        }
    }

    #[test]
    fn adaptive_card_heaps_requires_an_explicit_on_word() {
        let enabled = |value: Option<&str>| adaptive_card_heaps_in(value.map(std::ffi::OsStr::new));
        for value in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("typo")] {
            assert!(!enabled(value), "{value:?}");
        }
        for value in ["1", "on", "TRUE", "yes", " 1 ", r#""on""#] {
            assert!(enabled(Some(value)), "{value:?}");
        }
    }

    #[test]
    fn adaptive_card_growth_excludes_sparse_geometry_rt_and_all_other_pools() {
        for kind in ALL_KINDS {
            for pool in crate::hostmem::POOLS {
                let allowed = kind == Kind::Card
                    && [crate::hostmem::Pool::Copies, crate::hostmem::Pool::Bind].contains(&pool);
                assert_eq!(adaptive_card_growth_eligible(kind, pool), allowed,
                    "{kind:?} {pool:?}");
            }
        }
    }

    #[test]
    fn adaptive_card_room_distinguishes_small_budget_from_unknown_or_calm() {
        let figures = |budget, used| Some(crate::cardmem::Figures { budget, system: 12 << 30, used });
        let small_target = (4 << 30) - (160 << 20);
        for (f, want) in [
            (None, None),
            (figures(0, 0), None),
            (figures(4 << 30, small_target), Some(0)),
            (figures(4 << 30, small_target + STEP), Some(0)),
            (figures(4 << 30, small_target - HEAP), Some(HEAP)),
            (figures(8 << 30, 6 << 30), Some(1792 << 20)),
            (figures(10 << 30, 10 << 30), None),
            (figures(12 << 30, 12 << 30), None),
        ] {
            assert_eq!(adaptive_card_room(f), want);
        }
    }

    #[test]
    fn adaptive_card_growth_preserves_max_piece_and_uses_smaller_steps_only_under_pressure() {
        for base in [HEAP, SMALL_CARD_HEAP] {
            for len in (STEP..=MOST).step_by(STEP as usize) {
                for room in [None, Some(0), Some(HEAP - 1), Some(HEAP), Some(2 * HEAP)] {
                    let chosen = adaptive_card_heap_size(base, len, room);
                    let want = if room.is_some_and(|r| r < HEAP) {
                        if len <= 8 << 20 { 16 << 20 } else { 32 << 20 }
                    } else {
                        base
                    };
                    assert_eq!(chosen, want, "{base} {len} {room:?}");
                    assert!(chosen >= len && chosen <= base);
                }
            }
        }
    }

    #[test]
    fn larger_empty_heap_replaces_small_idle_spare_when_sizes_mix() {
        let start = Instant::now();
        for first_small in [false, true] {
            let (first, second) = if first_small { (PRESSURED_CARD_HEAP, HEAP) } else { (HEAP, PRESSURED_CARD_HEAP) };
            let mut pool = Pool::<u32, ()>::new();
            for (id, size) in [(0, first), (1, second)] {
                pool.heaps.push(Some(Heap { heap: id, free: Free::first_taken(size, STEP), ahead: None }));
            }
            assert!(pool.put_back_with(0, 0, STEP, || start, || true).is_none());
            let later = start + Duration::from_secs(1);
            let dropped = pool.put_back_with(1, 0, STEP, || later, || true).expect("excess empty heap");
            assert_eq!(dropped.free.size, PRESSURED_CARD_HEAP);
            let large_slot = usize::from(first_small);
            let kept = pool.heaps[large_slot].as_ref().expect("larger spare");
            assert_eq!(kept.free.size, HEAP);
            assert_eq!(pool.idle_spare, Some((large_slot, if first_small { later } else { start })));
            assert_eq!(pool.cut(STEP).map(|(_, i, at, _, size)| (i, at, size)), Some((large_slot, 0, HEAP)));
            assert!(pool.idle_spare.is_none());
        }

        // Opt-out must preserve the older mixed-size behavior exactly: the
        // one that empties second goes, whatever its size.
        for (first, second) in [(HEAP, PRESSURED_CARD_HEAP), (PRESSURED_CARD_HEAP, HEAP)] {
            let mut pool = Pool::<u32, ()>::new();
            for (id, size) in [(0, first), (1, second)] {
                pool.heaps.push(Some(Heap { heap: id, free: Free::first_taken(size, STEP), ahead: None }));
            }
            assert!(pool.put_back(0, 0, STEP, || start).is_none());
            assert_eq!(pool.put_back(1, 0, STEP, || start).expect("excess spare").free.size, second);
            assert_eq!(pool.idle_spare, Some((0, start)));
        }
    }

    /// Scratch of 40 MiB a frame, given back before the next frame asks, with
    /// an empty small heap beside its own that bind buffers left behind.
    #[test]
    fn a_burst_every_frame_does_not_make_its_heap_anew_beside_a_small_spare() {
        let start = Instant::now();
        let mut pool = Pool::<u32, ()>::new();
        pool.heaps.push(Some(Heap { heap: 0, free: Free::first_taken(PRESSURED_CARD_HEAP, STEP), ahead: None }));
        assert!(pool.put_back_with(0, 0, STEP, || start, || true).is_none());
        let mut made = 0;
        for _ in 0..60 {
            let mut pieces = Vec::new();
            for len in [24 << 20, 16 << 20] {
                let (slot, at) = if let Some((_, slot, at, ..)) = pool.cut(len) {
                    (slot, at)
                } else {
                    // (ray tracing's growth stays a whole heap, whatever the room)
                    made += 1;
                    let heap = Heap { heap: made, free: Free::first_taken(HEAP, len), ahead: None };
                    let slot = pool.heaps.iter().position(Option::is_none).unwrap_or(pool.heaps.len());
                    if slot == pool.heaps.len() {
                        pool.heaps.push(None);
                    }
                    pool.heaps[slot] = Some(heap);
                    (slot, 0)
                };
                pieces.push((slot, at, len));
            }
            for (slot, at, len) in pieces {
                drop(pool.put_back_with(slot, at, len, || start, || true));
            }
        }
        assert_eq!(made, 1, "one heap serves every frame");
    }

    #[test]
    fn a_small_card_has_ray_tracing_heaps_of_their_own_and_the_switch_wins() {
        for (asked, dedicated, on) in [
            (None, 4 << 30, true),
            (None, 8 << 30, true),
            (None, SMALL_CARD - 1, true),
            (None, SMALL_CARD, false),
            (None, 16 << 30, false),
            (None, 0, false),
            (Some(false), 8 << 30, false),
            (Some(true), 16 << 30, true),
        ] {
            assert_eq!(rays_heaps_for(asked, dedicated), on, "{asked:?} {dedicated}");
        }
    }

    #[test]
    fn only_small_pieces_of_ray_tracing_are_cut_from_its_own_heaps() {
        use crate::hostmem::Pool as For;
        let asks = |kind, pool, len, small, refused: Option<Kind>| {
            let mut asked = Vec::new();
            let got = take_rays_first(kind, pool, len, small, |kind| {
                asked.push(kind);
                (Some(kind) != refused).then_some(())
            });
            (got.map(|(kind, ())| kind), asked)
        };
        for len in [STEP, 1 << 20, RAYS_MOST] {
            assert_eq!(asks(Kind::Card, For::RayTracing, len, true, None), (Some(Kind::Rays), vec![Kind::Rays]));
            assert_eq!(asks(Kind::Card, For::RayTracing, len, false, None), (Some(Kind::Card), vec![Kind::Card]));
        }
        // Larger ones, and others' pieces, lie where they did.
        assert_eq!(asks(Kind::Card, For::RayTracing, RAYS_MOST + STEP, true, None), (Some(Kind::Card), vec![Kind::Card]));
        for kind in ALL_KINDS {
            for pool in crate::hostmem::POOLS {
                if (kind, pool) != (Kind::Card, For::RayTracing) {
                    assert_eq!(asks(kind, pool, STEP, true, None), (Some(kind), vec![kind]), "{pool:?}");
                }
            }
        }
        // None to be had: the card's heaps, and the piece is known as theirs, to go back there.
        let refused = Some(Kind::Rays);
        assert_eq!(asks(Kind::Card, For::RayTracing, STEP, true, refused), (Some(Kind::Card), vec![Kind::Rays, Kind::Card]));
        assert!(heap_size_of(Kind::Rays) >= 2 * RAYS_MOST, "a heap takes two of the largest");
    }

    /// Takes `len` bytes of `pool`, whose heaps are `size` long: the piece, and whether a heap was made.
    fn cut_or_make(pool: &mut Pool<u32, ()>, len: u64, size: u64) -> ((usize, u64, u64), bool) {
        if let Some((_, slot, at, ..)) = pool.cut(len) {
            return ((slot, at, len), false);
        }
        let made = Heap { heap: 0, free: Free::first_taken(size, len), ahead: None };
        let (slot, _) = pool.install_heap(made, 0);
        ((slot, 0, len), true)
    }

    /// 48 MiB of scratch and inputs a frame, all back before the next frame asks.
    #[test]
    fn a_burst_every_frame_makes_its_small_heaps_once_and_they_go_soon_after_it() {
        let start = Instant::now();
        let mut pool = Pool::<u32, ()>::new();
        let mut made = 0;
        let mut now = start;
        for _ in 0..120 {
            now += Duration::from_millis(16);
            let mut pieces = Vec::new();
            for _ in 0..12 {
                let (piece, new) = cut_or_make(&mut pool, RAYS_MOST, RAYS_HEAP);
                made += u32::from(new);
                pieces.push(piece);
            }
            for (slot, at, len) in pieces {
                assert!(pool.put_back_keeping(slot, at, len, || now, RAYS_SPARES).is_none());
            }
            assert!(pool.take_idle(now, CRITICAL_SPARE_IDLE).is_empty(), "in use every frame");
        }
        assert_eq!(made, 6, "the first frame's heaps serve every frame");
        // One heap is used on; the others go once they stood empty for the time.
        let ((slot, at, len), new) = cut_or_make(&mut pool, STEP, RAYS_HEAP);
        assert!(!new);
        assert!(pool.take_idle(now + CRITICAL_SPARE_IDLE - Duration::from_millis(1), CRITICAL_SPARE_IDLE).is_empty());
        assert_eq!(pool.take_idle(now + CRITICAL_SPARE_IDLE, CRITICAL_SPARE_IDLE).len(), 5);
        assert!(pool.heaps[slot].is_some() && pool.empties.is_empty());
        // Its time starts with its last piece's return.
        let back = now + Duration::from_secs(60);
        assert!(pool.put_back_keeping(slot, at, len, || back, RAYS_SPARES).is_none());
        assert!(pool.take_idle(back, CRITICAL_SPARE_IDLE).is_empty());
        assert_eq!(pool.take_idle(back + CRITICAL_SPARE_IDLE, CRITICAL_SPARE_IDLE).len(), 1);
        assert!(pool.heaps.iter().all(Option::is_none));
    }

    #[test]
    fn small_empty_heaps_stay_only_up_to_the_size_of_one_large_spare() {
        let start = Instant::now();
        let mut pool = Pool::<u32, ()>::new();
        let pieces: Vec<_> = (0..RAYS_SPARES + 3).map(|_| cut_or_make(&mut pool, RAYS_HEAP, RAYS_HEAP).0).collect();
        let gone = pieces
            .into_iter()
            .filter_map(|(slot, at, len)| pool.put_back_keeping(slot, at, len, || start, RAYS_SPARES))
            .count();
        assert_eq!(gone, 3);
        let kept: u64 = pool.heaps.iter().flatten().map(|h| h.free.size).sum();
        assert_eq!((kept, pool.empties.len()), (HEAP, RAYS_SPARES));
    }

    /// What stays of a level's structures after most of it went: one small piece in every 32 MiB.
    #[test]
    fn a_small_piece_in_use_keeps_a_small_heap_and_not_a_large_one() {
        let start = Instant::now();
        let kept = |size: u64, small: bool| {
            let mut pool = Pool::<u32, ()>::new();
            let pieces: Vec<_> = (0..512).map(|_| cut_or_make(&mut pool, 1 << 20, size).0).collect();
            for (i, (slot, at, len)) in pieces.into_iter().enumerate() {
                if i % 32 == 0 {
                    continue;
                }
                if small {
                    drop(pool.put_back_keeping(slot, at, len, || start, RAYS_SPARES));
                } else {
                    drop(pool.put_back(slot, at, len, || start));
                }
            }
            drop(pool.take_idle(start + CRITICAL_SPARE_IDLE, CRITICAL_SPARE_IDLE));
            pool.heaps.iter().flatten().map(|h| h.free.size).sum::<u64>()
        };
        assert_eq!(kept(HEAP, false), 512 << 20, "16 MiB in use hold all of it");
        assert_eq!(kept(RAYS_HEAP, true), 128 << 20);
    }

    #[test]
    fn the_sweep_lets_ray_tracings_empty_heaps_go_outside_the_lock_at_any_pressure() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        for pressure in [Normal, Tight, Critical] {
            let pools = test_pools();
            let start = Instant::now();
            {
                let mut table = pools.lock().unwrap();
                let rays = &mut table[Kind::Rays as usize];
                for id in 0..3u8 {
                    rays.heaps.push(Some(Heap { heap: id, free: Free::first_taken(RAYS_HEAP, STEP), ahead: None }));
                    if id > 0 {
                        assert!(rays.put_back_keeping(id.into(), 0, STEP, || start, RAYS_SPARES).is_none());
                    }
                }
            }
            let sweep = |at| {
                let mut gone = Vec::new();
                second_in(&pools, at, pressure, false, || panic!("no figures are asked for"), |kind, h| {
                    assert!(pools.try_lock().is_ok(), "let go under the pool lock");
                    gone.push((kind, h.heap));
                });
                gone
            };
            assert!(sweep(start + CRITICAL_SPARE_IDLE - Duration::from_millis(1)).is_empty());
            assert_eq!(sweep(start + CRITICAL_SPARE_IDLE), [(Kind::Rays, 1), (Kind::Rays, 2)]);
            assert!(sweep(start + Duration::from_secs(600)).is_empty(), "a piece is in use in the last one");
        }
    }

    #[test]
    fn mixed_spare_release_waits_for_every_piece_and_preserves_ahead_reservation() {
        let start = Instant::now();
        let mut pool = Pool::<u32, ()>::new();
        pool.heaps.push(Some(Heap { heap: 0, free: Free::first_taken(HEAP, 2 * STEP), ahead: None }));
        pool.heaps.push(Some(Heap { heap: 1, free: Free::first_taken(PRESSURED_CARD_HEAP, STEP), ahead: None }));
        // One heap's last piece returns, but the older heap still has two.
        assert!(pool.put_back_with(1, 0, STEP, || start, || true).is_none());
        assert_eq!(pool.heaps[0].as_ref().expect("live pieces").free.bytes, HEAP - 2 * STEP);
        assert!(pool.put_back_with(0, 0, STEP, || start, || true).is_none());
        assert_eq!(pool.heaps[0].as_ref().expect("second live piece").free.bytes, HEAP - STEP);
        let dropped = pool.put_back_with(0, STEP, STEP, || start, || true).expect("now every piece returned");
        assert!(dropped.empty());
        assert_eq!(dropped.free.size, PRESSURED_CARD_HEAP);
        assert_eq!(pool.idle_spare, Some((0, start)));

        let mut ahead = Pool::<u32, ()>::new();
        ahead.heaps.push(Some(Heap {
            heap: 0,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag { since_ms: 0, _reservation: () }),
        }));
        ahead.heaps.push(Some(Heap { heap: 1, free: Free::first_taken(PRESSURED_CARD_HEAP, STEP), ahead: None }));
        let dropped = ahead.put_back_with(1, 0, STEP, || start, || true).expect("ordinary spare beside ahead");
        assert_eq!(dropped.free.size, PRESSURED_CARD_HEAP);
        assert!(ahead.heaps[0].as_ref().expect("ahead spare").ahead.is_some());
    }

    #[test]
    fn adaptive_card_growth_reduces_backing_in_a_sparse_live_burst() {
        let start = Instant::now();
        let simulate = |room| {
            let mut pool = Pool::<u32, ()>::new();
            let requests = [4 << 20, 24 << 20, 28 << 20];
            let mut pieces = Vec::new();
            for len in requests {
                let (slot, at) = if let Some((_, slot, at, ..)) = pool.cut(len) {
                    (slot, at)
                } else {
                    let size = adaptive_card_heap_size(HEAP, len, room);
                    let slot = pool.heaps.len();
                    pool.heaps.push(Some(Heap { heap: slot as u32, free: Free::first_taken(size, len), ahead: None }));
                    (slot, 0)
                };
                pieces.push((slot, at, len));
            }
            let backing = pool.heaps.iter().flatten().map(|heap| heap.free.size).sum::<u64>();
            let creates = pool.heaps.len();
            for (slot, at, len) in pieces {
                drop(pool.put_back_with(slot, at, len, || start, || true));
            }
            let retained = pool.heaps.iter().flatten().map(|heap| heap.free.size).sum::<u64>();
            (backing, creates, retained)
        };
        // Same 56 MiB of live buffers; normal/unknown figures unchanged.
        assert_eq!(simulate(None), (128 << 20, 1, 128 << 20));
        assert_eq!(simulate(Some(HEAP)), (128 << 20, 1, 128 << 20));
        // Tight local headroom: three heaps, two extra creates, 48 MiB
        // lower live backing and 96 MiB less retained empty capacity.
        assert_eq!(simulate(Some(0)), (80 << 20, 3, 32 << 20));
    }

    /// The size reported is the chosen heap's own, in a pool that holds heaps
    /// of both sizes: one made before the budget was known is still used after.
    #[test]
    fn a_piece_reports_the_size_of_the_heap_it_is_in() {
        let pool = Mutex::new(Pool::<u32, ()>::new());
        let gate = MakerGate::new();
        let take = |len: u64, made: Option<(u32, u64)>| {
            let taken = take_from_pool_with(
                len,
                false,
                || pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |_attempt| made,
                |_| false,
                || {},
                &gate,
                || {},
            )
            .expect("a piece");
            (taken.heap, taken.heap_size, taken.made_inline)
        };
        assert_eq!(take(HEAP - STEP, Some((1, HEAP))), (1, HEAP, true));
        assert_eq!(take(MOST, Some((2, SMALL_CARD_HEAP))), (2, SMALL_CARD_HEAP, true));
        // The large heap has the only room left, then a new small one is reused.
        assert_eq!(take(STEP, None), (1, HEAP, false));
        assert_eq!(take(STEP, Some((3, SMALL_CARD_HEAP))), (3, SMALL_CARD_HEAP, true));
        assert_eq!(take(STEP, None), (3, SMALL_CARD_HEAP, false));
    }

    /// With the switch unset every heap in the PC's memory is 128 MiB; with it
    /// read-back and shared heaps are 32 MiB, which still holds the largest piece.
    #[test]
    fn small_heaps_shrink_read_back_and_shared_alone() {
        let pc = [Kind::Upload, Kind::ReadBack, Kind::Shared];
        assert_eq!(pc.map(|kind| pc_heap_for(kind, false)), [128 << 20; 3]);
        assert_eq!(pc.map(|kind| pc_heap_for(kind, true)), [128 << 20, 32 << 20, 32 << 20]);
        assert!(pc.iter().all(|&kind| pc_heap_for(kind, true) >= MOST));
    }

    /// On both ways to a new heap: pieces fill it to its own size and no
    /// further, it is the kind's spare once they are back, and a second one
    /// that empties beside it is let go with its own size.
    #[test]
    fn a_small_heap_is_filled_and_let_go_by_its_own_size() {
        for gated in [false, true] {
            for size in [HEAP, SMALL_PC_HEAP] {
                let pool = Mutex::new(Pool::<u32, ()>::new());
                let gate = MakerGate::new();
                let made = std::cell::Cell::new(0u32);
                let take = || {
                    let taken = take_from_pool_with(
                        MOST / 2,
                        gated,
                        || pool.lock().unwrap(),
                        || crate::ahead::Turn::Make(None),
                        |_| {
                            made.set(made.get() + 1);
                            Some((made.get(), size))
                        },
                        |_| false,
                        || {},
                        &gate,
                        || {},
                    )
                    .expect("a piece");
                    (taken.number, taken.at)
                };
                let whole = (size / (MOST / 2)) as usize;
                let pieces: Vec<_> = (0..whole).map(|_| take()).collect();
                assert_eq!(made.get(), 1, "{whole} pieces fill one heap of {size} bytes");
                assert!(pieces.iter().all(|&(number, at)| number == 0 && at < size));
                let second = take();
                assert_eq!((made.get(), second), (2, (1, 0)));

                let give = |(number, at)| pool.lock().unwrap().put_back(number, at, MOST / 2, Instant::now);
                for &piece in &pieces {
                    assert!(give(piece).is_none(), "the kind's spare is kept");
                }
                let gone = give(second).expect("a second empty heap goes");
                assert_eq!((gone.heap, gone.free.size), (2, size));
            }
        }
    }

    #[test]
    fn non_gated_concurrent_misses_coalesce_heap_creation() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 6;
        let pool = Arc::new(Mutex::new(Pool::<u32, ()>::new()));
        let maker_gate = Arc::new(MakerGate::with_wait(NO_FALLBACK));
        let created = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(THREADS));
        let all_missed = Arc::new(Barrier::new(THREADS));

        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let pool = Arc::clone(&pool);
                let maker_gate = Arc::clone(&maker_gate);
                let created = Arc::clone(&created);
                let start = Arc::clone(&start);
                let all_missed = Arc::clone(&all_missed);
                std::thread::spawn(move || {
                    start.wait();
                    let taken = take_from_pool_with(
                        STEP,
                        false,
                        || pool.lock().unwrap_or_else(|e| e.into_inner()),
                        || crate::ahead::Turn::Again,
                        |_attempt| {
                            assert_mutex_unlocked(&pool, "non-gated heap creation");
                            assert_gate_unlocked(&maker_gate, "non-gated heap creation");
                            let id = created.fetch_add(1, Ordering::Relaxed) + 1;
                            Some((id as u32, HEAP))
                        },
                        |_| false,
                        || {},
                        &maker_gate,
                        || { all_missed.wait(); },
                    )
                    .expect("heap creation must satisfy every caller");
                    (taken.heap, taken.number, taken.at)
                })
            })
            .collect();

        let results: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(created.load(Ordering::Relaxed), 1);
        assert!(
            results
                .iter()
                .all(|(heap, number, _)| *heap == 1 && *number == 0)
        );
        let mut offsets: Vec<_> = results.iter().map(|(_, _, at)| *at).collect();
        offsets.sort_unstable();
        assert_eq!(
            offsets,
            (0..THREADS).map(|i| i as u64 * STEP).collect::<Vec<_>>()
        );
    }

    #[test]
    fn non_gated_waiter_uses_returned_range_while_maker_is_stalled() {
        use std::sync::{Arc, mpsc};

        let pool = Arc::new(Mutex::new(Pool::<u32, ()>::new()));
        pool.lock().unwrap().heaps.push(Some(Heap {
            heap: 1,
            free: Free::first_taken(HEAP, HEAP),
            ahead: None,
        }));
        let maker_gate = Arc::new(MakerGate::with_wait(NO_FALLBACK));
        let (maker_started_tx, maker_started_rx) = mpsc::channel();
        let (release_maker_tx, release_maker_rx) = mpsc::channel();

        let first_pool = Arc::clone(&pool);
        let first_gate = Arc::clone(&maker_gate);
        let first = std::thread::spawn(move || {
            take_from_pool_with(
                STEP,
                false,
                || first_pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |_attempt| {
                    maker_started_tx.send(()).unwrap();
                    release_maker_rx
                        .recv_timeout(HANGS)
                        .expect("test releases the stalled maker");
                    Some((2u32, HEAP))
                },
                |_| false,
                || {},
                &first_gate,
                || {},
            )
            .expect("first maker succeeds")
        });
        maker_started_rx
            .recv_timeout(HANGS)
            .expect("first maker starts");

        let second_pool = Arc::clone(&pool);
        let second_gate = Arc::clone(&maker_gate);
        let (second_tx, second_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let result = take_from_pool_with(
                STEP,
                false,
                || second_pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |_| panic!("returned range must satisfy the waiter"),
                |_| false,
                || {},
                &second_gate,
                || {},
            )
            .map(|taken| (taken.heap, taken.number, taken.at));
            second_tx.send(result).unwrap();
        });
        assert!(maker_gate.wait_until_waiting(1, HANGS));

        {
            let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
            assert!(pool.put_back(0, 0, STEP, Instant::now).is_none());
        }
        maker_gate.notify_return();
        assert_eq!(
            second_rx.recv_timeout(HANGS).unwrap(),
            Some((1, 0, 0))
        );
        second.join().unwrap();

        release_maker_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap().heap, 2);
    }

    #[test]
    fn non_gated_failed_maker_wakes_waiters_without_retrying_during_cooldown() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, mpsc};

        const OOM: HRESULT = HRESULT(0x8007000E_u32 as i32);
        let pool = Arc::new(Mutex::new(Pool::<u32, ()>::new()));
        let maker_gate = Arc::new(MakerGate::with_wait(NO_FALLBACK));
        let attempts = Arc::new(AtomicUsize::new(0));
        let (maker_started_tx, maker_started_rx) = mpsc::channel();
        let (fail_maker_tx, fail_maker_rx) = mpsc::channel();

        let first_pool = Arc::clone(&pool);
        let first_gate = Arc::clone(&maker_gate);
        let first_attempts = Arc::clone(&attempts);
        let first = std::thread::spawn(move || {
            take_from_pool_with(
                STEP,
                false,
                || first_pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |attempt| {
                    first_attempts.fetch_add(1, Ordering::Relaxed);
                    maker_started_tx.send(()).unwrap();
                    fail_maker_rx
                        .recv_timeout(HANGS)
                        .expect("test releases failed maker");
                    first_pool
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .creation
                        // A cooldown that lasts as long as the test, however late a waiter wakes.
                        .failed(attempt, Some(OOM), || Instant::now() + NO_FALLBACK);
                    None
                },
                |_| false,
                || {},
                &first_gate,
                || {},
            )
        });
        maker_started_rx
            .recv_timeout(HANGS)
            .expect("first maker starts");

        let mut waiters = Vec::new();
        for _ in 0..2 {
            let waiter_pool = Arc::clone(&pool);
            let waiter_gate = Arc::clone(&maker_gate);
            let waiter_attempts = Arc::clone(&attempts);
            waiters.push(std::thread::spawn(move || {
                take_from_pool_with(
                    STEP,
                    false,
                    || waiter_pool.lock().unwrap_or_else(|e| e.into_inner()),
                    || crate::ahead::Turn::Again,
                    |_attempt| {
                        waiter_attempts.fetch_add(1, Ordering::Relaxed);
                        Some((99u32, HEAP))
                    },
                    |_| false,
                    || {},
                    &waiter_gate,
                    || {},
                )
            }));
        }
        assert!(maker_gate.wait_until_waiting(2, HANGS));
        fail_maker_tx.send(()).unwrap();

        assert!(first.join().unwrap().is_none());
        for waiter in waiters {
            assert!(waiter.join().unwrap().is_none());
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn non_gated_maker_wait_is_bounded_to_one_fallback() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, mpsc};

        let pool = Arc::new(Mutex::new(Pool::<u32, ()>::new()));
        let maker_gate = Arc::new(MakerGate::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let (first_started_tx, first_started_rx) = mpsc::channel();
        let (release_first_tx, release_first_rx) = mpsc::channel();

        let first_pool = Arc::clone(&pool);
        let first_gate = Arc::clone(&maker_gate);
        let first_attempts = Arc::clone(&attempts);
        let first = std::thread::spawn(move || {
            take_from_pool_with(
                STEP,
                false,
                || first_pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |_attempt| {
                    first_attempts.fetch_add(1, Ordering::Relaxed);
                    first_started_tx.send(()).unwrap();
                    release_first_rx
                        .recv_timeout(HANGS)
                        .expect("test releases primary maker");
                    Some((1u32, HEAP))
                },
                |_| false,
                || {},
                &first_gate,
                || {},
            )
            .map(|taken| (taken.heap, taken.number, taken.at))
        });
        first_started_rx
            .recv_timeout(HANGS)
            .expect("primary maker starts");

        let (fallback_started_tx, fallback_started_rx) = mpsc::channel();
        let (release_fallback_tx, release_fallback_rx) = mpsc::channel();
        let fallback_release = Arc::new(Mutex::new(release_fallback_rx));
        let (results_tx, results_rx) = mpsc::channel();
        let mut waiters = Vec::new();
        let asked = Instant::now();
        for _ in 0..2 {
            let waiter_pool = Arc::clone(&pool);
            let waiter_gate = Arc::clone(&maker_gate);
            let waiter_attempts = Arc::clone(&attempts);
            let fallback_release = Arc::clone(&fallback_release);
            let fallback_started_tx = fallback_started_tx.clone();
            let results_tx = results_tx.clone();
            waiters.push(std::thread::spawn(move || {
                let result = take_from_pool_with(
                    STEP,
                    false,
                    || waiter_pool.lock().unwrap_or_else(|e| e.into_inner()),
                    || crate::ahead::Turn::Again,
                    |_attempt| {
                        waiter_attempts.fetch_add(1, Ordering::Relaxed);
                        fallback_started_tx.send(()).unwrap();
                        fallback_release
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .recv_timeout(HANGS)
                            .expect("test releases fallback maker");
                        Some((2u32, HEAP))
                    },
                    |_| false,
                    || {},
                    &waiter_gate,
                    || {},
                );
                results_tx
                    .send(result.map(|taken| (taken.heap, taken.number, taken.at)))
                    .unwrap();
            }));
        }
        drop(fallback_started_tx);
        drop(results_tx);
        fallback_started_rx
            .recv_timeout(HANGS)
            .expect("one bounded fallback maker starts");
        assert!(asked.elapsed() >= MAKER_WAIT, "the fallback must not start before the wait is over");

        // The third caller waits, and `MAKER_WAIT * 2` later it is past its
        // deadline with both makers busy: it keeps waiting instead of failing,
        // and no third maker starts.
        assert!(maker_gate.wait_until_waiting(1, HANGS));
        assert!(
            results_rx.recv_timeout(MAKER_WAIT * 2).is_err(),
            "the third caller must wait for a maker, not fail"
        );
        assert_eq!(attempts.load(Ordering::Relaxed), 2);

        // The primary maker finishes: the third caller gets its own piece of
        // that heap, after the primary's.
        release_first_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Some((1, 0, 0)));
        assert_eq!(
            results_rx.recv_timeout(HANGS).unwrap(),
            Some((1, 0, STEP))
        );

        release_fallback_tx.send(()).unwrap();
        assert_eq!(
            results_rx.recv_timeout(HANGS).unwrap(),
            Some((2, 1, 0))
        );
        for waiter in waiters {
            waiter.join().unwrap();
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn non_gated_waiter_returns_promptly_when_the_maker_panics() {
        use std::sync::{Arc, mpsc};

        let pool = Arc::new(Mutex::new(Pool::<u32, ()>::new()));
        let maker_gate = Arc::new(MakerGate::with_wait(NO_FALLBACK));
        let (maker_started_tx, maker_started_rx) = mpsc::channel();
        let (panic_tx, panic_rx) = mpsc::channel::<()>();

        let first_pool = Arc::clone(&pool);
        let first_gate = Arc::clone(&maker_gate);
        let first = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                take_from_pool_with(
                    STEP,
                    false,
                    || first_pool.lock().unwrap_or_else(|e| e.into_inner()),
                    || crate::ahead::Turn::Again,
                    |_attempt| -> Option<(u32, u64)> {
                        maker_started_tx.send(()).unwrap();
                        let _ = panic_rx.recv_timeout(HANGS);
                        panic!("the maker panics");
                    },
                    |_| false,
                    || {},
                    &first_gate,
                    || {},
                )
                .is_some()
            }))
        });
        maker_started_rx
            .recv_timeout(HANGS)
            .expect("first maker starts");

        let waiter_pool = Arc::clone(&pool);
        let waiter_gate = Arc::clone(&maker_gate);
        let (result_tx, result_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let result = take_from_pool_with(
                STEP,
                false,
                || waiter_pool.lock().unwrap_or_else(|e| e.into_inner()),
                || crate::ahead::Turn::Again,
                |_attempt| Some((7u32, HEAP)),
                |_| false,
                || {},
                &waiter_gate,
                || {},
            );
            result_tx.send(result.map(|taken| taken.heap)).unwrap();
        });
        assert!(maker_gate.wait_until_waiting(1, HANGS));

        panic_tx.send(()).unwrap();
        assert!(first.join().unwrap().is_err(), "the maker panicked");
        // Woken by the permit's drop during the unwind, it makes the heap as
        // the primary maker. Without that drop it would wait for its deadline,
        // make it as the fallback, and leave the panicked maker's slot taken.
        assert_eq!(
            result_rx.recv_timeout(HANGS).unwrap(),
            Some(7)
        );
        waiter.join().unwrap();
        let state = maker_gate.state.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!((state.active, state.fallback_used), (0, false));
    }

    #[test]
    fn off_lock_creation_drop_and_single_maker_coalescing() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 6;

        #[derive(Clone)]
        struct LockCheckedHeap {
            id: usize,
            pool: Arc<Mutex<Pool<LockCheckedHeap, ()>>>,
            drops_unlocked: Arc<AtomicUsize>,
        }

        impl Drop for LockCheckedHeap {
            fn drop(&mut self) {
                assert_mutex_unlocked(&self.pool, "heap drop");
                self.drops_unlocked.fetch_add(1, Ordering::Relaxed);
            }
        }

        let pool = Arc::new(Mutex::new(Pool::<LockCheckedHeap, ()>::new()));
        let drops_unlocked = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(crate::ahead::Gate::new());
        let maker_gate = Arc::new(MakerGate::new());
        let created = Arc::new(AtomicUsize::new(0));

        // 1. Concurrent exhaustion through the shared production helper
        //    `take_from_pool_with` coalesces deterministically behind one maker
        //    and allocates OFF-LOCK.
        let start = Arc::new(Barrier::new(THREADS));
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let pool = Arc::clone(&pool);
                let drops_unlocked = Arc::clone(&drops_unlocked);
                let gate = Arc::clone(&gate);
                let maker_gate = Arc::clone(&maker_gate);
                let created = Arc::clone(&created);
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    take_from_pool_with(
                        STEP,
                        true,
                        || pool.lock().unwrap(),
                        || gate.turn_with("test-upload-pool", NO_FALLBACK, |_| {}),
                        |_attempt| {
                            // Deterministically wait for every sibling to coalesce on `gate`.
                            assert!(
                                gate.wait_until_waiting(THREADS - 1, HANGS),
                                "all sibling threads must park on coalescing gate"
                            );
                            assert_mutex_unlocked(&pool, "heap creation");
                            let id = created.fetch_add(1, Ordering::Relaxed) + 1;
                            Some((
                                LockCheckedHeap {
                                    id,
                                    pool: Arc::clone(&pool),
                                    drops_unlocked: Arc::clone(&drops_unlocked),
                                },
                                HEAP,
                            ))
                        },
                        |_| false,
                        || {},
                        &maker_gate,
                        || {},
                    )
                    .expect("coalesced take must succeed")
                    .heap
                })
            })
            .collect();
        let handles: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(
            created.load(Ordering::Relaxed),
            1,
            "6 concurrent callers must coalesce into 1 heap allocation"
        );
        assert_eq!(gate.waits(), (THREADS - 1) as u64);
        assert!(handles.iter().all(|h| h.id == 1));
        drop(handles);

        // 2. Ahead install, duplicate discard off-lock drop, and 60 s eviction off-lock drop
        //    with RAII budget reservations stored directly inside each spare.
        let budget = Arc::new(crate::ahead::Budget::new(crate::ahead::MOST_HELD));
        let pool_raii = Arc::new(Mutex::new(Pool::<u32, crate::ahead::Reservation<'_>>::new()));
        let spare1 = Heap {
            heap: 100u32,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: budget.try_reserve(HEAP).expect("reserve 128 MiB"),
            }),
        };
        {
            let mut p = pool_raii.lock().unwrap();
            assert!(p.install_ahead_heap(spare1, 0).is_ok());
        }
        assert_eq!(budget.held(), HEAP);

        // Second concurrent spare must be discarded and dropped OUTSIDE pool lock, refunding budget.
        let spare2 = Heap {
            heap: 101u32,
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: budget.try_reserve(HEAP).expect("reserve second 128 MiB"),
            }),
        };
        assert_eq!(budget.held(), 2 * HEAP);
        let discarded = {
            let mut p = pool_raii.lock().unwrap();
            p.install_ahead_heap(spare2, 0).err().map(|(h, _)| h)
        };
        assert!(discarded.is_some());
        drop(discarded);
        assert_eq!(budget.held(), HEAP);

        // 60 s expiration evicts spare1 and drops it OUTSIDE pool lock, refunding budget.
        let expired = {
            let mut p = pool_raii.lock().unwrap();
            p.take_expired_ahead(
                1_000 + crate::ahead::UNUSED_RECLAIM_MS,
                crate::ahead::UNUSED_RECLAIM_MS,
            )
        };
        assert_eq!(expired.len(), 1);
        drop(expired);
        assert_eq!(budget.held(), 0);

        // Also verify `LockCheckedHeap` drop checks off-lock drop on duplicate discard and eviction.
        let lc_spare1 = Heap {
            heap: LockCheckedHeap {
                id: 200,
                pool: Arc::clone(&pool),
                drops_unlocked: Arc::clone(&drops_unlocked),
            },
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: (),
            }),
        };
        let lc_spare2 = Heap {
            heap: LockCheckedHeap {
                id: 201,
                pool: Arc::clone(&pool),
                drops_unlocked: Arc::clone(&drops_unlocked),
            },
            free: Free::empty_heap(HEAP),
            ahead: Some(AheadTag {
                since_ms: 1_000,
                _reservation: (),
            }),
        };
        let lc_discarded = {
            let mut p = pool.lock().unwrap();
            assert!(p.install_ahead_heap(lc_spare1, 0).is_ok());
            p.install_ahead_heap(lc_spare2, 0).err().map(|(h, _)| h)
        };
        assert!(lc_discarded.is_some());
        drop(lc_discarded);
        let lc_expired = {
            let mut p = pool.lock().unwrap();
            p.take_expired_ahead(
                1_000 + crate::ahead::UNUSED_RECLAIM_MS,
                crate::ahead::UNUSED_RECLAIM_MS,
            )
        };
        assert_eq!(lc_expired.len(), 1);
        drop(lc_expired);
        assert!(drops_unlocked.load(Ordering::Relaxed) >= 2);

        // Drain remaining test heap outside lock so `LockCheckedHeap::drop` sees unlocked mutex.
        let leftover = {
            let mut p = pool.lock().unwrap();
            std::mem::take(&mut p.heaps)
        };
        drop(leftover);
    }

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn spare_budget(
        budget: u64,
        used: u64,
        non_local_budget: u64,
        non_local_used: u64,
        spill_pressure: bool,
    ) -> SpareBudget {
        let local = crate::cardmem::Figures { budget, system: budget, used };
        let card_spare_ceiling = if spill_pressure {
            crate::cardmem::SPARE_LEAST
        } else {
            (local.target().saturating_sub(used) / 2)
                .clamp(crate::cardmem::SPARE_LEAST, crate::cardmem::SPARE_MOST)
        };
        SpareBudget {
            local,
            card_spare_ceiling,
            non_local_budget,
            non_local_used,
        }
    }

    fn empty_pools() -> [Pool<u8>; KINDS] {
        [const { Pool::new() }; KINDS]
    }

    fn live_heap_count<T, R>(pools: &[Pool<T, R>; KINDS]) -> usize {
        pools.iter().map(|p| p.heaps.iter().flatten().count()).sum()
    }

    #[test]
    fn card_spare_hysteresis_retains_before_30s_and_expires_after_30s_under_pressure() {
        let start = Instant::now();
        let cases = [
            ("8 GiB local budget", Some(spare_budget(8 * GIB, 4 * GIB, 16 * GIB, GIB, false))),
            ("24 GiB over target", Some(spare_budget(23400 * MIB, 23000 * MIB, 16 * GIB, 2 * GIB, false))),
        ];
        for (label, tight) in cases {
            let pools = test_pools();
            {
                let mut table = pools.lock().unwrap();
                let card = &mut table[Kind::Card as usize];
                card.heaps.push(Some(Heap { heap: 10u8, free: Free::first_taken(HEAP, STEP), ahead: None }));
                // Sole empty Card heap is retained immediately on put_back (no per-frame churn).
                assert!(card.put_back(0, 0, STEP, || start).is_none(), "{label}: put_back must keep sole spare");
                assert_eq!(card.idle_spare, Some((0, start)));

                // Excess empty Card heap is released immediately without shifting the 1st spare's clock.
                card.heaps.push(Some(Heap { heap: 11u8, free: Free::first_taken(HEAP, STEP), ahead: None }));
                assert_eq!(
                    card.put_back(1, 0, STEP, unexpected_clock).map(|h| h.heap),
                    Some(11),
                    "{label}: excess empty heap must still release immediately"
                );
                assert_eq!(card.idle_spare, Some((0, start)));
            }

            // Before SPARE_IDLE, sweep_idle keeps the spare and never samples cardmem.
            for elapsed in [Duration::ZERO, Duration::from_secs(15), SPARE_IDLE - Duration::from_millis(1)] {
                sweep_idle(
                    &pools,
                    start + elapsed,
                    None,
                    || panic!("{label}: must not sample cardmem before SPARE_IDLE"),
                    |kind, h| panic!("{label}: spare {kind:?}/{} expired early at {elapsed:?}", h.heap),
                );
            }

            // Frame-boundary reuse at t+29s cancels the old deadline and restarts the 30s window.
            let reuse_at = start + Duration::from_secs(29);
            {
                let mut table = pools.lock().unwrap();
                let card = &mut table[Kind::Card as usize];
                assert_eq!(card.request(STEP, unexpected_clock), Some(HeapRequest::Existing(10, 0, 0)));
                assert_eq!(card.idle_spare, None);
                assert!(card.put_back(0, 0, STEP, || reuse_at).is_none());
                assert_eq!(card.idle_spare, Some((0, reuse_at)));
            }
            sweep_idle(
                &pools,
                start + SPARE_IDLE,
                None,
                || panic!("{label}: must not sample cardmem after deadline restart"),
                |_, h| panic!("{label}: restarted spare {} expired on old deadline", h.heap),
            );
            sweep_idle(
                &pools,
                reuse_at + SPARE_IDLE - Duration::from_millis(1),
                None,
                || panic!("{label}: must not sample cardmem 1ms before restarted expiry"),
                |_, h| panic!("{label}: restarted spare {} expired 1ms early", h.heap),
            );

            // Once continuously idle for >= 30s under pressure, the Card spare is evicted.
            let mut retired = Vec::new();
            sweep_idle(
                &pools,
                reuse_at + SPARE_IDLE,
                None,
                || tight,
                |kind, h| retired.push((kind, h.heap)),
            );
            assert_eq!(retired, vec![(Kind::Card, 10)], "{label}: spare must expire at 30s");
            let table = pools.lock().unwrap();
            assert_eq!(live_heap_count(&table), 0);
            assert_eq!(table[Kind::Card as usize].idle_spare, None);
        }
    }

    #[test]
    fn local_spare_pressure_requires_opt_in_and_positive_small_local_shortfall() {
        let enabled = |value: Option<&str>| local_spare_pressure_trim_in(value.map(std::ffi::OsStr::new));
        for value in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("typo")] {
            assert!(!enabled(value), "{value:?}");
        }
        for value in ["1", "on", "TRUE", "yes"] {
            assert!(enabled(Some(value)), "{value:?}");
        }
        let figures = |budget, used| Some(crate::cardmem::Figures { budget, system: 12 << 30, used });
        let small_target = (4 << 30) - (160 << 20);
        for (f, want) in [
            (None, false),
            (figures(0, GIB), false),
            (figures(4 << 30, small_target - 1), false),
            (figures(4 << 30, small_target), false),
            (figures(4 << 30, small_target + 1), true),
            (figures(10 << 30, 10 << 30), false),
            (figures(12 << 30, 12 << 30), false),
        ] {
            assert_eq!(local_spare_over_target(f), want);
        }
    }

    #[test]
    fn early_local_spare_sweep_never_retires_host_backing_or_live_pieces() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        let start = Instant::now();
        for level in [Normal, Tight, Critical] {
            let pools = Mutex::new([const { Pool::<u32, ()>::new() }; KINDS]);
            {
                let mut table = pools.lock().unwrap();
                for kind in ALL_KINDS {
                    let pool = &mut table[kind as usize];
                    let size = match kind {
                        Kind::Brief => 32 << 20,
                        Kind::Geometry => 16 << 20,
                        Kind::Rays => RAYS_HEAP,
                        _ => HEAP,
                    };
                    pool.heaps.push(Some(Heap { heap: kind as u32, free: Free::first_taken(size, STEP), ahead: None }));
                    assert!(pool.put_back(0, 0, STEP, || start).is_none());
                }
                let card = &mut table[Kind::Card as usize];
                card.heaps.push(Some(Heap { heap: 99, free: Free::first_taken(HEAP, STEP), ahead: None }));
            }
            let sweep = |now, local| {
                let mut released = Vec::new();
                second_in(&pools, now, level, local, || panic!("no budget look before 30s"), |kind, heap| {
                    assert!(pools.try_lock().is_ok(), "retire must run outside POOLS");
                    assert!(heap.empty());
                    released.push((kind, heap.free.size));
                });
                released
            };
            let due = start + CRITICAL_SPARE_IDLE;
            assert!(sweep(due - Duration::from_millis(1), true).is_empty());
            if level != Critical {
                assert!(sweep(due, false).is_empty(), "off/calm keeps the 30s clock");
            }
            let released = sweep(due, true);
            if level == Critical {
                assert_eq!(released.len(), KINDS, "existing host-commit critical policy is unchanged");
            } else {
                assert_eq!(
                    released,
                    [(Kind::Card, HEAP), (Kind::Brief, 32 << 20), (Kind::Geometry, 16 << 20), (Kind::Rays, RAYS_HEAP)]
                );
                assert_eq!(released.iter().map(|(_, size)| size).sum::<u64>(), 184 << 20);
            }
            let table = pools.lock().unwrap();
            let card = &table[Kind::Card as usize];
            assert_eq!(card.heaps[1].as_ref().unwrap().heap, 99);
            assert_eq!(card.heaps[1].as_ref().unwrap().free.bytes, HEAP - STEP);
            for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
                assert_eq!(table[kind as usize].heaps[0].is_some(), level != Critical);
            }
        }
    }

    #[test]
    fn early_local_spare_sweep_respects_replacement_and_reuse_clock() {
        use crate::commit_pressure::CommitPressure::Normal;
        let start = Instant::now();
        let pools = Mutex::new([const { Pool::<u32, ()>::new() }; KINDS]);
        {
            let mut table = pools.lock().unwrap();
            let card = &mut table[Kind::Card as usize];
            card.heaps.push(Some(Heap { heap: 1, free: Free::first_taken(PRESSURED_CARD_HEAP, STEP), ahead: None }));
            card.heaps.push(Some(Heap { heap: 2, free: Free::first_taken(HEAP, STEP), ahead: None }));
            assert!(card.put_back_with(0, 0, STEP, || start, || true).is_none());
            let later = start + Duration::from_secs(4);
            let dropped = card.put_back_with(1, 0, STEP, || later, || true).unwrap();
            assert_eq!(dropped.free.size, PRESSURED_CARD_HEAP);
            assert_eq!(card.idle_spare, Some((1, later)));
        }
        let sweep = |now| {
            let mut released = Vec::new();
            second_in(&pools, now, Normal, true, || panic!("no due 30s spare"), |kind, heap| {
                assert!(pools.try_lock().is_ok());
                released.push((kind, heap.heap, heap.free.size));
            });
            released
        };
        assert!(sweep(start + Duration::from_secs(5)).is_empty(), "old spare's clock must not transfer");
        {
            let mut table = pools.lock().unwrap();
            let card = &mut table[Kind::Card as usize];
            assert_eq!(card.cut(STEP).map(|(_, i, at, _, size)| (i, at, size)), Some((1, 0, HEAP)));
            assert!(card.idle_spare.is_none());
        }
        assert!(sweep(start + Duration::from_secs(12)).is_empty(), "live piece cannot retire");
        let return_at = start + Duration::from_secs(12);
        {
            let mut table = pools.lock().unwrap();
            let card = &mut table[Kind::Card as usize];
            assert!(card.put_back_with(1, 0, STEP, || return_at, || true).is_none());
        }
        assert!(sweep(return_at + CRITICAL_SPARE_IDLE - Duration::from_millis(1)).is_empty());
        assert_eq!(sweep(return_at + CRITICAL_SPARE_IDLE), [(Kind::Card, 2, HEAP)]);
    }

    #[test]
    fn smaller_return_does_not_restart_the_larger_spares_idle_clock() {
        use crate::commit_pressure::CommitPressure::Normal;
        let start = Instant::now();
        let pools = Mutex::new([const { Pool::<u32, ()>::new() }; KINDS]);
        {
            let mut table = pools.lock().unwrap();
            let card = &mut table[Kind::Card as usize];
            card.heaps.push(Some(Heap { heap: 1, free: Free::first_taken(HEAP, STEP), ahead: None }));
            card.heaps.push(Some(Heap { heap: 2, free: Free::first_taken(PRESSURED_CARD_HEAP, STEP), ahead: None }));
            assert!(card.put_back_with(0, 0, STEP, || start, || true).is_none());
            let later = start + Duration::from_secs(4);
            let dropped = card.put_back_with(1, 0, STEP, || later, || true).expect("excess smaller spare");
            assert_eq!(dropped.free.size, PRESSURED_CARD_HEAP);
            assert_eq!(card.idle_spare, Some((0, start)));
        }
        let sweep = |now| {
            let mut released = Vec::new();
            second_in(&pools, now, Normal, true, || panic!("no due 30s spare"), |kind, heap| {
                assert!(pools.try_lock().is_ok());
                released.push((kind, heap.heap, heap.free.size));
            });
            released
        };
        assert!(sweep(start + CRITICAL_SPARE_IDLE - Duration::from_millis(1)).is_empty());
        assert_eq!(sweep(start + CRITICAL_SPARE_IDLE), [(Kind::Card, 1, HEAP)]);
        assert!(sweep(start + CRITICAL_SPARE_IDLE + Duration::from_secs(4)).is_empty());
    }

    #[test]
    fn commit_pressure_expires_only_continuously_idle_spares() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        assert!(should_retain_spare(Kind::Card, None));
        let start = Instant::now();
        for (pressure, seconds) in [(Tight, 30), (Critical, 5)] {
            let due = start + Duration::from_secs(seconds);
            let pools = test_pools();
            let mut table = pools.lock().unwrap();
            for kind in [Kind::Card, Kind::Upload] {
                let pool = &mut table[kind as usize];
                pool.heaps.push(Some(Heap { heap: 1, free: Free::first_taken(HEAP, STEP), ahead: None }));
                if kind == Kind::Card {
                    assert!(pool.put_back(0, 0, STEP, || start).is_none());
                }
            }
            drop(table);
            let sweep = |at, level| {
                let mut released = Vec::new();
                second_in(&pools, at, level, false, || None, |kind, _| released.push(kind));
                released
            };
            assert!(sweep(due - Duration::from_millis(1), pressure).is_empty());
            assert!(sweep(due, Normal).is_empty());
            assert_eq!(sweep(due, pressure), vec![Kind::Card]);
            assert!(pools.lock().unwrap()[Kind::Upload as usize].heaps[0].is_some());
        }
    }

    #[test]
    fn card_spare_stays_retained_past_30s_with_generous_headroom() {
        let start = Instant::now();
        let ample_cases = [
            Some(spare_budget(15200 * MIB, 10000 * MIB, 16 * GIB, 2 * GIB, false)),
            Some(spare_budget(23400 * MIB, 12000 * MIB, 32 * GIB, 4 * GIB, false)),
            None,
        ];
        for budget in ample_cases {
            let pools = test_pools();
            {
                let mut table = pools.lock().unwrap();
                for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
                    let pool = &mut table[kind as usize];
                    pool.heaps.push(Some(Heap { heap: idx as u8, free: Free::first_taken(HEAP, STEP), ahead: None }));
                    assert!(pool.put_back(0, 0, STEP, || start).is_none());
                }
            }
            let mut retired = Vec::new();
            sweep_idle(&pools, start + SPARE_IDLE, None, || budget, |kind, h| retired.push((kind, h.heap)));
            assert_eq!(retired, vec![(Kind::Brief, 4), (Kind::Geometry, 5), (Kind::Rays, 6)]);
            retired.clear();
            sweep_idle(
                &pools,
                start + Duration::from_secs(300),
                None,
                || budget,
                |kind, h| retired.push((kind, h.heap)),
            );
            assert!(retired.is_empty(), "Card and host-visible spares stay retained past 30s");
            let table = pools.lock().unwrap();
            assert_eq!(live_heap_count(&table), 4);
            assert!(table[Kind::Card as usize].heaps[0].is_some());
        }
    }

    #[test]
    fn sweep_idle_samples_budget_and_drops_card_heap_outside_pool_lock() {
        use std::sync::{Arc, Weak};
        struct Probe(Weak<Mutex<[Pool<Probe>; KINDS]>>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let Some(pools) = self.0.upgrade() else { return };
                assert!(pools.try_lock().is_ok(), "Card heap dropped under the pool lock");
            }
        }

        let pools = Arc::new(test_pools());
        let start = Instant::now();
        {
            let mut table = pools.lock().unwrap();
            let card = &mut table[Kind::Card as usize];
            card.heaps.push(Some(Heap { heap: Probe(Arc::downgrade(&pools)), free: Free::first_taken(HEAP, STEP), ahead: None }));
            assert!(card.put_back(0, 0, STEP, || start).is_none());
        }
        let tight = Some(spare_budget(8 * GIB, 4 * GIB, 16 * GIB, GIB, false));
        let mut sampled_outside_lock = false;
        let mut retired = false;
        sweep_idle(
            &pools,
            start + SPARE_IDLE,
            None,
            || {
                assert!(pools.try_lock().is_ok(), "cardmem sampled under the pool lock");
                sampled_outside_lock = true;
                tight
            },
            |kind, heap| {
                assert_eq!(kind, Kind::Card);
                drop(heap);
                retired = true;
            },
        );
        assert!(sampled_outside_lock);
        assert!(retired);
    }

    #[test]
    fn tight_local_budget_releases_device_local_spares_but_keeps_host_visible_spares() {
        // Small local budgets expire Card/Brief spares after SPARE_IDLE; ample
        // non-local headroom keeps Upload/ReadBack/Shared spares even on an 8 GiB GPU.
        let start = Instant::now();
        for (budget, used) in [
            (5226 * MIB, 3000 * MIB),
            (7100 * MIB, 4500 * MIB),
            (8 * GIB, 4 * GIB),
        ] {
            let b = Some(spare_budget(budget, used, 16 * GIB, GIB, false));
            let mut pools = empty_pools();
            for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
                pools[kind as usize].heaps.push(Some(Heap {
                    heap: idx as u8,
                    free: Free::first_taken(HEAP, STEP),
                    ahead: None,
                }));
                assert!(
                    pools[kind as usize].put_back(0, 0, STEP, || start).is_none(),
                    "put_back must retain sole empty {:?} spare immediately",
                    kind
                );
            }
            assert!(
                trim_pools(&mut pools, b, None, start + SPARE_IDLE - Duration::from_millis(1)).is_empty(),
                "spares must survive until SPARE_IDLE elapses"
            );
            let released: Vec<_> = trim_pools(&mut pools, b, None, start + SPARE_IDLE)
                .into_iter()
                .map(|(k, h)| (k, h.heap))
                .collect();
            assert_eq!(
                released,
                vec![(Kind::Card, 0), (Kind::Brief, 4), (Kind::Geometry, 5), (Kind::Rays, 6)],
                "tight local budget {} MiB must expire device-local spares after 30s while keeping host-visible spares",
                budget >> 20
            );
            assert_eq!(live_heap_count(&pools), 3, "host-visible spares remain with ample non-local headroom");
        }
    }

    #[test]
    fn low_headroom_and_spill_pressure_release_empty_spares_including_previously_parked() {
        let start = Instant::now();
        let ample_16g = Some(spare_budget(15200 * MIB, 10000 * MIB, 16 * GIB, 2 * GIB, false));
        let mut pools = empty_pools();
        // Start with ample headroom: put_back retains every sole empty spare.
        for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
            pools[kind as usize].heaps.push(Some(Heap {
                heap: idx as u8,
                free: Free::first_taken(HEAP, STEP),
                ahead: None,
            }));
            assert!(pools[kind as usize].put_back(0, 0, STEP, || start).is_none());
        }
        assert_eq!(live_heap_count(&pools), KINDS);

        // At 35s under ample headroom, Brief and Geometry expire; Card + host-visible spares stay live.
        let ample_trimmed: Vec<_> = trim_pools(&mut pools, ample_16g, None, start + Duration::from_secs(35))
            .into_iter()
            .map(|(k, h)| (k, h.heap))
            .collect();
        assert_eq!(ample_trimmed, vec![(Kind::Brief, 4), (Kind::Geometry, 5), (Kind::Rays, 6)]);
        assert_eq!(live_heap_count(&pools), 4);

        // Headroom drops below 1 GiB on 16 GB card (target 14725 MiB, used 14000 MiB => 725 MiB room):
        // the previously parked Card spare (already idle >= 30s) is now evicted immediately.
        let tight_16g = Some(spare_budget(15200 * MIB, 14000 * MIB, 16 * GIB, 2 * GIB, false));
        let trimmed: Vec<_> = trim_pools(&mut pools, tight_16g, None, start + Duration::from_secs(40))
            .into_iter()
            .map(|(kind, heap)| (kind, heap.heap))
            .collect();
        assert_eq!(trimmed, vec![(Kind::Card, 0)]);
        assert_eq!(live_heap_count(&pools), 3);

        // Spill pressure on a 16 GB card (75% local used + tight shared segment)
        // must also disallow retaining any kind past SPARE_IDLE.
        let spill_16g = Some(spare_budget(16 * GIB, 12 * GIB, 8 * GIB, 7800 * MIB, true));
        for kind in ALL_KINDS {
            assert!(!should_retain_spare(kind, spill_16g), "spill pressure must drop {:?} spare", kind);
        }

        // Over target on a 24 GB card retains a freshly emptied Card heap before 30s, then expires it at 30s.
        let over_24g = Some(spare_budget(23400 * MIB, 23000 * MIB, 16 * GIB, 2 * GIB, false));
        let parked_at = start + Duration::from_secs(40);
        pools[Kind::Card as usize].heaps[0] = Some(Heap {
            heap: 42,
            free: Free::first_taken(HEAP, STEP),
            ahead: None,
        });
        assert!(pools[Kind::Card as usize].put_back(0, 0, STEP, || parked_at).is_none());
        assert!(trim_pools(&mut pools, over_24g, None, parked_at + SPARE_IDLE - Duration::from_millis(1)).is_empty());
        let evicted: Vec<_> = trim_pools(&mut pools, over_24g, None, parked_at + SPARE_IDLE)
            .into_iter()
            .map(|(k, h)| (k, h.heap))
            .collect();
        assert_eq!(evicted, vec![(Kind::Card, 42)]);
        assert_eq!(live_heap_count(&pools), 3);
    }

    #[test]
    fn non_local_pressure_releases_host_visible_spares_while_keeping_device_local_spares() {
        // Ample local VRAM (8 GiB used of 16 GiB) without spill pressure, but
        // DXGI non-local segment has only 256 MiB remaining.
        let non_local_tight = Some(spare_budget(16 * GIB, 8 * GIB, 8 * GIB, 8 * GIB - 256 * MIB, false));
        assert!(should_retain_spare(Kind::Card, non_local_tight));
        for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::Brief] {
            assert!(
                !should_retain_spare(kind, non_local_tight),
                "tight non-local segment must disallow indefinite {:?} spare",
                kind
            );
        }

        let start = Instant::now();
        let mut pools = empty_pools();
        for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
            pools[kind as usize].heaps.push(Some(Heap {
                heap: idx as u8,
                free: Free::first_taken(HEAP, STEP),
                ahead: None,
            }));
            assert!(pools[kind as usize].put_back(0, 0, STEP, || start).is_none());
        }
        assert!(trim_pools(&mut pools, non_local_tight, None, start + SPARE_IDLE - Duration::from_millis(1)).is_empty());
        let trimmed: Vec<_> = trim_pools(&mut pools, non_local_tight, None, start + SPARE_IDLE)
            .into_iter()
            .map(|(k, h)| (k, h.heap))
            .collect();
        assert_eq!(
            trimmed,
            vec![(Kind::Upload, 1), (Kind::ReadBack, 2), (Kind::Shared, 3), (Kind::Brief, 4), (Kind::Geometry, 5), (Kind::Rays, 6)]
        );
        assert_eq!(live_heap_count(&pools), 1);
        assert!(pools[Kind::Card as usize].heaps[0].is_some());
    }

    #[test]
    fn ample_headroom_retains_one_spare_per_kind_and_releases_second_empty_heap() {
        // 16 GB and 24 GB GPUs with ample headroom, plus no-figures fallback.
        let start = Instant::now();
        let cases = [
            Some(spare_budget(15200 * MIB, 10000 * MIB, 16 * GIB, 2 * GIB, false)),
            Some(spare_budget(23400 * MIB, 12000 * MIB, 32 * GIB, 4 * GIB, false)),
            None,
        ];
        for budget in cases {
            let mut pools = empty_pools();
            for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
                let first_id = (idx * 2) as u8;
                let second_id = first_id + 1;
                pools[kind as usize].heaps.push(Some(Heap {
                    heap: first_id,
                    free: Free::first_taken(HEAP, STEP),
                    ahead: None,
                }));
                pools[kind as usize].heaps.push(Some(Heap {
                    heap: second_id,
                    free: Free::first_taken(HEAP, STEP),
                    ahead: None,
                }));
                // First heap empties: retained as the sole spare for this kind.
                assert!(
                    pools[kind as usize].put_back(0, 0, STEP, || start).is_none(),
                    "first empty {:?} heap should stay as spare",
                    kind
                );
                // Second heap empties: released immediately so at most 1 spare is kept.
                assert_eq!(
                    pools[kind as usize].put_back(1, 0, STEP, unexpected_clock).map(|h| h.heap),
                    Some(second_id),
                    "second empty {:?} heap must be released",
                    kind
                );
                assert!(pools[kind as usize].heaps[0].is_some());
                assert!(pools[kind as usize].heaps[1].is_none());
            }
            assert_eq!(live_heap_count(&pools), KINDS);
            let expired: Vec<_> = trim_pools(&mut pools, budget, None, start + SPARE_IDLE)
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            assert_eq!(expired, vec![Kind::Brief, Kind::Geometry, Kind::Rays]);
            assert_eq!(live_heap_count(&pools), 4);
        }
    }

    #[test]
    fn non_empty_heaps_with_live_pieces_are_never_released_under_pressure() {
        let start = Instant::now();
        let tight = Some(spare_budget(7100 * MIB, 7000 * MIB, 4 * GIB, 4 * GIB, true));
        let mut pools = empty_pools();
        for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
            let mut free = Free::first_taken(HEAP, STEP);
            let (at2, n2) = free.fit(2 * STEP).expect("room for second piece");
            free.take(at2, n2, 2 * STEP);
            pools[kind as usize].heaps.push(Some(Heap {
                heap: idx as u8,
                free,
                ahead: None,
            }));
            // Free only the first piece: second piece (2 * STEP) is still live.
            assert!(
                pools[kind as usize].put_back(0, 0, STEP, unexpected_clock).is_none(),
                "non-empty {:?} heap must not be released while a piece is live",
                kind
            );
            assert!(pools[kind as usize].heaps[0].is_some());
        }
        // Explicit trim under maximum pressure must also leave every non-empty heap intact.
        assert!(trim_pools(&mut pools, tight, None, start + Duration::from_secs(60)).is_empty());
        assert_eq!(live_heap_count(&pools), KINDS);

        // Once the final live piece is returned, each heap parks and expires after SPARE_IDLE.
        for kind in ALL_KINDS {
            assert!(pools[kind as usize].put_back(0, STEP, 2 * STEP, || start).is_none());
        }
        assert!(trim_pools(&mut pools, tight, None, start + SPARE_IDLE - Duration::from_millis(1)).is_empty());
        let expired: Vec<_> = trim_pools(&mut pools, tight, None, start + SPARE_IDLE)
            .into_iter()
            .map(|(k, h)| (k, h.heap))
            .collect();
        assert_eq!(
            expired,
            vec![
                (Kind::Card, 0),
                (Kind::Upload, 1),
                (Kind::ReadBack, 2),
                (Kind::Shared, 3),
                (Kind::Brief, 4),
                (Kind::Geometry, 5),
                (Kind::Rays, 6),
            ]
        );
        assert_eq!(live_heap_count(&pools), 0);
    }

    #[test]
    fn pre_grow_trim_skips_growing_kind_and_reclaims_other_idle_spares() {
        let start = Instant::now();
        let tight = Some(spare_budget(8 * GIB, 6 * GIB, 8 * GIB, 2 * GIB, false));
        let mut pools = empty_pools();
        for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
            pools[kind as usize].heaps.push(Some(Heap {
                heap: idx as u8,
                free: Free::first_taken(HEAP, STEP),
                ahead: None,
            }));
            assert!(pools[kind as usize].put_back(0, 0, STEP, || start).is_none());
        }
        // Growing `Kind::Card` respects hysteresis before SPARE_IDLE, then trims empty
        // device-local spares from other kinds (`Brief`) without discarding `Kind::Card`
        // or host-visible spares that still have ample non-local headroom.
        assert!(
            trim_pools(&mut pools, tight, Some(Kind::Card), start + SPARE_IDLE - Duration::from_millis(1)).is_empty()
        );
        let trimmed: Vec<_> = trim_pools(&mut pools, tight, Some(Kind::Card), start + SPARE_IDLE)
            .into_iter()
            .map(|(k, h)| (k, h.heap))
            .collect();
        assert_eq!(trimmed, vec![(Kind::Brief, 4), (Kind::Geometry, 5), (Kind::Rays, 6)]);
        assert!(pools[Kind::Card as usize].heaps[0].is_some());
        assert_eq!(live_heap_count(&pools), 4);
    }

    #[test]
    fn reallocated_sole_empty_heap_is_not_released_by_trim_under_pressure() {
        // Simulates the window between checking `due_idle_kinds`
        // (releasing `POOLS` to sample `cardmem`) and re-acquiring `POOLS` to
        // trim: if another thread takes a piece from that heap meanwhile,
        // `trim_pools` must keep it intact (and even if returned before trim,
        // its 30s idle clock has restarted).
        let start = Instant::now();
        let tight = Some(spare_budget(8 * GIB, 7 * GIB, 8 * GIB, 7 * GIB, true));
        let mut pools = empty_pools();
        pools[Kind::Card as usize].heaps.push(Some(Heap {
            heap: 99,
            free: Free::first_taken(HEAP, STEP),
            ahead: None,
        }));
        assert!(pools[Kind::Card as usize].put_back(0, 0, STEP, || start).is_none());
        // Another thread allocates a piece from the empty heap before trim runs.
        assert_eq!(
            pools[Kind::Card as usize].request(STEP, unexpected_clock),
            Some(HeapRequest::Existing(99, 0, 0))
        );
        assert!(trim_pools(&mut pools, tight, None, start + SPARE_IDLE).is_empty());
        assert!(pools[Kind::Card as usize].heaps[0].is_some());

        // If that piece is returned at `start + 25s`, the 30s timer restarts.
        let returned_at = start + Duration::from_secs(25);
        assert!(pools[Kind::Card as usize].put_back(0, 0, STEP, || returned_at).is_none());
        assert!(trim_pools(&mut pools, tight, None, start + SPARE_IDLE).is_empty());
        let trimmed = trim_pools(&mut pools, tight, None, returned_at + SPARE_IDLE);
        assert!(matches!(trimmed.as_slice(), [(Kind::Card, Heap { heap: 99, .. })]));
    }

    #[test]
    fn pressure_cancels_the_brief_deadline_before_slot_reuse() {
        let start = Instant::now();
        let due = start + SPARE_IDLE;
        let tight = Some(spare_budget(8 * GIB, 4 * GIB, 0, 0, false));
        for kind in [Kind::Brief, Kind::Card] {
            let pools = test_pools();
            {
                let mut table = pools.lock().unwrap();
                let pool = &mut table[kind as usize];
                pool.heaps.push(Some(Heap { heap: 7u8, free: Free::first_taken(HEAP, STEP), ahead: None }));
                assert!(pool.put_back(0, 0, STEP, || start).is_none());
                assert_eq!(pool.idle_spare, Some((0, start)));
                let trimmed = trim_pools(&mut table, tight, None, due);
                assert_eq!(
                    trimmed.iter().map(|(k, h)| (*k, h.heap)).collect::<Vec<_>>(),
                    vec![(kind, 7)]
                );
                assert_eq!(table[kind as usize].idle_spare, None);
                table[kind as usize].heaps[0] = Some(Heap { heap: 8, free: Free::first_taken(HEAP, STEP), ahead: None });
            }
            sweep_idle(&pools, due, None, || tight, |_, _| panic!("new {kind:?} heap still in use"));
            assert!(pools.lock().unwrap()[kind as usize].put_back(0, 0, STEP, || due).is_none());
            sweep_idle(&pools, due, None, || tight, |_, _| panic!("new {kind:?} spare inherited the old deadline"));
            let mut retired = None;
            sweep_idle(&pools, due + SPARE_IDLE, None, || tight, |k, h| {
                assert_eq!(k, kind);
                retired = Some(h.heap);
            });
            assert_eq!(retired, Some(8));
        }
    }

    #[test]
    fn budget_and_headroom_boundaries_gate_spare_retention_precisely() {
        // `Brief` always expires after `SPARE_IDLE` regardless of budget.
        assert!(!should_retain_spare(Kind::Brief, None));
        assert!(!should_retain_spare(
            Kind::Brief,
            Some(spare_budget(24 * GIB, 4 * GIB, 32 * GIB, 4 * GIB, false))
        ));

        // Budget boundary at 10 GiB (`SPARE_BUDGET_MIN`).
        let just_below = Some(spare_budget(SPARE_BUDGET_MIN - 1, 0, 0, 0, false));
        let at_min = Some(spare_budget(SPARE_BUDGET_MIN, 0, 0, 0, false));
        assert!(!should_retain_spare(Kind::Card, just_below));
        assert!(should_retain_spare(Kind::Card, at_min));
        for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert!(should_retain_spare(kind, just_below));
            assert!(should_retain_spare(kind, at_min));
        }

        // Half of the room under target must cover the regular spares.
        let spares = regular_spare_bytes(small_pc_heaps());
        let budget = 16 * GIB;
        let target = crate::cardmem::Figures { budget, system: budget, used: 0 }.target();
        let with_room = |room| Some(spare_budget(budget, target - room, 0, 0, false));
        assert!(should_retain_spare(Kind::Card, with_room(2 * spares)));
        assert!(!should_retain_spare(Kind::Card, with_room(2 * spares - 1)));
        for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert!(should_retain_spare(kind, with_room(GIB - 1)));
        }
    }

    #[test]
    fn geometry_heap_sizes_leave_every_regular_kind_unchanged() {
        assert_eq!(geometry_bytes(0), 32 << 20);
        for amount in [4 * GIB, 8 * GIB, SMALL_CARD - 1] {
            assert_eq!(geometry_bytes(amount), 16 << 20);
        }
        for amount in [SMALL_CARD, 16 * GIB] {
            assert_eq!(geometry_bytes(amount), 32 << 20);
        }
        for kind in [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::Brief] {
            assert_eq!(heap_size_of(kind), pc_heap_for(kind, small_pc_heaps()));
        }
        assert_eq!(regular_spare_bytes(false), 4 * HEAP);
    }

    #[test]
    fn only_exact_card_geometry_chunks_use_the_experiment_and_fallback_owns_the_cut() {
        use crate::hostmem::Pool::{Geometry, RayTracing, Streamed};
        // The default step, and smaller ones (`LARP_GEOMETRY_STEP_KB`).
        for (enabled, chunk) in [false, true].into_iter().flat_map(|on| [crate::pieces::CHUNK, 1 << 20, 256 << 10].map(|c| (on, c))) {
            for kind in [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::Brief] {
                for pool in [Geometry, RayTracing, Streamed] {
                    for len in [chunk - STEP, chunk, chunk + STEP] {
                        let eligible = kind == Kind::Card && pool == Geometry && len == chunk;
                        for geom_ok in [false, true] {
                            for regular_ok in [false, true] {
                                let mut calls = Vec::new();
                                let r = take_tiles_with(kind, pool, len, chunk, || {
                                    assert!(eligible);
                                    enabled
                                }, |k| {
                                    calls.push(k);
                                    if k == Kind::Geometry { geom_ok } else { regular_ok }.then_some(7)
                                });
                                if eligible && enabled && geom_ok {
                                    assert_eq!(r, Some((Kind::Geometry, 7)));
                                    assert_eq!(calls, [Kind::Geometry]);
                                } else {
                                    assert_eq!(r, regular_ok.then_some((kind, 7)));
                                    if eligible && enabled {
                                        assert_eq!(calls, [Kind::Geometry, kind]);
                                    } else {
                                        assert_eq!(calls, [kind]);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn geometry_and_regular_cuts_cannot_pin_or_release_one_anothers_heap() {
        let mut table = empty_pools();
        let geometry = Kind::Geometry as usize;
        let card = Kind::Card as usize;
        let chunk = crate::pieces::CHUNK;
        for (capacity, index) in [(SMALL_GEOMETRY_HEAP, geometry), (HEAP, card)] {
            table[index].heaps.push(Some(Heap { heap: index as u8, free: Free::first_taken(capacity, chunk), ahead: None }));
        }
        let start = Instant::now();
        // One chunk remains live on Card. It cannot keep the empty geometry heap alive.
        assert!(table[geometry].put_back(0, 0, chunk, || start).is_none());
        let retired = trim_pools(&mut table, None, None, start + SPARE_IDLE);
        assert_eq!(retired.len(), 1);
        assert_eq!((retired[0].0, retired[0].1.free.size), (Kind::Geometry, SMALL_GEOMETRY_HEAP));
        assert!(table[geometry].heaps[0].is_none());
        assert_eq!(table[card].heaps[0].as_ref().unwrap().free.bytes, HEAP - chunk);
    }

    #[test]
    fn geometry_isolation_exposes_both_pinned_bytes_and_extra_creates() {
        use crate::hostmem::Pool::{Geometry, Streamed};
        let chunk = crate::pieces::CHUNK;
        // Exact production pool/cut/return paths, but integer heap handles.
        // Each mixed round pins one streamed chunk next to 31 temporary ones.
        let run = |geo_size: Option<u64>, temporaries: usize, rounds: usize| {
            let pools: [Mutex<Pool<u32, ()>>; KINDS] =
                std::array::from_fn(|_| Mutex::new(Pool::new()));
            let gates: [MakerGate; KINDS] = std::array::from_fn(|_| MakerGate::new());
            let mut releases = Vec::new();
            let makes = std::cell::Cell::new(0u32);
            for _ in 0..rounds {
                for n in 0..=temporaries {
                    let label = if n == 0 { Geometry } else { Streamed };
                    let (kind, taken) = take_tiles_with(Kind::Card, label, chunk, chunk, || geo_size.is_some(), |k| {
                        let size = if k == Kind::Geometry { geo_size.unwrap() } else { HEAP };
                        take_from_pool_with(
                            chunk, false,
                            || pools[k as usize].lock().unwrap(), || crate::ahead::Turn::Again,
                            |_| { let id = makes.get() + 1; makes.set(id); Some((id, size)) },
                            |_| false, || {}, &gates[k as usize], || {},
                        )
                    }).unwrap();
                    if n > 0 { releases.push((kind, taken.number, taken.at)); }
                }
            }
            let bytes = || pools.iter().map(|p| {
                p.lock().unwrap().heaps.iter().flatten().map(|h| h.free.size).sum::<u64>()
            }).sum::<u64>();
            let peak = bytes();
            for (k, id, at) in releases {
                drop(pools[k as usize].lock().unwrap().put_back(id, at, chunk, Instant::now));
            }
            (makes.get(), peak >> 20, bytes() >> 20)
        };
        // Isolating pinned pieces frees seven temporary heaps, at the cost of
        // two extra initial growth calls and a higher peak; one empty spare remains.
        assert_eq!(run(None, 31, 8), (8, 1024, 1024));
        assert_eq!(run(Some(16 << 20), 31, 8), (10, 1056, 160));
        assert_eq!(run(Some(32 << 20), 31, 8), (9, 1056, 160));
        // Dense geometry has no slack win and more heap creations.
        assert_eq!(run(None, 0, 32), (1, 128, 128));
        assert_eq!(run(Some(16 << 20), 0, 32), (8, 128, 128));
        assert_eq!(run(Some(32 << 20), 0, 32), (4, 128, 128));
    }

    #[test]
    fn both_maker_paths_track_the_selected_capacity_until_the_last_cut_returns() {
        for (capacity, gated) in [(SMALL_GEOMETRY_HEAP, false), (GEOMETRY_HEAP, false), (HEAP, true)] {
            let pool = Mutex::new(Pool::<u32, ()>::new());
            let gate = MakerGate::new();
            let cut = |make: bool| {
                take_from_pool_with(
                    STEP,
                    gated,
                    || pool.lock().unwrap(),
                    || crate::ahead::Turn::Make(None),
                    |_| { assert!(make, "existing capacity must serve the second cut"); Some((17, capacity)) },
                    |_| false,
                    || {},
                    &gate,
                    || {},
                ).unwrap()
            };
            let first = cut(true);
            let second = cut(false);
            assert_eq!((first.number, first.at, second.number, second.at), (0, 0, 0, STEP));
            let mut p = pool.lock().unwrap();
            let h = p.heaps[0].as_mut().unwrap();
            assert_eq!((h.free.size, h.free.bytes), (capacity, capacity - 2 * STEP));
            h.free.give_back(first.at, STEP);
            assert!(!h.empty());
            h.free.give_back(second.at, STEP);
            assert!(h.empty());
        }
    }

    /// The room asked for is what the spares take: 512 MiB with heaps of one
    /// size, 320 MiB with small ones for read-back and shared memory.
    #[test]
    fn the_room_asked_for_spares_follows_the_size_of_the_heaps() {
        for (small, spares) in [(false, 512 * MIB), (true, 320 * MIB)] {
            assert_eq!(regular_spare_bytes(small), spares);
            // Half of the card's room under its target. (With the least budget
            // that keeps spares: a larger one holds back more than the small
            // heaps ask for, `cardmem::Figures::reserve`.)
            let budget = SPARE_BUDGET_MIN;
            let target = crate::cardmem::Figures { budget, system: budget, used: 0 }.target();
            let card = |room| Some(spare_budget(budget, target - room, 0, 0, false));
            assert!(should_retain_spare_with(Kind::Card, card(2 * spares), spares), "small heaps {small}");
            assert!(!should_retain_spare_with(Kind::Card, card(2 * spares - 1), spares), "small heaps {small}");
            // The PC's memory, in a budget whose own margin is under both.
            let pc = |room| Some(spare_budget(budget, 0, 2 * GIB, 2 * GIB - room, false));
            for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
                assert!(should_retain_spare_with(kind, pc(spares), spares), "{kind:?}, small heaps {small}");
                assert!(!should_retain_spare_with(kind, pc(spares - 1), spares), "{kind:?}, small heaps {small}");
            }
        }
    }
}
