//! Buffered list calls. Native compute can translate replayable bindings
//! before classifying the suffix. LARP_DEFER_LISTS additionally enables
//! background translation for all lists.
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls. An xperf at a heavy spot (12/07,
//! larp-r4-720p): six recording threads about 55% busy each, 72% of their
//! time inside larp and the driver below it, 28% in the title's own code;
//! the title's submitting thread hands them a phase of work and waits for
//! all of them (66% of its time), so the frame is that loop, while the rest
//! of a 36-thread processor sits idle. On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a
//! list of ours ([`Recording::back`]) the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), many
//! lists at a time. A submission waits until its lists are translated
//! (`crate::queue` takes the lists of ours in their place).
//!
//! The design is ReVictory's thin lists (`victory_gpu::list::thin`), made
//! for larp's lists without its line of submissions: the title's submitting
//! thread waits at its submission, and translates the list itself if no
//! thread of ours has begun it.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! first waits until what was handed over before it is translated
//! ([`drain`]): the rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state_for_upscaler` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! Translating threads: the logical processors less two, at most 8 (the
//! best of 4, 8, 16 and 32 at a heavy spot; more contend inside
//! translation).

use super::*;
mod merge;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads (384:
/// the best of 128, 384, 1024 and 4096 at a heavy spot).
const CHUNK: usize = 384;

fn chunk() -> usize {
    CHUNK
}

/// Translating threads with a lock of their own of each table ([`LOCKS`]);
/// more share the last.
const MOST_THREADS: usize = 32;

#[cfg(feature = "diagnostics")]
#[repr(align(64))]
struct WorkerActive(AtomicBool);

#[cfg(feature = "diagnostics")]
static ACTIVE: [WorkerActive; MOST_THREADS] =
    [const { WorkerActive(AtomicBool::new(false)) }; MOST_THREADS];

#[cfg(feature = "diagnostics")]
static STARTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "diagnostics")]
struct ActiveGuard<'a>(&'a WorkerActive);

#[cfg(feature = "diagnostics")]
impl<'a> ActiveGuard<'a> {
    fn enter(worker: &'a WorkerActive) -> Self {
        worker.0.store(true, Relaxed);
        Self(worker)
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, Relaxed);
    }
}

/// Buffer compute calls until their first chunk can be classified. Keep
/// translation on the caller unless deferred translation was requested.
pub(super) fn native_compute(kind: u32) -> bool {
    kind == 2 && crate::queues::compute_type() == crate::queues::COMPUTE_TYPE
        && crate::host::late() && crate::host::host().is_some()
}

/// Whether the explicit worker or adaptive mode is active (a host is required).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    startup::active(&ON, requested_mode, || crate::host::host().is_some(), |mode| {
        let _ = AUTO.set(mode == startup::Mode::Adaptive);
        start();
    })
}

/// Whether [`on`] is or will be true once a host exists.
pub(super) fn requested() -> bool {
    requested_mode().is_some()
}

/// The same request controls both activation and native compute's caller fallback.
fn requested_mode() -> Option<startup::Mode> {
    static MODE: OnceLock<Option<startup::Mode>> = OnceLock::new();
    *MODE.get_or_init(|| startup::Mode::from_word(
        larp_core::switch::word("LARP_DEFER_LISTS", startup::Mode::WORDS),
    ))
}

mod adapt;
mod startup;

/// `LARP_DEFER_LISTS=auto` ([`adapt`]).
static AUTO: OnceLock<bool> = OnceLock::new();
/// Whether threads of ours translate what is handed over now (always with
/// `LARP_DEFER_LISTS=1`; as [`adapt`] decides with `auto`).
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// A frame the title presented (`crate::host`'s meter): with
/// `LARP_DEFER_LISTS=auto`, tells [`adapt`], which may switch who translates.
pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let previous = adapt.defer();
    let verdict = adapt.frame(now, crate::draw::drawn());
    // Recording workers read this on handoff. Do not write to the shared line
    // on every present when the decision did not change.
    if previous != adapt.defer() {
        DEFERRING.store(adapt.defer(), Relaxed);
    }
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            v.duration().as_secs(),
        );
    }
}

