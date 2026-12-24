//! `LARP_UPLOAD_OFF_LOCK=1`: the full snapshot at a write lock's close is
//! read from title memory with [`OWNED_SENDS`] let go.
//!
//! In one section of the lock such a close cuts a piece of upload memory of
//! its own, queues it as an upload and notes a flight ([`Flights::begin`]).
//! Then it reads title memory into the piece, and ends the flight in a second
//! short section ([`Flight`]). Other closes, first uploads and the cuts of
//! upload memory go on in between.
//!
//! What the single section gave, and what gives it now:
//!
//! - A later upload holds later bytes. The queue's order is still the order
//!   of the sections, and a close reads title memory only after it has queued.
//!   So the last upload queued for a byte was read after the last write whose
//!   close is queued.
//! - Two closes of one copy do not overlap. A close first waits for the
//!   flight of its copy ([`copy_free`]), so an older upload cannot go on
//!   reading bytes that belong to a later close. No two closes write one piece
//!   either: a full close ends the piece the windowed closes share, and these
//!   stay under the lock.
//! - The card never reads a piece that is still written. The submission takes
//!   the queue and then waits for the flights that began before that
//!   ([`super::owned_sends`]). Until then the piece's arena counts it as
//!   waiting, so it is not cut again.
//! - A copy with a mirror (`LARP_DIRTY_UPLOAD`, `crate::dirty_upload`) stays
//!   under the lock. Its closes hold the mirror from the read to the queue, and
//!   the mirror takes the result of a full read at once as the base of the next
//!   difference.
//! - A windowed close needs a whole snapshot ahead of it that was read well.
//!   `upload_ready` is false until the flight ends, and then says how it went.

use super::*;
use std::sync::Condvar;

/// A shorter copy stays under the lock: it is done in about the time that the
/// second section takes.
const LEAST: u64 = 16 << 10;

/// A flight has ended. Waited on with [`OWNED_SENDS`].
static ENDED: Condvar = Condvar::new();

#[cfg(test)]
thread_local! {
    /// The switch as a test wants it on its thread.
    static TEST_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn on() -> bool {
    #[cfg(test)]
    if TEST_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_UPLOAD_OFF_LOCK"))
}

/// Whether a full snapshot of `len` bytes for `why` is read off the lock.
/// Not a copy with a mirror, nor a copy's first upload, which has to be whole when the table shows the
/// copy, and not a readback object's, which is not read from title memory.
/// With the deep checks the hash of an upload has to be noted in the queue's
/// order.
pub(super) fn takes(shadow: &Shadow, why: Upload) -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::copystat::deep_checks() {
        return false;
    }
    on() && fits(shadow.len, why, shadow.readback.is_some(), shadow.mirror.is_some())
}

fn fits(len: u64, why: Upload, readback: bool, mirror: bool) -> bool {
    len >= LEAST && matches!(why, Upload::Written) && !readback && !mirror
}

/// The snapshots being read off the lock, kept under it.
pub(super) struct Flights {
    /// The number of the next flight.
    next: u64,
    /// The flights under way, by number and copy (its address): as many as
    /// threads close at once.
    open: Vec<(u64, usize)>,
    counts: Counts,
}

/// Since the start: flights and their bytes, the submissions that waited for
/// one, and for how long.
#[derive(Clone, Copy, Default)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code, reason = "reported by diagnostics builds"))]
pub(crate) struct Counts {
    pub(crate) flights: u64,
    pub(crate) bytes: u64,
    pub(crate) waits: u64,
    pub(crate) waited_us: u64,
}

impl Flights {
    pub(super) const fn new() -> Self {
        Self { next: 0, open: Vec::new(), counts: Counts { flights: 0, bytes: 0, waits: 0, waited_us: 0 } }
    }

    fn begin(&mut self, copy: usize, bytes: u64) -> u64 {
        let id = self.next;
        self.next += 1;
        self.open.push((id, copy));
        self.counts.flights += 1;
        self.counts.bytes += bytes;
        id
    }

