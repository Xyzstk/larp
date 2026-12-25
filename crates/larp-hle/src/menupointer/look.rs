//! The mouse on the items of a screen: hover, click, a value's bar, wheel.

use super::geometry::{Control, Point, along, centre, contains, control_at, is_the_map, share_of, ui_point};
use super::map::Map;
use super::tabs::Tabs;
use super::title::{Item, Layer, Screen, Ui};
use super::{Frame, geometry::Rect, suspend_hover};

/// A focus that moved this soon after a call of ours was moved by it, not by
/// the keys or the pad.
const OUR_STEP_US: u64 = 300_000;
/// The items of a screen without the focus are read again after this.
const ASIDE_US: u64 = 250_000;
/// A focus the pointer gave to a screen is remembered this long.
const GIVEN_US: u64 = 1_000_000;
/// How far the right stick would have to be pushed, times frames, for one
/// notch of the wheel over a panel.
const STICK_PER_NOTCH: f32 = 8.0;

/// A screen with the focus, between two looks. Its addresses are compared
/// with the items read in this look and never followed.
struct Seen {
    root: u64,
    /// When it got the focus; 0 when the pointer gave it.
    since: u64,
    focus: u64,
    /// The item the mouse is on.
    pointer: u64,
    /// The focused item whose light is off because the mouse is elsewhere.
    dimmed: u64,
}

/// The items of a screen without the focus, as last read.
struct Aside {
    root: u64,
    items: Vec<Item>,
    canvas: Rect,
    at: u64,
}

/// The bar of a value that is being dragged.
struct Drag {
    widget: u64,
    bar: Rect,
    to: f32,
}

#[derive(Default)]
pub(super) struct Looks {
    seen: Vec<Seen>,
    aside: Vec<Aside>,
    /// The screen that has the input.
    chosen: u64,
    given: Vec<(u64, u64)>,
    last_step: u64,
    drag: Option<Drag>,
}

/// A screen that has the focus, as [`winner`] weighs it.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    root: u64,
    layer: Option<Layer>,
    since: u64,
}

fn other_context(a: &Candidate, b: &Candidate) -> bool {
    matches!((a.layer, b.layer), (Some(a), Some(b)) if a.context != b.context)
}

/// The screen that gets the input when several have the focus: between two
/// input contexts the one whose layer is on top, else the one that got the
/// focus last; without a reason to change, the one before.
fn winner(before: u64, screens: &[Candidate]) -> Option<Candidate> {
    let first = screens.iter().find(|c| c.root == before).or(screens.first()).copied()?;
    Some(screens.iter().fold(first, |kept, c| {
        let (Some(a), Some(b)) = (kept.layer, c.layer) else { return kept };
        let better = if a.on_top != b.on_top { b.on_top } else { c.since > kept.since };
        if other_context(&kept, c) && better { *c } else { kept }
    }))
}

/// Whether the mouse may move the focus from the screen that has it to
/// another: only to one that is on top of its input context, and never into
/// another context (a page under an opened list would take the focus back).
fn may_cross(from: Option<Layer>, to: Option<Layer>) -> bool {
    let Some(to) = to else { return true };
    to.on_top && from.is_none_or(|from| from.context == to.context)
}

/// The step of the D-pad one notch is: along the rows, or along the columns
/// of a list that has no rows.
fn wheel_step((column, row): (i32, i32), up: bool) -> (i8, i8) {
    let step = if up { -1 } else { 1 };
    if row == -1 && column != -1 { (step, 0) } else { (0, step) }
}

impl Looks {
    /// Decides which of the screens with the focus get the mouse now.
    pub(super) fn choose(&mut self, f: &Frame, screens: Vec<Screen>) -> Vec<Screen> {
        if !f.mouse.held {
            self.drag = None;
        }
        self.given.retain(|&(_, at)| f.now.saturating_sub(at) < GIVEN_US);
        self.seen.retain(|s| screens.iter().any(|screen| screen.root == s.root));
        for screen in &screens {
            if !self.seen.iter().any(|s| s.root == screen.root) {
                let since = if self.given.iter().any(|&(root, _)| root == screen.root) { 0 } else { f.now };
                self.seen.push(Seen { root: screen.root, since, focus: 0, pointer: 0, dimmed: 0 });
            }
        }
        let alone = screens.len() < 2;
        let candidates: Vec<Candidate> = self
            .seen
            .iter()
            .map(|s| Candidate { root: s.root, layer: if alone { None } else { f.ui.layer(s.root) }, since: s.since })
            .collect();
        let Some(kept) = winner(self.chosen, &candidates) else {
            self.chosen = 0;
            return Vec::new();
        };
        self.chosen = kept.root;
        let ours = |root| candidates.iter().find(|c| c.root == root).is_some_and(|c| !other_context(&kept, c));
        screens.into_iter().filter(|s| ours(s.root)).collect()
    }