fn caller_translates(kind: u32) -> bool {
    // Infrastructure-only native compute keeps main's caller path when no
    // worker mode was requested, except while already holding table locks.
    (kind == 2 && requested_mode().is_none() && !holding())
        || (!deferring() && !rewriting())
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
#[derive(Default)]
pub(super) struct Front {
    buffer_direct: bool,
    track_waits: bool,
    packed: bool,
    /// Addresses/ranges waited on by WAIT_VALUE/WAIT_VALUE64/SYNC_WAIT in
    /// this recording, kept across eager Close handoff so submit-time merge sees them
    /// before the worker translates the wait.
    wait_addrs: merge::WaitTracker,
    #[cfg(feature = "diagnostics")]
    split: Option<merge::Split>,
    recording: Option<Arc<Recording>>,
    // Keep the unproven suffix until Close, bounded by BACKLOG.
    classify_whole: bool,
    prefix_sent: bool,
    prefix_checked: bool,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// The recording has had its first call ([`Self::take_place`]).
    placed: bool,
    // Proof about the entire stream, including chunks a worker already consumed.
    state_only: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed): kept until the next reset, as without the deferral.
    unrecorded: Vec<Vec<u8>>,
    /// The objects the recording's calls name, each once; the references
    /// taken since the last chunk go with it to the recording.
    retained: Retained,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over). The title may free what its
    /// calls name once this returns, so a chunk of it being translated ends
    /// first, in a table rewrite too: a draw of it waiting for a table the
    /// rewrite holds gives up ([`reading`]).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
            wake_readers();
            drop(held(&recording.translating));
        }
        keep_uploads(&self.words, &mut self.unrecorded);
        self.words.clear();
        self.wait_addrs.clear();
        // Calls never handed over are never made: their objects go now.
        self.retained = Retained::default();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        let needs_words = self.closed && self.words.capacity() == 0;
        self.leave();
        if needs_words {
            self.words = take_words();
        }
        let recording = Arc::new(Recording::new(kind));
        self.placed = false;
        self.classify_whole = native_compute(kind);
        self.prefix_sent = false;
        self.prefix_checked = false;
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.buffer_direct = kind == 0 && merge::enabled();
        self.track_waits = merge::enabled();
        self.packed = false;
        #[cfg(feature = "diagnostics")]
        { self.split = None; }
        self.state_only = kind == 0 && crate::queue::early_prefix_submit();
        self.retain(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    /// The recording's place in the order of lists ([`Recording::live`]), at
    /// its first call, written down or made past the stream
    /// ([`Self::external`]): a list made or reset and not used names no
    /// memory. The title keeps such lists for as long as it likes, and a place
    /// of theirs would keep all that is freed meanwhile.
    #[cold]
    fn take_place(&mut self) {
        self.placed = true;
        if crate::perf_flags::hold_freed()
            && let Some(recording) = &self.recording
        {
            held(&recording.live).begin();
        }
    }

    #[inline]
    fn retain(&mut self, p: This) {
        if self.recording.is_some() && !self.closed {
            self.retained.add(p);
        }
    }

    /// The resource of a view written down with a call ([`Self::retain`]).
    fn retain_view(&mut self, view: Option<crate::descriptor::RtvRecord>) {
        if let Some(view) = view {
            self.retain(view.resource);
        }
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !self.placed && op != RESET && op != CLOSE {
            self.take_place();
        }
        let need = 1 + args.len();
        if self.buffer_direct && self.words.len().saturating_add(need) > merge::HOLD_LIMIT {
            self.give(!holding());
        } else if self.classify_whole && self.words.len().saturating_add(need) > BACKLOG && !holding() {
            self.give(true);
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.track_waits || self.buffer_direct {
            merge::note_wait_op(&mut self.wait_addrs, op, args);
        }
        // Close performs the final handoff after marking the front closed.
        if self.words.len() >= chunk() && op != CLOSE {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !self.placed {
            self.take_place();
        }
        let need = 1 + args.len() + blobs.iter().map(|blob| blob.len().div_ceil(8)).sum::<usize>();
        if self.buffer_direct && self.words.len().saturating_add(need) > merge::HOLD_LIMIT {
            self.give(!holding());
        }
        let overflow = self.classify_whole && self.words.len().saturating_add(need) > BACKLOG;
        if (need > chunk() || overflow) && !holding() {
            // A single barrier call can exceed the budget. It must wait
            // alone, without the deferred prefix in its allocation.
            if overflow {
                self.give(true);
            } else {
                self.hand_over();
            }
            if let Some(recording) = &self.recording {
                recording.keep_up(need);
            }
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    /// Hands the words written down over, once there is room for them. In a
    /// rewrite that holds tables they stay here until it ends: a thread of
    /// ours stopped at one of those tables makes no room before.
    fn hand_over(&mut self) {
        if holding() {
            return;
        }
        if self.buffer_direct && self.words.len() <= merge::HOLD_LIMIT {
            return;
        }
        if !defer_chunk(self.classify_whole, self.words.len()) {
            self.give(true);
        } else if !self.prefix_checked && self.words.len() >= CHUNK {
            self.prefix_checked = true;
            if replayable_prefix(&self.words) {
                self.publish(true, true);
            }
        }
    }

    /// [`Self::hand_over`] now, as a close or a call outside the stream
    /// needs: in a rewrite that holds tables, without waiting for room.
    fn hand_over_now(&mut self) {
        self.give(!holding());
    }

    fn give(&mut self, wait: bool) {
        self.publish(wait, false);
    }

    fn publish(&mut self, wait: bool, prefix: bool) {
        let Some(recording) = &self.recording else { return };
        // Even an empty suffix forces DIRECT before an external call.
        if self.words.is_empty() && !self.prefix_sent {
            return;
        }
        self.buffer_direct = false;
        if wait {
            recording.keep_up(self.words.len());
        }
        self.classify_whole = prefix;
        self.prefix_sent = prefix;
        self.state_only = self.state_only && state_only_chunk(&self.words);
        let words = if self.closed {
            // No writer can append until Begin opens the next recording.
            std::mem::take(&mut self.words)
        } else {
            std::mem::replace(&mut self.words, take_words())
        };
        if !self.retained.refs.is_empty() {
            held(&recording.retained).append(&mut self.retained.refs);
        }
        // Release pairs with wait's Acquire of the number handed over.
        recording.handed.fetch_add(1, Release);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.prefix_pending |= prefix;
            inner.push(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        // (Else a thread, of ours or the title's, is on it and takes this
        // chunk too, in order.)
        // A submit with wait=false must publish its entire slice first. Never run
        // an adaptive caller inline during a rewrite: it may need the same table.
        if schedule && wait && caller_translates(recording.kind) {
            recording.run_guarded();
        } else if schedule {
            held(&READY).push_back(recording.clone());
            WORK.notify_one();
        }
        if wait {
            recording.keep_up(0);
        }
    }

    fn close(&mut self) {
        self.finish(true);
    }

    fn finish(&mut self, wait: bool) {
        if self.closed {
            return;
        }
        // Submit must publish the entire slice before any keep_up or inline run.
        if wait {
            self.put(CLOSE, &[]);
        } else if self.recording.is_some() {
            self.words.push(CLOSE);
        }
        self.closed = true;
        if wait && self.buffer_direct && merge::hold(self) {
            return;
        }
        self.give(wait && !holding());
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps: a stream is usually made with
/// `chunk() + 256` words (5 KiB), so 1,024 of them are 5 MiB. Without a
/// ceiling in bytes, 1,024 streams grown to `16 * CHUNK` words would be kept
/// for good (48 MiB).
const POOL_BYTES: usize = 8 << 20;
/// Largest word capacity of a stream the shared pool retains.
const POOL_STREAM_MAX_WORDS: usize = 16 * CHUNK;

/// Streams kept to use again, at most 1,024 and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Keeps `s` if it fits; else returns its ownership to the caller, which
    /// releases the allocation outside the shared pool's lock.
    fn keep(&mut self, mut s: Vec<u64>) -> Option<Vec<u64>> {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024
            && s.capacity() <= POOL_STREAM_MAX_WORDS
            && self.bytes + bytes <= POOL_BYTES
        {
            s.clear();
            self.bytes += bytes;
            self.streams.push(s);
            None
        } else {
            Some(s)
        }
    }

    /// Retire in original FIFO order, retaining the rejected allocations
    /// in the existing deque. Popping before pushing leaves room without
    /// growing it, including when every stream is rejected.
    fn keep_pending(&mut self, pending: &mut VecDeque<Vec<u64>>) {
        for _ in 0..pending.len() {
            let Some(stream) = pending.pop_front() else { break };
            if let Some(rejected) = self.keep(stream) {
                pending.push_back(rejected);
            }
        }
    }
}

fn take_words_from(pool: &Mutex<Pool>, fresh: impl FnOnce() -> Vec<u64>) -> Vec<u64> {
    // Drop the guard before allocating a miss; the other recording and
    // translating threads need not wait for the allocator.
    let kept = held(pool).take();
    kept.unwrap_or_else(fresh)
}

fn take_words() -> Vec<u64> {
    take_words_from(&WORDS, || Vec::with_capacity(chunk() + 256))
}

/// A fixed number of translated chunks: never allocate a temporary outer
/// Vec to hand them back. The returned rejected buffers are still owned by
/// the caller, after the guard has left.
fn give_back_to<const N: usize>(pool: &Mutex<Pool>, streams: [Vec<u64>; N]) -> [Option<Vec<u64>>; N] {
    let mut words = held(pool);
    streams.map(|s| words.keep(s))
}

fn give_back<const N: usize>(streams: [Vec<u64>; N]) {
    drop(give_back_to(&WORDS, streams));
}

fn give_back_pending_to(pool: &Mutex<Pool>, mut pending: VecDeque<Vec<u64>>) -> VecDeque<Vec<u64>> {
    held(pool).keep_pending(&mut pending);
    pending
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();


/// Lists of ours no recording uses.
static BACKS: [Mutex<Vec<usize>>; 2] = [const { Mutex::new(Vec::new()) }; 2];

/// An AddRef'd COM interface retained by a deferred recording.
struct ComHold(This);
// SAFETY: AddRef and Release of the title's objects may run on any thread.
unsafe impl Send for ComHold {}
impl ComHold {
    /// # Safety
    /// `p` is a live object whose table begins with IUnknown's three slots.
    unsafe fn new(p: This) -> Self {
        // SAFETY: as the caller says; slot 1 is AddRef.
        unsafe {
            let v = *(p as *mut *const *const std::ffi::c_void);
            let f: unsafe extern "system" fn(This) -> u32 = std::mem::transmute(*v.add(1));
            f(p);
        }
        Self(p)
    }
}
impl Drop for ComHold {
    fn drop(&mut self) {
        // SAFETY: the reference taken in `new` keeps it alive; slot 2 is Release.
        unsafe {
            let v = *(self.0 as *mut *const *const std::ffi::c_void);
            let f: unsafe extern "system" fn(This) -> u32 = std::mem::transmute(*v.add(2));
            f(self.0);
        }
    }
}
/// Pointers hashed with one multiply, on the title's thread at each object
/// a call names.
#[derive(Default)]
struct PointerHasher(u64);

impl std::hash::Hasher for PointerHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_usize(self.0 as usize ^ usize::from(byte));
        }
    }
    fn write_usize(&mut self, n: usize) {
        let x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = x ^ x >> 29;
    }
}

#[derive(Default)]
struct Retained {
    seen: std::collections::HashSet<usize, std::hash::BuildHasherDefault<PointerHasher>>,
    refs: Vec<ComHold>,
}
impl Retained {
    fn add(&mut self, p: This) {
        if !p.is_null() && self.seen.insert(p as usize) {
            // SAFETY: the title names a live object of its own in a call.
            self.refs.push(unsafe { ComHold::new(p) });
        }
    }
}
/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// References to the objects its chunks name, let go with it.
    retained: Mutex<Vec<ComHold>>,
    /// Translated to its end.
    done: AtomicBool,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    abandoned: AtomicBool,
    /// Held while a chunk is translated: once [`Self::abandoned`] is set, a
    /// chunk begun after it passes its calls over.
    translating: Mutex<()>,
    /// Chunks handed over, and translated.
    handed: AtomicU64,
    translated: AtomicU64,
    /// Its place in the order of lists from its first call written down,
    /// where freed memory is held (`crate::perf_flags::hold_freed`): the
    /// list of ours is live only once the calls are made on it, and a piece
    /// they name may be released before. The submission hands it to that
    /// list ([`submitted`]); one never submitted ends it when it is dropped.
    live: Mutex<crate::descriptor::stage::Live>,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    prefix_pending: bool,
    replay: Option<Vec<u64>>,
    /// Their words.
    queued: usize,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    #[cfg(feature = "diagnostics")]
    route: Option<Route>,
    /// That list was closed by the stream.
    closed: bool,
    /// The most words that waited.
    #[cfg(test)]
    peak: usize,
}

impl Inner {
    fn push(&mut self, chunk: Vec<u64>) {
        self.queued += chunk.len();
        self.chunks.push_back(chunk);
        #[cfg(test)]
        self.note_peak();
    }

    #[cfg(test)]
    fn note_peak(&mut self) {
        self.peak = self.peak.max(self.queued);
    }
}

/// Words of one list waiting for a thread of ours past which the title's
/// thread that writes it down waits (3 MiB).
const BACKLOG: usize = if cfg!(test) { 4 * CHUNK } else { 1024 * CHUNK };

// A speculative prefix can be replayed after a later graphics command,
// external call or runtime compute fallback. Only reset and plain binding
// state are repeatable here. Upload ownership, descriptor reads, barriers
// and actual dispatches stay in the suffix. Inspect the first chunk once.
fn replayable_prefix(mut words: &[u64]) -> bool {
    if words.len() < CHUNK || words.len() > CHUNK + 256 || words[0] & 0xffff != RESET {
        return false;
    }
    while let Some((&header, rest)) = words.split_first() {
        let op = header & 0xffff;
        if ![RESET, COMPUTE_CONSTANTS, Plain::COMPUTE_CONSTANT as u64, Plain::SET_PIPELINE as u64].contains(&op) {
            return false;
        }
        let Some(tail) = rest.get((header >> 16) as usize..) else { return false };
        words = tail;
    }
    true
}

fn defer_chunk(classify_whole: bool, words: usize) -> bool {
    classify_whole && words < BACKLOG
}

struct TranslationStall {
    progress: u64,
    since: std::time::Instant,
    next_s: u64,
}

impl TranslationStall {
    const FIRST_S: u64 = 5;
    const LONG_S: u64 = 60;

    fn new(progress: u64, since: std::time::Instant) -> Self {
        Self { progress, since, next_s: Self::FIRST_S }
    }

    // A chunk may be waiting for a pipeline compile with no time limit.
    fn warning(&mut self, translated: u64, now: std::time::Instant) -> Option<u64> {
        if translated != self.progress {
            *self = Self::new(translated, now);
            return None;
        }
        let elapsed = now.duration_since(self.since).as_secs();
        if elapsed < self.next_s {
            return None;
        }
        self.next_s = if elapsed < Self::LONG_S { Self::LONG_S } else {
            self.next_s.max(Self::LONG_S).saturating_mul(2)
        };
        Some(elapsed)
    }
}

impl Recording {
    /// Waits while the words waiting to be translated, and `need` more, are
    /// over [`BACKLOG`]; a call bigger than that waits for none to wait.
    fn keep_up(&self, need: usize) {
        debug_assert!(!holding(), "a rewrite holding tables waits for no room");
        let mut inner = held(&self.inner);
        while inner.queued > 0 && inner.queued + need > BACKLOG && !self.abandoned.load(Acquire) {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            retained: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            translating: Mutex::new(()),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            live: Mutex::default(),
        }
    }

    fn done(&self) -> bool {
        // Acquire pairs with the Release after the closing chunk in run.
        self.done.load(Acquire)
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run`]).
    fn claim(self: &Arc<Self>) -> bool {
        let mut ready = held(&READY);
        match ready.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.remove(i);
                true
            }
            None => false,
        }
    }

    /// Waits until the chunks handed over so far are translated (and with
    /// `whole`, until it is done); translates it here if no thread of ours
    /// has taken it.
    fn wait(self: &Arc<Self>, whole: bool) {
        // Acquire pairs with publish's Release. translated and done acquire
        // the worker's Release after it has finished using the chunk.
        let target = self.handed.load(Acquire);
        let mut stall = TranslationStall::new(self.translated.load(Acquire), std::time::Instant::now());
        loop {
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            if self.claim() {
                self.run_guarded();
                continue;
            }
            let inner = held(&self.inner);
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            // Completion and chunk progress are published under inner. The
            // predicate check and the atomic unlock-and-wait cannot miss them.
            let (inner, _) = self.moved.wait_timeout(inner, std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| e.into_inner());
            let translated = self.translated.load(Acquire);
            drop(inner);
            if let Some(s) = stall.warning(translated, std::time::Instant::now())
                && !self.done() && (whole || translated < target)
            {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| tracing::warn!(progress = translated, target, whole,
                    "deferred lists: translation still pending after 5 s (said once)"));
                if s >= TranslationStall::LONG_S {
                    tracing::warn!(progress = translated, target, whole, s,
                        "deferred lists: still waiting for chunk translation");
                }
            }
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run())).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
    }

    /// Translates what there is.
    fn run(self: &Arc<Self>) {
        loop {
            let (chunk, mut back, prefix, replay) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    self.moved.notify_all();
                    return;
                };
                inner.queued -= chunk.len();
                // Room for a writer waiting ([`Self::keep_up`]) while this one translates.
                self.moved.notify_all();
                let prefix = std::mem::take(&mut inner.prefix_pending);
                (chunk, inner.back as This, prefix, inner.replay.take())
            };
            let route = if prefix {
                Route::Idle
            } else if replay.is_some() || (back.is_null() && native_compute(self.kind)) {
                classify(&chunk)
            } else {
                Route::DirectEnv
            };
            if back.is_null() {
                back = back_list(self.kind, route.native());
                held(&self.inner).back = back as usize;
            }
            #[cfg(feature = "diagnostics")]
            if replay.is_some() || held(&self.inner).route.is_none() {
                held(&self.inner).route = Some(route);
            }
            // (A global table is read under [`reading`], at each draw.)
            let translating = held(&self.translating);
            let translating_for = TranslatingFor::set(&self.abandoned);
            let direct = replay.is_some() && !route.native();
            let mut closed = false;
            if !direct {
                (_, closed) = translate_with(back, &chunk, &self.abandoned, !route.native());
            }
            let fallback = direct || (route.native() && super::compute_fallback(back));
            if fallback {
                let old = back;
                back = back_list(self.kind, false);
                {
                    let mut inner = held(&self.inner);
                    inner.back = back as usize;
                    #[cfg(feature = "diagnostics")]
                    if !direct { inner.route = Some(Route::GraphicsCmd); }
                }
                super::discard_back(old, closed);
                return_back(old as usize);
                if let Some(words) = &replay {
                    translate_with(back, words, &self.abandoned, true);
                }
                (_, closed) = translate_with(back, &chunk, &self.abandoned, true);
            } else if route.native() && !prefix {
                take_uploads(back, &chunk);
            }
            if route == Route::Idle && !fallback && closed {
                for part in super::host_lists_of(back) {
                    part.mark_binding_only();
                }
            }
            drop(translating_for);
            #[cfg(test)]
            let_go_tests::translated(&self.abandoned);
            drop(translating);
            // What a call reads is copied at the call (a view's record too):
            // nothing names a place in a chunk translated.
            if prefix && !fallback {
                held(&self.inner).replay = Some(chunk);
            } else if let Some(words) = replay {
                give_back([words, chunk]);
            } else {
                give_back([chunk]);
            }
            #[cfg(test)]
            let_go_tests::given_back(&self.abandoned);
            let mut inner = held(&self.inner);
            // Release pairs with wait's translated load and done's Acquire.
            self.translated.fetch_add(1, Release);
            if closed {
                inner.closed = true;
                self.done.store(true, Release);
            }
            drop(inner);
            self.moved.notify_all();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        #[cfg(test)]
        let at = std::ptr::from_mut(self) as usize;
        let abandoned = *self.abandoned.get_mut();
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        drop(give_back_pending_to(&WORDS, std::mem::take(&mut inner.chunks)));
        if inner.back != 0 {
            if abandoned {
                // What frame generation keeps for the list is never submitted:
                // it goes before the list may be another recording's.
                #[cfg(test)]
                let_go_tests::discarded(at);
                crate::dlssfg::discard_recording(inner.back as This);
            }
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            if abandoned {
                // SAFETY: a list of ours nobody else uses.
                unsafe { &mut *(inner.back as *mut List) }.never_runs();
            }
            return_back(inner.back);
        }
    }
}

fn return_back(back: usize) {
    const BACKS_MOST: usize = 256;
    // One without a host side (none could be made, or a test's) is not handed out again.
    // SAFETY: a list of ours nobody uses.
    let host = unsafe { &(*(back as *const List)).host };
    let keep = host.as_ref().is_some_and(|h| {
        let mut backs = held(&BACKS[usize::from(h.compute_list)]);
        (backs.len() < BACKS_MOST).then(|| backs.push(back)).is_some()
    });
    if !keep {
        // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
        unsafe { drop(Box::from_raw(back as *mut List)) };
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32, compute: bool) -> This {
    if let Some(back) = held(&BACKS[usize::from(compute)]).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind, compute)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn threads_for(cpus: usize, explicit: Option<usize>, cap_16t: bool) -> usize {
    if let Some(n) = explicit.filter(|&n| n != 0) {
        return n.min(MOST_THREADS);
    }
    // All but two, at most 8 (the best of 4, 8, 16 and 32 at a heavy spot
    // on 36 logical CPUs, round 7; more contend inside translation). Up to 12
    // logical CPUs all but two: on 6 cores / 12 threads 10 beat 8 in every
    // pair and 12 tied 10, and 4 lost the whole gain (larpcity/larp#2837).
    let most = if cpus <= 12 { 10 } else { 8 };
    let default = cpus.saturating_sub(2).clamp(1, most);
    // Adapt the six-translator experiment from Vodka: leave room for frame
    // recording on 14–16 logical processors, only by explicit opt-in.
    // These workers are unbound in larp; use the full available count,
    // not the faster-core mask. Do not disturb our measured 12T default.
    if cap_16t && (14..=16).contains(&cpus) { default.min(6) } else { default }
}

fn threads() -> usize {
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    let explicit = larp_core::switch::number::<usize>("LARP_THIN_THREADS");
    let cap_16t = larp_core::switch::asked("LARP_THIN_CAP_16T") == Some(true);
    threads_for(cpus, explicit, cap_16t)
}

/// The queue and each worker's mark are read one after the other, not at one
/// moment. A worker counts from the start of a recording to its end, its waits
/// for locks and the driver included; what a title thread translates itself
/// is in no count here.
#[cfg(feature = "diagnostics")]
fn worker_report() {
    let queued = held(&READY).len();
    let pool_workers_translating = ACTIVE.iter().filter(|worker| worker.0.load(Relaxed)).count();
    let started = STARTED.load(Relaxed);
    tracing::info!(
        started,
        pool_workers_translating,
        queued,
        "deferred-list worker snapshot"
    );
}

#[cfg(test)]
#[test]
fn thin_worker_sizing_preserves_defaults_and_only_caps_requested_cpu_range() {
    // Default and explicit zero are exactly the previous sizing function.
    for cpus in 0..=128usize {
        let most = if cpus <= 12 { 10 } else { 8 };
        let old = cpus.saturating_sub(2).clamp(1, most);
        assert_eq!(threads_for(cpus, None, false), old);
        assert_eq!(threads_for(cpus, Some(0), false), old);
        assert_eq!(threads_for(cpus, None, true),
            if (14..=16).contains(&cpus) { 6 } else { old });
        for cap in [false, true] {
            for n in [1, 6, 8, 12, MOST_THREADS, usize::MAX] {
                assert_eq!(threads_for(cpus, Some(n), cap), n.min(MOST_THREADS));
            }
        }
    }
}

fn start() {
    let n = threads();
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            SHARD.set(i.min(MOST_THREADS - 1));
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        if let Some(r) = ready.pop_front() {
                            break r;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                #[cfg(feature = "diagnostics")]
                let _active = ActiveGuard::enter(&ACTIVE[i]);
                recording.run_guarded();
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("larp-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        } else {
            #[cfg(feature = "diagnostics")]
            STARTED.fetch_add(1, Relaxed);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::host::on_report(worker_report);
    tracing::info!(threads = n, "deferred lists: list calls are written down and translated by threads of ours (unset or LARP_DEFER_LISTS=0 turns this off)");
}

/// The front of a title list whose calls are written down.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    front(this).external(false)
}

/// Flush the stream for an external ray tracing build or dispatch.
pub(super) fn for_rt(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    front(this).external(true)
}

impl Front {
    fn external(&mut self, _rt: bool) -> This {
        #[cfg(feature = "diagnostics")]
        { self.split = Some(merge::Split::External); }
        self.state_only = false;
        #[cfg(feature = "diagnostics")]
        let rt_first = _rt && self.classify_whole && !self.words.is_empty();
        // The call names memory as one written down does, and may be the only one.
        if !self.placed && !self.closed && self.recording.is_some() {
            self.take_place();
        }
        self.hand_over_now();
        let Some(recording) = &self.recording else { return std::ptr::null() };
        recording.wait(false);
        // Only this first handoff can select DIRECT. Classification of
        // earlier commands in the prefix takes precedence over the RT call.
        #[cfg(feature = "diagnostics")]
        if rt_first {
            let mut inner = held(&recording.inner);
            if inner.route == Some(Route::EarlyFed) {
                inner.route = Some(Route::Rt);
            }
            return inner.back as This;
        }
        recording.back()
    }
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

// Only scalar state and inline data. No descriptors, views, resource accesses,
// barriers, waits, queries or writes. In particular a draw's heap accesses
// cannot be inferred from its arguments. Unknown commands fail closed.
fn state_only_chunk(mut words: &[u64]) -> bool {
    while let Some((&header, rest)) = words.split_first() {
        let Some((_, tail)) = rest.split_at_checked((header >> 16) as usize) else { return false };
        let op = header & 0xffff;
        if !matches!(op, RESET | CLOSE | VIEWPORTS | SCISSORS | BLEND_FACTOR | COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS)
            && ![Plain::TOPOLOGY, Plain::STENCIL_REF, Plain::DEPTH_BOUNDS, Plain::QUAD_MASK,
                Plain::COMPUTE_CONSTANT, Plain::GRAPHICS_CONSTANT].into_iter().any(|p| p as u64 == op)
        {
            return false;
        }
        words = tail;
    }
    true
}

fn prefix_length(lists: &[This]) -> Option<usize> {
    let mut ready = 0;
    for (i, &list) in lists.iter().enumerate() {
        if !is_front(list) {
            return None;
        }
        let f = front(list);
        let recording = f.recording.as_ref()?;
        if !f.closed || f.submitted || recording.kind != 0 {
            return None;
        }
        if ready == i && recording.done() {
            ready += 1;
        } else if ready == 0 || !f.state_only {
            return None;
        }
    }
    (ready > 0 && ready < lists.len() && !crate::host::sendprep::repeated(lists)).then_some(ready)
}

fn uncut_head(b: &List) -> bool {
    !b.taken.load(Relaxed)
        && b.syncs.load(Relaxed) == 0
        && b.earlier.is_empty()
        && !super::waits_in(b)
}

impl crate::queue::EarlyPrefix for [This] {
    fn ready_prefix(&self) -> Option<usize> {
        let ready = prefix_length(self)?;
        for &list in &self[..ready] {
            let back = submitted_as(list);
            // SAFETY: prefix_length acquired each worker's done publication
            // after Close. The title owns the fronts through this call.
            let b = unsafe { back.cast::<List>().as_ref() }?;
            let h = b.host.as_ref()?;
            if !uncut_head(b) || h.released() || !crate::host::sendprep::early_safe(h) {
                return None;
            }
        }
        Some(ready)
    }
}

/// Whether any list in `lists` is a deferred front whose translation worker
/// has not finished yet (so `submitted(lists)` will wait on workers).
pub(crate) fn has_pending_work(lists: &[This]) -> bool {
    lists.iter().any(|&l| {
        is_front(l) && front(l).recording.as_ref().is_some_and(|r| !r.done())
    })
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
pub(crate) fn submitted(lists: &[This]) -> Vec<This> {
    let _counts = merge::enabled().then(|| merge::publish(lists));
    // A repeat names the same recording. finish is idempotent and marking
    // submitted here keeps the recording alive through the second pass.
    for &l in lists {
        if is_front(l) {
            let front = front(l);
            front.finish(false);
            front.submitted = true;
        }
    }
    let mut out = Vec::with_capacity(lists.len());
    for &l in lists {
        if !is_front(l) {
            #[cfg(feature = "diagnostics")]
            if super::kind_of(l) == Some(2) {
                count_route(Route::DirectEnv);
            }
            out.push(l);
            continue;
        }
        let front = front(l);
        let Some(recording) = front.recording.clone() else { continue };
        if !recording.done() {
            recording.wait(true);
        }
        let back = recording.back();
        if !back.is_null() {
            hand_live(&recording, back);
            if std::mem::take(&mut front.packed) {
                merge::retain_until_done(back, &recording);
            }
            #[cfg(feature = "diagnostics")]
            if recording.kind == 2 {
                count_route(held(&recording.inner).route.unwrap_or(Route::EarlyFed));
            }
            out.push(back);
        }
    }
    #[cfg(feature = "diagnostics")]
    if let Some(counts) = _counts {
        counts.finish(&out);
    }
    out
}

/// The list of ours `back`, which `recording` was translated into to its end,
/// stands in the order of lists from where the recording began: its last part,
/// which ends last. (Nothing where the recording is submitted again.)
fn hand_live(recording: &Recording, back: This) {
    let live = std::mem::take(&mut *held(&recording.live));
    if live.serial() == 0 {
        return;
    }
    // SAFETY: a list of ours, closed: its recording's until the title resets it.
    if let Some(host) = unsafe { &(*back.cast::<List>()).host } {
        host.live_since(live);
    }
}

/// Before the title rewrites a global block's table (once a frame): while the
/// returned guard lives, each persistent table this thread writes is kept from
/// the draws being translated, from its first write on ([`table_writing`]).
/// The caller lets one rewrite run at a time (the front end's lock): a rewrite
/// takes tables' locks in the order it writes them. (Waiting first for
/// everything handed over to be translated cost the title's threads ~119 ms a
/// frame at a heavy spot.)
pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

/// The title's persistent tables: 62 global blocks, two frame halves each. A
/// set of them is a `u128`; more tables would share locks.
const TABLES: usize = 128;

/// Per persistent table, a lock per translating thread (and one for the
/// others), each on its own cache line: a draw being translated reads a table
/// under its thread's ([`reading`]); a rewrite takes them all. With one lock
/// for all tables every draw stayed out of any rewrite: in a trace of a heavy
/// spot, seven or eight of eight translating threads stood at it a quarter of
/// the time a submission waited for them. A draw holds one table's lock at a
/// time and waits for no other, so a rewrite may take them in any order.
#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[Shard; SHARDS]; TABLES] = [const { [const { Shard(std::sync::RwLock::new(())) }; SHARDS] }; TABLES];

/// The locks a table has in use: one for each translating thread and one for
/// the others.
fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1)
}

thread_local! {
    /// This thread's lock of each table.
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// A rewrite is under way on this thread, the tables it has locked, and
    /// their locks.
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The let-go flag of the recording this thread translates ([`reading`]).
    static TRANSLATING_FOR: std::cell::Cell<*const AtomicBool> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// A rewrite of a global table under way on this thread (not `Send`: the locks
/// it takes are the thread's).
pub(crate) struct Rewriting(std::marker::PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        REWRITING.set(true);
        Rewriting(std::marker::PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        LOCKED.set(0);
        HELD.with_borrow_mut(Vec::clear);
        wake_readers();
    }
}

/// Whether this thread is rewriting a global table.
pub(crate) fn rewriting() -> bool {
    REWRITING.get()
}

/// Whether this thread holds tables in a rewrite.
fn holding() -> bool {
    REWRITING.get() && LOCKED.get() != 0
}

/// Persistent table `i` is about to be written on this thread: in a rewrite,
/// no draw reads it until the rewrite ends.
pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        // Tables past the locks' count share them (more waiting, no lock missed): said once.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(table = i, locks = TABLES, "deferred lists: a table past the lock count; it shares a lock"));
    }
    let table = i as usize % TABLES;
    if !REWRITING.get() || LOCKED.get() >> table & 1 != 0 {
        return;
    }
    HELD.with_borrow_mut(|held| {
        held.extend(LOCKS[table][..lanes()].iter().map(|s| s.0.write().unwrap_or_else(|e| e.into_inner())));
    });
    LOCKED.set(LOCKED.get() | 1 << table);
}

/// Around a draw's reading of persistent table `i` (`crate::draw`), with
/// calls written down: not while it is rewritten. `Err` if the list being
/// translated is let go of meanwhile: the title, maybe the thread that
/// rewrites the table, waits for the chunk ([`Front::leave`]), so the draw
/// is dropped.
pub(crate) fn reading(i: u32) -> Result<Option<std::sync::RwLockReadGuard<'static, ()>>, LetGo> {
    if !on() {
        return Ok(None);
    }
    read_or_let_go(table_lock(i)).map(Some)
}

/// A draw given up because its list was let go of ([`reading`]).
#[derive(Debug)]
pub(crate) struct LetGo;

/// [`TRANSLATING_FOR`] while a chunk is translated, put back after it even
/// when the translation panics (`Recording::run_guarded` goes on).
struct TranslatingFor(*const AtomicBool);

impl TranslatingFor {
    fn set(abandoned: &AtomicBool) -> Self {
        TranslatingFor(TRANSLATING_FOR.replace(std::ptr::from_ref(abandoned)))
    }
}

impl Drop for TranslatingFor {
    fn drop(&mut self) {
        TRANSLATING_FOR.set(self.0);
    }
}

fn table_lock(i: u32) -> &'static std::sync::RwLock<()> {
    &LOCKS[i as usize % TABLES][SHARD.get().min(lanes() - 1)].0
}

/// Told when a rewrite lets go of its tables and when a list is let go of.
static TABLE_GATE: Mutex<()> = Mutex::new(());
static TABLE_FREED: Condvar = Condvar::new();

fn wake_readers() {
    drop(held(&TABLE_GATE));
    TABLE_FREED.notify_all();
}

fn read_or_let_go(lock: &'static std::sync::RwLock<()>) -> Result<std::sync::RwLockReadGuard<'static, ()>, LetGo> {
    let read = || match lock.try_read() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    if let Some(guard) = read() {
        return Ok(guard);
    }
    let mut gate = held(&TABLE_GATE);
    loop {
        if let Some(guard) = read() {
            return Ok(guard);
        }
        let watched = TRANSLATING_FOR.get();
        // SAFETY: `Recording::run` points it at its own flag while it translates.
        if !watched.is_null() && unsafe { &*watched }.load(Acquire) {
            return Err(LetGo);
        }
        // (The timeout only guards against a wake-up missed.)
        gate = TABLE_FREED
            .wait_timeout(gate, std::time::Duration::from_millis(10))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    #[inline]
    fn retain(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);

impl Word for This {
    #[inline]
    fn word(self) -> u64 { self as u64 }
    #[inline]
    fn unword(w: u64) -> Self { w as This }
    #[inline]
    fn retain(self, front: &mut Front) { front.retain(self); }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let front = front(this);
            $(Word::retain($a, front);)*
            front.put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; made on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            $(const $op: u64 = Plain::$op as u64;)*
            match op {
                $($op => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
const GUEST_BOUNDARY: u64 = after(22);
// after(19) .. after(21): UAV clears and discards, recorded where the list has them (not in this line:
// its list table leaves those methods unimplemented, so they are not written down).

// A list cannot change type after Reset. Only a complete recording can
// prove that a later chunk or external call will not require graphics.
// Texture barriers can expand to depth-twin draws and clears. Indirect
// signatures, queries and foreign passes can also need DIRECT.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Native,
    Idle,
    EarlyFed,
    GraphicsCmd,
    LegacyBarrier,
    Indirect,
    #[cfg(feature = "diagnostics")]
    Rt,
    Copyback,
    DirectEnv,
}

impl Route {
    fn native(self) -> bool {
        matches!(self, Self::Native | Self::Idle)
    }
}

#[cfg(feature = "diagnostics")]
static ROUTES: RouteCounts = [const { AtomicU64::new(0) }; Route::DirectEnv as usize + 1];

#[cfg(feature = "diagnostics")]
type RouteCounts = [AtomicU64; Route::DirectEnv as usize + 1];

#[cfg(feature = "diagnostics")]
fn count_route(route: Route) {
    route.count(&ROUTES);
}

#[cfg(feature = "diagnostics")]
impl Route {
    fn count(self, counters: &RouteCounts) {
        counters[self as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(all(test, feature = "diagnostics"))]
#[test]
fn compute_route_counters_separate_fallbacks() {
    let counters = RouteCounts::default();
    for (i, route) in [Route::Native, Route::Idle, Route::EarlyFed, Route::GraphicsCmd,
        Route::LegacyBarrier, Route::Indirect, Route::Rt, Route::Copyback, Route::DirectEnv].into_iter().enumerate() {
        for _ in 0..=i {
            route.count(&counters);
        }
    }
    assert_eq!(counters.map(AtomicU64::into_inner), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
}

/// Submitted compute title lists since the previous report, including repeats.
#[cfg(feature = "diagnostics")]
pub(crate) fn report_routes(frames: f64) {
    merge::report(frames);
    let [native, idle, early, graphics, barriers, indirect, rt, copy, env] =
        ROUTES.each_ref().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed));
    let [dispatch, single, gfx, invalid, payload, split, alias, unknown, resource, twin, uav, state, after_i, after_b] =
        DETAILS.each_ref().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed));
    tracing::debug!("compute scan: indirect_dispatch={dispatch} indirect_single={single} indirect_graphics={gfx} indirect_invalid={invalid} blocked_after_indirect={after_i} blocked_after_legacy={after_b} legacy_barrier payload={payload} split={split} alias={alias} unknown={unknown} resource={resource} twin={twin} texture_uav={uav} state={state}");
    tracing::debug!("compute lists: native={} DIRECT early_fed={early} graphics_cmd={graphics} legacy_barrier={barriers} indirect={indirect} rt={rt} copyback={copy} direct_env={env}", native + idle);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detail {
    Dispatch, Single, Graphics, Invalid,
    Payload, Split, Alias, Unknown, Resource, Twin, TextureUav, State,
    #[cfg(feature = "diagnostics")]
    AfterIndirect,
    #[cfg(feature = "diagnostics")]
    AfterLegacy,
}

#[cfg(feature = "diagnostics")]
static DETAILS: [AtomicU64; Detail::AfterLegacy as usize + 1] = [const { AtomicU64::new(0) }; Detail::AfterLegacy as usize + 1];

#[cfg(feature = "diagnostics")]
fn detail(reason: Detail) {
    DETAILS[reason as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn compute_indirect(words: &[u64]) -> Detail {
    let &[sig, max, arguments, offset, count, count_offset] = words else { return Detail::Invalid };
    let Ok(max) = u32::try_from(max) else { return Detail::Invalid };
    let Some((stride, args)) = crate::signature::layout(sig as This) else { return Detail::Invalid };
    let Some(bytes) = super::indirect_record_bytes(args, stride, max.max(1)) else { return Detail::Invalid };
    let kind = args[0][0];
    if super::host_argument(kind) != 2 {
        return Detail::Graphics;
    }
    if max != 0 && (bytes > u64::from(u32::MAX)
        || super::indirect_address(arguments as This, offset, bytes).is_none()
        || (count != 0 && super::indirect_address(count as This, count_offset, 4).is_none()))
    {
        return Detail::Invalid;
    }
    if kind == 105 { Detail::Single } else { Detail::Dispatch }
}

fn compute_transition(states: [u32; 2], buffer: bool) -> bool {
    const COMPUTE_TEXTURE_STATES: u32 = 0x008 | 0x040 | 0x400 | 0x800;
    const COMPUTE_BUFFER_STATES: u32 = COMPUTE_TEXTURE_STATES | 1 | 0x200;
    let mask = if buffer { COMPUTE_BUFFER_STATES } else { COMPUTE_TEXTURE_STATES };
    // state_layout folds PIXEL_SHADER_RESOURCE into the same layout as non-pixel.
    states.into_iter().all(|s| s & !mask == 0 && (s & 0x408 == 0 || s.is_power_of_two()))
        && (buffer || crate::barriers::compute_layouts(states.map(crate::barriers::state_layout)))
}

fn compute_legacy(words: &[u64]) -> Result<(), Detail> {
    for b in Barrier::decode(words).ok_or(Detail::Payload)? {
        if b.flags != 0 { return Err(Detail::Split); }
        match b.kind {
            1 => return Err(Detail::Alias),
            2 if b.first.is_null() => continue,
            0 | 2 => {}
            _ => return Err(Detail::Unknown),
        }
        if !crate::resource::is_resource(b.first) { return Err(Detail::Resource); }
        let buffer = crate::resource::buffer_bytes(b.first).is_some();
        let texture = if buffer {
            None
        } else {
            let (_, desc) = crate::resource::texture_memory(b.first).ok_or(Detail::Resource)?;
            if crate::resource::depth_and_unordered(b.first) { return Err(Detail::Twin); }
            if b.kind == 2 { return Err(Detail::TextureUav); }
            Some(desc)
        };
        if b.kind == 0 {
            let states = [(b.second >> 32) as u32, b.last as u32];
            if !compute_transition(states, buffer) { return Err(Detail::State); }
            if (states[0] | states[1]) & 0x008 != 0 && texture.is_some_and(|desc| desc.flags() & 0x4 == 0) {
                return Err(Detail::TextureUav);
            }
        }
    }
    Ok(())
}

fn classify(words: &[u64]) -> Route {
    #[cfg(feature = "diagnostics")]
    let mut allowed = [false; 2];
    let route = scan(words, #[cfg(feature = "diagnostics")] &mut allowed);
    #[cfg(feature = "diagnostics")]
    if !route.native() {
        if allowed[0] { detail(Detail::AfterIndirect); }
        if allowed[1] { detail(Detail::AfterLegacy); }
    }
    route
}

fn scan(mut words: &[u64], #[cfg(feature = "diagnostics")] allowed: &mut [bool; 2]) -> Route {
    #[cfg(feature = "diagnostics")]
    if crate::passrec::on() {
        return Route::DirectEnv;
    }
    let mut route = Route::Idle;
    while let Some((&header, rest)) = words.split_first() {
        let Some((args, remaining)) = rest.split_at_checked((header >> 16) as usize) else { return Route::EarlyFed };
        words = remaining;
        match header & 0xffff {
            CLOSE if words.is_empty() => return route,
            RESET | UPLOAD | HEAPS | COMPUTE_CONSTANTS => {}
            TABLE | ROOT_VIEW if args.first().is_some_and(|v| v & 1 != 0) => {}
            BARRIER_GROUPS if compute_groups(args) => route = Route::Native,
            BARRIER => {
                if let Err(_reason) = compute_legacy(args) {
                    #[cfg(feature = "diagnostics")]
                    detail(_reason);
                    return Route::LegacyBarrier;
                }
                #[cfg(feature = "diagnostics")]
                { allowed[1] = true; }
                route = Route::Native;
            }
            op if op == Plain::EXECUTE_INDIRECT as u64 => {
                let reason = compute_indirect(args);
                #[cfg(feature = "diagnostics")]
                detail(reason);
                if !matches!(reason, Detail::Dispatch | Detail::Single) {
                    return Route::Indirect;
                }
                #[cfg(feature = "diagnostics")]
                { allowed[0] = true; }
                route = Route::Native;
            }
            op if [COPY_TEXTURE, Plain::COPY_BUFFER as u64, Plain::COPY_RESOURCE as u64,
                Plain::COPY_RESOURCE_X as u64, Plain::COPY_MEMORY as u64].contains(&op) => return Route::Copyback,
            op if [Plain::COMPUTE_CONSTANT, Plain::COMPUTE_VIEW, Plain::SET_PIPELINE, Plain::SYNC_CACHE]
                .into_iter().any(|plain| plain as u64 == op) => {}
            op if [Plain::DISPATCH, Plain::DISPATCH_X, Plain::WRITE32, Plain::WRITE64,
                Plain::WAIT_VALUE, Plain::WAIT_VALUE64, Plain::SYNC_WAIT]
                .into_iter().any(|plain| plain as u64 == op) => route = Route::Native,
            _ => return Route::GraphicsCmd,
        }
    }
    Route::EarlyFed
}

#[test]
fn compute_chunk_budget_and_routes() {
    let mut front = Front::default();
    front.recording = Some(Arc::new(Recording::new(2)));
    front.classify_whole = true;
    for _ in 0..CHUNK {
        front.put(Plain::DISPATCH as u64, &[]);
    }
    assert_eq!(front.words.len(), CHUNK);
    assert_eq!(front.recording.as_ref().unwrap().handed.load(Acquire), 0);
    front.words.push(CLOSE);
    assert_eq!(classify(&front.words), Route::Native);
    front.words.clear();
    assert!(!defer_chunk(false, CHUNK));
    assert!(!defer_chunk(true, BACKLOG));
    assert_eq!(classify(&[RESET, CLOSE]), Route::Idle);
    for (op, route) in [(BARRIER, Route::LegacyBarrier), (Plain::EXECUTE_INDIRECT as u64, Route::Indirect),
        (COPY_TEXTURE, Route::Copyback), (TARGETS, Route::GraphicsCmd), (Plain::DISPATCH as u64, Route::Native)] {
        assert_eq!(classify(&[RESET, op, CLOSE]), route);
    }
    assert_eq!(classify(&[RESET, Plain::DISPATCH as u64]), Route::EarlyFed);
}

#[cfg(test)]
fn compute_stream(words: &[u64]) -> bool {
    classify(words).native()
}

// The packed stream stores a group's sync and access pairs as two words.
fn compute_groups(args: &[u64]) -> bool {
    packed_groups(args, crate::barriers::compute_record)
}

fn packed_groups(args: &[u64], mut accept: impl FnMut(u32, &[u64]) -> bool) -> bool {
    let [n, 1, rest @ ..] = args else { return false };
    if *n > u64::from(MOST_GROUPS) { return false; }
    let Some((headers, mut records)) = rest.split_at_checked(*n as usize) else { return false };
    for &header in headers {
        let kind = header as u32;
        let Some((bytes, _)) = record_layout(kind) else { return false };
        for _ in 0..(header >> 32) {
            let Some((record, tail)) = records.split_at_checked(bytes.div_ceil(8)) else { return false };
            if !accept(kind, record) {
                return false;
            }
            records = tail;
        }
    }
    records.is_empty()
}

#[test]
fn compute_requires_a_complete_graphics_free_recording() {
    let dispatch = Plain::DISPATCH as u64;
    assert!(compute_stream(&[RESET | 1 << 16, 0, dispatch | 3 << 16, 1, 1, 1, CLOSE]));
    assert!(!compute_stream(&[RESET, dispatch]));
    for op in [TARGETS, CLEAR_DSV, CLEAR_RTV, Plain::DRAW as u64, Plain::BEGIN_QUERY as u64,
        Plain::EXECUTE_INDIRECT as u64, BARRIER] {
        assert!(!compute_stream(&[RESET, dispatch, op, CLOSE]));
    }
    assert!(compute_groups(&[1, 1, 1 << 32, 0x80_0000_0080, 0]));
    assert!(!compute_groups(&[1, 1, 1 << 32, 0x40_0000_0080, 0]));
    assert!(compute_groups(&[1, 1, (1 << 32) | 2, 0x80_0000_0080, 0, 0, 0, 0]));
    assert!(!compute_groups(&[1, 1, (1 << 32) | 1, 0x80_0000_0080, 0, 2, 0, 0, 0, 0, 0]));
}

#[cfg(test)]
fn guest_resource(texture: bool, flags: u32) -> windows::core::IUnknown {
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
    use windows::core::Interface;
    use std::ptr::{from_ref, null};
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: if texture { D3D12_RESOURCE_DIMENSION_TEXTURE2D } else { D3D12_RESOURCE_DIMENSION_BUFFER },
        Width: 64, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        Layout: if texture { D3D12_TEXTURE_LAYOUT_UNKNOWN } else { D3D12_TEXTURE_LAYOUT_ROW_MAJOR },
        Format: if !texture { DXGI_FORMAT_UNKNOWN } else if flags == 6 { DXGI_FORMAT_D32_FLOAT } else { DXGI_FORMAT_R8G8B8A8_UNORM },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAGS(flags as i32), ..Default::default()
    };
    let mut raw = null();
    assert_eq!(crate::resource::create_committed(null(), from_ref(&heap).cast(), 0, from_ref(&desc).cast(),
        0, null(), &crate::resource::PAGEABLE_IIDS[0], &mut raw), S_OK);
    // SAFETY: successful creation transfers an owned guest COM reference.
    unsafe { windows::core::IUnknown::from_raw(raw.cast_mut().cast()) }
}

#[test]
fn indirect_requires_dispatch_and_complete_ranges() {
    use windows::core::Interface;
    let buffer = guest_resource(false, 0);
    let b = buffer.as_raw() as u64;
    assert_eq!(compute_indirect(&[0; 5]), Detail::Invalid);
    assert_eq!(compute_indirect(&[0; 6]), Detail::Invalid);
    for (kind, expected) in [(0, Detail::Graphics), (1, Detail::Graphics), (10, Detail::Graphics),
        (99, Detail::Invalid), (2, Detail::Dispatch), (105, Detail::Single)] {
        let sig = crate::signature::test_signature(20, vec![[kind, 0, 0, 0]]);
        let ptr = std::ptr::from_ref(sig.as_ref()) as u64;
        let args = [ptr, 3, b, 4, b, 60];
        assert_eq!(compute_indirect(&args), expected);
        if matches!(kind, 2 | 105) {
            let op = Plain::EXECUTE_INDIRECT as u64 | (6 << 16);
            let mut words = vec![op];
            words.extend(args);
            words.push(CLOSE);
            assert_eq!(classify(&words), Route::Native);
            words.insert(7, Plain::DRAW as u64);
            assert_eq!(classify(&words), Route::GraphicsCmd);
            for (slot, bad) in [(1, u32::MAX as u64), (1, u64::MAX), (2, 0), (3, 2), (3, 8),
                (3, u64::MAX - 3), (5, 1), (5, 64), (5, u64::MAX - 3)] {
                let mut invalid = args;
                invalid[slot] = bad;
                assert_eq!(compute_indirect(&invalid), Detail::Invalid, "{invalid:?}");
            }
            assert_eq!(compute_indirect(&[ptr, 0, 0, 0, 0, 0]), expected);
        }
    }
    for (stride, count) in [(8, 1), (13, 1), (24, 2), (12, 0)] {
        let sig = crate::signature::test_signature(stride, vec![[2, 0, 0, 0]; count]);
        assert_eq!(compute_indirect(&[std::ptr::from_ref(sig.as_ref()) as u64, 1, b, 0, 0, 0]), Detail::Invalid);
    }
}

#[test]
fn legacy_texture_uav_entry_requires_flag() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0);
    assert_eq!(compute_legacy(&[1, 0, texture.as_raw() as u64, 0, 0x008]), Err(Detail::TextureUav));
}

#[test]
fn legacy_texture_uav_exit_requires_flag() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0);
    assert_eq!(compute_legacy(&[1, 0, texture.as_raw() as u64, 0x008 << 32, 0]), Err(Detail::TextureUav));
}

#[test]
fn legacy_texture_uav_allows_flagged_transitions() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0x4);
    let t = texture.as_raw() as u64;
    assert_eq!(compute_legacy(&[2, 0, t, 0, 0x008, 0, t, 0x008 << 32, 0]), Ok(()));
}

#[test]
fn legacy_validates_every_raw_state_before_layout_conversion() {
    use windows::core::Interface;
    let buffer = guest_resource(false, 0);
    let texture = guest_resource(true, 0);
    let twin = guest_resource(true, 6);
    let (b, t) = (buffer.as_raw() as u64, texture.as_raw() as u64);
    assert_eq!(compute_legacy(&[0]), Ok(()));
    assert_eq!(compute_legacy(&[2, 2, 0, 0, 0, 2, b, 0, 0]), Ok(()));
    assert_eq!(compute_legacy(&[2, 0, b, 0x201 << 32, 8, 0, t, 0x40 << 32, 0x400]), Ok(()));
    for state in [0x80, 0xc0, 0x4, 0x408, 0x48, 0x400000, 0x80000000] {
        assert_eq!(compute_legacy(&[2, 2, b, 0, 0, 0, t, state << 32, 0]), Err(Detail::State));
        assert_eq!(compute_legacy(&[1, 0, b, 0, state]), Err(Detail::State));
    }
    assert_eq!(compute_legacy(&[1, 0, t, 0, 0x200]), Err(Detail::State));
    assert_eq!(compute_legacy(&[1, 0, twin.as_raw() as u64, 0, 8]), Err(Detail::Twin));
    assert_eq!(compute_legacy(&[1, 2, t, 0, 0]), Err(Detail::TextureUav));
    assert_eq!(compute_legacy(&[1, 1, b, 0, 0]), Err(Detail::Alias));
    assert_eq!(compute_legacy(&[1, 1 << 32, b, 0, 0]), Err(Detail::Split));
    assert_eq!(compute_legacy(&[1, 9, b, 0, 0]), Err(Detail::Unknown));
    for bad in [&[0, 0][..], &[1, 2, b, 0], &[u64::MAX]] {
        assert_eq!(compute_legacy(bad), Err(Detail::Payload));
    }
    assert_eq!(classify(&[BARRIER | 1 << 16, 0, Plain::DRAW as u64, CLOSE]), Route::GraphicsCmd);
}

/// Run with native_compute -- --ignored --test-threads=1 --nocapture.
#[test]
#[ignore = "requires native D3D12 compute and the Debug Layer"]
fn native_compute_legacy_barriers() {
    use windows::core::Interface;
    if !native_compute(2) || matches!(crate::host::host_vendor(), 0 | 0x1414) {
        eprintln!("SKIPPED: no native compute hardware route");
        return;
    }
    let host = crate::host::host().expect("native route has a host");
    let debug = crate::barriers::scope_hardware_test::Callback::strict(host).expect("enable Debug Layer");
    let buffer = guest_resource(false, 0);
    let texture = guest_resource(true, 0);
    let mut list = super::boxed(2, std::ptr::null(), super::Made::Front);
    let this = std::ptr::from_mut(&mut *list).cast_const().cast();
    list.thin.begin(2, std::ptr::null());
    let entries = [UAV_BARRIER, Barrier { first: buffer.as_raw().cast(), ..UAV_BARRIER },
        Barrier { kind: 0, first: buffer.as_raw().cast(), last: 0x200, ..UAV_BARRIER },
        Barrier { kind: 0, first: texture.as_raw().cast(), last: 0x800, ..UAV_BARRIER },
        Barrier { kind: 0, first: texture.as_raw().cast(), second: 0x800 << 32, ..UAV_BARRIER }];
    barrier(this, entries.len() as u32, entries.as_ptr());
    barrier(this, 0, std::ptr::null());
    list_close(this);
    let translated = submitted(&[this]);
    let runs = super::host_lists_of(translated[0]);
    assert!(!runs.is_empty() && runs.iter().all(|l| l.compute_list));
    host.execute(&runs);
    debug.assert_no_warnings();
}

/// Run alone with cargo test -p larp-gpu --lib native_compute_stream -- --ignored --nocapture
#[test]
#[ignore = "requires a compatible D3D12 hardware device"]
fn native_compute_stream() {
    if !native_compute(2) || matches!(crate::host::host_vendor(), 0 | 0x1414) {
        eprintln!("SKIPPED: no native compute hardware route");
        return;
    }
    let host = crate::host::host().expect("native route has a host");
    let debug = crate::barriers::scope_hardware_test::Callback::strict(host);
    if crate::host::d3d12_debug_on() {
        assert!(debug.is_some(), "D3D12 Debug Layer unavailable");
    }
    // Run each route twice so that resetting a pooled back is covered too.
    for fallback in [false, true, false, true] {
        let mut list = super::boxed(2, std::ptr::null(), super::Made::Front);
        let this = std::ptr::from_mut(&mut *list).cast_const().cast();
        list.thin.begin(2, std::ptr::null());
        if fallback {
            // Fixed-function state is sufficient to require DIRECT.
            topology(this, 4);
        }
        sync_wait(this, 0, 0, 0, 0);
        list_close(this);
        let translated = submitted(&[this]);
        let runs = super::host_lists_of(translated[0]);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].compute_list, !fallback);
        // Give the stream's global barrier a real copy to synchronize.
        let work = host.counted_list(true, super::native_kind(!fallback)).unwrap();
        let _textures = crate::barriers::scope_hardware_test::copy_work(&work);
        work.close();
        host.execute(&[&work, runs[0]]);
        // SAFETY: the synchronous submission has completed on this live device.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submission completed");
        if let Some(callback) = &debug {
            callback.assert_no_warnings();
        }
    }
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    super::title_records();
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`).
struct Upload(Vec<u8>, u64, u64);

/// Moves the blocks of the `UPLOAD`s in `words`, which no translation
/// takes, to `kept`.
fn keep_uploads(words: &[u64], kept: &mut Vec<Vec<u8>>) {
    let mut i = 0;
    while i < words.len() {
        let (op, len) = (words[i] & 0xffff, (words[i] >> 16) as usize);
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once, in words never handed over.
            let Upload(block, ..) = *unsafe { Box::from_raw(words[i + 1] as *mut Upload) };
            kept.push(block);
        }
        i += 1 + len;
    }
}

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let f = front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        // Not null: without the deferral a block is handed out whatever the
        // list's state, and the title reads through what it is given.
        f.unrecorded.push(block);
        return place;
    }
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload(block, place as u64, size));
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if count == 0 || !barriers.is_null() {
        // A zero-count call is a flush marker even when the pointer is null.
        // SAFETY: for nonzero counts, the title provides the barrier slice.
        unsafe { record_barrier_call(front(this), count, barriers) };
    }
    0
}

