//! Buffers of streamed memory on the card: pieces of the layer's own
//! buffers, named by addresses of the layer's.
//!
//! **What the title does.** A buffer object (`rage_gpu_buffer`) holds its
//! CPU memory at +0x18 and the address the GPU reads at +0x38 (for bind & 4
//! a constant-view record made from it). The title's `gbuf_create_resource`
//! is the one writer of both for the buffers it creates and those placed in
//! a streamed resource; on the console the two are the same bytes. The
//! streaming allocator's arena (`crate::pager`) holds the system copy of
//! every streamed buffer: the bytes the loader read, final from the place
//! to the release (`crate::streamed`), and a vertex copy's bytes, written
//! at each of its fills.
//!
//! **What is done with it.** The front end replaces `gbuf_create_resource`
//! (`apps/larp` `pieces.rs`): a buffer whose memory lies in the arena
//! gets a piece here ([`make`]), its +0x18 stays the system copy and its
//! +0x38 is the piece's address, and the title's readers of +0x38 as a GPU
//! address (the root view setters, the ray-tracing geometry, its views and
//! resource objects, made from it by the title's own callers) name the
//! piece. Its readers of +0x18 as one are rewritten to read +0x38.
//!
//! - **The address.** A range the front end reserves beside the arena at
//!   start-up, by the same call, and never backs with memory ([`open`]): a
//!   piece's address is a number under the title's 40 bits, held wherever
//!   the title and the layer hold a title address (views, records, the
//!   raw-view directory), told apart by a range test ([`holds`]), and a CPU
//!   access through one faults at once. Each [`LARGE`] bytes of the range
//!   is a slot: a large buffer's, or one of an own buffer's.
//! - **The buffers.** Large buffers: buffers on the card of [`LARGE`]
//!   bytes (one raw-view section, `crate::memory`), which shaders may write
//!   (the compute graph's constants are written by programs), made as they
//!   are needed; pieces take their first [`LARGE`] - [`TAIL`] bytes, so a
//!   read rounded up past a piece at the end (a constant view's size to
//!   256, the packed indices' estimate) stays inside the buffer. A piece
//!   over half of one gets a committed buffer of its own, of its size and
//!   the tail.
//! - **A large buffer's memory** is where its pieces lie. The buffer is a
//!   reserved one (`crate::sparse`, class `Geometry`), its memory mapped in
//!   chunks of [`CHUNK`]: a piece holds the chunks it lies on from its
//!   making until its space is free again, and a chunk no piece holds is
//!   unmapped after the reserved buffers' idle time. So the card holds the
//!   pieces' bytes on [`CHUNK`], not [`LARGE`] bytes a buffer: a drive as a
//!   Series S had 611 MB of pieces in four large buffers, 1,024 MB. Pieces
//!   are placed first fit, which keeps them low and the chunks few. Where
//!   the host cannot do it (`crate::sparse` has from which tier and why)
//!   the buffer is committed whole, and let go once no piece has lain in it
//!   for [`EMPTY_MS`] ([`State::take_empty`]).
//! - **A piece** is a range of one: on 256 bytes (a constant view's
//!   alignment), its length the buffer's count times stride rounded up to
//!   256. Free space per large buffer: a first-fit list in 256-byte units.
//! - **Bytes up.** At the making the system copy's bytes are read into
//!   upload memory on the making thread (a placed buffer's are final then);
//!   a vertex copy's go up again at each fill ([`filled`]). The copies go
//!   to the copy queue ahead of the next host submission, which runs behind
//!   them (`Host::pieces_send`, [`take`]). Upload bytes waiting are bounded
//!   ([`MOST`]): a making past the bound waits for a submission or a
//!   cancellation, at most a second. The table's lock protects the table: upload
//!   memory is made with no lock held and installed under the lock
//!   afterwards ([`upload`]).
//! - **A piece lives as long as its buffer object.** It is made where the
//!   title makes the object's resource (`gbuf_create_resource`) and
//!   released where the title ends it: `gbuf_release`, which every buffer
//!   class's destructor reaches while the object has memory or a resource,
//!   and which the title also calls on an object it will make again
//!   ([`ended`], told by the front end's detour). Some placed objects the
//!   title never ends: their headers are file data in a chunk, gone when
//!   the chunk is used again.
//!   Those are released
//!   with the system copy: every piece whose system range meets memory the
//!   streaming allocator takes back, a block or a small page's slots
//!   (`crate::pager`, [`released`]), whatever the memory was handed out
//!   for. A released piece's space, and an own buffer's slots, are free
//!   again once the host submissions started before the release have
//!   finished. The title releases memory and waits for no GPU work, and
//!   nothing of its ties a release to the lists that name the buffer.
//!   Where freed memory is held (`crate::perf_flags::hold_freed`, AMD
//!   cards) the space first waits for every list live at the release to
//!   end (`crate::descriptor::stage::after_live_lists`), and then for the
//!   submissions started by that end: a list recorded before the release
//!   and sent after it still finds the piece's bytes, on mapped memory.
//!   Elsewhere such a list reads what the space holds by then, as the
//!   console's card reads memory the title has freed.
//! - **Several buffer objects over the same bytes.** The title makes more
//!   than one buffer object over one range, or over a part of another's (a
//!   geometry's vertex buffer and its meshlet descriptors' buffers; the
//!   instance lists of map data, each a part of the data another object
//!   holds). Each object has a piece of its own, with the bytes as they
//!   are at its making: nothing is concluded from two objects' addresses
//!   meeting, as nothing tells whether the earlier one is still the
//!   title's. The title's CPU code writes no placed buffer's bytes after
//!   the load, so the copies are equal; a program's write through one
//!   object is not seen through another (the compute graph's constants,
//!   the one place the title does that, name their source's piece:
//!   [`alias_source`]). The makings over bytes a live piece has are
//!   counted, with those bytes.
//! - **Found** by address (a bind; the layer's reads, [`system`]), by
//!   system range (the release, the fills) and by buffer object (the
//!   compute graph's constants, [`alias_source`]).
//!
//! **A bind.** Each large or own buffer has one host copy object
//! (`Shadow::pieces`), owned (the card's memory is the only holder) and
//! never refreshed; `crate::shadow` `found` answers an address in the range
//! with it ([`answer`]) before anything else, so every path that reaches
//! the card through a title address serves pieces with no change. Shader
//! writes declared into one mark the piece ([`gpu_written`]): it is the
//! GPU's from then on, and nothing is copied back.
//!
//! **Where the layer itself reads or writes memory at an address it was
//! given**, a piece's address is not memory. A read goes to the piece's
//! system copy ([`readable`]), counted when a program was declared to
//! write the piece; a write is refused and counted ([`refused`]); none is
//! expected. A copy to or from a piece is made on the card (`crate::list`
//! `copy_owned`).
//!
//! Diagnostics builds count it in the frame lines ([`report`]), with the
//! title's premises the design rests on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;

/// A large buffer's bytes, and a slot of the address range.
pub(crate) const LARGE: u64 = 256 << 20;
/// The bytes at the end of every buffer no piece takes.
const TAIL: u64 = 1 << 20;
/// How long a large buffer committed whole stays with no piece in it. Its
/// making is an allocation of [`LARGE`] bytes, so one emptied at the end of
/// a scene is there for the next.
const EMPTY_MS: u64 = 30_000;
/// A piece's alignment and unit.
const UNIT: u64 = 256;
/// The units of a large buffer pieces may take.
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
/// A piece over this many bytes gets a buffer of its own.
const OWN: u64 = LARGE / 2;

/// The size of the own buffer of a piece of `len` bytes.
fn own_size(len: u64) -> u64 {
    (len + TAIL).next_multiple_of(1 << 16)
}

/// The bytes of a large buffer that get their memory together: large enough
/// that the pieces made and released each frame map and unmap few of them
/// (geometry mappings run on the copy queue, behind active graphics/compute
/// work on unmaps), small against what a buffer holds.
pub(crate) const CHUNK: u64 = 4 << 20;

/// `LARP_GEOMETRY_STEP_KB`: other bytes that get their memory together, in KiB.
/// Fewer leave less of the card's memory under no piece and cost more
/// mappings. One value for the run.
pub(crate) fn chunk() -> u64 {
    static CHOSEN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CHOSEN.get_or_init(|| {
        let asked = larp_core::switch::number::<u64>("LARP_GEOMETRY_STEP_KB");
        let chosen = chunk_of(asked);
        match asked {
            Some(kb) if chosen >> 10 == kb => {
                tracing::info!(step_kb = kb, "pieces: the large buffers get their memory in steps of this size (LARP_GEOMETRY_STEP_KB)");
            }
            Some(kb) => tracing::warn!(
                asked_kb = kb,
                step_kb = chosen >> 10,
                "LARP_GEOMETRY_STEP_KB: only a power of two from 64 to 4096 is taken; the default is kept"
            ),
            None => {}
        }
        chosen
    })
}

/// The step for `asked` KiB: whole tiles of 64 KiB that divide a buffer evenly,
/// at most [`CHUNK`]; else [`CHUNK`].
fn chunk_of(asked: Option<u64>) -> u64 {
    match asked {
        Some(kb) if kb.is_power_of_two() && (64..=CHUNK >> 10).contains(&kb) => kb << 10,
        _ => CHUNK,
    }
}

#[test]
fn a_geometry_step_is_a_power_of_two_of_whole_tiles_or_the_default() {
    assert_eq!(chunk_of(None), CHUNK);
    assert_eq!([64, 256, 1024, 4096].map(|kb| chunk_of(Some(kb))), [64 << 10, 256 << 10, 1 << 20, 4 << 20]);
    for refused in [0, 32, 96, 1000, 8192, u64::MAX] {
        assert_eq!(chunk_of(Some(refused)), CHUNK, "{refused}");
    }
    assert!([64u64, 4096].iter().all(|&kb| LARGE.is_multiple_of(chunk_of(Some(kb)))));
}
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const UPLOAD: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
const UPLOAD_GATE: &str = "pieces upload arenas";
/// The most upload bytes that wait for a submission before a making waits.
const MOST: u64 = 256 << 20;
/// The arena's bytes one entry of the index by system copy stands for.
const REACH: usize = 1 << 16;

/// The reserved range: start and length (0 before [`open`]).
static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The address range `[base, base + len)` was reserved for pieces (by the
/// front end, beside the arena, before the title runs).
pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    *SHADOWS.write().unwrap_or_else(|e| e.into_inner()) = vec![None; slots as usize];
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

/// Run the ignored test alone and let only its child use the process-wide piece state.
#[cfg(test)]
fn in_test_child(test: &str) -> bool {
    const CHILD: &str = "LARP_TEST_PIECE_BUFFER_CHILD";
    if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new(test)) {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(CHILD, test)
        .output()
        .expect("the test binary started again");
    let report = String::from_utf8_lossy(&out.stdout);
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && report.contains("test result: ok. 1 passed;"), "{report}");
    false
}

#[cfg(test)]
mod lookup_tests {
    use super::*;

    #[test]
    #[ignore = "requires D3D12 and a private pieces reservation"]
    fn a_lookup_must_fit_the_backing_buffer_even_inside_one_slot() {
        if !in_test_child("pieces::lookup_tests::a_lookup_must_fit_the_backing_buffer_even_inside_one_slot") {
            return;
        }
        if crate::host::host().is_none() {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        }
        let base = 0x7000_0000u64;
        let bytes = 64 << 10;
        open(base as usize, LARGE as usize);
        let mut table = State::default();
        assert_eq!(table.new_buffer(1, bytes, false), Some(0));
        let last = base + bytes - 16;
        let copy = crate::shadow::find(last, 16).expect("a view ending at the buffer boundary");
        assert_eq!(copy.span(), (base, bytes));
        assert!(crate::shadow::find(last, 17).is_none());
        assert!(crate::shadow::find(base + bytes, 1).is_none());
    }
}