    /// Nothing of ours is lit or held.
    pub(super) fn resting(&self) -> bool {
        self.drag.is_none() && self.seen.iter().all(|s| s.pointer == 0 && s.dimmed == 0)
    }

    /// The mouse is not a menu's now: nothing of ours stays lit.
    pub(super) fn rest(&mut self, ui: &Ui, screens: &[Screen]) {
        self.drag = None;
        for s in &mut self.seen {
            let Some(screen) = screens.iter().find(|screen| screen.root == s.root) else { continue };
            let there = |w: u64| w != 0 && screen.items.iter().any(|i| i.widget == w);
            if there(s.pointer) && ui.hovered(s.pointer) == Some(true) {
                ui.set_hovered(s.pointer, false);
            }
            if there(s.dimmed) && s.dimmed == screen.focused {
                ui.light(s.dimmed, true);
            }
            (s.pointer, s.dimmed) = (0, 0);
        }
    }

    /// One look at a screen that has the focus.
    pub(super) fn look(&mut self, f: &mut Frame, mut screen: Screen, tabs: &Tabs, mut map: Option<&mut Map>) {
        let ui = f.ui;
        let Some(at) = self.seen.iter().position(|s| s.root == screen.root) else { return };
        if map.is_some() {
            let canvas = screen.canvas;
            screen.items.retain(|i| !is_the_map(&canvas, &i.rect));
        }
        let has = |screen: &Screen, w: u64| w != 0 && screen.items.iter().any(|i| i.widget == w);

        // The focus the keys or the pad moved takes the light from the mouse.
        let seen = &mut self.seen[at];
        let focus = if screen.focused != 0 { screen.focused } else { seen.focus };
        if focus != seen.focus {
            if seen.focus != 0 && f.now.saturating_sub(self.last_step) > OUR_STEP_US {
                suspend_hover();
                f.mouse.suspended = true;
            }
            if seen.dimmed != focus {
                seen.dimmed = 0;
            }
            seen.focus = focus;
        }
        if let Some(map) = map.as_deref_mut() {
            map.keep(ui, &screen);
        }

        // Hover.
        let on = ui_point(&screen.canvas, f.mouse.at).and_then(|p| screen.items.iter().find(|i| contains(&i.rect, p))).copied();
        if let Some(item) = on.filter(|i| f.mouse.moved && !f.mouse.suspended && i.widget != focus) {
            self.focus(f, &mut screen, at, &item);
        }
        let hit = on.map_or(0, |i| i.widget);
        self.paint(f, &screen, at, hit, map.is_none());

        // A click.
        if let Some(p) = f.mouse.click.and_then(|share| ui_point(&screen.canvas, share)) {
            if let Some(item) = screen.items.iter().find(|i| contains(&i.rect, p)).copied() {
                f.mouse.click = None;
                f.unused.click = !self.click(f, &mut screen, at, &item, p, map.as_deref_mut());
            } else if map.is_none() && tabs.click(ui, p, &f.tops) {
                f.mouse.click = None;
            }
        }
        self.drag(f, &screen);

        // The wheel.
        if f.mouse.notches != 0 {
            let p = ui_point(&screen.canvas, f.mouse.at);
            let notches = std::mem::take(&mut f.mouse.notches);
            if p.is_some_and(|p| tabs.wheel(ui, p, notches, &f.tops)) {
                return;
            }
            let over_panel = map.is_none() && hit == 0;
            let scrolled =
                over_panel && p.is_some_and(|p| ui.scroll_panel(ui.top(screen.widget), p, -(notches as f32) * STICK_PER_NOTCH));
            if !scrolled {
                let focus = self.seen[at].focus;
                let leaf = screen.items.iter().find(|i| i.widget == focus && has(&screen, focus)).map_or(screen.root, |i| i.leaf);
                let (dx, dy) = wheel_step(ui.grid(leaf), notches > 0);
                let steps = (0..notches.unsigned_abs()).take_while(|_| ui.step_by(leaf, dx, dy)).count();
                if steps == 0 {
                    // Nothing to step through here, as on a page of text.
                    f.unused.notches += notches;
                }
                self.last_step = f.now;
            }
        }
    }

    fn focus(&mut self, f: &Frame, screen: &mut Screen, at: usize, item: &Item) -> bool {
        let got = f.ui.focus(screen, item);
        self.last_step = f.now;
        let now = f.ui.focused(screen.root);
        if now != 0 {
            screen.focused = now;
            self.seen[at].focus = now;
        }
        got
    }

