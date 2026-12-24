//! `LARP_REFLEX_CPU_SLEEP=auto`: no driver's sleep while the processor
//! limits the frame rate.
//!
//! With the processor as the limit there is no queue in front of the card to
//! keep short, and the driver's sleep can only delay the next tick. The
//! driver's reports of the finished frames tell such stretches: the card
//! worked for clearly less time than the frames took. In a stretch the ticks
//! go without the sleep, and the driver's low latency mode is off with it,
//! because with the mode on the driver makes up for the missing sleep by
//! blocking inside `Present`. The markers go on, so the reports do too.
//!
//! A pause is not a change of the mode ([`super::give`]): no frame number
//! becomes invalid, and nothing is reset. As there, the driver is not told
//! while a `Present` or a sleep uses the mode it has: the next tick tries
//! again. Anything that is not known (no
//! reports, old ones, times that do not fit together) keeps the sleep.
//!
//! Only through NVAPI and with the plain mode [`Mode::On`]: Streamline and
//! frame generation need the sleep for their own pacing, and Boost was asked
//! for by name.

use super::*;
use std::sync::atomic::AtomicBool;

/// The driver has the low latency mode off for a stretch. Written only with
/// [`GIVING`] held, together with the driver's call it stands for.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Since the last line: ticks without the sleep, stretches begun, reports
/// read and those that said how busy the card was, the sum of these shares,
/// and the longest of the driver's calls for the reports.
static UNSLEPT: AtomicU64 = AtomicU64::new(0);
static PAUSES: AtomicU64 = AtomicU64::new(0);
static READS: AtomicU64 = AtomicU64::new(0);
static USABLE: AtomicU64 = AtomicU64::new(0);
static SHARES: AtomicU64 = AtomicU64::new(0);
static LONGEST_READ_US: AtomicU64 = AtomicU64::new(0);

/// The frames a reading is a mean of.
const FRAMES: usize = 16;
/// Ticks from one reading to the next: one call returns the last 64 frames.
const TICKS_EACH: u32 = 8;
/// How many numbers the newest finished frame may be behind the last tick.
const STALE: u64 = 32;
/// The card's busy share in percent: below the first a stretch may begin,
/// from the second on the card counts as the limit. With the sleep a card at
/// its limit shows gaps, so the first stands well below 100.
const BUSY_PERCENT: [u64; 2] = [88, 96];
/// The mean time inside `Present`: below the first a stretch may begin, from
/// the second on it ends. A blocking `Present` is a full queue or a limit
/// on the frame rate that the layer does not know of.
const PRESENT_US: [u64; 2] = [2_000, 5_000];
/// Readings in a row that begin a stretch, at least and at most, and that
/// show a busy card before it ends.
const CALM: [u32; 2] = [4, 16];
const FULL: u32 = 2;
/// A stretch the card ends within this many readings doubles what the next
/// one takes, so a scene at the edge of both limits does not switch back and
/// forth.
const SHORT: u32 = 30;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::exact_on("LARP_REFLEX_CPU_SLEEP", "auto"))
}

/// Whether the ticks go without the driver's sleep now.
pub(super) fn paused() -> bool {
    PAUSED.load(Relaxed)
}

/// Counts a tick that went without the sleep.
pub(super) fn unslept() {
    UNSLEPT.fetch_add(1, Relaxed);
}

/// The driver was given a mode, which ends a pause. With [`GIVING`] held.
pub(super) fn mode_given() {
    PAUSED.store(false, Relaxed);
}

/// What the driver's reports say of the last [`FRAMES`] finished frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    /// How long the card worked, in percent of the time the frames took.
    busy: u64,
    /// The mean time inside `Present`.
    present_us: u64,
    /// The newest frame's number.
    newest: u64,
}