/// The address range could not be reserved: no buffer gets a piece (said).
pub fn not_reserved(len: usize) {
    tracing::warn!(
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

/// Whether `[at, at + len)` starts in the range of pieces' addresses.
#[inline]
pub fn holds(at: u64, len: u64) -> bool {
    let _ = len;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    at.wrapping_sub(base) < size
}

/// Whether the watch `[start, end)` touches the synthetic address
/// reservation. A watch can start below it, unlike an address passed to `answer`.
pub(crate) fn meets_reservation(start: u64, end: u64) -> bool {
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    start < end && size != 0 && end > base && (start < base || start - base < size)
}

/// The classes of buffer objects a piece is counted by: the vtables of a
/// buffer placed in a streamed resource (`gbuf_place_from_resource`) and of
/// a vertex buffer (`gbuf_vertex_buffer_create`; in the arena, a vertex
/// copy's). Set by the front end before the title runs.
static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(placed: usize, vertex: usize) {
    CLASSES[0].store(placed, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

/// A piece's kind, by its buffer object's class; for the report only.
/// The class of placed buffers is also that of the title's plain buffer
/// objects whose bind has no vertex, index or constant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

#[cfg(feature = "diagnostics")]
const KINDS: [&str; 3] = ["placed", "vertex copy", "other"];

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

struct Piece {
    /// Which making this is (a copy queued for an older one is dropped).
    id: u64,
    /// The slot of its buffer, its offset there and its bytes (on 256).
    slot: u32,
    offset: u64,
    len: u64,
    /// The system copy: the buffer object's memory, and the bytes it uses
    /// (count x stride).
    system: usize,
    used: usize,
    object: usize,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    bind: u16,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: Kind,
    /// A program was declared to write it.
    written: bool,
    /// The chunks of its buffer it lies on, where the buffer is a reserved
    /// one: they keep their memory while this is held.
    span: Option<crate::sparse::Span>,
    /// A bind was answered from it (diagnostics).
    #[cfg(feature = "diagnostics")]
    bound: bool,
}

impl Piece {
    fn meets(&self, a: usize, b: usize) -> bool {
        self.system < b && a < self.system + self.used.max(1)
    }
}

/// A buffer of pieces: a large one (its free units) or one of its own.
struct Buffer {
    resource: ID3D12Resource,
    /// The slots it takes.
    slots: u32,
    /// The size it was made with. An own buffer takes less than its slots' addresses.
    bytes: u64,
    /// A large buffer's free units: first unit → units, apart.
    free: Option<BTreeMap<u32, u32>>,
    /// A large buffer that is a reserved one: its memory follows its
    /// pieces' spans.
    sparse: Option<Arc<crate::sparse::Sparse>>,
    /// Since when a large buffer committed whole has been seen with no piece
    /// in it, by [`State::take_empty`]'s clock.
    empty_since: Option<u64>,
}

/// The end of the lists live at a release, as the entry that waits for them
/// sees it: [`LISTS_LIVE`] until they have all ended, then the number of
/// submissions started at that time.
type ListsEnd = Arc<AtomicU64>;
const LISTS_LIVE: u64 = u64::MAX;

/// What waits for the submissions started at a release (or, held for lists,
/// at their end) to finish.
enum Rest {
    /// Units of a large buffer, with the chunks the piece held: a list
    /// started before the release may still read them.
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    /// An own buffer's slots.
    Own(u32),
}

/// A copy that waits for a submission, then the one handed out to it
/// ([`take`]).
pub(crate) struct QueuedCopy {
    /// Copy parameters (destination resource, upload source, offset, length).
    pub(crate) copy: crate::host::CopyUp,
    /// The upload arena `copy.from` is; none for a buffer of its own.
    arena: Option<usize>,
    /// Keeps the arena from reuse while the copy waits; gone once taken.
    pin: Option<crate::staging::Pin>,
}

impl QueuedCopy {
    /// The `len` bytes written into `cut` go to offset `at` of `to`.
    fn new(cut: crate::staging::PinnedCut, to: ID3D12Resource, at: u64, len: u64) -> Self {
        Self {
            copy: crate::host::CopyUp {
                class: crate::host::CopyClass::Pieces,
                to,
                from: cut.buffer,
                offset: cut.offset,
                at,
                len,
            },
            arena: cut.arena,
            pin: cut.pin,
        }
    }

    /// Whether `copy.from` is an upload buffer of this copy alone, which
    /// must outlive the submission that takes it. (An arena is kept by its
    /// ring.)
    pub(crate) fn own_upload(&self) -> bool {
        self.arena.is_none()
    }

    /// Unpacks the destination buffer, upload source buffer, copy length, and
    /// whether the upload source is an unpooled buffer dedicated to this copy
    /// (`arena.is_none()`).
    pub(crate) fn into_resources(self) -> (ID3D12Resource, ID3D12Resource, u64, bool) {
        debug_assert!(self.pin.is_none(), "QueuedCopy::into_resources called before unpin");
        (self.copy.to, self.copy.from, self.copy.len, self.arena.is_none())
    }
}

/// Objects removed from `State` during [`State::settle`] to be dropped
/// after releasing `STATE` (and offloaded to `larp-reaper` on the submit path).
#[allow(dead_code)]
enum SettledDrop {
    Span(crate::sparse::Span),
    Buffer(Buffer),
}
// SAFETY: `ID3D12Resource`, `Sparse`, and `Span` are free-threaded / Send.
unsafe impl Send for SettledDrop {}

struct State {
    /// By first slot.
    buffers: BTreeMap<u32, Buffer>,
    /// Slots taken, by any buffer.
    taken: Vec<bool>,
    /// By address.
    pieces: BTreeMap<u64, Piece>,
    /// By each [`REACH`] bytes of the arena its system copy meets (pieces'
    /// system ranges may meet each other's).
    by_system: crate::host::FastMap<usize, Vec<u64>>,
    /// A buffer object's piece.
    by_object: crate::host::FastMap<usize, u64>,
    /// What waits for submissions, each with the number of the last one it
    /// waits for.
    resting: VecDeque<(u64, Rest)>,
    /// What waits for lists first, in the order of the releases; it goes on
    /// to `resting` with the number its lists ended at.
    held: VecDeque<(ListsEnd, Rest)>,
    /// Copies waiting for the next submission.
    copies: Vec<QueuedCopy>,
    /// Queued bytes plus reservations still being prepared outside `STATE`.
    bytes: u64,
    /// The part of `bytes` that `copies` holds.
    queued_bytes: u64,
    uploads: crate::staging::PinnedStaging,
    next_id: u64,
    large_made: u64,
    own_made: u64,
}
// SAFETY: D3D12 objects are free-threaded; the upload mapping is written
// only by the thread that cut its range.
unsafe impl Send for State {}

impl Default for State {
    fn default() -> Self {
        Self {
            buffers: BTreeMap::new(),
            taken: Vec::new(),
            pieces: BTreeMap::new(),
            by_system: crate::host::FastMap::default(),
            by_object: crate::host::FastMap::default(),
            resting: VecDeque::new(),
            held: VecDeque::new(),
            copies: Vec::new(),
            bytes: 0,
            queued_bytes: 0,
            uploads: crate::staging::PinnedStaging::new(
                UPLOAD,
                OWN_UPLOAD,
                16,
                false,
                "the pieces' upload memory",
                |_, _| {},
                Some(&UPLOAD_STATS),
            ),
            next_id: 0,
            large_made: 0,
            own_made: 0,
        }
    }
}

static UPLOAD_STATS: crate::staging::UploadStats = crate::staging::UploadStats::new();
static UPLOAD_REPORT: crate::staging::UploadReport =
    crate::staging::UploadReport::new(&UPLOAD_STATS);

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Lock-free mirrors of `State::copies` non-empty and the earliest
/// `State::resting` submission number so [`take`] skips `STATE` when idle.
static HAS_COPIES: AtomicBool = AtomicBool::new(false);
static NEXT_REST: AtomicU64 = AtomicU64::new(u64::MAX);
/// The lists some entry of `State::held` waited for have ended since
/// [`State::settle`] last looked, so [`take`] looks again. An entry whose
/// lists are live is in neither mirror: it costs a submission nothing, and
/// the end of its lists sets this.
static LISTS_ENDED: AtomicBool = AtomicBool::new(false);
/// Signalled when a submission or cancellation frees upload space.
static DRAINED: Condvar = Condvar::new();

/// The lists live at a release have ended: `end` is told the submissions
/// started by now. Runs wherever the last of them ends, with any lock held
/// there, so it takes none.
///
/// The order of locks: `STATE`, then those of `crate::descriptor::stage`
/// (`left`, `changed` and the order of lists, taken by [`State::release`] and
/// [`State::settle`]). Nothing that runs at a list's end may take `STATE`.
fn lists_ended(end: &ListsEnd) {
    // Release: pairs with the Acquire load in `settle`. The number first: a
    // settle that takes the flag down before this finds the number, or the
    // flag up again at its next look.
    end.store(crate::host::submissions().0, Ordering::Release);
    LISTS_ENDED.store(true, Ordering::Release);
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host copy object of each slot (an own buffer's in each of its
/// slots), read at every bind without the state's lock.
static SHADOWS: RwLock<Vec<Option<Arc<Shadow>>>> = RwLock::new(Vec::new());

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

impl State {
    /// The piece holding `address`.
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces.range(..=address).next_back().filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    /// Live pieces whose system range meets `[a, b)`, by address.
    fn meeting(&self, a: usize, b: usize) -> Vec<u64> {
        let mut found = Vec::new();
        for part in a / REACH..=(b.max(a + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else { continue };
            found.extend(there.iter().copied().filter(|address| self.pieces.get(address).is_some_and(|p| p.meets(a, b))));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Making a piece only reports overlaps. Fills and releases always need
    /// the full set, even when the report is off.
    fn overlaps_for_report(&self, system: usize, len: usize) -> Vec<u64> {
        if cfg!(feature = "diagnostics") {
            self.meeting(system, system + len.max(1))
        } else {
            Vec::new()
        }
    }

    /// What waited for submissions that have now finished is free again.
    /// Returns detached buffers/spans so the caller drops them outside `STATE`.
    fn settle(&mut self) -> Vec<SettledDrop> {
        // The flag down before the look: an end told during it raises it again.
        if LISTS_ENDED.swap(false, Ordering::AcqRel) {
            // From the front only: the ends come in the order of the
            // releases, but for two threads that end lists at once, and then
            // the one behind sets the flag as well.
            while let Some(end) = self.held.front().map(|h| h.0.load(Ordering::Acquire)).filter(|&e| e != LISTS_LIVE) {
                let Some((_, rest)) = self.held.pop_front() else { break };
                self.resting.push_back((end, rest));
            }
        }
        let finished = crate::host::submissions().1;
        let mut dropped = Vec::new();
        while self.resting.front().is_some_and(|r| r.0 <= finished) {
            let Some((_, rest)) = self.resting.pop_front() else { break };
            add(SETTLED, 1);
            match rest {
                Rest::Units(slot, first, n, span) => {
                    if let Some(free) = self.buffers.get_mut(&slot).and_then(|b| b.free.as_mut()) {
                        give(free, first, n);
                    }
                    if let Some(span) = span {
                        dropped.push(SettledDrop::Span(span));
                    }
                }
                Rest::Own(slot) => dropped.extend(self.take_out(slot).map(SettledDrop::Buffer)),
            }
        }
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
        dropped
    }

    /// The bytes of the live pieces, and those of released ones that wait
    /// for lists and for submissions. What the memory report has for geometry
    /// past these is free space in the buffers.
    fn held_bytes(&self) -> [u64; 3] {
        let of = |rest: &Rest| match rest {
            Rest::Units(_, _, n, _) => u64::from(*n) * UNIT,
            Rest::Own(slot) => self.buffers.get(slot).map_or(0, |b| b.bytes),
        };
        [
            self.pieces.values().map(|p| p.len).sum(),
            self.held.iter().map(|(_, rest)| of(rest)).sum(),
            self.resting.iter().map(|(_, rest)| of(rest)).sum(),
        ]
    }

    /// [`State::held_bytes`] in words.
    fn held_line(&self) -> String {
        let [live, lists, submissions] = self.held_bytes();
        format!(
            "pieces: streamed geometry: {} pieces of {} MB in {} buffers; released and not free yet: {} MB wait for \
             lists recorded before, {} MB for submissions",
            self.pieces.len(),
            live >> 20,
            self.buffers.len(),
            lists >> 20,
            submissions >> 20,
        )
    }

    /// The buffer at `slot`, out of the table with its slots free again: to
    /// be dropped outside `STATE`. Lists not yet run that still hold the host
    /// copy keep it.
    fn take_out(&mut self, slot: u32) -> Option<Buffer> {
        let b = self.buffers.remove(&slot)?;
        let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
        for s in slot..slot + b.slots {
            self.taken[s as usize] = false;
            if let Some(e) = shadows.get_mut(s as usize) {
                *e = None;
            }
        }
        // Views staged there answer no more.
        let start = slot_address(slot);
        crate::descriptor::stage::changed(start, start + u64::from(b.slots) * LARGE);
        Some(b)
    }

    /// The large buffers committed whole that had no piece in them from a
    /// look at least [`EMPTY_MS`] before `now` on, out of the table. The space
    /// of a released piece is free only once nothing can read it
    /// ([`State::settle`]), so nothing reads such a buffer. (A reserved one
    /// has no memory where no piece lies.)
    fn take_empty(&mut self, now: u64) -> Vec<Buffer> {
        let mut idle = Vec::new();
        for (&slot, b) in &mut self.buffers {
            let empty = b.sparse.is_none() && b.free.as_ref().is_some_and(|free| free.get(&0) == Some(&UNITS));
            b.empty_since = empty.then(|| b.empty_since.unwrap_or(now));
            if b.empty_since.is_some_and(|since| now.saturating_sub(since) >= EMPTY_MS) {
                idle.push(slot);
            }
        }
        idle.into_iter().filter_map(|slot| self.take_out(slot)).collect()
    }

    /// `copy` waits for the next submission. Its bytes are in `bytes` already
    /// ([`wait_for_room`]).
    fn queue(&mut self, copy: QueuedCopy) {
        self.queued_bytes += copy.copy.len;
        self.copies.push(copy);
    }

    /// The copies that wait, for submission `number`: their arenas are marked
    /// with it, once per run of copies from the same one, and their bytes
    /// wait no more. Bytes reserved for copies not queued yet stay. The
    /// copies' pins are still held: let go with [`unpin`] once `STATE` is.
    fn take_copies(&mut self, number: u64) -> Vec<QueuedCopy> {
        let copies = std::mem::take(&mut self.copies);
        self.bytes -= std::mem::take(&mut self.queued_bytes);
        let mut marked = None;
        for copy in &copies {
            if copy.arena != marked {
                self.uploads.submitted(copy.arena, number);
                marked = copy.arena;
            }
        }
        copies
    }

    /// The first run of `n` free slots.
    fn free_slots(&self, n: u32) -> Option<u32> {
        let mut run = 0;
        for (i, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == n {
                return Some(i as u32 + 1 - n);
            }
        }
        None
    }

    /// A buffer of `slots` slots, `size` bytes, its host copy over its
    /// slots' addresses; `large` with all its units free.
    fn new_buffer(&mut self, slots: u32, size: u64, large: bool) -> Option<u32> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once(&SAID_SLOTS, "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let host = crate::host::host()?;
        // A large buffer is a reserved one where the host can (module
        // comment): in the common state, as a committed one is.
        let sparse = if large {
            let sparse = crate::sparse::Sparse::new(
                size,
                chunk(),
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                crate::sparse::Class::Geometry,
            );
            if sparse.is_none() {
                crate::sparse::whole(crate::sparse::Class::Geometry);
            }
            sparse
        } else {
            None
        };
        let resource = match &sparse {
            Some(s) => {
                crate::host::note_buffer("streamed geometry's pieces, reserved", s.resource(), size);
                Some(s.resource().clone())
            }
            None => host.uav_buffer(crate::hostmem::Pool::Geometry, size),
        };
        let Some(resource) = resource else {
            add(NO_BUFFER, 1);
            said_once(&SAID_BUFFER, "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let start = slot_address(slot);
        crate::host::name(&resource, || {
            format!("pieces {start:#x}+{size:#x}, {}", if large { "large" } else { "a piece's own" })
        });
        let shadow = Arc::new(Shadow::pieces(resource.clone(), start, size));
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + slots {
                self.taken[s as usize] = true;
                if let Some(e) = shadows.get_mut(s as usize) {
                    *e = Some(shadow.clone());
                }
            }
            crate::descriptor::stage::changed(start, start + u64::from(slots) * LARGE);
        }
        let free = large.then(|| BTreeMap::from([(0, UNITS)]));
        self.buffers.insert(slot, Buffer { resource, slots, bytes: size, free, sparse, empty_since: None });
        if large {
            self.large_made += 1;
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
        Some(slot)
    }

    /// Room for a piece of `len` bytes: its slot and offset, and the chunks
    /// it holds of a reserved buffer. `None` too (counted with no buffer)
    /// where the card has no memory for a chunk it needs.
    fn room(&mut self, len: u64) -> Option<(u32, u64, Option<crate::sparse::Span>)> {
        if len > OWN {
            let size = own_size(len);
            let slot = self.new_buffer(size.div_ceil(LARGE) as u32, size, false)?;
            return Some((slot, 0, None));
        }
        let n = (len / UNIT) as u32;
        let mut found = None;
        for (&slot, b) in &mut self.buffers {
            let Some(free) = b.free.as_mut() else { continue };
            if let Some(first) = take_units(free, n) {
                b.empty_since = None;
                found = Some((slot, first));
                break;
            }
        }
        let (slot, first) = match found {
            Some(found) => found,
            None => {
                let slot = self.new_buffer(1, LARGE, true)?;
                let free = self.buffers.get_mut(&slot)?.free.as_mut()?;
                (slot, take_units(free, n)?)
            }
        };
        let offset = u64::from(first) * UNIT;
        let b = self.buffers.get_mut(&slot)?;
        let span = match &b.sparse {
            Some(sparse) => match sparse.span(offset, len) {
                Some(span) => Some(span),
                None => {
                    if let Some(free) = b.free.as_mut() {
                        give(free, first, n);
                    }
                    add(NO_BUFFER, 1);
                    return None;
                }
            },
            None => None,
        };
        Some((slot, offset, span))
    }

    /// The piece at `address` is released: its space rests until the
    /// submissions started now have finished (where freed memory is held,
    /// `crate::perf_flags::hold_freed`: until every list live now has ended
    /// and the submissions started by then have finished), and the staged
    /// views' entries of the views the title made of it end
    /// (`crate::descriptor::stage::left`).
    fn release(&mut self, address: u64) {
        let Some(p) = self.pieces.remove(&address) else { return };
        crate::descriptor::stage::left(address, address + p.len.max(1));
        for part in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&part) {
                there.retain(|&a| a != address);
                if there.is_empty() {
                    self.by_system.remove(&part);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        let own = self.buffers.get(&p.slot).is_some_and(|b| b.free.is_none());
        let rest = if own { Rest::Own(p.slot) } else { Rest::Units(p.slot, (p.offset / UNIT) as u32, (p.len / UNIT) as u32, p.span) };
        if crate::perf_flags::hold_freed() {
            // A list recorded and not submitted yet is in no submission
            // counted here. (With no list live this is told at once.)
            let end: ListsEnd = Arc::new(AtomicU64::new(LISTS_LIVE));
            self.held.push_back((end.clone(), rest));
            crate::descriptor::stage::after_live_lists(Box::new(move || lists_ended(&end)));
            return;
        }
        let started = crate::host::submissions().0;
        self.resting.push_back((started, rest));
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
    }
}

/// Rechecks a pinned upload ring after taking its per-kind maker turn. The
/// ticket is a marker, not a held mutex: callers keep it across allocation,
/// then release it after installing the arena and dropping the ring lock.
fn recheck_after_upload_turn<'a, C, W>(
    want: W,
    turn: impl FnOnce() -> crate::ahead::Turn<'a>,
    mut cut: impl FnMut() -> Result<C, W>,
) -> (W, Option<C>, Option<crate::ahead::Ticket<'a>>) {
    let ticket = match turn() {
        crate::ahead::Turn::Again => None,
        crate::ahead::Turn::Make(ticket) => ticket,
    };
    match cut() {
        Ok(cut) => {
            drop(ticket);
            (want, Some(cut), None)
        }
        Err(want) => (want, None, ticket),
    }
}

/// `len` bytes of upload memory: the cut from the ring, or a buffer of its
/// own over [`OWN_UPLOAD`]. `STATE` protects the table only: memory to be
/// made is created outside `STATE` and installed under `STATE` afterwards,
/// dropping any redundant allocation outside `STATE`. Concurrent arena
/// misses use a bounded per-kind ticket and recheck before creating memory.
fn upload(len: u64) -> Option<crate::staging::PinnedCut> {
    let finished = crate::host::finished();
    let want = {
        let mut g = state();
        match g.get_or_insert_with(State::default).uploads.cut(len, finished) {
            Ok(cut) => return Some(cut),
            Err(want) => want,
        }
    };
    let (want, cut, ticket) = if want.is_arena() {
        recheck_after_upload_turn(
            want,
            || crate::ahead::turn_pinned(UPLOAD_GATE),
            || {
                let finished = crate::host::finished();
                let mut g = state();
                g.get_or_insert_with(State::default).uploads.cut(len, finished)
            },
        )
    } else {
        (want, None, None)
    };
    if let Some(cut) = cut {
        return Some(cut);
    }
    let made = want.make()?;
    let finished = crate::host::finished();
    let mut g = state();
    let (cut, spare) = match g
        .get_or_insert_with(State::default)
        .uploads
        .cut_with(len, made, finished)
    {
        Ok(res) => res,
        Err(rejected) => {
            drop(g);
            drop(ticket);
            drop(rejected);
            return None;
        }
    };
    drop(g);
    drop(ticket);
    drop(spare);
    Some(cut)
}

/// `n` units from the first free run that has them.
fn take_units(free: &mut BTreeMap<u32, u32>, n: u32) -> Option<u32> {
    let (&first, &len) = free.iter().find(|&(_, &len)| len >= n)?;
    free.remove(&first);
    if len > n {
        free.insert(first + n, len - n);
    }
    Some(first)
}

/// Units `[first, first + n)` free again, joined with their neighbours.
fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut n: u32) {
    if let Some((&a, &len)) = free.range(..first).next_back()
        && a + len == first
    {
        free.remove(&a);
        first = a;
        n += len;
    }
    if let Some(&len) = free.get(&(first + n)) {
        free.remove(&(first + n));
        n += len;
    }
    free.insert(first, n);
}

static SAID_SLOTS: std::sync::Once = std::sync::Once::new();
static SAID_BUFFER: std::sync::Once = std::sync::Once::new();
static SAID_UPLOAD: std::sync::Once = std::sync::Once::new();

fn said_once(once: &'static std::sync::Once, text: &'static str) {
    once.call_once(|| tracing::warn!("{text}"));
}

/// The title creates buffer object `object` (its vtable `vtable`, bind
/// `bind`) over `len` bytes of memory at `system` (`gbuf_create_resource`,
/// replaced by the front end). Memory in the arena gets a piece: its
/// address, which the object's +0x38 holds from now on, its bytes as they
/// are now on their way up. None for memory outside the arena, and
/// (counted) when the card or the range has no room: the buffer is then
/// served from title memory as any other.
pub fn make(object: usize, vtable: usize, system: usize, len: usize, bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !crate::pager::in_arena(system, len.max(1)) {
        // The object was made before, over memory in the arena, and not
        // ended since: that piece is not its any more.
        if let Some(s) = state().as_mut()
            && let Some(old) = s.by_object.get(&object).copied()
        {
            s.release(old);
            add(REMADE, 1);
        }
        return None;
    }
    let _zone = larp_tracy::zone!("pieces: made");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let kind = kind_of(vtable);
    let plen = (len as u64).max(1).next_multiple_of(UNIT);
    let settled_drop;
    let (address, id) = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        settled_drop = s.settle();
        // The same object made again with no end between: its piece is
        // not the title's any more.
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        let meeting = s.overlaps_for_report(system, len);
        if !meeting.is_empty() {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|a| s.pieces.get(a))
                .map(|p| (system + len).min(p.system + p.used).saturating_sub(system.max(p.system)))
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
            #[cfg(feature = "diagnostics")]
            for old in &meeting {
                if let Some(p) = s.pieces.get(old) {
                    made_over(*old, p, s.next_id, object, vtable, system, len, bind);
                }
            }
        }
        let Some((slot, offset, span)) = s.room(plen) else {
            add(REFUSED, 1);
            return None;
        };
        let address = slot_address(slot) + offset;
        s.next_id += 1;
        let id = s.next_id;
        s.pieces.insert(
            address,
            Piece {
                id,
                slot,
                offset,
                len: plen,
                system,
                used: len,
                object,
                bind,
                kind,
                written: false,
                span,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        for part in system / REACH..=(system + len.max(1) - 1) / REACH {
            s.by_system.entry(part).or_default().push(address);
        }
        s.by_object.insert(object, address);
        (address, id)
    };
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    add(MADE + kind as usize, 1);
    #[cfg(feature = "diagnostics")]
    made_bind(bind, kind, vtable);
    go_up(address, id, system, len, 0);
    add(MADE_BYTES, len as u64);
    #[cfg(feature = "diagnostics")]
    add(MADE_US, began.elapsed().as_micros() as u64);
    Some(address)
}

/// The piece made at `address` was not used after all (the title's
/// creation failed after it): released at once.
pub fn unmade(address: u64) {
    let mut g = state();
    if let Some(s) = g.as_mut() {
        s.release(address);
    }
}

/// The title ends buffer object `object`, whose memory is at `system`
/// (`gbuf_release`, before it runs): its piece is released. An object in
/// the arena with no piece is counted (one refused a piece, or one over a
/// piece's address: the compute graph's).
pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    match s.by_object.get(&object).copied() {
        Some(address) => {
            s.release(address);
            add(ENDED, 1);
        }
        None if crate::pager::in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

/// Fills `into` with `read_all`, zeroing and copying readable pages via
/// `copy_partial` on failure so recycled arenas never expose stale bytes.
fn fill_piece_upload(
    into: &mut [u8],
    read_all: impl FnOnce(&mut [u8]) -> bool,
    copy_partial: impl FnOnce(&mut [u8]),
) -> bool {
    if read_all(into) {
        return true;
    }
    into.fill(0);
    copy_partial(into);
    false
}

/// Whether system copies are read where they are (`LARP_PIECES_IN_PLACE`,
/// on unless turned off).
fn reads_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::asked("LARP_PIECES_IN_PLACE") != Some(false))
}

/// Reads `into.len()` bytes of a system copy: with `in_place` (the range
/// lies in the pager's arena) where they are, with no call into the system,
/// else through `kernel`. The arena's memory is readable or not committed,
/// and the pager may take it back at any time: the copy then faults (the
/// pager's own fault handler leaves these copies alone), and `kernel` reads
/// the whole range again or says it cannot be read.
fn read_system_copy(
    system: *const u8,
    into: &mut [u8],
    in_place: bool,
    kernel: impl FnOnce(*const u8, &mut [u8]) -> bool,
) -> bool {
    if in_place {
        if crate::safecopy::copy_known(system, into.as_mut_ptr(), into.len()) {
            #[cfg(feature = "diagnostics")]
            crate::regions::read_any(system as usize, into.len());
            add(IN_PLACE, 1);
            return true;
        }
        add(IN_PLACE_FAULTED, 1);
    }
    kernel(system, into)
}

/// `len` bytes of the system copy at `system` go up to `at` bytes into the
/// piece `id` at `address`, queued for the next submission; dropped if the
/// piece is gone by then.
fn go_up(address: u64, id: u64, system: usize, len: usize, at: u64) {
    if len == 0 {
        return;
    }
    wait_for_room(len as u64);
    let Some(cut) = upload(len as u64) else {
        add(NO_UPLOAD, 1);
        said_once(&SAID_UPLOAD, "pieces: no upload memory; a piece's bytes did not go up (said once; counted)");
        release_room(state(), len as u64);
        return;
    };
    // SAFETY: the upload memory cut for these `len` bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(cut.data, len) };
    let in_place = reads_in_place() && crate::pager::in_arena(system, len);
    if !fill_piece_upload(
        into,
        |buf| read_system_copy(system as *const u8, buf, in_place, crate::host::read_title),
        |buf| crate::host::copy_mapped(buf.as_mut_ptr(), system as *const u8, len, false),
    ) {
        add(UNREADABLE, 1);
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    let Some(to) = s.pieces.get(&address).filter(|p| p.id == id).and_then(|p| Some((s.buffers.get(&p.slot)?.resource.clone(), p.offset)))
    else {
        release_room(g, len as u64);
        return;
    };
    let (to, offset_in) = to;
    s.queue(QueuedCopy::new(cut, to, offset_in + at, len as u64));
    HAS_COPIES.store(true, Ordering::Release);
}

/// Waits up to a second for room, then reserves `len` through preparation
/// and queueing until the copy is taken or cancelled.
fn wait_for_room(len: u64) {
    let mut g = state();
    let busy = |g: &Option<State>| g.as_ref().is_some_and(|s| s.bytes > 0 && s.bytes + len > MOST);
    if busy(&g) {
        add(WAITS, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while busy(&g) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            g = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    g.get_or_insert_with(State::default).bytes += len;
}

fn release_room(mut g: std::sync::MutexGuard<'_, Option<State>>, len: u64) {
    if let Some(s) = g.as_mut() {
        s.bytes -= len;
        drop(g);
        DRAINED.notify_all();
    }
}

/// Lets go of the pins of `copies`, whose arenas are marked with their
/// submission ([`State::take_copies`]): an arena is then kept by that mark
/// alone, however long the caller holds the copies.
fn unpin(copies: &mut [QueuedCopy]) {
    for copy in copies {
        drop(copy.pin.take());
    }
}

/// The copies waiting for the submission `number` (`Host::pieces_send`,
/// ahead of its lists), with each upload arena marked submitted.
pub(crate) fn take(number: u64) -> Vec<QueuedCopy> {
    if !HAS_COPIES.load(Ordering::Acquire)
        && !LISTS_ENDED.load(Ordering::Acquire)
        && NEXT_REST.load(Ordering::Acquire) > crate::host::submissions().1
    {
        return Vec::new();
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return Vec::new() };
    let settled_drop = s.settle();
    let mut copies = s.take_copies(number);
    HAS_COPIES.store(false, Ordering::Release);
    drop(g);
    // After the arenas were marked under `STATE`: whoever finds an arena
    // without a pin, under that lock, finds the mark too.
    unpin(&mut copies);
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    if !copies.is_empty() {
        DRAINED.notify_all();
    }
    copies
}

/// These are committed whole LARGE-byte buffers, not unknown shared references.
/// Keep the reaper's actual byte admission limit; an oversized batch falls
/// back to dropping here, after the caller has released STATE.
pub(crate) fn reap_empty_whole<T: Send + 'static>(buffers: Vec<T>) {
    let bytes = buffers.len().saturating_mul(LARGE as usize);
    crate::host::reap_now(bytes, buffers);
}

/// Drops idle spare upload arenas past `IDLE_MS`, and large buffers no piece
/// has lain in for [`EMPTY_MS`], outside `STATE`.
pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let (released, stats, empty) = match STATE.try_lock() {
        Ok(mut g) => {
            let Some(s) = g.as_mut() else { return };
            (s.uploads.trim(finished, now), s.uploads.stats(), s.take_empty(now))
        }
        Err(_) => return,
    };
    if !empty.is_empty() {
        tracing::info!(
            "pieces: {} large buffer(s) of streamed geometry, {} MB, had no piece for {} s: given back",
            empty.len(),
            empty.len() as u64 * (LARGE >> 20),
            EMPTY_MS / 1000,
        );
        reap_empty_whole(empty.into_iter().map(SettledDrop::Buffer).collect());
    }
    if !released.is_empty() {
        tracing::debug!(
            arenas = released.len(),
            made = stats.0,
            reused = stats.1,
            own = stats.2,
            "pieces: released idle upload arenas"
        );
    }
}

/// Logs periodic upload-arena allocation, reuse, and dedicated-own fallback
/// counts without locking `STATE`, and as often what the pieces take
/// ([`State::held_line`]).
pub(crate) fn line() {
    const EVERY_MS: u64 = 60_000;
    let now = crate::host::now_ms();
    if let Some(text) = UPLOAD_REPORT.take_line("pieces", now, EVERY_MS) {
        tracing::info!("{text}");
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Relaxed);
    if now < last + EVERY_MS || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let text = state().as_ref().filter(|s| !s.buffers.is_empty()).map(State::held_line);
    if let Some(text) = text {
        tracing::info!("{text}");
    }
}

/// The title finished writing a vertex copy whose vertex buffer uses `len`
/// bytes at `system` (`crate::streamed::filled`): those bytes of its pieces
/// go up again.
pub(crate) fn filled(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 || len == 0 {
        return;
    }
    let found: Vec<(u64, u64, usize, usize, u64)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let (a, b) = (system, system + len);
        let meeting = s.meeting(a, b);
        meeting
            .into_iter()
            .filter_map(|address| {
                let p = s.pieces.get_mut(&address)?;
                #[cfg(feature = "diagnostics")]
                if p.bound {
                    add(FILLED_BOUND, 1);
                    p.bound = false;
                }
                let from = a.max(p.system);
                let to = b.min(p.system + p.used);
                (to > from).then(|| (address, p.id, from, to - from, (from - p.system) as u64))
            })
            .collect()
    };
    if found.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, id, from, n, at) in found {
        go_up(address, id, from, n, at);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

/// The streaming allocator takes the memory `[system, system + len)` back
/// (`crate::pager`): the pieces whose system copies meet it are released.
pub(crate) fn released(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    for address in s.meeting(system, system + len.max(1)) {
        s.release(address);
        add(RELEASED, 1);
    }
}

/// The host copy object of the buffer that holds `address`, a piece's
/// address (`crate::shadow` `found`, before anything else); None outside the
/// range or in a slot with no buffer.
#[track_caller]
pub(crate) fn answer(address: u64) -> Option<Arc<Shadow>> {
    if !holds(address, 1) {
        return None;
    }
    let shadow = SHADOWS.read().unwrap_or_else(|e| e.into_inner()).get(slot_of(address) as usize)?.clone();
    #[cfg(feature = "diagnostics")]
    {
        ANSWERED.note(std::panic::Location::caller(), 1);
        if let Some(s) = state().as_mut()
            && let Some(address) = s.at(address).map(|(a, _)| *a)
            && let Some(p) = s.pieces.get_mut(&address)
        {
            p.bound = true;
        }
    }
    shadow
}

/// Diagnostics: an address of the arena reached the card with no piece
/// behind it (`crate::shadow` `found`): answered as any title memory, and
/// counted with its asker.
#[cfg(feature = "diagnostics")]
pub(crate) fn arena_asked(address: u64, at: &'static std::panic::Location<'static>) {
    ARENA_ASKERS.note(at, 1);
    let mut first = FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner());
    if first.len() < 8 && !first.contains(&(address >> 16)) {
        first.push(address >> 16);
    }
}

/// The system copy of piece address `address`: where the CPU finds the
/// bytes the piece was made from. None for an address with no live piece.
pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let g = state();
    let (a, p) = g.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

/// Who reads at an address it was given ([`readable`]).
#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// A fill of constants or of a list's scratch memory (`HostList::defer_fill`).
    Fill = 0,
    /// A table's constant view off 256 bytes inside a piece (`crate::draw`).
    Constants = 1,
    /// Rectangle expansion (`crate::draw`).
    Rects = 2,
    /// The ray-tracing input's vertex header (`crate::rt`).
    Header = 3,
    /// The packed indices of format 53 (`crate::bvh`).
    PackedIndices = 4,
    /// A `Map` of a resource object at a piece (`crate::resource`).
    Map = 5,
}

#[cfg(feature = "diagnostics")]
const READERS: [&str; 6] = ["fills", "constant views", "rectangles", "vertex headers", "packed indices", "maps"];

/// Where the layer reads `[at, at + len)` (an address it was given): a
/// piece's system copy for a piece's address (counted by reader, and apart
/// where a program was declared to write the piece: its bytes on the card
/// are not the system copy's), else `at`.
pub(crate) fn readable(at: u64, len: u64, reader: Reader) -> u64 {
    #[cfg(test)]
    if matches!(reader, Reader::Fill) {
        test_support::FILL_READS.set(test_support::FILL_READS.get() + 1);
    }
    readable_piece(at, len, reader).0
}

/// The identity behind a system address recorded for a later CPU read.
#[derive(Clone, Copy)]
pub(crate) struct PieceRead {
    base: u64,
    id: u64,
    reader: Reader,
}

impl PieceRead {
    /// Leases the recorded bytes for the copy only. The pager calls
    /// [`released`] under its own lock before returning even a single slot.
    /// The copy must not take the pager lock or wait for a mapping change.
    pub(crate) fn with_source<T>(self, from: usize, len: usize, copy: impl FnOnce() -> Option<T>) -> Option<T> {
        let g = state();
        let p = g.as_ref()?.pieces.get(&self.base)?;
        // The aligned GPU allocation can extend past the actual system copy.
        if p.id != self.id || from.checked_sub(p.system)?.checked_add(len)? > p.used {
            return None;
        }
        // A shader write declared since lookup makes the card authoritative.
        if matches!(self.reader, Reader::Constants) && p.written {
            return None;
        }
        let result = copy();
        drop(g);
        result
    }
}

/// Like [`readable`], also recording the piece identity in the same lookup.
/// Constant views need an unwritten piece covering the entire system read.
pub(crate) fn readable_piece(at: u64, len: u64, reader: Reader) -> (u64, Option<PieceRead>) {
    if !holds(at, len) {
        return (at, None);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return (at, None);
    };
    let offset = at - a;
    if matches!(reader, Reader::Constants) {
        if p.written {
            #[cfg(feature = "diagnostics")]
            crate::host::CARD_CONSTANTS[10].fetch_add(1, Relaxed);
            return (at, None);
        }
        if offset.checked_add(len).is_none_or(|end| end > p.used as u64) {
            return (at, None);
        }
    }
    let Some(from) = (p.system as u64).checked_add(offset) else { return (at, None) };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    (from, Some(PieceRead { base: *a, id: p.id, reader }))
}

/// Shaders were declared to write `[address, address + len)`, piece
/// addresses (`Shadow::gpu_writes`): the piece is the GPU's from now on.
/// Counted by asker, kind and bind.
#[track_caller]
pub(crate) fn gpu_written(address: u64, len: u64) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(a) = s.at(address).map(|(a, _)| *a) else {
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let Some(p) = s.pieces.get_mut(&a) else { return };
    p.written = true;
    #[cfg(feature = "diagnostics")]
    {
        WRITERS.note(std::panic::Location::caller(), 1);
        add(WRITES + p.kind as usize, 1);
        add(WRITE_BYTES, len);
        let bind = p.bind;
        drop(g);
        let mut binds = WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner());
        *binds.entry(bind).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = len;
}

/// A write the layer would make itself at a piece's address.
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    /// The ray-tracing post-build size (`crate::rt`).
    PostBuild = 0,
    /// A list's write of a value (`crate::list` `defer_write_on`).
    ListWrite = 1,
    /// A title copy made in memory, to or from a piece (`crate::host`
    /// `copy_mapped`).
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

/// A write at a piece's address is refused: counted, the first of each
/// kind said.
pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

/// A write of ours into title memory the layer makes for the card's work.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    /// A list's bottom-of-pipe write (`crate::queue`).
    BottomOfPipe = 0,
    /// A title copy carried out in memory (`crate::host` `copy_mapped`).
    TitleCopy = 1,
}

/// Diagnostics: a write of ours into `[at, at + len)` that meets a live
/// piece's system copy is counted (none expected: the piece does not see
/// it).
#[cfg(feature = "diagnostics")]
pub(crate) fn ours(at: usize, len: usize, kind: Ours) {
    if RANGE[1].load(Relaxed) == 0 || !crate::pager::in_arena(at, len.max(1)) {
        return;
    }
    let meets = state().as_ref().is_some_and(|s| !s.meeting(at, at + len.max(1)).is_empty());
    if meets {
        add(OURS + kind as usize, 1);
    }
}

/// The compute graph's source object `object` (`gbuf_uav_alias_slot_create_q`,
/// replaced by the front end) asks for `size` bytes over its buffer: its
/// piece's address, the memory the title's new buffer is made at. None
/// (counted) for a source with no piece; a size past the piece's end is
/// counted and the piece's address given.
pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let g = state();
    let s = g.as_ref()?;
    let Some(&address) = s.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if s.at(address).is_some_and(|(a, p)| address - a + size > p.len) {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

/// Diagnostics: the ray-tracing input reads the 32 bytes before the vertex
/// buffer at `vb` from `header` (`crate::rt`): counted when `vb` is a
/// piece's and the header lies outside that piece (the format's header is
/// shorter than the input reads).
pub(crate) fn header(header: u64, vb: u64) {
    if !holds(vb, 1) {
        return;
    }
    let g = state();
    let Some(s) = g.as_ref() else { return };
    let same = match (s.at(header), s.at(vb)) {
        (Some((a, _)), Some((b, _))) => a == b,
        _ => false,
    };
    if !same {
        add(HEADER_OUTSIDE, 1);
    }
}

// ---- counts (diagnostics) ----

mod at {
    pub(super) const MADE: usize = 0; // by kind, 3
    pub(super) const MADE_BYTES: usize = 3;
    #[cfg(feature = "diagnostics")]
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    #[cfg(feature = "diagnostics")]
    pub(super) const FILLED_BOUND: usize = 16;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21; // by reader, 6
    pub(super) const READS_WRITTEN: usize = 27; // by reader, 6
    pub(super) const READ_NO_PIECE: usize = 33;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITES: usize = 34; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const OURS: usize = 42; // by kind, 2
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const HEADER_OUTSIDE: usize = 46;
    #[cfg(feature = "diagnostics")]
    pub(super) const VERTEX_CONSTANT: usize = 47;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const RECTS_GONE: usize = 54;
    pub(super) const IN_PLACE: usize = 55;
    pub(super) const IN_PLACE_FAULTED: usize = 56;
    pub(super) const COUNTS: usize = 57;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The rectangle expansion found a piece's system copy gone at submission
/// (`crate::draw`): its vertices were zeroed.
pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

/// The copies a submission sent up (`Host::pieces_send`).
pub(crate) fn sent(copies: &[QueuedCopy]) {
    add(UPLOADED, copies.len() as u64);
    add(UPLOADED_BYTES, copies.iter().map(|c| c.copy.len).sum());
}

/// Counts by where in our code they were asked: the place (a `&'static
/// Location` as an address, 0 while free) and its count. No lock.
#[cfg(feature = "diagnostics")]
struct Askers([(AtomicUsize, AtomicU64); 32]);

#[cfg(feature = "diagnostics")]
impl Askers {
    const fn new() -> Askers {
        Askers([const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32])
    }

    fn note(&self, at: &'static std::panic::Location<'static>, n: u64) {
        let key = std::ptr::from_ref(at) as usize;
        for slot in &self.0 {
            let held = slot.0.load(Relaxed);
            let ours = held == key
                || (held == 0 && slot.0.compare_exchange(0, key, Relaxed, Relaxed).map_or_else(|now| now == key, |_| true));
            if ours {
                slot.1.fetch_add(n, Relaxed);
                return;
            }
        }
    }

    /// The counts since the last take, largest first, as "where n".
    fn take(&self, frames: f64) -> (f64, String) {
        let mut v: Vec<(String, u64)> = self
            .0
            .iter()
            .filter_map(|slot| {
                let (key, n) = (slot.0.load(Relaxed), slot.1.swap(0, Relaxed));
                // SAFETY: a key is the address of the `&'static Location` it was stored from.
                (key != 0 && n > 0).then(|| (unsafe { &*(key as *const std::panic::Location<'static>) }.to_string(), n))
            })
            .collect();
        v.sort_by(|x, y| y.1.cmp(&x.1));
        let all = v.iter().map(|a| a.1).sum::<u64>() as f64 / frames;
        let named = v.iter().take(8).map(|(at, n)| format!("{at} {:.1}", *n as f64 / frames)).collect::<Vec<_>>().join(", ");
        (all, named)
    }
}

#[cfg(feature = "diagnostics")]
static ANSWERED: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static ARENA_ASKERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static WRITERS: Askers = Askers::new();
/// The first 64 KiB blocks of the arena asked for with no piece since the
/// last line.
#[cfg(feature = "diagnostics")]
static FIRST_ARENA: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Pieces made by bind bit, since the last line.
#[cfg(feature = "diagnostics")]
static BIND_BITS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Shader writes declared by the piece's bind, since the last line.
#[cfg(feature = "diagnostics")]
static WRITE_BINDS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());
/// The classes of the pieces of kind "other" seen, each named once.
#[cfg(feature = "diagnostics")]
static OTHER_CLASSES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Diagnostics, since the start: buffer objects made over bytes of a live
/// piece, by whether the bytes are the first object's exactly or only meet
/// them, and by whether the first object's header is still as it was made.
#[cfg(feature = "diagnostics")]
static OVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The first of them, named.
#[cfg(feature = "diagnostics")]
static OVER_NAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Diagnostics: buffer object `object` is made over bytes of the live
/// piece `old` at `address`: counted by what the two are, the first 24
/// named with the title's chain at the second making. A live piece's
/// object was not ended by the title (`ended`); whether it is still there
/// is read from its header: its memory (+0x18) the piece's system copy
/// and, unless it is a constant buffer (whose +0x38 is a view record), its
/// +0x38 the piece's address. A header that changed is a placed object
/// whose chunk was used again with no end.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
fn made_over(address: u64, old: &Piece, made: u64, object: usize, vtable: usize, system: usize, len: usize, bind: u16) {
    let word = |at: usize| {
        let mut held = [0u8; 8];
        crate::host::read_title((old.object + at) as *const u8, &mut held).then(|| u64::from_le_bytes(held))
    };
    let as_made = word(0x18) == Some(old.system as u64) && (old.bind & 4 != 0 || word(0x38) == Some(address));
    let same_bytes = old.system == system && old.used == len;
    let case = usize::from(!same_bytes) * 2 + usize::from(!as_made);
    OVER[case].fetch_add(1, Relaxed);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    if NAMED.fetch_add(1, Relaxed) < 24 {
        OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner()).push(format!(
            "first: object {:#x} {:?} bind {:#x} memory {:#x}+{:#x} made {} makings ago, its header {}; second: \
             object {object:#x} {:?} bind {bind:#x} memory {system:#x}+{len:#x}; by {}",
            old.object,
            old.kind,
            old.bind,
            old.system,
            old.used,
            made.saturating_sub(old.id),
            if as_made { "as it was made" } else { "changed" },
            kind_of(vtable),
            crate::writers::chain_text(&crate::writers::title_chain()),
        ));
    }
}

/// Diagnostics: a piece made with bind `bind`: counted by bit; one with a
/// vertex or index bit and the constant-buffer bit (its +0x38 a record,
/// which the rewritten loads would bind as an address) is named once; a
/// class of kind "other" is named once.
#[cfg(feature = "diagnostics")]
fn made_bind(bind: u16, kind: Kind, vtable: usize) {
    for (bit, n) in BIND_BITS.iter().enumerate() {
        if bind >> bit & 1 != 0 {
            n.fetch_add(1, Relaxed);
        }
    }
    if bind & 3 != 0 && bind & 4 != 0 {
        add(VERTEX_CONSTANT, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                bind = format_args!("{bind:#x}"),
                vtable = format_args!("{vtable:#x}"),
                "pieces: a buffer with a vertex or index bind and the constant-buffer bit has a piece; its +0x38 is a \
                 view record, which the root view loads take for an address (said once; counted)"
            )
        });
    }
    if kind == Kind::Other {
        let mut seen = OTHER_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&vtable) {
            seen.push(vtable);
            tracing::debug!(
                vtable = format_args!("{vtable:#x}"),
                bind = format_args!("{bind:#x}"),
                "pieces: a piece of a buffer object of another class than placed buffers and vertex buffers (said once \
                 per class)"
            );
        }
    }
}

/// The frame lines (diagnostics), with the range open.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (live, live_bytes, large, own, resting, waiting) = state().as_ref().map_or((0, 0, 0, 0, 0, 0), |s| {
        (
            s.pieces.len(),
            s.pieces.values().map(|p| p.len).sum::<u64>(),
            s.buffers.values().filter(|b| b.free.is_some()).count(),
            s.buffers.values().filter(|b| b.free.is_none()).count(),
            s.resting.len() + s.held.len(),
            s.bytes,
        )
    });
    tracing::debug!(
        "  pieces per frame: made {:.2} placed, {:.2} vertex copies, {:.2} other ({:.2} MB, {:.2} ms on the making \
         threads); vertex copies' fills {:.2} ({:.3} MB), fills with no piece {:.2}; copies sent up {:.2} ({:.2} MB); \
         released by the allocator {:.2}, at their object's end {:.2} (ends of objects in the arena with no piece \
         {:.2}), at their object's making again {:.2}; spaces free again once the submissions started at their \
         release finished {:.2}; buffer objects made over bytes a live piece has {:.2} ({:.3} MB of such bytes); large \
         buffers made {:.3}, own buffers made {:.3}; now \
         {live} pieces ({} MB), {large} large buffers, {own} own buffers, {resting} spaces waiting, {:.1} MB up \
         waiting; refused (served from title memory) {}: no slot {}, no buffer {}; upload memory refused {}, reads \
         in place {:.2} (faulted and read through the kernel {:.2}), not all there {}, waits for upload memory {:.2} ({:.2} gave up after 1 s)",
        per(MADE),
        per(MADE + 1),
        per(MADE + 2),
        mb(MADE_BYTES),
        c[MADE_US] as f64 / 1e3 / frames,
        per(FILLS),
        mb(FILL_BYTES),
        per(FILLS_NO_PIECE),
        per(UPLOADED),
        mb(UPLOADED_BYTES),
        per(RELEASED),
        per(ENDED),
        per(ENDED_NO_PIECE),
        per(REMADE),
        per(SETTLED),
        per(OVER_LIVE),
        mb(OVER_BYTES),
        per(LARGE_MADE),
        per(OWN_MADE),
        live_bytes >> 20,
        waiting as f64 / 1e6,
        c[REFUSED],
        c[NO_SLOT],
        c[NO_BUFFER],
        c[NO_UPLOAD],
        per(IN_PLACE),
        per(IN_PLACE_FAULTED),
        c[UNREADABLE],
        per(WAITS),
        per(WAIT_TIMEOUTS),
    );
    let n = crate::sparse::counts(crate::sparse::Class::Geometry);
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    // What the live pieces would hold with memory in steps of each size:
    // the steps any piece lies on (the pieces are in address order).
    const STEPS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
    let on_steps: [u64; 4] = state().as_ref().map_or([0; 4], |s| {
        let mut held = [0u64; 4];
        let mut next = [0u64; 4];
        for (&address, p) in &s.pieces {
            for (i, step) in STEPS.iter().enumerate() {
                let first = (address / step).max(next[i]);
                let end = (address + p.len).div_ceil(*step);
                if end > first {
                    held[i] += (end - first) * step;
                    next[i] = end;
                }
            }
        }
        held
    });
    tracing::debug!(
        "  pieces, the large buffers as reserved buffers with memory where pieces lie (tiled resources tier {}; from \
         tier 2): {} alive ({:.0} MB reserved, {:.1} MB with memory in {} chunks mapped); per frame: chunks mapped \
         {:.2}, unmapped {:.2}; since the start: pieces refused for \
         want of a chunk's memory {} (expected 0), large buffers made whole instead {}; the live pieces lie on {:.0} \
         MB in steps of 64 KiB, {:.0} of 256 KiB, {:.0} of 1 MiB, {:.0} of 4 MiB (own buffers with them)",
        n.tier,
        n.buffers,
        mib(n.reserved),
        mib(n.held),
        n.mapped,
        n.maps as f64 / frames,
        n.unmaps as f64 / frames,
        n.refused,
        n.whole,
        mib(on_steps[0]),
        mib(on_steps[1]),
        mib(on_steps[2]),
        mib(on_steps[3]),
    );
    let (answered, answerers) = ANSWERED.take(frames);
    let (arena, arena_askers) = ARENA_ASKERS.take(frames);
    let first: Vec<u64> = std::mem::take(&mut *FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, lookups answered from pieces {answered:.0} ({answerers}; a bind kept by a draw's memo or \
         a staged view asks once); arena addresses with no piece \
         answered as title memory {arena:.1} ({arena_askers}; the first blocks: {})",
        first.iter().map(|b| format!("{:#x}", b << 16)).collect::<Vec<_>>().join(", "),
    );
    let (writes, writers) = WRITERS.take(frames);
    let binds: BTreeMap<u16, u64> = std::mem::take(&mut *WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, shader writes declared into pieces {writes:.2} ({writers}; {:.2} MB), by kind {}, by bind \
         {}; into the range with no piece {:.2}",
        mb(WRITE_BYTES),
        KINDS.iter().enumerate().map(|(i, k)| format!("{k} {:.2}", per(WRITES + i))).collect::<Vec<_>>().join(", "),
        binds.iter().map(|(b, n)| format!("{b:#x} {:.2}", *n as f64 / frames)).collect::<Vec<_>>().join(", "),
        per(WRITES_NO_PIECE),
    );
    tracing::debug!(
        "  pieces per frame, the layer's reads at a piece's address, from its system copy: {}; of pieces a program was \
         declared to write (the card's bytes differ): {}; at an address of the range with no piece {:.2}; rectangles \
         whose system copy was gone at submission (not drawn) {:.2}; writes of ours refused (expected 0): {}; \
         writes of ours into a live piece's system copy (expected 0): bottom-of-pipe \
         {:.2}, title copies {:.2}",
        READERS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(READS + i))).collect::<Vec<_>>().join(", "),
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS_WRITTEN + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(READ_NO_PIECE),
        per(RECTS_GONE),
        REFUSALS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(REFUSED_WRITES + i))).collect::<Vec<_>>().join(", "),
        per(OURS),
        per(OURS + 1),
    );
    let bits: Vec<String> = BIND_BITS
        .iter()
        .enumerate()
        .filter_map(|(bit, n)| {
            let n = n.swap(0, Relaxed);
            (n > 0).then(|| format!("{:#x} {:.2}", 1u32 << bit, n as f64 / frames))
        })
        .collect();
    tracing::debug!(
        "  pieces per frame, the title's premises: pieces made by bind bit {}; with a vertex or index bit and the \
         constant-buffer bit {:.2} (expected 0); vertex copies filled again after a lookup answered from them {:.2} (expected 0); \
         ray-tracing vertex headers outside the vertex buffer's piece {:.2}; compute graph sources with no piece \
         {:.2}, asking past their piece's end {:.2}",
        if bits.is_empty() { "none".to_owned() } else { bits.join(", ") },
        per(VERTEX_CONSTANT),
        per(FILLED_BOUND),
        per(HEADER_OUTSIDE),
        per(ALIAS_NO_PIECE),
        per(ALIAS_PAST_END),
    );
    let over: Vec<u64> = OVER.iter().map(|n| n.load(Relaxed)).collect();
    if over.iter().any(|&n| n > 0) {
        tracing::debug!(
            "  pieces, buffer objects made over bytes of a live piece since the start: over the same bytes, the first \
             object's header as it was made {}, changed {}; over other bytes that meet them, as it was made {}, \
             changed {}",
            over[0],
            over[1],
            over[2],
            over[3],
        );
        for line in std::mem::take(&mut *OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner())).iter() {
            tracing::debug!("  pieces, a buffer object made over bytes of a live piece: {line}");
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) const ADDRESS: u64 = 1 << 46;
    static LOCK: Mutex<()> = Mutex::new(());
    thread_local! {
        pub(super) static FILL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Piece addresses with real release indexing, without a GPU upload.
    pub(crate) struct PieceRange {
        _lock: std::sync::MutexGuard<'static, ()>,
        #[cfg(feature = "diagnostics")]
        gone: u64,
    }

    impl PieceRange {
        pub(crate) fn new() -> Self {
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(RANGE[1].load(Relaxed), 0);
            assert!(state().is_none());
            FILL_READS.set(0);
            RANGE[0].store(ADDRESS, Relaxed);
            RANGE[1].store(UNIT, Relaxed);
            Self {
                _lock: lock,
                #[cfg(feature = "diagnostics")]
                gone: FRAME[RECTS_GONE].load(Relaxed),
            }
        }

        pub(crate) fn place(&self, bytes: &[u8]) {
            self.place_at(ADDRESS, bytes);
        }

        /// Install the first slot's backing buffer in a private test process.
        pub(crate) fn back_on_card(&self, size: u64) {
            open(ADDRESS as usize, LARGE as usize);
            let mut backing = State::default();
            assert_eq!(backing.new_buffer(1, size, false), Some(0));
            assert!(state().replace(backing).is_none());
        }

        /// Both table and root fills resolve their source on the recording
        /// thread in HostList::defer_fill, even for ordinary memory.
        pub(crate) fn fill_reads(&self) -> usize {
            FILL_READS.get()
        }

        /// Place another non-overlapping piece for release contention tests.
        pub(crate) fn place_at(&self, address: u64, bytes: &[u8]) {
            assert!(!bytes.is_empty());
            let len = (bytes.len() as u64).next_multiple_of(UNIT);
            let end = address - ADDRESS + len;
            if end > RANGE[1].load(Relaxed) {
                RANGE[1].store(end, Relaxed);
            }
            let system = bytes.as_ptr() as usize;
            let mut g = state();
            let s = g.get_or_insert_with(State::default);
            // Mock placements never submit uploads. Reuse the queue's storage
            // instead of retaining one entry per release for the entire run.
            const SETTLE_BATCH: usize = 1024;
            if s.resting.len() + s.held.len() >= SETTLE_BATCH {
                assert!(s.settle().is_empty() && s.resting.is_empty() && s.held.is_empty());
            }
            s.next_id += 1;
            let piece = Piece {
                id: s.next_id,
                slot: 0,
                offset: 0,
                len,
                system,
                used: bytes.len(),
                object: 0,
                bind: 0,
                kind: Kind::Other,
                written: false,
                span: None,
                #[cfg(feature = "diagnostics")]
                bound: false,
            };
            assert!(s.pieces.insert(address, piece).is_none());
            for part in system / REACH..=(system + bytes.len() - 1) / REACH {
                s.by_system.entry(part).or_default().push(address);
            }
        }

        #[cfg(feature = "diagnostics")]
        pub(crate) fn gone(&self) -> u64 {
            FRAME[RECTS_GONE].load(Relaxed) - self.gone
        }
    }

    impl Drop for PieceRange {
        fn drop(&mut self) {
            RANGE[1].store(0, Relaxed);
            RANGE[0].store(0, Relaxed);
            // Drop the card buffer, queued uploads, and shadow outside both locks.
            let backing = state().take();
            if backing.as_ref().is_some_and(|s| !s.buffers.is_empty()) {
                let _shadows = std::mem::take(&mut *SHADOWS.write().unwrap_or_else(|e| e.into_inner()));
            }
            // Release pairs with take's Acquire loads of the queue mirrors.
            HAS_COPIES.store(false, Ordering::Release);
            NEXT_REST.store(u64::MAX, Ordering::Release);
            LISTS_ENDED.store(false, Ordering::Release);
            drop(backing);
        }
    }

    use std::ffi::c_void;
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::core::{GUID, HRESULT, IUnknown_Vtbl, Interface};

    /// A resource for tests that only hold references to one and let them
    /// go. Never freed, so a reference too few is no use after free.
    #[repr(C)]
    struct Inert {
        calls: &'static IUnknown_Vtbl,
        references: AtomicU32,
    }

    static INERT: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: no_interface,
        AddRef: add_reference,
        Release: release_reference,
    };

    unsafe extern "system" fn no_interface(_: *mut c_void, _: *const GUID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the caller's place for the answer.
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_reference(this: *mut c_void) -> u32 {
        // SAFETY: called through `INERT`, so on an `Inert`, which is never freed.
        let this = unsafe { &*this.cast::<Inert>() };
        this.references.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release_reference(this: *mut c_void) -> u32 {
        // SAFETY: as in `add_reference`.
        let this = unsafe { &*this.cast::<Inert>() };
        this.references.fetch_sub(1, Relaxed) - 1
    }

    /// An inert resource and its live reference count. Only clone and drop it.
    pub(crate) fn counted_resource() -> (ID3D12Resource, &'static AtomicU32) {
        let inert: &'static Inert = Box::leak(Box::new(Inert { calls: &INERT, references: AtomicU32::new(1) }));
        // SAFETY: an object whose first word is its table of calls, and whose
        // one reference goes to the result. These tests only clone and drop
        // it, which takes no call past `IUnknown`'s.
        let resource = unsafe { ID3D12Resource::from_raw(std::ptr::from_ref(inert).cast_mut().cast()) };
        (resource, &inert.references)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{ADDRESS, PieceRange, counted_resource};
    use super::*;
    use crate::staging::{PinnedCut, PinnedMade, PinnedStaging};

    fn resource() -> ID3D12Resource {
        counted_resource().0
    }

    /// The bytes of an arena of [`small_table`].
    const SMALL: usize = 64;

    /// A table whose upload arenas hold [`SMALL`] bytes.
    fn small_table() -> State {
        State {
            uploads: PinnedStaging::new(SMALL as u64, SMALL as u64, 16, false, "test upload", |_, _| {}, None),
            ..State::default()
        }
    }

    /// `len` bytes of a new arena over `memory`.
    fn cut_new(table: &mut State, memory: &mut [u8; SMALL], len: u64) -> PinnedCut {
        let made = PinnedMade::test_arena(resource(), memory.as_mut_ptr());
        let (cut, spare) = table.uploads.cut_with(len, made, 0).ok().unwrap();
        assert!(spare.is_none(), "an arena in the table had room");
        cut
    }

    /// `len` bytes of an arena of `table`, with submissions up to `finished`
    /// finished: none where every arena is full and still in use.
    fn cut(table: &mut State, len: u64, finished: u64) -> Option<PinnedCut> {
        table.uploads.cut(len, finished).ok()
    }

    /// A copy of `len` bytes from an upload buffer of its own.
    fn own_copy(len: u64) -> QueuedCopy {
        let cut = PinnedCut { buffer: resource(), offset: 0, data: std::ptr::null_mut(), arena: None, pin: None };
        QueuedCopy::new(cut, resource(), 0, len)
    }

    /// `copy` waits in `table`, its bytes reserved as `go_up` does.
    fn reserve_and_queue(table: &mut State, copy: QueuedCopy) {
        table.bytes += copy.copy.len;
        table.queue(copy);
    }

    #[test]
    fn upload_memory_is_the_pcs_on_every_host() {
        let heap = State::default().uploads.heap();
        assert_eq!(heap.target(false, false), crate::staging::UploadTarget::Upload, "on Windows");
        assert_eq!(heap.target(true, false), crate::staging::UploadTarget::Upload, "under Wine");
    }

    #[test]
    fn upload_miss_rechecks_ring_after_another_maker_finishes() {
        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::ahead::Turn::Again,
            || Ok::<_, &str>(42),
        );
        assert_eq!(want, "arena");
        assert_eq!(cut, Some(42));
        assert!(ticket.is_none());

        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::ahead::Turn::Make(None),
            || Ok::<_, &str>(43),
        );
        assert_eq!(want, "arena");
        assert_eq!(
            cut,
            Some(43),
            "a timed-out caller still rechecks before allocating"
        );
        assert!(ticket.is_none());
    }

    #[test]
    fn upload_miss_after_turn_again_recheck_falls_back_to_inline_arena() {
        struct Want(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl Want {
            fn make(self) -> Option<u32> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some(42)
            }
        }

        let inline_makes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_want = || Want(std::sync::Arc::clone(&inline_makes));
        let (want, cut, ticket) = recheck_after_upload_turn(
            make_want(),
            || crate::ahead::Turn::Again,
            || Err::<u32, Want>(make_want()),
        );

        assert!(cut.is_none());
        assert!(ticket.is_none(), "Turn::Again carries no maker ticket");
        assert_eq!(want.make(), Some(42), "the caller creates its arena inline");
        assert_eq!(inline_makes.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn upload_miss_keeps_maker_ticket_when_recheck_still_misses() {
        let gate = crate::ahead::Gate::new();
        let crate::ahead::Turn::Make(Some(ticket)) = gate.turn_with(
            "pieces upload test",
            std::time::Duration::from_secs(1),
            |_| {},
        ) else {
            panic!("test must acquire the maker ticket");
        };
        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::ahead::Turn::Make(Some(ticket)),
            || Err::<u32, &str>("still needs an arena"),
        );
        assert_eq!(want, "still needs an arena");
        assert!(cut.is_none());
        let ticket = ticket.expect("maker ticket must stay alive across allocation");
        assert!(
            gate.try_ticket_with_gen("pieces upload test", None).is_none(),
            "a second maker must not enter while the first allocation is in flight"
        );
        drop(ticket);
        assert!(
            gate.try_ticket_with_gen("pieces upload test", None).is_some(),
            "the gate must release after the first allocation completes"
        );
    }

    #[test]
    fn taken_copies_mark_each_arena_however_they_interleave() {
        let mut table = small_table();
        let (mut a, mut b) = ([0; SMALL], [0; SMALL]);
        let a1 = cut_new(&mut table, &mut a, 32);
        let a2 = cut(&mut table, 32, 0).unwrap();
        let b1 = cut_new(&mut table, &mut b, 32);
        let b2 = cut(&mut table, 32, 0).unwrap();
        assert_eq!([&a1, &a2, &b1, &b2].map(|c| c.arena), [Some(0), Some(0), Some(1), Some(1)]);
        for piece in [a1, b1] {
            reserve_and_queue(&mut table, QueuedCopy::new(piece, resource(), 0, 32));
        }
        reserve_and_queue(&mut table, own_copy(8));
        for piece in [b2, a2] {
            reserve_and_queue(&mut table, QueuedCopy::new(piece, resource(), 0, 32));
        }

        let mut taken = table.take_copies(7);
        unpin(&mut taken);
        assert_eq!(
            taken.iter().map(|c| (c.copy.len, c.own_upload())).collect::<Vec<_>>(),
            [(32, false), (32, false), (8, true), (32, false), (32, false)],
        );
        assert!(cut(&mut table, 64, 6).is_none(), "submission 7 may still read both arenas");
        let first = cut(&mut table, 64, 7).expect("an arena submission 7 is done with");
        let second = cut(&mut table, 64, 7).expect("the other arena");
        assert_eq!([first.arena, second.arena], [Some(0), Some(1)]);
    }

    #[test]
    fn a_cut_not_queued_yet_keeps_its_arena_past_a_take() {
        let mut table = small_table();
        let mut memory = [0; SMALL];
        let queued = cut_new(&mut table, &mut memory, 32);
        let writing = cut(&mut table, 32, 0).unwrap();
        reserve_and_queue(&mut table, QueuedCopy::new(queued, resource(), 0, 32));

        let mut taken = table.take_copies(7);
        unpin(&mut taken);
        assert!(cut(&mut table, 64, 7).is_none(), "its thread still writes the cut");
        drop(writing);
        assert!(cut(&mut table, 64, 7).is_some(), "nothing is left in the arena");
    }

    #[test]
    fn take_lets_go_of_every_pin_while_its_copies_are_held() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "take_lets_go_of_every_pin_while_its_copies_are_held",
            &[],
            || {
                let _range = PieceRange::new();
                let mut memory = [0; SMALL];
                {
                    let mut g = state();
                    let table = g.insert(small_table());
                    let pieces = [(cut_new(table, &mut memory, 16), 16), (cut(table, 48, 0).unwrap(), 48)];
                    for (piece, len) in pieces {
                        reserve_and_queue(table, QueuedCopy::new(piece, resource(), 0, len));
                    }
                    assert!(cut(table, 64, 7).is_none(), "the copies wait");
                }
                // Release pairs with take's Acquire load.
                HAS_COPIES.store(true, Ordering::Release);

                let taken = take(7);
                assert_eq!(taken.len(), 2);
                let mut g = state();
                let table = g.as_mut().unwrap();
                assert!(cut(table, 64, 6).is_none(), "submission 7 may still read the arena");
                assert!(cut(table, 64, 7).is_some(), "a taken copy still holds its pin");
                drop(g);
                drop(taken);
            },
        );
    }

    #[test]
    fn waiting_bytes_follow_reservations_cancels_queued_copies_and_takes() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "waiting_bytes_follow_reservations_cancels_queued_copies_and_takes",
            &[],
            || {
                let _range = PieceRange::new();
                let waiting = || state().as_ref().map(|s| (s.bytes, s.queued_bytes)).unwrap();
                let queue = |len| state().as_mut().unwrap().queue(own_copy(len));
                let taken = |number| {
                    // Release pairs with take's Acquire load.
                    HAS_COPIES.store(true, Ordering::Release);
                    take(number).iter().map(|c| c.copy.len).collect::<Vec<_>>()
                };
                for len in [19, 11, 7] {
                    wait_for_room(len);
                }
                assert_eq!(waiting(), (37, 0));
                queue(19);
                assert_eq!(waiting(), (37, 19));
                release_room(state(), 11);
                assert_eq!(waiting(), (26, 19));
                queue(7);
                wait_for_room(5);
                assert_eq!(waiting(), (31, 26));
                assert_eq!(taken(1), [19, 7]);
                assert_eq!(waiting(), (5, 0), "one upload is still being prepared");
                assert!(taken(2).is_empty());
                assert_eq!(waiting(), (5, 0), "nothing was queued since");
                queue(5);
                assert_eq!(taken(3), [5]);
                assert_eq!(waiting(), (0, 0));
            },
        );
    }

    #[test]
    fn take_keeps_uploads_still_being_prepared() {
        let _range = PieceRange::new();
        // Reserve directly to simulate two go_up calls before either queues its copy.
        wait_for_room(37);
        wait_for_room(19);
        // A settled release makes take visit STATE even with no queued copies.
        state().as_mut().unwrap().resting.push_back((0, Rest::Units(0, 0, 1, None)));
        // Release pairs with take's Acquire load of the earliest release.
        NEXT_REST.store(0, Ordering::Release);
        assert!(std::thread::spawn(|| take(1).is_empty()).join().unwrap());
        assert!(state().as_ref().unwrap().resting.is_empty());
        assert_eq!(state().as_ref().unwrap().bytes, 56);
        release_room(state(), 19);
        assert_eq!(state().as_ref().unwrap().bytes, 37);
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    #[ignore = "requires D3D12 upload and destination buffers"]
    fn take_releases_only_queued_bytes_after_a_stale_upload() {
        // Other hardware tests can drain the shared queue through Host::execute.
        if !in_test_child("pieces::tests::take_releases_only_queued_bytes_after_a_stale_upload") {
            return;
        }
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        };
        let resource = host.uav_buffer(crate::hostmem::Pool::Geometry, UNIT).expect("piece buffer");
        let range = PieceRange::new();
        let bytes = [0x55u8; 64];
        range.place(&bytes);
        let id = {
            let mut g = state();
            let s = g.as_mut().unwrap();
            s.buffers.insert(0, Buffer { resource, slots: 1, bytes: UNIT, free: None, sparse: None, empty_since: None });
            s.pieces[&ADDRESS].id
        };
        let from = bytes.as_ptr() as usize;
        wait_for_room(37);
        go_up(ADDRESS, id, from, 19, 0);
        go_up(ADDRESS, id - 1, from, 11, 0);
        go_up(ADDRESS, id, from + 19, 7, 19);
        assert_eq!(state().as_ref().unwrap().bytes, 63);
        let copies = take(1);
        assert_eq!(copies.iter().map(|c| c.copy.len).collect::<Vec<_>>(), [19, 7]);
        assert_eq!(state().as_ref().unwrap().bytes, 37);
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    fn cancelling_an_upload_wakes_waiters_for_room() {
        let _range = PieceRange::new();
        wait_for_room(37);
        wait_for_room(MOST - 37);
        // Holding STATE until the wait starts prevents a lost notification.
        let mut g = state();
        let cancel = std::thread::spawn(|| release_room(state(), MOST - 37));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while g.as_ref().unwrap().bytes == MOST {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let (next, result) = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner());
            g = next;
            assert!(!result.timed_out(), "cancellation did not signal DRAINED");
        }
        assert_eq!(g.as_ref().unwrap().bytes, 37);
        drop(g);
        cancel.join().unwrap();
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    fn creation_only_queries_overlaps_for_diagnostics_but_release_always_finds_aliases() {
        let bytes = [0u8; 64];
        let range = PieceRange::new();
        range.place_at(ADDRESS + UNIT, &bytes[8..24]);
        range.place(&bytes[..16]);
        range.place_at(ADDRESS + 2 * UNIT, &bytes[16..]);
        let at = bytes.as_ptr() as usize + 15;
        {
            let g = state();
            let table = g.as_ref().unwrap();
            let aliases = [ADDRESS, ADDRESS + UNIT];
            assert_eq!(table.meeting(at, at + 1), aliases);
            for len in [0, 1] {
                let reported = table.overlaps_for_report(at, len);
                if cfg!(feature = "diagnostics") {
                    assert_eq!(reported, aliases);
                } else {
                    assert!(reported.is_empty());
                }
            }
        }
        released(at, 1);
        assert_eq!(system(ADDRESS), None);
        assert_eq!(system(ADDRESS + UNIT), None);
        assert_eq!(system(ADDRESS + 2 * UNIT), Some((at + 1) as u64));
    }

    /// cargo test --release -p larp-gpu --lib piece_creation_scan -- --ignored --nocapture
    #[test]
    #[ignore = "synthetic cost of overlap queries for adjacent pieces"]
    fn piece_creation_scan() {
        use std::hint::black_box;

        let bytes = [0u8; 4096];
        let range = PieceRange::new();
        for (i, chunk) in bytes.chunks_exact(64).enumerate() {
            range.place_at(ADDRESS + i as u64 * UNIT, &chunk[..32]);
        }
        let g = state();
        let table = g.as_ref().unwrap();
        let at = bytes.as_ptr() as usize;
        for report_only in [false, true] {
            let start = std::time::Instant::now();
            for i in 0..4096 {
                let system = black_box(at + (i % 64) * 64 + 32);
                let found = if report_only {
                    table.overlaps_for_report(system, 32)
                } else {
                    table.meeting(system, system + 32)
                };
                black_box(found);
            }
            eprintln!("4096 overlap queries, report_only={report_only}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn deferred_rect_read_holds_release_lock_through_copy_and_rejects_padding() {
        let bytes = [0x11; 64];
        let range = PieceRange::new();
        range.place(&bytes);
        let (from, piece) = readable_piece(ADDRESS + 16, 48, Reader::Rects);
        let piece = piece.expect("a live piece");
        let from = from as usize;
        let blocked = piece.with_source(from, 48, || {
            // A concurrent release must not get past the identity check.
            let probe = std::thread::spawn(|| {
                matches!(STATE.try_lock(), Err(std::sync::TryLockError::WouldBlock))
            });
            Some(probe.join().unwrap())
        });
        assert_eq!(blocked, Some(true));
        assert_eq!(piece.with_source(from, 49, || Some(())), None);
        released(from, 1);
        assert_eq!(piece.with_source(from, 48, || Some(())), None);
    }

    #[test]
    fn a_system_copy_is_read_in_place_and_through_the_kernel_once_it_faults() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const PAGE: usize = 4096;
        const LEN: usize = PAGE + 512;
        // SAFETY: two pages of this test's own, freed at its end.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!base.is_null());
        let system = base.cast::<u8>().cast_const();
        // SAFETY: the two committed pages; the borrow ends in this statement.
        unsafe { std::slice::from_raw_parts_mut(base.cast::<u8>(), 2 * PAGE) }
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i % 251) as u8);
        let expected: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        let mut dst = vec![0xAA; LEN];
        // There: no kernel call.
        assert!(read_system_copy(system, &mut dst, true, |_, _| panic!("the copy in place must do")));
        assert_eq!(dst, expected);
        // Outside the arena, or switched off: the kernel alone.
        dst.fill(0xAA);
        let mut calls = 0;
        assert!(read_system_copy(system, &mut dst, false, |from, into| {
            calls += 1;
            assert!(from == system && into.iter().all(|&b| b == 0xAA));
            into.fill(1);
            true
        }));
        assert_eq!((calls, dst[0], dst[LEN - 1]), (1, 1, 1));
        // The pager takes the second page back: the first page's bytes are
        // copied, the second faults, and the kernel is asked for the whole.
        // SAFETY: the second page of the allocation above.
        assert_ne!(unsafe { VirtualFree(base.cast::<u8>().add(PAGE).cast(), PAGE, MEM_DECOMMIT) }, 0);
        for readable in [true, false] {
            let mut calls = 0;
            let read = read_system_copy(system, &mut dst, true, |from, into| {
                calls += 1;
                assert!(from == system && into.len() == LEN);
                into.fill(2);
                readable
            });
            assert_eq!((read, calls), (readable, 1));
            assert!(dst.iter().all(|&b| b == 2));
        }
        // With the kernel's own reader the answer is that it is not all there.
        assert!(!read_system_copy(system, &mut dst, true, crate::host::read_title));
        // SAFETY: the allocation above, whole.
        unsafe { VirtualFree(base, 0, MEM_RELEASE) };
    }

    #[test]
    fn fill_piece_upload_zeroes_unreadable_tail_and_preserves_partial_reads() {
        let mut dst = [0xAAu8; 256];
        let readable = [0x5Cu8; 16];

        let ok = fill_piece_upload(
            &mut dst,
            |_| false,
            |buf| buf[..readable.len()].copy_from_slice(&readable),
        );
        assert!(!ok);
        assert_eq!(&dst[..16], &readable);
        assert!(dst[16..].iter().all(|&b| b == 0));

        let full_src = [0x33u8; 256];
        let ok_full = fill_piece_upload(
            &mut dst,
            |buf| {
                buf.copy_from_slice(&full_src);
                true
            },
            |_| panic!("partial fallback must not run when read_all succeeds"),
        );
        assert!(ok_full);
        assert_eq!(dst, full_src);
    }
}

