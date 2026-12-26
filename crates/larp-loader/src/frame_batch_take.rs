//! The title's take of a frame batch context, kept from breaking on an empty
//! pool (issue #2989).
//!
//! Each parallel batch of the title's job graph takes a context from a fixed
//! pool (three on the Series S profile). The take pops the pool's lock-free
//! free list and, when the list reads empty, jumps to an `int3`
//! (`0x80000003`, fatal without a debugger): the console's timing never gets
//! there. The runs that reached it so far are under Proton, with fsync and
//! ntsync both off, so no Wine-specific mechanism is named as the cause and
//! the handler is installed wherever the image's code matches the table.
//! The pool is at capacity most seconds of play, and a batch begun in a hitch
//! finds it empty while the contexts held come back within a few milliseconds.
//!
//! The handler here catches that one breakpoint: the take's own test reached
//! it (its address, the free list's empty index in `eax`, and `rsi` as the
//! take sets it before that test), not the take's other jump to the same
//! `int3`. It waits for a context to come back, 1 ms at a time for at most
//! [`WAIT_MOST`], and resumes the take at its test, which reloads the pool and
//! its head. The title's `lock cmpxchg` then decides which take gets the
//! context, so two takes waiting at once cannot both have it. When no context
//! comes back within [`WAIT_MOST`], the breakpoint goes on as it did.

use std::ffi::c_void;
use std::ptr::null_mut;
#[cfg(not(test))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, GetLastError, NTSTATUS, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS, PVECTORED_EXCEPTION_HANDLER,
};

/// How long a take that found the pool empty waits for a context. In play
/// one comes back within a few milliseconds; a context not back by
/// then is not coming, and the breakpoint goes on.
pub const WAIT_MOST: Duration = Duration::from_secs(5);

/// Where the take breaks and how to send it back, as addresses in the
/// mapped image (`larp_game::hooks::FrameBatchTake`).
#[derive(Debug, Clone, Copy)]
pub struct EmptyTake {
    /// The pointer to the pool, and in the pool its free list's head.
    pub pool: usize,
    pub free_head: usize,
    pub free_index: u64,
    pub free_none: u64,
    /// The `int3`, the take's test to resume at, and `rsi` on the way from
    /// that test.
    pub breaks: usize,
    pub retest: usize,
    pub empty_rsi: u64,
}

impl EmptyTake {
    /// Whether a breakpoint at `at` with these registers is the empty
    /// pool's: the head's index in `eax`, `rsi` still the test's.
    ///
    /// The title compares all of `eax` with the empty index; this, and
    /// [`EmptyTake::free`], look only at the index bits (`free_index`). That
    /// is looser on purpose and cannot go wrong: at the `int3` the title's
    /// own `je` has already proved the equality (and `rsi` rules out the
    /// take's other jump there), and while waiting a misread can only cost a
    /// wait, never a wrong take, because the take resumes at its own test and
    /// the title's `lock cmpxchg` decides which take gets a context.
    fn is_empty_take(&self, at: usize, rax: u64, rsi: u64) -> bool {
        // Reported at the int3 or just past it.
        (at == self.breaks || at == self.breaks + 1)
            && rax & self.free_index == self.free_none
            && rsi == self.empty_rsi
    }

    /// Whether the pool's free list holds a context.
    ///
    /// # Safety
    /// `pool` is an aligned (8-byte) readable pointer to the pool's pointer,
    /// holding the pool or null, and a non-null pool is readable at
    /// `free_head` (an aligned u64). The pointer slot is read anew on every
    /// call, as an atomic word with Acquire ordering, so a pool another
    /// thread published is followed with the pool's own writes already
    /// visible; the title makes it once and keeps it.
    unsafe fn free(&self) -> bool {
        // SAFETY: as the contract. The slot is read atomically because the
        // title may publish the pool from another thread, and a plain read of
        // that slot would be a data race. Acquire pairs with the publishing
        // store (and with the head's `lock cmpxchg`), ordering prior writes
        // before the resume.
        unsafe {
            let pool = (*(self.pool as *const AtomicUsize)).load(Ordering::Acquire);
            if pool == 0 {
                return false;
            }
            let Some(head) = pool.checked_add(self.free_head) else {
                return false;
            };
            // SAFETY: as the contract; the head is inside the pool the title
            // keeps committed.
            (*(head as *const AtomicU64)).load(Ordering::Acquire) & self.free_index
                != self.free_none
        }
    }
}

