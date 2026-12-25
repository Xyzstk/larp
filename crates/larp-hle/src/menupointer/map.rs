//! The mouse on the world map's side bar.
//!
//! The map itself (its cursor, click, drag and zoom) is `crate::mapmouse`'s.
//! This part takes the mouse on the screen's tab bar and side bar only, and
//! publishes where they are so that the map leaves them alone.

use super::Frame;
use super::geometry::{Rect, contains, rect_ok, share_of, tab_band};
use super::look::Looks;
use super::title::{ACCEPT, Item, MENU_OPTION, PRE_ACCEPT, Screen, Ui};

/// The hotkeys of the map's screen by the hash of their names: the one that
/// opens the chosen item, and the one that goes back out of the opened index.
const OPEN_ITEM: u32 = 0xfdd3_fe36;
const BACK: u32 = 0x3741_8674;

const WALK_US: u64 = 500_000;
/// A click waits this long for the map's script to turn on what it asks for.
const OPEN_US: u64 = 600_000;
/// A click waits this long for the side bar to come back from an index.
const RETURN_US: u64 = 1_500_000;

/// The side bar as it was when it last had the focus.
struct Kept {
    root: u64,
    items: Vec<Item>,
    shares: Vec<Rect>,
    at: u64,
}

#[derive(Default)]
pub(super) struct Map {
    /// The top widget of the map's screen (0: the map is closed).
    top: u64,
    walked: u64,
    roots: Vec<u64>,
    open_item: u64,
    back: u64,
    kept: Vec<Kept>,
    /// A clicked item whose own handler did not take the click, since when.
    opening: Option<(u64, u64)>,
    /// A side bar item clicked while an index was open, since when.
    returning: Option<(u64, Item, u64)>,
    /// What the tab bar and side bar cover in this frame, as shares.
    covered: Vec<Rect>,
    now: u64,
}

/// What a click on the side bar does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opening {
    /// The pad's A on the screen (set the destination).
    Accept,
    /// The D-pad right: the item opens.
    Open,
    Wait,
    Drop,
}

/// The screen's accept comes first; an item that has nothing to accept opens.
fn opening_step(accept_on: bool, open_on: bool, waited: u64) -> Opening {
    if waited > OPEN_US {
        Opening::Drop
    } else if accept_on {
        Opening::Accept
    } else if open_on {
        Opening::Open
    } else {
        Opening::Wait
    }
}

impl Map {
    pub(super) fn is_open(&self) -> bool {
        self.top != 0
    }

    /// Reads the map's screen, whose map widget is `widget`, and gives its
    /// navigations' roots.
    pub(super) fn begin(&mut self, f: &mut Frame, widget: u64) -> Vec<u64> {
        let ui = f.ui;
        self.now = f.now;
        self.covered.clear();
        let top = ui.top(widget);
        if !f.tops.contains(&top) {
            f.tops.push(top);
        }
        if self.top != top || f.now.saturating_sub(self.walked) > WALK_US {
            if self.top != top {
                *self = Self { top, now: f.now, ..Self::default() };
            }
            self.walked = f.now;
            let (roots, hotkeys) = ui.walk(top);
            let named = |name, class| move |&&h: &&u64| ui.hotkey_name(h) == name && ui.waits_for(h) == class;
            self.roots = roots;
            self.open_item = hotkeys.iter().find(named(OPEN_ITEM, MENU_OPTION)).copied().unwrap_or(0);
            // Several pages of the map have a "back"; the one beside "open" is meant.
            let page = ui.widget_of(self.open_item);
            self.back = hotkeys
                .iter()
                .filter(named(BACK, PRE_ACCEPT))
                .find(|&&h| page.is_some() && ui.widget_of(h) == page)
                .copied()
                .unwrap_or(0);
        }
        let roots = &mut self.roots;
        roots.retain(|&root| ui.still_there(root, &f.tops) && ui.is_nav(root));
        roots.clone()
    }

    /// These rects are the side bar's in this frame.
    pub(super) fn cover(&mut self, shares: impl IntoIterator<Item = Rect>) {
        self.covered.extend(shares.into_iter().filter(rect_ok));
    }

