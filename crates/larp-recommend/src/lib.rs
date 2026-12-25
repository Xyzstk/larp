//! The settings players' reports say work best on a card of a kind and
//! memory, as a function of the PC (`docs/recommended-settings.md` has the
//! table and its sources). Nothing is read, written or shown here: F10 and
//! `larp recommend` do that in `larp_hle::settings::recommend`, the launcher
//! (`apps/launcher`) on its Settings page.
//!
//! [`propose`] is the table: a PC ([`Hardware`]) to lines of `key = value`,
//! each with the message key of its reason, and to advice about what the
//! layer does not set itself. [`changes`] keeps the lines that differ from
//! what is set now.

/// Who made the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

impl Vendor {
    /// By the adapter's PCI vendor id.
    pub const fn of(id: u32) -> Self {
        match id {
            0x10DE => Self::Nvidia,
            0x1002 | 0x1022 => Self::Amd,
            0x8086 => Self::Intel,
            _ => Self::Other,
        }
    }
}

/// The system larp.exe runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows10,
    Windows11,
    /// Wine or Proton on Linux.
    Proton,
    /// Proton on a Steam Deck (`SteamDeck=1`).
    SteamDeck,
}

impl Os {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Windows10 => "Windows 10",
            Self::Windows11 => "Windows 11",
            Self::Proton => "Linux (Wine/Proton)",
            Self::SteamDeck => "Steam Deck",
        }
    }

    pub const fn on_wine(self) -> bool {
        matches!(self, Self::Proton | Self::SteamDeck)
    }
}

/// The desktop's display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    /// 0 when not known.
    pub refresh_hz: u32,
    /// Windows' HDR is on for it.
    pub hdr: bool,
}

/// This PC, as far as it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    /// The card's name as the driver gives it; empty when none was found.
    pub gpu: String,
    pub vendor: Vendor,
    /// The card's own memory in MiB (0: not known, or none of its own).
    pub vram_mb: u64,
    /// The system's memory in GiB, rounded to the nearest (0: not known).
    pub ram_gb: u64,
    /// Logical processors (0: not known).
    pub threads: u32,
    pub os: Os,
    pub display: Option<Display>,
}

/// The card's kind, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Rtx20,
    Rtx30,
    Rtx40,
    Rtx50,
    /// An NVIDIA card without ray tracing (GTX): release builds do not start on it.
    NvidiaOld,
    /// Radeon RX 6000.
    Rdna2,
    /// Radeon RX 7000.
    Rdna3,
    /// Radeon RX 9000.
    Rdna4,
    /// A Radeon before the RX 6000 (no ray tracing) or one built into a processor.
    AmdOther,
    /// Arc B-series.
    ArcB,
    /// Arc A-series: lacks a D3D12 feature the layer needs.
    ArcA,
    IntelOther,
    Unknown,
}

/// The card's own memory, as the table groups it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Under 6 GB.
    Small,
    Gb6,
    Gb8,
    /// 10 to 12 GB.
    Gb12,
    /// 16 GB and more.
    Gb16,
}

pub fn family(hw: &Hardware) -> Family {
    let name = hw.gpu.to_ascii_uppercase();
    // The digits after `tag`, as a number ("RX 6700 XT" -> 6700).
    let number_after = |tag: &str| -> Option<u32> {
        let rest = &name[name.find(tag)? + tag.len()..];
        let digits: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    match hw.vendor {
        Vendor::Nvidia => {
            let ada = name.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "ADA");
            match number_after("RTX") {
                _ if ada => Family::Rtx40,
                Some(n) if (5000..6000).contains(&n) && !name.contains("QUADRO") => Family::Rtx50,
                Some(n) if (4000..5000).contains(&n) && !name.contains("QUADRO") => Family::Rtx40,
                Some(n) if (3000..4000).contains(&n) => Family::Rtx30,
                Some(n) if (2000..3000).contains(&n) => Family::Rtx20,
                // RTX A2000 and the like, Quadro RTX, Titan RTX: as the layer's
                // own frame generation takes them (`larp_gpu::mfg`).
                _ if name.contains("RTX") => Family::Rtx30,
                _ => Family::NvidiaOld,
            }
        }
        Vendor::Amd => match number_after("RX") {
            Some(n) if n >= 9000 => Family::Rdna4,
            Some(n) if n >= 7000 => Family::Rdna3,
            Some(n) if n >= 6000 => Family::Rdna2,
            _ => Family::AmdOther,
        },
        Vendor::Intel => match name.find("ARC").map(|i| &name[i..]) {
            Some(arc) if arc.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.len() >= 4 && w.starts_with('B') && w[1..].chars().all(|c| c.is_ascii_digit())) => Family::ArcB,
            Some(arc) if arc.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.len() >= 4 && w.starts_with('A') && w[1..4].chars().all(|c| c.is_ascii_digit())) => Family::ArcA,
            _ => Family::IntelOther,
        },
        Vendor::Other => Family::Unknown,
    }
}