/// Reads `rows`, the driver's reports in any order. The title's frames are
/// those above `since` (the last number from before the mode was given) up to
/// `last` (the last number given to a tick); any other row is of another
/// program's markers, such as an overlay's. `None` where the rows do not
/// give a sure answer.
///
/// The time the frames took is from the card's end of the frame before the
/// first to its end of the last. Every row that ended in it counts as work,
/// another program's too: some of the frames' work may be credited to it, and
/// counting too much only keeps the sleep. A frame without the times of its
/// `Present` says nothing of a queue in front of the card. The rows' own frame
/// times have to make up that time, or rows are missing, or the ends are not in
/// microseconds, and the share would be too small.
fn read(rows: &[NvFrameReport], since: u64, last: u64) -> Option<Reading> {
    let timed = |r: &&NvFrameReport| {
        r.timing.gpu[0] != 0 && r.timing.gpu[1] > r.timing.gpu[0] && r.gpu_active_render_time_us != 0
    };
    let is_own = |r: &NvFrameReport| r.timing.frame_id > since && r.timing.frame_id <= last;
    let mut own: Vec<&NvFrameReport> = rows.iter().filter(timed).filter(|r| is_own(r)).collect();
    own.sort_unstable_by_key(|r| r.timing.frame_id);
    let window = &own[own.len().checked_sub(FRAMES + 1)?..];
    let in_order = |pair: &[&NvFrameReport]| {
        pair[0].timing.frame_id < pair[1].timing.frame_id && pair[0].timing.gpu[1] < pair[1].timing.gpu[1]
    };
    if !window.windows(2).all(in_order) {
        return None;
    }
    let (before, frames) = window.split_first()?;
    let newest = frames.last()?.timing;
    if last - newest.frame_id > STALE {
        return None;
    }
    let (from, to) = (before.timing.gpu[1], newest.gpu[1]);
    let foreign = rows.iter().filter(timed).filter(|r| {
        let end = r.timing.gpu[1];
        r.timing.frame_id > last && end > from && end <= to && frames.iter().all(|f| f.timing.gpu[1] != end)
    });
    let (active, covered) = frames.iter().copied().chain(foreign).fold((0, 0), |(active, covered), r| {
        (active + u64::from(r.gpu_active_render_time_us), covered + u64::from(r.gpu_frame_time_us))
    });
    let span = to - from;
    // One frame of the 17 missing already leaves less than this.
    if u128::from(covered) * 100 < u128::from(span) * 96 {
        return None;
    }
    let mut present = frames.iter().map(|r| {
        let [begun, ended] = r.timing.present;
        if begun == 0 { None } else { ended.checked_sub(begun) }
    });
    let present = present.try_fold(0u64, |sum, time| sum.checked_add(time?))?;
    Some(Reading {
        busy: (u128::from(active) * 100 / u128::from(span)).min(100) as u64,
        present_us: present / FRAMES as u64,
        newest: newest.frame_id,
    })
}

/// Decides from reading to reading whether the processor is the limit.
struct Limit {
    /// Readings in a row that let a stretch begin, and how many it takes.
    calm: u32,
    need: u32,
    /// Readings in a row that show a busy card.
    full: u32,
    /// Readings of the stretch under way, `None` outside one.
    stretch: Option<u32>,
    /// The newest frame of the last reading: a reading without a newer one
    /// says nothing.
    newest: u64,
}

impl Limit {
    const fn new() -> Self {
        Self { calm: 0, need: CALM[0], full: 0, stretch: None, newest: 0 }
    }

    /// Whether the ticks go without the sleep after this reading.
    fn next(&mut self, reading: Option<Reading>) -> bool {
        let reading = reading.filter(|r| r.newest > self.newest);
        if let Some(r) = reading {
            self.newest = r.newest;
        }
        let Some(readings) = self.stretch else {
            let calm = reading.is_some_and(|r| r.busy < BUSY_PERCENT[0] && r.present_us < PRESENT_US[0]);
            self.calm = if calm { self.calm + 1 } else { 0 };
            if self.calm >= self.need {
                (self.calm, self.full, self.stretch) = (0, 0, Some(0));
            }
            return self.stretch.is_some();
        };
        let Some(r) = reading else {
            self.stretch = None;
            return false;
        };
        self.full = if r.busy >= BUSY_PERCENT[1] { self.full + 1 } else { 0 };
        if self.full >= FULL || r.present_us >= PRESENT_US[1] {
            if readings < SHORT {
                self.need = (self.need * 2).min(CALM[1]);
            }
            self.stretch = None;
            return false;
        }
        let readings = readings.saturating_add(1);
        if readings >= SHORT {
            self.need = CALM[0];
        }
        self.stretch = Some(readings);
        true
    }

    /// The driver refused the pause: the next try takes the longest.
    fn refused(&mut self) {
        self.stretch = None;
        self.need = CALM[1];
    }
}

/// What the update thread keeps from tick to tick.
struct Watch {
    limit: Limit,
    /// [`GIVING`]'s number the readings are above.
    since: u64,
    ticks: u32,
    results: Box<NvLatencyResult>,
}

