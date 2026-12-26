//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`larp_shader::emit::SLOT_MEMORY`: the
//! title's programs that walk the console's ray-tracing structures, the
//! only ones whose translations do; the structures lie in plain title
//! memory, in no buffer object, and nothing builds them).
//!
//! The copies are the ones every other access uses ([`crate::shadow`]: a
//! title buffer's copy, or the 4 MiB window of memory outside buffers), so
//! a root view and a raw address reach the same host bytes. This module
//! keeps what a shader needs to find them:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one buffer for all lists, entries only ever go from empty to
//!   filled;
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy); a new copy's view is written into every heap that has a run
//!   before the directory shows its number, for all lists read the one
//!   directory, also those recorded with another heap;
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the copies exist from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs; the
//!   addresses a dispatch is given as root views are made ready before it.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. So before a dispatch the host makes ready everything it
//! can see the dispatch name: the whole copy around each root view, around
//! each pair of root constants that is a title address and around each
//! root constant that is one in 256-byte units, and the 4 MiB after each
//! (a structure may cross a window's end).
//!
//! shortcut: a copy that is numbered is kept until nothing named it for
//! [`IDLE_FRAMES`] frames, and there are at most [`COPIES`] of them (4 MiB
//! windows mostly: 4 GiB at most). Every list of such a shader brings up
//! to date the numbered copies something named in the last [`IDLE_FRAMES`]
//! frames and, if it can store by address, declares them written (the
//! bytes are compared on the CPU afterwards, as for any unordered access
//! view): a dirty-page mask written by the shader would bound both.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use larp_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use windows::Win32::Graphics::Direct3D12::*;

use crate::askwhy::{Ask, Who};
use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer). A
/// listed frame of the opening cutscene names about 50 windows.
const COPIES: u32 = 1023;
type CopyNumber = u16;
const _: () = assert!(COPIES <= CopyNumber::MAX as u32);
/// A window of memory outside buffers (`shadow.rs`).
const CELL: u64 = 4 << 20;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// A buffer of pieces (`crate::pieces`) is numbered in sections of this
/// size (a large one is one section): a raw view reaches 2^27 dwords at
/// most, and a directory offset is 32 bits.
const SECTION: u64 = crate::pieces::LARGE;

/// Hand-outs already visited by this recording, independently for reads and stores.
/// The first read must also retain the directory when there are no copies.
#[derive(Default)]
pub(crate) struct DirectoryUse {
    read: Option<u64>,
    written: u64,
}

/// Work still needed on this list. Each lower bound is exclusive.
pub(crate) struct DirectoryPass {
    first: bool,
    read_after: Option<u64>,
    write_after: Option<u64>,
}

#[cfg(test)]
impl DirectoryPass {
    pub(crate) fn reads(&self, id: u64) -> bool {
        self.read_after.is_some_and(|last| id > last)
    }
}

impl DirectoryUse {
    /// Whether this recording has yet to bind the directory.
    pub(crate) fn unused(&self) -> bool {
        self.read.is_none()
    }

    /// The memory guard serializes numbering and visits. A pass visits every
    /// live copy, including idle ones, so only later hand-outs can be new.
    /// Returning a number never revives its old id.
    pub(crate) fn advance(&mut self, handed: u64, writes: bool) -> DirectoryPass {
        let first = self.unused();
        let read_after = (self.read != Some(handed)).then_some(self.read.unwrap_or(0));
        self.read = Some(handed);
        let write_after = (writes && self.written < handed).then_some(self.written);
        if writes {
            self.written = handed;
        }
        DirectoryPass { first, read_after, write_after }
    }
}

#[cfg(test)]
#[test]
fn directory_pass_matches_per_copy_keys_on_reuse_and_late_stores() {
    use std::collections::HashSet;
    let mut lists = [DirectoryUse::default(), DirectoryUse::default()];
    let mut seen: [HashSet<(bool, u64)>; 2] = Default::default();
    let mut copies = [None; 17];
    let mut handed = 0;
    for step in 0..2048 {
        let slot = step * 7 % copies.len();
        if step % 3 == 1 {
            handed += 1;
            copies[slot] = Some(handed);
        } else if step % 11 == 2 {
            handed += 1;
            copies[slot] = None;
        }
        let i = step % 2;
        if step % 97 == 0 {
            lists[i] = DirectoryUse::default();
            seen[i].clear();
        }
        let writes = step % 5 == 0;
        let first = seen[i].insert((false, 0));
        let pass = lists[i].advance(handed, writes);
        assert_eq!(pass.first, first);
        for (store, after) in [(false, pass.read_after), (true, pass.write_after)] {
            for &id in copies.iter().flatten() {
                let expected = (!store || writes) && seen[i].insert((store, id));
                assert_eq!(after.is_some_and(|last| id > last), expected, "step {step}, copy {id}");
            }
        }
    }
}

