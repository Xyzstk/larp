// SPDX-License-Identifier: GPL-3.0-or-later
//! The recommended settings for the player's card. The table is LARP's own
//! (`larp-recommend`, `docs/recommended-settings.md`), and so are the reasons, taken
//! from its English texts. This module says what the launcher knows of the PC, where
//! each line is kept, and how a line is named to the player.

use super::Os;
use super::gamesettings::Store;
use super::gpu::{Adapter, Vendor};
use super::replaced::Folders;
use super::settings_schema::Setting;
use super::sysinfo::SystemInfo;
use larp_recommend::{Advice, Change, Display, Hardware};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Where the launcher keeps one value.
#[derive(Clone, Debug)]
pub enum Slot {
    /// The console chosen on Home; the launcher names it at every start.
    Console,
    /// A row of the Settings page.
    Row(&'static Setting),
    /// A line of the F10 menu's own files that has no row.
    Line(Store, String),
}

/// Every place a line of the table is kept, the one that wins first. The streaming
/// budget of `options.ini` goes before F10's: LARP's start scripts pass it on.
pub fn slots(key: &str) -> Vec<Slot> {
    let row = |key| Setting::by_key(key).map(Slot::Row);
    let line = |store| Some(Slot::Line(store, key.to_owned()));
    let found = match key {
        "console" => [Some(Slot::Console), None],
        "resolution" => [row("LARP_RESOLUTION"), None],
        "upscaler_mode" => [row("LARP_UPSCALER_SCALE"), None],
        "frame_generation" => [row("LARP_FRAME_GENERATION"), None],
        "stream_budget" => [row("stream_budget"), line(Store::Menu)],
        "card_budget" => [line(Store::Menu), None],
        "texture_detail" | "global_illumination_quality" => [line(Store::Settings), None],
        _ => [None, None],
    };
    found.into_iter().flatten().collect()
}

/// F10's note, in its menu file, that its own question about these settings is answered.
pub const ASKED: &str = "recommend_prompt";

/// One line of the review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub change: Change,
    /// Why the launcher leaves it alone, if it does.
    pub left: Option<String>,
    /// Whether the player wants it.
    pub on: bool,
    /// What else there is to know before ticking it.
    pub note: Option<&'static str>,
}

impl Item {
    /// Whether the player reads the same in both.
    fn says(&self, other: &Item) -> bool {
        (&self.change, &self.left, self.note) == (&other.change, &other.left, other.note)
    }
}

/// What the player sees before anything changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub card: String,
    pub items: Vec<Item>,
    /// The game, and the folders of the files that would be written.
    pub game: PathBuf,
    pub folders: Folders,
    pub saves: bool,
    /// Why this list took the place of the one the player agreed to.
    pub again: Option<&'static str>,
}

impl Review {
    /// What is not as it was when the player looked at `seen`, if anything. The ticks
    /// are the player's own.
    pub fn differs(&self, seen: &Review) -> Option<&'static str> {
        if (&self.folders, &self.game) != (&seen.folders, &seen.game) {
            Some("The game, LARP or its data is in another folder now.")
        } else if self.saves != seen.saves {
            Some("Saves were added or taken away in the meantime.")
        } else if self.items.len() != seen.items.len()
            || !self.items.iter().zip(&seen.items).all(|(a, b)| a.says(b))
        {
            Some("A setting was changed in the meantime.")
        } else {
            None
        }
    }

    /// Takes over the ticks of the lines that are still the same.
    pub fn keep_ticks(&mut self, seen: &Review) {
        for item in &mut self.items {
            if let Some(old) = seen.items.iter().find(|old| old.says(item)) {
                item.on = old.on;
            }
        }
    }
}

/// This PC as the table takes it. `None` when the card's model or memory is not known:
/// on Linux the system gives the launcher only a number for the card, and a card of
/// unknown memory is not a small one.
pub fn hardware(
    card: &Adapter,
    sys: &SystemInfo,
    monitor: Option<(u32, u32)>,
    os: Os,
) -> Option<Hardware> {
    if !card.model_known() || card.vram == 0 {
        return None;
    }
    Some(Hardware {
        gpu: card.name.clone(),
        vendor: match card.vendor {
            Vendor::Nvidia => larp_recommend::Vendor::Nvidia,
            Vendor::Amd => larp_recommend::Vendor::Amd,
            Vendor::Intel => larp_recommend::Vendor::Intel,
            Vendor::Unknown => larp_recommend::Vendor::Other,
        },
        vram_mb: card.vram >> 20,
        ram_gb: (sys.ram_mb + 512) >> 10,
        threads: std::thread::available_parallelism().map_or(0, |n| n.get() as u32),
        os: match os {
            Os::Windows => larp_recommend::Os::Windows11,
            Os::Linux => larp_recommend::Os::Proton,
        },
        display: monitor.map(|(width, height)| Display {
            width,
            height,
            ..Display::default()
        }),
    })
}

