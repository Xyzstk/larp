//! The fishing reel on the mouse or on A, D, S and W: exactly one of them
//! drives the four aliases of its stick (`crate::fishing_mouse`).

use std::sync::Mutex;

use super::Event;
use super::axes::{Motion, Reads, Stick, StickChange};

/// One set of reel sources: at most one half of each axis from the
/// mouse, or the keyboard's normal dual bindings, never both at once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ReelMode {
    #[default]
    Off,
    Fallback,
    Mouse([f32; 2]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ReelSent {
    param: u8,
    level: f32,
    mouse: bool,
}

#[derive(Clone, Copy, Default)]
struct ReelKeys {
    held: [bool; 4],
    sent: [Option<ReelSent>; 4],
    mode: ReelMode,
}

impl ReelKeys {
    fn sync(&mut self, aliases: Option<[u8; 4]>, mode: ReelMode, mut emit: impl FnMut(u8, f32) -> bool) {
        self.mode = mode;
        let levels = match mode {
            ReelMode::Off => [0.0; 4],
            ReelMode::Fallback => self.held.map(|held| if held { 1.0 } else { 0.0 }),
            ReelMode::Mouse([x, y]) => [(-x).max(0.0), x.max(0.0), y.max(0.0), (-y).max(0.0)],
        };
        let mouse = matches!(mode, ReelMode::Mouse(_));
        let wanted: [Option<ReelSent>; 4] = std::array::from_fn(|i| {
            aliases.filter(|_| levels[i] > 0.0).map(|a| ReelSent { param: a[i], level: levels[i], mouse })
        });
        // Release old sides or owners first. Do not send the opposite side
        // if the mapper rejects the release; retry it on the next tick.
        let mut releasing = [false; 2];
        for (i, value) in wanted.iter().enumerate() {
            if let Some(old) = self.sent[i]
                && value.is_none_or(|new| (new.param, new.mouse) != (old.param, old.mouse))
            {
                if emit(old.param, 0.0) {
                    self.sent[i] = None;
                } else {
                    releasing[i / 2] = true;
                }
            }
        }
        for (i, value) in wanted.into_iter().enumerate() {
            if let Some(new) = value
                && !releasing[i / 2] && self.sent[i] != Some(new)
                && emit(new.param, new.level)
            {
                self.sent[i] = Some(new);
            }
        }
    }
}

/// The reel's keys; changed only with the mapper's lock held, so that the
/// device's update and the mapper's cannot send two states in a mix. The
/// mutex itself is never held while the title runs.
static KEYS: Mutex<ReelKeys> =
    Mutex::new(ReelKeys { held: [false; 4], sent: [None; 4], mode: ReelMode::Off });
static FISH_STICK: Mutex<Stick> = Mutex::new(Stick::NEW);
static CHECK: Mutex<Check> = Mutex::new(Check { due: None, next_us: 0, unmatched: [0; 2] });

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Changes the reel's keys with `change` and sends the mapper what differs.
fn sync(change: impl FnOnce(&mut ReelKeys)) {
    let aliases = crate::fishing_mouse::aliases();
    crate::input_state::with_mapper_lock(|| {
        let mut keys = *lock(&KEYS);
        change(&mut keys);
        match super::device_index() {
            Some(device) => {
                let mode = keys.mode;
                keys.sync(aliases, mode, |param, value| {
                    super::forward(&Event {
                        id: (u32::from(param) << 8) | device,
                        flags: crate::triggerpressure::flags_for(value),
                        zero: 0,
                        value,
                    })
                });
            }
            // The mapper dropped the device's inputs with the device.
            None => keys = ReelKeys::default(),
        }
        *lock(&KEYS) = keys;
    });
}

/// A, D, S or W went down or up, and the mapper would get it as `routed`.
/// True: the reel sends that alias itself, the key's own event goes nowhere.
pub(super) fn key_edge(key: u32, routed: u32, pressed: bool) -> bool {
    let Some(i) = crate::fishing_mouse::KEYS.iter().position(|&k| k == key) else { return false };
    let intercepted = crate::fishing_mouse::aliases().is_some_and(|a| u32::from(a[i]) == routed);
    sync(|keys| keys.held[i] = pressed && (routed == key || intercepted));
    intercepted
}

/// The focus was lost: no key counts as held, no motion goes on.
pub(super) fn let_go() {
    crate::fishing_mouse::consumer::clear();
    lock(&KEYS).held = [false; 4];
    send_motion(0, 0, Owner::Nobody);
}

/// Who moves the reel now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Mouse,
    Keyboard,
    Nobody,
}

