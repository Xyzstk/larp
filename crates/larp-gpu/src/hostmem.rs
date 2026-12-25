//! The memory the layer takes on the host device, by pool: what each pool
//! holds now, in every build, for a log line ([`second`]) and the
//! performance panel (`crate::overlay::perf`).
//!
//! A pool is a purpose, as one tuning memory names it ([`Pool`]); the
//! maker of a resource names the pool, as a parameter of the function that
//! makes it (`Host::uav_buffer` and its kin, `crate::heaps::buffer`). Each
//! count says where the memory lies ([`Place`], from the heap's
//! properties): the card's own memory (heap types DEFAULT and GPU_UPLOAD,
//! a custom heap in pool L1) or the PC's (UPLOAD, READBACK, the custom
//! write-back heap of `Host::shared_buffer`).
//!
//! What is counted, and its bytes:
//! - A committed resource ([`committed`]): a buffer's width on 64 KiB (the
//!   step D3D12 places a buffer on), a texture's `GetResourceAllocationInfo`
//!   size.
//! - A heap used whole by one maker ([`heap`]): its size. A resource placed
//!   in it takes nothing more (`Host::uav_buffer_from`).
//! - A piece of a heap of `crate::heaps`' ([`piece`]): the piece's length,
//!   in the maker's pool; the heaps themselves ([`heap_of_pieces`]) are
//!   counted apart, and what pieces do not take of them is their free
//!   space.
//! - The textures the title places (`crate::texheap`): D3D12 Memory
//!   Allocator's own counts of its heaps and of the pieces taken, read when
//!   the account is read; the pieces are [`Pool::Streamed`], the rest of
//!   those heaps is free space.
//!
//! What is done with the account, the card's budget and what each pool
//! gives up for it, is `crate::cardmem`; its figures end the line.
//!
//! So the pools on the card and the free space of the layer's heaps there
//! are the card's memory the layer took. The system's count of the card's
//! memory in use (`Host::video_memory_groups`) less that is memory nothing
//! here names: the runtime's and the driver's own, DLSS's, the swap chain,
//! pipelines, descriptor and query heaps (not counted: small, and their
//! memory is the host's to lay out).
//!
//! A count ends when the host destroys the object: a private-data object of
//! the resource's or the heap's ([`Tag`]), which the host releases then, as
//! `crate::host`'s `Gone` and `crate::heaps`' pieces are; no release path
//! has to know of the account. A piece of `crate::heaps` is taken out by
//! that module's own private data, so a piece costs two atomic adds and
//! nothing else. The counts are atomics, read without a lock of the
//! layer's by the panel four times a second ([`now`]).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The textures the title places in its memory and streams: pieces of
    /// D3D12 Memory Allocator's heaps (`crate::texheap`), the kept mip
    /// textures among them (`crate::mips`).
    Streamed = 0,
    /// The title's texture objects (its render targets and the other
    /// textures it makes as objects, `crate::resource` `host_texture`),
    /// their depth twins and the buffers copies between twins and aliased
    /// textures go through.
    Textures,
    /// Host copies of title memory (`crate::shadow`): buffers on the card,
    /// windows mapped on the card or in the PC's memory, buffer objects'
    /// copies, the hashes of copies' pieces on the card.
    Copies,
    /// The title's graphics heap fed on the card (`crate::heapfeed`,
    /// `Host::uav_buffer_in_heap`).
    FedHeap,
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry,
    /// Ray tracing (`crate::rt`): structures, scratch, the positions' pool,
    /// decoded inputs, instance arrays, counts.
    RayTracing,
    /// What binding takes: the lists' scratch chunks and constants on the
    /// card, indirect work's budget and arguments, the shift table
    /// (`crate::descriptor::host`), the walks' directory and tables
    /// (`crate::memory`), buffers a list's copy goes through.
    Bind,
    /// Frame generation's own textures (`crate::dlssfg`).
    FrameGen,
    /// The sharpening pass's copy of the upscaled picture (`crate::sharpen`).
    Sharpen,
    /// The stabiliser's copy of the upscaled picture and its histories
    /// (`crate::stabilise`).
    Stabilise,
    /// Ray reconstruction's guides and committed reflection/water snapshots.
    RayReconstruction,
    /// Upload and staging memory the CPU fills for the card to read.
    Upload,
    /// Memory the card writes for the CPU to read: read-back buffers,
    /// textures' read-back buffers (`crate::copyback`), what shaders wrote
    /// to copies fetched back, occlusion query results.
    ReadBack,
    /// Diagnostics and timing: time stamps, the pass recorder, captures.
    Diagnostics,
    /// The heaps the title's alias pool's host copies share
    /// (`crate::poolheap`); without sharing those copies are with the
    /// texture objects and the title memory copies.
    AliasPool,
}