/// Waits while `free` says no context is free, 1 ms at a time, for at most
/// `most`. Returns how long it waited and whether one came back.
fn wait_for_free(mut free: impl FnMut() -> bool, most: Duration) -> (Duration, bool) {
    let start = Instant::now();
    wait_for_free_with(&mut free, most, || start.elapsed(), std::thread::sleep)
}

// Inject the clock and pause so tests can cover wait accounting without sleeping.
fn wait_for_free_with(
    mut free: impl FnMut() -> bool,
    most: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut pause: impl FnMut(Duration),
) -> (Duration, bool) {
    loop {
        if free() {
            return (elapsed(), true);
        }
        let waited = elapsed();
        if waited >= most {
            return (waited, false);
        }
        pause(Duration::from_millis(1));
    }
}

fn record_recovered_wait(longest_us: &AtomicU64, waited: Duration) {
    longest_us.fetch_max(waited.as_micros() as u64, Ordering::Relaxed);
}

/// The take the handler acts for: set before the handler is registered (so
/// the handler never sees half an install), and taken back when the
/// registration fails, so that a later install can try again. Null: none.
static TAKE: AtomicPtr<EmptyTake> = AtomicPtr::new(null_mut());
/// Empty-pool counts are drained by the reporting thread. The longest
/// recovered wait is a process-lifetime high-water mark, never drained: this
/// prevents a report racing the handler from discarding a published duration.
static CAUGHT: AtomicU64 = AtomicU64::new(0);
static TIMED_OUT: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
// Relaxed: this only suppresses duplicate reporter threads; it publishes no data.
#[cfg(not(test))]
static REPORTER_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default, PartialEq, Eq)]
struct Report {
    caught: u64,
    timed_out: u64,
    /// Longest recovered wait observed since process start, in microseconds.
    longest_us: u64,
}

fn take_report_from(
    caught: &AtomicU64,
    timed_out: &AtomicU64,
    longest_us: &AtomicU64,
) -> Option<Report> {
    let report = Report {
        // Acquire the handler's preceding high-water update when this swap
        // observes its Release increment.
        caught: caught.swap(0, Ordering::AcqRel),
        timed_out: timed_out.swap(0, Ordering::Relaxed),
        longest_us: longest_us.load(Ordering::Relaxed),
    };
    (report.caught != 0 || report.timed_out != 0).then_some(report)
}

fn take_report() -> Option<Report> {
    take_report_from(&CAUGHT, &TIMED_OUT, &LONGEST_US)
}

fn report_pending() {
    let Some(report) = take_report() else {
        return;
    };
    if report.caught != 0 {
        tracing::info!(
            "frame batch pool: {} empty takes recovered since the last report, longest recovered wait observed since start {} ms (#2989)",
            report.caught,
            report.longest_us / 1000
        );
    }
    if report.timed_out != 0 {
        tracing::error!(
            "frame batch pool: {} empty takes timed out after {} ms; the title breaks (#2989)",
            report.timed_out,
            WAIT_MOST.as_millis()
        );
    }
}

/// Drains handler counters on a normal thread, where a blocking log sink cannot delay recovery.
#[cfg(not(test))]
fn start_reporter() {
    if REPORTER_STARTED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    if let Err(error) = std::thread::Builder::new()
        .name("frame-batch-pool-report".to_owned())
        .spawn(|| loop {
            report_pending();
            std::thread::sleep(Duration::from_millis(100));
        })
    {
        REPORTER_STARTED.store(false, Ordering::Relaxed);
        tracing::warn!(
            "frame batch pool: reporting thread not started: {error}; recovery continues without periodic summaries"
        );
    }
}

unsafe extern "system" fn on_break(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: passed on as the system gave it.
    unsafe { on_break_within(info, WAIT_MOST) }
}

#[cfg(test)]
fn start_reporter() {
    // Unit tests assert the process-wide counters synchronously; do not spawn
    // the production drain thread that could consume them between assertions.
}

/// The calling thread's last error, put back when the guard is dropped.
///
/// The bounded wait runs between title instructions; preserve last error across
/// the OS sleep. Logging is drained by a separate thread, never by the handler.
pub(crate) struct LastErrorOnExit(pub(crate) u32);