/// The owner, when the mouse is not it.
pub(super) fn without_mouse() -> Owner {
    if crate::fishing_mouse::aliases().is_none() {
        return Owner::Nobody;
    }
    if !crate::fishing_mouse::context_now() {
        crate::fishing_mouse::reset_native_delivery();
        return Owner::Nobody;
    }
    if crate::input_state::focused() && !crate::modules::gameinput::host_pad_recent() {
        Owner::Keyboard
    } else {
        Owner::Nobody
    }
}

/// One mapper update of the reel; true: it took the mouse's motion.
pub(super) fn send_motion(dx: i32, dy: i32, owner: Owner) -> bool {
    use crate::fishing_mouse::consumer::{self, Side};
    let side = (owner == Owner::Mouse).then(consumer::side).flatten();
    let context = if side.is_some() { crate::fishing_mouse::CONTEXT } else { 0 };
    let unit = crate::mouselook::UNIT * crate::input_state::minigame_mouse_gain();
    let (values, change) = lock(&FISH_STICK).step(Motion { dx, dy, unit }, context, Reads::Always);
    let point = values.filter(|_| side.is_some());
    // On the left stick the fishing task gets the point at its own reads:
    // the mapper's right stick must not move as well.
    let mapped = point.filter(|_| side == Some(Side::Right));
    let mode = match (mapped, owner) {
        (Some(p), _) => ReelMode::Mouse(p),
        (None, Owner::Keyboard) => ReelMode::Fallback,
        _ => ReelMode::Off,
    };
    consumer::publish(side, point);
    sync(|keys| keys.mode = mode);
    let mut check = lock(&CHECK);
    if change != StickChange::None || mapped.is_none() {
        check.unmatched = [0; 2];
    }
    let now = super::now_us();
    check.due = mapped.filter(|_| now >= check.next_us);
    if check.due.is_some() {
        check.next_us = now + CHECK_EVERY_US;
    }
    side.is_some()
}

/// Whether the title took the reel's values: looked at twice a second.
struct Check {
    /// The point sent before the title's update that is to be checked.
    due: Option<[f32; 2]>,
    next_us: u64,
    /// Looks in a row each axis stayed 0.
    unmatched: [u8; 2],
}
const CHECK_EVERY_US: u64 = 500_000;
/// That many looks and the keys get the reel back.
const UNMATCHED_MAX: u8 = 3;

/// The mapper applies other bindings now: what was sent says nothing.
pub(super) fn forget_check() {
    let mut check = lock(&CHECK);
    check.due = None;
    check.unmatched = [0; 2];
}

/// After the title's update: when it keeps reading 0 where the mouse sent a
/// value, the keyboard gets the reel back.
pub(super) fn check_delivery() {
    let Some(point) = lock(&CHECK).due.take() else { return };
    let sent = lock(&KEYS).sent;
    let Some(read) = super::ui::reel_readback() else { return };
    let mut check = lock(&CHECK);
    for (i, value) in point.into_iter().enumerate() {
        let slot = if i == 0 { usize::from(value >= 0.0) } else { 2 + usize::from(value < 0.0) };
        let failed = reel_result(sent[slot], value, read[i]) == Some(false);
        check.unmatched[i] = if failed { check.unmatched[i].saturating_add(1) } else { 0 };
    }
    let failed = check.unmatched.iter().any(|&n| n >= UNMATCHED_MAX);
    drop(check);
    if failed {
        crate::fishing_mouse::reject_native_delivery();
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("native keyboard and mouse: the fishing reel does not take the mouse, its keys do it instead (said once)");
        });
    }
}