impl Watch {
    fn new() -> Self {
        Self { limit: Limit::new(), since: 0, ticks: 0, results: NvLatencyResult::new() }
    }

    /// One tick, with the numbers as [`read`] takes them. Whether the ticks
    /// go without the sleep from here; `query` asks the driver for its
    /// reports.
    fn tick(&mut self, since: u64, last: u64, query: impl FnOnce(&mut NvLatencyResult) -> i32) -> bool {
        if self.since != since {
            (self.limit, self.since, self.ticks) = (Limit::new(), since, 0);
        }
        self.ticks += 1;
        if self.ticks < TICKS_EACH {
            return self.limit.stretch.is_some();
        }
        self.ticks = 0;
        let before = Instant::now();
        let rows = self.results.query(query);
        LONGEST_READ_US.fetch_max(before.elapsed().as_micros() as u64, Relaxed);
        READS.fetch_add(1, Relaxed);
        let reading = rows.and_then(|rows| read(rows, since, last));
        if let Some(r) = reading {
            USABLE.fetch_add(1, Relaxed);
            SHARES.fetch_add(r.busy, Relaxed);
        }
        self.limit.next(reading)
    }
}

/// Whether the switch has a say: `given` is the mode the driver has.
const fn applies(given: u8, sleeps: bool, streamline: bool, generates: bool) -> bool {
    given == Mode::On as u8 && sleeps && !streamline && !generates
}

/// The update thread is about to begin a tick: begins or ends a pause. The
/// thread's own calls are the only ones, so the lock is never waited for.
///
/// Lock order: `WATCH`, then [`GIVING`], then [`SUBMITTING`]'s, which is not
/// held across a driver's call.
pub(super) fn tick(api: Option<&Api>) {
    static WATCH: LazyLock<Mutex<Watch>> = LazyLock::new(|| Mutex::new(Watch::new()));
    let Some(api) = api.filter(|_| asked()) else { return };
    let mut watch = WATCH.lock().unwrap_or_else(PoisonError::into_inner);
    let applies = || applies(GIVEN.load(Relaxed), sleep_enabled(), api.streamline, needs_low_latency());
    let given = GIVEN.load(Relaxed);
    let since = *GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let pause = if applies() {
        let last = submitting().last;
        api.get_latency.is_some_and(|get| {
            watch.tick(since, last, |result| {
                // SAFETY: the process-lifetime host device and exclusive v1
                // output storage are valid for this synchronous call.
                unsafe { get(api.device as *mut c_void, result) }
            })
        })
    } else {
        watch.limit = Limit::new();
        false
    };
    if pause == paused() {
        return;
    }
    let giving = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if !still_so(pause, (given, since), (GIVEN.load(Relaxed), *giving), applies) {
        return;
    }
    let status = switch(&SUBMITTING, &PAUSED, pause, |pause| {
        let wanted = if pause { MARKERS_ONLY } else { given };
        let mut mode = sleep_mode(wanted, api.streamline, min_queue_enabled());
        // SAFETY: the host device and a structure of the version it names.
        unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
    });
    let Some(status) = status else { return };
    match (pause, status) {
        (true, 0) => {
            PAUSES.fetch_add(1, Relaxed);
            tracing::debug!("Reflex: the processor is the limit, ticks go without the driver's sleep");
        }
        (false, 0) => tracing::debug!("Reflex: the driver's sleep is back before each game tick"),
        (_, status) => {
            REFUSED.fetch_add(1, Relaxed);
            if pause {
                watch.limit.refused();
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(status, pause, "Reflex: the driver refused to change the low latency mode for LARP_REFLEX_CPU_SLEEP=auto (said once)");
            });
        }
    }
}

/// Whether what a tick decided may still be given to the driver. `decided` and
/// `now`: the mode the driver had at the decision and has now, each with the
/// number its frames are above. Another thread may have given a mode in
/// between, the same one too: that ended any pause, and the reading is one of
/// the frames before it. Frame generation may have begun as well, so a pause
/// asks again whether the switch has a say.
fn still_so(pause: bool, decided: (u8, u64), now: (u8, u64), applies: impl FnOnce() -> bool) -> bool {
    decided == now && (!pause || applies())
}

/// Gives the driver a pause or its end. `paused` follows only an accepted
/// call, so that the ticks sleep exactly while the driver has the mode on.
/// `None`, with nothing given, while a token of `state` uses the mode.
fn switch(state: &State, paused: &AtomicBool, pause: bool, give: impl FnOnce(bool) -> i32) -> Option<i32> {
    let _changing = state.changing()?;
    let status = give(pause);
    if status == 0 {
        paused.store(pause, Relaxed);
    }
    Some(status)
}

