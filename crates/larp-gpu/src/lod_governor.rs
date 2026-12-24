//! `LARP_LOD_GOVERNOR=<frames a second>`: the title's object detail distance made shorter while the
//! card has more work than the frame rate asked for leaves it time for, and long again after. Off
//! unless set: it buys frames with detail.
//!
//! Every [`WINDOW`] the card's work a frame is taken from the card's clock (the window less the time
//! neither host queue had anything of ours, by the frames the title presented) and compared with the
//! time a frame may take. Work given to a queue counts until it is finished, also while the queue
//! waits for something. Frames made by frame generation do not count: the target is the title's own
//! frame rate. A frame rate the processor limits leaves the card idle and lowers nothing.
//!
//! The result is a factor of 0.75 to 1 in steps of 0.025, which `larp_hle::settings` multiplies the
//! player's own distance by. A window in which the title was paused or showed its front end or map
//! over a world it still draws decides nothing. Without the world (few draws, whatever else the title
//! says) and without the clock's idle time (a queue it does
//! not watch would make the card look busy all the time) the factor is 1.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the work is measured for one decision.
const WINDOW: Duration = Duration::from_secs(2);
/// Below this many draws a frame the title shows no world (menus, loading screens).
const FEW_DRAWS: u64 = 500;
/// Fewer frames than this in a window say nothing.
const FEW_FRAMES: u32 = 5;
/// The factor's step, and the most of them it goes below 1.
const STEP: f32 = 0.025;
const MOST_STEPS: u32 = 10;

/// The share of the frame's time the card worked, above which the factor goes down by four steps, by
/// two, and below which it may go up by one.
const HEAVY: f64 = 1.08;
const FULL: f64 = 0.98;
const LIGHT: f64 = 0.85;

/// The title is paused or shows its front end or map; said by `larp-hle` each frame ([`factor`]).
static AWAY: AtomicBool = AtomicBool::new(false);
/// Steps the factor is below 1.
static STEPS: AtomicU32 = AtomicU32::new(0);

/// The frame rate asked for; `None` while the governor is off.
fn target() -> Option<f64> {
    static TARGET: OnceLock<Option<f64>> = OnceLock::new();
    *TARGET.get_or_init(|| {
        let asked = larp_core::switch::number::<f64>("LARP_LOD_GOVERNOR")?;
        let target = target_of(asked);
        match target {
            Some(fps) => tracing::info!(
                "object detail governor: on for {fps} title frames a second; the object detail distance goes down to \
                 {:.0}% of yours while the card is over that (LARP_LOD_GOVERNOR)",
                100.0 * factor_of(MOST_STEPS)
            ),
            None if asked != 0.0 => {
                tracing::warn!("LARP_LOD_GOVERNOR={asked} is not a frame rate from 20 to 240: the governor stays off");
            }
            None => {}
        }
        target
    })
}

fn target_of(asked: f64) -> Option<f64> {
    (20.0..=240.0).contains(&asked).then_some(asked)
}

/// Whether the governor is on.
pub fn enabled() -> bool {
    target().is_some()
}

fn factor_of(steps: u32) -> f32 {
    1.0 - STEP * steps.min(MOST_STEPS) as f32
}

/// What the player's object detail distance is to be multiplied by now, above 0 and at most 1; `None`
/// while the governor is off. `playing`: the title is neither paused nor in its front end or map.
pub fn factor(playing: bool) -> Option<f32> {
    target()?;
    if !playing {
        AWAY.store(true, Ordering::Relaxed);
    }
    Some(factor_of(STEPS.load(Ordering::Relaxed)))
}

/// What a window of frames says.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Load {
    /// The card's work a frame over the time a frame may take.
    World(f64),
    /// Nothing about the world as it is played: drawn behind a pause, too few frames.
    Unknown,
    /// No world is shown, or the card's idle time is not known.
    None,
}

/// The control: steps below full detail, and how many light windows came in a row.
#[derive(Debug, Default)]
struct Control {
    steps: u32,
    light: u32,
}

impl Control {
    /// Down at once, up by one step a window from the second light one in a row: a turn of the camera
    /// is no headroom.
    fn window(&mut self, load: Load) {
        let light = std::mem::take(&mut self.light);
        match load {
            Load::None => self.steps = 0,
            Load::Unknown => {}
            Load::World(load) if load > HEAVY => self.steps = (self.steps + 4).min(MOST_STEPS),
            Load::World(load) if load > FULL => self.steps = (self.steps + 2).min(MOST_STEPS),
            Load::World(load) if load < LIGHT => {
                self.light = light + 1;
                if self.light >= 2 {
                    self.steps = self.steps.saturating_sub(1);
                }
            }
            Load::World(_) => {}
        }
    }
}

/// A window under way.
#[derive(Clone, Copy, Debug)]
struct Window {
    since: Instant,
    /// The card's idle time and the draws counted so far when it began.
    idle: Option<Duration>,
    drawn: u64,
    frames: u32,
}

impl Window {
    fn load(&self, now: Instant, idle: Option<Duration>, drawn: u64, away: bool, fps: f64) -> Load {
        let (Some(before), Some(after)) = (self.idle, idle) else {
            return Load::None;
        };
        if self.frames < FEW_FRAMES {
            return Load::Unknown;
        }
        // Ahead of `away`, which the front end and a loading screen are too: what the last world
        // asked for would stay for as long as they show.
        if drawn.saturating_sub(self.drawn) < FEW_DRAWS * u64::from(self.frames) {
            return Load::None;
        }
        if away {
            return Load::Unknown;
        }
        let work = now.saturating_duration_since(self.since).saturating_sub(after.saturating_sub(before));
        Load::World(work.as_secs_f64() / f64::from(self.frames) * fps)
    }
}

