//! The direct feed (`LARP_FEED_DIRECT`): announced bytes of the title's
//! graphics heap are written from title memory straight into the card buffer,
//! which the CPU maps. Nothing is queued and nothing is copied on the card.
//!
//! An announcement only marks what it covers ([`Feeder::announce`]), so the
//! title's threads wait neither on the bus nor on each other. A thread of ours
//! writes what is marked ([`Feeder::run`]), and each host submission writes
//! what is still marked before its lists go ([`Feeder::flush`]).
//!
//! **What is marked** is the announced range on 4 bytes, not the blocks around
//! it: beside it may lie bytes the card wrote (a title copy on the card,
//! `crate::list::copy_owned`, a shader's write) that title memory does not
//! have. Three levels, so that finding the marks is cheap: a bit per 4 bytes
//! of a block of 256 ([`Feeder::dwords`]), used where a range covers a block in
//! part; per block, a bit that says those are to be looked at
//! ([`Feeder::part`]) and one that says the whole block is marked
//! ([`Feeder::full`]); and a bit per word of 64 blocks ([`Feeder::some`]), a
//! word of which covers a region of 1 MiB.
//!
//! **The invariant**: every byte announced before a submission is in the card
//! buffer, as it was at the announcement or newer, before anything that
//! submission sends can run; and no write lands in what the card alone writes
//! ([`Feeder::cards`]). Why it holds:
//!
//! 1. *The announcement.* The title's stores come first, then the marks from
//!    the bottom up (`dwords`, `part` and `full`), each a release
//!    read-modify-write. Then a sequentially consistent fence, and only then is
//!    `some` loaded, its bit set where it is clear. That fence pairs with the
//!    one a writer makes after it clears `some` and before it clears the marks
//!    below (store, then load, on both sides): where the load finds the bit
//!    still set from before that clearing, the writer's fence comes after this
//!    one, and the writer meets these marks.
//! 2. *A writer* holds its region's lock throughout. It clears the marks from
//!    the top down, each with an acquire read-modify-write, and reads title
//!    memory only once every mark of the word it writes is cleared. Clearing a
//!    mark reads what the announcement stored there, so the title's stores
//!    before that are visible to the read. An announcement that comes later
//!    marks again, for the next writer.
//! 3. *The last bytes win.* Two writes of one byte are made under one lock,
//!    and each reads title memory after it took that lock: the later write has
//!    the later bytes. The store fence before the lock is let go keeps
//!    write-combined stores of two writers in that order; one writer stores a
//!    byte once.
//! 4. *The submission.* The title orders its announcements before its
//!    submission (or the bytes would not be there on the console either). The
//!    flush takes every region's lock once, marked or not. Where a mark made
//!    before is gone by then, whoever cleared it held that lock, and has
//!    written the bytes and fenced them before the flush got it. Where it is
//!    still there, the flush writes it. One sweep is enough, whatever is
//!    announced meanwhile, and a count of open marks is not needed: one read
//!    beside the marks can miss a mark already made. The lists are sent by the
//!    same thread after that, and the host makes what the CPU wrote before a
//!    submission visible to it.
//!
//! The marks and the region locks are generic ([`MarkWord`], [`RegionLock`])
//! so that a model of the atomics (`loom`) checks 1, 2 and 4 in the tests.
//!
//! **Bytes announced while they are written** are marked again (2), and the
//! next writer writes them again. **Bytes written before their submission**
//! may be read by an earlier list that still runs. The copies do that too
//! (the copy queue waits for no earlier list), and the title does not rewrite
//! what a list still reads: on the console the card reads its memory itself.
//!
//! **The card's own ranges** are cut from each write under [`Feeder::cards`],
//! held from the cut through the writes. When the set changes
//! ([`Feeder::own`]), what was announced before that call goes by the old set,
//! as the copies go by the set at the announcement; what is announced while it
//! runs may go by either. Locks are taken in one order: the
//! feed's (`super::cards_own`), a region's, then [`Feeder::cards`].

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::{MutexGuard, RwLock, TryLockError};

use super::*;

/// Bytes of a mark in [`Feeder::dwords`].
const DWORD: usize = 4;
/// Bytes of a block, whose 64 marks of 4 bytes are one word.
const BLOCK: usize = 64 * DWORD;
/// Bytes of 64 blocks: one word of [`Feeder::part`] and [`Feeder::full`].
const WORD: usize = 64 * BLOCK;
/// Bytes of 64 words: one word of [`Feeder::some`], and one lock.
const REGION: usize = 64 * WORD;

/// Looks at [`Feeder::some`] the writing thread takes with nothing there
/// before it sleeps, some microseconds apart in all: the title announces every
/// few microseconds, and waking a thread costs the announcing one a call into
/// the system.
const LOOKS: u32 = 50;

/// How long the writing thread sleeps at most. A wake-up may be missed (an
/// announcement that finds its bit in [`Feeder::some`] set); the bytes do not
/// depend on it, since the flush writes them.
const NAP: std::time::Duration = std::time::Duration::from_millis(5);

/// Setting a mark. Release: pairs with the [`TAKE`] of whoever clears it, who
/// then reads the title bytes stored before it.
const SET: Ordering = Release;
/// Clearing marks. Acquire: pairs with the [`SET`] of each mark it takes.
const TAKE: Ordering = Acquire;

/// A word of marks as announcements and writers use it: `AtomicU64` here, a
/// model of it (`loom`) in the tests, both with [`SET`] and [`TAKE`].
pub(super) trait MarkWord: Send + Sync {
    /// A word with no mark.
    fn clear() -> Self;
    /// Sets `bits`, with [`SET`].
    fn set(&self, bits: u64);
    /// Clears every bit and returns those that were set, with [`TAKE`].
    fn take(&self) -> u64;
    /// The bits as they are, ordered only by the fences around it.
    fn peek(&self) -> u64;
    /// A sequentially consistent fence of the word's kind: the store, then
    /// load, of the module docs' 1 and of the writing thread's sleep.
    fn fence();
}

impl MarkWord for AtomicU64 {
    fn clear() -> Self {
        AtomicU64::new(0)
    }

    fn set(&self, bits: u64) {
        self.fetch_or(bits, SET);
    }

    fn take(&self) -> u64 {
        self.swap(0, TAKE)
    }

    fn peek(&self) -> u64 {
        self.load(Relaxed)
    }

    fn fence() {
        std::sync::atomic::fence(SeqCst);
    }
}

