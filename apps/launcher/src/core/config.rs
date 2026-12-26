// SPDX-License-Identifier: GPL-3.0-or-later
//! Launcher settings and where the launcher keeps its own files.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// The official release source. github.com/larpcity/larp answers HTTP 451, so the
/// project's own Forgejo instance is the default; the list is editable in Settings.
pub const DEFAULT_SOURCE: &str = "https://git.larpcity.xyz/larpcity/larp";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleProfile {
    #[default]
    SeriesX,
    SeriesS,
}

impl ConsoleProfile {
    pub fn label(self) -> &'static str {
        match self {
            ConsoleProfile::SeriesX => "Series X",
            ConsoleProfile::SeriesS => "Series S",
        }
    }
}

/// What the launcher's window does while the game runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhilePlaying {
    #[default]
    KeepOpen,
    Minimise,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub onboarded: bool,
    /// The answer of the first setup, whether the game opens over the whole screen, as
    /// long as there is no LARP whose settings can have it.
    pub first_full_screen: Option<bool>,
    pub theme: Theme,
    /// Folder with appxmanifest.xml and the game's executable.
    pub game_dir: String,
    /// The `Larp` folder in use (holds `bin`, `series-x.cmd`, `data`, ...).
    pub larp_root: String,
    /// Serialization compatibility for launchers that used config.json when
    /// writing *both* folder keys. Never used to choose a current runtime path.
    #[doc(hidden)]
    #[serde(rename = "saves_dir", skip_serializing_if = "Option::is_none")]
    pub previous_saves_dir: Option<String>,
    #[doc(hidden)]
    #[serde(rename = "cache_dir", skip_serializing_if = "Option::is_none")]
    pub previous_cache_dir: Option<String>,
    /// Copies the saves before the game starts and after it has closed.
    pub auto_save_copies: bool,
    /// Larp folders used before this one, newest first: an old cache may be there.
    pub earlier_roots: Vec<String>,
    /// The Larp folder for which the player did not want an older cache copied.
    pub cache_offer_declined: String,
    pub profile: ConsoleProfile,
    /// The player said no to the small graphics card profile, so Home offers it no more.
    pub small_card_declined: bool,
    pub keep_intro: bool,
    /// Release sources, tried in order. `https://` only.
    pub sources: Vec<String>,
    pub show_prereleases: bool,
    /// Larp folders with a launcher that the player did not want to use from there.
    pub own_folder_declined: Vec<super::own_folder::Declined>,
    /// Empty: detect. Otherwise `nvidia`, `amd` or `arc`.
    pub gpu_override: String,
    /// 1.0 is 100 %.
    pub text_scale: f32,
    pub reduced_motion: bool,
    pub while_playing: WhilePlaying,
    pub system_title_bar: bool,
    pub discord_presence: bool,
    pub discord_client_id: String,
    pub discord_show_title: bool,
    /// An address of the player's own for news of the launcher itself. Empty: none is
    /// asked, and nothing about it is shown.
    pub update_url: String,
    /// Optional folder with a user-supplied achievement pack (`achievements.json` and icons).
    pub achievements_pack: String,
    pub include_dumps_in_reports: bool,
    /// A picture of the player's own choosing for the Home banner. Empty: the one the
    /// game's manifest names. Only the path is kept; the file is never copied.
    pub banner: String,
    /// Which of LARP's three mods folders a file dropped on the Mods page goes to.
    pub mods_drop: super::mods::Place,
    /// The folder the saves are synced through. Empty: save sync is off.
    pub sync_folder: String,
    /// What this PC is called there. Empty: the system's name for it.
    pub sync_pc_name: String,
    /// What the recommended settings replaced, for putting it back.
    pub recommended_undo: Vec<super::replaced::Record>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            onboarded: false,
            first_full_screen: None,
            theme: Theme::Dark,
            game_dir: String::new(),
            larp_root: String::new(),
            previous_saves_dir: None,
            previous_cache_dir: None,
            auto_save_copies: true,
            earlier_roots: Vec::new(),
            cache_offer_declined: String::new(),
            profile: ConsoleProfile::SeriesX,
            small_card_declined: false,
            keep_intro: false,
            sources: vec![DEFAULT_SOURCE.to_owned()],
            show_prereleases: true,
            own_folder_declined: Vec::new(),
            gpu_override: String::new(),
            text_scale: 1.0,
            reduced_motion: false,
            while_playing: WhilePlaying::KeepOpen,
            system_title_bar: false,
            discord_presence: false,
            discord_client_id: String::new(),
            discord_show_title: false,
            update_url: String::new(),
            achievements_pack: String::new(),
            include_dumps_in_reports: false,
            banner: String::new(),
            mods_drop: super::mods::Place::Larp,
            sync_folder: String::new(),
            sync_pc_name: String::new(),
            recommended_undo: Vec::new(),
        }
    }
}

