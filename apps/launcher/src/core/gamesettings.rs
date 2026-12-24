// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings the game's own F10 menu has as well. LARP keeps them in two files of
//! the game's profile folder (`data/<title id>`): `settings.ini`, and
//! `menu_style.ini` beside it. A `LARP_*` variable of the same meaning wins over
//! them, and F10 then shows the row as fixed. So the launcher writes these settings
//! into F10's own files: the choice counts at the next start, F10 can still change
//! it, and both show the same value.
//!
//! Lines that are not touched are written back byte for byte, as in `inifile`. That
//! editor is not used here because these files have rules of their own: keys are
//! case-sensitive, and a key left at the game's default says `default`.

use super::Os;
use super::replaced::KeptLine;
use super::settings_schema::{Kind, Setting};
use std::path::{Path, PathBuf};

/// Which of the two files a setting is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    /// `settings.ini`: `key = value` under `[section]` headers, with comments.
    Settings,
    /// `menu_style.ini`: plain `key = value` lines that F10 writes sorted.
    Menu,
}

impl Store {
    pub fn file_name(self) -> &'static str {
        match self {
            Store::Settings => "settings.ini",
            Store::Menu => "menu_style.ini",
        }
    }
}

/// One setting that F10 has too.
#[derive(Clone, Copy, Debug)]
pub struct Shared {
    /// The variable, which is the setting's key in the launcher's table.
    pub var: &'static str,
    pub store: Store,
    pub key: &'static str,
    /// The first LARP version whose F10 file has the key.
    since: Version,
    /// Other spellings LARP takes, with the value they stand for.
    also: &'static [(&'static str, &'static str)],
}

const fn shared(
    var: &'static str,
    store: Store,
    key: &'static str,
    also: &'static [(&'static str, &'static str)],
) -> Shared {
    Shared {
        var,
        store,
        key,
        since: (0, 0, 0, 0),
        also,
    }
}

const SWITCH: &[(&str, &str)] = &[
    ("on", "1"),
    ("true", "1"),
    ("yes", "1"),
    ("off", "0"),
    ("false", "0"),
    ("no", "0"),
];

/// The small graphics card profile, one switch for a card with 6 GB of memory or less.
pub const SMALL_CARD: &str = "LARP_SMALL_CARD";

/// The settings the small graphics card profile holds while it is on. The player's own
/// choice stays in its file.
pub const HELD_BY_SMALL_CARD: &[&str] = &[
    "LARP_RESOLUTION",
    "LARP_UPSCALER_SCALE",
    "LARP_FRAME_GENERATION",
    "stream_budget",
];

/// Not here: the frame rate (LARP's start script always sets `LARP_FRAME_RATE`, from
/// `options.ini`), and the prompts and trigger switches (it sets those as well).
pub const SHARED: &[Shared] = &[
    shared("LARP_RESOLUTION", Store::Settings, "resolution", &[]),
    shared("LARP_DISPLAY_MODE", Store::Menu, "display_mode", &[]),
    shared("LARP_HDR", Store::Settings, "hdr", SWITCH),
    Shared {
        since: (1, 3, 1, 0),
        ..shared("LARP_HDR_MAX_NITS", Store::Settings, "hdr_peak_nits", &[])
    },
    Shared {
        since: (1, 3, 1, 0),
        ..shared(
            "LARP_HDR_PAPER_WHITE",
            Store::Settings,
            "hdr_paper_white",
            &[],
        )
    },
    shared(
        "LARP_UPSCALER",
        Store::Settings,
        "upscaler",
        &[("0", "off"), ("1", "dlss"), ("2", "fsr"), ("3", "dittosr")],
    ),
    shared("LARP_UPSCALER_SCALE", Store::Settings, "upscaler_mode", &[]),
    shared(
        "LARP_FRAME_GENERATION",
        Store::Settings,
        "frame_generation",
        &[
            ("0", "off"),
            ("1", "2x"),
            ("2", "2x"),
            ("3", "3x"),
            ("4", "4x"),
            ("5", "5x"),
            ("6", "6x"),
        ],
    ),
    shared(
        "LARP_FRAME_GENERATOR",
        Store::Settings,
        "frame_generator",
        &[("1", "dlss"), ("2", "fsr"), ("3", "mvfg"), ("4", "ditto")],
    ),
    shared(
        "LARP_FG_BACKEND",
        Store::Menu,
        "fg_backend",
        &[("larp", "ngx"), ("sl", "streamline")],
    ),
    shared("LARP_REFLEX", Store::Settings, "reflex", &[("1", "on")]),
    Shared {
        since: (1, 4, 0, 4),
        ..shared(SMALL_CARD, Store::Settings, "small_card", SWITCH)
    },
    shared("LARP_MFG_UNLOCKER", Store::Menu, "mfg_unlocker", SWITCH),
    shared(
        "LARP_PERF_OVERLAY",
        Store::Menu,
        "perf_overlay",
        &[("small", "mini"), ("medium", "1"), ("off", "0")],
    ),
    shared("LARP_PANEL_OPACITY", Store::Menu, "panel_opacity", &[]),
    shared("LARP_PANEL_COLOR", Store::Menu, "panel_color", &[]),
];