    /// The side bar has the focus: what it holds is remembered.
    pub(super) fn keep(&mut self, ui: &Ui, screen: &Screen) {
        let share = |r: &Rect| share_of(&screen.canvas, r);
        let shares: Vec<Rect> = screen.items.iter().map(|i| share(&i.rect)).collect();
        self.cover(shares.iter().copied());
        let lists = ui.lists(&screen.items).into_iter().map(|w| ui.rect(w));
        let lists: Vec<Rect> = lists.filter(|r| !super::geometry::is_the_map(&screen.canvas, r)).map(|r| share(&r)).collect();
        self.cover(lists);
        self.kept.retain(|k| k.root != screen.root);
        self.kept.push(Kept { root: screen.root, items: screen.items.clone(), shares, at: self.now });
    }

    /// The item has the focus but did not take the click: the screen's own
    /// accept or "open" gets it as soon as the map's script turned one on.
    pub(super) fn open_when_ready(&mut self, item: u64, now: u64) {
        self.opening = Some((item, now));
    }

    /// The side bar and the opened index, when an index is open: then the
    /// tab bar is hidden, the side bar is off and a list has the focus.
    fn index(&self, ui: &Ui, header: u64) -> Option<usize> {
        if header != 0 && ui.visible(header) {
            return None;
        }
        let (at, side) = self
            .kept
            .iter()
            .enumerate()
            .filter(|(_, k)| self.roots.contains(&k.root) && !ui.active(k.root))
            .max_by_key(|(_, k)| k.at)?;
        let list = |&&r: &&u64| {
            r != side.root && ui.active(r) && ui.has_focus(r) && ui.widget_of(r).is_some_and(|w| ui.visible(w))
        };
        self.roots.iter().find(list).map(|_| at)
    }

    /// Before the looks: an open index, and the clicks that wait.
    pub(super) fn frame(&mut self, f: &mut Frame, looks: &mut Looks, header: u64) {
        let ui = f.ui;
        if header != 0 && ui.visible(header) {
            let canvas = ui.rect(ui.top(header));
            self.cover([share_of(&canvas, &tab_band(&ui.rect(header)))]);
        }
        if let Some(at) = self.index(ui, header) {
            // The title gives an index's side bar no mouse; it stays ours.
            let kept = &self.kept[at];
            let (root, items, shares) = (kept.root, kept.items.clone(), kept.shares.clone());
            for item in items.iter().filter(|i| ui.attached(i.widget, &f.tops)) {
                if ui.hovered(item.widget) == Some(true) {
                    ui.set_hovered(item.widget, false);
                }
            }
            let hit = f.mouse.click.and_then(|p| shares.iter().position(|r| contains(r, p)));
            self.cover(shares);
            if let Some(i) = hit {
                f.mouse.click = None;
                if ui.still_there(self.back, &f.tops) && ui.hotkey_on(self.back) && ui.press_hotkey(self.back) {
                    self.returning = Some((root, items[i], f.now));
                }
            }
        }
        if let Some((root, item, since)) = self.returning {
            if f.now.saturating_sub(since) > RETURN_US || !self.roots.contains(&root) {
                self.returning = None;
            } else if ui.active(root) {
                self.returning = None;
                let there = ui.attached(item.widget, &f.tops) && ui.still_there(item.leaf, &f.tops);
                if there && looks.cross(f, root, &item, false) {
                    self.open_when_ready(item.widget, f.now);
                }
            }
        }
        if let Some((item, since)) = self.opening {
            let accept = Some(item).filter(|&i| ui.attached(i, &f.tops)).and_then(|i| ui.hotkey_above(i, ACCEPT, true));
            let open_on = ui.still_there(self.open_item, &f.tops) && ui.hotkey_on(self.open_item);
            match opening_step(accept.is_some(), open_on, f.now.saturating_sub(since)) {
                Opening::Wait => return,
                Opening::Drop => {}
                Opening::Accept => {
                    if let Some(h) = accept {
                        ui.press_hotkey(h);
                    }
                }
                Opening::Open => {
                    ui.press_hotkey(self.open_item);
                }
            }
            self.opening = None;
        }
    }

    pub(super) fn covered(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.covered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_bar_click_accepts_first_and_opens_else() {
        assert_eq!(opening_step(true, false, 0), Opening::Accept);
        assert_eq!(opening_step(true, true, 0), Opening::Accept);
        assert_eq!(opening_step(false, true, 0), Opening::Open);
        assert_eq!(opening_step(false, false, OPEN_US), Opening::Wait);
        assert_eq!(opening_step(true, true, OPEN_US + 1), Opening::Drop, "an old click does nothing");
    }
}
