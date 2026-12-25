//! The mouse on the open weapon wheel.
//!
//! While the wheel is open the mouse is let go and its buttons are not the
//! game's. The item the mouse is on gets the focus the way the right stick
//! gives it: a step towards the item's middle, through the title's own code.
//! Away from the items nothing is lit and the item chosen before counts: the
//! one the wheel opened with, or the last one clicked. A left click chooses
//! an item, or uses it when its "use" prompt is on; a right click leaves the
//! mode in which a weapon is changed.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::geometry::{Point, Rect, centre, contains, rect_ok, ui_point};
use super::title::{Item, Ui};
use super::{Frame, now_us};
use crate::{input_state, inputcontexts, namehash};

/// The wheel's input context.
const CONTEXT: u32 = 0x632d_f0af;
/// The wheel counts as open this long after the last frame that saw it.
const OPEN_US: u64 = 150_000;
/// How long a click waits for the item's "use" prompt.
const USE_US: u64 = 600_000;
/// A click that moved the focus waits this long first: the prompt seen
/// sooner can still be the item's that had it.
const SETTLE_US: u64 = 150_000;
/// The messages of the "use" prompt and of the way out of changing a weapon.
const USE: u32 = 0x0248_eedf;
const LEAVE_CHANGE: u32 = 0x242b_1ebd;

/// When a frame last saw the wheel open (0: never).
static OPEN_AT: AtomicU64 = AtomicU64::new(0);
/// A button was down while the wheel had it.
static HELD: AtomicBool = AtomicBool::new(false);

/// The wheel is open: the mouse is let go for it.
pub(crate) fn wheel_cursor_on() -> bool {
    let at = OPEN_AT.load(Ordering::Relaxed);
    at != 0 && now_us().saturating_sub(at) < OPEN_US
}

/// The mouse buttons are the wheel's, not the game's: while it is open, and
/// then until the ones held are let go (a held one would fire).
pub(crate) fn wheel_owns_buttons() -> bool {
    let down = input_state::buttons_down() != 0;
    let owns = owns_buttons(wheel_cursor_on(), HELD.load(Ordering::Relaxed), down);
    HELD.store(owns && down, Ordering::Relaxed);
    owns
}

fn owns_buttons(open: bool, held: bool, down: bool) -> bool {
    open || (held && down)
}

/// The two keys a prompt for `action` shows on the wheel, when a left click
/// does the same as its key: that key and the left button.
pub(crate) fn click_alternative_for(action: u32, keys: &[u32]) -> Option<[u32; 2]> {
    click_alternative(action, keys, &inputcontexts::contexts_now(250_000))
}

fn click_alternative(action: u32, keys: &[u32], contexts: &[u32]) -> Option<[u32; 2]> {
    const USE_ITEM: u32 = namehash::joaat("INPUT_HUD_QUICK_SELECT_QUICK_USE_RDOWN");
    const MOUSE_LEFT: u32 = 0x1000;
    if action != USE_ITEM || !contexts.contains(&CONTEXT) {
        return None;
    }
    keys.iter().copied().find(|&k| k < MOUSE_LEFT).map(|k| [k, MOUSE_LEFT])
}

/// The open wheel between two frames. Its addresses are compared with the
/// items read in this frame and never followed.
#[derive(Default)]
pub(super) struct Wheel {
    nav: u64,
    /// Which way up the stick's y goes (0: not known, then nothing is sent).
    y_sign: f32,
    /// The item the mouse was on.
    under: Option<u64>,
    chosen: u64,
    last_focused: u64,
    /// A clicked item, since when, and how long its prompt must settle.
    using: Option<(u64, u64, u64)>,
}

/// The wheel as this frame reads it.
struct Shown {
    nav: u64,
    middle: Point,
    canvas: Rect,
    items: Vec<Item>,
    focused: u64,
}

/// The angle of a direction in degrees, 0..360, as the title counts.
fn angle(dx: f32, dy: f32) -> f32 {
    dy.atan2(dx).to_degrees().rem_euclid(360.0)
}

