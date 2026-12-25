//! Opt-in `LARP_SUBMIT_AHEAD=1`: offloads the title's queue submissions and
//! subsequent queue `Signal`/`Wait` calls onto a dedicated layer thread
//! (`larp-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Ported from `RicerBoy/DropItLikeItsHot` (`1.3 RC4`, GPL-3.0-or-later).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns.
//! - On `larp-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal`, `Wait`, or
//!   forwarded PIX marker with something before it in the line.
//! - On the title's thread again, a queue `Signal`, `Wait` or PIX marker with
//!   nothing before it: nothing is gained by handing it over, and a fence is
//!   set without the worker's wake-up. It keeps its place in the order
//!   ([`call_or_queue`]).
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, queue
//! `Suspend`, blocking `SetEventOnCompletion` with no event handle, and a
//! null-queue `ExecuteCommandLists`. Fences still signal when their flights
//! land after the worker submits them, so title fence waits remain ordered.
//!
//! Disabled automatically when `LARP_GPU_TIMING` is enabled (no late flights).
//! Logs a periodic summary line alongside the frame line ([`line`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 64;

/// Whether `LARP_SUBMIT_AHEAD=1` is active (opt-in, default off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !larp_core::switch::on("LARP_SUBMIT_AHEAD") {
            return false;
        }
        if !crate::host::late() {
            tracing::warn!("submit ahead (LARP_SUBMIT_AHEAD): requires late submission, and LARP_GPU_TIMING is set; off");
            return false;
        }
        tracing::info!(
            "submit ahead (LARP_SUBMIT_AHEAD=1): title queue calls run in order on larp-submit-ahead; \
             ExecuteCommandLists returns once host lists are detached"
        );
        true
    })
}

/// A call queued for `larp-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal` or `Wait`.
    Call(Box<dyn FnOnce() + Send>),
}

/// The calls admitted and not begun, in the title's order.
struct Line<T> {
    queue: VecDeque<(T, Instant)>,
    /// The most calls that wait: the next one waits for room.
    most: usize,
    /// Calls admitted, and calls that have run.
    pushed: u64,
    done: u64,
    /// The call admitted last runs on its own thread ([`Line::alone`]): the
    /// worker begins nothing until it has run.
    here: bool,
}

impl<T> Line<T> {
    const fn new(most: usize) -> Self {
        Line { queue: VecDeque::new(), most, pushed: 0, done: 0, here: false }
    }

    /// Queues `work` if there is room (it is taken then): how many calls wait
    /// with it.
    fn admit(&mut self, work: &mut Option<T>) -> Option<usize> {
        if self.queue.len() >= self.most {
            return None;
        }
        self.queue.push_back((work.take()?, Instant::now()));
        self.pushed += 1;
        Some(self.queue.len())
    }

    /// Admits a call its own thread runs, only with nothing before it: whether
    /// it did. [`RunsHere`] ends it.
    fn alone(&mut self) -> bool {
        let alone = self.pushed == self.done;
        if alone {
            self.pushed += 1;
            self.here = true;
        }
        alone
    }

    /// The call the worker runs next.
    fn next(&mut self) -> Option<(T, Instant)> {
        if self.here { None } else { self.queue.pop_front() }
    }
}

/// Who sleeps on the line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seat {
    /// The worker, with nothing to run.
    Worker,
    /// A title thread, for room in the line or for what it drains.
    Title,
}

/// The two locks a call takes its place under and the sleep on the line, so
/// that the `loom` models run the functions the title's calls run. Lock order:
/// the admission lock, then the line's. The worker takes the line's only.
trait Monitor {
    type Work;

    /// Runs `act` with the admission lock held.
    fn admitted<R>(&self, act: impl FnOnce() -> R) -> R;

    /// Runs `act` on the line, locked.
    fn with<R>(&self, act: impl FnOnce(&mut Line<Self::Work>) -> R) -> R;

    /// Runs `step` on the locked line until it gives something, asleep in
    /// `seat` in between.
    fn wait_for<R>(&self, seat: Seat, step: impl FnMut(&mut Line<Self::Work>) -> Option<R>) -> R;

    /// Wakes all who sleep in `seat`.
    fn wake(&self, seat: Seat);
}

/// Queues `work` behind every call admitted before it and waits for room first
/// (`full` runs, with the line locked, each time there is none): how many calls
/// wait with it. With the admission lock held.
fn queue_up<M: Monitor>(on: &M, work: M::Work, mut full: impl FnMut()) -> usize {
    let mut work = Some(work);
    let waiting = on.wait_for(Seat::Title, |line| {
        let waiting = line.admit(&mut work);
        if waiting.is_none() {
            full();
        }
        waiting
    });
    on.wake(Seat::Worker);
    waiting
}

