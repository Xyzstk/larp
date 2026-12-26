//! Query heaps, and the title's occlusion queries on the host GPU.
//!
//! A title heap keeps one answer per query ([`Answers`]). The title's
//! occlusion queries run as host queries in segments ([`OnList`]): at every
//! title Begin or End the host query open on the host list is ended, and if
//! title queries are still open a new one is begun, so at most one host
//! occlusion query is active at a time although the title nests them
//! (Vulkan forbids two active queries of one type). Each segment's count is
//! added to every title query that was open for it when the list has run;
//! the title's `ResolveQueryData` stores the answers into its buffer when
//! the resolving list has run (`crate::list` `resolve_queries`).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// D3D12 query types.
pub(crate) const OCCLUSION: u32 = 0;
pub(crate) const BINARY_OCCLUSION: u32 = 1;
pub(crate) const TIMESTAMP: u32 = 2;
pub(crate) const PIPELINE_STATISTICS: u32 = 3;
/// D3D12's occlusion heap type.
const HEAP_OCCLUSION: u32 = 0;

/// The answer of an occlusion query the host did not count: a million
/// samples, visible to every test.
pub(crate) const OLD: u64 = 1 << 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

/// A heap's answers, one per query: the answer, then (diagnostics) a word
/// that is not 0 from the recording of the query's End until the list that
/// ended it has run. Held by the heap and by every host list whose steps
/// name them, until it is reset.
pub(crate) struct Answers {
    words: Box<[[AtomicU64; 2]]>,
}

impl Answers {
    pub(crate) fn answer(&self, index: u32) -> usize {
        std::ptr::from_ref(&self.words[index as usize][0]) as usize
    }
    #[cfg(feature = "diagnostics")]
    fn pending(&self, index: u32) -> &AtomicU64 {
        &self.words[index as usize][1]
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
    answers: Arc<Answers>,
}

/// Our query heap behind `this`, if it is one.
fn heap<'a>(this: This) -> Option<&'a Heap> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes an object of ours; its table says which.
    let ours = unsafe { &*this }.table() == FUNCTIONS.0.as_ptr();
    // SAFETY: a heap of ours.
    ours.then(|| unsafe { &*this.cast::<Heap>() })
}