/// A sector whose end is below its start goes through 0.
fn in_sector(a: f32, (start, end): (f32, f32)) -> bool {
    if start <= end { a >= start && a < end } else { a >= start || a < end }
}

/// The sign of the stick's y with which every item lies in its own sector,
/// seen from the middle; 0 when neither or both do.
fn y_sign(middle: Point, items: &[(Point, (f32, f32))]) -> f32 {
    let fits = |sign: f32| {
        !items.is_empty() && items.iter().all(|&(c, sector)| in_sector(angle(c[0] - middle[0], (c[1] - middle[1]) * sign), sector))
    };
    match (fits(1.0), fits(-1.0)) {
        (true, false) => 1.0,
        (false, true) => -1.0,
        _ => 0.0,
    }
}

fn direction(from: Point, to: Point) -> Option<Point> {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let len = dx.hypot(dy);
    (len.is_finite() && len > 1e-6).then(|| [dx / len, dy / len])
}

/// What the mouse coming onto an item, or off all of them, does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    Stay,
    Focus(u64),
    /// Nothing is lit. The wheel's script knows only what got the focus, so
    /// the chosen item gets it once more first when another one had it.
    Clear { first: Option<u64> },
}

fn hover(under: Option<u64>, chosen: u64, focused: u64) -> Move {
    match under {
        Some(item) if item != focused => Move::Focus(item),
        Some(_) => Move::Stay,
        None if chosen == 0 || focused == 0 => Move::Stay,
        None => Move::Clear { first: (focused != chosen).then_some(chosen) },
    }
}

/// What a click on an item waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Using {
    Use,
    Wait,
    /// No prompt came on: a weapon, which is chosen by the click already.
    Drop,
}

fn using(focused: bool, prompt_on: bool, waited: u64, settle: u64) -> Using {
    if waited > USE_US {
        Using::Drop
    } else if focused && prompt_on && waited >= settle {
        Using::Use
    } else {
        Using::Wait
    }
}

fn context_on() -> bool {
    inputcontexts::active_contexts().is_some_and(|on| on.contains(&CONTEXT)) || inputcontexts::contexts_now(250_000).contains(&CONTEXT)
}

impl Wheel {
    /// One frame. True: the wheel is open and the mouse is its own.
    pub(super) fn frame(&mut self, f: &mut Frame, navs: &[u64], captured: bool, pad: bool) -> bool {
        if !context_on() {
            *self = Self::default();
            return false;
        }
        let ui = f.ui;
        OPEN_AT.store(f.now.max(1), Ordering::Relaxed);
        // The notches stay the title's: its keys go through a slot's items.
        let (left, right) = (f.mouse.click.take(), f.mouse.right.take());
        // Its navigation is off while a weapon is changed; one that is on wins.
        let mut wheels: Vec<u64> = navs.iter().copied().filter(|&n| ui.is_wheel(n)).collect();
        wheels.sort_by_key(|&n| std::cmp::Reverse((ui.active(n), ui.has_focus(n))));
        let Some(&nav) = wheels.first() else { return true };
        // Still the camera's for a frame or two after the wheel opened.
        if captured {
            self.under = None;
            return true;
        }
        if !ui.active(nav) || !ui.ready(nav) {
            self.changing(ui, nav, right.is_some());
            return true;
        }
        if let Some(shown) = Self::read(ui, nav) {
            self.mouse(f, &shown, left, pad);
        }
        true
    }

    fn read(ui: &Ui, nav: u64) -> Option<Shown> {
        let panel = ui.widget_of(nav)?;
        let (rect, canvas) = (ui.rect(panel), ui.rect(ui.top(panel)));
        let mut items = ui.items(nav);
        items.retain(|i| rect_ok(&i.rect));
        (rect_ok(&rect) && rect_ok(&canvas) && !items.is_empty()).then(|| Shown {
            nav,
            middle: centre(&rect),
            canvas,
            items,
            focused: ui.focused(nav),
        })
    }