/// A released piece's space against the lists recorded before the release and
/// not submitted yet. Each test has a process of its own: the order of lists,
/// the submissions' counts and the setting are the process's. No test waits
/// for a time.
#[cfg(test)]
mod held_tests {
    use std::sync::Weak;

    use super::test_support::{ADDRESS, PieceRange, counted_resource};
    use super::*;
    use crate::descriptor::stage::Live;
    use crate::host::{test_finish_submission, test_mark_submission_started};

    const LEN: u64 = 16 * UNIT;

    /// One large buffer with all its units free, in the first slot.
    fn table() -> PieceRange {
        let range = PieceRange::new();
        RANGE[1].store(LARGE, Relaxed);
        let mut s = State { taken: vec![false; 4], ..State::default() };
        s.taken[0] = true;
        let free = Some(BTreeMap::from([(0, UNITS)]));
        s.buffers.insert(0, Buffer { resource: counted_resource().0, slots: 1, bytes: LARGE, free, sparse: None, empty_since: None });
        assert!(state().replace(s).is_none());
        range
    }

    /// A piece of [`LEN`] bytes as [`make`] places one, what has settled given
    /// back first: its address, and its span, there while it is held.
    fn place() -> (u64, Weak<crate::sparse::Sparse>) {
        let (span, held) = crate::sparse::Span::unregistered();
        let mut g = state();
        let s = g.as_mut().unwrap();
        let settled = s.settle();
        let (slot, offset, none) = s.room(LEN).expect("room in the large buffer");
        assert!(none.is_none());
        let address = put(s, slot, offset, LEN, Some(span));
        drop(g);
        drop(settled);
        (address, held)
    }

