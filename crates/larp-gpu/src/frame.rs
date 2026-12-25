//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! A frame that took longer than a tick is presented at once, and the next
//! one either at the next tick, sooner than an interval after it, so that
//! the rate is kept over time, or an interval after it, so that no step is
//! shorter than the interval ([`even_pacing`]).
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

#[cfg(windows)]
mod waitable;

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Limit the CPU time a single frame wait may spend spinning.
const MAX_SPIN_US: u64 = 10_000;

fn parse_spin_margin(raw: Option<&str>) -> (Duration, bool) {
    let Some(text) = raw.map(larp_core::switch::unquoted).filter(|s| !s.is_empty()) else {
        return (Duration::ZERO, false);
    };
    match text.parse::<u64>() {
        Ok(us) => (Duration::from_micros(us.min(MAX_SPIN_US)), false),
        Err(_) => (Duration::ZERO, true),
    }
}

fn spin_margin() -> Duration {
    static MARGIN: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw = std::env::var_os("LARP_FRAME_SPIN_US");
        let raw_text = raw.as_ref().and_then(|v| v.to_str());
        let (margin, invalid) = if raw.is_some() && raw_text.is_none() {
            (Duration::ZERO, true)
        } else {
            parse_spin_margin(raw_text)
        };
        if invalid {
            tracing::warn!(
                value = ?raw,
                "LARP_FRAME_SPIN_US: invalid microsecond count, spinning disabled (said once)"
            );
        } else if !margin.is_zero() {
            tracing::info!(spin_us = margin.as_micros() as u64, "frame pacing: LARP_FRAME_SPIN_US set");
        }
        margin
    })
}

/// Keep the interval and spin policy together across live cap changes.
/// A cap can be well above the actual frame rate, so spinning is opt-in.
#[derive(Clone, Copy)]
struct Pacing {
    interval: Duration,
    margin: Duration,
}

#[derive(Debug, PartialEq, Eq)]
enum Wait {
    Sleep(Duration),
    Spin { coarse: Duration, total: Duration },
}

impl Pacing {
    fn is_poll(self, limit: Duration) -> bool {
        limit < self.interval
    }

    fn reaches_blocking_tick(self, wait: Duration, limit: Duration) -> bool {
        !wait.is_zero() && !self.is_poll(limit) && wait <= limit
    }

    fn split_wait(self, wait: Duration, limit: Duration) -> Wait {
        // Only a blocking wait that reaches its tick has a frame deadline.
        if self.margin.is_zero() || wait.is_zero() || self.is_poll(limit) || wait > limit {
            return Wait::Sleep(wait.min(limit));
        }
        Wait::Spin { coarse: wait.saturating_sub(self.margin), total: wait }
    }
}

impl Wait {
    fn slept_us(&self) -> u64 {
        let (Self::Sleep(coarse) | Self::Spin { coarse, .. }) = self;
        coarse.as_micros() as u64
    }

    fn run(self, blocking_tick: bool) {
        let sleep = |duration: Duration| {
            #[cfg(windows)]
            if blocking_tick && !duration.is_zero() && waitable::enabled() {
                return waitable::sleep(duration);
            }
            #[cfg(not(windows))]
            let _ = blocking_tick;
            std::thread::sleep(duration);
        };
        match self {
            // Preserve the plain sleep even for a poll or late tick:
            // on Windows sleep(Duration::ZERO) yields via Sleep(0).
            Self::Sleep(duration) => sleep(duration),
            Self::Spin { coarse, total } => {
                let Some(deadline) = Instant::now().checked_add(total) else {
                    return;
                };
                if !coarse.is_zero() {
                    sleep(coarse);
                }
                while Instant::now() < deadline {
                    std::hint::spin_loop();
                }
            }
        }
    }
}

