//! `LARP_DEFER_LISTS=auto`: whether threads of ours translate the lists
//! written down, chosen by trying both while the title runs.
//!
//! Why: testers' A/Bs of the deferral (larpcity/larp#2837) split by machine.
//! Where cores sit idle (an 18-core Xeon, 12- and 16-core Ryzens under
//! Linux, X3D parts) our threads take the translation off the title's
//! render workers and frames are 12-24% shorter. Where the title already
//! keeps the cores busy (a 5700G, a 5900X under Windows with an RTX 4090),
//! our threads compete with the title's, the submission waits for a list a
//! descheduled thread of ours holds, and frames come long and short in turn.
//! Neither core counts nor cache sizes told the two apart beforehand; the
//! frames themselves do.
//!
//! How: the lists are always written down (`thin`); what changes is who
//! translates a chunk handed over. Deferring, threads of ours do; not, the
//! title's thread that recorded it does, at once, as before the deferral
//! (`Front::hand_over`). The switch takes effect at the next chunk, keeps
//! the chunks of a list in order (a list already with a thread of ours
//! stays with it) and needs no other change to a list.
//!
//! [`Adapt`] tries each way for a [`WINDOW`] in turn, [`PAIRS`] times, then
//! keeps the faster for [`HOLD`] and tries again ([`RETRY`] after a trial
//! that could compare too few pairs, up to [`AGAIN_MOST`] doublings of the hold
//! where the same way was clearly the faster trial after trial). A trial after a clear
//! one ends after its first [`CONFIRM`] pairs if they all say the same again.
//! A window is scored by its
//! mean frame time, plus half the mean change from one frame to the next
//! (uneven frames count against a way even when the mean is shorter), plus a
//! quarter of how far its longest frame lies above the mean (a way that
//! hitches loses though its mean is shorter: the window's longest of ~30-60
//! frames is its p97-p98). Only
//! neighbouring windows of a like load are compared (draws a frame within
//! [`LIKE_DRAWS`]), as the title's load moves with the camera. Deferring is
//! kept only if it wins by [`MARGIN`] in most pairs; a tie keeps the title's
//! threads, which costs less processor time.

use std::time::{Duration, Instant};

/// How long each way is tried at a time.
pub(super) const WINDOW: Duration = Duration::from_millis(1000);
/// What of a window is not counted: lists recorded before the switch are
/// still being submitted.
const SETTLE: Duration = Duration::from_millis(200);
/// Windows of each way per trial.
pub(super) const PAIRS: usize = 6;
/// How long the better way is kept before the next trial.
pub(super) const HOLD: Duration = Duration::from_secs(60);
/// Where one way is clearly the faster, each trial is half a dozen seconds of
/// worse frames: the hold doubles with each trial in a row that says the same, this
/// often at most (8 minutes). For either way: with our threads the faster (an 8 GB
/// card, 35.8 fps in the holds) a trial of 12 s in every 72 s cost 15% of the frame
/// rate while it ran, in 42 of 44 trials, for as long as the title ran.
const AGAIN_MOST: u32 = 3;
/// The pairs that are enough to keep a way the trial before clearly found the faster,
/// where every one of them finds it so again: 4 s of trial for 12.
const CONFIRM: usize = 2;
/// After a trial that could compare too few pairs (menus, a loading screen),
/// how long until the next: not [`HOLD`], which kept the title's threads for
/// the first ~33 s in the world after every start (JokieDev on #3863, -12%).
pub(super) const RETRY: Duration = Duration::from_secs(5);
/// Neighbouring windows are compared only if their draws a frame are within
/// this share of each other.
const LIKE_DRAWS: f64 = 0.20;
/// Below this many draws a frame (menus, loading screens) a window says
/// nothing about the world and is not counted.
const FEW_DRAWS: f64 = 500.0;
/// The share by which deferring must score better in a pair to count as a
/// win.
const MARGIN: f64 = 0.03;
/// The weight of the frame-to-frame change in a window's score.
const UNEVEN: f64 = 0.5;
/// The weight of the longest frame's distance above the mean.
const TAIL: f64 = 0.25;