    fn put(s: &mut State, slot: u32, offset: u64, len: u64, span: Option<crate::sparse::Span>) -> u64 {
        s.next_id += 1;
        let address = slot_address(slot) + offset;
        let piece = Piece {
            id: s.next_id,
            slot,
            offset,
            len,
            system: 0x1000,
            used: len as usize,
            object: 0,
            bind: 0,
            kind: Kind::Other,
            written: false,
            span,
            #[cfg(feature = "diagnostics")]
            bound: false,
        };
        assert!(s.pieces.insert(address, piece).is_none());
        address
    }

    fn alone(name: &str, hold: &str, body: impl FnOnce()) {
        crate::host::alone_in_process::alone(module_path!(), name, &[("LARP_HOLD_FREED", hold)], body);
    }

    #[test]
    fn a_pieces_units_stay_until_the_lists_recorded_before_its_release_have_ended() {
        alone("a_pieces_units_stay_until_the_lists_recorded_before_its_release_have_ended", "1", || {
            let _range = table();
            let (first, span) = place();
            let mut list = Live::default();
            list.begin();
            // Nothing is submitted.
            unmade(first);
            let (second, _) = place();
            assert_ne!(second, first, "units a recorded list may read were given out again");
            assert!(span.upgrade().is_some(), "their memory may be unmapped under the list");
            // Nor do submissions of other lists, started and finished
            // meanwhile, free them.
            test_mark_submission_started(1);
            test_finish_submission(1);
            // And none of them has to look at the table for the entry.
            assert!(!LISTS_ENDED.load(Relaxed) && NEXT_REST.load(Relaxed) == u64::MAX);
            assert!(take(2).is_empty());
            assert_eq!(state().as_ref().unwrap().held.len(), 1);
            assert_ne!(place().0, first);
            assert!(span.upgrade().is_some());

            let bytes = || state().as_ref().unwrap().held_bytes();
            assert_eq!(bytes(), [2 * LEN, LEN, 0]);
            // The list ends with a submission running: that one is waited for.
            test_mark_submission_started(2);
            list.end();
            assert!(take(2).is_empty());
            assert_ne!(place().0, first, "the submission started before the list's end still runs");
            assert!(span.upgrade().is_some());
            assert_eq!(bytes(), [3 * LEN, 0, LEN]);
            // The entry waits as any other now, and the check without the lock
            // stands on its number.
            assert!(!LISTS_ENDED.load(Relaxed) && NEXT_REST.load(Relaxed) == 2);
            test_finish_submission(2);
            assert_eq!(place().0, first, "the units come back once the list has ended and the submission has run");
            assert!(span.upgrade().is_none());
            assert!(state().as_ref().unwrap().held.is_empty());
        });
    }