/// In calls of at most a group's records: in order, the same barriers.
fn record_barriers(front: &mut Front, barriers: &[Barrier]) {
    if barriers.is_empty() {
        // The direct path still flushes the barriers batched before it.
        front.put(BARRIER, &[0]);
    }
    for piece in barriers.chunks(MOST_RECORDS as usize) {
        for b in piece {
            front.retain(b.first);
            if b.kind == 1 { front.retain(b.second as This); }
        }
        front.put_with(BARRIER, &[piece.len() as u64], &[bytes_of(piece.as_ptr(), piece.len())]);
    }
}

/// # Safety
/// For a nonzero count and a non-null pointer, the caller provides an
/// initialized, readable slice of that many barriers for the call.
#[inline]
unsafe fn record_barrier_call(front: &mut Front, count: u32, barriers: *const Barrier) {
    if count == 0 {
        record_barriers(front, &[]);
    } else if !barriers.is_null() {
        // SAFETY: the caller guarantees the slice when count and pointer are nonzero.
        record_barriers(
            front,
            unsafe { std::slice::from_raw_parts(barriers, count as usize) },
        );
    }
}

use crate::barriers::{Group, MOST_GROUPS, MOST_RECORDS, record_layout};

/// Records a pre-validated group list in the deferred command stream.
fn record_barrier_groups(front: &mut Front, gs: &[Group]) {
    if gs.len() > MOST_GROUPS as usize {
        front.put(BARRIER_GROUPS, &[gs.len() as u64, 0]);
        return;
    }
    // Retain title resources named by texture and buffer barrier records.
    for g in gs {
        let Some((size, Some(offset))) = record_layout(g.kind) else { continue };
        if g.records.is_null() { continue; }
        for i in 0..g.count as usize {
            // SAFETY: the title passes `count` records of the kind's size.
            let p = unsafe { g.records.add(i * size + offset).cast::<usize>().read_unaligned() };
            front.retain(p as This);
        }
    }
    // Avoid zeroing the unused tails; only the prefixes below are initialized.
    let mut args =
        [const { std::mem::MaybeUninit::<u64>::uninit() }; MOST_GROUPS as usize + 2];
    let mut blobs =
        [const { std::mem::MaybeUninit::<&[u8]>::uninit() }; MOST_GROUPS as usize];
    let args_len = gs.len() + 2;
    args[0].write(gs.len() as u64);
    args[1].write(1);
    for (i, g) in gs.iter().enumerate() {
        args[i + 2].write(u64::from(g.kind) | u64::from(g.count) << 32);
        let size = record_layout(g.kind).map_or(0, |(size, _)| size);
        blobs[i].write(bytes_of(g.records, size * g.count as usize));
    }
    // SAFETY: the prefixes passed to `put_with` were initialized above.
    let args = unsafe { std::slice::from_raw_parts(args.as_ptr().cast::<u64>(), args_len) };
    let blobs = unsafe { std::slice::from_raw_parts(blobs.as_ptr().cast::<&[u8]>(), gs.len()) };
    front.put_with(BARRIER_GROUPS, args, blobs);
}