/// A frame the title presented. `idle`: how long neither host queue had anything of ours so far, the
/// stretch under way included; `None` while that is not counted.
pub(crate) fn frame(now: Instant, idle: impl FnOnce() -> Option<Duration>) {
    let Some(fps) = target() else { return };
    static STATE: Mutex<(Option<Window>, Control)> = Mutex::new((None, Control { steps: 0, light: 0 }));
    // Lock order: governor STATE -> host card-clock state via `idle()` at a
    // window boundary. Keep this order if either side gains callbacks.
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (window, control) = &mut *state;
    if let Some(w) = window {
        w.frames += 1;
        if now.saturating_duration_since(w.since) < WINDOW {
            return;
        }
    }
    let (idle, drawn) = (idle(), crate::draw::drawn());
    let away = AWAY.swap(false, Ordering::Relaxed);
    if let Some(w) = window {
        let load = w.load(now, idle, drawn, away, fps);
        let was = control.steps;
        control.window(load);
        if control.steps != was {
            STEPS.store(control.steps, Ordering::Relaxed);
            tracing::info!(
                "object detail governor: {:.3} of your distance, was {:.3} ({load:?}; 1 is the card's whole time at {fps} \
                 frames a second)",
                factor_of(control.steps),
                factor_of(was)
            );
        }
    }
    *window = Some(Window { since: now, idle, drawn, frames: 0 });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(loads: &[f64]) -> f32 {
        let mut c = Control::default();
        loads.iter().for_each(|&l| c.window(Load::World(l)));
        factor_of(c.steps)
    }

    #[test]
    fn detail_goes_down_at_once_and_up_slowly() {
        assert_eq!(after(&[0.9]), 1.0);
        assert_eq!(after(&[1.2]), 0.9);
        assert_eq!(after(&[1.0]), 0.95);
        assert_eq!(after(&[1.2, 1.2, 1.2, 1.2]), 0.75, "never below three quarters");
        assert_eq!(after(&[1.2, 0.9, 0.9]), 0.9, "between the two limits it stays");
        assert_eq!(after(&[1.2, 0.5]), 0.9, "one light window is not enough");
        assert_eq!(after(&[1.2, 0.5, 0.9, 0.5]), 0.9, "nor are two that do not follow each other");
        assert_eq!(after(&[1.2, 0.5, 0.5]), 0.925);
        assert_eq!(after(&[1.0, 0.5, 0.5, 0.5, 0.5, 0.5]), 1.0, "never above the player's own");
    }

    #[test]
    fn a_pause_decides_nothing_and_no_world_gives_full_detail() {
        let mut c = Control::default();
        c.window(Load::World(1.2));
        c.window(Load::World(0.5));
        c.window(Load::Unknown);
        c.window(Load::World(0.5));
        assert_eq!(c.steps, 4, "a pause ends a row of light windows");
        c.window(Load::None);
        assert_eq!(c.steps, 0);
    }

    #[test]
    fn leaving_a_heavy_world_for_the_front_end_gives_full_detail_and_a_pause_does_not() {
        let since = Instant::now();
        let now = since + WINDOW;
        let w = Window { since, idle: Some(Duration::ZERO), drawn: 0, frames: 50 };
        let steps_after = |drawn: u64, away: bool| {
            let mut c = Control::default();
            c.window(w.load(now, Some(Duration::ZERO), 300_000, false, 50.0));
            assert_eq!(c.steps, 4, "the world is too much");
            c.window(w.load(now, Some(Duration::ZERO), drawn, away, 50.0));
            c.steps
        };
        assert_eq!(steps_after(300_000, true), 4, "paused, or the map over the world");
        assert_eq!(steps_after(2_000, true), 0, "the front end");
        assert_eq!(steps_after(2_000, false), 0);
    }

    #[test]
    fn a_window_counts_the_cards_work_only() {
        let since = Instant::now();
        let now = since + Duration::from_secs(2);
        let idle = |ms| Some(Duration::from_millis(ms));
        let w = Window { since, idle: idle(500), drawn: 1_000, frames: 50 };
        // 2 s with 1 s idle: 20 ms a frame, at 50 frames a second the whole of it.
        assert_eq!(w.load(now, idle(1_500), 301_000, false, 50.0), Load::World(1.0));
        assert_eq!(w.load(now, idle(1_500), 301_000, false, 25.0), Load::World(0.5));
        // Clocks that disagree by more than the window: no work, not a wrapped one.
        assert_eq!(w.load(now, idle(9_000), 301_000, false, 50.0), Load::World(0.0));
        assert_eq!(w.load(now, idle(1_500), 301_000, true, 50.0), Load::Unknown, "paused, the world drawn");
        assert_eq!(w.load(now, idle(1_500), 2_000, true, 50.0), Load::None, "the front end or a loading screen");
        assert_eq!(w.load(now, idle(1_500), 2_000, false, 50.0), Load::None, "a menu's draws");
        assert_eq!(w.load(now, None, 301_000, false, 50.0), Load::None, "a queue nobody watches");
        let started = Window { idle: None, ..w };
        assert_eq!(started.load(now, idle(1_500), 301_000, false, 50.0), Load::None);
        let few = Window { frames: 2, ..w };
        assert_eq!(few.load(now, idle(1_500), 301_000, false, 50.0), Load::Unknown);
    }

    #[test]
    fn only_a_frame_rate_turns_it_on() {
        for (asked, on) in [(45.0, true), (20.0, true), (240.0, true), (0.0, false), (1.0, false), (f64::NAN, false)] {
            assert_eq!(target_of(asked).is_some(), on, "{asked}");
        }
    }
}
