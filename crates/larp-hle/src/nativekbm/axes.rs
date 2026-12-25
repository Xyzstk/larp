//! The mouse as a stick: points the mouse moves, kept in the unit disc, for
//! the title's screens and seats that read a stick's position. Pure: the
//! caller gives the counts and the time.

/// The centred stick of the position contexts (`keymap_mouse_axes.tsv`).
///
/// While a minigame that reads the stick's position is on, the mouse's
/// counts move a point that starts at the centre; pushed past the edge it
/// slides round it, so that only the angle changes. That point is
/// `MOUSE_X/Y`. The mapper keeps a source's last value, so one 0 goes out on
/// leaving, or the camera would turn on.
///
/// In a `position-click` context (a script that reads "the stick is not at
/// rest" as aim and fire) the point is sent only while the left button is
/// held; else the stick is at rest, and the point waits where it was left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Stick {
    /// The position context on (0: none).
    context: u32,
    at: [f32; 2],
    /// The point is what is sent, not 0.
    open: bool,
}

/// What a [`Stick::step`] changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StickChange {
    None,
    /// A position context came on (the point starts at the centre).
    Entered,
    /// No position context any more: one 0 sent.
    Left,
    /// `position-click`: the left button went down (the point is sent).
    Pressed,
    /// `position-click`: the left button went up (0 is sent).
    Released,
}

/// The counts of one update and the radius one count is.
#[derive(Clone, Copy, Debug)]
pub(super) struct Motion {
    pub dx: i32,
    pub dy: i32,
    pub unit: f32,
}

/// How the context reads the stick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reads {
    Always,
    /// Only with the left button held, which is now so or not.
    WithClick { held: bool },
}

impl Stick {
    pub(super) const NEW: Self = Self { context: 0, at: [0.0; 2], open: false };

    /// One mapper update: the values to send as `MOUSE_X/Y` (`Some`), or
    /// `None`: no position context, the motion of this update as usual.
    pub(super) fn step(&mut self, by: Motion, context: u32, reads: Reads) -> (Option<[f32; 2]>, StickChange) {
        if context == 0 {
            if self.context == 0 {
                return (None, StickChange::None);
            }
            *self = Self::default();
            return (Some([0.0; 2]), StickChange::Left);
        }
        let mut change = StickChange::None;
        let open = !matches!(reads, Reads::WithClick { held: false });
        if self.context != context {
            self.context = context;
            self.at = [0.0; 2];
            change = StickChange::Entered;
        } else if open != self.open {
            change = if open { StickChange::Pressed } else { StickChange::Released };
        }
        self.open = open;
        self.at = clamp_unit_disc([self.at[0] + by.dx as f32 * by.unit, self.at[1] + by.dy as f32 * by.unit]);
        (Some(if open { self.at } else { [0.0; 2] }), change)
    }

    /// The mouse is somebody else's: back to the centre, the context stays.
    pub(super) fn rest(&mut self) {
        self.at = [0.0; 2];
    }
}

/// Keeps `p` inside the unit disc (on its edge, same angle).
fn clamp_unit_disc(p: [f32; 2]) -> [f32; 2] {
    let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
    if r > 1.0 { [p[0] / r, p[1] / r] } else { p }
}

/// The settings of the flight stick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FlightConfig {
    /// `LARP_NATIVE_FLIGHT_MOUSE_RANGE` (default 400, 50 to 5000): the mouse
    /// counts from the centre to the edge.
    range: f32,
    /// `LARP_NATIVE_FLIGHT_MOUSE_RETURN_MS` (default 0, up to 10000): the
    /// half-life of the way back to the centre; 0: it holds.
    return_ms: f32,
    /// `LARP_NATIVE_FLIGHT_MOUSE_IDLE_RECENTER_MS` (default 1500, up to
    /// 10000): with the mouse still this long the stick goes back to the
    /// centre, so that an aircraft is not left turning; 0: never.
    idle_ms: f32,
    /// `LARP_NATIVE_FLIGHT_MOUSE_RECENTER_RAMP_MS` (default 300, up to
    /// 10000): how long that way back takes.
    ramp_ms: f32,
}