/// The groups and their records are copied as `(count, carried)`, then each
/// group's kind/count and record bytes. If groups cannot be carried (unknown
/// kind, invalid records, or too many), the consumer treats the call as a
/// full barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            record_layout(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    record_barrier_groups(front(this), gs);
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let front = front(this);
    if count != 0 {
        // SAFETY: the title passes `count` heaps.
        for heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            front.retain(*heap);
        }
    }
    front.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    front(this).put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32, handle, noted.unwrap_or(0)],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    let front = front(this);
    for i in 0..count {
        // SAFETY: as above.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        front.retain_view(crate::descriptor::rtv_record(handle));
    }
    front.retain_view(crate::descriptor::dsv_record(depth));
    front.put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    let front = front(this);
    front.retain_view(crate::descriptor::rtv_record(handle));
    front.put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    let front = front(this);
    front.retain_view(crate::descriptor::dsv_record(handle));
    front.put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    let front = front(this);
    // SAFETY: both checked above; the title passes its copy locations.
    front.retain(unsafe { (*dst).resource });
    front.retain(unsafe { (*src).resource });
    front.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

/// Moves the `UPLOAD` blocks borrowed during a speculative compute pass
/// onto `list` once that pass succeeds without falling back to DIRECT.
fn take_uploads(list: This, words: &[u64]) {
    // SAFETY: a back list owned exclusively by this translating thread.
    let back = unsafe { &mut *list.cast_mut().cast::<List>() };
    let mut uploads = back.uploads.lock().unwrap_or_else(|e| e.into_inner());
    let before = uploads.len();
    keep_uploads(words, &mut uploads);
    if uploads.len() > before {
        back.has_uploads.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Makes the calls of a stream on `list`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
#[cfg(test)]
fn translate(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    translate_with(list, stream, abandoned, true)
}

fn translate_with(list: This, stream: &[u64], abandoned: &AtomicBool, consume_uploads: bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    #[cfg(test)]
    let_go_tests::pause(abandoned);
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        // At each call: the title, waiting for the chunk (maybe under a
        // rewrite's locks), gets its list back as soon as it may.
        skip = skip || abandoned.load(Acquire);
        if op == UPLOAD {
            if consume_uploads {
                // SAFETY: made by `allocate_upload`, named once.
                let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
                // SAFETY: a list of ours, which this thread translates.
                let back = unsafe { &mut *list.cast_mut().cast::<List>() };
                back.uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
                back.has_uploads.store(true, std::sync::atomic::Ordering::Relaxed);
                if back.host.is_some() && !skip {
                    back.state.with(|state| state.upload_block(place, size));
                }
            } else {
                // SAFETY: borrowed for the speculative pass; owned until `take_uploads`
                // or a DIRECT replay consumes it once.
                let Upload(_, place, size) = unsafe { &*(w[0] as *const Upload) };
                let back = unsafe { &mut *list.cast_mut().cast::<List>() };
                if back.host.is_some() && !skip {
                    back.state.with(|state| state.upload_block(*place, *size));
                }
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if !run_plain(op, list, w) {
            let n = w.first().map_or(0, |&n| n as usize);
            match op {
                RESET => super::reset_list(list, w[0] as This),
                GUEST_BOUNDARY => merge::boundary(list, w[0] as This),
                CLOSE => {
                    super::close(list);
                    closed = true;
                }
                BARRIER => {
                    if let Some(entries) = Barrier::decode(w) {
                        super::barrier(list, entries.len() as u32, entries.as_ptr());
                    }
                }
                BARRIER_GROUPS => {
                    let carried = w.get(1) == Some(&1);
                    if !carried || n > MOST_GROUPS as usize {
                        super::barrier_groups(list, n as u32, std::ptr::null());
                    } else {
                        let mut groups = [const { std::mem::MaybeUninit::<Group>::uninit() }; MOST_GROUPS as usize];
                        let mut from = 2 + n;
                        for k in 0..n {
                            let head = w[2 + k];
                            let (kind, count) = (head as u32, (head >> 32) as u32);
                            let bytes = record_layout(kind).map_or(0, |(size, _)| size) * count as usize;
                            groups[k].write(Group { kind, count, records: at(w, from, bytes) });
                            from += bytes.div_ceil(8);
                        }
                        // SAFETY: the first `n` entries were initialized above.
                        super::barrier_groups(list, n as u32, groups.as_ptr().cast());
                    }
                }
                VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
                SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
                BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
                HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
                COMPUTE_CONSTANTS => {
                    state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
                }
                GRAPHICS_CONSTANTS => {
                    state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
                }
                TABLE => {
                    let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                    let (handle, layout) = (w[1], noted.then_some(w[2]));
                    set_state_behind_work(list, |_, s| s.set_table_noted(compute, slot, handle, layout));
                }
                ROOT_VIEW => {
                    let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                    let (address, size) = (w[1], w[2]);
                    with_work(list, |_, s| s.set_view(compute, slot, address, size));
                }
                INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
                VERTEX_BUFFERS => {
                    let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                    state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
                }
                TARGETS => {
                    let mut handles = [0u64; 8];
                    let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                    for (k, h) in handles.iter_mut().enumerate().take(n) {
                        if w[1] >> k & 1 != 0 {
                            *h = place(k);
                        }
                    }
                    let depth = if w[2] != 0 { place(n) } else { 0 };
                    state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
                }
                CLEAR_RTV => {
                    super::clear_rtv(list, w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
                }
                CLEAR_DSV => {
                    super::clear_dsv(
                        list,
                        w[3..].as_ptr() as u64,
                        w[1] as u32,
                        Word::unword(w[2]),
                        (w[1] >> 32) as u8,
                        n as u32,
                        at(w, 3 + RECORD, n),
                    );
                }
                COPY_TEXTURE => {
                    let step = size_of::<CopyLocation>().div_ceil(8);
                    let boxed = (w[1] >> 32) as usize;
                    super::copy_texture_region(
                        list,
                        at_or(w, 2),
                        w[0] as u32,
                        (w[0] >> 32) as u32,
                        w[1] as u32,
                        at_or(w, 2 + step),
                        at(w, 2 + 2 * step, boxed),
                    );
                }
                _ => {}
            }
        }
        if !consume_uploads && super::compute_fallback(list) {
            break;
        }
    }
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, super::ignored_state as *const ()),
];

#[cfg(test)]
mod early_tests {
    use super::*;
    use crate::queue::EarlyPrefix;

    fn pending() -> Box<List> {
        let mut list = super::super::boxed(0, std::ptr::null(), Made::Front);
        list.thin.begin(0, std::ptr::null());
        list.thin.buffer_direct = false;
        // Keep the worker away until the test submits or translates the list.
        held(&list.thin.recording.as_ref().unwrap().inner).scheduled = true;
        list.thin.close();
        list
    }

    #[test]
    fn early_prefix_requires_a_ready_head_unique_lists_and_a_proven_tail() {
        let mut first = pending();
        let mut last = pending();
        let a: This = std::ptr::from_mut(&mut *first).cast();
        let b: This = std::ptr::from_mut(&mut *last).cast();
        let head = first.thin.recording.clone().unwrap();
        held(&head.inner).back = Box::into_raw(list_for_test(Object::new(&LIST_FUNCTIONS), None)) as usize;
        assert_eq!(prefix_length(&[a, b]), None);
        let certified = last.thin.state_only;
        head.run();
        assert_eq!(prefix_length(&[a, b]), certified.then_some(1));
        last.thin.state_only = true;
        assert_eq!(prefix_length(&[a, b]), Some(1));
        assert_eq!(prefix_length(&[b, a]), None);
        assert_eq!(prefix_length(&[a, a, b]), None);
        assert_eq!(prefix_length(&[a, b, b]), None);
        assert_eq!(prefix_length(&[a]), None);
        first.thin.submitted = true;
        assert_eq!(prefix_length(&[a, b]), None);
        first.thin.submitted = false;
        last.thin.state_only = false;
        assert_eq!(prefix_length(&[a, b]), None);
    }

    #[test]
    fn early_prefix_rejects_cut_taken_and_synchronized_lists() {
        let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), None);
        back.gate.push(super::super::ValueWait::for_test(0, 8, 0, None));
        assert!(!uncut_head(&back));
        back.gate.clear();
        assert!(uncut_head(&back));
        back.taken.store(true, Relaxed);
        assert!(!uncut_head(&back));
        back.taken.store(false, Relaxed);
        back.syncs.store(1, Relaxed);
        assert!(!uncut_head(&back));
    }

    #[test]
    fn early_tail_rejects_resource_commands_even_in_previous_chunks() {
        assert!(state_only_chunk(&[RESET | 1 << 16, 0, Plain::TOPOLOGY as u64 | 1 << 16, 4, CLOSE]));
        for op in [BARRIER, TABLE, ROOT_VIEW, TARGETS, COPY_TEXTURE, UPLOAD, Plain::DRAW as u64,
            Plain::WAIT_VALUE as u64, Plain::WRITE64 as u64, Plain::COPY_BUFFER as u64, 0xffff]
        {
            assert!(!state_only_chunk(&[op, CLOSE]), "op {op}");
        }
        assert!(!state_only_chunk(&[VIEWPORTS | 2 << 16, 0]));
        let mut f = Front::default();
        f.begin(0, std::ptr::null());
        held(&f.recording.as_ref().unwrap().inner).scheduled = true;
        f.state_only = true;
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        f.hand_over_now();
        f.close();
        assert!(!f.state_only);
    }

    #[test]
    fn early_prefix_runs_preparation_once_before_joining_the_tail() {
        crate::host::alone_in_process::alone(module_path!(),
            "early_prefix_runs_preparation_once_before_joining_the_tail",
            &[("LARP_EARLY_PREFIX_SUBMIT", "1"), ("LARP_SUBMIT_AHEAD", "0"), ("LARP_DEFER_LISTS", "0"), ("LARP_GPU_TIMING", "0")],
            || {
                let Some(host) = crate::host::host() else {
                    eprintln!("skipped: no host GPU here");
                    return;
                };
                let mut first = pending();
                let mut last = pending();
                let a: This = std::ptr::from_mut(&mut *first).cast();
                let b: This = std::ptr::from_mut(&mut *last).cast();
                let head = first.thin.recording.clone().unwrap();
                let tail = last.thin.recording.clone().unwrap();
                head.run();
                let seen = Arc::new(Mutex::new(Vec::new()));
                let events = seen.clone();
                let pending = tail.clone();
                super::super::host_list(head.back()).unwrap().defer_host(move || {
                    held(&events).push(pending.done());
                });
                let batch = [a, b];
                let cut = batch.ready_prefix().expect("only the head is translated");
                // No background workers in this process. Only the normal
                // submission join can claim this recording from READY.
                held(&READY).push_back(tail.clone());
                crate::host::sendprep::execute_early(host, &batch, cut, std::ptr::null());
                crate::host::settle_for_fence();
                assert!(tail.done() && first.thin.submitted && last.thin.submitted);
                assert_eq!(*held(&seen), [false]);
            });
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn closing_thin_front_does_not_keep_a_replacement_buffer() {
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        front.buffer_direct = false;
        let recording = front.recording.clone().expect("begin created a recording");
        // Keep the worker away; inspect the exact stream queued for it.
        held(&recording.inner).scheduled = true;
        front.close();
        assert_eq!(held(&recording.inner).chunks[0].as_slice(), &[RESET | (1 << 16), 0, CLOSE]);
        assert_eq!(front.words.capacity(), 0, "a closed front cannot record into a spare");
        front.begin(0, std::ptr::null());
        assert_eq!(front.words.as_slice(), &[RESET | (1 << 16), 0]);
    }

    #[test]
    fn closing_thin_front_at_exact_chunk_does_not_take_a_replacement_buffer() {
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        front.buffer_direct = false;
        let recording = front.recording.clone().expect("begin created a recording");
        held(&recording.inner).scheduled = true;

        while front.words.len() + 3 < chunk() {
            front.put(Plain::COPY_RESOURCE as u64, &[0, 0]);
        }
        assert_eq!(front.words.len(), chunk() - 1);
        let mut expected = front.words.clone();
        expected.push(CLOSE);

        front.close();
        assert_eq!(front.words.capacity(), 0);
        let inner = held(&recording.inner);
        assert_eq!(inner.chunks.len(), 1);
        assert_eq!(inner.chunks[0], expected);
    }

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        // 1,024 streams grown to the most a stream may be kept at: 48 MiB
        // without the ceiling.
        for _ in 0..1024 {
            drop(pool.keep(Vec::with_capacity(16 * CHUNK)));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        // Bigger than a stream is kept at: freed.
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        drop(pool2.keep(Vec::with_capacity(16 * CHUNK + 1)));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        // Taking gives the bytes back, and room for another.
        let s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        drop(pool.keep(s));
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn empty_pool_allocates_without_holding_the_shared_lock() {
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let pool = Mutex::new(Pool::new());
        let (entered, waiting) = channel();
        let (allow, allocate) = channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let worker = scope.spawn(move || {
                take_words_from(pool_ref, || {
                    entered.send(()).unwrap();
                    allocate.recv_timeout(Duration::from_secs(5)).unwrap();
                    Vec::with_capacity(CHUNK + 256)
                })
            });
            // Always release the worker before asserting, even on a broken
            // implementation whose allocator callback holds the lock.
            let started = waiting.recv_timeout(Duration::from_secs(5)).is_ok();
            let unlocked = pool.try_lock().is_ok();
            let _ = allow.send(());
            let stream = worker.join().unwrap();
            assert!(started && unlocked);
            assert!(give_back_to(&pool, [stream])[0].is_none());
        });
        let stream = take_words_from(&pool, || panic!("a hit must not allocate"));
        assert_eq!(stream.capacity(), CHUNK + 256);
    }

    #[test]
    fn mixed_return_batch_preserves_reject_ownership_and_pop_order() {
        let pool = Mutex::new(Pool::new());
        let mut accepted_a = Vec::with_capacity(CHUNK);
        accepted_a.push(1);
        let a = accepted_a.as_ptr();
        let mut rejected = Vec::with_capacity(16 * CHUNK + 1);
        rejected.push(2);
        let r = rejected.as_ptr();
        let mut accepted_b = Vec::with_capacity(CHUNK + 256);
        accepted_b.push(3);
        let b = accepted_b.as_ptr();
        let [first, rejected, last] = give_back_to(&pool, [accepted_a, rejected, accepted_b]);
        assert!(first.is_none() && last.is_none());
        let rejected = rejected.unwrap();
        assert_eq!(rejected.as_ptr(), r);
        assert_eq!(&rejected[..], &[2]);
        // The rejected allocation is still alive and owned here, not in the pool.
        let mut held = pool.try_lock().unwrap();
        assert_eq!(held.bytes, (2 * CHUNK + 256) * 8);
        let newest = held.take().unwrap();
        let oldest = held.take().unwrap();
        assert_eq!(newest.as_ptr(), b);
        assert_eq!(oldest.as_ptr(), a);
        assert!(newest.is_empty() && oldest.is_empty());
        assert_eq!(held.bytes, 0);
    }

    #[test]
    fn pending_deque_reuses_storage_and_does_not_revisit_rejects() {
        let pool = Mutex::new(Pool::new());
        let mut pending = VecDeque::with_capacity(5);
        let capacity = pending.capacity();
        let mut expected = Vec::new();
        let mut kept = Vec::new();
        for (i, cap) in [CHUNK, 16 * CHUNK + 1, CHUNK, 16 * CHUNK + 2, CHUNK].into_iter().enumerate() {
            let mut s = Vec::with_capacity(cap);
            s.push(i as u64);
            if cap > 16 * CHUNK { expected.push(s.as_ptr()); } else { kept.push(s.as_ptr()); }
            pending.push_back(s);
        }
        let rejected = give_back_pending_to(&pool, pending);
        assert_eq!(rejected.capacity(), capacity);
        assert_eq!(rejected.iter().map(|s| s.as_ptr()).collect::<Vec<_>>(), expected);
        assert_eq!(rejected.iter().map(|s| s[0]).collect::<Vec<_>>(), [1, 3]);
        let mut pool = pool.try_lock().unwrap();
        assert_eq!(pool.bytes, 3 * CHUNK * 8);
        for id in kept.into_iter().rev() {
            let s = pool.take().unwrap();
            assert_eq!(s.as_ptr(), id);
            assert!(s.is_empty());
        }
        assert_eq!(pool.bytes, 0);
    }

    #[test]
    fn concurrent_stream_returns_preserve_pool_ownership_and_limits() {
        let pool = Mutex::new(Pool::new());
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let pool = &pool;
                scope.spawn(move || {
                    for i in 0..128 {
                        let mut stream = take_words_from(pool, || Vec::with_capacity(CHUNK + 256));
                        assert!(stream.is_empty());
                        stream.push(worker * 128 + i);
                        let [rejected] = give_back_to(pool, [stream]);
                        assert!(rejected.is_none());
                    }
                });
            }
        });
        let pool = held(&pool);
        assert!(pool.streams.len() <= 4);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        assert!(pool.bytes <= POOL_BYTES);
        assert!(pool.streams.iter().all(Vec::is_empty));
    }

    /// The actual stream pool handoff, not driver translation or frame time.
    /// cargo test -p larp-gpu --lib stream_pool_handoff_cost -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "component timing on an idle device"]
    fn stream_pool_handoff_cost() {
        use std::hint::black_box;
        use std::sync::Barrier;
        use std::time::Instant;

        fn arm(revised: bool, workers: usize, oversized: bool) -> f64 {
            let pool = Mutex::new(Pool::new());
            let cap = if oversized { 16 * CHUNK + 1 } else { CHUNK + 256 };
            let loops = if oversized { 10_000 } else { 100_000 };
            if !oversized {
                for _ in 0..workers {
                    assert!(held(&pool).keep(Vec::with_capacity(cap)).is_none());
                }
            }
            let start = Barrier::new(workers + 1);
            let elapsed = std::thread::scope(|scope| {
                let mut threads = Vec::new();
                for worker in 0..workers {
                    let (pool, start) = (&pool, &start);
                    threads.push(scope.spawn(move || {
                        start.wait();
                        for i in 0..loops {
                            let mut stream = if revised {
                                take_words_from(pool, || Vec::with_capacity(cap))
                            } else {
                                // Before: the allocation's closure was under WORDS.
                                held(pool).take().unwrap_or_else(|| Vec::with_capacity(cap))
                            };
                            stream.push(black_box((worker * loops + i) as u64));
                            if revised {
                                drop(give_back_to(pool, [stream]));
                            } else {
                                // Before: a one-element Vec of Vecs and reject drop
                                // under the pool guard.
                                let streams = vec![stream];
                                let mut words = held(pool);
                                for s in streams { drop(words.keep(s)); }
                            }
                        }
                    }));
                }
                let began = Instant::now();
                start.wait();
                for thread in threads { thread.join().unwrap(); }
                began.elapsed()
            });
            let pool = held(&pool);
            assert_eq!(pool.streams.len(), if oversized { 0 } else { workers });
            assert_eq!(pool.bytes, if oversized { 0 } else { workers * cap * 8 });
            elapsed.as_secs_f64() * 1e9 / (workers * loops) as f64
        }

        for workers in [1, 4] {
            for oversized in [false, true] {
                for pair in 0..5 {
                    let (old, new) = if pair % 2 == 0 {
                        (arm(false, workers, oversized), arm(true, workers, oversized))
                    } else {
                        let new = arm(true, workers, oversized);
                        (arm(false, workers, oversized), new)
                    };
                    eprintln!("workers={workers} oversized={oversized} pair={pair} before={old:.1} after={new:.1} ns/stream");
                }
            }
        }
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            drop(pool.keep(Vec::with_capacity(chunk() + 256)));
        }
        // The count, not the bytes, is what stops them (5 MiB < 8 MiB).
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    /// Methods of the list table that a list written down may keep as they
    /// are: they do not touch the list's host side, or only for PIX (a
    /// front list has no host list, so its markers are logged only).
    fn kept_as_is() -> [*const (); 11] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
            super::super::set_marker as *const (),
            super::super::begin_event as *const (),
            super::super::end_event as *const (),
            super::super::insert_gpu_marker as *const (),
            super::super::insert_timing_marker as *const (),
        ]
    }

    /// Every method the list table implements is written down by a list
    /// whose calls are written down, or is one of [`kept_as_is`]: a method
    /// added to the table later and not written down would reach the front
    /// list, which has no host list, and its call would be lost.
    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is new in the thin table only");
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    /// No lock of table `i` is held for writing.
    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.0.try_read().is_ok())
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        // Outside a rewrite nothing is taken.
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        // A second table of the same rewrite (a block's setter binding another).
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }
}

