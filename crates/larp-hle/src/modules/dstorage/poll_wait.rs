//! `LARP_DSTORAGE_POLL_WAIT=1`: a low-priority title thread that polls an
//! unfinished status entry without pause waits for it instead.
//!
//! The title asks a status entry again and again until its reads are done. On
//! a processor with few cores, a thread that does so without sleeping takes
//! the time that the workers need to finish the read. After
//! [`POLLS`] pending answers in a row for one entry, such a thread waits in
//! each poll until the entry is written, or [`WAIT_MS`], and then reads it
//! again. The answer is never made up: the poll returns what the entry holds.
//!
//! Only threads at BELOW_NORMAL and LOWEST wait. A thread above may be one of
//! the frame's, which must not stand still here. A thread that sleeps between
//! its polls takes no time from anybody, so it does not wait either
//! ([`SPINS`]). One that begins to sleep ([`PAUSE`]), or polls an entry
//! submitted anew, is counted afresh.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Pending answers in a row before a thread waits.
const POLLS: u32 = 32;
/// [`POLLS`] polls in less than this have no `Sleep` between them: even
/// `Sleep(1)` makes them take about 32 ms, and never less than 16.
const SPINS: Duration = Duration::from_millis(8);
/// A thread that waits and then stays away this long between two polls no
/// longer polls without pause: [`SPINS`] shared among [`POLLS`].
const PAUSE: Duration = Duration::from_micros(250);
/// The longest wait of one poll. Windows may round it up to its timer's tick.
const WAIT_MS: u32 = 1;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::env_switch_enabled("LARP_DSTORAGE_POLL_WAIT"))
}

/// How often each entry of an array was submitted, so that a poll can tell a
/// submission from the one before it at the same entry. Empty while off.
pub(super) struct Submits(Box<[AtomicU32]>);

impl Submits {
    pub(super) fn new(capacity: usize, on: bool) -> Self {
        Submits((0..if on { capacity } else { 0 }).map(|_| AtomicU32::new(0)).collect())
    }

    /// Before entry `index` becomes pending, whose Release store publishes this.
    pub(super) fn begin(&self, index: usize) {
        if let Some(n) = self.0.get(index) {
            n.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn of(&self, index: usize) -> u32 {
        self.0.get(index).map_or(0, |n| n.load(Ordering::Relaxed))
    }
}

/// What is polled: the entry's address, only compared, and which of its
/// submissions.
type Polled = (usize, u32);

/// A thread's pending polls of one submission.
#[derive(Clone, Copy)]
struct Run {
    what: Polled,
    polls: u32,
    /// The time between the polls of the [`POLLS`] being counted.
    away: Duration,
    /// When the last poll went back to the title. The time a poll itself
    /// takes, its wait above all, is none of the title's.
    left: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Return,
    /// [`POLLS`] polls came with pauses between them.
    Sleeps,
    Wait,
}

/// Counts a pending poll of `what`, begun at `now`, in `run`.
fn pending(run: &mut Option<Run>, what: Polled, now: Instant) -> Next {
    let afresh = Run { what, polls: 1, away: Duration::ZERO, left: now };
    let Some(run) = run.as_mut().filter(|run| run.what == what) else {
        *run = Some(afresh);
        return Next::Return;
    };
    let gap = now.saturating_duration_since(run.left);
    run.left = now;
    if run.polls >= POLLS {
        if gap < PAUSE {
            return Next::Wait;
        }
        *run = afresh;
        return Next::Return;
    }
    run.polls += 1;
    run.away += gap;
    if run.polls < POLLS {
        return Next::Return;
    }
    if run.away < SPINS {
        return Next::Wait;
    }
    *run = afresh;
    Next::Sleeps
}

fn may_wait(priority: i32) -> bool {
    use windows_sys::Win32::System::Threading::{THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST};
    matches!(priority, THREAD_PRIORITY_BELOW_NORMAL | THREAD_PRIORITY_LOWEST)
}

/// The title polled `entry`, the one at `index` of `submits`' array, and got
/// `result`. Whether the thread waited, and the entry has to be read again.
pub(super) fn polled(entry: &AtomicI32, submits: &Submits, index: usize, result: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, WaitOnAddress};
    thread_local! {
        static RUN: Cell<Option<Run>> = const { Cell::new(None) };
    }
    if result != super::E_PENDING {
        RUN.set(None);
        return false;
    }
    let mut run = RUN.get();
    let what = (std::ptr::from_ref(entry) as usize, submits.of(index));
    let next = pending(&mut run, what, Instant::now());
    RUN.set(run);
    if next == Next::Return {
        return false;
    }
    // SAFETY: the pseudo handle of the calling thread is always valid.
    let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
    if !may_wait(priority) {
        return false;
    }
    if next == Next::Sleeps {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(priority, "dstorage: a title thread sleeps between its polls of a status, so it is not held (LARP_DSTORAGE_POLL_WAIT; said once)");
        });
        return false;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(priority, "dstorage: a title thread polls a status without pause; it waits up to {WAIT_MS} ms in each poll (LARP_DSTORAGE_POLL_WAIT; said once)");
    });
    let unfinished = super::E_PENDING;
    // SAFETY: both point to four live bytes for the whole call: the entry is
    // the caller's, the other is a local. The wait only compares them.
    unsafe {
        WaitOnAddress(entry.as_ptr().cast(), (&raw const unfinished).cast(), size_of::<i32>(), WAIT_MS);
    }
    RUN.set(run.map(|run| Run { left: Instant::now(), ..run }));
    true
}