impl Drop for LastErrorOnExit {
    fn drop(&mut self) {
        // SAFETY: restoring the value read when the guard was made, on the
        // thread that made it: the guard is made and dropped on one thread.
        unsafe { SetLastError(self.0) };
    }
}

/// [`on_break`], waiting at most `most`.
///
/// # Safety
/// `info` is an exception being dispatched, as a handler is given it.
unsafe fn on_break_within(info: *mut EXCEPTION_POINTERS, most: Duration) -> i32 {
    // SAFETY: forwards the system's exception pointers and the same bounded wait.
    unsafe { on_break_within_using(info, most, |free, most| wait_for_free(free, most)) }
}

unsafe fn on_break_within_using(
    info: *mut EXCEPTION_POINTERS,
    most: Duration,
    wait: impl FnOnce(&mut dyn FnMut() -> bool, Duration) -> (Duration, bool),
) -> i32 {
    // SAFETY: the system passes the exception being dispatched. The record
    // comes first: an exception that is not a breakpoint never reads the
    // context, the take or the pool.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_BREAKPOINT as NTSTATUS {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let take = TAKE.load(Ordering::Acquire);
    if take.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: a take stored in TAKE is never freed while a handler is
    // registered (`install_with` frees it only when the registration failed).
    let take = unsafe { &*take };
    // SAFETY: the system gives the context of the thread that raised the
    // exception being dispatched.
    let context = unsafe { &mut *(*info).ContextRecord };
    if !take.is_empty_take(record.ExceptionAddress as usize, context.Rax, context.Rsi) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the pool's pointer is in the image and the pool object stays
    // committed (`install`'s contract).
    //
    // The bounded wait runs between title instructions. Preserve the calling
    // thread's last error across it; logging happens on a separate reporter
    // thread and never blocks this exception callback.
    // SAFETY: plain reads and writes of the calling thread's own value.
    let _last_error = unsafe { LastErrorOnExit(GetLastError()) };
    let mut free = || unsafe { take.free() };
    let (waited, came_back) = wait(&mut free, most);
    if !came_back {
        TIMED_OUT.fetch_add(1, Ordering::Relaxed);
        return EXCEPTION_CONTINUE_SEARCH;
    }
    record_recovered_wait(&LONGEST_US, waited);
    CAUGHT.fetch_add(1, Ordering::Release);
    context.Rip = take.retest as u64;
    EXCEPTION_CONTINUE_EXECUTION
}

/// What [`install`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    /// The handler is registered.
    Done,
    /// A handler was registered before; nothing changed.
    AlreadyInstalled,
    /// The system did not register the handler: the take still breaks on an
    /// empty pool. A later install may try again.
    RegistrationFailed,
}

/// Puts the handler in, once.
///
/// # Safety
/// `take` is for the mapped image: `pool` its pointer to the pool, which
/// once made stays committed, `breaks` the take's `int3` and `retest` its
/// test of the head, from which to the `int3` only `rcx` and `rax` change.
pub unsafe fn install(take: EmptyTake) -> Install {
    let result = install_with(take, |handler| {
        // Ahead of the crash report's handler, which reports this breakpoint
        // as a first-chance exception.
        // SAFETY: the handler reads the record and the pool, and changes the
        // context only of the one breakpoint it knows.
        unsafe { AddVectoredExceptionHandler(1, handler) }
    });
    if matches!(result, Install::Done | Install::AlreadyInstalled) {
        start_reporter();
    }
    result
}

/// [`install`] with the registration passed in: `register` registers the
/// handler it is given and returns the system's cookie, null on failure.
///
/// Serialized: the take is published before the system registers the handler,
/// and a registration that fails takes it back. Without the lock, a second
/// install can see the first's speculative pointer and report
/// `AlreadyInstalled` while the first clears `TAKE`, leaving no handler
/// registered at all. The exception path never takes this lock, so a break
/// stays lock-free.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