/// A region's lock ([`Feeder::locks`]): `Mutex<()>` here, a model of it
/// (`loom`) in the tests. It holds no data, so a poisoned one is taken as it
/// is.
pub(super) trait RegionLock: Send + Sync {
    type Held<'a>
    where
        Self: 'a;
    /// An unlocked lock.
    fn free() -> Self;
    /// The lock if no other thread holds it.
    fn try_hold(&self) -> Option<Self::Held<'_>>;
    /// The lock, once no other thread holds it.
    fn hold(&self) -> Self::Held<'_>;
}

impl RegionLock for Mutex<()> {
    type Held<'a> = MutexGuard<'a, ()>;

    fn free() -> Self {
        Mutex::new(())
    }

    fn try_hold(&self) -> Option<MutexGuard<'_, ()>> {
        match self.try_lock() {
            Ok(held) => Some(held),
            Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn hold(&self) -> MutexGuard<'_, ()> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the writing thread wrote since the last line ([`Feeder::line`]),
/// counted with `LARP_CARD_TIMES` alone. A cache line of its own: only that
/// thread adds to it.
#[derive(Default)]
#[repr(align(64))]
struct Fed {
    bytes: AtomicU64,
    ns: AtomicU64,
    /// Marked bytes left out as the card's own.
    cut: AtomicU64,
}

/// What submissions wrote in their flush since the last line, counted with
/// `LARP_CARD_TIMES` alone. A cache line of its own: submissions add to it one
/// at a time, under the submission lock.
#[derive(Default)]
#[repr(align(64))]
struct Flushed {
    flushes: AtomicU64,
    /// Flushes that found something left to write.
    late: AtomicU64,
    bytes: AtomicU64,
    ns: AtomicU64,
    longest_ns: AtomicU64,
    /// Marked bytes left out as the card's own.
    cut: AtomicU64,
}

/// What one or more passes wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Wrote {
    bytes: usize,
    /// Marked bytes left out as the card's own.
    cut: usize,
}

impl std::ops::AddAssign for Wrote {
    fn add_assign(&mut self, other: Wrote) {
        self.bytes += other.bytes;
        self.cut += other.cut;
    }
}

/// Nanoseconds since `began`, for the counts.
fn nanos(began: std::time::Instant) -> u64 {
    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// The direct feed of one heap: its marks, its region locks and its writers
/// (module docs).
pub(super) struct Feeder<W = AtomicU64, L = Mutex<()>> {
    /// Title memory `[start, end)`: the heap.
    start: usize,
    end: usize,
    /// Where the CPU writes the card buffer's first byte.
    base: usize,
    /// Per 4 bytes of the heap, a word a block ([`BLOCK`]).
    dwords: Box<[W]>,
    /// Per block: marks of its [`Feeder::dwords`] are set.
    part: Box<[W]>,
    /// Per block: all of it is marked.
    full: Box<[W]>,
    /// Per word of [`Feeder::part`] and [`Feeder::full`]: a mark is there.
    some: Box<[W]>,
    /// Per region ([`REGION`]): who clears marks there and writes holds it.
    locks: Box<[L]>,
    /// The ranges the card alone writes, sorted and apart ([`cards_own`]).
    cards: RwLock<Vec<(usize, usize)>>,
    /// Takes title bytes into the card buffer ([`take`]; a test's own).
    take: fn(usize, *mut u8, usize),
    sleeping: AtomicBool,
    thread: OnceLock<std::thread::Thread>,
    fed: Fed,
    flushed: Flushed,
}

static FEEDER: OnceLock<Feeder> = OnceLock::new();

/// The direct feed, once it has begun ([`start`]).
pub(super) fn get() -> Option<&'static Feeder> {
    FEEDER.get()
}

/// The direct feed begins for the heap `[start, end)`, whose card buffer the
/// CPU writes at `base` and holds the heap's bytes already, with `cards` the
/// card's own ranges. Called once, under the feed's lock
/// (`super::fill_direct`).
///
/// # Safety
///
/// `base` is where the CPU writes the heap's card buffer, `end - start` bytes,
/// and it stays mapped for the run.
pub(super) unsafe fn start(
    start: usize,
    end: usize,
    base: NonNull<u8>,
    cards: Vec<(usize, usize)>,
) {
    let feeder = FEEDER.get_or_init(|| Feeder::new(start, end, base.as_ptr(), cards, take));
    match std::thread::Builder::new()
        .name("larp-heapfeeder".into())
        .spawn(|| feeder.run())
    {
        Ok(thread) => {
            let _ = feeder.thread.set(thread.thread().clone());
        }
        Err(e) => {
            tracing::warn!(error = %e, "the fed graphics heap: no thread to write it; submissions write what is announced (said once)")
        }
    }
}

/// The bits `[from, to)` of a word, `from < to <= 64`.
fn bits(from: usize, to: usize) -> u64 {
    (!0 >> (64 - (to - from))) << from
}

/// The places of the bits set in `word`, lowest first.
fn places(mut word: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let at = word.trailing_zeros() as usize;
        word &= word.wrapping_sub(1);
        (at < 64).then_some(at)
    })
}

/// Words of marks, none set.
fn words<W: MarkWord>(n: usize) -> Box<[W]> {
    (0..n).map(|_| W::clear()).collect()
}

/// Write-combined stores made so far go out ahead of any made later, also by
/// whoever takes the lock this thread lets go next.
#[inline]
pub(super) fn store_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE is part of x86-64.
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(SeqCst);
}

impl<W: MarkWord, L: RegionLock> Feeder<W, L> {
    /// The feeder of the heap `[start, end)`, whose card buffer the CPU writes
    /// at `base` through `take`.
    fn new(
        start: usize,
        end: usize,
        base: *mut u8,
        cards: Vec<(usize, usize)>,
        take: fn(usize, *mut u8, usize),
    ) -> Self {
        let len = end - start;
        Feeder {
            start,
            end,
            base: base as usize,
            dwords: words(len.div_ceil(WORD) * 64),
            part: words(len.div_ceil(WORD)),
            full: words(len.div_ceil(WORD)),
            some: words(len.div_ceil(REGION)),
            locks: (0..len.div_ceil(REGION)).map(|_| L::free()).collect(),
            cards: RwLock::new(cards),
            take,
            sleeping: AtomicBool::new(false),
            thread: OnceLock::new(),
            fed: Fed::default(),
            flushed: Flushed::default(),
        }
    }