/// The launcher's own folder: config, release cache, downloads, save backups, reports.
#[derive(Clone, Debug)]
pub struct AppDirs {
    pub root: PathBuf,
}

impl AppDirs {
    /// `LARPCITY_LAUNCHER_HOME` if set (portable installs and tests), else the
    /// per-user application data folder.
    pub fn discover() -> Self {
        if let Some(p) = std::env::var_os("LARPCITY_LAUNCHER_HOME").filter(|p| !p.is_empty()) {
            return Self {
                root: PathBuf::from(p),
            };
        }
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let root = if cfg!(windows) {
            var("LOCALAPPDATA")
                .unwrap_or_else(|| PathBuf::from("."))
                .join("LarpCity Launcher")
        } else {
            var("XDG_DATA_HOME")
                .or_else(|| var("HOME").map(|h| h.join(".local/share")))
                .unwrap_or_else(|| PathBuf::from("."))
                .join("larpcity-launcher")
        };
        Self { root }
    }
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }
    pub fn save_backups(&self) -> PathBuf {
        self.root.join("save-backups")
    }
    pub fn reports(&self) -> PathBuf {
        self.root.join("reports")
    }
    pub fn release_cache(&self) -> PathBuf {
        self.root.join("releases-cache.json")
    }
    pub fn stats_file(&self) -> PathBuf {
        self.root.join("stats.json")
    }
    /// Where a downloaded LARP goes when the launcher was not started from inside one.
    pub fn default_larp_root(&self) -> PathBuf {
        self.root.join("Larp")
    }
    /// The home folder of the made-up player that tests and `--demo` run as, so that
    /// nothing they do reaches the files of the person at the keyboard.
    pub fn made_up_home(&self) -> PathBuf {
        self.root.join("made-up-home")
    }
}

/// Serialises to a temporary file and renames it into place, so a crash never leaves half a file.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(value).map_err(io::Error::other)?,
    )
    .and_then(|_| std::fs::rename(&tmp, path))
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Why a file that is there gave nothing.
#[derive(Debug)]
pub enum Unreadable {
    /// It could not be opened or read: in use by another program, no permission, a
    /// failing disk. Trying again later may work.
    Io(io::Error),
    /// It was read, and it is not what the launcher wrote.
    Invalid(String),
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unreadable::Io(e) => write!(f, "it could not be read ({e})"),
            Unreadable::Invalid(e) => write!(f, "it could not be understood ({e})"),
        }
    }
}

/// Reads a JSON file and tells a file that is not there (`Ok(None)`) from one that
/// is there and could not be read or understood. For every file whose absence is
/// acted on: a caller that deletes or writes because "there was nothing" must know
/// that there was nothing.
pub fn read_json_strict<T: for<'de> Deserialize<'de>>(
    path: &Path,
) -> Result<Option<T>, Unreadable> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let bytes = match super::failpoint::check("read", name).and_then(|_| std::fs::read(path)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Unreadable::Io(e)),
    };
    // Windows editors may add UTF-8 markers, including more than one after
    // repeated saves. Only leading complete markers are ignored; malformed
    // JSON and other encodings still take the strict unreadable path.
    let mut json = bytes.as_slice();
    while let Some(rest) = json.strip_prefix(b"\xef\xbb\xbf") {
        json = rest;
    }
    serde_json::from_slice(json)
        .map(Some)
        .map_err(|e| Unreadable::Invalid(e.to_string()))
}