    /// A weapon is being changed: the wheel takes no hover, a right click
    /// leaves the mode.
    fn changing(&mut self, ui: &Ui, nav: u64, right: bool) {
        self.using = None;
        self.under = None;
        if !right {
            return;
        }
        let focused = ui.focused(nav);
        let panel_items = ui.items(nav);
        let item = if focused != 0 {
            Some(focused)
        } else {
            panel_items.iter().map(|i| i.widget).find(|&w| w == self.last_focused)
        };
        if let Some(item) = item {
            ui.select_with(item, LEAVE_CHANGE);
        }
    }

    fn mouse(&mut self, f: &Frame, shown: &Shown, left: Option<Point>, pad: bool) {
        let ui = f.ui;
        let mut focused = shown.focused;
        if self.nav != shown.nav {
            let sectors: Option<Vec<_>> =
                shown.items.iter().map(|i| Some((centre(&i.rect), ui.sector(i.widget)?))).collect();
            let y_sign = sectors.map_or(0.0, |s| y_sign(shown.middle, &s));
            if y_sign == 0.0 {
                super::warn_once("the weapon wheel is not laid out as expected, the mouse does not choose on it");
            }
            *self = Self { nav: shown.nav, y_sign, chosen: focused, ..Self::default() };
        }
        let at = |share: Point| {
            let p = ui_point(&shown.canvas, share)?;
            shown.items.iter().find(|i| contains(&i.rect, p)).map(|i| i.widget)
        };
        if let Some(item) = left.and_then(at) {
            let had_it = item == focused;
            if !had_it {
                focused = self.focus(ui, shown, item);
            }
            if focused == item {
                self.chosen = item;
                self.using = Some((item, f.now, if had_it { 0 } else { SETTLE_US }));
            }
            self.under = Some(item);
        } else if f.mouse.moved && !pad {
            let under = at(f.mouse.at);
            if under != self.under {
                self.under = under;
                let there = |w: u64| if shown.items.iter().any(|i| i.widget == w) { w } else { 0 };
                match hover(under, there(self.chosen), focused) {
                    Move::Stay => {}
                    Move::Focus(item) => focused = self.focus(ui, shown, item),
                    Move::Clear { first } => {
                        if let Some(first) = first {
                            self.focus(ui, shown, first);
                        }
                        ui.clear_focus(shown.nav);
                        focused = 0;
                    }
                }
            }
        }
        if focused != 0 {
            self.last_focused = focused;
        }
        if let Some((item, since, settle)) = self.using {
            let prompt = Some(item).filter(|&i| i == focused).and_then(|_| ui.hotkey_above(ui.widget_of(shown.nav)?, USE, false));
            let on = prompt.is_some_and(|h| ui.hotkey_on(h));
            match using(item == focused, on, f.now.saturating_sub(since), settle) {
                Using::Wait => return,
                Using::Drop => {}
                Using::Use => {
                    if let Some(h) = prompt {
                        ui.press_hotkey(h);
                    }
                }
            }
            self.using = None;
        }
    }

