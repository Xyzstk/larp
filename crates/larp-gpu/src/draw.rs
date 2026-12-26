//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

mod bound_targets;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use larp_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::Lost;
use crate::pipeline::host::HostPipeline;
use crate::shadow::joined;
use crate::tablefill::Described;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Short { len: u32, words: [u32; 3] },
    Four([u32; 4]),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

// The Vec niche leaves sixteen payload bytes in the other variants on x64.
// Store a full four-word write without a separate length field.
impl Root {
    fn words(&self) -> &[u32] {
        match self {
            Self::Short { len, words } => &words[..*len as usize],
            Self::Four(words) => words,
            Self::Constants(words) => words,
            _ => &[],
        }
    }

    #[inline]
    fn write_words(&mut self, values: &[u32], offset: usize) {
        let end = offset + values.len();
        if let Self::Constants(words) = self {
            if words.len() < end {
                words.resize(end, 0);
            }
            words[offset..end].copy_from_slice(values);
            return;
        }
        if offset == 0 {
            if let [a, b, c, d] = values {
                *self = Self::Four([*a, *b, *c, *d]);
                return;
            }
            if let ([value], Self::Short { len, words }) = (values, &mut *self) {
                words[0] = *value;
                *len = (*len).max(1);
                return;
            }
        }
        match self {
            Self::Four(words) if end <= words.len() => words[offset..end].copy_from_slice(values),
            Self::Short { len, words } if end <= words.len() => {
                words[offset..end].copy_from_slice(values);
                *len = (*len).max(end as u32);
            }
            _ if end < 4 => {
                let mut words = [0; 3];
                words[offset..end].copy_from_slice(values);
                *self = Self::Short { len: end as u32, words };
            }
            _ if end == 4 => {
                let mut words = [0; 4];
                let prior = self.words();
                words[..prior.len()].copy_from_slice(prior);
                words[offset..end].copy_from_slice(values);
                *self = Self::Four(words);
            }
            _ => {
                let mut words = Vec::with_capacity(end);
                words.extend_from_slice(self.words());
                words.resize(end, 0);
                words[offset..end].copy_from_slice(values);
                *self = Self::Constants(words);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn root_words_keep_gaps_and_prior_values_when_growing() {
    assert_eq!(size_of::<Root>(), size_of::<Vec<u32>>());
    let mut root = Root::Table(42);
    root.write_words(&[5], 1);
    assert_eq!(root.words(), [0, 5]);
    root.write_words(&[7], 3);
    root.write_words(&[8], 0);
    assert!(matches!(root, Root::Four(_)));
    assert_eq!(root.words(), [8, 5, 0, 7]);
    root.write_words(&[9], 6);
    root.write_words(&[1, 2], 2);
    assert_eq!(root.words(), [8, 5, 1, 2, 0, 0, 9]);
    root = Root::View(12, 4);
    root.write_words(&[], 3);
    assert_eq!(root.words(), [0, 0, 0]);
}

/// cargo test --release -p larp-gpu --lib root_words_throughput -- --ignored --nocapture
#[cfg(test)]
#[test]
#[ignore]
fn root_words_throughput() {
    use std::hint::black_box;
    for width in [1, 4, 8] {
        for reuse in [false, true] {
            for inline in [false, true, true, false] {
                let mut root = Root::None;
                let start = std::time::Instant::now();
                for i in 0..500_000u32 {
                    if !reuse {
                        root = Root::Table(u64::from(i));
                    }
                    let data = [i; 8];
                    let values = black_box(&data[..width]);
                    if inline {
                        root.write_words(values, 0);
                    } else {
                        if !matches!(root, Root::Constants(_)) {
                            root = Root::Constants(Vec::new());
                        }
                        if let Root::Constants(c) = &mut root {
                            if c.len() < values.len() {
                                c.resize(values.len(), 0);
                            }
                            c[..values.len()].copy_from_slice(values);
                        }
                    }
                    black_box(&root);
                }
                println!("{width} words reuse={reuse} inline={inline} {:?}", start.elapsed());
                assert_eq!(root.words(), vec![499_999; width]);
            }
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

/// The host copies that views of the title's name now, the depth view's last,
/// without making one.
struct TargetCopies<'a> {
    views: std::slice::Iter<'a, crate::descriptor::RtvRecord>,
    depth: Option<&'a crate::descriptor::RtvRecord>,
}

impl Iterator for TargetCopies<'_> {
    type Item = Option<*const crate::resource::HostTexture>;

    fn next(&mut self) -> Option<Self::Item> {
        let record = self.views.next().or_else(|| self.depth.take())?;
        Some(crate::resource::host_copy_at(record.resource))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.views.len() + usize::from(self.depth.is_some());
        (left, Some(left))
    }
}

impl ExactSizeIterator for TargetCopies<'_> {}

thread_local! {
    /// Only a storing table walk may evict on descriptor creation.
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

/// Whether the current table walk must resolve UAVs for buffer stores.
pub(crate) fn shader_stores() -> bool {
    STORES.get()
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes, #335)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration (e4d137db, #335):
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Outcome of [`State::prepare_for`] and [`State::execute_indirect`]: ready to
/// record, skipped because its quad sample mask enables no pixel (`MaskedOut`
/// returns without counting a drop or notifying occlusion queries), or dropped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prepare {
    Ready,
    MaskedOut,
    Dropped,
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    let [single, fallback] = HEAP_DECISIONS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if single | fallback != 0 {
        tracing::debug!(single, fallback, "heap bindings: single picks, failed picks");
    }
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

/// Why [`State::bind`] did not answer a bind with its shortcut
/// (`LARP_FAST_BIND_DIRTY`), for the diagnostics report's counts
/// (`crate::tablefill`): the title set something since the last bind of the
/// stage kind, or no bind was kept; the pipeline has a stage the shortcut
/// leaves out; the host list has another pipeline, root signature or heaps;
/// a count the kept bind rests on moved; a table's list does not stand idle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FastBindMiss {
    Set,
    LeftOut,
    Host,
    Counts,
    Lists,
}

/// Counts a bind the shortcut answered (none) or why it did not
/// (diagnostics builds; nothing otherwise).
#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
#[inline]
fn fast_bind_count(miss: Option<FastBindMiss>) {
    #[cfg(feature = "diagnostics")]
    {
        use crate::tablefill::N;
        let n = match miss {
            None => N::FastBindHits,
            Some(FastBindMiss::Set) => N::FastBindSet,
            Some(FastBindMiss::LeftOut) => N::FastBindLeftOut,
            Some(FastBindMiss::Host) => N::FastBindHost,
            Some(FastBindMiss::Counts) => N::FastBindCounts,
            Some(FastBindMiss::Lists) => N::FastBindLists,
        };
        crate::tablefill::add(n, 1);
    }
}

/// Snapshot of every invariant a completed [`State::bind_work`] call depended on
/// for one stage kind (graphics or compute). When `LARP_FAST_BIND_DIRTY` is
/// active (default: on) and the current bind matches this snapshot — with no
/// dirty mutation since the last bind and no persistent table write or global
/// staging/frame/lock epoch change — `bind_work` skips rebuilding `table_lists`,
/// user-data `values`, and redundant `Set*Root*` calls.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
struct FastBindKey {
    /// `list.read_key()`: the list's number and refresh epoch (a list switch,
    /// `guest_boundary()`, the refreshes emptied), how often a texture of the
    /// list went to a use that writes it (`HostList::texture_writes`: the
    /// full bind makes its textures readable again, `Seen::textures_now`) and
    /// how often its repeated reads ended (a barrier, a declared shader write:
    /// the placed views marked ready are resolved again).
    read_key: (u64, u64, u64, u64),
    /// `crate::descriptor::stage::moved()`: a staged slot may have moved (a
    /// count of its own, not `stage::seq`); a standing list is taken again.
    moved: u64,
    /// The state's serial in the order of lists (`self.live`): what its
    /// lists name stands while it is live.
    live: u64,
    /// `list.rests()` — invalidates on mesh rest.
    host_rests: u64,
    /// `self.part` — invalidates on `replay()`.
    part: u64,
    /// Bound host PSO raw pointer.
    pso: usize,
    /// Bound host root signature raw pointer.
    root: usize,
    /// Bound title descriptor heaps (`self.heaps`).
    heaps: [usize; 2],
    /// Active quad sample mask bits (`self.quad_bits`).
    quad_bits: u32,
    /// Global copy/staging sequence (`crate::descriptor::stage::seq()`).
    stage_seq: u64,
    /// Global buffer-object open-lock counter (`crate::bufobj::opened()`).
    bufobj_opened: u64,
    /// Global ended descriptor-set counter (`crate::descriptor::ended_count()`).
    ended_count: u64,
    /// Current frame number (`crate::frame::current()`).
    frame: u64,
    /// Transient table fill generation (`self.next_table_fill_gen`).
    table_fill_gen: u64,
}

/// Per-stage-kind (graphics `[0]`, compute `[1]`) fast-bind cache entry.
#[derive(Default)]
struct FastBindSlot {
    /// Set to `true` on every mutation that can affect this stage kind's bindings.
    dirty: bool,
    /// Last completed eligible bind snapshot; `None` when invalidated or ineligible.
    key: Option<FastBindKey>,
    /// Persistent table `(index, writes)` pairs referenced by the cached bind,
    /// each the count its list was built or found under (`Built::writes`, read
    /// by `State::stand` before the table's records and under the table's read
    /// guard), verified on every fast-path check so in-place writes invalidate.
    persistent_writes: smallvec::SmallVec<[(u32, u64); 8]>,
    /// The last full bind found a stage the shortcut leaves out (for the
    /// diagnostics counts alone, [`FastBindMiss::LeftOut`]).
    left_out: bool,
}

impl FastBindSlot {
    #[inline]
    fn invalidate(&mut self) {
        self.dirty = true;
        self.key = None;
        self.persistent_writes.clear();
        self.left_out = false;
    }

    #[inline]
    fn record(
        &mut self,
        key: FastBindKey,
        persistent_writes: smallvec::SmallVec<[(u32, u64); 8]>,
    ) {
        self.dirty = false;
        self.left_out = false;
        self.key = Some(key);
        self.persistent_writes = persistent_writes;
    }

    #[inline]
    fn matches(&self, candidate: &FastBindKey, writes_of: impl Fn(u32) -> u64) -> bool {
        if self.dirty {
            return false;
        }
        let Some(cached) = self.key.as_ref() else {
            return false;
        };
        if cached != candidate {
            return false;
        }
        self.persistent_writes
            .iter()
            .all(|&(index, writes)| writes_of(index) == writes)
    }
}

/// Whether `stage` is eligible for [`FastBindSlot`] caching: excludes ray-tracing,
/// memory-by-address, single-buffer root-indexed heap lookups, and raw
/// `USER_VIEW_ADDRESS` lookups that read descriptors outside `tablefill`.
///
/// Also left out, as a full bind works for them at every bind whatever the
/// counts say: a root UAV of the title's (its refresh, and the shader's write
/// declared for the copy back, `State::root_uav`), a replacement program (its
/// lists are the stage's own), tables read through half twins (the twins are
/// found in the live records, `half_twins_into`) and tables an entry of which
/// is selected by a root constant. What is left: stages that read root
/// constants, root CBVs and SRVs in host copies, sampler tables and view
/// tables through their standing lists ([`State::fast_bind_lists_idle`]).
fn fast_bind_stage_eligible(stage: &crate::pipeline::host::Stage) -> bool {
    let plan = &stage.plan;
    if stage.heap_structures
        || stage.walks_listed
        || plan.memory
        || plan.structures
        || plan.uses_heap_buffers
        || plan.heap_buffer.is_some()
    {
        return false;
    }
    if stage.root_srvs.iter().any(|&(slot, _)| {
        slot == larp_shader::emit::SLOT_MEMORY
            || slot == larp_shader::emit::SLOT_STRIDES
            || slot == larp_shader::emit::SLOT_SHIFTS
            || larp_shader::emit::sites::is_rtas_slot(slot)
    }) {
        return false;
    }
    // Ours (positions, counters, faults) and the title's alike.
    if !stage.root_uavs.is_empty() {
        return false;
    }
    let t = stage.translated();
    if t.replaced || !t.host.half_views.is_empty() {
        return false;
    }
    if plan.tables.iter().any(|table| {
        !table.indexed.is_empty()
            || !table.half_dwords.is_empty()
            || table.halves.last().is_some_and(|&k| k >= LIST_MOST)
    }) {
        return false;
    }
    if !plan.lists
        && (!plan.table_used.is_empty()
            || t.host.user_data.iter().any(|u| {
                u.root == RootType::Table
                    || u.root == RootType::Other(larp_shader::emit::USER_TABLE_WORD)
            }))
    {
        return false;
    }
    if t.host.user_data.iter().any(|u| {
        matches!(
            u.root,
            RootType::Other(
                larp_shader::emit::USER_VIEW_ADDRESS
                    | larp_shader::emit::USER_GROUP_BASE
            )
        ) || u.root == RootType::Other(larp_shader::emit::USER_VIEW_ADDRESS + 1)
    }) {
        return false;
    }
    true
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    hud_radar_group: u8,
    /// The G-buffer pass the title bound last, until a draw into it
    /// ([`State::gbuffer_drawn`]): a bind nothing is drawn to feeds no guides.
    pending_gbuffer: Option<crate::rr::gbuffer::GbufferCandidate>,
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    /// Which host copies of them the host list has, with
    /// `LARP_SKIP_REPEATED_TARGETS` ([`State::targets_repeat`]).
    targets_bound: bound_targets::Bound<crate::resource::HostTexture>,
    viewports: Vec<D3D12_VIEWPORT>,
    viewports_set: bool,
    scissors: Vec<RECT>,
    scissors_set: bool,
    /// Reused output for the HUD's projected scissors; avoids one Vec allocation per draw.
    hud_scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`larp_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Last observed `HostList::rests()` count (`crate::mesh_rest`).
    host_rests: u64,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists (its first bind of any kind where freed memory
    /// is held, `crate::perf_flags::hold_freed`) until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// Per-list deduplication of stable `Constants::AtCached` raw SRVs keyed by
    /// `(heap_key, buffer_raw, offset, aligned_size) -> slot`.
    const_at_cache: crate::host::FastMap<(usize, usize, u64, u64), u32>,
    /// Consecutive cache misses since the last hit in this list.
    const_at_cache_misses: u16,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    cursor: crate::host::ScratchCursor,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// Where the table buffer views bound as root shader resource views
    /// were found to lie ([`PromotedPlaces`]).
    promoted_places: PromotedPlaces,
    /// Counts of [`State::promoted_bytes`]'s outcomes, given to
    /// `crate::host::PROMOTED_SRVS` in batches ([`PromotedCounts`]).
    promoted_counts: PromotedCounts,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// True only right after [`State::clear_for_recycle`], so [`State::reset`]
    /// on an untouched spare state can skip a redundant [`State::clear`].
    recycled_clean: bool,
    /// Generation counter incremented on transient table fills in [`State::set_table_noted`].
    next_table_fill_gen: u64,
    /// Per-stage-kind (graphics `[0]`, compute `[1]`) dirty-bit fast-bind cache
    /// (default: on; set `LARP_FAST_BIND_DIRTY=0` to disable).
    fast_bind: [FastBindSlot; 2],
}

/// Where a root shader resource view reads the bytes of a table's buffer view
/// ([`State::promoted_bytes`]): the host address it is bound at, on 16 bytes
/// of the view's host copy at or below the view's first byte; the dwords (0
/// to 3) between the two, which the program adds to its offsets
/// (`larp_shader::emit::USER_PROMOTED_SHIFTS`); and the bytes from the view's
/// first on that a read of the view through its table's list finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PromotedPlace {
    gpu: u64,
    shift: u32,
    len: u64,
    /// The bytes of the host buffer from `gpu` on: what a checked read
    /// (`larp_shader::emit::PromotedSrv::sized`) may touch.
    room: u64,
}

/// What a bind finds of the buffer view a table holds, for a program that reads it as a root
/// shader resource view ([`promoted_place`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromotedView {
    /// Nothing is there for the program to read: no view, the title's null view, a view of no
    /// bytes, a buffer with no host copy. Zeros, as through the table's list.
    Zeros,
    /// The view's bytes are here.
    At(PromotedPlace),
    /// A view a root view cannot stand for: a typed one, one that is raw and strided, one off
    /// 4 bytes, one of no buffer. What a read of it through the table's list gives is the host
    /// view's to say, so the pipeline that reads it there is bound ([`State::bind_fitting`]).
    Unfit,
}

/// Where the table entry of a buffer view read as a root shader resource view is
/// ([`State::promoted_handle`]).
enum PromotedEntry {
    /// The address of its record.
    At(u64),
    /// Past the end of the view heap: a null view, as in the table's list.
    PastHeap,
    /// The root parameter holds no table, one that is not of the bound view heap, or one
    /// nothing described.
    NoTable,
}

impl PromotedPlace {
    /// The place of a view that holds `len` bytes, whose first lies at host
    /// address `gpu`, `offset` bytes into a host buffer with `room` bytes
    /// from there to its end; none for a view off 4 bytes, which the
    /// program's loads of dwords cannot reach through a view on 16 (as a view
    /// in a table off 4 bytes is no raw view, `crate::descriptor::host`).
    fn of(gpu: u64, offset: u64, len: u64, room: u64) -> Option<PromotedPlace> {
        let early = offset & 15;
        (early % 4 == 0 && gpu >= early).then(|| PromotedPlace {
            gpu: gpu - early,
            shift: (early / 4) as u32,
            len: len.min(room),
            room: room + early,
        })
    }

    /// What a program that reads `reach` bytes of the view binds: the
    /// address and the shift, where the view holds that many. A root
    /// descriptor has no size and the host checks no read through it, so a
    /// view that holds fewer is not bound: the program would read past it.
    fn reaching(self, reach: u32) -> Option<(u64, u32)> {
        (u64::from(reach) <= self.len).then_some((self.gpu, self.shift))
    }

    /// What a program that reads `reach` bytes of the view unchecked and
    /// checks its other reads against the view's size binds
    /// (`larp_shader::emit::PromotedSrv::sized`): [`Self::reaching`] and the
    /// size it is told (`larp_shader::emit::promoted_size`). A checked read
    /// that gives zeros reads the root view's first 16 bytes, so a place with
    /// fewer bytes of the host buffer from there is not bound.
    fn sized(self, reach: u32) -> Option<(u64, u32, u32)> {
        let (gpu, shift) = self.reaching(reach)?;
        let room = self.room - 4 * u64::from(shift);
        (self.room >= 16).then(|| (gpu, shift, larp_shader::emit::promoted_size(self.len, room)))
    }

    /// Whether a program that reads `reach` bytes of the view unchecked, and others checked
    /// with `sized`, reads through the root view what it reads through the table's list, for
    /// any offset: the view holds what is read unchecked, and the host buffer goes on for the
    /// three dwords a checked load across the view's end may touch (without them such a load
    /// gives zeros for the dwords before the end too). A view of no bytes is all zeros either
    /// way.
    fn stands(self, reach: u32, sized: bool) -> bool {
        self.len == 0
            || if sized { self.sized(reach).is_some_and(|(.., size)| size & 3 == 3) } else { self.reaching(reach).is_some() }
    }
}

/// What a bind of a stage gives its program for the table buffer views it
/// reads as root shader resource views ([`State::promoted_bind`]), by the
/// views' places: where each lies (none: zeros), its size where the program
/// checks reads against it (0 with zeros), and the dwords each root view
/// begins early by.
#[derive(Default)]
struct PromotedBind {
    gpu: [Option<u64>; larp_shader::emit::PROMOTED_SRV_MOST as usize],
    sizes: [u32; larp_shader::emit::PROMOTED_SRV_MOST as usize],
    shifts: u32,
}

impl PromotedBind {
    /// The user-data dword of kind `kind` and slot `slot`, if it is one of
    /// these views'.
    fn word(&self, kind: u32, slot: u8) -> Option<u32> {
        match kind {
            larp_shader::emit::USER_PROMOTED_SHIFTS => Some(self.shifts),
            // (Slot: the view's place; 0 for a place it does not bind.)
            larp_shader::emit::USER_PROMOTED_SIZE => Some(self.sizes.get(usize::from(slot)).copied().unwrap_or(0)),
            _ => None,
        }
    }
}

/// The places found for table buffer views bound as root shader resource
/// views ([`State::promoted_bytes`]), by the view's record as its table
/// holds it, for the next bind of the same view: a pass's buffers are bound
/// at its every draw, in a table of the draw's own. A place stands under the key it was
/// found under: the host list and its refreshes ([`HostList::refresh_key`]:
/// the list asked the view's bytes be brought up to date, and holds their
/// copy), the count of changes to the host copies
/// (`crate::descriptor::stage::seq`: the copy that answers for the view's
/// memory is the same) and the count of write locks opened on buffer objects
/// (`crate::bufobj::opened`: a use of an object's copy under a lock opened
/// since is noted again), each read before the place is looked for.
#[derive(Default)]
struct PromotedPlaces {
    key: ((u64, u64), u64, u64),
    at: crate::host::FastMap<[u64; 4], PromotedView>,
    /// The last record found at each of a stage's views (by
    /// [`PromotedPlaces::lane`]) under `key`, with what was found for it:
    /// most draws bind the view their last draw bound at the same place, and
    /// find it here without hashing the record. Empty until a place is kept.
    last: Vec<Option<([u64; 4], PromotedView)>>,
    /// The bind that ended last met a view its pipeline cannot read as a root view
    /// ([`State::bind_fitting`]).
    unfit: bool,
}

/// [`PromotedPlaces::last`]: a lane for each view place of a compute and of
/// a graphics stage.
const PROMOTED_LANES: usize = 2 * larp_shader::emit::PROMOTED_SRV_MOST as usize;

impl PromotedPlaces {
    /// The lane of [`Self::last`] of view place `place` of a compute or a
    /// graphics stage.
    fn lane(compute: bool, place: u8) -> usize {
        usize::from(compute) * usize::from(larp_shader::emit::PROMOTED_SRV_MOST) + usize::from(place)
    }

    /// What was found under `key` for the view of record `record`, if it
    /// was looked for.
    fn find(&mut self, key: ((u64, u64), u64, u64), record: &[u64; 4]) -> Option<PromotedView> {
        if self.key != key {
            self.key = key;
            self.at.clear();
            self.last.fill(None);
        }
        self.at.get(record).copied()
    }

    /// [`Self::find`], first in lane `lane` of [`Self::last`].
    fn find_at(&mut self, lane: usize, key: ((u64, u64), u64, u64), record: &[u64; 4]) -> Option<PromotedView> {
        if self.key == key
            && let Some(Some((last, place))) = self.last.get(lane)
            && last == record
        {
            return Some(*place);
        }
        let found = self.find(key, record)?;
        if let Some(at) = self.last.get_mut(lane) {
            *at = Some((*record, found));
        }
        Some(found)
    }

    /// Keeps what was found for the view of record `record` under the key
    /// of the last [`Self::find`].
    fn keep(&mut self, record: [u64; 4], place: PromotedView) {
        self.at.insert(record, place);
    }

    /// [`Self::keep`], and in lane `lane` of [`Self::last`].
    fn keep_at(&mut self, lane: usize, record: [u64; 4], place: PromotedView) {
        self.keep(record, place);
        if self.last.is_empty() {
            self.last.resize(PROMOTED_LANES, None);
        }
        if let Some(at) = self.last.get_mut(lane) {
            *at = Some((record, place));
        }
    }

    /// Forgets every place. Nothing to do where none was looked for (always,
    /// without `LARP_PROMOTE_SRVS`).
    fn clear(&mut self) {
        if self.key == ((0, 0), 0, 0) && self.at.is_empty() {
            return;
        }
        self.key = ((0, 0), 0, 0);
        crate::host::Reuse::reuse(&mut self.at);
        self.last.fill(None);
    }
}

/// Counts of the outcomes of binding table buffer views as root shader
/// resource views (`crate::host::PROMOTED_SRVS`), kept by one draw state and
/// added to the shared counters in batches: an atomic add at every bind of
/// every such view, from every recording thread, contends on one line.
#[derive(Default)]
struct PromotedCounts([u32; 4]);

impl PromotedCounts {
    /// One more of outcome `what` (`PROMOTED_SRVS`'s first four).
    fn add(&mut self, what: usize) {
        if let Some(n) = self.0.get_mut(what) {
            *n += 1;
            if *n >= 1024 {
                self.flush();
            }
        }
    }

    /// Adds what is counted to the shared counters.
    fn flush(&mut self) {
        for (n, shared) in self.0.iter_mut().zip(&crate::host::PROMOTED_SRVS) {
            if *n > 0 {
                shared.fetch_add(u64::from(std::mem::take(n)), Ordering::Relaxed);
            }
        }
    }
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
use input_key::InputKey;
mod input_key;

#[cfg(test)]
mod input_setter_tests {
    use super::{IndexView, State, VertexView};

    #[test]
    fn actual_setters_preserve_only_unchanged_recorded_inputs() {
        let mut state = State::default();
        let vertex = VertexView { address: 0x1000, size: 64, stride: 16 };
        let index = IndexView { address: 0x2000, size: 64, format: 57 };
        state.set_vertex_buffers(3, &[vertex]);
        state.set_index_buffer(Some(&index));
        assert!(state.input_vertex.is_none());
        assert!(state.input_index.is_none());

        // Stand in for a complete input_buffers recording, not its D3D calls.
        let vertex_key = ((9, 2), 5, 6, 1 << 3);
        let index_key = ((9, 2), 5, 6, 0);
        state.input_vertex = Some(vertex_key);
        state.input_index = Some(index_key);
        state.set_vertex_buffers(3, &[vertex]);
        state.set_index_buffer(Some(&index));
        assert_eq!(state.input_vertex, Some(vertex_key));
        assert_eq!(state.input_index, Some(index_key));

        state.set_vertex_buffers(4, &[vertex]);
        assert_eq!(state.vertex[4], vertex);
        assert_eq!(state.input_vertex, Some(vertex_key));
        assert_ne!(state.input_vertex, Some(((9, 2), 5, 6, (1 << 3) | (1 << 4))));
        state.clear_vertex_buffers(4, 1);
        assert_eq!(state.vertex[4], VertexView::default());
        assert_eq!(state.input_vertex, Some(vertex_key));

        state.set_vertex_buffers(3, &[VertexView { stride: 32, ..vertex }]);
        assert!(state.input_vertex.is_none());
        assert_eq!(state.input_index, Some(index_key));
        state.set_index_buffer(Some(&IndexView { format: 42, ..index }));
        assert!(state.input_index.is_none());
        state.input_vertex = Some(vertex_key);
        state.clear_vertex_buffers(3, 1);
        assert!(state.input_vertex.is_none());
        state.set_index_buffer(None);
        assert_eq!(state.index, IndexView::default());
        assert!(state.input_index.is_none());
    }
}

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

type MemoEntry = (u64, u64, std::sync::Arc<crate::shadow::Shadow>);
type MemoSlot = Option<MemoEntry>;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::finds`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: [[MemoSlot; MEMO_SLOTS / 2]; 2],
    // Keep hot SRVs and indirect records displaced by another binding.
    // These extra ways share the exact same epoch and ownership as slots.
    displaced: [MemoSlot; 32],
    ranges: [Option<(crate::shadow::AnswerSpan, std::sync::Arc<crate::shadow::Shadow>)>; 8],
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    fn index(address: u64, len: u64) -> usize {
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (h >> 58) as usize % MEMO_SLOTS
    }

    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().flatten().chain(&mut self.displaced).for_each(|s| *s = None);
            self.ranges.fill_with(|| None);
            self.filled = 0;
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        // Bytes of the fed heap: its one copy, which every title buffer in
        // the heap answers with and no change replaces
        // (`crate::descriptor::host::fed_bytes`): no lookup, nothing kept.
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::finds();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed.clone());
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::finds();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            #[cfg(feature = "diagnostics")]
            let seq = if self.filled > 0 && frame == self.frame {
                let (latest, only) = crate::descriptor::stage::memo_invalidation(self.seq);
                MEMO_EMPTIED[usize::from(only)].fetch_add(1, Ordering::Relaxed);
                latest
            } else {
                seq
            };
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        let i = Self::index(address, len);
        let hot = matches!(asker, Asker::RootSrv | Asker::Indirect);
        let victim = i % self.displaced.len();
        let slot = &mut self.slots[i / (MEMO_SLOTS / 2)][i % (MEMO_SLOTS / 2)];
        let matches_key = |(a, l, _): &&MemoEntry| {
            *a == address && *l == len
        };
        let exact = slot.as_ref().filter(matches_key).or_else(|| {
            if hot { self.displaced[victim].as_ref().filter(matches_key) } else { None }
        });
        let hit = exact.map(|entry| &entry.2).or_else(|| {
            if !hot { return None }
            let end = address.checked_add(len.max(1))?;
            let at = self.ranges.iter().position(|slot| slot.as_ref().is_some_and(|(span, _)|
                span.starts.contains(&address) && end <= span.end))?;
            if crate::pieces::meets_reservation(address, end) { return None }
            self.ranges[..=at].rotate_right(1);
            self.ranges[0].as_ref().map(|(_, copy)| copy)
        });
        if let Some(shadow) = hit {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow.clone());
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let (found, span) = crate::shadow::find_with_span(address, len);
        if let Some(shadow) = &found {
            if hot && let Some(span) = span && shadow.owned() && span.starts.contains(&address) {
                self.ranges.rotate_right(1);
                self.ranges[0] = Some((span, shadow.clone()));
            }
            if let Some(old) = slot.replace((address, len, shadow.clone())) {
                self.displaced[victim] = Some(old);
            } else {
                self.filled += 1;
            }
        }
        found
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none, the count of `finds`: any change of it since
    /// empties the memo), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = if range.is_some() { crate::descriptor::stage::seq() } else { crate::descriptor::stage::finds() };
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// The tables' user-data dwords of a stage that reads its tables
    /// through lists, by root parameter ([`State::table_lists`]).
    made: Vec<(u8, u32)>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, where
    /// the stage reads each table's list, and the entries one table
    /// selects.
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
    /// [`State::stage_lists`]: byte-view entries that need a host view for
    /// this stage, half-view twins, and layout classes of half-view twins.
    viewed: Vec<(u32, ResourceType)>,
    twins: Vec<(u32, View, View)>,
    kinds: Vec<Option<ResourceType>>,
}

/// Reused scratch vectors borrowed from [`State::scratch`] across
/// [`State::stage_lists`].
struct StageListsScratch<'a> {
    words: &'a mut Vec<u32>,
    starts: &'a mut Vec<Placed>,
    selected: &'a mut Vec<u32>,
    viewed: &'a mut Vec<(u32, ResourceType)>,
    twins: &'a mut Vec<(u32, View, View)>,
    kinds: &'a mut Vec<Option<ResourceType>>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, made, addresses, constants, rtvs, words, starts, selected, viewed, twins, kinds } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
        viewed.reuse();
        twins.reuse();
        kinds.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_batch(&self.dynamic);
    }
}

fn retained_vec_payload_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity().saturating_mul(std::mem::size_of::<T>())
}

fn retained_map_payload_bytes<K, V>(values: &crate::host::FastMap<K, V>) -> usize {
    values
        .capacity()
        .saturating_mul(std::mem::size_of::<(K, V)>())
}

fn resolve_root_uav_slot<S: Clone, K: Eq + std::hash::Hash>(
    cache: &mut crate::host::FastMap<K, (u32, Option<S>, bool)>,
    key: K,
    address: Option<u64>,
    writes: bool,
    is_uploaded: impl Fn(&S) -> bool,
    build: impl FnOnce() -> Option<(u32, Option<S>)>,
) -> Option<(u32, Option<(u64, S)>)> {
    // A read-only bind may have cached an uploaded copy or a null slot for a
    // copy without UAV support. Rebuild on the first store.
    if let Some((index, shadow, writable)) = cache.get(&key)
        && (!writes || *writable)
    {
        return Some((*index, address.zip(shadow.clone())));
    }
    if writes && let Some(a) = address {
        // A sizeless root view uses the object containing its first byte.
        crate::bufobj::shader_writes(a, 1);
    }
    let (index, shadow) = build()?;
    let writable = writes || address.is_none() || shadow.as_ref().is_some_and(|s| !is_uploaded(s));
    cache.insert(key, (index, shadow.clone(), writable));
    Some((index, address.zip(shadow)))
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.mark_used();
        self.invalidate_fast_bind_all();
        self.memo.clear();
        self.promoted_places.clear();
        self.promoted_counts.flush();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            if self.const_at_cache_misses >= CONST_AT_CACHE_MISS_LIMIT {
                self.const_at_cache = crate::host::FastMap::default();
            }
            self.const_at_cache_misses = 0;
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        crate::descriptor::release_dynamic_batch(&self.dynamic);
        self.dynamic.clear();
        self.held.clear();
        self.root_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        self.table_slots.iter_mut().flatten().for_each(|s| s.built.reuse());
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.list_views.clear();
        if self.const_at_cache_misses >= CONST_AT_CACHE_MISS_LIMIT {
            self.const_at_cache = crate::host::FastMap::default();
        } else {
            crate::host::Reuse::reuse(&mut self.const_at_cache);
        }
        self.const_at_cache_misses = 0;
        self.tables_gone = true;
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// Whether this build was made by a stage that declares buffer stores.
    shader_stores: bool,
    /// Lazily scanned for replacement programs, valid until the words change.
    packed_shift: Option<bool>,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table, plus bitmask of resolved [`Lasts`] kinds still present
    /// and whether any slot appears multiple times in `entries`.
    owed: u32,
    has_lasts: u8,
    has_dups: bool,
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The bytes' slots of the list before, while a build reads them (kept for their room).
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    placed: u64,
    objects: u64,
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    built: Box<Built>,
}

/// Max capacity kept per vector inside a [`Built`] across list resets.
const BUILT_KEEP_BYTES: usize = 4 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

fn reuse_built_vec<T>(v: &mut Vec<T>) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > BUILT_KEEP_BYTES {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

const HAS_COUNTS: u8 = 1;
const HAS_OPENING: u8 = 2;
const HAS_DUP_OWED: u8 = 4;
const HAS_PLACED: u8 = 8;

impl Built {
    fn has_shift(&mut self) -> bool {
        *self.packed_shift.get_or_insert_with(|| has_packed_shift(&self.words))
    }

    /// A list built by a read-only stage cannot serve a later storing stage.
    fn store_compatible(&self, stores: bool) -> bool {
        !stores || self.shader_stores
    }

    /// Whether the list stands where [`State::stand`] is asked for it (the
    /// same test, for [`State::fast_bind_lists_idle`]): made, for a stage that
    /// stores or not, in the part of the title's list, the host list, the
    /// state's serial, the view heap and under the persistent table's writes.
    fn stands_at(&self, stores: bool, part: u64, list: u64, live: u64, heap: usize, writes: u64) -> bool {
        self.made
            && self.store_compatible(stores)
            && self.part == part
            && self.list == list
            && self.live == live
            && self.heap == heap
            && self.writes == writes
    }

    /// Whether a bind by a stage that reads the entries `bits` (by slot) and
    /// `picks` would leave [`State::stand`] with nothing to do: the list
    /// stands (`stands`, [`Built::stands_at`]), under the counts `now` (no
    /// staged slot to take again, no work owed again), and no entry the stage
    /// reads owes its work.
    fn idle_for(&self, stands: bool, now: Counts, bits: &[u64], picks: &[u32]) -> bool {
        stands && self.counts == now && (self.owed == 0 || !self.reads_owed(bits, picks))
    }

    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    fn reuse(&mut self) {
        self.made = false;
        self.prior = false;
        self.shader_stores = false;
        self.owed = 0;
        self.has_lasts = 0;
        self.has_dups = false;
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
    }

    fn estimated_payload_bytes(&self) -> usize {
        retained_vec_payload_bytes(&self.entries)
            .saturating_add(retained_vec_payload_bytes(&self.owing))
            .saturating_add(retained_vec_payload_bytes(&self.at))
            .saturating_add(retained_vec_payload_bytes(&self.words))
            .saturating_add(retained_vec_payload_bytes(&self.bytes))
            .saturating_add(retained_vec_payload_bytes(&self.records))
            .saturating_add(retained_vec_payload_bytes(&self.before_bytes))
            .saturating_add(retained_vec_payload_bytes(&self.found))
    }
}

impl SlotTable {
    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.built.reuse();
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
    Placed = 3,
}

impl Lasts {
    fn carry(entry: u32, emptied: bool, opened: bool, placed: bool) -> u32 {
        match Self::of(entry) {
            Self::Counts if emptied => entry | OWED,
            Self::Opening if opened => entry | OWED,
            Self::Placed if placed => entry | OWED,
            _ => entry,
        }
    }

    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            3 => Lasts::Placed,
            _ => Lasts::Counts,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// Packed 2-bit raw-view shift (`shift >> 2` for shifts `4, 8, 12`) in bits
/// `28..29` of a non-`BYTES_IN_HEAP` `t252` (`SLOT_TABLES`) word. Bit 31
/// (`BYTES_IN_HEAP` / `CONSTANTS_IN_HEAP`) is unchanged; bit 30 is always 0.
const PACKED_SHIFT_MASK: u32 = 0x3000_0000;
/// Host descriptor slot mask for a non-`BYTES_IN_HEAP` `t252` word (bits `0..27`).
const PACKED_SLOT_MASK: u32 = 0x0FFF_FFFF;

#[inline]
fn pack_shift_into_word(word: u32, shift: u32) -> u32 {
    if word & larp_shader::emit::BYTES_IN_HEAP != 0 {
        return word;
    }
    let slot = word & PACKED_SLOT_MASK;
    if shift != 0 && shift <= 12 && (shift & 3) == 0 {
        slot | ((shift >> 2) << 28)
    } else {
        slot
    }
}

#[inline]
fn pack_table_word(word: u32, host: &crate::descriptor::host::HostHeap) -> u32 {
    if word & larp_shader::emit::BYTES_IN_HEAP != 0 {
        return word;
    }
    let slot = word & PACKED_SLOT_MASK;
    pack_shift_into_word(slot, host.shift_of(slot))
}

#[inline]
fn table_word_slot(word: u32) -> u32 {
    debug_assert_eq!(word & larp_shader::emit::BYTES_IN_HEAP, 0);
    word & PACKED_SLOT_MASK
}

#[inline]
fn has_packed_shift(words: &[u32]) -> bool {
    words.iter().any(|&w| (w & larp_shader::emit::BYTES_IN_HEAP) == 0 && (w & PACKED_SHIFT_MASK) != 0)
}

#[inline]
fn strip_table_word_shift(word: u32) -> u32 {
    if word & larp_shader::emit::BYTES_IN_HEAP == 0 {
        word & PACKED_SLOT_MASK
    } else {
        word
    }
}

#[inline]
fn strip_table_words_shifts(words: &mut [u32]) {
    for w in words {
        *w = strip_table_word_shift(*w);
    }
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// While a staged placed view with no host object is marked ready.
    placed: Bits,
    placed_emptied: u64,
    placed_key: Option<(u64, u64, u64, u64)>,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy)]
enum Steady {
    Placed,
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Placed => Lasts::Placed,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.placed.clear();
        self.placed_emptied += 1;
        self.placed_key = None;
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            if kind != ResourceType::Srv {
                return None;
            }
            self.textures_now(list);
            if self.texture.test(n) {
                Some(Lasts::Counts)
            } else {
                self.placed.test(n).then_some(Lasts::Placed)
            }
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture | Steady::Placed => {
                self.textures_now(list);
                if matches!(steady, Steady::Placed) {
                    self.placed_key = Some(list.read_key());
                    self.placed.set(n);
                } else {
                    self.texture.set(n);
                }
            }
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        // A deferred buffer operation can expire unresolved placements
        // without changing any host texture's state.
        if self.placed_key.is_some_and(|key| key != list.read_key()) {
            self.placed_key = None;
            self.placed.clear();
            self.placed_emptied += 1;
        }
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;
/// Consecutive misses after which new unique views stop entering the cache.
const CONST_AT_CACHE_MISS_LIMIT: u16 = 2_048;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// Keep the copy on the card unless the same unwritten piece supplies
/// the whole view and the list has scratch memory for it.
fn piece_constants(list: &HostList, cursor: &mut crate::host::ScratchCursor, address: u64, size: u32) -> Option<Constants> {
    let (buffer, offset) = copy_piece_constants(address, size, || {
        let (buffer, offset, _, to) = cursor.view(list, u64::from(size))?;
        // SAFETY: the list owns these fresh scratch bytes until reset.
        let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
        Some(((buffer, offset), into))
    })?;
    Some(Constants::At(buffer.to_owned(), offset))
}

fn copy_piece_constants<'a, T>(
    address: u64,
    size: u32,
    scratch: impl FnOnce() -> Option<(T, &'a mut [u8])>,
) -> Option<T> {
    let (from, piece) = crate::pieces::readable_piece(address, u64::from(size), crate::pieces::Reader::Constants);
    let piece = piece?;
    // Scratch allocation can call D3D12. Recheck the owner after it returns.
    let Some((view, into)) = scratch() else {
        #[cfg(feature = "diagnostics")]
        crate::host::CARD_CONSTANTS[11].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let from = usize::try_from(from).ok()?;
    let len = size as usize;
    let into = into.get_mut(..len)?;
    // Hold the mapping before STATE, as for rectangle reads. A remap in
    // progress or a fault leaves the copy to the card.
    let mapped = crate::watch::title_memory_reading_now(from, len)?;
    piece.with_source(from, len, || {
        crate::safecopy::copy_known(from as *const u8, into.as_mut_ptr(), len).then_some(())
    })?;
    drop(mapped);
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(from, len);
    Some(view)
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// At this byte of a buffer of the host's, on a row of it with room for
    /// the view ([`constants_row`]): a raw view is made of them at a slot of
    /// the list's own.
    At(ID3D12Resource, u64),
    /// At a stable host-owned buffer offset: identical bindings can reuse a
    /// raw SRV slot for the lifetime of this command list.
    AtCached(ID3D12Resource, u64),
}

/// The bytes a table's constants in a card buffer have to lie on to be read
/// where they are: 16, the console's own rule for a constant view, unless
/// `LARP_CONSTANTS_ANY_ROW=0` asks for 256 as before. The translated
/// programs read a table's constants through a raw view
/// (`HostHeap::raw_at`, on any 16 bytes of a buffer), not through a
/// constant view, so D3D12's 256 bytes for those do not bind them; constants
/// off 256 bytes were copied on the card for every list that read them.
///
/// A piece's buffer keeps 256 (`pieces`): off them its constants are read
/// from the piece's system copy ([`piece_constants`]). So does a view of
/// `size` bytes at `offset` of the buffer that ends past the first 4 GiB: not
/// every device shows one there (`byteviews`), and the copy on the card can
/// be read on all of them.
fn constants_row(pieces: bool, offset: Option<u64>, size: u32) -> u64 {
    static ANY_ROW: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| larp_core::switch::asked("LARP_CONSTANTS_ANY_ROW").unwrap_or(true));
    constants_row_of(*ANY_ROW, pieces, offset, size)
}

/// [`constants_row`], with what the switch says.
fn constants_row_of(any_row: bool, pieces: bool, offset: Option<u64>, size: u32) -> u64 {
    let len = u64::from(size).next_multiple_of(256);
    let shown = offset.is_none_or(|at| crate::byteviews::shown_everywhere(at, len));
    if any_row && !pieces && shown { 16 } else { 256 }
}

/// Why a table's constants of `size` bytes cannot be read where they lie in
/// a card buffer, at host address `gpu`, `offset` bytes into the buffer's
/// own (none: not in them) with `room` bytes to its end; or that offset,
/// where they can: on a row of `row` bytes ([`constants_row`]) with room for
/// the view, which is made to the next 256 bytes.
fn constants_in_place(row: u64, gpu: u64, offset: Option<u64>, room: u64, size: u32) -> Result<u64, InPlace> {
    if !gpu.is_multiple_of(row) {
        return Err(InPlace::OffRow);
    }
    if room < u64::from(size).next_multiple_of(256) {
        return Err(InPlace::NoRoom);
    }
    offset.filter(|at| at.is_multiple_of(row)).ok_or(InPlace::OffOwnRow)
}

/// See [`constants_in_place`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InPlace {
    /// Not on a row of the host buffer.
    OffRow,
    /// No room for the view in the host buffer.
    NoRoom,
    /// Not on a row of the host buffer's own bytes.
    OffOwnRow,
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
fn table_constants(
    list: &HostList,
    cursor: &mut crate::host::ScratchCursor,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    address: u64,
    size: u32,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            #[cfg(feature = "diagnostics")]
            crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on a row with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        let row = constants_row(shadow.pieces_buffer(), shadow.offset_in(address), size);
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(row))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::AtCached(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On a row with the
    // view's room ([`constants_row`]) they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let mut on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        #[cfg(not(feature = "diagnostics"))]
        let _ = which;
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let offset = shadow.offset_in(address);
        let row = constants_row(shadow.pieces_buffer(), offset, size);
        let place = constants_in_place(row, gpu, offset, shadow.room(address), size);
        let reason = if place == Err(InPlace::OffRow) {
            #[cfg(feature = "diagnostics")]
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS[7].fetch_add(1, Ordering::Relaxed);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                #[cfg(feature = "diagnostics")]
                crate::host::CARD_CONSTANTS[8].fetch_add(1, Ordering::Relaxed);
                if let Some(at) = piece_constants(list, cursor, address, size) {
                    #[cfg(feature = "diagnostics")]
                    crate::host::CARD_CONSTANTS[9].fetch_add(1, Ordering::Relaxed);
                    return Some(at);
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which + 1].fetch_add(1, Ordering::Relaxed);
            "not on a row of the host buffer"
        } else if place == Err(InPlace::NoRoom) {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which + 2].fetch_add(1, Ordering::Relaxed);
            "no room for the view in the host buffer"
        } else if let Ok(offset) = place {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
            return Some(Constants::AtCached(shadow.buffer.clone(), offset));
        } else {
            "not on a row of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        let (start, len) = shadow.span();
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        if named.len() < 32 && !named.contains(&(address >> 16)) {
            named.push(address >> 16);
            tracing::debug!(
                "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                 the copy of {start:#x}+{len:#x}",
                address - start,
            );
        }
        drop(named);
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    let len = u64::from(size);
    let card = if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, len))
        && let Some(shadow) = memo.find(address, len, Asker::Constants)
        && shadow.owned()
    {
        on_card(&shadow, 3)
    } else {
        None
    };
    constants_or_fill(list, address, len, crate::host::StepFrom::FillTable, card, || {
        if crate::regions::touches_owned(address as usize, size as usize) {
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
        }
        let (buffer, offset, _, to) = cursor.view(list, len)?;
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_FILLED, 1);
        Some((Constants::At(buffer.to_owned(), offset), to))
    })
}

/// A deferred fill remembers only the system pointer. Never queue one for
/// a piece, even if the shadow lookup or the copy on the card failed.
fn constants_or_fill<T>(
    list: &HostList,
    address: u64,
    len: u64,
    from: crate::host::StepFrom,
    card: Option<T>,
    scratch: impl FnOnce() -> Option<(T, *mut u8)>,
) -> Option<T> {
    if card.is_some() || crate::pieces::holds(address, len) {
        return card;
    }
    let (view, to) = scratch()?;
    list.defer_fill(to, address as *const u8, len as usize, from);
    Some(view)
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

/// Draws recorded on the host GPU so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// One list's draws, dispatches and drops since its last close, added into
/// the totals ([`drawn`], [`dispatched`], [`take_dropped`]) when it closes.
/// Totals bumped on every draw would be one cache line that every recording
/// thread pulls back and forth; a list's own counts sit on a line of their
/// own that only its recording thread writes.
///
/// A D3D12 list is not free-threaded: one thread records it at a time, and
/// whatever hands it to another thread orders the two. So a bump is a load
/// and a store, not a locked add: no two bumps of one list overlap.
///
/// What a reader of the totals sees: a list's counts at its first reading
/// after the list's close, none before. A list is closed before it is
/// submitted, so at a present the totals hold every list submitted for that
/// frame. A reader on a timer (the frame line, the profiler's plots) can
/// read while a list is still being recorded and then counts it one reading
/// later. No count is lost or counted twice: sums over readings are exact.
#[repr(align(64))]
pub(crate) struct ListDrawCounts {
    drawn: AtomicU64,
    dispatched: AtomicU64,
    dropped: AtomicU64,
}

impl ListDrawCounts {
    pub(crate) const fn new() -> Self {
        Self { drawn: AtomicU64::new(0), dispatched: AtomicU64::new(0), dropped: AtomicU64::new(0) }
    }

    /// Bumps a counter only the list's recording thread writes.
    #[inline]
    fn bump(counter: &AtomicU64) {
        counter.store(counter.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    }

    /// A draw (or mesh dispatch) run on the host.
    #[inline]
    pub(crate) fn drew(&self) {
        Self::bump(&self.drawn);
    }

    /// A dispatch run on the host.
    #[inline]
    pub(crate) fn dispatched(&self) {
        Self::bump(&self.dispatched);
    }

    /// A draw, mesh dispatch or dispatch recorded but not run on the host.
    #[inline]
    pub(crate) fn dropped(&self) {
        Self::bump(&self.dropped);
    }

    /// The counts since the last take (drawn, dispatched, dropped), zeroed.
    fn take(&self) -> [u64; 3] {
        [&self.drawn, &self.dispatched, &self.dropped].map(|c| c.swap(0, Ordering::Relaxed))
    }

    /// Adds the counts into `totals` (drawn, dispatched, dropped) and zeroes them.
    fn flush_into(&self, totals: [&AtomicU64; 3]) {
        for (total, n) in totals.into_iter().zip(self.take()) {
            if n != 0 {
                total.fetch_add(n, Ordering::Relaxed);
            }
        }
    }

    /// Adds the counts into the totals and zeroes them: at the list's close,
    /// on the thread that closes it, and when the list is dropped.
    pub(crate) fn flush(&self) {
        self.flush_into([&DRAWN, &DISPATCHED, &DROPPED]);
    }
}

impl Drop for ListDrawCounts {
    /// A list dropped with counts not yet flushed (never closed since its
    /// last draws) still has them in the totals.
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod list_draw_counts_tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::ListDrawCounts;

    fn totals() -> [AtomicU64; 3] {
        [const { AtomicU64::new(0) }; 3]
    }

    fn read(t: &[AtomicU64; 3]) -> [u64; 3] {
        t.each_ref().map(|c| c.load(Ordering::Relaxed))
    }

    #[test]
    fn list_draws_reach_the_total_at_close() {
        let t = totals();
        let list = ListDrawCounts::new();
        for _ in 0..5 {
            list.drew();
        }
        for _ in 0..3 {
            list.dispatched();
        }
        list.dropped();
        list.dropped();
        // Nothing reaches the totals before the close.
        assert_eq!(read(&t), [0, 0, 0]);
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "drawn, dispatched, dropped after the first close");
        // A second close with nothing new adds nothing; a reused list adds
        // only what it recorded since.
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "a close with no new draws adds nothing");
        list.drew();
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [6, 3, 2], "only the draws since the last close are added");
    }

    #[test]
    fn lists_closed_on_many_threads_sum_to_every_draw() {
        const THREADS: u64 = 8;
        const DRAWS: u64 = 10_000;
        let t = totals();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let list = ListDrawCounts::new();
                    for i in 0..DRAWS {
                        list.drew();
                        if i % 10 == 0 {
                            list.dropped();
                        }
                    }
                    list.flush_into(t.each_ref());
                });
            }
        });
        assert_eq!(read(&t), [THREADS * DRAWS, 0, THREADS * DRAWS / 10]);
    }

    /// Shared total bumped by every thread per draw against a per-list count
    /// flushed once at close. Run:
    /// `cargo test --release -p larp-gpu list_draw_counts_throughput -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark: run with --release --ignored --nocapture"]
    fn list_draw_counts_throughput() {
        use std::hint::black_box;
        use std::time::Instant;
        const THREADS: usize = 8;
        const DRAWS: u64 = 20_000_000;
        let shared = AtomicU64::new(0);
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    for _ in 0..DRAWS {
                        black_box(&shared).fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        let shared_ms = start.elapsed().as_secs_f64() * 1e3;
        assert_eq!(shared.load(Ordering::Relaxed), THREADS as u64 * DRAWS);

        let t = totals();
        let start = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let list = ListDrawCounts::new();
                    for _ in 0..DRAWS {
                        black_box(&list).drew();
                    }
                    list.flush_into(t.each_ref());
                });
            }
        });
        let list_ms = start.elapsed().as_secs_f64() * 1e3;
        assert_eq!(read(&t)[0], THREADS as u64 * DRAWS);
        let per = |ms: f64| ms * 1e6 / (THREADS as f64 * DRAWS as f64);
        println!(
            "{THREADS} threads x {DRAWS} draws: shared atomic {shared_ms:.1} ms ({:.2} ns/draw), \
             per-list counts {list_ms:.1} ms ({:.2} ns/draw), {:.1}x",
            per(shared_ms),
            per(list_ms),
            shared_ms / list_ms
        );
    }
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root UAV's dynamic slot, the copy it shows and whether a shader
/// that stores can reuse it (including a null made for such a shader).
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>, bool);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Memos ([`Memo`]) emptied within a frame by a change of a buffer or of loose memory, and by
/// changes of textures alone (none with `LARP_BUFFER_MEMO=1`).
#[cfg(feature = "diagnostics")]
static MEMO_EMPTIED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Actual IASetVertexBuffers and IASetIndexBuffer calls in input_buffers.
#[cfg(feature = "diagnostics")]
static INPUT_RECORD_CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
    let calls = |k: usize| INPUT_RECORD_CALLS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "input_buffers IASet calls per frame: vertex {:.0}, index {:.0}",
        calls(0), calls(1)
    );
    let m = |k: usize| MEMO_EMPTIED[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "buffers found by address, kept by a list's draws: emptied within a frame by a change of a buffer {:.1} a \
         frame, by changes of textures alone {:.1}",
        m(0),
        m(1)
    );
}
#[cfg(feature = "diagnostics")]
static HEAP_DECISIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed (those
/// it held as a set, `LARP_H3_HELD_SET`, among them).
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Full passes since the last report: first pass, then overflows of the
/// copy and release logs on subsequent passes (both can overflow together).
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_FULL_PASSES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// The switch of the heap pass's set of held copies ([`Picks::pass_copies`]).
const HELD_SET: &str = "LARP_H3_HELD_SET";

/// [`HELD_SET`], read once ([`held_set_reading`]).
fn held_set_switch() -> (bool, bool) {
    static READ: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *READ.get_or_init(|| {
        let (on, said) = held_set_reading(std::env::var_os(HELD_SET).as_deref());
        if on {
            tracing::info!("perf: the heap pass's held copies go to its list as one object ({HELD_SET})");
        }
        (on, said)
    })
}

/// What a value of [`HELD_SET`] asks: whether a pass has its list hold the
/// copies it only holds as one object ([`Picks::pass_copies`]; off when
/// unset), and whether it is a switch word at all. A run that sets it to
/// either word says the pass's figures in every build ([`held_set_line`]),
/// so that one build measures both paths.
fn held_set_reading(value: Option<&std::ffi::OsStr>) -> (bool, bool) {
    let asked = larp_core::switch::asked_in(HELD_SET, value);
    (asked == Some(true), asked.is_some())
}

/// Since the last [`held_set_line`], in a run that sets [`HELD_SET`]: the
/// passes, their microseconds, the sets of held copies made anew
/// ([`Picks::held_set`]) and the copies the passes' lists held as a set.
/// Passes run one at a time, so one thread writes them.
static HELD_SET_PASSES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The line of a run that sets [`HELD_SET`], to either word, over the
/// `frames` since the last one (`crate::host`'s line every 5 s).
pub(crate) fn held_set_line(frames: f64) {
    let (on, said) = held_set_switch();
    if !said {
        return;
    }
    let [passes, micros, made, held]: [f64; 4] =
        std::array::from_fn(|i| HELD_SET_PASSES[i].swap(0, Ordering::Relaxed) as f64);
    let frames = frames.max(1.0);
    tracing::info!(
        "heap pass ({HELD_SET} {}), per frame: {:.2} passes, {:.3} ms, {:.2} sets of held copies made anew; \
         {:.0} copies a pass's list held as a set",
        if on { "on" } else { "off" },
        passes / frames,
        micros / 1e3 / frames,
        made / frames,
        held / passes.max(1.0),
    );
}

/// What a pass needs of a host copy its slots' views read ([`Picks`]).
trait PickedCopy {
    /// Whether the pass only has its list hold the copy
    /// (`crate::shadow::Shadow::only_held`), with nothing of it to bring up
    /// to date and nothing noted of the range it reads: the ends of its span
    /// are then read by nobody.
    fn held_whole(&self) -> bool;
    /// The buffer object a copy only held is the copy of, if it is one's
    /// (`crate::bufobj`): a list that holds the copy notes its use of the
    /// object while a write lock on it is open.
    fn held_object(&self) -> Option<&std::sync::Arc<crate::bufobj::Object>>;
    /// The identity of its card buffer, as a submission names buffers
    /// (`crate::host::HeldSet`).
    fn card_buffer(&self) -> usize;
}

impl PickedCopy for crate::shadow::Shadow {
    fn held_whole(&self) -> bool {
        // The list notes the range it reads of the fed heap at every hold
        // (`Shadow::owned_use`, `HostList::fed_view`), and a diagnostics
        // build that of every copy: those are held one by one.
        cfg!(not(feature = "diagnostics")) && self.only_held() && !self.fed()
    }

    fn held_object(&self) -> Option<&std::sync::Arc<crate::bufobj::Object>> {
        self.object()
    }

    fn card_buffer(&self) -> usize {
        self.buffer.as_raw() as usize
    }
}

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked<T = crate::shadow::Shadow> {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<T>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// Loose windows depend on adjacent takes even while no copy is available.
    window: bool,
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

/// Joined once per pass, separately so ordinary writes only meet exact watches.
struct JoinedChanges {
    ranges: Vec<(u64, u64)>,
    taken: Vec<(u64, u64)>,
}

impl JoinedChanges {
    fn new(changes: crate::descriptor::stage::Changes) -> Self {
        Self { ranges: joined(changes.ranges), taken: joined(changes.taken) }
    }

    fn names(&self, watch: (u64, u64), window: bool) -> bool {
        meets(&self.ranges, watch)
            || (window && !self.taken.is_empty() && meets(&self.taken, crate::shadow::window_watch(watch)))
    }
}

impl<T> Picked<T> {
    fn same(&self, other: &Self) -> bool {
        self.window == other.window
            && self.entry == other.entry
            && self.watch == other.watch
            && match (&self.copy, &other.copy) {
                (None, None) => true,
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.0, &b.0) && a.1 == b.1 && a.2 == b.2,
                _ => false,
            }
    }
}

/// Title ranges, each with the slot that watches it, apart by size: level
/// `n` holds those shorter than its blocks of 2^([`BySize::SMALL`] + n)
/// bytes, by the block they start in. A range that reaches a change starts
/// less than a block before it, so a change looks in few blocks of a level.
#[derive(Default)]
struct BySize(Vec<crate::host::FastMap<u64, std::collections::BTreeSet<(u64, u64, u32)>>>);

impl BySize {
    const SMALL: u32 = 16;

    fn level((start, end): (u64, u64)) -> usize {
        (u64::BITS - end.saturating_sub(start).leading_zeros()).saturating_sub(Self::SMALL) as usize
    }

    /// The block of `level` that holds `at`.
    fn block(level: usize, at: u64) -> u64 {
        // (The last level's one block is the whole address space.)
        at.checked_shr(Self::SMALL + level as u32).unwrap_or(0)
    }

    fn insert(&mut self, watch: (u64, u64), slot: u32) {
        let level = Self::level(watch);
        if self.0.len() <= level {
            self.0.resize_with(level + 1, Default::default);
        }
        self.0[level].entry(Self::block(level, watch.0)).or_default().insert((watch.0, watch.1, slot));
    }

    fn remove(&mut self, watch: (u64, u64), slot: u32) {
        use std::collections::hash_map::Entry;
        let level = Self::level(watch);
        if let Some(blocks) = self.0.get_mut(level)
            && let Entry::Occupied(mut block) = blocks.entry(Self::block(level, watch.0))
        {
            block.get_mut().remove(&(watch.0, watch.1, slot));
            if block.get().is_empty() {
                block.remove();
            }
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.0.iter().all(|blocks| blocks.is_empty())
    }

    /// `look` at every range that can meet one of `changes`, each once; some
    /// meet none. The changes are in order by their starts and by their ends
    /// (they may overlap). Where they span more blocks of a level than have
    /// ranges, the level is walked whole: many or large changes cost no more
    /// than a look at every range.
    fn near(&self, changes: impl Iterator<Item = (u64, u64)> + Clone, mut look: impl FnMut((u64, u64), u32)) {
        for (level, blocks) in self.0.iter().enumerate() {
            if blocks.is_empty() {
                continue;
            }
            // (Saturating: bounds of a search, never an address that is read.)
            let reach = 1u64.checked_shl(Self::SMALL + level as u32).map_or(u64::MAX, |size| size - 1);
            // The first and last start each change looks at. A start belongs
            // to the first change that ends past it: if any change meets the
            // range, that one does.
            let mut from = 0;
            let starts = changes.clone().filter_map(move |(lo, hi)| {
                let first = from.max(lo.saturating_sub(reach));
                from = from.max(hi);
                // No change ends past the last address: a range that starts
                // there belongs to the change that ends at it.
                (first < hi).then(|| (first, if hi == u64::MAX { hi } else { hi - 1 }))
            });
            let mut spanned = 0u64;
            let walk = starts.clone().any(|(first, last)| {
                spanned = spanned.saturating_add(Self::block(level, last) - Self::block(level, first)).saturating_add(1);
                spanned >= blocks.len() as u64
            });
            if walk {
                blocks.values().flatten().for_each(|&(start, end, slot)| look((start, end), slot));
                continue;
            }
            for (first, last) in starts {
                for block in Self::block(level, first)..=Self::block(level, last) {
                    let Some(watches) = blocks.get(&block) else { continue };
                    for &(start, end, slot) in watches.range((first, 0, 0)..=(last, u64::MAX, u32::MAX)) {
                        look((start, end), slot);
                    }
                }
            }
        }
    }
}

/// What the slots of [`Picks`] watch: the slots whose loose window adjacent
/// takes can move ([`Picked::window`]) apart from the others.
#[derive(Default)]
struct Watches {
    exact: BySize,
    windows: BySize,
}

impl Watches {
    fn of(&mut self, window: bool) -> &mut BySize {
        if window { &mut self.windows } else { &mut self.exact }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.windows.is_empty()
    }

    /// Adds to `slots` the slots whose watch `changes` names
    /// ([`JoinedChanges::names`]), each once.
    fn named(&self, slots: &mut Vec<u32>, changes: &JoinedChanges) {
        let ranges = &changes.ranges;
        for watches in [&self.exact, &self.windows] {
            watches.near(ranges.iter().copied(), |watch, slot| {
                if meets(ranges, watch) {
                    slots.push(slot);
                }
            });
        }
        // A take anywhere in a watch's windows names it: those to look at meet
        // the windows around the take.
        let around = changes.taken.iter().map(|&range| crate::shadow::window_watch(range));
        self.windows.near(around, |watch, slot| {
            // (Those the ranges name are among `slots` already.)
            if !meets(ranges, watch) && changes.names(watch, true) {
                slots.push(slot);
            }
        });
    }
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
struct Picks<T = crate::shadow::Shadow> {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked<T>>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots by the memory they watch.
    by_watch: Watches,
    /// Backing changes blocked by an earlier list, distinct from title writes.
    retry: Vec<u32>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: Spans<T>,
    /// The slots whose view reads a copy.
    views: u32,
    /// What is kept of `spans` between the changes of them.
    kept: Kept<T>,
}

impl<T> Default for Picks<T> {
    fn default() -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: Default::default(),
            by_entry: Default::default(),
            by_watch: Default::default(),
            retry: Vec::new(),
            spans: Default::default(),
            views: 0,
            kept: Default::default(),
        }
    }
}

/// Until a second distinct view arrives the cached bounds are the only
/// endpoints. Keep their multiplicity without allocating two trees.
enum SpanCounts {
    Same(u32),
    Distinct {
        starts: std::collections::BTreeMap<u64, u32>,
        ends: std::collections::BTreeMap<u64, u32>,
    },
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span<T = crate::shadow::Shadow> {
    shadow: std::sync::Arc<T>,
    /// [`PickedCopy::held_whole`], asked once: a walk of the spans reads no
    /// copy for it.
    held: bool,
    counts: SpanCounts,
    min_from: u64,
    max_to: u64,
}

impl<T> Span<T> {
    fn covers(&self) -> (u64, u64) {
        (self.min_from, self.max_to)
    }

    /// What changed of the span, which covered `before`.
    fn moved(&self, before: (u64, u64)) -> Change {
        if self.covers() == before { Change::Nothing } else { Change::Moved { held: self.held } }
    }

    fn add(&mut self, from: u64, to: u64) {
        let same = (from, to) == self.covers();
        if let SpanCounts::Same(n) = &mut self.counts {
            if same {
                *n += 1;
                return;
            }
            self.counts = SpanCounts::Distinct {
                starts: [(self.min_from, *n)].into(),
                ends: [(self.max_to, *n)].into(),
            };
        }
        if let SpanCounts::Distinct { starts, ends } = &mut self.counts {
            *starts.entry(from).or_default() += 1;
            *ends.entry(to).or_default() += 1;
        }
        self.min_from = self.min_from.min(from);
        self.max_to = self.max_to.max(to);
    }

    /// Whether the last view left. Only look up a new bound when the
    /// outermost goes. Keep promoted trees until the span leaves the map.
    fn remove(&mut self, from: u64, to: u64) -> bool {
        let (starts, ends) = match &mut self.counts {
            SpanCounts::Same(n) => {
                debug_assert_eq!((self.min_from, self.max_to), (from, to));
                *n -= 1;
                return *n == 0;
            }
            SpanCounts::Distinct { starts, ends } => (starts, ends),
        };
        if Self::uncount(starts, from)
            && from == self.min_from
            && let Some((&next, _)) = starts.first_key_value()
        {
            self.min_from = next;
        }
        if Self::uncount(ends, to)
            && to == self.max_to
            && let Some((&next, _)) = ends.last_key_value()
        {
            self.max_to = next;
        }
        starts.is_empty()
    }

    /// One view fewer has an end at `at`; whether none has now.
    fn uncount(ends: &mut std::collections::BTreeMap<u64, u32>, at: u64) -> bool {
        let Some(n) = ends.get_mut(&at) else { return false };
        *n -= 1;
        let none = *n == 0;
        if none {
            ends.remove(&at);
        }
        none
    }
}

/// By the address of the copy ([`Picks::spans`]).
type Spans<T> = crate::host::FastMap<usize, Span<T>>;

/// What a view coming or going changed of its copy's span, for what is kept
/// of the spans ([`Kept::changed`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Nothing,
    /// An outer end of the span moved; `held`, the span's.
    Moved { held: bool },
    /// The copy came or went; `held`, the span's.
    CameOrWent { held: bool },
}

/// What is kept of a heap's spans from pass to pass, each made anew when
/// asked for after a change of what it holds.
struct Kept<T> {
    /// `(shadow, min_from, max_to)` of every span. A pass already using the
    /// old slice owns its own reference.
    published: Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
    /// With [`HELD_SET`], in `published`'s place: the same of the spans
    /// whose copy a pass brings up to date (those not
    /// [`PickedCopy::held_whole`]).
    mirrored: Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
    /// With [`HELD_SET`]: the other spans' copies as the one object a pass's
    /// list holds ([`Picks::held_set`]). It goes with the heap's entry
    /// ([`forget_heap_at`]): no set outlives the picks it was made from but
    /// in the lists that hold it.
    held_set: Option<std::sync::Arc<crate::host::HeldSet<T>>>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self { published: None, mirrored: None, held_set: None }
    }
}

impl<T> Kept<T> {
    /// Drops what `change` made stale: told by the change itself, never by
    /// comparing two snapshots.
    fn changed(&mut self, change: Change) {
        match change {
            Change::Nothing => return,
            // (A set holds whole copies: the ends of their spans are not in it.)
            Change::Moved { held: true } => {}
            Change::CameOrWent { held: true } => self.held_set = None,
            Change::Moved { held: false } | Change::CameOrWent { held: false } => self.mirrored = None,
        }
        self.published = None;
    }
}

/// One more view reads `[from, to)` of `shadow`: what that changed.
fn join_span<T: PickedCopy>(spans: &mut Spans<T>, (shadow, from, to): &(std::sync::Arc<T>, u64, u64)) -> Change {
    use std::collections::hash_map::Entry;
    match spans.entry(std::sync::Arc::as_ptr(shadow) as usize) {
        Entry::Occupied(span) => {
            let span = span.into_mut();
            let before = span.covers();
            span.add(*from, *to);
            span.moved(before)
        }
        Entry::Vacant(none) => {
            let held = shadow.held_whole();
            none.insert(Span {
                shadow: shadow.clone(),
                held,
                counts: SpanCounts::Same(1),
                min_from: *from,
                max_to: *to,
            });
            Change::CameOrWent { held }
        }
    }
}

/// One view of `[from, to)` of `shadow` fewer; as [`join_span`].
fn leave_span<T>(spans: &mut Spans<T>, (shadow, from, to): &(std::sync::Arc<T>, u64, u64)) -> Change {
    let key = std::sync::Arc::as_ptr(shadow) as usize;
    let Some(span) = spans.get_mut(&key) else { return Change::Nothing };
    let before = span.covers();
    if span.remove(*from, *to) {
        let held = span.held;
        spans.remove(&key);
        return Change::CameOrWent { held };
    }
    span.moved(before)
}

/// Returns true when a heap-pass slot was NOT written since the last pass,
/// its previously watched range `[watch.0, watch.1)` now overlaps a GPU-owned
/// (`taken`) buffer (e.g. a newly sized UAV buffer after a renderer reset,
/// #3064), and no registered buffer covers that range. Skipping `host.mirror`
/// and `buffer_copy_watched` for such untouched pre-reset slots avoids
/// creating/refreshing stale 4 MiB loose windows over GPU-owned memory; if the
/// title writes the slot again (`was_written == true`), it mirrors normally.
pub(crate) fn should_skip_stale_taken_slot(
    was_written: bool,
    watch: (u64, u64),
    touches_taken: impl FnOnce() -> bool,
    has_registered: impl FnOnce() -> bool,
) -> bool {
    if was_written || watch.1 <= watch.0 {
        return false;
    }
    touches_taken() && !has_registered()
}

#[cfg(test)]
mod promoted_hardware_test;

#[cfg(test)]
mod stale_taken_slot_tests {
    use super::{Picked, Picks, should_skip_stale_taken_slot};
    use std::sync::Arc;

    include!("draw/input_key_host_tests.rs");

    #[test]
    fn skips_untouched_slot_overlapping_taken_without_registered_buffer() {
        assert!(should_skip_stale_taken_slot(false, (0x1000, 0x2000), || true, || false));
    }

    #[test]
    fn preserves_actively_written_slot_without_checking_taken() {
        let mut checked_taken = false;
        let mut checked_reg = false;
        let skip = should_skip_stale_taken_slot(
            true,
            (0x1000, 0x2000),
            || {
                checked_taken = true;
                true
            },
            || {
                checked_reg = true;
                false
            },
        );
        assert!(!skip);
        assert!(!checked_taken);
        assert!(!checked_reg);
    }

    #[test]
    fn preserves_slot_when_registered_buffer_covers_range() {
        assert!(!should_skip_stale_taken_slot(false, (0x1000, 0x2000), || true, || true));
    }

    #[test]
    fn preserves_slot_when_range_does_not_touch_taken_without_locking_buffers() {
        let mut checked_reg = false;
        let skip = should_skip_stale_taken_slot(
            false,
            (0x1000, 0x2000),
            || false,
            || {
                checked_reg = true;
                false
            },
        );
        assert!(!skip);
        assert!(!checked_reg);
    }

    #[test]
    fn skipped_slot_keeps_its_watch_without_retaining_a_copy_and_rechecks_on_rewrite_or_registration() {
        let mut picks = Picks::<u32>::default();
        let watch = (0x3000, 0x4000);
        picks.update(7, Some(Picked { window: false, copy: Some((Arc::new(1), watch.0, watch.1)), watch, entry: None }));
        assert_eq!(picks.published_spans().len(), 1);
        for _ in 0..2 {
            assert!(picks.defer_taken(7, false, |from, to| (from, to) == watch, |_, _| false, || unreachable!()));
            assert!(picks.published_spans().is_empty());
            assert_eq!(picks.views, 0);
            assert_eq!(picks.slots[&7].watch, watch);
        }
        assert!(!picks.defer_taken(7, true, |_, _| unreachable!(), |_, _| unreachable!(), || unreachable!()));
        assert!(!picks.defer_taken(7, false, |_, _| true, |_, _| true, || unreachable!()));
    }

    #[test]
    fn table_backed_placed_slot_defers_only_while_the_record_still_names_a_live_placed_buffer() {
        let watch = (0x3000, 0x4000);
        let mut picks = Picks::<u32>::default();
        picks.update(7, Some(Picked { window: false, copy: None, watch, entry: Some(4) }));
        assert!(picks.by_entry.contains(&(4, 7)));
        assert!(picks.defer_taken(7, false, |_, _| true, |_, _| false, || true));
        assert!(!picks.defer_taken(7, false, |_, _| true, |_, _| false, || false));
        picks.update(7, None);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    // The address map, heap cache and incremental change log are process-wide.
    fn isolated(name: &str) -> bool {
        const CHILD: &str = "LARP_TEST_HEAP_WATCH_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", &format!("draw::stale_taken_slot_tests::{name}"), "--include-ignored", "--nocapture"])
            .env(CHILD, name)
            .output()
            .expect("the test binary started again");
        let report = String::from_utf8_lossy(&out.stdout);
        // libtest captures eprintln! from a successful parent. Surface hardware
        // skips even when the caller runs the ignored tests without --nocapture.
        let notes = String::from_utf8_lossy(&out.stderr);
        if notes.lines().any(|line| line.starts_with("SKIPPED:")) {
            use std::io::Write;
            let _ = std::io::stderr().write_all(&out.stderr);
        } else {
            eprint!("{notes}");
        }
        assert!(
            out.status.success() && report.contains("test result: ok. 1 passed;"),
            "{report}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        false
    }

    fn hardware() -> Option<&'static crate::host::Host> {
        use windows::Win32::Graphics::Dxgi::*;
        let host = crate::host::host()?;
        // SAFETY: the live device supplies the adapter LUID. The factory
        // and adapter stay alive through their COM calls.
        let desc = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?
                .EnumAdapterByLuid::<IDXGIAdapter3>(host.device.GetAdapterLuid()).ok()?
                .GetDesc1().ok()?
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            return None;
        }
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        eprintln!("D3D12 hardware: {}", String::from_utf16_lossy(&desc.Description[..end]));
        Some(host)
    }

    #[test]
    fn draw_bind_tests_placed_uav_first_store_rebuilds_table_words() {
        use super::{Built, Counts, Described, Reads, ResourceType, STORES, State};
        if !isolated("draw_bind_tests_placed_uav_first_store_rebuilds_table_words") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for table binding");
            return;
        };
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().expect("view heap");
        let key = std::ptr::from_ref(&*heap) as usize;
        let list = device.new_list().expect("open list");
        let mut state = State::default();
        let live = state.live.begin();
        state.seen.begin(&list, live);
        // One transient UAV run, entry zero, over a structured buffer.
        let mut layout = [0u8; 28];
        layout[8] = 1;
        layout[13] = 1;
        let described = Described::Transient(layout.as_ptr() as u64);
        let reads = Reads { named: &[Some(ResourceType::Uav)], bits: &[1], picks: &[] };
        let data = Box::new([[0u32; 512]; 5]);
        for (i, bytes) in data.iter().enumerate() {
            let at = bytes.as_ptr() as usize;
            let addr = at as u64;
            let _guard = crate::bufobj::TestUploaded::register(at, 2048);
            let object = crate::bufobj::at(at).unwrap();
            crate::shadow::register_object(object.clone());
            let slot = i as u32;
            let handle = heap.handle(slot).unwrap();
            let resource = [1, 0, 0, 0, 2048, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
            let mut desc = [0, 1, 0, 0, 512, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            desc[10] = addr as u32;
            desc[11] = (addr >> 32) as u32;
            crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &desc, handle);
            assert!(crate::bufobj::in_one(at, 2048), "unused UAV evicted");
            let upload = crate::shadow::find(addr, 2048).unwrap();
            assert!(upload.uploaded());
            if i == 2 {
                // Out-of-heap table_entry mirrors the same title slot twice.
                host.mirror(slot, handle, true).unwrap();
                assert_eq!(host.kept_by(slot).as_ref(), Some(&upload.buffer));
                assert!(crate::bufobj::in_one(at, 2048));
                STORES.set(true);
                host.mirror(slot, handle, true).unwrap();
                STORES.set(false);
                assert!(!crate::bufobj::in_one(at, 2048));
                assert_eq!(host.kept_by(slot).as_ref(), Some(&crate::shadow::find(addr, 2048).unwrap().buffer));
                crate::shadow::let_go_object(&object);
                continue;
            }
            let mut built = Built::default();
            if i == 4 {
                use crate::descriptor::stage;
                stage::name_test_piece(handle, addr);
                let record = crate::descriptor::staged_record(handle).unwrap();
                let bind_stage = |state: &mut State, built: &mut Built, used| {
                    state.stand(&list, host, &heap, key, true, (handle, slot, described), Counts::default(), used, built).unwrap();
                    super::table_word_slot(built.words[0])
                };
                let first = bind_stage(&mut state, &mut built, reads);
                assert_eq!(stage::quick(&record).unwrap().index, first);
                assert!(state.seen.named.test(stage::numbered(first).unwrap()));
                assert!(crate::bufobj::in_one(at, 2048), "read evicted");
                // The middle stage publishes the entire table for stores,
                // including the UAV only the next stage will use.
                STORES.set(true);
                let unread = Reads { named: &[], bits: &[0], picks: &[] };
                let second = bind_stage(&mut state, &mut built, unread);
                assert!(built.shader_stores);
                let third = bind_stage(&mut state, &mut built, reads);
                STORES.set(false);
                assert_eq!(second, third);
                assert_ne!(third, first, "storing table retained the upload");
                assert!(!crate::bufobj::in_one(at, 2048));
                let mirror = crate::shadow::find(addr, 2048).unwrap();
                assert!(!mirror.uploaded());
                assert!(stage::retired_store_slot(third, &mirror));
                crate::shadow::let_go_object(&object);
                continue;
            }
            let bind = |state: &mut State, built: &mut Built| {
                if i == 3 {
                    // Eviction invalidates the cache during the take. Inspect
                    // the slot returned to this bind, not a subsequent lookup.
                    use crate::descriptor::stage::{self, Got};
                    let record = crate::descriptor::staged_record(handle).unwrap();
                    let Got::Staged(taken) = stage::take(&record, &state.live) else {
                        panic!("placed buffer did not get a staged slot");
                    };
                    let ((copy, _, _), _, _) = taken.answer().unwrap();
                    return (taken.index(), copy.buffer.clone());
                }
                state.stand(&list, host, &heap, key, false, (handle, slot, described), Counts::default(), reads, built).unwrap();
                (built.words[0], state.held.last().unwrap().0.clone())
            };
            let read = bind(&mut state, &mut built);
            assert_eq!(read.1, upload.buffer);
            assert_eq!(bind(&mut state, &mut built), read);
            assert!(crate::bufobj::in_one(at, 2048), "read evicted");
            if i == 1 {
                built.prior = true;
                built.made = false;
            }
            STORES.set(true);
            let store = bind(&mut state, &mut built);
            STORES.set(false);
            assert_ne!(store.0, read.0, "reused uploaded descriptor");
            assert!(!crate::bufobj::in_one(at, 2048));
            let mirror = crate::shadow::find(addr, 2048).unwrap();
            assert!(!mirror.uploaded());
            assert_eq!(store.1, mirror.buffer);
            crate::shadow::let_go_object(&object);
        }
    }

    #[test]
    fn window_changes_follow_the_backing_without_widening_the_view() {
        use crate::descriptor::stage::Changes;
        // A placed view straddles the boundary. An ordinary write at either
        // outer edge cannot move it. A take there can, even after deferral.
        let watch = (0x7f_ff00, 0x80_0100);
        let mut picks = Picks::<u32>::default();
        for (slot, window) in [(7, true), (8, false)] {
            picks.update(slot, Some(Picked { window, copy: Some((Arc::new(slot), watch.0, watch.1)), watch, entry: None }));
        }
        let mut slots = Vec::new();
        for range in [(0x40_0000, 0x40_0001), (0xbf_ffff, 0xc0_0000)] {
            picks.name_changed(&mut slots, Changes { ranges: vec![range], taken: vec![] });
            assert!(slots.is_empty());
            picks.name_changed(&mut slots, Changes { ranges: vec![range], taken: vec![range] });
            assert_eq!(slots, [7]);
            slots.clear();
            assert!(picks.defer_taken(7, false, |from, to| (from, to) == watch, |_, _| false, || false));
            assert!(picks.slots[&7].copy.is_none());
        }
        picks.name_changed(&mut slots, Changes { ranges: vec![watch], taken: vec![] });
        slots.sort_unstable();
        assert_eq!(slots, [7, 8]);
        picks.update(7, None);
        slots.clear();
        let adjacent = (0x40_0000, 0x40_0001);
        picks.name_changed(&mut slots, Changes { ranges: vec![adjacent], taken: vec![adjacent] });
        assert!(slots.is_empty());
    }

    #[test]
    fn only_a_take_or_release_names_an_adjacent_missing_window() {
        if !isolated("only_a_take_or_release_names_an_adjacent_missing_window") {
            return;
        }
        let base = 0x5771_0000_0000u64;
        let watch = (base + 0x20000, base + 0x20800);
        let adjacent = base + 0x40000;
        let mut picks = Picks::<u32>::default();
        picks.update(7, Some(Picked { window: true, copy: None, watch, entry: None }));
        picks.update(8, Some(Picked { window: false, copy: None, watch, entry: None }));
        let named = |seq| {
            let changes = crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap();
            let mut slots = Vec::new();
            picks.name_changed(&mut slots, changes);
            slots
        };
        let seq = crate::descriptor::stage::seq();
        crate::descriptor::stage::changed(adjacent, adjacent + 1);
        crate::shadow::register(1, adjacent, 0x10000);
        assert!(named(seq).is_empty());
        crate::shadow::unregister(1, adjacent);
        let seq = crate::descriptor::stage::seq();
        crate::shadow::register_taken_for_test(2, adjacent, 0x10000);
        assert_eq!(named(seq), [7]);
        let seq = crate::descriptor::stage::seq();
        crate::wcheap::released(adjacent as usize, 0);
        assert_eq!(named(seq), [7]);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn single_pick_tracks_root_changes_and_preserves_sweep_admission() {
        if !isolated("single_pick_tracks_root_changes_and_preserves_sweep_admission") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware");
            return;
        };
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().unwrap();
        let list = device.new_list().unwrap();
        let mut state = Box::<super::State>::default();
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let usage = larp_shader::resource::HeapUse::RootIndexedHeap {
            slot: 4, dword: 0, right: 0, mask: 1023, left: 5, offset: 0,
        };
        for index in [7, 9] {
            let address = 0x5771_0000_0000u64 + (u64::from(index) << 24);
            let resource = [1, 0, 0, 0, 2048, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
            let mut desc = [10, 1, 5768, 0, 0, 0, 256, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            desc[10] = address as u32;
            desc[11] = (address >> 32) as u32;
            crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, heap.handle(index).unwrap());
            state.set_constants(false, 4, &[index | 0x8000], 0);
            let gpu = state.hold_single_buffer(&list, false, usage, false).expect("exact slot");
            assert_eq!(Some(gpu), host.strides_gpu());
            let shadow = crate::shadow::find(address, 2048).unwrap();
            assert_eq!(host.kept_by(index).as_ref(), Some(&shadow.buffer));
            assert!(crate::regions::take(address as usize, 2048));
            assert!(state.hold_single_buffer(&list, false, usage, false).is_none());
            if index == 7 {
                let fallback = device.new_list().unwrap();
                let result = state.hold_single_buffer(&fallback, false, usage, false)
                    .or_else(|| state.heap_buffers(&fallback));
                assert_eq!(result, Some(gpu));
                let guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
                let picks = &guard.as_ref().unwrap()[&(std::ptr::from_ref(host) as usize)];
                let watched = &picks.slots[&index];
                assert!(watched.watch.0 <= address && address < watched.watch.1);
                assert!(watched.copy.is_none());
                drop(guard);
                fallback.close();
                fallback.release();
            } else {
                assert!(host.buffer_changes().contains(&index));
            }
            assert!(state.hold_single_buffer(&list, false, usage, false).is_none());
            assert_eq!(crate::regions::untake(address as usize), Some(address as usize + 2048));
            assert_eq!(state.hold_single_buffer(&list, false, usage, false), Some(gpu));
        }
        state.set_constants(false, 4, &[55], 0);
        assert!(state.hold_single_buffer(&list, false, usage, false).is_none());
        assert!(host.hold_buffers(&list).is_some());
        assert!(host.hold_buffers(&list).is_none());
        list.close();
        list.release();
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn adjacent_ownership_changes_reselect_the_window_of_an_unchanged_slot() {
        if !isolated("adjacent_ownership_changes_reselect_the_window_of_an_unchanged_slot") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for the slot handoff");
            return;
        };
        // A placed view and an unrelated buffer in the same loose window.
        // No draws are submitted and no title memory is read.
        let base = 0x5771_0000_0000u64;
        let watch = (base + 0x20000, base + 0x20800);
        let adjacent = (base + 0x40000) as usize;
        let lookup = || crate::shadow::find(watch.0, watch.1 - watch.0).expect("loose window");
        let host = crate::descriptor::host::HostHeap::new(false, 32).expect("a view heap");
        let mut record = [0u32; 8];
        let handle = record.as_mut_ptr() as u64;
        let resource = [1, 0, 0, 0, 2048, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
        let mut desc = [10, 1, 5768, 0, 0, 0, 256, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        desc[10] = watch.0 as u32;
        desc[11] = (watch.0 >> 32) as u32;
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
        let old = device.new_list().unwrap();
        assert!(host.hold_buffers(&old).is_some());
        let original = lookup();
        host.mirror(7, handle, true).expect("live record");
        assert_eq!(host.kept_by(7).as_ref(), Some(&original.buffer));
        assert_eq!(host.buffer_changes(), [7]);
        let len = watch.1 - watch.0;
        old.defer_refresh(&original, watch.0 as usize, len as usize, super::Ask::sized(super::Who::HeapViews, len));

        // No previous Picked. Take between mirror and resolution, with an
        // open list that will refresh only A. Even a first pass must keep A.
        crate::shadow::register_taken_for_test(1, adjacent as u64, 0x10000);
        let clipped = lookup();
        assert!(!Arc::ptr_eq(&original, &clipped));
        let next = device.new_list().unwrap();
        let buffers = host.hold_buffers(&next).expect("first indexed use");
        assert!(host.hold_buffers(&next).is_none());
        let resolve = |picks: &mut Picks| {
            let (view, installed) = buffers.pick_buffer(7, handle);
            assert!(!installed.held);
            assert!(view.is_some());
            let now = picks.resolve(&host, 7, installed);
            picks.update(7, now);
        };
        let mut picks = Picks::default();
        resolve(&mut picks);
        assert_eq!(picks.retry, [7]);
        assert_eq!(host.kept_by(7).as_ref(), Some(&original.buffer));
        let first = picks.published_spans();
        assert!(Arc::ptr_eq(&first[0].0, &original));
        host.remake(7, handle, crate::descriptor::host::By::Write);
        assert_eq!(host.buffer_changes(), [7]);
        assert_eq!(host.kept_by(7).as_ref(), Some(&original.buffer));
        old.close();
        picks.retry.clear();
        resolve(&mut picks);
        assert_eq!(picks.retry, [7], "closing a list does not end its read");
        assert_eq!(host.kept_by(7).as_ref(), Some(&original.buffer));
        old.release();

        // A free between the pass pre-check and the stripe also forbids a
        // replacement. The return is the retry event in this case.
        host.buffer_slot_freeing(7);
        let (_, held) = buffers.pick_buffer(7, handle);
        assert!(held.held);
        assert_eq!(host.kept_by(7).as_ref(), Some(&original.buffer));
        host.buffer_slot_returning(7);
        assert_eq!(host.buffer_changes(), [7]);
        assert_eq!(picks.retry.pop(), Some(7));
        resolve(&mut picks);
        assert!(picks.retry.is_empty());
        assert_eq!(host.kept_by(7).as_ref(), Some(&clipped.buffer));
        assert!(Arc::ptr_eq(&picks.published_spans()[0].0, &clipped));
        assert!(Arc::ptr_eq(&first[0].0, &original));

        // Only a topology event should name the adjacent view. Collect the
        // events before another lookup can create its own window event.
        let changes = |seq| {
            crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap()
        };
        let mut slots = Vec::new();
        let seq = crate::descriptor::stage::seq();
        crate::descriptor::stage::changed(adjacent as u64, adjacent as u64 + 1);
        picks.name_changed(&mut slots, changes(seq));
        assert!(slots.is_empty());
        for take in [false, true, false] {
            let seq = crate::descriptor::stage::seq();
            if take {
                crate::shadow::register_taken_for_test(1, adjacent as u64, 0x10000);
            } else {
                crate::wcheap::released(adjacent, 0);
            }
            slots.clear();
            picks.name_changed(&mut slots, changes(seq));
            assert_eq!(slots, [7]);
            resolve(&mut picks);
            let current = if take { &clipped } else { &original };
            assert_eq!(host.kept_by(7).as_ref(), Some(&current.buffer));
            assert!(host.buffer_changes().is_empty());
            let spans = picks.published_spans();
            assert_eq!(spans.len(), 1);
            assert!(Arc::ptr_eq(&spans[0].0, current));
        }
        next.close();
        next.release();
        assert_eq!(crate::shadow::taken_written(adjacent as u64), None);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn overlapping_lists_refresh_the_rebound_slot_on_submission() {
        if !isolated("overlapping_lists_refresh_the_rebound_slot_on_submission") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for overlapping lists");
            return;
        };
        let mut source = vec![0x31u8; 1 << 16];
        let base = source.as_mut_ptr() as u64;
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().expect("a host view heap");
        let handle = heap.handle(7).unwrap();
        let resource = [1, 0, 0, 0, 2048, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
        let mut desc = [10, 1, 5768, 0, 0, 0, 256, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        desc[10] = base as u32;
        desc[11] = (base >> 32) as u32;
        crate::shadow::register(1, base, source.len() as u64);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
        let l1 = device.new_list().unwrap();
        let first = host.hold_buffers(&l1).unwrap().pick_buffer(7, handle).1;
        let a = first.shadow.unwrap();
        l1.close();
        crate::shadow::unregister(1, base);
        crate::shadow::register(2, base, source.len() as u64);
        let b = crate::shadow::find(base, 2048).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        let l2 = device.new_list().unwrap();
        let held = host.hold_buffers(&l2).unwrap().pick_buffer(7, handle).1;
        let mut picks = Picks::default();
        let picked = picks.resolve(host, 7, held).unwrap();
        assert_eq!(picks.retry, [7]);
        assert!(Arc::ptr_eq(&picked.copy.unwrap().0, &a));
        l2.close();
        let l3 = device.new_list().unwrap();
        assert!(host.hold_buffers(&l3).is_some());
        assert_eq!(host.kept_by(7).as_ref(), Some(&a.buffer));
        device.execute(&[&l2]);
        assert_eq!(host.kept_by(7).as_ref(), Some(&b.buffer));
        assert!(l2.refresh_asked(&b, base as usize, 2048));
        assert!(!l3.refresh_asked(&b, base as usize, 2048));
        source.fill(0x5a);
        l3.close();
        device.execute(&[&l3]);
        assert!(l3.refresh_asked(&b, base as usize, 2048));
        let l4 = device.new_list().unwrap();
        let current = host.hold_buffers(&l4).unwrap().pick_buffer(7, handle).1;
        assert!(!current.retry);
        assert!(Arc::ptr_eq(&current.shadow.unwrap(), &b));
        l4.close();
        // A forced rewrite with no subsequent pick must also progress.
        // On repeat execution the previous submission's extra read goes.
        crate::shadow::unregister(2, base);
        crate::shadow::register(3, base, source.len() as u64);
        let c = crate::shadow::find(base, 2048).unwrap();
        host.remake(7, handle, crate::descriptor::host::By::Write);
        assert_eq!(host.kept_by(7).as_ref(), Some(&b.buffer));
        device.execute(&[&l3]);
        assert_eq!(host.kept_by(7).as_ref(), Some(&c.buffer));
        assert!(l3.refresh_asked(&c, base as usize, 2048));
        assert!(!l3.refresh_asked(&b, base as usize, 2048));
        for list in [&l1, &l2, &l3, &l4] {
            list.release();
        }
        crate::shadow::unregister(3, base);
    }

    fn placed_raw(handle: u64, base: u64, first: u32) {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
        let resource = [1, 0, 0, 0, 16, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
        let mut desc = [0, 1, 5768, 0, first, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        desc[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
        desc[10] = base as u32;
        desc[11] = (base >> 32) as u32;
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn displaced_root_and_indirect_answers_expire_on_replacement() {
        if !isolated("displaced_root_and_indirect_answers_expire_on_replacement") {
            return;
        }
        if hardware().is_none() {
            eprintln!("SKIPPED: no compatible D3D12 hardware for memo");
            return;
        }
        use super::{Asker, Memo};
        let base = 0x5772_0000_0000;
        crate::shadow::register_taken_for_test(1, base, 65536);
        let mut memo = Memo::default();
        for (len, asker) in [(1, Asker::RootSrv), (4, Asker::Indirect), (16, Asker::Indirect)] {
            memo.clear();
            let i = Memo::index(base, len);
            let other = (base + 16..base + 65520).step_by(16)
                .find(|&a| Memo::index(a, len) == i).unwrap();
            let old = memo.find(base, len, asker).unwrap();
            assert!(Arc::ptr_eq(&old, &memo.find(other, len, asker).unwrap()));
            assert_eq!(memo.slots[i / 32][i % 32].as_ref().unwrap().0, base);
            memo.ranges.fill_with(|| None);
            memo.find(other, len, asker).unwrap();
            // The lookup of other can refill a range covering base.
            memo.ranges.fill_with(|| None);
            assert!(Arc::ptr_eq(&old, &memo.find(base, len, asker).unwrap()));
            // A miss would replace the primary with base again.
            assert_eq!(memo.slots[i / 32][i % 32].as_ref().unwrap().0, other);
        }
        let old = memo.find(base, 16, Asker::Indirect).unwrap();
        crate::wcheap::released(base as usize, 0);
        crate::shadow::register_taken_for_test(2, base, 65536);
        let fresh = memo.find(base, 16, Asker::Indirect).unwrap();
        assert!(!Arc::ptr_eq(&old, &fresh));
        assert!(memo.displaced.iter().all(Option::is_none));
        crate::shadow::register(3, base + 1024, 256);
        let outer = memo.find(base, 1, Asker::RootSrv).unwrap();
        let inner = memo.find(base + 1032, 4, Asker::Indirect).unwrap();
        assert!(!Arc::ptr_eq(&outer, &inner));
        assert!(Arc::ptr_eq(&inner, &crate::shadow::find(base + 1032, 4).unwrap()));
        assert!(Arc::ptr_eq(&outer, &memo.find(base + 1032, 512, Asker::Indirect).unwrap()));
        assert!(Arc::ptr_eq(&inner, &memo.find(base + 1040, 1, Asker::RootSrv).unwrap()));
        for offset in (0..4096).step_by(16) {
            for len in [0, 1, 4, 16, 512] {
                let addr = base + offset;
                let cached = memo.find(addr, len, Asker::Indirect).unwrap();
                assert!(Arc::ptr_eq(&cached, &crate::shadow::find(addr, len).unwrap()));
            }
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn replay_releases_superseded_placed_copies() {
        if !isolated("replay_releases_superseded_placed_copies") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for replay");
            return;
        };
        let base = 0x5772_0000_0000;
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().unwrap();
        let handle = heap.handle(7).unwrap();
        crate::shadow::register_taken_for_test(1, base, 65536);
        placed_raw(handle, base, 0);
        let list = device.new_list().unwrap();
        let a = host.hold_buffers(&list).unwrap().pick_buffer(7, handle).1.shadow.unwrap();
        assert!(a.only_held());
        a.refresh(&list, base, 4, super::Ask::sized(super::Who::HeapViews, 4));
        let recorded = Arc::downgrade(&a);
        drop(a);
        list.close();
        let mut previous = None;
        for generation in 2..=9 {
            crate::wcheap::released(base as usize, 0);
            crate::shadow::register_taken_for_test(generation, base, 65536);
            let current = crate::shadow::find(base, 16).unwrap();
            assert!(current.only_held() && crate::poolheap::pooled(&current.buffer));
            host.remake(7, handle, crate::descriptor::host::By::Write);
            device.execute(&[&list]);
            assert_eq!(host.kept_by(7).as_ref(), Some(&current.buffer));
            assert!(recorded.upgrade().is_some(), "recorded hold lost");
            let held = list.held_copies_for_test();
            assert_eq!(held.len(), 2, "one recorded copy and one live slot at generation {generation}");
            assert!(held.contains(&(recorded.as_ptr() as usize)));
            assert!(held.contains(&(Arc::as_ptr(&current) as usize)));
            if let Some(old) = previous.replace(Arc::downgrade(&current)) {
                assert!(old.upgrade().is_none(), "retired copy still pinned");
            }
        }
        list.release();
        assert!(recorded.upgrade().is_none());
        crate::wcheap::released(base as usize, 0);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn transient_alias_failure_retries_the_same_record_and_backing() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
        if !isolated("transient_alias_failure_retries_the_same_record_and_backing") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for typed buffer aliases");
            return;
        };
        static SOURCE: [u8; 65536] = [0; 65536];
        let base = SOURCE.as_ptr() as u64;
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().unwrap();
        let list = device.new_list().unwrap();
        let pass = host.hold_buffers(&list).unwrap();
        let write = |slot, offset| {
            let address = base + offset;
            let handle = heap.handle(slot).unwrap();
            let resource = [1, 0, 0, 0, 16, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
            let mut desc = [0, 1, 5768, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            desc[0] = DXGI_FORMAT_R32G32B32_FLOAT.0 as u32;
            desc[10] = address as u32;
            desc[11] = (address >> 32) as u32;
            crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
            handle
        };
        // Slot 8 starts on an element of its own buffer. Rebinding it to
        // the larger copy will require a different alias than slot 7.
        crate::shadow::register(2, base + 8, 16);
        let old = write(8, 8);
        assert!(pass.pick_buffer(8, old).1.shadow.is_some());
        crate::shadow::unregister(2, base + 8);
        let copy = crate::shadow::Shadow::register_test_fed(&SOURCE);
        let handle = write(7, 4);
        crate::host::FAIL_NEXT_PLACEMENT.set(true);
        let failed = pass.pick_buffer(7, handle).1;
        assert!(!crate::host::FAIL_NEXT_PLACEMENT.get(), "alias allocation was not attempted");
        assert!(failed.shadow.is_none() && host.kept_by(7).is_none());
        let made = pass.pick_buffer(7, handle).1;
        assert!(made.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, &copy)), "retry suppressed");
        assert!(failed.retry && !made.retry);
        assert_ne!(host.kept_by(7).expect("retry installed a typed view"), copy.buffer);
        list.close();

        // With two readers only the drain may replace slot 8. Fail once
        // there, then let slot 9 create the alias before the next drain.
        let next = device.new_list().unwrap();
        let pass = host.hold_buffers(&next).unwrap();
        assert!(pass.pick_buffer(8, old).1.retry);
        let drain = || {
            let mut fresh = Vec::new();
            crate::descriptor::host::handoff(|| {}, || crate::descriptor::rebind_pending(&mut fresh));
            fresh
        };
        crate::host::FAIL_NEXT_PLACEMENT.set(true);
        assert!(drain().is_empty());
        assert!(!crate::host::FAIL_NEXT_PLACEMENT.get() && host.kept_by(8).is_none());
        assert!(pass.pick_buffer(9, write(9, 8)).1.shadow.is_some());
        let alias = host.kept_by(9).expect("another slot placed the alias");
        let fresh = drain();
        assert!(matches!(fresh.as_slice(), [(s, at, 12)] if Arc::ptr_eq(s, &copy) && *at == base + 8));
        assert_eq!(host.kept_by(8), Some(alias));
        assert!(!pass.pick_buffer(8, old).1.retry);
        crate::descriptor::host::handoff(|| panic!("successful retry queued again"), || unreachable!());
        next.close();
        next.release();
        list.release();
        crate::shadow::unregister(1, base);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn refused_rebind_settles_once_per_record_and_backing() {
        if !isolated("refused_rebind_settles_once_per_record_and_backing") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for refusal");
            return;
        };
        let mut source = vec![0u8; 131072];
        let base = source.as_mut_ptr() as u64;
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().unwrap();
        let handle = heap.handle(7).unwrap();
        crate::shadow::register(1, base, 131072);
        // First dword beyond a 64 KiB allocation. Valid on the first backing.
        placed_raw(handle, base, 16384);
        let old = device.new_list().unwrap();
        assert!(host.hold_buffers(&old).unwrap().pick_buffer(7, handle).1.shadow.is_some());
        old.close();
        let list = device.new_list().unwrap();
        let pass = host.hold_buffers(&list).unwrap();
        for generation in 2..=3 {
            crate::shadow::unregister(generation - 1, base);
            crate::shadow::register(generation, base, 16);
            let wanted = crate::shadow::find(base, 16).unwrap();
            assert_eq!(wanted.host_shape().0, 65536);
            let mut settles = 0;
            for attempt in 0..5 {
                let pick = pass.pick_buffer(7, handle).1;
                assert_eq!(pick.retry, attempt == 0);
                let mut fresh = Vec::new();
                crate::descriptor::host::handoff(|| settles += 1, || crate::descriptor::rebind_pending(&mut fresh));
                assert!(fresh.is_empty());
                assert!(host.kept_by(7).is_none());
                host.remake(7, handle, crate::descriptor::host::By::Write);
            }
            assert_eq!(settles, 1);
        }
        placed_raw(handle, base, 0);
        let accepted = pass.pick_buffer(7, handle).1;
        assert!(!accepted.retry && accepted.shadow.is_some(), "new record must be made");
        list.close();
        list.release();
        old.release();
        crate::shadow::unregister(3, base);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn padded_srv_retains_its_watch_until_the_buffer_expands() {
        if !isolated("padded_srv_retains_its_watch_until_the_buffer_expands") {
            return;
        }
        let Some(device) = hardware() else {
            eprintln!("SKIPPED: no compatible D3D12 hardware for padded views");
            return;
        };
        let mut source = [0x31u8; 64];
        let base = source.as_mut_ptr() as u64;
        let heap = crate::descriptor::registered_test_view_heap();
        let host = heap.host().unwrap();
        let handle = heap.handle(7).unwrap();
        crate::shadow::register(1, base, 64);
        placed_raw(handle, base, 8);
        let old = device.new_list().unwrap();
        assert!(host.hold_buffers(&old).unwrap().pick_buffer(7, handle).1.shadow.is_some());
        old.close();
        let list = device.new_list().unwrap();
        let pass = host.hold_buffers(&list).unwrap();
        let mut picks = Picks::default();
        let replace = |id, size| {
            crate::shadow::unregister(id - 1, base);
            crate::shadow::register(id, base, size);
            assert!(pass.pick_buffer(7, handle).1.retry);
            device.execute(&[&old]);
            let installed = pass.pick_buffer(7, handle).1;
            let copy = installed.shadow.as_ref().unwrap();
            assert_eq!(copy.span(), (base, size));
            assert_eq!(host.kept_by(7).as_ref(), Some(&copy.buffer));
            installed
        };
        let short = replace(2, 16);
        let copy = short.shadow.clone().unwrap();
        let picked = picks.resolve(host, 7, short);
        picks.update(7, picked);
        assert_eq!(picks.slots[&7].watch, (base, base + 36));
        assert!(picks.published_spans().is_empty());
        assert!(!old.refresh_asked(&copy, base as usize + 32, 4));
        let ask = || super::Ask::sized(super::Who::HeapViews, 4);
        copy.refresh(&list, base + 32, 4, ask());
        assert!(!list.refresh_asked(&copy, base as usize + 32, 4));
        let seq = crate::descriptor::stage::seq();
        let expanded = replace(3, 64);
        let mut slots = Vec::new();
        picks.name_changed(&mut slots, crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap());
        assert_eq!(slots, [7]);
        let picked = picks.resolve(host, 7, expanded);
        picks.update(7, picked);
        let spans = picks.published_spans();
        assert_eq!(spans.len(), 1);
        let (copy, from, to) = &spans[0];
        assert_eq!((*from, *to), (base + 32, base + 36));
        assert!(old.refresh_asked(copy, *from as usize, 4));
        copy.refresh(&list, *from, to - from, ask());
        assert!(list.refresh_asked(copy, *from as usize, 4));
        list.close();
        list.release();
        old.release();
        crate::shadow::unregister(3, base);
    }

    #[test]
    #[ignore = "requires a D3D12 device and private piece and buffer registries"]
    fn piece_views_never_defer_after_card_copy_failure() {
        use super::{Constants, Memo, root_view, table_constants};
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        if !isolated("piece_views_never_defer_after_card_copy_failure") {
            return;
        }
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        };
        const CAPACITY: u64 = 1 << 20;
        const AT: u64 = ADDRESS + 16;
        let piece = [0x33u8; 32];
        let range = PieceRange::new();
        range.back_on_card(CAPACITY);
        range.place(&piece);
        crate::pieces::gpu_written(ADDRESS, 32);
        let heap = crate::descriptor::host::HostHeap::new(false, 1).expect("a view heap");
        let mut memo = Memo::default();
        let shadow = crate::shadow::find(AT, 16).expect("the piece has a card buffer");
        assert!(shadow.owned() && shadow.pieces_buffer());
        assert!(!shadow.gpu(AT).is_multiple_of(256));
        // Fill the real list's card buffer without submitting it. The mock
        // cannot record barriers or CopyBufferRegion.
        let list = host.new_list().expect("an open list");
        assert!(list.card_constants_at(&shadow, ADDRESS, CAPACITY).is_some());
        assert!(list.card_constants_at(&shadow, AT, 16).is_none());
        assert!(table_constants(&list, &mut Default::default(), &heap, &mut memo, AT, 16).is_none());
        assert_eq!(range.fill_reads(), 0, "no FillTable for a piece");
        assert_eq!(root_view(&list, &mut Default::default(), &mut memo, AT, 16), None);
        assert_eq!(range.fill_reads(), 0, "no FillRoot for a piece");
        assert_eq!(list.scratch_kept(), 0, "no fill destinations");
        list.close();
        list.release();

        let ordinary = [0x44u8; 32];
        let base = ordinary.as_ptr() as u64;
        crate::shadow::register(1, base, 32);
        let (table, _) = mock_host_list();
        let (root, _) = mock_host_list();
        assert!(matches!(
            table_constants(&table, &mut Default::default(), &heap, &mut memo, base + 16, 16),
            Some(Constants::At(..))
        ));
        assert_eq!(range.fill_reads(), 1, "one ordinary table fill");
        assert!(root_view(&root, &mut Default::default(), &mut memo, base + 16, 16).is_some());
        assert_eq!(range.fill_reads(), 2, "one more ordinary root fill");
        assert!(!table.untouched(), "ordinary memory needs FillTable");
        assert!(!root.untouched(), "ordinary memory needs FillRoot");
        submit_deferred(&table);
        submit_deferred(&root);
        crate::shadow::unregister(1, base);
    }

    #[test]
    #[ignore = "requires a D3D12 device and a private buffer registry"]
    fn reused_watch_refreshes_the_new_mapping_on_later_frames() {
        if !isolated("reused_watch_refreshes_the_new_mapping_on_later_frames") {
            return;
        }
        if hardware().is_none() {
            eprintln!("SKIPPED: no compatible D3D12 hardware for the mapping refresh");
            return;
        }
        const PAGE: usize = 1 << 16;
        let mut source = vec![0x31u8; 2 * PAGE];
        let start = source.as_mut_ptr() as usize;
        let watch = (start as u64, (start + source.len()) as u64);
        let mut picks = Picks::<crate::shadow::Shadow>::default();
        let lookup = || crate::shadow::find(watch.0, watch.1 - watch.0).expect("registered mirror");
        let publish = |copy| Some(Picked { window: false, copy: Some((copy, watch.0, watch.1)), watch, entry: None });
        let check = |copy: &crate::shadow::Shadow, expected: &[u8]| {
            assert_eq!(copy.span(), (watch.0, expected.len() as u64));
            assert!(!copy.carded());
            let mut mapped = std::ptr::null_mut();
            // SAFETY: the isolated test owns this CPU-visible buffer. No GPU
            // work is queued, and the checked span covers the complete read.
            unsafe {
                copy.buffer.Map(0, None, Some(&mut mapped)).unwrap();
                let actual = std::slice::from_raw_parts(mapped.cast::<u8>(), expected.len());
                let mismatch = actual.iter().zip(expected).position(|(a, b)| a != b);
                copy.buffer.Unmap(0, None);
                assert_eq!(mismatch, None, "first differing byte");
            }
        };
        crate::shadow::register(1, watch.0, source.len() as u64);
        let old = lookup();
        assert_eq!(old.update(start, source.len()), source.len());
        check(&old, &source);
        picks.update(7, publish(old.clone()));
        crate::shadow::unregister(1, watch.0);
        assert!(crate::regions::take(start, source.len()));
        let taken = |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize);
        let registered = |from, to| crate::shadow::keep_mirror(from, to - from);
        assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        assert!(picks.published_spans().is_empty());
        let seq = crate::descriptor::stage::seq();
        crate::wcheap::released(start, 0);
        let mut slots = Vec::new();
        picks.name_changed(&mut slots, crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap());
        assert_eq!(slots, [7]);
        crate::shadow::register(2, watch.0, source.len() as u64);
        assert!(!picks.defer_taken(slots[0], false, taken, registered, || unreachable!()));
        picks.update(slots[0], publish(lookup()));
        source.fill(0x52);
        for (frame, page, byte) in [(1, 0, 0x64), (2, 1, 0x89), (3, 0, 0xab)] {
            source[page * PAGE..(page + 1) * PAGE].fill(byte);
            let spans = picks.published_spans();
            assert_eq!(spans.len(), 1);
            let (copy, from, to) = &spans[0];
            assert!(!Arc::ptr_eq(copy, &old));
            assert_eq!((*from, *to), watch);
            assert!(!copy.unwatched() || copy.whole_due(frame));
            assert_eq!(copy.update(*from as usize, (to - from) as usize), source.len());
            check(copy, &source);
        }
        check(&old, &vec![0x31; source.len()]);
        crate::shadow::unregister(2, watch.0);
    }

    #[test]
    fn a_watch_crossing_the_pieces_base_must_not_defer() {
        if !isolated("a_watch_crossing_the_pieces_base_must_not_defer") {
            return;
        }
        let base = 0x7000_0000u64;
        let size = crate::pieces::LARGE;
        assert!(!crate::shadow::keep_mirror(base - 1, 2));
        crate::pieces::open(base as usize, size as usize);
        assert!(!crate::shadow::keep_mirror(base - 1, 1));
        assert!(crate::shadow::keep_mirror(base - 1, 2));
        assert!(!crate::pieces::meets_reservation(base + 1, base + 1));
        assert!(!crate::pieces::meets_reservation(base + 2, base + 1));
        assert!(crate::regions::take(base as usize - 16, 16));
        let mut picks = Picks::<u32>::default();
        for (slot, end) in [(7, base), (8, base + 1)] {
            let watch = (base - 16, end);
            picks.update(slot, Some(Picked { window: false, copy: Some((Arc::new(slot), watch.0, watch.1)), watch, entry: None }));
            let deferred = picks.defer_taken(
                slot,
                false,
                |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize),
                |from, to| crate::shadow::keep_mirror(from, to - from),
                || unreachable!(),
            );
            assert_eq!(deferred, slot == 7, "watch ending at {end:#x}");
        }
        assert_eq!(*picks.published_spans()[0].0, 8);
        assert!(crate::shadow::keep_mirror(base + size - 1, 2));
        assert!(!crate::shadow::keep_mirror(base + size, 1));
        assert!(!crate::shadow::keep_mirror(u64::MAX, 2));
        assert!(crate::shadow::find(base - 1, 2).is_none());
        assert_eq!(crate::regions::untake(base as usize - 16), Some(base as usize));
    }

    #[test]
    fn a_reused_heap_and_buffer_do_not_inherit_the_released_watch() {
        if !isolated("a_reused_heap_and_buffer_do_not_inherit_the_released_watch") {
            return;
        }
        let heap = 0x5071;
        let start = 0x5771_0000_3000usize;
        let watch = (start as u64, start as u64 + 64);
        let taken = |from: u64, to: u64| crate::regions::touches_taken(from as usize, (to - from) as usize);
        let registered = |from, to| crate::shadow::keep_mirror(from, to - from);
        assert!(crate::regions::take(start, 64));
        {
            let mut guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default).entry(heap).or_default();
            picks.update(7, Some(Picked { window: false, copy: None, watch, entry: None }));
            assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        }
        super::forget_heap_at(heap);
        crate::wcheap::released(start, 0);
        assert!(crate::regions::take(start, 32));
        {
            let mut guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.as_mut().expect("the cache was created").entry(heap).or_default();
            assert!(!picks.defer_taken(7, false, taken, registered, || unreachable!()));
            picks.update(7, Some(Picked { window: false, copy: None, watch, entry: None }));
            assert!(!picks.defer_taken(7, true, taken, registered, || unreachable!()));
            assert!(picks.defer_taken(7, false, taken, registered, || unreachable!()));
        }
        crate::wcheap::released(start, 0);
        super::forget_heap_at(heap);
    }

    #[test]
    fn released_taken_range_names_the_deferred_slot_on_the_next_incremental_pass() {
        if !isolated("released_taken_range_names_the_deferred_slot_on_the_next_incremental_pass") {
            return;
        }
        // The shadow table row can already be gone when the title releases the ownership range.
        let start = 0x5771_0000_2000usize;
        let watch = (start as u64 - 16, start as u64 + 32);
        let mut picks = Picks::<u32>::default();
        picks.update(7, Some(Picked { window: false, copy: Some((Arc::new(1), watch.0, watch.1)), watch, entry: None }));
        picks.update(8, Some(Picked { window: false, copy: None, watch: (watch.1, watch.1 + 32), entry: None }));
        assert!(crate::regions::take(start, 16));
        let taken = |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize);
        assert!(picks.defer_taken(
            7,
            false,
            taken,
            |from, to| crate::shadow::keep_mirror(from, to - from),
            || unreachable!(),
        ));
        assert!(picks.published_spans().is_empty());
        let seq = crate::descriptor::stage::seq();
        crate::wcheap::released(start, 0);
        let changes = crate::descriptor::stage::changes_in(seq, crate::descriptor::stage::seq()).unwrap();
        let mut slots = Vec::new();
        picks.name_changed(&mut slots, changes);
        assert_eq!(slots, [7]);
        for slot in slots {
            if !picks.defer_taken(slot, false, taken, |_, _| unreachable!(), || unreachable!()) {
                picks.update(slot, Some(Picked { window: false, copy: Some((Arc::new(2), watch.0, watch.1)), watch, entry: None }));
            }
        }
        let spans = picks.published_spans();
        assert_eq!(spans.len(), 1);
        assert_eq!((*spans[0].0, spans[0].1, spans[0].2), (2, watch.0, watch.1));
    }
}

/// Monotonic per-frame gate for [`State::heap_buffers`]: `0` means no pass has
/// been claimed yet and `frame + 1` stamps `frame`, so out-of-order recorder
/// arrivals (`11, 10, 11`) cannot regress the gate and re-admit a frame.
/// `saturating_add(1)` gives both `u64::MAX - 1` and `u64::MAX` the stamp
/// `u64::MAX`, which is admitted once.
///
/// The winning recorder claims `frame` atomically before acquiring
/// `WHOLE_PASS`, so same-frame sibling recording threads return immediately
/// instead of stalling on `WHOLE_PASS` while the pass sweeps descriptors and
/// queues refreshes on the winning list. `WHOLE_PASS` still serializes
/// overlapping passes from different frames, and `completed` lets a delayed
/// earlier frame skip if a newer frame already finished while it waited.
struct HeapPass<'a> {
    completed: &'a AtomicU64,
    stamp: u64,
    _lock: std::sync::MutexGuard<'a, ()>,
}

impl<'a> HeapPass<'a> {
    fn begin(
        claimed: &AtomicU64,
        completed: &'a AtomicU64,
        lock: &'a Mutex<()>,
        frame: u64,
    ) -> Option<Self> {
        let stamp = frame.saturating_add(1);
        if claimed.load(Ordering::Acquire) >= stamp {
            return None;
        }
        if claimed.fetch_max(stamp, Ordering::AcqRel) >= stamp {
            return None;
        }
        Self::after_claim(completed, lock, stamp)
    }

    fn after_claim(completed: &'a AtomicU64, lock: &'a Mutex<()>, stamp: u64) -> Option<Self> {
        // A winning recorder may be preempted immediately after claiming.
        // If a later recorder completed in the meantime, don't wait on
        // another (yet newer) pass just to discover this stamp is obsolete.
        // Acquire pairs with finish's Release and publishes the same work
        // the lock's acquire would have observed.
        if completed.load(Ordering::Acquire) >= stamp {
            return None;
        }
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        // A strictly newer frame may have claimed and finished while we waited
        // for `lock`; skip the obsolete earlier frame rather than running it
        // after a newer pass.
        (completed.load(Ordering::Relaxed) < stamp).then_some(Self {
            completed,
            stamp,
            _lock: guard,
        })
    }

    fn finish(self) {
        self.completed.fetch_max(self.stamp, Ordering::Release);
    }
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap
/// ([`forget_heap`]). Without that, entries for destroyed heaps outlive them
/// for the run, and a recycled `HostHeap` address would reuse stale passes,
/// slots, spans and copies — the stale state is the worse half of the bug.
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// Drops the per-heap buffer-view cache when a title descriptor heap's
/// `HostHeap` is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

/// [`forget_heap`] by the address `heap_buffers` keys `Picks` by.
fn forget_heap_at(host_ptr: usize) {
    // Take the entry out under the lock and drop it after: a large view
    // heap's `Picks` holds tens of thousands of entries and `Arc<Shadow>`s,
    // and every recording thread passes through this mutex.
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

impl Picks {
    fn resolve(
        &mut self,
        _host: &crate::descriptor::host::HostHeap,
        index: u32,
        installed: crate::descriptor::host::BufferPick,
    ) -> Option<Picked> {
        let ranges = installed.watch?;
        let watch = ranges.watch;
        if installed.retry {
            self.retry.push(index);
        }
        // A failed loose lookup has no Shadow to ask. Keep watching the
        // possible window until a successful lookup proves it registered.
        let window = installed.shadow.as_ref().is_none_or(|s| s.window());
        let copy = installed.shadow.and_then(|shadow| {
            let (address, len) = ranges.checked_read(|address| shadow.offset_in(address))?;
            Some((shadow, address, address + len))
        });
        #[cfg(feature = "diagnostics")]
        if let Some((shadow, _, _)) = &copy
            && _host.shows(index, &shadow.buffer) == Some(false)
        {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        Some(Picked { window, copy, watch, entry: installed.entry })
    }
}

impl<T: PickedCopy> Picks<T> {
    /// An untouched placed view over GPU-owned memory keeps its watch for the next
    /// change or release, but no copy for the heap pass to refresh.
    fn defer_taken(
        &mut self,
        slot: u32,
        written: bool,
        touches_taken: impl FnOnce(u64, u64) -> bool,
        has_registered: impl FnOnce(u64, u64) -> bool,
        live_table_placed: impl FnOnce() -> bool,
    ) -> bool {
        // A written slot is looked at whatever was kept of it.
        if written {
            return false;
        }
        let Some(pick) = self.slots.get(&slot) else { return false };
        let (from, to) = pick.watch;
        if !should_skip_stale_taken_slot(written, pick.watch, || touches_taken(from, to), || has_registered(from, to)) {
            return false;
        }
        // Large placed addresses can require a table entry. An ended entry or a
        // resource-backed view must still go through the ordinary mirror path.
        if pick.entry.is_some() && !live_table_placed() {
            return false;
        }
        if pick.copy.is_some() {
            self.update(slot, Some(Picked { window: pick.window, copy: None, watch: pick.watch, entry: pick.entry }));
        }
        true
    }

    /// Adds to `slots` those whose watch meets `changes`: the cost follows the
    /// changes and the watches near them, not the watches there are.
    fn name_changed(&self, slots: &mut Vec<u32>, changes: crate::descriptor::stage::Changes) {
        if changes.ranges.is_empty() {
            return;
        }
        self.by_watch.named(slots, &JoinedChanges::new(changes));
    }

    fn take(&mut self, slot: u32) -> Option<Picked<T>> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some(copy) = &was.copy {
            self.kept.changed(leave_span(&mut self.spans, copy));
            self.views -= 1;
        }
        self.by_watch.of(was.window).remove(was.watch, slot);
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked<T>) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some(copy) = &picked.copy {
            self.kept.changed(join_span(&mut self.spans, copy));
            self.views += 1;
        }
        self.by_watch.of(picked.window).insert(picked.watch, slot);
        self.slots.insert(slot, picked);
    }

    /// Updates `slot` to `now`. Only the indexes of what changed of the slot
    /// are touched: none when nothing did, and a slot whose copy alone is
    /// another keeps its places by entry and by watch.
    fn update(&mut self, slot: u32, now: Option<Picked<T>>) {
        let Some(now) = now else {
            self.take(slot);
            return;
        };
        let Self { slots, by_entry, by_watch, spans, views, kept, .. } = self;
        let Some(was) = slots.get_mut(&slot) else {
            self.put(slot, now);
            return;
        };
        if was.same(&now) {
            return;
        }
        if was.entry != now.entry {
            if let Some(entry) = was.entry {
                by_entry.remove(&(entry, slot));
            }
            if let Some(entry) = now.entry {
                by_entry.insert((entry, slot));
            }
        }
        if (was.watch, was.window) != (now.watch, now.window) {
            by_watch.of(was.window).remove(was.watch, slot);
            by_watch.of(now.window).insert(now.watch, slot);
        }
        match (&was.copy, &now.copy) {
            (Some(a), Some(b)) if std::sync::Arc::ptr_eq(&a.0, &b.0) => {
                if (a.1, a.2) != (b.1, b.2)
                    && let Some(span) = spans.get_mut(&(std::sync::Arc::as_ptr(&a.0) as usize))
                {
                    let before = span.covers();
                    span.add(b.1, b.2);
                    span.remove(a.1, a.2);
                    kept.changed(span.moved(before));
                }
            }
            (before, after) => {
                if let Some(copy) = before {
                    kept.changed(leave_span(spans, copy));
                    *views -= 1;
                }
                if let Some(copy) = after {
                    kept.changed(join_span(spans, copy));
                    *views += 1;
                }
            }
        }
        *was = now;
    }

    /// Returns the cached snapshot of `(shadow, min_from, max_to)` for every
    /// copy in `spans`, rebuilding only when a span was added, removed, or
    /// changed its outer endpoints.
    fn published_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        let snapshot = self.kept.published.get_or_insert_with(|| {
            // A range gives Arc's collector a trusted length, so it can fill
            // the slice directly under HEAP_PICKS. Collecting map values
            // directly still stages through a Vec on the pinned toolchain.
            let mut spans = self.spans.values();
            (0..spans.len())
                .map(|_| {
                    let span = spans.next().expect("exact number of spans in the borrowed map");
                    (span.shadow.clone(), span.min_from, span.max_to)
                })
                .collect()
        });
        snapshot.clone()
    }

    /// [`Picks::published_spans`] of the copies a pass brings up to date
    /// alone (`mirrored`): made anew only when one of those came, went or
    /// moved an outer endpoint.
    fn mirrored_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        let snapshot = self.kept.mirrored.get_or_insert_with(|| {
            let built: Vec<_> = self
                .spans
                .values()
                .filter(|span| !span.held)
                .map(|span| (span.shadow.clone(), span.min_from, span.max_to))
                .collect();
            std::sync::Arc::from(built)
        });
        snapshot.clone()
    }

    /// The copies a pass only has its list hold, as one object
    /// (`held_set`), and whether it was made anew: only when one of those
    /// came or went since the last ask. A pass between two such changes
    /// counts no copy up and reads none.
    fn held_set(&mut self) -> (std::sync::Arc<crate::host::HeldSet<T>>, bool) {
        let made = self.kept.held_set.is_none();
        let set = self.kept.held_set.get_or_insert_with(|| {
            let mut copies = Vec::new();
            let mut buffers = Vec::new();
            let mut objects = Vec::new();
            let mut seen = crate::host::FastSet::default();
            for span in self.spans.values().filter(|span| span.held) {
                if let Some(object) = span.shadow.held_object()
                    && seen.insert(std::sync::Arc::as_ptr(object) as usize)
                {
                    objects.push(object.clone());
                }
                buffers.push(span.shadow.card_buffer());
                copies.push(span.shadow.clone());
            }
            crate::host::HeldSet::new(copies, buffers, objects)
        });
        (set.clone(), made)
    }

    /// What a pass brings up to date and what its list holds. With
    /// `held_as_set` ([`HELD_SET`]): the spans of the copies it brings up to
    /// date ([`Picks::mirrored_spans`]) and the copies it only holds as one
    /// set ([`Picks::held_set`]), with whether the set was made anew; else
    /// every span ([`Picks::published_spans`]) and no set.
    fn pass_copies(
        &mut self,
        held_as_set: bool,
    ) -> (std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>, Option<(std::sync::Arc<crate::host::HeldSet<T>>, bool)>)
    {
        if held_as_set {
            let held = self.held_set();
            (self.mirrored_spans(), Some(held))
        } else {
            (self.published_spans(), None)
        }
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked<T>>, alive: bool, now: Option<&Picked<T>>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

#[cfg(test)]
mod promoted_places_tests {
    use super::{PromotedBind, PromotedPlace, PromotedPlaces, PromotedView, promoted_len};

    #[test]
    fn a_root_view_begins_on_16_bytes_and_the_program_adds_the_rest() {
        // A view of 64 bytes at byte 0x1238 of its host buffer, 0x400 bytes before the buffer's end.
        let place = PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes");
        assert_eq!(place, PromotedPlace { gpu: 0x7000_1230, shift: 2, len: 64, room: 0x408 });
        // On 16 bytes nothing is added; 4 and 12 bytes early are one and three dwords.
        assert_eq!(PromotedPlace::of(0x7000_1230, 0x1230, 64, 0x400).map(|p| (p.gpu, p.shift)), Some((0x7000_1230, 0)));
        assert_eq!(PromotedPlace::of(0x7000_1234, 0x1234, 64, 0x400).map(|p| (p.gpu, p.shift)), Some((0x7000_1230, 1)));
        assert_eq!(PromotedPlace::of(0x7000_123c, 0x123c, 64, 0x400).map(|p| (p.gpu, p.shift)), Some((0x7000_1230, 3)));
        // Off 4 bytes there is no such view.
        for off in [1, 2, 3, 5, 6, 7] {
            assert_eq!(PromotedPlace::of(0x7000_1230 + off, 0x1230 + off, 64, 0x400), None, "{off}");
        }
    }

    #[test]
    fn a_view_is_bound_only_where_it_holds_every_byte_the_program_reads() {
        let place = PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes");
        assert_eq!(place.reaching(4), Some((0x7000_1230, 2)));
        assert_eq!(place.reaching(64), Some((0x7000_1230, 2)));
        // A structure of 68 bytes read from a view of 64: one dword would lie past it.
        assert_eq!(place.reaching(68), None);
        // A view that passes its host buffer's end holds what the buffer does.
        let cut = PromotedPlace::of(0x7000_1238, 0x1238, 64, 48).expect("on 4 bytes");
        assert_eq!((cut.reaching(48), cut.reaching(52)), (Some((0x7000_1230, 2)), None));
        // A view of no bytes is never bound.
        let empty = PromotedPlace::of(0x7000_1230, 0x1230, 0, 0x400).expect("on 4 bytes");
        assert_eq!(empty.reaching(4), None);
    }

    #[test]
    fn a_place_is_found_again_for_the_same_record_under_the_same_key_only() {
        let place = PromotedView::At(PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes"));
        let (record, other) = ([1, 2, 3, 4], [1, 2, 3, 5]);
        // (list, refreshes emptied), changes of the host copies, write locks opened.
        let key = ((7, 0), 40, 3);
        let mut places = PromotedPlaces::default();
        assert_eq!(places.find(key, &record), None);
        places.keep(record, place);
        // A record with no place (a typed view, say) is remembered as that.
        places.keep(other, PromotedView::Unfit);
        assert_eq!(places.find(key, &record), Some(place));
        assert_eq!(places.find(key, &other), Some(PromotedView::Unfit));
        assert_eq!(places.find(key, &[9, 9, 9, 9]), None);
        // Another list, a title copy, a change of the host copies, a write lock opened:
        // each is looked for again, and going back to a key brings nothing back.
        for moved in [((8, 0), 40, 3), ((7, 1), 40, 3), ((7, 0), 41, 3), ((7, 0), 40, 4)] {
            places.keep(record, place);
            assert_eq!(places.find(moved, &record), None, "{moved:?}");
            assert_eq!(places.find(key, &record), None, "{moved:?}");
        }
        places.keep(record, place);
        places.clear();
        assert_eq!(places.find(key, &record), None);
    }

    #[test]
    fn a_lane_answers_the_record_it_last_saw_under_the_same_key_only() {
        let place = PromotedView::At(PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes"));
        let (record, other) = ([1, 2, 3, 4], [1, 2, 3, 5]);
        let key = ((7, 0), 40, 3);
        let mut places = PromotedPlaces::default();
        let lane = PromotedPlaces::lane(true, 3);
        assert_ne!(lane, PromotedPlaces::lane(false, 3));
        assert_eq!(places.find_at(lane, key, &record), None);
        places.keep_at(lane, record, place);
        assert_eq!(places.find_at(lane, key, &record), Some(place));
        // Another record at the lane is looked up by record, and takes the lane.
        places.keep(other, PromotedView::Zeros);
        assert_eq!(places.find_at(lane, key, &other), Some(PromotedView::Zeros));
        assert_eq!(places.find_at(lane, key, &record), Some(place));
        // A key moved forgets the lanes as it forgets the records.
        assert_eq!(places.find_at(lane, ((7, 1), 40, 3), &record), None);
        assert_eq!(places.find_at(lane, key, &record), None);
        places.keep_at(lane, record, place);
        places.clear();
        assert_eq!(places.find_at(lane, key, &record), None);
    }

    #[test]
    fn a_view_read_checked_is_told_its_own_bytes_and_the_dwords_the_buffer_has_behind_them() {
        // 64 bytes at byte 0x1238 (two dwords early), 0x400 bytes before the buffer's end: its
        // size, and three dwords more that a load across its end may touch.
        let place = PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes");
        assert_eq!(place.sized(0), Some((0x7000_1230, 2, 64 | 3)));
        assert_eq!(place.sized(64), Some((0x7000_1230, 2, 64 | 3)));
        // Unchecked reads past the view: not bound, as without checked reads.
        assert_eq!(place.sized(68), None);
        // Two dwords behind the view, and none.
        let near = PromotedPlace::of(0x7000_1238, 0x1238, 64, 72).expect("on 4 bytes");
        assert_eq!(near.sized(0), Some((0x7000_1230, 2, 64 | 2)));
        let cut = PromotedPlace::of(0x7000_1238, 0x1238, 64, 40).expect("on 4 bytes");
        assert_eq!(cut.sized(0), Some((0x7000_1230, 2, 40)));
        // Fewer than 16 bytes of the buffer from the root view's first: a read that gives
        // zeros would read past it, so zeros are bound.
        let tail = PromotedPlace::of(0x7000_1230, 0x1230, 8, 8).expect("on 4 bytes");
        assert_eq!(tail.sized(0), None);
        let tail = PromotedPlace::of(0x7000_1238, 0x1238, 8, 8).expect("on 4 bytes");
        assert_eq!(tail.sized(0), Some((0x7000_1230, 2, 8)));
        // The size stays below 2 GiB.
        let huge = PromotedPlace::of(0x7000_1230, 0x1230, 1 << 33, 1 << 33).expect("on 4 bytes");
        assert_eq!(huge.sized(0).map(|b| b.2), Some(larp_shader::emit::PROMOTED_SIZE_MOST | 3));
    }

    #[test]
    fn a_root_view_stands_for_a_view_only_where_every_read_finds_what_the_table_gives() {
        // 64 bytes with the buffer going on: reads up to 64 bytes unchecked, and any checked.
        let place = PromotedPlace::of(0x7000_1238, 0x1238, 64, 0x400).expect("on 4 bytes");
        assert!(place.stands(64, false) && place.stands(64, true) && place.stands(0, true));
        // A view of 8 bytes and a load of 16 at its start: the table gives two dwords and two
        // zeros, a root view either all four or none.
        let short = PromotedPlace::of(0x7000_1230, 0x1230, 8, 0x400).expect("on 4 bytes");
        assert!(!short.stands(16, false) && !short.stands(16, true));
        assert!(short.stands(8, false) && short.stands(0, true));
        // The buffer ends with the view, or fewer than three dwords behind it: a checked load
        // across the end would lose the dwords before it. One that only reads inside is right.
        for behind in [0, 4, 8] {
            let last = PromotedPlace::of(0x7000_1230, 0x1230, 64, 64 + behind).expect("on 4 bytes");
            assert!(!last.stands(0, true), "{behind}");
            assert!(last.stands(64, false), "{behind}");
        }
        let last = PromotedPlace::of(0x7000_1230, 0x1230, 64, 64 + 12).expect("on 4 bytes");
        assert!(last.stands(0, true));
        // A view of no bytes reads zeros, through a root view as through the table.
        let empty = PromotedPlace::of(0x7000_1230, 0x1230, 0, 0x400).expect("on 4 bytes");
        assert!(empty.stands(16, false) && empty.stands(16, true));
    }

    #[test]
    fn only_a_view_named_by_its_place_in_the_heap_view_reads_on_past_its_end() {
        // 64 bytes of a copy that goes on for 0x400: a view in the heap ends at its own end.
        assert_eq!(promoted_len(false, 64, 0x400), 64);
        // It ends with its copy where that is shorter.
        assert_eq!(promoted_len(false, 64, 48), 48);
        // The fed heap's bytes, read in the heap view, go on (culling passes read there).
        assert_eq!(promoted_len(true, 64, 0x400), 0x400);
    }

    #[test]
    fn a_program_is_told_the_shifts_and_sizes_of_its_own_views_only() {
        use larp_shader::emit::{USER_PROMOTED_SHIFTS, USER_PROMOTED_SIZE, USER_ZERO};
        let mut bind = PromotedBind { shifts: 0b1001, ..Default::default() };
        bind.sizes[1] = 64 | 3;
        assert_eq!(bind.word(USER_PROMOTED_SHIFTS, 0), Some(0b1001));
        assert_eq!(bind.word(USER_PROMOTED_SIZE, 1), Some(64 | 3));
        // A place with zeros bound, and one no program has: no byte is inside.
        assert_eq!(bind.word(USER_PROMOTED_SIZE, 0), Some(0));
        assert_eq!(bind.word(USER_PROMOTED_SIZE, 200), Some(0));
        assert_eq!(bind.word(USER_ZERO, 0), None);
    }

    #[test]
    fn places_take_no_memory_until_one_is_kept() {
        let mut places = PromotedPlaces::default();
        places.clear();
        assert_eq!((places.last.capacity(), places.at.capacity()), (0, 0));
        places.keep_at(0, [1, 2, 3, 4], PromotedView::Zeros);
        assert_eq!(places.last.len(), super::PROMOTED_LANES);
    }
}

#[cfg(test)]
mod joined_in_place_tests {
    use super::joined;

    #[test]
    fn joins_overlapping_adjacent_and_nested_ranges_in_place() {
        let mut ranges = Vec::with_capacity(16);
        ranges.extend([
            (20, 30),
            (10, 20),
            (12, 15),
            (35, 40),
            (35, 38),
            (50, 60),
        ]);
        let capacity = ranges.capacity();

        let joined = joined(ranges);

        assert_eq!(joined, [(10, 30), (35, 40), (50, 60)]);
        assert_eq!(joined.capacity(), capacity);
    }

    #[test]
    fn joins_empty_ranges_without_allocating() {
        let ranges = Vec::<(u64, u64)>::new();
        let joined = joined(ranges);
        assert!(joined.is_empty());
    }
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
#[cfg(test)]
fn root_view(
    list: &HostList,
    cursor: &mut crate::host::ScratchCursor,
    memo: &mut Memo,
    address: u64,
    size: u64,
) -> Option<u64> {
    let mut _transient = false;
    root_view_tracked(list, cursor, memo, address, size, &mut _transient)
}

fn root_view_tracked(
    list: &HostList,
    cursor: &mut crate::host::ScratchCursor,
    memo: &mut Memo,
    address: u64,
    size: u64,
    used_transient: &mut bool,
) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.find(address, 1, Asker::RootCbv)?;
    let left = shadow.left(address);
    #[cfg(feature = "diagnostics")]
    crate::copystat::ROOT_WINDOW_REACH.note(shadow.window(), size, left);
    let len = left.min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return Some(gpu);
    }
    // Unaligned root CBVs copy live bytes into per-draw scratch or card
    // constants, so they cannot be skipped by the fast-bind cache.
    *used_transient = true;
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    let card = if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        let card = list.card_constants(&shadow, address, len);
        if card.is_some() {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[6].fetch_add(1, Ordering::Relaxed);
        } else {
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
        }
        card
    } else {
        None
    };
    constants_or_fill(list, address, len, crate::host::StepFrom::FillRoot, card, || {
        cursor.view(list, len).map(|(_, _, gpu, data)| (gpu, data))
    })
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        // SAFETY: a live buffer.
        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// The address a root view reads: `resolved`, where the title's view came to in a host copy,
/// or with none a buffer of zeros (`zeros` makes it, so it is asked only then), what a null
/// view reads. A root view left unset is undefined.
fn root_source(resolved: Option<u64>, zeros: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(zeros)
}

/// A fallback root address (or a failed preferred upload allocation) is not
/// a resolved binding. The same list can obtain scratch or a copy on its
/// next bind without changing any of the fast-bind key's epochs.
#[inline]
fn resolved_for_fast_bind<T>(resolved: Option<T>, eligible: &mut bool) -> Option<T> {
    *eligible &= resolved.is_some();
    resolved
}

/// [`resolved_for_fast_bind`] for the root SRV the title set at `address`.
/// A null address is the title's own answer: zeros are what it reads, no
/// later bind finds more, and setting the root again ends the kept bind.
#[inline]
fn root_srv_for_fast_bind(address: u64, resolved: Option<u64>, eligible: &mut bool) -> Option<u64> {
    if crate::shadow::in_null_page(address) {
        return resolved;
    }
    resolved_for_fast_bind(resolved, eligible)
}

/// Binds host address `gpu` as the root view of `kind` (`Arg::Srv` or
/// `Arg::Cbv`) at `param`, or with none the buffer of zeros
/// (`crate::shadow::zeros`, 64 KiB: the most a constant buffer view reads).
/// False if there is nothing to bind.
fn root_at(
    sent: &mut Sent,
    list: &HostList,
    kind: Arg,
    gpu: Option<u64>,
    param: u32,
    compute: bool,
) -> bool {
    let Some(gpu) = root_source(gpu, crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, kind, gpu) };
    true
}

/// The bytes of a vertex or index buffer view of `size` bytes that the host
/// copy ending `left` bytes past the view's address can back: the whole
/// view unless the copy ends first (a streamed piece's copy answers its
/// address whatever length was asked, `crate::shadow::found`), as a view
/// longer than its buffer is invalid on the host. 0: nothing to read.
fn backed_view_size(size: u32, left: u64) -> u32 {
    u32::try_from(left).map_or(size, |left| size.min(left))
}

/// The size an index buffer view of `size` bytes is bound with ([`backed_view_size`]), or
/// `None`: the copy has no bytes at its address (whatever size the title set: the address may
/// lie past the copy's end), which no indexed draw can read. A view the title set to no bytes
/// at an address inside the copy stays one.
fn index_view_size(size: u32, left: u64) -> Option<u32> {
    if left == 0 {
        return None;
    }
    Some(backed_view_size(size, left))
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    had: [Vec<Had>; 2],
}

impl Sent {
    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants use Sent::constants"),
            }
        }
    }

    /// Update the same per-list state used by begin and forget, returning
    /// the word range the caller must write at this bind point.
    fn update_constants(&mut self, compute: bool, param: u32, values: &[u32]) -> std::ops::Range<usize> {
        let had = self.at(compute, param);
        let previous = (had.kind == Arg::Constants as u8).then_some(had.words.as_slice());
        let range = constant_span(previous, values);
        if range.is_empty() {
            return range;
        }
        had.kind = Arg::Constants as u8;
        let changed = &values[range.clone()];
        if had.words.len() == values.len() {
            had.words[range.clone()].copy_from_slice(changed);
        } else {
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        range
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let range = self.update_constants(compute, param, values);
        if range.is_empty() {
            add(N::RootConstantsSame, 1);
            return;
        }
        let changed = &values[range.clone()];
        add(N::RootConstants, 1);
        let (l, count, offset) = (&list.list, changed.len() as u32, range.start as u32);
        // SAFETY: the caller covers the parameter. Words outside the span are
        // already set on this list for this signature and bind point.
        unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            }
        }
    }
}

// D3D12 preserves untouched root constants. Keep one call even when
// unchanged words separate the first and last changed word.
fn constant_span(old: Option<&[u32]>, new: &[u32]) -> std::ops::Range<usize> {
    let Some(old) = old.filter(|v| v.len() == new.len()) else {
        return 0..new.len();
    };
    if old == new {
        return 0..0;
    }
    let first = old.iter().zip(new).position(|(a, b)| a != b).unwrap();
    let tail = old[first + 1..]
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    first..new.len() - tail
}
#[cfg(test)]
mod name_again_tests {
    use super::{OWED, SHAPE, name_again, sized_for, whole};
    use crate::tablefill::{self, CBV, CLASS_SHIFT, Described, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    fn named(now: &[u32], before: &[u32]) -> (bool, Vec<u32>) {
        let mut entries = before.to_vec();
        let same = name_again(&mut entries, now.iter().copied(), now.len());
        (same, entries)
    }

    #[test]
    fn the_same_entries_keep_what_the_walks_found() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        // (The list before keeps its entries' other bits: they are not the shape.)
        let before = [
            entry(0, SRV) | OWED,
            entry(1, SRV),
            entry(4, UAV) | 1 << 30,
            entry(7, CBV),
        ];
        assert_eq!(named(&now, &before), (true, before.to_vec()));
        assert_eq!(named(&[], &[]), (true, vec![]));
    }

    /// Whatever differs, the entries are those of the layout now, with
    /// nothing of the walks of the list before.
    #[test]
    fn another_index_class_or_length_is_named_anew() {
        let now = [entry(0, SRV), entry(1, SRV), entry(2, CBV)];
        let marked = |k, class| entry(k, class) | OWED | 1 << 30 | 1 << 27;
        for before in [
            vec![marked(0, SRV), marked(3, SRV), marked(2, CBV)],
            vec![marked(0, SRV), marked(1, UAV), marked(2, CBV)],
            vec![marked(0, SRV), marked(1, SRV)],
            vec![
                marked(0, SRV),
                marked(1, SRV),
                marked(2, CBV),
                marked(3, CBV),
            ],
            vec![],
        ] {
            assert_eq!(named(&now, &before), (false, now.to_vec()), "{before:x?}");
        }
        assert_eq!(named(&[], &[marked(0, SRV)]), (false, vec![]));
    }

    /// Issue 3844: seven entries and seven before them, with six records,
    /// was built from the list before and wrote a seventh record.
    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        assert!(!whole(7, 7, 6, 7, 7));
        assert!(!whole(7, 7, 8, 7, 7));
        assert!(!whole(7, 7, 7, 6, 7));
        assert!(whole(7, 7, 7, 7, 7));
    }

    /// The words and the places are read and written by an entry's index
    /// in the same build: a list before whose sizes are not a whole build's
    /// for the table does not carry either.
    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }

    // Build the transient layout byte format consumed by tablefill::iter.
    fn synthetic_layout(entries: usize, changed: Option<usize>) -> Vec<u8> {
        assert!((1..=765).contains(&entries));
        let mut layout = vec![0; 24 + entries * std::mem::size_of::<u32>()];
        layout[8..10].copy_from_slice(&1024u16.to_le_bytes());
        let srv = entries.min(u8::MAX as usize);
        let uav = (entries - srv).min(u8::MAX as usize);
        let cbv = entries - srv - uav;
        layout[11] = srv as u8;
        layout[13] = uav as u8;
        layout[15] = cbv as u8;
        for (i, word) in layout[24..].chunks_exact_mut(4).enumerate() {
            let slot = if Some(i) == changed { 1023 } else { i as u32 };
            word.copy_from_slice(&(slot << 16).to_le_bytes());
        }
        layout
    }

    fn described(layout: &[u8]) -> Described {
        Described::Transient(layout.as_ptr() as usize as u64)
    }

    fn old_names_the_same(entries: &[u32], before: &[u32]) -> bool {
        entries.len() == before.len()
            && entries
                .iter()
                .zip(before)
                .all(|(e, old)| (e ^ old) & SHAPE == 0)
    }

    // Mirrors the former swap, materialize, and second-pass comparison.
    fn old_build(
        entries: &mut Vec<u32>,
        before: &mut Vec<u32>,
        described: Described,
        records: usize,
    ) -> bool {
        std::mem::swap(entries, before);
        entries.clear();
        let count = tablefill::entries(described, entries).expect("synthetic descriptor layout");
        std::hint::black_box(count);
        old_names_the_same(entries, before)
            && whole(
                count,
                entries.len(),
                records,
                count.max(1) as usize,
                count.max(1) as usize,
            )
    }

    // Runs the production streaming iterator and name comparison.
    fn new_build(entries: &mut Vec<u32>, described: Described, records: usize) -> bool {
        let (count, layout) = tablefill::iter(described).expect("synthetic descriptor layout");
        let most = layout.remaining_upper_bound();
        std::hint::black_box(count);
        name_again(entries, layout, most)
            && whole(
                count,
                entries.len(),
                records,
                count.max(1) as usize,
                count.max(1) as usize,
            )
    }

    fn reset_old(entries: &mut Vec<u32>, before: &mut Vec<u32>, described: Described) {
        entries.clear();
        tablefill::entries(described, entries).expect("synthetic descriptor layout");
        before.clear();
    }

    fn reset_new(entries: &mut Vec<u32>, described: Described) {
        entries.clear();
        tablefill::entries(described, entries).expect("synthetic descriptor layout");
    }

    fn time_old(
        entries: &mut Vec<u32>,
        before: &mut Vec<u32>,
        a: Described,
        b: Described,
        records: usize,
        changed: bool,
        iterations: usize,
    ) -> (f64, usize) {
        let start = std::time::Instant::now();
        let mut same = 0;
        for i in 0..iterations {
            let layout = if changed && i % 2 == 0 { b } else { a };
            same += usize::from(old_build(entries, before, layout, records));
        }
        std::hint::black_box(same);
        (start.elapsed().as_nanos() as f64 / iterations as f64, same)
    }

    fn time_new(
        entries: &mut Vec<u32>,
        a: Described,
        b: Described,
        records: usize,
        changed: bool,
        iterations: usize,
    ) -> (f64, usize) {
        let start = std::time::Instant::now();
        let mut same = 0;
        for i in 0..iterations {
            let layout = if changed && i % 2 == 0 { b } else { a };
            same += usize::from(new_build(entries, layout, records));
        }
        std::hint::black_box(same);
        (start.elapsed().as_nanos() as f64 / iterations as f64, same)
    }

    fn median(samples: &mut [f64]) -> f64 {
        samples.sort_by(|a, b| a.total_cmp(b));
        samples[samples.len() / 2]
    }

    /// Compares materialize/compare plus `whole` with streaming name matching plus the same guard.
    /// Run with cargo test --release -p larp-gpu --lib draw::name_again_tests::descriptor_layout_name_check_benchmark -- --ignored --nocapture.
    /// Retained bytes include Vec headers and capacity payload; capacity growth excludes allocator metadata.
    #[test]
    #[ignore = "manual descriptor-layout hot-path benchmark"]
    fn descriptor_layout_name_check_benchmark() {
        const SAMPLES: usize = 5;
        const ITERATIONS: usize = 5_000;
        println!(
            "warmup_builds=2, samples={SAMPLES}, iterations_per_sample={ITERATIONS}; retained includes Vec headers; capacity growth excludes allocator metadata"
        );
        println!(
            "entries,mode,old_ns_per_build,old_Mentries_per_s,new_ns_per_build,new_Mentries_per_s,old_retained_vec_bytes,new_retained_vec_bytes,old_warmup_capacity_growth_bytes_over_2_builds,new_warmup_capacity_growth_bytes_over_2_builds,old_steady_capacity_growth_bytes_per_build,new_steady_capacity_growth_bytes_per_build"
        );

        for count in [16, 64, 256, 512, 765] {
            let layout_a = synthetic_layout(count, None);
            let layout_b = synthetic_layout(count, Some(count - 1));
            let a = described(&layout_a);
            let b = described(&layout_b);

            let mut old_entries = Vec::new();
            let mut old_before = Vec::new();
            tablefill::entries(a, &mut old_entries).expect("initial old layout");
            let mut new_entries = Vec::new();
            tablefill::entries(a, &mut new_entries).expect("initial new layout");

            let old_initial_capacity = old_entries.capacity() + old_before.capacity();
            let new_initial_capacity = new_entries.capacity();
            for i in 0..2 {
                let next = if i % 2 == 0 { b } else { a };
                std::hint::black_box(old_build(&mut old_entries, &mut old_before, next, count));
                std::hint::black_box(new_build(&mut new_entries, next, count));
            }

            let old_capacity = old_entries.capacity() + old_before.capacity();
            let new_capacity = new_entries.capacity();
            let old_warmup_growth =
                (old_capacity - old_initial_capacity) * std::mem::size_of::<u32>();
            let new_warmup_growth =
                (new_capacity - new_initial_capacity) * std::mem::size_of::<u32>();
            let old_retained =
                2 * std::mem::size_of::<Vec<u32>>() + old_capacity * std::mem::size_of::<u32>();
            let new_retained =
                std::mem::size_of::<Vec<u32>>() + new_capacity * std::mem::size_of::<u32>();

            for (changed, mode) in [(false, "stable"), (true, "late-change")] {
                let mut old_samples = Vec::with_capacity(SAMPLES);
                let mut new_samples = Vec::with_capacity(SAMPLES);
                let old_capacity_before = old_entries.capacity() + old_before.capacity();
                let new_capacity_before = new_entries.capacity();

                for sample in 0..SAMPLES {
                    if sample % 2 == 0 {
                        reset_old(&mut old_entries, &mut old_before, a);
                        let (ns, same) = time_old(
                            &mut old_entries,
                            &mut old_before,
                            a,
                            b,
                            count,
                            changed,
                            ITERATIONS,
                        );
                        assert_eq!(same, if changed { 0 } else { ITERATIONS });
                        old_samples.push(ns);

                        reset_new(&mut new_entries, a);
                        let (ns, same) =
                            time_new(&mut new_entries, a, b, count, changed, ITERATIONS);
                        assert_eq!(same, if changed { 0 } else { ITERATIONS });
                        new_samples.push(ns);
                    } else {
                        reset_new(&mut new_entries, a);
                        let (ns, same) =
                            time_new(&mut new_entries, a, b, count, changed, ITERATIONS);
                        assert_eq!(same, if changed { 0 } else { ITERATIONS });
                        new_samples.push(ns);

                        reset_old(&mut old_entries, &mut old_before, a);
                        let (ns, same) = time_old(
                            &mut old_entries,
                            &mut old_before,
                            a,
                            b,
                            count,
                            changed,
                            ITERATIONS,
                        );
                        assert_eq!(same, if changed { 0 } else { ITERATIONS });
                        old_samples.push(ns);
                    }
                }

                let old_steady_growth = (old_entries.capacity() + old_before.capacity()
                    - old_capacity_before)
                    * std::mem::size_of::<u32>();
                let new_steady_growth =
                    (new_entries.capacity() - new_capacity_before) * std::mem::size_of::<u32>();
                let builds = (SAMPLES * ITERATIONS) as f64;
                let old_ns = median(&mut old_samples);
                let new_ns = median(&mut new_samples);
                let old_rate = count as f64 * 1_000.0 / old_ns;
                let new_rate = count as f64 * 1_000.0 / new_ns;

                println!(
                    "{count},{mode},{old_ns:.1},{old_rate:.3},{new_ns:.1},{new_rate:.3},{old_retained},{new_retained},{old_warmup_growth},{new_warmup_growth},{:.3},{:.3}",
                    old_steady_growth as f64 / builds,
                    new_steady_growth as f64 / builds,
                );
            }
        }
    }
}

#[cfg(test)]
mod constant_span_tests {
    use super::{State, constant_span};

    #[test]
    fn root_changes_and_list_reset_invalidate_cached_words() {
        let mut state = State::default();
        let a = [1, 2, 3, 4];
        let b = [1, 9, 3, 4];
        // Stand in only for the D3D12 call. Use the real signature cache,
        // invalidation operations and range selection on both bind points.
        state.bind_root_if_changed(false, 1, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..4);
        state.bind_root_if_changed(false, 1, || panic!("same signature rebound"));
        assert_eq!(state.sent.update_constants(false, 0, &b), 1..2);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..0);

        // An isolated word write invalidates just its parameter.
        state.sent.forget(false, 0);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..0);

        // A graphics signature change leaves the compute arguments intact.
        state.bind_root_if_changed(false, 2, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 1..2);
        state.host_compute_lost();
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..0);

        // Reset and reuse the same list, signatures and values.
        state.reset(std::ptr::null());
        state.bind_root_if_changed(false, 2, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
    }

    #[test]
    fn root_invalidation_and_constant_span() {
        let a = [1, 2, 3, 4, 5, 6];
        let b = [1, 7, 3, 8, 5, 6];
        assert_eq!(constant_span(None, &a), 0..6);
        assert_eq!(constant_span(Some(&a[..3]), &a), 0..6);
        assert_eq!(constant_span(Some(&a), &a), 0..0);
        assert_eq!(constant_span(Some(&a), &b), 1..4);
    }

    #[test]
    fn changing_constants_reconstruct_every_word() {
        let mut seed = 23u64;
        for len in 1..=64 {
            let mut old = vec![0; len];
            for i in 0..500 {
                let mut new = old.clone();
                for _ in 0..i % 9 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    new[(seed >> 32) as usize % len] = seed as u32;
                }
                let r = constant_span((i % 13 != 0).then_some(old.as_slice()), &new);
                if i % 13 == 0 {
                    assert_eq!(r, 0..len);
                }
                old[r.clone()].copy_from_slice(&new[r]);
                assert_eq!(old, new);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Records the expansion of a checked range of whole rectangles.
/// Returns false for a piece address with no live piece at recording time.
///
/// # Safety
/// The list must own writable scratch at `to` for twice `vertex_len` bytes
/// through every submission. A non-piece source must be a checked title buffer.
unsafe fn defer_rect_read(
    list: &HostList,
    from: u64,
    vertex_len: u64,
    to: usize,
    stride: usize,
    elements: Vec<(u32, u32)>,
) -> bool {
    let (from, piece) = crate::pieces::readable_piece(from, vertex_len, crate::pieces::Reader::Rects);
    if crate::pieces::holds(from, 1) {
        return false;
    }
    let (from, len) = (from as usize, vertex_len as usize);
    list.defer_host_read(from as *const u8, len, move || {
        // Wait for mapping changes before taking the pieces lock.
        let _mapped = crate::watch::title_memory_reading(from, len);
        // SAFETY: the caller checked the doubled size and owns the scratch through submission.
        let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len * 2) };
        if let Some(piece) = piece {
            // Deferred reads execute serially on the submitting thread. Grow its
            // snapshot outside STATE, then recheck ownership under the copy lock.
            thread_local! {
                static SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            let copied = SNAPSHOT.with_borrow_mut(|src| {
                if src.len() < len {
                    // A stale or padded range must not grow the snapshot.
                    piece.with_source(from, len, || Some(()))?;
                    src.resize(len, 0);
                }
                piece.with_source(from, len, || {
                    crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len).then_some(())
                })?;
                // Expansion only needs the snapshot, so release can proceed now.
                crate::primitive::expand_rects(&src[..len], dst, stride, &elements);
                Some(())
            });
            if copied.is_none() {
                dst.fill(0);
                crate::pieces::rects_gone();
            }
            return;
        }
        // SAFETY: the caller checked the title buffer and its mapping is held.
        let src = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
        crate::primitive::expand_rects(src, dst, stride, &elements);
    });
    true
}

/// The scratch (or vertex-range) size `rects * factor * stride`, refusing
/// overflow instead of wrapping: a wrapped size would hand the GPU a tiny
/// buffer for a huge draw.
fn rects_scratch_len(rects: u64, factor: u64, stride: u64) -> Option<u64> {
    rects.checked_mul(factor)?.checked_mul(stride)
}

/// The bits of a list's entry its table's layout gives: its index and class.
const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;

/// Makes `entries`, those of the list before with what its walks found, the
/// entries `layout` names now (`most` at most). True where they are the same
/// ones in the same order: only then can a list be built from the list before
/// ([`State::stand`]), and only then do they keep what the walks found.
fn name_again(entries: &mut Vec<u32>, mut layout: impl Iterator<Item = u32>, most: usize) -> bool {
    let mut at = 0;
    let other = loop {
        match layout.next() {
            Some(e) if entries.get(at).is_some_and(|old| (e ^ old) & SHAPE == 0) => at += 1,
            e => break e,
        }
    };
    if other.is_none() && at == entries.len() {
        return true;
    }
    entries.truncate(at);
    entries.iter_mut().for_each(|e| *e &= SHAPE);
    if let Some(e) = other {
        entries.reserve(most.saturating_sub(at));
        entries.push(e);
        entries.extend(layout);
    }
    false
}

/// Whether the list before holds a record for each of its entries, and words
/// and places for a table of `count` slots ([`sized_for`]). That is the
/// list's own invariant, and a list that breaks it is built whole: a build
/// from it would read and write records it does not have.
fn whole(count: u32, entries: usize, records: usize, words: usize, at: usize) -> bool {
    records == entries && sized_for(count, words, at)
}

/// Whether the words of the list before, and the places of their entries,
/// are sized as a whole build sizes them for a table of `count` slots (a
/// word and a place for each slot, one of each for an empty table). A build
/// from the list before reads and writes both by an entry's index, so a
/// list whose sizes are others is built whole, as one short of records is.
fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

/// Number of leading vertex-buffer slots to bind for active input-slot bitmask
/// `slots` (`0..=32`): `0` when no slots are active, else `highest_bit + 1`.
fn vertex_slot_count(slots: u32) -> usize {
    (32 - slots.leading_zeros()) as usize
}

/// Whether the vertex range `[first, first + count)` fits a buffer of `size`
/// bytes at `stride` bytes per vertex. The sum is taken in u64: added in u32,
/// `first + count` wraps, and a wrapped range would hand the GPU a tiny
/// vertex span for a huge draw.
fn vertices_fit(first: u32, count: u32, stride: u64, size: u64) -> bool {
    let last = u64::from(first) + u64::from(count);
    match last.checked_mul(stride) {
        Some(len) => len <= size,
        None => false,
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    #[inline]
    fn invalidate_fast_bind(&mut self, compute: bool) {
        self.fast_bind[usize::from(compute)].invalidate();
    }

    #[inline]
    fn invalidate_fast_bind_all(&mut self) {
        self.fast_bind[0].invalidate();
        self.fast_bind[1].invalidate();
    }

    fn fast_bind_key(&self, list: &HostList, pso: usize, root: usize) -> FastBindKey {
        FastBindKey {
            read_key: list.read_key(),
            moved: crate::descriptor::stage::moved(),
            live: self.live.serial(),
            host_rests: list.rests(),
            part: self.part,
            pso,
            root,
            heaps: self.heaps,
            quad_bits: self.quad_bits,
            stage_seq: crate::descriptor::stage::seq(),
            bufobj_opened: crate::bufobj::opened(),
            ended_count: crate::descriptor::ended_count(),
            frame: crate::frame::current(),
            table_fill_gen: self.next_table_fill_gen,
        }
    }

    fn bind_root_if_changed(&mut self, compute: bool, root: usize, set: impl FnOnce()) {
        if self.host_roots[usize::from(compute)] != root {
            set();
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
            self.invalidate_fast_bind(compute);
        }
    }

    /// End the reservation before closing or handing off this host list.
    pub(crate) fn flush_scratch(&mut self, list: &HostList) {
        self.cursor.flush(list);
    }

    pub(crate) fn reset(&mut self, pipeline: This) {
        if !std::mem::take(&mut self.recycled_clean) {
            self.clear();
        }
        self.pipeline = pipeline as usize;
        self.invalidate_fast_bind_all();
    }

    /// Marks this draw state dirty so the next [`Self::reset`] runs a full
    /// [`Self::clear`] instead of skipping it.
    #[inline]
    pub(crate) fn mark_used(&mut self) {
        self.recycled_clean = false;
    }

    /// The recording is never submitted: nothing waits for it any more.
    pub(crate) fn leave_order(&mut self) {
        self.live.end();
    }

    /// Clears this state for `SPARE_STATES` reuse and marks it clean so an
    /// untouched [`Self::reset`] avoids a duplicate [`Self::clear`].
    pub(crate) fn clear_for_recycle(&mut self) {
        self.clear();
        self.recycled_clean = true;
    }

    /// Approximate retained heap payload for the idle-state memory budget.
    /// HashMap control tables and allocator metadata are intentionally excluded.
    pub(crate) fn estimated_payload_bytes(&self) -> usize {
        let State {
            hud_radar_group: _,
            pending_gbuffer: _,
            pipeline: _,
            heaps: _,
            graphics,
            compute,
            vertex: _,
            index: _,
            targets,
            depth: _,
            targets_key: _,
            depth_state: _,
            targets_noted: _,
            topology: _,
            topology_set: _,
            target_handles,
            depth_handle: _,
            targets_set: _,
            target_views,
            depth_view: _,
            targets_bound,
            viewports,
            viewports_set: _,
            scissors,
            scissors_set: _,
            hud_scissors,
            blend: _,
            stencil: _,
            depth_bounds: _,
            quad_mask: _,
            quad_classed: _,
            quad_bits: _,
            #[cfg(feature = "diagnostics")]
            quad_unused: _,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline: _,
            host_rests: _,
            host_roots: _,
            sent,
            host_heaps: _,
            heap_tables: _,
            dynamic,
            held,
            live: _,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            singles,
            list_views,
            tables_gone: _,
            upload_blocks,
            part: _,
            scratch,
            cursor: _,
            memo: _,
            input_vertex: _,
            input_index: _,
            input_copies,
            recycled_clean: _,
            const_at_cache,
            const_at_cache_misses: _,
            promoted_places: _,
            promoted_counts: _,
            next_table_fill_gen: _,
            fast_bind: _,
        } = self;

        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(retained_vec_payload_bytes(graphics))
            .saturating_add(retained_vec_payload_bytes(compute))
            .saturating_add(retained_vec_payload_bytes(targets))
            .saturating_add(retained_vec_payload_bytes(target_handles))
            .saturating_add(retained_vec_payload_bytes(target_views))
            .saturating_add(targets_bound.retained_bytes())
            .saturating_add(retained_vec_payload_bytes(viewports))
            .saturating_add(retained_vec_payload_bytes(scissors))
            .saturating_add(retained_vec_payload_bytes(hud_scissors))
            .saturating_add(retained_vec_payload_bytes(dynamic))
            .saturating_add(retained_vec_payload_bytes(held))
            .saturating_add(retained_vec_payload_bytes(&sent.had[0]))
            .saturating_add(retained_vec_payload_bytes(&sent.had[1]))
            .saturating_add(retained_map_payload_bytes(root_uav_slots))
            .saturating_add(retained_vec_payload_bytes(&table_slots[0]))
            .saturating_add(retained_vec_payload_bytes(&table_slots[1]))
            .saturating_add(retained_map_payload_bytes(persistent))
            .saturating_add(retained_vec_payload_bytes(built_pool))
            .saturating_add(retained_vec_payload_bytes(&singles.1))
            .saturating_add(retained_map_payload_bytes(list_views))
            .saturating_add(retained_map_payload_bytes(const_at_cache))
            .saturating_add(retained_vec_payload_bytes(upload_blocks))
            .saturating_add(retained_vec_payload_bytes(&scratch.values))
            .saturating_add(retained_vec_payload_bytes(&scratch.made))
            .saturating_add(retained_vec_payload_bytes(&scratch.addresses))
            .saturating_add(retained_vec_payload_bytes(&scratch.constants))
            .saturating_add(retained_vec_payload_bytes(&scratch.rtvs))
            .saturating_add(retained_vec_payload_bytes(&scratch.words))
            .saturating_add(retained_vec_payload_bytes(&scratch.starts))
            .saturating_add(retained_vec_payload_bytes(&scratch.selected))
            .saturating_add(retained_vec_payload_bytes(&scratch.viewed))
            .saturating_add(retained_vec_payload_bytes(&scratch.twins))
            .saturating_add(retained_vec_payload_bytes(&scratch.kinds))
            .saturating_add(retained_vec_payload_bytes(input_copies));

        for bits in [
            &seen.named,
            &seen.read,
            &seen.write,
            &seen.texture,
            &seen.placed,
            &seen.owned_read,
            &seen.owned_write,
            &seen.object_read,
        ] {
            bytes = bytes
                .saturating_add(retained_vec_payload_bytes(&bits.words))
                .saturating_add(retained_vec_payload_bytes(&bits.set));
        }

        for slot in table_slots.iter().flatten() {
            bytes = bytes.saturating_add(
                std::mem::size_of::<Built>().saturating_add(slot.built.estimated_payload_bytes()),
            );
        }
        for built in persistent.values() {
            bytes = bytes.saturating_add(
                std::mem::size_of::<Built>().saturating_add(built.estimated_payload_bytes()),
            );
        }
        for built in built_pool {
            bytes = bytes.saturating_add(
                std::mem::size_of::<Built>().saturating_add(built.estimated_payload_bytes()),
            );
        }
        if let Some(built) = lent {
            bytes = bytes.saturating_add(
                std::mem::size_of::<Built>().saturating_add(built.estimated_payload_bytes()),
            );
        }

        #[cfg(feature = "diagnostics")]
        {
            bytes = bytes
                .saturating_add(retained_vec_payload_bytes(&views.bound))
                .saturating_add(retained_vec_payload_bytes(&views.keys));
        }

        bytes
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            hud_radar_group,
            pending_gbuffer,
            pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            targets_bound,
            viewports,
            viewports_set,
            scissors,
            scissors_set,
            hud_scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_rests,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            singles,
            list_views,
            const_at_cache,
            const_at_cache_misses,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            cursor,
            memo,
            promoted_places,
            promoted_counts,
            input_vertex,
            input_index,
            input_copies,
            recycled_clean,
            next_table_fill_gen,
            fast_bind,
        } = self;
        crate::descriptor::release_dynamic_batch(dynamic);
        *hud_radar_group = 0;
        *pending_gbuffer = None;
        *pipeline = 0;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        targets_bound.forget();
        viewports.reuse();
        *viewports_set = false;
        scissors.reuse();
        *scissors_set = false;
        hud_scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_rests = 0;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        // (Kept with bounded vectors' room: a list reset forgets them.)
        table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        singles.0 = 0;
        singles.1.reuse();
        list_views.reuse();
        if *const_at_cache_misses >= CONST_AT_CACHE_MISS_LIMIT {
            *const_at_cache = crate::host::FastMap::default();
        } else {
            const_at_cache.reuse();
        }
        *const_at_cache_misses = 0;
        *next_table_fill_gen = 0;
        fast_bind[0].invalidate();
        fast_bind[1].invalidate();
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        *cursor = Default::default();
        memo.clear();
        promoted_places.clear();
        promoted_counts.flush();
        *input_vertex = None;
        *input_index = None;
        input_copies.reuse();
        *recycled_clean = false;
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
            self.invalidate_fast_bind_all();
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(
        &mut self,
        list: &HostList,
        address: u64,
        fast_bind_eligible: &mut bool,
    ) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) =
                resolved_for_fast_bind(self.cursor.view(list, block.len), fast_bind_eligible)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology) {
            emit_topology(list, topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        self.invalidate_fast_bind_all();
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        self.invalidate_fast_bind(false);
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// Whether a draw with resolved pipeline `p` has a quad sample mask that
    /// enables no pixel and a first stage that stores nothing (skipped without
    /// recording, dropping, or notifying occlusion queries).
    fn is_masked_out(&mut self, p: &HostPipeline) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.first_stage_facts.as_ref().is_some_and(|facts| facts.stores);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// Warm fast-path check for [`State::is_masked_out`] without blocking or
    /// queuing a cold pipeline. When `self.pipeline` is still cold, `prepare_for`
    /// and `execute_indirect` re-check `is_masked_out(p)` right after
    /// `host_pipeline` resolves it so masked-out draws never leak into
    /// `quad_pipeline` or draw whole pixels.
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else {
            return false;
        };
        self.is_masked_out(p)
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        self.heap_tables = Default::default();
        self.invalidate_fast_bind_all();
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn has_heaps(&self) -> bool {
        self.heaps != [0; 2]
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        self.set_table_noted(compute, slot, handle, crate::tablefill::noted(handle));
    }

    /// [`Self::set_table`] with the fill noted taken already
    /// (`crate::tablefill::noted`, on the thread that filled it: a list
    /// written down is translated on another, `crate::list::thin`).
    pub(crate) fn set_table_noted(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        self.invalidate_fast_bind(compute);
        if noted.is_some() {
            self.next_table_fill_gen = self.next_table_fill_gen.wrapping_add(1);
        }
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        if let Some(layout) = noted {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        self.invalidate_fast_bind(compute);
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        self.invalidate_fast_bind(compute);
        let roots = self.roots(compute);
        let s = slot as usize;
        if roots.len() <= s {
            roots.resize(s + 1, Root::None);
        }
        roots[s].write_words(values, offset as usize);
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        input_key::set_vertices(&mut self.vertex, &mut self.input_vertex, start, views);
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        input_key::clear_vertices(&mut self.vertex, &mut self.input_vertex, start, count);
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        input_key::set_index(&mut self.index, &mut self.input_index, view);
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        if crate::perf_flags::skip_repeated_targets() && self.targets_repeat(list, handles, depth) {
            self.targets_kept(list, handles, depth);
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list, true);
    }

    /// Whether the title sets the very targets `list` has: the handles name
    /// the same views of the same host copies as at its last bind, in this
    /// recording, with no pass of the layer's since that left targets of its
    /// own. Setting them again would change nothing.
    ///
    /// Never for a bind that may be the G-buffer pass: ray reconstruction
    /// gathers its targets at each one ([`State::gbuffer_bound`]).
    fn targets_repeat(&self, list: &HostList, handles: &[u64], depth: u64) -> bool {
        use crate::descriptor::{dsv_record, rtv_record};
        self.targets_set
            && !list.pass_state_waits()
            && !crate::rr::gbuffer::wants(handles.len(), depth != 0)
            && handles.len() == self.target_views.len()
            && handles.iter().zip(&self.target_views).all(|(&h, set)| rtv_record(h).as_ref() == Some(set))
            && if depth == 0 { self.depth_view.is_none() } else { self.depth_view.is_some() && dsv_record(depth) == self.depth_view }
            && self.targets_bound.stand(
                list.id(),
                TargetCopies { views: self.target_views.iter(), depth: self.depth_view.as_ref() },
            )
    }

    /// A bind [`State::targets_repeat`] found to repeat the last: what else a
    /// bind of the title's does.
    fn targets_kept(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        // The same views may stand at other handles.
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.gbuffer_bound(list, None);
        #[cfg(feature = "diagnostics")]
        {
            CELLS_READ.with(|c| c.set((0, 0, 0)));
            for &target in self.targets.iter().chain((self.depth != 0).then_some(&self.depth)) {
                crate::capture::note_target(target as This);
            }
            crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::BINDS_REPEATED, 1);
        }
    }

    /// The title bound targets in `list`: `bind`, where they may be its
    /// G-buffer pass. Any bind of the title's takes the place of the pass
    /// bound before it.
    fn gbuffer_bound(&mut self, list: &HostList, bind: Option<&crate::rr::gbuffer::Bind>) {
        self.pending_gbuffer = bind.and_then(|bind| crate::rr::gbuffer::note_bind(list, bind));
    }

    /// A draw was recorded into `list` that draws something or not, as far as
    /// the recording tells (`draws`): the first that does into a bound
    /// G-buffer pass makes the pass the list's latest for ray reconstruction.
    /// Every other draw pays for one check.
    #[inline]
    fn gbuffer_drawn(&mut self, list: &HostList, draws: bool) {
        if self.pending_gbuffer.is_some() {
            self.record_gbuffer(list, draws);
        }
    }

    #[cold]
    fn record_gbuffer(&mut self, list: &HostList, draws: bool) {
        if !draws {
            return;
        }
        if let Some(pass) = self.pending_gbuffer.take() {
            list.rr.note_gbuffer(pass, list.frame(), list.id());
        }
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then. `title_bind`: the title sets them now;
    /// not where they are set again behind work of the layer's, which is no
    /// bind of the title's and leaves the G-buffer pass it bound as it is.
    fn targets_viewed(&mut self, list: &HostList, title_bind: bool) {
        self.targets_bound.forget();
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let note_bound = crate::perf_flags::skip_repeated_targets();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        // One atomic load while ray reconstruction is off; else only a bind
        // of the G-buffer pass's shape gathers its targets, on the stack.
        let mut gbuffer = (title_bind && crate::rr::gbuffer::wants(self.target_views.len(), self.depth_view.is_some()))
            .then(crate::rr::gbuffer::Bind::default);
        for record in &self.target_views {
            let host_texture = crate::resource::host_resource(record.resource);
            if let Some(bind) = gbuffer.as_mut() {
                bind.push(gbuffer_target(record.resource, host_texture, record.desc().as_ref()));
            }
            let Some(texture) = host_texture else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    // (A texture without a host copy may get one: not noted,
                    // so the next bind is recorded.)
                    if note_bound && record.resource.is_null() {
                        self.targets_bound.push(bound_targets::Seen::Null);
                    }
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            if note_bound && let Some(copy) = crate::resource::host_copy(record.resource) {
                self.targets_bound.push(bound_targets::Seen::copy(&copy));
            }
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            if note_bound && let Some(copy) = crate::resource::host_copy(record.resource) {
                self.targets_bound.push(bound_targets::Seen::copy(&copy));
            }
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        if title_bind {
            self.gbuffer_bound(list, gbuffer.as_ref());
        }
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        if note_bound {
            // The handles, not the views: one that names no view is no
            // complete bind.
            let views = self.target_handles.len() + usize::from(self.depth_handle != 0);
            self.targets_bound.set_on(list.id(), views);
            #[cfg(feature = "diagnostics")]
            crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::BINDS_RECORDED, 1);
        }
        self.scratch.rtvs = rtvs;
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        self.viewports_set = true;
        true
    }

    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if self.cache_viewports(viewports) {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        self.scissors_set = true;
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if self.cache_scissors(rects) {
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(prev), Some(next)) = (self.blend, factor)
            && f32_array_eq(&prev, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if self.cache_blend_factor(factor) {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.cache_stencil_ref(reference) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(prev) = self.depth_bounds
            && f32_array_eq(&prev, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if self.cache_depth_bounds(min, max) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        self.invalidate_fast_bind(true);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.mark_used();
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    // An explicit empty update must clear state left by a foreign or internal pass.
    fn viewports_to_replay(&self) -> Option<&[D3D12_VIEWPORT]> {
        self.viewports_set.then_some(self.viewports.as_slice())
    }

    fn scissors_to_replay(&self) -> Option<&[RECT]> {
        self.scissors_set.then_some(self.scissors.as_slice())
    }

    fn set_again(&mut self, list: &HostList) {
        self.invalidate_fast_bind_all();
        self.host_rests = list.rests();
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        // A compute list has no fixed-function state to restore, including
        // the empty OM binding normally emitted after a cut.
        if list.compute_list {
            return;
        }
        if self.targets_set {
            self.targets_viewed(list, false);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if let Some(viewports) = self.viewports_to_replay() {
            crate::draw::viewports(list, viewports);
        }
        if let Some(scissors) = self.scissors_to_replay() {
            crate::draw::scissors(list, scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(c @ (Root::Constants(_) | Root::Short { .. } | Root::Four(_))), RootType::Constants) => {
                c.words().get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// Word `entry` of the list this bind built for the table at root
    /// parameter `slot` (`USER_TABLE_WORD`): what the program would read from
    /// `t<SLOT_TABLES>` there. The title's null view's slot
    /// where the bind built no list for the table or the list is shorter.
    fn table_word(&self, compute: bool, slot: u8, entry: u32) -> u32 {
        let null = || match self.heaps[0] {
            0 => 0,
            h => crate::descriptor::heap(h as This).host().map_or(0, |host| host.title_null()),
        };
        let Some(p) = self.scratch.starts.iter().find(|p| p.slot == slot) else {
            return null();
        };
        let words: &[u32] = match p.source {
            Source::Table(at) => &self.built_ref(compute, at).words,
            Source::Own(start) => self.scratch.words.get(start..start + p.len).unwrap_or(&[]),
        };
        words.get(entry as usize).copied().unwrap_or_else(null)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`larp_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use larp_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_TABLE_WORD, USER_VIEW_ADDRESS,
            USER_VIEW_BIAS, USER_ZERO,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // A list word of this bind's lists (a bind fills it from them first, `State::bind`).
        if kind == USER_TABLE_WORD {
            return self.table_word(compute, slot, dword);
        }
        // Added to the row of every other user-data read (`USER_ZERO`).
        if kind == USER_ZERO {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1)
            });
        }
        if kind.wrapping_sub(larp_shader::emit::sites::USER_RTAS) < u32::from(larp_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        // A bind takes them with the root views it binds ([`PromotedBind::word`]).
        if matches!(kind, larp_shader::emit::USER_PROMOTED_SHIFTS | larp_shader::emit::USER_PROMOTED_SIZE) {
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(_) | Root::Short { .. } | Root::Four(_) => constants.extend_from_slice(root.words()),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    // CS_ResolveToGBufferTiled variants read the two colour tables
    // through SRVs 31 and 32 in the first compute table.
    fn hair_tables(&self) -> Option<[usize; 2]> {
        let &Root::Table(first) = self.compute.first()? else { return None };
        let heap = self.heap_of(first)?;
        let start = heap.index(first)?;
        if heap.handle(start)? != first {
            return None;
        }
        let view = |slot: u32| {
            let at = heap.handle(start.checked_add(slot)?)?;
            if at.checked_sub(first)? != u64::from(slot) * 32 {
                return None;
            }
            match crate::descriptor::view(at)? {
                crate::descriptor::View::Shader(id, _) => Some(id),
                _ => None,
            }
        };
        Some([view(31)?, view(32)?])
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> Prepare {
        self.prepare_for(list, indexed, false)
    }

    /// Leaves a draw out for `why`, which the log says for work the title
    /// makes only once.
    #[cold]
    fn lost(&self, why: Lost) -> Prepare {
        crate::pipeline::note_once_draw_lost(self.pipeline as This, why);
        Prepare::Dropped
    }

    /// Whether a draw on `list` goes into the view the title draws again in
    /// every frame, and only there: each colour target and the depth target
    /// is as large as what its upscaler reads ([`crate::dlss::settled_view`]),
    /// and no occlusion query counts what it draws. A mirror, a face of a
    /// reflection probe, an impostor or a place in an atlas may be drawn once
    /// and has a size of its own.
    #[cold]
    fn in_settled_view(&self, list: &HostList) -> bool {
        let Some(view) = crate::dlss::settled_view(crate::frame::current()) else { return false };
        let depth = self.depth_view.map(|record| host_size(crate::resource::host_resource(record.resource)));
        let targets = self.target_views.iter().filter(|record| !record.resource.is_null()).map(|record| {
            let first = first_level_format(record.desc().as_ref()) != 0;
            if first { host_size(crate::resource::host_resource(record.resource)) } else { [0; 2] }
        });
        fills_view(view, list.queries().open(), depth, targets)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> Prepare {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return self.lost(Lost::Skipped);
        }
        let p = match crate::pipeline::host_pipeline_for_draw(self.pipeline as This, || self.in_settled_view(list)) {
            Ok(p) => p,
            Err(why) => return self.lost(why),
        };
        // Re-check quad mask immediately after cold resolution to preserve exact
        // warm/cold parity with the pre-check in `draw`/`draw_indexed`/`dispatch_mesh`
        // (mesh pipelines normally carry no quad mask).
        if self.is_masked_out(p) {
            return Prepare::MaskedOut;
        }
        if let Some(why) = unfit((p.compute, p.mesh, p.rects), mesh, indexed && self.topology == RECTANGLES) {
            if why == Lost::OtherKind {
                once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            } else {
                once!("rectangles: indexed ones not drawn");
            }
            return self.lost(why);
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("rectangle pipeline: drawn with another topology");
        }
        let p = self.quad_pipeline(p);
        if self.bind_fitting(list, p, false).is_none() {
            return self.lost(Lost::Unbound);
        }
        if !self.input_buffers(list, p.slots, indexed) {
            return self.lost(Lost::NoIndices);
        }
        self.targets_used(list);
        #[cfg(feature = "diagnostics")]
        if crate::copystat::deep_checks() {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        Prepare::Ready
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::finds(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            let count = vertex_slot_count(slots);
            if count > 0 {
                let mut views = [std::mem::MaybeUninit::<D3D12_VERTEX_BUFFER_VIEW>::uninit(); 32];
                for (slot, (dst, &v)) in views[..count].iter_mut().zip(&self.vertex[..count]).enumerate() {
                    let mut view = D3D12_VERTEX_BUFFER_VIEW::default();
                    if slots & (1 << slot) != 0 && v.address != 0 && v.size != 0 {
                        if let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) {
                            let size = backed_view_size(v.size, shadow.left(v.address));
                            if size == 0 {
                                // No bytes of the copy at the address: left unbound, asked again by the next
                                // draw.
                                once!(
                                    "vertex buffer view: left unbound, its host copy has no bytes at the view's address"
                                );
                                whole = false;
                            } else {
                                if size < v.size {
                                    once!("vertex buffer view: cut to the bytes its host copy has");
                                }
                                shadow.refresh(
                                    list,
                                    v.address,
                                    u64::from(size),
                                    Ask::sized(Who::Vertex, u64::from(size)),
                                );
                                view = D3D12_VERTEX_BUFFER_VIEW {
                                    BufferLocation: shadow.gpu(v.address),
                                    SizeInBytes: size,
                                    StrideInBytes: v.stride,
                                };
                                self.input_copies
                                    .push((false, shadow, v.address, u64::from(size)));
                            }
                        } else {
                            whole = false;
                        }
                    }
                    dst.write(view);
                }
                // SAFETY: the loop above initialized every element in `views[..count]`
                // (no early exit or `continue` before `dst.write`), `MaybeUninit<T>`
                // has the same layout as `T`, and `l` is an open list with live host buffers.
                unsafe {
                    let bound = std::slice::from_raw_parts(
                        views.as_ptr().cast::<D3D12_VERTEX_BUFFER_VIEW>(),
                        count,
                    );
                    l.IASetVertexBuffers(0, Some(bound));
                }
                #[cfg(feature = "diagnostics")]
                INPUT_RECORD_CALLS[0].fetch_add(1, Ordering::Relaxed);
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            // An indexed draw needs its index buffer, so a copy with no bytes there drops the draw
            // (a vertex slot, above, is left unbound).
            let Some(size) = index_view_size(v.size, shadow.left(v.address)) else {
                once!(
                    "index buffer view: dropped the draw, its host copy has no bytes at the view's address"
                );
                return false;
            };
            if size < v.size {
                once!("index buffer view: cut to the bytes its host copy has");
            }
            shadow.refresh(
                list,
                v.address,
                u64::from(size),
                Ask::sized(Who::Index, u64::from(size)),
            );
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            #[cfg(feature = "diagnostics")]
            INPUT_RECORD_CALLS[1].fetch_add(1, Ordering::Relaxed);
            self.input_copies
                .push((true, shadow, v.address, u64::from(size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// The rest pipeline replaced a mesh pipeline on `list` since this state
    /// last bound (`crate::mesh_rest`): re-bind pipeline, graphics root
    /// signature, and topology (when `Mode::Draw` ran `IASetPrimitiveTopology`).
    /// Nothing on a host that never binds the rest pipeline (any but an Intel
    /// card under Windows, unless `LARP_MESH_REST` asks): its lists count none.
    fn rested(&mut self, list: &HostList) {
        let rests = list.rests();
        if self.host_rests == rests {
            return;
        }
        self.invalidate_fast_bind_all();
        self.host_rests = rests;
        self.host_pipeline = 0;
        // Only a rest that draws sets its root signature (`mesh_rest::record`, Arc VI `0801749`).
        if crate::mesh_rest::mode() == crate::mesh_rest::Mode::Draw {
            self.host_roots[0] = 0;
            if self.topology_set {
                self.set_topology(list, self.topology);
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view; or, with `PromotedPlaces::unfit` set, if
    /// it must run with another pipeline ([`State::bind_fitting`], which
    /// draws and dispatches call).
    fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = larp_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        // Freed memory held for the lists that may read it: live from here,
        // before any address is looked up, and not from the first tables
        // read through lists only (`HostList::hold_copy` has the commands
        // that bind nothing).
        if crate::perf_flags::hold_freed() {
            self.live.begin();
        }
        // Scope thread-local weak shadow lookups (`descriptor::host::find_in_list`)
        // to this list while binding this draw/dispatch (zero TLS traffic when off).
        let _memo = crate::descriptor::host::copy_memo()
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        let fast_bind_on = crate::host::fast_bind_dirty();
        let bind_idx = usize::from(compute);
        let pso_raw = p.pso.as_raw() as usize;
        let root_raw = p.root.as_raw() as usize;
        // The counts a kept bind rests on, read before anything they stand
        // for is read: a count that moves during this bind is found moved at
        // the end, and the bind is not kept.
        let fast_bind_before = fast_bind_on.then(|| self.fast_bind_key(list, pso_raw, root_raw));
        if let Some(candidate) = &fast_bind_before {
            let miss = self.fast_bind_miss(list, p, compute, candidate);
            fast_bind_count(miss);
            if miss.is_none() {
                return true;
            }
            // Invalidate before entering the slow path so any early `return false`
            // cannot leave a stale snapshot alive for the next bind call.
            self.invalidate_fast_bind(compute);
        }
        let mut fast_bind_eligible = fast_bind_on;
        let mut fast_bind_persistent: smallvec::SmallVec<[(u32, u64); 8]> = smallvec::SmallVec::new();
        let l = &list.list;
        CAST_USE.with_borrow_mut(CastUse::clear);
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        if compute && p.stages.first().is_some_and(|stage| matches!(stage.shader.hash.as_str(),
            "1c8165626a581de4" | "0ccc14877cbec21e" | "a83a0864ccef9b67" | "738350c1a01b713a"
            | "d240837d597ce9d1" | "f7fecc64e2b98ed5" | "0c0380d9ec648626" | "54bcc8478432ba15"
        )) {
            crate::resource::note_hair_tables(|| self.hair_tables());
            // (Read from the table's live records at every bind.)
            fast_bind_eligible = false;
        }
        // On an Intel card under Windows (`crate::mesh_rest`), never leave a mesh
        // pipeline bound when switching heaps or leaving mesh for a non-mesh
        // pipeline. (Nothing on another host: its lists never note a mesh bind.)
        if !p.mesh || self.host_heaps != self.heaps {
            list.leave_mesh();
        }
        self.rested(list);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let heap = crate::descriptor::heap(h as This);
                let Some(host_heap) = heap.host() else {
                    // Its making failed and is tried again (`Heap::host`): a
                    // later lookup of this bind, or of a later draw, may make
                    // it, and its tables would be set from a heap this list
                    // was never given. `host_heaps` stays as it was, so the
                    // next bind sets the heaps once it is made.
                    if heap.takes_host() {
                        once!("draw: dropped, a descriptor heap has no host heap yet (its making failed and is tried again)");
                        return false;
                    }
                    continue;
                };
                list.keep(&host_heap.heap);
                if n < heaps.len() {
                    heaps[n] = Some(host_heap.heap.clone());
                    n += 1;
                }
            }
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps[..n]) };
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        self.bind_root_if_changed(compute, root, || {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
        });
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            p.first_bind.run(|| unsafe { l.SetPipelineState(&p.pso) });
            self.host_pipeline = p.pso.as_raw() as usize;
            if p.mesh {
                list.mesh_bound();
            }
            // The title may release the pipeline before it submits the list.
            // `keep_pipeline` keeps `pso` and `root` under one lock and
            // reports whether `pso` is bound on this list for the first time
            // since reset (tracked separately from `kept_ids` so an earlier
            // `keep` cannot hide a pipeline from hang/TDR reports).
            if list.keep_pipeline(&p.pso, &p.root) {
                list.used_pipeline(&p.name);
            }
        }
        for stage in &p.stages {
            let t = stage.translated();
            let plan = &stage.plan;
            if fast_bind_eligible && !fast_bind_stage_eligible(stage) {
                fast_bind_eligible = false;
            }
            list.note_stage_bindings(stage, t);
            let strides = if plan.uses_heap_buffers {
                let single = plan.heap_buffer.and_then(|usage| {
                    let picked = self.hold_single_buffer(list, compute, usage, plan.needs_strides);
                    #[cfg(feature = "diagnostics")]
                    HEAP_DECISIONS[usize::from(picked.is_none())].fetch_add(1, Ordering::Relaxed);
                    picked
                });
                single.or_else(|| self.heap_buffers(list))
            } else {
                None
            };
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory && !plan.structures {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            struct RestoreStores(bool);
            impl Drop for RestoreStores {
                fn drop(&mut self) {
                    STORES.set(self.0);
                }
            }
            let restore_stores = RestoreStores(STORES.replace(t.stores));
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let mut made = std::mem::take(&mut self.scratch.made);
            made.clear();
            let list_view = if plan.lists {
                let ours = compute && t.replaced;
                let counters = if ours { crate::ray_counters::of(&stage.shader.hash, &t.host) } else { None };
                match self.table_lists(list, t, plan, compute, counters, &mut made) {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            drop(restore_stores);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            if fast_bind_eligible && plan.lists {
                // A list of the stage's own (twins, views of bytes named by
                // their place, entries past the table's end) is made with
                // work at every bind: left out. (`made` is empty for a stage
                // that reads no view table here: its one null word.)
                if !made.is_empty() && self.scratch.starts.iter().any(|placed| matches!(placed.source, Source::Own(_))) {
                    fast_bind_eligible = false;
                }
                // A persistent table's count as its list stands under it:
                // read by `stand` before the records, under the read guard.
                for placed in &self.scratch.starts {
                    if let Source::Table(At::Persistent(i)) = placed.source
                        && !fast_bind_persistent.iter().any(|&(idx, _)| idx == i)
                    {
                        fast_bind_persistent.push((i, self.built_ref(compute, At::Persistent(i)).writes));
                    }
                }
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = t.stores;
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && t.stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            // The table buffer views the stage reads as root shader resource
            // views (`LARP_PROMOTE_SRVS`; none without it): where the bytes
            // of the view each table holds now lie, and what the program is
            // told of them in its user data.
            let promoted = if stage.promoted_srvs.is_empty() {
                None
            } else {
                let found = self.promoted_bind(list, compute, &stage.promoted_srvs, p.plain_tried());
                if found.is_none() {
                    // A view a root view cannot stand for: the caller binds the pipeline that
                    // reads it through the table's list ([`State::bind_fitting`]).
                    self.scratch.made = made;
                    self.promoted_places.unfit = true;
                    return false;
                }
                found
            };
            if let Some((param, dwords)) = stage.user_data {
                let mut values = std::mem::take(&mut self.scratch.values);
                values.clear();
                values.resize(dwords as usize, 0);
                // The list words (`USER_TABLE_WORD`) the user data hold, from the lists of
                // this bind's tables, each found once: a dozen in a mesh stage's.
                if plan.user_data.has_words() {
                    let mut word_lists: [(u8, &[u32]); 8] = [(0, &[]); 8];
                    let mut word_lists_len = 0;
                    for p in self.scratch.starts.iter().take(word_lists.len()) {
                        let words: &[u32] = match p.source {
                            Source::Table(at) => &self.built_ref(compute, at).words,
                            Source::Own(start) => self.scratch.words.get(start..start + p.len).unwrap_or(&[]),
                        };
                        word_lists[word_lists_len] = (p.slot, words);
                        word_lists_len += 1;
                    }
                    let word_lists = &word_lists[..word_lists_len];
                    plan.user_data.fill_words(&mut values, |u| match list_word(word_lists, u.slot, u.dword) {
                        Some(word) => word,
                        None => self.table_word(compute, u.slot, u.dword),
                    });
                }
                plan.user_data.fill_values(&mut values, &made, |u| {
                    if u.root == RootType::Other(larp_shader::emit::USER_VIEW_BIAS) {
                        let roots = if compute { &self.compute } else { &self.graphics };
                        view_bias(roots, &self.upload_blocks, u.slot, |a| self.memo.find(a, 1, Asker::ViewBias))
                    } else if let RootType::Other(kind) = u.root {
                        match promoted.as_ref().and_then(|p| p.word(kind, u.slot)) {
                            Some(word) => word,
                            None => self.host_word(compute, kind, u.slot, u.dword, memory.as_ref()),
                        }
                    } else {
                        self.user_value(compute, u.slot, u.root, u.dword)
                    }
                });
                // SAFETY: an open list; `values` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, &values) };
                self.scratch.values = values;
            }
            self.scratch.made = made;
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; larp_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == larp_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && larp_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - larp_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them.
                        if let Some(handle) = list_view {
                            // SAFETY: an open list; the slot is in the bound
                            // view heap and the list holds the chunk.
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match strides {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!("view heap: a shader picks buffers from one that is not set");
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match self.view_shifts(list) {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!(
                                    "view heap: a shader reads buffers through one that is not set"
                                );
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros.
                        let kind = if srv { Arg::Srv } else { Arg::Cbv };
                        if !root_at(&mut self.sent, list, kind, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let gpu = self.root_srv(list, address, size, plan.biased(slot), &mut fast_bind_eligible);
                        let gpu = root_srv_for_fast_bind(address, gpu, &mut fast_bind_eligible);
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let block = self
                        .upload_view(list, address, &mut fast_bind_eligible)
                        .map(|(_, _, gpu, _)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let mut used_transient = false;
                    let gpu = block.or_else(|| {
                        root_view_tracked(
                            list,
                            &mut self.cursor,
                            &mut self.memo,
                            address,
                            size,
                            &mut used_transient,
                        )
                    });
                    if used_transient {
                        fast_bind_eligible = false;
                    }
                    let gpu = resolved_for_fast_bind(gpu, &mut fast_bind_eligible);
                    if gpu.is_none() {
                        // No host copy of the address, or no scratch memory for its bytes.
                        once!(
                            slot,
                            "root view: a constant buffer view reads memory with no host copy"
                        );
                    }
                    if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                        return false;
                    }
                }
            }
            // The table buffer views the stage reads as root shader resource
            // views, at the addresses found above; zeros where there is none.
            if let Some(promoted) = &promoted {
                for view in &stage.promoted_srvs {
                    let gpu = promoted.gpu.get(usize::from(view.place)).copied().flatten();
                    if !root_at(&mut self.sent, list, Arg::Srv, gpu, view.param, compute) {
                        return false;
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        let consumer = if compute {
            crate::barriers::CONSUMER_COMPUTE_SYNC
        } else {
            crate::barriers::CONSUMER_GRAPHICS_SYNC
        };
        crate::barriers::flush_lazy_for(list, consumer);
        if let Some(before) = fast_bind_before {
            // Kept under the counts read before the bind's reads, and only
            // if none moved meanwhile (this bind's own first use of a
            // texture, a view made, another thread's change): what was read
            // is then what those counts stand for.
            if fast_bind_eligible && self.fast_bind_key(list, pso_raw, root_raw) == before {
                self.fast_bind[bind_idx].record(before, fast_bind_persistent);
            } else {
                self.fast_bind[bind_idx].invalidate();
                self.fast_bind[bind_idx].left_out = !fast_bind_eligible;
            }
        }
        true
    }

    /// Whether the shortcut may answer this bind (none), or why not: the
    /// state as the last full bind of the stage kind left it, the host list
    /// with the arguments that bind sent, every count it rests on unmoved
    /// (`candidate`, read just now), and every table's list idle
    /// ([`State::fast_bind_lists_idle`]).
    fn fast_bind_miss(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        compute: bool,
        candidate: &FastBindKey,
    ) -> Option<FastBindMiss> {
        let i = usize::from(compute);
        let slot = &self.fast_bind[i];
        if slot.dirty || slot.key.is_none() {
            return Some(if slot.left_out { FastBindMiss::LeftOut } else { FastBindMiss::Set });
        }
        if self.host_pipeline != candidate.pso || self.host_roots[i] != candidate.root || self.host_heaps != self.heaps {
            return Some(FastBindMiss::Host);
        }
        if !slot.matches(candidate, crate::tablefill::writes) {
            return Some(FastBindMiss::Counts);
        }
        if !self.fast_bind_lists_idle(list, p, compute) {
            return Some(FastBindMiss::Lists);
        }
        None
    }

    /// Whether a full bind of `p` would find every view table's list
    /// standing with nothing to do, asked of the lists themselves as
    /// [`State::stand`] asks it (so nothing here is a second record of what
    /// `stand` knows): the counts are taken as [`State::stage_lists`] takes
    /// them, before any list is looked at; a persistent table is looked at
    /// under its read guard (`crate::list::table_reading`: a table the title
    /// rewrites now is not idle, and the full bind gives the draw up as
    /// before), with the count its list was built under; and no entry the
    /// stage reads owes its work ([`Built::idle_for`]: an entry `readable`
    /// has no steady answer for, as unordered access to a texture or a
    /// declared buffer write, owes it at every bind). A sampler table's
    /// entries are mirrored as the full bind mirrors them. Only for stages
    /// [`fast_bind_stage_eligible`] passes.
    fn fast_bind_lists_idle(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        if !p.stages.iter().any(|stage| stage.plan.lists) {
            return true;
        }
        let heap = match self.heaps[0] {
            0 => return false,
            h => crate::descriptor::heap(h as This),
        };
        let heap_key = std::ptr::from_ref(heap) as usize;
        let live = self.live.serial();
        if live == 0 {
            return false;
        }
        self.seen.begin(list, live);
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                placed: self.seen.placed_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        for stage in &p.stages {
            let plan = &stage.plan;
            if !plan.lists {
                continue;
            }
            let stores = stage.translated().stores;
            for table_plan in &plan.tables {
                let slot = table_plan.slot;
                let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                    continue;
                };
                if heap.index(table).is_none() {
                    // A sampler table: its entries' host slots from the
                    // title's records, as at a full bind. (A table of views
                    // outside the view heap is made readable there.)
                    if !self.heap_of(table).is_some_and(|h| h.samplers()) {
                        return false;
                    }
                    for u in &table_plan.used {
                        if !self.past_host(u, compute) {
                            self.table_entry(list, u, compute);
                        }
                    }
                    continue;
                }
                let described = self.table_slots[usize::from(compute)]
                    .get(usize::from(slot))
                    .filter(|s| s.table == table)
                    .map_or(Described::None, |s| s.described);
                let (built, _reading, writes) = match described {
                    Described::None => return false,
                    Described::Transient(_) => {
                        (Some(&*self.table_slots[usize::from(compute)][usize::from(slot)].built), None, 0)
                    }
                    Described::Persistent(i) => {
                        let Ok(reading) = crate::list::table_reading(i) else {
                            return false;
                        };
                        (self.persistent.get(&i).map(|built| &**built), reading, crate::tablefill::writes(i))
                    }
                };
                let Some(built) = built else {
                    return false;
                };
                let stands = built.stands_at(stores, self.part, list.id(), live, heap_key, writes);
                if !built.idle_for(stands, now, &table_plan.named_bits, &table_plan.halves) {
                    return false;
                }
            }
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let Some((index, shadow)) = resolve_root_uav_slot(
            &mut self.root_uav_slots,
            key,
            address,
            writes,
            |s| s.uploaded(),
            || {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let index = host.dynamic(1)?;
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`larp_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                Some((index, shadow.map(|(_, s)| s)))
            },
        ) else {
            return false;
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`larp_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(
        &mut self,
        list: &HostList,
        address: u64,
        size: u64,
        biased: bool,
        fast_bind_eligible: &mut bool,
    ) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address, fast_bind_eligible) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.find(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            let left = s.left(address);
            #[cfg(feature = "diagnostics")]
            crate::copystat::ROOT_WINDOW_REACH.note(s.window(), size, left);
            refresh_root_srv(list, &s, address, size, left);
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            (s.gpu(address), s.gpu(address) - base)
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// `LARP_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`larp_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Binds the buffer of zeros of a view heap's tables
    /// (`crate::shadow::heap_table_zeros`) as the root SRV at `param`, for a
    /// shader that reads buffers through a view heap when none is set: every
    /// stride and shift reads 0 (no buffer). False if there is nothing to
    /// bind.
    fn bind_heap_table_zeros(&mut self, list: &HostList, param: u32, compute: bool) -> bool {
        let Some(gpu) = crate::shadow::heap_table_zeros() else {
            return false;
        };
        // SAFETY: an open list; the buffer of zeros lives as long as the process.
        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        true
    }

    /// Resolve under the same making stripe as a heap pass. Any unproven
    /// mapping takes the ordinary sweep, whose list marker is independent.
    fn hold_single_buffer(
        &self, list: &HostList, compute: bool, usage: larp_shader::resource::HeapUse, needs_strides: bool,
    ) -> Option<u64> {
        let larp_shader::resource::HeapUse::RootIndexedHeap { slot, dword, .. } = usage else { return None };
        let index = usage.index(self.user_value(compute, slot, RootType::Constants, dword))?;
        for limit in [larp_shader::emit::view_title_limit(), larp_shader::emit::view_heap_limit()] {
            if limit != 0 && index >= limit {
                return None;
            }
        }
        let heap = self.heaps.iter().filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This)).find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let handle = heap.handle(index)?;
        let (_, pick) = host.buffer_pass(list).pick_buffer(index, handle);
        // A queued replacement still shows the previous copy. Refresh
        // exactly what the stripe observed, including on a later retry.
        if pick.held {
            return None;
        }
        let shadow = pick.shadow?;
        let (address, len) = pick.watch?.checked_read(|a| shadow.offset_in(a))?;
        if needs_strides {
            list.keep(host.strides_buffer()?);
        }
        shadow.refresh(list, address, len, Ask::sized(Who::HeapViews, len));
        Some(gpu)
    }

    // Picks::resolve validates the logical start
    // with checked_read. The minimum of such starts remains valid. Keep
    // owned_use on every pass for open locks and fed range tracking.
    fn refresh_heap_copy(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, len: u64) {
        let ask = Ask::sized(Who::HeapViews, len);
        if shadow.only_held() {
            shadow.owned_use(list, address, len, ask);
        } else {
            shadow.refresh(list, address, len, ask);
        }
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = larp_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        let first = host.hold_buffers(list);
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        let Some(buffers) = first else { return Some(gpu) };
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static CLAIMED: AtomicU64 = AtomicU64::new(0);
        static COMPLETED: AtomicU64 = AtomicU64::new(0);
        static WHOLE_PASS: Mutex<()> = Mutex::new(());
        let frame = crate::frame::current();
        let Some(pass) = HeapPass::begin(&CLAIMED, &COMPLETED, &WHOLE_PASS, frame) else {
            return Some(gpu);
        };
        let started = std::time::Instant::now();
        let (held_as_set, said) = held_set_switch();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        let setup_zone = larp_tracy::zone_fine!("draw: heap buffer views, slots named");
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        // The counts before anything is resolved: what this pass finds
        // shows every change and release up to them, and a later one names
        // its slots at the next pass.
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        let mut slots = host.buffer_changes();
        let mut written_slots = slots.clone();
        written_slots.sort_unstable();
        written_slots.dedup();
        let written = slots.len();
        slots.append(&mut picks.retry);
        let mut why = [0u64; 5];
        let all = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let before_releases = slots.len();
                for entry in entries {
                    slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = slots.len();
                picks.name_changed(&mut slots, changes);
                why[0] = written as u64;
                why[1] = (released - before_releases) as u64;
                why[2] = (slots.len() - released) as u64;
                false
            }
            // Only diagnostics distinguish the reasons for a full pass.
            #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
            (passes, changes, entries) => {
                #[cfg(feature = "diagnostics")]
                {
                    if passes == 0 {
                        HEAP_FULL_PASSES[0].fetch_add(1, Ordering::Relaxed);
                    } else {
                        if changes.is_none() {
                            HEAP_FULL_PASSES[1].fetch_add(1, Ordering::Relaxed);
                        }
                        if entries.is_none() {
                            HEAP_FULL_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                slots.extend(host.buffer_slots());
                slots.extend(picks.slots.keys().copied());
                true
            }
        };
        slots.sort_unstable();
        slots.dedup();
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        drop(setup_zone);
        let slots_zone = larp_tracy::zone_fine!("draw: heap buffer views, slots looked at");
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
        for (n, &index) in slots.iter().enumerate() {
            // A buffer view slot the title freed keeps what it reads until
            // the title's pool has it back (`HostHeap::buffer_slot_freeing`),
            // for lists in flight that pick it: so does its entry here, and
            // the slot is looked at when the hold ends, which names it.
            if host.buffer_slot_held(index) {
                continue;
            }
            // For a slot of the sweep's share: whether the title wrote it
            // since the pass began, and the counts now. Taken before the
            // look, which may make a copy itself.
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let handle = heap.handle(index);
            let was_written = written_slots.binary_search(&index).is_ok();
            if picks.defer_taken(
                index,
                was_written,
                |from, to| crate::regions::touches_taken(from as usize, (to - from) as usize),
                |from, to| crate::shadow::keep_mirror(from, to - from),
                || {
                    matches!(
                        handle.and_then(crate::descriptor::view),
                        Some(crate::descriptor::View::Placed(_, resource, _)) if resource[0] == 1
                    )
                },
            ) {
                continue;
            }
            let (view, installed) = handle.map(|h| buffers.pick_buffer(index, h)).unwrap_or_default();
            if installed.held {
                // A free raced the pre-check. Returning the slot names it again.
                continue;
            }
            let now = match &view {
                Some(_) => {
                    // Every 64 views while the device lives (a cheap query).
                    if alive
                        && n % 64 == 63
                        && let Some(why) = crate::descriptor::host::device_removed()
                    {
                        alive = false;
                        GONE.store(true, Ordering::Relaxed);
                        let last: Vec<String> = slots[n - 63..=n]
                            .iter()
                            .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                            .map(|s| s.chars().take(200).collect())
                            .collect();
                        tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                        crate::host::log_removal_context();
                    }
                    picks.resolve(host, index, installed)
                }
                _ => None,
            };
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = picks.slots.get(&index)
                && let Some(what) = Picks::unheard(before, view.is_some(), now.as_ref())
                && !written
            {
                // Named since the pass began, for the next pass: by a
                // change of the copies of its memory, or by a release that
                // ended its view. (A log that lost some counts as naming.)
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = JoinedChanges::new(told);
                    [before, now.as_ref()].into_iter().flatten().any(|p| told.names(p.watch, p.window))
                });
                let released = crate::descriptor::ended_in(ended, ended_then)
                    .is_none_or(|gone| before.and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry)));
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            picks.update(index, now);
        }
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let views = picks.views;
        // With `held_as_set` the copies the pass only has the list hold come
        // as one object, kept from pass to pass, and the spans are those of
        // the other copies alone.
        let (spans, held) = picks.pass_copies(held_as_set);
        // Refresh can defer work on the list. Let heap destruction acquire
        // HEAP_PICKS independently of that work.
        drop(kept);
        drop(slots_zone);
        // What `Shadow::owned_use` does for each of the set's copies in a
        // build without diagnostics (no other build has a copy in the set,
        // `PickedCopy::held_whole`): the list holds it, and notes its use of
        // a buffer object that a write lock is open on now.
        if let Some((set, _)) = &held {
            list.hold_set(set);
            for object in set.objects() {
                if object.lock_open() {
                    list.note_open_use(object);
                }
            }
        }
        let refresh_zone = larp_tracy::zone_fine!("draw: heap buffer views, copies asked to refresh");
        // Memory that is not write-watched is copied whole by every refresh
        // (and must be refreshed every frame so streamed geometry is never
        // drawn from stale buffers). Each copy tracks its own monotonic
        // last-refreshed frame stamp (`Shadow::whole_due`) so an unwatched
        // copy is refreshed at most once per strictly newer frame without
        // keeping a map of past copy IDs.
        for (shadow, from, to) in spans.iter() {
            if shadow.unwatched() && !shadow.whole_due(frame) {
                continue;
            }
            Self::refresh_heap_copy(list, shadow, *from, to - from);
        }
        drop(refresh_zone);
        pass.finish();
        let copies = spans.len() + held.as_ref().map_or(0, |(set, _)| set.len());
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(copies as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(micros, Ordering::Relaxed);
        if said {
            let (made, in_set) = held.as_ref().map_or((0, 0), |(set, made)| (u64::from(*made), set.len() as u64));
            for (count, n) in HELD_SET_PASSES.iter().zip([1, micros, made, in_set]) {
                count.fetch_add(n, Ordering::Relaxed);
            }
        }
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies,
                // (Of the copies brought up to date alone, where the others
                // are held as a set.)
                mb = spans.iter().map(|s| s.2 - s.1).sum::<u64>() >> 20,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, list: &HostList, groups: Option<[u32; 3]>) {
        crate::capture::op(list as *const _ as usize, || {
            use std::fmt::Write;
            let mut text = dropped_root_heading(groups);
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(_) | Root::Short { .. } | Root::Four(_) => {
                        let v = root.words();
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let Some((calls, ordering)) = crate::barriers::epochs(list) else { return };
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            list.draw_counts.dropped();
            crate::pipeline::note_unwritten(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The console's structure builder never runs (`crate::bvh`): reached only with its
        // calls not hooked.
        if crate::pipeline::is_builder(self.pipeline as This) {
            list.draw_counts.dropped();
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "dispatch: dropped, no host pipeline"
            );
            list.draw_counts.dropped();
            crate::pipeline::note_unwritten(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots(list, Some([x, y, z]));
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        let Some(p) = self.bind_fitting(list, p, true) else {
            list.draw_counts.dropped();
            return;
        };
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        let groups = [x, y, z];
        let ([x, y, z], cut) = clamp_direct_dispatch(groups, p.group_base.is_some());
        if cut {
            once!(
                asked = format_args!("{}x{}x{}", groups[0], groups[1], groups[2]),
                sent = format_args!("{x}x{y}x{z}"),
                pipeline = %p.name,
                "dispatch: more than 65,535 groups in a dimension, past D3D12's limit, cut to 65,535"
            );
        }
        // (Nothing on a host that is no Intel adapter's; two programs' dispatches on one.)
        for stage in &p.stages {
            crate::barriers::exposure_wait(list, &stage.shader.hash);
        }
        crate::barriers::compute_run(list, 1);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        match p.group_base {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
                self.invalidate_fast_bind(true);
            }
            // (As an indirect one where `LARP_DISPATCH_OVERLAP` asks, on an Intel card.)
            _ => crate::overlap::dispatch(list, &mut self.cursor, [x, y, z]),
        }
        crate::barriers::mark_dirty(list, crate::barriers::DIRTY_COMPUTE_SHADING);
        order_compute_output(self, list, p);
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        list.draw_counts.dispatched();
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `LARP_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if stage.plan.uses_heap_buffers {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        if stage.plan.needs_strides {
            notes.push(format!("stride table {}", self.strides_heap().unwrap_or_else(|| "none".into())));
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu(address) - base, what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `LARP_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`larp_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if stage.plan.uses_heap_buffers {
                text.push_str("; picks buffers from the view heap by index (not listed)");
            }
            if stage.plan.needs_strides {
                let _ = write!(text, "; stride table {}", self.strides_heap().unwrap_or_else(|| "none".into()));
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= larp_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&larp_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if stage.plan.needs_strides
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        if self.masked_out() {
            return;
        }
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let prepared = self.prepare_for(list, false, true);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ran = if prepared == Prepare::Ready {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("mesh {x}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("mesh"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || format!("mesh {x}"));
            // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList6) with everything set.
            unsafe { list.list7.DispatchMesh(x, 1, 1) };
            crate::barriers::mark_dirty(list, crate::barriers::DIRTY_DRAW);
            if crate::mesh_rest::fenced() || crate::mesh_rest::rest_direct() {
                list.leave_mesh();
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
            self.gbuffer_drawn(list, x != 0);
            true
        } else {
            false
        };
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// [`State::bind`] of pipeline `p` of the bound title pipeline, with the pipeline bound. That
    /// is `p` itself wherever its stages read no table buffer views as root views (always,
    /// without `LARP_PROMOTE_SRVS`), or where root views can stand for all the views its tables
    /// hold. At the first view one cannot stand for ([`PromotedView::Unfit`],
    /// [`PromotedPlace::stands`]) it is the same pipeline with its tables read through lists
    /// (`HostPipeline::plain`), made then, and so it stays for every later bind: the program
    /// reads what it reads without the switch. Only where that cannot be made is `p` bound with
    /// zeros for what a root view cannot read. None: the draw or dispatch must not run.
    fn bind_fitting<'p>(&mut self, list: &HostList, p: &'p HostPipeline, compute: bool) -> Option<&'p HostPipeline> {
        let p = p.plain().unwrap_or(p);
        if self.bind(list, p, compute) {
            return Some(p);
        }
        if !std::mem::take(&mut self.promoted_places.unfit) {
            return None;
        }
        let p = crate::pipeline::plain_pipeline(self.pipeline as This, p).unwrap_or(p);
        self.bind(list, p, compute).then_some(p)
    }

    /// Where the table buffer views `views` that a stage reads as root shader
    /// resource views lie at this bind ([`State::promoted_bytes`]). None if a
    /// root view cannot stand for one of them, unless `whatever` asks for
    /// zeros in its place.
    fn promoted_bind(
        &mut self,
        list: &HostList,
        compute: bool,
        views: &[crate::pipeline::host::PromotedBuffer],
        whatever: bool,
    ) -> Option<PromotedBind> {
        // The counts first: what is found after stands while they do
        // ([`PromotedPlaces`]); read once for all of the stage's views.
        let key = (list.refresh_key(), crate::descriptor::stage::seq(), crate::bufobj::opened());
        let mut bind = PromotedBind::default();
        for view in views {
            let place = usize::from(view.place);
            let found = match self.promoted_bytes(list, compute, key, view) {
                Ok(found) => found,
                Err(zeros) if whatever => zeros,
                Err(_) => return None,
            };
            if let Some((gpu, shift, size)) = found
                && let (Some(at), Some(to)) = (bind.gpu.get_mut(place), bind.sizes.get_mut(place))
            {
                (*at, *to) = (Some(gpu), size);
                bind.shifts |= (shift & 3) << (2 * u32::from(view.place));
            }
        }
        Some(bind)
    }

    /// The host address a stage's root shader resource view of the table
    /// buffer view `view` names binds, and the dwords the program adds to its
    /// offsets through it (`larp_shader::emit::HostShader::promoted_srvs`,
    /// `USER_PROMOTED_SHIFTS`), and its size where the program checks reads.
    /// None, for zeros, where the table holds nothing to read, as the program
    /// reads a null view through its table's list. An error where it holds a
    /// view a root view cannot stand for ([`promoted_place`],
    /// [`PromotedPlace::stands`]), with what one can give of it.
    ///
    /// The bytes are the view's own where they lie, in the host copy the
    /// view's slot in the heap shows: nothing is copied for the root view,
    /// and it reads what a view in a table reads there, behind the same
    /// refresh of that copy. A view found once is found again by its record
    /// while its place stands ([`PromotedPlaces`]), so a bind of the same
    /// view reads the record and looks the place up.
    fn promoted_bytes(
        &mut self,
        list: &HostList,
        compute: bool,
        key: ((u64, u64), u64, u64),
        view: &crate::pipeline::host::PromotedBuffer,
    ) -> Result<Option<(u64, u32, u32)>, Option<(u64, u32, u32)>> {
        let handle = match self.promoted_handle(compute, view.slot, view.entry) {
            PromotedEntry::At(handle) => handle,
            PromotedEntry::PastHeap => {
                self.promoted_counts.add(2);
                return Ok(None);
            }
            PromotedEntry::NoTable => {
                once!(
                    slot = view.slot,
                    entry = view.entry,
                    "table entry: a stage reads a buffer view as a root view where no table is described, the pipeline \
                     reads its tables through lists"
                );
                self.promoted_counts.add(3);
                return Err(None);
            }
        };
        let lane = PromotedPlaces::lane(compute, view.place);
        let read = crate::descriptor::read_slot(handle);
        let (place, kept) = match self.promoted_places.find_at(lane, key, &read.raw) {
            Some(place) => (place, true),
            None => {
                let host = match self.heaps[0] {
                    0 => None,
                    h => crate::descriptor::heap(h as This).host(),
                };
                let place = promoted_place(list, host, read.kind, view.slot, view.entry);
                self.promoted_places.keep_at(lane, read.raw, place);
                (place, false)
            }
        };
        let place = match place {
            PromotedView::At(place) => place,
            PromotedView::Zeros => {
                self.promoted_counts.add(2);
                return Ok(None);
            }
            PromotedView::Unfit => {
                self.promoted_counts.add(3);
                return Err(None);
            }
        };
        // A view whose other reads are checked is told its size; one read
        // only unchecked is bound only where it holds what those read.
        let bound = if view.sized {
            place.sized(view.reach)
        } else {
            place.reaching(view.reach).map(|(gpu, shift)| (gpu, shift, 0))
        };
        if !place.stands(view.reach, view.sized) {
            once!(
                slot = view.slot,
                entry = view.entry,
                reach = view.reach,
                len = place.len,
                room = place.room,
                "table entry: a buffer view a stage reads as a root view ends before the stage's reads, or its buffer \
                 ends with it, the pipeline reads it through the table's list"
            );
            self.promoted_counts.add(3);
            return Err(bound);
        }
        self.promoted_counts.add(match (bound.is_some(), kept) {
            (true, false) => 0,
            (true, true) => 1,
            // (A view of no bytes.)
            (false, _) => 2,
        });
        Ok(bound)
    }

    /// The address of the record of entry `entry` of the view table at root
    /// parameter `slot`. Where [`State::stage_lists`] finds no table of the
    /// bound view heap there, or one nothing described, what becomes of the
    /// draw is its to say.
    fn promoted_handle(&self, compute: bool, slot: u8, entry: u32) -> PromotedEntry {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return PromotedEntry::NoTable;
        };
        let heap = match self.heaps[0] {
            0 => return PromotedEntry::NoTable,
            h => crate::descriptor::heap(h as This),
        };
        let described = self.table_slots[usize::from(compute)]
            .get(usize::from(slot))
            .is_some_and(|s| s.table == table && !matches!(s.described, Described::None));
        if !described || heap.index(table).is_none() {
            return PromotedEntry::NoTable;
        }
        if entry < entries_in(heap, table) {
            PromotedEntry::At(table + u64::from(entry) * 32)
        } else {
            PromotedEntry::PastHeap
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            // Samplers describe filtering only. Keep the mirror and null diagnostics.
            if !matches!(view, View::Sampler(_) | View::ConsoleSampler(_)) {
                readable(list, u.kind, &view, None);
            } else {
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SAMPLER_SKIPS, 1);
            }
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out. `counters`: the
    /// entries it is to be shown raw (`crate::ray_counters`).
    fn table_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        counters: Option<crate::ray_counters::Counters>,
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        let mut viewed = std::mem::take(&mut self.scratch.viewed);
        let mut twins = std::mem::take(&mut self.scratch.twins);
        let mut kinds = std::mem::take(&mut self.scratch.kinds);
        words.clear();
        starts.clear();
        let mut lists = StageListsScratch {
            words: &mut words,
            starts: &mut starts,
            selected: &mut selected,
            viewed: &mut viewed,
            twins: &mut twins,
            kinds: &mut kinds,
        };
        let handle = self.stage_lists(list, t, plan, compute, counters, made, &mut lists);
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        self.scratch.viewed = viewed;
        self.scratch.twins = twins;
        self.scratch.kinds = kinds;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`) or
    /// the raw one of a counter's (`crate::ray_counters`), reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    #[allow(clippy::too_many_arguments)]
    fn stage_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        counters: Option<crate::ray_counters::Counters>,
        made: &mut Vec<(u8, u32)>,
        lists: &mut StageListsScratch<'_>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        let StageListsScratch { words, starts, selected, viewed, twins, kinds } = lists;
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        }) else {
            once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            return None;
        };
        let host = heap.host()?;
        let heap_key = std::ptr::from_ref(heap) as usize;
        let staged_here = crate::descriptor::stage::region_in(&host.heap);
        // Live from here, before any look at a staged view
        // (`crate::descriptor::stage::Live`): what the lists name and made
        // readable stands while the state stays live.
        let live = self.live.begin();
        self.seen.begin(list, live);
        // The counts the lists stand under, before any record's slot is
        // loaded: a count that moves after this is found moved at the next
        // bind.
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                placed: self.seen.placed_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            // (Not while the title rewrites that table: `crate::list::thin`.)
            let _table = match described {
                Described::Persistent(i) => match crate::list::table_reading(i) {
                    Ok(reading) => reading,
                    Err(_) => return None,
                },
                _ => None,
            };
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks };
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
            let strip_shifts = stood.is_some() && t.replaced && built.has_shift();
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            // The entries at which the shader is shown the unsigned twin of
            // a 16-bit float or signed view (`crate::halves`).
            twins.clear();
            if !table_plan.half_dwords.is_empty() {
                half_twins_into(heap, &self.live, table, &table_plan.half_dwords, twins);
            }
            let halves = twins.len();
            // The entries it counts rays in, shown raw.
            for &k in counters.filter(|c| c.slot == slot).map_or(&[][..], |c| c.entries) {
                if let Some(view) = view_at(heap, &self.live, table + u64::from(k) * 32)
                    && let Some(raw) = crate::ray_counters::raw(&view)
                {
                    twins.push((k, view, raw));
                }
            }
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            // The entries named by their bytes' place that the stage reads
            // and whose word its program takes as a slot alone
            // (`slot_views`): each with the class the layout names it as.
            viewed.clear();
            if !built.bytes.is_empty() && (table_plan.every_slot || !table_plan.slot_bits.is_empty()) {
                viewed.extend(
                    built
                        .bytes
                        .iter()
                        .filter(|&&k| {
                            let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                            (table_plan.every_slot || slot) && reads.has(u32::from(k))
                        })
                        .filter_map(|&k| {
                            Some((
                                u32::from(k),
                                entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?),
                            ))
                        }),
                );
            }
            if !strip_shifts && twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                if reach > built.count {
                    once!(
                        slot,
                        reach,
                        count = built.count,
                        "table entry: a stage names or selects one at or past the table's size, it reads the null \
                         slot"
                    );
                }
                let start = words.len();
                words.extend_from_slice(&built.words);
                words.resize(start + len.max(reach as usize), host.title_null());
                // Each twin made readable as the kind the layout names its
                // entry as. A place the layout does not name has no twin:
                // the title wrote no record there, and it reads the null
                // slot as in the table's list.
                kinds.clear();
                kinds.extend(
                    twins
                        .iter()
                        .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e))),
                );
                if halves != 0 {
                    crate::halves::add(crate::halves::N::Fresh, 1);
                }
                for (n, ((k, view, twin), kind)) in twins.iter().zip(kinds.iter().copied()).enumerate() {
                    let Some(kind) = kind else {
                        continue;
                    };
                    let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                    if n < halves {
                        crate::halves::add(crate::halves::N::Twins, 1);
                    }
                    if let Some(w) = words.get_mut(start + *k as usize) {
                        *w = word;
                    }
                }
                if table_plan.every_slot {
                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                }
                for &(k, kind) in viewed.iter() {
                    let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                    if let Some(w) = words.get_mut(start + k as usize) {
                        *w = word;
                    }
                }
                if t.replaced {
                    strip_table_words_shifts(&mut words[start..]);
                }
                starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Own(start) => &words[start..start + p.len],
                    };
                    // SAFETY: room for `away` words at `to`, of the list's
                    // scratch memory, which nothing else writes; `at` and
                    // the list's length are within it.
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                if let Source::Table(table) = p.source {
                    let built = self.built_mut(compute, table);
                    (built.chunk, built.offset) = (p.chunk, p.offset);
                    crate::tablefill::add(crate::tablefill::N::Copied, 1);
                }
                at += p.len;
            }
            target = chunk;
        }
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |word| host.cpu(table_word_slot(word)).ptr, || program_of(self.pipeline, t));
            }
        }
        let view = match self.list_views.get(&(heap_key, target)) {
            Some(&view) if starts.iter().all(|p| p.chunk == target) => view,
            _ => {
                once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                return None;
            }
        };
        if !lone {
            made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stores = shader_stores();
        let stands = built.made
            && built.store_compatible(stores)
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        if !stands {
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before = std::mem::take(&mut built.prior)
                && built.store_compatible(stores)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            if from_before {
                std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            }
            built.bytes.clear();
            let (count, layout_iter) = tablefill::iter(described)?;
            let same_layout = if from_before && count == built.count {
                let most = layout_iter.remaining_upper_bound();
                name_again(&mut built.entries, layout_iter, most)
            } else {
                built.entries.clear();
                built.entries.reserve(layout_iter.remaining_upper_bound());
                built.entries.extend(layout_iter);
                false
            };
            let from_before = same_layout
                && whole(count, built.entries.len(), built.records.len(), built.words.len(), built.at.len());
            if same_layout && !from_before {
                // (Issue 3844: such a build wrote a record past the end.)
                once!(
                    entries = built.entries.len(),
                    records = built.records.len(),
                    words = built.words.len(),
                    at = built.at.len(),
                    count,
                    "descriptor tables: the list before is short of a record, a word or a place for some entry; built whole (said once)"
                );
                built.entries.iter_mut().for_each(|e| *e &= SHAPE);
            }
            if !from_before {
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                built.at.clear();
                built.at.resize(built.words.len(), 0);
                built.has_dups = false;
                built.records.clear();
                built.records.resize(built.entries.len(), None);
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let (mut carried, mut next_bytes) = (0u64, 0);
            built.found.clear();
            if from_before {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            built.rebuild_entries(|built, i, e| {
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                let kept = if from_before {
                    // SAFETY: an entry of the transient table in the view heap, 32 bytes.
                    let record = title(k).map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() });
                    // The entry of the list before, if its word was found from
                    // this very record; and whether its word names bytes by
                    // their place (the slots of those are in the entries' order).
                    let before = (record.is_some() && built.records[i] == record).then_some(e);
                    // Carried: a staged view's slot or the null slot, bytes'
                    // place, the place of constants the card reads in place.
                    let carries = |old: u32| match Own::of(old) {
                        Own::None => true,
                        Own::Place => was_bytes || built.words[k as usize] & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                        Own::View | Own::Refused => false,
                    };
                    match before {
                        Some(old) if carries(old) => {
                            #[cfg(feature = "diagnostics")]
                            if crate::copystat::deep_checks() {
                                self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                            }
                            let carried_entry = Lasts::carry(old, emptied, opened, built.counts.placed != now.placed);
                            if was_bytes {
                                built.bytes.push(slot);
                            }
                            carried += 1;
                            return Some(carried_entry);
                        }
                        // A single slot of the list's own with a view of the
                        // record: taken again for the same record, as at a walk
                        // again. (A constant view's bytes are taken anew.)
                        Some(old) if Own::of(old) != Own::Place => {
                            Some((Own::of(old), table_word_slot(built.words[k as usize])))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if from_before {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                let slot_read = title(k).map(|_| crate::descriptor::read_slot(handle(k)));
                let entry = match slot_read.and_then(|s| match s.kind {
                    crate::descriptor::SlotKind::Staged(r) => bytes_word(list, host, &r, entry_kind(e)),
                    _ => None,
                }) {
                    Some(word) => {
                        built.bytes.push(slot);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                    }
                    None => self.list_entry(
                        list,
                        host,
                        heap_key,
                        staged_here,
                        slot_read.map(|s| s.kind),
                        entry_kind(e),
                        reads.has(k),
                        kept,
                    )?,
                };
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.set_slot_index(k as usize, i, from_before);
                built.records[i] = slot_read.map(|s| s.raw);
                Some(walked(e, &entry))
            })?;
            if changed {
                built.packed_shift = None;
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            built.shader_stores = stores;
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            if !from_before {
                return Some(());
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            // Byte slots are appended in entry order during the fill.
            let mut bytes = built.bytes.iter().copied().peekable();
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                let by_place = if built.has_dups {
                    built.bytes.contains(&(k as TableSlot))
                } else {
                    bytes.next_if_eq(&(k as TableSlot)).is_some()
                };
                if by_place {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    Own::Place => Some((Own::Place, *word)),
                    own => Some((own, table_word_slot(*word))),
                };
                let slot_kind = title(k).map(|_| crate::descriptor::read_slot(handle(k)).kind);
                let entry =
                    self.list_entry(list, host, heap_key, staged_here, slot_kind, entry_kind(*e), reads.has(k), kept);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                built.packed_shift = None;
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            built.shader_stores = stores;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            built.invalidate_counts(emptied, opened, built.counts.placed != now.placed, crate::perf_flags::opt_draw_bind());
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        if crate::perf_flags::opt_draw_bind() && !built.reads_owed(reads.bits, reads.picks) {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            if let Some(lasts) = state.read_entry(list, title(k), built.words[k as usize], handle(k), entry_kind(e)) {
                built.apply_resolved(k, lasts);
            }
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let slot_kind = title.map(|_| crate::descriptor::read_slot(handle).kind);
        let found = if was_bytes {
            slot_kind.and_then(|k| match k {
                crate::descriptor::SlotKind::Staged(r) => bytes_word(list, host, &r, entry_kind(old)),
                _ => None,
            })
        } else {
            self.list_entry(list, host, heap_key, staged_here, slot_kind, entry_kind(old), false, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = match slot_kind {
            Some(crate::descriptor::SlotKind::Staged(r)) => Some(r),
            _ => None,
        };
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(table_word_slot(word)) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        let slot = if word & larp_shader::emit::BYTES_IN_HEAP == 0 {
            Some(table_word_slot(word))
        } else {
            None
        };
        let record = crate::descriptor::staged_record(handle);
        if let Some(slot) = slot
            && let Some(r) = record
            && let Some(q) = stage::quick(&r)
            && q.index == slot
            && let Some(n) = stage::numbered(slot)
        {
            if self.seen.named.test(n)
                && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
            {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            if let Some(taken) = stage::find(&r, &self.live)
                && taken.index() == slot
            {
                return match staged_read(list, kind, &taken) {
                    Some(steady) if self.seen.named.test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
        }
        let Some(record) = record else { return Some(Lasts::List) };
        let Some(view) = crate::descriptor::record_view(record) else { return Some(Lasts::List) };
        let read = || readable(list, kind, &view, None);
        if kind == ResourceType::Srv {
            direct_read(list, record, &view, read).map(Steady::lasts)
        } else {
            read().map(Steady::lasts)
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => &mut self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
            }
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[&i],
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory, a free slot or a readable view of the chunk.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `crate::host::ScratchCursor::view`.)
        let Some((buffer, offset, to)) = self.cursor.words(list, n) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        if !self.list_views.contains_key(&(heap_key, chunk)) {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            if host.raw_at(view, &buffer, 0, width).is_none() {
                self.singles.1.push(view);
                return None;
            }
            self.list_views.insert((heap_key, chunk), view);
        }
        Some((chunk, offset, to))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        slot: Option<crate::descriptor::SlotKind>,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        use crate::descriptor::SlotKind;
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) = (0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        let Some(slot) = slot else {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
        };
        // Named by the list already, with nothing left to make readable (or
        // nothing to make readable now: the stage does not read it).
        if staged_here
            && let SlotKind::Staged(ref r) = slot
            && let Some(q) = stage::quick(r)
            // A storing table publishes even unread words for later stages.
            // Only take checks store_ready for both carried and kept buffers.
            && (q.texture || kind != ResourceType::Uav || !shader_stores())
            && let Some(n) = stage::numbered(q.index)
            && self.seen.named.test(n)
        {
            let ready = self.seen.ready(list, n, kind, q.texture);
            if ready.is_some() || !read {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, r, read && !q.texture);
                count_view(if q.carried { Sight::Carried } else { Sight::Table });
                count_view(Sight::Repeat);
                count(staged_kind);
                as_constants();
                let lasts = ready.unwrap_or(Lasts::Counts);
                return Some(Entry { word: pack_table_word(q.index, host), owed: ready.is_none(), lasts, own: Own::None });
            }
        }
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if !read {
                return None;
            }
            if staged.is_none() && kind == ResourceType::Srv && let SlotKind::Staged(record) = slot {
                return direct_read(list, record, view, || readable(list, kind, view, None));
            }
            match staged {
                Some(taken) => staged_read(list, kind, taken),
                None => readable(list, kind, view, None),
            }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match slot {
            SlotKind::Staged(r) if staged_here => match stage::take(&r, &self.live) {
                Got::Staged(taken) => {
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    let texture = crate::descriptor::host::is_texture_view(taken.view());
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    let mut ready = n.and_then(|n| self.seen.ready(list, n, kind, texture));
                    if ready.is_none()
                        && let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                        ready = self.seen.ready(list, n, kind, texture);
                    }
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    return Some(Entry { word: pack_table_word(index, host), owed: ready.is_none(), lasts, own: Own::None });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    return Some(Entry { word: pack_table_word(index, host), owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused });
                }
                Got::Gone => None,
            },
            SlotKind::Staged(r) => {
                let view = crate::descriptor::record_view(r);
                if view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
            SlotKind::Constant(address, size) => Some(View::Constant(address, size)),
            SlotKind::Other => None,
        };
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place });
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`larp_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => match table_constants(list, &mut self.cursor, host, &mut self.memo, address, size) {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    // Diagnostics: the bytes kept for the compare once the
                    // list has run (`crate::constcheck`); and an entry the
                    // layout names as another kind of view, which reads the
                    // null slot for this dword.
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(larp_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::At(buffer, offset)) => {
                    let index = self.constant_slot(heap_key, host, &buffer, offset, size)?;
                    count(constant_kind);
                    constants(index)
                }
                Some(Constants::AtCached(buffer, offset)) => {
                    let (index, _) = self.const_at_slot(heap_key, host, &buffer, offset, size)?;
                    count(constant_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
                }
            },
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                Some(Entry { word: pack_table_word(index, host), owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(pack_table_word(index, host))
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through or counts rays in, shown as `twin`, its unsigned twin
    /// (`crate::halves`) or its raw one (`crate::ray_counters`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        Some(pack_table_word(index, host))
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// Returns a dynamic raw SRV slot for a stable constant view, reusing an
    /// identical binding within the open command list.
    fn const_at_slot(
        &mut self,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        buffer: &ID3D12Resource,
        offset: u64,
        size: u32,
    ) -> Option<(u32, bool)> {
        let aligned_size = u64::from(size).next_multiple_of(256);
        let key = (heap_key, buffer.as_raw() as usize, offset, aligned_size);
        if let Some(cached) = self.const_at_cache_hit(&key) {
            return Some((cached, false));
        }
        let cache_miss = self.const_at_cache_miss();
        let (index, made) = self.constant_slot_with_status(heap_key, host, buffer, offset, size)?;
        if made && cache_miss && self.const_at_cache.len() < usize::from(CONST_AT_CACHE_MISS_LIMIT)
        {
            self.const_at_cache.insert(key, index);
        }
        Some((index, made))
    }

    /// A hit starts a new run of unique views.
    #[inline]
    fn const_at_cache_hit(&mut self, key: &(usize, usize, u64, u64)) -> Option<u32> {
        if self.const_at_cache_misses == 0 {
            return self.const_at_cache.get(key).copied();
        }
        let slot = self.const_at_cache.get(key).copied()?;
        self.const_at_cache_misses = 0;
        Some(slot)
    }

    /// Stops admitting new keys after a long miss streak; existing keys may still hit.
    #[inline]
    fn const_at_cache_miss(&mut self) -> bool {
        if self.const_at_cache_misses >= CONST_AT_CACHE_MISS_LIMIT {
            return false;
        }
        self.const_at_cache_misses += 1;
        true
    }

    /// A refused view reads zeros for this entry. The rest of the table
    /// is still usable, unlike a refused view of the list itself.
    fn constant_slot(
        &mut self,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        buffer: &ID3D12Resource,
        offset: u64,
        size: u32,
    ) -> Option<u32> {
        self.constant_slot_with_status(heap_key, host, buffer, offset, size)
            .map(|(index, _)| index)
    }

    fn constant_slot_with_status(
        &mut self,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        buffer: &ID3D12Resource,
        offset: u64,
        size: u32,
    ) -> Option<(u32, bool)> {
        let index = self.single(heap_key, host)?;
        let len = u64::from(size).next_multiple_of(256);
        if host.raw_at(index, buffer, offset, len).is_none() {
            // Return the unpublished slot first, even if it was the last one.
            self.singles.1.push(index);
            return self
                .null_constants(heap_key, host)
                .map(|index| (index, false));
        }
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(
            crate::descriptor::host::drawstat::CONSTANTS_MADE,
            1,
        );
        Some((index, true))
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::CONSTANTS_NULL, 1);
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    #[inline]
    fn reset_singles(&mut self, heap_key: usize) {
        if self.singles.0 != heap_key {
            self.singles.0 = heap_key;
            // The indices belong to the old heap; the Vec storage does not.
            self.singles.1.clear();
        }
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        self.reset_singles(heap_key);
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// Only copies and bracketing barriers are recorded; invoked after
    /// `prepare` succeeds so cold pipelines are resolved and dropped draws
    /// never trigger a copy.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        let prepared = self.prepare(list, false);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ready = prepared == Prepare::Ready;
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        // Guard behind `ready` so a cold pipeline skips the probe and does not
        // spuriously invalidate `self.input_vertex`.
        let rects = ready && self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if rects {
            if !ran {
                self.lost(Lost::Rectangles);
            }
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            if crate::hudless::wanted() {
                self.before_shown_target(list, vertices == 3 && instances == 1);
            }
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let hud = self.hud_viewport();
            let frontend = hud.or_else(|| if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None });
            if let Some(viewport) = hud { self.set_hud_scissors(list, viewport); }
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            crate::barriers::mark_dirty(list, crate::barriers::DIRTY_DRAW);
            if hud.is_some() { scissors(list, &self.scissors); }
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
            self.gbuffer_drawn(list, count != 0 && instances != 0);
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::peek_host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::peek_host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Draw the legacy frontend projection on its authored canvas (Darner / DexNom).
    fn set_hud_scissors(&mut self, list: &HostList, viewport: D3D12_VIEWPORT) {
        map_hud_scissors_into(&mut self.hud_scissors, &self.scissors, viewport);
        scissors(list, &self.hud_scissors);
    }

    fn hud_viewport(&mut self) -> Option<D3D12_VIEWPORT> {
        if !crate::hud_layout::active() {
            return None;
        }
        let &[target] = self.targets.as_slice() else { return None };
        let resource = crate::resource::host_copy_made(target as This)?;
        // SAFETY: the shared host copy remains live for this query.
        let desc = unsafe { resource.texture.GetDesc() };
        let [viewport] = self.viewports.as_slice() else { return None };
        if (desc.Width, desc.Height, desc.Format.0) != (3840, 2160, 28)
            || (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 3840.0, 2160.0)
        {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // A stencil quad begins the radar background group. Identify its
        // geometry as well as its shader, since menus use the same shader.
        let stencil_quad = pipeline.stages.iter().any(|s| s.shader.hash == "2372f66e8b65736f");
        let stencil_radar = if stencil_quad {
            (|| {
                let Root::Table(table) = self.roots_ref(false).first()? else { return None };
                let View::Constant(address, 768) = crate::descriptor::view(*table)? else { return None };
                let mut bytes = [0u8; 16];
                if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
                let x = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                let translation = f32::from_le_bytes(bytes[12..].try_into().ok()?);
                Some((x - 0.3229167).abs() < 0.0001 && (translation + 0.97083336).abs() < 0.0001)
            })().unwrap_or(false)
        } else {
            false
        };
        let minimap = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "67e814f3c3be6dac")
                || !pipeline.stages.iter().any(|s| s.shader.hash == "46447d58f4954cd1")
            {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Shader(source, _) = crate::descriptor::view(*table)? else { return None };
            let source = crate::resource::host_copy_made(source as This)?;
            // SAFETY: the shared host copy remains live for this query.
            let source = unsafe { source.texture.GetDesc() };
            // The isolated radar surface observed in the retail Series X capture.
            Some((source.Width, source.Height, source.Format.0) == (994, 624, 87))
        })().unwrap_or(false);
        let stat_badge = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "d166c341988178de") {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Constant(address, 1536) = crate::descriptor::view(*table)? else { return None };
            let mut bytes = [0u8; 32];
            if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
            let f = |i: usize| -> Option<f32> {
                Some(f32::from_le_bytes(bytes[i * 4..(i + 1) * 4].try_into().ok()?))
            };
            let (r, g, b, mul_r, mul_g, mul_b) = (f(0)?, f(1)?, f(2)?, f(4)?, f(5)?, f(6)?);
            Some(
                r < -0.5
                    && g < -0.5
                    && b < -0.5
                    && (mul_r - 1.0).abs() < 0.01
                    && (mul_g - 1.0).abs() < 0.01
                    && (mul_b - 1.0).abs() < 0.01,
            )
        })().unwrap_or(false);
        let (next_group, in_radar) = advance_hud_radar_group(
            self.hud_radar_group,
            stencil_quad,
            stencil_radar,
            minimap,
            stat_badge,
        );
        self.hud_radar_group = next_group;
        crate::hud_layout::viewport(*viewport, in_radar)
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = larp_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&mut self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            // A product that overflows u64 is refused, not wrapped: a
            // wrapped size would hand the GPU a tiny buffer for a huge
            // draw.
            let (Some(vertex_len), Some(scratch_len)) = (
                rects_scratch_len(rects, 3, stride),
                rects_scratch_len(rects, 6, stride),
            ) else {
                once!(slot, "rectangles: scratch size overflows, not drawn");
                return false;
            };
            // The view's `SizeInBytes` is u32: a scratch that does not fit
            // in u32 would truncate there, so the view would not describe
            // the bytes the CPU filled. Refused before any allocation.
            if scratch_len > u64::from(u32::MAX) {
                once!(slot, "rectangles: scratch size exceeds u32, not drawn");
                return false;
            }
            if v.address == 0
                || stride == 0
                || !vertices_fit(first, count, stride, u64::from(v.size))
                || crate::shadow::find(from, vertex_len).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, vertex_len as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, vertex_len as usize);
                return false;
            }
            let Some((_, _, gpu, to)) = self.cursor.view(list, scratch_len) else {
                return false;
            };
            // SAFETY: the list owns the scratch allocation for all submissions.
            if !unsafe { defer_rect_read(list, from, vertex_len, to as usize, stride as usize, elements) } {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        let prepared = self.prepare(list, true);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ran = prepared == Prepare::Ready;
        if ran {
            if crate::hudless::wanted() {
                self.before_shown_target(list, false);
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            let hud = self.hud_viewport();
            if let Some(viewport) = hud {
                self.set_hud_scissors(list, viewport);
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            crate::barriers::mark_dirty(list, crate::barriers::DIRTY_DRAW);
            if hud.is_some() {
                scissors(list, &self.scissors);
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
            self.gbuffer_drawn(list, indices != 0 && instances != 0);
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. Returns [`Prepare::Ready`] when recorded,
    /// [`Prepare::MaskedOut`] when skipped by a zero-pixel quad mask (no drop
    /// and no occlusion-query update), or [`Prepare::Dropped`] if it cannot
    /// run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> Prepare {
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // Skip before the argument clamp can mutate the indirect buffer.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            if kind == DISPATCH {
                crate::pipeline::note_unwritten(self.pipeline as This);
            }
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                if kind == DISPATCH {
                    self.list_dropped_roots(list, None);
                }
            }
            return self.lost(Lost::Skipped);
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return Prepare::Dropped;
        }
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            return Prepare::MaskedOut;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let p = match crate::pipeline::host_pipeline_for_draw(self.pipeline as This, || self.in_settled_view(list)) {
            Ok(p) => p,
            Err(why) => {
                if kind == DISPATCH {
                    crate::pipeline::note_unwritten(self.pipeline as This);
                }
                #[cfg(feature = "diagnostics")]
                {
                    crate::pipeline::note_drop(self.pipeline as This);
                    if kind == DISPATCH {
                        self.list_dropped_roots(list, None);
                    }
                }
                return self.lost(why);
            }
        };
        // Re-check quad mask once a cold pipeline resolves synchronously,
        // matching the warm fast-path above without a second `host_pipeline` call.
        if kind != DISPATCH && self.is_masked_out(p) {
            return Prepare::MaskedOut;
        }
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            let rectangles = matches!(kind, DRAW | INDEXED) && !p.compute && !p.mesh;
            return self.lost(if rectangles { Lost::Rectangles } else { Lost::OtherKind });
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
            why("arguments outside title buffers");
            return self.lost(Lost::Arguments);
        };
        let counter = match count {
            Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return self.lost(Lost::Arguments);
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return self.lost(Lost::Arguments);
        };
        let offset = args.offset(arguments);
        if !offset.is_multiple_of(4) || counter.as_ref().is_some_and(|(s, at)| !s.offset(*at).is_multiple_of(4)) {
            why("unaligned host indirect offset");
            return self.lost(Lost::Arguments);
        }
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that, else as made.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            p.group_base
        } else {
            None
        };
        let facts = based.and(p.first_stage_facts.as_ref());
        let plan = facts.and_then(|facts| facts.split_plan(crate::host::output_size()));
        let mut parts = if let Some((base, plan)) = based.zip(plan) {
            let Some(signature) = split_signature() else {
                why("no split dispatch signature");
                return self.lost(Lost::Arguments);
            };
            Some((base, plan, signature))
        } else {
            None
        };
        // While a compute program is missing, what this reads may be old memory.
        let numbers = if parts.is_none() && max != 0 {
            crate::unwritten::numbers()
        } else {
            crate::unwritten::Numbers::Written
        };
        #[cfg(feature = "diagnostics")]
        let mut exempt = facts.filter(|_| parts.is_none()).map(|facts| facts.bound);
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
        let (bounded, at, unclamped) = {
            args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            // The title's own record is executed where it is, in its host
            // copy: an indirect execution as the title made it. By the
            // title's ordering a record holds what its writer put there when
            // it is executed (its barrier to execute-indirect after the
            // write, passed through, or its wait for the writer's value: a
            // barrier at the start of the host list after it, `crate::list`
            // `cut`), and the title bounds nothing itself;
            // a clamp pass per such
            // record changed the counts of none. The list's budget does not
            // apply to it. Records executed in parts are clamped: a clamp
            // binds a compute pipeline of its own and copies clamped active
            // records into a place of a scratch buffer. So is any record
            // while a dispatch waits for its program or went without
            // (`crate::unwritten`): no writer stands behind it then.
            let own = parts.is_none().then(|| (args.buffer.clone(), offset));
            let clamped = match &parts {
                Some((_, plan, _)) => {
                    crate::barriers::flush_lazy(list);
                    list.leave_mesh();
                    crate::indirect::bound_split(list, (&args.buffer, offset), *plan)
                }
                None if numbers != crate::unwritten::Numbers::Written => {
                    crate::barriers::flush_lazy(list);
                    list.leave_mesh();
                    let count = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                    crate::indirect::bound_call(list, (kind, stride, max), (&args.buffer, offset), count)
                }
                None => None,
            };
            let unclamped = clamped.is_none();
            #[cfg(feature = "diagnostics")]
            if !unclamped {
                exempt = None;
            }
            let bounded = clamped.or(own.filter(|_| numbers != crate::unwritten::Numbers::Missing));
            let Some((bounded, at)) = bounded else {
                why("not bounded (no clamp, or arguments not 4-byte aligned)");
                if kind == DISPATCH {
                    crate::pipeline::note_unwritten(self.pipeline as This);
                }
                return self.lost(Lost::Arguments);
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = facts.map_or(u32::MAX, |facts| facts.check_tag);
                crate::indirect::record_check(list, (&bounded, at), tag)
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp or a check bound its own compute pipeline and root.)
            if !unclamped || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (bounded, at, unclamped)
        };
        let prepared = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => {
                match self.bind_fitting(list, p, true) {
                    Some(bound) => {
                        // (The pipeline bound in its place takes the group base at a place of
                        // its own.)
                        if let (Some((base, ..)), Some(own)) = (&mut parts, bound.group_base) {
                            *base = own;
                        }
                        Prepare::Ready
                    }
                    None => Prepare::Dropped,
                }
            }
            _ => Prepare::Dropped,
        };
        match prepared {
            Prepare::Ready => {}
            Prepare::MaskedOut => return Prepare::MaskedOut,
            Prepare::Dropped => {
                why("prepare failed");
                return Prepare::Dropped;
            }
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if !unclamped {
                    Err("clamped into the scratch buffer: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        // (`execute_split` counts its parts itself.)
        if kind == DISPATCH && parts.is_none() {
            crate::barriers::compute_run(list, max);
        }
        crate::barriers::flush_lazy(list);
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        unsafe {
            if let Some((base, plan, signature)) = &parts {
                crate::indirect::execute_split(list, signature, (&bounded, at), *base, *plan);
                self.sent.forget(true, base.0);
                self.invalidate_fast_bind(true);
            } else {
                list.list.ExecuteIndirect(
                    &signature,
                    max,
                    &bounded,
                    at,
                    counter.as_ref().map(|(s, _)| &s.buffer),
                    counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                )
            }
        };
        crate::barriers::mark_dirty(list, indirect_dirty_stages(kind));
        if kind == MESH && (crate::mesh_rest::fenced() || crate::mesh_rest::rest_direct()) {
            list.leave_mesh();
        }
        if kind == DISPATCH {
            order_compute_output(self, list, p);
            if crate::rr::active() && crate::rr::water::enabled()
                && p.stages.first().is_some_and(|s| crate::indirect::water_prepass(&s.shader.hash))
            {
                let single = list.rr.is_graphics() && max == 1 && count.is_none() && parts.is_none();
                let tables = match self.roots_ref(true).as_slice() {
                    [Root::Table(scene), Root::Table(water), ..] if single => self.heap_of(*scene)
                        .filter(|heap| !heap.samplers())
                        .and_then(|heap| crate::rr::water::Tables::new([*scene, *water], heap.start, heap.end())),
                    _ => None,
                };
                if crate::rr::water::capture(list, tables) {
                    self.after_foreign(list);
                }
            }
            if max == 1
                && count.is_none()
                && parts.is_none()
                && crate::rr::active()
                && list.rr.is_graphics()
                && p.first_stage_facts.as_ref().is_some_and(|facts| facts.spatial_filter)
                && let [Root::Table(scene), Root::Table(refl), ..] =
                    self.roots_ref(true).as_slice()
                && *scene != 0
                && *refl != 0
                && let Some(depth_slot) = scene.checked_add(crate::rr::SCENE_DEPTH * 4)
                && let Some(hit_slot) = refl.checked_add(16 * 4)
                && let Some(owners_slot) = refl.checked_add(32 * 4)
                && let Some(View::Shader(depth, _)) = crate::descriptor::view(depth_slot)
                && let Some(View::Shader(hit, _)) = crate::descriptor::view(hit_slot)
                && let Some(View::Shader(owners, _)) = crate::descriptor::view(owners_slot)
            {
                // Match the list token used by RR preflight even across a present.
                let frame = list.frame();
                if let Some(route) = crate::rr::hit::note(list, hit, owners, depth, frame) {
                    list.rr.note_hit(route);
                    self.after_foreign(list);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(unclamped.then_some((arguments, len))));
        if kind == DISPATCH {
            list.draw_counts.dispatched();
        } else {
            list.draw_counts.drew();
            // How many records the card takes from a counter is not known
            // here, and may be none: the bind waits for a draw that is
            // certain.
            if counter.is_some() && self.pending_gbuffer.is_some() {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::debug!(
                        "ray reconstruction: an indirect draw into the G-buffer whose count is the card's does not \
                         make it the latest (said once)"
                    );
                });
            }
            self.gbuffer_drawn(list, counter.is_none() && max != 0);
        }
        Prepare::Ready
    }
}

/// Producer stages dirtied by an `ExecuteIndirect` command signature `kind`
/// (`0 = DRAW`, `1 = DRAW_INDEXED`, `2 = DISPATCH`, `10 = DISPATCH_MESH`),
/// the fetch of its arguments among them: a barrier may wait for that alone.
pub(crate) fn indirect_dirty_stages(kind: u32) -> u32 {
    crate::barriers::DIRTY_EXECUTE_INDIRECT
        | match kind {
            2 => crate::barriers::DIRTY_COMPUTE_SHADING,
            0 | 1 | 10 => crate::barriers::DIRTY_DRAW,
            _ => crate::barriers::DIRTY_ALL,
        }
}

// Use the very slots bound by root_uav. Heap-indexed, table, image and
// raw-address stores cannot be proven complete by enumerating root slots.
fn window_buffers<'a>(
    state: &'a State,
    pipeline: &HostPipeline,
) -> Option<smallvec::SmallVec<[&'a ID3D12Resource; 8]>> {
    let [stage] = pipeline.stages.as_slice() else { return None };
    let t = stage.translated();
    if t.replaced || t.stores_images || t.stores_by_address || stage.plan.uses_heap_buffers
        || t.used.iter().any(|u| u.kind == ResourceType::Uav && u.root != RootType::Descriptor)
        || state.heaps[0] == 0
    {
        return None;
    }
    let heap = std::ptr::from_ref(crate::descriptor::heap(state.heaps[0] as This)) as usize;
    let mut buffers = smallvec::SmallVec::new();
    for &(slot, _) in &stage.root_uavs {
        if slot >= larp_shader::emit::sites::SLOT_RTAS {
            return None;
        }
        let &Root::View(address, _) = state.roots_ref(true).get(usize::from(slot))? else { return None };
        let (_, Some(shadow), true) = state.root_uav_slots.get(&(heap, address, 0))? else { return None };
        if !crate::barriers::eligible_shadow_uav(shadow, address, address.checked_add(shadow.left(address))?) {
            return None;
        }
        buffers.push(&shadow.buffer);
    }
    Some(buffers)
}

fn order_compute_output(state: &State, list: &HostList, pipeline: &HostPipeline) {
    if let Some(wait) = pipeline.first_stage_facts.as_ref().and_then(|facts| facts.after_compute) {
        if (list.pending_barriers.compiler || list.pending_barriers.is_lazy())
            && let Some(resources) = window_buffers(state, pipeline)
        {
            crate::barriers::record_buffer_wait(list, wait, &resources);
        } else {
            crate::barriers::wait(list, wait);
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("window visibility: ordered the culling dispatch's writes on the GPU"));
    }
}

/// A direct dispatch's groups cut to D3D12's limit of 65,535 per dimension:
/// more is undefined on the host (the driver may drop the dispatch or stop
/// the device), as for mesh dispatches. With a group base `x` is left as
/// asked, for the caller runs it in parts; `y` and `z` are always cut. Says
/// whether anything was cut.
///
/// Adapted from larp-more-better (`e605cbd`, after larp-frontier), licensed
/// under GPL-3.0-or-later.
fn clamp_direct_dispatch(groups: [u32; 3], has_group_base: bool) -> ([u32; 3], bool) {
    let max = crate::indirect::PART;
    let x = if has_group_base { groups[0] } else { groups[0].min(max) };
    let out = [x, groups[1].min(max), groups[2].min(max)];
    (out, out != groups)
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// The word at `entry` of the list a bind built for the table at root
/// parameter `slot` (`lists`: each table's slot and list words), for a list
/// word in the user data (`USER_TABLE_WORD`): what the program would read
/// from `t<SLOT_TABLES>` there. None where the bind built no list for the
/// table or the list is shorter ([`State::table_word`] then).
fn list_word(lists: &[(u8, &[u32])], slot: u8, entry: u32) -> Option<u32> {
    lists.iter().find(|&&(s, _)| s == slot).and_then(|(_, words)| words.get(entry as usize).copied())
}

/// The signature shared by all parts of a clamped dispatch.
pub(crate) fn split_signature() -> Option<ID3D12CommandSignature> {
    host_signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32, crate::indirect::PART_BYTES as u32)
}

#[cfg(test)]
thread_local! {
    static TEST_MOCK_HOST_SIGNATURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct MockIndirectSignatureGuard(bool);

#[cfg(test)]
impl Drop for MockIndirectSignatureGuard {
    fn drop(&mut self) {
        TEST_MOCK_HOST_SIGNATURE.set(self.0);
    }
}

/// Enables a thread-local mock [`ID3D12CommandSignature`] in [`host_signature`]
/// so CPU mock-list tests exercise `ExecuteIndirect` without a hardware device.
#[cfg(test)]
pub(crate) fn with_mock_indirect_signature() -> MockIndirectSignatureGuard {
    MockIndirectSignatureGuard(TEST_MOCK_HOST_SIGNATURE.replace(true))
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
pub(crate) fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    #[cfg(test)]
    if TEST_MOCK_HOST_SIGNATURE.get() {
        return Some(crate::host::pix_test_support::mock_command_signature());
    }
    type Made = Vec<((u32, u32), ID3D12CommandSignature)>;
    // Each thread keeps the ones it asked for: the lock is taken at a
    // thread's first ask of a kind only.
    thread_local! {
        static MINE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mine = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| s.clone()));
    if mine.is_some() {
        return mine;
    }
    let signature = host_signature_made(kind, stride)?;
    MINE.with_borrow_mut(|m| m.push(((kind, stride), signature.clone())));
    Some(signature)
}

/// The arguments of a host command signature for an indirect `kind` (the
/// title's code, which is D3D12's argument type): the draw, the dispatch or the
/// mesh dispatch alone. No root argument: the root constants the bind set, each
/// user-data dword at the place the translation reads it from (the console's,
/// or the dense layout's), stay in force for every command it runs.
fn signature_arguments(kind: u32) -> [D3D12_INDIRECT_ARGUMENT_DESC; 1] {
    [D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    }]
}

/// [`host_signature`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let arguments = signature_arguments(kind);
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// The view the descriptor at `handle` shows, `live`'s taken one of a staged record included.
/// (An entry past the heap's end has no record: a list names the null slot there.)
fn view_at(heap: &crate::descriptor::Heap, live: &crate::descriptor::stage::Live, handle: u64) -> Option<View> {
    heap.index(handle)?;
    if let Some(r) = crate::descriptor::staged_record(handle)
        && let Some(taken) = crate::descriptor::stage::find(&r, live)
    {
        return Some(taken.view().clone());
    }
    crate::descriptor::view(handle)
}

/// For the table at `table`, populates `twins` with the entries among the
/// shader's half places there (`halves`, their dwords, `HostShader::half_views`)
/// whose view has an unsigned twin (`crate::halves::twin`): (entry, view, twin).
/// Each half place's view is counted by its format (`crate::halves::looked`).
fn half_twins_into(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
    twins: &mut Vec<(u32, View, View)>,
) {
    twins.clear();
    for &dword in halves {
        let k = dword / 8;
        let view = view_at(heap, live, table + u64::from(k) * 32);
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
}

/// Where a root shader resource view reads the bytes of the buffer view a
/// table holds in a record of kind `kind` (entry `entry` of the table at
/// root parameter `slot`), with those bytes made readable for `list` as a
/// table's view of them is ([`readable`]: the same refresh of the same host
/// copy, so what a dispatch of the list wrote there is read behind it, as
/// through the view in the heap). [`PromotedView::Zeros`] where the table's
/// list names a null view or nothing: no view, the title's null view, a
/// buffer view of no bytes or of memory with no host copy.
/// [`PromotedView::Unfit`] for a view of something else than an untyped
/// buffer beyond doubt (`crate::descriptor::host::untyped_range`: typed, raw
/// and strided, a texture's, constants), and for one that begins or ends off
/// 4 bytes, which the host makes no raw view of either.
///
/// The view holds the bytes a read through its table's list finds: its own,
/// zeros past them. Only a view the list names by its place in the heap view
/// of `host` ([`bytes_word`]) reads on past its end, to the end of the fed
/// heap; so does the root view then. (Bounded by the view's own bytes there,
/// culling passes that read past their views' ends drop vegetation; past the
/// end of any other view nothing is brought up to date for the list, and the
/// title is told zeros.)
fn promoted_place(
    list: &HostList,
    host: Option<&crate::descriptor::host::HostHeap>,
    kind: crate::descriptor::SlotKind,
    slot: u8,
    entry: u32,
) -> PromotedView {
    use crate::descriptor::SlotKind;
    use crate::descriptor::host::{buffer_copy, buffer_range, untyped_range};
    let record = match kind {
        SlotKind::Staged(record) => record,
        SlotKind::Constant(..) => return PromotedView::Unfit,
        SlotKind::Other => return PromotedView::Zeros,
    };
    let Some(view) = crate::descriptor::record_view(record) else {
        return PromotedView::Zeros;
    };
    if crate::descriptor::stage::of_nothing(&view) {
        return PromotedView::Zeros;
    }
    let copy = buffer_copy(&view);
    if copy.is_none() && buffer_range(&view).is_some() {
        return PromotedView::Zeros;
    }
    if untyped_range(&view).is_none() {
        crate::host::PROMOTED_SRVS[4].fetch_add(1, Ordering::Relaxed);
        once!(
            slot,
            entry,
            "table entry: a stage reads a buffer view as a root view where the table holds a view that is no raw or \
             structured buffer's, the pipeline reads it through the table's list"
        );
        return PromotedView::Unfit;
    }
    // (A view may begin past its buffer's end: no byte of it is in the copy.)
    let Some((shadow, address, len)) = copy.filter(|(shadow, address, _)| shadow.offset_in(*address).is_some()) else {
        return PromotedView::Zeros;
    };
    readable(list, ResourceType::Srv, &view, None);
    // SAFETY: a live buffer, which the list holds from the ask above on.
    let base = unsafe { shadow.buffer.GetGPUVirtualAddress() };
    let gpu = shadow.gpu(address);
    let Some((offset, room)) = gpu.checked_sub(base).and_then(|at| Some((at, shadow.host_shape().0.checked_sub(at)?))) else {
        return PromotedView::Zeros;
    };
    let by_place = shadow.fed()
        && crate::descriptor::stage::carried_bytes(&record)
            .is_some_and(|(at, len)| host.is_some_and(|host| host.heap_bytes(at, len).is_some()));
    // (The host's view of a part of a dword at the end is no raw one: `raw_window`.)
    if !by_place && !len.is_multiple_of(4) {
        return PromotedView::Unfit;
    }
    let len = promoted_len(by_place, len, shadow.left(address));
    PromotedPlace::of(gpu, offset, len, room).map_or(PromotedView::Unfit, PromotedView::At)
}

/// The bytes a view of `len` bytes holds for its reads, with `left` bytes of
/// title memory from its first to its host copy's end: those too where the
/// list names it by its place in the heap view (`by_place`), else its own.
fn promoted_len(by_place: bool, len: u64, left: u64) -> u64 {
    if by_place { left } else { len.min(left) }
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

/// The word of the table entry whose already-read record is `record`, made
/// readable as `kind`, if its record carries bytes of the fed heap
/// (`crate::descriptor::stage::carried_bytes`): their place in the heap view
/// (`larp_shader::emit::BYTES_IN_HEAP`), and the list's read of them noted,
/// as for a table's constants ([`table_constants`]): they are complete
/// before the list is closed, and its submission goes behind their copies.
/// No view is made and nothing is held; the word stands while the list does.
/// None for any other record, and for bytes the heap view does not show on
/// 16 bytes, or on 4 at an SRV entry (or with no heap view): that entry is a
/// view like any other.
fn bytes_word(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    record: &crate::descriptor::Record,
    kind: ResourceType,
) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(record)?;
    // Translated shaders read the place of a heap word's bytes at raw SRVs only.
    let named = if kind == ResourceType::Srv { host.heap_bytes(at, len)? } else { host.heap_view(at, len)? };
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(larp_shader::emit::BYTES_IN_HEAP | named)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]) and how long
/// the work done stands ([`Lasts`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    /// Resolves each entry once. A failed build stays invalid and a retry
    /// starts its pending-work accounting again from zero.
    #[inline]
    fn rebuild_entries(&mut self, mut resolve: impl FnMut(&mut Self, usize, u32) -> Option<u32>) -> Option<()> {
        debug_assert!(!self.made);
        let word_count = self.words.len();
        self.reset_owing();
        for i in 0..self.entries.len() {
            let entry = self.entries[i];
            let entry = resolve(self, i, entry)?;
            debug_assert_eq!(self.words.len(), word_count);
            self.set_entry(i, entry);
        }
        #[cfg(debug_assertions)]
        self.assert_owing_matches_rescan();
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_owing_matches_rescan(&self) {
        let mut owing = vec![0; self.words.len().div_ceil(64)];
        let mut owed = 0;
        let mut has_lasts = 0u8;
        for &entry in &self.entries {
            if entry & OWED != 0 {
                let slot = (entry & crate::tablefill::INDEX) as usize;
                let bit = 1u64 << (slot % 64);
                if owing[slot / 64] & bit != 0 {
                    has_lasts |= HAS_DUP_OWED;
                }
                owing[slot / 64] |= bit;
                owed += 1;
            } else {
                match Lasts::of(entry) {
                    Lasts::Counts => has_lasts |= HAS_COUNTS,
                    Lasts::Opening => has_lasts |= HAS_OPENING,
                    Lasts::Placed => has_lasts |= HAS_PLACED,
                    Lasts::List => {}
                }
            }
        }
        debug_assert_eq!(self.owed, owed);
        debug_assert_eq!(self.owing, owing);
        debug_assert_eq!(self.has_lasts, has_lasts);
    }

    fn set_slot_index(&mut self, k: usize, i: usize, from_before: bool) {
        if !from_before && self.at[k] != 0 {
            self.has_dups = true;
        }
        self.at[k] = i as u16 + 1;
    }

    fn apply_resolved(&mut self, k: u32, lasts: Lasts) {
        let i = usize::from(self.at[k as usize]) - 1;
        let e = self.entries[i];
        self.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
        self.owed -= 1;
        self.owing[k as usize / 64] &= !(1 << (k % 64));
        self.note_resolved_lasts(lasts);
    }

    fn note_resolved_lasts(&mut self, lasts: Lasts) {
        match lasts {
            Lasts::Counts => self.has_lasts |= HAS_COUNTS,
            Lasts::Opening => self.has_lasts |= HAS_OPENING,
            Lasts::Placed => self.has_lasts |= HAS_PLACED,
            Lasts::List => {}
        }
    }

    #[inline]
    fn counts_stale(&self, emptied: bool, opened: bool) -> bool {
        self.has_dups
            || (self.has_lasts & HAS_DUP_OWED != 0)
            || (emptied && self.has_lasts & HAS_COUNTS != 0)
            || (opened && self.has_lasts & HAS_OPENING != 0)
    }

    fn invalidate_counts(&mut self, emptied: bool, opened: bool, placed: bool, fast: bool) -> bool {
        let expired = placed && self.has_lasts & HAS_PLACED != 0;
        if !expired && (fast || !emptied && !opened) && !self.counts_stale(emptied, opened) {
            return false;
        }
        for e in &mut self.entries {
            *e = Lasts::carry(*e, emptied, opened, placed);
        }
        self.owe();
        true
    }

    #[inline]
    fn reads_owed(&self, bits: &[u64], picks: &[u32]) -> bool {
        (0..self.owing.len().min(bits.len())).any(|at| self.owing[at] & bits[at] != 0)
            || picks.iter().any(|&k| self.owes(k))
    }

    fn reset_owing(&mut self) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
        self.has_lasts = 0;
    }

    fn note_owed(&mut self, e: u32) {
        if e & OWED != 0 {
            let k = (e & crate::tablefill::INDEX) as usize;
            let bit = 1u64 << (k % 64);
            if self.owing[k / 64] & bit != 0 {
                self.has_lasts |= HAS_DUP_OWED;
            }
            self.owing[k / 64] |= bit;
            self.owed += 1;
        } else {
            self.note_resolved_lasts(Lasts::of(e));
        }
    }

    /// Record a rebuilt entry and its pending work in the same pass.
    fn set_entry(&mut self, i: usize, e: u32) {
        self.entries[i] = e;
        self.note_owed(e);
    }

    /// Recompute pending work after invalidating a standing list.
    fn owe(&mut self) {
        self.reset_owing();
        for i in 0..self.entries.len() {
            self.note_owed(self.entries[i]);
        }
    }

    /// Whether the entry at slot `k` of the table is owed.
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// The size of a target's host texture; 0 by 0 without one.
fn host_size(host: Option<&ID3D12Resource>) -> [u32; 2] {
    // SAFETY: a live host texture.
    host.map(|t| unsafe { t.GetDesc() }).map_or([0; 2], |d| [u32::try_from(d.Width).unwrap_or(0), d.Height])
}

/// Whether a draw not counted by an occlusion query (`queried`) has a depth
/// target and colour targets of these sizes, at least one, all as large as the
/// title's view.
fn fills_view(
    view: [u32; 2],
    queried: bool,
    depth: Option<[u32; 2]>,
    targets: impl Iterator<Item = [u32; 2]>,
) -> bool {
    let mut targets = targets.peekable();
    !queried
        && depth == Some(view)
        && targets.peek().is_some()
        && targets.all(|size| size == view)
}

/// One target of a bind that may be the title's G-buffer pass: its title
/// texture, the host texture that stands for it now, and the format it is
/// drawn through.
fn gbuffer_target(
    title: This,
    host: Option<&ID3D12Resource>,
    view: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
) -> crate::rr::gbuffer::Target {
    let size = host_size(host);
    let copy = host.and_then(|_| crate::resource::host_copy(title));
    crate::rr::gbuffer::Target {
        title: title as usize,
        host: host.map_or(0, |t| t.as_raw() as usize),
        host_id: copy.as_ref().map_or(0, |host| host.id()),
        pooled: copy.as_ref().is_some_and(|host| host.pooled()),
        format: first_level_format(view),
        size,
    }
}

/// The format of a view of a 2D texture's first subresource, alone; 0, which
/// is no format of the pass, for a view of any other or of more than it, of a
/// texture of another dimension, and where there is no description.
fn first_level_format(view: Option<&D3D12_RENDER_TARGET_VIEW_DESC>) -> u32 {
    view.filter(|d| match d.ViewDimension {
        D3D12_RTV_DIMENSION_TEXTURE2D => {
            // SAFETY: the member the dimension names.
            let v = unsafe { d.Anonymous.Texture2D };
            (v.MipSlice, v.PlaneSlice) == (0, 0)
        }
        D3D12_RTV_DIMENSION_TEXTURE2DARRAY => {
            // SAFETY: the member the dimension names.
            let v = unsafe { d.Anonymous.Texture2DArray };
            (v.MipSlice, v.FirstArraySlice, v.ArraySize, v.PlaneSlice) == (0, 0, 1, 0)
        }
        _ => false,
    })
    .map_or(0, |d| d.Format.0 as u32)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

fn dedup_readable() -> bool {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| larp_core::switch::asked("LARP_DEDUP_READABLE").unwrap_or(true));
    *ENABLED
}

#[test]
fn staged_srv_switch_and_uav_bypass() {
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let calls = std::cell::Cell::new(0);
    let bind = |kind| {
        record_srv(&list, kind,
            || Some(SrvUse::Owned { id: 21, address: 0x2000, len: 128, writes: false }),
            || {
                calls.set(calls.get() + 1);
                Some(Steady::Held { writes: false })
            },
        )
    };
    bind(ResourceType::Srv);
    bind(ResourceType::Srv);
    bind(ResourceType::Uav);
    bind(ResourceType::Uav);
    assert_eq!(calls.get(), if dedup_readable() { 3 } else { 4 });
}

#[test]
fn staged_srv_completion_requires_matching_copy_range_and_recording() {
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let calls = std::cell::Cell::new(0);
    let bind = |usage: SrvUse, expected| {
        let result = usage.record(&list, || {
            calls.set(calls.get() + 1);
            Some(match usage {
                SrvUse::Owned { writes, .. } => Steady::Held { writes },
                SrvUse::Texture { .. } => Steady::Texture,
            })
        });
        assert!(result.is_some());
        assert_eq!(calls.get(), expected);
    };
    let owned = |id, len| SrvUse::Owned { id, address: 0x1000, len, writes: false };
    let texture = SrvUse::Texture { id: 8, resource: 99, state: 64 };
    bind(owned(7, 64), 1);
    bind(owned(7, 64), 1);
    bind(owned(7, 32), 2);
    bind(owned(135, 32), 3);
    bind(texture, 4);
    bind(texture, 4);
    list.noted_barrier();
    bind(texture, 5);
    bind(owned(135, 32), 6);
    list.defer(|| {});
    bind(texture, 7);
    list.release();
    bind(texture, 8);
    bind(owned(135, 32), 9);
}

#[test]
fn staged_srv_rejects_alias_cast_depth_and_incomplete_reads() {
    let mut side = crate::descriptor::host::TextureSide::default();
    assert!(plain_texture(&side, 0));
    assert!(!plain_texture(&side, 2));
    side.cast = true;
    assert!(!plain_texture(&side, 0));
    side.cast = false;
    side.alias = Some(42);
    assert!(!plain_texture(&side, 0));
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let usage = SrvUse::Texture { id: 9, resource: 77, state: 64 };
    assert!(usage.record(&list, || None).is_none());
    assert!(usage.record(&list, || Some(Steady::Texture)).is_some());
    assert!(usage.record(&list, || None).is_some());
}

#[test]
fn placed_expiration_preserves_texture_reads_and_carry_matches_standing() {
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let mut seen = Seen::default();
    seen.begin(&list, 1);
    seen.made_ready(&list, 0, Steady::Texture);
    seen.made_ready(&list, 1, Steady::Placed);
    let before = seen.textures_emptied;
    list.defer(|| {});
    assert!(seen.ready(&list, 1, ResourceType::Srv, true).is_none());
    assert!(seen.ready(&list, 0, ResourceType::Srv, true).is_some());
    assert_eq!(seen.textures_emptied, before);
    for fast in [false, true] {
        let entries = [Lasts::Counts, Lasts::Placed, Lasts::Opening, Lasts::List]
            .map(|lasts| (lasts as u32) << LASTS_SHIFT);
        let mut built = Built {
            words: vec![0; 4],
            entries: vec![entries[0], entries[1] | 1, entries[2] | 2, entries[3] | 3],
            ..Default::default()
        };
        built.owe();
        built.invalidate_counts(false, false, true, fast);
        assert_eq!(built.owing, [0b0010]);
        built.invalidate_counts(false, true, false, fast);
        assert_eq!(built.owing, [0b0110]);
        built.invalidate_counts(true, false, false, fast);
        assert_eq!(built.owing, [0b0111]);
    }
}

#[test]
fn staged_placed_reads_are_srv_only_and_expire_with_recording_changes() {
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let mut seen = Seen::default();
    seen.begin(&list, 1);
    let bind = |seen: &mut Seen| seen.ready(&list, 7, ResourceType::Srv, true).is_some();
    seen.made_ready(&list, 7, Steady::Placed);
    assert!(bind(&mut seen));
    assert!(seen.ready(&list, 7, ResourceType::Uav, true).is_none());
    assert!(seen.ready(&list, 8, ResourceType::Srv, true).is_none());
    list.noted_barrier();
    assert!(!bind(&mut seen));
    seen.made_ready(&list, 7, Steady::Placed);
    list.defer(|| {});
    assert!(!bind(&mut seen));
    seen.made_ready(&list, 7, Steady::Placed);
    seen.begin(&list, 2);
    assert!(!bind(&mut seen));
    seen.made_ready(&list, 7, Steady::Placed);
    list.release();
    seen.begin(&list, 2);
    assert!(!bind(&mut seen));
}

#[cfg(test)]
fn direct_fixture() -> (crate::descriptor::Record, View) {
    let record = crate::descriptor::Record { i: 17, generation: 1, carried: [0; 5] };
    let mut resource = [0; 14];
    resource[0] = 1;
    (record, View::Placed(false, resource, [0; 16]))
}

#[test]
fn direct_read_expires_on_stage_change() {
    crate::host::alone_in_process::alone(module_path!(), "direct_read_expires_on_stage_change",
        &[("LARP_DEDUP_READABLE", "1")], || {
            let (list, _log) = crate::host::pix_test_support::mock_host_list();
            let (record, view) = direct_fixture();
            let key = list.read_key();
            let mut calls = 0;
            let mut bind = |expected| {
                let result = direct_read(&list, record, &view, || {
                    calls += 1;
                    Some(Steady::Held { writes: false })
                });
                assert!(matches!(result, Some(Steady::Held { writes: false })));
                assert_eq!(calls, expected);
            };
            bind(1);
            bind(1);
            crate::descriptor::stage::changed(0x1000, 0x1040);
            assert_eq!(list.read_key(), key);
            bind(2);
            bind(2);
        });
}

#[test]
fn staged_texture_expires_on_use_change_alone() {
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
    let usage = SrvUse::Texture { id: 9, resource: 77, state: 0x40 };
    let mut calls = 0;
    let mut bind = |expected| {
        let result = usage.record(&list, || {
            calls += 1;
            Some(Steady::Texture)
        });
        assert!(matches!(result, Some(Steady::Texture)));
        assert_eq!(calls, expected);
    };
    bind(1);
    bind(1);
    let read = list.read_key();
    let uses = list.uses_key();
    assert!(list.uses(std::ptr::null(), &texture, 0x40));
    assert_ne!(list.uses_key(), uses);
    assert_eq!(list.read_key(), read);
    bind(2);
    bind(2);
}

/// Run separately with LARP_DEDUP_READABLE=0 and 1:
/// cargo test -j 2 --locked -p larp-gpu --lib readable_lookup_bench -- --ignored --nocapture
#[test]
#[ignore]
fn readable_lookup_bench() {
    use std::hint::black_box;
    const N: usize = 100_000;
    const BASE: u64 = 0x10000;
    let (list, _log) = crate::host::pix_test_support::mock_host_list();
    let (record, view) = direct_fixture();
    let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
    let usage = SrvUse::Texture { id: 9, resource: 77, state: 0x40 };
    let copy = crate::shadow::readback_source(BASE);
    let mut memo = Memo {
        seq: crate::descriptor::stage::finds(),
        frame: crate::frame::current(),
        filled: 1,
        ..Default::default()
    };
    let i = Memo::index(BASE, 16);
    memo.slots[i / (MEMO_SLOTS / 2)][i % (MEMO_SLOTS / 2)] = Some((BASE, 16, copy.clone()));
    let mut run = || {
        let mut callbacks = 0;
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(direct_read(&list, black_box(record), &view, || {
                callbacks += 1;
                list.hold_copy(&copy);
                Some(Steady::Held { writes: false })
            }));
            black_box(record_srv(&list, ResourceType::Srv, || Some(black_box(usage)), || {
                callbacks += 1;
                list.uses(std::ptr::null(), &texture, 0x40);
                Some(Steady::Texture)
            }));
            black_box(memo.find(black_box(BASE), 16, Asker::RootSrv).expect("primed memo"));
        }
        (start.elapsed().as_micros(), callbacks)
    };
    let enabled = dedup_readable();
    assert_eq!(run().1, if enabled { 2 } else { 2 * N });
    let mut samples = [0; 9];
    for sample in &mut samples {
        let (us, callbacks) = run();
        assert_eq!(callbacks, if enabled { 0 } else { 2 * N });
        *sample = us;
    }
    samples.sort_unstable();
    println!("LARP_DEDUP_READABLE={} samples={} iterations/sample={N} lookups/sample={} min/median/max_us={}/{}/{}",
        u8::from(enabled), samples.len(), 3 * N, samples[0], samples[samples.len() / 2], samples[samples.len() - 1]);
}

#[test]
fn direct_reads_follow_list_writes_barriers_and_record_generation() {
    crate::host::alone_in_process::alone(module_path!(), "direct_reads_follow_list_writes_barriers_and_record_generation",
        &[("LARP_DEDUP_READABLE", "1"), ("LARP_OPT_DRAW_BIND", "0")], || {
            let (list, _log) = crate::host::pix_test_support::mock_host_list();
            let calls = std::cell::Cell::new(0);
            let mut resource = [0; 14];
            resource[0] = 1;
            let view = View::Placed(false, resource, [0; 16]);
            let bind = |generation, expected| {
                let record = crate::descriptor::Record { i: 17, generation, carried: [0; 5] };
                let result = direct_read(&list, record, &view, || {
                    calls.set(calls.get() + 1);
                    Some(Steady::Held { writes: false })
                });
                assert!(matches!(result, Some(Steady::Held { writes: false })));
                assert_eq!(calls.get(), expected);
            };
            bind(1, 1);
            bind(1, 1);
            list.defer(|| {});
            bind(1, 2);
            list.noted_barrier();
            bind(1, 3);
            bind(2, 4);
            bind(2, 4);
            list.release();
            bind(2, 5);
        });
}

// Direct table entries have no numbered staged slot for Seen. Keep only
// completed owned reads. The list holds the copy until reset. Registry
// changes can replace it even when the descriptor words stay identical.
struct DirectRead {
    key: (u64, u64, u64, u64),
    record: crate::descriptor::Record,
    seq: u64,
    view: View,
    writes: bool,
}

fn direct_read(
    list: &HostList,
    record: crate::descriptor::Record,
    view: &View,
    read: impl FnOnce() -> Option<Steady>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    thread_local! {
        static READS: std::cell::RefCell<[Option<DirectRead>; 32]> =
            const { std::cell::RefCell::new([const { None }; 32]) };
    }
    if !dedup_readable() || !matches!(view, View::Placed(false, [1, ..], _) | View::Shader(_, Some([_, 1, ..]))) {
        return read();
    }
    let key = list.read_key();
    let seq = crate::descriptor::stage::seq();
    let at = record.i as usize & 31;
    if let Some(writes) = READS.with_borrow(|entries| {
        entries[at].as_ref().filter(|e| {
            e.key == key && e.seq == seq && e.record == record && e.view == *view
        }).map(|e| e.writes)
    }) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::DIRECT_HITS, 1);
        return Some(Steady::Held { writes });
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::DIRECT_MISSES, 1);
    let result = read();
    if let Some(Steady::Held { writes }) = result {
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::DIRECT_STORED, 1);
        READS.with_borrow_mut(|entries| {
            entries[at] = Some(DirectRead { key, record, seq, view: view.clone(), writes });
        });
    }
    result
}

// Different staged slots can refer to the same copy. Key the completed
// use by its stable identity, never by a recycled descriptor or COM address.
// The list holds the copy. A collision or a thread change costs a miss.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SrvUse {
    Owned { id: u64, address: u64, len: u64, writes: bool },
    Texture { id: u64, resource: usize, state: u32 },
}

impl SrvUse {
    fn staged(list: &HostList, taken: &crate::descriptor::stage::Taken) -> Option<Self> {
        if let Some(((shadow, address, len), ..)) = taken.answer() {
            if !shadow.only_held() || shadow.uploaded() || shadow.window() {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            if shadow.fed() && crate::heapfeed::check_on() {
                return None;
            }
            return Some(Self::Owned { id: shadow.id(), address, len, writes: shadow.writes_stay() });
        }
        let View::Shader(resource, _) = taken.view() else { return None };
        let kept = taken.texture()?;
        let side = &kept.side;
        let copy = side.copy.as_ref()?;
        if kept.placed.is_some() || !plain_texture(side, copy.flags()) {
            return None;
        }
        // HostList::uses pins this Arc in Named until reset changes the
        // recording id in read_key. Rotate past alignment bits for indexing.
        let id = (std::sync::Arc::as_ptr(copy) as u64).rotate_right(4);
        Some(Self::Texture { id, resource: *resource, state: list.shader_read_state() })
    }

    fn record(self, list: &HostList, read: impl FnOnce() -> Option<Steady>) -> Option<Steady> {
        const SLOTS: usize = 128;
        #[derive(Clone, Copy, PartialEq, Eq)]
        struct Completed {
            usage: SrvUse,
            key: (u64, u64, u64, u64),
            changes: u64,
        }
        thread_local! {
            static COMPLETED: std::cell::RefCell<[Option<Completed>; SLOTS]> =
                const { std::cell::RefCell::new([None; SLOTS]) };
        }
        let (index, steady) = match self {
            Self::Owned { id, address, writes, .. } => (id ^ (address >> 4), Steady::Held { writes }),
            Self::Texture { id, .. } => (id, Steady::Texture),
        };
        let at = index as usize % SLOTS;
        let completed = || Completed {
            usage: self,
            key: list.read_key(),
            changes: match self {
                Self::Texture { .. } => list.uses_key().1,
                Self::Owned { .. } => 0,
            },
        };
        let entry = completed();
        let hit = COMPLETED.with_borrow(|cache| cache[at] == Some(entry));
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            let base = match self {
                Self::Owned { .. } => drawstat::OWNED_SRV,
                Self::Texture { .. } => drawstat::TEXTURE_SRV,
            };
            drawstat::add(base + usize::from(!hit), 1);
        }
        if hit {
            return Some(steady);
        }
        let result = read();
        // The texture's first use can itself change the last-use serial.
        let complete = match (steady, result) {
            (Steady::Held { writes }, Some(Steady::Held { writes: actual })) => writes == actual,
            (Steady::Texture, Some(Steady::Texture)) => true,
            _ => false,
        };
        if complete {
            let done = completed();
            COMPLETED.with_borrow_mut(|cache| cache[at] = Some(done));
        }
        result
    }
}

fn plain_texture(side: &crate::descriptor::host::TextureSide, flags: u32) -> bool {
    const DEPTH_STENCIL: u32 = 0x2;
    !side.cast && side.alias.is_none() && side.twin.is_none() && flags & DEPTH_STENCIL == 0
}

fn staged_read(list: &HostList, kind: ResourceType, taken: &crate::descriptor::stage::Taken) -> Option<Steady> {
    let read = || readable(list, kind, taken.view(), Some(taken));
    record_srv(list, kind, || SrvUse::staged(list, taken), read)
}

fn record_srv(
    list: &HostList,
    kind: ResourceType,
    resolve: impl FnOnce() -> Option<SrvUse>,
    read: impl FnOnce() -> Option<Steady>,
) -> Option<Steady> {
    if kind == ResourceType::Srv && dedup_readable() && let Some(usage) = resolve() {
        return usage.record(list, read);
    }
    read()
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::readable_bucket(found, true), 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // UAV work stays owed even for a read-only stage.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if shader_stores() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    list.uses(this, copy, list.shader_read_state());
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                if placed.is_none() && plain_texture(side, copy.flags()) {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        // A placed SRV still represented by its original description has
        // no host texture to transition. A new object at that address
        // invalidates its staged slot (TextureUse). Never apply this to
        // a cast, alias, UAV or a placement resolved without a staged hold.
        (View::Placed(false, resource, _), ResourceType::Srv)
            if resource[0] != 1 && kept.is_some() && dedup_readable() =>
        {
            steady = Some(Steady::Placed);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::PLACED_READY, 1);
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::readable_bucket(found, false), 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size)) if *size >= 16 => {
            describe_constant(*address, *size)
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

#[cfg(any(feature = "diagnostics", test))]
fn describe_constant(address: u64, size: u32) -> String {
    let label = format!("Constant({address:#x}, {size})");
    match crate::host::constant_preview(address as usize) {
        Some(values) => format!("{label} {values:?}"),
        None => label,
    }
}

#[cfg(test)]
mod constant_note_tests {
    use super::*;

    #[test]
    fn a_command_note_only_previews_constants_wholly_outside_taken_buffers() {
        let values = [1.0_f32, 2.0, 3.0, 4.0, 5.0];
        let address = values.as_ptr() as u64;
        let note = || describe_constant(address, 16);
        let label = format!("Constant({address:#x}, 16)");
        let preview = format!("{label} [1.0, 2.0, 3.0, 4.0]");
        // The adjacent four bytes belong to the GPU. The preview ends before them.
        assert!(crate::regions::take(address as usize + 16, 4));
        let adjacent = note();
        assert_eq!(crate::regions::untake(address as usize + 16), Some(address as usize + 20));
        assert_eq!(adjacent, preview);

        // Only the last float overlaps. Its CPU bytes are still readable.
        assert!(crate::regions::take(address as usize + 12, 4));
        let overlapping = note();
        assert_eq!(crate::regions::untake(address as usize + 12), Some(address as usize + 16));
        assert_eq!(overlapping, label);
        assert_eq!(note(), preview);
        assert_eq!(describe_constant(0, 16), "Constant(0x0, 16)");
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList1) on a device that supports depth bounds.
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }
}

fn emit_topology(list: &HostList, topology: u32) {
    let host = match topology {
        RECTANGLES => 4,
        TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
            once!(topology, "topology: a console topology is drawn as a triangle list");
            4
        }
        t => t,
    };
    // SAFETY: an open list.
    unsafe {
        list.list
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    };
}

fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

#[cfg(test)]
mod fixed_state_tests {
    use super::*;

    #[test]
    fn f32_array_eq_is_bitwise_exact() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
    }

    #[test]
    fn viewports_eq_checks_length_and_all_fields() {
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        assert!(viewports_eq(&[vp], &[vp]));
        assert!(!viewports_eq(&[vp], &[vp, vp]));
        let mut neg_zero = vp;
        neg_zero.TopLeftX = -0.0;
        assert!(!viewports_eq(&[vp], &[neg_zero]));
        let mut diff_depth = vp;
        diff_depth.MaxDepth = 0.5;
        assert!(!viewports_eq(&[vp], &[diff_depth]));
    }

    #[test]
    fn empty_viewport_and_scissor_updates_are_never_suppressed() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        // Empty cache + empty update must always emit (not suppressed).
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));

        // Non-empty update emits once, then deduplicates.
        assert!(state.cache_viewports(&[vp]));
        assert!(!state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(!state.cache_scissors(&[rect]));

        // Bitwise difference (-0.0 vs +0.0) must emit.
        let mut neg_vp = vp;
        neg_vp.TopLeftX = -0.0;
        assert!(state.cache_viewports(&[neg_vp]));
        assert!(!state.cache_viewports(&[neg_vp]));

        // Explicit empty update after non-empty must emit, clear cache, and let next non-empty emit.
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[vp]));

        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[rect]));
    }

    #[test]
    fn replay_keeps_explicit_empty_raster_state_until_list_reset() {
        let mut state = State::default();
        assert!(state.viewports_to_replay().is_none());
        assert!(state.scissors_to_replay().is_none());

        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(matches!(state.viewports_to_replay(), Some([])));
        assert!(matches!(state.scissors_to_replay(), Some([])));

        state.cache_viewports(&[D3D12_VIEWPORT::default()]);
        state.cache_scissors(&[RECT::default()]);
        assert_eq!(state.viewports_to_replay().unwrap().len(), 1);
        assert_eq!(state.scissors_to_replay().unwrap().len(), 1);

        state.cache_viewports(&[]);
        state.cache_scissors(&[]);
        assert!(matches!(state.viewports_to_replay(), Some([])));
        assert!(matches!(state.scissors_to_replay(), Some([])));

        state.clear();
        assert!(state.viewports_to_replay().is_none());
        assert!(state.scissors_to_replay().is_none());
    }

    #[test]
    fn pipeline_switch_and_clear_preserve_and_reset_cached_fixed_state() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let blend = [1.0, 0.5, 0.25, 1.0];

        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        // Pipeline switch keeps fixed-function cache intact for subsequent deduplication.
        state.set_pipeline(0xDEAD_BEEF as crate::object::This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[vp]));
        assert!(!state.cache_scissors(&[rect]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7F));
        assert!(!state.cache_depth_bounds(0.1, 0.9));

        // State::clear() (on list reset) invalidates every fixed-function cache entry.
        state.clear();
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_fixed_state_cache_and_qi() {
        use std::hint::black_box;
        use std::time::Instant;

        const CALLS: usize = 12_000;
        let mut state = State::default();
        let vp_a = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vp_b = D3D12_VIEWPORT { Width: 1280.0, Height: 720.0, ..vp_a };
        let rect_a = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let rect_b = RECT { left: 0, top: 0, right: 1280, bottom: 720 };

        let t0 = Instant::now();
        let mut emitted = 0usize;
        for i in 0..CALLS {
            // ~22% unique changes (every ~9th call), ~78% duplicates matching observed frame traffic.
            let changed = i % 9 == 0;
            let vp = if changed && (i / 9) % 2 == 1 { vp_b } else { vp_a };
            let rect = if changed && (i / 9) % 2 == 1 { rect_b } else { rect_a };
            emitted += usize::from(state.cache_topology(if changed && (i / 9) % 2 == 1 { 3 } else { 4 }));
            emitted += usize::from(state.cache_viewports(black_box(&[vp])));
            emitted += usize::from(state.cache_scissors(black_box(&[rect])));
            emitted += usize::from(state.cache_stencil_ref(if changed && (i / 9) % 2 == 1 { 1 } else { 0 }));
            emitted += usize::from(state.cache_depth_bounds(0.0, if changed && (i / 9) % 2 == 1 { 0.5 } else { 1.0 }));
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "fixed_state_cache ({} setter checks across 5 states = {} total): {us:.1} us ({:.2} ns/check), emitted={emitted}",
            CALLS,
            CALLS * 5,
            (us * 1000.0) / (CALLS * 5) as f64
        );
    }
}

fn advance_hud_radar_group(
    current: u8,
    stencil_quad: bool,
    stencil_radar: bool,
    minimap: bool,
    stat_badge: bool,
) -> (u8, bool) {
    if stencil_quad {
        let next = u8::from(stencil_radar);
        return (next, next != 0);
    }
    if minimap {
        return (2, true);
    }
    // Exit the radar group on the top-left health badge (`d166c341988178de`
    // circular background) so both the badge and its trailing heart sprite sit
    // in the centered 16:9 HUD zone alongside the health bar.
    if stat_badge {
        return (0, false);
    }
    (current, current != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GBUFFER: [u32; 2] = [1600, 904];

    #[test]
    fn direct_dispatches_are_cut_to_the_group_limit() {
        const MAX: u32 = 65_535;
        // Within the limit nothing changes, with or without a group base.
        for base in [false, true] {
            assert_eq!(clamp_direct_dispatch([MAX, MAX, MAX], base), ([MAX, MAX, MAX], false));
            assert_eq!(clamp_direct_dispatch([1, 1, 1], base), ([1, 1, 1], false));
        }
        // Without a group base every dimension is cut.
        assert_eq!(clamp_direct_dispatch([MAX + 1, 1, 1], false), ([MAX, 1, 1], true));
        assert_eq!(clamp_direct_dispatch([u32::MAX, MAX + 1, 2], false), ([MAX, MAX, 2], true));
        assert_eq!(clamp_direct_dispatch([1, 1, MAX + 1], false), ([1, 1, MAX], true));
        // With one, x is left for the caller to run in parts; y and z are cut.
        assert_eq!(clamp_direct_dispatch([131_072, 1, 1], true), ([131_072, 1, 1], false));
        assert_eq!(clamp_direct_dispatch([131_072, MAX + 1, 2], true), ([131_072, MAX, 2], true));
        assert_eq!(crate::indirect::PART, MAX, "the limit is D3D12's");
    }

    /// A list of the title's graphics queue, and its state behind the title's
    /// bind of a G-buffer pass.
    fn gbuffer_pass_bound() -> (HostList, State) {
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        list.rr.records_for(0);
        let mut state = State::default();
        state.pending_gbuffer = Some(crate::rr::gbuffer::candidate_for_test(GBUFFER));
        (list, state)
    }

    /// Whether `list` drew a G-buffer pass.
    fn gbuffer_at(list: &HostList) -> bool {
        list.rr.own_gbuffer(GBUFFER).is_some()
    }

    #[test]
    fn a_gbuffer_pass_is_kept_at_its_first_draw_not_at_its_bind() {
        let (list, mut state) = gbuffer_pass_bound();
        assert!(!gbuffer_at(&list), "bound, nothing drawn");
        state.gbuffer_drawn(&list, true);
        let pass = list.rr.own_gbuffer(GBUFFER).expect("drawn to");
        assert_eq!(pass.recording_id, list.id());
        assert!(state.pending_gbuffer.is_none(), "the draws after the first have nothing to keep");
        list.rr.take_gbuffer();
        state.gbuffer_drawn(&list, true);
        assert!(!gbuffer_at(&list), "a later draw kept it again");
    }

    #[test]
    fn a_draw_that_may_draw_nothing_keeps_no_gbuffer_pass() {
        let (list, mut state) = gbuffer_pass_bound();
        state.gbuffer_drawn(&list, false);
        assert!(!gbuffer_at(&list));
        assert!(state.pending_gbuffer.is_some(), "the bind waits for one that does");
        state.gbuffer_drawn(&list, true);
        assert!(gbuffer_at(&list));
    }

    #[test]
    fn another_bind_of_the_titles_or_a_reset_drops_a_pass_nothing_was_drawn_to() {
        let (list, mut state) = gbuffer_pass_bound();
        state.gbuffer_bound(&list, None);
        state.gbuffer_drawn(&list, true);
        assert!(!gbuffer_at(&list), "the draw went into another bind's targets");
        let (list, mut state) = gbuffer_pass_bound();
        state.clear();
        state.gbuffer_drawn(&list, true);
        assert!(!gbuffer_at(&list), "the draw is in another recording");
    }

    #[test]
    fn a_bind_repeats_the_last_one_only_with_nothing_between() {
        use crate::descriptor::RtvRecord;
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        // Two slots with the same typed null view, and one with another.
        let slots = [RtvRecord::null_for_test(28), RtvRecord::null_for_test(28), RtvRecord::null_for_test(10)];
        let at = |i: usize| std::ptr::from_ref(&slots[i]) as u64;
        let bound = || {
            let mut state = State::default();
            state.targets_set = true;
            state.target_views.push(slots[0]);
            state.targets_bound.push(bound_targets::Seen::Null);
            state.targets_bound.set_on(list.id(), 1);
            state
        };
        let mut state = bound();
        assert!(state.targets_repeat(&list, &[at(0)], 0));
        assert!(state.targets_repeat(&list, &[at(1)], 0), "the same view at another handle");
        assert!(!state.targets_repeat(&list, &[at(2)], 0), "another view");
        assert!(!state.targets_repeat(&list, &[at(0), at(0)], 0), "one more target");
        assert!(!state.targets_repeat(&list, &[], 0), "none");
        assert!(!state.targets_repeat(&list, &[at(0)], at(0)), "a depth handle that names no depth view");
        // A repeated bind is still a bind: the pass bound before it is over.
        state.pending_gbuffer = Some(crate::rr::gbuffer::candidate_for_test(GBUFFER));
        state.targets_kept(&list, &[at(1)], 0);
        assert!(state.pending_gbuffer.is_none());
        assert_eq!(state.target_handles, [at(1)]);
        state.clear();
        assert!(!state.targets_repeat(&list, &[at(0)], 0), "the list was reset");
        // The layer set targets again and could not note them (no host here).
        let mut state = bound();
        state.after_foreign(&list);
        assert!(!state.targets_repeat(&list, &[at(0)], 0));
        // A pass of the layer's left its own targets on the list.
        let state = bound();
        list.leave_pass_state_for_test();
        assert!(!state.targets_repeat(&list, &[at(0)], 0));
        assert!(list.pass_state_left(), "asking leaves the word for the next draw");
        assert!(state.targets_repeat(&list, &[at(0)], 0));
    }

    #[test]
    fn targets_set_again_behind_the_layers_work_leave_the_titles_bind_as_it_is() {
        let (list, mut state) = gbuffer_pass_bound();
        state.targets_set = true;
        state.after_foreign(&list);
        assert!(!gbuffer_at(&list), "set again is not drawn to");
        assert!(state.pending_gbuffer.is_some(), "the title's bind still waits for its draw");
        state.gbuffer_drawn(&list, true);
        assert!(gbuffer_at(&list));
    }

    #[test]
    fn first_level_format_is_a_2d_views_of_the_first_subresource_alone() {
        let view = |dimension, member| D3D12_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT(29),
            ViewDimension: dimension,
            Anonymous: member,
        };
        let flat = |mip, plane| {
            let member = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: plane };
            view(D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture2D: member })
        };
        let array = |mip, first, count, plane| {
            let member =
                D3D12_TEX2D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: first, ArraySize: count, PlaneSlice: plane };
            view(D3D12_RTV_DIMENSION_TEXTURE2DARRAY, D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture2DArray: member })
        };
        for (what, view, format) in [
            ("the first level", flat(0, 0), 29),
            ("the second level", flat(1, 0), 0),
            ("the second plane", flat(0, 1), 0),
            ("the first slice, alone", array(0, 0, 1, 0), 29),
            ("its second level", array(1, 0, 1, 0), 0),
            ("the second slice", array(0, 1, 1, 0), 0),
            ("two slices", array(0, 0, 2, 0), 0),
            ("every slice from the first on", array(0, 0, u32::MAX, 0), 0),
            ("no slice", array(0, 0, 0, 0), 0),
            ("the slice's second plane", array(0, 0, 1, 1), 0),
            (
                "a volume's first level",
                view(
                    D3D12_RTV_DIMENSION_TEXTURE3D,
                    D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture3D: D3D12_TEX3D_RTV { MipSlice: 0, FirstWSlice: 0, WSize: 1 },
                    },
                ),
                0,
            ),
            ("a multisampled texture", view(D3D12_RTV_DIMENSION_TEXTURE2DMS, Default::default()), 0),
            ("no dimension", view(D3D12_RTV_DIMENSION_UNKNOWN, Default::default()), 0),
        ] {
            assert_eq!(first_level_format(Some(&view)), format, "{what}");
        }
        assert_eq!(first_level_format(None), 0);
        let none = gbuffer_target(std::ptr::without_provenance(0x100), None, Some(&flat(0, 0)));
        assert_eq!((none.title, none.host, none.size), (0x100, 0, [0; 2]));
    }

    #[test]
    fn a_draw_goes_into_the_view_only_with_every_target_of_its_size() {
        let view = [2228, 1254];
        let of = |depth, targets: &[[u32; 2]]| fills_view(view, false, depth, targets.iter().copied());
        assert!(of(Some(view), &[view]));
        assert!(of(Some(view), &[view; 6]));
        assert!(!of(Some(view), &[]), "no colour target");
        assert!(!of(None, &[view]), "no depth target");
        // A mirror or probe face, an atlas, a target without a host texture, one of the lower levels.
        for other in [[1114, 627], [256, 256], [4096, 4096], [2228, 1255], [2227, 1254], [0, 0]] {
            assert!(!of(Some(other), &[other; 6]), "{other:?}");
            assert!(!of(Some(view), &[view, other]), "{other:?} beside the view's");
            assert!(!of(Some(other), &[view]), "a depth target of {other:?}");
        }
        assert!(!fills_view(view, true, Some(view), [view].into_iter()), "an occlusion query counts it");
        assert_eq!(host_size(None), [0; 2]);
    }

    #[test]
    fn hud_radar_group_excludes_trailing_stat_bar_heart_icon() {
        let mut group = 0u8;
        let mut step = |stencil_quad, stencil_radar, minimap, stat_badge| {
            let (next, in_radar) =
                advance_hud_radar_group(group, stencil_quad, stencil_radar, minimap, stat_badge);
            group = next;
            in_radar
        };
        // Radar stencil quad + fill + blips + minimap + radar clock text (`stat_badge = false`)
        assert!(step(true, true, false, false));
        assert!(step(false, false, false, false));
        assert!(step(false, false, false, false));
        assert!(step(false, false, true, false));
        assert!(step(false, false, false, false));
        // Top-left health circular badge (`stat_badge = true`) resets `group` to 0
        assert!(!step(false, false, false, true));
        // Health heart sprite + health bar stencil quad stay outside radar group
        assert!(!step(false, false, false, false));
        assert!(!step(true, false, false, false));
        assert_eq!(group, 0);
    }

    #[test]
    fn changing_single_heap_clears_indices_and_reuses_capacity() {
        let mut state = State::default();
        let free = usize::try_from(SINGLES_AT_ONCE - 1).unwrap();
        state.singles.1.reserve_exact(free);
        state.singles.1.extend(0..SINGLES_AT_ONCE - 1);
        let capacity = state.singles.1.capacity();

        state.reset_singles(1);
        assert_eq!(state.singles.0, 1);
        assert!(state.singles.1.is_empty());
        assert_eq!(state.singles.1.capacity(), capacity);

        state.singles.1.extend(0..SINGLES_AT_ONCE - 1);
        assert_eq!(state.singles.1.capacity(), capacity);
        state.reset_singles(1);
        assert_eq!(state.singles.1.len(), free, "the same heap keeps its free slots");

        state.reset_singles(2);
        assert!(state.singles.1.is_empty(), "a different heap must not reuse old indices");
        assert_eq!(state.singles.1.capacity(), capacity);
    }

    #[test]
    #[ignore = "requires native D3D12, LARP_BYTE_VIEWS=0 and its own process"]
    fn refused_constants_keep_the_draw_and_reuse_the_null_slot() {
        let Some(host) = crate::host::host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        if crate::host::on_wine() || larp_core::switch::word("LARP_BYTE_VIEWS", &["0", "off"]).is_none() {
            eprintln!("requires native D3D12 with LARP_BYTE_VIEWS=0; skipped");
            return;
        }
        let heap = crate::descriptor::host::HostHeap::new(false, 1).expect("a host view heap");
        let (buffer, _) = host.upload_buffer(crate::hostmem::Pool::Bind, 256).expect("an upload buffer");
        let mut state = State::default();
        let key = 1;
        let live = state.constant_slot(key, &heap, &buffer, 0, 256).expect("valid constants");
        let next = state.singles.1.last().copied().expect("another slot in the batch");
        // The element path refuses a view past 4 GiB before calling D3D12.
        let null = state
            .constant_slot(key, &heap, &buffer, 1 << 32, 256)
            .expect("a refused view must not drop the draw");
        assert_ne!(null, live);
        assert_eq!(null, next, "the first refusal must reuse its slot for null");
        assert_eq!(state.null_constants(key, &heap), Some(null));
        let (cached_null, made) = state
            .const_at_slot(key, &heap, &buffer, 1 << 32, 256)
            .expect("a refused cached view must use the null slot");
        assert_eq!(cached_null, null);
        assert!(!made);
        assert!(
            state.const_at_cache.is_empty(),
            "a refused view must not cache a null descriptor"
        );
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(heap.shows(live, &buffer), Some(true));
            assert_eq!(heap.shows(null, &buffer), None);
        }
        let free = state.singles.1.clone();
        let runs = state.dynamic.len();
        for _ in 0..=SINGLES_AT_ONCE {
            assert_eq!(state.constant_slot(key, &heap, &buffer, 1 << 32, 256), Some(null));
        }
        assert_eq!(state.singles.1, free);
        assert_eq!(state.dynamic.len(), runs);
        for (_, first, n) in state.dynamic.drain(..) {
            heap.release(first, n);
        }
    }

    fn check_piece_fill(from: crate::host::StepFrom) {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let piece = [0x33u8; 32];
        let mut ordinary = [0x44u8; 16];
        let mut rejected = [0xaau8; 16];
        let mut filled = [0xbbu8; 16];
        let range = PieceRange::new();
        range.place(&piece);
        let (list, _log) = mock_host_list();
        let view = constants_or_fill(&list, ADDRESS + 16, 16, from, None, || {
            Some((1, rejected.as_mut_ptr()))
        });
        assert_eq!(view, None, "no card copy for a piece");
        assert_eq!(constants_or_fill(&list, ADDRESS + 16, 16, from, Some(2), || panic!("already on card")), Some(2));
        let view = constants_or_fill(&list, ordinary.as_ptr() as u64, 16, from, None, || {
            Some((3, filled.as_mut_ptr()))
        });
        assert_eq!(view, Some(3));
        ordinary.fill(0x55);
        submit_deferred(&list);
        assert_eq!(filled, [0x55; 16], "{from:?} reads ordinary memory at submission");
        assert_eq!(rejected, [0xaa; 16], "{from:?} must never read a piece at submission");
    }

    #[test]
    fn table_constants_without_card_copy_never_defer_a_piece() {
        check_piece_fill(crate::host::StepFrom::FillTable);
    }

    #[test]
    fn root_view_without_card_copy_never_defers_a_piece() {
        check_piece_fill(crate::host::StepFrom::FillRoot);
    }

    #[test]
    fn a_tables_constants_are_read_where_they_lie_on_any_16_bytes_of_a_card_buffer() {
        use super::{InPlace, constants_in_place, constants_row_of};
        // 16 bytes unless the switch asks for 256 as before; a piece's buffer keeps 256.
        assert_eq!(constants_row_of(true, false, Some(0x130), 48), 16);
        assert_eq!(constants_row_of(true, true, Some(0x130), 48), 256);
        assert_eq!(constants_row_of(false, false, Some(0x130), 48), 256);
        assert_eq!(constants_row_of(false, true, Some(0x130), 48), 256);
        let base = 1u64 << 32;
        // 48 bytes of constants 0x130 bytes into a buffer: read there on rows of 16, and
        // copied on rows of 256.
        assert_eq!(constants_in_place(16, base + 0x130, Some(0x130), 0x1000, 48), Ok(0x130));
        assert_eq!(constants_in_place(256, base + 0x130, Some(0x130), 0x1000, 48), Err(InPlace::OffRow));
        // On 256 bytes they are read there either way.
        for row in [16, 256] {
            assert_eq!(constants_in_place(row, base + 0x200, Some(0x200), 0x1000, 48), Ok(0x200), "{row}");
        }
        // Off 16 bytes no raw view begins.
        for off in [4, 8, 12] {
            let at = 0x130 + off;
            assert_eq!(constants_in_place(16, base + at, Some(at), 0x1000, 48), Err(InPlace::OffRow), "{off}");
        }
        // The view is made to the next 256 bytes: with less of the buffer left, a copy.
        assert_eq!(constants_in_place(16, base + 0x130, Some(0x130), 255, 48), Err(InPlace::NoRoom));
        assert_eq!(constants_in_place(16, base + 0x130, Some(0x130), 256, 48), Ok(0x130));
        assert_eq!(constants_in_place(16, base + 0x130, Some(0x130), 256, 257), Err(InPlace::NoRoom));
        // Not in the buffer's own bytes, or off a row of those.
        assert_eq!(constants_in_place(16, base + 0x130, None, 0x1000, 48), Err(InPlace::OffOwnRow));
        assert_eq!(constants_in_place(16, base + 0x130, Some(0x138), 0x1000, 48), Err(InPlace::OffOwnRow));
    }

    /// A view by element is shown as far as 0xFFFFFFC0 and no further on a device without
    /// byte offset views (`byteviews`), so past that only constants on 256 bytes are read in
    /// place, as before, and the others are copied on the card. The end counts, and it is the
    /// view's, made to the next 256 bytes.
    #[test]
    fn a_tables_constants_past_the_first_4_gib_keep_the_copy_off_256_bytes() {
        use super::{InPlace, constants_in_place, constants_row_of};
        const LAST_END: u64 = 0xFFFF_FFC0;
        let row = |at: u64, size: u32| constants_row_of(true, false, Some(at), size);
        assert_eq!(row(LAST_END - 256, 48), 16, "ends at the last byte shown");
        assert_eq!(row(LAST_END - 256 + 16, 48), 256);
        assert_eq!(row(LAST_END - 256, 257), 256, "512 bytes from there end past it");
        assert_eq!(row(LAST_END - 512, 257), 16);
        assert_eq!(row((1 << 32) + 0x130, 48), 256);
        assert_eq!(row(u64::MAX - 15, 48), 256, "no end wraps to a near one");
        assert_eq!(constants_row_of(true, false, None, 48), 16, "not in the buffer's own bytes: no view");

        let base = 1u64 << 40;
        let far = (1u64 << 32) + 0x130;
        let place = |at: u64| constants_in_place(row(at, 48), base + at, Some(at), 0x1000, 48);
        assert_eq!(place(far), Err(InPlace::OffRow), "copied on the card");
        assert_eq!(place(1 << 32), Ok(1 << 32), "on 256 bytes as before");
        assert_eq!(place(0x130), Ok(0x130));
    }

    /// What `LARP_CONSTANTS_ANY_ROW` rests on, asked of the card: the raw view a table's
    /// constants are read through (`HostHeap::raw_at`, made as `State::constant_slot_with_status`
    /// makes it, to the next 256 bytes), begun on 16 bytes of a buffer in the card's memory that
    /// are off 256, gives a program the buffer's dwords from there and zeros past its end, as
    /// one on 256 bytes does; and the debug layer has nothing to say to either.
    ///
    /// LARP_D3D12_DEBUG=1 cargo test -p larp-gpu --lib -- --ignored --exact --nocapture \
    ///     draw::tests::a_tables_constants_off_256_bytes_are_read_through_their_raw_view_on_the_card
    #[test]
    #[ignore = "requires a D3D12 device; run in isolation, with LARP_D3D12_DEBUG=1 for the debug layer's checks"]
    fn a_tables_constants_off_256_bytes_are_read_through_their_raw_view_on_the_card() {
        use crate::barriers::scope_hardware_test::Callback;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
        use windows::core::{Interface, s};

        const BYTES: u64 = 1 << 16;
        /// The dwords the program reads: the view's 64 and 16 past its end.
        const READ: usize = 80;
        const SOURCE: &str = "ByteAddressBuffer constants : register(t0);\n\
            RWByteAddressBuffer result : register(u0);\n\
            [numthreads(1, 1, 1)]\n\
            void main() {\n\
                for (uint k = 0; k < 80; k++) result.Store(4 * k, constants.Load(4 * k));\n\
            }\n";

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        };
        let debug = Callback::strict(host);
        assert!(
            !crate::host::d3d12_debug_on() || debug.is_some(),
            "install Windows Graphics Tools for debug validation"
        );
        if debug.is_none() {
            eprintln!("D3D12 debug layer off: its checks are skipped (LARP_D3D12_DEBUG=1 turns them on)");
        }
        let device = &host.device;
        let buffer = |heap: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a buffer.
            unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a buffer");
            made.expect("a buffer")
        };
        // A buffer in the card's memory (in the common state, which a buffer takes any use from
        // and comes back to when a submission has run), its bytes, the program's output and
        // what is read back of it.
        let none = D3D12_RESOURCE_FLAG_NONE;
        let card = buffer(D3D12_HEAP_TYPE_DEFAULT, BYTES, none, D3D12_RESOURCE_STATE_COMMON);
        let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, BYTES, none, D3D12_RESOURCE_STATE_GENERIC_READ);
        let result = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            512,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let back = buffer(D3D12_HEAP_TYPE_READBACK, 512, none, D3D12_RESOURCE_STATE_COPY_DEST);
        // Every dword says where it lies, and none is zero.
        let dword = |k: u64| 0xC0DE_0000u32 | k as u32;
        // SAFETY: the upload buffer is mapped for its whole size while it is written.
        unsafe {
            let mut at = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut at)).expect("mapped upload memory");
            for k in 0..BYTES / 4 {
                at.cast::<u32>().add(k as usize).write(dword(k));
            }
            upload.Unmap(0, None);
        }

        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let output = crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0);
        let root = crate::host::root_signature_from_params(device, &[table, output]).expect("a root signature");
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).expect("the program");
        // SAFETY: the description points at the live code and root signature through the call.
        let pipeline: ID3D12PipelineState = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        }
        .expect("a pipeline");

        // A queue and a list of the test's own: nothing of the layer's is recorded beside it.
        // SAFETY: plain creation on a live device.
        let (queue, allocator, list, fence) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("a queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            (queue, allocator, list, fence)
        };
        let mut sent = 0u64;
        // Runs the open list, waits for it and opens it again.
        let mut run = || {
            sent += 1;
            // SAFETY: an open list of this queue's kind; everything it names lives past the wait.
            unsafe {
                list.Close().expect("a closed list");
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().expect("a list"))]);
                queue.Signal(&fence, sent).expect("a signal");
                let waited = std::time::Instant::now();
                while fence.GetCompletedValue() < sent {
                    assert!(waited.elapsed().as_secs() < 30, "the card did not run the list");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                device.GetDeviceRemovedReason().expect("a live device");
                allocator.Reset().expect("the allocator again");
                list.Reset(&allocator, None).expect("the list again");
            }
        };
        // SAFETY: both buffers live; the card's takes the write from the common state.
        unsafe { list.CopyBufferRegion(&card, 0, &upload, 0, BYTES) };
        run();

        let heap = crate::descriptor::host::HostHeap::new(false, 1).expect("a host view heap");
        let slot = heap.dynamic(1).expect("one free slot");
        // Constants of 48 bytes on 256 bytes of the buffer (as before), then on 16 bytes off
        // 256: early and late in a row of 256, across one, and where the view ends 16 bytes
        // before the buffer and with it.
        let places = [0u64, 0x100, 0x10, 0x130, 0x1f0, 0x8230, BYTES - 0x110, BYTES - 0x100];
        for at in places {
            assert!(at.is_multiple_of(16));
            assert_eq!(heap.raw_at(slot, &card, at, u64::from(48u32).next_multiple_of(256)), Some(()), "{at:#x}");
            // SAFETY: an open list; the heap, the view's buffer and the output live past the wait.
            unsafe {
                list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pipeline);
                list.SetComputeRootDescriptorTable(0, heap.gpu_handle(slot));
                list.SetComputeRootUnorderedAccessView(1, result.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
            }
            run();
            // SAFETY: as above; the output is back in the common state.
            unsafe { list.CopyBufferRegion(&back, 0, &result, 0, 4 * READ as u64) };
            run();
            let mut got = [0u32; READ];
            // SAFETY: the readback buffer holds that many dwords and is mapped while read.
            unsafe {
                let mut from = std::ptr::null_mut();
                let read = D3D12_RANGE { Begin: 0, End: 4 * READ };
                back.Map(0, Some(&read), Some(&mut from)).expect("mapped readback memory");
                std::ptr::copy_nonoverlapping(from.cast::<u32>(), got.as_mut_ptr(), READ);
                back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
            let want: Vec<u32> = (0..READ as u64).map(|k| if k < 64 { dword(at / 4 + k) } else { 0 }).collect();
            assert_eq!(got.as_slice(), want.as_slice(), "the view at {at:#x}");
            eprintln!("the raw view at {at:#x} ({} bytes off 256): its 64 dwords, and zeros past them", at % 256);
        }
        heap.release(slot, 1);
        if let Some(debug) = debug {
            debug.assert_no_warnings();
        }
    }

    /// cargo test --release -p larp-gpu --lib piece_constants_contention -- --ignored --nocapture
    /// Only the other piece churns: even the single-lookup baseline can
    /// safely copy. Both paths take the same mapping lease and copy bytes.
    #[test]
    #[ignore = "CPU benchmark with concurrent piece release and placement"]
    fn piece_constants_contention() {
        use crate::pieces::test_support::{ADDRESS, PieceRange};
        use std::sync::Barrier;
        use std::time::{Duration, Instant};

        const READERS: usize = 8;
        const COPIES: usize = 50_000;
        const LEN: usize = 256;
        const AT: u64 = ADDRESS + 16;
        const OTHER: u64 = ADDRESS + 4096;

        let measure = |checked: bool| {
            let src = [0x37u8; LEN + 16];
            let other = [0xabu8; LEN];
            let range = PieceRange::new();
            range.place(&src);
            range.place_at(OTHER, &other);
            let start = Barrier::new(READERS + 1);
            std::thread::scope(|scope| {
                let readers: Vec<_> = (0..READERS).map(|_| scope.spawn(|| {
                    let mut dst = [0u8; LEN];
                    start.wait();
                    for _ in 0..COPIES {
                        if checked {
                            copy_piece_constants(AT, LEN as u32, || Some(((), &mut dst))).unwrap();
                        } else {
                            let (from, piece) = crate::pieces::readable_piece(AT, LEN as u64, crate::pieces::Reader::Constants);
                            assert!(piece.is_some());
                            let _mapped = crate::watch::title_memory_reading_now(from as usize, LEN).unwrap();
                            assert!(crate::safecopy::copy_known(from as *const u8, dst.as_mut_ptr(), LEN));
                        }
                        std::hint::black_box(&dst);
                    }
                    assert_eq!(dst, [0x37; LEN]);
                })).collect();
                let mut churn = 0;
                let begin = Instant::now();
                start.wait();
                while readers.iter().any(|r| !r.is_finished()) {
                    crate::pieces::released(other.as_ptr() as usize, other.len());
                    range.place_at(OTHER, &other);
                    churn += 1;
                }
                (begin.elapsed(), churn)
            })
        };
        // Alternate order to distribute warm-up and clock changes.
        let mut elapsed = [Duration::ZERO; 2];
        let mut churn = [0usize; 2];
        for checked in [false, true, true, false, false, true, true, false] {
            // Timing out inside the scope would still join stuck readers.
            // Bound the entire sample, including the writer's lock waits.
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = tx.send(measure(checked));
            });
            let (time, releases) = rx.recv_timeout(Duration::from_secs(30))
                .expect("piece reader/writer sample stalled or failed");
            worker.join().expect("sample finished");
            elapsed[checked as usize] += time;
            churn[checked as usize] += releases;
        }
        let ops = READERS * COPIES * 4;
        for (i, label) in ["single", "checked"].iter().enumerate() {
            let seconds = elapsed[i].as_secs_f64();
            eprintln!("{label} readers={READERS} bytes={LEN} copies={ops} ns/op={:.2} copies/s={:.2} churn/s={:.2}",
                seconds * 1e9 / ops as f64, ops as f64 / seconds, churn[i] as f64 / seconds);
        }
    }

    #[test]
    fn piece_constants_reject_reuse_during_scratch_allocation() {
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let mut src = [0x11; 32];
        let mut dst = [0xaa; 16];
        let range = PieceRange::new();
        range.place(&src);
        let result = copy_piece_constants(ADDRESS + 16, 16, || {
            crate::pieces::released(src.as_ptr() as usize, src.len());
            src.fill(0x55);
            range.place(&src);
            Some(((), &mut dst))
        });
        assert_eq!(result, None, "both addresses now belong to another generation");
        assert_eq!(dst, [0xaa; 16]);
        assert_eq!(copy_piece_constants(ADDRESS + 16, 16, || Some(((), &mut dst))), Some(()));
        assert_eq!(dst, [0x55; 16]);
        crate::pieces::released(src.as_ptr() as usize, src.len());
        assert_eq!(copy_piece_constants::<()>(ADDRESS + 16, 16, || panic!("no live piece")), None);
    }

    #[test]
    fn piece_constants_reject_a_view_ending_in_alignment_padding() {
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let mut src = [0x11; 48];
        src[16..32].fill(0x33);
        let mut dst = [0xaa; 16];
        let range = PieceRange::new();
        range.place(&src[..32]);
        assert_eq!(copy_piece_constants(ADDRESS + 17, 16, || Some(((), &mut dst))), None);
        assert_eq!(dst, [0xaa; 16]);
        assert_eq!(copy_piece_constants(ADDRESS + 16, 16, || Some(((), &mut dst))), Some(()));
        assert_eq!(dst, [0x33; 16]);
    }

    #[test]
    fn piece_constants_recheck_gpu_writes_after_scratch_allocation() {
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let src = [0x11; 32];
        let mut dst = [0xaa; 16];
        let range = PieceRange::new();
        range.place(&src);
        assert_eq!(copy_piece_constants(ADDRESS + 16, 16, || Some(((), &mut dst))), Some(()));
        assert_eq!(dst, [0x11; 16]);
        dst.fill(0xaa);
        let result = copy_piece_constants(ADDRESS + 16, 16, || {
            crate::pieces::gpu_written(ADDRESS, 32);
            Some(((), &mut dst))
        });
        assert_eq!(result, None);
        assert_eq!(dst, [0xaa; 16]);
        assert_eq!(copy_piece_constants::<()>(ADDRESS + 16, 16, || panic!("already written")), None);
    }

    /// A view the copy backs whole keeps its size; one the copy ends inside
    /// is cut to the copy's end; one at the end reads nothing. The sizes
    /// are the title's, the room is the copy's: `left` above `u32::MAX`
    /// must not wrap to a small one.
    #[test]
    fn a_vertex_or_index_view_is_cut_to_its_host_copy() {
        // (size the title set, bytes the copy has from the address, the view's size)
        for (size, left, expected) in [
            (64, 4096, 64),
            (64, 65, 64),
            (64, 64, 64),
            (64, 63, 63),
            (64, 1, 1),
            (64, 0, 0),
            (0, 4096, 0),
            (u32::MAX, u64::from(u32::MAX), u32::MAX),
            (u32::MAX, u64::from(u32::MAX) - 1, u32::MAX - 1),
            (u32::MAX, u64::from(u32::MAX) + 1, u32::MAX),
            (64, 1 << 40, 64),
            (64, u64::MAX, 64),
        ] {
            assert_eq!(
                backed_view_size(size, left),
                expected,
                "size {size}, left {left}"
            );
        }
    }

    /// An index view the copy backs is bound cut to it; one at the copy's
    /// end drops the draw; one the title set to no bytes is kept as it is.
    #[test]
    fn an_index_view_with_no_bytes_behind_it_drops_the_draw() {
        assert_eq!(index_view_size(64, 4096), Some(64));
        assert_eq!(index_view_size(64, 10), Some(10));
        assert_eq!(index_view_size(64, 0), None);
        // No bytes of the copy at the address, whatever size the title set: an address past
        // the copy's end makes `Shadow::owned_use` compute `start + len - address` below zero.
        assert_eq!(index_view_size(0, 0), None);
        assert_eq!(index_view_size(u32::MAX, 0), None);
        assert_eq!(index_view_size(0, 4096), Some(0));
        assert_eq!(index_view_size(0, 1), Some(0));
    }

    /// What `root_at` and `bind_heap_table_zeros` send the host list: an unresolved view of
    /// either kind the buffer of zeros (the heap tables bind their own,
    /// `heap_table_zeros`), a resolved one its address.
    #[test]
    #[ignore = "requires D3D12; a real list, no title"]
    fn unresolved_root_views_and_heap_tables_bind_their_buffers_of_zeros() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no D3D12 device");
            return;
        };
        let list = host.new_list().expect("a host list");
        // Root parameters 0 to 4: a constant buffer view or a shader resource view each.
        let kinds = [
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
        ];
        let mut register = 0;
        let params = kinds.map(|kind| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    // One register each: declarations of a kind may not overlap.
                    ShaderRegister: {
                        register += 1;
                        register
                    },
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the description points at the live parameters; the blob's bytes are used
        // before it is dropped; the list is open and keeps the signature it is set.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes).unwrap();
            list.list.SetGraphicsRootSignature(&root);
            list.keep(&root);
        }
        let zeros = crate::shadow::zeros().expect("a buffer of zeros");
        let tables = crate::shadow::heap_table_zeros().expect("a buffer of table zeros");
        assert_ne!(zeros, tables);
        let mut state = Box::<State>::default();
        let bound = |state: &State, param: usize| {
            let had = &state.sent.had[0][param];
            (had.kind, had.value)
        };
        assert!(root_at(&mut state.sent, &list, Arg::Cbv, None, 1, false));
        assert_eq!(bound(&state, 1), (Arg::Cbv as u8, zeros));
        assert!(root_at(&mut state.sent, &list, Arg::Srv, None, 2, false));
        assert_eq!(bound(&state, 2), (Arg::Srv as u8, zeros));
        // A resolved view: an address in a live buffer, on 256 bytes (inside the buffer of zeros).
        let resolved = zeros + 256;
        assert!(root_at(
            &mut state.sent,
            &list,
            Arg::Cbv,
            Some(resolved),
            3,
            false
        ));
        assert_eq!(bound(&state, 3), (Arg::Cbv as u8, resolved));
        assert!(state.bind_heap_table_zeros(&list, 4, false));
        assert_eq!(bound(&state, 4), (Arg::Srv as u8, tables));
    }

    /// A root view the title's address does not resolve reads the buffer of
    /// zeros; one it resolves keeps its address and never makes the buffer
    /// of zeros.
    #[test]
    fn an_unresolved_root_view_reads_zeros_and_a_resolved_one_does_not() {
        const ZEROS: u64 = 0xDEAD_0000;
        const RESOLVED: u64 = 0x1_2345_6700;
        assert_eq!(root_source(None, || Some(ZEROS)), Some(ZEROS));
        assert_eq!(root_source(Some(RESOLVED), || Some(ZEROS)), Some(RESOLVED));
        // No buffer of zeros to be had: nothing to bind.
        assert_eq!(root_source(None, || None), None);
        // A resolved view does not ask for the buffer of zeros.
        assert_eq!(
            root_source(Some(RESOLVED), || unreachable!(
                "a resolved view needs no zeros"
            )),
            Some(RESOLVED)
        );
    }

    /// cargo test --locked -p larp-gpu --lib deferred_rect_release_cost -- --ignored --nocapture
    /// The other range stays disjoint so every submission copies a live source.
    /// Include the release lookup and any lock wait, excluding sample collection.
    #[test]
    #[ignore = "CPU benchmark with a concurrent piece release"]
    fn deferred_rect_release_cost() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        for (len, runs) in [(48, 30_000), (4096 * 48, 200)] {
            let src = vec![0x37; len];
            let mut dst = vec![0u8; len * 2];
            let range = PieceRange::new();
            range.place(&src);
            let (list, _log) = mock_host_list();
            // SAFETY: both buffers outlive the list and the destination has six vertices per rect.
            assert!(unsafe { defer_rect_read(&list, ADDRESS, len as u64, dst.as_mut_ptr() as usize, 16, vec![]) });
            for _ in 0..100 {
                submit_deferred(&list);
            }
            let start = Barrier::new(2);
            let done = AtomicBool::new(false);
            let (per_read, mut waits) = std::thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    let mut waits = Vec::new();
                    start.wait();
                    while !done.load(Ordering::Relaxed) {
                        let at = Instant::now();
                        crate::pieces::released(0, 1);
                        waits.push(at.elapsed().as_nanos() as u64);
                    }
                    waits
                });
                start.wait();
                let at = Instant::now();
                for _ in 0..runs {
                    submit_deferred(&list);
                }
                let ns = at.elapsed().as_nanos() / runs;
                done.store(true, Ordering::Relaxed);
                (ns, waiter.join().unwrap())
            });
            assert!(dst.iter().all(|&b| b == 0x37));
            assert!(!waits.is_empty());
            waits.sort_unstable();
            let n = waits.len();
            eprintln!("bytes={len} read_ns={per_read} releases={n} p99_ns={} p999_ns={} max_ns={}",
                waits[n * 99 / 100], waits[n * 999 / 1000], waits[n - 1]);
        }
    }

    #[test]
    fn deferred_rect_read_checks_the_recorded_owner_on_each_submission() {
        use crate::host::pix_test_support::{mock_host_list, submit_deferred};
        use crate::pieces::test_support::{ADDRESS, PieceRange};

        let mut src = [0x11u8; 64];
        let mut dst = [0xAAu8; 96];
        let range = PieceRange::new();
        range.place(&src);
        let (list, _log) = mock_host_list();
        // SAFETY: the destination outlives the list and holds six 16-byte vertices.
        assert!(unsafe { defer_rect_read(&list, ADDRESS + 16, 48, dst.as_mut_ptr() as usize, 16, vec![]) });
        src[16..].fill(0x33);
        submit_deferred(&list);
        assert_eq!(dst, [0x33; 96], "live vertices are read at submission");

        crate::pieces::released(src.as_ptr() as usize, src.len());
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "released but readable bytes must be ignored");

        src.fill(0x55);
        range.place(&src);
        dst.fill(0xAA);
        submit_deferred(&list);
        assert_eq!(dst, [0; 96], "both addresses now belong to another piece");
        #[cfg(feature = "diagnostics")]
        assert_eq!(range.gone(), 2);
    }

    /// Valid draws keep the exact products the unchecked code computed:
    /// `rects * 3 * stride` (vertices) and `rects * 6 * stride` (scratch).
    #[test]
    fn rects_scratch_len_keeps_valid_products() {
        for &(rects, stride) in &[
            (0u64, 16u64),
            (1, 16),
            (1, u64::MAX / 6),
            (1_431_655_765, 16),
            (u64::from(u32::MAX) / 3, 2),
            (1_000_000, 1024),
        ] {
            let vertex = rects.checked_mul(3).unwrap().checked_mul(stride).unwrap();
            let scratch = rects.checked_mul(6).unwrap().checked_mul(stride).unwrap();
            assert_eq!(rects_scratch_len(rects, 3, stride), Some(vertex));
            assert_eq!(rects_scratch_len(rects, 6, stride), Some(scratch));
        }
    }

    /// The evidence's inputs: `rects = u32::MAX / 3`, `stride = u32::MAX`.
    /// Pre-fix, `rects * 6 * stride` wrapped to a wrong small u64; the
    /// helper must refuse instead.
    #[test]
    fn rects_scratch_len_refuses_overflow() {
        let rects = u64::from(u32::MAX) / 3;
        let stride = u64::from(u32::MAX);
        assert_eq!(
            rects.checked_mul(6).and_then(|v| v.checked_mul(stride)),
            None,
            "the pre-fix unchecked product must overflow"
        );
        // The pre-fix unchecked `rects * 6 * stride` wraps to this wrong
        // small value: a tiny scratch buffer for a huge draw.
        assert_eq!(rects.wrapping_mul(6).wrapping_mul(stride), 18446744056529682434);
        assert_eq!(rects_scratch_len(rects, 6, stride), None);
        // The vertex product `rects * 3 * stride` does not overflow here
        // (it wraps only past u64::MAX at the scratch factor 6); the
        // helper keeps it exact.
        assert_eq!(
            rects_scratch_len(rects, 3, stride),
            Some(rects.wrapping_mul(3).wrapping_mul(stride))
        );
    }

    /// A scratch product that fits u64 but not u32 (the reviewer's case:
    /// `rects = 699_050`, `stride = 2_048`) must be refused by the u32 cap
    /// before `list.scratch`: `SizeInBytes` is u32, so an unchecked
    /// `scratch_len as u32` would truncate the view.
    #[test]
    fn rects_scratch_len_refuses_u32_narrowing() {
        let rects = 699_050u64;
        let stride = 2_048u64;
        let vertex = rects_scratch_len(rects, 3, stride).unwrap();
        let scratch = rects_scratch_len(rects, 6, stride).unwrap();
        // The vertex span fits u32 (the source limit), so only the scratch
        // cap catches this shape.
        assert!(vertex <= u64::from(u32::MAX));
        assert_eq!(vertex, 4_294_963_200);
        // The scratch product fits u64 but not u32: the pre-cap code would
        // truncate `scratch as u32` in `SizeInBytes`.
        assert!(scratch > u64::from(u32::MAX));
        assert_eq!(scratch, 8_589_926_400);
        assert_ne!(u64::from(scratch as u32), scratch, "the truncation is lossy");
        // The guard's condition refuses this draw.
        assert!(scratch > u64::from(u32::MAX));
    }

    /// The range guard's `first + count` is added in u32: a near-max `first`
    /// plus a small `count` wraps to a small range, so the guard passes and
    /// the GPU is handed a tiny vertex span for a draw whose vertices are at
    /// the end of the buffer. The helper must add in u64 and refuse.
    #[test]
    fn rectangles_vertices_fit_refuses_wrapping_range() {
        // Pre-fix, `first + count` wraps to 0x10, `0x10 * 4 = 64 <= 4096`,
        // so the u32 sum passed the guard.
        let (first, count, stride, size) = (0xFFFF_FFF0u32, 0x20u32, 4u64, 4096u64);
        assert_eq!(
            u64::from(first.wrapping_add(count)) * stride,
            64,
            "the pre-fix wrapped product must fit the buffer"
        );
        assert!(
            !vertices_fit(first, count, stride, size),
            "a range that wraps in u32 must be refused, not drawn"
        );
        // A well-formed draw keeps passing: no behavior change in range.
        assert!(vertices_fit(100, 300, 16, 6400));
    }

    #[test]
    fn rebuilding_records_pending_work_by_slot_and_counts_each_entry() {
        let mut built = Built { words: vec![0; 131], entries: vec![130, 64, 1, 1], ..Default::default() };
        let mut walked_slots = Vec::new();
        built
            .rebuild_entries(|_, i, entry| {
                // Carried entries bypass the walk. They still count, including
                // when their slot is also named by an entry that was walked.
                if matches!(i, 0 | 2) {
                    return Some(entry | OWED);
                }
                walked_slots.push(entry);
                Some(walked(entry, &Entry { word: 0, owed: i == 3, lasts: Lasts::List, own: Own::None }))
            })
            .unwrap();
        assert_eq!(walked_slots, [64, 1]);
        let list = (Lasts::List as u32) << LASTS_SHIFT;
        assert_eq!(built.entries, [130 | OWED, 64 | list, 1 | OWED, 1 | list | OWED]);
        assert_eq!(built.owed, 3);
        assert_eq!(built.owing, [2, 0, 4]);

        // A later error leaves the table invalid. Retry using an entry that
        // owes nothing to check that the partial accounting was reset.
        assert!(built.rebuild_entries(|_, i, entry| (i == 0).then_some(entry | OWED)).is_none());
        assert!(!built.made);
        built.rebuild_entries(|_, _, entry| Some(entry & crate::tablefill::INDEX)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0, 0, 0]);
        built.words.truncate(2);
        built.entries.clear();
        built.entries.push(1);
        built.rebuild_entries(|_, _, entry| Some(entry)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0]);
    }

    #[test]
    fn forgetting_a_heap_drops_only_that_heaps_picks() {
        let (gone, kept) = (usize::MAX - 1, usize::MAX - 2);
        {
            let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default);
            picks.insert(gone, Picks::default());
            picks.insert(kept, Picks::default());
        }

        forget_heap_at(gone);

        let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.as_ref().expect("the cache is made");
        assert!(!picks.contains_key(&gone), "the destroyed heap's picks must go");
        assert!(picks.contains_key(&kept), "another heap's picks must stay");
        drop(guard);
        forget_heap_at(kept);
    }

    #[test]
    fn const_at_cache_is_scoped_and_drops_oversized_capacity() {
        use super::State;
        use std::mem::size_of;

        let mut state = Box::<State>::default();
        state.const_at_cache.insert((1, 0x1000, 0, 256), 77);
        state.const_at_cache.insert((1, 0x1000, 256, 256), 78);
        assert_eq!(state.const_at_cache.get(&(1, 0x1000, 0, 256)), Some(&77));
        assert_eq!(state.const_at_cache.get(&(2, 0x1000, 0, 256)), None);
        state.tables_done();
        assert!(state.const_at_cache.is_empty());

        // A one-off command list with many distinct stable views must not
        // leave its oversized HashMap allocation in the pooled State.
        state.clear();
        for i in 0..8_192u64 {
            state.const_at_cache.insert((1, 0x2000, i * 256, 256), i as u32);
        }
        let bytes = state.const_at_cache.capacity().saturating_mul(size_of::<((usize, usize, u64, u64), u32)>());
        assert!(bytes > crate::host::KEEP_BYTES, "test map must exceed the reuse cap: {bytes}");
        state.tables_done();
        assert!(state.const_at_cache.is_empty());
        assert_eq!(state.const_at_cache.capacity(), 0, "tables_done must drop oversized map capacity");

        state.clear();
        for i in 0..8_192u64 {
            state.const_at_cache.insert((1, 0x3000, i * 256, 256), i as u32);
        }
        state.clear_for_recycle();
        assert!(state.const_at_cache.is_empty());
        assert_eq!(state.const_at_cache.capacity(), 0, "clear_for_recycle must drop oversized map capacity");
    }

    #[test]
    fn const_at_cache_caps_unique_views_and_keeps_late_hits() {
        use super::{CONST_AT_CACHE_MISS_LIMIT, State};

        let mut state = Box::<State>::default();
        let repeated = (1, 0x1000, 0, 256);
        state.const_at_cache.insert(repeated, 77);
        state.const_at_cache_misses = CONST_AT_CACHE_MISS_LIMIT;
        assert_eq!(state.const_at_cache_hit(&repeated), Some(77));
        assert_eq!(
            state.const_at_cache_misses, 0,
            "a hit must reset the miss streak"
        );

        state.const_at_cache.clear();
        for i in 0..u64::from(CONST_AT_CACHE_MISS_LIMIT) {
            assert!(state.const_at_cache_miss());
            if state.const_at_cache.len() < usize::from(CONST_AT_CACHE_MISS_LIMIT) {
                state
                    .const_at_cache
                    .insert((1, 0x2000, i * 256, 256), i as u32);
            }
        }
        assert_eq!(
            state.const_at_cache.len(),
            usize::from(CONST_AT_CACHE_MISS_LIMIT)
        );
        assert!(
            !state.const_at_cache_miss(),
            "new keys stop entering the full cache"
        );
        assert_eq!(state.const_at_cache_misses, CONST_AT_CACHE_MISS_LIMIT);
        let late_hit = (1, 0x2000, 0, 256);
        assert_eq!(state.const_at_cache_hit(&late_hit), Some(0));
        assert_eq!(
            state.const_at_cache_misses, 0,
            "late hits remain reusable after saturation"
        );
        state.tables_done();
        assert!(state.const_at_cache.is_empty());
        assert!(
            state.const_at_cache.capacity() > 0,
            "a useful cache keeps its bounded allocation"
        );

        state.clear();
        for i in 0..u64::from(CONST_AT_CACHE_MISS_LIMIT) {
            assert!(state.const_at_cache_miss());
            if state.const_at_cache.len() < usize::from(CONST_AT_CACHE_MISS_LIMIT) {
                state
                    .const_at_cache
                    .insert((1, 0x3000, i * 256, 256), i as u32);
            }
        }
        assert_eq!(
            state.const_at_cache.len(),
            usize::from(CONST_AT_CACHE_MISS_LIMIT)
        );
        state.tables_done();
        assert!(state.const_at_cache.is_empty());
        assert_eq!(
            state.const_at_cache.capacity(),
            0,
            "a no-hit list drops the cache allocation"
        );
        assert_eq!(state.const_at_cache_misses, 0);

        // A no-op close must also release a cache that crossed the miss limit.
        state.const_at_cache.insert(repeated, 77);
        state.const_at_cache_misses = CONST_AT_CACHE_MISS_LIMIT;
        state.tables_done();
        assert_eq!(state.const_at_cache.capacity(), 0);
        assert_eq!(state.const_at_cache_misses, 0);

        state.clear();
        for i in 0..u64::from(CONST_AT_CACHE_MISS_LIMIT) {
            assert!(state.const_at_cache_miss());
            if state.const_at_cache.len() < usize::from(CONST_AT_CACHE_MISS_LIMIT) {
                state
                    .const_at_cache
                    .insert((1, 0x4000, i * 256, 256), i as u32);
            }
        }
        state.clear();
        assert!(state.const_at_cache.is_empty());
        assert_eq!(
            state.const_at_cache.capacity(),
            0,
            "clear drops a saturated cache too"
        );
        assert_eq!(state.const_at_cache_misses, 0);
        assert!(state.const_at_cache_miss());
    }

    #[test]
    #[ignore = "requires D3D12 device; benchmarks low/mid/high-distinct and no-repeat const_at_cache workloads"]
    fn bench_const_at_cache_vs_single_raw_at() {
        use super::State;
        use std::hint::black_box;
        use std::mem::size_of;
        use std::time::{Duration, Instant};

        const LOW_DISTINCT: usize = 16;
        const MID_DISTINCT: usize = 2_000;
        const HIGH_DISTINCT: usize = 3_585;
        const LOOKUPS: usize = 4_000;
        // Each measurement closure runs one list; the outer loop alternates ABBA.
        const ROUNDS: usize = 1;
        const SAMPLES: usize = 12;

        let Some(host) = crate::host::host() else {
            eprintln!("D3D12 host unavailable; skipping const_at_cache benchmark");
            return;
        };
        let list = host.new_list().expect("host list");
        let (buffer, base_off, _, _) = list
            .scratch_view((LOOKUPS * 256) as u64)
            .expect("scratch buffer");
        let heap = crate::descriptor::test_view_heap();
        let host_heap = heap.host().expect("host view heap");
        let heap_key = std::ptr::from_ref(heap.as_ref()) as usize;
        // The test heap is unregistered, so return its dynamic ranges directly.
        let release_test_slots = |state: &mut State| {
            for (heap, first, n) in state.dynamic.drain(..) {
                assert_eq!(heap, heap_key);
                host_heap.release(first, n);
            }
        };

        // Correctness check: same buffer/offset/(256B-aligned size) reuses slot & reports made=false.
        {
            let mut st = Box::<State>::default();
            let (s0, m0) = st
                .const_at_slot(heap_key, host_heap, &buffer, base_off, 192)
                .unwrap();
            let (s1, m1) = st
                .const_at_slot(heap_key, host_heap, &buffer, base_off, 256)
                .unwrap();
            let (s2, m2) = st
                .const_at_slot(heap_key, host_heap, &buffer, base_off + 256, 256)
                .unwrap();
            assert!(m0);
            assert!(!m1);
            assert!(m2);
            assert_eq!(s0, s1);
            assert_ne!(s0, s2);
            release_test_slots(&mut st);
            st.tables_done();
            let (s3, m3) = st
                .const_at_slot(heap_key, host_heap, &buffer, base_off, 192)
                .unwrap();
            assert!(m3);
            let _ = s3;
            release_test_slots(&mut st);
            st.clear();
        }

        let measure_baseline = |state: &mut State, distinct: usize| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..ROUNDS {
                state.clear();
                let began = Instant::now();
                let mut sink = 0u64;
                for i in 0..LOOKUPS {
                    let offset = base_off + ((i % distinct) * 256) as u64;
                    let index = state.single(heap_key, host_heap).expect("single slot");
                    host_heap.raw_at(index, &buffer, offset, 256);
                    sink ^= u64::from(index);
                }
                elapsed += began.elapsed();
                black_box(sink);
                release_test_slots(state);
                state.tables_done();
            }
            elapsed
        };

        let measure_cached = |state: &mut State, distinct: usize| {
            let mut elapsed = Duration::ZERO;
            let mut peak_capacity = 0usize;
            let mut retained_capacity = 0usize;
            let mut cache_dropped_at_end = false;
            for _ in 0..ROUNDS {
                state.clear();
                let began = Instant::now();
                let mut sink = 0u64;
                for i in 0..LOOKUPS {
                    let offset = base_off + ((i % distinct) * 256) as u64;
                    let (index, _) = state
                        .const_at_slot(heap_key, host_heap, &buffer, offset, 256)
                        .expect("const_at_slot");
                    sink ^= u64::from(index);
                }
                elapsed += began.elapsed();
                black_box(sink);
                peak_capacity = peak_capacity.max(state.const_at_cache.capacity());
                cache_dropped_at_end |= state.const_at_cache_misses >= CONST_AT_CACHE_MISS_LIMIT;
                release_test_slots(state);
                state.tables_done();
                retained_capacity = retained_capacity.max(state.const_at_cache.capacity());
            }
            (
                elapsed,
                peak_capacity,
                retained_capacity,
                cache_dropped_at_end,
            )
        };

        let mut st_base = Box::<State>::default();
        let mut st_opt = Box::<State>::default();
        for (label, distinct) in [
            ("low-distinct", LOW_DISTINCT),
            ("mid-distinct", MID_DISTINCT),
            ("high-distinct", HIGH_DISTINCT),
            ("no-repeat", LOOKUPS),
        ] {
            // Warm both paths once, then run three ABBA cycles to limit drift.
            let _ = measure_baseline(&mut st_base, distinct);
            let _ = measure_cached(&mut st_opt, distinct);
            let mut baseline_samples = Vec::with_capacity(SAMPLES);
            let mut cached_samples = Vec::with_capacity(SAMPLES);
            let mut peak_capacity = 0usize;
            let mut retained_capacity = 0usize;
            let mut cache_dropped_at_end = false;
            for sample in 0..SAMPLES {
                let baseline_first = matches!(sample % 4, 0 | 3);
                if baseline_first {
                    baseline_samples.push(measure_baseline(&mut st_base, distinct));
                    let (elapsed, peak, retained, dropped) = measure_cached(&mut st_opt, distinct);
                    cached_samples.push(elapsed);
                    peak_capacity = peak_capacity.max(peak);
                    retained_capacity = retained_capacity.max(retained);
                    cache_dropped_at_end |= dropped;
                } else {
                    let (elapsed, peak, retained, dropped) = measure_cached(&mut st_opt, distinct);
                    cached_samples.push(elapsed);
                    peak_capacity = peak_capacity.max(peak);
                    retained_capacity = retained_capacity.max(retained);
                    cache_dropped_at_end |= dropped;
                    baseline_samples.push(measure_baseline(&mut st_base, distinct));
                }
            }
            baseline_samples.sort_unstable();
            cached_samples.sort_unstable();
            let base = baseline_samples[SAMPLES / 2];
            let cached = cached_samples[SAMPLES / 2];
            let (base_min, base_max) = (baseline_samples[0], baseline_samples[SAMPLES - 1]);
            let (cached_min, cached_max) = (cached_samples[0], cached_samples[SAMPLES - 1]);
            // Entry payload only; allocator and hash-table control/bucket overhead are excluded.
            let entry_bytes =
                peak_capacity.saturating_mul(size_of::<((usize, usize, u64, u64), u32)>());
            eprintln!(
                "const_at_cache {label} ({LOOKUPS} lookups across {distinct} views, {SAMPLES} ABBA samples): baseline median={:.2} us/list [{:.2}, {:.2}] ({:.1} ns/op) | cached median={:.2} us/list [{:.2}, {:.2}] ({:.1} ns/op) | cache_peak_capacity={peak_capacity} (~{entry_bytes} entry bytes) | after_tables_done_capacity={retained_capacity} cache_dropped_at_end={cache_dropped_at_end}",
                base.as_secs_f64() * 1e6,
                base_min.as_secs_f64() * 1e6,
                base_max.as_secs_f64() * 1e6,
                base.as_secs_f64() * 1e9 / LOOKUPS as f64,
                cached.as_secs_f64() * 1e6,
                cached_min.as_secs_f64() * 1e6,
                cached_max.as_secs_f64() * 1e6,
                cached.as_secs_f64() * 1e9 / LOOKUPS as f64,
            );
        }
    }

    #[test]
    fn recycled_clean_skips_redundant_clear_only_when_untouched() {
        use super::State;

        let mut state = Box::<State>::default();
        state.set_pipeline(0x1234 as crate::object::This);
        state.upload_block(0x1000, 64);
        state.clear_for_recycle();
        assert!(state.recycled_clean);
        assert!(state.upload_blocks.is_empty());

        // Inject a test-only probe into `upload_blocks` without calling `mark_used`
        // to prove an untouched `reset()` genuinely skips the duplicate `clear()`.
        state.upload_block(0x2000, 128);
        state.reset(0x5678 as crate::object::This);
        assert!(!state.recycled_clean);
        assert_eq!(state.pipeline, 0x5678);
        assert_eq!(state.upload_blocks.len(), 1);

        // `mark_used()` must force a full `clear()` on the following `reset()`.
        state.clear_for_recycle();
        state.upload_block(0x3000, 64);
        state.mark_used();
        assert!(!state.recycled_clean);
        state.reset(std::ptr::null());
        assert!(!state.recycled_clean);
        assert!(state.upload_blocks.is_empty());

        // `tables_done()` must also clear `recycled_clean` so `tables_gone` is reset.
        state.clear_for_recycle();
        state.tables_done();
        assert!(!state.recycled_clean);
        assert!(state.tables_gone);
        state.reset(std::ptr::null());
        assert!(!state.tables_gone);
    }

    #[test]
    fn vertex_slot_count_bounds_loop_to_highest_set_bit() {
        use super::vertex_slot_count;

        assert_eq!(vertex_slot_count(0), 0);
        assert_eq!(vertex_slot_count(1), 1);
        assert_eq!(vertex_slot_count(0b10), 2);
        assert_eq!(vertex_slot_count(0b1010), 4);
        assert_eq!(vertex_slot_count(1 << 15), 16);
        assert_eq!(vertex_slot_count(1 << 31), 32);
        assert_eq!(vertex_slot_count(u32::MAX), 32);
    }

    #[test]
    fn scratch_clear_resets_stage_lists_vectors_and_preserves_capacity() {
        use super::{ResourceType, State, View};

        let mut state = Box::<State>::default();
        state.scratch.viewed.push((3, ResourceType::Srv));
        state.scratch.twins.push((1, View::Constant(0x1000, 64), View::Constant(0x1000, 64)));
        state.scratch.kinds.push(Some(ResourceType::Uav));
        let viewed_cap = state.scratch.viewed.capacity();
        let twins_cap = state.scratch.twins.capacity();
        let kinds_cap = state.scratch.kinds.capacity();
        assert!(viewed_cap > 0 && twins_cap > 0 && kinds_cap > 0);

        state.clear();
        assert!(state.scratch.viewed.is_empty());
        assert!(state.scratch.twins.is_empty());
        assert!(state.scratch.kinds.is_empty());
        assert_eq!(state.scratch.viewed.capacity(), viewed_cap);
        assert_eq!(state.scratch.twins.capacity(), twins_cap);
        assert_eq!(state.scratch.kinds.capacity(), kinds_cap);
    }

    #[test]
    fn estimated_payload_bytes_counts_state_and_nested_container_capacities() {
        let mut state = State::default();
        state.scratch.values.reserve_exact(128);
        state.scratch.viewed.reserve_exact(4);
        state.scratch.twins.reserve_exact(4);
        state.scratch.kinds.reserve_exact(4);
        state.hud_scissors.reserve_exact(16);
        state.seen.named.words.reserve_exact(64);
        state.root_uav_slots.reserve(8);
        state.const_at_cache.reserve(32);

        let mut built = Built::default();
        built.entries.reserve_exact(128);
        let nested_bytes = std::mem::size_of::<Built>() + built.estimated_payload_bytes();
        state.table_slots[0].push(SlotTable {
            built: Box::new(built),
            ..Default::default()
        });

        let expected = std::mem::size_of::<State>()
            + retained_vec_payload_bytes(&state.scratch.values)
            + retained_vec_payload_bytes(&state.scratch.viewed)
            + retained_vec_payload_bytes(&state.scratch.twins)
            + retained_vec_payload_bytes(&state.scratch.kinds)
            + retained_vec_payload_bytes(&state.hud_scissors)
            + retained_vec_payload_bytes(&state.seen.named.words)
            + retained_map_payload_bytes(&state.root_uav_slots)
            + retained_map_payload_bytes(&state.const_at_cache)
            + retained_vec_payload_bytes(&state.table_slots[0])
            + nested_bytes;
        assert_eq!(state.estimated_payload_bytes(), expected);
    }

    #[test]
    fn estimated_payload_bytes_counts_persistent_built_allocations() {
        let mut state = State::default();
        let mut built = Built::default();
        built.entries.reserve_exact(256);
        built.words.reserve_exact(512);
        let built_bytes = std::mem::size_of::<Built>() + built.estimated_payload_bytes();
        state.persistent.insert(7, Box::new(built));

        let expected = std::mem::size_of::<State>()
            + retained_map_payload_bytes(&state.persistent)
            + built_bytes;
        assert_eq!(state.estimated_payload_bytes(), expected);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn estimated_payload_bytes_counts_diagnostics_capacity() {
        let mut state = State::default();
        state.views.bound.reserve_exact(8);
        state.views.keys.reserve_exact(8);

        let expected = std::mem::size_of::<State>()
            + retained_vec_payload_bytes(&state.views.bound)
            + retained_vec_payload_bytes(&state.views.keys);
        assert_eq!(state.estimated_payload_bytes(), expected);
    }

    #[test]
    #[ignore = "microbenchmark: measures retained payload estimation cost in release"]
    fn estimated_payload_bytes_cost() {
        let mut state = State::default();
        state.scratch.values.reserve_exact(1024);
        state.scratch.made.reserve_exact(512);
        state.hud_scissors.reserve_exact(64);
        state.seen.named.words.reserve_exact(128);
        for i in 0..8 {
            let mut built = Built::default();
            built.entries.reserve_exact(256);
            built.words.reserve_exact(512);
            state.table_slots[i & 1].push(SlotTable {
                built: Box::new(built),
                ..Default::default()
            });
        }
        const ITERATIONS: usize = 100_000;
        let start = std::time::Instant::now();
        let mut sink = 0usize;
        for _ in 0..ITERATIONS {
            sink = sink.wrapping_add(std::hint::black_box(&state).estimated_payload_bytes());
        }
        let elapsed = start.elapsed();
        std::hint::black_box(sink);
        eprintln!(
            "estimated_payload_bytes: {:.1} ns/state ({ITERATIONS} iterations in {:?})",
            elapsed.as_secs_f64() * 1e9 / ITERATIONS as f64,
            elapsed
        );
    }

    #[test]
    #[ignore = "microbenchmark: compares State::clear + reset vs clear_for_recycle + reset in release"]
    fn bench_recycled_clean_reset() {
        use std::hint::black_box;
        use std::time::Instant;
        use super::{Built, State};

        const ITERS: usize = 50_000;
        let pipe = 0x1234_usize as crate::object::This;

        let make_warm_state = || {
            let mut s = Box::<State>::default();
            for slot in 0..8u32 {
                s.set_table(true, slot, 0x1000 + u64::from(slot) * 0x100);
                s.set_constants(true, slot, &[slot, slot + 1, slot + 2, slot + 3], 0);
            }
            for _ in 0..4 {
                s.built_pool.push(Box::new(Built::default()));
            }
            s.clear();
            s
        };

        let mut s_base = make_warm_state();
        let t0 = Instant::now();
        for _ in 0..ITERS {
            s_base.clear();
            s_base.reset(pipe);
        }
        let base_dt = t0.elapsed();
        black_box(&s_base);

        let mut s_opt = make_warm_state();
        let t1 = Instant::now();
        for _ in 0..ITERS {
            s_opt.clear_for_recycle();
            s_opt.reset(pipe);
        }
        let opt_dt = t1.elapsed();
        black_box(&s_opt);

        eprintln!(
            "recycled_clean benchmark ({ITERS} cycles): baseline (2x clear)={:.2} us ({:.1} ns/cycle) | recycled_clean (1x clear)={:.2} us ({:.1} ns/cycle)",
            base_dt.as_secs_f64() * 1e6,
            base_dt.as_secs_f64() * 1e9 / ITERS as f64,
            opt_dt.as_secs_f64() * 1e6,
            opt_dt.as_secs_f64() * 1e9 / ITERS as f64,
        );
    }
}

fn map_hud_scissors_into(
    output: &mut Vec<RECT>,
    source: &[RECT],
    viewport: D3D12_VIEWPORT,
) {
    output.clear();
    output.extend(source.iter().map(|r| RECT {
        left: (viewport.TopLeftX + r.left as f32 * viewport.Width / 3840.0).floor() as i32,
        right: (viewport.TopLeftX + r.right as f32 * viewport.Width / 3840.0).ceil() as i32,
        top: (viewport.TopLeftY + r.top as f32 * viewport.Height / 2160.0).floor() as i32,
        bottom: (viewport.TopLeftY + r.bottom as f32 * viewport.Height / 2160.0).ceil() as i32,
    }));
}

#[cfg(test)]
mod hud_scissors_reuse_tests {
    use super::{map_hud_scissors_into, RECT};
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    #[test]
    fn reuses_capacity_and_clears_previous_scissors() {
        let source = [RECT { left: 10, top: 20, right: 30, bottom: 40 }];
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let mut output = Vec::new();

        map_hud_scissors_into(&mut output, &source, viewport);
        let capacity = output.capacity();
        assert_eq!(output.len(), 1);
        assert_eq!(
            (output[0].left, output[0].top, output[0].right, output[0].bottom),
            (5, 10, 15, 20)
        );

        map_hud_scissors_into(&mut output, &source, viewport);
        assert_eq!(output.capacity(), capacity);
        map_hud_scissors_into(&mut output, &[], viewport);
        assert!(output.is_empty());
        assert_eq!(output.capacity(), capacity);
    }
}

#[cfg(test)]
mod picks_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{HeapPass, Mutex, Picked, PickedCopy, Picks};

    /// A copy the pass brings up to date.
    impl PickedCopy for u32 {
        fn held_whole(&self) -> bool {
            false
        }

        fn held_object(&self) -> Option<&Arc<crate::bufobj::Object>> {
            None
        }

        fn card_buffer(&self) -> usize {
            0
        }
    }

    /// A copy of either kind: its number, whether the pass only has the list
    /// hold it, and the buffer object it is the copy of.
    struct Probe {
        id: u32,
        held: bool,
        object: Option<Arc<crate::bufobj::Object>>,
    }

    impl PickedCopy for Probe {
        fn held_whole(&self) -> bool {
            self.held
        }

        fn held_object(&self) -> Option<&Arc<crate::bufobj::Object>> {
            self.object.as_ref()
        }

        fn card_buffer(&self) -> usize {
            self.id as usize
        }
    }

    fn probe(id: u32, held: bool) -> Arc<Probe> {
        Arc::new(Probe { id, held, object: None })
    }

    /// A slot whose view reads `[from, to)` of `copy`.
    fn at(copy: &Arc<Probe>, from: u64, to: u64) -> Option<Picked<Probe>> {
        Some(Picked { window: false, copy: Some((copy.clone(), from, to)), watch: (from, to), entry: None })
    }

    fn ids(spans: &[(Arc<Probe>, u64, u64)]) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> = spans.iter().map(|(copy, from, to)| (copy.id, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    fn mirrored_sorted(picks: &mut Picks<Probe>) -> Vec<(u32, u64, u64)> {
        ids(&picks.mirrored_spans())
    }

    /// Which of `copies` `set` holds.
    fn holds(set: &crate::host::HeldSet<Probe>, copies: &[&Arc<Probe>]) -> Vec<bool> {
        copies.iter().map(|&copy| set.holds(Arc::as_ptr(copy) as usize)).collect()
    }

    /// The switch's words: off unset, blank, for an off word and for a word
    /// that is none, the pass's line for an on or off word alone
    /// (`larp_core::switch`'s words).
    #[test]
    fn the_held_set_switch_is_off_unless_set_to_an_on_word() {
        let read = |value: Option<&str>| super::held_set_reading(value.map(std::ffi::OsStr::new));
        for none in [None, Some(""), Some("  "), Some("maybe")] {
            assert_eq!(read(none), (false, false), "{none:?}");
        }
        for off in ["0", "off", "FALSE", " no "] {
            assert_eq!(read(Some(off)), (false, true), "{off:?}");
        }
        for on in ["1", "on", "True", "yes "] {
            assert_eq!(read(Some(on)), (true, true), "{on:?}");
        }
    }

    /// Without the switch a pass takes the snapshot of every span, held
    /// copies' too, and makes neither the mirrored snapshot nor a set; with
    /// it, the spans of the copies it brings up to date and a set of the
    /// others.
    #[test]
    fn only_the_switch_splits_a_pass_into_mirrored_spans_and_a_held_set() {
        let mut picks = Picks::<Probe>::default();
        let (m1, h1) = (probe(1, false), probe(2, true));
        picks.update(0, at(&m1, 100, 200));
        picks.update(1, at(&h1, 0, 64));
        let (spans, held) = picks.pass_copies(false);
        assert!(held.is_none());
        assert_eq!(ids(&spans), [(1u32, 100u64, 200u64), (2, 0, 64)]);
        assert!(Arc::ptr_eq(&spans, &picks.published_spans()));
        assert!(picks.kept.mirrored.is_none() && picks.kept.held_set.is_none());

        let (spans, held) = picks.pass_copies(true);
        assert_eq!(ids(&spans), [(1u32, 100u64, 200u64)]);
        let (set, made) = held.expect("a set with the switch");
        assert!(made);
        assert_eq!((set.len(), holds(&set, &[&m1, &h1])), (1, vec![false, true]));
        let (_, again) = picks.pass_copies(true);
        let (same, made) = again.expect("a set with the switch");
        assert!(Arc::ptr_eq(&set, &same));
        assert!(!made);
    }

    #[test]
    fn a_pass_splits_its_copies_into_those_it_brings_up_to_date_and_those_only_held() {
        let mut picks = Picks::<Probe>::default();
        let (m1, m2, h1, h2) = (probe(1, false), probe(2, false), probe(3, true), probe(4, true));
        // Nothing picked yet: a set of no copies, made once.
        let (none, made) = picks.held_set();
        assert_eq!((none.len(), none.is_empty(), made), (0, true, true));
        assert!(!picks.held_set().1);
        assert!(picks.mirrored_spans().is_empty());

        picks.update(0, at(&m1, 100, 200));
        picks.update(1, at(&m1, 150, 300));
        picks.update(2, at(&h1, 0, 64));
        picks.update(3, at(&h1, 32, 96));
        picks.update(4, at(&h2, 8, 16));
        picks.update(5, at(&m2, 500, 600));
        assert_eq!(mirrored_sorted(&mut picks), [(1u32, 100u64, 300u64), (2, 500, 600)]);
        let (set, made) = picks.held_set();
        assert!(made);
        assert_eq!((set.len(), set.is_empty()), (2, false));
        assert_eq!(holds(&set, &[&m1, &m2, &h1, &h2]), [false, false, true, true]);
        assert!(set.objects().is_empty());
        // (The snapshot of every span, which a pass without the switch
        // takes, has all four.)
        assert_eq!(ids(&picks.published_spans()), [(1u32, 100u64, 300u64), (2, 500, 600), (3, 0, 96), (4, 8, 16)]);
    }

    #[test]
    fn the_held_set_stands_until_a_held_copy_comes_or_goes() {
        let mut picks = Picks::<Probe>::default();
        let (m1, m2, h1, h2) = (probe(1, false), probe(2, false), probe(3, true), probe(4, true));
        picks.update(0, at(&h1, 100, 200));
        picks.update(1, at(&m1, 0, 10));
        let (first, made) = picks.held_set();
        assert!(made);
        // What leaves it as it is: another view of a held copy, the ends of
        // its span moving out and in again, and copies the pass brings up to
        // date coming, moving and going.
        picks.update(2, at(&h1, 50, 900));
        picks.update(2, at(&h1, 120, 130));
        picks.update(2, None);
        picks.update(3, at(&m2, 0, 10));
        picks.update(1, at(&m1, 0, 99));
        picks.update(1, None);
        let (same, made) = picks.held_set();
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!made);
        // A held copy comes: another set, and the one before holds what it
        // held (a list may hold it still).
        picks.update(4, at(&h2, 0, 8));
        let (second, made) = picks.held_set();
        assert!(made);
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!((second.len(), holds(&second, &[&h1, &h2, &m2])), (2, vec![true, true, false]));
        assert_eq!((first.len(), holds(&first, &[&h1, &h2])), (1, vec![true, false]));
        // A held copy goes: the next set does not hold it, and once the
        // sets made before are let go nothing does.
        picks.update(0, None);
        let (third, made) = picks.held_set();
        assert!(made);
        assert_eq!((third.len(), holds(&third, &[&h1, &h2])), (1, vec![false, true]));
        drop((first, same, second));
        assert_eq!(Arc::strong_count(&h1), 1, "the picks still own a held copy that went");
    }

    /// The snapshot of the copies a pass brings up to date is made anew when
    /// one of them comes, goes or moves an outer end. One that goes while
    /// another comes leaves as many spans as before: the snapshot is told
    /// stale by the change, never by its place or length.
    #[test]
    fn the_mirrored_snapshot_follows_every_change_of_a_mirrored_span() {
        let mut picks = Picks::<Probe>::default();
        let (m1, m2, h1) = (probe(1, false), probe(2, false), probe(3, true));
        picks.update(0, at(&m1, 100, 200));
        picks.update(1, at(&h1, 0, 64));
        let first = picks.mirrored_spans();
        assert_eq!(mirrored_sorted(&mut picks), [(1u32, 100u64, 200u64)]);
        // What leaves it standing: a held copy moving, going and coming,
        // and an inner end of a mirrored span.
        picks.update(1, at(&h1, 0, 640));
        picks.update(1, None);
        picks.update(1, at(&h1, 0, 64));
        picks.update(2, at(&m1, 120, 180));
        assert!(Arc::ptr_eq(&first, &picks.mirrored_spans()));
        drop(first);
        picks.update(0, None);
        picks.update(2, None);
        picks.update(3, at(&m2, 100, 200));
        assert_eq!(mirrored_sorted(&mut picks), [(2u32, 100u64, 200u64)]);
        assert_eq!(Arc::strong_count(&m1), 1, "the picks still own a mirrored copy that went");
        // Each outer end, out and in again.
        for (slot, now, spans) in [
            (4, at(&m2, 50, 150), [(2u32, 50u64, 200u64)]),
            (5, at(&m2, 150, 300), [(2, 50, 300)]),
            (4, None, [(2, 100, 300)]),
            (5, None, [(2, 100, 200)]),
        ] {
            let before = picks.mirrored_spans();
            picks.update(slot, now);
            assert!(!Arc::ptr_eq(&before, &picks.mirrored_spans()), "slot {slot}");
            assert_eq!(mirrored_sorted(&mut picks), spans, "slot {slot}");
        }
    }

    /// A mirrored copy that goes with no other change of the slots is not in
    /// the next snapshot, and nothing kept owns it.
    #[test]
    fn a_mirrored_copy_that_goes_alone_leaves_the_snapshot() {
        let mut picks = Picks::<Probe>::default();
        let (m1, m2, h1) = (probe(1, false), probe(2, false), probe(3, true));
        for (slot, copy) in [(0, &m1), (1, &m2), (2, &h1)] {
            picks.update(slot, at(copy, 0, 64));
        }
        assert_eq!(mirrored_sorted(&mut picks), [(1u32, 0u64, 64u64), (2, 0, 64)]);
        picks.update(1, None);
        assert_eq!(mirrored_sorted(&mut picks), [(1u32, 0u64, 64u64)]);
        assert_eq!(Arc::strong_count(&m2), 1);
        // The same slot taking a held copy in a mirrored one's place: both
        // are made anew.
        let (set, _) = picks.held_set();
        picks.update(0, at(&h1, 0, 64));
        assert!(picks.mirrored_spans().is_empty());
        assert!(Arc::ptr_eq(&set, &picks.held_set().0), "the held copy was there already");
        picks.update(2, at(&m1, 0, 64));
        picks.update(0, None);
        assert_eq!(mirrored_sorted(&mut picks), [(1u32, 0u64, 64u64)]);
        assert!(picks.held_set().0.is_empty());
    }

    /// The pass holds as a set the copies whose card buffer is the layer's,
    /// but not the fed heap's: a list notes what it reads of that heap where
    /// it holds the copy, and a set would leave the note out. A diagnostics
    /// build holds every copy alone.
    #[test]
    fn the_fed_heaps_copy_is_not_held_in_a_set() {
        let owned = crate::shadow::Shadow::test_owned(0x10_0000, 4096, false);
        let fed = crate::shadow::Shadow::test_owned(0x20_0000, 4096, true);
        assert!(owned.only_held() && fed.only_held());
        assert_eq!(owned.held_whole(), cfg!(not(feature = "diagnostics")));
        assert!(!fed.held_whole());
        assert_ne!(owned.card_buffer(), fed.card_buffer());
    }

    /// The set names each buffer object its copies are of once, and none of
    /// a copy the pass brings up to date.
    #[test]
    fn a_held_set_names_the_buffer_objects_of_its_copies_once() {
        let object =
            |start| crate::bufobj::Object::new(start, 64, 0, 0, crate::bufobj::Heap::Coherent, false, false);
        let (a, b, c) = (object(0x1000), object(0x2000), object(0x3000));
        let copy_of = |id, held, object: &Arc<crate::bufobj::Object>| {
            Arc::new(Probe { id, held, object: Some(object.clone()) })
        };
        let copies =
            [copy_of(1, true, &a), copy_of(2, true, &a), copy_of(3, true, &b), copy_of(4, false, &c), probe(5, true)];
        let mut picks = Picks::<Probe>::default();
        for (slot, copy) in (0u32..).zip(&copies) {
            picks.update(slot, at(copy, 0, 16));
        }
        let (set, _) = picks.held_set();
        assert_eq!(set.len(), 4);
        let named =
            |object: &Arc<crate::bufobj::Object>| set.objects().iter().filter(|&o| Arc::ptr_eq(o, object)).count();
        assert_eq!([named(&a), named(&b), named(&c)], [1, 1, 0]);
        assert_eq!(set.objects().len(), 2);
    }

    /// The set goes with its heap's picks, and the picks of a heap made at
    /// the same address later make a set of their own.
    #[test]
    fn a_forgotten_heaps_set_is_not_kept_for_the_next_heap_at_its_address() {
        let heap = usize::MAX - 3;
        let set_of = |heap: usize| {
            let mut guard = super::HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            guard.get_or_insert_with(Default::default).entry(heap).or_default().held_set()
        };
        let (first, made) = set_of(heap);
        assert!(made);
        assert_eq!(Arc::strong_count(&first), 2);
        let (again, made) = set_of(heap);
        assert!(!made);
        assert!(Arc::ptr_eq(&first, &again));
        drop(again);
        super::forget_heap_at(heap);
        assert_eq!(Arc::strong_count(&first), 1, "a forgotten heap's picks still own its set");
        let (next, made) = set_of(heap);
        assert!(made);
        assert!(!Arc::ptr_eq(&first, &next));
        super::forget_heap_at(heap);
    }

    fn snap_sorted(picks: &mut Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> =
            picks.published_spans().iter().map(|(s, from, to)| (**s, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    fn expected_from_slots(picks: &Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut by_id: std::collections::BTreeMap<u32, (u64, u64)> = Default::default();
        for picked in picks.slots.values() {
            if let Some((shadow, from, to)) = &picked.copy {
                by_id
                    .entry(**shadow)
                    .and_modify(|(min_f, max_t)| {
                        *min_f = (*min_f).min(*from);
                        *max_t = (*max_t).max(*to);
                    })
                    .or_insert((*from, *to));
            }
        }
        by_id.into_iter().map(|(id, (f, t))| (id, f, t)).collect()
    }

    #[test]
    fn published_spans_rebuild_keeps_map_order_after_removals() {
        let mut picks = Picks::<u32>::default();
        assert!(picks.published_spans().is_empty());
        for i in 0..128 {
            picks.update(i, Some(Picked {
                window: false, copy: Some((Arc::new(i), 4, 12)), watch: (4, 12), entry: None,
            }));
        }
        let before = picks.published_spans();
        for i in (0..128).step_by(2) {
            picks.update(i, None);
        }
        let after = picks.published_spans();
        assert_eq!(before.len(), 128);
        assert_eq!(after.len(), 64);
        for ((copy, from, to), span) in after.iter().zip(picks.spans.values()) {
            assert!(Arc::ptr_eq(copy, &span.shadow));
            assert_eq!((*from, *to), (span.min_from, span.max_to));
        }
    }

    /// cargo test --release -p larp-gpu --lib published_spans_rebuild_cost -- --ignored --nocapture
    #[test]
    #[ignore = "manual release benchmark"]
    fn published_spans_rebuild_cost() {
        let mut picks = Picks::<u32>::default();
        for i in 0..6400 {
            super::join_span(&mut picks.spans, &(Arc::new(i), 4, 12));
        }
        let mut times = Vec::new();
        for _ in 0..16 {
            let start = std::time::Instant::now();
            for _ in 0..16 {
                picks.kept.published = None;
                std::hint::black_box(picks.published_spans());
            }
            times.push(start.elapsed().as_nanos() / 16);
        }
        assert_eq!(picks.published_spans().len(), 6400);
        times.remove(0);
        times.sort_unstable();
        eprintln!("6400 spans ns min/median/max {} {} {}", times[0], times[7], times[14]);
    }

    #[test]
    fn picks_cached_spans_skip_rebuild_on_unchanged_and_interior_updates() {
        let mut picks = Picks::<u32>::default();
        let a = Arc::new(1u32);
        let b = Arc::new(2u32);

        picks.update(0, Some(Picked { window: false, copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(1, Some(Picked { window: false, copy: Some((a.clone(), 200, 400)), watch: (200, 400), entry: Some(11) }));
        picks.update(2, Some(Picked { window: false, copy: Some((b.clone(), 0, 64)), watch: (0, 64), entry: None }));

        let first = picks.published_spans();
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Identical update is a complete no-op and keeps the exact same Arc.
        picks.update(0, Some(Picked { window: false, copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(99, None);
        let second = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &second));

        // Interior range change inside [100, 500) does not invalidate the cached snapshot.
        picks.update(1, Some(Picked { window: false, copy: Some((a.clone(), 250, 350)), watch: (250, 350), entry: Some(11) }));
        let third = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &third));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));

        // Expanding the outer bound invalidates and updates the snapshot.
        picks.update(1, Some(Picked { window: false, copy: Some((a.clone(), 50, 600)), watch: (50, 600), entry: Some(11) }));
        let fourth = picks.published_spans();
        assert!(!Arc::ptr_eq(&first, &fourth));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 50, 600), (2, 0, 64)]);

        // Removing the outer-bound slot shrinks the span back to slot 0's [100, 500).
        picks.update(1, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        // Removing the last slot of copy `b` removes `b` from the snapshot.
        picks.update(2, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500)]);
        assert_eq!(picks.views, 1);

        // Removing the last remaining slot yields an empty snapshot.
        picks.update(0, None);
        assert_eq!(snap_sorted(&mut picks), Vec::<(u32, u64, u64)>::new());
        assert_eq!(picks.views, 0);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn picks_cached_spans_match_recomputation_across_churn() {
        let mut picks = Picks::<u32>::default();
        let copies: Vec<Arc<u32>> = (0..8u32).map(Arc::new).collect();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 32
        };

        for _ in 0..2_000 {
            let slot = (next() % 64) as u32;
            let op = next() % 5;
            let now = if op == 0 {
                None
            } else if op == 1 {
                Some(Picked { window: false, copy: None, watch: (0x1000, 0x2000), entry: Some(slot % 16) })
            } else {
                let c = &copies[(next() % copies.len() as u64) as usize];
                let from = (next() % 16) * 64;
                let len = ((next() % 16) + 1) * 64;
                Some(Picked {
                    window: false,
                    copy: Some((c.clone(), from, from + len)),
                    watch: (from, from + len),
                    entry: (next() % 2 == 0).then_some(slot % 16),
                })
            };
            picks.update(slot, now);
            assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        }
    }

    #[test]
    fn invalidating_spans_releases_the_cache_reference_but_preserves_active_readers() {
        let mut picks = Picks::<u32>::default();
        let copy = Arc::new(1);
        let weak = Arc::downgrade(&copy);
        picks.update(0, Some(Picked { window: false, copy: Some((copy, 10, 20)), watch: (10, 20), entry: None }));

        let reader = picks.published_spans();
        picks.update(0, None);
        assert_eq!(*reader[0].0, 1);
        drop(reader);
        assert_eq!(weak.strong_count(), 0, "the invalidated cache still owns the removed copy");
    }

    #[test]
    fn heap_pass_eight_thread_burst_admits_exactly_one_without_blocking_siblings() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        const THREADS: usize = 8;
        let claimed = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));
        let start = Arc::new(Barrier::new(THREADS));
        let winners = Arc::new(AtomicUsize::new(0));
        let skipped = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let claimed = Arc::clone(&claimed);
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let start = Arc::clone(&start);
            let winners = Arc::clone(&winners);
            let skipped = Arc::clone(&skipped);
            handles.push(std::thread::spawn(move || {
                start.wait();
                if let Some(pass) = HeapPass::begin(&claimed, &completed, &lock, 42) {
                    winners.fetch_add(1, Ordering::Relaxed);
                    // Hold `WHOLE_PASS` until every same-frame sibling has already
                    // returned `None`; if any sibling blocked on `lock`, this
                    // loop would never terminate.
                    while skipped.load(Ordering::Acquire) < THREADS - 1 {
                        std::thread::yield_now();
                    }
                    assert_eq!(claimed.load(Ordering::Acquire), 43);
                    assert_eq!(completed.load(Ordering::Acquire), 0);
                    pass.finish();
                } else {
                    skipped.fetch_add(1, Ordering::Release);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert_eq!(skipped.load(Ordering::Relaxed), THREADS - 1);
        assert_eq!(claimed.load(Ordering::Acquire), 43);
        assert_eq!(completed.load(Ordering::Acquire), 43);
    }

    #[test]
    fn heap_pass_serializes_overlapping_different_frames_and_skips_stale() {
        use std::sync::atomic::AtomicBool;

        let claimed = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));
        let lock = Arc::new(Mutex::new(()));

        let pass10 = HeapPass::begin(&claimed, &completed, &lock, 10).unwrap();
        assert_eq!(claimed.load(Ordering::Acquire), 11);
        assert_eq!(completed.load(Ordering::Acquire), 0);

        // Next frame's first recorder claims frame 11 and serializes behind
        // frame 10 on `WHOLE_PASS`.
        let t2_entered = Arc::new(AtomicBool::new(false));
        let t2 = {
            let claimed = Arc::clone(&claimed);
            let completed = Arc::clone(&completed);
            let lock = Arc::clone(&lock);
            let t2_entered = Arc::clone(&t2_entered);
            std::thread::spawn(move || {
                let pass11 = HeapPass::begin(&claimed, &completed, &lock, 11).unwrap();
                assert_eq!(completed.load(Ordering::Acquire), 11);
                t2_entered.store(true, Ordering::Release);
                pass11.finish();
            })
        };

        while claimed.load(Ordering::Acquire) < 12 {
            std::thread::yield_now();
        }
        // While frame 10 still holds `WHOLE_PASS` and frame 11's winner waits
        // on it, sibling recorders for both frames return immediately.
        assert!(HeapPass::begin(&claimed, &completed, &lock, 10).is_none());
        assert!(HeapPass::begin(&claimed, &completed, &lock, 11).is_none());
        assert!(!t2_entered.load(Ordering::Acquire));

        pass10.finish();
        t2.join().unwrap();
        assert!(t2_entered.load(Ordering::Acquire));
        assert_eq!(completed.load(Ordering::Acquire), 12);

        // If a delayed earlier frame reaches `lock` after a strictly newer
        // frame already completed, it is skipped without regressing `completed`.
        let stale_claimed = AtomicU64::new(10);
        let stale_completed = AtomicU64::new(12);
        let stale_lock = Mutex::new(());
        assert!(HeapPass::begin(&stale_claimed, &stale_completed, &stale_lock, 10).is_none());
        assert_eq!(stale_completed.load(Ordering::Acquire), 12);
    }

    fn run_heap_pass(claimed: &AtomicU64, completed: &AtomicU64, lock: &Mutex<()>, frame: u64) -> bool {
        let Some(pass) = HeapPass::begin(claimed, completed, lock, frame) else { return false };
        pass.finish();
        true
    }

    #[test]
    fn heap_pass_completed_winner_does_not_wait_for_later_owner() {
        use std::{sync::mpsc::channel, time::Duration};

        for (old, done) in [(7, 7), (7, 8), (u64::MAX, u64::MAX)] {
            let completed = AtomicU64::new(done);
            let lock = Mutex::new(());
            let owner = lock.lock().unwrap();
            std::thread::scope(|scope| {
                let (send, receive) = channel();
                let completed_ref = &completed;
                let lock_ref = &lock;
                let worker = scope.spawn(move || {
                    // Simulate the winner resuming *after* its successful
                    // claim, with the old stamp now covered by completion.
                    send.send(HeapPass::after_claim(completed_ref, lock_ref, old).is_none()).unwrap();
                });
                let while_held = receive.recv_timeout(Duration::from_secs(5));
                // Always release and join before asserting, even for the old
                // unconditional lock implementation.
                drop(owner);
                worker.join().unwrap();
                assert_eq!(while_held.ok(), Some(true));
                assert_eq!(completed.load(Ordering::Acquire), done);
            });
        }
    }

    #[test]
    fn heap_pass_frame_gate_rejects_out_of_order_and_duplicate_frames() {
        let claimed = AtomicU64::new(0);
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> =
            frames.iter().map(|&f| run_heap_pass(&claimed, &completed, &lock, f)).collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(claimed.load(Ordering::Relaxed), 13);
        assert_eq!(completed.load(Ordering::Relaxed), 13);

        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 2));
        assert_eq!(claimed.load(Ordering::Acquire), u64::MAX - 1);
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX - 1);
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 1));
        assert_eq!(claimed.load(Ordering::Acquire), u64::MAX);
        assert_eq!(completed.load(Ordering::Acquire), u64::MAX);
        assert!(!run_heap_pass(&claimed, &completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&claimed, &completed, &lock, 0));
    }

    #[test]
    fn heap_pass_fast_path_and_gate_agree_at_saturation() {
        let claimed = AtomicU64::new(0);
        let completed = AtomicU64::new(0);
        let lock = Mutex::new(());
        let fast_path = |frame: u64| claimed.load(Ordering::Acquire) >= frame.saturating_add(1);

        assert!(!fast_path(u64::MAX - 2));
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX - 2));
        assert!(fast_path(u64::MAX - 2));

        // Both recorders miss the fast path. By the time the earlier frame
        // tries to claim, the later frame has already claimed and finished.
        assert!(!fast_path(u64::MAX - 1));
        assert!(!fast_path(u64::MAX));
        assert!(run_heap_pass(&claimed, &completed, &lock, u64::MAX));
        assert!(!run_heap_pass(&claimed, &completed, &lock, u64::MAX - 1));

        assert!(fast_path(u64::MAX - 2));
        assert!(fast_path(u64::MAX - 1));
        assert!(fast_path(u64::MAX));
    }

    #[test]
    fn picked_same_and_unheard_check_slot_fields() {
        let a1 = Arc::new(1u32);
        let a2 = Arc::new(1u32);
        let base = Picked { window: false, copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let identical = Picked { window: false, copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_entry = Picked { window: false, copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(8) };
        let diff_watch = Picked { window: false, copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x3000), entry: Some(7) };
        let diff_arc = Picked { window: false, copy: Some((a2, 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_range = Picked { window: false, copy: Some((a1.clone(), 100, 256)), watch: (0x1000, 0x2000), entry: Some(7) };
        let no_copy = Picked { window: false, copy: None, watch: (0x1000, 0x2000), entry: Some(7) };

        assert!(base.same(&identical));
        assert!(!base.same(&diff_entry));
        assert!(!base.same(&diff_watch));
        assert!(!base.same(&diff_arc));
        assert!(!base.same(&diff_range));
        assert!(!base.same(&no_copy));

        let mut picks = Picks::<u32>::default();
        picks.update(3, Some(base));

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&identical)), None);
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_arc)), Some(3));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_range)), Some(4));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&no_copy)), Some(1));
            assert_eq!(Picks::unheard(picks.slots.get(&3), false, None), Some(0));
            assert_eq!(Picks::unheard(None, true, Some(&identical)), Some(2));
        }

        let snap = picks.published_spans();
        picks.update(3, Some(identical));
        assert!(Arc::ptr_eq(&snap, &picks.published_spans()));
        picks.update(3, Some(diff_entry));
        assert!(!picks.by_entry.contains(&(7, 3)));
        assert!(picks.by_entry.contains(&(8, 3)));
        let snap = picks.published_spans();
        picks.update(3, Some(diff_range));
        assert!(!Arc::ptr_eq(&snap, &picks.published_spans()));
    }

    fn watching(watch: (u64, u64), window: bool) -> Option<Picked<u32>> {
        Some(Picked { window, copy: None, watch, entry: None })
    }

    /// The slots a pass names, in order; a slot named twice stays twice.
    fn named(picks: &Picks<u32>, ranges: &[(u64, u64)], taken: &[(u64, u64)]) -> Vec<u32> {
        let mut slots = Vec::new();
        let changes = crate::descriptor::stage::Changes { ranges: ranges.to_vec(), taken: taken.to_vec() };
        picks.name_changed(&mut slots, changes);
        slots.sort_unstable();
        slots
    }

    /// Watches no change of the test meets, of the sizes the test's watches
    /// have, in so many blocks that a change is looked up and not every watch
    /// looked at. Slots from `DECOY` on.
    fn add_decoys(picks: &mut Picks<u32>, sizes: &[u64], window: bool) {
        for i in 0..1_024u32 {
            let start = DECOYS_AT + u64::from(i) * 0x1_0000;
            picks.update(DECOY + i, watching((start, start + sizes[i as usize % sizes.len()]), window));
        }
    }
    const DECOY: u32 = 100_000;
    const DECOYS_AT: u64 = 1 << 40;

    #[test]
    fn name_changed_names_overlaps_and_neither_neighbours_nor_decoys() {
        let mut picks = Picks::<u32>::default();
        add_decoys(&mut picks, &[0x100, 0x1000, 0x10_0000], false);
        for (slot, watch) in [
            (1, (0x1000, 0x2000)),
            (2, (0x1000, 0x2000)),
            (3, (0x2000, 0x3000)),
            (4, (0x1f00, 0x2000)),
            (5, (0x0, 0x10_0000)),
            (6, (0x20_0000, 0x20_0100)),
        ] {
            picks.update(slot, watching(watch, false));
        }
        // An overlap of one byte at either end, and changes that only touch.
        assert_eq!(named(&picks, &[(0x1fff, 0x2000)], &[]), [1, 2, 4, 5]);
        assert_eq!(named(&picks, &[(0x2000, 0x2001)], &[]), [3, 5]);
        assert_eq!(named(&picks, &[(0x3000, 0x4000)], &[]), [5]);
        assert_eq!(named(&picks, &[(0x10_0000, 0x20_0000)], &[]), [0u32; 0]);
        // Inside a watch, around several, and two that meet the same watch.
        assert_eq!(named(&picks, &[(0x1800, 0x1801)], &[]), [1, 2, 5]);
        assert_eq!(named(&picks, &[(0x0, 0x20_0001)], &[]), [1, 2, 3, 4, 5, 6]);
        assert_eq!(named(&picks, &[(0x2800, 0x2900), (0x1000, 0x1100)], &[]), [1, 2, 3, 5]);
        // A decoy answers for itself, so the lookups above did not pass by
        // finding nothing there.
        assert_eq!(named(&picks, &[(DECOYS_AT, DECOYS_AT + 1)], &[]), [DECOY]);
        assert_eq!(named(&picks, &[], &[]), [0u32; 0]);
    }

    #[test]
    fn name_changed_follows_a_slot_to_its_new_watch() {
        let mut picks = Picks::<u32>::default();
        let (old, new) = ((0x1000, 0x2000), (0x8000, 0xc000));
        picks.update(1, watching(old, false));
        picks.update(2, watching(old, false));
        assert_eq!(named(&picks, &[old], &[]), [1, 2]);
        picks.update(1, watching(new, false));
        assert_eq!(named(&picks, &[old], &[]), [2]);
        assert_eq!(named(&picks, &[new], &[]), [1]);
        // The same range, now as a window: a take beside it names it.
        let beside = (0x10_0000, 0x10_0001);
        assert_eq!(named(&picks, &[beside], &[beside]), [0u32; 0]);
        picks.update(1, watching(new, true));
        assert_eq!(named(&picks, &[beside], &[beside]), [1]);
        assert_eq!(named(&picks, &[new], &[]), [1]);
        picks.update(1, None);
        picks.update(2, None);
        assert_eq!(named(&picks, &[old, new, beside], &[beside]), [0u32; 0]);
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn name_changed_reaches_both_ends_of_the_address_space() {
        for decoys in [false, true] {
            let mut picks = Picks::<u32>::default();
            if decoys {
                add_decoys(&mut picks, &[1, 0x10], false);
                add_decoys(&mut picks, &[1, 0x10], true);
            }
            picks.update(1, watching((0, 0x10), false));
            picks.update(2, watching((u64::MAX - 0x10, u64::MAX), false));
            picks.update(3, watching((u64::MAX - 1, u64::MAX), false));
            picks.update(4, watching((0, u64::MAX), false));
            picks.update(5, watching((u64::MAX - 0x10, u64::MAX), true));
            // What a view whose end saturates at its own start watches.
            picks.update(6, watching((u64::MAX, u64::MAX), true));
            assert_eq!(named(&picks, &[(0, 1)], &[]), [1, 4]);
            assert_eq!(named(&picks, &[(u64::MAX - 1, u64::MAX)], &[]), [2, 3, 4, 5]);
            assert_eq!(named(&picks, &[(u64::MAX - 0x20, u64::MAX - 0x10)], &[]), [4]);
            // A take elsewhere in the last window names the window alone.
            let take = (u64::MAX - 0x1000, u64::MAX - 0xfff);
            assert_eq!(named(&picks, &[take], &[take]), [4, 5, 6]);
        }
    }

    #[test]
    fn several_takes_around_one_window_name_its_slot_once() {
        const MIB: u64 = 1 << 20;
        let mut picks = Picks::<u32>::default();
        add_decoys(&mut picks, &[0x1000], true);
        // In the window 4..8 MiB, over the edge at 8 MiB, and in the next.
        picks.update(1, watching((5 * MIB, 5 * MIB + 0x1000), true));
        picks.update(2, watching((8 * MIB - 0x800, 8 * MIB + 0x800), true));
        picks.update(3, watching((13 * MIB, 13 * MIB + 0x1000), true));
        picks.update(4, watching((5 * MIB, 5 * MIB + 0x1000), false));
        let takes = [(4 * MIB, 4 * MIB + 1), (6 * MIB, 6 * MIB + 1), (9 * MIB, 9 * MIB + 1)];
        assert_eq!(named(&picks, &takes, &takes), [1, 2]);
        // Named by a write to its own bytes as well: still once.
        let write = (5 * MIB, 5 * MIB + 1);
        assert_eq!(named(&picks, &[takes[0], write, takes[1]], &takes[..2]), [1, 2, 4]);
        // The bytes that end one window and begin the next.
        assert_eq!(named(&picks, &[(4 * MIB - 1, 4 * MIB)], &[(4 * MIB - 1, 4 * MIB)]), [0u32; 0]);
        assert_eq!(named(&picks, &[(12 * MIB, 12 * MIB + 1)], &[(12 * MIB, 12 * MIB + 1)]), [3]);
    }

    /// Against the contract spelled out per watch: a change shares a byte
    /// with it, or, for a window, a take shares one with the 4 MiB blocks it
    /// lies in. Few and many changes, so that both the lookups and the walk
    /// over a whole level are met.
    #[test]
    fn name_changed_agrees_with_a_look_at_every_watch_across_churn() {
        const BLOCK: u64 = 4 << 20;
        let mut state: u64 = 0x0dd0_5eed_1234_5678;
        let mut next = |below: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 32) % below
        };
        let meet = |a: (u64, u64), b: (u64, u64)| a.0 < b.1 && b.0 < a.1;
        let mut picks = Picks::<u32>::default();
        let (mut hits, mut taken_hits) = (0, 0);
        for round in 0..200 {
            for _ in 0..200 {
                let slot = next(4_000) as u32;
                let now = if next(8) == 0 {
                    None
                } else {
                    let start = next(1 << 22) * 0x100;
                    let len = (next(0x100) + 1) << next(14);
                    watching((start, start + len), next(3) == 0)
                };
                picks.update(slot, now);
            }
            let count = if round % 4 == 0 { 400 } else { 1 + next(4) };
            let mut ranges = Vec::new();
            let mut taken = Vec::new();
            for _ in 0..count {
                let start = next(1 << 22) * 0x100;
                let range = (start, start + ((next(0x100) + 1) << next(10)));
                ranges.push(range);
                if next(4) == 0 {
                    taken.push(range);
                }
            }
            let mut expected = Vec::new();
            for (&slot, pick) in &picks.slots {
                let (start, end) = pick.watch;
                let blocks = (start / BLOCK * BLOCK, end.div_ceil(BLOCK) * BLOCK);
                let written = ranges.iter().any(|&r| meet(r, pick.watch));
                let beside = pick.window && taken.iter().any(|&r| meet(r, blocks));
                hits += u32::from(written);
                taken_hits += u32::from(beside && !written);
                if written || beside {
                    expected.push(slot);
                }
            }
            expected.sort_unstable();
            assert_eq!(named(&picks, &ranges, &taken), expected, "round {round}: {count} changes");
        }
        assert!(hits > 0 && taken_hits > 0, "the changes met nothing: {hits} written, {taken_hits} beside a take");
    }

    /// What every index of `picks` holds, in order.
    type Held = (
        Vec<(u32, u32)>,
        [Vec<(u64, u64, u32)>; 2],
        std::collections::BTreeMap<u32, (Vec<(u64, u32)>, Vec<(u64, u32)>, u64, u64)>,
        u32,
    );

    fn held(picks: &Picks<u32>) -> Held {
        let watches = [&picks.by_watch.exact, &picks.by_watch.windows].map(|by_size| {
            let mut all: Vec<_> = by_size.0.iter().flat_map(|blocks| blocks.values().flatten()).copied().collect();
            all.sort_unstable();
            all
        });
        let ends = |ends: &std::collections::BTreeMap<u64, u32>| ends.iter().map(|(&at, &n)| (at, n)).collect();
        let spans = picks
            .spans
            .values()
            .map(|span| {
                let (from, to) = match &span.counts {
                    super::SpanCounts::Same(n) => (vec![(span.min_from, *n)], vec![(span.max_to, *n)]),
                    super::SpanCounts::Distinct { starts, ends: last } => (ends(starts), ends(last)),
                };
                (*span.shadow, (from, to, span.min_from, span.max_to))
            })
            .collect();
        (picks.by_entry.iter().copied().collect(), watches, spans, picks.views)
    }

    /// What the indexes must hold, worked out from the slots alone.
    fn held_by_slots(picks: &Picks<u32>) -> Held {
        let mut by_entry = Vec::new();
        let mut watches = [Vec::new(), Vec::new()];
        let mut reads: std::collections::BTreeMap<u32, [Vec<u64>; 2]> = Default::default();
        let mut views = 0;
        for (&slot, pick) in &picks.slots {
            by_entry.extend(pick.entry.map(|entry| (entry, slot)));
            watches[usize::from(pick.window)].push((pick.watch.0, pick.watch.1, slot));
            if let Some((shadow, from, to)) = &pick.copy {
                let [froms, tos] = reads.entry(**shadow).or_default();
                froms.push(*from);
                tos.push(*to);
                views += 1;
            }
        }
        by_entry.sort_unstable();
        watches.iter_mut().for_each(|all| all.sort_unstable());
        let counted = |mut ends: Vec<u64>| {
            ends.sort_unstable();
            ends.chunk_by(|a, b| a == b).map(|same| (same[0], same.len() as u32)).collect::<Vec<_>>()
        };
        let spans = reads
            .into_iter()
            .map(|(copy, [froms, tos])| {
                let (first, last) = (*froms.iter().min().unwrap(), *tos.iter().max().unwrap());
                (copy, (counted(froms), counted(tos), first, last))
            })
            .collect();
        (by_entry, watches, spans, views)
    }

    #[test]
    fn span_counts_keep_duplicates_when_one_endpoint_changes() {
        use super::{Change, SpanCounts, Spans, join_span, leave_span};

        let mut spans = Spans::default();
        let view = (Arc::new(1u32), 8, 24);
        let key = Arc::as_ptr(&view.0) as usize;
        assert!(join_span(&mut spans, &view) != Change::Nothing);
        assert!(join_span(&mut spans, &view) == Change::Nothing);
        assert!(matches!(spans[&key].counts, SpanCounts::Same(2)));
        let inner = (view.0.clone(), 12, 24);
        assert!(join_span(&mut spans, &inner) == Change::Nothing);
        assert!(leave_span(&mut spans, &view) == Change::Nothing);
        assert_eq!(spans[&key].covers(), (8, 24));
        assert!(leave_span(&mut spans, &view) != Change::Nothing);
        assert_eq!(spans[&key].covers(), (12, 24));
        assert!(leave_span(&mut spans, &inner) != Change::Nothing);
        assert!(spans.is_empty());
        assert!(join_span(&mut spans, &inner) != Change::Nothing);
        assert!(leave_span(&mut spans, &inner) != Change::Nothing);
        assert!(spans.is_empty());
    }

    // cargo test --release -p larp-gpu --lib span_counts_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn span_counts_cost() {
        let owners = (0..6400u32).map(Arc::new).collect::<Vec<_>>();
        for (views, repeat) in [(1, false), (4, true), (2, false), (12, false)] {
            let mut times = Vec::with_capacity(15);
            for pass in 0..16 {
                let start = std::time::Instant::now();
                let mut spans = super::Spans::with_capacity_and_hasher(owners.len(), Default::default());
                for i in 0..views {
                    let from = if repeat { 0 } else { i };
                    for owner in &owners {
                        super::join_span(&mut spans, &(owner.clone(), from, from + 64));
                    }
                }
                drop(std::hint::black_box(spans));
                if pass != 0 {
                    times.push(start.elapsed());
                }
            }
            times.sort_unstable();
            eprintln!("{views} views repeat={repeat} min/median/max {:?} {:?} {:?}", times[0], times[7], times[14]);
        }
    }

    #[test]
    fn update_with_the_same_pick_leaves_every_index_and_the_snapshot_alone() {
        let mut picks = Picks::<u32>::default();
        let (a, b) = (Arc::new(1), Arc::new(2));
        let pick = |copy: &Arc<u32>| Picked {
            window: true,
            copy: Some((copy.clone(), 0x1000, 0x1800)),
            watch: (0x1000, 0x2000),
            entry: Some(9),
        };
        picks.update(3, Some(pick(&a)));
        picks.update(4, Some(Picked { window: false, copy: None, watch: (0x1000, 0x2000), entry: Some(9) }));
        let (before, snapshot, owners) = (held(&picks), picks.published_spans(), Arc::strong_count(&a));
        picks.update(3, Some(pick(&a)));
        assert_eq!(held(&picks), before);
        assert!(Arc::ptr_eq(&snapshot, &picks.published_spans()));
        assert_eq!(Arc::strong_count(&a), owners, "the pick offered again must not be kept as well");
        // The control: the same pick of another copy is a change.
        picks.update(3, Some(pick(&b)));
        assert_ne!(held(&picks), before);
        assert_eq!(*picks.published_spans()[0].0, 2);
    }

    #[test]
    fn update_lets_go_of_what_the_slot_showed_before() {
        let mut picks = Picks::<u32>::default();
        let old = Arc::new(1);
        let gone = Arc::downgrade(&old);
        let (old_watch, new_watch) = ((0x1000, 0x2000), (0x9000, 0xa000));
        picks.update(3, Some(Picked { window: true, copy: Some((old, 0x1000, 0x1100)), watch: old_watch, entry: Some(5) }));
        let _ = picks.published_spans();

        // Another copy of the same memory for the same record: the slot keeps
        // its places by entry and watch, and the copy before goes at once.
        let new = Arc::new(2);
        picks.update(3, Some(Picked { window: true, copy: Some((new.clone(), 0x1000, 0x1100)), watch: old_watch, entry: Some(5) }));
        assert_eq!(gone.strong_count(), 0);
        assert_eq!(snap_sorted(&mut picks), [(2, 0x1000, 0x1100)]);
        assert_eq!(named(&picks, &[old_watch], &[]), [3]);
        assert!(picks.by_entry.contains(&(5, 3)));

        // Another record: nothing names the slot by the one before.
        picks.update(3, Some(Picked { window: false, copy: Some((new, 0x9000, 0x9100)), watch: new_watch, entry: Some(6) }));
        assert_eq!(named(&picks, &[old_watch], &[]), [0u32; 0]);
        assert_eq!(named(&picks, &[new_watch], &[]), [3]);
        assert!(picks.by_entry.iter().eq([&(6, 3)]));
        assert_eq!(snap_sorted(&mut picks), [(2, 0x9000, 0x9100)]);
        assert_eq!(picks.views, 1);
    }

    /// Any part of a pick changed alone or with others leaves the indexes
    /// holding what the slots say.
    #[test]
    fn update_keeps_every_index_to_what_the_slots_hold_across_partial_changes() {
        let copies: Vec<Arc<u32>> = (0..6u32).map(Arc::new).collect();
        let mut state: u64 = 0xfeed_beef_0bad_cafe;
        let mut next = |below: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 32) % below
        };
        let mut picks = Picks::<u32>::default();
        for step in 0..4_000 {
            let slot = next(48) as u32;
            // From the slot's pick, so that single parts change too.
            let mut now = picks.slots.get(&slot).map_or(
                Picked { window: false, copy: None, watch: (0x1000, 0x2000), entry: None },
                |was| Picked { window: was.window, copy: was.copy.clone(), watch: was.watch, entry: was.entry },
            );
            let parts = next(32);
            if parts & 1 != 0 {
                now.window = !now.window;
            }
            if parts & 2 != 0 {
                let start = next(8) * 0x1000;
                now.watch = (start, start + ((next(4) + 1) << next(14)));
            }
            if parts & 4 != 0 {
                now.entry = (next(3) != 0).then(|| next(12) as u32);
            }
            if parts & 8 != 0 {
                let from = next(8) * 0x40;
                now.copy = (next(4) != 0)
                    .then(|| (copies[next(6) as usize].clone(), from, from + (next(4) + 1) * 0x40));
            }
            if parts & 16 != 0
                && let Some((_, from, to)) = &mut now.copy
            {
                *from = next(8) * 0x40;
                *to = *from + (next(4) + 1) * 0x40;
            }
            picks.update(slot, (next(10) != 0).then_some(now));
            assert_eq!(held(&picks), held_by_slots(&picks), "step {step}: slot {slot}, parts {parts:#b}");
            assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks), "step {step}");
        }
    }

    #[ignore = "microbenchmark"]
    #[test]
    fn bench_published_spans_vs_rebuild() {
        const SLOTS: u32 = 80_000;
        const COPIES: usize = 6_400;
        const PASSES: usize = 100;
        const UNCHANGED_UPDATES: usize = 1_000;

        let copies: Vec<Arc<u32>> = (0..COPIES as u32).map(Arc::new).collect();
        let mut picks = Picks::<u32>::default();
        for slot in 0..SLOTS {
            let copy_idx = (slot as usize) % COPIES;
            let slot_in_copy = u64::from(slot / COPIES as u32);
            let from = slot_in_copy * 256;
            let to = from + 1024;
            let watch_base = (copy_idx as u64) * 0x1_0000;
            picks.update(
                slot,
                Some(Picked {
                    window: false,
                    copy: Some((copies[copy_idx].clone(), from, to)),
                    watch: (watch_base, watch_base + 0x1_0000),
                    entry: Some(slot),
                }),
            );
        }
        let _ = picks.published_spans();

        let start_naive = std::time::Instant::now();
        for _ in 0..PASSES {
            let rebuilt: Vec<(Arc<u32>, u64, u64)> = picks
                .spans
                .values()
                .filter_map(|span| {
                    let (from, to) = match &span.counts {
                        super::SpanCounts::Same(_) => span.covers(),
                        super::SpanCounts::Distinct { starts, ends } => (*starts.keys().next()?, *ends.keys().next_back()?),
                    };
                    Some((span.shadow.clone(), from, to))
                })
                .collect();
            std::hint::black_box(&rebuilt);
        }
        let naive_spans_us = start_naive.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_cached = std::time::Instant::now();
        for _ in 0..PASSES {
            let cached = picks.published_spans();
            std::hint::black_box(&cached);
        }
        let cached_spans_us = start_cached.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_take_put = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                let took = picks.take(slot);
                std::hint::black_box(&took);
                picks.put(
                    slot,
                    Picked {
                        window: false,
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    },
                );
            }
        }
        let take_put_us = start_take_put.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let before_snap = picks.published_spans();
        let start_update_noop = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                picks.update(
                    slot,
                    Some(Picked {
                        window: false,
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    }),
                );
            }
        }
        let update_noop_us = start_update_noop.elapsed().as_secs_f64() * 1e6 / PASSES as f64;
        assert!(Arc::ptr_eq(&before_snap, &picks.published_spans()));

        println!(
            "bench_published_spans_vs_rebuild (80k slots, 6.4k copies, {PASSES} passes): naive_spans={naive_spans_us:.2} us/pass, cached_spans={cached_spans_us:.2} us/pass, take_put_1k={take_put_us:.2} us/pass, update_noop_1k={update_noop_us:.2} us/pass"
        );
    }
}

#[cfg(test)]
mod table_word_tests {
    use super::{
        PACKED_SHIFT_MASK, PACKED_SLOT_MASK, has_packed_shift, pack_shift_into_word, strip_table_word_shift,
        strip_table_words_shifts, table_word_slot,
    };

    #[test]
    fn pack_table_word_packs_raw_shifts_and_preserves_heap_words() {
        let slot = 0x000A_BCDE;

        // Raw buffer view shifts {0, 4, 8, 12} pack into bits 28..29.
        assert_eq!(pack_shift_into_word(slot, 0), slot);
        assert_eq!(pack_shift_into_word(slot, 4), slot | (1 << 28));
        assert_eq!(pack_shift_into_word(slot, 8), slot | (2 << 28));
        assert_eq!(pack_shift_into_word(slot, 12), slot | (3 << 28));

        for shift in [0u32, 4, 8, 12] {
            let packed = pack_shift_into_word(slot, shift);
            assert_eq!(packed & larp_shader::emit::BYTES_IN_HEAP, 0);
            assert_eq!(packed & (1 << 30), 0);
            assert_eq!(table_word_slot(packed), slot);
            assert_eq!(((packed & PACKED_SHIFT_MASK) >> 28) << 2, shift);
            // Idempotent when re-packed with the same shift.
            assert_eq!(pack_shift_into_word(packed, shift), packed);
        }

        // Never pack RTAS SHIFT_STRUCTURE (0x80), shifts > 12, or unaligned shifts.
        for shift in [1u32, 2, 3, 5, 6, 7, 9, 10, 11, 13, 16, 20, larp_shader::emit::SHIFT_STRUCTURE, 255, 260] {
            let packed = pack_shift_into_word(slot, shift);
            assert_eq!(packed, slot, "unexpected shift bits packed for shift {shift}");
            assert_eq!(packed & PACKED_SHIFT_MASK, 0);
            assert_eq!(table_word_slot(packed), slot);
        }

        // BYTES_IN_HEAP / CONSTANTS_IN_HEAP words must NEVER be altered, even when bits 28..29 are set in units.
        let heap_word = larp_shader::emit::BYTES_IN_HEAP | 0x3234_5678;
        assert_eq!(pack_shift_into_word(heap_word, 0), heap_word);
        assert_eq!(pack_shift_into_word(heap_word, 4), heap_word);
        assert_eq!(pack_shift_into_word(heap_word, 8), heap_word);
        assert_eq!(pack_shift_into_word(heap_word, 12), heap_word);
        assert_eq!(strip_table_word_shift(heap_word), heap_word);

        // Replacement-shader stripping clears bits 28..29 on slots only, leaving BYTES_IN_HEAP intact.
        let mut table = vec![
            pack_shift_into_word(123, 0),
            pack_shift_into_word(456, 4),
            pack_shift_into_word(789, 8),
            pack_shift_into_word(999_999, 12),
            heap_word,
        ];
        assert!(has_packed_shift(&table));
        strip_table_words_shifts(&mut table);
        assert!(!has_packed_shift(&table));
        assert_eq!(table, vec![123, 456, 789, 999_999, heap_word]);
        assert_eq!(table[3] & PACKED_SLOT_MASK, 999_999);

        // A table containing only shift-0 slots and BYTES_IN_HEAP words reports no packed shifts.
        assert!(!has_packed_shift(&[0, 123, 999_999, heap_word]));
    }
}

/// Why a draw (or a mesh dispatch, `mesh`) cannot run with a host pipeline
/// that is (compute, mesh, completes rectangles); `None` if it can.
/// `indexed_rectangles`: the draw's topology is rectangles with an index
/// buffer. Those are drawn by the rectangle geometry stage alone (nothing
/// expands them on the CPU), so they are rejected before binding or marking
/// targets written.
fn unfit((compute, is_mesh, rects): (bool, bool, bool), mesh: bool, indexed_rectangles: bool) -> Option<Lost> {
    if compute || is_mesh != mesh {
        Some(Lost::OtherKind)
    } else if indexed_rectangles && !mesh && !rects {
        Some(Lost::Rectangles)
    } else {
        None
    }
}

#[test]
fn a_draw_its_pipeline_does_not_fit_is_not_said_to_be_unbound() {
    let (plain, compute, meshes, rects) =
        ((false, false, false), (true, false, false), (false, true, false), (false, false, true));
    assert_eq!(unfit(plain, false, false), None);
    assert_eq!(unfit(compute, false, false), Some(Lost::OtherKind));
    assert_eq!(unfit(meshes, false, true), Some(Lost::OtherKind));
    assert_eq!(unfit(plain, true, false), Some(Lost::OtherKind));
    assert_eq!(unfit(meshes, true, true), None);
    assert_eq!(unfit(plain, false, true), Some(Lost::Rectangles));
    assert_eq!(unfit(rects, false, true), None);
}

#[cfg(any(test, feature = "diagnostics"))]
fn dropped_root_heading(groups: Option<[u32; 3]>) -> String {
    groups.map_or_else(
        || "  its roots (indirect):".to_owned(),
        |[x, y, z]| format!("  its roots ({x}x{y}x{z}):"),
    )
}

#[test]
fn indirect_root_heading_does_not_invent_a_grid() {
    assert_eq!(dropped_root_heading(None), "  its roots (indirect):");
    assert_eq!(
        dropped_root_heading(Some([2, 0, 1])),
        "  its roots (2x0x1):"
    );
}

#[cfg(all(test, feature = "diagnostics"))]
#[test]
#[ignore = "set LARP_CAPTURE to a fresh directory and LARP_CAPTURE_FRAMES=1; run in isolation"]
fn indirect_compute_drop_records_the_list_and_its_roots() {
    let folder = crate::capture::folder().expect("set LARP_CAPTURE");
    let path = folder.join("frame-1-ops.txt");
    assert!(!path.exists(), "use a fresh capture directory");
    let list = crate::host::host()
        .expect("D3D12 device")
        .new_list()
        .unwrap();
    let mut state = State::default();
    state.compute = vec![Root::Table(0x1234), Root::Constants(vec![0xbeef])];
    // No pipeline set: neither command can run. Only dispatch uses compute roots.
    assert!(state.execute_indirect(&list, (0, 16, 1), 0, None) == Prepare::Dropped);
    assert!(state.execute_indirect(&list, (2, 12, 1), 0, None) == Prepare::Dropped);
    let capture = std::fs::read_to_string(path).unwrap();
    let roots: Vec<_> = capture
        .lines()
        .filter(|line| line.contains("its roots"))
        .collect();
    assert_eq!(roots.len(), 1, "{capture}");
    assert!(roots[0].contains("its roots (indirect): 0=table 0x1234 1=constants [beef]"));
    assert!(
        roots[0].contains(&format!("{:#x}", &list as *const _ as usize)),
        "{capture}"
    );
}

#[cfg(test)]
mod draw_bind_tests {
    use super::{Built, LASTS_SHIFT, Lasts, OWED};

    #[test]
    fn counts_stale_tracks_resolved_lasts_and_ignores_owed_entries() {
        let mut b = Built {
            words: vec![0; 4],
            entries: vec![
                0 | ((Lasts::List as u32) << LASTS_SHIFT),
                1 | OWED | ((Lasts::Counts as u32) << LASTS_SHIFT),
                2 | OWED | ((Lasts::Opening as u32) << LASTS_SHIFT),
            ],
            ..Default::default()
        };
        b.owe();
        assert_eq!(b.owed, 2);
        assert!(!b.counts_stale(true, true), "already-OWED counts/opening entries need no rescan");
        #[cfg(debug_assertions)]
        b.assert_owing_matches_rescan();

        // Resolving slot 1 (`Lasts::Counts`) enables `counts_stale(true, false)` only.
        b.entries[1] = 1 | ((Lasts::Counts as u32) << LASTS_SHIFT);
        b.owed -= 1;
        b.owing[0] &= !(1 << 1);
        b.note_resolved_lasts(Lasts::Counts);
        assert!(b.counts_stale(true, false));
        assert!(!b.counts_stale(false, true));
        #[cfg(debug_assertions)]
        b.assert_owing_matches_rescan();

        // Resolving slot 2 (`Lasts::Opening`) with slot 1 made OWED enables `opened` only.
        b.entries[1] |= OWED;
        b.entries[2] = 2 | ((Lasts::Opening as u32) << LASTS_SHIFT);
        b.owe();
        assert_eq!(b.owed, 1);
        assert!(!b.counts_stale(true, false));
        assert!(b.counts_stale(false, true));
        #[cfg(debug_assertions)]
        b.assert_owing_matches_rescan();

        // Resolving slot 1 again enables both `emptied` and `opened`.
        b.entries[1] = 1 | ((Lasts::Counts as u32) << LASTS_SHIFT);
        b.owed -= 1;
        b.owing[0] &= !(1 << 1);
        b.note_resolved_lasts(Lasts::Counts);
        assert!(b.counts_stale(true, false));
        assert!(b.counts_stale(false, true));
        #[cfg(debug_assertions)]
        b.assert_owing_matches_rescan();

        b.reuse();
        assert!(!b.counts_stale(true, true));
    }

    #[test]
    fn reads_owed_detects_disjoint_and_overlapping_bits_and_picks() {
        let mut b = Built {
            words: vec![0; 130],
            entries: vec![
                3 | OWED,
                65 | OWED,
            ],
            ..Default::default()
        };
        b.owe();
        assert_eq!(b.owed, 2);
        assert!(!b.reads_owed(&[], &[]));
        assert!(!b.reads_owed(&[1 << 2, 1 << 0], &[0, 64, 66]));
        assert!(b.reads_owed(&[1 << 3, 0], &[]), "low word bit 3 overlaps");
        assert!(b.reads_owed(&[0, 1 << (65 - 64)], &[]), "high word bit 65 overlaps");
        assert!(b.reads_owed(&[0, 0], &[65]), "pick slot 65 overlaps");
        assert!(b.reads_owed(&[0], &[65]), "shorter read bits still checks all picks");
    }

    #[test]
    fn invalidate_counts_fast_path_matches_full_rescan_across_all_combinations() {
        let make = || {
            let mut b = Built {
                words: vec![0; 8],
                entries: vec![
                    0 | ((Lasts::List as u32) << LASTS_SHIFT),
                    1 | ((Lasts::Counts as u32) << LASTS_SHIFT),
                    2 | OWED | ((Lasts::Counts as u32) << LASTS_SHIFT),
                    3 | ((Lasts::Opening as u32) << LASTS_SHIFT),
                    4 | OWED | ((Lasts::Opening as u32) << LASTS_SHIFT),
                ],
                ..Default::default()
            };
            b.owe();
            b
        };
        for resolved_counts in [false, true] {
            for resolved_opening in [false, true] {
                for emptied in [false, true] {
                    for opened in [false, true] {
                        let mut fast = make();
                        let mut full = make();
                        if !resolved_counts {
                            fast.entries[1] |= OWED;
                            full.entries[1] |= OWED;
                        }
                        if !resolved_opening {
                            fast.entries[3] |= OWED;
                            full.entries[3] |= OWED;
                        }
                        fast.owe();
                        full.owe();

                        let ran_fast = fast.invalidate_counts(emptied, opened, false, true);
                        full.invalidate_counts(emptied, opened, false, false);
                        assert_eq!(fast.entries, full.entries);
                        assert_eq!(fast.owed, full.owed);
                        assert_eq!(fast.owing, full.owing);
                        assert_eq!(
                            ran_fast,
                            (emptied && resolved_counts) || (opened && resolved_opening)
                        );
                        #[cfg(debug_assertions)]
                        {
                            fast.assert_owing_matches_rescan();
                            full.assert_owing_matches_rescan();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn duplicate_slot_build_resolve_invalidate_read_matches_full_rescan() {
        // Case 1: two OWED entries sharing slot 1; resolving the last leaves entry 0 OWED.
        // Changing `opened` when entry 1 has `Lasts::Counts` must force rescan so read sees slot 1 owed.
        let run_case = |entries: Vec<u32>, resolve_lasts: Lasts, fast_path: bool| {
            let mut b = Built {
                words: vec![0; 4],
                at: vec![0; 4],
                entries,
                ..Default::default()
            };
            b.rebuild_entries(|built, i, e| {
                let k = (e & 0xFFFF) as usize;
                built.set_slot_index(k, i, false);
                Some(e)
            })
            .unwrap();
            assert_eq!(b.at[1], 2);
            b.apply_resolved(1, resolve_lasts);
            assert!(
                !b.reads_owed(&[1 << 1], &[]),
                "clearing shared owing bit after resolving last entry matches work() loop"
            );
            b.invalidate_counts(false, true, false, fast_path);
            (
                b.entries.clone(),
                b.owed,
                b.owing.clone(),
                b.reads_owed(&[1 << 1], &[]),
            )
        };

        let fast_both_owed = run_case(vec![1 | OWED, 1 | OWED], Lasts::Counts, true);
        let full_both_owed = run_case(vec![1 | OWED, 1 | OWED], Lasts::Counts, false);
        assert_eq!(fast_both_owed, full_both_owed);
        assert_eq!(fast_both_owed.1, 1);
        assert!(
            fast_both_owed.3,
            "duplicate owed slot must remain readable as owed (Worked) after invalidate"
        );

        // Case 2: one OWED entry + one non-OWED Lasts::List entry sharing slot 1 (`HAS_DUP_OWED == 0`);
        // `has_dups` triggers rescan so entry 0's owed bit is restored cleanly.
        let fast_mixed = run_case(
            vec![1 | OWED, 1 | ((Lasts::List as u32) << LASTS_SHIFT)],
            Lasts::List,
            true,
        );
        let full_mixed = run_case(
            vec![1 | OWED, 1 | ((Lasts::List as u32) << LASTS_SHIFT)],
            Lasts::List,
            false,
        );
        assert_eq!(fast_mixed, full_mixed);
        assert_eq!(fast_mixed.1, 1);
        assert!(
            fast_mixed.3,
            "mixed duplicate slot caught by `has_dups` must restore owed bit on invalidate"
        );
    }
}

#[cfg(test)]
mod dense_user_data_tests {
    //! The host sets each user-data dword where the translation reads it
    //! (`UserData::index`): under `LARP_USER_DATA_DENSE` that is its place in the
    //! order the program first reads them, not the console's. A bind
    //! (`State::bind`, for draws, mesh draws, dispatches and indirect
    //! dispatches) writes every dword at its index; these pin the other writers.
    use larp_shader::emit::{HostShader, USER_GROUP_BASE, UserData};
    use larp_shader::{HwStage, RootType};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
        D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
    };

    /// A compute translation whose user data are `user_data`.
    fn compute(user_data: Vec<UserData>) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted_srvs: Vec::new(),
        }
    }

    fn user(index: u32, root: RootType, slot: u8, dword: u32) -> UserData {
        UserData { index, slot, root, dword }
    }

    #[test]
    fn a_split_dispatch_sets_the_group_base_where_the_translation_reads_it() {
        // The parts of a large dispatch, direct or indirect (`indirect::execute_split`), set
        // the group base at `group_base`'s dword. The console layout puts it after the
        // layout's own dwords (12 here); the dense one at its first read, here before the
        // root constant at user data 6.
        let base = RootType::Other(USER_GROUP_BASE);
        let console = compute(vec![user(6, RootType::Constants, 0, 6), user(12, base, 0, 0)]);
        assert_eq!(crate::pipeline::host::group_base_in(Some((2, console.user_data_dwords())), &console), Some((2, 12)));
        let dense = compute(vec![user(1, RootType::Constants, 0, 6), user(0, base, 0, 0)]);
        assert_eq!(dense.user_data_dwords(), 4);
        assert_eq!(crate::pipeline::host::group_base_in(Some((2, 4)), &dense), Some((2, 0)));
        // A program that reads no group base, or no user data: no part sets one.
        let none = compute(vec![user(0, RootType::Constants, 0, 6)]);
        assert_eq!(crate::pipeline::host::group_base_in(Some((2, 4)), &none), None);
        assert_eq!(crate::pipeline::host::group_base_in(None, &dense), None);
        // A fallback/replacement can move the group-base word within the same root parameter.
        let relocated = compute(vec![user(0, RootType::Constants, 0, 6), user(3, base, 0, 0)]);
        assert_eq!(crate::pipeline::host::group_base_in(Some((2, 4)), &relocated), Some((2, 3)));
    }

    #[test]
    fn a_list_word_is_what_the_program_would_read_from_the_list() {
        // The lists a bind built, at their places in `t<SLOT_TABLES>`: table 1's three words
        // from word 2, table 4's one at word 5. A table's base dword is its list's byte offset
        // (`made`), and a program reads entry `e` of it at `(base + 32 * e) >> 5`.
        let built = [0xdead, 0xdead, 10, 11, 12, 40];
        let lists: [(u8, &[u32]); 2] = [(1, &built[2..5]), (4, &built[5..6])];
        for (slot, base, entries) in [(1u8, 2 * 32, 3), (4, 5 * 32, 1)] {
            for entry in 0..entries {
                let read = built[((base + 32 * entry) >> 5) as usize];
                assert_eq!(super::list_word(&lists, slot, entry), Some(read), "table {slot}, entry {entry}");
            }
        }
        // Past its list, or a table the bind built no list for: none (the bind then gives
        // the title's null view, `State::table_word`).
        assert_eq!(super::list_word(&lists, 4, 1), None);
        assert_eq!(super::list_word(&lists, 2, 0), None);
    }

    #[test]
    fn indirect_commands_set_no_root_constants() {
        // Each command signature the host makes (`execute_indirect`, and the parts of a split
        // dispatch) holds the draw or dispatch alone, so a command never sets a user-data
        // dword: the ones the bind set, at the translation's places, hold for each.
        for (kind, wanted) in [
            (0, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW),
            (1, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED),
            (2, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH),
            (10, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH),
        ] {
            assert_eq!(super::signature_arguments(kind).map(|a| a.Type), [wanted], "kind {kind}");
        }
    }

    #[test]
    fn root_uav_store_evicts_uploaded_copy_and_rebuilds_cached_read_only_slot() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum CopyKind {
            Uploaded,
            Mirror,
        }
        let backing = Box::new([0u8; 64]);
        let start = std::ptr::from_ref(&*backing) as usize;
        let addr = start as u64;
        let guard = crate::bufobj::TestUploaded::register(start, backing.len());
        assert!(crate::bufobj::in_one(start, backing.len()));

        let mut cache = crate::host::FastMap::default();
        let mut next_slot = 0u32;
        let mut bind = |writes: bool| {
            super::resolve_root_uav_slot(
                &mut cache,
                (1usize, addr, 0u64),
                Some(addr),
                writes,
                |s| *s == CopyKind::Uploaded,
                || {
                    let kind = if crate::bufobj::in_one(start, 1) {
                        CopyKind::Uploaded
                    } else {
                        CopyKind::Mirror
                    };
                    let slot = next_slot;
                    next_slot += 1;
                    Some((slot, Some(kind)))
                },
            )
            .expect("slot built")
        };

        // First read-only bind caches slot 0 pointing at the uploaded copy.
        assert_eq!(bind(false), (0, Some((addr, CopyKind::Uploaded))));
        assert!(crate::bufobj::in_one(start, 1));
        assert_eq!(bind(false), (0, Some((addr, CopyKind::Uploaded))));

        // First store evicts the uploaded object and rebuilds into slot 1 referencing the mirror.
        assert_eq!(bind(true), (1, Some((addr, CopyKind::Mirror))));
        assert!(!crate::bufobj::in_one(start, 1));

        // Subsequent stores reuse the writable mirror slot 1.
        assert_eq!(bind(true), (1, Some((addr, CopyKind::Mirror))));
        assert_eq!(next_slot, 2);
        drop(guard);
        assert!(crate::bufobj::at(start).is_none());
    }

    #[test]
    fn fast_bind_slot_reuses_unchanged_state_and_invalidates_on_mutations() {
        // The key has counts of the whole process: another test may raise one between two looks.
        crate::host::alone_in_process::alone(
            module_path!(),
            "fast_bind_slot_reuses_unchanged_state_and_invalidates_on_mutations",
            &[],
            || {
                use super::{HostList, State, This};
                let mut state = State::default();
                let (list, _log) = crate::host::pix_test_support::mock_host_list();
                let (other_list, _other_log) = crate::host::pix_test_support::mock_host_list();
                let pso = 0x1000usize;
                let root = 0x2000usize;

                let seed = |state: &mut State, list: &HostList, compute: bool, persistent: &[(u32, u64)]| {
                    state.host_pipeline = pso;
                    state.host_roots[usize::from(compute)] = root;
                    state.host_heaps = state.heaps;
                    let key = state.fast_bind_key(list, pso, root);
                    let mut p = smallvec::SmallVec::new();
                    p.extend_from_slice(persistent);
                    state.fast_bind[usize::from(compute)].record(key, p);
                };
                let is_hit = |state: &State, list: &HostList, compute: bool, writes_fn: &dyn Fn(u32) -> u64| {
                    let idx = usize::from(compute);
                    let candidate = state.fast_bind_key(list, pso, root);
                    state.host_pipeline == pso
                        && state.host_roots[idx] == root
                        && state.host_heaps == state.heaps
                        && state.fast_bind[idx].matches(&candidate, writes_fn)
                };

                // 1. Clean reuse when state is unchanged.
                seed(&mut state, &list, false, &[(7, 42)]);
                assert!(is_hit(&state, &list, false, &|i| if i == 7 { 42 } else { 0 }));

                // 2. Persistent table write count change invalidates immediately.
                assert!(!is_hit(&state, &list, false, &|i| if i == 7 { 43 } else { 0 }));

                // 3. Root constant mutation invalidates graphics only (compute stays clean).
                seed(&mut state, &list, false, &[]);
                seed(&mut state, &list, true, &[]);
                state.set_constants(false, 0, &[1, 2, 3], 0);
                assert!(!is_hit(&state, &list, false, &|_| 0));
                assert!(is_hit(&state, &list, true, &|_| 0));

                // 4. Root table / SlotTable transient fill mutation invalidates.
                seed(&mut state, &list, false, &[]);
                state.set_table_noted(false, 1, 0xDEAD_0000, Some(0x1234));
                assert!(!is_hit(&state, &list, false, &|_| 0));

                // 5. Root view mutation invalidates.
                seed(&mut state, &list, true, &[]);
                state.set_view(true, 2, 0xBEEF_0000, 256);
                assert!(!is_hit(&state, &list, true, &|_| 0));

                // 6. Pipeline change invalidates both stages.
                seed(&mut state, &list, false, &[]);
                seed(&mut state, &list, true, &[]);
                state.set_pipeline(0x3000 as This);
                assert!(!is_hit(&state, &list, false, &|_| 0));
                assert!(!is_hit(&state, &list, true, &|_| 0));

                // 7. Descriptor heap change invalidates both stages.
                seed(&mut state, &list, false, &[]);
                seed(&mut state, &list, true, &[]);
                state.set_heaps(&[]);
                assert!(!is_hit(&state, &list, false, &|_| 0));
                assert!(!is_hit(&state, &list, true, &|_| 0));

                // 8. pass_state_left -> set_again invalidates.
                seed(&mut state, &list, false, &[]);
                list.internal_pass_bound();
                assert!(list.pass_state_left());
                state.set_again(&list);
                assert!(!is_hit(&state, &list, false, &|_| 0));

                // 9. guest_boundary() bumps list refresh_epoch and invalidates without touching State.
                seed(&mut state, &list, false, &[]);
                assert!(is_hit(&state, &list, false, &|_| 0));
                list.guest_boundary();
                assert!(!is_hit(&state, &list, false, &|_| 0));

                // 10. Switching to another HostList (different list_id) invalidates.
                seed(&mut state, &list, false, &[]);
                assert!(!is_hit(&state, &other_list, false, &|_| 0));

                // 11. tables_done() and clear() invalidate.
                seed(&mut state, &list, false, &[]);
                state.tables_done();
                assert!(!is_hit(&state, &list, false, &|_| 0));

                seed(&mut state, &list, false, &[]);
                state.clear();
                assert!(!is_hit(&state, &list, false, &|_| 0));

                // 12. SlotTable fill_gen bump alone (even if dirty were false) invalidates via key.
                seed(&mut state, &list, false, &[]);
                state.next_table_fill_gen += 1;
                assert!(!is_hit(&state, &list, false, &|_| 0));
            },
        );
    }
}

/// What a full bind does besides setting arguments, and the bind shortcut
/// (`LARP_FAST_BIND_DIRTY`) must not skip: each of these is an event after
/// which `State::bind` on main works again for the same bindings.
#[cfg(test)]
mod fast_bind_gap_tests {
    use super::{HostList, State};

    const PSO: usize = 0x1000;
    const ROOT: usize = 0x2000;

    /// As a completed eligible bind leaves the slot.
    fn seed(state: &mut State, list: &HostList, compute: bool) {
        state.host_pipeline = PSO;
        state.host_roots[usize::from(compute)] = ROOT;
        state.host_heaps = state.heaps;
        let key = state.fast_bind_key(list, PSO, ROOT);
        state.fast_bind[usize::from(compute)].record(key, smallvec::SmallVec::new());
    }

    /// The condition `State::bind` returns early on.
    fn is_hit(state: &State, list: &HostList, compute: bool) -> bool {
        let idx = usize::from(compute);
        let candidate = state.fast_bind_key(list, PSO, ROOT);
        state.host_pipeline == PSO
            && state.host_roots[idx] == ROOT
            && state.host_heaps == state.heaps
            && state.fast_bind[idx].matches(&candidate, |_| 0)
    }

    /// A texture of the list goes from a read to a write (a copy into it, a
    /// clear, a target, unordered access) between two binds of the same
    /// bindings: `Seen::textures_now` empties the texture bits, `State::stand`
    /// owes every texture entry again and the full bind notes the read again
    /// (`HostList::uses`). The shortcut must not answer for that bind.
    #[test]
    fn a_texture_written_in_the_list_ends_the_shortcut() {
        // The key has counts of the whole process: another test may raise one between two looks.
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_texture_written_in_the_list_ends_the_shortcut",
            &[],
            || {
                const UNORDERED_ACCESS: u32 = 0x8;
                let (list, _log) = crate::host::pix_test_support::mock_host_list();
                let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
                let mut state = State::default();
                for compute in [false, true] {
                    // The bind's read of the texture, then the bind is recorded.
                    list.uses(std::ptr::null(), &texture, list.shader_read_state());
                    seed(&mut state, &list, compute);
                    assert!(is_hit(&state, &list, compute));
                    let writes = list.texture_writes();
                    assert!(list.uses(std::ptr::null(), &texture, UNORDERED_ACCESS));
                    assert_ne!(list.texture_writes(), writes, "the write after a read is counted");
                    assert!(
                        !is_hit(&state, &list, compute),
                        "a texture of the list was written since the bind: main makes its textures readable again"
                    );
                }
            },
        );
    }

    /// A buffer or global barrier, or a shader's declared buffer write, ends
    /// the list's repeated reads (`HostList::read_key`): `Seen::textures_now`
    /// drops the placed views marked ready and the full bind resolves them
    /// again. The shortcut must not answer for that bind.
    #[test]
    fn a_barrier_or_declared_write_ends_the_shortcut() {
        // The key has counts of the whole process: another test may raise one between two looks.
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_barrier_or_declared_write_ends_the_shortcut",
            &[],
            || {
                let (list, _log) = crate::host::pix_test_support::mock_host_list();
                let mut state = State::default();
                for compute in [false, true] {
                    seed(&mut state, &list, compute);
                    assert!(is_hit(&state, &list, compute));
                    let key = list.read_key();
                    list.noted_barrier();
                    assert_ne!(list.read_key(), key);
                    assert!(!is_hit(&state, &list, compute), "the list's repeated reads ended since the bind");

                    seed(&mut state, &list, compute);
                    let key = list.read_key();
                    list.invalidate_reads();
                    assert_ne!(list.read_key(), key);
                    assert!(!is_hit(&state, &list, compute), "a shader write was declared since the bind");
                }
            },
        );
    }

    /// A staged slot that may have moved (`stage::moved`, another count than
    /// `stage::seq`): `State::stand` takes every entry of a standing list
    /// again. The shortcut must not answer for that bind.
    #[test]
    fn a_staged_slot_moved_ends_the_shortcut() {
        // The key has counts of the whole process: another test may raise one between two looks.
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_staged_slot_moved_ends_the_shortcut",
            &[],
            || {
                let (list, _log) = crate::host::pix_test_support::mock_host_list();
                let mut state = State::default();
                for compute in [false, true] {
                    seed(&mut state, &list, compute);
                    assert!(is_hit(&state, &list, compute));
                    let moved = crate::descriptor::stage::moved();
                    crate::descriptor::stage::moved_for_test();
                    assert_ne!(crate::descriptor::stage::moved(), moved);
                    assert!(!is_hit(&state, &list, compute), "a staged slot may have moved since the bind");
                }
            },
        );
    }

    /// A root UAV of the title's: every full bind asks its refresh and, for
    /// a program that stores, declares the shader's write for the copy back
    /// (`State::root_uav`, `Shadow::gpu_writes`: not deduplicated in the
    /// list). A stage with one cannot be answered by the shortcut.
    #[test]
    fn a_stage_with_a_title_root_uav_is_left_out() {
        for stores in [false, true] {
            let stage =
                crate::pipeline::test_stage_with_root_uavs("00000000000fb1d0", vec![(3, 1)], stores);
            assert!(
                !super::fast_bind_stage_eligible(&stage),
                "a title root UAV (stores: {stores}) is bound with work at every bind"
            );
        }
        // Without one the same stage has nothing a bind works for.
        let plain = crate::pipeline::test_stage_with_root_uavs("00000000000fb1d1", Vec::new(), false);
        assert!(super::fast_bind_stage_eligible(&plain));
    }
}

/// The shortcut asks the lists what `State::stand` would ask them, and a
/// whole bind on mock lists: answered while nothing moved, full again after.
#[cfg(test)]
mod fast_bind_idle_tests {
    use super::{Built, Counts, FastBindMiss, OWED, State, This};

    fn standing(now: Counts) -> Built {
        let mut built = Built { made: true, part: 4, list: 9, live: 2, heap: 0x7000, writes: 11, counts: now, ..Default::default() };
        built.words = vec![0; 70];
        // Slot 65 owes its work (as unordered access to a texture does at
        // every bind: `readable` has no steady answer for it), slot 2 does not.
        built.entries = vec![65 | OWED, 2];
        built.owe();
        assert_eq!(built.owed, 1);
        built
    }

    #[test]
    fn a_list_is_idle_only_as_stand_would_find_it() {
        let now = Counts { moved: 3, buffers: 1, textures: 5, placed: 1, objects: 1 };
        let built = standing(now);
        let stands = built.stands_at(false, 4, 9, 2, 0x7000, 11);
        assert!(stands);
        // The stage reads slot 2 alone: nothing owed by what it reads.
        assert!(built.idle_for(stands, now, &[1 << 2], &[]));
        // It names the owed slot, or picks it: the full bind works for it.
        assert!(!built.idle_for(stands, now, &[1 << 2, 1 << 1], &[]));
        assert!(!built.idle_for(stands, now, &[1 << 2], &[65]));
        // A count moved since the list was walked: a texture written, a
        // placed view expired, a staged slot moved, a buffer object opened.
        for moved in [
            Counts { textures: 6, ..now },
            Counts { placed: 2, ..now },
            Counts { moved: 4, ..now },
            Counts { buffers: 2, ..now },
            Counts { objects: 2, ..now },
        ] {
            assert!(!built.idle_for(stands, moved, &[1 << 2], &[]));
        }
        // Not where `stand` is asked for it: the persistent table was written
        // (the count read under the guard), another part, list, serial or heap,
        // a stage that stores after one that did not.
        assert!(!built.stands_at(false, 4, 9, 2, 0x7000, 12));
        assert!(!built.stands_at(false, 5, 9, 2, 0x7000, 11));
        assert!(!built.stands_at(false, 4, 8, 2, 0x7000, 11));
        assert!(!built.stands_at(false, 4, 9, 3, 0x7000, 11));
        assert!(!built.stands_at(false, 4, 9, 2, 0x7008, 11));
        assert!(!built.stands_at(true, 4, 9, 2, 0x7000, 11));
        assert!(!built.idle_for(false, now, &[1 << 2], &[]));
        // With no entry owed there is nothing to ask of the stage's reads.
        let mut none = standing(now);
        none.entries = vec![65, 2];
        none.owe();
        assert!(none.idle_for(stands, now, &[1 << 2, 1 << 1], &[65]));
    }

    /// A root SRV at a null address reads zeros as the title asked and its
    /// bind can be kept, as a root CBV's there; one at memory with no host
    /// copy is tried again at the next bind.
    #[test]
    fn a_null_root_srv_can_keep_a_bind_and_an_unresolved_one_cannot() {
        use super::root_srv_for_fast_bind;
        let mut eligible = true;
        assert_eq!(root_srv_for_fast_bind(0, None, &mut eligible), None);
        assert_eq!(root_srv_for_fast_bind(0xFFF0, None, &mut eligible), None);
        assert!(eligible, "a null address is an answer");
        assert_eq!(root_srv_for_fast_bind(0x4000_0000, Some(0x2000), &mut eligible), Some(0x2000));
        assert!(eligible);
        assert_eq!(root_srv_for_fast_bind(0x4000_0000, None, &mut eligible), None);
        assert!(!eligible, "zeros for memory that has an address are no answer");
        // What another root already ended stays ended.
        assert_eq!(root_srv_for_fast_bind(0, None, &mut eligible), None);
        assert!(!eligible);
    }

    /// A resolved address may be kept; the zero fallback or a failed
    /// preferred upload must not hide a successful retry on the same key.
    #[test]
    fn unresolved_root_or_failed_upload_cannot_keep_a_bind() {
        use super::{FastBindKey, FastBindSlot, resolved_for_fast_bind, root_source};
        const ZERO: u64 = 0x1000;
        const REAL: u64 = 0x2000;
        let key = FastBindKey::default();
        for (upload_failed, fallback_resolves) in [(false, false), (true, false), (true, true)] {
            let mut slot = FastBindSlot::default();
            let mut eligible = true;
            // A preferred upload allocation failed. An ordinary CBV
            // lookup may succeed after it; a root SRV can read zeros.
            if upload_failed {
                let failed = resolved_for_fast_bind(None::<u64>, &mut eligible);
                assert_eq!(failed, None);
            }
            let resolved = resolved_for_fast_bind(fallback_resolves.then_some(REAL), &mut eligible);
            assert_eq!(root_source(resolved, || Some(ZERO)), Some(if fallback_resolves { REAL } else { ZERO }));
            if eligible {
                slot.record(key.clone(), smallvec::SmallVec::new());
            }
            assert!(!slot.matches(&key, |_| 0), "the next identical bind must retry");

            let mut eligible = true;
            let resolved = resolved_for_fast_bind(Some(REAL), &mut eligible);
            assert_eq!(root_source(resolved, || Some(ZERO)), Some(REAL));
            assert!(eligible);
            slot.record(key.clone(), smallvec::SmallVec::new());
            assert!(slot.matches(&key, |_| 0), "a resolved binding can stand");
        }
        let mut off = false;
        assert_eq!(resolved_for_fast_bind(Some(REAL), &mut off), Some(REAL));
        assert!(!off);
    }

    /// A compute pipeline that reads one root constant, bound on a mock list.
    fn bound(
        hash: &str,
    ) -> (Box<crate::pipeline::Pipeline>, crate::host::HostList, crate::host::pix_test_support::MockListLog, State) {
        let pipeline = crate::pipeline::test_ready_pipeline(true, hash, 1);
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        let mut state = State::default();
        state.set_pipeline(std::ptr::from_ref(&*pipeline) as This);
        state.set_constants(true, 0, &[7], 0);
        (pipeline, list, log, state)
    }

    fn miss(state: &mut State, list: &crate::host::HostList, p: &crate::pipeline::host::HostPipeline) -> Option<FastBindMiss> {
        use windows::core::Interface;
        let key = state.fast_bind_key(list, p.pso.as_raw() as usize, p.root.as_raw() as usize);
        state.fast_bind_miss(list, p, true, &key)
    }

    #[test]
    fn a_bind_is_answered_until_the_title_sets_something_or_a_count_moves() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_bind_is_answered_until_the_title_sets_something_or_a_count_moves",
            &[("LARP_FAST_BIND_DIRTY", "1")],
            || {
                const UNORDERED_ACCESS: u32 = 0x8;
                let (pipeline, list, _log, mut state) = bound("00000000000fb1d2");
                let p = crate::pipeline::host_pipeline(std::ptr::from_ref(&*pipeline) as This).expect("a ready pipeline");
                let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
                list.uses(std::ptr::null(), &texture, list.shader_read_state());
                // Nothing kept before the first bind.
                assert_eq!(miss(&mut state, &list, p), Some(FastBindMiss::Set));
                assert!(state.bind(&list, p, true));
                assert_eq!(miss(&mut state, &list, p), None);
                assert!(state.bind(&list, p, true));
                assert_eq!(miss(&mut state, &list, p), None);
                // A texture of the list written: the next bind is a full one, and is kept again.
                assert!(list.uses(std::ptr::null(), &texture, UNORDERED_ACCESS));
                assert_eq!(miss(&mut state, &list, p), Some(FastBindMiss::Counts));
                assert!(state.bind(&list, p, true));
                assert_eq!(miss(&mut state, &list, p), None);
                // The list's root arguments lost to a pass of the layer's.
                state.host_compute_lost();
                assert_eq!(miss(&mut state, &list, p), Some(FastBindMiss::Set));
                assert!(state.bind(&list, p, true));
                assert_eq!(miss(&mut state, &list, p), None);
                // The title sets a constant.
                state.set_constants(true, 0, &[8], 0);
                assert_eq!(miss(&mut state, &list, p), Some(FastBindMiss::Set));
                assert!(state.bind(&list, p, true));
                assert_eq!(miss(&mut state, &list, p), None);
                // Another host list.
                let (other, _other_log) = crate::host::pix_test_support::mock_host_list();
                assert_eq!(miss(&mut state, &other, p), Some(FastBindMiss::Counts));
            },
        );
    }

    #[test]
    fn switched_off_no_bind_is_kept() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "switched_off_no_bind_is_kept",
            &[("LARP_FAST_BIND_DIRTY", "0")],
            || {
                let (pipeline, list, _log, mut state) = bound("00000000000fb1d3");
                let p = crate::pipeline::host_pipeline(std::ptr::from_ref(&*pipeline) as This).expect("a ready pipeline");
                assert!(state.bind(&list, p, true));
                assert!(state.bind(&list, p, true));
                assert!(state.fast_bind[1].key.is_none() && state.fast_bind[0].key.is_none());
            },
        );
    }
}