/// The lenient form: whatever cannot be read counts as not there. Only for a reader
/// that does nothing to the file afterwards (a value shown, a cache that is fetched
/// again).
pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    read_json_strict(path).ok().flatten()
}

/// A file of the launcher's own that is rewritten whole when something changes
/// (settings, statistics), as `load_own` found it.
pub struct Loaded<T> {
    pub value: T,
    /// For the player, when the file was there and gave nothing.
    pub problem: Option<String>,
    /// `false`: what is on disk could not be read and no copy of it exists, so
    /// nothing may be written over it in this run.
    pub may_write: bool,
}

/// Where the copy of a file that could not be understood is kept:
/// `config.json` becomes `config.unreadable.json`.
pub fn set_aside_name(path: &Path) -> PathBuf {
    path.with_extension("unreadable.json")
}

/// Reads such a file so that a later write cannot destroy what could not be read.
/// A file that is not there gives the defaults. One that cannot be understood is
/// copied aside first, and the defaults may then be written. One that cannot be
/// read at all (after a few tries: a virus scanner holds a file for a moment) is
/// left alone: the defaults are used and must not be saved.
pub fn load_own<T: Default + for<'de> Deserialize<'de>>(path: &Path, what: &str) -> Loaded<T> {
    let mut tries = 0;
    let found = loop {
        match read_json_strict::<T>(path) {
            Err(Unreadable::Io(_)) if tries < 2 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => break other,
        }
    };
    let why = match found {
        Ok(value) => {
            return Loaded {
                value: value.unwrap_or_default(),
                problem: None,
                may_write: true,
            };
        }
        Err(why) => why,
    };
    let shown = path.display();
    let (problem, may_write) = match &why {
        Unreadable::Io(_) => (
            format!(
                "The file with the launcher's {what}, {shown}, is there, but {why}. Close whatever holds that file and start the launcher again. Until then the defaults are used and changes are not saved, so the file stays as it is."
            ),
            false,
        ),
        Unreadable::Invalid(_) => {
            let copy = set_aside_name(path);
            match std::fs::copy(path, &copy) {
                Ok(_) => (
                    format!(
                        "The file with the launcher's {what}, {shown}, is there, but {why}. The defaults are used instead. The file as it was is kept as {}.",
                        copy.display()
                    ),
                    true,
                ),
                Err(e) => (
                    format!(
                        "The file with the launcher's {what}, {shown}, is there, but {why}, and no copy of the file could be made ({e}). The defaults are used and changes are not saved, so the file stays as it is."
                    ),
                    false,
                ),
            }
        }
    };
    Loaded {
        value: T::default(),
        problem: Some(problem),
        may_write,
    }
}

impl Config {
    /// Update the older launcher's host-path hints only after the actual runtime
    /// edit succeeded. Return whether saving config.json would change them.
    pub(crate) fn remember_previous_folders(&mut self, current: &[Option<String>; 2]) -> bool {
        if self.previous_saves_dir == current[0] && self.previous_cache_dir == current[1] {
            return false;
        }
        self.previous_saves_dir.clone_from(&current[0]);
        self.previous_cache_dir.clone_from(&current[1]);
        true
    }