/// What LARP's Linux start script gives a value of its own when nothing else names
/// one. That value is a variable, so a line in F10's file would be passed over.
const SET_BY_RUN_SH: &[&str] = &["LARP_FRAME_GENERATION", "LARP_REFLEX"];

/// Major, minor, patch, and the release candidate: `u32::MAX` for the release itself.
type Version = (u32, u32, u32, u32);

/// `v1.4-rc.3` as (1, 4, 0, 3).
fn version_number(tag: &str) -> Option<Version> {
    let plain = tag.trim().strip_prefix('v')?;
    let (plain, suffix) = plain.split_once('-').unwrap_or((plain, ""));
    let candidate = match suffix.split_once("rc.") {
        Some((_, n)) => {
            let digits = n.split(|c: char| !c.is_ascii_digit()).next()?;
            digits.parse().ok()?
        }
        None => u32::MAX,
    };
    let mut parts = plain.split('.').map(|p| p.parse::<u32>().ok());
    let first = parts.next()??;
    let mut next = || match parts.next() {
        Some(n) => n,
        None => Some(0),
    };
    Some((first, next()?, next()?, candidate))
}

impl Shared {
    /// The entry for `setting`, when F10's file is where the choice belongs on `os`
    /// with the installed LARP `version`. One that is not known is taken to be current.
    pub fn of(setting: &Setting, os: Os, version: Option<&str>) -> Option<&'static Shared> {
        let entry = SHARED.iter().find(|s| s.var == setting.key)?;
        let known = version
            .and_then(version_number)
            .is_none_or(|v| v >= entry.since);
        let passed_over = os == Os::Linux && SET_BY_RUN_SH.contains(&entry.var);
        (known && !passed_over).then_some(entry)
    }

    /// The value the launcher's list has for `raw`, as a variable or a file may spell
    /// it. `None`: LARP may take it, but F10 has no such choice.
    pub fn listed(&self, raw: &str) -> Option<&'static str> {
        let setting = Setting::by_key(self.var)?;
        let raw = setting.full_name(raw.trim());
        let Kind::Choice(options) = setting.kind else {
            return None;
        };
        let find = |v: &str| {
            options
                .iter()
                .map(|(o, _)| *o)
                .find(|o| o.eq_ignore_ascii_case(v))
        };
        find(raw).or_else(|| {
            let (_, value) = self
                .also
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(raw))?;
            find(value)
        })
    }

    /// `value` as F10's file has it, or why it cannot be written.
    pub fn written(&self, value: &str) -> Result<String, String> {
        self.listed(value)
            .map(|v| self.in_file(v))
            .ok_or_else(|| format!("{value:?} is not a value of {}.", self.key))
    }

    /// `value` (one of the list) as F10 writes it into its file.
    fn in_file(&self, value: &str) -> String {
        match (self.key, value) {
            ("hdr" | "small_card", "1") => "on".to_owned(),
            ("hdr" | "small_card", "0") => "off".to_owned(),
            _ => value.to_owned(),
        }
    }
}