/// Every pool, in [`Pool`]'s order.
pub(crate) const POOLS: [Pool; 15] = [
    Pool::Streamed,
    Pool::Textures,
    Pool::Copies,
    Pool::FedHeap,
    Pool::Geometry,
    Pool::RayTracing,
    Pool::Bind,
    Pool::FrameGen,
    Pool::Sharpen,
    Pool::Stabilise,
    Pool::RayReconstruction,
    Pool::Upload,
    Pool::ReadBack,
    Pool::Diagnostics,
    Pool::AliasPool,
];
const N: usize = POOLS.len();

impl Pool {
    /// Stable localization key and fallback display name.
    fn name_parts(self) -> (&'static str, &'static str) {
        match self {
            Pool::Streamed => ("pool.streamed", "streamed textures"),
            Pool::Textures => ("pool.textures", "texture objects"),
            Pool::Copies => ("pool.copies", "title memory copies"),
            Pool::FedHeap => ("pool.fed_heap", "fed graphics heap"),
            Pool::Geometry => ("pool.geometry", "geometry pieces"),
            Pool::RayTracing => ("pool.ray_tracing", "ray tracing"),
            Pool::Bind => ("pool.bind", "bind scratch, tables"),
            Pool::FrameGen => ("pool.frame_gen", "frame generation"),
            Pool::Sharpen => ("pool.sharpen", "sharpening"),
            Pool::Stabilise => ("pool.stabilise", "stabilising"),
            Pool::RayReconstruction => ("pool.ray_reconstruction", "ray reconstruction"),
            Pool::Upload => ("pool.upload", "upload, staging"),
            Pool::ReadBack => ("pool.read_back", "read-backs"),
            Pool::Diagnostics => ("pool.diagnostics", "diagnostics"),
            Pool::AliasPool => ("pool.alias_pool", "alias pool, shared"),
        }
    }

    /// Its name in the log line and on the panel (20 characters at most).
    pub(crate) fn name(self) -> &'static str {
        let (key, fallback) = self.name_parts();
        larp_core::i18n::lookup(key).unwrap_or(fallback)
    }
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Place {
    /// The card's own memory.
    Card = 0,
    /// The PC's memory.
    Pc = 1,
}

/// Where a heap of `heap`'s properties lies.
pub(crate) fn place_of(heap: &D3D12_HEAP_PROPERTIES) -> Place {
    match heap.Type {
        D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_GPU_UPLOAD => Place::Card,
        D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1 => Place::Card,
        _ => Place::Pc,
    }
}

/// Bytes alive by pool and place: committed resources, heaps used whole,
/// pieces of `crate::heaps`' heaps (not `crate::texheap`'s, read at
/// [`now`]).
static BYTES: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
/// `crate::heaps`' heaps by place, and the bytes of their pieces taken.
static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Objects that took no private data, so are not counted (said once).
static UNTAGGED: AtomicU64 = AtomicU64::new(0);

/// A refused tag leaves an unknown amount of explicitly card-mapped upload memory.
static UNTRACKED_CARD_UPLOAD: AtomicBool = AtomicBool::new(false);

/// Committed upload bytes in explicit card heaps, including retired buffers until
/// their host objects die. None if a refused tag makes that count incomplete.
pub(crate) fn tracked_card_upload_bytes() -> Option<u64> {
    (!UNTRACKED_CARD_UPLOAD.load(Ordering::Relaxed))
        .then(|| BYTES[Pool::Upload as usize][Place::Card as usize].load(Ordering::Relaxed))
}

fn add(pool: Pool, place: Place, bytes: u64) {
    BYTES[pool as usize][place as usize].fetch_add(bytes, Ordering::Relaxed);
}

fn sub(pool: usize, place: usize, bytes: u64) {
    BYTES[pool][place].fetch_sub(bytes, Ordering::Relaxed);
}

/// `resource`, made committed in a heap of `heap`'s properties, is counted
/// into `pool` until the host destroys it.
pub(crate) fn committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, resource: &ID3D12Resource) {
    committed_with(pool, heap, resource, || crate::host::host().map(|host| &host.device));
}