/// The tier of a card's memory in MiB. Drivers report a little under the
/// nominal size (an 8 GB card as 8031), so each bound is well under it.
pub const fn tier(vram_mb: u64) -> Tier {
    match vram_mb {
        0..5500 => Tier::Small,
        5500..7000 => Tier::Gb6,
        7000..9000 => Tier::Gb8,
        9000..13500 => Tier::Gb12,
        _ => Tier::Gb16,
    }
}

/// The stream budget the layer takes when none is set: a third of the card's
/// memory (`larp_gpu::pager`), in MiB.
pub const fn auto_stream_mb(vram_mb: u64) -> u64 {
    vram_mb / 3
}

/// The least stream budget in MiB that a card with more than 8 GB keeps when
/// the player set it. The title's own pool is 3977 MiB on Series S and 6236
/// on Series X. Far below that the pool stays full: the title is refused
/// millions of loads a minute and asks for each again. On 10 to 12 GB the
/// setup guide allows 2500 for a card that fills up; with 16 GB nothing calls
/// for that little.
const fn least_stream_mb(tier: Tier) -> u64 {
    match tier {
        Tier::Gb16 => 3000,
        _ => 2500,
    }
}

/// Where a line's key is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// `settings.ini`, an option of `larp_game::settings::SETTINGS`.
    Settings,
    /// The menu's own file (`menu_style.ini`): the console and the budgets.
    Menu,
}

/// When a line applies, by what is set now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    /// Whenever the value differs.
    Always,
    /// Only while a number of MiB above this is set.
    AboveMb(u64),
    /// Only while a number of MiB below the first or above the second is set.
    OutsideMb(u64, u64),
    /// Only while this value is set.
    Is(&'static str),
    /// Only while this value is not set.
    Not(&'static str),
}

/// One recommended `key = value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub place: Place,
    pub key: &'static str,
    pub value: &'static str,
    pub guard: Guard,
    /// The message key of its reason.
    pub why: &'static str,
    /// Where it comes from and how many independent reports carry it.
    pub evidence: &'static str,
}

/// The minimum setting in MiB at which the shader heap is no longer treated
/// as a likely suspect in the advisory checks.
pub const SHADER_HEAP_ENOUGH_MB: u32 = 1024;

/// Converts NVIDIA's DRS shader heap setting in bytes to the nearest MiB,
/// matching the startup advice even for a fractional MiB reported by the
/// driver. This is the configured size, not actual GPU memory residency.
pub const fn shader_heap_mib(bytes: u32) -> u32 {
    (((bytes as u64) + (1 << 19)) >> 20) as u32
}

/// The shader heap in MiB for an NVIDIA card with `card_mb` of memory (0:
/// not known), as `docs/recommended-settings.md` has it. Everything that
/// names a size to the player asks here: the F10 menu's advice, the start's
/// advisor, the device-removal report and the launcher.
pub const fn shader_heap_mb(card_mb: u64) -> u32 {
    // The nominal 11 GB class can report below 11264 MiB. Keep the existing
    // cutover at 11000 MiB of reported dedicated memory.
    if card_mb < 11000 { 1024 } else { 2048 }
}

/// What the layer does not set itself: said, never done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advice {
    /// NVIDIA's shader heap is at the driver's default: `larp nv-profile --mb`.
    Heap(u32),
    /// Multi frame generation tools are the player's to install.
    ThirdPartyFrameGeneration,
    /// OptiScaler on Radeon: known crashes.
    OptiScalerOnAmd,
    /// Radeon: menus that close by themselves.
    AmdMenus,
    ArcA,
    ArcB,
    /// No ray tracing: release builds do not start.
    NoRayTracing,
    /// A processor's own graphics picked instead of the card.
    Integrated,
    /// 16 GB of memory or less.
    LowMemory,
    /// Eight logical processors or fewer.
    FewThreads,
    /// No reports from a Steam Deck.
    SteamDeck,
    /// 6 GB of card memory or less: one switch sets all of it ([`small_card`]).
    SmallCard,
    /// The launcher fixes the console: start the other launcher.
    Launcher(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub family: Family,
    pub tier: Tier,
    pub lines: Vec<Line>,
    pub advice: Vec<Advice>,
}

const fn line(place: Place, key: &'static str, value: &'static str, guard: Guard, why: &'static str, evidence: &'static str) -> Line {
    Line { place, key, value, guard, why, evidence }
}

