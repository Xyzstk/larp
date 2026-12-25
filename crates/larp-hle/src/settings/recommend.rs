//! Recommended settings for this PC: what the players' reports say works
//! best on a card of its kind and memory (`docs/recommended-settings.md` has
//! the table and its sources), offered and never applied unasked.
//!
//! The table itself is `larp_recommend`, which the launcher uses too:
//! [`propose`] takes this PC (`larp_gpu::hwinfo`) to lines of `key = value`,
//! each with its reason, and [`changes`] keeps those that differ from what
//! is set now.
//! The menu shows them (current, proposed, reason) and applies them on the
//! player's yes; `larp recommend` prints them and writes them with
//! `--apply`. A line only ever names an option of the F10 menu.

use std::path::Path;
use std::sync::OnceLock;

use larp_game::settings::SETTINGS;
use larp_gpu::hwinfo::Hardware;
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};
pub use larp_recommend::{
    Advice, Change, Place, Proposal, SHADER_HEAP_ENOUGH_MB, changes, propose, shader_heap_mb, shader_heap_mib,
};

use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, RIGHT, UP};
use super::{State, extra, file};

/// What a piece of advice says, in the player's language.
pub fn advice_text(advice: &Advice) -> String {
    let t = larp_core::i18n::text;
    match advice {
        Advice::Heap(mb) => larp_core::i18n::format("recommend.advice.heap", &[mb]),
        Advice::ThirdPartyFrameGeneration => t("recommend.advice.fg_third_party").to_owned(),
        Advice::OptiScalerOnAmd => t("recommend.advice.optiscaler_amd").to_owned(),
        Advice::AmdMenus => t("recommend.advice.amd_menus").to_owned(),
        Advice::ArcA => t("recommend.advice.arc_a").to_owned(),
        Advice::ArcB => t("recommend.advice.arc_b").to_owned(),
        Advice::NoRayTracing => t("recommend.advice.no_rt").to_owned(),
        Advice::Integrated => t("recommend.advice.igpu").to_owned(),
        Advice::LowMemory => t("recommend.advice.ram16").to_owned(),
        Advice::FewThreads => t("recommend.advice.cpu").to_owned(),
        Advice::SteamDeck => t("recommend.advice.deck").to_owned(),
        Advice::SmallCard => t("recommend.advice.small_card").to_owned(),
        Advice::Launcher(cmd) => larp_core::i18n::format("recommend.advice.launcher", &[cmd]),
    }
}

/// This PC in one line: "GeForce RTX 3070, 8 GB · 32 GB RAM · 16 threads · Windows 11 · 2560x1440 144 Hz".
pub fn hardware_line(hw: &Hardware) -> String {
    let mut parts = Vec::new();
    let gpu = if hw.gpu.is_empty() { "?" } else { hw.gpu.as_str() };
    parts.push(if hw.vram_mb > 0 { format!("{gpu}, {} GB", (hw.vram_mb + 512) >> 10) } else { gpu.to_owned() });
    if hw.ram_gb > 0 {
        parts.push(format!("{} GB RAM", hw.ram_gb));
    }
    if hw.threads > 0 {
        parts.push(format!("{} threads", hw.threads));
    }
    parts.push(hw.os.name().to_owned());
    if let Some(d) = hw.display {
        let mut s = format!("{}x{}", d.width, d.height);
        if d.refresh_hz > 0 {
            s.push_str(&format!(" {} Hz", d.refresh_hz));
        }
        if d.hdr {
            s.push_str(" HDR");
        }
        parts.push(s);
    }
    parts.join(" · ")
}

/// This PC, read once.
pub fn hardware() -> &'static Hardware {
    static HW: OnceLock<Hardware> = OnceLock::new();
    HW.get_or_init(larp_gpu::hwinfo::detect)
}

// ------------------------------------------------------------- the files

/// The menu file's key that remembers the first start's question: `ask`
/// (asked at the start until answered), `done` or `never`.
pub(super) const PROMPT_KEY: &str = "recommend_prompt";