    /// A large buffer committed whole goes once it was empty for a while; a
    /// piece in it, or one released and still waited for, keeps it.
    #[test]
    fn a_whole_buffer_with_no_piece_in_it_goes_after_a_while() {
        alone("a_whole_buffer_with_no_piece_in_it_goes_after_a_while", "0", || {
            let _range = table();
            let look = |now| {
                let mut g = state();
                let s = g.as_mut().unwrap();
                let settled = s.settle();
                let gone = s.take_empty(now);
                drop(g);
                drop(settled);
                gone.len()
            };
            let (first, _) = place();
            assert_eq!((look(0), look(EMPTY_MS)), (0, 0), "a piece lies in it");
            // Released with a submission running that may read it.
            test_mark_submission_started(1);
            unmade(first);
            assert_eq!((look(EMPTY_MS), look(3 * EMPTY_MS)), (0, 0), "its space is not free yet");
            test_finish_submission(1);
            let empty = 4 * EMPTY_MS;
            assert_eq!((look(empty), look(empty + EMPTY_MS - 1)), (0, 0), "not for long enough");
            // Used again between two looks: counted anew.
            unmade(place().0);
            assert_eq!(look(empty + EMPTY_MS), 0);
            assert_eq!(look(empty + 2 * EMPTY_MS), 1);
            let g = state();
            let s = g.as_ref().unwrap();
            assert!(s.buffers.is_empty() && !s.taken[0], "its slot is free for the next one");
        });
    }