    /// One light at a time: hover on the item the mouse is on, the focus'
    /// light on the focused item, or off while the mouse is on no item.
    fn paint(&mut self, f: &Frame, screen: &Screen, at: usize, hit: u64, may_dim: bool) {
        let ui = f.ui;
        let seen = &mut self.seen[at];
        let there = |w: u64| w != 0 && screen.items.iter().any(|i| i.widget == w);
        // A list that scrolls under a mouse at rest does not move the hover.
        if f.mouse.suspended {
            seen.pointer = 0;
        } else if f.mouse.moved || !there(seen.pointer) {
            seen.pointer = hit;
        }
        if may_dim && !f.mouse.suspended && seen.pointer == 0 {
            if seen.dimmed == 0 && there(seen.focus) {
                seen.dimmed = seen.focus;
            }
        } else {
            seen.dimmed = 0;
        }
        // Rows a list scrolled out or uses again keep the light they had.
        for row in ui.rows(screen) {
            if ui.hovered(row).is_some_and(|on| on != (row == seen.pointer)) {
                ui.set_hovered(row, row == seen.pointer);
            }
            let light = row == seen.focus && row != seen.dimmed;
            if seen.focus != 0 && ui.lit(row).is_some_and(|on| on != light) {
                ui.light(row, light);
            }
        }
    }

    /// A click on an item. False: the item did nothing with it.
    fn click(&mut self, f: &Frame, screen: &mut Screen, at: usize, item: &Item, p: Point, map: Option<&mut Map>) -> bool {
        let ui = f.ui;
        if screen.focused != item.widget && !self.focus(f, screen, at, item) {
            return false;
        }
        if let Some(map) = map {
            if !ui.accept_by_item(item.widget) {
                map.open_when_ready(item.widget, f.now);
            }
            return true;
        }
        match control_at(&ui.controls(item), ui.range_of(item.widget).is_some(), p[0]) {
            Some(Control::Arrow(step)) if ui.adjust(item.widget, step) => true,
            Some(Control::Bar(bar)) => {
                let to = along(&bar, p[0]);
                let set = ui.set_range(item.widget, to);
                if set {
                    self.drag = Some(Drag { widget: item.widget, bar, to });
                }
                set
            }
            _ => ui.accept(item.widget),
        }
    }

    fn drag(&mut self, f: &Frame, screen: &Screen) {
        let Some(drag) = &mut self.drag else { return };
        if !f.mouse.held {
            self.drag = None;
            return;
        }
        // The bar of another screen, or one that is gone.
        if !screen.items.iter().any(|i| i.widget == drag.widget) {
            return;
        }
        if let Some(p) = ui_point(&screen.canvas, f.mouse.at) {
            let to = along(&drag.bar, p[0]);
            if (to - drag.to).abs() > 1e-4 {
                drag.to = to;
                f.ui.set_range(drag.widget, to);
            }
        }
    }

    /// A look at a screen without the focus: the mouse moving onto one of
    /// its items, or a click on one, gives it the focus.
    pub(super) fn look_aside(&mut self, f: &mut Frame, root: u64, mut map: Option<&mut Map>) {
        let ui = f.ui;
        let on_map = map.is_some();
        if !on_map && self.chosen != root && !may_cross(ui.layer(self.chosen), ui.layer(root)) {
            self.aside.retain(|a| a.root != root);
            return;
        }
        self.aside.retain(|a| f.now.saturating_sub(a.at) < ASIDE_US);
        if !self.aside.iter().any(|a| a.root == root) {
            let Some(screen) = ui.screen(root) else { return };
            let ours = |i: &Item| ui.visible(i.widget) && !(on_map && is_the_map(&screen.canvas, &i.rect));
            let items = screen.items.iter().filter(|i| ours(i)).copied().collect();
            self.aside.push(Aside { root, items, canvas: screen.canvas, at: f.now });
        }
        let Some(aside) = self.aside.iter().find(|a| a.root == root) else { return };
        if let Some(map) = map.as_deref_mut() {
            map.cover(aside.items.iter().map(|i| share_of(&aside.canvas, &i.rect)));
        }
        let under = |share: Point| {
            let p = ui_point(&aside.canvas, share)?;
            aside.items.iter().find(|i| contains(&i.rect, p)).copied()
        };
        let clicked = f.mouse.click.and_then(under);
        let hovered = under(f.mouse.at).filter(|_| f.mouse.moved && !f.mouse.suspended);
        let Some(item) = clicked.or(hovered) else { return };
        // The list may have changed since it was read.
        if !ui.attached(item.widget, &f.tops) || !ui.still_there(item.leaf, &f.tops) {
            self.aside.retain(|a| a.root != root);
            return;
        }
        if clicked.is_some() {
            f.mouse.click = None;
        }
        let got = self.cross(f, root, &item, !on_map);
        if clicked.is_none() {
            return;
        }
        let did = got
            && match map {
                Some(map) => {
                    map.open_when_ready(item.widget, f.now);
                    true
                }
                None => ui.accept(item.widget),
            };
        f.unused.click = !did;
    }