    /// Points the stick at the item. The item focused then.
    fn focus(&self, ui: &Ui, shown: &Shown, item: u64) -> u64 {
        let to = shown.items.iter().find(|i| i.widget == item).and_then(|i| direction(shown.middle, centre(&i.rect)));
        if let Some([x, y]) = to.filter(|_| self.y_sign != 0.0) {
            ui.point_stick(shown.nav, [x, y * self.y_sign]);
        }
        ui.focused(shown.nav)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight sectors of 45 degrees; the first is straight up on the screen.
    fn sectors() -> Vec<(f32, f32)> {
        (0..8).map(|i| ((247.5 + 45.0 * i as f32) % 360.0, (292.5 + 45.0 * i as f32) % 360.0)).collect()
    }

    /// The middles of a ring whose items lie clockwise from the top.
    fn ring(middle: Point, up: f32) -> Vec<(Point, (f32, f32))> {
        // (right, up) of each item, written out.
        const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let around = [(0.0, 1.0), (D, D), (1.0, 0.0), (D, -D), (0.0, -1.0), (-D, -D), (-1.0, 0.0), (-D, D)];
        around.iter().zip(sectors()).map(|(&(x, y), s)| ([middle[0] + 400.0 * x, middle[1] - 400.0 * y * up], s)).collect()
    }

    #[test]
    fn every_angle_is_in_one_sector() {
        for a in 0..360 {
            let a = a as f32 + 0.25;
            assert_eq!(sectors().iter().filter(|&&s| in_sector(a, s)).count(), 1, "{a}");
        }
        assert!(in_sector(350.0, (337.5, 22.5)) && in_sector(10.0, (337.5, 22.5)) && !in_sector(30.0, (337.5, 22.5)));
        assert_eq!(angle(0.0, -1.0), 270.0);
        assert_eq!(angle(-1.0, 0.0), 180.0);
    }

    #[test]
    fn the_sticks_y_is_read_from_the_ring() {
        let middle = [960.0, 540.0];
        assert_eq!(y_sign(middle, &ring(middle, 1.0)), 1.0);
        assert_eq!(y_sign(middle, &ring(middle, -1.0)), -1.0);
        let mut mixed = ring(middle, 1.0);
        mixed.swap(0, 4);
        let swapped: Vec<_> = mixed.iter().zip(sectors()).map(|(&(c, _), s)| (c, s)).collect();
        assert_eq!(y_sign(middle, &swapped), 0.0, "neither way fits");
        assert_eq!(y_sign(middle, &[]), 0.0);
    }

    #[test]
    fn a_direction_has_length_one() {
        let [x, y] = direction([1.0, 1.0], [4.0, -3.0]).unwrap();
        assert!((x - 0.6).abs() < 1e-6 && (y + 0.8).abs() < 1e-6);
        assert!(direction([1.0, 1.0], [1.0, 1.0]).is_none());
    }

    #[test]
    fn off_the_items_the_chosen_one_counts() {
        assert_eq!(hover(Some(3), 1, 1), Move::Focus(3));
        assert_eq!(hover(Some(3), 1, 0), Move::Focus(3));
        assert_eq!(hover(Some(3), 1, 3), Move::Stay);
        assert_eq!(hover(None, 1, 3), Move::Clear { first: Some(1) });
        assert_eq!(hover(None, 1, 1), Move::Clear { first: None });
        assert_eq!(hover(None, 1, 0), Move::Stay, "nothing is lit already");
        assert_eq!(hover(None, 0, 3), Move::Stay, "no chosen one to go back to");
    }

    #[test]
    fn a_click_uses_an_item_once_its_own_prompt_is_on() {
        assert_eq!(using(true, true, 0, 0), Using::Use);
        assert_eq!(using(true, true, SETTLE_US - 1, SETTLE_US), Using::Wait);
        assert_eq!(using(true, true, SETTLE_US, SETTLE_US), Using::Use);
        assert_eq!(using(false, true, SETTLE_US, 0), Using::Wait);
        assert_eq!(using(true, false, USE_US, 0), Using::Wait);
        assert_eq!(using(true, true, USE_US + 1, 0), Using::Drop, "an old click uses nothing");
    }

    #[test]
    fn a_button_held_as_the_wheel_closes_is_not_the_games() {
        assert!(owns_buttons(true, false, false));
        assert!(owns_buttons(false, true, true));
        assert!(!owns_buttons(false, true, false));
        assert!(!owns_buttons(false, false, true));
    }

    #[test]
    fn only_the_wheels_use_prompt_shows_the_click() {
        let action = namehash::joaat("INPUT_HUD_QUICK_SELECT_QUICK_USE_RDOWN");
        const SPACE: u32 = 0x20;
        assert_eq!(click_alternative(action, &[0x3001, SPACE], &[CONTEXT]), Some([SPACE, 0x1000]));
        assert_eq!(click_alternative(action, &[SPACE], &[0x2fa3_a5a7]), None, "the radio's wheel");
        assert_eq!(click_alternative(action ^ 1, &[SPACE], &[CONTEXT]), None);
        assert_eq!(click_alternative(action, &[0x3001], &[CONTEXT]), None, "no key to show it beside");
    }

    #[test]
    fn the_context_is_the_hash_of_its_name() {
        assert_eq!(namehash::joaat("HudQuickSelectMenu"), CONTEXT);
    }
}
