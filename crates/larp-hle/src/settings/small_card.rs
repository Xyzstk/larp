//! The profile for cards with 4 to 6 GB of memory (`small_card`,
//! `LARP_SMALL_CARD`): one switch for what such a card needs, in place of
//! nine rows a player would have to know.
//!
//! While it is on, the values below hold for the run and the player's own
//! stay in the files untouched, so switching it off brings every one of them
//! back. A variable the player set still goes first.
//!
//! The memory budgets are left to the layer: it sizes them to the card, and a
//! smaller pool than its own starves the title's streaming
//! (`larp_gpu::pager`).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use larp_game::settings::{SETTINGS, Target};
/// The options the profile holds, and what it has for a line of the recommended
/// settings (`super::recommend`). The launcher uses the same.
pub(super) use larp_recommend::{SMALL_CARD as VALUES, small_card as value};

use super::{Opt, Pick};

/// The share of the title's cars while the profile is on.
const CARS: f32 = 0.5;

static ON: AtomicBool = AtomicBool::new(false);

/// Whether the profile holds for this run ([`super::load`] has read it).
pub(super) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(super) fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// Whether the variable or the file at `settings` switches the profile on, for
/// what is decided before the settings are loaded: the console and the budgets.
pub fn asked(settings: &Path) -> bool {
    let Some(def) = SETTINGS.iter().find(|s| s.target == Target::SmallCard) else { return false };
    let env = super::env(def, &mut Vec::new()).map(|(_, value)| value);
    // As [`super::load`] reads it: the last line with a value of the option counts.
    let file = || {
        let text = super::read_text(settings).ok()?;
        let file = super::file::File::parse(&text);
        let pick = file.entries().filter(|e| e.key == def.key).filter_map(|e| super::parse(def, e.value)).last()??;
        Some(def.choices[pick].value)
    };
    env.or_else(file) == Some(1.0)
}

/// The cars' share the profile asks for (`crate::population`).
pub(crate) fn cars() -> Option<f32> {
    on().then_some(CARS)
}

/// Whether the profile leaves the menu's start option `key` out: a budget of
/// the player's own.
pub(super) fn leaves_out(key: &str) -> bool {
    on() && is_budget(key)
}

fn is_budget(key: &str) -> bool {
    matches!(key, "stream_budget" | "card_budget")
}

/// Puts the profile's values into the options it holds.
pub(super) fn hold(opts: &mut [Opt]) {
    for (key, value) in VALUES {
        if let Some(o) = opts.iter_mut().find(|o| o.def.key == *key) {
            o.held = choice(o, value);
        }
    }
}

fn choice(o: &Opt, value: &str) -> Pick {
    o.def.choices.iter().position(|c| c.text == value)
}

#[cfg(test)]
mod tests {
    use super::super::{Opt, file, parse};
    use super::{VALUES, asked, hold, is_budget};
    use larp_game::settings::{SETTINGS, size};

    fn opts(text: &str) -> Vec<Opt> {
        let file = file::File::parse(text);
        SETTINGS
            .iter()
            .map(|def| {
                let wanted = file
                    .entries()
                    .filter(|e| e.key == def.key)
                    .last()
                    .and_then(|e| parse(def, e.value))
                    .flatten();
                Opt { def, wanted, running: wanted, queued: None, title: None, held: None, env: None }
            })
            .collect()
    }

    fn written(opts: &[Opt], key: &str) -> Option<f64> {
        opts.iter().find(|o| o.def.key == key).expect(key).written()
    }

    #[test]
    fn every_value_of_the_profile_is_one_the_menu_has() {
        let mut opts = opts("");
        hold(&mut opts);
        for (key, value) in VALUES {
            let o = opts.iter().find(|o| o.def.key == *key).expect(key);
            assert_eq!(o.held.map(|i| o.def.choices[i].text), Some(*value), "{key}");
        }
    }

    /// The profile's values reach the title, the player's stay as they were
    /// saved, and options outside the profile are not touched.
    #[test]
    fn the_profile_holds_over_the_players_own_and_keeps_them() {
        let mut opts = opts("resolution = 2560x1440\ntexture_detail = full\nframe_generation = 2x\ngamma = 2.4\n");
        let own: Vec<_> = opts.iter().map(|o| (o.def.key, o.wanted, o.written())).collect();
        hold(&mut opts);
        assert_eq!(written(&opts, "resolution"), Some(size(1280, 720)));
        assert_eq!(written(&opts, "texture_detail"), Some(2.0));
        assert_eq!(written(&opts, "frame_generation"), Some(0.0));
        assert_eq!(written(&opts, "draw_scale"), Some(0.8));
        for (o, (key, wanted, before)) in opts.iter().zip(&own) {
            assert_eq!(o.wanted, *wanted, "{key}");
            if VALUES.iter().all(|(held, _)| held != key) {
                assert_eq!(o.written(), *before, "{key}");
                assert!(o.fixed().is_none(), "{key}");
            }
        }
        for o in &mut opts {
            o.held = None;
        }
        for (o, (key, _, before)) in opts.iter().zip(&own) {
            assert_eq!(o.written(), *before, "{key}");
        }
    }

    #[test]
    fn a_variable_goes_before_the_profile() {
        let mut opts = opts("");
        hold(&mut opts);
        let o = opts.iter_mut().find(|o| o.def.key == "resolution").unwrap();
        o.env = Some(("1080p".to_owned(), size(1920, 1080)));
        assert_eq!(o.written(), Some(size(1920, 1080)));
        assert_eq!(o.fixed().unwrap().by(), "LARP_RESOLUTION");
    }

    #[test]
    fn it_is_asked_for_in_the_settings_file() {
        let dir = std::env::temp_dir().join(format!("larp-small-card-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.ini");
        let mut got = Vec::new();
        for text in [
            None,
            Some("small_card = default\n"),
            Some("small_card = off\n"),
            Some("small_card = on\n"),
            // Not a value: the start and the settings' own reading both keep the line before it.
            Some("small_card = on\nsmall_card = maybe\n"),
            Some("small_card = on\nsmall_card = default\n"),
        ] {
            if let Some(text) = text {
                std::fs::write(&settings, text).unwrap();
            }
            got.push(asked(&settings));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [false, false, false, true, true, false]);
    }

    #[test]
    fn only_the_budgets_among_the_start_options_are_left_out() {
        let left: Vec<_> = super::super::extra::STARTS.iter().map(|s| s.key).filter(|k| is_budget(k)).collect();
        assert_eq!(left, ["stream_budget", "card_budget"]);
    }
}