impl FlightConfig {
    /// The settings from their switches' numbers.
    fn of([range, return_ms, idle_ms, ramp_ms]: [Option<f32>; 4]) -> Self {
        let ms = |v: Option<f32>, default: f32| v.filter(|v| v.is_finite()).unwrap_or(default).clamp(0.0, 10_000.0);
        Self {
            range: range.filter(|v| v.is_finite()).unwrap_or(400.0).clamp(50.0, 5000.0),
            return_ms: ms(return_ms, 0.0),
            idle_ms: ms(idle_ms, 1500.0),
            ramp_ms: ms(ramp_ms, 300.0),
        }
    }

    pub(super) fn from_switches() -> Self {
        use larp_core::switch::number;
        Self::of([
            number("LARP_NATIVE_FLIGHT_MOUSE_RANGE"),
            number("LARP_NATIVE_FLIGHT_MOUSE_RETURN_MS"),
            number("LARP_NATIVE_FLIGHT_MOUSE_IDLE_RECENTER_MS"),
            number("LARP_NATIVE_FLIGHT_MOUSE_RECENTER_RAMP_MS"),
        ])
    }
}

/// The flight stick (`LARP_NATIVE_FLIGHT_MOUSE`): in the pilot's seat of an
/// aircraft the mouse moves a point from the centre that holds where the
/// mouse left it. It is `MOUSE_X/Y`, read by the aircraft's roll and pitch;
/// the camera does not take it. One 0 goes out on leaving the seat.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FlightStick {
    on: bool,
    at: [f32; 2],
    last_us: u64,
    /// The last update with mouse motion.
    moved_us: u64,
    /// Where the way back to the centre started, while it runs.
    ramp_from: Option<[f32; 2]>,
}

impl FlightStick {
    pub(super) const NEW: Self = Self { on: false, at: [0.0; 2], last_us: 0, moved_us: 0, ramp_from: None };

    /// One mapper update at `now` (us): the values to send as `MOUSE_X/Y`,
    /// one 0 when the flight ends, `None` when not flying.
    pub(super) fn step(&mut self, dx: i32, dy: i32, flying: bool, now: u64, cfg: &FlightConfig) -> Option<[f32; 2]> {
        if !flying {
            let was = std::mem::take(self);
            return was.on.then_some([0.0; 2]);
        }
        if !self.on {
            *self = Self { on: true, last_us: now, moved_us: now, ..Self::default() };
        }
        let dt = now.saturating_sub(self.last_us);
        self.last_us = now;
        self.at = flight_step(self.at, dt, cfg.return_ms, dx, dy, cfg.range);
        let idle_us = (cfg.idle_ms * 1000.0) as u64;
        let still_us = now.saturating_sub(self.moved_us);
        if dx != 0 || dy != 0 {
            // Goes on from where the way back had come.
            self.moved_us = now;
            self.ramp_from = None;
        } else if idle_us > 0 && still_us >= idle_us && self.at != [0.0; 2] {
            let from = *self.ramp_from.get_or_insert(self.at);
            self.at = recenter_ramp(from, still_us - idle_us, cfg.ramp_ms);
        }
        Some(self.at)
    }

    /// The mouse is somebody else's: back to the centre.
    pub(super) fn rest(&mut self) {
        self.at = [0.0; 2];
        self.ramp_from = None;
    }
}

/// The idle recenter: `t_us` after the ramp started from `from`, the stick at
/// `from * (1 - t / ramp)` (0 at the end; `ramp_ms` 0 = at once); a
/// coordinate below 0.002 is 0.
fn recenter_ramp(from: [f32; 2], t_us: u64, ramp_ms: f32) -> [f32; 2] {
    if ramp_ms <= 0.0 {
        return [0.0; 2];
    }
    let k = (1.0 - t_us as f32 / (ramp_ms * 1000.0)).max(0.0);
    from.map(|v| {
        let v = v * k;
        if v.abs() < 0.002 { 0.0 } else { v }
    })
}