/// Verify only a meaningful successfully queued private value, on an
/// exact live right action. Missing history or another nonzero winner
/// (e.g. a device that just took over) is unknown, never a rejection.
fn reel_result(sent: Option<ReelSent>, wanted: f32, actual: Option<(bool, Option<(u32, f32)>)>) -> Option<bool> {
    let sent = sent.filter(|s| s.mouse && s.level == wanted.abs() && s.level > 0.25)?;
    let (true, Some((param, value))) = actual? else { return None };
    if param == u32::from(sent.param) && value.abs() > 0.02 { Some(true) }
    else if value == 0.0 { Some(false) }
    else { None }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fishing_held_fallback_is_released_on_entry_and_replayed_only_on_return() {
        use ReelMode::{Fallback, Mouse, Off};
        let ids = Some([0xef, 0xe3, 0xe4, 0xf6]);
        let mut state = ReelKeys::default();
        let mut log = Vec::new();
        let sync = |s: &mut ReelKeys, mode, out: &mut Vec<_>| {
            s.sync(ids, mode, |id, level| { out.push((id, level)); true });
        };
        state.held[2] = true;
        sync(&mut state, Fallback, &mut log); // S pressed before owner arrives
        sync(&mut state, Mouse([0.0,0.4]), &mut log); // release S fallback *before* the same alias as mouse
        state.held[0] = true;
        state.held[2] = false;
        sync(&mut state, Mouse([0.0,0.4]), &mut log); // A still drives only its separate left/other actions
        sync(&mut state, Fallback, &mut log); // only A resumes
        sync(&mut state, Fallback, &mut log); // no duplicate press
        sync(&mut state, Off, &mut log); // focus loss / fishing exit
        state.held.fill(false);
        sync(&mut state, Fallback, &mut log);
        assert_eq!(log, [(0xe4, 1.0), (0xe4, 0.0), (0xe4, 0.4),
                         (0xe4, 0.0), (0xef, 1.0), (0xef, 0.0)]);
        state.held[1] = true;
        state.sync(ids, Fallback, |_,_| false);
        assert!(state.sent.iter().all(Option::is_none));
        sync(&mut state, Fallback, &mut log);
        assert_eq!(log.last(), Some(&(0xe3, 1.0)));
    }

    #[test]
    fn fishing_fractional_aliases_preserve_quadrants_and_release_before_handoffs() {
        use ReelMode::{Mouse, Off};
        let mut state = ReelKeys::default();
        let ids = Some([0xef, 0xe3, 0xe4, 0xf6]);
        let mut events = Vec::new();
        let sync = |s: &mut ReelKeys, mode, out: &mut Vec<_>| {
            s.sync(ids, mode, |id, level| { out.push((id, level)); true });
        };
        sync(&mut state, Mouse([-0.15, -0.45]), &mut events);
        assert_eq!(events.drain(..).collect::<Vec<_>>(), [(0xef, 0.15), (0xf6, 0.45)]);
        state.sync(ids, Mouse([0.3, 0.45]), |id, level| {
            events.push((id, level));
            id != 0xef // first release of negative X is rejected
        });
        assert_eq!(events.drain(..).collect::<Vec<_>>(), [(0xef, 0.0), (0xf6, 0.0), (0xe4, 0.45)]);
        sync(&mut state, Mouse([0.3, 0.45]), &mut events);
        assert_eq!(events.drain(..).collect::<Vec<_>>(), [(0xef, 0.0), (0xe3, 0.3)]);
        sync(&mut state, Mouse([-0.6, 0.1]), &mut events);
        assert_eq!(events.drain(..).collect::<Vec<_>>(), [(0xe3, 0.0), (0xef, 0.6), (0xe4, 0.1)]);
        // No global mouse, unrelated VK, left axis, or duplicated/latched values.
        sync(&mut state, Off, &mut events);
        sync(&mut state, Off, &mut events);
        assert_eq!(events, [(0xef, 0.0),(0xe4, 0.0)]);
    }

    #[test]
    fn fishing_fail_open_requires_a_live_zero_after_a_substantial_queued_alias() {
        let sent = Some(ReelSent { param: 0xef, level: 0.35, mouse: true });
        assert_eq!(reel_result(sent, -0.35, Some((true, Some((0xef, -0.35))))), Some(true));
        assert_eq!(reel_result(sent, -0.35, Some((true, Some((0xf000, 0.0))))), Some(false));
        assert_eq!(reel_result(sent, -0.35, Some((false,Some((0xf000,0.0))))), None);
        assert_eq!(reel_result(sent, -0.35, Some((true,None))), None);
        assert_eq!(reel_result(sent, -0.35, Some((true,Some((0x3012,0.7))))), None);
        assert_eq!(reel_result(sent, 0.8, Some((true,Some((0xf000,0.0))))), None);
        let small = Some(ReelSent { param:0xef, level:0.09, mouse:true });
        assert_eq!(reel_result(small, -0.09, Some((true,Some((0xf000,0.0))))), None);
    }

}