    /// Moves the focus from the screen that has it to an item of another, as
    /// the D-pad does between panels. When the item refuses, the first screen
    /// gets it back. `guarded`: ask first whether the item can take it.
    pub(super) fn cross(&mut self, f: &Frame, root: u64, item: &Item, guarded: bool) -> bool {
        let ui = f.ui;
        if guarded && !(ui.active(root) && ui.ready(item.leaf) && ui.visible(item.widget)) {
            return false;
        }
        let from = Some(self.chosen).filter(|&c| c != 0 && c != root && ui.is_nav(c) && ui.has_focus(c));
        let back = from.map(|from| (from, ui.focused(from))).filter(|&(_, w)| w != 0).map(|(from, w)| (from, ui.rect(w)));
        if let Some(from) = from {
            ui.drop_focus(from);
        }
        ui.focus_nearest(item.leaf, centre(&item.rect));
        self.last_step = f.now;
        let got = ui.focused(root) == item.widget;
        if got {
            self.given.push((root, f.now));
        } else if let Some((from, rect)) = back.filter(|(_, r)| guarded && super::geometry::rect_ok(r)) {
            ui.focus_nearest(from, centre(&rect));
            self.given.push((from, f.now));
        }
        got
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 0x1000;
    const LIST: u64 = 0x2000;

    fn screen(root: u64, context: u64, on_top: bool, since: u64) -> Candidate {
        Candidate { root, layer: Some(Layer { context, on_top }), since }
    }

    fn won(before: u64, screens: &[Candidate]) -> u64 {
        winner(before, screens).map_or(0, |c| c.root)
    }

    #[test]
    fn the_screen_on_top_of_its_context_gets_the_input() {
        let page = screen(PAGE, 1, false, 500);
        let list = screen(LIST, 2, true, 100);
        assert_eq!(won(PAGE, &[page, list]), LIST);
        assert_eq!(won(LIST, &[page, list]), LIST);
        assert_eq!(won(0, &[page, list]), LIST);
    }

    #[test]
    fn of_two_on_top_the_last_one_opened_gets_it() {
        let page = screen(PAGE, 1, true, 100);
        let list = screen(LIST, 2, true, 500);
        assert_eq!(won(PAGE, &[page, list]), LIST);
        // A page the pointer itself gave the focus did not open.
        let page = screen(PAGE, 1, true, 0);
        assert_eq!(won(LIST, &[page, list]), LIST);
    }

    #[test]
    fn without_a_reason_the_input_stays_where_it_was() {
        let a = screen(PAGE, 1, true, 100);
        let b = screen(LIST, 1, true, 500);
        assert_eq!(won(PAGE, &[a, b]), PAGE, "one context: both take the mouse");
        assert_eq!(won(PAGE, &[b, a]), PAGE);
        let unknown = Candidate { root: LIST, layer: None, since: 500 };
        assert_eq!(won(PAGE, &[a, unknown]), PAGE);
        assert_eq!(won(PAGE, &[]), 0);
        assert_eq!(won(0x9999, &[b]), LIST, "the one before is gone");
    }

    #[test]
    fn the_focus_crosses_only_within_one_context() {
        let top = |context| Some(Layer { context, on_top: true });
        let under = |context| Some(Layer { context, on_top: false });
        assert!(may_cross(top(1), top(1)));
        assert!(!may_cross(top(1), top(2)));
        assert!(!may_cross(top(1), under(1)));
        assert!(!may_cross(None, under(1)));
        assert!(may_cross(None, top(1)));
        assert!(may_cross(top(1), None));
    }

    #[test]
    fn a_notch_follows_the_lists_axis() {
        assert_eq!(wheel_step((-1, 2), true), (0, -1));
        assert_eq!(wheel_step((-1, 2), false), (0, 1));
        assert_eq!(wheel_step((3, -1), true), (-1, 0));
        assert_eq!(wheel_step((3, -1), false), (1, 0));
        assert_eq!(wheel_step((1, 1), false), (0, 1), "a grid goes by rows");
        assert_eq!(wheel_step((-1, -1), true), (0, -1));
    }
}