/// The first line of a `settings.ini` the launcher had to make because the game has
/// not run yet. The game knows it (`LAUNCHER_FILE` in `larp-hle`'s `settings.rs`),
/// writes its full commented file with these choices in it, and still treats the
/// start as the first one. An older build reads the short file as it is.
pub const NEW_FILE: &str = "; Written by the LarpCity Launcher before the first start.";

/// One of the two files, kept as its lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameFile {
    store: Store,
    bom: bool,
    /// Each line with its own ending.
    lines: Vec<String>,
}

fn body(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Where the value is in the text after `=`. In `settings.ini` a `;` or `#` starts a
/// comment, except inside double quotes.
fn value_range(raw: &str, store: Store) -> std::ops::Range<usize> {
    let start = raw.len() - raw.trim_start().len();
    let end = match store {
        Store::Menu => raw.len(),
        Store::Settings => {
            let quoted = raw[start..]
                .strip_prefix('"')
                .and_then(|rest| rest.find('"'))
                .map_or(start, |at| start + at + 2);
            raw[quoted..]
                .find([';', '#'])
                .map_or(raw.len(), |at| quoted + at)
        }
    };
    if end <= start {
        return start..start;
    }
    start..start + raw[start..end].trim_end().len()
}

impl GameFile {
    pub fn parse(text: &str, store: Store) -> Self {
        let (bom, text) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        Self {
            store,
            bom,
            lines: text.split_inclusive('\n').map(str::to_owned).collect(),
        }
    }

    pub fn store(&self) -> Store {
        self.store
    }

    /// A file that is not there is an empty one. One in another encoding is not
    /// guessed at: the game reads it, and the launcher leaves it alone.
    pub fn load(path: &Path, store: Store) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(|text| Self::parse(&text, store))
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the file is not UTF-8 text",
                    )
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::parse("", store)),
            Err(e) => Err(e),
        }
    }

    /// Writes through a temporary file beside the target, then renames it into place.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("launcher-tmp");
        std::fs::write(&tmp, self.to_string())
            .and_then(|_| std::fs::rename(&tmp, path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
    }

    /// A `key = value` line: the key, and where the value is in the line.
    fn entry<'a>(&self, line: &'a str) -> Option<(&'a str, std::ops::Range<usize>)> {
        let text = body(line);
        let trimmed = text.trim_start();
        if self.store == Store::Settings && trimmed.starts_with([';', '#', '[']) {
            return None;
        }
        let eq = text.find('=')?;
        let at = value_range(&text[eq + 1..], self.store);
        Some((text[..eq].trim(), eq + 1 + at.start..eq + 1 + at.end))
    }

    fn last_line(&self, key: &str) -> Option<(usize, std::ops::Range<usize>)> {
        self.lines.iter().enumerate().rev().find_map(|(i, line)| {
            let (k, at) = self.entry(line)?;
            (k == key).then_some((i, at))
        })
    }

    /// The value of `key` as written: the last line for it, whatever its section.
    /// `default` and an empty value choose nothing.
    pub fn get(&self, key: &str) -> Option<&str> {
        let (i, at) = self.last_line(key)?;
        let raw = &self.lines[i][at];
        let value = raw
            .strip_prefix('"')
            .and_then(|r| r.strip_suffix('"'))
            .unwrap_or(raw);
        (!value.is_empty() && !value.eq_ignore_ascii_case("default")).then_some(value)
    }

    /// Every line for `key` as it is, with its place.
    pub(crate) fn lines_of(&self, key: &str) -> Vec<KeptLine> {
        KeptLine::find(&self.lines, |l| self.entry(l).is_some_and(|(k, _)| k == key))
    }

    /// Makes `kept` the lines for `key`.
    pub(crate) fn put_lines(&mut self, key: &str, kept: &[KeptLine]) {
        let now = self.lines_of(key);
        let nl = self.newline();
        KeptLine::put(&mut self.lines, &now, kept, nl);
    }

    fn newline(&self) -> &'static str {
        let crlf = self.lines.iter().filter(|l| l.ends_with("\r\n")).count();
        let all = self.lines.iter().filter(|l| l.ends_with('\n')).count();
        // The game writes its files with LF on every system.
        if crlf * 2 > all { "\r\n" } else { "\n" }
    }

    /// Puts a line in at `at`, after an ending for the line before when it has none.
    fn insert(&mut self, at: usize, text: &str) {
        let nl = self.newline();
        if let Some(before) = at.checked_sub(1).and_then(|i| self.lines.get_mut(i)) {
            if !before.ends_with('\n') {
                before.push_str(nl);
            }
        }
        self.lines.insert(at, format!("{text}{nl}"));
    }

    /// Sets `key`, or puts it back to the game's default for `None`.
    pub(crate) fn set(&mut self, key: &str, value: Option<&str>) {
        let text = match (value, self.store) {
            (Some(v), _) => v,
            (None, Store::Settings) => "default",
            // F10 leaves a key at its default out of this file.
            (None, Store::Menu) => {
                let own = self.clone();
                self.lines
                    .retain(|l| own.entry(l).is_none_or(|(k, _)| k != key));
                return;
            }
        };
        if let Some((i, at)) = self.last_line(key) {
            self.lines[i].replace_range(at, text);
            return;
        }
        if value.is_none() {
            return;
        }
        let line = format!("{key} = {text}");
        if self.store == Store::Menu {
            self.insert(self.lines.len(), &line);
            return;
        }
        if self.lines.is_empty() {
            self.insert(0, NEW_FILE);
        }
        let Some(header) = self.lines.iter().position(|l| body(l).trim() == "[picture]") else {
            self.insert(self.lines.len(), "");
            self.insert(self.lines.len(), "[picture]");
            self.insert(self.lines.len(), &line);
            return;
        };
        // After the section's last entry, as the game does it.
        let end = self.lines[header + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map_or(self.lines.len(), |n| header + 1 + n);
        let after = (header + 1..end)
            .rev()
            .find(|&i| self.entry(&self.lines[i]).is_some())
            .unwrap_or(header);
        self.insert(after + 1, &line);
    }
}