#[cfg(test)]
mod let_go_tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    #[test]
    fn translation_stall_warns_with_backoff_until_progress() {
        let start = std::time::Instant::now();
        let mut stall = TranslationStall::new(0, start);
        let mut poll = |chunks, s| stall.warning(chunks, start + Duration::from_secs(s));
        for s in [5, 60, 120, 240] {
            assert_eq!(poll(0, s - 1), None);
            assert_eq!(poll(0, s), Some(s));
        }
        assert_eq!(poll(1, 480), None);
        assert_eq!(poll(1, 485), Some(5));
        assert_eq!(poll(1, 539), None);
        assert_eq!(poll(1, 540), Some(60));
    }

    /// The recording (by its let-go flag) whose next chunk stops once its
    /// translation has begun, not let go of: says so on `inside` and waits
    /// for `go`.
    struct Pause {
        recording: usize,
        inside: Sender<()>,
        go: Receiver<()>,
    }

    static PAUSE: Mutex<Option<Pause>> = Mutex::new(None);
    /// The recording whose translated chunks are written down, and where.
    static ORDER: Mutex<Option<(usize, Arc<Mutex<Vec<&'static str>>>)>> = Mutex::new(None);
    /// Held by a test that sets [`PAUSE`], which has room for one, or that
    /// stops a thread at a table.
    static PAUSING: Mutex<()> = Mutex::new(());
    // These lifecycle tests do not need a GPU: their back list only needs the
    // real List layout and an empty host side, not a closed pooled D3D12 list.
    fn hostless_back() -> crate::object::This {
        Box::into_raw(super::list_for_test(
            crate::object::Object::new(&super::super::LIST_FUNCTIONS),
            None,
        )) as crate::object::This
    }

    pub(super) fn pause(abandoned: &AtomicBool) {
        let pause = {
            let mut pause = held(&PAUSE);
            if pause.as_ref().is_some_and(|p| p.recording == std::ptr::from_ref(abandoned) as usize) {
                pause.take()
            } else {
                None
            }
        };
        if let Some(p) = pause {
            p.inside.send(()).unwrap();
            p.go.recv_timeout(Duration::from_secs(5)).expect("the test lets the chunk go on");
        }
    }

    /// The recording whose chunks given back to use again are counted.
    static GIVEN: Mutex<Option<(usize, usize)>> = Mutex::new(None);

    pub(super) fn given_back(abandoned: &AtomicBool) {
        if let Some((watched, given)) = held(&GIVEN).as_mut()
            && *watched == std::ptr::from_ref(abandoned) as usize
        {
            *given += 1;
        }
    }

    pub(super) fn translated(abandoned: &AtomicBool) {
        if let Some((watched, order)) = held(&ORDER).as_ref()
            && *watched == std::ptr::from_ref(abandoned) as usize
        {
            held(order).push("chunk translated");
        }
    }

    /// Pauses `recording`'s next chunk and writes down when it is translated.
    fn watch(recording: &Recording) -> (Receiver<()>, Sender<()>, Arc<Mutex<Vec<&'static str>>>) {
        let key = std::ptr::from_ref(&recording.abandoned) as usize;
        let (inside, inside_rx) = channel();
        let (go_tx, go) = channel();
        let order = Arc::new(Mutex::new(Vec::new()));
        *held(&PAUSE) = Some(Pause { recording: key, inside, go });
        *held(&ORDER) = Some((key, order.clone()));
        (inside_rx, go_tx, order)
    }

    /// The title may free what a list's calls name as soon as it has let go
    /// of the list (reset or released it unsubmitted): a chunk a thread of
    /// ours is translating then must have ended.
    #[test]
    fn letting_go_of_a_list_waits_for_the_chunk_being_translated() {
        let _pausing = held(&PAUSING);
        let recording = Arc::new(Recording::new(0));
        {
            let mut inner = held(&recording.inner);
            inner.back = hostless_back() as usize;
            inner.push(Vec::new());
            inner.scheduled = true;
        }
        let (inside_rx, go_tx, order) = watch(&recording);
        let worker = {
            let recording = recording.clone();
            std::thread::spawn(move || recording.run())
        };
        inside_rx.recv_timeout(Duration::from_secs(30)).expect("the worker reaches the chunk");
        let (left_tx, left) = channel();
        let title = {
            let mut front = Front::default();
            front.recording = Some(recording);
            let order = order.clone();
            std::thread::spawn(move || {
                front.leave();
                held(&order).push("list let go of");
                left_tx.send(()).unwrap();
            })
        };
        // Without the wait, the title's thread is back by now.
        let _ = left.recv_timeout(Duration::from_millis(500));
        go_tx.send(()).unwrap();
        worker.join().unwrap();
        title.join().unwrap();
        assert_eq!(*held(&order), ["chunk translated", "list let go of"]);
    }

    /// In a table rewrite too: the title may free what the chunk's calls
    /// name, here a resource copy pending, as soon as letting go returns.
    #[test]
    fn letting_go_inside_a_rewrite_waits_for_the_chunk_too() {
        let _pausing = held(&PAUSING);
        let recording = Arc::new(Recording::new(0));
        {
            let mut inner = held(&recording.inner);
            inner.back = hostless_back() as usize;
            inner.push(vec![Plain::COPY_RESOURCE as u64 | 2 << 16, 0, 0]);
            inner.scheduled = true;
        }
        let gone = Arc::downgrade(&recording);
        let (inside_rx, go_tx, order) = watch(&recording);
        let worker = {
            let recording = recording.clone();
            std::thread::spawn(move || recording.run())
        };
        inside_rx.recv_timeout(Duration::from_secs(30)).expect("the worker reaches the chunk");
        let (left_tx, left) = channel();
        let title = {
            let mut front = Front::default();
            front.recording = Some(recording);
            let order = order.clone();
            std::thread::spawn(move || {
                let rewrite = Rewriting::begin();
                front.leave();
                held(&order).push("list let go of");
                left_tx.send(()).unwrap();
                drop(rewrite);
            })
        };
        // Without the wait, the title's thread is back by now.
        let _ = left.recv_timeout(Duration::from_millis(500));
        go_tx.send(()).unwrap();
        worker.join().unwrap();
        title.join().unwrap();
        assert_eq!(*held(&order), ["chunk translated", "list let go of"]);
        assert!(gone.upgrade().is_none(), "the recording is dropped");
    }

    /// A draw of the chunk waiting for a table the title's thread rewrites
    /// gives up when that thread lets go of the list, which then waits for
    /// the chunk without a deadlock; the list is at once recorded again.
    #[test]
    fn a_draw_waiting_for_a_rewritten_table_gives_up_when_its_list_is_let_go_of() {
        let _pausing = held(&PAUSING);
        const TABLE: u32 = 127;
        let recording = Arc::new(Recording::new(0));
        let gone = Arc::downgrade(&recording);
        let (holding_tx, holding) = channel();
        let (ready_tx, ready) = channel();
        let (left_tx, left) = channel();
        let order = Arc::new(Mutex::new(Vec::new()));
        let title = {
            let mut front = Front::default();
            front.recording = Some(recording.clone());
            let order = order.clone();
            std::thread::spawn(move || {
                let rewrite = Rewriting::begin();
                table_writing(TABLE);
                holding_tx.send(()).unwrap();
                ready.recv_timeout(Duration::from_secs(30)).unwrap();
                // Most likely the draw waits for the table by now.
                std::thread::sleep(Duration::from_millis(50));
                front.leave();
                held(&order).push("list let go of");
                front.begin(0, std::ptr::null());
                left_tx.send(()).unwrap();
                drop(rewrite);
            })
        };
        holding.recv_timeout(Duration::from_secs(30)).expect("the title rewrites the table");
        let (read_tx, read) = channel();
        let worker = {
            let order = order.clone();
            std::thread::spawn(move || {
                let translating = held(&recording.translating);
                ready_tx.send(()).unwrap();
                TRANSLATING_FOR.set(std::ptr::from_ref(&recording.abandoned));
                let gave_up = read_or_let_go(table_lock(TABLE)).is_err();
                held(&order).push("draw dropped");
                drop(translating);
                read_tx.send(gave_up).unwrap();
            })
        };
        let gave_up = read.recv_timeout(Duration::from_secs(30)).expect("the draw does not wait for ever");
        assert!(gave_up, "the draw gives up");
        left.recv_timeout(Duration::from_secs(30)).expect("letting go does not deadlock");
        worker.join().unwrap();
        title.join().unwrap();
        assert_eq!(*held(&order), ["draw dropped", "list let go of"]);
        assert!(gone.upgrade().is_none(), "the recording is dropped");
    }

    #[test]
    fn submitted_publishes_later_lists_before_translating_the_first() {
        let _pausing = held(&PAUSING);
        let mut lists = [0, 1].map(|_| {
            let mut list = super::list_for_test(crate::object::Object::new(&super::super::NEWER_THIN_FUNCTIONS), None);
            list.thin.begin(0, std::ptr::null());
            held(&list.thin.recording.as_ref().unwrap().inner).back = hostless_back() as usize;
            list
        });
        let [first, second] = lists.each_ref().map(|l| l.thin.recording.as_ref().unwrap().clone());
        let (inside, entered) = channel();
        let (go, resume) = channel();
        *held(&PAUSE) = Some(Pause { recording: std::ptr::from_ref(&first.abandoned) as usize, inside, go: resume });
        let observer = std::thread::spawn(move || {
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let published = held(&READY).iter().any(|r| Arc::ptr_eq(r, &second));
            go.send(()).unwrap();
            published
        });
        let [a, b] = lists.each_mut().map(|l| std::ptr::from_mut::<List>(l).cast_const().cast());
        let out = submitted(&[a, b, a]);
        assert!(observer.join().unwrap());
        assert_eq!(out, [first.back(), submitted_as(b), first.back()]);
    }

    #[test]
    fn compute_prefix_runs_before_close_and_releases_replay_storage() {
        let mut front = Front::default();
        let recording = Arc::new(Recording::new(2));
        let back = hostless_back();
        {
            let mut inner = held(&recording.inner);
            inner.back = back as usize;
            inner.scheduled = true;
        }
        front.recording = Some(recording.clone());
        front.classify_whole = true;
        front.put(RESET, &[0]);
        for _ in 0..CHUNK.div_ceil(4) {
            front.put(Plain::COMPUTE_CONSTANT as u64, &[1, 2, 3]);
        }
        recording.run();
        assert_eq!(recording.translated.load(Acquire), 1);
        assert!(held(&recording.inner).replay.is_some());
        assert!(!recording.done());
        held(&recording.inner).scheduled = true;
        front.close();
        recording.run();
        assert!(recording.done());
        assert_eq!(recording.back(), back);
        assert!(held(&recording.inner).replay.is_none());
        front.submitted = true;
    }

    #[test]
    fn compute_binding_prefix_can_replay_before_a_direct_suffix() {
        let mut front = Front::default();
        let recording = Arc::new(Recording::new(2));
        held(&recording.inner).scheduled = true;
        front.recording = Some(recording.clone());
        front.classify_whole = true;
        front.put(RESET, &[0]);
        while !front.prefix_sent && front.words.len() < CHUNK {
            front.put(Plain::COMPUTE_CONSTANT as u64, &[1, 2, 3]);
        }
        assert!(front.prefix_sent);
        front.put(TARGETS, &[]);
        front.close();
        let inner = held(&recording.inner);
        assert!(replayable_prefix(&inner.chunks[0]));
        assert_eq!(classify(&inner.chunks[1]), Route::GraphicsCmd);
        let mut invalid = inner.chunks[0].clone();
        invalid.push(UPLOAD);
        assert!(!replayable_prefix(&invalid));
    }

    /// A list written down faster than it is translated stops at [`BACKLOG`]
    /// words waiting and goes on as they are translated: its chunks
    /// stay under a ceiling however long the list.
    #[test]
    fn writing_down_waits_while_the_backlog_is_full() {
        // This bound is for fresh chunks. Other tests return oversized
        // barrier streams to WORDS, changing capacity without changing len.
        crate::host::alone_in_process::alone(module_path!(),
            "writing_down_waits_while_the_backlog_is_full", &[], check_backlog);
    }

    fn check_backlog() {
        let recording = Arc::new(Recording::new(0));
        held(&recording.inner).back = hostless_back() as usize;
        let gone = Arc::downgrade(&recording);
        *held(&GIVEN) = Some((std::ptr::from_ref(&recording.abandoned) as usize, 0));
        let calls = (BACKLOG + 3 * CHUNK) / 3;
        let (done_tx, done) = channel();
        let title = {
            let mut front = Front::default();
            front.recording = Some(recording.clone());
            std::thread::spawn(move || {
                for _ in 0..calls {
                    front.put(Plain::COPY_RESOURCE as u64, &[0, 0]);
                }
                done_tx.send(()).unwrap();
                front
            })
        };
        assert!(done.recv_timeout(Duration::from_millis(500)).is_err(), "writing down waits");
        let queued = held(&recording.inner).queued;
        assert!(queued <= BACKLOG && queued + CHUNK + 3 > BACKLOG, "{queued} words waiting");
        // The shared pool may return grown buffers, but it never keeps one over this cap.
        let (chunks, written, capacity_words, max_chunk_words) = {
            let inner = held(&recording.inner);
            (
                inner.chunks.len(),
                inner.chunks.iter().map(Vec::len).sum::<usize>(),
                inner
                    .chunks
                    .iter()
                    .map(|chunk| chunk.capacity())
                    .sum::<usize>(),
                inner
                    .chunks
                    .iter()
                    .map(|chunk| chunk.capacity())
                    .max()
                    .unwrap_or(0),
            )
        };
        let chunk_limit = BACKLOG / CHUNK + 1;
        assert!(chunks <= chunk_limit, "{chunks} chunks outstanding");
        // What this list wrote, whatever the buffers it got could hold.
        let written_ceiling = chunk_limit * (CHUNK + 256);
        assert!(written <= written_ceiling, "{written} words outstanding, over {written_ceiling}");
        assert!(
            max_chunk_words <= POOL_STREAM_MAX_WORDS,
            "a pooled chunk holds {max_chunk_words} words, over {POOL_STREAM_MAX_WORDS}"
        );
        let capacity_ceiling = chunk_limit * POOL_STREAM_MAX_WORDS;
        assert!(
            capacity_words <= capacity_ceiling,
            "{capacity_words} words of capacity outstanding, over {capacity_ceiling}"
        );
        recording.run();
        done.recv_timeout(Duration::from_secs(5)).expect("writing down goes on");
        let mut front = title.join().unwrap();
        recording.run();
        let given = held(&GIVEN).as_ref().map(|&(_, given)| given);
        assert!(given.is_some_and(|g| g > BACKLOG / CHUNK), "chunks translated go back at once, not at the close");
        front.close();
        recording.run();
        assert!(recording.done.load(Acquire), "translated to its end");
        held(&READY).retain(|r| !Arc::ptr_eq(r, &recording));
        front.submitted = true;
        drop((front, recording));
        assert!(gone.upgrade().is_none(), "the recording is dropped");
    }

    /// Texture barriers as many as a call may carry, over one array of
    /// records, as a group list built where it is used (`Group` is not `Send`).
    fn many_barriers(records: &[u8], groups: usize) -> Vec<Group> {
        (0..groups).map(|_| Group { kind: 1, count: MOST_RECORDS, records: records.as_ptr() }).collect()
    }

    /// A call of more barrier records than [`BACKLOG`] words is copied only
    /// once no word waits: a list's words waiting stay under the backlog or
    /// that one call, and its calls keep their order.
    #[test]
    fn a_call_bigger_than_the_backlog_waits_for_room_before_it_is_copied() {
        check_large_call(false);
    }

    #[test]
    fn oversized_call_flushes_deferred_prefix_before_copying() {
        check_large_call(true);
    }

    #[test]
    fn prefix_plus_call_exceeding_backlog_flushes_deferred_prefix_before_copying() {
        let _pausing = held(&PAUSING);
        let recording = Arc::new(Recording::new(0));
        held(&recording.inner).back = hostless_back() as usize;
        let gone = Arc::downgrade(&recording);
        let mut front = Front::default();
        front.recording = Some(recording.clone());
        front.classify_whole = true;
        for _ in 0..BACKLOG / 3 - 1 {
            front.put(Plain::COPY_RESOURCE as u64, &[0, 0]);
        }
        let prefix = front.words.len();
        assert_eq!(prefix, BACKLOG - 3);
        assert_eq!(held(&recording.inner).queued, 0);

        const COUNT: u32 = 16;
        let need = 3 + 1 + COUNT as usize * 8;
        assert!(need <= BACKLOG);
        assert!(prefix + need > BACKLOG);
        let (copied_tx, copied) = channel();
        let title = std::thread::spawn(move || {
            let records = [0u8; COUNT as usize * 64];
            let group = Group { kind: 1, count: COUNT, records: records.as_ptr() };
            record_barrier_groups(&mut front, &[group]);
            copied_tx.send(()).unwrap();
            front
        });

        wait_until_queued(&recording, "the deferred prefix is handed over");
        {
            let inner = held(&recording.inner);
            assert_eq!(inner.queued, prefix);
            assert_eq!(inner.chunks[0].len(), prefix);
            assert_eq!(inner.chunks[0][0] & 0xffff, Plain::COPY_RESOURCE as u64);
            assert!(matches!(copied.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        }

        let (inside, go, _order) = watch(&recording);
        let (finished_tx, finished) = channel();
        let worker = {
            let recording = recording.clone();
            std::thread::spawn(move || {
                recording.run();
                finished_tx.send(()).unwrap();
            })
        };
        inside.recv_timeout(Duration::from_secs(30)).expect("the worker takes the prefix");
        copied.recv_timeout(Duration::from_secs(30)).expect("the barrier now fits");
        let mut front = title.join().unwrap();
        assert_eq!(front.words.len(), need);
        assert_eq!(front.words[0] & 0xffff, BARRIER_GROUPS);
        front.hand_over();
        assert_eq!(held(&recording.inner).queued, need);
        front.close();
        go.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(30)).expect("the worker drains the recording");
        worker.join().unwrap();
        assert!(recording.done());
        assert_eq!(held(&recording.inner).queued, 0);
        held(&READY).retain(|r| !Arc::ptr_eq(r, &recording));
        front.submitted = true;
        drop((front, recording));
        assert!(gone.upgrade().is_none(), "the recording is dropped");
    }

    /// Walks an encoded word stream and returns whether it contains a `CLOSE` op.
    fn stream_has_close(words: &[u64]) -> bool {
        let mut i = 0;
        while i < words.len() {
            let op = words[i] & 0xffff;
            if op == CLOSE {
                return true;
            }
            i += 1 + (words[i] >> 16) as usize;
        }
        false
    }

    #[test]
    fn kind2_put_and_barrier_overflow_flush_early_fed_and_clear_classify_whole() {
        let _pausing = held(&PAUSING);

        // 1. Small-op overflow branch in `Front::put`.
        let recording = Arc::new(Recording::new(2));
        held(&recording.inner).scheduled = true;
        let gone = Arc::downgrade(&recording);
        let mut front = Front::default();
        front.recording = Some(recording.clone());
        front.classify_whole = true;
        front.put(RESET, &[0]);
        for _ in 0..(BACKLOG - 2) / 4 {
            front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        }
        let prefix = front.words.len();
        assert_eq!(prefix, BACKLOG - 2);
        assert_eq!(recording.handed.load(Acquire), 0);
        assert!(front.classify_whole);
        assert_eq!(held(&recording.inner).back, 0);

        // Next 4-word dispatch overflows BACKLOG and flushes the prefix.
        front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        assert!(!front.classify_whole, "put overflow must clear classify_whole");
        assert_eq!(recording.handed.load(Acquire), 1);
        assert_eq!(front.words.len(), 4);
        assert_eq!(front.words[0] & 0xffff, Plain::DISPATCH as u64);
        {
            let mut inner = held(&recording.inner);
            assert_eq!(inner.back, 0);
            assert_eq!(inner.chunks.len(), 1);
            let first = inner.chunks.pop_front().unwrap();
            inner.queued = 0;
            inner.scheduled = false;
            assert_eq!(first.len(), prefix);
            assert!(!stream_has_close(&first), "first handed-over chunk must not contain CLOSE");
            assert_eq!(classify(&first), Route::EarlyFed);
            assert!(!classify(&first).native());
        }
        front.words.clear();
        front.submitted = true;
        drop((front, recording));
        assert!(gone.upgrade().is_none(), "put overflow recording is dropped");

        // 2. Large-op (`put_with` / `record_barrier_groups`) overflow branch.
        let recording = Arc::new(Recording::new(2));
        held(&recording.inner).scheduled = true;
        let gone = Arc::downgrade(&recording);
        let mut front = Front::default();
        front.recording = Some(recording.clone());
        front.classify_whole = true;
        front.put(RESET, &[0]);
        for _ in 0..360 {
            front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        }
        let prefix = front.words.len();
        const COUNT: u32 = 16;
        let need = 3 + 1 + COUNT as usize * 8;
        assert!(prefix <= BACKLOG && need <= BACKLOG && prefix + need > BACKLOG);
        assert_eq!(recording.handed.load(Acquire), 0);
        assert!(front.classify_whole);

        let (copied_tx, copied) = channel();
        let title = std::thread::spawn(move || {
            let records = [0u8; COUNT as usize * 64];
            let group = Group { kind: 1, count: COUNT, records: records.as_ptr() };
            record_barrier_groups(&mut front, &[group]);
            copied_tx.send(()).unwrap();
            front
        });

        wait_until_queued(&recording, "deferred prefix is handed over");
        {
            let mut inner = held(&recording.inner);
            assert_eq!(inner.back, 0);
            assert_eq!(inner.chunks.len(), 1);
            let first = inner.chunks.pop_front().unwrap();
            inner.queued = 0;
            inner.scheduled = false;
            assert_eq!(first.len(), prefix);
            assert!(!stream_has_close(&first), "first handed-over chunk must not contain CLOSE");
            assert_eq!(classify(&first), Route::EarlyFed);
            assert!(!classify(&first).native());
        }
        recording.moved.notify_all();
        copied.recv_timeout(Duration::from_secs(30)).expect("barrier now fits after prefix drains");
        let mut front = title.join().unwrap();
        assert!(!front.classify_whole, "barrier overflow must clear classify_whole");
        assert_eq!(front.words.len(), need);
        assert_eq!(front.words[0] & 0xffff, BARRIER_GROUPS);
        front.words.clear();
        front.submitted = true;
        drop((front, recording));
        assert!(gone.upgrade().is_none(), "barrier overflow recording is dropped");
    }

    /// Waits until `recording` has words queued, for at most 30 s, then
    /// panics with `what`. The lock is taken only for each look, never
    /// held across the yield.
    fn wait_until_queued(recording: &Recording, what: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while held(&recording.inner).queued == 0 {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::yield_now();
        }
    }

    fn check_large_call(deferred: bool) {
        let _pausing = held(&PAUSING);
        const GROUPS: usize = 4;
        let recording = Arc::new(Recording::new(0));
        held(&recording.inner).back = hostless_back() as usize;
        let records = vec![0u8; MOST_RECORDS as usize * 64];
        let need = 3 + GROUPS + GROUPS * records.len() / 8;
        assert!(need > BACKLOG);
        let (done_tx, done) = channel();
        let title = {
            let mut front = Front::default();
            front.recording = Some(recording.clone());
            std::thread::spawn(move || {
                front.classify_whole = deferred;
                let calls = if deferred { BACKLOG / 3 - 1 } else { 1 };
                for _ in 0..calls {
                    front.put(Plain::COPY_RESOURCE as u64, &[0, 0]);
                }
                if !deferred {
                    front.hand_over();
                }
                record_barrier_groups(&mut front, &many_barriers(&records, GROUPS));
                done_tx.send(()).unwrap();
                (front, records)
            })
        };
        let first_op = |r: &Recording| held(&r.inner).chunks.front().map(|c| c[0] & 0xffff);
        let prefix = if deferred { BACKLOG - 3 } else { 3 };
        // The prefix is handed over before the big call waits, but a loaded
        // runner (Wine) may not have got that far in the 300 ms below.
        wait_until_queued(&recording, "the prefix is handed over");
        assert!(done.recv_timeout(Duration::from_millis(300)).is_err(), "the big call waits");
        assert_eq!(held(&recording.inner).queued, prefix, "and is not copied yet");
        assert_eq!(first_op(&recording), Some(Plain::COPY_RESOURCE as u64));
        // The first chunk is taken and held in translation: none waits.
        let (inside_rx, go_tx, _order) = watch(&recording);
        let worker = {
            let recording = recording.clone();
            std::thread::spawn(move || recording.run())
        };
        inside_rx.recv_timeout(Duration::from_secs(30)).expect("the worker takes the first chunk");
        wait_until_queued(&recording, "the big call is copied once there is room");
        assert_eq!(held(&recording.inner).queued, need, "it alone waits");
        assert_eq!(first_op(&recording), Some(BARRIER_GROUPS));
        assert!(done.recv_timeout(Duration::from_millis(300)).is_err(), "writing down waits for it too");
        go_tx.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(30)).expect("writing down goes on");
        worker.join().unwrap();
        let (mut front, _records) = title.join().unwrap();
        held(&READY).retain(|r| !Arc::ptr_eq(r, &recording));
        front.submitted = true;
        drop(front);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn rt_only_accounts_for_the_first_direct_handoff() {
        for (early, expected) in [(true, Route::EarlyFed), (false, Route::Rt)] {
            let recording = Arc::new(Recording::new(2));
            {
                // A hostless back skips the device-dependent classifier.
                let mut inner = held(&recording.inner);
                inner.back = hostless_back() as usize;
                inner.route = Some(Route::EarlyFed);
            }
            let mut front = Front::default();
            front.recording = Some(recording.clone());
            front.classify_whole = true;
            front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
            if early {
                front.external(false); // PIX flushed the stream first.
                front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
            }
            front.external(true);
            assert_eq!(held(&recording.inner).route, Some(expected));
        }
    }

    #[test]
    fn closing_compute_with_a_rewritten_dispatch_table_defers_translation() {
        let _pausing = held(&PAUSING);
        const INDEX: u32 = 125;
        let mut front = Front::default();
        let recording = Arc::new(Recording::new(2));
        held(&recording.inner).back = hostless_back() as usize;
        front.recording = Some(recording.clone());
        let rewrite = Rewriting::begin();
        table_writing(INDEX);
        front.put(TABLE, &[1, u64::from(INDEX), 0]);
        front.put(Plain::DISPATCH as u64, &[1, 1, 1]);
        front.close();
        assert!(recording.claim(), "close must leave the dispatch for a translator");
        assert!(!recording.done());
        // A hostless back has no shader reflection. Model the dispatch's
        // persistent read from the table binding in the queued chunk.
        let (blocked_tx, blocked) = channel();
        let (done_tx, done) = channel();
        let worker = std::thread::spawn(move || {
            let index = {
                let inner = held(&recording.inner);
                let words = &inner.chunks[0];
                assert_eq!(words[0] & 0xffff, TABLE);
                assert_eq!(words[4] & 0xffff, Plain::DISPATCH as u64);
                words[2] as u32
            };
            let lock = table_lock(index);
            blocked_tx.send(lock.try_read().is_err()).unwrap();
            let _read = read_or_let_go(lock).expect("rewrite released the table");
            recording.run();
            done_tx.send(recording.done()).unwrap();
        });
        assert!(blocked.recv_timeout(Duration::from_secs(30)).unwrap());
        drop(rewrite);
        assert!(done.recv_timeout(Duration::from_secs(30)).unwrap());
        worker.join().unwrap();
    }

    /// A rewrite holding a table hands nothing over, as a thread of ours
    /// stopped at that table makes no room: two legacy barrier calls bigger
    /// than the backlog are written down at once, in calls of at most
    /// [`MOST_RECORDS`], and stay on the list with the object they name.
    /// After the rewrite they are handed over, in order, once the backlog is
    /// translated; let go of instead, the object is released once.
    #[test]
    fn a_rewrite_holding_a_table_hands_its_calls_over_after_it_ends() {
        use super::retained_com_tests::{Fake, add_ref, release};
        use std::ffi::c_void;
        let _pausing = held(&PAUSING);
        const TABLE: u32 = 126;
        let n = MOST_RECORDS as usize + 1;
        let vtable = [std::ptr::null::<c_void>(), add_ref as *const () as *const c_void, release as *const () as *const c_void];
        for abandon in [false, true] {
            let mut fake = Fake { vtable: vtable.as_ptr(), refs: std::sync::atomic::AtomicU32::new(1) };
            let object = std::ptr::from_mut(&mut fake) as This;
            let barriers: Vec<Barrier> =
                (0..n).map(|_| Barrier { kind: 2, flags: 0, first: object, second: 0, last: 0 }).collect();
            let title = hostless_back();
            let recording = Arc::new(Recording::new(0));
            held(&recording.inner).back = hostless_back() as usize;
            let front = super::front(title);
            front.recording = Some(recording.clone());
            for _ in 0..BACKLOG / 3 {
                front.put(Plain::COPY_RESOURCE as u64, &[0, 0]);
            }
            assert_eq!(held(&recording.inner).queued, BACKLOG, "the backlog is full");
            let (holding_tx, holding) = channel();
            let (go_tx, go) = channel::<()>();
            let (done_tx, done) = channel();
            let (end_tx, end) = channel::<()>();
            let (at, from) = (title as usize, barriers.as_ptr() as usize);
            let writer = std::thread::spawn(move || {
                let rewrite = Rewriting::begin();
                table_writing(TABLE);
                holding_tx.send(()).unwrap();
                go.recv_timeout(Duration::from_secs(30)).expect("a thread stops at the table");
                for _ in 0..2 {
                    super::barrier(at as This, n as u32, from as *const Barrier);
                }
                done_tx.send(()).unwrap();
                end.recv_timeout(Duration::from_secs(30)).expect("the test ends the rewrite");
                drop(rewrite);
            });
            holding.recv_timeout(Duration::from_secs(30)).expect("the rewrite holds the table");
            let (read_tx, read) = channel();
            let reader = std::thread::spawn(move || {
                drop(read_or_let_go(table_lock(TABLE)));
                read_tx.send(()).unwrap();
            });
            go_tx.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(30)).expect("written down at once: nothing waits for room");
            {
                let inner = held(&recording.inner);
                assert_eq!((inner.queued, inner.peak), (BACKLOG, BACKLOG), "nothing handed over in the rewrite");
            }
            let words = &super::front(title).words;
            let mut calls = Vec::new();
            let mut i = 0;
            while i < words.len() {
                calls.push((words[i] & 0xffff, words[i + 1]));
                i += 1 + (words[i] >> 16) as usize;
            }
            let most = u64::from(MOST_RECORDS);
            assert_eq!(calls, [(BARRIER, most), (BARRIER, 1), (BARRIER, most), (BARRIER, 1)]);
            assert_eq!(fake.refs.load(Relaxed), 2, "named by every barrier, held once, on the list");
            assert!(held(&recording.retained).is_empty());
            assert!(read.try_recv().is_err(), "the table is still held");
            end_tx.send(()).unwrap();
            writer.join().unwrap();
            read.recv_timeout(Duration::from_secs(30)).expect("the thread reads the table after the rewrite");
            reader.join().unwrap();
            if abandon {
                super::front(title).leave();
                assert_eq!(fake.refs.load(Relaxed), 1, "never handed over: released at once");
            } else {
                let held_words = words.len();
                let giver = std::thread::spawn(move || super::front(at as This).hand_over());
                std::thread::sleep(Duration::from_millis(300));
                assert!(!giver.is_finished(), "the backlog is translated first");
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                while !giver.is_finished() {
                    assert!(std::time::Instant::now() < deadline, "handed over and translated");
                    recording.run();
                    std::thread::yield_now();
                }
                giver.join().unwrap();
                recording.run();
                assert_eq!(recording.translated.load(Acquire), 5, "the backlog, then the calls");
                assert_eq!(held(&recording.inner).peak, held_words, "handed over alone, once none waited");
                assert_eq!(held(&recording.retained).len(), 1, "the object goes with its calls");
                assert_eq!(fake.refs.load(Relaxed), 2);
                let front = super::front(title);
                front.submitted = true;
                front.leave();
            }
            held(&READY).retain(|r| !Arc::ptr_eq(r, &recording));
            drop(recording);
            assert_eq!(fake.refs.load(Relaxed), 1, "released once: let go of {abandon}");
        }
    }


    /// The recording [`discarded`] looks for, and whether frame generation
    /// was told to let go of its list of ours.
    static WATCHED: Mutex<Option<(usize, bool)>> = Mutex::new(None);

    pub(super) fn discarded(recording: usize) {
        if let Some((watched, seen)) = held(&WATCHED).as_mut()
            && *watched == recording
        {
            *seen = true;
        }
    }

    /// What frame generation keeps for a list of ours (a set of input
    /// copies, waits) goes with a recording let go of unsubmitted, before
    /// that list is pooled; a submission's stays for its present.
    #[test]
    fn frame_generation_lets_go_of_a_list_of_ours_never_submitted() {
        for submitted in [false, true] {
            let recording = Arc::new(Recording::new(0));
            {
                let mut inner = held(&recording.inner);
                inner.back = hostless_back() as usize;
                inner.push(Vec::new());
                inner.scheduled = true;
            }
            recording.run();
            assert!(!recording.back().is_null(), "the recording has a list of ours");
            *held(&WATCHED) = Some((Arc::as_ptr(&recording) as usize, false));
            let mut front = Front::default();
            front.recording = Some(recording);
            front.submitted = submitted;
            front.leave();
            let seen = held(&WATCHED).take().is_some_and(|(_, seen)| seen);
            assert_eq!(seen, !submitted, "submitted: {submitted}");
        }
    }
}