/// As committed(), but a caller that created the resource on this device
/// need not look up or initialize the global host for texture accounting.
pub(crate) fn committed_on_device(
    pool: Pool,
    heap: &D3D12_HEAP_PROPERTIES,
    resource: &ID3D12Resource,
    device: &ID3D12Device,
) {
    committed_with(pool, heap, resource, || Some(device));
}

fn committed_with<'a>(
    pool: Pool,
    heap: &D3D12_HEAP_PROPERTIES,
    resource: &ID3D12Resource,
    device: impl FnOnce() -> Option<&'a ID3D12Device>,
) {
    // SAFETY: a plain query of a live resource.
    let desc = unsafe { resource.GetDesc() };
    let bytes = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Width.next_multiple_of(64 << 10)
    } else {
        let Some(device) = device() else { return };
        // SAFETY: a plain query on a live device.
        unsafe { device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes }
    };
    tag(resource, pool, place_of(heap), bytes);
}

/// `heap`, made for `pool` and used whole by it, is counted into it until
/// the host destroys it.
pub(crate) fn heap(pool: Pool, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    let desc = unsafe { heap.GetDesc() };
    tag(heap, pool, place_of(&desc.Properties), desc.SizeInBytes);
}

/// [`heap`], known to lie at `place`: a heap of `crate::nvapi`'s is in the
/// card's memory, which its properties do not say.
pub(crate) fn heap_at(pool: Pool, place: Place, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    tag(heap, pool, place, unsafe { heap.GetDesc() }.SizeInBytes);
}

/// A heap of `crate::heaps`' of `bytes` was made at `place`;
/// [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A heap [`heap_of_pieces`] counted was released.
pub(crate) fn heap_of_pieces_gone(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// A piece of `bytes` of a heap of `crate::heaps`' at `place` was taken for
/// `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, place: Place, bytes: u64) {
    add(pool, place, bytes);
    IN_HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A piece [`piece`] counted was given back.
pub(crate) fn piece_back(pool: Pool, place: Place, bytes: u64) {
    sub(pool as usize, place as usize, bytes);
    IN_HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// Counts `bytes` at `place` into `pool` until the host destroys `object`.
fn tag(object: &ID3D12Object, pool: Pool, place: Place, bytes: u64) {
    let tag = Box::into_raw(Box::new(Tag { methods: &METHODS, refs: AtomicU32::new(1), pool, place, bytes }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // Counted first: the host may release the tag at once on a refusal.
    add(pool, place, bytes);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own and releases it when it destroys the object.
    if let Err(e) = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) } {
        // `unknown` goes here and takes the bytes out again.
        if pool == Pool::Upload && place == Place::Card {
            UNTRACKED_CARD_UPLOAD.store(true, Ordering::Relaxed);
        }
        if UNTAGGED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(error = %e, pool = pool.name(), bytes, "memory account: a host object takes no private data and is not counted (said once; counted)");
        }
    }
}

/// A counted object's pool, place and bytes: private data of the object, a
/// minimal COM object (its first field the table of `IUnknown`'s three
/// methods) whose last release takes the bytes out.
#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: Pool,
    place: Place,
    bytes: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Tag::query, add_ref: Tag::add_ref, release: Tag::release };

/// The key of a [`Tag`] in an object's private data.
const KEY: GUID = GUID::from_u128(0x2b7e_41c9_d305_4a86_b1f2_6c0e_93a5_d71b);

impl Tag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Tag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Tag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        unsafe { &*this.cast::<Tag>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        let left = unsafe { &*this.cast::<Tag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `tag`.
            let tag = unsafe { Box::from_raw(this.cast::<Tag>()) };
            sub(tag.pool as usize, tag.place as usize, tag.bytes);
        }
        left
    }
}

/// The account as it stands.
pub(crate) struct Account {
    /// Bytes by pool and place.
    pub(crate) pools: [[u64; 2]; N],
    /// The free space of the layer's heaps by place, and of it what is in
    /// the streamed textures' heaps (on the card).
    pub(crate) free: [u64; 2],
    pub(crate) streamed_free: u64,
    /// The same streamed allocator sample used in pools/free, when initialized.
    streamed_allocator: Option<[u64; 2]>,
}

impl Account {
    /// What the layer took at `place`: its pools and its heaps' free space.
    pub(crate) fn total(&self, place: Place) -> u64 {
        self.pools.iter().map(|p| p[place as usize]).sum::<u64>() + self.free[place as usize]
    }

