//! The mouse on the tab bars: a click goes to a tab, the wheel to the next.

use super::Frame;
use super::geometry::{Point, contains, into_bar, rect_ok, tab_band, ui_point};
use super::title::{Bars, Tab, Ui};

/// The screens' trees are walked for tab bars again after this, or sooner
/// (`CHANGED_US`) when the screens changed.
const WALK_US: u64 = 1_000_000;
const CHANGED_US: u64 = 250_000;
/// A click several tabs away gives up after this long or this many steps.
const GO_US: u64 = 2_000_000;
const GO_STEPS: u32 = 16;

/// A click several tabs away: the bar goes there one tab at a time.
struct Going {
    to: i32,
    since: u64,
    steps: u32,
}

#[derive(Default)]
pub(super) struct Tabs {
    bars: Bars,
    tops: Vec<u64>,
    walked: u64,
    going: Option<Going>,
}

/// What a click several tabs away does in this frame.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Done,
    Wait,
    Step { forward: bool },
}

fn next_step(going: &Going, now: u64, index: i32, changing: bool) -> Next {
    if index == going.to || now.saturating_sub(going.since) > GO_US || going.steps >= GO_STEPS {
        Next::Done
    } else if changing {
        Next::Wait
    } else {
        Next::Step { forward: going.to > index }
    }
}

impl Tabs {
    /// The tab bar on the screen (0: none).
    pub(super) fn header(&self) -> u64 {
        self.bars.header
    }

    /// Finds the bars of the screens shown now, and does what the mouse asks
    /// of the one that belongs to the whole menu. The trees are walked only
    /// when the mouse did something, or on the world map, which must know
    /// where its bar is before that.
    pub(super) fn frame(&mut self, f: &mut Frame, on_map: bool) {
        let ui = f.ui;
        let kept = |w: u64| w == 0 || (ui.attached(w, &f.tops) && ui.visible(w));
        let header_kept = kept(self.bars.header) && (self.bars.header == 0 || ui.is_header(self.bars.header));
        let changed = self.tops != f.tops || !header_kept || !kept(self.bars.control_widget);
        if !header_kept {
            self.bars.header = 0;
            self.going = None;
        }
        let wanted = f.mouse.click.is_some() || f.mouse.notches != 0 || (on_map && self.bars.header == 0);
        if wanted && f.now.saturating_sub(self.walked) >= if changed { CHANGED_US } else { WALK_US } {
            let header = self.bars.header;
            self.bars = ui.find_bars(&f.tops);
            self.tops.clone_from(&f.tops);
            self.walked = f.now;
            if self.bars.header != header {
                self.going = None;
            }
        }
        let header = self.bars.header;
        if header == 0 {
            return;
        }
        self.go_on(f, header);
        let (canvas, bar) = (ui.rect(ui.top(header)), ui.rect(header));
        if !rect_ok(&bar) {
            return;
        }
        let over = |share: Point| ui_point(&canvas, share).filter(|&p| contains(&tab_band(&bar), p));
        if let Some(p) = f.mouse.click.and_then(over) {
            f.mouse.click = None;
            if let Some(tab) = ui.header_at(header, into_bar(&bar, p)) {
                self.go(f, header, tab);
            }
        }
        if f.mouse.notches != 0 && over(f.mouse.at).is_some() {
            let up = std::mem::take(&mut f.mouse.notches) > 0;
            self.go(f, header, if up { Tab::Before } else { Tab::After });
        }
    }

    fn go(&mut self, f: &Frame, header: u64, tab: Tab) {
        let ui = f.ui;
        let from = ui.header_index(header);
        if ui.header_changing(header) {
            return;
        }
        let to = ui.header_target(header, tab);
        if to < 0 || to == from {
            return;
        }
        let forward = match tab {
            Tab::At(_) => to > from,
            Tab::Before => false,
            Tab::After => true,
        };
        match ui.header_step(header, forward) {
            Some(true) => self.going = (ui.header_index(header) != to).then_some(Going { to, since: f.now, steps: 1 }),
            // The bar itself refuses now: nothing is forced on it.
            Some(false) => {}
            None => ui.header_select(header, to, forward),
        }
    }

    fn go_on(&mut self, f: &Frame, header: u64) {
        let Some(going) = &mut self.going else { return };
        match next_step(going, f.now, f.ui.header_index(header), f.ui.header_changing(header)) {
            Next::Wait => {}
            Next::Step { forward } if f.ui.header_step(header, forward) == Some(true) => going.steps += 1,
            Next::Step { .. } | Next::Done => self.going = None,
        }
    }

    /// A click on a tab that belongs to a page. False: there is none at `p`.
    pub(super) fn click(&self, ui: &Ui, p: Point, tops: &[u64]) -> bool {
        let at = |w: u64| ui.attached(w, tops) && ui.visible(w) && contains(&ui.rect(w), p);
        if let Some(i) = self.bars.control_tabs.iter().position(|&w| at(w)) {
            ui.select_control_tab(&self.bars, Tab::At(i as i32));
            return true;
        }
        let tab = self.bars.tabs.iter().copied().find(|&w| at(w));
        if let Some(tab) = tab {
            ui.accept(tab);
        }
        tab.is_some()
    }

    /// The wheel over a page's tabs. False: they are not at `p`.
    pub(super) fn wheel(&self, ui: &Ui, p: Point, notches: i32, tops: &[u64]) -> bool {
        let bar = self.bars.control_widget;
        if bar == 0 || !ui.attached(bar, tops) || !contains(&ui.rect(bar), p) {
            return false;
        }
        for _ in 0..notches.unsigned_abs().min(4) {
            ui.select_control_tab(&self.bars, if notches > 0 { Tab::Before } else { Tab::After });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_tabs_away_steps_there_and_stops() {
        let going = |steps| Going { to: 3, since: 1_000, steps };
        assert_eq!(next_step(&going(1), 2_000, 1, false), Next::Step { forward: true });
        assert_eq!(next_step(&going(1), 2_000, 5, false), Next::Step { forward: false });
        assert_eq!(next_step(&going(1), 2_000, 1, true), Next::Wait);
        assert_eq!(next_step(&going(2), 2_000, 3, true), Next::Done, "there");
        assert_eq!(next_step(&going(2), 1_001 + GO_US, 1, true), Next::Done, "too long");
        assert_eq!(next_step(&going(GO_STEPS), 2_000, 1, false), Next::Done, "too many steps");
    }
}