/// The occlusion heap behind `this` and query `index` in it, if the layer
/// answers it (an occlusion heap, `index` in it).
fn occlusion<'a>(this: This, index: u32) -> Option<&'a Heap> {
    let heap = heap(this).filter(|h| h.desc.kind == HEAP_OCCLUSION)?;
    if index >= heap.desc.count {
        count(C_BEYOND, 1);
        return None;
    }
    Some(heap)
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap: created");
    let words = (0..desc.count).map(|_| [AtomicU64::new(OLD), AtomicU64::new(0)]).collect();
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        answers: Arc::new(Answers { words }),
    });
    object::hand_out(QUERY_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

/// The title's `ResolveQueryData(heap, OCCLUSION, first, n)` with the
/// queries answered: the heap's answers (to be held by the resolving list)
/// and the address of each answer of `first..first + n` that is in the heap
/// (the rest are not resolved, counted). `None`: not one the layer answers.
pub(crate) fn resolved(
    this: This,
    kind: u32,
    first: u32,
    n: u32,
) -> Option<(Arc<Answers>, std::ops::Range<u32>)> {
    count(C_RESOLVES + type_place(kind), 1);
    count(C_RESOLVED + type_place(kind), u64::from(n));
    if kind != OCCLUSION {
        return None;
    }
    let heap = heap(this).filter(|h| h.desc.kind == HEAP_OCCLUSION)?;
    let (at, beyond) = resolved_range(heap.desc.count, first, n);
    count(C_RESOLVED_BEYOND, u64::from(beyond));
    Some((heap.answers.clone(), at))
}

fn resolved_range(count: u32, first: u32, n: u32) -> (std::ops::Range<u32>, u32) {
    let end = first.saturating_add(n);
    let inside = end.min(count);
    (first..inside, end - inside.max(first))
}

/// The answer at `at` (one of [`Answers`]), as the resolving list's landing
/// stores it into the title's buffer (`crate::queue::Written::Answer`);
/// counted by value (diagnostics).
pub(crate) fn landed(at: usize) -> u64 {
    // SAFETY: an answer of a heap the resolving list holds.
    let value = unsafe { &*(at as *const AtomicU64) }.load(Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the answer's pending word follows it.
        let pending = unsafe { &*((at + 8) as *const AtomicU64) }.load(Ordering::Relaxed);
        if pending != 0 {
            count(C_LATE, 1);
        }
        let band = match value {
            0 => 0,
            1..=16 => 1,
            17..=1023 => 2,
            _ => 3,
        };
        count(C_BANDS + band, 1);
    }
    value
}

/// Host queries a chunk of a list's slots holds.
const CHUNK: u32 = 512;

/// The most title queries open on one host list at once; a Begin beyond is
/// not counted (the old answer).
const OPEN_MOST: usize = 64;

/// A host list's occlusion queries (`crate::host::HostList::queries`).
#[derive(Default)]
pub(crate) struct OnList {
    state: std::sync::Mutex<Queries>,
    /// A title query is open on the list: its draws are told
    /// ([`drawn`]).
    open: std::sync::atomic::AtomicBool,
    /// True once any occlusion query segment/open query was recorded on the
    /// list since its last reset (even after `EndQuery` / `close` cleared `open`).
    touched: std::sync::atomic::AtomicBool,
}

impl OnList {
    pub(crate) fn open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
    pub(crate) fn has_work(&self) -> bool {
        self.open() || self.touched.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub(crate) fn mark_touched_for_test(&self) {
        self.touched.store(true, Ordering::Relaxed);
    }
    /// The list's steps name `answers` (a resolve's): held until its reset.
    pub(crate) fn hold(&self, answers: &Arc<Answers>) {
        self.state().hold(answers);
    }
    fn state(&self) -> std::sync::MutexGuard<'_, Queries> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Default)]
struct Queries {
    /// Host query heaps and their mapped read-back buffers, taken from
    /// [`SPARES`] as the list's slots need them and given back at its reset.
    chunks: Vec<Chunk>,
    /// Slots taken since the reset, from the first chunk's first on.
    used: u32,
    /// The title queries open on the list.
    open: Vec<Open>,
    /// The host slot of the segment open now.
    segment: Option<u32>,
    /// Answers the list's steps name, each once.
    held: Vec<Arc<Answers>>,
}

struct Chunk {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap,
    back: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    data: *const u64,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping
// read once the list has run.
unsafe impl Send for Chunk {}

/// The host query heaps no list uses now. Kept by each list instead, every
/// list that had ever counted a query held its own to the end of the run: an
/// RX 7700 XT had 672 of them in 171 MB of its memory (found and shared out by
/// missionaryj of larp-amd). As many are made as lists use at one time; that
/// number is the bound, so none is freed and made again from frame to frame.
struct Spares<T> {
    free: Vec<T>,
    made: u32,
    /// The frame in which the first one was made.
    since: Option<u64>,
    said: bool,
}

impl<T> Spares<T> {
    /// Frames after the first one was made until the log says how many there
    /// are: past the menu and the first loading.
    const SAY_AFTER: u64 = 3600;

    const fn new() -> Self {
        Spares { free: Vec::new(), made: 0, since: None, said: false }
    }

    /// How many were made and how many of them no list uses, once, when
    /// `frame` is [`Self::SAY_AFTER`] past the first.
    fn to_say(&mut self, frame: u64) -> Option<(u32, usize)> {
        let due = self.since.is_some_and(|since| frame >= since.saturating_add(Self::SAY_AFTER));
        (due && !std::mem::replace(&mut self.said, true)).then_some((self.made, self.free.len()))
    }
}

static SPARES: std::sync::Mutex<Spares<Chunk>> = std::sync::Mutex::new(Spares::new());

/// One no list uses, else a new one by `make`, made without the lock.
fn take_spare<T>(spares: &std::sync::Mutex<Spares<T>>, frame: u64, make: impl FnOnce() -> Option<T>) -> Option<T> {
    let (spare, say) = {
        let mut spares = spares.lock().unwrap_or_else(|e| e.into_inner());
        (spares.free.pop(), spares.to_say(frame))
    };
    if let Some((made, free)) = say {
        tracing::info!(
            made,
            free,
            slots = CHUNK,
            "occlusion queries: host query heaps made for all command lists together (said once)"
        );
    }
    if spare.is_some() {
        return spare;
    }
    let new = make()?;
    let mut spares = spares.lock().unwrap_or_else(|e| e.into_inner());
    spares.made += 1;
    spares.since.get_or_insert(frame);
    Some(new)
}

/// A title query open on a host list.
pub(crate) struct Open {
    answers: Arc<Answers>,
    index: u32,
    /// The title's draws while it was open, and those that reached the
    /// host.
    draws: u64,
    recorded: u64,
    /// The host slots of its segments on this list whose steps are not
    /// recorded yet ([`Queries::flush`]).
    slots: Vec<u32>,
    /// Begun on this list, its step from zero not recorded yet.
    fresh: bool,
    segments: u32,
    /// It was begun in an earlier part of its title list ([`hand_over`]).
    cut: bool,
    /// A segment could not be had for it (no host slot).
    lost: bool,
}

impl Queries {
    fn hold(&mut self, answers: &Arc<Answers>) {
        if !self.held.iter().any(|a| Arc::ptr_eq(a, answers)) {
            self.held.push(answers.clone());
        }
    }

    /// The steps that give query `o` its count on this list, done when the
    /// list has run: from zero if it was begun here, then each segment's
    /// count added. Recorded when it ends or goes on in the next part, not
    /// at each segment: a query the title never ends on the list (the
    /// per-item queries of a context whose +0xC is not 1) gets only the old
    /// answer at the close.
    fn flush(&self, list: &crate::host::HostList, o: &mut Open) {
        let at = o.answers.answer(o.index) as *mut u8;
        if std::mem::take(&mut o.fresh) {
            list.defer_write(at, crate::queue::Written::Own(0), 8);
        }
        for slot in o.slots.drain(..) {
            let chunk = &self.chunks[(slot / CHUNK) as usize];
            // SAFETY: inside the chunk's mapping.
            let from = unsafe { chunk.data.add((slot % CHUNK) as usize) } as usize;
            list.defer_write(at, crate::queue::Written::Add(from), 8);
        }
    }

    /// Ends the open segment, if any: its count goes to every open query.
    fn end_segment(&mut self, list: &crate::host::HostList) {
        let Some(slot) = self.segment.take() else { return };
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        // SAFETY: an open list; our heap, the slot begun on it.
        unsafe {
            list.list
                .EndQuery(&chunk.heap, windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION, slot % CHUNK)
        };
        for q in &mut self.open {
            q.segments += 1;
            q.slots.push(slot);
        }
    }

    /// Begins a segment for the open queries, if there are any.
    fn begin_segment(&mut self, list: &crate::host::HostList) {
        if self.open.is_empty() {
            return;
        }
        let slot = self.used;
        if (slot / CHUNK) as usize >= self.chunks.len() {
            match take_spare(&SPARES, crate::frame::current(), chunk) {
                Some(c) => self.chunks.push(c),
                None => {
                    for q in &mut self.open {
                        q.lost = true;
                    }
                    return;
                }
            }
        }
        self.used += 1;
        #[cfg(feature = "diagnostics")]
        {
            count(C_SEGMENTS, 1);
            SLOTS_MOST.fetch_max(u64::from(self.used), Ordering::Relaxed);
        }
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        // SAFETY: an open list and our heap; no other host occlusion query
        // is active on it.
        unsafe {
            list.list
                .BeginQuery(&chunk.heap, windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION, slot % CHUNK)
        };
        self.segment = Some(slot);
    }
}

/// Query `q`, no longer open on `list`, is answered: the old answer if the
/// host could not count it.
fn finish(list: &crate::host::HostList, q: &Open) {
    #[cfg(feature = "diagnostics")]
    {
        if q.segments > 1 {
            count(C_SPLIT, 1);
        }
        if q.cut {
            count(C_CUT, 1);
        }
        if q.recorded < q.draws {
            count(C_SOME_DROPPED, 1);
        }
    }
    let why = if q.lost {
        Some(C_NO_SLOT)
    } else if q.draws > 0 && q.recorded == 0 {
        Some(C_NONE_DRAWN)
    } else {
        None
    };
    if let Some(why) = why {
        count(why, 1);
        list.defer_write(q.answers.answer(q.index) as *mut u8, crate::queue::Written::Own(OLD), 8);
    }
}

/// A chunk of host slots: an occlusion heap and a mapped read-back buffer.
fn chunk() -> Option<Chunk> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let device = &crate::host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(CHUNK) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation; a read-back buffer stays mapped (it
    // is read only after the lists that resolve into it have run).
    let made = unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: CHUNK, NodeMask: 0 },
                &mut heap,
            )
            .and_then(|()| {
                device.CreateCommittedResource(
                    &readback,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
            })
            .and_then(|()| back.as_ref().ok_or_else(windows::core::Error::empty)?.Map(0, None, Some(&mut data)))
    };
    if let Err(e) = made {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(error = %e, "occlusion queries: no host query heap, the title's queries answer a million samples"));
        return None;
    }
    count(C_CHUNKS, 1);
    crate::hostmem::committed(crate::hostmem::Pool::ReadBack, &readback, back.as_ref()?);
    crate::host::name(back.as_ref()?, || "host occlusion query results".into());
    Some(Chunk { heap: heap?, back: back?, data: data.cast() })
}

/// The title's `BeginQuery(heap, kind, index)` on host list `list`.
pub(crate) fn begin(list: &crate::host::HostList, heap: This, kind: u32, index: u32) {
    count(C_BEGINS + type_place(kind), 1);
    if kind != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else { return };
    let mut q = list.queries().state();
    list.queries().touched.store(true, Ordering::Relaxed);
    q.hold(&heap.answers);
    q.end_segment(list);
    // Begun again while open: what it counted so far is not its answer.
    if let Some(at) = q.open.iter().position(|o| Arc::ptr_eq(&o.answers, &heap.answers) && o.index == index) {
        q.open.remove(at);
        count(C_TWICE, 1);
    }
    if q.open.len() >= OPEN_MOST {
        count(C_FULL, 1);
        list.defer_write(heap.answers.answer(index) as *mut u8, crate::queue::Written::Own(OLD), 8);
        q.begin_segment(list);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if !q.open.is_empty() {
        count(C_NESTED, 1);
        DEEPEST.fetch_max(q.open.len() as u64 + 1, Ordering::Relaxed);
    }
    q.open.push(Open {
        answers: heap.answers.clone(),
        index,
        draws: 0,
        recorded: 0,
        slots: Vec::new(),
        fresh: true,
        segments: 0,
        cut: false,
        lost: false,
    });
    q.begin_segment(list);
    list.queries().open.store(true, Ordering::Relaxed);
}

/// The title's `EndQuery(heap, kind, index)` on host list `list`.
pub(crate) fn end(list: &crate::host::HostList, heap: This, kind: u32, index: u32) {
    count(C_ENDS + type_place(kind), 1);
    if kind != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else { return };
    let mut q = list.queries().state();
    list.queries().touched.store(true, Ordering::Relaxed);
    q.hold(&heap.answers);
    match q.open.iter().position(|o| Arc::ptr_eq(&o.answers, &heap.answers) && o.index == index) {
        None => {
            // Begun on another list, or not at all: not counted here.
            count(C_UNBEGUN, 1);
            list.defer_write(heap.answers.answer(index) as *mut u8, crate::queue::Written::Own(OLD), 8);
        }
        Some(at) => {
            q.end_segment(list);
            let mut o = q.open.remove(at);
            q.flush(list, &mut o);
            finish(list, &o);
            q.begin_segment(list);
        }
    }
    list.queries().open.store(!q.open.is_empty(), Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        heap.answers.pending(index).store(1, Ordering::Relaxed);
        let at = std::ptr::from_ref(heap.answers.pending(index)) as *mut u8;
        list.defer_write(at, crate::queue::Written::Own(0), 8);
    }
}

/// A title draw on `list` (`ran`: recorded on the host), with title
/// queries open there: they note it. `what` describes the host pipeline
/// and targets it drew with (diagnostics).
pub(crate) fn drawn(list: &crate::host::HostList, ran: bool, what: impl FnOnce() -> String) {
    if !list.queries().open() {
        return;
    }
    let mut q = list.queries().state();
    if q.open.is_empty() {
        return;
    }
    for o in &mut q.open {
        o.draws += 1;
        o.recorded += u64::from(ran);
    }
    drop(q);
    #[cfg(feature = "diagnostics")]
    {
        count(C_DRAWS, 1);
        if !ran {
            count(C_DRAWS_DROPPED, 1);
        }
        *INSIDE.lock().unwrap_or_else(|e| e.into_inner()).entry(what()).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

/// Records `work`, a draw of the layer's own, into `list` outside the
/// title's queries: the open segment ends before it and another begins
/// after, so no query counts its samples.
pub(crate) fn outside(list: &crate::host::HostList, work: impl FnOnce()) {
    if !list.queries().open() {
        return work();
    }
    list.queries().state().end_segment(list);
    work();
    list.queries().state().begin_segment(list);
}

/// `list` is closed where its title list waits for a memory value
/// (`crate::list` `cut`): the open segment ends there, and the open
/// queries go on in the next part ([`take_over`]).
pub(crate) fn hand_over(list: &crate::host::HostList) -> Vec<Open> {
    let mut q = list.queries().state();
    q.end_segment(list);
    list.queries().open.store(false, Ordering::Relaxed);
    let mut open = std::mem::take(&mut q.open);
    for o in &mut open {
        q.flush(list, o);
        o.cut = true;
    }
    open
}

/// The queries `open` of the part before `list` go on in it.
pub(crate) fn take_over(list: &crate::host::HostList, open: Vec<Open>) {
    if open.is_empty() {
        return;
    }
    let mut q = list.queries().state();
    for o in &open {
        q.hold(&o.answers);
    }
    q.open = open;
    q.begin_segment(list);
    list.queries().touched.store(true, Ordering::Relaxed);
    list.queries().open.store(true, Ordering::Relaxed);
}

/// Consume open query records while retaining the per-list vector allocation.
fn drain_open<T>(open: &mut Vec<T>, mut finish: impl FnMut(T)) {
    for item in open.drain(..) {
        finish(item);
    }
}

/// End any queries left open by a guest at a merged guest boundary without
/// resolving the list's accumulated occlusion chunks yet (`close` resolves all
/// chunks once at the end of the native list).
pub(crate) fn close_open(list: &crate::host::HostList) {
    if !list.queries().open() {
        return;
    }
    let mut q = list.queries().state();
    if q.open.is_empty() {
        list.queries().open.store(false, Ordering::Relaxed);
        return;
    }
    q.end_segment(list);
    list.queries().open.store(false, Ordering::Relaxed);
    drain_open(&mut q.open, |o| {
        count(C_OPEN_AT_CLOSE, 1);
        list.defer_write(
            o.answers.answer(o.index) as *mut u8,
            crate::queue::Written::Own(OLD),
            8,
        );
    });
}

/// Before `list` closes: its open segment ends, queries still open get the
/// old answer, and the counts are resolved into the chunks' buffers.
pub(crate) fn close(list: &crate::host::HostList) {
    use windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION;
    let mut q = list.queries().state();
    if q.used == 0 && q.open.is_empty() {
        return;
    }
    crate::barriers::flush_lazy(list);
    q.end_segment(list);
    list.queries().open.store(false, Ordering::Relaxed);
    drain_open(&mut q.open, |o| {
        count(C_OPEN_AT_CLOSE, 1);
        list.defer_write(
            o.answers.answer(o.index) as *mut u8,
            crate::queue::Written::Own(OLD),
            8,
        );
    });
    let used = q.used;
    for (i, chunk) in q.chunks.iter().enumerate() {
        let from = i as u32 * CHUNK;
        if from >= used {
            break;
        }
        // SAFETY: an open list; our heap and read-back buffer, the slots
        // begun and ended on this list.
        unsafe {
            list.list
                .ResolveQueryData(&chunk.heap, D3D12_QUERY_TYPE_OCCLUSION, 0, (used - from).min(CHUNK), &chunk.back, 0)
        };
    }
}

/// `list` is reset: its query heaps go to the next list that needs one, the
/// answers it held are let go.
///
/// A host list is cleared only once its last submission has finished and its
/// steps are done (`HostList::clear`; a flight's lists are given to the lander
/// behind its writes), or if it was never sent. So the card uses none of the
/// heaps any more, and each count in their buffers has been added to its
/// answer: the next list may write them at once.
pub(crate) fn reset(list: &crate::host::HostList) {
    reset_into(list, &SPARES);
}

fn reset_into(list: &crate::host::HostList, spares: &std::sync::Mutex<Spares<Chunk>>) {
    let mut q = list.queries().state();
    q.used = 0;
    q.segment = None;
    q.open.clear();
    q.held.clear();
    if !q.chunks.is_empty() {
        // Order: the list's queries, then the spares (a leaf lock).
        spares.lock().unwrap_or_else(|e| e.into_inner()).free.append(&mut q.chunks);
    }
    list.queries().touched.store(false, Ordering::Relaxed);
    list.queries().open.store(false, Ordering::Relaxed);
}

// The counters (diagnostics builds).
const C_BEGINS: usize = 0;
const C_ENDS: usize = 5;
const C_RESOLVES: usize = 10;
const C_RESOLVED: usize = 15;
const C_BEYOND: usize = 20;
const C_RESOLVED_BEYOND: usize = 21;
#[cfg(feature = "diagnostics")]
const C_NESTED: usize = 22;
#[cfg(feature = "diagnostics")]
const C_SEGMENTS: usize = 23;
#[cfg(feature = "diagnostics")]
const C_SPLIT: usize = 24;
#[cfg(feature = "diagnostics")]
const C_CUT: usize = 25;
const C_OPEN_AT_CLOSE: usize = 26;
const C_UNBEGUN: usize = 27;
const C_NONE_DRAWN: usize = 28;
const C_NO_SLOT: usize = 29;
const C_FULL: usize = 30;
const C_TWICE: usize = 31;
#[cfg(feature = "diagnostics")]
const C_SOME_DROPPED: usize = 32;
#[cfg(feature = "diagnostics")]
const C_BANDS: usize = 33;
#[cfg(feature = "diagnostics")]
const C_LATE: usize = 37;
#[cfg(feature = "diagnostics")]
const C_DRAWS: usize = 38;
#[cfg(feature = "diagnostics")]
const C_DRAWS_DROPPED: usize = 39;
const C_CHUNKS: usize = 40;
#[cfg(feature = "diagnostics")]
const COUNTERS: usize = 41;

#[cfg(feature = "diagnostics")]
static C: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

/// The most slots one host list took, the deepest nesting (since the last
/// report).
#[cfg(feature = "diagnostics")]
static SLOTS_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static DEEPEST: AtomicU64 = AtomicU64::new(0);

/// The host pipelines and targets of draws inside queries, by description
/// (since the last report).
#[cfg(feature = "diagnostics")]
static INSIDE: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn count(at: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    C[at].fetch_add(n, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (at, n);
}

/// A query type's place among the counters of each kind: the four types,
/// then the rest.
fn type_place(kind: u32) -> usize {
    match kind {
        OCCLUSION | BINARY_OCCLUSION | TIMESTAMP | PIPELINE_STATISTICS => kind as usize,
        _ => 4,
    }
}

/// The report's line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| c[i] as f64 / frames;
    let types = |from: usize| {
        format!(
            "occlusion {:.1}, binary {:.1}, timestamp {:.1}, statistics {:.1}, other {:.1}",
            per(from),
            per(from + 1),
            per(from + 2),
            per(from + 3),
            per(from + 4)
        )
    };
    let mut inside: Vec<(String, u64)> =
        std::mem::take(&mut *INSIDE.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
    inside.sort_by(|a, b| b.1.cmp(&a.1));
    let shown: Vec<String> =
        inside.iter().take(6).map(|(what, n)| format!("{:.1} [{what}]", *n as f64 / frames)).collect();
    tracing::debug!(
        "  occlusion queries on the host, per frame: begins {}; ends {}; resolves {} of queries {}; outside the \
         heap's count: begun or ended {:.1}, resolved {:.1}; nesting: begins with another open {:.1}, deepest {}; \
         segments {:.1}; queries in more than one segment {:.1}, spanning a cut {:.1}; not counted (old answer): \
         open at a host list's close {:.1}, ended without a begin on the list {:.1}, no title draw reached the host \
         {:.1}, no host slot {:.1}, open set full {:.1}, begun again while open {:.1}; queries with some draws \
         dropped {:.1}; answers stored by value: 0 {:.1}, 1-16 {:.1}, 17-1023 {:.1}, 1024 or more {:.1}, with the \
         ending list not landed {:.1}; host slots at most {} a list, chunks made {:.1}; draws inside {:.1} (dropped \
         {:.1}), by host pipeline: {}",
        types(C_BEGINS),
        types(C_ENDS),
        types(C_RESOLVES),
        types(C_RESOLVED),
        per(C_BEYOND),
        per(C_RESOLVED_BEYOND),
        per(C_NESTED),
        DEEPEST.swap(0, Ordering::Relaxed),
        per(C_SEGMENTS),
        per(C_SPLIT),
        per(C_CUT),
        per(C_OPEN_AT_CLOSE),
        per(C_UNBEGUN),
        per(C_NONE_DRAWN),
        per(C_NO_SLOT),
        per(C_FULL),
        per(C_TWICE),
        per(C_SOME_DROPPED),
        per(C_BANDS),
        per(C_BANDS + 1),
        per(C_BANDS + 2),
        per(C_BANDS + 3),
        per(C_LATE),
        SLOTS_MOST.swap(0, Ordering::Relaxed),
        per(C_CHUNKS),
        per(C_DRAWS),
        per(C_DRAWS_DROPPED),
        if shown.is_empty() { "none".to_owned() } else { shown.join(", ") },
    );
}

#[cfg(test)]
mod spare_tests {
    use super::{Chunk, Spares, reset_into, take_spare};
    use std::sync::Mutex;

    /// A chunk of no device: its objects are only ever released. `data` tells
    /// one from another.
    fn chunk(data: &'static u64) -> Chunk {
        use windows::Win32::Graphics::Direct3D12::{ID3D12QueryHeap, ID3D12Resource};
        use windows::core::Interface;
        let object = || crate::host::pix_test_support::mock_host_list().0.list.clone().into_raw();
        // SAFETY: a counted reference each to a COM object, of which only the
        // release every COM interface has is called.
        let (heap, back) = unsafe { (ID3D12QueryHeap::from_raw(object()), ID3D12Resource::from_raw(object())) };
        Chunk { heap, back, data }
    }

    #[test]
    fn a_reset_lists_query_heaps_serve_the_next_list() {
        static DATA: [u64; 2] = [0; 2];
        let spares = Mutex::new(Spares::new());
        let (first, _) = crate::host::pix_test_support::mock_host_list();
        {
            let mut q = first.queries().state();
            q.chunks.extend(DATA.iter().map(chunk));
            q.used = super::CHUNK + 1;
        }
        reset_into(&first, &spares);
        assert!(first.queries().state().chunks.is_empty(), "a reset list holds no query heap");
        assert_eq!(first.queries().state().used, 0);

        // Another list takes those, in any order, and none is made for it.
        let mut taken: Vec<_> = (0..2)
            .map(|_| take_spare(&spares, 0, || panic!("a query heap made beside a free one")).expect("a spare").data)
            .collect();
        taken.sort_unstable();
        assert_eq!(taken, [&raw const DATA[0], &raw const DATA[1]]);
        // With none free, one is made.
        let made = take_spare(&spares, 0, || Some(chunk(&DATA[1]))).expect("a new one");
        assert_eq!(made.data, &raw const DATA[1]);
        assert_eq!(spares.lock().unwrap().made, 1);
    }

    #[test]
    fn how_many_were_made_is_said_once_and_not_at_the_start() {
        let late = 7 + Spares::<u32>::SAY_AFTER;
        let mut none = Spares::<u32>::new();
        assert_eq!(none.to_say(u64::MAX), None, "none made: nothing to say");
        let spares = Mutex::new(Spares::new());
        assert_eq!(take_spare(&spares, 7, || Some(1u32)), Some(1));
        assert_eq!(take_spare(&spares, 8, || Some(2)), Some(2));
        assert_eq!(take_spare(&spares, 9, || None), None, "one that could not be made is not counted");
        let mut spares = spares.lock().unwrap();
        spares.free.push(1);
        assert_eq!(spares.to_say(late - 1), None);
        assert_eq!(spares.to_say(late), Some((2, 1)));
        assert_eq!(spares.to_say(late + 1), None);
    }
}

#[cfg(test)]
mod close_tests {
    use super::drain_open;

    #[test]
    fn draining_open_queries_keeps_the_vector_allocation() {
        let mut open = Vec::with_capacity(8);
        open.extend([1, 2, 3]);
        let allocation = open.as_ptr();
        let capacity = open.capacity();
        let mut closed = Vec::new();

        drain_open(&mut open, |query| closed.push(query));

        assert_eq!(closed, [1, 2, 3]);
        assert!(open.is_empty());
        assert_eq!(open.as_ptr(), allocation);
        assert_eq!(open.capacity(), capacity);
    }
}

#[cfg(test)]
mod resolved_range_tests {
    use super::{Answers, resolved_range};
    use std::hint::black_box;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    #[test]
    fn resolved_range_preserves_bounds_and_saturation() {
        let cases = [
            (10, 2, 3, 2..5, 0),
            (10, 8, 5, 8..10, 3),
            (10, 12, 4, 12..10, 4),
            (u32::MAX, u32::MAX - 1, 8, (u32::MAX - 1)..u32::MAX, 0),
        ];
        for (count, first, n, expected, beyond) in cases {
            let (range, actual_beyond) = resolved_range(count, first, n);
            assert_eq!(range, expected);
            assert_eq!(actual_beyond, beyond);
        }
    }

    #[test]
    fn range_iteration_matches_materialized_answer_addresses() {
        let answers = Answers {
            words: (0..8)
                .map(|_| [AtomicU64::new(0), AtomicU64::new(0)])
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        };
        let expected = (2..7).map(|i| answers.answer(i)).collect::<Vec<_>>();
        let (range, beyond) = resolved_range(8, 2, 5);
        assert_eq!(beyond, 0);
        assert_eq!(
            range.map(|i| answers.answer(i)).collect::<Vec<_>>(),
            expected
        );
    }

    /// Run with `cargo test -p larp-gpu --lib query::resolved_range_tests::resolved_addresses_range_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual hot-path allocation/throughput benchmark"]
    fn resolved_addresses_range_benchmark() {
        let answers = Answers {
            words: (0..512)
                .map(|_| [AtomicU64::new(0), AtomicU64::new(0)])
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        };
        const ITERATIONS: u32 = 10_000;
        for count in [1u32, 4, 16, 64, 256, 512] {
            let mut vec_ns = [0u128; 5];
            let mut range_ns = [0u128; 5];
            for sample in 0..5 {
                let started = Instant::now();
                let mut checksum = 0usize;
                for _ in 0..ITERATIONS {
                    let addresses = (0..count)
                        .map(|i| black_box(answers.answer(black_box(i))))
                        .collect::<Vec<_>>();
                    checksum = checksum.wrapping_add(
                        black_box(&addresses)
                            .iter()
                            .copied()
                            .fold(0usize, usize::wrapping_add),
                    );
                }
                black_box(checksum);
                vec_ns[sample] = started.elapsed().as_nanos() / u128::from(ITERATIONS);

                let started = Instant::now();
                let mut checksum = 0usize;
                for _ in 0..ITERATIONS {
                    checksum = checksum.wrapping_add(
                        (0..count)
                            .map(|i| black_box(answers.answer(black_box(i))))
                            .fold(0usize, usize::wrapping_add),
                    );
                }
                black_box(checksum);
                range_ns[sample] = started.elapsed().as_nanos() / u128::from(ITERATIONS);
            }
            vec_ns.sort_unstable();
            range_ns.sort_unstable();
            eprintln!(
                "count={count}: Vec={} ns/resolve, Range={} ns/resolve, Vec payload={} bytes",
                vec_ns[2],
                range_ns[2],
                count as usize * std::mem::size_of::<usize>(),
            );
        }
    }
}