/// The point after `dt_us` of return to the centre (half-life `half_ms`, 0 =
/// none) and the motion `(dx, dy)` (`range` counts = the radius), kept in the
/// unit disc; a coordinate below 0.002 is 0 (the stick at rest sends 0).
fn flight_step(at: [f32; 2], dt_us: u64, half_ms: f32, dx: i32, dy: i32, range: f32) -> [f32; 2] {
    let k = if half_ms > 0.0 && dt_us > 0 {
        0.5f32.powf(dt_us as f32 / (half_ms * 1000.0))
    } else {
        1.0
    };
    let unit = 1.0 / range;
    let p = clamp_unit_disc([at[0] * k + dx as f32 * unit, at[1] * k + dy as f32 * unit]);
    p.map(|v| if v.abs() < 0.002 { 0.0 } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCADE: u32 = 0xc8a2_cac4;
    const SLIM_JIM: u32 = 0xf4fd_c93b;
    const UNIT: f32 = 1.0 / 127.0;

    fn stick() -> Stick {
        Stick::default()
    }

    fn by(dx: i32, dy: i32) -> Motion {
        Motion { dx, dy, unit: UNIT }
    }

    fn near(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6
    }

    #[test]
    fn the_flight_settings_stay_in_their_ranges() {
        let of = |v: f32| FlightConfig::of([Some(v); 4]);
        assert_eq!(of(1.0), FlightConfig { range: 50.0, return_ms: 1.0, idle_ms: 1.0, ramp_ms: 1.0 });
        assert_eq!(of(99_999.0), FlightConfig { range: 5000.0, return_ms: 10_000.0, idle_ms: 10_000.0, ramp_ms: 10_000.0 });
        assert_eq!(of(f32::NAN), FlightConfig::of([None; 4]));
    }

    /// Held, then back to the centre once the mouse was still; the mouse
    /// takes over in the middle of the way; one 0 on leaving the seat.
    #[test]
    fn the_flight_stick_from_seat_to_seat() {
        let cfg = FlightConfig::of([None; 4]);
        let ms = |n: u64| n * 1000;
        let mut f = FlightStick::default();
        assert_eq!(f.step(5, 5, false, 0, &cfg), None);
        assert_eq!(f.step(200, 0, true, ms(0), &cfg), Some([0.5, 0.0]));
        assert_eq!(f.step(0, 0, true, ms(1499), &cfg), Some([0.5, 0.0]), "it holds");
        assert_eq!(f.step(0, 0, true, ms(1500), &cfg), Some([0.5, 0.0]), "the way back starts");
        assert_eq!(f.step(0, 0, true, ms(1650), &cfg), Some([0.25, 0.0]));
        assert_eq!(f.step(40, 0, true, ms(1660), &cfg), Some([0.35, 0.0]), "the mouse goes on from there");
        assert_eq!(f.step(0, 0, true, ms(4000), &cfg), Some([0.0, 0.0]));
        assert_eq!(f.step(200, 0, true, ms(4001), &cfg), Some([0.5, 0.0]));
        assert_eq!(f.step(9, 9, false, ms(4002), &cfg), Some([0.0; 2]), "one 0");
        assert_eq!(f.step(9, 9, false, ms(4003), &cfg), None);
    }

    /// The idle recenter: a linear ramp from where the stick was to exactly
    /// 0 (half way at half the ramp), at once with a ramp of 0, and the
    /// defaults (1.5 s still, 300 ms ramp; 0 = holds).
    #[test]
    fn the_flight_stick_recenters_after_the_idle_time() {
        let from = [0.6, -1.0];
        assert_eq!(recenter_ramp(from, 0, 300.0), from);
        let half = recenter_ramp(from, 150_000, 300.0);
        assert!((half[0] - 0.3).abs() < 1e-6 && (half[1] + 0.5).abs() < 1e-6, "{half:?}");
        assert_eq!(recenter_ramp(from, 300_000, 300.0), [0.0; 2]);
        assert_eq!(recenter_ramp(from, 5_000_000, 300.0), [0.0; 2]);
        assert_eq!(recenter_ramp(from, 0, 0.0), [0.0; 2]);
    }

    /// The default flight stick HOLDS: no variable, or
    /// one that is not a number, is no return; the mouse still for a long
    /// time keeps the deflection; the mouse brings it back to the centre.
    #[test]
    fn the_flight_stick_holds_by_default() {
        let half = FlightConfig::of([None; 4]).return_ms;
        assert_eq!(half, 0.0);
        // Mouse forward 400 counts (range 400): the stick all the way forward.
        let p = flight_step([0.0; 2], 0, half, 0, -400, 400.0);
        assert!(p[0] == 0.0 && (p[1] + 1.0).abs() < 1e-6, "{p:?}");
        // 30 s with the mouse still, one update every 16 ms: still there.
        let mut q = p;
        for _ in 0..1875 {
            q = flight_step(q, 16_000, half, 0, 0, 400.0);
        }
        assert_eq!(q, p);
        // The mouse back 400 counts: the centre again (exactly 0).
        assert_eq!(flight_step(q, 16_000, half, 0, 400, 400.0), [0.0, 0.0]);
    }

    /// The flight stick: the counts push it (range = radius), it stays in the
    /// unit disc, it goes back to the centre by its half-life, and it rests
    /// at exactly 0.
    #[test]
    fn the_flight_stick_moves_holds_and_returns() {
        // 200 counts of 400 to the right: half way.
        let p = flight_step([0.0; 2], 0, 300.0, 200, 0, 400.0);
        assert!((p[0] - 0.5).abs() < 1e-6 && p[1] == 0.0, "{p:?}");
        // Pushed past the edge: on the edge, same angle.
        let p = flight_step([0.0; 2], 0, 300.0, 4000, 4000, 400.0);
        let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
        assert!((r - 1.0).abs() < 1e-5 && (p[0] - p[1]).abs() < 1e-6, "{p:?}");
        // One half-life with the mouse still: half the deflection.
        let p = flight_step([0.8, -0.4], 300_000, 300.0, 0, 0, 400.0);
        assert!((p[0] - 0.4).abs() < 1e-5 && (p[1] + 0.2).abs() < 1e-5, "{p:?}");
        // No return (0): it stays.
        assert_eq!(flight_step([0.3, 0.1], 5_000_000, 0.0, 0, 0, 400.0), [0.3, 0.1]);
        // Long after: exactly 0, the stick at rest.
        assert_eq!(flight_step([1.0, -1.0], 10_000_000, 300.0, 0, 0, 400.0), [0.0, 0.0]);
        // Mouse down (+Y counts) is the stick's +Y, as the pad's down.
        assert!(flight_step([0.0; 2], 0, 300.0, 0, 100, 400.0)[1] > 0.0);
    }

    #[test]
    fn fishing_motion_needs_no_button_and_neutralizes_once_on_exit() {
        let mut s = stick();
        let c = crate::fishing_mouse::CONTEXT;
        assert_eq!(s.step(by(127, 0), c, Reads::Always), (Some([1.0, 0.0]), StickChange::Entered));
        let (v, _) = s.step(by(0, 127), c, Reads::Always);
        assert!(near(v.unwrap(), [0.5f32.sqrt(); 2]));
        assert_eq!(s.step(by(0, 0), c, Reads::Always).0, v);
        assert_eq!(s.step(by(80, 12), 0, Reads::Always), (Some([0.0; 2]), StickChange::Left));
        assert_eq!(s.step(by(80, 12), 0, Reads::Always), (None, StickChange::None));
        assert_eq!(s.step(by(0, 0), c, Reads::Always), (Some([0.0; 2]), StickChange::Entered));
    }

    /// The arcade aim: with the left button held the stick's position goes
    /// out, and with the mouse still it is the SAME every update (no drift,
    /// no return to the centre): the title reads a held stick.
    #[test]
    fn the_click_stick_holds_without_drift() {
        let mut s = stick();
        let (v, change) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        assert_eq!((v, change), (Some([0.0; 2]), StickChange::Entered));
        let (v, _) = s.step(by(40, -20), ARCADE, Reads::WithClick { held: true });
        let held = v.expect("a position context");
        assert!(near(held, [40.0 * UNIT, -20.0 * UNIT]), "{held:?}");
        for _ in 0..240 {
            let (v, change) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
            assert_eq!(change, StickChange::None);
            assert_eq!(v, Some(held), "the held position drifted");
        }
    }

    /// Left button up: 0 (no aim, no fire); the point waits where the mouse
    /// left it and goes out again on the next press. Moves with the button up
    /// still steer it.
    #[test]
    fn releasing_the_left_button_sends_zero() {
        let mut s = stick();
        s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        let (v, _) = s.step(by(60, 0), ARCADE, Reads::WithClick { held: true });
        let aim = v.expect("a position context");
        assert!(aim[0] > 0.0);
        let (v, change) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: false });
        assert_eq!((v, change), (Some([0.0; 2]), StickChange::Released));
        for _ in 0..10 {
            assert_eq!(s.step(by(0, 0), ARCADE, Reads::WithClick { held: false }), (Some([0.0; 2]), StickChange::None));
        }
        let (v, change) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        assert_eq!(change, StickChange::Pressed);
        assert!(near(v.expect("a position context"), aim));
        // Steered with the button up, sent at the next press.
        s.step(by(0, 0), ARCADE, Reads::WithClick { held: false });
        assert_eq!(s.step(by(-120, 0), ARCADE, Reads::WithClick { held: false }).0, Some([0.0; 2]));
        let (v, _) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        assert!(near(v.expect("a position context"), [aim[0] - 120.0 * UNIT, 0.0]));
    }

    /// Pushed past the edge the point stays on the unit circle with the
    /// angle of the push (only the direction changes).
    #[test]
    fn the_click_stick_is_kept_in_the_unit_circle() {
        let mut s = stick();
        s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        let (v, _) = s.step(by(3000, 4000), ARCADE, Reads::WithClick { held: true });
        let p = v.expect("a position context");
        assert!(((p[0] * p[0] + p[1] * p[1]).sqrt() - 1.0).abs() < 1e-5, "{p:?}");
        assert!(near(p, [0.6, 0.8]), "{p:?}");
        // Further out: still on the circle; the angle follows the push.
        let (v, _) = s.step(by(5000, 0), ARCADE, Reads::WithClick { held: true });
        let p = v.expect("a position context");
        assert!(((p[0] * p[0] + p[1] * p[1]).sqrt() - 1.0).abs() < 1e-5, "{p:?}");
        assert!(p[0] > 0.6 && p[1] < 0.8 && p[1] > 0.0, "{p:?}");
    }

    /// Outside a position context nothing changes: `None`, the motion goes
    /// out as before (the camera's look stays a delta). Leaving the arcade:
    /// one 0, then `None`. A plain position context (the Slim Jim) ignores
    /// the left button, as before.
    #[test]
    fn only_the_arcade_context_gates_the_stick_by_the_left_button() {
        let mut s = stick();
        for (dx, dy) in [(0, 0), (25, -7)] {
            assert_eq!(s.step(by(dx, dy), 0, Reads::Always), (None, StickChange::None));
        }
        s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        s.step(by(30, 30), ARCADE, Reads::WithClick { held: true });
        assert_eq!(s.step(by(0, 0), 0, Reads::Always), (Some([0.0; 2]), StickChange::Left));
        assert_eq!(s.step(by(10, 10), 0, Reads::Always), (None, StickChange::None));
        // The Slim Jim: the position with the button up too.
        let (_, change) = s.step(by(0, 0), SLIM_JIM, Reads::Always);
        assert_eq!(change, StickChange::Entered);
        let (v, change) = s.step(by(50, 0), SLIM_JIM, Reads::Always);
        assert_eq!(change, StickChange::None);
        assert!(near(v.expect("a position context"), [50.0 * UNIT, 0.0]));
        // Arcade after the Slim Jim: starts at the centre.
        let (v, change) = s.step(by(0, 0), ARCADE, Reads::WithClick { held: true });
        assert_eq!((v, change), (Some([0.0; 2]), StickChange::Entered));
    }
}