impl std::fmt::Display for GameFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.bom {
            f.write_str("\u{feff}")?;
        }
        self.lines.iter().try_for_each(|l| f.write_str(l))
    }
}

/// The folder LARP keeps this game's files in under `data`: the title id from the
/// `MicrosoftGame.config` beside the game's executable, as eight hex digits. Without
/// that file, or without an id in it, LARP uses zero. `None`: the file is there and
/// cannot be read, so the folder is not guessed at.
pub fn profile(game_exe: &Path) -> Option<String> {
    let dir = game_exe.parent()?;
    let config = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("MicrosoftGame.config")
        })
        .map(|e| e.path());
    let id = match config {
        None => 0,
        Some(path) => {
            let bytes = std::fs::read(path).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).ok()?;
            let id = doc
                .root_element()
                .children()
                .find(|n| n.is_element() && n.tag_name().name() == "TitleId")
                .and_then(|n| n.text())
                .unwrap_or_default();
            let digits: String = id.chars().filter(|c| !c.is_whitespace()).collect();
            let digits = digits
                .strip_prefix("0x")
                .or_else(|| digits.strip_prefix("0X"))
                .unwrap_or(&digits);
            u32::from_str_radix(digits, 16).unwrap_or(0)
        }
    };
    Some(format!("{id:08X}"))
}

