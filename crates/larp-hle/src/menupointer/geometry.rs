//! Rects and points of the menus, without the title.
//!
//! A rect is `[x, y, width, height]`. The mouse comes as a share of the
//! interface's canvas (0..1 each way), the widgets in the canvas' own units.

pub(super) type Rect = [f32; 4];
pub(super) type Point = [f32; 2];

/// No rect: [`contains`] never holds for it.
pub(super) const NOWHERE: Rect = [f32::NAN; 4];

pub(super) fn rect_ok(r: &Rect) -> bool {
    r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0
}

pub(super) fn contains(r: &Rect, p: Point) -> bool {
    rect_ok(r) && p[0] >= r[0] && p[0] < r[0] + r[2] && p[1] >= r[1] && p[1] < r[1] + r[3]
}

pub(super) fn centre(r: &Rect) -> Point {
    [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]
}

/// The mouse in the canvas' units.
pub(super) fn ui_point(canvas: &Rect, share: Point) -> Option<Point> {
    rect_ok(canvas).then(|| [canvas[0] + share[0] * canvas[2], canvas[1] + share[1] * canvas[3]])
}

/// A rect of the canvas as shares of it, the mouse's units.
pub(super) fn share_of(canvas: &Rect, r: &Rect) -> Rect {
    if !rect_ok(canvas) || !rect_ok(r) {
        return NOWHERE;
    }
    [(r[0] - canvas[0]) / canvas[2], (r[1] - canvas[1]) / canvas[3], r[2] / canvas[2], r[3] / canvas[3]]
}

/// A tab bar's click band: half its height more above and below, because the
/// tabs are drawn a little below the rect the title lays them out in.
pub(super) fn tab_band(bar: &Rect) -> Rect {
    let margin = 0.5 * bar[3];
    [bar[0], bar[1] - margin, bar[2], bar[3] + 2.0 * margin]
}

/// A point of the band moved into the bar's own rect (same x): one unit off its edges, or to its
/// middle where it is too thin for that.
pub(super) fn into_bar(bar: &Rect, p: Point) -> Point {
    let inset = (0.5 * bar[3]).min(1.0);
    [p[0], p[1].max(bar[1] + inset).min(bar[1] + bar[3] - inset)]
}

/// An item this large is the world map itself, not its side bar.
const MAP_SHARE: f32 = 0.25;

pub(super) fn is_the_map(canvas: &Rect, r: &Rect) -> bool {
    rect_ok(canvas) && rect_ok(r) && r[2] * r[3] > MAP_SHARE * canvas[2] * canvas[3]
}

/// What a row of the settings can hold besides its text.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Controls {
    pub left: Option<Rect>,
    pub right: Option<Rect>,
    pub bar: Option<Rect>,
}

/// Finds a row's controls among the rects of its visible parts: the arrows
/// are the two rightmost small parts of its right third, the bar is the
/// widest flat part between its middle and the arrows.
pub(super) fn controls_in(row: &Rect, parts: &[Rect]) -> Controls {
    let inside = |r: &&Rect| rect_ok(r) && r[0] >= row[0] - 1.0 && r[0] + r[2] <= row[0] + row[2] + 1.0;
    let right_third = row[0] + row[2] * (2.0 / 3.0);
    let mut small: Vec<Rect> = parts
        .iter()
        .filter(inside)
        .filter(|r| r[0] >= right_third && r[2] <= 0.1 * row[2] && r[3] <= row[3])
        .copied()
        .collect();
    small.sort_by(|a, b| a[0].total_cmp(&b[0]));
    small.dedup_by(|a, b| (a[0] - b[0]).abs() < 1.0);
    let (left, right) = match small[..] {
        [.., left, right] => (Some(left), Some(right)),
        _ => (None, None),
    };
    let arrows_from = left.map_or(row[0] + row[2], |l| l[0]);
    let bar = parts
        .iter()
        .filter(inside)
        .filter(|r| r[0] >= row[0] + 0.4 * row[2] && r[0] + r[2] <= arrows_from + 1.0)
        .filter(|r| r[3] < 0.5 * row[3] && r[2] > 0.1 * row[2])
        .max_by(|a, b| a[2].total_cmp(&b[2]))
        .copied();
    Controls { left, right, bar }
}

/// Which control of the row is at `x`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Control {
    /// An arrow: one step down (-1) or up (1).
    Arrow(i8),
    /// The bar, with its rect.
    Bar(Rect),
}

pub(super) fn control_at(controls: &Controls, has_range: bool, x: f32) -> Option<Control> {
    let across = |r: &Rect| x >= r[0] && x < r[0] + r[2];
    if controls.left.as_ref().is_some_and(across) {
        return Some(Control::Arrow(-1));
    }
    if controls.right.as_ref().is_some_and(across) {
        return Some(Control::Arrow(1));
    }
    controls.bar.filter(|b| has_range && across(b)).map(Control::Bar)
}