fn install_with(
    take: EmptyTake,
    register: impl FnOnce(PVECTORED_EXCEPTION_HANDLER) -> *mut c_void,
) -> Install {
    // A lock poisoned by an earlier install that panicked still holds valid
    // state, so it is taken rather than ending this install.
    let _guard = INSTALL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let fresh = Box::into_raw(Box::new(take));
    if TAKE
        .compare_exchange(null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // SAFETY: ours, never stored.
        drop(unsafe { Box::from_raw(fresh) });
        return Install::AlreadyInstalled;
    }
    if register(Some(on_break)).is_null() {
        // No handler was registered, so nothing can be reading it.
        TAKE.store(null_mut(), Ordering::Release);
        // SAFETY: ours, and no longer stored.
        drop(unsafe { Box::from_raw(fresh) });
        return Install::RegistrationFailed;
    }
    Install::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock the tests of the process-wide `TAKE` share: Rust runs tests
    /// in parallel threads, and these ones both start from an empty global.
    /// Resetting it leaks the take rather than freeing it, so a handler an
    /// earlier test registered cannot read a freed box.
    static TEST_TAKE_LOCK: Mutex<()> = Mutex::new(());

    fn serial_take() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_TAKE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        TAKE.store(null_mut(), Ordering::Release);
        guard
    }

    const AT: usize = 0x1_408F_67E7;
    const EMPTY_RSI: u64 = 0xFFFF_FFFF_0000_0000;

    fn take(pool: usize) -> EmptyTake {
        EmptyTake {
            pool,
            free_head: 0x20,
            free_index: 0x1_FFFF,
            free_none: 0x1_FFFE,
            breaks: AT,
            retest: 0x1_408F_6607,
            empty_rsi: EMPTY_RSI,
        }
    }

    #[test]
    fn only_the_empty_pools_breakpoint_is_caught() {
        let t = take(0);
        // The registers of the breakpoint in #2989's runs: an ABA tag above
        // the empty index.
        let rax = 0x513B_0000_0000 | 0x1_FFFE;
        assert!(t.is_empty_take(AT, rax, EMPTY_RSI));
        assert!(
            t.is_empty_take(AT + 1, rax, EMPTY_RSI),
            "reported just past the int3"
        );
        assert!(
            !t.is_empty_take(AT, 0x513B_0000_0002, EMPTY_RSI),
            "a head with a free context"
        );
        assert!(
            !t.is_empty_take(AT, rax, 0),
            "the no-storage jump: a context was already taken"
        );
        assert!(!t.is_empty_take(AT + 2, rax, EMPTY_RSI), "another int3");
        assert!(
            !t.is_empty_take(0x1_4000_1000, rax, EMPTY_RSI),
            "a breakpoint elsewhere"
        );
    }

    #[test]
    fn the_free_list_is_read_as_the_title_keeps_it() {
        // A pool object with its head at +0x20, and the image's pointer to it.
        let mut pool = [0u64; 8];
        let pointer = pool.as_mut_ptr() as usize;
        let t = take(std::ptr::addr_of!(pointer) as usize);
        // SAFETY: index four is inside the live, aligned eight-word pool.
        let head = |value: u64| unsafe { (pointer as *mut u64).add(4).write_volatile(value) };
        head(0x7_0000_0000 | 0x1_FFFE);
        // SAFETY: pointer and pool are live, with an aligned head at +0x20.
        assert!(!unsafe { t.free() }, "empty, whatever the tag");
        head(0x7_0000_0000 | 0x2);
        // SAFETY: pointer and pool are live, with an aligned head at +0x20.
        assert!(unsafe { t.free() }, "context 2 free");
        let none = 0usize;
        // SAFETY: none is a live pointer slot containing the null sentinel.
        assert!(
            !unsafe { take(std::ptr::addr_of!(none) as usize).free() },
            "no pool made yet"
        );
    }

    #[test]
    fn a_free_context_is_taken_without_a_wait() {
        let looks = std::cell::Cell::new(0);
        let (_, came_back) = wait_for_free(
            || {
                looks.set(looks.get() + 1);
                true
            },
            WAIT_MOST,
        );
        assert!(came_back);
        assert_eq!(looks.get(), 1);
    }

    #[test]
    fn a_take_waits_until_a_context_comes_back() {
        let looks = std::cell::Cell::new(0);
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let (waited, came_back) = wait_for_free_with(
            || {
                looks.set(looks.get() + 1);
                looks.get() >= 4
            },
            WAIT_MOST,
            || elapsed.get(),
            |pause| elapsed.set(elapsed.get() + pause),
        );
        assert!(came_back);
        assert_eq!(looks.get(), 4, "back at the fourth look");
        assert_eq!(waited, Duration::from_millis(3));
    }

    #[test]
    fn a_take_no_context_comes_back_for_breaks_after_the_most() {
        let most = Duration::from_millis(20);
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let (waited, came_back) = wait_for_free_with(
            || false,
            most,
            || elapsed.get(),
            |pause| elapsed.set(elapsed.get() + pause),
        );
        assert!(!came_back);
        assert_eq!(waited, most);
    }

    #[test]
    fn recovered_wait_duration_updates_the_high_water_mark() {
        let longest_us = AtomicU64::new(0);
        record_recovered_wait(&longest_us, Duration::from_micros(42_000));
        assert_eq!(longest_us.load(Ordering::Relaxed), 42_000);
        record_recovered_wait(&longest_us, Duration::from_micros(17_000));
        assert_eq!(longest_us.load(Ordering::Relaxed), 42_000);
    }

    #[test]
    fn two_waiters_observing_one_returned_slot_only_one_can_claim_it() {
        let pool: &'static [AtomicU64; 8] = Box::leak(Box::default());
        let pointer: &'static AtomicUsize =
            Box::leak(Box::new(AtomicUsize::new(pool.as_ptr() as usize)));
        let t = take(pointer as *const AtomicUsize as usize);
        const EMPTY: u64 = 0x7_0000_0000 | 0x1_FFFE;
        const AVAILABLE: u64 = 0x7_0000_0000 | 0x2;
        pool[4].store(EMPTY, Ordering::Release);

        let start = std::sync::Barrier::new(3);
        let observed = std::sync::Barrier::new(2);
        let waiting = AtomicUsize::new(0);
        let attempts = AtomicUsize::new(0);
        let wins = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    let first_check = std::cell::Cell::new(true);
                    let (_, came_back) = wait_for_free(
                        || {
                            if first_check.replace(false) {
                                waiting.fetch_add(1, Ordering::Release);
                            }
                            // SAFETY: the test keeps the pool pointer and head alive.
                            unsafe { t.free() }
                        },
                        Duration::from_secs(1),
                    );
                    assert!(came_back, "the returned slot wakes both waiters");
                    // Both waiters observed the same available head before either
                    // performs the title's lock-cmpxchg claim.
                    observed.wait();
                    let won = pool[4]
                        .compare_exchange(AVAILABLE, EMPTY, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok();
                    attempts.fetch_add(1, Ordering::Relaxed);
                    if won {
                        wins.fetch_add(1, Ordering::Relaxed);
                    } else {
                        let (_, another_slot) = wait_for_free(
                            || {
                                // SAFETY: the same live pool is used for this second wait.
                                unsafe { t.free() }
                            },
                            Duration::from_millis(20),
                        );
                        assert!(
                            !another_slot,
                            "the losing waiter cannot claim the same slot"
                        );
                    }
                });
            }

            start.wait();
            while waiting.load(Ordering::Acquire) != 2 {
                std::thread::yield_now();
            }
            pool[4].store(AVAILABLE, Ordering::Release);
        });

        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        assert_eq!(wins.load(Ordering::Relaxed), 1);
        assert_eq!(pool[4].load(Ordering::Acquire), EMPTY);
    }

    /// The handler must leave exactly this last error behind, whatever its wait did.
    const SEEDED_LAST_ERROR: u32 = 0x7A_11_E0;
    const CLOBBERED_LAST_ERROR: u32 = 0xC0_BA_5E;
    static SUBSCRIBER_EVENTS: AtomicUsize = AtomicUsize::new(0);

    /// Counts any event emitted from the handler and changes this thread's last error.
    /// The handler must not invoke this subscriber; reporting belongs to another thread.
    struct ClobberingSubscriber;

    impl tracing::Subscriber for ClobberingSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, _event: &tracing::Event<'_>) {
            SUBSCRIBER_EVENTS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: this thread's own last error, as a log sink writing a file would set it.
            unsafe { SetLastError(CLOBBERED_LAST_ERROR) };
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    /// `on_break` with a fabricated exception: what it returns, the `rip`
    /// it leaves, and the thread's last error it leaves — what the title
    /// resumes with.
    fn break_with(code: NTSTATUS, at: usize, rax: u64, rsi: u64) -> (i32, u64, u32) {
        break_within(code, at, rax, rsi, WAIT_MOST)
    }

    /// [`break_with`], waiting at most `most`. The thread's last error is
    /// seeded to [`SEEDED_LAST_ERROR`]; [`ClobberingSubscriber`] counts events
    /// and changes it, so the test proves the handler does not invoke a subscriber.
    fn break_within(
        code: NTSTATUS,
        at: usize,
        rax: u64,
        rsi: u64,
        most: Duration,
    ) -> (i32, u64, u32) {
        break_within_using(code, at, rax, rsi, most, |free, most| {
            wait_for_free(free, most)
        })
    }

    fn break_within_using(
        code: NTSTATUS,
        at: usize,
        rax: u64,
        rsi: u64,
        most: Duration,
        wait: impl FnOnce(&mut dyn FnMut() -> bool, Duration) -> (Duration, bool),
    ) -> (i32, u64, u32) {
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD};
        // SAFETY: plain data; zero is a valid value for every field used.
        let (mut record, mut context): (EXCEPTION_RECORD, CONTEXT) =
            unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        record.ExceptionCode = code;
        record.ExceptionAddress = at as *mut c_void;
        context.Rax = rax;
        context.Rsi = rsi;
        context.Rip = at as u64;
        let mut info = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context,
        };
        // SAFETY: seeding this thread's own last error, on this thread only.
        unsafe { SetLastError(SEEDED_LAST_ERROR) };
        let subscriber = tracing::subscriber::set_default(ClobberingSubscriber);
        // SAFETY: the record and context live across the call.
        let returned = unsafe { on_break_within_using(&mut info, most, wait) };
        // Read before the subscriber is put back: this is the value the title
        // sees the moment the handler returns, not what a later log line did.
        // SAFETY: plain read of this thread's own value.
        let left = unsafe { GetLastError() };
        drop(subscriber);
        (returned, context.Rip, left)
    }

    /// The registration and the handler, in one test: both use the one
    /// global the handler reads. Held under a lock and started from a fresh
    /// global, because Rust runs tests in parallel threads and `TAKE` is
    /// process-wide (`docs/agents/testing.md`).
    #[test]
    fn a_failed_registration_installs_nothing_and_the_handler_resumes_only_the_empty_take() {
        let _serial = serial_take();
        // These process-wide counters and the test subscriber are serialized
        // by `TEST_TAKE_LOCK` so this test starts from a known state.
        CAUGHT.store(0, Ordering::Relaxed);
        TIMED_OUT.store(0, Ordering::Relaxed);
        LONGEST_US.store(0, Ordering::Relaxed);
        SUBSCRIBER_EVENTS.store(0, Ordering::Relaxed);
        // A pool whose free list holds context 2, and the image's pointer to it.
        let pool: &'static [AtomicU64; 8] = Box::leak(Box::default());
        pool[4].store(0x7_0000_0000 | 0x2, Ordering::Release);
        let pointer: &'static usize = Box::leak(Box::new(pool.as_ptr() as usize));
        let t = take(pointer as *const usize as usize);
        let empty = 0x513B_0000_0000 | 0x1_FFFE;
        let bp = EXCEPTION_BREAKPOINT as NTSTATUS;

        // The system refuses: not installed, the handler does nothing, and a
        // later install may try again.
        assert_eq!(install_with(t, |_| null_mut()), Install::RegistrationFailed);
        assert!(
            TAKE.load(Ordering::Acquire).is_null(),
            "a failed registration keeps no take"
        );
        assert_eq!(
            break_with(bp, AT, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR)
        );

        let mut registered = None;
        assert_eq!(
            install_with(t, |handler| {
                registered = handler;
                std::ptr::dangling_mut::<c_void>()
            }),
            Install::Done
        );
        assert_eq!(
            registered.map(|handler| handler as *const c_void),
            Some(on_break as *const c_void),
            "the handler itself is what is registered"
        );

        // Already in place: nothing is registered a second time. Passing a
        // closure that counts its calls is what proves the check runs before
        // the registration, not after it.
        let mut again = 0;
        assert_eq!(
            install_with(t, |_handler| {
                again += 1;
                std::ptr::dangling_mut::<c_void>()
            }),
            Install::AlreadyInstalled
        );
        assert_eq!(again, 0, "an install already in place registers nothing");

        // Anything but the empty take: the search goes on, rip unchanged, and
        // the seeded last error is still what the thread holds. These paths
        // return before waiting or touching the reporter counters.
        let other = windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION as NTSTATUS;
        assert_eq!(
            break_with(other, AT, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            break_with(bp, AT + 2, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_SEARCH, (AT + 2) as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            break_with(bp, AT, 0x513B_0000_0002, EMPTY_RSI),
            (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            break_with(bp, AT, empty, 0),
            (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR)
        );

        // The empty take with a context free again: resumed at its test.
        assert_eq!(
            break_with(bp, AT, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_EXECUTION, t.retest as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            break_with(bp, AT + 1, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_EXECUTION, t.retest as u64, SEEDED_LAST_ERROR)
        );

        // The pool empty until another thread gives a context back while the
        // handler waits: not resumed before that, and resumed after.
        pool[4].store(empty, Ordering::Release);
        let given_back = std::sync::atomic::AtomicBool::new(false);
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let given_back_ref = &given_back;
            scope.spawn(move || {
                waiting_rx
                    .recv_timeout(WAIT_MOST + Duration::from_secs(1))
                    .expect("the handler observes the empty pool");
                given_back_ref.store(true, Ordering::Release);
                pool[4].store(0x513C_0000_0000 | 0x1, Ordering::Release);
            });
            let wait = |free: &mut dyn FnMut() -> bool, most| {
                let mut signalled = false;
                wait_for_free(
                    || {
                        let available = free();
                        if !available && !signalled {
                            waiting_tx.send(()).unwrap();
                            signalled = true;
                        }
                        available
                    },
                    most,
                )
            };
            assert_eq!(
                break_within_using(bp, AT, empty, EMPTY_RSI, WAIT_MOST, wait),
                (EXCEPTION_CONTINUE_EXECUTION, t.retest as u64, SEEDED_LAST_ERROR)
            );
            assert!(
                given_back.load(Ordering::Acquire),
                "resumed before a context was back"
            );
        });
        let longest = LONGEST_US.load(Ordering::Relaxed);

        // No context comes back in time: the breakpoint goes on to the
        // title's own end, rip unchanged. The timeout is counted for the
        // reporter, and the handler leaves the seeded last error without
        // invoking a subscriber.
        pool[4].store(empty, Ordering::Release);
        let caught = CAUGHT.load(Ordering::Relaxed);
        let timed_out = TIMED_OUT.load(Ordering::Relaxed);
        assert_eq!(
            break_within(bp, AT, empty, EMPTY_RSI, Duration::from_millis(20)),
            (EXCEPTION_CONTINUE_SEARCH, AT as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            CAUGHT.load(Ordering::Relaxed),
            caught,
            "a take that breaks is not counted as caught"
        );
        assert_eq!(
            TIMED_OUT.load(Ordering::Relaxed),
            timed_out + 1,
            "a timed-out take is counted for the reporter"
        );
        assert_eq!(
            LONGEST_US.load(Ordering::Relaxed),
            longest,
            "a take that breaks is not a recovered wait"
        );
        assert_eq!(
            SUBSCRIBER_EVENTS.load(Ordering::Relaxed),
            0,
            "the exception handler never invokes a tracing subscriber"
        );
    }

    /// Installs at once must not leave no handler in place: the take is
    /// published before the registration and taken back when a registration
    /// fails, so an unserialized install can report `AlreadyInstalled` on
    /// another's speculative pointer while that one clears the take.
    #[test]
    fn installs_at_once_register_exactly_one_handler() {
        let _serial = serial_take();
        SUBSCRIBER_EVENTS.store(0, Ordering::Relaxed);
        // A pool whose free list holds context 2, and the image's pointer to it.
        let pool: &'static [AtomicU64; 8] = Box::leak(Box::default());
        pool[4].store(0x7_0000_0000 | 0x2, Ordering::Release);
        let pointer: &'static usize = Box::leak(Box::new(pool.as_ptr() as usize));
        let t = take(pointer as *const usize as usize);
        let registered = std::sync::Arc::new(AtomicUsize::new(0));
        let done = std::sync::Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..6)
            .map(|_| {
                let registered = registered.clone();
                let done = done.clone();
                std::thread::spawn(move || {
                    let got = install_with(t, |handler| {
                        assert_eq!(
                            handler.map(|h| h as *const c_void),
                            Some(on_break as *const c_void),
                            "what is registered is this module's handler"
                        );
                        registered.fetch_add(1, Ordering::Relaxed);
                        std::ptr::dangling_mut::<c_void>()
                    });
                    if got == Install::Done {
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                    got
                })
            })
            .collect();
        let results: Vec<Install> = threads
            .into_iter()
            .map(|thread| thread.join().expect("install threads do not panic"))
            .collect();

        assert_eq!(registered.load(Ordering::Relaxed), 1, "one handler registered");
        assert_eq!(done.load(Ordering::Relaxed), 1, "one install reports Done");
        assert_eq!(
            results
                .iter()
                .filter(|got| *got == &Install::AlreadyInstalled)
                .count(),
            5,
            "the rest find the install already in place"
        );
        assert!(
            !TAKE.load(Ordering::Acquire).is_null(),
            "a take is in place after the racing installs"
        );

        // And the handler that is registered does resume the empty take.
        let empty = 0x513B_0000_0000 | 0x1_FFFE;
        assert_eq!(
            break_with(EXCEPTION_BREAKPOINT as NTSTATUS, AT, empty, EMPTY_RSI),
            (EXCEPTION_CONTINUE_EXECUTION, t.retest as u64, SEEDED_LAST_ERROR)
        );
        assert_eq!(
            SUBSCRIBER_EVENTS.load(Ordering::Relaxed),
            0,
            "the exception handler never invokes a tracing subscriber"
        );
    }

    #[test]
    fn report_counts_are_drained_and_longest_wait_is_monotonic() {
        let _serial = serial_take();
        CAUGHT.store(3, Ordering::Relaxed);
        TIMED_OUT.store(2, Ordering::Relaxed);
        LONGEST_US.store(4_000, Ordering::Relaxed);
        assert_eq!(
            take_report(),
            Some(Report {
                caught: 3,
                timed_out: 2,
                longest_us: 4_000
            })
        );
        assert_eq!(take_report(), None, "a report drains the interval counts");
        assert_eq!(
            LONGEST_US.load(Ordering::Relaxed),
            4_000,
            "the process-lifetime high-water mark is retained"
        );
    }

    #[test]
    fn report_drain_cannot_lose_duration_published_before_count() {
        let caught = AtomicU64::new(0);
        let timed_out = AtomicU64::new(0);
        let longest_us = AtomicU64::new(0);

        // Model the handler publishing the duration, then being preempted
        // before it increments the recovery count.
        longest_us.fetch_max(42_000, Ordering::Relaxed);
        assert_eq!(take_report_from(&caught, &timed_out, &longest_us), None);

        // The handler resumes. The Release increment publishes its preceding
        // high-water update to the reporter's AcqRel swap.
        caught.fetch_add(1, Ordering::Release);
        assert_eq!(
            take_report_from(&caught, &timed_out, &longest_us),
            Some(Report {
                caught: 1,
                timed_out: 0,
                longest_us: 42_000
            })
        );
        assert_eq!(take_report_from(&caught, &timed_out, &longest_us), None);
        assert_eq!(longest_us.load(Ordering::Relaxed), 42_000);
    }

    #[test]
    fn report_pending_logs_from_normal_context() {
        let _serial = serial_take();
        CAUGHT.store(3, Ordering::Relaxed);
        TIMED_OUT.store(2, Ordering::Relaxed);
        LONGEST_US.store(0, Ordering::Relaxed);
        SUBSCRIBER_EVENTS.store(0, Ordering::Relaxed);
        // Preserve the test thread LastError while the fake sink clobbers it.
        let _last_error = unsafe { LastErrorOnExit(GetLastError()) };
        let subscriber = tracing::subscriber::set_default(ClobberingSubscriber);
        report_pending();
        drop(subscriber);
        assert!(
            SUBSCRIBER_EVENTS.load(Ordering::Relaxed) > 0,
            "the reporting path emits summaries outside the exception handler"
        );
        assert_eq!(CAUGHT.load(Ordering::Relaxed), 0);
        assert_eq!(TIMED_OUT.load(Ordering::Relaxed), 0);
    }
}