/// Both files of one profile, as last read.
#[derive(Clone, Debug)]
pub struct GameSettings {
    pub dir: PathBuf,
    settings: Result<GameFile, String>,
    menu: Result<GameFile, String>,
}

fn load(dir: &Path, store: Store) -> Result<GameFile, String> {
    let path = dir.join(store.file_name());
    GameFile::load(&path, store).map_err(|e| {
        format!(
            "{} could not be read ({e}), so the launcher will not change it.",
            path.display()
        )
    })
}

impl GameSettings {
    pub fn load(dir: PathBuf) -> Self {
        Self {
            settings: load(&dir, Store::Settings),
            menu: load(&dir, Store::Menu),
            dir,
        }
    }

    fn file(&self, store: Store) -> &Result<GameFile, String> {
        match store {
            Store::Settings => &self.settings,
            Store::Menu => &self.menu,
        }
    }

    /// Why a file must not be written, for each that must not.
    pub fn problems(&self) -> Vec<String> {
        [&self.settings, &self.menu]
            .into_iter()
            .filter_map(|f| f.as_ref().err().cloned())
            .collect()
    }

    /// The choice in the file, by the name the launcher's list has for it; a value the
    /// list does not have is given as written.
    pub fn value(&self, entry: &Shared) -> Option<String> {
        let raw = self.file(entry.store).as_ref().ok()?.get(entry.key)?;
        Some(entry.listed(raw).unwrap_or(raw).to_owned())
    }

    /// The line for `key`, for those that have no row in the launcher.
    pub fn line(&self, store: Store, key: &str) -> Option<String> {
        self.file(store).as_ref().ok()?.get(key).map(str::to_owned)
    }

    /// Changes one choice (`None`: the game's default). The file is read again first,
    /// so what F10 wrote since stays.
    pub fn write(&mut self, entry: &Shared, value: Option<&str>) -> Result<(), String> {
        let mut file = load(&self.dir, entry.store)?;
        let before = file.clone();
        let text = value.map(|v| entry.written(v)).transpose()?;
        file.set(entry.key, text.as_deref());
        if file != before {
            let path = self.dir.join(entry.store.file_name());
            file.save(&path)
                .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        }
        match entry.store {
            Store::Settings => self.settings = Ok(file),
            Store::Menu => self.menu = Ok(file),
        }
        Ok(())
    }
}