/// The log's line of what the switch did since the last.
pub(super) fn line() {
    if !asked() {
        return;
    }
    let [unslept, pauses, reads, usable, shares, longest] =
        [&UNSLEPT, &PAUSES, &READS, &USABLE, &SHARES, &LONGEST_READ_US].map(|n| n.swap(0, Relaxed));
    if reads == 0 && unslept == 0 {
        return;
    }
    tracing::info!(
        "  Reflex processor limit: {unslept} ticks without the sleep and {pauses} pauses since the last line; {usable} of {reads} readings usable, the card busy {} % on average, the longest reading {longest} us",
        shares.checked_div(usable).map_or_else(|| "?".to_owned(), |share| share.to_string()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_US: u64 = 20_000;

    /// Reports of `n` frames from number `first`, each of [`FRAME_US`] with
    /// `active` microseconds of work on the card and `present` in `Present`.
    fn frames(first: u64, n: u64, active: u32, present: u64) -> Vec<NvFrameReport> {
        let mut result = NvLatencyResult::new();
        let rows = result.query(|out| {
            for (row, id) in out.frame_report.iter_mut().zip(first..first + n) {
                let end = 1_000_000 + id * FRAME_US;
                row.timing.frame_id = id;
                row.timing.gpu = [end - u64::from(active), end];
                row.timing.present = [end, end + present];
                row.gpu_active_render_time_us = active;
                row.gpu_frame_time_us = FRAME_US as u32;
            }
            0
        });
        rows.unwrap().iter().take(n as usize).copied().collect()
    }

    #[test]
    fn a_reading_is_the_cards_work_over_the_frames_time() {
        let mut rows = frames(101, 40, 14_000, 700);
        rows.rotate_left(13);
        assert_eq!(read(&rows, 100, 142), Some(Reading { busy: 70, present_us: 700, newest: 140 }));
        // Rows from before the mode was given do not count: 16 frames and
        // the one before them are needed.
        assert_eq!(read(&rows, 123, 142).map(|r| r.busy), Some(70));
        assert_eq!(read(&rows, 124, 142), None);
        // Old reports.
        assert!(read(&rows, 100, 140 + STALE).is_some());
        assert_eq!(read(&rows, 100, 141 + STALE), None);
        assert_eq!(read(&[], 0, 0), None);
    }

    #[test]
    fn rows_that_do_not_fit_together_are_no_reading() {
        let good = frames(1, 30, 10_000, 0);
        assert_eq!(read(&good, 0, 30).map(|r| r.busy), Some(50));
        // Frames without the card's times would make it look idle.
        for n in [1, 3] {
            let mut missing = good.clone();
            for row in &mut missing[20..20 + n] {
                row.timing.gpu = [0; 2];
            }
            assert_eq!(read(&missing, 0, 30), None, "{n} missing");
        }
        // Ends counted in 100 ns: the share would be a tenth of the real one.
        let mut fast_clock = good.clone();
        for row in &mut fast_clock {
            row.timing.gpu = row.timing.gpu.map(|t| t * 10);
        }
        assert_eq!(read(&fast_clock, 0, 30), None);
        // The same frame twice, and ends out of order.
        let mut twice = good.clone();
        twice[25].timing.frame_id = twice[24].timing.frame_id;
        assert_eq!(read(&twice, 0, 30), None);
        let mut swapped = good.clone();
        let (a, b) = (swapped[24].timing.gpu, swapped[25].timing.gpu);
        (swapped[24].timing.gpu, swapped[25].timing.gpu) = (b, a);
        assert_eq!(read(&swapped, 0, 30), None);
    }

    #[test]
    fn a_frame_without_the_times_of_its_present_is_no_reading() {
        let good = frames(1, 30, 10_000, 1);
        assert_eq!(read(&good, 0, 30), Some(Reading { busy: 50, present_us: 1, newest: 30 }), "a short Present");
        let with = |present: fn([u64; 2]) -> [u64; 2], rows: std::ops::Range<usize>| {
            let mut changed = good.clone();
            for row in &mut changed[rows] {
                row.timing.present = present(row.timing.present);
            }
            read(&changed, 0, 30)
        };
        for rows in [0..30, 20..21] {
            assert_eq!(with(|_| [0; 2], rows.clone()), None, "no markers in {rows:?}");
            assert_eq!(with(|[_, ended]| [0, ended], rows.clone()), None, "no begin in {rows:?}");
            assert_eq!(with(|[begun, _]| [begun, 0], rows.clone()), None, "no end in {rows:?}");
            assert_eq!(with(|[begun, ended]| [ended, begun], rows.clone()), None, "reversed in {rows:?}");
        }
        // Only the frames of the reading count.
        assert!(with(|_| [0; 2], 0..14).is_some());
    }

    #[test]
    fn a_pause_waits_for_the_present_under_way_and_holds_up_the_next() {
        let state = State::new(Submitting { active: true, last: 62, current: Some((61, true)), ..Default::default() });
        let paused = AtomicBool::new(false);
        let mut old = Presentation::begin(&state, &|_, _| {});
        old.present(|| {
            let status = switch(&state, &paused, true, |_| panic!("the old Present still runs"));
            assert_eq!((status, paused.load(Relaxed)), (None, false));
        });
        state.lock().current = Some((62, true));
        let (state, given) = (&state, &AtomicBool::new(false));
        std::thread::scope(|scope| {
            let status = switch(state, &paused, true, |_| {
                let next = scope.spawn(move || {
                    let mut next = Presentation::begin(state, &|_, _| {});
                    next.present(|| assert!(given.load(Relaxed), "the driver was still being told"));
                });
                // (Bounded: a Present that never asks fails the test and does not hang it.)
                let until = Instant::now() + std::time::Duration::from_secs(60);
                while state.lock().waiters == 0 && !next.is_finished() && Instant::now() < until {
                    std::thread::yield_now();
                }
                {
                    let frames = state.lock();
                    assert_eq!((frames.waiters, frames.users), (1, 0), "the next Present waits");
                }
                given.store(true, Relaxed);
                0
            });
            assert_eq!(status, Some(0));
        });
        assert!(paused.load(Relaxed));
        let frames = state.lock();
        assert_eq!((frames.active, frames.last, frames.users, frames.changing), (true, 62, 0, false), "no number is lost");
    }

    #[test]
    fn work_under_another_programs_markers_counts() {
        let mut rows = frames(1, 30, 10_000, 0);
        // An overlay that takes 4 ms of each frame's work under its own
        // number, between the frames' ends.
        let overlay: Vec<_> = rows.iter().map(|row| {
            let mut o = *row;
            o.timing.frame_id |= 1 << 40;
            o.timing.gpu = [row.timing.gpu[1] - 8_000, row.timing.gpu[1] - 4_000];
            o.gpu_active_render_time_us = 4_000;
            o.gpu_frame_time_us = 4_000;
            o
        }).collect();
        for row in &mut rows {
            row.gpu_frame_time_us -= 4_000;
        }
        assert_eq!(read(&rows, 0, 30), None, "the overlay's share of the time is missing");
        rows.extend(overlay);
        assert_eq!(read(&rows, 0, 30).map(|r| r.busy), Some(70));
    }

    /// Hands `limit` `n` readings with new frames; the last answer.
    fn feed(limit: &mut Limit, n: u32, busy: u64, present_us: u64) -> bool {
        let mut paused = limit.stretch.is_some();
        for _ in 0..n {
            paused = limit.next(Some(Reading { busy, present_us, newest: limit.newest + 8 }));
        }
        paused
    }

    #[test]
    fn a_stretch_needs_calm_readings_in_a_row_and_ends_with_a_busy_card() {
        let mut limit = Limit::new();
        assert!(!feed(&mut limit, 3, 70, 0));
        assert!(!feed(&mut limit, 1, 88, 0), "a card at the lower mark is not calm");
        assert!(!feed(&mut limit, 3, 70, 0));
        assert!(!feed(&mut limit, 1, 70, 2_000), "nor is a blocking Present");
        assert!(!feed(&mut limit, 3, 87, 1_999));
        assert!(feed(&mut limit, 1, 87, 1_999));
        // Between the marks a stretch goes on; one full reading is not enough.
        assert!(feed(&mut limit, 5, 95, 4_999));
        assert!(feed(&mut limit, 1, 100, 0));
        assert!(feed(&mut limit, 1, 95, 0));
        assert!(feed(&mut limit, 1, 100, 0));
        assert!(!feed(&mut limit, 1, 100, 0));
    }

    #[test]
    fn a_blocking_present_or_missing_reports_end_a_stretch_at_once() {
        let mut limit = Limit::new();
        assert!(feed(&mut limit, 4, 70, 0));
        assert!(!feed(&mut limit, 1, 70, 5_000));
        let mut limit = Limit::new();
        assert!(feed(&mut limit, 4, 70, 0));
        assert!(!limit.next(None));
        assert_eq!(limit.need, CALM[0], "unknown is not the card's doing");
        assert!(feed(&mut limit, 4, 70, 0));
        // The same newest frame again: the reports stand still.
        assert!(!limit.next(Some(Reading { busy: 70, present_us: 0, newest: limit.newest })));
    }

    #[test]
    fn short_stretches_make_the_next_one_wait_longer() {
        let mut limit = Limit::new();
        for need in [4, 8, 16, 16] {
            assert!(!feed(&mut limit, need - 1, 70, 0), "{need}");
            assert!(feed(&mut limit, 1, 70, 0), "{need}");
            assert!(!feed(&mut limit, 2, 100, 0), "{need}");
        }
        // A long stretch forgets it.
        assert!(feed(&mut limit, 16 + SHORT, 70, 0));
        assert!(!feed(&mut limit, 2, 100, 0));
        assert_eq!(limit.need, CALM[0]);
    }

    #[test]
    fn a_new_mode_starts_the_watch_anew() {
        let mut watch = Watch::new();
        // As many ticks before the first one as the reports go back.
        let mut last = 40;
        let mut tick = |watch: &mut Watch, since| {
            last += 1;
            watch.tick(since, last, |out| {
                for (row, frame) in out.frame_report.iter_mut().zip(frames(last - 39, 40, 10_000, 0)) {
                    *row = frame;
                }
                0
            })
        };
        // The fourth reading, at the 32nd tick, is number 72's.
        assert!((1..32).all(|_| !tick(&mut watch, 0)));
        assert!(tick(&mut watch, 0));
        // A mode given there: the pause ends, and of the readings every 8
        // ticks the third is the first with 17 newer frames.
        assert!((1..48).all(|_| !tick(&mut watch, 72)));
        assert!(tick(&mut watch, 72));
    }

    #[test]
    fn only_the_plain_native_mode_without_generated_frames_pauses() {
        assert!(applies(Mode::On as u8, true, false, false));
        for (given, sleeps, streamline, generates) in [
            (Mode::Boost as u8, true, false, false),
            (Mode::Off as u8, true, false, false),
            (MARKERS_ONLY, true, false, false),
            (NONE, true, false, false),
            (Mode::On as u8, false, false, false),
            (Mode::On as u8, true, true, false),
            (Mode::On as u8, true, false, true),
        ] {
            assert!(!applies(given, sleeps, streamline, generates), "{given} {sleeps} {streamline} {generates}");
        }
    }

    #[test]
    fn a_decision_from_before_another_mode_or_frame_generation_is_not_given() {
        let on = Mode::On as u8;
        for pause in [true, false] {
            assert!(still_so(pause, (on, 40), (on, 40), || true));
            assert!(!still_so(pause, (on, 40), (Mode::Boost as u8, 40), || true), "another mode");
            assert!(!still_so(pause, (on, 40), (on, 72), || true), "the same mode, given anew");
        }
        assert!(!still_so(true, (on, 40), (on, 40), || false), "frame generation has begun");
        assert!(still_so(false, (on, 40), (on, 40), || false), "a pause ends all the same");
    }

    #[test]
    fn times_too_large_to_add_up_are_no_reading() {
        let mut rows = frames(1, 30, 10_000, 1);
        for row in &mut rows {
            row.timing.present = [1, u64::MAX];
        }
        assert_eq!(read(&rows, 0, 30), None);
    }

    #[test]
    fn a_refused_call_leaves_the_sleep_as_the_driver_has_it() {
        let (state, paused) = (State::default(), AtomicBool::new(false));
        assert_eq!(switch(&state, &paused, true, |_| -3), Some(-3));
        assert!(!paused.load(Relaxed), "a refused pause keeps the sleep");
        assert_eq!(switch(&state, &paused, true, |_| 0), Some(0));
        assert!(paused.load(Relaxed));
        assert_eq!(switch(&state, &paused, false, |_| -1), Some(-1));
        assert!(paused.load(Relaxed), "the driver still has the mode off");
        let mut limit = Limit::new();
        assert!(feed(&mut limit, 4, 70, 0));
        limit.refused();
        assert!(!feed(&mut limit, 15, 70, 0));
        assert!(feed(&mut limit, 1, 70, 0));
    }
}