    fn end(&mut self, id: u64) {
        self.open.retain(|&(open, _)| open != id);
    }

    /// Whether every flight begun before the one numbered `next` has ended.
    fn ended_before(&self, next: u64) -> bool {
        self.open.iter().all(|&(open, _)| open >= next)
    }

    fn free(&self, copy: usize) -> bool {
        self.open.iter().all(|&(_, of)| of != copy)
    }
}

/// One snapshot under way. Its end is noted when it is dropped, so a panic
/// in between leaves no submission waiting.
struct Flight<'a> {
    id: u64,
    whole: bool,
    shadow: &'a Shadow,
    /// Keeps the mapping that is written.
    _upload: ID3D12Resource,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
        self.shadow.upload_ready.store(self.whole, Ordering::Release);
        sends.flights.end(self.id);
        drop(sends);
        ENDED.notify_all();
    }
}

/// A full close of `shadow`, none of whose flights is under way
/// ([`copy_free`]), with its `piece` cut in the section `sends`: queues it,
/// lets the lock go and reads title memory.
pub(super) fn upload(
    mut sends: std::sync::MutexGuard<'static, Sends>,
    piece: crate::staging::Piece,
    shadow: &Arc<Shadow>,
) {
    let len = shadow.len;
    let crate::staging::Piece { buffer: upload, offset, data, arena } = piece;
    // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
    shadow.upload_ready.store(false, Ordering::Release);
    let mut flight = Flight {
        id: sends.flights.begin(Arc::as_ptr(shadow) as usize, len),
        whole: false,
        shadow,
        _upload: upload.clone(),
    };
    push_full(&mut sends, shadow, upload, offset, arena);
    drop(sends);
    // SAFETY: the mapping of a piece of `len` bytes at least, kept by the
    // flight. The piece was cut for this call alone. Its arena is not cut
    // there again, nor a buffer of its own let go, before a submission has
    // taken the upload, and that waits for the flight's end (owned_sends).
    let into = unsafe { std::slice::from_raw_parts_mut(data, len as usize) };
    flight.whole = crate::host::read_title(shadow.start as *const u8, into);
    if !flight.whole {
        into.fill(0);
    }
    // Counted off the lock too: nothing goes by the order of the counts.
    match &shadow.uploaded {
        Some(object) => crate::bufobj::sent(object, sent_for(Upload::Written), into),
        None => count_taken(Upload::Written, len),
    }
    #[cfg(feature = "diagnostics")]
    FULL_CLOSES.fetch_add(1, Ordering::Relaxed);
    // The piece is the submission's from here.
    drop(flight);
}

/// Waits until every flight that began before now has ended. The lock is
/// let go meanwhile, so more uploads may be queued: those are not the
/// caller's, who has taken the queue already.
pub(super) fn wait(sends: std::sync::MutexGuard<'static, Sends>) -> std::sync::MutexGuard<'static, Sends> {
    let next = sends.flights.next;
    if sends.flights.ended_before(next) {
        return sends;
    }
    let from = std::time::Instant::now();
    let mut sends = until(sends, |flights| flights.ended_before(next));
    sends.flights.counts.waits += 1;
    sends.flights.counts.waited_us += from.elapsed().as_micros() as u64;
    sends
}

/// Waits until no flight of `shadow` is under way, for another upload of it.
pub(super) fn copy_free(
    sends: std::sync::MutexGuard<'static, Sends>,
    shadow: &Arc<Shadow>,
) -> std::sync::MutexGuard<'static, Sends> {
    let copy = Arc::as_ptr(shadow) as usize;
    until(sends, |flights| flights.free(copy))
}

/// A flight ends without waiting for anything but the lock, which is let go
/// here, so neither wait can be part of a circle.
fn until(
    mut sends: std::sync::MutexGuard<'static, Sends>,
    done: impl Fn(&Flights) -> bool,
) -> std::sync::MutexGuard<'static, Sends> {
    while !done(&sends.flights) {
        let (again, slice) = ENDED
            .wait_timeout(sends, std::time::Duration::from_secs(1))
            .unwrap_or_else(|e| e.into_inner());
        sends = again;
        if slice.timed_out() && !done(&sends.flights) {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    flights = sends.flights.open.len(),
                    "buffer uploads: a thread has waited over 1 s for a copy from title memory \
                     (LARP_UPLOAD_OFF_LOCK; said once)"
                );
            });
        }
    }
    sends
}