/// Whether the program at `exe` is running: Windows does not let a running program's
/// file be opened for writing. Nothing is written. On Linux it cannot be told this way.
pub fn in_use(exe: &Path) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    // `append` would not do: Windows allows that for a running program.
    cfg!(windows)
        && std::fs::OpenOptions::new()
            .write(true)
            .open(exe)
            .is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::settings_schema::SETTINGS;
    use crate::core::ziputil::temp_dir;

    fn entry(var: &str) -> &'static Shared {
        SHARED.iter().find(|s| s.var == var).unwrap()
    }

    #[test]
    fn every_choice_of_a_shared_setting_has_a_place_in_the_file() {
        for s in SHARED {
            let setting = Setting::by_key(s.var).expect(s.var);
            let Kind::Choice(options) = setting.kind else {
                panic!("{}: F10 has a list for it, so the launcher has one too", s.var);
            };
            for (value, _) in options {
                assert_eq!(s.listed(value), Some(*value), "{}", s.var);
                // What is written reads back as the same choice.
                assert_eq!(s.listed(&s.in_file(value)), Some(*value), "{}", s.var);
            }
            for (name, value) in s.also {
                assert_eq!(s.listed(name), Some(*value), "{}={name}", s.var);
            }
        }
        assert_eq!(entry("LARP_HDR").in_file("1"), "on");
        assert_eq!(entry("LARP_RESOLUTION").listed("1440P"), Some("2560x1440"));
        assert_eq!(entry("LARP_HDR_MAX_NITS").listed("1200"), None);
    }

    #[test]
    fn what_a_build_or_a_system_does_not_read_from_the_file_stays_a_variable() {
        let of = |key: &str, os, version| {
            Shared::of(Setting::by_key(key).unwrap(), os, version).map(|s| s.key)
        };
        for v in [None, Some("v1.4-rc.3"), Some("v1.3.1-linux-rc.1"), Some("odd")] {
            assert_eq!(
                of("LARP_HDR_MAX_NITS", Os::Windows, v),
                Some("hdr_peak_nits"),
                "{v:?}"
            );
        }
        assert_eq!(of("LARP_HDR_MAX_NITS", Os::Windows, Some("v1.3")), None);
        assert_eq!(of("LARP_HDR", Os::Windows, Some("v1.3")), Some("hdr"));
        assert_eq!(of("LARP_FRAME_GENERATION", Os::Linux, None), None);
        assert_eq!(of("LARP_REFLEX", Os::Linux, None), None);
        assert_eq!(of("LARP_UPSCALER", Os::Linux, None), Some("upscaler"));
        assert_eq!(of("LARP_NO_MODS", Os::Windows, None), None);
        // A release candidate is older than its release.
        for (v, known) in [
            ("v1.3.1", false),
            ("v1.4-rc.3", false),
            ("v1.4-rc.4", true),
            ("v1.4-linux-rc.10", true),
            ("v1.4", true),
            ("v1.4.1-rc.1", true),
        ] {
            let key = of(SMALL_CARD, Os::Windows, Some(v));
            assert_eq!(key.is_some(), known, "{v}");
        }
        assert_eq!(of(SMALL_CARD, Os::Linux, None), Some("small_card"));
        // Whatever the launcher offers for F10's own rows is in the table.
        assert_eq!(
            SETTINGS
                .iter()
                .filter(|s| Shared::of(s, Os::Windows, None).is_some())
                .count(),
            SHARED.len()
        );
    }

    #[test]
    fn a_change_leaves_every_other_byte_of_the_settings_file() {
        let text = "\u{feff}; mine\r\n[picture]\r\n; Upscaler. LARP_UPSCALER wins over it.\r\nupscaler = fsr ; best here\r\nUpscaler = kept\r\nfrom_the_future = 7 # unknown\r\n\r\n[untested]\nlod = 2\n\n[layer]\r\npipeline_cache_dir = \"D:\\a #1\\c\" ; moved\r\nno value here";
        let mut f = GameFile::parse(text, Store::Settings);
        assert_eq!(f.to_string(), text);
        assert_eq!(f.get("upscaler"), Some("fsr"));
        assert_eq!(f.get("Upscaler"), Some("kept"), "the case of a key counts");
        assert_eq!(f.get("pipeline_cache_dir"), Some("D:\\a #1\\c"));
        f.set("upscaler", Some("dlss"));
        assert_eq!(
            f.to_string(),
            text.replace("upscaler = fsr ;", "upscaler = dlss ;")
        );
        // Back to the default is said in the file, as the game does it.
        f.set("upscaler", None);
        assert_eq!(f.get("upscaler"), None);
        assert_eq!(
            f.to_string(),
            text.replace("upscaler = fsr ;", "upscaler = default ;")
        );
        // A key that is not there goes to the end of its section, with the file's ending.
        let mut f = GameFile::parse(text, Store::Settings);
        f.set("reflex", None);
        assert_eq!(f.to_string(), text, "nothing to put back");
        f.set("reflex", Some("boost"));
        assert_eq!(
            f.to_string(),
            text.replace("# unknown\r\n", "# unknown\r\nreflex = boost\r\n")
        );
    }

    #[test]
    fn odd_lines_and_new_files() {
        let set = |text: &str, store, key: &str, value| {
            let mut f = GameFile::parse(text, store);
            f.set(key, value);
            f.to_string()
        };
        let s = Store::Settings;
        assert_eq!(set("hdr =", s, "hdr", Some("on")), "hdr =on");
        assert_eq!(set("hdr = ; off\n", s, "hdr", Some("on")), "hdr = on; off\n");
        assert_eq!(
            set("hdr = \"off\" ; x\n", s, "hdr", Some("on")),
            "hdr = on ; x\n"
        );
        // The last line counts, in the game too.
        assert_eq!(
            set("hdr = on\nhdr = on\n", s, "hdr", Some("off")),
            "hdr = on\nhdr = off\n"
        );
        assert_eq!(
            set("; only a comment", s, "hdr", Some("on")),
            "; only a comment\n\n[picture]\nhdr = on\n"
        );
        assert_eq!(
            set("", s, "hdr", Some("on")),
            format!("{NEW_FILE}\n\n[picture]\nhdr = on\n")
        );
        assert_eq!(set("", s, "hdr", None), "");
        let m = Store::Menu;
        assert_eq!(
            set("console = series-s\r\nstyle = new\r\n", m, "display_mode", Some("borderless")),
            "console = series-s\r\nstyle = new\r\ndisplay_mode = borderless\r\n"
        );
        assert_eq!(
            set("display_mode = borderless\nstyle = new\n", m, "display_mode", None),
            "style = new\n"
        );
    }

    #[test]
    fn the_profile_is_the_one_larp_names_after_the_title() {
        let dir = temp_dir("title-id");
        let exe = dir.join("title.exe");
        assert_eq!(profile(&exe).as_deref(), Some("00000000"));
        let config = dir.join("microsoftgame.CONFIG");
        for (text, want) in [
            ("<Game><TitleId>0A1B2C3D</TitleId></Game>", Some("0A1B2C3D")),
            (
                "\u{feff}<Game configVersion=\"1\"><TitleId> 0x0000 1a2b </TitleId></Game>",
                Some("00001A2B"),
            ),
            ("<Game><Other><TitleId>12</TitleId></Other></Game>", Some("00000000")),
            ("<Game><TitleId>", None),
        ] {
            std::fs::write(&config, text).unwrap();
            assert_eq!(profile(&exe).as_deref(), want, "{text}");
        }
        assert_eq!(profile(&dir.join("gone").join("title.exe")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_write_keeps_what_the_game_wrote_since_the_file_was_read() {
        let dir = temp_dir("game-settings");
        let path = dir.join("settings.ini");
        std::fs::write(&path, "[picture]\nupscaler = fsr\n").unwrap();
        let mut held = GameSettings::load(dir.clone());
        std::fs::write(&path, "[picture]\nupscaler = fsr\nsharpness = 0.4\n").unwrap();
        held.write(entry("LARP_UPSCALER"), Some("dlss")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[picture]\nupscaler = dlss\nsharpness = 0.4\n"
        );
        assert_eq!(held.value(entry("LARP_UPSCALER")).as_deref(), Some("dlss"));
        assert!(held.write(entry("LARP_UPSCALER"), Some("best")).is_err());

        // Not UTF-8: the game can read it, and the launcher leaves it alone.
        std::fs::write(&path, [0xFF, 0xFE, b'a', 0]).unwrap();
        let mut held = GameSettings::load(dir.clone());
        assert_eq!(held.problems().len(), 1);
        assert_eq!(held.value(entry("LARP_UPSCALER")), None);
        assert!(held.write(entry("LARP_UPSCALER"), Some("fsr")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xFF, 0xFE, b'a', 0]);
        // The other file is not affected.
        held.write(entry("LARP_DISPLAY_MODE"), Some("borderless"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("menu_style.ini")).unwrap(),
            "display_mode = borderless\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_running_program_is_noticed_and_an_ordinary_file_is_not() {
        assert_eq!(in_use(&std::env::current_exe().unwrap()), cfg!(windows));
        let dir = temp_dir("in-use");
        let file = dir.join("larp.exe");
        assert!(!in_use(&file), "not there");
        assert!(!file.exists(), "asking does not make the file");
        std::fs::write(&file, b"placeholder").unwrap();
        assert!(!in_use(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"placeholder");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