    #[test]
    fn a_list_reset_or_dropped_without_a_submission_lets_the_units_go() {
        alone("a_list_reset_or_dropped_without_a_submission_lets_the_units_go", "1", || {
            let _range = table();
            let copy = Arc::new(Shadow::pieces_at(counted_resource().0, 1 << 40, ADDRESS, LARGE));
            for dropped in [false, true] {
                // The buffer named by a command that binds no tables (a copy).
                let (list, _log) = crate::host::pix_test_support::mock_host_list();
                let (first, span) = place();
                list.hold_copy(&copy);
                unmade(first);
                let (second, _) = place();
                assert_ne!(second, first);
                assert!(span.upgrade().is_some());
                if dropped {
                    drop(list);
                } else {
                    list.release();
                }
                // The next submission gives them back, with no other release.
                assert!(LISTS_ENDED.load(Relaxed));
                assert!(take(1).is_empty());
                let (third, _) = place();
                assert_eq!(third, first, "dropped: {dropped}");
                unmade(second);
                unmade(third);
                assert!(take(1).is_empty());
                assert!(state().as_ref().unwrap().held.is_empty());
            }
        });
    }

    /// Lists end in another order than they began in, with a release between:
    /// an entry waits for the lists of its release only, and the one behind a
    /// waiting entry comes back with no further release.
    #[test]
    fn a_release_waits_for_the_lists_of_its_own_time() {
        alone("a_release_waits_for_the_lists_of_its_own_time", "1", || {
            let _range = table();
            let ((first, _), (second, _)) = (place(), place());
            let (mut early, mut late) = (Live::default(), Live::default());
            early.begin();
            unmade(first);
            late.begin();
            unmade(second);
            assert!(take(1).is_empty());
            assert_eq!(state().as_ref().unwrap().held.len(), 2);
            early.end();
            assert!(take(1).is_empty());
            assert_eq!(state().as_ref().unwrap().held.len(), 1, "a list begun after the release holds nothing of it");
            assert_eq!(place().0, first);
            late.end();
            assert!(take(1).is_empty());
            assert_eq!(place().0, second);
        });
    }