/// Runs `call` by `run` on this thread if nothing is before it, else has
/// `queue` queue it ([`queue_up`]): whether it ran here. No lock is held while
/// it runs, and what is admitted meanwhile waits for it.
fn call_or_queue<M: Monitor, C>(on: &M, call: C, run: impl FnOnce(C), queue: impl FnOnce(C)) -> bool {
    let left = on.admitted(|| {
        if on.with(Line::alone) {
            return Some(call);
        }
        queue(call);
        None
    });
    let Some(call) = left else {
        return false;
    };
    let _runs = RunsHere(on);
    run(call);
    true
}

/// A call that runs on its own thread ([`Line::alone`]). Dropped, it has run:
/// the worker goes on, and so does who drains.
struct RunsHere<'a, M: Monitor>(&'a M);

impl<M: Monitor> Drop for RunsHere<'_, M> {
    fn drop(&mut self) {
        let waiting = self.0.with(|line| {
            line.here = false;
            line.done += 1;
            !line.queue.is_empty()
        });
        // The worker may have been woken for them and gone back to sleep.
        if waiting {
            self.0.wake(Seat::Worker);
        }
        self.0.wake(Seat::Title);
    }
}

/// The next call for the worker, which sleeps while there is none.
fn take_next<M: Monitor>(on: &M) -> (M::Work, Instant) {
    on.wait_for(Seat::Worker, Line::next)
}

/// The call of [`take_next`] has run.
fn has_run<M: Monitor>(on: &M) {
    on.with(|line| line.done += 1);
    on.wake(Seat::Title);
}

/// Waits until every call admitted so far has run, and keeps later ones out
/// until then. `captured` runs once it is known which those are.
fn settle<M: Monitor>(on: &M, captured: impl FnOnce()) {
    on.admitted(|| {
        let target = on.with(|line| line.pushed);
        captured();
        on.wait_for(Seat::Title, |line| (line.done >= target).then_some(()));
    });
}

static LINE: Mutex<Line<Work>> = Mutex::new(Line::new(MOST_QUEUED));
/// Signalled when work is pushed to [`LINE`].
static GIVEN: Condvar = Condvar::new();
/// Signalled when a call has run (wakes drains and full-queue waiters).
static RAN: Condvar = Condvar::new();
// Queue lock order: ADMISSION -> LINE. The worker takes LINE only.
static ADMISSION: Mutex<()> = Mutex::new(());
thread_local! {
    /// True while this thread runs calls of the line: the `larp-submit-ahead`
    /// worker always, a title thread during [`run_here`]. A drain in such a
    /// call would wait for the call itself.
    static RUNS_CALLS: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line<Work>> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's line: [`ADMISSION`], [`LINE`] and their wake-ups.
struct TitleLine;

impl Monitor for TitleLine {
    type Work = Work;

    fn admitted<R>(&self, act: impl FnOnce() -> R) -> R {
        let waiting = crate::stall::doing(crate::stall::Doing::LineWait, 0);
        let _admission = ADMISSION.lock().unwrap_or_else(|e| e.into_inner());
        drop(waiting);
        act()
    }

    fn with<R>(&self, act: impl FnOnce(&mut Line<Work>) -> R) -> R {
        act(&mut lock())
    }

    fn wait_for<R>(&self, seat: Seat, mut step: impl FnMut(&mut Line<Work>) -> Option<R>) -> R {
        let mut line = lock();
        loop {
            if let Some(value) = step(&mut line) {
                return value;
            }
            let (sleeps_on, idle) = match seat {
                Seat::Worker => (&GIVEN, Some(crate::stall::doing(crate::stall::Doing::Idle, 0))),
                Seat::Title => (&RAN, None),
            };
            line = sleeps_on.wait(line).unwrap_or_else(|e| e.into_inner());
            drop(idle);
        }
    }

    fn wake(&self, seat: Seat) {
        match seat {
            // The worker is the only one who sleeps there.
            Seat::Worker => GIVEN.notify_one(),
            Seat::Title => RAN.notify_all(),
        }
    }
}

#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn has_pending() -> bool {
    let line = lock();
    line.pushed != line.done
}