/// cargo test --release -p larp-gpu --lib directory_pass_throughput -- --ignored --nocapture
#[cfg(test)]
#[test]
#[ignore]
fn directory_pass_throughput() {
    use std::hint::black_box;
    for count in [1usize, 64, COPIES as usize] {
        let mut keys = Mutex::new(crate::host::FastSet::<usize>::default());
        let mut epochs = Mutex::new(DirectoryUse::default());
        let ids: Vec<_> = (1..=count as u64).collect();
        for compact in [false, true, true, false] {
            let start = std::time::Instant::now();
            let mut visits = 0;
            for _ in 0..1000 {
                keys.get_mut().unwrap().clear();
                *epochs.get_mut().unwrap() = DirectoryUse::default();
                for writes in [false, true, true] {
                    let handed = black_box(count as u64);
                    if compact {
                        let pass = epochs.lock().unwrap().advance(handed, writes);
                        visits += usize::from(pass.first);
                        for last in [pass.read_after, pass.write_after].into_iter().flatten() {
                            for &id in black_box(&ids) {
                                if id > last {
                                    black_box(id);
                                    visits += 1;
                                }
                            }
                        }
                    } else {
                        let insert = |key| keys.lock().unwrap().insert(key);
                        visits += usize::from(insert(usize::MAX - 0x6d));
                        let key = |kind: usize, id: u64| 3 << 62 | kind << 59 | id as usize;
                        for (epoch, kind, wanted) in [(0, 2, true), (1, 3, writes)] {
                            if wanted && insert(key(epoch, handed)) {
                                for &id in black_box(&ids) {
                                    if insert(key(kind, id)) {
                                        black_box(id);
                                        visits += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            println!("{count} copies compact={compact} {:?}, set capacity {}", start.elapsed(), keys.get_mut().unwrap().capacity());
            assert_eq!(visits, 1000 * (2 * count + 1));
        }
    }
}

struct Memory {
    /// Buffer, its mapping, its GPU address.
    directory: (ID3D12Resource, *mut u32, u64),
    /// CPU mirror of directory copy numbers only. Zero means no copy;
    /// page offsets live only in the GPU-facing directory.
    copy_numbers: Vec<CopyNumber>,
    faults: (ID3D12Resource, *mut u32, u64),
    /// Reused scratch space for fault pages read at each frame boundary.
    fault_pages: Vec<u32>,
    /// Copy `n` is `copies[n - 1]`; None: a number given back
    /// ([`Memory::give_back`]), free for the next copy.
    copies: Vec<Option<Numbered>>,
    /// Numbered copies by their `Arc` (its address while numbered) and
    /// section ([`Numbered::section`]; `u64::MAX` for a whole copy).
    by_shadow: HashMap<(usize, u64), CopyNumber>,
    /// Zero-based copy indices given back, free.
    free: Vec<CopyNumber>,
    /// Numbers handed out so far: each hand-out's id (`Numbered::id`).
    handed: u64,
    /// Each heap tracks its own pending directory writes until its next dispatch.
    heaps: HashMap<usize, HeapRun>,
    /// The frame the faults were last read in.
    frame: u64,
    /// The frame now, for `Numbered::used`.
    now: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
}

/// A numbered copy.
struct Numbered {
    shadow: Arc<Shadow>,
    /// Which hand-out of its number this is (unique over the run).
    id: u64,
    /// The last frame something named one of its pages (a root view, a
    /// constant, a fault).
    used: std::cell::Cell<u64>,
    /// The directory pages that show it.
    pages: CopyPages,
    /// Of a buffer of pieces: the section numbered, as its offset in the
    /// copy and its bytes; the directory's offsets and the
    /// raw view are the section's.
    section: Option<(u64, u64)>,
}

impl Numbered {
    /// The title memory the number stands for: the copy's, or its section's.
    fn span(&self) -> (u64, u64) {
        let (start, len) = self.shadow.span();
        self.section.map_or((start, len), |(at, n)| (start + at, n))
    }

    fn key(&self) -> (usize, u64) {
        (Arc::as_ptr(&self.shadow) as usize, self.section.map_or(u64::MAX, |s| s.0))
    }
}

struct HeapRun {
    /// The heap the run is in; it stands while the run is in
    /// [`Memory::heaps`] ([`forget_heap`]).
    heap: *const HostHeap,
    base: u32,
    slots: DirectorySlots,
    handed: u64,
}

impl HeapRun {
    /// Writes the view of copy `n` (an index), `len` bytes of `buffer` from
    /// `at`, into the run now.
    fn show(&mut self, n: usize, buffer: &ID3D12Resource, at: u64, len: u64) {
        // SAFETY: `Heap::drop` takes the run out, under the table's lock the
        // caller holds, before the heap goes.
        let heap = unsafe { &*self.heap };
        heap.raw_uav_at(self.base + 1 + n as u32, buffer, at, len);
        self.slots.shown(n);
    }
}

const SLOT_BITS: usize = u64::BITS as usize;
const SLOT_WORDS: usize = (COPIES as usize).div_ceil(SLOT_BITS);

#[derive(Default)]
struct DirectorySlots {
    pending: [u64; SLOT_WORDS],
    bound: [u64; SLOT_WORDS],
}

impl DirectorySlots {
    fn new<T>(copies: &[Option<T>]) -> Self {
        let mut slots = Self::default();
        for (n, copy) in copies.iter().enumerate() {
            if copy.is_some() {
                slots.changed(n);
            }
        }
        slots
    }

    fn changed(&mut self, n: usize) {
        self.pending[n / SLOT_BITS] |= 1 << (n % SLOT_BITS);
    }

    /// The heap's slot `n` shows its latest occupant.
    fn shown(&mut self, n: usize) {
        let mask = 1 << (n % SLOT_BITS);
        self.pending[n / SLOT_BITS] &= !mask;
        self.bound[n / SLOT_BITS] |= mask;
    }

    // A heap can miss several hand-outs. Publish only the final occupant,
    // in slot order, and never clear a slot that this heap never bound.
    fn sync<T>(&mut self, copies: &[Option<T>], mut write: impl FnMut(usize, Option<&T>)) {
        for (word, bits) in self.pending.iter_mut().enumerate() {
            while *bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let mask = 1u64 << bit;
                let n = word * SLOT_BITS + bit;
                let copy = copies[n].as_ref();
                if copy.is_some() || self.bound[word] & mask != 0 {
                    write(n, copy);
                    if copy.is_some() {
                        self.bound[word] |= mask;
                    } else {
                        self.bound[word] &= !mask;
                    }
                }
                *bits &= *bits - 1;
            }
        }
    }
}

/// A number is given back only if nothing named its copy for this many
/// frames: lists recorded since have run by then, and none of those after
/// reaches the copy through the directory (they find the page empty, note
/// a fault, and it gets a number again).
const IDLE_FRAMES: u64 = 8;

/// Per frame: numbers given back, pages left without a copy for want of a
/// number (diagnostics).
static GIVEN_BACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NO_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Copies let go because only this table still held them
/// ([`Memory::orphans`]), since the start, and their bytes.
static ORPHANS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a numbered copy is let go: only this table holds it (`holders`,
/// the strong count of its `Arc`, is 1) and nothing named it for
/// [`IDLE_FRAMES`] frames. Every table that hands a copy out holds it (a
/// title buffer's entry, the windows', the pieces', the fed heap), and so
/// does every list that reads or writes it until its reset: held by none,
/// its title buffer was released or replaced, no ask finds it again and
/// nothing brings it up to date. Its pages are emptied as for any number
/// given back, so a shader that still reaches one notes a fault and the
/// page gets the copy that answers for the memory now.
fn orphaned(holders: usize, used: u64, now: u64) -> bool {
    holders == 1 && used + IDLE_FRAMES <= now
}

/// Whether [`Memory::orphans`] runs: `LARP_MEMORY_ORPHANS=1`, off unless
/// set. A shader that reaches such a copy's pages after it is let go reads
/// zeros for a frame where it read the copy's last contents, which no run
/// in the world has been checked for yet (#468).
fn orphans_let_go() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MEMORY_ORPHANS").is_some_and(|v| v.to_str().is_some_and(|s| s.trim() == "1")))
}

/// What [`Memory::orphans`] gave, let go when dropped: declared before the
/// table's guard, so with its lock let go, and once no submission running
/// now may still read them (`crate::host::retire`).
struct LetGo(Vec<Arc<Shadow>>);

impl Drop for LetGo {
    fn drop(&mut self) {
        for shadow in self.0.drain(..) {
            crate::host::retire(shadow);
        }
    }
}

/// For the memory line (`crate::shadow::memory_line`): the copies numbered
/// now and their bytes, of them those nothing named in the last
/// [`IDLE_FRAMES`] frames and their bytes, and [`ORPHANS`].
pub(crate) fn held() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = [0u64; 6];
    if let Some(m) = memory().as_ref() {
        let now = crate::frame::current();
        for c in m.copies.iter().flatten() {
            let (_, len) = c.span();
            out[0] += 1;
            out[1] += len;
            if c.used.get() + IDLE_FRAMES <= now {
                out[2] += 1;
                out[3] += len;
            }
        }
    }
    out[4] = ORPHANS[0].load(Relaxed);
    out[5] = ORPHANS[1].load(Relaxed);
    out
}

/// Per frame, what the lists of shaders that read title memory by address
/// asked of the refreshes ([`ready`]): lists that looked over the numbered
/// copies, then copies and bytes brought up to date, and left out as idle.
static WHOLE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
const W_LISTS: usize = 0;
const W_REFRESHED: usize = 1;
const W_IDLE: usize = 3;

// SAFETY: the mappings are of buffers the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

/// A directory offset that fits the entry's 32 bits, or `None` where the
/// page lies past them in its copy: sections of [`SECTION`] and 4 MiB
/// windows keep real offsets inside, so this guards a larger copy rather
/// than changing reachable behaviour — such a page stays unmapped (the
/// fault path) instead of wrapping to a wrong offset in its copy.
fn directory_offset(offset: u64) -> Option<u32> {
    u32::try_from(offset).ok()
}

/// The direct-address path's directory offset for `offset`, or the fault
/// it returns where the page lies past the directory's 32 bits (the page
/// is left unmapped, so a shader naming it takes the fault path).
fn direct_fill_offset(offset: u64) -> Result<u32, &'static str> {
    directory_offset(offset).ok_or("past the directory's 32-bit offsets")
}

/// Pages are published in ascending order for whole copies. Keep the
/// initial consecutive run inline and record pages after gaps and direct
/// mappings in insertion order, so retirement visits exactly what we filled.
#[derive(Default)]
struct CopyPages {
    run: std::ops::Range<u32>,
    extra: Vec<u32>,
}

impl CopyPages {
    fn push(&mut self, page: u32) {
        // The last directory page is reserved, so the end fits in u32.
        if self.run.is_empty() {
            self.run = page..page + 1;
        } else if page == self.run.end && self.extra.is_empty() {
            self.run.end += 1;
        } else {
            self.extra.push(page);
        }
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.run.clone().chain(self.extra.iter().copied())
    }
}

/// Visit only full pages with representable offsets. The callback publishes
/// unoccupied pages and returns whether this copy now owns that page.
/// Each page is visited once, so earlier writes cannot affect later checks.
fn whole_copy_fills(first: u64, len: u64, mut fill: impl FnMut(u64, u32) -> bool) -> CopyPages {
    let mut pages = CopyPages::default();
    let Some(end) = first.checked_add(len) else { return pages };
    let limit = (end / PAGE).min(u64::from(MEMORY_PAGES) - 1);
    for page in first.div_ceil(PAGE)..limit {
        let Some(off) = directory_offset(page * PAGE - first) else { break };
        if fill(page, off) {
            pages.push(page as u32);
        }
    }
    pages
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let make = |dwords: u64, what: &str| {
            let (buffer, data) = host.shared_buffer(crate::hostmem::Pool::Bind, dwords * 4)?;
            crate::host::name(&buffer, || format!("title memory by address: {what}"));
            // SAFETY: a fresh mapping of at least that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, data.cast::<u32>(), gpu))
        };
        tracing::debug!("title memory by address: a shader reads or writes through raw addresses");
        let dwords = u64::from(MEMORY_PAGES) * 2;
        // The directory is in the card's memory where the host can map it
        // there: every access of a shader that walks a structure reads it
        // first, and the next node's address waits for the read. In the
        // PC's memory each was a trip over the bus.
        let directory = match host.card_mapped_buffer(crate::hostmem::Pool::Bind, dwords * 4) {
            Some((buffer, data)) => {
                crate::host::name(&buffer, || "title memory by address: directory, in the card's memory".into());
                // SAFETY: a fresh mapping of that many bytes.
                unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
                // SAFETY: a live buffer.
                let gpu = unsafe { buffer.GetGPUVirtualAddress() };
                tracing::debug!("title memory by address: the directory is in the card's memory");
                (buffer, data.cast::<u32>(), gpu)
            }
            None => {
                tracing::debug!(
                    "title memory by address: the host maps no buffer in the card's memory; the directory is in the PC's"
                );
                make(dwords, "directory")?
            }
        };
        #[cfg(feature = "diagnostics")]
        DIRECTORY_ON_CARD.store(
            if crate::host::heap_kind(&directory.0).contains("PC memory") { 1 } else { 2 },
            std::sync::atomic::Ordering::Relaxed,
        );
        // The faults: in the PC's memory. Shaders store to them only for a
        // page that has no copy, and the host reads them once a frame (16
        // KiB; from the card's write-combined memory that is a read over the
        // bus).
        let fault_dwords = u64::from(MEMORY_FAULTS);
        let faults = make(fault_dwords, "faults")?;
        Some(Memory {
            directory,
            copy_numbers: vec![0; MEMORY_PAGES as usize],
            faults,
            fault_pages: Vec::new(),
            copies: Vec::new(),
            by_shadow: HashMap::new(),
            free: Vec::new(),
            handed: 0,
            heaps: HashMap::new(),
            frame: u64::MAX,
            now: crate::frame::current(),
            refused: Default::default(),
        })
    }

    /// Gives the page of `address` its copy, if it has none and the memory
    /// is the title's; why not, if it has none after. A page that has one is
    /// noted used this frame.
    fn map(&mut self, address: u64) -> Result<(), &'static str> {
        let page = address / PAGE;
        // The last entry stays empty: addresses past the directory read it.
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return Err("past the directory");
        }
        let n = self.copy_number(page);
        if n != 0 {
            if let Some(Some(c)) = self.copies.get(usize::from(n) - 1) {
                c_used(c, self.now);
            }
            return Ok(());
        }
        let start = page * PAGE;
        // A shader's pointer, or a constant taken for an address, may be
        // anything: only memory the title has.
        if self.refused.contains(&page) {
            return Err("not the title's memory");
        }
        // A piece's address is no memory of the process's (`crate::pieces`).
        if !crate::pieces::holds(start, PAGE) && !crate::texture::committed(start as *const u8, PAGE as usize) {
            self.refused.insert(page);
            return Err("not the title's memory");
        }
        // The copy a root view at that address would get; a buffer that
        // ends inside the page is passed over for what holds all of it.
        let whole = |s: &Arc<Shadow>| s.offset_in(start).is_some_and(|_| s.left(start) >= PAGE);
        let Some(shadow) = crate::shadow::find(start, 1)
            .filter(whole)
            .or_else(|| crate::shadow::find(start, PAGE).filter(whole))
        else {
            return Err("no copy holds the page");
        };
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return Err("its copy cannot be written by shaders");
        }
        // A buffer of pieces: the section around the page.
        let section = shadow.pieces_buffer().then(|| {
            let (first, len) = shadow.span();
            let at = (start - first) / SECTION * SECTION;
            (at, SECTION.min(len - at))
        });
        let key = (Arc::as_ptr(&shadow) as usize, section.map_or(u64::MAX, |s| s.0));
        let n = match self.by_shadow.get(&key) {
            Some(&n) => usize::from(n),
            None => {
                let Some(n) = self.number() else {
                    NO_NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            COPIES,
                            "title memory by address: no number left for another copy (none given back: every \
                             numbered copy was named in the last frames); its pages read zeros"
                        )
                    });
                    return Err("no number left for another copy");
                };
                self.handed += 1;
                self.by_shadow.insert(
                    key,
                    CopyNumber::try_from(n).expect("copy index is bounded by COPIES"),
                );
                // Every page the copy holds whole, not only the one asked
                // for: a structure is more than 64 KiB.
                // shortcut: a page of a title buffer inside this one that
                // has a copy of its own is given this copy too.
                let (at, len) = section.unwrap_or((0, shadow.span().1));
                let first = shadow.span().0 + at;
                // Its view first, in every heap: a list recorded with
                // another heap than this one's reads the same directory, and
                // the slot there is whatever used it last.
                for run in self.heaps.values_mut() {
                    run.show(n, &shadow.buffer, at, len);
                }
                let number = CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES");
                let pages = whole_copy_fills(first, len, |page, off| {
                    if self.copy_number(page) != 0 {
                        return false;
                    }
                    self.fill(page, number, off);
                    true
                });
                self.copies[n] = Some(Numbered {
                    shadow: shadow.clone(),
                    id: self.handed,
                    used: std::cell::Cell::new(self.now),
                    pages,
                    section,
                });
                n
            }
        };
        let offset = shadow.offset_in(start).unwrap_or(0) - section.map_or(0, |s| s.0);
        if self.copy_number(page) == 0 {
            let off = match direct_fill_offset(offset) {
                Ok(off) => off,
                Err(fault) => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            offset,
                            "title memory by address: a page past the directory's 32-bit offsets is left unmapped"
                        )
                    });
                    return Err(fault);
                }
            };
            self.fill(
                page,
                CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                off,
            );
            if let Some(Some(c)) = self.copies.get_mut(n) {
                c.pages.push(page as u32);
            }
        }
        if let Some(Some(c)) = self.copies.get(n) {
            c_used(c, self.now);
        }
        Ok(())
    }

    /// Copy number for a directory page (0: no copy).
    fn copy_number(&self, page: u64) -> CopyNumber {
        self.copy_numbers[page as usize]
    }

    /// Fills directory entry `page`: the offset first, then the number, so
    /// that a shader that sees the number sees the offset too (the fence
    /// keeps the order for a directory in the card's memory, whose mapping
    /// combines writes).
    fn fill(&mut self, page: u64, n: CopyNumber, offset: u32) {
        let page = page as usize;
        let at = page * 2;
        self.copy_numbers[page] = n;
        // SAFETY: inside the directory's mapping.
        unsafe {
            let entry = self.directory.1.add(at);
            entry.add(1).write_volatile(offset);
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            entry.write_volatile(u32::from(n));
        }
    }

    /// Empties directory entry `page`: the number first, so that a shader
    /// that sees no number reads no offset.
    fn empty(&mut self, page: u64) {
        let page = page as usize;
        let at = page * 2;
        self.copy_numbers[page] = 0;
        // SAFETY: inside the directory's mapping.
        unsafe {
            let entry = self.directory.1.add(at);
            entry.write_volatile(0);
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            entry.add(1).write_volatile(0);
        }
    }

    /// A free number (index into `copies`, whose entry is then None): a
    /// new one while there are, else one given back, else the one whose
    /// copy was named longest ago, if that was [`IDLE_FRAMES`] or more ago.
    fn number(&mut self) -> Option<usize> {
        if let Some(n) = self.free.pop() {
            return Some(usize::from(n));
        }
        if self.copies.len() < COPIES as usize {
            self.copies.push(None);
            return Some(self.copies.len() - 1);
        }
        let n = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| c.used.get() + IDLE_FRAMES <= self.now)
            .min_by_key(|(_, c)| c.used.get())
            .map(|(n, _)| n)?;
        self.give_back(n);
        self.free.pop().map(usize::from)
    }

    /// Takes number `n` (an index) from its copy: the directory pages that
    /// show it are emptied (a shader that reaches one notes a fault), the
    /// view heaps' slots show the next copy given the number when they are
    /// next brought up to date, and the copy is let go by its other holders
    /// in their time.
    fn give_back(&mut self, n: usize) {
        drop(self.take_back(n));
    }

    /// [`Memory::give_back`], with the copy that had the number.
    fn take_back(&mut self, n: usize) -> Option<Numbered> {
        let c = self.copies.get_mut(n).and_then(Option::take)?;
        for run in self.heaps.values_mut() {
            run.slots.changed(n);
        }
        let number = CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES");
        for page in c.pages.iter() {
            if self.copy_number(u64::from(page)) == number {
                self.empty(u64::from(page));
            }
        }
        self.by_shadow.remove(&c.key());
        self.free
            .push(CopyNumber::try_from(n).expect("copy index is bounded by COPIES"));
        GIVEN_BACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(c)
    }

    /// Takes the numbers from the copies only this table still holds
    /// ([`orphaned`]) and gives the copies to the caller, who lets them go
    /// with the table's lock let go. A number was given back only for
    /// another copy once all [`COPIES`] were out: until then the copy of a
    /// buffer the title released long ago stayed here, with its host
    /// buffers, and no other holder was left to free it.
    fn orphans(&mut self) -> Vec<Arc<Shadow>> {
        let now = self.now;
        let numbers: Vec<usize> = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| orphaned(Arc::strong_count(&c.shadow), c.used.get(), now))
            .map(|(n, _)| n)
            .collect();
        let gone: Vec<Arc<Shadow>> = numbers.into_iter().filter_map(|n| self.take_back(n)).map(|c| c.shadow).collect();
        if !gone.is_empty() {
            // No number was handed out, but the view heaps' slots of these
            // show the null view from their next look on (`ready`): a slot
            // keeps the buffer it views.
            self.handed += 1;
            ORPHANS[0].fetch_add(gone.len() as u64, std::sync::atomic::Ordering::Relaxed);
            ORPHANS[1].fetch_add(gone.iter().map(|s| s.span().1).sum::<u64>(), std::sync::atomic::Ordering::Relaxed);
        }
        gone
    }

    /// The pages shaders found empty since the last frame: each gets its
    /// copy now.
    fn take_faults(&mut self) {
        // SAFETY: `faults.1` maps `MEMORY_FAULTS` writable words; the GPU may
        // write them concurrently, so the helper uses volatile accesses.
        unsafe { collect_fault_pages(self.faults.1, &mut self.fault_pages) };
        if self.fault_pages.is_empty() {
            return;
        }
        let mut pages = std::mem::take(&mut self.fault_pages);
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50 {
            tracing::warn!(
                pages = pages.len(),
                first = format_args!("{:#x}", u64::from(pages[0]) * PAGE),
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); the copies are made now"
            );
        }
        for page in pages.drain(..) {
            let _ = self.map(u64::from(page) * PAGE);
        }
        self.fault_pages = pages;
    }

    /// What a dispatch names: the copy around `address` and the 4 MiB
    /// after it.
    fn name(&mut self, address: u64) {
        let _ = self.map(address);
        let _ = self.map((address & !(CELL - 1)) + CELL);
    }
}