    /// The pools at `place` with bytes, largest first.
    pub(crate) fn largest(&self, place: Place) -> Vec<(Pool, u64)> {
        let mut pools: Vec<(Pool, u64)> =
            POOLS.iter().map(|&p| (p, self.pools[p as usize][place as usize])).filter(|&(_, b)| b > 0).collect();
        pools.sort_by_key(|&(_, b)| std::cmp::Reverse(b));
        pools
    }
}

/// Reads the account: atomics, and D3D12 Memory Allocator's own counts
/// (`crate::texheap::bytes`, under the allocator's budget lock, which it
/// writes only when it asks the system for the budget; no lock of the
/// layer's).
pub(crate) fn now() -> Account {
    let mut pools = [[0u64; 2]; N];
    for (p, bytes) in pools.iter_mut().zip(&BYTES) {
        *p = [0, 1].map(|i| bytes[i].load(Ordering::Relaxed));
    }
    let free_of = |i: usize| HEAPS[i].load(Ordering::Relaxed).saturating_sub(IN_HEAPS[i].load(Ordering::Relaxed));
    let mut free = [free_of(0), free_of(1)];
    let streamed_allocator = crate::texheap::bytes();
    let [heaps, taken] = streamed_allocator.unwrap_or_default();
    let streamed_free = heaps.saturating_sub(taken);
    pools[Pool::Streamed as usize][Place::Card as usize] += taken;
    free[Place::Card as usize] += streamed_free;
    Account { pools, free, streamed_free, streamed_allocator }
}

/// The title's write-combined heap's allocator object, 0 until named
/// ([`title_wc_heap`]).
static TITLE_WC_HEAP: AtomicU64 = AtomicU64::new(0);

/// Names the title's write-combined heap's allocator (the object's address;
/// `larp_game::hooks::Capacities::wc_heap_allocator`), for the line's
/// reading of how full that heap is: the title stops at a break when an
/// allocation finds no room in it.
pub fn title_wc_heap(allocator: usize) {
    TITLE_WC_HEAP.store(allocator as u64, Ordering::Relaxed);
}

/// The title's write-combined heap as its allocator counts it: bytes
/// handed out, the heap's size, and the largest allocation made so far.
/// Zeros before the title made the heap.
pub(crate) fn title_wc_heap_use() -> Option<[u64; 3]> {
    let allocator = TITLE_WC_HEAP.load(Ordering::Relaxed) as usize;
    if allocator == 0 {
        return None;
    }
    // SAFETY: a static object of the title's image, named by the build's
    // table; three aligned u64 fields the title writes under its own lock,
    // read here as figures for a log line.
    Some([88, 48, 128].map(|at| unsafe { ((allocator + at) as *const u64).read_volatile() }))
}

/// How often the line is written.
const EVERY: Duration = Duration::from_secs(30);

/// When the line was last written, in milliseconds from [`START`] (0:
/// never; a line is stored as 1 ms at the least); whether the card's use
/// was above its budget at the last look; whether it passed the budget
/// since the last line.
static START: OnceLock<Instant> = OnceLock::new();
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static OVER: AtomicBool = AtomicBool::new(false);
static PASS_UNSAID: AtomicBool = AtomicBool::new(false);

/// Once a second (the frame line's): writes the account's line every
/// [`EVERY`] at debug, and at info, in every build, while the card's use
/// is over its budget: at once when it passes it, then every [`EVERY`]
/// while it stays over, which is what a report from a small card needs
/// (which pool holds the memory, and which grows), and release builds log
/// at info at most. The first line after a pass says so.
///
/// The budget is `crate::cardmem`'s: the system's, or `--card-budget`'s
/// where that is lower, so a large card is made to show the line as a
/// small one would. Whether the use is over it is read from the figures
/// `cardmem` asks the system for at most once a frame (no extra call into
/// the system when the frame already looked); the system's two counts the
/// line shows are asked only when it is written.
pub(crate) fn second() {
    let start = *START.get_or_init(Instant::now);
    let now = (start.elapsed().as_millis() as u64).max(1);
    let over = crate::cardmem::figures().is_some_and(|f| f.used > f.budget);
    if over && !OVER.swap(over, Ordering::Relaxed) {
        PASS_UNSAID.store(true, Ordering::Relaxed);
    } else {
        OVER.store(over, Ordering::Relaxed);
    }
    let debug = tracing::enabled!(tracing::Level::DEBUG);
    if !wanted(over, debug, now, WRITTEN.load(Ordering::Relaxed)) {
        return;
    }
    WRITTEN.store(now, Ordering::Relaxed);
    let passed = take_pass(over, &PASS_UNSAID);
    let groups = crate::host::host_if_initialized().and_then(|h| h.video_memory_groups());
    line(groups, over, passed, debug);
}