/// LARP's own English text for `key`, or nothing.
pub fn text(key: &str) -> &'static str {
    static TEXTS: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    #[derive(Deserialize)]
    struct Locale {
        messages: std::collections::HashMap<String, String>,
    }
    TEXTS
        .get_or_init(|| {
            let all = include_str!("../../../../locales/en.json");
            let mut messages = serde_json::from_str::<Locale>(all).map_or_else(|_| Default::default(), |l| l.messages);
            messages.retain(|k, _| k.starts_with("recommend."));
            messages
        })
        .get(key)
        .map_or("", String::as_str)
}

/// What there is to say about a card the table has no settings for.
pub fn no_settings(advice: &[Advice]) -> &'static str {
    match advice.first() {
        Some(Advice::ArcA) => text("recommend.advice.arc_a"),
        Some(Advice::NoRayTracing) => text("recommend.advice.no_rt"),
        Some(Advice::Integrated) => text("recommend.advice.igpu"),
        Some(Advice::SteamDeck) => text("recommend.advice.deck"),
        _ => "",
    }
}

/// The name of a line, as its row or the F10 menu has it.
pub fn label(key: &str) -> &'static str {
    match (key, slots(key).first()) {
        ("card_budget", _) => "VRAM limit",
        ("texture_detail", _) => "Texture detail",
        ("global_illumination_quality", _) => "Global illumination quality",
        (_, Some(Slot::Console)) => "Console",
        (_, Some(Slot::Row(setting))) => setting.label,
        _ => "",
    }
}

/// `value` of a line in the words its row uses.
pub fn shown(key: &str, value: &str) -> String {
    let given = (!value.is_empty() && value != "default").then_some(value);
    match (slots(key).first(), given) {
        (Some(Slot::Console), Some("series-s")) => "Series S".to_owned(),
        (Some(Slot::Console), _) => "Series X".to_owned(),
        (Some(Slot::Row(setting)), given) => setting.describe(given),
        (_, Some(value)) => value.to_owned(),
        (_, None) => "Default".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_recommend::{Place, changes, propose};

    fn card(name: &str, vendor: Vendor, gb: u64) -> Adapter {
        Adapter {
            name: name.into(),
            vendor,
            vram: gb << 30,
            driver: String::new(),
        }
    }

    /// Whatever the table proposes has a place, a name, a reason, and a value the
    /// place takes.
    #[test]
    fn every_line_of_the_table_can_be_shown_and_written() {
        let sys = SystemInfo::default();
        // What makes each guarded line apply.
        let now = |_: Place, key: &str| {
            match key {
                "console" => "series-x",
                "resolution" => "3840x2160",
                "stream_budget" | "card_budget" => "90000",
                "global_illumination_quality" => "ultra",
                _ => "",
            }
            .to_owned()
        };
        let mut seen = std::collections::BTreeSet::new();
        for (name, vendor, gb) in [
            ("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 6),
            ("NVIDIA GeForce RTX 3070", Vendor::Nvidia, 8),
            ("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12),
            ("AMD Radeon RX 9070 XT", Vendor::Amd, 16),
        ] {
            let hw = hardware(&card(name, vendor, gb), &sys, Some((2560, 1440)), Os::Windows);
            for c in changes(&propose(&hw.unwrap(), None), &now) {
                let key = c.line.key;
                seen.insert(key);
                assert!(!label(key).is_empty() && !text(c.line.why).is_empty(), "{key}");
                assert!(!shown(key, c.line.value).contains("set by hand"), "{key}");
                let places = slots(key);
                assert!(!places.is_empty(), "{key}");
                for slot in places {
                    if let Slot::Row(setting) = slot {
                        assert!(
                            c.line.value == "default" || setting.accepts(c.line.value),
                            "{key} = {}",
                            c.line.value
                        );
                    }
                }
            }
        }
        assert_eq!(seen.len(), 8, "{seen:?}");
    }

    #[test]
    fn a_card_known_only_by_its_number_gets_no_recommendation() {
        let sys = SystemInfo::default();
        let name = super::super::gpu::sysfs_name(Vendor::Nvidia, "0x2684", 0);
        assert_eq!(hardware(&card(&name, Vendor::Nvidia, 0), &sys, None, Os::Linux), None);
        let known = card("NVIDIA GeForce RTX 4090", Vendor::Nvidia, 24);
        assert!(hardware(&known, &sys, None, Os::Windows).is_some());
        // Nor does one whose memory the system does not say.
        let unknown = card("NVIDIA GeForce RTX 4090", Vendor::Nvidia, 0);
        assert_eq!(hardware(&unknown, &sys, None, Os::Windows), None);
    }

    #[test]
    fn a_card_without_settings_says_why() {
        let sys = SystemInfo::default();
        for (name, vendor) in [
            ("NVIDIA GeForce GTX 1660 SUPER", Vendor::Nvidia),
            ("Intel(R) Arc(TM) A770 Graphics", Vendor::Intel),
        ] {
            let hw = hardware(&card(name, vendor, 6), &sys, None, Os::Windows).unwrap();
            let p = propose(&hw, None);
            assert!(p.lines.is_empty() && !no_settings(&p.advice).is_empty(), "{name}");
        }
    }
}