/// Collects nonzero GPU fault notes into reusable scratch storage and clears the slots.
///
/// # Safety
///
/// `faults` must point to `MEMORY_FAULTS` writable, properly aligned `u32` slots.
unsafe fn collect_fault_pages(faults: *mut u32, pages: &mut Vec<u32>) {
    pages.clear();
    for i in 1..MEMORY_FAULTS as usize {
        // SAFETY: the caller guarantees the mapped range; volatile reads observe GPU writes.
        let at = unsafe { faults.add(i) };
        // SAFETY: as above.
        let page = unsafe { at.read_volatile() };
        if page != 0 {
            pages.push(page);
            // SAFETY: as above; clear the consumed fault note.
            unsafe { at.write_volatile(0) };
        }
    }
}

/// Notes copy `c` named in frame `now`.
fn c_used(c: &Numbered, now: u64) {
    c.used.set(c.used.get().max(now));
}

fn memory() -> std::sync::MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drops the per-heap run record before a title descriptor heap's `HostHeap`
/// is destroyed (`crate::descriptor::Heap::drop`): until then new copies'
/// views are written into the heap ([`HeapRun::show`]). Rare enough that the
/// lock is fine even when `MEMORY` was never made.
pub(crate) fn forget_heap(host: &HostHeap) {
    let gone = memory()
        .as_mut()
        .and_then(|m| m.heaps.remove(&(std::ptr::from_ref(host) as usize)));
    drop(gone);
}