/// A window's frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Window {
    frames: u32,
    /// Sum of the frame times, ms.
    ms: f64,
    /// Sum of the changes from one frame time to the next, ms.
    steps: f64,
    steps_n: u32,
    draws: f64,
    /// The longest frame, ms.
    worst: f64,
}

impl Window {
    fn add(&mut self, ms: f64, step: Option<f64>, draws: f64) {
        self.frames += 1;
        self.ms += ms;
        self.worst = self.worst.max(ms);
        self.draws += draws;
        if let Some(step) = step {
            self.steps += step;
            self.steps_n += 1;
        }
    }

    fn draws(&self) -> f64 {
        self.draws / f64::from(self.frames.max(1))
    }

    /// Mean frame time, plus [`UNEVEN`] times the mean change from one frame
    /// to the next, plus [`TAIL`] times the longest frame's distance above the
    /// mean, ms; `None` if the window says nothing.
    fn score(&self) -> Option<f64> {
        if self.frames < 3 || self.draws() < FEW_DRAWS {
            return None;
        }
        let mean = self.ms / f64::from(self.frames);
        let uneven = if self.steps_n > 0 { self.steps / f64::from(self.steps_n) } else { 0.0 };
        Some(mean + UNEVEN * uneven + TAIL * (self.worst - mean).max(0.0))
    }
}

/// What a trial found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Verdict {
    pub(super) defer: bool,
    /// Pairs compared, and of them those deferring won.
    pub(super) pairs: usize,
    pub(super) wins: usize,
    /// Median over the pairs of the score with our threads over the score
    /// without (below 1: deferring better).
    pub(super) ratio: f64,
    /// Whether the pairs were enough to say something about the two ways.
    decided: bool,
    /// The trials in a row before this one that clearly found the same way the faster,
    /// if this one did too.
    again: u32,
}

impl Verdict {
    /// Duration until the next trial; also used by the line reporting this decision.
    pub(super) fn duration(self) -> Duration {
        if self.decided { HOLD * (1 << self.again.min(AGAIN_MOST)) } else { RETRY }
    }

    /// The way this trial clearly found the faster (deferring or not); `None` for a
    /// near tie, or where nothing was decided.
    fn clear(self) -> Option<bool> {
        if !self.decided {
            None
        } else if self.defer {
            Some(true)
        } else {
            (self.ratio > 1.0 + MARGIN).then_some(false)
        }
    }
}

/// The score deferring over the score not, of a (deferring, not) pair of windows;
/// `None` if the two cannot be compared.
fn ratio((on, off): &(Window, Window)) -> Option<f64> {
    let (a, b) = (on.score()?, off.score()?);
    let (da, db) = (on.draws(), off.draws());
    ((da - db).abs() <= LIKE_DRAWS * da.max(db)).then_some(a / b)
}

/// Whether the first [`CONFIRM`] pairs of a trial all find `faster` (deferring or not)
/// the faster way by more than [`MARGIN`].
fn confirmed(pairs: &[(Window, Window)], faster: bool) -> bool {
    pairs.len() == CONFIRM
        && pairs.iter().all(|pair| {
            ratio(pair).is_some_and(|r| if faster { r < 1.0 - MARGIN } else { r > 1.0 + MARGIN })
        })
}

/// Decides from pairs of (deferring, not) windows; `confirms` where they are
/// [`confirmed`], few as they are.
pub(super) fn verdict(pairs: &[(Window, Window)], confirms: bool) -> Verdict {
    let mut ratios: Vec<f64> = pairs.iter().filter_map(ratio).collect();
    let wins = ratios.iter().filter(|&&r| r < 1.0 - MARGIN).count();
    ratios.sort_by(f64::total_cmp);
    let n = ratios.len();
    let ratio = if n == 0 { 1.0 } else if n % 2 == 1 { ratios[n / 2] } else { (ratios[n / 2 - 1] + ratios[n / 2]) / 2.0 };
    // Most pairs, and at least half the trial's (a trial of few usable
    // pairs keeps the title's threads).
    let decided = confirms || n * 2 >= PAIRS;
    let defer = decided && wins * 2 > n && ratio < 1.0 - MARGIN;
    Verdict { defer, pairs: n, wins, ratio, decided, again: 0 }
}