/// What `settings.ini` at `settings` and the menu's file beside it have for
/// a key now (`larp recommend`, no title running).
pub fn current_in_files(settings: &Path) -> impl Fn(Place, &str) -> String {
    let text = super::read_text(settings).unwrap_or_default();
    let file = file::File::parse(&text);
    let kept: std::collections::BTreeMap<String, String> = file.entries().map(|e| (e.key.to_owned(), e.value.to_owned())).collect();
    let menu = super::menu_values(settings);
    let small_card = super::small_card::asked(settings);
    move |place, key| match place {
        _ if small_card && let Some(value) = super::small_card::value(key) => value.to_owned(),
        Place::Settings => kept.get(key).cloned().unwrap_or_default(),
        // Without a choice in the menu the start takes Series X.
        Place::Menu if key == "console" => menu.get(key).cloned().unwrap_or_else(|| "series-x".to_owned()),
        Place::Menu => menu.get(key).cloned().unwrap_or_default(),
    }
}

/// Writes `changes` to `settings.ini` at `settings` and the menu's file
/// beside it (`larp recommend --apply`), the other lines kept, and notes
/// that the first start need not ask. The number written.
pub fn apply_to_files(settings: &Path, changes: &[Change]) -> std::io::Result<usize> {
    let text = match super::read_text(settings) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => file::default_text(),
        Err(e) => return Err(e),
    };
    let mut file = file::File::parse(&text);
    let mut menu = super::menu_values(settings);
    let mut n = 0;
    for c in changes.iter().filter(|c| c.fixed.is_none()) {
        match c.line.place {
            Place::Settings => {
                let Some(def) = SETTINGS.iter().find(|s| s.key == c.line.key) else { continue };
                file.set(def.key, c.line.value, def.page);
            }
            Place::Menu if c.line.value == "default" => {
                menu.remove(c.line.key);
            }
            Place::Menu => {
                menu.insert(c.line.key.to_owned(), c.line.value.to_owned());
            }
        }
        n += 1;
    }
    menu.insert(PROMPT_KEY.to_owned(), "done".to_owned());
    if let Some(dir) = settings.parent() {
        std::fs::create_dir_all(dir)?;
    }
    super::save(settings, &file.text())?;
    let text: String = menu.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
    super::save(&super::menu_path(settings), &text)?;
    Ok(n)
}

// -------------------------------------------------------------- the menu

/// The question on the screen: what would change, and the buttons.
pub(super) struct Review {
    /// The first start's question (it has "Never ask", and closes the menu).
    first: bool,
    changes: Vec<Change>,
    /// The lines between the heading and the buttons.
    body: Vec<(u16, String, Tone)>,
    top: usize,
    button: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Apply,
    NotNow,
    Never,
    Close,
}

impl Review {
    fn buttons(&self) -> &'static [Button] {
        match (self.changes.iter().any(|c| c.fixed.is_none()), self.first) {
            (true, true) => &[Button::Apply, Button::NotNow, Button::Never],
            (true, false) => &[Button::Apply, Button::NotNow],
            (false, _) => &[Button::Close],
        }
    }
}

const COLUMNS: u16 = 76;
/// Lines of the body shown at once.
const BODY: usize = 16;

fn label(c: &Change) -> String {
    let t = larp_core::i18n::text;
    match (c.line.place, c.line.key) {
        (Place::Menu, "console") => t("look.console.label").to_owned(),
        (Place::Menu, key) => t(&format!("look.start.{key}.label")).to_owned(),
        (Place::Settings, key) => SETTINGS.iter().find(|s| s.key == key).map_or(key, menu::setting_label).to_owned(),
    }
}

/// A value as the menu's rows show it.
fn shown(place: Place, key: &str, value: &str) -> String {
    let default = || larp_core::i18n::text("menu.value.default").to_owned();
    match place {
        Place::Menu => match value {
            "series-s" => "Xbox Series S".to_owned(),
            "series-x" => "Xbox Series X".to_owned(),
            "default" => default(),
            mb => format!("{mb} MB"),
        },
        Place::Settings if value == "default" => default(),
        Place::Settings => SETTINGS.iter().find(|s| s.key == key).map_or_else(|| value.to_owned(), |def| super::display_choice(def.target, value)),
    }
}