    #[test]
    fn a_later_list_ending_first_keeps_both_releases_held() {
        alone("a_later_list_ending_first_keeps_both_releases_held", "1", || {
            let _range = table();
            let ((first, _), (second, _)) = (place(), place());
            let (mut early, mut late) = (Live::default(), Live::default());
            early.begin();
            unmade(first);
            late.begin();
            unmade(second);
            assert!(take(1).is_empty());
            assert_eq!(state().as_ref().unwrap().held.len(), 2);
            late.end();
            assert!(take(1).is_empty());
            assert_eq!(
                state().as_ref().unwrap().held.len(),
                2,
                "ending the later list must not release either range while the earlier list is live",
            );
            let (third, _) = place();
            assert_ne!(third, first, "the earlier release is still held");
            assert_ne!(third, second, "the later release is still held");
            unmade(third);
            early.end();
            assert!(take(1).is_empty());
            assert_eq!(place().0, first);
            assert_eq!(place().0, second);
        });
    }

    #[test]
    fn a_pieces_own_buffer_stays_until_the_lists_recorded_before_its_release_have_ended() {
        alone("a_pieces_own_buffer_stays_until_the_lists_recorded_before_its_release_have_ended", "1", || {
            let _range = table();
            let address = {
                let mut g = state();
                let s = g.as_mut().unwrap();
                s.taken[1] = true;
                let resource = counted_resource().0;
                s.buffers.insert(1, Buffer { resource, slots: 1, bytes: own_size(OWN + UNIT), free: None, sparse: None, empty_since: None });
                put(s, 1, 0, OWN + UNIT, None)
            };
            let mut list = Live::default();
            list.begin();
            unmade(address);
            assert!(take(1).is_empty());
            assert!(state().as_ref().unwrap().buffers.contains_key(&1));
            assert_eq!(state().as_ref().unwrap().free_slots(1), Some(2), "its slots are taken");
            list.end();
            assert!(take(1).is_empty());
            assert!(!state().as_ref().unwrap().buffers.contains_key(&1));
            assert_eq!(state().as_ref().unwrap().free_slots(1), Some(1));
        });
    }

