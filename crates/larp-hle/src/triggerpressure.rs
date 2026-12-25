//! Partial pressure on a pad trigger from a mouse button.
//!
//! Some minigames read a trigger as a value, and a button sent as a key is 0
//! or 1. While such a minigame is on and the button is bound there to a
//! trigger's action, `crate::nativekbm` sends the button as a value at every
//! update of the device:
//! - held, the value rises by `rise` a second up to the full press;
//! - a wheel notch while it is held sets the value by `step` and keeps it
//!   there for as long as the button stays down;
//! - let go, the value falls by `fall` a second: a mouse has no travel, so
//!   holding and letting go in a rhythm keeps it on a level;
//! - back to 0 when the title waits for a release: the action is on and
//!   reads 0 while the button sends a value ([`Rearm`]).
//!
//! The event is the title's own one of a key, with the value in between.
//!
//! `LARP_TRIGGER_PRESSURE=0` turns it off (the buttons stay keys);
//! `LARP_TRIGGER_REARM=0` turns the last rule off. `LARP_TRIGGER_RISE` (0.8),
//! `LARP_TRIGGER_FALL` (0.6), `LARP_TRIGGER_STEP` (0.05): shares of the full
//! press, a second and a notch.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Defaults (per second of the full press; a wheel notch).
pub(crate) const RISE: f32 = 0.8;
pub(crate) const FALL: f32 = 0.6;
pub(crate) const STEP: f32 = 0.05;

/// The ramp's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Config {
    pub on: bool,
    pub rise: f32,
    pub step: f32,
    pub fall: f32,
    /// The re-arm on a debounce (`LARP_TRIGGER_REARM=0` turns it off).
    pub rearm: bool,
}

impl Config {
    /// The settings from the switches' values (`None`: not set).
    pub(crate) fn of([on, rearm]: [Option<bool>; 2], [rise, fall, step]: [Option<f32>; 3]) -> Self {
        let rate = |v: Option<f32>, default: f32, most: f32| {
            v.filter(|r| r.is_finite() && *r > 0.0).map_or(default, |r| r.min(most))
        };
        Self {
            on: on.unwrap_or(true),
            rearm: rearm.unwrap_or(true),
            rise: rate(rise, RISE, 20.0),
            fall: rate(fall, FALL, 20.0),
            step: rate(step, STEP, 1.0),
        }
    }
}

pub(crate) static CONFIG: LazyLock<Config> = LazyLock::new(|| {
    use larp_core::switch::{asked, number};
    Config::of(
        [asked("LARP_TRIGGER_PRESSURE"), asked("LARP_TRIGGER_REARM")],
        [number("LARP_TRIGGER_RISE"), number("LARP_TRIGGER_FALL"), number("LARP_TRIGGER_STEP")],
    )
});

/// One button's value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Ramp {
    pub level: f32,
    /// A wheel notch set the value during this hold: it no longer rises.
    pub set: bool,
}

impl Ramp {
    /// One update of the device: the button held or up, `dt` seconds since the last one (at
    /// most 0.1: a stalled update does not jump), `notches` of the wheel while held (+ up).
    pub(crate) fn step(&mut self, held: bool, dt: f32, notches: i32, cfg: &Config) -> f32 {
        let dt = dt.clamp(0.0, 0.1);
        if !held {
            self.set = false;
            self.level -= cfg.fall * dt;
        } else if notches != 0 {
            self.set = true;
            self.level += notches as f32 * cfg.step;
        } else if !self.set {
            self.level += cfg.rise * dt;
        }
        self.level = self.level.clamp(0.0, 1.0);
        self.level
    }

    /// Back to 0 (the title waits for a release): the next held update is a new press.
    pub(crate) fn rearm(&mut self) {
        *self = Self::default();
    }
}

/// The event's flags for a level: pressed (7) above 0, released (11) at 0, as the key sender.
pub(crate) const fn flags_for(level: f32) -> u32 {
    if level > 0.0 { 7 } else { 11 }
}

/// A value at least this high that the action reads as 0 is the title waiting for a release.
pub(crate) const REARM_FROM: f32 = 0.2;
/// Updates in a row the title reads 0 before the ramp is re-armed (a frame's lag of the event is
/// not a release asked for).
pub(crate) const REARM_AFTER: u32 = 3;

/// What the title reads from the button: every trigger action it reaches (`None` = not read). Only
/// the actions ON count (an action off is not the title's now); any of them above 0 is the button
/// counting: another action of the same button may well read 0 there. `None` when no action is on.
pub(crate) fn title_reads(states: impl IntoIterator<Item = Option<(bool, f32)>>) -> Option<(bool, f32)> {
    let mut on = states.into_iter().flatten().filter(|(on, _)| *on).map(|(_, v)| v).peekable();
    on.peek().is_some().then(|| (true, on.fold(0.0, f32::max)))
}