#[cfg(test)]
pub(crate) fn drain_pending(why: Drain) {
    if RUNS_CALLS.get() {
        return;
    }
    wait_all(why);
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
/// Queue calls with nothing before them, run on the title's thread.
const HERE: usize = LATE + 1;
const N: usize = HERE + 1;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

/// Cache-line-aligned counters owned by one thread. The reporter aggregates
/// them periodically; queue submission and worker threads never write the
/// same counter cache line. Both sides only add to or take a counter in one
/// step, so none is lost between them, and who is still counted is decided
/// under [`REGISTRY`] alone.
#[repr(align(64))]
struct ThreadStats {
    counters: [AtomicU64; N],
}

impl ThreadStats {
    fn new() -> Self {
        Self { counters: std::array::from_fn(|_| AtomicU64::new(0)) }
    }

    /// Moves what was counted since the last time into `total`.
    fn take_into(&self, total: &mut [u64; N]) {
        for (index, (sum, counter)) in total.iter_mut().zip(self.counters.iter()).enumerate() {
            let value = counter.swap(0, Relaxed);
            if index == QUEUED_MOST || index == DELAY_MOST_US {
                *sum = (*sum).max(value);
            } else {
                *sum = sum.saturating_add(value);
            }
        }
    }
}

struct ThreadStatsGuard(Arc<ThreadStats>);

impl std::ops::Deref for ThreadStatsGuard {
    type Target = ThreadStats;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ThreadStatsGuard {
    /// The thread ends: what it counted and nobody has taken stays with the
    /// registry.
    fn drop(&mut self) {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let Registry { running, ended } = &mut *registry;
        self.0.take_into(ended);
        running.retain(|stats| !Arc::ptr_eq(stats, &self.0));
    }
}

/// The counters of the threads that run, and what threads that ended since the
/// last report left.
struct Registry {
    running: Vec<Arc<ThreadStats>>,
    ended: [u64; N],
}

// The registry is touched only on first use by a thread, when it ends and when
// the periodic reporter drains counters, never on each counter update.
static REGISTRY: Mutex<Registry> = Mutex::new(Registry { running: Vec::new(), ended: [0; N] });

thread_local! {
    static THREAD_STATS: ThreadStatsGuard = {
        let stats = Arc::new(ThreadStats::new());
        REGISTRY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .push(Arc::clone(&stats));
        ThreadStatsGuard(stats)
    };
}

fn add(i: usize, n: u64) {
    THREAD_STATS.with(|stats| {
        stats.counters[i].fetch_add(n, Relaxed);
    });
}

fn max(i: usize, n: u64) {
    THREAD_STATS.with(|stats| {
        stats.counters[i].fetch_max(n, Relaxed);
    });
}

/// Collects what all threads counted since the last time, ended ones included.
fn take() -> [u64; N] {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let mut total = std::mem::replace(&mut registry.ended, [0; N]);
    for stats in &registry.running {
        stats.take_into(&mut total);
    }
    total
}

/// Spawns `larp-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("larp-submit-ahead".into()).spawn(worker) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "submit ahead (LARP_SUBMIT_AHEAD): failed to spawn worker thread; running inline");
            false
        }
    })
}