/// The table: this PC to its recommended settings. `heap` is NVIDIA's shader
/// heap as read (`None`: not read; `Some(None)`: the driver's default).
///
/// Pure: the same PC gives the same lines, and nothing is read or changed.
pub fn propose(hw: &Hardware, heap: Option<Option<u32>>) -> Proposal {
    use Guard::{AboveMb, Always, Is, Not, OutsideMb};
    use Place::{Menu, Settings};
    let (family, tier) = (family(hw), tier(hw.vram_mb));
    let mut lines = Vec::new();
    let mut advice = Vec::new();
    // Cards the release builds do not run on get advice, and no settings.
    let unsupported = match family {
        Family::NvidiaOld | Family::AmdOther if hw.os != Os::SteamDeck => {
            advice.push(if hw.vram_mb < 3000 { Advice::Integrated } else { Advice::NoRayTracing });
            true
        }
        Family::ArcA => {
            advice.push(Advice::ArcA);
            true
        }
        Family::IntelOther | Family::Unknown => {
            advice.push(Advice::Integrated);
            true
        }
        _ => false,
    };
    if hw.os == Os::SteamDeck {
        advice.push(Advice::SteamDeck);
    }
    if !unsupported && hw.os != Os::SteamDeck {
        if family == Family::ArcB {
            advice.push(Advice::ArcB);
        }
        // The console: Series S renders to 1080p with smaller pools.
        if tier <= Tier::Gb12 {
            lines.push(line(
                Menu,
                "console",
                "series-s",
                Always,
                "recommend.why.console_s",
                match tier {
                    Tier::Gb12 => "settings-by-spec: 5 reports on 10-12 GB cards (RTX 3080, 3080 Ti, 3060, RX 6700/6700 XT); 2 run Series X at 1440p on an RTX 4070",
                    Tier::Gb8 => "settings-by-spec: 10+ reports on 8 GB cards (Series X: 2 to 12 fps); docs/setup-and-quickstart.md",
                    _ => "docs/setup-and-quickstart.md; settings-by-spec: 3 reports on 6 GB cards",
                },
            ));
        }
        // The output size: 4K down on small cards, 1440p where the card and the display carry it.
        let wide = hw.display.is_some_and(|d| d.height >= 1440 && d.width * 9 == d.height * 16);
        if tier <= Tier::Gb8 {
            lines.push(line(Settings, "resolution", "1920x1080", Is("3840x2160"), "recommend.why.resolution_1080", "settings-by-spec: Series X at 4K on 8-12 GB cards gives 2 to 12 fps (4 reports)"));
        } else if wide {
            let guard = if tier >= Tier::Gb16 && hw.display.is_some_and(|d| d.height >= 2160) {
                Not("3840x2160")
            } else {
                Always
            };
            lines.push(line(Settings, "resolution", "2560x1440", guard, "recommend.why.resolution_1440", "settings-by-spec: 7 reports (RTX 3080, 4070, 4070 Super, 4070 Ti, 4070 Ti Super, RX 6700, RX 9060 XT 16 GB)"));
        }
        // The upscaler's mode: it barely moves the frame rate (the processor
        // is the limit), so it follows the card's memory.
        match tier {
            Tier::Gb8 => lines.push(line(Settings, "upscaler_mode", "balanced", Always, "recommend.why.mode_balanced", "settings-by-spec: pinned RTX 4060 preset with 6 confirmations, 4 more reports on RTX 3060 Ti/3070")),
            Tier::Gb12 | Tier::Gb16 => lines.push(line(Settings, "upscaler_mode", "quality", Always, "recommend.why.mode_quality", "settings-by-spec: 8 reports (RTX 3080, 4070 family, 4090, RX 6700/6700 XT); 4 reports that the mode does not change the frame rate")),
            _ => {}
        }
        // Texture detail: memory on the card.
        match tier {
            Tier::Small | Tier::Gb6 => lines.push(line(Settings, "texture_detail", "2 levels down", Always, "recommend.why.tex_2", "docs/setup-and-quickstart.md; settings-by-spec: 2 reports (low confidence)")),
            Tier::Gb8 => lines.push(line(Settings, "texture_detail", "1 level down", Always, "recommend.why.tex_1", "settings-by-spec: pinned RTX 4060 preset with 6 confirmations, 3 more reports")),
            _ => {}
        }
        // Frame generation, the built-in one, where the base rate carries it.
        if tier >= Tier::Gb12 && matches!(family, Family::Rtx40 | Family::Rtx50 | Family::Rdna2 | Family::Rdna3 | Family::Rdna4) {
            lines.push(line(Settings, "frame_generation", "2x", Is("default"), "recommend.why.fg_2x", "settings-by-spec: 6 reports (RTX 4070, 4070 Super, 4070 Ti Super, 4090, RX 6700, RX 9070 XT); on 8 GB cards 2 reports of a lower base rate, so not there"));
        }
        // The budgets: never above what the card has.
        if tier <= Tier::Gb8 {
            lines.push(line(Menu, "stream_budget", "default", Always, "recommend.why.stream_default", "larp findings (stream budget above the card's share ends in eviction and a frame-rate collapse; one under the title's pool starves streaming, #4320); settings-by-spec values from 2000 to 4500 disagree"));
        } else {
            lines.push(line(
                Menu,
                "stream_budget",
                "default",
                OutsideMb(least_stream_mb(tier), hw.vram_mb / 2),
                "recommend.why.stream_default",
                "larp findings: a stream budget near the card's memory ends in eviction, and one far under the title's pool in millions of refused loads a minute (3 logs, at 2048 and 2500 MB)",
            ));
        }
        if hw.vram_mb > 0 {
            lines.push(line(Menu, "card_budget", "default", AboveMb(hw.vram_mb), "recommend.why.card_default", "a VRAM limit above the card's memory limits nothing; v1.3.0 release notes (AMD)"));
        }
        if family == Family::Rdna4 {
            lines.push(line(Settings, "global_illumination_quality", "high", Is("ultra"), "recommend.why.gi_high", "v1.3.0 release notes: triangle artifacts on cars at ultra on the RX 9070 XT"));
        }
        if hw.vram_mb > 0 && tier <= Tier::Gb6 {
            advice.push(Advice::SmallCard);
        }
        // Advice: what the layer does not set.
        if hw.vendor == Vendor::Nvidia && heap.is_some_and(|h| h.is_none_or(|mb| mb < SHADER_HEAP_ENOUGH_MB)) {
            advice.push(Advice::Heap(shader_heap_mb(hw.vram_mb)));
        }
        if matches!(family, Family::Rtx20 | Family::Rtx30) {
            advice.push(Advice::ThirdPartyFrameGeneration);
        }
        if hw.vendor == Vendor::Amd {
            advice.push(Advice::OptiScalerOnAmd);
            if tier >= Tier::Gb12 {
                advice.push(Advice::AmdMenus);
            }
        }
    }
    if (1..=16).contains(&hw.ram_gb) {
        advice.push(Advice::LowMemory);
    }
    if (1..=8).contains(&hw.threads) {
        advice.push(Advice::FewThreads);
    }
    Proposal { family, tier, lines, advice }
}

