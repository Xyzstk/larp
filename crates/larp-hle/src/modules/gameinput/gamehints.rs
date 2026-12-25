//! Key hints for the minigames whose own prompts name no keys, and the pointer of those aimed with the mouse.
use larp_core::i18n;
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

/// The keys of a minigame, as its hint names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Keys { Dial, Arcade, ArcadeExit }

impl Keys {
    /// Each key, and the text of what it does.
    fn rows(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Keys::Dial => &[("W A S D", "hint.select_number"), ("Space", "hint.confirm_number"), ("R", "hint.exit")],
            Keys::Arcade => &[("B", "hint.menu"), ("Space", "hint.confirm")],
            Keys::ArcadeExit => &[("B", "hint.exit")],
        }
    }

    /// Rows of an output 1440 high that the title's own help takes in the corner.
    fn lift(self) -> u32 { if self == Keys::ArcadeExit { 0 } else { 150 } }

    fn panel(self) -> Panel {
        let rows = self.rows();
        let width = |text: &str| i18n::display_width(text) as u16;
        let column = rows.iter().map(|(key, _)| width(key)).max().unwrap_or(0) + 2;
        let columns = column + rows.iter().map(|(_, text)| width(i18n::text(text))).max().unwrap_or(0);
        let rows = rows.iter().map(|&(key, text)| Row {
            band: Band::Plain,
            spans: vec![
                Span { column: 0, text: key.to_owned(), tone: Tone::Value },
                Span { column, text: i18n::text(text).to_owned(), tone: Tone::Text },
            ],
        }).collect();
        Panel { columns, rows }
    }
}

/// What is on the screen now. Asked at every poll: only a change reaches the overlay, and a move of the pointer is one
/// number.
#[derive(Default)]
pub(super) struct GameHints { keys: Option<(Keys, &'static str)>, pointer: bool }

impl GameHints {
    /// `aim`: where the mouse aims, right and down from the middle of the window in halves of its height.
    pub(super) fn update(&mut self, keys: Option<Keys>, aim: Option<(f32, f32)>) {
        // The language can change while the hint is up.
        let keys = keys.map(|keys| (keys, i18n::language()));
        if self.keys != keys {
            self.keys = keys;
            match keys {
                Some((keys, _)) => overlay::show_hint(keys.panel(), keys.lift()),
                None => overlay::hide_hint(),
            }
        }
        match aim {
            Some(aim) => {
                let (right, down) = beside_the_line(aim);
                overlay::show_pointer(right, down);
            }
            None if self.pointer => overlay::hide_pointer(),
            None => {}
        }
        self.pointer = aim.is_some();
    }
}

/// The minigame draws its own line from the middle to where it aims, and the pointer stands a little beside its end.
fn beside_the_line((x, y): (f32, f32)) -> (f32, f32) {
    let length = x.hypot(y);
    if length <= 0.001 { return (x, y); }
    let by = 0.036 / length;
    (x - y * by, y + x * by)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_names_every_key_beside_its_text() {
        for keys in [Keys::Dial, Keys::Arcade, Keys::ArcadeExit] {
            let panel = keys.panel();
            assert_eq!(panel.rows.len(), keys.rows().len());
            for (row, (key, text)) in panel.rows.iter().zip(keys.rows()) {
                assert_ne!(i18n::text(text), *text, "{text} has no message");
                assert_eq!((row.spans[0].text.as_str(), row.spans[1].text.as_str()), (*key, i18n::text(text)));
                assert!(usize::from(row.spans[1].column) >= i18n::display_width(key) + 2);
                for span in &row.spans {
                    assert!(usize::from(span.column) + i18n::display_width(&span.text) <= usize::from(panel.columns));
                }
            }
        }
    }

    #[test]
    fn the_pointer_stands_beside_the_line_of_aim() {
        assert_eq!(beside_the_line((0.0, 0.0)), (0.0, 0.0));
        assert_eq!(beside_the_line((1.0, 0.0)), (1.0, 0.036));
        assert_eq!(beside_the_line((0.0, 0.5)), (-0.036, 0.5));
    }

    #[test]
    fn hints_go_when_the_minigame_ends() {
        let mut hints = GameHints::default();
        hints.update(None, None);
        assert_eq!((hints.keys, hints.pointer), (None, false));
        hints.update(Some(Keys::Arcade), Some((0.1, 0.2)));
        assert_eq!((hints.keys.map(|(keys, _)| keys), hints.pointer), (Some(Keys::Arcade), true));
        hints.update(Some(Keys::Arcade), None);
        assert!(!hints.pointer, "its menu is open");
        hints.update(None, None);
        assert_eq!((hints.keys, hints.pointer), (None, false));
    }
}
