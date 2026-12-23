//! `smooth_throttle` / `LARP_SMOOTH_THROTTLE` (off by default): the keys for
//! throttle and brake press their trigger down over a set time at the wheel,
//! instead of all the way at once. Letting go acts at once.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const DEFAULT_MS: f32 = 250.0;
const MIN_MS: f32 = 50.0;
const MAX_MS: f32 = 1000.0;
/// Where a press starts, so that a tap does something.
const START: f32 = 0.25;
/// Longer than this between two polls, the levels start again.
const GAP_US: u64 = 250_000;

struct Pedals {
    /// From [`START`] to all the way down. None: off.
    ms: Option<f32>,
    /// Left trigger (brake), right trigger (throttle).
    levels: [f32; 2],
    last_us: u64,
}

/// Whether [`Pedals::ms`] is set: read ahead of the lock, so that a poll with
/// the setting off takes none. Changed under the lock only.
static ON: AtomicBool = AtomicBool::new(false);

static PEDALS: Mutex<Pedals> = Mutex::new(Pedals { ms: None, levels: [0.0; 2], last_us: 0 });

/// A blank value and the switch words for off give None, those for on the
/// default, and a number above 0 that many milliseconds, within the limits.
pub(super) fn parse(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    match larp_core::switch::on_off(raw) {
        Some(on) => on.then_some(DEFAULT_MS),
        None => raw
            .parse::<f32>()
            .ok()
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .map(|ms| ms.clamp(MIN_MS, MAX_MS)),
    }
}

pub(super) fn set(ms: Option<f32>) {
    let mut p = PEDALS.lock().unwrap_or_else(|e| e.into_inner());
    *p = Pedals { ms, levels: [0.0; 2], last_us: 0 };
    ON.store(ms.is_some(), Ordering::Relaxed);
}

/// Lets go of both, as when the keys stop being read.
pub(super) fn let_go() {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let mut p = PEDALS.lock().unwrap_or_else(|e| e.into_inner());
    p.levels = [0.0; 2];
}

/// The triggers to give the game for those the keys ask for. `at_wheel`:
/// whether they are throttle and brake now; if not they pass as they are.
pub(super) fn poll(asked: [f32; 2], at_wheel: bool, now_us: impl FnOnce() -> u64) -> [f32; 2] {
    if !ON.load(Ordering::Relaxed) {
        return asked;
    }
    let mut p = PEDALS.lock().unwrap_or_else(|e| e.into_inner());
    // (Turned off since.)
    if p.ms.is_none() {
        return asked;
    }
    p.step(asked, at_wheel, now_us())
}

impl Pedals {
    fn step(&mut self, asked: [f32; 2], at_wheel: bool, now_us: u64) -> [f32; 2] {
        let gone = now_us.saturating_sub(self.last_us);
        self.last_us = now_us;
        let Some(ms) = self.ms.filter(|_| at_wheel) else {
            // (Kept, so that a throttle held through the weapon wheel stays down.)
            self.levels = asked;
            return asked;
        };
        if gone > GAP_US {
            self.levels = [0.0; 2];
        }
        let more = (1.0 - START) * gone as f32 / (ms * 1000.0);
        for (level, asked) in self.levels.iter_mut().zip(asked) {
            let next = if *level < START { START } else { *level + more };
            *level = next.min(asked);
        }
        self.levels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pedals(ms: f32) -> Pedals {
        Pedals { ms: Some(ms), levels: [0.0; 2], last_us: 1_000_000 }
    }

    #[test]
    fn with_the_setting_off_a_poll_takes_no_lock_and_reads_no_clock() {
        // Held here: a poll that wants the lock finds it taken by its own thread.
        let _held = PEDALS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!ON.load(Ordering::Relaxed), "off unless asked");
        assert_eq!(poll([1.0, 0.3], true, || panic!("the clock")), [1.0, 0.3]);
        let_go();
    }

    #[test]
    fn a_held_key_presses_the_trigger_down_over_the_time_set() {
        // However often it is polled.
        for polls in [5, 25, 100] {
            let mut p = pedals(200.0);
            let at = |i: u64| 1_010_000 + i * 200_000 / polls;
            assert_eq!(p.step([0.0, 1.0], true, at(0)), [0.0, START], "a tap does something");
            let mut last = START;
            for i in 1..polls {
                let [brake, throttle] = p.step([0.0, 1.0], true, at(i));
                assert!(brake == 0.0 && throttle > last && throttle < 1.0, "{polls} polls: {throttle}");
                last = throttle;
            }
            let [_, down] = p.step([0.0, 1.0], true, at(polls) + 1_000);
            assert_eq!(down, 1.0, "{polls} polls");
        }
    }

    #[test]
    fn letting_go_acts_at_once_and_the_other_pedal_starts_low() {
        let mut p = pedals(200.0);
        p.levels = [0.0, 1.0];
        assert_eq!(p.step([1.0, 0.0], true, 1_010_000), [START, 0.0]);
        assert_eq!(p.step([0.0, 0.0], true, 1_020_000), [0.0, 0.0]);
    }

    #[test]
    fn away_from_the_wheel_the_triggers_pass_and_a_held_throttle_stays_down() {
        let mut p = pedals(200.0);
        assert_eq!(p.step([1.0, 0.4], false, 1_010_000), [1.0, 0.4]);
        assert_eq!(p.step([0.0, 1.0], false, 1_020_000), [0.0, 1.0]);
        assert_eq!(p.step([0.0, 1.0], true, 1_030_000), [0.0, 1.0]);
        // Not after a pause without polls.
        assert_eq!(p.step([0.0, 1.0], true, 1_030_001 + GAP_US), [0.0, START]);
    }

    #[test]
    fn a_soft_press_is_never_made_stronger() {
        let mut p = pedals(50.0);
        for i in 1..20 {
            assert!(p.step([0.1, 0.6], true, 1_000_000 + i * 10_000)[1] <= 0.6);
        }
        assert_eq!(p.levels, [0.1, 0.6]);
    }

    #[test]
    fn the_setting_is_a_switch_or_a_time() {
        for off in ["", " ", "0", "off", "no", "-5", "nan", "inf", "fast"] {
            assert_eq!(parse(off), None, "{off:?}");
        }
        for on in ["1", "on", " true "] {
            assert_eq!(parse(on), Some(DEFAULT_MS), "{on:?}");
        }
        assert_eq!(["10", "400", "9000"].map(parse), [Some(MIN_MS), Some(400.0), Some(MAX_MS)]);
    }
}