/// The options of `settings.ini` the profile for cards with 6 GB or less holds
/// while it is on (`larp_hle::settings::small_card`), as the file has them.
pub const SMALL_CARD: &[(&str, &str)] = &[
    ("resolution", "1280x720"),
    ("upscaler_mode", "performance"),
    ("texture_detail", "2 levels down"),
    ("draw_scale", "80%"),
    ("frame_generation", "off"),
    ("ray_reconstruction", "off"),
];

/// What that profile has for a line's key: the console, the budgets the layer
/// sizes, or one of [`SMALL_CARD`]. Such a line needs no change while it is on.
pub fn small_card(key: &str) -> Option<&'static str> {
    match key {
        "console" => Some("series-s"),
        "stream_budget" | "card_budget" => Some("default"),
        _ => SMALL_CARD.iter().find(|(held, _)| *held == key).map(|(_, value)| *value),
    }
}

/// A line that differs from what is set now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub line: Line,
    /// What is set now, as the file has it (`default` when it has nothing).
    pub from: String,
    /// What fixes the option elsewhere (a variable, the command line), if
    /// anything: shown, not changed.
    pub fixed: Option<String>,
}

/// The lines of `p` that would change something, given each key's value now
/// (`default` when none is set).
pub fn changes(p: &Proposal, current: &dyn Fn(Place, &str) -> String) -> Vec<Change> {
    p.lines
        .iter()
        .filter_map(|&line| {
            let from = current(line.place, line.key);
            let from = if from.trim().is_empty() { "default".to_owned() } else { from.trim().to_owned() };
            let applies = match line.guard {
                Guard::Always => true,
                Guard::AboveMb(mb) => from.parse::<u64>().is_ok_and(|now| now > mb),
                Guard::OutsideMb(least, most) => from.parse::<u64>().is_ok_and(|now| now < least || now > most),
                Guard::Is(v) => from.eq_ignore_ascii_case(v),
                Guard::Not(v) => !from.eq_ignore_ascii_case(v),
            };
            (applies && !from.eq_ignore_ascii_case(line.value)).then_some(Change { line, from, fixed: None })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendors_are_told_by_their_pci_id() {
        assert_eq!(Vendor::of(0x10DE), Vendor::Nvidia);
        assert_eq!(Vendor::of(0x1002), Vendor::Amd);
        assert_eq!(Vendor::of(0x8086), Vendor::Intel);
        assert_eq!(Vendor::of(0x1414), Vendor::Other);
    }

    fn pc(gpu: &str, vendor: Vendor, vram_mb: u64) -> Hardware {
        Hardware {
            gpu: gpu.to_owned(),
            vendor,
            vram_mb,
            ram_gb: 32,
            threads: 16,
            os: Os::Windows11,
            display: Some(Display { width: 2560, height: 1440, refresh_hz: 144, hdr: false }),
        }
    }

    fn value<'a>(p: &'a Proposal, key: &str) -> Option<&'a str> {
        p.lines.iter().find(|l| l.key == key).map(|l| l.value)
    }

    fn nothing_set(_: Place, key: &str) -> String {
        if key == "console" { "series-x".to_owned() } else { String::new() }
    }

    #[test]
    fn cards_are_told_by_their_names() {
        let f = |name: &str, v| family(&pc(name, v, 8192));
        assert_eq!(f("NVIDIA GeForce RTX 2070 SUPER", Vendor::Nvidia), Family::Rtx20);
        assert_eq!(f("NVIDIA GeForce RTX 3060 Ti", Vendor::Nvidia), Family::Rtx30);
        assert_eq!(f("NVIDIA GeForce RTX 4060 Laptop GPU", Vendor::Nvidia), Family::Rtx40);
        assert_eq!(f("NVIDIA GeForce RTX 5070 Ti", Vendor::Nvidia), Family::Rtx50);
        assert_eq!(f("NVIDIA RTX 2000 Ada Generation", Vendor::Nvidia), Family::Rtx40);
        assert_eq!(f("NVIDIA RTX A2000", Vendor::Nvidia), Family::Rtx30);
        assert_eq!(f("NVIDIA GeForce GTX 1660 SUPER", Vendor::Nvidia), Family::NvidiaOld);
        assert_eq!(f("AMD Radeon RX 6700 XT", Vendor::Amd), Family::Rdna2);
        assert_eq!(f("AMD Radeon RX 7800 XT", Vendor::Amd), Family::Rdna3);
        assert_eq!(f("AMD Radeon RX 9070 XT", Vendor::Amd), Family::Rdna4);
        assert_eq!(f("AMD Radeon RX 5700 XT", Vendor::Amd), Family::AmdOther);
        assert_eq!(f("AMD Radeon RX 580 Series", Vendor::Amd), Family::AmdOther);
        assert_eq!(f("AMD Radeon(TM) Graphics", Vendor::Amd), Family::AmdOther);
        assert_eq!(f("Intel(R) Arc(TM) B580 Graphics", Vendor::Intel), Family::ArcB);
        assert_eq!(f("Intel(R) Arc(TM) A770 Graphics", Vendor::Intel), Family::ArcA);
        assert_eq!(f("Intel(R) UHD Graphics 770", Vendor::Intel), Family::IntelOther);
    }

    /// The memory a driver reports for a card of each nominal size.
    #[test]
    fn memory_tiers_take_what_drivers_report() {
        assert_eq!(tier(4096), Tier::Small);
        assert_eq!(tier(5980), Tier::Gb6);
        assert_eq!(tier(8031), Tier::Gb8);
        assert_eq!(tier(8192), Tier::Gb8);
        assert_eq!(tier(10053), Tier::Gb12);
        assert_eq!(tier(11264), Tier::Gb12);
        assert_eq!(tier(12282), Tier::Gb12);
        assert_eq!(tier(16200), Tier::Gb16);
        assert_eq!(tier(24576), Tier::Gb16);
    }

    /// The table's 8 GB row (docs/recommended-settings.md): Series S, DLSS or
    /// FSR balanced, textures one level down, the stream budget the layer's
    /// own, and frame generation left alone.
    #[test]
    fn an_8_gb_card_gets_the_tables_row() {
        for (name, vendor) in [("NVIDIA GeForce RTX 3070", Vendor::Nvidia), ("NVIDIA GeForce RTX 4060", Vendor::Nvidia), ("NVIDIA GeForce RTX 5060 Ti", Vendor::Nvidia), ("AMD Radeon RX 9060 XT", Vendor::Amd)] {
            let p = propose(&pc(name, vendor, 8192), None);
            assert_eq!(p.tier, Tier::Gb8, "{name}");
            assert_eq!(value(&p, "console"), Some("series-s"), "{name}");
            assert_eq!(value(&p, "upscaler_mode"), Some("balanced"), "{name}");
            assert_eq!(value(&p, "texture_detail"), Some("1 level down"), "{name}");
            assert_eq!(value(&p, "stream_budget"), Some("default"), "{name}");
            assert_eq!(value(&p, "frame_generation"), None, "{name}");
        }
    }

    #[test]
    fn a_6_gb_card_gets_series_s_and_the_coarsest_textures() {
        let p = propose(&pc("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 6144), None);
        assert_eq!(value(&p, "console"), Some("series-s"));
        assert_eq!(value(&p, "texture_detail"), Some("2 levels down"));
        // The layer's default mode is performance already.
        assert_eq!(value(&p, "upscaler_mode"), None);
        assert_eq!(value(&p, "frame_generation"), None);
    }

    /// One switch does it all for such a card: it is named there and for no
    /// other, and with it on nothing is left to recommend.
    #[test]
    fn a_card_with_6_gb_or_less_is_told_of_the_profile() {
        for (name, vendor, mb, told) in [
            ("NVIDIA GeForce RTX 3050 Laptop GPU", Vendor::Nvidia, 3962, true),
            ("NVIDIA GeForce RTX 4050 Laptop GPU", Vendor::Nvidia, 5994, true),
            ("AMD Radeon RX 6500 XT", Vendor::Amd, 4080, true),
            ("NVIDIA GeForce RTX 4060", Vendor::Nvidia, 8188, false),
            ("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 0, false),
        ] {
            let p = propose(&pc(name, vendor, mb), None);
            assert_eq!(p.advice.contains(&Advice::SmallCard), told, "{name} {mb}");
            if told {
                let on = |_: Place, key: &str| small_card(key).unwrap_or_default().to_owned();
                assert_eq!(changes(&p, &on), [], "{name} {mb}");
            }
        }
    }

    #[test]
    fn a_12_gb_card_gets_series_s_quality_and_1440p_on_a_1440p_display() {
        let p = propose(&pc("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282), None);
        assert_eq!(value(&p, "console"), Some("series-s"));
        assert_eq!(value(&p, "upscaler_mode"), Some("quality"));
        assert_eq!(value(&p, "resolution"), Some("2560x1440"));
        assert_eq!(value(&p, "frame_generation"), Some("2x"));
        assert_eq!(value(&p, "texture_detail"), None);
        // A 1080p display, an ultrawide one and one not known: the size is left alone.
        for display in [Some(Display { width: 1920, height: 1080, refresh_hz: 60, hdr: false }), Some(Display { width: 3440, height: 1440, refresh_hz: 165, hdr: false }), None] {
            let mut hw = pc("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282);
            hw.display = display;
            assert_eq!(value(&propose(&hw, None), "resolution"), None, "{display:?}");
        }
    }

    /// RTX 20 and 30 have no DLSS frame generation of their own: none is
    /// turned on, and the tools that add it are advice, never an action.
    #[test]
    fn rtx_30_gets_no_frame_generation_but_the_advice() {
        let p = propose(&pc("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053), None);
        assert_eq!(value(&p, "frame_generation"), None);
        assert!(p.advice.contains(&Advice::ThirdPartyFrameGeneration));
        assert_eq!(value(&p, "console"), Some("series-s"));
        assert_eq!(value(&p, "upscaler_mode"), Some("quality"));
    }

    #[test]
    fn a_16_gb_card_keeps_its_console_and_gets_quality_with_frame_generation() {
        for (name, vendor) in [("NVIDIA GeForce RTX 4070 Ti SUPER", Vendor::Nvidia), ("AMD Radeon RX 7800 XT", Vendor::Amd), ("AMD Radeon RX 9070 XT", Vendor::Amd)] {
            let p = propose(&pc(name, vendor, 16200), None);
            assert_eq!(value(&p, "console"), None, "{name}");
            assert_eq!(value(&p, "upscaler_mode"), Some("quality"), "{name}");
            assert_eq!(value(&p, "frame_generation"), Some("2x"), "{name}");
            assert_eq!(value(&p, "resolution"), Some("2560x1440"), "{name}");
        }
    }

    /// Nothing known to harm is ever proposed: no stream budget or VRAM limit
    /// but the layer's own, and OptiScaler on Radeon only as a warning.
    #[test]
    fn nothing_harmful_is_proposed_for_any_card() {
        let cards = [
            ("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 6144),
            ("NVIDIA GeForce RTX 3070", Vendor::Nvidia, 8192),
            ("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053),
            ("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282),
            ("NVIDIA GeForce RTX 5080", Vendor::Nvidia, 16200),
            ("AMD Radeon RX 6600", Vendor::Amd, 8176),
            ("AMD Radeon RX 6700 XT", Vendor::Amd, 12272),
            ("AMD Radeon RX 9070 XT", Vendor::Amd, 16300),
            ("Intel(R) Arc(TM) B580 Graphics", Vendor::Intel, 12216),
        ];
        for (name, vendor, vram) in cards {
            let p = propose(&pc(name, vendor, vram), Some(None));
            for l in &p.lines {
                if matches!(l.key, "stream_budget" | "card_budget") {
                    assert_eq!(l.value, "default", "{name}: {}", l.key);
                }
                assert_ne!((l.key, l.value), ("global_illumination_quality", "ultra"), "{name}");
            }
            assert_eq!(p.advice.contains(&Advice::OptiScalerOnAmd), vendor == Vendor::Amd, "{name}");
        }
    }

    /// Cards the release builds do not run on get advice and no settings.
    #[test]
    fn unsupported_cards_get_advice_and_no_settings() {
        for (name, vendor, vram, advice) in [
            ("NVIDIA GeForce GTX 1660 SUPER", Vendor::Nvidia, 6144, Advice::NoRayTracing),
            ("AMD Radeon RX 5700 XT", Vendor::Amd, 8176, Advice::NoRayTracing),
            ("Intel(R) Arc(TM) A770 Graphics", Vendor::Intel, 16256, Advice::ArcA),
            ("Intel(R) UHD Graphics 770", Vendor::Intel, 128, Advice::Integrated),
            ("AMD Radeon(TM) Graphics", Vendor::Amd, 512, Advice::Integrated),
            ("", Vendor::Other, 0, Advice::Integrated),
        ] {
            let p = propose(&pc(name, vendor, vram), None);
            assert!(p.lines.is_empty(), "{name}: {:?}", p.lines);
            assert!(p.advice.contains(&advice), "{name}: {:?}", p.advice);
        }
        let mut deck = pc("AMD Custom GPU 0405", Vendor::Amd, 1024);
        deck.os = Os::SteamDeck;
        let p = propose(&deck, None);
        assert!(p.lines.is_empty());
        assert_eq!(p.advice.first(), Some(&Advice::SteamDeck));
    }

    #[test]
    fn the_shader_heaps_size_changes_at_11_gb() {
        for (card_mb, heap) in [(0, 1024), (6144, 1024), (8188, 1024), (10240, 1024), (10999, 1024), (11000, 2048), (11127, 2048), (12282, 2048), (24564, 2048)] {
            assert_eq!(shader_heap_mb(card_mb), heap, "{card_mb}");
        }
    }

    #[test]
    fn fractional_shader_heap_bytes_round_the_same_in_each_reader() {
        for (bytes, mib) in [
            (0, 0), (1_835_008, 2), ((1024 << 20) - (1 << 19) - 1, 1023),
            ((1024 << 20) - (1 << 19), 1024), (1024 << 20, 1024),
            (2048 << 20, 2048), (u32::MAX, 4096),
        ] {
            assert_eq!(shader_heap_mib(bytes), mib, "{bytes}");
        }
    }

    /// The shader heap is advice (it needs Administrator), by the card's
    /// memory, and only while the driver's default or less is set.
    #[test]
    fn the_shader_heap_is_advice_by_the_cards_memory() {
        let eight = pc("NVIDIA GeForce RTX 3070", Vendor::Nvidia, 8192);
        let twelve = pc("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282);
        assert!(propose(&eight, Some(None)).advice.contains(&Advice::Heap(1024)));
        assert!(propose(&eight, Some(Some(512))).advice.contains(&Advice::Heap(1024)));
        assert!(propose(&twelve, Some(None)).advice.contains(&Advice::Heap(2048)));
        for read in [None, Some(Some(1024)), Some(Some(2048))] {
            assert!(!propose(&eight, read).advice.iter().any(|a| matches!(a, Advice::Heap(_))), "{read:?}");
        }
        let amd = pc("AMD Radeon RX 6600", Vendor::Amd, 8176);
        assert!(!propose(&amd, Some(None)).advice.iter().any(|a| matches!(a, Advice::Heap(_))));
    }

    #[test]
    fn little_memory_and_few_threads_are_advice() {
        let mut hw = pc("NVIDIA GeForce RTX 4060", Vendor::Nvidia, 8192);
        hw.ram_gb = 16;
        hw.threads = 8;
        let p = propose(&hw, None);
        assert!(p.advice.contains(&Advice::LowMemory) && p.advice.contains(&Advice::FewThreads));
        let p = propose(&pc("NVIDIA GeForce RTX 4060", Vendor::Nvidia, 8192), None);
        assert!(!p.advice.contains(&Advice::LowMemory) && !p.advice.contains(&Advice::FewThreads));
    }

    /// Only what differs is a change, and a guarded line only where its
    /// guard holds: a stream budget above the card's share, 4K on a small
    /// card, ultra global illumination on an RX 9000.
    #[test]
    fn changes_are_what_differs_and_guards_hold() {
        let p = propose(&pc("NVIDIA GeForce RTX 3070", Vendor::Nvidia, 8192), None);
        let keys = |list: &[Change]| list.iter().map(|c| c.line.key).collect::<Vec<_>>();
        assert_eq!(keys(&changes(&p, &nothing_set)), ["console", "upscaler_mode", "texture_detail"]);
        let set = |place: Place, key: &str| match (place, key) {
            (Place::Menu, "console") => "series-s".to_owned(),
            (_, "upscaler_mode") => "Balanced".to_owned(),
            (_, "texture_detail") => "1 level down".to_owned(),
            (_, "stream_budget") => "4000".to_owned(),
            (_, "resolution") => "3840x2160".to_owned(),
            _ => String::new(),
        };
        let list = changes(&p, &set);
        assert_eq!(keys(&list), ["resolution", "stream_budget"]);
        assert_eq!(list[1].from, "4000");
        // A 12 GB card keeps a budget under half its memory, loses one above.
        let p = propose(&pc("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282), None);
        let with = |mb: &'static str| move |_: Place, key: &str| if key == "stream_budget" { mb.to_owned() } else { String::new() };
        assert!(!keys(&changes(&p, &with("4000"))).contains(&"stream_budget"));
        assert!(keys(&changes(&p, &with("7000"))).contains(&"stream_budget"));
        // Frame generation the player turned off stays off.
        let off = |_: Place, key: &str| if key == "frame_generation" { "off".to_owned() } else { String::new() };
        assert!(!keys(&changes(&p, &off)).contains(&"frame_generation"));
        assert!(keys(&changes(&p, &nothing_set)).contains(&"frame_generation"));
        let p = propose(&pc("AMD Radeon RX 9070 XT", Vendor::Amd, 16300), None);
        let ultra = |_: Place, key: &str| if key == "global_illumination_quality" { "ultra".to_owned() } else { String::new() };
        assert!(keys(&changes(&p, &ultra)).contains(&"global_illumination_quality"));
        assert!(!keys(&changes(&p, &nothing_set)).contains(&"global_illumination_quality"));
    }

    /// A stream budget of the player's own far too low for a card with more
    /// than 8 GB is offered the layer's own, like one far too high; one in
    /// between stays, and so does no budget at all.
    #[test]
    fn a_stream_budget_far_too_low_for_the_card_is_offered_the_default() {
        for (name, vendor, vram_mb, now, offered) in [
            ("NVIDIA GeForce RTX 3080 Ti Laptop GPU", Vendor::Nvidia, 16384, "2048", true),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "2999", true),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "3000", false),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "8100", false),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "8101", true),
            ("NVIDIA GeForce RTX 4090", Vendor::Nvidia, 24564, "2500", true),
            // What docs/setup-and-quickstart.md allows on 10 and 12 GB stays.
            ("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053, "2048", true),
            ("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053, "2499", true),
            ("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053, "2500", false),
            ("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282, "3000", false),
            ("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282, "6142", true),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "", false),
            ("AMD Radeon RX 7800 XT", Vendor::Amd, 16200, "default", false),
            // Up to 8 GB any budget of the player's own is.
            ("AMD Radeon RX 6600", Vendor::Amd, 8176, "2500", true),
            ("AMD Radeon RX 6600", Vendor::Amd, 8176, "3000", true),
        ] {
            let set = |place: Place, key: &str| if key == "stream_budget" { now.to_owned() } else { nothing_set(place, key) };
            let list = changes(&propose(&pc(name, vendor, vram_mb), None), &set);
            let budget = list.iter().find(|c| c.line.key == "stream_budget");
            let expected = offered.then_some((now, "default"));
            assert_eq!(budget.map(|c| (c.from.as_str(), c.line.value)), expected, "{name}, {vram_mb} MB, set to {now:?}");
        }
    }

    #[test]
    fn a_16_gb_card_on_4k_keeps_explicit_4k_resolution() {
        let mut hw = pc("NVIDIA GeForce RTX 5080", Vendor::Nvidia, 15977);
        hw.display = Some(Display {
            width: 3840,
            height: 2160,
            refresh_hz: 160,
            hdr: false,
        });
        let p = propose(&hw, Some(Some(2048)));
        let fresh = changes(&p, &nothing_set);
        assert!(
            fresh.iter().any(|c| c.line.key == "resolution" && c.line.value == "2560x1440")
        );
        let kept = changes(&p, &|place, key| match (place, key) {
            (Place::Settings, "resolution") => "3840x2160".to_owned(),
            _ => nothing_set(place, key),
        });
        assert!(
            kept.iter().all(|c| c.line.key != "resolution"),
            "{kept:?}"
        );

        let mut hw12 = pc("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282);
        hw12.display = hw.display;
        let p12 = propose(&hw12, Some(Some(2048)));
        let down = changes(&p12, &|place, key| match (place, key) {
            (Place::Settings, "resolution") => "3840x2160".to_owned(),
            _ => nothing_set(place, key),
        });
        assert!(
            down.iter().any(|c| c.line.key == "resolution" && c.line.value == "2560x1440")
        );
    }
}