#[derive(Debug)]
enum Phase {
    /// Trying: the window under way, deferring or not, and the windows so
    /// far (deferring's waits for its pair).
    Trying { since: Instant, defer: bool, window: Window, waiting: Option<Window>, pairs: Vec<(Window, Window)> },
    /// Keeping a way until `until`.
    Keeping { until: Instant },
}

/// The controller: told of each presented frame, says which way to
/// translate.
#[derive(Debug)]
pub(super) struct Adapt {
    defer: bool,
    phase: Phase,
    last: Option<Instant>,
    last_ms: Option<f64>,
    drawn: Option<u64>,
    /// The way the last deciding trial clearly found the faster (deferring or not).
    faster: Option<bool>,
    /// The trials in a row that clearly found [`Self::faster`] so.
    again: u32,
}

impl Adapt {
    /// Starts trying at `now`, deferring first.
    pub(super) fn new(now: Instant) -> Self {
        Adapt {
            defer: true,
            phase: Phase::Trying { since: now, defer: true, window: Window::default(), waiting: None, pairs: Vec::new() },
            last: None,
            last_ms: None,
            drawn: None,
            faster: None,
            again: 0,
        }
    }

    /// Whether threads of ours translate now.
    pub(super) fn defer(&self) -> bool {
        self.defer
    }

    /// A frame presented at `now`, with `drawn` draws counted so far. A
    /// verdict when a trial ends.
    pub(super) fn frame(&mut self, now: Instant, drawn: u64) -> Option<Verdict> {
        let ms = self.last.map(|l| now.saturating_duration_since(l).as_secs_f64() * 1000.0);
        let draws = self.drawn.map(|d| drawn.saturating_sub(d) as f64);
        let step = match (ms, self.last_ms) {
            (Some(a), Some(b)) => Some((a - b).abs()),
            _ => None,
        };
        self.last = Some(now);
        self.last_ms = ms;
        self.drawn = Some(drawn);
        match &mut self.phase {
            Phase::Keeping { until } => {
                if now >= *until {
                    self.defer = true;
                    self.phase = Phase::Trying {
                        since: now,
                        defer: true,
                        window: Window::default(),
                        waiting: None,
                        pairs: Vec::new(),
                    };
                }
                None
            }
            Phase::Trying { since, defer, window, waiting, pairs } => {
                let into = now.saturating_duration_since(*since);
                if let (Some(ms), Some(draws)) = (ms, draws)
                    && into >= SETTLE
                {
                    window.add(ms, step, draws);
                }
                if into < WINDOW {
                    return None;
                }
                let done = std::mem::take(window);
                if *defer {
                    *waiting = Some(done);
                } else if let Some(on) = waiting.take() {
                    pairs.push((on, done));
                }
                *defer = !*defer;
                *since = now;
                self.defer = *defer;
                let confirms = self.faster.is_some_and(|faster| confirmed(pairs, faster));
                if pairs.len() < PAIRS && !confirms {
                    return None;
                }
                let mut v = verdict(pairs, confirms);
                self.defer = v.defer;
                // (A trial of too few pairs says nothing about either way.)
                if v.decided {
                    let clear = v.clear();
                    v.again = if clear.is_some() && clear == self.faster { self.again } else { 0 };
                    self.again = if clear.is_some() { v.again.saturating_add(1) } else { 0 };
                    self.faster = clear;
                }
                let next = v.duration();
                self.phase = Phase::Keeping { until: now + next };
                Some(v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of `ms` each (alternating `ms + jitter` and `ms - jitter`) with
    /// `draws` draws, deferring or not, for `secs` seconds from `at`.
    fn run(a: &mut Adapt, at: &mut Instant, drawn: &mut u64, secs: f64, frame: impl Fn(bool, u64) -> (f64, u64)) -> Vec<Verdict> {
        let end = *at + Duration::from_secs_f64(secs);
        let mut out = Vec::new();
        let mut n = 0;
        while *at < end {
            let (ms, draws) = frame(a.defer(), n);
            n += 1;
            *at += Duration::from_secs_f64(ms / 1000.0);
            *drawn += draws;
            out.extend(a.frame(*at, *drawn));
        }
        out
    }

    #[test]
    fn deferring_is_kept_where_it_makes_frames_shorter() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, |defer, _| (if defer { 25.0 } else { 33.0 }, 6000));
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].defer, "{v:?}");
        assert_eq!(v[0].pairs, PAIRS);
        assert!(a.defer());
    }