    /// The addresses an own buffer takes go by whole slots, its memory does not: the report
    /// counts the memory.
    #[test]
    fn a_released_own_buffer_is_counted_by_its_size_and_not_by_its_slots() {
        alone("a_released_own_buffer_is_counted_by_its_size_and_not_by_its_slots", "1", || {
            let _range = table();
            let len = 129 << 20;
            let size = own_size(len);
            assert!((len + TAIL..LARGE).contains(&size));
            let address = {
                let mut g = state();
                let s = g.as_mut().unwrap();
                s.taken[1] = true;
                let resource = counted_resource().0;
                s.buffers.insert(1, Buffer { resource, slots: 1, bytes: size, free: None, sparse: None, empty_since: None });
                put(s, 1, 0, len, None)
            };
            let bytes = || state().as_ref().unwrap().held_bytes();
            assert_eq!(bytes(), [len, 0, 0]);
            let mut list = Live::default();
            list.begin();
            unmade(address);
            assert_eq!(bytes(), [0, size, 0], "waits for the list");
            assert!(state().as_ref().unwrap().held_line().contains(" 130 MB wait for lists"));
            test_mark_submission_started(1);
            list.end();
            assert!(take(1).is_empty());
            assert_eq!(bytes(), [0, 0, size], "waits for the submission");
            test_finish_submission(1);
            assert!(take(1).is_empty());
            assert_eq!(bytes(), [0; 3]);
        });
    }

    #[test]
    fn units_wait_for_submissions_only_where_freed_memory_is_not_held() {
        alone("units_wait_for_submissions_only_where_freed_memory_is_not_held", "0", || {
            let _range = table();
            let (first, _) = place();
            let mut list = Live::default();
            list.begin();
            test_mark_submission_started(1);
            unmade(first);
            let (second, _) = place();
            assert_ne!(second, first);
            test_finish_submission(1);
            assert_eq!(place().0, first);
            assert!(state().as_ref().unwrap().held.is_empty());
            list.end();
        });
    }
}