    /// Title bytes `[from, to)` are final: what of them lies in the heap is in
    /// the card buffer before the next submission's lists run. How many bytes
    /// that is.
    pub(super) fn announce(&self, from: usize, to: usize) -> usize {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return 0;
        }
        self.mark(from - self.start, to - self.start);
        to - from
    }

    /// Marks the heap's bytes `[from, to)`, `from < to`.
    fn mark(&self, from: usize, to: usize) {
        // In marks of 4 bytes, the range's ends rounded outwards.
        const IN_BLOCK: usize = BLOCK / DWORD;
        const IN_WORD: usize = WORD / DWORD;
        let (mut at, to) = (from / DWORD, to.div_ceil(DWORD));
        let mut set_some = false;
        while at < to {
            let word = at / IN_WORD;
            let end = to.min((word + 1) * IN_WORD);
            let (a, b) = (at - word * IN_WORD, end - word * IN_WORD);
            let mut part = 0;
            let mut edge = |block: usize, a: usize, b: usize| {
                self.dwords[word * 64 + block].set(bits(a, b));
                part |= 1 << block;
            };
            // The blocks covered whole.
            let (first, last) = (a.div_ceil(IN_BLOCK), b / IN_BLOCK);
            if first > last {
                edge(last, a % IN_BLOCK, b % IN_BLOCK);
            } else {
                if !a.is_multiple_of(IN_BLOCK) {
                    edge(first - 1, a % IN_BLOCK, IN_BLOCK);
                }
                if !b.is_multiple_of(IN_BLOCK) {
                    edge(last, 0, b % IN_BLOCK);
                }
            }
            if part != 0 {
                self.part[word].set(part);
            }
            if first < last {
                self.full[word].set(bits(first, last));
            }
            // The marks just set, then `some` (module docs, 1).
            W::fence();
            let (some, bit) = (&self.some[word / 64], 1 << (word % 64));
            if some.peek() & bit == 0 {
                some.set(bit);
                set_some = true;
            }
            at = end;
        }
        // A bit of `some` set here, then whether the writing thread sleeps;
        // it says so, then looks at `some` (`Feeder::run`). With a fence
        // between on both sides, it finds the bit or this finds it asleep.
        if set_some {
            W::fence();
            if self.sleeping.load(Relaxed)
                && self.sleeping.swap(false, Relaxed)
                && let Some(thread) = self.thread.get()
            {
                thread.unpark();
            }
        }
    }

    /// Writes what is marked in region `region`, whose lock `_held` is.
    fn write_region(&self, region: usize, _held: &L::Held<'_>) -> Wrote {
        let mut wrote = Wrote::default();
        let marked = self.some[region].take();
        if marked == 0 {
            return wrote;
        }
        // `some`, then the marks below (module docs, 1).
        W::fence();
        let cards = self.cards.read().unwrap_or_else(|e| e.into_inner());
        for word in places(marked) {
            wrote += self.write_word(region * 64 + word, &cards);
        }
        store_fence();
        wrote
    }

    /// Writes what is marked in the 64 blocks of word `word`, without the
    /// ranges of `cards`. Every mark is cleared before a byte is read, and no
    /// byte is written twice.
    fn write_word(&self, word: usize, cards: &[(usize, usize)]) -> Wrote {
        let part = self.part[word].take();
        let full = self.full[word].take();
        let mut marks = [0u64; 64];
        for block in places(part) {
            marks[block] = self.dwords[word * 64 + block].take();
        }
        for block in places(full) {
            marks[block] = !0;
        }
        let mut wrote = Wrote::default();
        let mut write = |from: usize, to: usize| {
            let first = self.start + word * WORD;
            // (The heap's end may lie inside the last mark.)
            let (from, to) = (first + from * DWORD, (first + to * DWORD).min(self.end));
            let mut kept = 0;
            for (a, b) in outside(from, to, cards) {
                (self.take)(a, (self.base + (a - self.start)) as *mut u8, b - a);
                kept += b - a;
            }
            wrote += Wrote {
                bytes: kept,
                cut: to - from - kept,
            };
        };
        // The marks' runs, joined over the blocks.
        let mut run: Option<(usize, usize)> = None;
        for block in places(part | full) {
            let mut left = marks[block];
            while left != 0 {
                let from = left.trailing_zeros() as usize;
                let to = from + (left >> from).trailing_ones() as usize;
                left &= !bits(from, to);
                let next = (block * 64 + from, block * 64 + to);
                match &mut run {
                    Some(run) if run.1 == next.0 => run.1 = next.1,
                    _ => {
                        if let Some((from, to)) = run.replace(next) {
                            write(from, to);
                        }
                    }
                }
            }
        }
        if let Some((from, to)) = run {
            write(from, to);
        }
        wrote
    }

    /// Writes all that was marked before the call, and returns once it is in
    /// the card buffer, whoever wrote it. Regions another thread writes now are
    /// left for last.
    fn write_all(&self) -> Wrote {
        let mut wrote = Wrote::default();
        // This runs ahead of every submission: a heap of up to 64 MiB takes no allocation here.
        let mut busy = smallvec::SmallVec::<[usize; 64]>::new();
        for (region, lock) in self.locks.iter().enumerate() {
            match lock.try_hold() {
                Some(held) => wrote += self.write_region(region, &held),
                None => busy.push(region),
            }
        }
        for region in busy {
            let held = self.locks[region].hold();
            wrote += self.write_region(region, &held);
        }
        wrote
    }

    /// Ahead of a host submission's lists, on the submitting thread: returns
    /// with every byte announced before the call in the card buffer.
    pub(super) fn flush(&self) {
        let began = crate::cardzones::times().then(std::time::Instant::now);
        let wrote = self.write_all();
        if let Some(began) = began {
            let (c, ns) = (&self.flushed, nanos(began));
            c.flushes.fetch_add(1, Relaxed);
            c.late.fetch_add(u64::from(wrote.bytes > 0), Relaxed);
            c.bytes.fetch_add(wrote.bytes as u64, Relaxed);
            c.cut.fetch_add(wrote.cut as u64, Relaxed);
            c.ns.fetch_add(ns, Relaxed);
            c.longest_ns.fetch_max(ns, Relaxed);
        }
    }

    /// Whether anything is marked.
    fn marked(&self) -> bool {
        self.some.iter().any(|s| s.peek() != 0)
    }

    /// One look of the writing thread at every region: it writes what is marked
    /// and waits for nobody's marks.
    fn look(&self) -> Wrote {
        let mut wrote = Wrote::default();
        for (region, (some, lock)) in self.some.iter().zip(self.locks.iter()).enumerate() {
            if some.peek() != 0 {
                let held = lock.hold();
                wrote += self.write_region(region, &held);
            }
        }
        wrote
    }

    /// The writing thread.
    fn run(&self) {
        let timed = crate::cardzones::times();
        let mut looks = 0;
        loop {
            let began = timed.then(std::time::Instant::now);
            let wrote = self.look();
            if wrote != Wrote::default() {
                looks = 0;
                if let Some(began) = began {
                    let c = &self.fed;
                    c.bytes.fetch_add(wrote.bytes as u64, Relaxed);
                    c.cut.fetch_add(wrote.cut as u64, Relaxed);
                    c.ns.fetch_add(nanos(began), Relaxed);
                }
                continue;
            }
            looks += 1;
            if looks < LOOKS {
                for _ in 0..64 {
                    std::hint::spin_loop();
                }
                continue;
            }
            self.rest(|| std::thread::park_timeout(NAP));
            looks = 0;
        }
    }

    /// Has the writing thread wait in `park` unless something is marked.
    fn rest(&self, park: impl FnOnce()) {
        // Said before the last look, with a fence between: an announcement
        // that sets a bit of `some` after that look finds it said
        // (`Feeder::mark`) and wakes this thread.
        self.sleeping.store(true, Relaxed);
        W::fence();
        if !self.marked() {
            park();
        }
        self.sleeping.store(false, Relaxed);
    }

    /// The ranges the card alone writes are now `cards`, sorted and apart. What
    /// was announced before this call is written in it, without the ranges that
    /// were the card's until now; from the return on nothing is written into
    /// `cards`.
    ///
    /// An announcement made while this runs may go by either set: its region
    /// may have been written already, and its marks then meet the new one. The
    /// copies leave that open too, whose announcement and change of the ranges
    /// take the feed's lock in either order. A title thread whose bytes have to
    /// arrive announces them ahead of the flip that calls this: bytes stored
    /// before the change and announced after it stay out of the new ranges, in
    /// both feeds, since the card may have written there meanwhile.
    pub(super) fn own(&self, cards: &[(usize, usize)]) {
        if *self.cards.read().unwrap_or_else(|e| e.into_inner()) == cards {
            return;
        }
        self.write_all();
        *self.cards.write().unwrap_or_else(|e| e.into_inner()) = cards.to_vec();
    }

    /// With `LARP_CARD_TIMES`, behind the frame line: what was written, and what
    /// the submissions waited for it.
    pub(super) fn line(&self, frames: f64) {
        if !crate::cardzones::times() {
            return;
        }
        let taken = |n: &AtomicU64| n.swap(0, Relaxed) as f64;
        let (fed, c) = (&self.fed, &self.flushed);
        let (by_thread, by_flush, flushes, flush_ns) = (
            taken(&fed.bytes),
            taken(&c.bytes),
            taken(&c.flushes),
            taken(&c.ns),
        );
        tracing::info!(
            "the fed graphics heap written straight into the card's memory (LARP_FEED_DIRECT), per frame: {:.2} MB written, \
             {:.2} by the feeder's thread in {:.0} microseconds and {:.2} by submissions in their flush; {:.1} submissions, \
             {:.1} of them with something left to write, waited {:.0} microseconds in the flush ({:.0} each on average, {:.0} \
             the longest); {:.3} MB left out as the card's own",
            (by_thread + by_flush) / 1e6 / frames,
            by_thread / 1e6 / frames,
            taken(&fed.ns) / 1e3 / frames,
            by_flush / 1e6 / frames,
            flushes / frames,
            taken(&c.late) / frames,
            flush_ns / 1e3 / frames,
            flush_ns / 1e3 / flushes.max(1.0),
            taken(&c.longest_ns) / 1e3,
            (taken(&fed.cut) + taken(&c.cut)) / 1e6 / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU8;

    /// What the card buffer holds where nothing was written.
    const CARD: u8 = 0xEE;

    impl MarkWord for loom::sync::atomic::AtomicU64 {
        fn clear() -> Self {
            Self::new(0)
        }

        fn set(&self, bits: u64) {
            self.fetch_or(bits, SET);
        }

        fn take(&self) -> u64 {
            self.swap(0, TAKE)
        }

        fn peek(&self) -> u64 {
            self.load(Relaxed)
        }

        fn fence() {
            loom::sync::atomic::fence(SeqCst);
        }
    }

    impl RegionLock for loom::sync::Mutex<()> {
        type Held<'a> = loom::sync::MutexGuard<'a, ()>;

        fn free() -> Self {
            Self::new(())
        }

        fn try_hold(&self) -> Option<loom::sync::MutexGuard<'_, ()>> {
            self.try_lock().ok()
        }

        fn hold(&self) -> loom::sync::MutexGuard<'_, ()> {
            self.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    /// The feeder over a model of its atomics and locks.
    type Model = Feeder<loom::sync::atomic::AtomicU64, loom::sync::Mutex<()>>;

    fn bytes(len: usize, value: impl Fn(usize) -> u8) -> Vec<AtomicU8> {
        (0..len).map(|i| AtomicU8::new(value(i))).collect()
    }

    fn feeder<W: MarkWord, L: RegionLock>(
        title: &[AtomicU8],
        card: &[AtomicU8],
        cards: &[(usize, usize)],
        take: fn(usize, *mut u8, usize),
    ) -> Feeder<W, L> {
        assert_eq!(title.len(), card.len());
        let start = title.as_ptr() as usize;
        let cards = cards.iter().map(|&(a, b)| (start + a, start + b)).collect();
        Feeder::new(
            start,
            start + title.len(),
            card.as_ptr().cast_mut().cast(),
            cards,
            take,
        )
    }

    fn announce<W: MarkWord, L: RegionLock>(f: &Feeder<W, L>, from: usize, to: usize) -> usize {
        f.announce(f.start + from, f.start + to)
    }

    /// Reads, waits, then writes: an older read has time to land after a newer.
    fn take_slowly(src: usize, dst: *mut u8, len: usize) {
        let mut read = vec![0u8; len];
        take(src, read.as_mut_ptr(), len);
        for _ in 0..500 {
            std::hint::spin_loop();
        }
        std::thread::yield_now();
        // SAFETY: the card buffer's bytes for `[src, src + len)`, written under
        // their region's lock.
        unsafe { std::ptr::copy_nonoverlapping(read.as_ptr(), dst, len) };
    }

    /// A model's `take`: test memory of `AtomicU8`s, read and written one byte
    /// at a time, with no call into the system.
    fn copy(src: usize, dst: *mut u8, len: usize) {
        for i in 0..len {
            // SAFETY: both lie in a test's `AtomicU8` buffers, which outlive
            // its feeder.
            let (from, to) = unsafe {
                (
                    &*((src + i) as *const AtomicU8),
                    &*dst.add(i).cast::<AtomicU8>(),
                )
            };
            to.store(from.load(Relaxed), Relaxed);
        }
    }

    /// The title's stores of `value` over `[from, to)`.
    fn store(title: &[AtomicU8], from: usize, to: usize, value: u8) {
        for byte in &title[from..to] {
            byte.store(value, Relaxed);
        }
    }

    /// The first byte of `[from, to)` that is not `value`.
    fn first_not(card: &[AtomicU8], from: usize, to: usize, value: u8) -> Option<usize> {
        (from..to).find(|&i| card[i].load(Relaxed) != value)
    }

    /// Runs `model` in every order of its threads' steps that stops a thread
    /// between two of its own steps at most twice: each order the models
    /// below stand guard against stops one once.
    fn check(model: impl Fn() + Sync + Send + 'static) {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(2);
        builder.check(model);
    }

    /// Two title threads announce in two words of one region, the second
    /// submits after its announcement, and the writing thread takes a look
    /// meanwhile: in every order of their steps the second one's bytes are on
    /// the card when its flush returns. A count of open marks, decided on by
    /// the flush, misses them where the first one's count comes after the
    /// look took its mark.
    #[test]
    fn loom_a_flush_has_what_was_announced_before_it_whoever_took_the_marks() {
        check(|| {
            use loom::sync::Arc;
            use loom::thread;

            let len = WORD + BLOCK;
            let (title, card) = (Arc::new(bytes(len, |_| 0)), Arc::new(bytes(len, |_| 0)));
            let f: Arc<Model> = Arc::new(feeder(&title, &card, &[], copy));
            let first = {
                let (f, title) = (f.clone(), title.clone());
                thread::spawn(move || {
                    store(&title, 0, BLOCK, 1);
                    announce(&*f, 0, BLOCK);
                })
            };
            let writer = {
                let f = f.clone();
                thread::spawn(move || {
                    f.look();
                })
            };
            let second = {
                let (f, title, card) = (f.clone(), title.clone(), card.clone());
                thread::spawn(move || {
                    store(&title, WORD, WORD + BLOCK, 2);
                    announce(&*f, WORD, WORD + BLOCK);
                    f.flush();
                    first_not(&card, WORD, WORD + BLOCK, 2)
                })
            };
            first.join().expect("the first title thread");
            writer.join().expect("the writing thread");
            let missed = second.join().expect("the second title thread");
            assert_eq!(
                missed, None,
                "a byte announced before the flush is not on the card after it"
            );
            f.flush();
            assert_eq!(
                first_not(&card, 0, BLOCK, 1),
                None,
                "a byte announced is not on the card after a later flush"
            );
        });
    }

    /// A title thread writes a block, announces it, writes it again and
    /// announces it again, while the writing thread takes a look: once a flush
    /// follows, the card has the later bytes in every order of their steps.
    #[test]
    fn loom_bytes_announced_while_they_are_written_are_written_again() {
        check(|| {
            use loom::sync::Arc;
            use loom::thread;

            let (title, card) = (Arc::new(bytes(BLOCK, |_| 0)), Arc::new(bytes(BLOCK, |_| 0)));
            let f: Arc<Model> = Arc::new(feeder(&title, &card, &[], copy));
            let announcer = {
                let (f, title) = (f.clone(), title.clone());
                thread::spawn(move || {
                    for value in [1, 2] {
                        store(&title, 0, BLOCK, value);
                        announce(&*f, 0, BLOCK);
                        // The bytes are no atomics of the model's, so a step
                        // between them and the writer's read has to be given.
                        thread::yield_now();
                    }
                })
            };
            let writer = {
                let f = f.clone();
                thread::spawn(move || {
                    f.look();
                })
            };
            announcer.join().expect("the title thread");
            writer.join().expect("the writing thread");
            f.flush();
            assert_eq!(
                first_not(&card, 0, BLOCK, 2),
                None,
                "an older read landed after the later bytes"
            );
        });
    }

    /// A title thread announces a block of a word whose bit of `some` another
    /// one set, and submits, while the writing thread takes a look: where it
    /// finds that bit set and leaves it, its bytes are still on the card when
    /// its flush returns, in every order of their steps.
    #[test]
    fn loom_an_announcement_that_finds_its_region_marked_is_written_by_its_flush() {
        check(|| {
            use loom::sync::Arc;
            use loom::thread;

            let (title, card) = (Arc::new(bytes(WORD, |_| 0)), Arc::new(bytes(WORD, |_| 0)));
            let f: Arc<Model> = Arc::new(feeder(&title, &card, &[], copy));
            let first = {
                let (f, title) = (f.clone(), title.clone());
                thread::spawn(move || {
                    store(&title, 0, BLOCK, 1);
                    announce(&*f, 0, BLOCK);
                })
            };
            let writer = {
                let f = f.clone();
                thread::spawn(move || {
                    f.look();
                })
            };
            let second = {
                let (f, title, card) = (f.clone(), title.clone(), card.clone());
                thread::spawn(move || {
                    store(&title, BLOCK, 2 * BLOCK, 2);
                    announce(&*f, BLOCK, 2 * BLOCK);
                    f.flush();
                    first_not(&card, BLOCK, 2 * BLOCK, 2)
                })
            };
            first.join().expect("the first title thread");
            writer.join().expect("the writing thread");
            let missed = second.join().expect("the second title thread");
            assert_eq!(
                missed, None,
                "a byte announced before the flush is not on the card after it"
            );
        });
    }

    /// The writing thread sleeps with no time limit here, so only an announcement can
    /// end its sleep; it then writes the bytes with no submission asking for them.
    #[test]
    fn an_announcement_wakes_the_sleeping_thread_which_writes_it() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let (title, card) = (Arc::new(bytes(WORD, |_| 0)), Arc::new(bytes(WORD, |_| CARD)));
        let f: Arc<Feeder> = Arc::new(feeder(&title, &card, &[], copy));
        let (say_asleep, asleep) = mpsc::channel();
        let (say_done, done) = mpsc::channel();
        // Not joined where it is never woken: the test then fails and does not hang.
        let thread = {
            let (f, title, card) = (f.clone(), title.clone(), card.clone());
            std::thread::spawn(move || {
                let _buffers = (title, card);
                f.thread.set(std::thread::current()).expect("the only writing thread");
                while !f.marked() {
                    // (A sleep may also end for no reason: then it lies down again.)
                    f.rest(|| {
                        let _ = say_asleep.send(());
                        std::thread::park();
                    });
                }
                let wrote = f.look();
                let _ = say_done.send(wrote.bytes);
            })
        };
        let long = Duration::from_secs(60);
        asleep.recv_timeout(long).expect("the thread lies down with nothing marked");
        store(&title, 0, BLOCK, 7);
        announce(&*f, 0, BLOCK);
        assert_eq!(done.recv_timeout(long), Ok(BLOCK), "the announcement did not wake the writing thread");
        thread.join().expect("the writing thread");
        assert_eq!(first_not(&card, 0, BLOCK, 7), None);
        assert_eq!(first_not(&card, BLOCK, WORD, CARD), None);
        assert!(!f.sleeping.load(Relaxed));
    }

    /// What was marked between the last write and the sleep keeps the thread up.
    #[test]
    fn the_writing_thread_does_not_lie_down_with_something_marked() {
        let (title, card) = (bytes(WORD, |_| 0), bytes(WORD, |_| CARD));
        let f: Feeder = feeder(&title, &card, &[], copy);
        announce(&f, 0, BLOCK);
        f.rest(|| panic!("asleep over a mark"));
        assert_eq!(f.look().bytes, BLOCK);
    }

    /// Exactly the announced bytes are written, the ends on 4 bytes: what lies
    /// beside them is what the card left there.
    #[test]
    fn a_flush_writes_the_announced_bytes_and_none_beside_them() {
        // Two regions and a last block of 200 bytes.
        let len = REGION + 2 * WORD + 200;
        // (announced, written).
        let cases = [
            ((0, 4), (0, 4)),
            ((8, 24), (8, 24)),
            ((5, 6), (4, 8)),
            ((252, 260), (252, 260)),
            ((256, 512), (256, 512)),
            ((200, 1100), (200, 1100)),
            ((16_380, 16_390), (16_380, 16_392)),
            ((16_384, 32_768), (16_384, 32_768)),
            ((1_048_000, 1_049_000), (1_048_000, 1_049_000)),
            ((1_081_344, 1_081_543), (1_081_344, 1_081_544)),
            ((0, 1_081_544), (0, 1_081_544)),
        ];
        assert_eq!(len, 1_081_544);
        let title = bytes(len, |i| (i % 200) as u8);
        for ((from, to), (first, last)) in cases {
            let card = bytes(len, |_| CARD);
            let f: Feeder = feeder(&title, &card, &[], take);
            assert_eq!(announce(&f, from, to), to - from);
            assert_eq!(
                f.write_all(),
                Wrote {
                    bytes: last - first,
                    cut: 0
                },
                "{from}..{to}"
            );
            for i in 0..len {
                let want = if (first..last).contains(&i) {
                    (i % 200) as u8
                } else {
                    CARD
                };
                assert_eq!(card[i].load(Relaxed), want, "byte {i} of {from}..{to}");
            }
            assert!(!f.marked());
            assert_eq!(f.write_all(), Wrote::default(), "{from}..{to} again");
        }
    }

    /// A heap whose end lies inside a mark: the mark is written up to the end,
    /// and the card buffer's bytes past it are left alone.
    #[test]
    fn the_last_mark_ends_with_the_heap() {
        let len = WORD + 2;
        let title = bytes(len, |_| 7);
        let card = bytes(len + 8, |_| CARD);
        let start = title.as_ptr() as usize;
        let f: Feeder = Feeder::new(start, start + len, card.as_ptr().cast_mut().cast(), Vec::new(), take);
        assert_eq!(announce(&f, WORD - 4, len + 8), 6);
        assert_eq!(f.write_all(), Wrote { bytes: 6, cut: 0 });
        for (i, byte) in card.iter().enumerate() {
            let want = if (WORD - 4..len).contains(&i) { 7 } else { CARD };
            assert_eq!(byte.load(Relaxed), want, "byte {i}");
        }
    }

    /// An announcement to the direct feed marks its bytes for a later write and
    /// holds no copy of them: it never answers that a retired page's bytes are
    /// taken (`heapfeed::transient_retired`), so the page's release announces
    /// them again.
    #[test]
    fn an_announcement_holds_no_snapshot_of_a_retired_page() {
        let title = bytes(WORD, |_| 7);
        let card = bytes(WORD, |_| CARD);
        let f: Feeder = feeder(&title, &card, &[], take);
        let start = title.as_ptr() as usize;
        let event = super::super::Event::TransientRetired;
        assert!(!super::super::announced(&f, start, start + 64, event));
        assert!(f.marked());
        assert_eq!(f.write_all(), Wrote { bytes: 64, cut: 0 });
        assert_eq!(card[63].load(Relaxed), 7);
        assert_eq!(card[64].load(Relaxed), CARD);
    }

    /// Several announcements in one block: their own bytes each, and a block
    /// marked whole beside its parts is written once.
    #[test]
    fn announcements_in_one_block_keep_the_bytes_between_them() {
        let title = bytes(WORD, |_| 7);
        let card = bytes(WORD, |_| CARD);
        let f: Feeder = feeder(&title, &card, &[], take);
        announce(&f, 0, 4);
        announce(&f, 12, 16);
        announce(&f, 256, 512);
        announce(&f, 300, 304);
        assert_eq!(f.write_all(), Wrote { bytes: 264, cut: 0 });
        for i in 0..WORD {
            let want = if i < 4 || (12..16).contains(&i) || (256..512).contains(&i) {
                7
            } else {
                CARD
            };
            assert_eq!(card[i].load(Relaxed), want, "byte {i}");
        }
    }

    /// An announcement is cut to the heap; one outside of it marks nothing.
    #[test]
    fn an_announcement_is_cut_to_the_heap() {
        let title = bytes(WORD, |_| 7);
        let card = bytes(WORD, |_| CARD);
        let f: Feeder = feeder(&title, &card, &[], take);
        assert_eq!(f.announce(f.start - 100, f.start), 0);
        assert_eq!(f.announce(f.end, f.end + 100), 0);
        assert!(!f.marked());
        assert_eq!(f.announce(f.start - 100, f.end + 100), WORD);
        assert_eq!(
            f.write_all(),
            Wrote {
                bytes: WORD,
                cut: 0
            }
        );
    }

    /// Each thread is a title thread and a submission in one: it writes title
    /// memory, announces it, flushes, and finds its bytes on the card at once,
    /// whoever of the others or of the writing threads took its marks. The
    /// threads' places lie in shared words, so that their marks meet.
    #[test]
    fn what_was_announced_before_a_flush_is_on_the_card_after_it() {
        const THREADS: usize = 6;
        let len = 4 * WORD;
        let title = bytes(len, |_| 0);
        let card = bytes(len, |_| 0);
        let f: Feeder = feeder(&title, &card, &[], take_slowly);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Relaxed) {
                        f.look();
                    }
                });
            }
            let threads: Vec<_> = (0..THREADS)
                .map(|t| {
                    let (f, title, card) = (&f, &title, &card);
                    s.spawn(move || {
                        for round in 0..400usize {
                            // 40 bytes in a block shared by all, in one of four words.
                            let at = (round % 4) * WORD + (round % 3) * BLOCK + t * 40;
                            let value = (round % 255) as u8 + 1;
                            store(title, at, at + 40, value);
                            announce(f, at, at + 40);
                            f.flush();
                            if let Some(i) = first_not(card, at, at + 40, value) {
                                return Some((t, round, i));
                            }
                        }
                        None
                    })
                })
                .collect();
            let missed: Vec<_> = threads
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect();
            stop.store(true, Relaxed);
            assert_eq!(
                missed,
                [],
                "(thread, round, byte) not on the card after its flush"
            );
        });
    }

    /// Writers race over overlapping ranges, announcing what they wrote while
    /// it is being written; once all is announced and flushed the card has
    /// title memory's bytes everywhere: no older read landed after a newer.
    #[test]
    fn the_last_bytes_win() {
        let len = REGION + WORD;
        let title = bytes(len, |_| 0);
        let card = bytes(len, |_| 0);
        let f: Feeder = feeder(&title, &card, &[], take_slowly);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Relaxed) {
                        f.look();
                    }
                });
            }
            for round in 0..40u64 {
                std::thread::scope(|w| {
                    for t in 0..4u64 {
                        let (f, title) = (&f, &title);
                        w.spawn(move || {
                            let mut x = 0x9E37_79B9u64 ^ (round << 8) ^ (t + 1);
                            for i in 0..100u64 {
                                x ^= x << 13;
                                x ^= x >> 7;
                                x ^= x << 17;
                                // Over the end of a region, so that all meet.
                                let from = REGION - 8192 + x as usize % 12_000;
                                let to = from + 1 + (x >> 32) as usize % 4000;
                                store(title, from, to, (t * 31 + i + round) as u8);
                                announce(f, from, to);
                            }
                        });
                    }
                });
                f.flush();
                let wrong = (0..len).find(|&i| card[i].load(Relaxed) != title[i].load(Relaxed));
                if wrong.is_some() {
                    stop.store(true, Relaxed);
                }
                assert_eq!(wrong, None, "the first byte that differs, round {round}");
            }
            stop.store(true, Relaxed);
        });
    }

    /// The card's own ranges stay as the card left them, whatever is announced
    /// over them.
    #[test]
    fn the_cards_own_ranges_are_never_written() {
        let len = 4 * WORD;
        let title = bytes(len, |_| 7);
        let card = bytes(len, |_| CARD);
        // Inside a block, over a block's end, over a word's end.
        let own = [(100, 200), (1000, 1100), (WORD - 40, WORD + 40)];
        let f: Feeder = feeder(&title, &card, &own, take);
        announce(&f, 0, len);
        assert_eq!(
            f.write_all(),
            Wrote {
                bytes: 65_256,
                cut: 280
            }
        );
        for i in 0..len {
            let want = if own.iter().any(|&(a, b)| (a..b).contains(&i)) {
                CARD
            } else {
                7
            };
            assert_eq!(card[i].load(Relaxed), want, "byte {i}");
        }
    }

    /// A change of the card's own ranges: what was announced before it goes by
    /// the ranges before it, what is announced after by those after.
    #[test]
    fn an_announcement_goes_by_the_cards_ranges_of_its_time() {
        let title = bytes(WORD, |_| 7);
        let card = bytes(WORD, |_| CARD);
        let f: Feeder = feeder(&title, &card, &[(0, 256)], take);
        let at = |i: usize| card[i].load(Relaxed);
        let range = |a: usize, b: usize| (f.start + a, f.start + b);

        // Refused in the card's range, also once that is no longer the card's;
        // taken in what becomes the card's after it.
        announce(&f, 0, 512);
        f.own(&[range(256, 512)]);
        assert_eq!((at(0), at(255), at(256), at(511)), (CARD, CARD, 7, 7));
        f.flush();
        assert_eq!((at(0), at(255)), (CARD, CARD));

        // From then on the other way round.
        card[256].store(CARD, Relaxed);
        announce(&f, 0, 512);
        f.flush();
        assert_eq!((at(0), at(255), at(256)), (7, 7, CARD));
    }

    std::thread_local! {
        /// What [`take_then`] does once, behind the first bytes it takes.
        static THEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// As [`take`], with [`THEN`] behind it: a step of another thread's at a
    /// known place of a pass, with no thread and no waiting.
    fn take_then(src: usize, dst: *mut u8, len: usize) {
        take(src, dst, len);
        if let Some(then) = THEN.take() {
            then();
        }
    }

    /// An announcement between the pass over its region and the new ranges, in
    /// what becomes the card's: the bytes announced before the change are on the
    /// card, those announced in between stay out of the card's range, and beside
    /// it they are written.
    #[test]
    fn an_announcement_during_a_change_of_the_cards_ranges_writes_none_of_the_new() {
        let len = REGION + BLOCK;
        let title = Arc::new(bytes(len, |_| 1));
        let card = bytes(len, |_| CARD);
        let f: Arc<Feeder> = Arc::new(feeder(&title, &card, &[], take_then));
        announce(&f, 0, 2 * BLOCK);
        announce(&f, REGION, REGION + BLOCK);
        // Behind the first region's bytes comes the second's: the hook is set
        // again there, so it runs once the first region is passed.
        let between = {
            let (f, title) = (f.clone(), title.clone());
            move || {
                store(&title, 0, 2 * BLOCK, 2);
                announce(&f, 0, 2 * BLOCK);
            }
        };
        THEN.set(Some(Box::new(move || THEN.set(Some(Box::new(between))))));
        f.own(&[(f.start + BLOCK, f.start + 2 * BLOCK)]);
        assert!(THEN.take().is_none(), "nothing was announced in between");
        assert_eq!(first_not(&card, 0, 2 * BLOCK, 1), None, "announced before the change");
        assert!(f.marked(), "the announcement in between came after its region");

        // The card's own bytes, which title memory does not hold.
        store(&card, BLOCK, 2 * BLOCK, CARD);
        f.flush();
        assert_eq!(first_not(&card, 0, BLOCK, 2), None, "beside the card's range");
        assert_eq!(first_not(&card, BLOCK, 2 * BLOCK, CARD), None, "in the card's range");
    }

    /// The card's ranges told again as they are (at each flip) leave what is
    /// marked to the writers; a change writes it first.
    #[test]
    fn the_same_cards_ranges_again_write_nothing() {
        let title = bytes(WORD, |_| 7);
        let card = bytes(WORD, |_| CARD);
        let f: Feeder = feeder(&title, &card, &[(0, 256)], take);
        let at = |i: usize| card[i].load(Relaxed);
        announce(&f, 256, 512);
        f.own(&[(f.start, f.start + 256)]);
        assert_eq!((at(256), at(511)), (CARD, CARD), "the same ranges wrote");
        assert!(f.marked());
        f.own(&[(f.start, f.start + 128)]);
        assert_eq!(
            (at(256), at(511)),
            (7, 7),
            "a change of the ranges did not write"
        );
        assert!(!f.marked());
    }

    /// Announcements and writers race with changes that make a range the
    /// card's: once a change is back, nothing is written there until the next.
    #[test]
    fn no_write_lands_in_a_range_while_the_card_owns_it() {
        let len = 3 * WORD;
        let title = bytes(len, |_| 7);
        let card = bytes(len, |_| 0);
        let f: Feeder = feeder(&title, &card, &[], take_slowly);
        // Over a block's and a word's end.
        let (from, to) = (WORD - 300, WORD + 300);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for t in 0..4 {
                let (f, stop) = (&f, &stop);
                s.spawn(move || {
                    while !stop.load(Relaxed) {
                        announce(f, 128, len - 8);
                        if t < 2 {
                            f.look();
                        }
                    }
                });
            }
            let mut landed = None;
            for _ in 0..100 {
                f.own(&[(f.start + from, f.start + to)]);
                // The card's own bytes, which title memory does not hold.
                for byte in &card[from..to] {
                    byte.store(CARD, Relaxed);
                }
                for _ in 0..20 {
                    std::thread::yield_now();
                    landed = landed.or(first_not(&card, from, to, CARD));
                }
                f.own(&[]);
            }
            stop.store(true, Relaxed);
            assert_eq!(landed, None, "a byte written in a range the card owns");
        });
    }

    /// Title bytes go through the mapping of a real GPU upload heap, and the
    /// card reads them in the submission behind each flush. What the card wrote
    /// in a range of its own stays, whatever is announced over it.
    #[test]
    #[ignore = "requires hardware D3D12 GPU upload heaps and LARP_D3D12_DEBUG=1; run in isolation"]
    fn the_card_reads_what_a_flush_wrote_into_a_gpu_upload_heap() {
        the_card_reads_what_a_flush_wrote(crate::host::CardMapping::GpuUpload);
    }

    /// The same through a heap of NVAPI's CPU-visible memory, whatever the
    /// host's own way is.
    #[test]
    #[ignore = "requires an NVIDIA card with a BAR1 over 256 MiB and LARP_D3D12_DEBUG=1; run in isolation"]
    fn the_card_reads_what_a_flush_wrote_into_a_cvv_heap() {
        the_card_reads_what_a_flush_wrote(crate::host::CardMapping::Cvv);
    }

    fn the_card_reads_what_a_flush_wrote(kind: crate::host::CardMapping) {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let host = crate::host::host().expect("a D3D12 host");
        static MESSAGE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
        let layer = crate::barriers::scope_hardware_test::Callback::listen(host, &MESSAGE)
            .expect("LARP_D3D12_DEBUG=1 with Windows Graphics Tools installed");
        let device = &host.device;
        let len = REGION + 2 * WORD;
        // (`_heap` holds the buffer's memory, counted as the card's.)
        let counted = || {
            crate::hostmem::now().pools[crate::hostmem::Pool::FedHeap as usize][crate::hostmem::Place::Card as usize]
        };
        let before = counted();
        let (fed, _heap, at) = crate::shadow::fed_mapped(host, len as u64, kind).expect("a mapped heap of the card's memory");
        assert!(counted() - before >= len as u64, "counted in the card's memory");
        // SAFETY (this block and those below): plain calls on live objects of
        // this test's own, which outlive the runs it waits for.
        let (queue, allocator, fence) = unsafe {
            let direct = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            (
                device.CreateCommandQueue::<ID3D12CommandQueue>(&direct).unwrap(),
                device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap(),
                device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).unwrap(),
            )
        };
        let buffer = |kind, state| {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: len as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
            let made = made.unwrap();
            let mut at = std::ptr::null_mut();
            unsafe { made.Map(0, None, Some(&mut at)) }.unwrap();
            (made, at.cast::<u8>())
        };
        let (landed, landed_at) = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let (own, own_at) = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        unsafe { own_at.write_bytes(CARD, len) };
        let mut value = 0;
        // One submission that copies bytes `[from, to)`, waited for.
        let mut copy = |to_buffer: &ID3D12Resource, from_buffer: &ID3D12Resource, from: usize, to: usize| unsafe {
            allocator.Reset().unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.CopyBufferRegion(to_buffer, from as u64, from_buffer, from as u64, (to - from) as u64);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).unwrap())]);
            value += 1;
            queue.Signal(&fence, value).unwrap();
            fence.SetEventOnCompletion(value, Default::default()).unwrap(); // a null event waits here
        };

        let title = bytes(len, |_| 0);
        let start = title.as_ptr() as usize;
        take(start, at.as_ptr(), len);
        store_fence();
        // Over a word's end, in the first region.
        let (a, b) = (WORD - 40, WORD + 40);
        let f: Feeder = Feeder::new(start, start + len, at.as_ptr(), vec![(start + a, start + b)], take);
        copy(&fed, &own, a, b);
        for round in 1..=8u8 {
            store(&title, 0, len, round);
            // Whole words, a part of a block, and the region's end.
            announce(&f, 0, 3 * WORD);
            announce(&f, 5 * WORD + 12, 5 * WORD + 100);
            announce(&f, REGION - 4, len);
            f.flush();
            copy(&landed, &fed, 0, len);
            let seen = unsafe { std::slice::from_raw_parts(landed_at, len) };
            for (i, &byte) in seen.iter().enumerate() {
                let announced = i < 3 * WORD || (5 * WORD + 12..5 * WORD + 100).contains(&i) || i >= REGION - 4;
                let want = if (a..b).contains(&i) {
                    CARD
                } else if announced {
                    round
                } else {
                    0
                };
                assert_eq!(byte, want, "byte {i}, round {round}");
            }
        }
        layer.assert_clean();
    }
}