/// The counts since the start, `None` with the switch off.
#[cfg(feature = "diagnostics")]
pub(crate) fn counts() -> Option<Counts> {
    on().then(|| OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()).flights.counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_long_closes_of_title_memory_leave_the_lock() {
        assert!(fits(LEAST, Upload::Written, false, false));
        assert!(!fits(LEAST - 1, Upload::Written, false, false));
        assert!(!fits(LEAST, Upload::First, false, false));
        assert!(!fits(LEAST, Upload::Readback, true, false));
        assert!(!fits(LEAST, Upload::Written, true, false));
        assert!(!fits(LEAST, Upload::Written, false, true), "a mirror takes the result under the lock");
    }

    /// Both switches on: a copy with a mirror sends the bytes that changed and no others, also
    /// after an upload that failed, and a copy without one leaves the lock.
    #[test]
    fn with_both_switches_a_mirrored_copy_still_sends_its_exact_ranges() {
        use crate::host::pix_test_support::mock_resource;

        const LEN: usize = 64 << 10;
        let _lock = super::super::pending_and_shed_tests::GLOBAL_SHED_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut memory = vec![0u8; 32 * LEN];
        let staging = {
            let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            let bytes = memory.len() as u64;
            sends.staging.swap_test_arena(mock_resource(), memory.as_mut_ptr(), bytes)
        };
        struct Restore(Option<crate::staging::Staging>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_ON.set(false);
                let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(staging) = self.0.take() {
                    sends.staging = staging;
                }
                if sends.pending.is_none() && sends.sends.is_empty() {
                    OWNED_WAITING.store(false, Ordering::Release);
                }
            }
        }
        let _restore = Restore(Some(staging));
        TEST_ON.set(true);

        let mut title: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        let base = title.as_ptr() as u64;
        let shadow = |mirror| {
            let mut copy = Shadow::new(mock_resource(), std::ptr::null_mut(), 0, base, LEN as u64);
            copy.mirror = mirror;
            Arc::new(copy)
        };
        let (mirrored, plain) = (shadow(Some(crate::dirty_upload::Mirror::default())), shadow(None));
        assert!(takes(&plain, Upload::Written) && !takes(&mirrored, Upload::Written));
        // One close of the copy: the ranges it queued, and the copy's bytes on the card after them.
        let mut card = vec![0xEEu8; LEN];
        let mut close = |copy: &Arc<Shadow>| {
            owned_upload(copy, Upload::Written, None);
            let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            assert!(sends.flights.free(Arc::as_ptr(copy) as usize));
            let mut ranges = Vec::new();
            sends.sends.retain(|s| {
                let mine = Arc::ptr_eq(&s.copy, copy);
                if mine {
                    ranges.push((s.at, s.len));
                    let (at, from, len) = (s.at as usize, s.offset as usize, s.len as usize);
                    // SAFETY: within the test's arena, which nothing writes now.
                    card[at..at + len].copy_from_slice(unsafe {
                        std::slice::from_raw_parts(memory.as_ptr().add(from), len)
                    });
                }
                !mine
            });
            (ranges, copy.upload_ready.load(Ordering::Acquire), card.clone())
        };
        const WHOLE: (u64, u64) = (0, LEN as u64);
        title[7] = 1;
        assert_eq!(close(&plain), (vec![WHOLE], true, title.clone()));
        // Whole at first, until the mirror has its base.
        let mut whole = 0;
        loop {
            title[9] = title[9].wrapping_add(1);
            let (ranges, ready, card) = close(&mirrored);
            assert!(ready && card == title);
            if ranges != [WHOLE] {
                assert_eq!(ranges, [(8, 4)]);
                break;
            }
            whole += 1;
            assert!(whole < 16, "the mirror never took a base");
        }
        title[LEN - 1] ^= 0xFF;
        title[1000] ^= 0xFF;
        assert_eq!(close(&mirrored), (vec![(1000, 4), (LEN as u64 - 4, 4)], true, title.clone()));
        assert_eq!(close(&mirrored).0, [], "nothing changed");
        // An upload that found no memory: the next one is whole again and is a base again.
        no_upload(&mirrored);
        assert!(!mirrored.upload_ready.load(Ordering::Acquire));
        title[2000] ^= 0xFF;
        assert_eq!(close(&mirrored), (vec![WHOLE], true, title.clone()));
        let mut ranges = Vec::new();
        for _ in 0..16 {
            title[3000] ^= 0xFF;
            let (sent, ready, card) = close(&mirrored);
            assert!(ready && card == title);
            ranges = sent;
            if ranges != [WHOLE] {
                break;
            }
        }
        assert_eq!(ranges, [(3000, 4)]);
    }

    #[test]
    fn a_submission_waits_only_for_flights_begun_before_it() {
        let mut flights = Flights::new();
        assert!(flights.ended_before(flights.next));
        let (a, b) = (flights.begin(7, 1), flights.begin(7, 1));
        let taken = flights.next;
        let later = flights.begin(7, 1);
        flights.end(b);
        assert!(!flights.ended_before(taken));
        flights.end(a);
        assert!(flights.ended_before(taken));
        assert!(!flights.ended_before(flights.next));
        flights.end(later);
        assert!(flights.ended_before(flights.next));
    }

    #[test]
    fn a_copy_is_free_when_its_own_flight_has_ended() {
        let mut flights = Flights::new();
        let (a, b) = (flights.begin(1, 1), flights.begin(2, 1));
        assert!(!flights.free(1) && !flights.free(2) && flights.free(3));
        flights.end(a);
        assert!(flights.free(1) && !flights.free(2));
        flights.end(b);
        assert!(flights.free(2));
    }

    /// Two closes of one copy on two threads, each after a write of its own
    /// to title memory, against one submission, on `loom`'s types. The pieces
    /// and title memory are `UnsafeCell`s, so a read of a piece still written
    /// fails the model. The submission has to take, as the last upload it
    /// sees, bytes no older than any close it sees; and after both closes a
    /// final submission leaves the last write of each on the card.
    #[test]
    fn closes_off_the_lock_keep_their_order_under_loom() {
        use loom::cell::UnsafeCell;
        use loom::sync::{Arc, Condvar, Mutex};

        const COPY: usize = 1;
        type Piece = Arc<UnsafeCell<[u8; 2]>>;
        struct Queue {
            flights: Flights,
            queued: Vec<(usize, Piece)>,
        }
        struct Model {
            queue: Mutex<Queue>,
            ended: Condvar,
            ready: AtomicBool,
            // The title's two bytes, each written by one thread.
            title: [loom::sync::atomic::AtomicU8; 2],
        }
        fn close(m: &Model, by: usize) {
            use loom::sync::atomic::Ordering::Relaxed;
            m.title[by].store(1, Relaxed);
            let piece: Piece = Arc::new(UnsafeCell::new([9; 2]));
            let id = {
                let mut q = m.queue.lock().unwrap();
                while !q.flights.free(COPY) {
                    q = m.ended.wait(q).unwrap();
                }
                m.ready.store(false, Ordering::Relaxed);
                q.queued.push((by, piece.clone()));
                q.flights.begin(COPY, 2)
            };
            piece.with_mut(|p| {
                // SAFETY: the model's cell checks that nobody else is in it.
                unsafe { *p = [m.title[0].load(Relaxed), m.title[1].load(Relaxed)] };
            });
            let mut q = m.queue.lock().unwrap();
            m.ready.store(true, Ordering::Relaxed);
            q.flights.end(id);
            drop(q);
            m.ended.notify_all();
        }
        /// The card's bytes after the uploads queued, and whose they were.
        fn submit(m: &Model, card: &mut [u8; 2]) -> Vec<usize> {
            let mut q = m.queue.lock().unwrap();
            let sends = std::mem::take(&mut q.queued);
            let next = q.flights.next;
            while !q.flights.ended_before(next) {
                q = m.ended.wait(q).unwrap();
            }
            drop(q);
            for (_, piece) in &sends {
                // SAFETY: as above.
                *card = piece.with(|p| unsafe { *p });
            }
            sends.into_iter().map(|(by, _)| by).collect()
        }

        let mut model = loom::model::Builder::new();
        model.preemption_bound = Some(3);
        model.check(|| {
            let m = Arc::new(Model {
                queue: Mutex::new(Queue { flights: Flights::new(), queued: Vec::new() }),
                ended: Condvar::new(),
                ready: AtomicBool::new(true),
                title: [const { 0u8 }; 2].map(loom::sync::atomic::AtomicU8::new),
            });
            let closes = [0, 1].map(|by| {
                let m = m.clone();
                loom::thread::spawn(move || close(&m, by))
            });
            let mut card = [0; 2];
            for by in submit(&m, &mut card) {
                assert_eq!(card[by], 1, "the submission saw the close of {by} but not its write");
            }
            for close in closes {
                close.join().unwrap();
            }
            submit(&m, &mut card);
            assert_eq!(card, [1, 1]);
            assert!(m.ready.load(Ordering::Relaxed));
        });
    }

    /// With the real lock: a thread gets past [`wait`] only when the flight
    /// that was under way at its call has ended.
    #[test]
    fn waiting_ends_with_the_flight() {
        use crate::host::pix_test_support::mock_resource;

        let copy = Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0x1000, LEAST);
        let written = AtomicBool::new(false);
        let flight = {
            let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            let id = sends.flights.begin(std::ptr::from_ref(&copy) as usize, LEAST);
            Flight { id, whole: true, shadow: &copy, _upload: mock_resource() }
        };
        std::thread::scope(|threads| {
            let waiter = threads.spawn(|| {
                drop(wait(OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner())));
                written.load(Ordering::Relaxed)
            });
            for _ in 0..100 {
                std::thread::yield_now();
            }
            written.store(true, Ordering::Relaxed);
            drop(flight);
            assert!(waiter.join().unwrap(), "the wait ended before the flight");
        });
        assert!(copy.upload_ready.load(Ordering::Acquire));
    }

    #[test]
    fn a_close_off_the_lock_queues_the_whole_snapshot() {
        use crate::host::pix_test_support::mock_resource;

        let title: Vec<u8> = (0..LEAST).map(|i| (i % 251) as u8 + 1).collect();
        let mut memory = vec![0u8; title.len()];
        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, title.as_ptr() as u64, LEAST));
        let piece = crate::staging::Piece { buffer: mock_resource(), offset: 0, data: memory.as_mut_ptr(), arena: None };
        upload(OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()), piece, &copy);
        let mut sends = wait(OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()));
        let mine = |s: &OwnedSend| Arc::ptr_eq(&s.copy, &copy);
        let queued: Vec<_> = sends.sends.iter().filter(|s| mine(s)).map(|s| (s.at, s.len, s.first_range)).collect();
        sends.sends.retain(|s| !mine(s));
        drop(sends);
        assert_eq!(queued, [(0, LEAST, true)]);
        assert_eq!(memory, title);
        assert!(copy.upload_ready.load(Ordering::Acquire));

        // An unreadable source goes up as zeros and is no base for a window.
        let bad = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0, LEAST));
        let piece = crate::staging::Piece { buffer: mock_resource(), offset: 0, data: memory.as_mut_ptr(), arena: None };
        upload(OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()), piece, &bad);
        OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()).sends.retain(|s| !Arc::ptr_eq(&s.copy, &bad));
        assert!(memory.iter().all(|&b| b == 0));
        assert!(!bad.upload_ready.load(Ordering::Acquire));
    }
}