/// A list with the function table `object` and host list `host`.
#[cfg(test)]
fn list_for_test(object: Object, host: Option<crate::host::HostList>) -> Box<List> {
    Box::new(List {
        object,
        kind: 0,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        has_uploads: Default::default(),
        host,
        state: Default::default(),
        earlier: Vec::new(),
        gate: Vec::new(),
        taken: std::sync::atomic::AtomicBool::new(false),
        worked: std::sync::atomic::AtomicBool::new(false),
        syncs: std::sync::atomic::AtomicU32::new(0),
        open_events: std::sync::Mutex::new(OpenEvents::default()),
        thin: thin::Front::default(),
        cut_units: 0,
        #[cfg(feature = "diagnostics")]
        merge_splits: std::sync::atomic::AtomicUsize::new(0),
    })
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;

    fn closed_list() -> Box<List> {
        let mut list = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), None);
        list.thin.closed = true;
        list
    }

    /// A list closed (or never recorded) still gets a block, aligned and
    /// kept until its next reset, as without the deferral: the title reads
    /// through the pointer it is given.
    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let list = closed_list();
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        // SAFETY: 100 bytes were handed out.
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.unrecorded.len(), 1);
        assert!(list.thin.words.is_empty(), "nothing is written down on a closed list");
    }

    /// An open list let go of (reset or released) before its calls were
    /// handed over keeps their upload blocks until its next reset, as
    /// without the deferral.
    #[test]
    fn an_open_list_let_go_of_keeps_its_upload_blocks() {
        let mut list = closed_list();
        list.thin.begin(0, std::ptr::null());
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert!(!list.thin.words.is_empty(), "the block is written down");
        list.thin.leave();
        let kept = &list.thin.unrecorded;
        assert_eq!(kept.len(), 1, "the block is kept, not lost with the words");
        assert!(kept[0].as_ptr_range().contains(&place.cast_const()), "the block handed out is the one kept");
    }

    /// An abandoned recording keeps every unhanded upload even when a
    /// variable-length record separates the upload records.
    #[test]
    fn leaving_a_front_keeps_uploads_across_variable_length_records() {
        let mut list = closed_list();
        list.thin.begin(0, std::ptr::null());
        let this: This = (&*list as *const List).cast();
        let mut places = Vec::new();

        for (index, (size, alignment)) in [(100, 256), (64, 16)].into_iter().enumerate() {
            let place = super::allocate_upload(this, size, alignment);
            assert!(!place.is_null());
            assert_eq!(place as usize % alignment as usize, 0);
            // SAFETY: allocate_upload handed out `size` writable bytes.
            unsafe { std::ptr::write_bytes(place, 0xab, size as usize) };
            places.push(place.cast_const());
            if index == 0 {
                // The stream walker must skip this variable-length record
                // rather than interpreting its payload as an UPLOAD header.
                list.thin.put_with(super::BARRIER, &[1], &[&[0x5a; 16]]);
            }
        }

        let recording = list.thin.recording.as_ref().unwrap().clone();
        list.thin.leave();

        assert!(list.thin.words.is_empty());
        assert_eq!(list.thin.unrecorded.len(), 2);
        for (block, place) in list.thin.unrecorded.iter().zip(places) {
            assert!(block.as_ptr_range().contains(&place));
        }
        assert!(recording.abandoned.load(std::sync::atomic::Ordering::Acquire));

        list.thin.begin(0, std::ptr::null());
        assert!(list.thin.unrecorded.is_empty());
    }

    #[test]
    fn a_list_of_ours_that_takes_an_upload_block_frees_it_at_reset() {
        let mut back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), None);
        let this: This = std::ptr::from_mut::<List>(&mut *back).cast();
        let upload = Box::into_raw(Box::new(super::Upload(vec![0; 64], 0, 64)));
        super::translate(this, &[super::UPLOAD | 1 << 16, upload as u64], &std::sync::atomic::AtomicBool::new(false));
        assert_eq!(back.uploads.get_mut().unwrap().len(), 1);
        assert!(*back.has_uploads.get_mut(), "reset_list clears uploads only when this is set");
    }

    #[test]
    fn compute_fallback_replays_chunk_on_direct_and_consumes_uploads_once() {
        // 1. Speculative pass hits compute fallback: upload stays borrowed,
        //    loop breaks before CLOSE, discard_back clears the flag, and
        //    replaying on DIRECT consumes the upload once and closes.
        let (mut compute_host, _compute_log) = crate::host::pix_test_support::mock_host_list();
        compute_host.compute_list = true;
        let tex = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
        let mut compute_back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(compute_host));
        let compute_this: This = std::ptr::from_mut::<List>(&mut *compute_back).cast();
        let upload = Box::into_raw(Box::new(super::Upload(vec![0; 64], 0, 64)));
        let stream = [
            super::UPLOAD | 1 << 16,
            upload as u64,
            super::Plain::DISPATCH as u64,
            super::CLOSE,
        ];
        compute_back.host.as_ref().unwrap().uses(std::ptr::null(), &tex, 0x8);
        assert!(super::compute_fallback(compute_this));
        let (calls, closed) = super::translate_with(
            compute_this,
            &stream,
            &std::sync::atomic::AtomicBool::new(false),
            false,
        );
        assert_eq!(calls, 2, "speculative pass must stop immediately on compute_fallback");
        assert!(!closed);
        assert!(compute_back.uploads.get_mut().unwrap().is_empty());
        assert!(!*compute_back.has_uploads.get_mut());
        super::discard_back(compute_this, closed);
        assert!(!super::compute_fallback(compute_this));

        let mut direct_back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), None);
        let direct_this: This = std::ptr::from_mut::<List>(&mut *direct_back).cast();
        let (_, closed) = super::translate_with(
            direct_this,
            &stream,
            &std::sync::atomic::AtomicBool::new(false),
            true,
        );
        assert!(closed);
        assert_eq!(direct_back.uploads.get_mut().unwrap().len(), 1);
        assert!(*direct_back.has_uploads.get_mut());

        // 2. Clean speculative pass moves borrowed uploads onto the list via take_uploads.
        let mut clean_back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), None);
        let clean_this: This = std::ptr::from_mut::<List>(&mut *clean_back).cast();
        let upload2 = Box::into_raw(Box::new(super::Upload(vec![0; 32], 0, 32)));
        let stream2 = [super::UPLOAD | 1 << 16, upload2 as u64, super::CLOSE];
        let (_, closed2) = super::translate_with(
            clean_this,
            &stream2,
            &std::sync::atomic::AtomicBool::new(false),
            false,
        );
        assert!(closed2);
        assert!(clean_back.uploads.get_mut().unwrap().is_empty());
        super::take_uploads(clean_this, &stream2);
        assert_eq!(clean_back.uploads.get_mut().unwrap().len(), 1);
        assert!(*clean_back.has_uploads.get_mut());
    }
}