    #[test]
    fn the_titles_threads_are_kept_where_deferring_is_slower() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, |defer, _| (if defer { 52.0 } else { 48.0 }, 11_700));
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(!v[0].defer, "{v:?}");
        assert!(!a.defer());
    }

    #[test]
    fn a_way_that_loses_trial_after_trial_is_tried_less_often() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 1200.0, |defer, _| (if defer { 52.0 } else { 48.0 }, 11_700));
        let holds: Vec<u64> = v.iter().map(|v| v.duration().as_secs()).collect();
        assert_eq!(holds, [60, 120, 240, 480, 480], "{v:?}");
        // The first the other way wins starts the count anew.
        let v = run(&mut a, &mut at, &mut drawn, 600.0, |defer, _| (if defer { 25.0 } else { 33.0 }, 6000));
        assert!(v[0].defer && v[0].pairs == PAIRS, "{v:?}");
        assert_eq!(v[0].duration(), HOLD, "{v:?}");
    }

    /// Our threads the faster way, trial after trial: the trials cost frames too, so they
    /// come less often and end early.
    #[test]
    fn a_way_that_wins_trial_after_trial_is_tried_less_often_and_shorter() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let slow = std::cell::Cell::new(0.0);
        let v = run(&mut a, &mut at, &mut drawn, 1200.0, |defer, _| {
            if !defer {
                slow.set(slow.get() + 33.0 / 1000.0);
            }
            (if defer { 25.0 } else { 33.0 }, 6000)
        });
        assert!(v.iter().all(|v| v.defer), "{v:?}");
        let holds: Vec<u64> = v.iter().map(|v| v.duration().as_secs()).collect();
        assert_eq!(holds, [60, 120, 240, 480, 480], "{v:?}");
        let pairs: Vec<usize> = v.iter().map(|v| v.pairs).collect();
        assert_eq!(pairs, [PAIRS, CONFIRM, CONFIRM, CONFIRM, CONFIRM], "{v:?}");
        // The seconds in the slower way, in 20 minutes: 6 in the first trial, 2 in each after.
        assert!((13.0..16.0).contains(&slow.get()), "{}", slow.get());
    }

    #[test]
    fn a_trial_that_does_not_say_the_same_again_is_run_whole() {
        let ours = |defer: bool, _: u64| (if defer { 25.0 } else { 33.0 }, 6000);
        // Then the other way is the faster, or neither is.
        for (other, defers) in [((40.0, 33.0), false), ((33.0, 33.0), false)] {
            let (mut at, mut drawn) = (Instant::now(), 0);
            let mut a = Adapt::new(at);
            let v = run(&mut a, &mut at, &mut drawn, 14.0, ours);
            assert!(v[0].defer, "{v:?}");
            let v = run(&mut a, &mut at, &mut drawn, 76.0, |defer, _| (if defer { other.0 } else { other.1 }, 6000));
            assert_eq!(v.len(), 1, "{v:?}");
            assert_eq!((v[0].defer, v[0].pairs, v[0].duration()), (defers, PAIRS, HOLD), "{v:?}");
        }
    }

    /// Near ties cost nothing to try, and the load may soon tell the ways apart.
    #[test]
    fn a_tie_trial_after_trial_keeps_the_plain_hold() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 300.0, |_, _| (16.7, 7000));
        assert!(v.len() >= 4 && v.iter().all(|v| v.duration() == HOLD && v.pairs == PAIRS), "{v:?}");
    }

    /// Loading screens in between decide nothing, so they do not forget what was found.
    #[test]
    fn a_trial_that_decides_nothing_keeps_the_count() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let ours = |defer: bool, _: u64| (if defer { 25.0 } else { 33.0 }, 6000);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, ours);
        assert_eq!(v[0].duration(), HOLD);
        let v = run(&mut a, &mut at, &mut drawn, 74.0, |_, _| (16.0, 120));
        assert_eq!(v.last().map(|v| v.duration()), Some(RETRY), "{v:?}");
        let v = run(&mut a, &mut at, &mut drawn, 20.0, ours);
        assert!(v[0].defer, "{v:?}");
        assert_eq!(v[0].duration(), HOLD * 2, "{v:?}");
    }

    #[test]
    fn a_shorter_mean_with_frames_long_and_short_in_turn_loses() {
        // The 5900X + RTX 4090 report: deferring a little shorter on average
        // but each frame 35 ms off the one before.
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 16.0, |defer, n| {
            if defer { (if n % 2 == 0 { 30.0 } else { 62.0 }, 12_000) } else { (47.0, 11_800) }
        });
        assert!(!v[0].defer, "{v:?}");
    }

    #[test]
    fn a_shorter_mean_with_a_hitch_every_second_loses() {
        // jfm1894 on #3863: a mean ~19% shorter, but one 80 ms frame in each
        // window; without the tail in the score deferring would win.
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 16.0, |defer, n| {
            if defer { (if n % 30 == 0 { 80.0 } else { 25.0 }, 6000) } else { (33.0, 6000) }
        });
        assert!(!v[0].defer, "{v:?}");
    }

    #[test]
    fn a_tie_keeps_the_titles_threads() {
        // At a frame-rate cap both ways give the same frames.
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, |_, _| (16.7, 7000));
        assert!(!v[0].defer, "{v:?}");
    }

    #[test]
    fn menus_and_loading_screens_decide_nothing() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, |defer, _| (if defer { 10.0 } else { 16.0 }, 120));
        assert_eq!(v[0].pairs, 0, "{v:?}");
        assert!(!v[0].defer);
    }

    #[test]
    fn a_trial_in_the_menus_is_retried_soon_not_held() {
        // JokieDev on #3863: the menus' trial (no usable pairs) held the
        // title's threads for HOLD, about 33 s into the world.
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let menus = run(&mut a, &mut at, &mut drawn, 14.0, |defer, _| (if defer { 10.0 } else { 16.0 }, 120));
        assert_eq!(menus[0].pairs, 0, "{menus:?}");
        assert_eq!(menus[0].duration(), RETRY);
        // In the world, well inside HOLD: a real trial has decided already.
        let world = run(&mut a, &mut at, &mut drawn, 20.0, |defer, _| (if defer { 25.0 } else { 33.0 }, 6000));
        assert_eq!(world.len(), 1, "{world:?}");
        assert!(world[0].defer && world[0].pairs == PAIRS, "{world:?}");
        assert_eq!(world[0].duration(), HOLD);
        assert!(a.defer());
    }

    #[test]
    fn windows_of_unlike_load_are_not_compared() {
        let on = Window { frames: 40, ms: 40.0 * 25.0, steps: 0.0, steps_n: 39, draws: 40.0 * 4000.0, worst: 25.0 };
        let off = Window { frames: 30, ms: 30.0 * 33.0, steps: 0.0, steps_n: 29, draws: 30.0 * 9000.0, worst: 33.0 };
        let v = verdict(&[(on, off); PAIRS], false);
        assert!(!confirmed(&[(on, off); CONFIRM], true));
        assert_eq!(v.pairs, 0);
        assert!(!v.defer);
    }

    #[test]
    fn the_way_is_kept_for_the_hold_then_tried_again() {
        let (mut at, mut drawn) = (Instant::now(), 0);
        let mut a = Adapt::new(at);
        let v = run(&mut a, &mut at, &mut drawn, 14.0, |defer, _| (if defer { 25.0 } else { 33.0 }, 6000));
        assert_eq!(v.len(), 1);
        // Kept: no trial (no switching) until the hold ends.
        let mut switched = false;
        let end = at + HOLD - Duration::from_secs(1);
        while at < end {
            at += Duration::from_millis(25);
            drawn += 6000;
            assert!(a.frame(at, drawn).is_none());
            switched |= !a.defer();
        }
        assert!(!switched);
        // Then tried again, and the second trial ends with a verdict too.
        let v = run(&mut a, &mut at, &mut drawn, 16.0, |defer, _| (if defer { 40.0 } else { 33.0 }, 6000));
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(!v[0].defer);
    }
}