/// Whether [`second`] writes the line (`now` and `written`, the last
/// line's time, in milliseconds; `written` 0 for none yet): every
/// [`EVERY`] while the card's use is over its budget or debug is on, the
/// first at once. A use going back and forth over the budget, or staying
/// over it, gives a line every [`EVERY`].
fn wanted(over: bool, debug: bool, now: u64, written: u64) -> bool {
    let due = written == 0 || now >= written + EVERY.as_millis() as u64;
    (over || debug) && due
}

/// Whether the line written now says the use passed the budget: a pass
/// not said yet (`unsaid`), while the use is still over it. Any line
/// clears the pass: one that use went back under before a line was due
/// is not said on a line under the budget, and a new pass sets it again.
fn take_pass(over: bool, unsaid: &AtomicBool) -> bool {
    let pending = unsaid.swap(false, Ordering::Relaxed);
    over && pending
}

/// The account's line. The kept mip textures' bytes in it are read under
/// the mip handles' lock (`crate::mips::kept_bytes`): once a line, not by
/// the panel.
fn line(groups: Option<[[u64; 4]; 2]>, over: bool, passed: bool, debug: bool) {
    let mb = |b: u64| b >> 20;
    let a = now();
    let kept = crate::mips::kept_bytes();
    let untagged = UNTAGGED.load(Ordering::Relaxed);
    let list = |place: Place| {
        a.largest(place)
            .iter()
            .map(|&(p, b)| {
                if p == Pool::Streamed {
                    format!("{} {} (kept mip textures {})", p.name(), mb(b), mb(kept))
                } else {
                    format!("{} {}", p.name(), mb(b))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let card = a.total(Place::Card);
    let system = groups.map_or_else(
        || "the system reports no figures".to_owned(),
        |[own, shared]| {
            format!(
                "the system's count: the card's own memory in use {} of a budget of {}, the PC's shared with the card in \
                 use {} of {}; on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, \
                 pipelines, descriptor heaps): {}",
                mb(own[1]),
                mb(own[0]),
                mb(shared[1]),
                mb(shared[0]),
                (own[1] as i64 - card as i64) / (1 << 20)
            )
        },
    );
    let text = continued(&format!(
        "the layer's memory on the host device, MB{}: on the card {}: {}; free in the layer's heaps there {} (of it in the \
         streamed textures' heaps {}); in the PC's memory {}: {}; free in the layer's heaps there {}; {}{}{}{}",
        if passed {
            ", as the card's use passes its budget"
        } else if over {
            ", the card's use over its budget"
        } else {
            ""
        },
        mb(card),
        list(Place::Card),
        mb(a.free[0]),
        mb(a.streamed_free),
        mb(a.total(Place::Pc)),
        list(Place::Pc),
        mb(a.free[1]),
        system,
        match title_wc_heap_use() {
            Some([used, size, largest]) if size > 0 => format!(
                "; the title's write-combined heap: {} of {} handed out, its largest allocation {}{}",
                mb(used),
                mb(size),
                mb(largest),
                match crate::wcdemand::figures() {
                    Some((
                        [now, most, outside, refused],
                        [commits, commit_ms, decommits, decommit_ms],
                    )) => format!(
                        ", live-range eager-commit credit {} (peak {}); shared pages can be credited once per overlapping \
                         allocation, {outside} pages committed for an access outside an allocation, {refused} \
                         commits refused, {commits:.1} commits ({commit_ms:.3} ms) and \
                         {decommits:.1} decommits ({decommit_ms:.3} ms) a frame",
                        mb(now),
                        mb(most)
                    ),
                    None => ", committed whole".to_owned(),
                }
            ),
            _ => String::new(),
        },
        match untagged {
            0 => String::new(),
            n => format!("; {n} objects not counted (they took no private data)"),
        },
        crate::cardmem::line(&a, kept)
    ));
    if over {
        tracing::info!("{text}");
    } else {
        tracing::debug!("{text}");
    }
    // Same readings as the human report. No numeric formatting in the
    // ordinary info-only path, including an over-budget report.
    if debug {
        tracing::debug!("{}", numeric_line(&a, groups, kept, untagged));
    }
}

/// Stable byte-valued companion to the diagnostic account line. These are
/// allocation-accounting readings, not a simultaneous residency/lifetime
/// partition. The two subsets and allocator sample must not be added again.
fn numeric_line(a: &Account, groups: Option<[[u64; 4]; 2]>, kept: u64, untagged: u64) -> String {
    let pools = POOLS.iter().map(|&pool| {
        let [card, pc] = a.pools[pool as usize];
        format!(r#""{}":[{}, {}]"#, pool.name_parts().0, card, pc)
    }).collect::<Vec<_>>().join(", ");
    let allocator = a.streamed_allocator.map_or_else(
        || "null".to_owned(),
        |[heaps, taken]| format!(r#"{{"heap_bytes":{heaps}, "taken_bytes":{taken}}}"#),
    );
    let dxgi = groups.map_or_else(
        || "null".to_owned(),
        |[own, shared]| format!(
            r#"{{"local_used_bytes":{}, "local_budget_bytes":{}, "nonlocal_used_bytes":{}, "nonlocal_budget_bytes":{}}}"#,
            own[1], own[0], shared[1], shared[0]
        ),
    );
    continued(&format!(
        r#"host memory account: {{"schema":"larp-hostmem-account@1", "pool_bytes_card_pc":{{{pools}}}, "heap_free_bytes_card_pc":[{}, {}], "streamed_heap_free_bytes":{}, "kept_mip_bytes":{kept}, "streamed_allocator":{allocator}, "dxgi":{dxgi}, "untagged_objects_since_start":{untagged}}}"#,
        a.free[0], a.free[1], a.streamed_free
    ))
}

/// The longest line of a report ([`continued`]), as the logging rule has
/// it (`larp_core::logging`).
const MOST: usize = 200;

/// `text` laid out as the logging rule wants a long report: its first
/// `; `-separated part on the first line, every further part on a line of
/// its own indented two spaces, and a part that would pass [`MOST`]
/// continued, after the `, ` where it would, on a further indented line.
fn continued(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    for (i, part) in text.split("; ").enumerate() {
        let mut width = 0;
        if i > 0 {
            out.push_str(";\n  ");
            width = 2;
        }
        for (j, piece) in part.split(", ").enumerate() {
            // The `, ` before the piece and the `,` a later break leaves.
            if j > 0 && width + 3 + piece.len() > MOST {
                out.push_str(",\n  ");
                width = 2;
            } else if j > 0 {
                out.push_str(", ");
                width += 2;
            }
            out.push_str(piece);
            width += piece.len();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Account, EVERY, MOST, N, POOLS, continued, numeric_line, take_pass, wanted};
    use std::sync::atomic::AtomicBool;

    const E: u64 = EVERY.as_millis() as u64;

    /// The account indexes its counts by a pool's discriminant, so the list
    /// holds each pool once, at its own index.
    #[test]
    fn every_pool_is_listed_once_at_its_own_index() {
        for (i, &pool) in POOLS.iter().enumerate() {
            assert_eq!(pool as usize, i, "{pool:?} is listed at index {i}");
        }
    }

    #[test]
    fn numeric_account_keeps_stable_pool_keys_bytes_and_subsets() {
        let mut a = Account {
            pools: [[0; 2]; N],
            free: [53, 61],
            streamed_free: 29,
            streamed_allocator: Some([100, 71]),
        };
        a.pools[0] = [71, 0];
        a.pools[1] = [19, 23];
        a.pools[14] = [41, 47];
        let report = numeric_line(&a, Some([[809, 701, 0, 0], [1009, 107, 0, 0]]), 17, 3);
        assert!(report.lines().all(|line| line.len() <= MOST));
        let flat = report.replace("\n  ", " ");
        assert!(flat.starts_with(r#"host memory account: {"schema":"larp-hostmem-account@1", "#));
        for expected in [r#""pool.streamed":[71, 0]"#, r#""pool.textures":[19, 23]"#,
            r#""pool.copies":[0, 0]"#, r#""pool.alias_pool":[41, 47]"#,
            r#""heap_free_bytes_card_pc":[53, 61]"#, r#""streamed_heap_free_bytes":29"#,
            r#""kept_mip_bytes":17"#, r#""streamed_allocator":{"heap_bytes":100, "taken_bytes":71}"#,
            r#""dxgi":{"local_used_bytes":701, "local_budget_bytes":809, "nonlocal_used_bytes":107, "nonlocal_budget_bytes":1009}"#,
            r#""untagged_objects_since_start":3"#,
        ] {
            assert!(flat.contains(expected), "missing {expected}: {flat}");
        }
        assert_eq!(flat.matches(r#""pool."#).count(), N);
        assert!(!flat.contains("driver_owned") && !flat.contains("reclaimable"));
    }

    #[test]
    fn numeric_account_does_not_invent_missing_allocator_or_dxgi() {
        let a = Account { pools: [[0; 2]; N], free: [0; 2], streamed_free: 0, streamed_allocator: None };
        let report = numeric_line(&a, None, 0, 0).replace("\n  ", " ");
        assert!(report.contains(r#""streamed_allocator":null"#));
        assert!(report.contains(r#""dxgi":null"#));
        assert_eq!(report.matches(r#""pool."#).count(), N);
    }

    #[test]
    fn a_use_over_the_budget_is_written_without_debug() {
        assert!(wanted(true, false, 5_000, 0));
        assert!(wanted(true, false, 100_000, 100_000 - E));
    }

    #[test]
    fn without_debug_or_a_use_over_the_budget_nothing_is_written() {
        assert!(!wanted(false, false, 100_000, 0));
        assert!(!wanted(false, false, 100_000, 1));
    }

    #[test]
    fn debug_writes_every_interval() {
        assert!(wanted(false, true, 1_000, 0));
        assert!(!wanted(false, true, 1_000 + E - 1, 1_000));
        assert!(wanted(false, true, 1_000 + E, 1_000));
    }

    #[test]
    fn a_use_going_back_and_forth_over_the_budget_is_written_once_an_interval() {
        assert!(wanted(true, false, 10_000, 0));
        assert!(!wanted(true, false, 12_000, 10_000));
        assert!(wanted(true, false, 10_000 + E, 10_000));
    }

    #[test]
    fn a_use_that_stays_over_the_budget_is_written_every_interval() {
        // Over from 10 s, under at 11 s, over again at 12 s and from then on.
        let mut written = 0;
        let mut lines = Vec::new();
        for (now, over) in [(10_000, true), (11_000, false)].into_iter().chain((12..=100).map(|s| (s * 1_000, true))) {
            if wanted(over, false, now, written) {
                written = now;
                lines.push(now);
            }
        }
        assert_eq!(lines, [10_000, 10_000 + E, 10_000 + 2 * E, 10_000 + 3 * E]);
    }

    #[test]
    fn a_pass_the_use_went_back_under_from_is_not_said_under_the_budget() {
        // Over at 10 s inside the window (no line due), under again by the
        // next debug line: that line is under the budget and says no pass.
        let unsaid = AtomicBool::new(true);
        assert!(!take_pass(false, &unsaid));
        // Nor does a later line over the budget without a new pass.
        assert!(!take_pass(true, &unsaid));
    }

    #[test]
    fn the_first_line_over_the_budget_after_a_pass_says_it_once() {
        let unsaid = AtomicBool::new(true);
        assert!(take_pass(true, &unsaid));
        assert!(!take_pass(true, &unsaid));
    }

    #[test]
    fn a_long_report_continues_on_indented_lines_none_past_the_most() {
        let pools = (0..40).map(|i| format!("pool number {i} {}", i * 37)).collect::<Vec<_>>().join(", ");
        let text = format!("the layer's memory, MB: on the card 9000: {pools}; free there 12; the system's count: 3 of 4");
        let laid = continued(&text);
        let lines = laid.lines().collect::<Vec<_>>();
        assert!(lines.len() > 3);
        assert!(lines.iter().all(|l| l.len() <= MOST), "{laid}");
        assert!(lines[1..].iter().all(|l| l.starts_with("  ") && !l.starts_with("   ")));
        assert!(lines.iter().any(|l| l == &"  free there 12;"));
        let back = laid.replace(";\n  ", "; ").replace(",\n  ", ", ");
        assert_eq!(back, text);
    }

    #[test]
    fn a_short_report_stays_on_one_line_per_part() {
        assert_eq!(continued("memory: a 1, b 2"), "memory: a 1, b 2");
        assert_eq!(continued("memory: a 1; b 2"), "memory: a 1;\n  b 2");
    }
}