#[cfg(test)]
mod marker_tests {
    use super::super::*;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
    use crate::pix::{DecodedMarker, EventKind, MarkerColor};
    use std::sync::Arc;
    use thin::held;

    fn marker(kind: EventKind, name: &str) -> DecodedMarker {
        DecodedMarker { kind, name: name.to_owned(), color: MarkerColor::None, timestamp: 0 }
    }

    /// A title list written down has no host list of its own: a forwarded
    /// PIX marker goes to the list of ours its calls are made on.
    #[test]
    fn forwarded_markers_reach_the_list_of_ours() {
        let (host, log) = mock_host_list();
        let back = Box::into_raw(super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(host)));
        let recording = Arc::new(thin::Recording::new(0));
        held(&recording.inner).back = back as usize;
        let mut title = super::list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        title.thin.recording = Some(recording.clone());
        let this: This = std::ptr::from_mut::<List>(&mut *title).cast();
        assert!(thin::is_front(this));

        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Frame"), true);
        apply_pix_marker_if(this, marker(EventKind::SetMarker, "Cascade0"), true);
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);

        log.assert_no_failures();
        assert_eq!(
            *log.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::SetMarker("Cascade0".to_owned()),
                MockListPixOp::EndEvent,
            ]
        );
        // The list of ours is the test's, not the pool's.
        held(&recording.inner).back = 0;
        drop(title);
        drop(recording);
        // SAFETY: made above with `Box::into_raw`; nothing refers to it now.
        drop(unsafe { Box::from_raw(back) });
    }
}