/// Where on a bar `x` is, 0..1.
pub(super) fn along(bar: &Rect, x: f32) -> f32 {
    ((x - bar[0]) / bar[2]).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rect_holds_its_first_edge_and_not_its_last() {
        let r = [10.0, 20.0, 5.0, 4.0];
        assert!(contains(&r, [10.0, 20.0]));
        assert!(contains(&r, [14.9, 23.9]));
        assert!(!contains(&r, [15.0, 20.0]));
        assert!(!contains(&r, [10.0, 24.0]));
        for bad in [NOWHERE, [10.0, 20.0, 0.0, 4.0], [10.0, 20.0, -5.0, 4.0], [10.0, 20.0, f32::INFINITY, 4.0]] {
            assert!(!contains(&bad, [10.0, 20.0]), "{bad:?}");
        }
    }

    #[test]
    fn a_point_of_the_band_lands_inside_even_a_thin_bar() {
        for height in [0.5, 1.0, 2.0, 2.5, 40.0] {
            let bar = [100.0, 200.0, 300.0, height];
            let band = tab_band(&bar);
            for y in [band[1], 200.0 + 0.5 * height, band[1] + band[3]] {
                let p = into_bar(&bar, [150.0, y]);
                assert!(contains(&bar, p), "{height}: {y} went to {p:?}");
            }
        }
    }

    #[test]
    fn the_mouse_and_the_widgets_agree_on_a_canvas_that_starts_off_zero() {
        let canvas = [100.0, 50.0, 3840.0, 2160.0];
        let p = ui_point(&canvas, [0.25, 0.5]).unwrap();
        assert_eq!(p, [1060.0, 1130.0]);
        let share = share_of(&canvas, &[1060.0, 1130.0, 384.0, 216.0]);
        for (got, want) in share.iter().zip([0.25, 0.5, 0.1, 0.1]) {
            assert!((got - want).abs() < 1e-6, "{share:?}");
        }
        assert!(ui_point(&NOWHERE, [0.5, 0.5]).is_none());
        assert!(!rect_ok(&share_of(&canvas, &NOWHERE)));
    }

    #[test]
    fn a_click_just_below_the_tab_bar_hits_its_tab() {
        let bar = [160.0, 152.0, 1816.0, 72.0];
        let below = [682.7, 229.9];
        assert!(!contains(&bar, below));
        assert!(contains(&tab_band(&bar), below));
        let moved = into_bar(&bar, below);
        assert!(contains(&bar, moved));
        assert_eq!(moved[0], below[0]);
        // The page's list starts well under the band.
        assert!(!contains(&tab_band(&bar), [682.0, 348.0]));
    }

    #[test]
    fn a_rows_arrows_and_bar_are_told_from_its_text() {
        let row = [100.0, 40.0, 1000.0, 60.0];
        let text = [120.0, 45.0, 300.0, 50.0];
        let bar = [620.0, 60.0, 250.0, 10.0];
        let left = [900.0, 50.0, 30.0, 30.0];
        let right = [1050.0, 50.0, 30.0, 30.0];
        let outside = [1090.0, 50.0, 60.0, 30.0];
        let c = controls_in(&row, &[right, text, bar, left, left, outside, NOWHERE]);
        assert_eq!(c, Controls { left: Some(left), right: Some(right), bar: Some(bar) });
        assert_eq!(control_at(&c, true, 910.0), Some(Control::Arrow(-1)));
        assert_eq!(control_at(&c, true, 1060.0), Some(Control::Arrow(1)));
        assert_eq!(control_at(&c, true, 700.0), Some(Control::Bar(bar)));
        assert_eq!(control_at(&c, false, 700.0), None, "a bar without a value is a picture");
        assert_eq!(control_at(&c, true, 200.0), None);
        // One small part alone is no pair of arrows.
        assert_eq!(controls_in(&row, &[text, right]).right, None);
    }

    #[test]
    fn a_bars_position_stays_on_the_bar() {
        let bar = [600.0, 60.0, 200.0, 10.0];
        assert_eq!(along(&bar, 500.0), 0.0);
        assert_eq!(along(&bar, 700.0), 0.5);
        assert_eq!(along(&bar, 900.0), 1.0);
    }

    #[test]
    fn only_a_large_item_is_the_map() {
        let canvas = [0.0, 0.0, 3840.0, 2160.0];
        assert!(is_the_map(&canvas, &[0.0, 0.0, 3840.0, 2000.0]));
        assert!(!is_the_map(&canvas, &[60.0, 200.0, 700.0, 80.0]));
        assert!(!is_the_map(&canvas, &NOWHERE));
    }
}