/// What the running menu has for a key now.
fn current_in(s: &State, place: Place, key: &str) -> String {
    match place {
        _ if super::small_card::on() && let Some(value) = super::small_card::value(key) => value.to_owned(),
        Place::Settings => s
            .opts
            .iter()
            .find(|o| o.def.key == key)
            .and_then(|o| o.wanted.map(|i| o.def.choices[i].text.to_owned()))
            .unwrap_or_default(),
        Place::Menu if key == "console" => if menu::series_s(s) { "series-s" } else { "series-x" }.to_owned(),
        Place::Menu => menu::value(s, key).unwrap_or_default(),
    }
}

/// What fixes a change's option elsewhere, if anything.
fn fixed_by(s: &State, c: &Change) -> Option<String> {
    match (c.line.place, c.line.key) {
        (Place::Settings, key) => {
            let o = s.opts.iter().find(|o| o.def.key == key)?;
            o.fixed().map(|fixed| fixed.by())
        }
        (Place::Menu, "console") => menu::console_fixed().then(|| "--console".to_owned()),
        (Place::Menu, key) => {
            let i = extra::start(key)?;
            extra::fixed(i).then(|| extra::fixed_by(i).to_owned())
        }
    }
}

/// The review of `p` against what the menu has now.
fn review(s: &State, hw: &Hardware, p: &Proposal, first: bool) -> Review {
    let mut list = changes(p, &|place: Place, key: &str| current_in(s, place, key));
    let mut advice = p.advice.clone();
    advice.retain(|a| *a != Advice::SmallCard || !super::small_card::on());
    for c in &mut list {
        c.fixed = fixed_by(s, c);
        // The launchers name the console on the command line: the other launcher is the way.
        if c.fixed.is_some() && c.line.key == "console" {
            advice.push(Advice::Launcher(if c.line.value == "series-s" { "series-s.cmd" } else { "series-x.cmd" }));
        }
    }
    let width = (COLUMNS - 4) as usize;
    let mut body: Vec<(u16, String, Tone)> = Vec::new();
    for line in menu::wrap(&hardware_line(hw), width) {
        body.push((1, line, Tone::Dim));
    }
    body.push((1, String::new(), Tone::Dim));
    if list.is_empty() {
        body.push((1, larp_core::i18n::text("recommend.none").to_owned(), Tone::Text));
    }
    for c in &list {
        let (from, to) = (shown(c.line.place, c.line.key, &c.from), shown(c.line.place, c.line.key, c.line.value));
        body.push((1, format!("{}:  {from}  ->  {to}", label(c)), if c.fixed.is_some() { Tone::Fixed } else { Tone::Value }));
        if let Some(by) = &c.fixed {
            body.push((3, larp_core::i18n::format("recommend.fixed", &[by]), Tone::Fixed));
        }
        for line in menu::wrap(larp_core::i18n::text(c.line.why), width - 2) {
            body.push((3, line, Tone::Text));
        }
    }
    if !advice.is_empty() {
        body.push((1, String::new(), Tone::Dim));
        body.push((1, larp_core::i18n::text("recommend.advice").to_owned(), Tone::Later));
        for a in &advice {
            for (i, line) in menu::wrap(&advice_text(a), width - 2).into_iter().enumerate() {
                body.push((if i == 0 { 1 } else { 3 }, if i == 0 { format!("- {line}") } else { line }, Tone::Text));
            }
        }
    }
    let mut r = Review { first, changes: list, body, top: 0, button: 0 };
    // The cursor starts on the button that changes nothing.
    r.button = r.buttons().iter().position(|&b| b != Button::Apply).unwrap_or(0);
    r
}

/// Opens the review over the menu. For the first start's question (`first`)
/// nothing is opened, and the question is settled, when nothing would change.
pub(super) fn open(s: &mut State, first: bool) -> bool {
    let hw = hardware();
    let p = propose(hw, extra::heap());
    let r = review(s, hw, &p, first);
    println!("settings       recommended for {}:", hardware_line(hw));
    for c in &r.changes {
        println!(
            "settings         {} = {} (now {}){}",
            c.line.key,
            c.line.value,
            c.from,
            c.fixed.as_ref().map_or_else(String::new, |by| format!(", fixed by {by}"))
        );
    }
    if first && !r.changes.iter().any(|c| c.fixed.is_none()) {
        menu::set_value(s, PROMPT_KEY, Some("done"));
        return false;
    }
    s.menu.review = Some(r);
    true
}