#[cfg(test)]
mod kind_tests {
    use super::super::*;

    #[test]
    fn ray_reconstruction_reads_the_recording_frame_of_a_deferred_list() {
        let (host, _log) = crate::host::pix_test_support::mock_host_list();
        let frame = host.frame();
        let mut back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(host));
        let recording = std::sync::Arc::new(super::Recording::new(0));
        super::held(&recording.inner).back = std::ptr::from_mut(&mut *back) as usize;
        let mut title = super::list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        title.thin.recording = Some(recording.clone());
        let this: This = std::ptr::from_mut(&mut *title).cast();
        let token = frame_of(this);
        // The fixture owns the back list, so it must not enter the pool.
        super::held(&recording.inner).back = 0;
        assert_eq!(token, Some(frame));
    }

    #[test]
    fn compute_front_selects_its_back_list_kind_from_the_complete_stream() {
        for graphics in [false, true] {
            let mut list = boxed(2, std::ptr::null(), Made::Front);
            let this: This = std::ptr::from_mut(&mut *list).cast_const().cast();
            list.thin.begin(2, std::ptr::null());
            assert!(super::is_front(this));
            assert_eq!(kind_of(this), Some(2));
            assert!(host_for_barriers(this).is_none());
            if graphics {
                super::topology(this, 4);
            }
            super::dispatch(this, 1, 1, 1);
            list.thin.put(super::CLOSE, &[]);
            let compute = super::compute_stream(&list.thin.words);
            assert_eq!(native_kind(compute), if graphics { crate::allocators::DIRECT } else { crate::allocators::COMPUTE });
            assert_eq!(crate::queues::physical(1, compute, true), usize::from(!graphics));
        }
    }

    /// A title list written down tells the type it was made with, as one not
    /// written down does: ray reconstruction asks it of the title's list.
    #[test]
    fn a_title_list_written_down_tells_its_kind() {
        for (object, kind) in [
            (Object::new(&NEWER_LIST_FUNCTIONS), 2),
            (Object::new(&NEWER_THIN_FUNCTIONS), 0),
            (Object::new(&THIN_FUNCTIONS), 3),
        ] {
            let mut list = super::list_for_test(object, None);
            list.kind = kind;
            let this: This = std::ptr::from_ref::<List>(&list).cast();
            assert_eq!(kind_of(this), Some(kind), "kind {kind}");
        }
    }
}

#[cfg(test)]
mod barrier_group_tests {
    use super::*;

    #[test]
    fn carried_groups_keep_their_headers_and_record_bytes() {
        let records = [0x5au8; 16];
        let groups = [Group {
            kind: 0,
            count: 1,
            records: records.as_ptr(),
        }];
        let mut front = Front::default();
        front.recording = Some(Arc::new(Recording::new(0)));

        record_barrier_groups(&mut front, &groups);

        assert_eq!(front.words.len(), 6);
        assert_eq!(front.words[0] & 0xffff, BARRIER_GROUPS);
        assert_eq!(front.words[1], 1);
        assert_eq!(front.words[2], 1);
        assert_eq!(front.words[3], 1u64 << 32);
        assert_eq!(front.words[4], u64::from_ne_bytes([0x5a; 8]));
        assert_eq!(front.words[5], u64::from_ne_bytes([0x5a; 8]));
    }

    #[test]
    fn a_barrier_call_without_barriers_is_still_written_down() {
        let mut front = Front::default();
        front.recording = Some(Arc::new(Recording::new(0)));

        // SAFETY: a zero count does not read the pointer.
        unsafe { record_barrier_call(&mut front, 0, std::ptr::null()) };

        assert_eq!(front.words.len(), 2);
        assert_eq!(front.words[0] & 0xffff, BARRIER);
        assert_eq!(front.words[1], 0);
    }

    #[test]
    fn too_many_groups_fall_back_to_a_full_barrier() {
        let groups = (0..=MOST_GROUPS)
            .map(|_| Group {
                kind: 0,
                count: 1,
                records: std::ptr::null(),
            })
            .collect::<Vec<_>>();
        let mut front = Front::default();
        front.recording = Some(Arc::new(Recording::new(0)));

        record_barrier_groups(&mut front, &groups);

        assert_eq!(front.words[0] & 0xffff, BARRIER_GROUPS);
        assert_eq!(front.words[1], u64::from(MOST_GROUPS + 1));
        assert_eq!(front.words[2], 0);
    }
}

#[cfg(test)]
mod retained_com_tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[repr(C)]
    pub(super) struct Fake {
        pub(super) vtable: *const *const c_void,
        pub(super) refs: AtomicU32,
    }

    pub(super) unsafe extern "system" fn add_ref(this: This) -> u32 {
        let fake = unsafe { &*this.cast::<Fake>() };
        fake.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) unsafe extern "system" fn release(this: This) -> u32 {
        let fake = unsafe { &*this.cast::<Fake>() };
        fake.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }

    #[test]
    fn retained_com_refs_are_deduplicated_and_released() {
        let vtable = [
            std::ptr::null::<c_void>(),
            add_ref as *const () as *const c_void,
            release as *const () as *const c_void,
        ];
        let mut fake = Fake {
            vtable: vtable.as_ptr(),
            refs: AtomicU32::new(1),
        };
        let ptr: This = (&mut fake as *mut Fake) as This;
        let mut retained = Retained::default();
        retained.add(ptr);
        retained.add(ptr);
        assert_eq!(fake.refs.load(Ordering::Relaxed), 2);
        unsafe {
            release(ptr);
        }
        assert_eq!(fake.refs.load(Ordering::Relaxed), 1);
        drop(retained);
        assert_eq!(fake.refs.load(Ordering::Relaxed), 0);
    }

    fn list() -> This {
        Box::into_raw(list_for_test(crate::object::Object::new(&super::super::LIST_FUNCTIONS), None)) as This
    }

    /// A call written down holds the objects it names, once each, until
    /// its recording goes: at once when it was never handed over, else when
    /// the recording is dropped; one release each either way.
    #[test]
    fn a_written_down_call_holds_its_objects_until_its_recording_goes() {
        let vtable = [
            std::ptr::null::<c_void>(),
            add_ref as *const () as *const c_void,
            release as *const () as *const c_void,
        ];
        for (handed, submitted) in [(false, false), (true, false), (true, true)] {
            let mut fake = Fake { vtable: vtable.as_ptr(), refs: AtomicU32::new(1) };
            let object: This = (&mut fake as *mut Fake) as This;
            let title = list();
            let recording = Arc::new(Recording::new(0));
            held(&recording.inner).back = list() as usize;
            super::front(title).recording = Some(recording.clone());
            super::copy_resource(title, object, object);
            super::copy_resource(title, object, std::ptr::null());
            assert_eq!(fake.refs.load(Ordering::Relaxed), 2, "named twice, held once");
            let front = super::front(title);
            if handed {
                front.hand_over();
            }
            front.submitted = submitted;
            front.leave();
            let expected = if handed { 2 } else { 1 };
            assert_eq!(fake.refs.load(Ordering::Relaxed), expected, "handed over: {handed}");
            held(&READY).retain(|r| !Arc::ptr_eq(r, &recording));
            drop(recording);
            assert_eq!(fake.refs.load(Ordering::Relaxed), 1, "released once: {handed}, {submitted}");
        }
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    /// Freed memory a buffered call names is held from the call on, through
    /// the list of ours it is made on later, until that list has run.
    #[test]
    fn calls_written_down_hold_freed_memory_until_the_list_of_ours_ends() {
        const NAME: &str = "calls_written_down_hold_freed_memory_until_the_list_of_ours_ends";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[("LARP_HOLD_FREED", "1")], || {
            let (host, _log) = crate::host::pix_test_support::mock_host_list();
            let mut back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(host));
            let mut front = Front::default();
            front.begin(0, std::ptr::null());
            let freed = Arc::new(AtomicBool::new(false));
            let told = freed.clone();
            crate::descriptor::stage::after_live_lists(Box::new(move || told.store(true, Release)));
            assert!(freed.swap(false, AcqRel), "a list made and not used holds nothing");
            front.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
            let told = freed.clone();
            crate::descriptor::stage::after_live_lists(Box::new(move || told.store(true, Release)));
            assert!(!freed.load(Acquire), "no list of ours is live yet");
            let recording = front.recording.clone().expect("begin created a recording");
            hand_live(&recording, std::ptr::from_mut::<List>(&mut *back).cast());
            // Submitted again with no reset: nothing is left to hand over.
            hand_live(&recording, std::ptr::from_mut::<List>(&mut *back).cast());
            drop(recording);
            drop(front);
            assert!(!freed.load(Acquire), "the list of ours has not run");
            drop(back.host.as_ref().unwrap().take_live());
            assert!(freed.load(Acquire));

            // One never submitted ends with its recording, and with it the
            // list of ours, which is kept for another recording.
            back.host.as_ref().unwrap().live_since({
                let mut live = crate::descriptor::stage::Live::default();
                live.begin();
                live
            });
            let mut front = Front::default();
            front.begin(0, std::ptr::null());
            front.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
            {
                let mut inner = held(&front.recording.as_ref().unwrap().inner);
                (inner.back, inner.closed) = (Box::into_raw(back) as usize, true);
            }
            let told = freed.clone();
            crate::descriptor::stage::after_live_lists(Box::new(move || told.store(false, Release)));
            assert!(freed.load(Acquire));
            drop(front);
            assert!(!freed.load(Acquire));
        });
    }

    /// A ray tracing build or an upscaler's recording is made on the list of
    /// ours directly ([`Front::external`]). As a list's first call, or its
    /// only one, it holds freed memory as a call written down does.
    #[test]
    fn a_first_call_past_the_stream_holds_freed_memory() {
        const NAME: &str = "a_first_call_past_the_stream_holds_freed_memory";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[("LARP_HOLD_FREED", "1")], || {
            let (host, _log) = crate::host::pix_test_support::mock_host_list();
            let back = super::list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(host));
            let mut front = Front::default();
            front.begin(0, std::ptr::null());
            let recording = front.recording.clone().expect("begin created a recording");
            // The reset is translated already: only the call past the stream is left.
            front.words.clear();
            held(&recording.inner).back = Box::into_raw(back) as usize;
            assert_eq!(held(&recording.live).serial(), 0, "made and not used");
            assert!(!front.external(true).is_null());
            assert_ne!(held(&recording.live).serial(), 0, "used");
            drop(recording);
            let freed = Arc::new(AtomicBool::new(false));
            let told = freed.clone();
            crate::descriptor::stage::after_live_lists(Box::new(move || told.store(true, Release)));
            assert!(!freed.load(Acquire), "the call made on the list of ours may name it");
            held(&front.recording.as_ref().unwrap().inner).closed = true;
            drop(front);
            assert!(freed.load(Acquire), "never submitted: its place ends with it");

            // On a closed list there is no call to come.
            let mut front = Front::default();
            front.begin(0, std::ptr::null());
            front.words.clear();
            front.closed = true;
            front.external(false);
            assert_eq!(held(&front.recording.as_ref().unwrap().live).serial(), 0);
        });
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn active_guard_marks_and_clears_its_slot() {
        let worker = WorkerActive(AtomicBool::new(false));
        assert!(!worker.0.load(Relaxed));
        let guard = ActiveGuard::enter(&worker);
        assert!(worker.0.load(Relaxed));
        drop(guard);
        assert!(!worker.0.load(Relaxed));
    }
}