/// Enqueues `work` in FIFO order behind previously queued calls. With
/// [`ADMISSION`] held.
fn push(work: Work) {
    let mut waited = None;
    let waiting = queue_up(&TitleLine, work, || {
        waited.get_or_insert_with(|| {
            add(FULL, 1);
            #[cfg(test)]
            {
                FULL_REACHED_COUNT.fetch_add(1, Relaxed);
                FULL_REACHED.notify_all();
            }
            (Instant::now(), crate::stall::doing(crate::stall::Doing::LineWait, 0))
        });
    });
    if let Some((began, _)) = &waited {
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    max(QUEUED_MOST, waiting as u64);
}

#[cfg(test)]
static FULL_REACHED: Condvar = Condvar::new();
#[cfg(test)]
static FULL_REACHED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Serializes preparation and admission of every queue operation.
fn push_prepared(prepare: impl FnOnce() -> Work) {
    let started = started();
    TitleLine.admitted(|| {
        let work = prepare();
        if started { push(work) } else { run_here(|| run(work)) }
    });
}

/// Detaches a title submission under the same admission lock as queue calls.
pub(crate) fn push_lists(take: impl FnOnce() -> crate::queue::Ahead, began: Instant) {
    push_prepared(|| {
        let ahead = take();
        add(CALLS, 1);
        add(LISTS, ahead.lists() as u64);
        Work::Lists(ahead)
    });
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Gives a queue operation its place behind the calls admitted before it, as
/// [`push_lists`] does a submission. With nothing before it, it runs here.
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    if !started() {
        add(OTHER, 1);
        push_prepared(|| Work::Call(Box::new(call)));
        return;
    }
    let here = call_or_queue(&TitleLine, call, |call| run_here(call), |call| push(Work::Call(Box::new(call))));
    add(if here { HERE } else { OTHER }, 1);
}

/// [`push_call`] for a test that wants the call on the worker with nothing
/// before it, too.
#[cfg(test)]
pub(crate) fn push_to_worker(call: impl FnOnce() + Send + 'static) {
    push_prepared(|| Work::Call(Box::new(call)));
}

/// Runs a call of the line on a title thread.
fn run_here(call: impl FnOnce()) {
    let before = RUNS_CALLS.replace(true);
    call();
    RUNS_CALLS.set(before);
}

/// Waits until every call admitted before this point has run.
/// No-op in a call of the line itself or when the switch is off.
pub(crate) fn drain(why: Drain) {
    if !on() || RUNS_CALLS.get() {
        return;
    }
    wait_all(why);
}

fn wait_all(why: Drain) {
    wait_all_with(why, || {});
}

fn wait_all_with(why: Drain, target_captured: impl FnOnce()) {
    let began = Instant::now();
    let _waiting = crate::stall::doing(crate::stall::Doing::LineWait, why as u64);
    settle(&TitleLine, target_captured);
    add(DRAINS + 2 * why as usize, 1);
    add(
        DRAINS + 2 * why as usize + 1,
        began.elapsed().as_micros() as u64,
    );
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Call(call) => call(),
    }
}

/// Worker loop for `larp-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    RUNS_CALLS.set(true);
    crate::host::frame_thread();
    // Keep the default NORMAL priority until exact-head hardware A/B justifies a boost.
    loop {
        let (work, at) = take_next(&TitleLine);
        let delay = at.elapsed().as_micros() as u64;
        add(RUNS, 1);
        add(DELAY_US, delay);
        max(DELAY_MOST_US, delay);
        if delay > LATE_US {
            add(LATE, 1);
        }
        let began = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work))).is_err() {
            // Mirror the title-thread FFI boundary where unwinding is impossible.
            tracing::error!(
                "submit ahead (LARP_SUBMIT_AHEAD): a queued title call panicked on larp-submit-ahead; aborting"
            );
            std::process::abort();
        }
        add(RUN_US, began.elapsed().as_micros() as u64);
        has_run(&TitleLine);
    }
}

/// Logs per-frame `LARP_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let s = take();
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| {
        (
            per(s[DRAINS + 2 * d as usize]),
            ms(s[DRAINS + 2 * d as usize + 1]),
        )
    };
    let (present, fence, release, other) = (
        drain(Drain::Present),
        drain(Drain::Fence),
        drain(Drain::Release),
        drain(Drain::Other),
    );
    tracing::info!(
        "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
         and {:.1} signals and waits behind them, {:.1} more run at once with nothing before them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
         at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
         {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms running them, begun {:.3} ms after \
         enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
        per(s[CALLS]),
        per(s[LISTS]),
        per(s[OTHER]),
        per(s[HERE]),
        ms(s[TAKE_US]),
        present.1,
        present.0,
        fence.1,
        fence.0,
        release.1,
        release.0,
        other.1,
        other.0,
        ms(s[FULL_US]),
        per(s[FULL]),
        ms(s[RUN_US]),
        s[DELAY_US] as f64 / 1e3 / runs as f64,
        s[DELAY_MOST_US] as f64 / 1e3,
        s[LATE],
        s[QUEUED_MOST],
    );
}

#[cfg(test)]
mod tests {
    use super::{Drain, Work, push_prepared, wait_all};
    use std::sync::{Arc, Mutex};