    fn checked(mut self) -> Self {
        self.text_scale = self.text_scale.clamp(0.8, 2.0);
        if self.sources.is_empty() {
            self.sources = vec![DEFAULT_SOURCE.to_owned()];
        }
        self
    }
    /// A missing or unreadable file gives the defaults; unknown fields are ignored.
    /// For a reader that does not save afterwards; the launcher itself starts from
    /// `load_checked`.
    pub fn load(dirs: &AppDirs) -> Self {
        read_json::<Config>(&dirs.config_file())
            .unwrap_or_default()
            .checked()
    }
    /// As `load`, and says when the file was there and gave nothing, and whether
    /// the settings may be saved over it (see `load_own`).
    pub fn load_checked(dirs: &AppDirs) -> Loaded<Self> {
        let mut loaded: Loaded<Config> = load_own(&dirs.config_file(), "settings");
        loaded.value = loaded.value.checked();
        loaded
    }
    pub fn save(&self, dirs: &AppDirs) -> io::Result<()> {
        write_json(&dirs.config_file(), self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_private_and_quiet() {
        let c = Config::default();
        assert_eq!(c.while_playing, WhilePlaying::KeepOpen);
        assert!(!c.discord_presence, "rich presence is opt-in");
        assert!(c.update_url.is_empty(), "no update check unless configured");
        assert!(c.show_prereleases);
        assert!(c.sync_folder.is_empty(), "no save sync until a folder is chosen");
        assert_eq!(c.sources, [DEFAULT_SOURCE]);
        assert!(c.sources.iter().all(|s| s.starts_with("https://")));
    }

    #[test]
    fn round_trips_and_tolerates_old_or_broken_files() {
        let dirs = AppDirs {
            root: std::env::temp_dir().join(format!("lcl-cfg-{}", std::process::id())),
        };
        assert_eq!(Config::load(&dirs), Config::default());
        let mut c = Config {
            onboarded: true,
            theme: Theme::Light,
            text_scale: 1.5,
            ..Config::default()
        };
        c.game_dir = "D:\\Games\\Title".into();
        c.save(&dirs).unwrap();
        assert_eq!(Config::load(&dirs), c);
        std::fs::write(
            dirs.config_file(),
            br#"{"onboarded":true,"text_scale":9,"sources":[],"fluxer_invite":"https://example.org/x"}"#,
        )
        .unwrap();
        let old = Config::load(&dirs);
        assert!(old.onboarded);
        assert_eq!(old.text_scale, 2.0);
        assert_eq!(old.sources, [DEFAULT_SOURCE]);
        std::fs::write(dirs.config_file(), b"{ not json").unwrap();
        assert_eq!(Config::load(&dirs), Config::default());
        std::fs::remove_dir_all(&dirs.root).unwrap();
    }

    #[test]
    fn old_launcher_folder_values_survive_other_edits_and_follow_confirmed_runtime_edits() {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Previous {
            saves_dir: String,
            cache_dir: String,
        }
        let mut cfg: Config =
            serde_json::from_str(r#"{"saves_dir":"old saves","cache_dir":"warm cache"}"#).unwrap();
        cfg.reduced_motion = true; // An unrelated preference save during the upgrade.
        let previous = |cfg: &Config| {
            serde_json::from_value::<Previous>(serde_json::to_value(cfg).unwrap()).unwrap()
        };
        let old = previous(&cfg);
        assert_eq!(
            (old.saves_dir.as_str(), old.cache_dir.as_str()),
            ("old saves", "warm cache")
        );
        let selected = [
            Some("new saves".to_owned()),
            Some("externally moved cache".to_owned()),
        ];
        assert!(cfg.remember_previous_folders(&selected));
        assert!(!cfg.remember_previous_folders(&selected));
        let old = previous(&cfg);
        assert_eq!(
            (old.saves_dir.as_str(), old.cache_dir.as_str()),
            ("new saves", "externally moved cache")
        );
        assert!(cfg.remember_previous_folders(&[None, selected[1].clone()]));
        let old = previous(&cfg);
        assert!(old.saves_dir.is_empty());
        assert_eq!(old.cache_dir, "externally moved cache");
        let clean = serde_json::to_value(Config::default()).unwrap();
        assert!(clean.get("cache_dir").is_none() && clean.get("saves_dir").is_none());
    }

    #[test]
    fn leading_utf8_markers_do_not_turn_valid_settings_into_defaults() {
        let dirs = AppDirs {
            root: crate::core::ziputil::temp_dir("cfg-bom"),
        };
        let file = dirs.config_file();
        let wanted = Config {
            onboarded: true,
            game_dir: "D:\\Games\\Title".into(),
            larp_root: "E:\\Cache\\\u{feff}folder".into(),
            ..Config::default()
        };
        let json = serde_json::to_string(&wanted).unwrap();
        for prefix in ["", "\u{feff}", "\u{feff}\u{feff}"] {
            let text = format!("{prefix}{json}");
            std::fs::write(&file, text.as_bytes()).unwrap();
            let loaded = Config::load_checked(&dirs);
            assert!(loaded.problem.is_none() && loaded.may_write);
            assert_eq!(loaded.value, wanted);
            assert_eq!(Config::load(&dirs), wanted);
            assert_eq!(std::fs::read(&file).unwrap(), text.as_bytes());
            assert!(!set_aside_name(&file).exists());
        }
        // Never strip a marker inside the document or forgive broken JSON.
        for bytes in [
            b"\xef\xbb\xbf{ not json".as_slice(),
            b"{\xef\xbb\xbf\"onboarded\":true}".as_slice(),
            b" \xef\xbb\xbf{}".as_slice(),
            b"\xef\xbb{}".as_slice(),
            b"\xff\xfe{\0}\0".as_slice(),
        ] {
            std::fs::write(&file, bytes).unwrap();
            assert!(matches!(
                read_json_strict::<Config>(&file),
                Err(Unreadable::Invalid(_))
            ));
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
        }
        std::fs::remove_dir_all(dirs.root).unwrap();
    }

    #[test]
    fn a_file_that_is_there_is_told_from_one_that_is_not() {
        use crate::core::failpoint;
        let dir = crate::core::ziputil::temp_dir("strict");
        let file = dir.join("plan.json");
        assert!(matches!(read_json_strict::<Config>(&file), Ok(None)));
        // In a folder that is not there either.
        assert!(matches!(
            read_json_strict::<Config>(&dir.join("absent").join("plan.json")),
            Ok(None)
        ));
        Config::default()
            .save(&AppDirs { root: dir.clone() })
            .unwrap();
        std::fs::rename(dir.join("config.json"), &file).unwrap();
        assert!(matches!(read_json_strict::<Config>(&file), Ok(Some(_))));
        // In use by another program, no permission, a failing disk.
        failpoint::arm(&["read plan.json"]);
        assert!(matches!(
            read_json_strict::<Config>(&file),
            Err(Unreadable::Io(_))
        ));
        assert_eq!(read_json::<Config>(&file), None);
        failpoint::disarm();
        // A folder of that name cannot be read as a file on any system.
        std::fs::create_dir_all(dir.join("folder.json")).unwrap();
        assert!(matches!(
            read_json_strict::<Config>(&dir.join("folder.json")),
            Err(Unreadable::Io(_))
        ));
        std::fs::write(&file, b"{ not json").unwrap();
        assert!(matches!(
            read_json_strict::<Config>(&file),
            Err(Unreadable::Invalid(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_that_could_not_be_read_are_never_written_over() {
        use crate::core::failpoint;
        let dirs = AppDirs {
            root: crate::core::ziputil::temp_dir("cfg-kept"),
        };
        let file = dirs.config_file();
        // Not there: the defaults, and they may be saved.
        let fresh = Config::load_checked(&dirs);
        assert!(fresh.problem.is_none() && fresh.may_write);
        assert_eq!(fresh.value, Config::default());

        let mine = Config {
            onboarded: true,
            game_dir: "D:\\Games\\Title".into(),
            ..Config::default()
        };
        mine.save(&dirs).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        let read = Config::load_checked(&dirs);
        assert!(read.problem.is_none() && read.may_write);
        assert_eq!(read.value, mine);

        // Held by another program: the defaults are used, and must not be saved.
        failpoint::arm(&["read config.json"]);
        let held = Config::load_checked(&dirs);
        failpoint::disarm();
        assert_eq!(held.value, Config::default());
        assert!(!held.may_write);
        let said = held.problem.expect("the player is told");
        assert!(
            said.contains("could not be read") && said.contains("changes are not saved"),
            "{said}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(!set_aside_name(&file).exists());

        // Not what the launcher wrote: kept as a copy before anything is saved.
        std::fs::write(&file, b"{ \"game_dir\": \"D:/Games/Title\", oops").unwrap();
        let broken = Config::load_checked(&dirs);
        assert_eq!(broken.value, Config::default());
        assert!(broken.may_write);
        let said = broken.problem.expect("the player is told");
        assert!(
            said.contains("could not be understood") && said.contains("config.unreadable.json"),
            "{said}"
        );
        assert_eq!(
            std::fs::read(set_aside_name(&file)).unwrap(),
            b"{ \"game_dir\": \"D:/Games/Title\", oops"
        );
        std::fs::remove_dir_all(&dirs.root).unwrap();
    }
}