/// Where the directory is (diagnostics): 0 not made yet, 1 the PC's
/// memory, 2 the card's.
#[cfg(feature = "diagnostics")]
static DIRECTORY_ON_CARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the directory of title memory by address is in the PC's memory
/// (diagnostics; `None` before it is made).
#[cfg(feature = "diagnostics")]
pub(crate) fn directory_in_pc() -> Option<bool> {
    match DIRECTORY_ON_CARD.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// What a program that reads title memory by address may reach, for the
/// timing run's report on the slowest programs (diagnostics): the heaps of
/// the directory and the fault notes, and the numbered copies by
/// placement (how many, MB), with those named this frame apart.
#[cfg(feature = "diagnostics")]
pub(crate) fn where_text() -> String {
    let guard = memory();
    let Some(m) = guard.as_ref() else {
        return "directory not made yet".into();
    };
    let mut by: Vec<(&'static str, u64, u64, u64, u64)> = Vec::new();
    for c in m.copies.iter().flatten() {
        let (_, len) = c.span();
        let now = c.used.get() == m.now;
        let place = c.shadow.placement();
        match by.iter_mut().find(|b| b.0 == place) {
            Some(b) => {
                b.1 += 1;
                b.2 += len;
                b.3 += u64::from(now);
                b.4 += if now { len } else { 0 };
            }
            None => by.push((place, 1, len, u64::from(now), if now { len } else { 0 })),
        }
    }
    let copies: Vec<String> = by
        .iter()
        .map(|(p, n, len, n_now, len_now)| {
            format!("{p} {n} ({:.1} MB; named this frame {n_now}, {:.1} MB)", *len as f64 / 1e6, *len_now as f64 / 1e6)
        })
        .collect();
    format!(
        "directory {}, fault notes {}, numbered copies by placement: {}",
        crate::host::heap_kind(&m.directory.0),
        crate::host::heap_kind(&m.faults.0),
        copies.join(", ")
    )
}

/// Copies numbered now, of them named in the last [`IDLE_FRAMES`] frames,
/// how many can be, and since the last call: numbers given back, pages
/// left without a copy for want of a number (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn numbered() -> (usize, usize, u32, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (now, recent) = memory().as_ref().map_or((0, 0), |m| {
        let now = crate::frame::current();
        let live = m.copies.iter().flatten();
        (live.clone().count(), live.filter(|c| c.used.get() + IDLE_FRAMES > now).count())
    });
    (now, recent, COPIES, GIVEN_BACK.swap(0, Relaxed), NO_NUMBER.swap(0, Relaxed))
}