struct Clock {
    start: Instant,
    pacing: Pacing,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Per event kind (as [`LAST`]): when the last blocking wait for it ended,
/// as [`even_ended`] counts it. Not held over a sleep.
static ENDED: Mutex<[Option<Instant>; KINDS]> = Mutex::new([None; KINDS]);

/// A blocking wait that ended less than this behind its time counts as on
/// time: what a sleep runs over must not add up from frame to frame.
const ON_TIME: Duration = Duration::from_millis(2);

/// Whether the title's blocking waits end at least one interval apart
/// rather than on the clock's ticks. `LARP_EVEN_PACING` says so for the
/// run; unset, they do while frames are generated: a generated picture is
/// timed by the title's steps before it, so one short step to catch up puts
/// two pictures close together. After a late frame this presents later than
/// the ticks would; frames that are all on time or all late are presented
/// the same either way.
fn even_pacing() -> bool {
    #[cfg(test)]
    if let Some(even) = tests::EVEN.get() {
        return even;
    }
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let asked = larp_core::switch::asked("LARP_EVEN_PACING");
        if let Some(on) = asked {
            tracing::info!(
                "frame pacing: LARP_EVEN_PACING={}: after a late frame the next one comes {}",
                u8::from(on),
                if on { "a whole interval later" } else { "at the clock's next tick" }
            );
        }
        asked
    });
    even_for(asked, crate::antilag::fg_enabled())
}

/// [`even_pacing`] as `asked` for, or by whether frames are `generated`.
fn even_for(asked: Option<bool>, generated: bool) -> bool {
    asked.unwrap_or(generated)
}

/// How long a wait beginning `now` is that ends one `interval` after the
/// last one `ended`, or at once where that has passed.
fn even_wait(ended: Option<Instant>, now: Instant, interval: Duration) -> Duration {
    ended.map_or(Duration::ZERO, |ended| (ended + interval).saturating_duration_since(now))
}

/// When a blocking wait that is over `now` counts as ended: on its time, one
/// `interval` after the last one `ended`, where it was [`ON_TIME`], else
/// `now`.
fn even_ended(ended: Option<Instant>, now: Instant, interval: Duration) -> Instant {
    match ended.map(|ended| ended + interval) {
        Some(due) if now.saturating_duration_since(due) < ON_TIME => due.min(now),
        _ => now,
    }
}

fn ended() -> std::sync::MutexGuard<'static, [Option<Instant>; KINDS]> {
    ENDED.lock().unwrap_or_else(|e| e.into_inner())
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's frame-rate cap as its settings last had it, in frames a
/// second (0: none seen, or no cap), and the interval the title last asked
/// for. Both are read and written only with the clock locked, so that a
/// change of one is never overwritten by what was computed before it.
static CAP: AtomicU32 = AtomicU32::new(0);
static ASKED_NS: AtomicU64 = AtomicU64::new(SIXTIETH.as_nanos() as u64);

/// What the title last asked of [`set_interval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    interval: Duration,
    period: u32,
    flags: u32,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// Keeps `now` in `last`; whether it differs from what was there.
fn asked_anew(last: &mut Option<Asked>, now: Asked) -> bool {
    last.replace(now) != Some(now)
}

/// The interval to pace by: the cap's where there is one, else `asked`.
/// After a change of the cap in a run, the title goes on asking for the
/// interval it had (#3556).
fn paced(asked: Duration, cap: u32, margin: impl FnOnce() -> Duration) -> Pacing {
    match cap {
        0 => Pacing { interval: asked, margin: Duration::ZERO },
        fps => Pacing {
            interval: Duration::from_nanos(1_000_000_000 / u64::from(fps)),
            margin: margin(),
        },
    }
}

/// [`paced`] with what is kept; the caller holds the clock's lock.
fn current_pacing() -> Pacing {
    let asked = Duration::from_nanos(ASKED_NS.load(Ordering::Relaxed));
    paced(asked, CAP.load(Ordering::Relaxed), spin_margin)
}