    #[test]
    fn preparation_reserves_order_before_detaching() {
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let prepared_seen = Arc::clone(&seen);
        let preparing = std::thread::spawn(move || {
            push_prepared(|| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                Work::Call(Box::new(move || {
                    prepared_seen.lock().unwrap().push("submit")
                }))
            });
        });
        entered_rx.recv().unwrap();
        let reserved = matches!(
            super::ADMISSION.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        );
        let trailing_seen = Arc::clone(&seen);
        let trailing = std::thread::spawn(move || {
            super::push_call(move || trailing_seen.lock().unwrap().push("signal"));
        });
        drop(release_tx);
        preparing.join().unwrap();
        trailing.join().unwrap();
        wait_all(Drain::Other);
        assert!(
            reserved,
            "preparation must reserve queue admission before detaching"
        );
        assert_eq!(*seen.lock().unwrap(), vec!["submit", "signal"]);
    }

    #[test]
    fn drain_keeps_admission_reserved_until_prior_work_finishes() {
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let blocked_seen = Arc::clone(&seen);
        super::push_to_worker(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            blocked_seen.lock().unwrap().push("first");
        });
        entered_rx.recv().unwrap();

        let (target_tx, target_rx) = std::sync::mpsc::channel();
        let draining = std::thread::spawn(move || {
            super::wait_all_with(Drain::Other, || target_tx.send(()).unwrap());
        });
        target_rx.recv().unwrap();

        let admission_held = matches!(
            super::ADMISSION.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        );
        let later_seen = Arc::clone(&seen);
        let (later_started_tx, later_started_rx) = std::sync::mpsc::channel();
        let later = std::thread::spawn(move || {
            let _ = later_started_tx.send(());
            super::push_call(move || later_seen.lock().unwrap().push("later"));
        });
        later_started_rx.recv().unwrap();

        drop(release_tx);
        draining.join().unwrap();
        later.join().unwrap();
        wait_all(Drain::Other);

        assert!(
            admission_held,
            "a drain must keep admission closed until its target completes"
        );
        assert_eq!(*seen.lock().unwrap(), vec!["first", "later"]);
    }

    #[test]
    fn stats_are_per_thread_and_collected_after_thread_exit() {
        let _serial = super::test_guard();
        super::wait_all(super::Drain::Other);
        let _ = super::take();
        super::wait_all(super::Drain::Other);
        let empty_drain = super::take();
        assert_eq!(
            empty_drain[super::DRAINS + 2 * super::Drain::Other as usize],
            1
        );
        super::add(super::CALLS, 2);
        super::max(super::QUEUED_MOST, 5);
        std::thread::spawn(|| {
            super::add(super::CALLS, 3);
            super::max(super::QUEUED_MOST, 9);
        })
        .join()
        .unwrap();
        let stats = super::take();
        assert_eq!(stats[super::CALLS], 5);
        assert_eq!(stats[super::QUEUED_MOST], 9);
        let stats = super::take();
        assert_eq!(stats[super::CALLS], 0);
        assert_eq!(stats[super::QUEUED_MOST], 0);
    }

    /// A thread that ends hands its counts over and leaves the registry, also
    /// with the reporter collecting at the same time.
    #[test]
    fn no_count_is_lost_when_threads_end_while_the_reporter_collects() {
        const THREADS: usize = 16;
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let _ = super::take();
        let running = || super::REGISTRY.lock().unwrap().running.len();
        let before = running();
        let ends: Vec<_> = (0..THREADS)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..1000 {
                        super::add(super::LISTS, 1);
                    }
                })
            })
            .collect();
        let mut lists = 0;
        while ends.iter().any(|end| !end.is_finished()) {
            lists += super::take()[super::LISTS];
        }
        for end in ends {
            end.join().unwrap();
        }
        lists += super::take()[super::LISTS];
        assert_eq!(lists, THREADS as u64 * 1000);
        assert!(running() <= before, "an ended thread is still in the registry");
    }

    /// A call with nothing before it runs on the title's thread, at once; one
    /// behind a call that has not run goes to the worker.
    #[test]
    fn a_call_with_nothing_before_it_runs_on_its_own_thread() {
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let _ = super::take();
        let (ran_tx, ran_rx) = std::sync::mpsc::channel();
        let note = |ran: &std::sync::mpsc::Sender<_>| {
            let ran = ran.clone();
            move || ran.send(std::thread::current().id()).unwrap()
        };
        super::push_call(note(&ran_tx));
        assert_eq!(ran_rx.try_recv(), Ok(std::thread::current().id()));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        super::push_to_worker(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();
        super::push_call(note(&ran_tx));
        assert!(ran_rx.try_recv().is_err(), "a call overtook the one before it");
        drop(release_tx);
        wait_all(Drain::Other);
        assert!(ran_rx.try_recv().is_ok_and(|by| by != std::thread::current().id()));
        let stats = super::take();
        assert_eq!((stats[super::HERE], stats[super::OTHER]), (1, 1));
    }

    /// What other threads give the line while a call runs on its own thread
    /// waits for that call, with no lock held meanwhile, and a drain inside the
    /// call does not wait for the call itself.
    #[test]
    fn what_comes_while_a_call_runs_here_waits_for_it() {
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (first, second) = (Arc::clone(&seen), Arc::clone(&seen));
        super::push_call(move || {
            super::drain_pending(Drain::Other);
            std::thread::spawn(move || {
                super::push_to_worker(move || second.lock().unwrap().push("worker"));
            })
            .join()
            .unwrap();
            // The worker was woken for it by now, and may not take it.
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert_eq!(super::lock().queue.len(), 1);
            first.lock().unwrap().push("here");
        });
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), ["here", "worker"]);
    }

    /// Fill the bounded FIFO while its worker is blocked, then admit one more call.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let _serial = super::test_guard();
        wait_all(Drain::Other);
        let _ = super::take();
        let full_before = super::FULL_REACHED_COUNT.load(super::Relaxed);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        super::push_to_worker(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..super::MOST_QUEUED {
            let seen = Arc::clone(&seen);
            super::push_call(move || seen.lock().unwrap().push(i));
        }
        let trailing_seen = Arc::clone(&seen);
        let producer = std::thread::spawn(move || {
            super::push_call(move || trailing_seen.lock().unwrap().push(super::MOST_QUEUED));
            let _line = super::lock();
            super::FULL_REACHED.notify_all();
        });
        {
            let mut line = super::lock();
            while super::FULL_REACHED_COUNT.load(super::Relaxed) == full_before
                && line.queue.len() <= super::MOST_QUEUED
            {
                line = super::FULL_REACHED
                    .wait(line)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        drop(release_tx);
        producer.join().unwrap();
        wait_all(Drain::Other);
        assert_eq!(
            *seen.lock().unwrap(),
            (0..=super::MOST_QUEUED).collect::<Vec<_>>()
        );
        let stats = super::take();
        assert_eq!(stats[super::FULL], 1);
        assert!(stats[super::QUEUED_MOST] <= super::MOST_QUEUED as u64);
    }
}

/// The line under `loom`: the orders the locks and the sleeps allow, up to two
/// preemptions, for the functions the title's calls run ([`Monitor`]). The counters need none: they
/// are handed over under [`REGISTRY`].
#[cfg(test)]
mod loom_tests {
    use super::{Line, Monitor, Seat, call_or_queue, has_run, queue_up, settle, take_next};
    use loom::sync::atomic::{AtomicBool, Ordering};
    use loom::sync::{Arc, Condvar, Mutex};

    /// What the model leaves out, to show that it sees the fault.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Without {
        Nothing,
        /// The worker's look at [`Line::here`].
        Here,
        /// The wake-up of the worker by a call that ran on its own thread.
        WakeAfterHere,
        /// The wake-up of who drains or waits for room.
        WakeTitle,
        /// The admission lock.
        Admission,
    }

    /// One seat's sleeper as [`LoomLine::left_asleep`] sees it. Plain `std`
    /// atomics: the model gets no more orders by them.
    #[derive(Default)]
    struct Sleeper {
        asleep: std::sync::atomic::AtomicBool,
        woken: std::sync::atomic::AtomicBool,
    }

    /// `TitleLine` on `loom`'s types.
    struct LoomLine {
        admission: Mutex<()>,
        line: Mutex<Line<u32>>,
        given: Condvar,
        ran: Condvar,
        without: Without,
        /// The calls the worker was woken for ([`Without::WakeAfterHere`]).
        announced: std::sync::atomic::AtomicU64,
        sleepers: [Sleeper; 2],
    }

    use std::sync::atomic::Ordering::Relaxed;

    impl LoomLine {
        fn new(most: usize, without: Without) -> Self {
            LoomLine {
                admission: Mutex::new(()),
                line: Mutex::new(Line::new(most)),
                given: Condvar::new(),
                ran: Condvar::new(),
                without,
                announced: Default::default(),
                sleepers: Default::default(),
            }
        }

        fn seat(&self, seat: Seat) -> (&Condvar, &Sleeper) {
            match seat {
                Seat::Worker => (&self.given, &self.sleepers[0]),
                Seat::Title => (&self.ran, &self.sleepers[1]),
            }
        }

        /// Whether who has `seat` sleeps, is not woken, and `ready` says of the
        /// line that it need not; it is woken then, so that the model ends
        /// (`loom` cannot unwind threads that sleep in a deadlock). Asked once
        /// nobody else is to wake it.
        fn left_asleep(&self, seat: Seat, ready: impl FnOnce(&mut Line<u32>) -> bool) -> bool {
            let (sleeps_on, sleeper) = self.seat(seat);
            let left = self.with(|line| {
                sleeper.asleep.load(Relaxed) && !sleeper.woken.load(Relaxed) && ready(line)
            });
            if left {
                sleeps_on.notify_all();
            }
            left
        }
    }

    impl Monitor for LoomLine {
        type Work = u32;

        fn admitted<R>(&self, act: impl FnOnce() -> R) -> R {
            let _admission = (self.without != Without::Admission).then(|| self.admission.lock().expect("admission lock"));
            act()
        }

        fn with<R>(&self, act: impl FnOnce(&mut Line<u32>) -> R) -> R {
            act(&mut self.line.lock().expect("line lock"))
        }

        fn wait_for<R>(&self, seat: Seat, mut step: impl FnMut(&mut Line<u32>) -> Option<R>) -> R {
            let (sleeps_on, sleeper) = self.seat(seat);
            let mut line = self.line.lock().expect("line lock");
            loop {
                if self.without == Without::Here && seat == Seat::Worker {
                    line.here = false;
                }
                if let Some(value) = step(&mut line) {
                    return value;
                }
                sleeper.woken.store(false, Relaxed);
                sleeper.asleep.store(true, Relaxed);
                line = sleeps_on.wait(line).expect("line lock");
                sleeper.asleep.store(false, Relaxed);
            }
        }

        fn wake(&self, seat: Seat) {
            match seat {
                Seat::Worker if self.without == Without::WakeAfterHere => {
                    let pushed = self.with(|line| line.pushed);
                    if self.announced.swap(pushed, Relaxed) == pushed {
                        return;
                    }
                }
                Seat::Title if self.without == Without::WakeTitle => return,
                _ => {}
            }
            let (sleeps_on, sleeper) = self.seat(seat);
            sleeps_on.notify_all();
            sleeper.woken.store(true, Relaxed);
        }
    }

    /// The calls that ran, in order.
    #[derive(Default)]
    struct Ran {
        now: Option<u32>,
        ran: Vec<u32>,
        /// A call began before the one before it had ended.
        overlapped: bool,
    }

    /// A call of the line: other threads come between its beginning and its end.
    fn run(ran: &Mutex<Ran>, call: u32) {
        {
            let mut ran = ran.lock().expect("log lock");
            ran.overlapped |= ran.now.replace(call).is_some();
        }
        let mut ran = ran.lock().expect("log lock");
        ran.now = None;
        ran.ran.push(call);
    }

    /// Ends the model's worker.
    const STOP: u32 = 0;

    fn work(line: &LoomLine, ran: &Mutex<Ran>) {
        loop {
            let (call, _) = take_next(line);
            if call != STOP {
                run(ran, call);
            }
            has_run(line);
            if call == STOP {
                return;
            }
        }
    }

    /// `push_prepared`, `detached` run once the lists are the line's.
    fn submit(line: &LoomLine, call: u32, detached: impl FnOnce()) {
        line.admitted(|| {
            detached();
            queue_up(line, call, || {});
        });
    }

    /// `push_call`.
    fn signal(line: &LoomLine, ran: &Mutex<Ran>, call: u32) {
        call_or_queue(line, call, |call| run(ran, call), |call| {
            queue_up(line, call, || {});
        });
    }

    fn check(model: impl Fn() + Sync + Send + 'static) {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(2);
        builder.check(model);
    }

    /// Two title threads, each with a submission and a signal behind it, and
    /// room for `most` calls: every call runs once, none beside another, a
    /// thread's own in their order, and a drain ends with all of the thread's
    /// run.
    fn two_title_threads(most: usize, without: Without) {
        check(move || {
            let line = Arc::new(LoomLine::new(most, without));
            let ran = Arc::new(Mutex::new(Ran::default()));
            let worker = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || work(&line, &ran))
            };
            let other = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || {
                    signal(&line, &ran, 3);
                    submit(&line, 4, || {});
                })
            };
            submit(&line, 1, || {});
            signal(&line, &ran, 2);
            settle(&*line, || {});
            let drained = ran.lock().expect("log lock").ran.clone();
            other.join().expect("the other title thread");
            submit(&line, STOP, || {});
            worker.join().expect("the worker");

            let ran = std::mem::take(&mut *ran.lock().expect("log lock"));
            let after = line.with(|line| (line.pushed, line.done, line.here, line.queue.len()));
            assert!(!ran.overlapped, "two calls ran beside each other");
            let place = |of: &[u32], call| of.iter().position(|&c| c == call);
            assert!(place(&drained, 1).is_some() && place(&drained, 2).is_some(), "a drain left a call behind");
            assert_eq!(ran.ran.len(), 4);
            assert!(place(&ran.ran, 1) < place(&ran.ran, 2), "a signal passed its submission");
            assert!(place(&ran.ran, 3) < place(&ran.ran, 4), "a submission passed the signal before it");
            assert_eq!(after, (5, 5, false, 0));
        });
    }

    #[test]
    fn loom_calls_keep_their_order_and_a_drain_waits_for_them() {
        two_title_threads(1, Without::Nothing);
        two_title_threads(2, Without::Nothing);
    }

    #[test]
    #[should_panic(expected = "two calls ran beside each other")]
    fn loom_sees_a_worker_that_does_not_wait_for_a_call_run_here() {
        two_title_threads(2, Without::Here);
    }

    /// A submission given to the line while another thread's signal runs on
    /// that thread: the worker does not sleep on with it in the line.
    fn a_submission_beside_a_call_run_here(without: Without) {
        check(move || {
            let line = Arc::new(LoomLine::new(2, without));
            let ran = Arc::new(Mutex::new(Ran::default()));
            let worker = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || work(&line, &ran))
            };
            let other = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || signal(&line, &ran, 1))
            };
            submit(&line, 2, || {});
            other.join().expect("the other title thread");
            let left = line.left_asleep(Seat::Worker, |line| !line.queue.is_empty() && !line.here);
            submit(&line, STOP, || {});
            worker.join().expect("the worker");
            assert!(!left, "the worker sleeps on with a call in the line");
        });
    }

    #[test]
    fn loom_the_worker_goes_on_after_a_call_run_here() {
        a_submission_beside_a_call_run_here(Without::Nothing);
    }

    #[test]
    #[should_panic(expected = "the worker sleeps on with a call in the line")]
    fn loom_sees_a_worker_left_asleep_by_a_call_run_here() {
        a_submission_beside_a_call_run_here(Without::WakeAfterHere);
    }

    /// A drain beside a worker that runs what is in the line: it does not sleep
    /// on once that has run.
    fn a_drain_beside_the_worker(without: Without) {
        check(move || {
            let line = Arc::new(LoomLine::new(2, without));
            let ran = Arc::new(Mutex::new(Ran::default()));
            submit(&line, 1, || {});
            submit(&line, STOP, || {});
            let worker = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || work(&line, &ran))
            };
            let drains = {
                let line = Arc::clone(&line);
                loom::thread::spawn(move || settle(&*line, || {}))
            };
            worker.join().expect("the worker");
            let left = line.left_asleep(Seat::Title, |line| line.done == line.pushed);
            drains.join().expect("the drain");
            assert!(!left, "a drain sleeps on with nothing left to run");
        });
    }

    #[test]
    fn loom_a_drain_wakes_once_the_line_has_run() {
        a_drain_beside_the_worker(Without::Nothing);
    }

    #[test]
    #[should_panic(expected = "a drain sleeps on with nothing left to run")]
    fn loom_sees_a_drain_left_asleep() {
        a_drain_beside_the_worker(Without::WakeTitle);
    }

    /// A drain that begins once another thread's lists are taken waits for
    /// their submission, though it is not in the line yet.
    fn a_drain_beside_a_submission(without: Without) {
        check(move || {
            let line = Arc::new(LoomLine::new(2, without));
            let ran = Arc::new(Mutex::new(Ran::default()));
            let detached = Arc::new(AtomicBool::new(false));
            let worker = {
                let (line, ran) = (Arc::clone(&line), Arc::clone(&ran));
                loom::thread::spawn(move || work(&line, &ran))
            };
            let other = {
                let (line, detached) = (Arc::clone(&line), Arc::clone(&detached));
                loom::thread::spawn(move || submit(&line, 1, || detached.store(true, Ordering::Release)))
            };
            let taken = detached.load(Ordering::Acquire);
            settle(&*line, || {});
            let missed = taken && ran.lock().expect("log lock").ran.is_empty();
            other.join().expect("the other title thread");
            submit(&line, STOP, || {});
            worker.join().expect("the worker");
            assert!(!missed, "a drain missed a submission whose lists were taken");
        });
    }

    #[test]
    fn loom_a_drain_waits_for_a_submission_being_admitted() {
        a_drain_beside_a_submission(Without::Nothing);
    }

    #[test]
    #[should_panic(expected = "a drain missed a submission")]
    fn loom_sees_a_drain_without_the_admission_lock() {
        a_drain_beside_a_submission(Without::Admission);
    }
}