/// Whether the title waits for the trigger's release: the action is on (its record on) and reads 0
/// while the button sends at least [`REARM_FROM`], for [`REARM_AFTER`] updates in a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rearm {
    still: u32,
}

impl Rearm {
    pub(crate) const fn new() -> Self {
        Self { still: 0 }
    }

    /// `sent`: the value the button sends; `action`: the action's state now (`(on, value)`,
    /// `None` = not read). `true`: re-arm now.
    pub(crate) fn observe(&mut self, sent: f32, action: Option<(bool, f32)>) -> bool {
        match action {
            Some((true, value)) if sent >= REARM_FROM && value == 0.0 => {
                self.still += 1;
                if self.still >= REARM_AFTER {
                    self.still = 0;
                    return true;
                }
                false
            }
            _ => {
                self.still = 0;
                false
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The action's state in the title's mapper (build 1.0.2.1, RVAs from 0x140000000; the mapper's
// own table): an action record is `[0xab77bd8] + id * 0x160`, its hash at `+0x128`,
// its flags at `+0x158` (bit 1: the record is on), its values at `+0xd0` (`+4` count, `+8` the
// items of 0x30 bytes; item 0 `+4` is the value the title's getters read).
// ---------------------------------------------------------------------------

/// How many records there are (the title's own loops end there); the
/// records' address follows it.
pub(crate) const ACTION_RECORDS_COUNT: usize = 0x0ab7_7bd4;
pub(crate) const ACTION_RECORDS: usize = 0x0ab7_7bd8;
pub(crate) const RECORD_SIZE: usize = 0x160;
const RECORD_BINDINGS: usize = 0x04;
pub(crate) const RECORD_HASH: usize = 0x128;
pub(crate) const RECORD_FLAGS: usize = 0x158;
pub(crate) const RECORD_VALUES: usize = 0xd0;
/// More records than this are no count of the title's.
const MOST_RECORDS: u32 = 0x4000;

/// The title's array of action records; record 0 is no action's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionRecords {
    pub at: usize,
    pub count: usize,
}

impl ActionRecords {
    /// The array now; `None` before the title made it.
    pub(crate) fn now(base: usize) -> Option<Self> {
        Self::checked(read(base + ACTION_RECORDS)?, read(base + ACTION_RECORDS_COUNT)?)
    }

    /// `None` for an address or a count that cannot be the array's.
    pub(crate) fn checked(at: usize, count: u32) -> Option<Self> {
        (at >= 0x1_0000 && (2..=MOST_RECORDS).contains(&count)).then_some(Self { at, count: count as usize })
    }

    /// The id of the action `hash`; `Some(None)`: it is not there. `None`: a
    /// record could not be read, so nothing is known.
    fn find(&self, hash: u32) -> Option<Option<usize>> {
        for id in 1..self.count {
            let record = self.at + id * RECORD_SIZE;
            if read::<u32>(record + RECORD_HASH)? == hash && read::<u32>(record + RECORD_BINDINGS)? <= 64 {
                return Some(Some(id));
            }
        }
        Some(None)
    }
}

/// The ids found per hash (`None`: not there), for one array and count: the
/// title adds records to an array in place.
static IDS: Mutex<Option<(ActionRecords, HashMap<u32, Option<usize>>)>> = Mutex::new(None);

fn read<T: crate::memcheck::Plain>(at: usize) -> Option<T> {
    // SAFETY: the title's action records (memory no Rust value owns), read through
    // `crate::memcheck`'s guarded copy on the mapper's thread (a page gone fails the read).
    unsafe { crate::memcheck::read(at) }
}

/// The action `hash`'s state now: `(record on, value)`; `None` when the records are not there
/// or the action is not found. `base`: the title's image. On the mapper's thread (the device's
/// update).
pub(crate) fn action_state(base: usize, hash: u32) -> Option<(bool, f32)> {
    let records = ActionRecords::now(base)?;
    let id = {
        let mut ids = IDS.lock().unwrap_or_else(|e| e.into_inner());
        if ids.as_ref().is_none_or(|(of, _)| *of != records) {
            *ids = Some((records, HashMap::new()));
        }
        let (_, known) = ids.as_mut()?;
        match known.get(&hash) {
            Some(&id) => id,
            None => {
                let id = records.find(hash)?;
                known.insert(hash, id);
                id
            }
        }
    };
    let rec = records.at + id? * RECORD_SIZE;
    let flags: u8 = read(rec + RECORD_FLAGS)?;
    let count: u32 = read(rec + RECORD_VALUES + 4)?;
    let items: usize = read(rec + RECORD_VALUES + 8)?;
    let value = if count > 0 && items != 0 { read::<f32>(items + 4)? } else { 0.0 };
    Some((flags & 2 != 0, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A title image that is only its two globals of the action records, and
    /// records with these hashes, each on and with one value.
    struct FakeRecords {
        /// Capacity and count, then the records' address.
        globals: Box<[u64; 2]>,
        records: Vec<u64>,
        items: Vec<[f32; 12]>,
    }

    impl FakeRecords {
        fn new(room: usize) -> Self {
            let mut records = vec![0u64; room * RECORD_SIZE / 8];
            let globals = Box::new([0, records.as_mut_ptr() as u64]);
            Self { globals, records, items: vec![[0.0; 12]; room] }
        }

        fn base(&mut self) -> usize {
            (self.globals.as_mut_ptr() as usize).wrapping_sub(ACTION_RECORDS_COUNT - 4)
        }

        fn count(&mut self, count: u32) {
            self.globals[0] = u64::from(count) << 32;
        }

        fn put(&mut self, id: usize, hash: u32, value: f32) {
            self.items[id][1] = value;
            let item = self.items[id].as_ptr() as u64;
            let record = &mut self.records[id * RECORD_SIZE / 8..][..RECORD_SIZE / 8];
            record[RECORD_HASH / 8] = u64::from(hash);
            record[RECORD_FLAGS / 8] = 2;
            record[RECORD_VALUES / 8] = 1 << 32;
            record[RECORD_VALUES / 8 + 1] = item;
        }
    }

    /// The records are looked through as far as the title's count goes, and an
    /// action that was not there is looked for again once the count is another.
    #[test]
    fn an_action_is_found_among_as_many_records_as_the_title_has() {
        let _lock = crate::testtitle::test_lock();
        const ROOM: usize = 1500;
        const LAST: u32 = 0xa11c_e001;
        let mut fake = FakeRecords::new(ROOM);
        fake.put(3, 0xa11c_e003, 0.25);
        fake.put(ROOM - 1, LAST, 0.75);
        let base = fake.base();
        for no_count in [0, 1, MOST_RECORDS + 1, u32::MAX] {
            fake.count(no_count);
            assert_eq!(action_state(base, 0xa11c_e003), None, "{no_count}");
        }
        // The same array, with a count now: the answers before are not kept.
        fake.count(ROOM as u32 - 1);
        assert_eq!(action_state(base, 0xa11c_e003), Some((true, 0.25)));
        assert_eq!(action_state(base, LAST), None, "past the count");
        assert_eq!(action_state(base, LAST), None);
        fake.count(ROOM as u32);
        assert_eq!(action_state(base, LAST), Some((true, 0.75)), "added since, past the first 1024");
        assert_eq!(action_state(base, 0xa11c_e003), Some((true, 0.25)));
        assert_eq!(action_state(base, 0xa11c_e004), None);
    }

    fn cfg() -> Config {
        Config::of([None; 2], [None; 3])
    }

    #[test]
    fn the_settings_have_defaults_and_bounds() {
        assert_eq!(cfg(), Config { on: true, rise: 0.8, step: 0.05, fall: 0.6, rearm: true });
        let off = Config::of([Some(false); 2], [Some(0.5), Some(99.0), Some(0.0)]);
        assert_eq!(off, Config { on: false, rearm: false, rise: 0.5, fall: 20.0, step: STEP });
        assert_eq!(Config::of([None; 2], [Some(-1.0), Some(f32::NAN), None]), cfg());
    }

    /// Held still (no mouse event at all: the device's update steps it), the value rises to the
    /// full press; let go, it falls slowly.
    #[test]
    fn held_still_it_rises_and_let_go_it_falls_slowly() {
        let cfg = cfg();
        let mut r = Ramp::default();
        let mut last = 0.0;
        for _ in 0..80 {
            let v = r.step(true, 1.0 / 60.0, 0, &cfg);
            assert!(v >= last, "never down while held");
            last = v;
        }
        assert_eq!(r.level, 1.0, "80 updates at 60 a second: past 1.25 s");
        let v = r.step(false, 1.0 / 60.0, 0, &cfg);
        assert!((v - 0.99).abs() < 1e-4, "let go: down by 0.6 a second, not 0: {v}");
        for _ in 0..30 {
            r.step(false, 1.0 / 60.0, 0, &cfg);
        }
        assert!((r.level - 0.69).abs() < 1e-3, "half a second later: {}", r.level);
        assert!((r.step(false, 5.0, 0, &cfg) - 0.63).abs() < 1e-3, "a stalled update counts as 0.1 s");
    }

    /// Holding and letting go in a rhythm keeps a plateau: at 0.8 up and 0.6 down a second, held 3
    /// updates and let go 4, each cycle ends where it began (here ~0.73); it never
    /// falls back to 0.
    #[test]
    fn a_rhythm_of_holding_and_letting_go_keeps_a_plateau() {
        let cfg = cfg();
        let mut r = Ramp::default();
        for _ in 0..55 {
            r.step(true, 1.0 / 60.0, 0, &cfg);
        }
        let start = r.level;
        assert!((0.7..0.76).contains(&start), "{start}");
        // 0.8 * 3 = 2.4 up, 0.6 * 4 = 2.4 down: held 3 updates, let go 4.
        for _ in 0..60 {
            for _ in 0..3 {
                r.step(true, 1.0 / 60.0, 0, &cfg);
            }
            for _ in 0..4 {
                r.step(false, 1.0 / 60.0, 0, &cfg);
            }
            assert!((r.level - start).abs() < 0.05, "a plateau: {} from {start}", r.level);
        }
    }

    /// The wheel sets the value while held and holds it: the band; let go, it falls.
    #[test]
    fn a_wheel_notch_sets_and_holds_the_value() {
        let cfg = cfg();
        let mut r = Ramp::default();
        for _ in 0..30 {
            r.step(true, 1.0 / 60.0, 0, &cfg);
        }
        let before = r.level;
        let v = r.step(true, 1.0 / 60.0, -2, &cfg);
        assert!((v - (before - 0.1)).abs() < 1e-5, "{v}");
        for _ in 0..120 {
            assert!((r.step(true, 1.0 / 60.0, 0, &cfg) - v).abs() < 1e-6, "held where the wheel set it");
        }
        assert!((r.step(true, 1.0 / 60.0, 1, &cfg) - (v + 0.05)).abs() < 1e-5);
        assert!(r.step(false, 1.0 / 60.0, 0, &cfg) > 0.0);
        assert!(!r.set, "the next hold rises again");
    }

    /// The title reading 0 while the button sends a value (the action debounced) re-arms the ramp after 3 updates; the next held update is a new press.
    #[test]
    fn a_debounced_action_rearms_the_ramp() {
        let cfg = cfg();
        let mut r = Ramp::default();
        let mut rearm = Rearm::default();
        for _ in 0..60 {
            r.step(true, 1.0 / 60.0, 0, &cfg);
        }
        assert!(!rearm.observe(r.level, Some((true, r.level))), "the action follows: nothing");
        assert!(!rearm.observe(r.level, Some((true, 0.0))));
        assert!(!rearm.observe(r.level, Some((true, 0.0))));
        assert!(rearm.observe(r.level, Some((true, 0.0))), "3 updates at 0: re-arm");
        r.rearm();
        assert_eq!(flags_for(r.level), 11, "the release the debounce waits for");
        assert!(r.step(true, 1.0 / 60.0, 0, &cfg) > 0.0, "the next update presses again");
        assert!(!rearm.observe(0.1, Some((true, 0.0))), "a value below 0.2 is the press starting");
        assert!(!rearm.observe(0.5, Some((false, 0.0))), "an action off (its context gone) is not a debounce");
        assert!(!rearm.observe(0.5, None));
    }

    /// One action of the button on at 0, one on and rising, one off at 0: no re-arm. All the
    /// actions on at 0: re-arm.
    #[test]
    fn only_every_action_on_at_zero_is_a_debounce() {
        let attack = Some((true, 0.0));
        let script_rt = Some((true, 0.151));
        let minigame_right = Some((false, 0.0));
        let reads = title_reads([attack, script_rt, minigame_right]);
        assert_eq!(reads, Some((true, 0.151)));
        let mut rearm = Rearm::new();
        for _ in 0..10 {
            assert!(!rearm.observe(0.5, reads), "one action on counts the button");
        }
        let all_zero = title_reads([attack, Some((true, 0.0)), minigame_right]);
        assert_eq!(all_zero, Some((true, 0.0)));
        assert!(!rearm.observe(0.5, all_zero) && !rearm.observe(0.5, all_zero) && rearm.observe(0.5, all_zero));
        assert_eq!(title_reads([minigame_right, None]), None, "nothing on: nothing known");
    }

    #[test]
    fn the_flags_are_the_key_senders() {
        assert_eq!(flags_for(0.3), 7);
        assert_eq!(flags_for(0.0), 11);
    }
}