/// The title's settings are about to be applied with this cap.
pub fn set_cap(fps: u32) {
    let mut clock = clock();
    if CAP.swap(fps, Ordering::Relaxed) == fps {
        return;
    }
    if let Some(c) = clock.as_mut() {
        let pacing = current_pacing();
        tracing::info!(interval = ?pacing.interval, "frame interval: the title's new cap");
        restart(c, pacing);
    }
}

/// A new interval starts from now, after the last tick handed out.
fn restart(c: &mut Clock, pacing: Pacing) {
    c.first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    c.start = Instant::now();
    c.pacing = pacing;
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let asked = Asked { interval, period, flags };
    let anew = asked_anew(&mut ASKED.lock().unwrap_or_else(|e| e.into_inner()), asked);
    if anew {
        tracing::info!(
            ?interval,
            period,
            flags = format_args!("{flags:#x}"),
            "frame interval: asked by the title (period: the intervals a frame may take to the display)"
        );
    }
    let mut clock = clock();
    ASKED_NS.store(interval.as_nanos() as u64, Ordering::Relaxed);
    let pacing = current_pacing();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        pacing,
        first: 0,
    });
    restart(c, pacing);
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// The event kinds told apart: origin, vblank, flip with any later kind.
const KINDS: usize = 3;

/// Per event kind: the last tick a wait for it ended on.
static LAST: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