/// Writes a finished entry and wakes the threads that wait for it.
pub(super) fn finish(entry: &AtomicI32, result: i32) {
    // Release: pairs with the Acquire load of a poll, whose thread then reads
    // what the reads before this entry wrote.
    entry.store(result, Ordering::Release);
    if on() {
        wake(entry);
    }
}

fn wake(entry: &AtomicI32) {
    // SAFETY: the address is only a key; nothing is read or written there.
    unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll(entry.as_ptr().cast()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::S_OK;

    const E: i32 = super::super::E_PENDING;

    /// The answers to `n` pending polls of `what`, the title away for `gap`
    /// ahead of each. A poll that waits takes `HELD`.
    fn poll(run: &mut Option<Run>, what: Polled, n: u32, clock: &mut Instant, gap: Duration) -> Vec<Next> {
        /// A wait rounded up to a tick of Windows' slow timer.
        const HELD: Duration = Duration::from_millis(16);
        (0..n).map(|_| {
            *clock += gap;
            let next = pending(run, what, *clock);
            if next == Next::Wait {
                *clock += HELD;
                run.as_mut().unwrap().left = *clock;
            }
            next
        }).collect()
    }

    const FAST: Duration = Duration::from_micros(1);
    const SLEEP: Duration = Duration::from_millis(1);

    #[test]
    fn a_thread_waits_from_the_32nd_poll_without_pause() {
        let (mut run, mut clock) = (None, Instant::now());
        assert!(poll(&mut run, (1, 0), 31, &mut clock, FAST).iter().all(|n| *n == Next::Return));
        // Its own waits are no pauses.
        assert!(poll(&mut run, (1, 0), 50, &mut clock, FAST).iter().all(|n| *n == Next::Wait));
        // Another entry starts its own count.
        assert!(poll(&mut run, (2, 0), 31, &mut clock, FAST).iter().all(|n| *n == Next::Return));
        assert_eq!(poll(&mut run, (2, 0), 1, &mut clock, FAST), [Next::Wait]);
        assert_eq!(poll(&mut run, (1, 0), 1, &mut clock, FAST), [Next::Return]);
    }

    #[test]
    fn a_thread_that_sleeps_between_polls_never_waits() {
        let (mut run, mut clock) = (None, Instant::now());
        let got = poll(&mut run, (1, 0), 200, &mut clock, Duration::from_micros(500));
        assert!(!got.contains(&Next::Wait));
        assert!(got.contains(&Next::Sleeps));
        // Once it polls without pause, it waits.
        let got = poll(&mut run, (1, 0), 64, &mut clock, FAST);
        assert_eq!(got.last(), Some(&Next::Wait));
    }

    #[test]
    fn a_thread_that_begins_to_sleep_waits_no_longer() {
        let (mut run, mut clock) = (None, Instant::now());
        assert_eq!(poll(&mut run, (1, 0), 40, &mut clock, FAST).last(), Some(&Next::Wait));
        let got = poll(&mut run, (1, 0), 200, &mut clock, SLEEP);
        assert!(!got.contains(&Next::Wait), "{got:?}");
        assert!(got.contains(&Next::Sleeps));
        assert_eq!(poll(&mut run, (1, 0), 64, &mut clock, FAST).last(), Some(&Next::Wait));
    }

    /// The thread did not see the first submission end, only the entry pending
    /// again.
    #[test]
    fn an_entry_submitted_again_is_counted_afresh() {
        let submits = Submits::new(2, true);
        let (mut run, mut clock) = (None, Instant::now());
        submits.begin(0);
        let first = (1, submits.of(0));
        assert_eq!(poll(&mut run, first, 32, &mut clock, FAST).last(), Some(&Next::Wait));
        submits.begin(1);
        assert_eq!((1, submits.of(0)), first, "another entry's submission is not this one's");
        assert_eq!(poll(&mut run, (1, submits.of(0)), 1, &mut clock, FAST), [Next::Wait]);
        submits.begin(0);
        let again = poll(&mut run, (1, submits.of(0)), 32, &mut clock, FAST);
        assert!(again[..31].iter().all(|n| *n == Next::Return), "{again:?}");
        assert_eq!(again[31], Next::Wait);
        // Off, nothing is kept.
        let off = Submits::new(2, false);
        off.begin(0);
        assert_eq!(off.of(0), 0);
    }

    #[test]
    fn only_low_priorities_wait() {
        let waits: Vec<i32> = [-15, -2, -1, 0, 1, 2, 15].into_iter().filter(|&p| may_wait(p)).collect();
        assert_eq!(waits, [-2, -1]);
    }

    /// With the real calls: a waiting poller sees the written result. The
    /// thread's own priority is lowered, so nothing else is touched. Whatever
    /// goes wrong, the poller is let go before the test fails: a scope waits
    /// for its threads.
    #[test]
    fn a_waiting_poller_sees_the_result() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        /// Only so that a broken poller fails the test instead of hanging it.
        const LONGEST: Duration = Duration::from_secs(60);
        let entry = AtomicI32::new(E);
        let submits = Submits::new(1, true);
        let polls = AtomicU32::new(0);
        let result = std::thread::scope(|threads| {
            let poller = threads.spawn(|| {
                // SAFETY: the calling thread's pseudo handle.
                if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) } == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                loop {
                    let result = entry.load(Ordering::Acquire);
                    let waited = polled(&entry, &submits, 0, result);
                    polls.fetch_add(1, Ordering::Relaxed);
                    if !waited && result != E {
                        return Ok(result);
                    }
                }
            });
            let until = Instant::now() + LONGEST;
            while polls.load(Ordering::Relaxed) < POLLS + 4 && !poller.is_finished() && Instant::now() < until {
                std::thread::yield_now();
            }
            entry.store(S_OK, Ordering::Release);
            wake(&entry);
            poller.join()
        });
        let result = result.expect("the poller does not panic").expect("a thread may lower its own priority");
        assert_eq!(result, S_OK);
        assert!(polls.load(Ordering::Relaxed) >= POLLS + 4, "the poller stood still");
    }
}