/// The report's line of title memory by address (diagnostics): the numbered copies and what
/// the lists of shaders that read it asked of the refreshes ([`WHOLE`]) since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if memory().is_none() {
        return;
    }
    let (copies, recent, cap, given_back, no_number) = numbered();
    let w: [u64; 5] = std::array::from_fn(|i| WHOLE[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / frames / (1 << 20) as f64;
    tracing::debug!(
        "  title memory by address: numbered copies {copies} of {cap}, {recent} of them named in the last \
         {IDLE_FRAMES} frames; per frame {:.1} numbers given back, {:.1} pages left without a copy for want of a \
         number, {:.1} lists looked over the numbered copies and brought {:.0} copies up to date ({:.1} MB), left \
         out {:.0} named by none in the last {IDLE_FRAMES} frames ({:.1} MB)",
        per(given_back),
        per(no_number),
        per(w[W_LISTS]),
        per(w[W_REFRESHED]),
        mb(w[W_REFRESHED + 1]),
        per(w[W_IDLE]),
        mb(w[W_IDLE + 1]),
    );
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name gets its copies (`addresses`: its root views;
/// `constants`: its root constants, see the module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted (and, with `writes`, copied back after). None if the host
/// cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
) -> Option<Ready> {
    // Declared before the table's guard: dropped after it.
    let mut let_go = LetGo(Vec::new());
    let mut guard = memory();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    m.now = frame;
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        if orphans_let_go() {
            let_go.0.extend(m.orphans());
        }
    }
    for &address in addresses {
        m.name(address);
    }
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units. A constant that only looks like one names
    // memory nothing reads; one that is not the title's memory is refused.
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0xFF).contains(&high)
            && c >= 0x1_0000
        {
            m.name(u64::from(c) | u64::from(high) << 32);
        }
        if c >= 0x0100_0000 {
            m.name(u64::from(c) << 8);
        }
    }
    let key = std::ptr::from_ref(heap) as usize;
    if !m.heaps.contains_key(&key) {
        // Held for the heap's life: not given back with a list's slots.
        let base = heap.dynamic(COPIES + 1)?;
        heap.null_raw_uav_at(base);
        let slots = DirectorySlots::new(&m.copies);
        m.heaps.insert(key, HeapRun { heap: std::ptr::from_ref(heap), base, slots, handed: 0 });
    }
    let (handed, copies) = (m.handed, &m.copies);
    let run = m.heaps.get_mut(&key)?;
    if run.handed != handed {
        // Each changed slot now shows its latest occupant or the null view.
        run.slots.sync(copies, |n, copy| match copy {
            Some(c) => {
                let (_, len) = c.span();
                let at = c.section.map_or(0, |s| s.0);
                heap.raw_uav_at(run.base + 1 + n as u32, &c.shadow.buffer, at, len);
            }
            None => heap.null_raw_uav_at(run.base + 1 + n as u32),
        });
        run.handed = handed;
    }
    let base = run.base;
    let pass = list.directory_pass(m.handed, writes);
    // Each copy once per list, whichever list numbered it. The title records
    // its lists on several threads, so a copy can be numbered by another list
    // (or by the frame's fault notes) after this list's first dispatch: this
    // list's shaders reach it through the directory all the same, and a copy
    // it has not brought up to date, or not declared written, would be read
    // as it stands and its stores never looked for. Keyed by hand-out (a
    // number given back and handed out again is another copy), and looked
    // over only when numbers were handed out since the list last looked.
    // Read and write passes advance separately: a read-only dispatch cannot cover a later store.
    //
    // Not every numbered copy: not one nothing named in the last
    // [`IDLE_FRAMES`] frames (by a root view, a constant or a fault). Before,
    // every list with such a shader brought all of them up to date: the 1,023
    // copies of one run, over 4 GB a list, most of the 31 GB a frame asked of
    // the refreshes.
    // shortcut: a shader that reaches a page of an idle copy through a
    // pointer it read (no root view, no constant, no fault: the page has its
    // copy) reads it as it stands; the copy is brought up to date again once
    // something names it.
    let now = m.now;
    for (reading, after) in [(true, pass.read_after), (false, pass.write_after)] {
        let Some(after) = after else { continue };
        let count = |w: usize, bytes: u64| {
            WHOLE[w].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            WHOLE[w + 1].fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        };
        if reading {
            WHOLE[W_LISTS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for c in m.copies.iter().flatten() {
            if c.id <= after {
                continue;
            }
            let (start, len) = c.span();
            if c.used.get() + IDLE_FRAMES <= now {
                if reading {
                    count(W_IDLE, len);
                }
                continue;
            }
            if reading {
                count(W_REFRESHED, len);
                c.shadow.refresh(list, start, len, Ask::sizeless(Who::RtWhole));
            } else if c.shadow.uploaded() {
                // A buffer object the title made for the CPU to write and the
                // GPU to read: that a program storing by address could reach
                // its copy through the directory is not a write of it
                // (counted).
                crate::bufobj::directory_declared();
            } else {
                c.shadow.gpu_writes(list, start, len);
            }
        }
    }
    if pass.first {
        list.keep(&m.directory.0);
        list.keep(&m.faults.0);
    }
    Some(Ready { directory: m.directory.2, faults: m.faults.2, base })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_pages_reuse_scratch_capacity_and_clear_slots() {
        let mut faults = vec![0u32; MEMORY_FAULTS as usize];
        let mut pages = Vec::new();
        faults[1] = 7;
        faults[4] = 11;

        // SAFETY: the test owns a writable array of the required length.
        unsafe { collect_fault_pages(faults.as_mut_ptr(), &mut pages) };
        assert_eq!(pages, [7, 11]);
        assert_eq!(faults[1], 0);
        assert_eq!(faults[4], 0);
        let capacity = pages.capacity();

        faults[2] = 13;
        // SAFETY: same owned array and length.
        unsafe { collect_fault_pages(faults.as_mut_ptr(), &mut pages) };
        assert_eq!(pages, [13]);
        assert_eq!(pages.capacity(), capacity);
        assert_eq!(faults[2], 0);
    }

    fn fresh_fault_batches(
        faults: &mut [u32],
        active: usize,
        iterations: usize,
    ) -> std::time::Duration {
        use std::hint::black_box;
        let ptr = faults.as_mut_ptr();
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            faults[1..=active].fill(1);
            let mut pages = Vec::new();
            // SAFETY: `faults` owns at least MEMORY_FAULTS writable slots for the full call.
            unsafe { collect_fault_pages(ptr, &mut pages) };
            for page in pages {
                black_box(page);
            }
        }
        start.elapsed()
    }

    fn reused_fault_batches(
        faults: &mut [u32],
        scratch: &mut Vec<u32>,
        active: usize,
        iterations: usize,
    ) -> std::time::Duration {
        use std::hint::black_box;
        let ptr = faults.as_mut_ptr();
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            faults[1..=active].fill(1);
            // SAFETY: `faults` owns at least MEMORY_FAULTS writable slots for the full call.
            unsafe { collect_fault_pages(ptr, scratch) };
            if scratch.is_empty() {
                continue;
            }
            let mut pages = std::mem::take(scratch);
            for page in pages.drain(..) {
                black_box(page);
            }
            *scratch = pages;
        }
        start.elapsed()
    }

    /// Run with `cargo test --release -p larp-gpu --lib fault_page_scratch_reuse_throughput -- --ignored --nocapture`.
    /// Compares the old fresh-Vec batch with the retained scratch Vec on the same fault scan.
    #[test]
    #[ignore = "manual release-mode hot-path benchmark"]
    fn fault_page_scratch_reuse_throughput() {
        const ACTIVE: usize = 64;
        const ITERATIONS: usize = 5_000;
        let mut faults = vec![0u32; MEMORY_FAULTS as usize];
        let mut scratch = Vec::new();
        let mut fresh = Vec::with_capacity(3);
        let mut reused = Vec::with_capacity(3);
        for round in 0..3 {
            if round % 2 == 0 {
                fresh.push(fresh_fault_batches(&mut faults, ACTIVE, ITERATIONS));
                reused.push(reused_fault_batches(
                    &mut faults,
                    &mut scratch,
                    ACTIVE,
                    ITERATIONS,
                ));
            } else {
                reused.push(reused_fault_batches(
                    &mut faults,
                    &mut scratch,
                    ACTIVE,
                    ITERATIONS,
                ));
                fresh.push(fresh_fault_batches(&mut faults, ACTIVE, ITERATIONS));
            }
        }
        fresh.sort();
        reused.sort();
        println!(
            "{ITERATIONS} batches x {ACTIVE} faults: fresh Vec median {:?}; reused Vec median {:?}; retained capacity {}",
            fresh[1],
            reused[1],
            scratch.capacity()
        );
        assert!(scratch.capacity() >= ACTIVE);
    }

    #[test]
    fn directory_slots_match_full_scan_across_independent_heaps() {
        let mut copies = vec![None; COPIES as usize];
        copies[63] = Some(1);
        let mut heaps = [DirectorySlots::new(&copies), DirectorySlots::new(&copies)];
        let mut shown = [vec![None; copies.len()], vec![None; copies.len()]];
        for step in 2..2048 {
            let n = [0, 63, 64, copies.len() - 1, step * 53 % copies.len()][step % 5];
            copies[n] = (step % 3 != 0).then_some(step);
            for (i, heap) in heaps.iter_mut().enumerate() {
                heap.changed(n);
                if i == 1 && step % 17 != 0 && step != 2047 {
                    continue;
                }
                let mut writes = Vec::new();
                heap.sync(&copies, |n, c| writes.push((n, c.copied())));
                let expected: Vec<_> = copies.iter().copied().enumerate()
                    .filter(|&(n, c)| shown[i][n] != c).collect();
                assert_eq!(writes, expected, "heap {i}, step {step}");
                shown[i].copy_from_slice(&copies);
                heap.sync(&copies, |_, _| panic!("unchanged slot"));
            }
        }
    }

    #[test]
    fn a_slot_written_at_once_is_not_written_again_and_is_cleared_when_let_go() {
        let mut copies = vec![None; COPIES as usize];
        let mut slots = DirectorySlots::new(&copies);
        copies[70] = Some(1);
        slots.changed(70);
        slots.shown(70);
        slots.sync(&copies, |_, _| panic!("already shown"));
        copies[70] = None;
        slots.changed(70);
        let mut writes = Vec::new();
        slots.sync(&copies, |n, c| writes.push((n, c.copied())));
        assert_eq!(writes, [(70, None)]);
    }

    /// cargo test -p larp-gpu --lib a_new_copy_is_in_every_view_heap -- --ignored --exact --nocapture
    #[test]
    #[ignore = "requires a D3D12 device and its own process"]
    fn a_new_copy_is_in_every_view_heap_once_a_page_shows_it() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 2 * PAGE as usize;
        let host = host().expect("a D3D12 host");
        // Where the title's memory lies: the directory has no page for higher addresses.
        // SAFETY: fresh memory at a free place, kept for the run.
        let start = (0x10_0000_0000..0x1f_0000_0000usize)
            .step_by(0x1000_0000)
            .map(|at| unsafe { VirtualAlloc(at as *const _, LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64)
            .find(|&at| at != 0)
            .expect("free memory below 128 GiB");
        crate::shadow::register(1, start, LEN as u64);
        let heaps = [(); 2].map(|()| HostHeap::new(false, 1).expect("a view heap"));
        let lists = [(); 2].map(|()| host.new_list().expect("a list"));
        // Both lists' shaders read title memory; then the second names a buffer no page shows yet.
        let base = [0, 1].map(|i| ready(&lists[i], &heaps[i], &[], &[], false).expect("ready").base);
        ready(&lists[1], &heaps[1], &[start], &[], false).expect("ready");
        let number = memory().as_ref().unwrap().copy_number(start / PAGE);
        assert_ne!(number, 0, "the page has no copy");
        let copy = crate::shadow::find(start, LEN as u64).expect("the buffer's copy");
        for i in [1, 0] {
            let shown = heaps[i].kept_by(base[i] + u32::from(number));
            assert_eq!(shown.as_ref(), Some(&copy.buffer), "heap {i} reads page {:#x} as copy {number}", start / PAGE);
        }
        lists.iter().for_each(HostList::close);
        heaps.iter().for_each(forget_heap);
    }

    /// cargo test --release -p larp-gpu --lib directory_slots_throughput -- --ignored --nocapture
    #[test]
    #[ignore]
    fn directory_slots_throughput() {
        use std::hint::black_box;
        for size in [16, 256, COPIES as usize] {
            for sparse in [false, true, true, false] {
                let mut copies = vec![Some(1u64); size];
                let mut shown = vec![1u64; size];
                let mut slots = DirectorySlots::new(&copies);
                slots.sync(&copies, |_, _| {});
                let start = std::time::Instant::now();
                let mut writes = 0;
                for step in 0..50_000 {
                    let n = step % size;
                    copies[n] = Some(step as u64 + 2);
                    if sparse {
                        slots.changed(n);
                        slots.sync(black_box(&copies), |i, value| {
                            black_box((i, value));
                            writes += 1;
                        });
                    } else {
                        for (i, c) in black_box(&copies).iter().enumerate() {
                            let id = c.unwrap_or(0);
                            if shown[i] != id {
                                black_box((i, c.as_ref()));
                                shown[i] = id;
                                writes += 1;
                            }
                        }
                    }
                }
                println!("{size} slots sparse={sparse} {:?}", start.elapsed());
                assert_eq!(writes, 50_000);
            }
        }
    }

    #[test]
    fn directory_offsets_fit_or_stay_unmapped() {
        assert_eq!(directory_offset(0), Some(0));
        assert_eq!(directory_offset(u64::from(u32::MAX)), Some(u32::MAX));
        assert_eq!(directory_offset(1 << 32), None);
        assert_eq!(directory_offset(u64::MAX), None);
    }

    /// The caller behaviour behind the conversion: a whole copy fills
    /// only the pages whose offsets fit (page `1 << 16` sits at offset
    /// `1 << 32`, past them, so it is not filled and stays unmapped),
    /// skips pages that already have a copy, and never fills the last
    /// directory entry.
    #[test]
    fn a_whole_copy_past_the_directory_offsets_leaves_the_page_unmapped() {
        let mut fills = Vec::new();
        whole_copy_fills(0, (1 << 32) + PAGE, |p, off| {
            fills.push((p, off));
            true
        });
        assert!(fills.contains(&(0, 0)));
        assert!(fills.contains(&((1 << 16) - 1, 0xffff_0000)));
        assert!(
            !fills.iter().any(|&(page, _)| page == 1 << 16),
            "the page at offset 1 << 32 stays unmapped"
        );
        assert!(whole_copy_fills(0, 2 * PAGE, |page, _| page != 1).iter().eq([0]));
        let last = (u64::from(MEMORY_PAGES) - 1) * PAGE;
        assert!(whole_copy_fills(last, PAGE, |_, _| true).iter().next().is_none());
    }

    #[test]
    fn copy_pages_preserve_holes_offsets_and_late_direct_fills() {
        let mut writes = Vec::new();
        let mut pages = whole_copy_fills(3, 7 * PAGE, |page, off| {
            if page == 3 { return false; }
            writes.push((page, off));
            true
        });
        assert_eq!(writes, [1, 2, 4, 5, 6].map(|p| (p, (p * PAGE - 3) as u32)));
        pages.push(0);
        pages.push(3);
        assert!(pages.iter().eq([1, 2, 4, 5, 6, 0, 3]));
        let dense = whole_copy_fills(0, SECTION, |_, _| true);
        assert_eq!(dense.extra.capacity(), 0);
        assert!(dense.iter().eq(0..(SECTION / PAGE) as u32));
    }

    /// cargo test --release -p larp-gpu --lib copy_pages_throughput -- --ignored --nocapture
    #[test]
    #[ignore]
    fn copy_pages_throughput() {
        use std::hint::black_box;
        for count in [1usize, 64, 4096] {
            for stride in [0, 2] {
                let taken: Vec<_> = (0..count).map(|p| stride != 0 && p % stride == 1).collect();
                for stream in [false, true, true, false] {
                    let start = std::time::Instant::now();
                    let mut sum = 0;
                    for _ in 0..(1_000_000 / count).min(100_000) {
                        let occupied = black_box(&taken);
                        let len = black_box(count as u64 * PAGE);
                        if stream {
                            let pages = whole_copy_fills(0, len, |p, off| {
                                if occupied[p as usize] { return false; }
                                black_box((p, off));
                                true
                            });
                            sum += black_box(pages).iter().count();
                        } else {
                            let mut fills = Vec::new();
                            let mut at = 0;
                            while at + PAGE <= len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                                if !occupied[(at / PAGE) as usize] && let Some(off) = directory_offset(at) {
                                    fills.push((at / PAGE, off));
                                }
                                at += PAGE;
                            }
                            let mut pages = Vec::new();
                            for (p, off) in fills {
                                black_box((p, off));
                                pages.push(p as u32);
                            }
                            sum += black_box(pages).len();
                        }
                    }
                    println!("{count} pages stride={stride} stream={stream} {sum} {:?}", start.elapsed());
                    assert_eq!(sum, taken.iter().filter(|&&b| !b).count() * (1_000_000 / count).min(100_000));
                }
            }
        }
    }

    /// The direct-address caller returns its fault rather than a wrapped
    /// offset, and still maps an offset that fits.
    #[test]
    fn the_direct_address_path_faults_past_the_directory_offsets() {
        assert_eq!(direct_fill_offset(0), Ok(0));
        assert_eq!(direct_fill_offset(u64::from(u32::MAX)), Ok(u32::MAX));
        assert_eq!(
            direct_fill_offset(1 << 32),
            Err("past the directory's 32-bit offsets")
        );
        assert_eq!(
            direct_fill_offset(u64::MAX),
            Err("past the directory's 32-bit offsets")
        );
    }

    /// A numbered copy another holder still has (the table that hands it
    /// out, a list that reads it) keeps its number however long ago it was
    /// named: its pages stay as shaders reach them.
    #[test]
    fn a_numbered_copy_another_holder_has_keeps_its_number() {
        for holders in [2, 3, 64] {
            assert!(!orphaned(holders, 0, 0), "{holders} holders, named this frame");
            assert!(!orphaned(holders, 0, IDLE_FRAMES), "{holders} holders, idle");
            assert!(!orphaned(holders, 0, u64::from(u32::MAX)), "{holders} holders, idle for a run");
        }
    }

    /// One only the table holds goes once nothing named it for
    /// [`IDLE_FRAMES`] frames, and not a frame earlier: the lists recorded
    /// while it was named have run by then.
    #[test]
    fn a_numbered_copy_only_the_table_holds_goes_once_idle() {
        let used = 100;
        for now in used..used + IDLE_FRAMES {
            assert!(!orphaned(1, used, now), "named in frame {used}, asked in frame {now}");
        }
        assert!(orphaned(1, used, used + IDLE_FRAMES));
        assert!(orphaned(1, used, used + 10 * IDLE_FRAMES));
        // Named in a frame after the one asked about (another thread moved
        // the frame on): not idle.
        assert!(!orphaned(1, used, used - 1));
    }
}