fn slot(kind: u32) -> usize {
    (kind as usize).min(KINDS - 1)
}

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[slot(kind)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration, Pacing) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        pacing: current_pacing(),
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval_ns = c.pacing.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval_ns + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval_ns;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
        c.pacing,
    )
}
/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait, pacing) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let blocking = !pacing.is_poll(limit);
    let _timed = crate::framewaits::call(if blocking {
        crate::framewaits::Call::EventWait
    } else {
        crate::framewaits::Call::EventPoll
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    // For whichever event the title blocks on: that one paces its frames.
    if blocking && even_pacing() {
        // (By the interval the tick was found with: the cap may change.)
        wait = even_wait(ended()[slot(kind)], Instant::now(), pacing.interval);
    } else if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let plan = pacing.split_wait(wait, limit);
    let slept = plan.slept_us();
    crate::framewaits::slept(slept);
    plan.run(pacing.reaches_blocking_tick(wait, limit));
    let hr = if wait > limit {
        TIMEOUT
    } else {
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if blocking {
            // Kept without even pacing too: frame generation may start
            // before the next wait.
            let ended = &mut ended()[slot(kind)];
            *ended = Some(even_ended(*ended, Instant::now(), pacing.interval));
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, slept);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        crate::rr::tick(frame);
        crate::stall::start();
        // The frame begins here for Reflex's count of frames. Its submission
        // is marked at its first work (`crate::reflex::submit_started`).
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept. The GDK reports unavailable records with S_FALSE.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_FALSE
}

#[cfg(test)]
mod tests {
    #[test]
    fn reusable_timer_only_for_a_positive_blocking_tick() {
        let p = super::Pacing { interval: std::time::Duration::from_millis(16), margin: std::time::Duration::ZERO };
        let ms = std::time::Duration::from_millis;
        assert!(p.reaches_blocking_tick(ms(4), ms(16)));
        assert!(p.reaches_blocking_tick(ms(16), ms(16)));
        assert!(!p.reaches_blocking_tick(ms(4), ms(5))); // poll even if tick would fit
        assert!(!p.reaches_blocking_tick(ms(17), ms(16))); // timeout
        assert!(!p.reaches_blocking_tick(ms(0), ms(16))); // preserve Sleep(0)
    }

    use super::*;

    thread_local! {
        /// What [`even_pacing`] says on this thread.
        pub(super) static EVEN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    /// The process's one clock belongs to one test at a time.
    static PROCESS_CLOCK: Mutex<()> = Mutex::new(());

    /// The event before each present.
    const FLIP: u32 = 2;

    /// The steps in microseconds from present to present of frames that
    /// take the title `work` microseconds each: evenly paced, or on the
    /// clock's ticks as [`wait`] keeps to them. Every sleep runs `over`.
    fn steps(work: &[u64], interval: Duration, over: Duration, even: bool) -> Vec<u64> {
        let start = Instant::now();
        let (mut now, mut before) = (start, start);
        let (mut ended, mut tick) = (Some(start), 0);
        work.iter()
            .map(|&work| {
                now += Duration::from_micros(work);
                let wait = if even {
                    even_wait(ended, now, interval)
                } else {
                    let passed = (now.duration_since(start).as_nanos() / interval.as_nanos()) as u32;
                    tick = passed.max(tick + 1);
                    (start + interval * tick).saturating_duration_since(now)
                };
                if !wait.is_zero() {
                    now += wait + over;
                }
                ended = Some(even_ended(ended, now, interval));
                let step = now.duration_since(before);
                before = now;
                step.as_micros() as u64
            })
            .collect()
    }

    const MS: u64 = 1000;
    const THIRTIETH: Duration = Duration::from_nanos(33_333_333);

    #[test]
    fn a_late_frame_is_followed_by_a_whole_interval() {
        let work = [20 * MS, 20 * MS, 45 * MS, 20 * MS, 20 * MS, 90 * MS, 5 * MS, 20 * MS];
        let even = steps(&work, THIRTIETH, Duration::ZERO, true);
        assert!(even.iter().all(|&us| us >= 33_333), "{even:?}");
        assert_eq!((even[2], even[5]), (45 * MS, 90 * MS), "a late frame itself does not wait");
        // The ticks: the frame after the 45 ms one comes 21.7 ms later.
        let ticks = steps(&work, THIRTIETH, Duration::ZERO, false);
        assert!((21 * MS..22 * MS).contains(&ticks[3]), "{ticks:?}");
    }

    #[test]
    fn frames_all_on_time_or_all_late_come_as_on_the_ticks() {
        for fps in [30, 40, 60, 144] {
            let interval = Duration::from_nanos(1_000_000_000 / fps);
            let us = interval.as_micros() as u64;
            // At the cap, the sleeps half a millisecond over: that does not add up.
            let over = Duration::from_micros(500);
            for even in [true, false] {
                let all = steps(&[us / 2; 300], interval, over, even);
                let sum: u64 = all.iter().sum();
                assert!(sum.abs_diff(300 * us) < 2 * MS, "{fps}, even {even}: {sum}");
            }
            // Under it: nothing waits.
            let late = [us + 3 * MS; 20];
            assert_eq!(steps(&late, interval, over, true), late, "{fps}");
        }
    }

    #[test]
    fn slightly_late_frames_do_not_lower_the_rate() {
        // One millisecond late, then early, in turn: the cap on average.
        let work: Vec<u64> = (0..300).map(|n| if n % 2 == 0 { 34_333 } else { 20 * MS }).collect();
        let sum: u64 = steps(&work, THIRTIETH, Duration::ZERO, true).iter().sum();
        assert!(sum.abs_diff(300 * 33_333) < 2 * MS, "{sum}");
    }

    #[test]
    fn a_wait_counts_as_ended_on_its_time_or_when_it_was_over() {
        let ended = Instant::now();
        let due = ended + THIRTIETH;
        let over = |by: Duration| even_ended(Some(ended), due + by, THIRTIETH);
        assert_eq!(over(Duration::ZERO), due);
        assert_eq!(over(ON_TIME - Duration::from_nanos(1)), due);
        assert_eq!(over(ON_TIME), due + ON_TIME);
        assert_eq!(over(THIRTIETH), due + THIRTIETH);
        // One woken early, and the first.
        assert_eq!(even_ended(Some(ended), ended, THIRTIETH), ended);
        assert_eq!(even_ended(None, due, THIRTIETH), due);
        assert_eq!(even_wait(None, due, THIRTIETH), Duration::ZERO);
        assert_eq!(even_wait(Some(ended), ended + Duration::from_millis(20), THIRTIETH), THIRTIETH - Duration::from_millis(20));
        assert_eq!(even_wait(Some(ended), due + THIRTIETH, THIRTIETH), Duration::ZERO);
    }

    #[test]
    fn generated_frames_are_paced_evenly_unless_told_otherwise() {
        for (asked, generated, even) in [
            (None, true, true),
            (None, false, false),
            (Some(false), true, false),
            (Some(true), false, true),
        ] {
            assert_eq!(even_for(asked, generated), even, "{asked:?}, generated {generated}");
        }
    }

    /// The event the title blocks on is the flip: its waits are the ones
    /// kept apart, and the origin's polls stay polls.
    #[test]
    fn the_flip_before_a_present_is_paced_evenly_and_a_poll_is_not() {
        let _one = PROCESS_CLOCK.lock().unwrap_or_else(|e| e.into_inner());
        EVEN.set(Some(true));
        let interval = Duration::from_millis(40);
        let pacing = Pacing { interval, margin: Duration::ZERO };
        // Late by three ticks: on the ticks the wait would end at once.
        let now = Instant::now();
        *clock() = Some(Clock { start: now - 4 * interval, pacing, first: LAST[2].load(Ordering::Relaxed) });
        ended()[2] = Some(now);
        let blocked = wait(std::ptr::null_mut(), FLIP, 1000, std::ptr::null(), 0, std::ptr::null_mut());
        assert_eq!(blocked, S_OK);
        assert!(now.elapsed() >= interval, "{:?}", now.elapsed());
        let after = ended()[2].expect("the wait's end is kept");
        assert!(after >= now + interval);
        // A poll of an event a whole interval away leaves what is kept.
        let poll = wait(std::ptr::null_mut(), FLIP, 0, std::ptr::null(), 0, std::ptr::null_mut());
        assert_eq!(poll, TIMEOUT);
        assert_eq!(ended()[2], Some(after));
        EVEN.set(None);
        ended()[2] = None;
        *clock() = None;
    }

    #[test]
    fn missing_frame_statistics_are_unavailable_and_leave_output_untouched() {
        let mut count = 1;
        let mut out = [0xa5; 64];
        let status = statistics(std::ptr::null(), 1, 0x11100, &mut count, out.as_mut_ptr());
        assert_eq!(status, S_FALSE);
        assert_eq!(count, 0);
        assert_eq!(out, [0xa5; 64]);
    }

    #[test]
    fn an_interval_asked_for_is_new_only_when_something_of_it_changed() {
        let first = Asked { interval: SIXTIETH, period: 2, flags: 0 };
        let mut last = None;
        assert!(asked_anew(&mut last, first));
        assert!(!asked_anew(&mut last, first));
        for changed in [
            Asked { interval: 2 * SIXTIETH, ..first },
            Asked { period: 3, ..first },
            Asked { flags: 1, ..first },
        ] {
            assert!(asked_anew(&mut last, changed), "{changed:?}");
            assert!(!asked_anew(&mut last, changed), "{changed:?}");
            assert!(asked_anew(&mut last, first), "back from {changed:?}");
        }
    }

    #[test]
    fn the_cap_paces_in_place_of_a_stale_interval() {
        let sixtieth = SIXTIETH;
        let interval = |cap| paced(sixtieth, cap, || Duration::ZERO).interval;
        assert_eq!(interval(30), Duration::from_nanos(33_333_333));
        assert_eq!(interval(40), Duration::from_millis(25));
        // No cap seen: the title's own.
        assert_eq!(interval(0), sixtieth);
    }

    #[test]
    fn the_clock_keeps_to_the_cap_and_to_the_title_without_one() {
        let _one = PROCESS_CLOCK.lock().unwrap_or_else(|e| e.into_inner());
        let interval = || clock().as_ref().map(|c| c.pacing.interval);
        // A cap seen before the clock is made by a wait.
        set_cap(40);
        next_tick(ORIGIN);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        // The title asking for another interval does not undo it.
        set_interval(std::ptr::null_mut(), std::ptr::null_mut(), 33_333, 0, 0);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        // The cap taken away: the title's last interval again.
        set_cap(0);
        assert_eq!(interval(), Some(Duration::from_micros(33_333)));
        let (_, _, pacing) = next_tick(ORIGIN);
        assert_eq!(pacing.margin, Duration::ZERO);
        *clock() = None;
    }

    #[test]
    fn uncapped_and_default_high_cap_waits_keep_plain_sleep() {
        let wait = Duration::from_millis(2);
        let limit = Duration::from_millis(20);
        let uncapped = paced(SIXTIETH, 0, || panic!("uncapped waits must ignore the switch"));
        let high_cap = paced(SIXTIETH, 144, || parse_spin_margin(None).0);
        let disabled = paced(SIXTIETH, 60, || parse_spin_margin(Some("0")).0);
        for pacing in [uncapped, high_cap, disabled] {
            let plan = pacing.split_wait(wait, limit);
            assert_eq!(plan, Wait::Sleep(wait));
            assert_eq!(plan.slept_us(), 2_000);
            assert_eq!(pacing.split_wait(wait, Duration::ZERO), Wait::Sleep(Duration::ZERO));
            assert_eq!(pacing.split_wait(Duration::ZERO, limit), Wait::Sleep(Duration::ZERO));
        }
    }

    #[test]
    fn capped_spin_only_targets_blocking_waits_that_reach_the_tick() {
        let pacing = paced(SIXTIETH, 40, || parse_spin_margin(Some("1500")).0);
        let limit = Duration::from_millis(25);
        for (total_us, coarse_us) in [(500, 0), (1_500, 0), (1_501, 1), (2_000, 500), (25_000, 23_500)] {
            let total = Duration::from_micros(total_us);
            let coarse = Duration::from_micros(coarse_us);
            let plan = pacing.split_wait(total, limit);
            assert_eq!(plan, Wait::Spin { coarse, total });
            assert_eq!(plan.slept_us(), coarse_us);
        }

        // A poll can reach the tick or time out before it. Neither spins.
        let poll = Duration::from_millis(2);
        let short = Duration::from_millis(1);
        assert_eq!(pacing.split_wait(short, poll), Wait::Sleep(short));
        assert_eq!(pacing.split_wait(limit, poll), Wait::Sleep(poll));
        assert_eq!(pacing.split_wait(limit + short, limit), Wait::Sleep(limit));
        assert_eq!(pacing.split_wait(Duration::ZERO, limit), Wait::Sleep(Duration::ZERO));
        assert_eq!(pacing.split_wait(short, Duration::ZERO), Wait::Sleep(Duration::ZERO));
    }

    #[test]
    fn frame_spin_us_parses_default_zero_clamped_and_invalid() {
        let default = Duration::ZERO;
        assert_eq!(parse_spin_margin(None), (default, false));
        assert_eq!(parse_spin_margin(Some("")), (default, false));
        assert_eq!(parse_spin_margin(Some("  ")), (default, false));
        assert_eq!(parse_spin_margin(Some("0")), (Duration::ZERO, false));
        assert_eq!(parse_spin_margin(Some("\"0\"")), (Duration::ZERO, false));
        assert_eq!(parse_spin_margin(Some("750")), (Duration::from_micros(750), false));
        assert_eq!(parse_spin_margin(Some("25000")), (Duration::from_micros(10_000), false));
        assert_eq!(parse_spin_margin(Some("bad")), (default, true));
    }
}