/// Applies the review's changes, as the menu's rows would. The number applied.
fn apply(s: &mut State, list: &[Change]) -> usize {
    let mut n = 0;
    for c in list.iter().filter(|c| c.fixed.is_none()) {
        match (c.line.place, c.line.key) {
            (Place::Settings, key) => {
                let Some(o) = s.opts.iter().position(|o| o.def.key == key) else { continue };
                let Some(pick) = super::parse(s.opts[o].def, c.line.value) else { continue };
                menu::change(s, o, pick);
            }
            (Place::Menu, "console") => {
                if menu::series_s(s) != (c.line.value == "series-s") {
                    menu::switch_console(s);
                }
            }
            (Place::Menu, key) => {
                let Some(i) = extra::start(key) else { continue };
                let value = if c.line.value == "default" { "" } else { c.line.value };
                let Some(to) = extra::STARTS[i].values.iter().position(|(v, _)| *v == value) else { continue };
                extra::set(s, i, to);
            }
        }
        n += 1;
    }
    n
}

/// The review's share of a press.
pub(super) fn act_on(s: &mut State, act: u32) {
    let Some(r) = s.menu.review.as_mut() else { return };
    let buttons = r.buttons();
    let n = buttons.len();
    let chosen = if act & LEFT != 0 {
        r.button = (r.button + n - 1) % n;
        None
    } else if act & RIGHT != 0 {
        r.button = (r.button + 1) % n;
        None
    } else if act & UP != 0 {
        r.top = r.top.saturating_sub(1);
        None
    } else if act & DOWN != 0 {
        r.top = (r.top + 1).min(r.body.len().saturating_sub(BODY));
        None
    } else if act & CONFIRM != 0 {
        Some(buttons[r.button.min(n - 1)])
    } else if act & BACK != 0 {
        Some(Button::NotNow)
    } else {
        None
    };
    let Some(chosen) = chosen else { return };
    let Some(r) = s.menu.review.take() else { return };
    match chosen {
        Button::Apply => {
            let n = apply(s, &r.changes);
            menu::set_value(s, PROMPT_KEY, Some("done"));
            println!("settings       recommended settings: {n} applied on the player's yes");
            s.menu.note = Some(larp_core::i18n::format("recommend.applied", &[&n]));
            // The menu stays open on what was changed.
        }
        Button::Never => {
            menu::set_value(s, PROMPT_KEY, Some("never"));
            println!("settings       recommended settings: never ask");
            menu::close(s);
        }
        // Asked again at the next start, while the first start's question stands.
        Button::NotNow | Button::Close => {
            if r.first {
                menu::close(s);
            }
        }
    }
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

/// The review as a panel, in either look of the menu.
pub(super) fn show(s: &State) {
    let Some(r) = s.menu.review.as_ref() else { return };
    let t = larp_core::i18n::text;
    let mut rows = vec![Row { band: Band::Title, spans: vec![span(1, t("recommend.title"), Tone::Heading)] }];
    if r.first {
        rows.push(Row { band: Band::Plain, spans: vec![span(1, t("recommend.ask"), Tone::Text)] });
    }
    rows.push(Row { band: Band::Rule, spans: Vec::new() });
    for i in 0..BODY.min(r.body.len().max(1)) {
        let spans = r.body.get(r.top + i).map_or_else(Vec::new, |(c, text, tone)| vec![span(*c, text.clone(), *tone)]);
        rows.push(Row { band: Band::Plain, spans });
    }
    rows.push(Row { band: Band::Rule, spans: Vec::new() });
    let mut spans = Vec::new();
    let mut column = 2;
    for (i, b) in r.buttons().iter().enumerate() {
        let name = t(match b {
            Button::Apply => "recommend.button.apply",
            Button::NotNow if r.first => "recommend.button.not_now",
            Button::NotNow => "recommend.button.cancel",
            Button::Never => "recommend.button.never",
            Button::Close => "recommend.button.close",
        });
        let text = if i == r.button { format!("[ {name} ]") } else { format!("  {name}  ") };
        let width = larp_core::i18n::display_width(&text) as u16;
        spans.push(span(column, text, if i == r.button { Tone::Heading } else { Tone::Dim }));
        column += width + 2;
    }
    rows.push(Row { band: Band::Selected, spans });
    rows.push(Row { band: Band::Plain, spans: vec![span(1, t("recommend.hints"), Tone::Dim)] });
    overlay::show(Panel { columns: COLUMNS, rows });
}

/// The first start of a new install (no `settings.ini` yet, `super::load`
/// wrote it): the question is asked once the title polls its input, and at
/// each start after until it is answered with Apply or Never ask. Call
/// after [`super::load`].
pub fn offer() {
    let fresh = super::FRESH.swap(false, std::sync::atomic::Ordering::Relaxed);
    let mut guard = super::state();
    let Some(s) = guard.as_mut() else { return };
    match menu::value(s, PROMPT_KEY).as_deref() {
        Some("ask") => {}
        None if fresh => menu::set_value(s, PROMPT_KEY, Some("ask")),
        _ => return,
    }
    s.menu.prompt_due = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::Page;
    use larp_gpu::hwinfo::{Display, Os, Vendor};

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

    /// Every line names an option of the F10 menu and one of its values.
    #[test]
    fn every_line_is_an_option_of_the_menu_with_one_of_its_values() {
        for (name, vendor, vram) in [
            ("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 6144),
            ("NVIDIA GeForce RTX 4060", Vendor::Nvidia, 8192),
            ("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12282),
            ("NVIDIA GeForce RTX 4090", Vendor::Nvidia, 24576),
            ("AMD Radeon RX 9070 XT", Vendor::Amd, 16300),
        ] {
            for l in propose(&pc(name, vendor, vram), None).lines {
                match l.place {
                    Place::Settings => {
                        let def = SETTINGS.iter().find(|s| s.key == l.key).unwrap_or_else(|| panic!("{}: not an option", l.key));
                        assert!(crate::settings::parse(def, l.value).is_some(), "{} = {}: not a value", l.key, l.value);
                        // A line a player cannot see is a line too many.
                        assert!(matches!(def.page, Page::Picture | Page::Untested));
                    }
                    Place::Menu if l.key == "console" => assert!(matches!(l.value, "series-s" | "series-x")),
                    Place::Menu => {
                        let i = extra::start(l.key).unwrap_or_else(|| panic!("{}: not a start option", l.key));
                        let value = if l.value == "default" { "" } else { l.value };
                        assert!(extra::STARTS[i].values.iter().any(|(v, _)| *v == value), "{} = {}", l.key, l.value);
                    }
                }
                assert!(larp_core::i18n::lookup(l.why).is_some(), "{}: no text for {}", l.key, l.why);
                assert!(!l.evidence.is_empty());
            }
        }
    }

    /// With the small graphics card profile on, the files' own values do not
    /// count and nothing is left to recommend.
    #[test]
    fn a_card_with_6_gb_or_less_needs_nothing_with_the_profile_on() {
        let dir = std::env::temp_dir().join(format!("larp-recommend-small-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        let p = propose(&pc("NVIDIA GeForce RTX 4050 Laptop GPU", Vendor::Nvidia, 5994), None);
        let mut left = Vec::new();
        for profile in ["off", "on"] {
            std::fs::write(&settings, format!("resolution = 3840x2160\nsmall_card = {profile}\n")).expect("written");
            std::fs::write(dir.join("menu_style.ini"), "console = series-x\nstream_budget = 3100\n").expect("written");
            left.push(changes(&p, &current_in_files(&settings)).iter().map(|c| c.line.key).collect::<Vec<_>>());
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, [vec!["console", "resolution", "texture_detail", "stream_budget"], vec![]]);
    }

    /// `larp recommend --apply`: the changes reach the two files, the other
    /// lines stay, a second run has nothing left to change, and the first
    /// start does not ask again.
    #[test]
    fn applying_to_the_files_writes_the_changes_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("larp-recommend-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        std::fs::write(&settings, "[picture]\nmotion_blur = off\nupscaler_mode = performance ; mine\n").expect("written");
        std::fs::write(dir.join("menu_style.ini"), "style = new\nstream_budget = 4000\n").expect("written");
        let p = propose(&pc("NVIDIA GeForce RTX 3070", Vendor::Nvidia, 8192), None);
        let list = changes(&p, &current_in_files(&settings));
        let n = apply_to_files(&settings, &list).expect("applied");
        let text = std::fs::read_to_string(&settings).unwrap_or_default();
        let menu = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        let again = changes(&p, &current_in_files(&settings));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(n, 4, "{list:?}");
        assert!(text.contains("motion_blur = off"), "{text}");
        assert!(text.contains("upscaler_mode = balanced ; mine"), "{text}");
        assert!(text.contains("texture_detail = 1 level down"), "{text}");
        assert!(menu.contains("console = series-s") && menu.contains("style = new"), "{menu}");
        assert!(!menu.contains("stream_budget"), "{menu}");
        assert!(menu.contains("recommend_prompt = done"), "{menu}");
        assert!(again.is_empty(), "{again:?}");
    }

    fn state_in(dir: &Path) -> State {
        State {
            path: dir.join("settings.ini"),
            file: file::File::parse(""),
            opts: SETTINGS
                .iter()
                .map(|def| crate::settings::Opt { def, wanted: None, running: None, queued: None, title: None, held: None, env: None })
                .collect(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        }
    }

    /// The question changes nothing by itself: the cursor starts on "Not
    /// now", Enter there and Escape leave every setting as it was, and only
    /// Apply writes. "Never ask" is remembered.
    #[test]
    fn nothing_changes_without_the_players_yes() {
        let dir = std::env::temp_dir().join(format!("larp-recommend-ask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        // (An RTX 30: no line of its reaches the layer's own state at once.)
        let hw = pc("NVIDIA GeForce RTX 3080", Vendor::Nvidia, 10053);
        let p = propose(&hw, None);
        let mode = |s: &State| s.opts.iter().find(|o| o.def.key == "upscaler_mode").and_then(|o| o.wanted);
        let mut s = state_in(&dir);
        let r = review(&s, &hw, &p, true);
        assert_eq!(r.buttons(), [Button::Apply, Button::NotNow, Button::Never]);
        assert_eq!(r.buttons()[r.button], Button::NotNow);
        // Enter on the button the cursor starts on, then Escape: nothing set.
        for press in [CONFIRM, BACK] {
            s.menu.review = Some(review(&s, &hw, &p, true));
            act_on(&mut s, press);
            assert!(s.menu.review.is_none());
            assert_eq!(mode(&s), None);
            assert_eq!(menu::value(&s, PROMPT_KEY), None);
            assert!(!dir.join("settings.ini").exists());
        }
        // Right twice: Never ask.
        s.menu.review = Some(review(&s, &hw, &p, true));
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert_eq!(menu::value(&s, PROMPT_KEY).as_deref(), Some("never"));
        assert_eq!(mode(&s), None);
        // Left to Apply, Enter: applied, and written.
        s.menu.review = Some(review(&s, &hw, &p, false));
        act_on(&mut s, LEFT);
        act_on(&mut s, CONFIRM);
        let quality = SETTINGS.iter().find(|d| d.key == "upscaler_mode").and_then(|d| d.choices.iter().position(|c| c.text == "quality"));
        assert_eq!(mode(&s), quality);
        assert_eq!(menu::value(&s, PROMPT_KEY).as_deref(), Some("done"));
        let text = std::fs::read_to_string(dir.join("settings.ini")).unwrap_or_default();
        // Applied: nothing is left to change, and the review only closes.
        let after = review(&s, &hw, &p, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("upscaler_mode = quality"), "{text}");
        assert!(after.changes.iter().all(|c| c.line.key == "console"), "{:?}", after.changes);
    }
}
