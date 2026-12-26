// SPDX-License-Identifier: GPL-3.0-or-later
//! Launcher state and everything the screens can ask it to do. No drawing here.

mod recommend;

use crate::core::config::{AppDirs, Config, ConsoleProfile, Theme};
use crate::core::gamesettings::{self, GameSettings, Shared};
use crate::core::inifile::{Dialect, KeyValueFile};
use crate::core::larp::{ConsoleBuffer, Ended, Running, Wake};
use crate::core::recommend::Review;
use crate::core::releases::{Flavor, Freshness, Kind, Release, ReleaseCache};
use crate::core::replaced::Folders;
use crate::core::search::Entry;
use crate::core::settings_schema::{self, Setting, Target};
use crate::core::stats::{Session, Stats};
use crate::core::userenv::UserEnv;
use crate::core::{
    Os, achievements, discord, download, endreason, game, gpu, install, larp, links, logs, mods,
    net::Net, releases, safemode, saves, stats, sysinfo, timefmt, update,
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

pub mod copies;
pub mod sync;
mod unfinished;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Mods,
    Achievements,
    Settings,
    Console,
    Versions,
    About,
}

impl Page {
    pub const TABS: [Page; 5] = [
        Page::Home,
        Page::Mods,
        Page::Achievements,
        Page::Settings,
        Page::Console,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Page::Home => "Home",
            Page::Mods => "Mods",
            Page::Achievements => "Achievements",
            Page::Settings => "Settings",
            Page::Console => "Console",
            Page::Versions => "Versions",
            Page::About => "About",
        }
    }
}

pub mod first_window;
pub mod window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
    /// Why, in a line of its own under the text.
    pub reason: Option<String>,
    /// A button under the text and what it does.
    pub offer: Option<(&'static str, Action)>,
    /// When it appeared: notes and confirmations leave by themselves, problems stay.
    pub shown: std::time::Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Game,
    Saves,
    Cache,
    /// An older Larp folder, or its cache folder.
    OldCache,
    /// A folder with saves to copy in.
    OldSaves,
    /// The folder both PCs see.
    SyncFolder,
    LarpRoot,
    AchievementPack,
    /// A picture file for the Home banner.
    Banner,
}

pub enum Msg {
    /// The answer, and whether the launcher asked by itself (then a failure is only logged).
    Releases(Result<(ReleaseCache, Freshness), String>, bool),
    Installed(Result<String, String>),
    Carry(carry::Done),
    Disk(disk::Done),
    Report(Result<logs::Bundle, String>),
    Files(verify::Done),
    Update(Result<Option<update::UpdateInfo>, String>),
    Folder(Pick, Option<String>),
    ShaderHeap(PathBuf, u64, Result<crate::core::shaderheap::ShaderHeap, String>),
    /// Something started in the background went wrong: a link or folder that was
    /// not opened, a file dialog that could not be shown.
    Problem(String),
}

pub mod carry;
pub mod disk;

/// A long job shown with a progress bar and a Cancel button.
pub struct Task {
    pub label: String,
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
}

pub mod own_folder;
mod own_settings;
pub mod verify;
pub mod shader_heap;

/// The two halves of the Mods page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModsTab {
    /// What is in LARP's mods folders.
    #[default]
    Installed,
    /// Links to mods made by other people.
    Browse,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    RestoreSaves(PathBuf),
    CarryCache(crate::core::carry::Plan),
    ClearLeftovers(crate::core::disk::Leftovers),
    BringInSaves(saves::Found),
    Rollback,
    ResetSettings,
    /// Put back what the recommended settings replaced, the console with them.
    PutSettingsBack,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Go(Page),
    Play,
    Stop,
    CollectLogs,
    BackupSaves,
    CarryCache,
    DiskSpace,
    BringInSaves,
    SyncSaves,
    OpenSaves,
    OpenLogs,
    OpenMods,
    BrowseMods,
    OpenLarp,
    OpenVariables,
    CheckFiles,
    CheckUpdates,
    RefreshReleases,
    ToggleTheme,
    OpenUrl(String),
    Recommended,
    Setting(&'static str),
}

/// The heading of the Settings section with the folders.
pub const FOLDERS_SECTION: &str = "Game and folders";
/// The heading of the Settings section with the saves.
pub const SAVES_SECTION: &str = "Save backups";
pub const SYNC_SECTION: &str = "Save sync";

pub struct App {
    pub dirs: AppDirs,
    pub cfg: Config,
    pub os: Os,
    /// Whose folders are used: the real player's, or a made-up one's (tests, `--demo`).
    pub user: UserEnv,
    pub net: Net,
    pub gpu: gpu::GpuInfo,
    pub sys: sysinfo::SystemInfo,
    /// The Larp folder this launcher sits in.
    pub own_folder: own_folder::OwnFolder,
    pub page: Page,
    /// The place in `setup_steps`.
    pub onboarding_step: usize,
    pub first_window: first_window::FirstWindow,
    pub path_input: String,
    pub onboarding_error: Option<String>,
    pub game: Option<game::GameInfo>,
    pub stats: Stats,
    pub releases: Option<ReleaseCache>,
    pub releases_note: String,
    pub task: Option<Task>,
    /// The shader cache of an older version.
    pub carry: carry::State,
    /// What the folders that grow take.
    pub disk: disk::State,
    pub running: Option<Running>,
    /// The launcher's window during that run.
    pub window: window::WindowForGame,
    /// What the last "Check game files" found.
    pub checked: Option<verify::Checked>,
    /// NVIDIA's shader heap, as larp.exe last read it.
    pub shader_heap: Option<shader_heap::Look>,
    shader_heap_request: u64,
    pub console: ConsoleBuffer,
    pub notices: Vec<Notice>,
    pub confirm: Option<Confirm>,
    /// PLAY found saves that were half replaced, and the player is asked how to go on.
    pub unfinished: Option<saves::Before>,
    /// The recommended settings, while the player looks at them.
    pub recommended: Option<Review>,
    /// The size in pixels of the display the window is on.
    pub monitor: Option<(u32, u32)>,
    pub search_open: bool,
    pub search_query: String,
    pub search_selected: usize,
    pub env: KeyValueFile,
    /// Linux: `linux.env`, where the folder settings go.
    pub linux_env: KeyValueFile,
    /// Loaded explicit folder overrides, converted to host spelling once.
    folder_display: [Option<String>; 2],
    pub options: KeyValueFile,
    pub controls: KeyValueFile,
    /// controls.ini is optional; the launcher edits it only when the game has written one.
    pub controls_exists: bool,
    /// The files of the game's own F10 menu, once the game folder is known.
    pub game_settings: Option<GameSettings>,
    /// The installed LARP version when they were read: an older one may lack a key.
    game_settings_version: Option<String>,
    /// The folders those files and LARP's own are in, when `game_settings` is known.
    settings_folders: Option<Folders>,
    /// When they were last read: F10 can change them at any time.
    game_settings_read: std::time::Instant,
    /// Settings that something the launcher does not write to sets, and what.
    set_elsewhere: Vec<(&'static str, &'static str)>,
    /// The run that is on, or the last one, started in LARP's safe mode.
    pub safe_mode: Option<safemode::SafeMode>,
    /// The folder typed under "Bring in existing saves".
    pub old_saves_input: String,
    /// Why a settings file must not be written (it could not be read), by file.
    pub unreadable: Vec<(Target, String)>,
    /// Text being typed for text settings, by key.
    pub edits: std::collections::HashMap<&'static str, String>,
    /// The setting the search asked for: Settings scrolls to it and marks it.
    pub scroll_to: Option<&'static str>,
    /// When it was asked for: the scrolling is repeated for a few frames, until the
    /// page's layout has settled, and the mark stays for a few seconds.
    pub scroll_asked: std::time::Instant,
    /// The mods of all three folders LARP's loader reads, in its order.
    pub mods: Vec<mods::Mod>,
    pub mod_folders: mods::Folders,
    /// A script hook beside larp.exe, which is outside LARP's loader.
    pub bin_hook: Option<mods::BinHook>,
    pub mods_tab: ModsTab,
    pub achievements: Vec<achievements::Achievement>,
    /// Why no achievement has a name, when none has. Worked out when they are loaded:
    /// it reads the pack, and the page is drawn many times a second.
    pub achievement_names: Option<String>,
    pub backups: Vec<saves::Backup>,
    /// The copies of the saves around a session.
    pub copies: copies::SaveCopies,
    pub backup_label: String,
    pub sync: sync::SaveSync,
    pub update: Option<update::UpdateInfo>,
    pub last_session: Option<Session>,
    pub source_input: String,
    presence: Option<discord::Presence>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    wake: Wake,
    pub theme_applied: Option<(Theme, bool, u32, bool)>,
    pub focus_search: bool,
    /// The keyboard is in use (Tab or arrows since the last mouse press): show focus rings.
    pub keyboard_focus: bool,
    /// Settings section to scroll to, by its heading.
    pub jump_to: Option<&'static str>,
    /// When a jump link was last used.
    pub jump_asked: std::time::Instant,
    /// The Settings section whose jump link is marked: the one in view.
    pub section_in_view: Option<&'static str>,
    /// The section chosen by its link; it stays marked while its title is on screen.
    pub section_pick: Option<&'static str>,
    /// While Settings is drawn: the last section whose title has passed the upper
    /// part of the page.
    pub section_seen: Option<&'static str>,
    /// What "Find it for me" found when there was more than one game folder.
    pub found_games: Vec<game::GameInfo>,
    /// Where "Find it for me" looks; `None` means the usual places on this PC.
    pub search_roots: Option<Vec<PathBuf>>,
    /// The folder path last checked for a manifest, and the answer.
    path_check: (String, bool),
    /// Look for a new version once the window is there. Only for a real player.
    pub look_at_start: bool,
    /// The player had set an address of their own for news of the launcher.
    pub own_update_address: bool,
    /// Tests and the screenshot tour: record what would be opened instead of opening
    /// a browser, a file manager or a folder dialog.
    pub dry_open: bool,
    pub opened: Vec<String>,
    /// The settings file was there at the start and could not be read: nothing is
    /// saved over it in this run.
    pub settings_frozen: bool,
    /// The same for the statistics file.
    pub stats_frozen: bool,
}

impl App {
    /// A launcher for a made-up player whose home is a folder inside `dirs`: what
    /// tests and `--demo` use. Whatever it is asked to do, it cannot read or change
    /// the settings, saves, logs or mods of the person at the keyboard.
    pub fn new(dirs: AppDirs, net: Net, gpu: gpu::GpuInfo) -> Self {
        let user = UserEnv::sandbox(&dirs.made_up_home());
        Self::with_user(dirs, net, gpu, user)
    }

    /// The launcher proper: the folders are those of the person running it.
    pub fn for_player(dirs: AppDirs, net: Net, gpu: gpu::GpuInfo) -> Self {
        let mut app = Self::with_user(dirs, net, gpu, UserEnv::real());
        app.look_at_start = true;
        app
    }

    fn with_user(dirs: AppDirs, net: Net, gpu: gpu::GpuInfo, user: UserEnv) -> Self {
        // A settings or statistics file that is there and cannot be read is not the
        // same as none: the player is told, and it is not written over (see `load_own`).
        let loaded_cfg = Config::load_checked(&dirs);
        let loaded_stats = Stats::load_checked(&dirs.stats_file());
        let problems: Vec<String> = [&loaded_cfg.problem, &loaded_stats.problem]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let (settings_frozen, stats_frozen) = (!loaded_cfg.may_write, !loaded_stats.may_write);
        let mut cfg = loaded_cfg.value;
        let own_update_address = !cfg.update_url.trim().is_empty();
        let os = Os::current();
        // Shipped inside a Larp folder: use that copy instead of downloading another.
        let own_root = std::env::current_exe()
            .ok()
            .and_then(|exe| install::bundled_root(&exe, os));
        if cfg.larp_root.is_empty() {
            if let Some(root) = &own_root {
                cfg.larp_root = root.to_string_lossy().into_owned();
            }
        }
        let (tx, rx) = mpsc::channel();
        let stats = loaded_stats.value;
        // A cache: when it cannot be read the list is fetched again.
        let releases = crate::core::config::read_json::<ReleaseCache>(&dirs.release_cache())
            .filter(|c| !c.releases.is_empty());
        let mut app = App {
            path_input: cfg.game_dir.clone(),
            game: None,
            dirs,
            cfg,
            os,
            user,
            net,
            gpu,
            sys: sysinfo::read(),
            own_folder: own_folder::OwnFolder {
                root: own_root,
                offer: None,
            },
            page: Page::Home,
            onboarding_step: 0,
            first_window: Default::default(),
            onboarding_error: None,
            stats,
            releases,
            releases_note: String::new(),
            task: None,
            carry: Default::default(),
            disk: Default::default(),
            running: None,
            window: Default::default(),
            checked: None,
            shader_heap: None,
            shader_heap_request: 0,
            console: ConsoleBuffer::default(),
            notices: Vec::new(),
            confirm: None,
            unfinished: None,
            recommended: None,
            monitor: None,
            search_open: false,
            search_query: String::new(),
            search_selected: 0,
            env: KeyValueFile::parse("", larp::env_dialect(os)),
            linux_env: KeyValueFile::parse("", Dialect::Shell),
            folder_display: [None, None],
            options: KeyValueFile::parse("", Dialect::Ini),
            controls: KeyValueFile::parse("", Dialect::Ini),
            controls_exists: false,
            game_settings: None,
            game_settings_version: None,
            settings_folders: None,
            game_settings_read: std::time::Instant::now(),
            set_elsewhere: Vec::new(),
            safe_mode: None,
            old_saves_input: String::new(),
            unreadable: Vec::new(),
            edits: Default::default(),
            scroll_to: None,
            scroll_asked: std::time::Instant::now(),
            mods: Vec::new(),
            mod_folders: mods::Folders::default(),
            bin_hook: None,
            mods_tab: ModsTab::Installed,
            achievements: Vec::new(),
            achievement_names: None,
            backups: Vec::new(),
            copies: Default::default(),
            backup_label: String::new(),
            sync: Default::default(),
            update: None,
            last_session: None,
            source_input: String::new(),
            presence: None,
            tx,
            rx,
            wake: Arc::new(|| {}),
            theme_applied: None,
            focus_search: false,
            keyboard_focus: false,
            jump_to: None,
            jump_asked: std::time::Instant::now(),
            section_in_view: None,
            section_pick: None,
            section_seen: None,
            found_games: Vec::new(),
            search_roots: None,
            path_check: (String::new(), false),
            look_at_start: false,
            own_update_address,
            dry_open: false,
            opened: Vec::new(),
            settings_frozen,
            stats_frozen,
        };
        for problem in problems {
            app.notify(NoticeKind::Error, problem);
        }
        if !app.cfg.game_dir.is_empty() {
            app.game = game::read(Path::new(&app.cfg.game_dir)).ok();
        }
        // An install cut short (a crash, a power cut) is taken back before the folder is read.
        let root = app.larp_root();
        if install::interrupted(&root) {
            match install::recover(&root) {
                Ok(_) => {
                    let now = install::read_record(&root)
                        .map_or("the files from before".to_owned(), |r| r.tag);
                    app.notify(
                        NoticeKind::Info,
                        format!("An install or a Go back was cut short last time. It has been settled: LARP is on {now}."),
                    );
                }
                Err(e) => app.notify(NoticeKind::Error, e),
            }
        }
        app.reload_files();
        // What an earlier run could not send, and whether there is something newer.
        if let Some(profile) = app.profile().filter(|_| app.sync_on()) {
            app.sync.last = crate::core::savesync::last(&app.dirs.root, &profile);
            app.sync_in(crate::core::savesync::Phase::Start);
        }
        app.say_if_cut_short();
        app
    }

    /// Lets worker threads ask for a repaint. Called once with the real context.
    pub fn attach(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.wake = Arc::new(move || ctx.request_repaint());
        if std::mem::take(&mut self.look_at_start) {
            self.look_for_new_version();
        }
    }

    pub fn notify(&mut self, kind: NoticeKind, text: impl Into<String>) {
        self.notify_with(kind, text.into(), None, None);
    }
    fn notify_with(
        &mut self,
        kind: NoticeKind,
        text: String,
        reason: Option<String>,
        offer: Option<(&'static str, Action)>,
    ) {
        self.console.push(format!("[launcher] {text}"));
        if let Some(reason) = &reason {
            self.console.push(format!("[launcher] {reason}"));
        }
        self.notices.push(Notice {
            kind,
            text,
            reason,
            offer,
            shown: std::time::Instant::now(),
        });
        if self.notices.len() > 4 {
            self.notices.remove(0);
        }
    }
    fn report<T>(&mut self, result: Result<T, String>, ok: impl FnOnce(&T) -> String) -> Option<T> {
        match result {
            Ok(v) => {
                let text = ok(&v);
                if !text.is_empty() {
                    self.notify(NoticeKind::Success, text);
                }
                Some(v)
            }
            Err(e) => {
                self.notify(NoticeKind::Error, e);
                None
            }
        }
    }

    // ---------------------------------------------------------------- folders

    pub fn larp_root(&self) -> PathBuf {
        if self.cfg.larp_root.is_empty() {
            self.dirs.default_larp_root()
        } else {
            PathBuf::from(&self.cfg.larp_root)
        }
    }
    pub fn larp_installed(&self) -> bool {
        larp::is_root(&self.larp_root(), self.os)
    }
    /// Where LARP keeps this player's settings, saves, cache and log.
    pub fn places(&self) -> larp::Places {
        larp::places(&self.larp_root(), self.os, &self.user)
    }
    pub fn data_dir(&self) -> PathBuf {
        self.places().data
    }
    /// Where this game's saves are, or will be: its profile under the data folder.
    pub fn saves_folder(&self) -> PathBuf {
        self.game_settings
            .as_ref()
            .map_or_else(|| self.data_dir(), |g| g.dir.clone())
    }
    pub fn build_line(&self) -> String {
        larp::build_line(&self.larp_root()).unwrap_or_default()
    }
    /// `v1.4-rc.2`, from the install record or BUILD.txt.
    pub fn larp_version(&self) -> Option<String> {
        crate::core::own_folder::version(&self.larp_root())
    }
    pub fn vendor(&self) -> gpu::Vendor {
        gpu::Vendor::from_setting(&self.cfg.gpu_override).unwrap_or_else(|| self.gpu.vendor())
    }
    pub fn flavors(&self) -> Vec<Flavor> {
        releases::flavors_for(self.os, self.vendor())
    }

    fn load_achievements(&mut self, data: &Path) {
        let pack = self.cfg.achievements_pack.as_str();
        self.achievements =
            achievements::load(data, (!pack.is_empty()).then(|| Path::new(pack)));
        let nameless =
            !self.achievements.is_empty() && self.achievements.iter().all(|a| a.name.is_none());
        self.achievement_names = nameless.then(|| achievements::missing_names(pack));
    }

    /// Re-reads everything that lives in files: LARP's settings, mods, achievements, backups.
    pub fn reload_files(&mut self) {
        let root = self.larp_root();
        let at = self.places();
        self.look_at_own_folder();
        self.unreadable.clear();
        let load = |target: Target,
                    path: PathBuf,
                    dialect: Dialect,
                    unreadable: &mut Vec<(Target, String)>| {
            KeyValueFile::load(&path, dialect).unwrap_or_else(|e| {
                unreadable.push((
                    target,
                    format!(
                        "{} could not be read ({e}), so the launcher will not change it.",
                        path.display()
                    ),
                ));
                KeyValueFile::parse("", dialect)
            })
        };
        self.env = load(
            Target::Env,
            at.env_file.clone(),
            larp::env_dialect(self.os),
            &mut self.unreadable,
        );
        self.linux_env = match &at.linux_env {
            Some(path) => load(
                Target::LinuxEnv,
                path.clone(),
                Dialect::Shell,
                &mut self.unreadable,
            ),
            None => KeyValueFile::parse("", Dialect::Shell),
        };
        self.refresh_folder_display(at.wine_prefix.as_deref());
        self.options = load(
            Target::Options,
            root.join("options.ini"),
            Dialect::Ini,
            &mut self.unreadable,
        );
        self.controls = load(
            Target::Controls,
            root.join("controls.ini"),
            Dialect::Ini,
            &mut self.unreadable,
        );
        self.controls_exists = root.join("controls.ini").is_file();
        self.set_elsewhere = self.find_set_elsewhere();
        self.reload_game_settings();
        self.mod_folders = mods::Folders::of(&root, at.profile_mods.clone());
        self.mods = mods::list_all(&self.mod_folders);
        self.bin_hook = mods::bin_hook(&root);
        self.load_achievements(&at.data);
        self.reload_backups();
        self.edits.clear();
        self.look_for_old_cache_again();
        self.disk.forget();
        self.write_first_window();
        self.see_whether_window_is_asked();
    }

    pub fn save_cfg(&mut self) {
        // The file on disk could not be read at the start: it is the player's only
        // copy of their settings, and this run's defaults do not replace it.
        if self.settings_frozen {
            return;
        }
        if let Err(e) = self.cfg.save(&self.dirs) {
            self.notify(
                NoticeKind::Error,
                format!("Could not save the launcher's settings: {e}"),
            );
        }
    }

    // ---------------------------------------------------------------- onboarding

    /// Reads the folder typed or picked on the first screen.
    pub fn choose_game_dir(&mut self, dir: &str) -> bool {
        match game::read(Path::new(dir.trim().trim_matches('"'))) {
            Ok(info) => {
                self.cfg.game_dir = info.dir.to_string_lossy().into_owned();
                self.path_input = self.cfg.game_dir.clone();
                self.game = Some(info);
                self.onboarding_error = None;
                if self.larp_installed() {
                    let _ = larp::write_game_dir(&self.larp_root(), Path::new(&self.cfg.game_dir));
                }
                self.reload_game_settings();
                self.save_cfg();
                true
            }
            Err(e) => {
                self.onboarding_error = Some(e);
                false
            }
        }
    }

    fn data_folder_target(&self) -> Target {
        match self.os {
            Os::Windows => Target::Env,
            Os::Linux => Target::LinuxEnv,
        }
    }

    fn refresh_folder_display(&mut self, prefix: Option<&Path>) {
        let target = self.data_folder_target();
        self.folder_display = [larp::DataFolder::Saves, larp::DataFolder::Cache].map(|folder| {
            self.file(target).get(folder.key()).filter(|v| !v.trim().is_empty()).map(|value| {
                if target == Target::LinuxEnv {
                    prefix.and_then(|prefix| larp::wine_to_host(&value, prefix))
                        .map_or(value, |dir| dir.to_string_lossy().into_owned())
                } else {
                    value
                }
            })
        });
    }

    /// The loaded explicit setting, not a possibly stale launcher preference.
    /// No filesystem work in the immediate-mode UI.
    pub fn data_folder_value(&self, folder: larp::DataFolder) -> Result<Option<String>, String> {
        if let Some(why) = self.write_blocked(self.data_folder_target()) {
            return Err(why);
        }
        let index = match folder {
            larp::DataFolder::Saves => 0,
            larp::DataFolder::Cache => 1,
        };
        Ok(self.folder_display[index].clone())
    }

    /// Edit only the folder the player chose. A blank value removes only its
    /// override. Re-read the destination at the time of the edit, since the
    /// other path might have been configured outside the launcher.
    pub fn apply_data_dir(&mut self, folder: larp::DataFolder, value: impl Into<String>) {
        let target = self.data_folder_target();
        if let Some(why) = self.write_blocked(target) {
            self.notify(NoticeKind::Error, why);
            return;
        }
        let at = self.places();
        let (path, dialect) = match target {
            Target::Env => (at.env_file, Dialect::Env),
            Target::LinuxEnv => match at.linux_env {
                Some(path) => (path, Dialect::Shell),
                None => return,
            },
            _ => unreachable!("only the folder settings files"),
        };
        let mut file = match KeyValueFile::load(&path, dialect) {
            Ok(file) => file,
            Err(e) => {
                let why = format!("{} could not be read ({e}), so the launcher will not change it.", path.display());
                self.unreadable.push((target, why.clone()));
                self.notify(NoticeKind::Error, why);
                return;
            }
        };
        let value = value.into();
        let value = if value.trim().is_empty() { String::new() } else { value };
        let stored = if target == Target::LinuxEnv { larp::host_to_wine(&value) } else { value.clone() };
        let before = file.clone();
        larp::set_data_dir(&mut file, folder, Some(stored.as_str()));
        if file != before {
            // Avoid overwriting a revision that changed while choosing the
            // folder. The normal atomic replacement still owns the write.
            match KeyValueFile::load(&path, dialect) {
                Ok(current) if current == before => {}
                Ok(_) => {
                    self.notify(NoticeKind::Error, format!("{} changed while the folder was being edited. Re-read the settings and try again.", path.display()));
                    return;
                }
                Err(e) => {
                    let why = format!("{} could not be read ({e}), so the launcher will not change it.", path.display());
                    self.unreadable.push((target, why.clone()));
                    self.notify(NoticeKind::Error, why);
                    return;
                }
            }
            if let Err(e) = file.save(&path) {
                self.notify(NoticeKind::Error, format!("Could not write {}: {e}", path.display()));
                return;
            }
        }
        // Do not change the local display or saved preference unless the
        // actual runtime settings file was written successfully.
        *self.file_mut(target) = file;
        self.refresh_folder_display(at.wine_prefix.as_deref());
        // A downgraded launcher reconstructs both keys from its settings. Keep
        // its hints in sync, but never let them override the fresh runtime file.
        if self.cfg.remember_previous_folders(&self.folder_display) {
            self.save_cfg();
        }
        self.look_for_old_cache_again();
        self.disk.forget();
    }

    pub fn finish_onboarding(&mut self) {
        self.cfg.onboarded = true;
        let answer = &self.first_window;
        self.cfg.first_full_screen = answer.asked.then_some(answer.full_screen);
        // The first choice of console, and only for a player who starts from nothing: the
        // two consoles do not share all they keep, so a folder with saves decides for itself.
        if self.gpu.needs_series_s() && !saves::any(&self.places().data) {
            self.cfg.profile = ConsoleProfile::SeriesS;
            self.notify(
                NoticeKind::Info,
                "Series S was chosen for this graphics card, because Series X needs more card memory. You can change it under Console on Home.",
            );
        }
        self.page = if self.larp_installed() {
            Page::Home
        } else {
            Page::Versions
        };
        self.save_cfg();
        self.write_first_window();
        if !self.larp_installed() {
            self.refresh_releases(false);
        }
    }

    pub fn pick_folder(&mut self, pick: Pick) {
        if self.dry_open {
            self.opened.push(format!("folder dialog: {pick:?}"));
            return;
        }
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let start = self.cfg.game_dir.clone();
        std::thread::spawn(move || {
            let picked = if pick == Pick::Banner {
                pick_picture_dialog(&start)
            } else {
                pick_folder_dialog()
            };
            // No dialog to show is said: it must not look like a cancel.
            let _ = tx.send(match picked {
                Ok(picked) => Msg::Folder(pick, picked),
                Err(why) => Msg::Problem(why),
            });
            wake();
        });
    }

    /// Whether the folder typed on the first screen holds an appxmanifest.xml.
    /// `None` while the field is empty.
    pub fn manifest_found(&mut self) -> Option<bool> {
        let typed = self.path_input.trim().trim_matches('"');
        if typed.is_empty() {
            return None;
        }
        if self.path_check.0 != typed {
            let found = std::fs::read_dir(typed).is_ok_and(|entries| {
                entries.flatten().any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("appxmanifest.xml")
                })
            });
            self.path_check = (typed.to_owned(), found);
        }
        Some(self.path_check.1)
    }

    /// "Find it for me": looks where the Xbox app installs games. One hit is taken,
    /// several are offered, none says so.
    pub fn find_game(&mut self) {
        let roots = match &self.search_roots {
            Some(roots) => roots.clone(),
            None if self.dry_open => {
                self.opened.push("find game".into());
                return;
            }
            None => game::usual_roots(self.os, &self.user),
        };
        let mut found = game::find_under(&roots);
        self.onboarding_error = None;
        match found.len() {
            0 => {
                self.onboarding_error = Some(
                    match self.os {
                        Os::Windows => "No game was found in an XboxGames folder on any drive. Choose the folder yourself.",
                        Os::Linux => "No game was found in an XboxGames folder on a mounted drive, or in Games in your home folder. Choose the folder yourself.",
                    }
                    .into(),
                );
            }
            1 => {
                let dir = found.remove(0).dir.to_string_lossy().into_owned();
                self.path_input = dir.clone();
                if self.choose_game_dir(&dir) && !self.cfg.onboarded {
                    self.onboarding_step = 1;
                }
            }
            _ => {}
        }
        self.found_games = found;
    }

    /// The picture for the Home banner: the player's own choice, else the game's.
    pub fn banner(&self) -> Option<PathBuf> {
        let own = Path::new(&self.cfg.banner);
        if !self.cfg.banner.is_empty() && own.is_file() {
            return Some(own.to_owned());
        }
        self.game.as_ref().and_then(|g| g.hero.clone())
    }

    /// Files dropped on the Mods page.
    pub fn add_mods(&mut self, files: &[PathBuf]) {
        if self.running.is_some() {
            self.notify(NoticeKind::Error, "Close the game before changing mods.");
            return;
        }
        if !self.larp_installed() {
            self.notify(NoticeKind::Error, "Install LARP before adding mods.");
            return;
        }
        let folders = mods::Folders::of(&self.larp_root(), self.places().profile_mods);
        self.mod_folders = folders.clone();
        let target = self.drop_target();
        let mut added = Vec::new();
        for file in files {
            match mods::add(&folders, target, file) {
                Ok(name) => added.push(name),
                Err(e) => self.notify(NoticeKind::Error, e),
            }
        }
        if !added.is_empty() {
            self.notify(
                NoticeKind::Success,
                format!("Added {} to {}.", added.join(", "), target.label()),
            );
        }
        self.reload_files();
    }

    /// The folder a dropped mod goes to: the one chosen, or `Larp\mods` where the
    /// chosen one is not known on this system.
    pub fn drop_target(&self) -> mods::Place {
        if self.mod_folders.get(self.cfg.mods_drop).is_some() {
            self.cfg.mods_drop
        } else {
            mods::Place::Larp
        }
    }

    // ---------------------------------------------------------------- LARP settings

    /// Why `target`'s file must not be written, if it must not.
    pub fn write_blocked(&self, target: Target) -> Option<String> {
        if let Some((_, why)) = self.unreadable.iter().find(|(t, _)| *t == target) {
            return Some(why.clone());
        }
        (target == Target::Controls && !self.controls_exists).then(|| "There is no controls.ini yet. The game writes one when you change a control in its F10 menu.".to_owned())
    }
    fn file(&self, target: Target) -> &KeyValueFile {
        match target {
            Target::Env => &self.env,
            Target::Options => &self.options,
            Target::Controls => &self.controls,
            Target::LinuxEnv => &self.linux_env,
        }
    }
    fn file_mut(&mut self, target: Target) -> &mut KeyValueFile {
        match target {
            Target::Env => &mut self.env,
            Target::Options => &mut self.options,
            Target::Controls => &mut self.controls,
            Target::LinuxEnv => &mut self.linux_env,
        }
    }
    fn save_file(&mut self, target: Target) -> bool {
        if let Some(why) = self.write_blocked(target) {
            self.notify(NoticeKind::Error, why);
            return false;
        }
        let root = self.larp_root();
        let at = self.places();
        let path = match target {
            Target::Env => at.env_file,
            Target::Options => root.join("options.ini"),
            Target::Controls => root.join("controls.ini"),
            Target::LinuxEnv => match at.linux_env {
                Some(path) => path,
                None => return false,
            },
        };
        match self.file(target).save(&path) {
            Ok(()) => true,
            Err(e) => {
                self.notify(
                    NoticeKind::Error,
                    format!("Could not write {}: {e}", path.display()),
                );
                false
            }
        }
    }
    fn save_env(&mut self) {
        self.save_file(Target::Env);
    }
    /// Why a setting cannot be changed on this system, if it cannot: LARP's Linux
    /// start script passes on only some of the switches.
    pub fn setting_unused(&self, setting: &Setting) -> Option<&'static str> {
        (setting.file_on(self.os).is_none() && self.in_game_file(setting).is_none())
            .then_some(settings_schema::NOT_ON_LINUX)
    }
    /// The folder name of the game's profile under the data folder.
    pub fn profile(&self) -> Option<String> {
        gamesettings::profile(&self.game.as_ref()?.exe)
    }
    fn reload_game_settings(&mut self) {
        self.game_settings_read = std::time::Instant::now();
        self.game_settings_version = self.larp_version();
        self.game_settings = self
            .profile()
            .map(|profile| GameSettings::load(self.data_dir().join(profile)));
        self.settings_folders = self
            .game_settings
            .as_ref()
            .map(|g| Folders::of(&self.larp_root(), &g.dir, &self.places().env_file));
    }
    /// What sets a variable in a place the launcher only reads. It wins over F10's file.
    fn find_set_elsewhere(&self) -> Vec<(&'static str, &'static str)> {
        let script = match self.os {
            Os::Windows => std::fs::read(self.larp_root().join("user.ps1"))
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default(),
            Os::Linux => String::new(),
        };
        gamesettings::SHARED
            .iter()
            .map(|s| s.var)
            .chain([recommend::TEXTURE_DETAIL])
            .filter_map(|var| {
                let named = script.lines().any(|l| {
                    let l = l.trim_start();
                    !l.starts_with('#')
                        && l.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .any(|word| word.eq_ignore_ascii_case(var))
                });
                if named {
                    Some((var, "user.ps1"))
                } else if self.os == Os::Linux && self.linux_env.get(var).is_some() {
                    Some((var, "linux.env"))
                } else if self.os == Os::Linux && self.user.get(var).is_some() {
                    Some((var, "the environment the launcher was started in"))
                } else {
                    None
                }
            })
            .collect()
    }
    /// The entry of F10's own files for `setting`, when that is where it belongs.
    /// Without a game folder the files are not known, and the variable is used.
    pub fn in_game_file(&self, setting: &Setting) -> Option<&'static Shared> {
        self.game_settings.as_ref()?;
        Shared::of(setting, self.os, self.game_settings_version.as_deref())
    }
    /// The line for `setting` among the variables, which wins over F10's file and
    /// keeps F10 from changing it. An empty one sets nothing.
    fn variable(&self, setting: &Setting) -> Option<String> {
        if setting.target != Target::Env || setting.file_on(self.os) != Some(Target::Env) {
            return None;
        }
        self.env.get(setting.key).filter(|v| !v.trim().is_empty())
    }
    /// Why a choice for `setting` on this page would not count, if it would not.
    pub fn setting_overruled(&self, setting: &Setting) -> Option<String> {
        self.in_game_file(setting)?;
        let (_, by) = self.set_elsewhere.iter().find(|(k, _)| *k == setting.key)?;
        Some(format!(
            "Set in {by}, which wins over the choice here and in the F10 menu. Take {} out of it to choose here.",
            setting.key
        ))
    }
    /// The switch of the small graphics card profile in the table.
    fn small_card() -> &'static Setting {
        Setting::by_key(gamesettings::SMALL_CARD).expect("a row of the table")
    }
    /// Whether the small graphics card profile is on. A LARP from before it had one
    /// makes nothing of the switch.
    pub fn small_card_on(&self) -> bool {
        let setting = Self::small_card();
        self.in_game_file(setting).is_some() && self.setting_value(setting).as_deref() == Some("1")
    }
    /// The console the game is started as. The profile is Series S; the player's own
    /// choice is kept for when it is off.
    pub fn console_profile(&self) -> ConsoleProfile {
        if self.small_card_on() {
            ConsoleProfile::SeriesS
        } else {
            self.cfg.profile
        }
    }
    /// The card's memory in GB when Home offers the small graphics card profile: the
    /// card is for it, the LARP in use has it, and the player has not decided yet.
    pub fn small_card_offer(&self) -> Option<u64> {
        let setting = Self::small_card();
        if self.cfg.small_card_declined
            || self.running.is_some()
            || !self.larp_installed()
            || self.in_game_file(setting).is_none()
            || self.setting_value(setting).is_some()
        {
            return None;
        }
        self.gpu.small_card_profile_gb()
    }
    pub fn use_small_card(&mut self) {
        self.set_setting(Self::small_card(), Some("1"));
        if self.small_card_on() {
            self.notify(
                NoticeKind::Success,
                "The small graphics card profile is on from the next start. You can switch it off in Settings under Performance, or in the F10 menu under Memory.",
            );
        }
    }
    pub fn decline_small_card(&mut self) {
        self.cfg.small_card_declined = true;
        self.save_cfg();
    }
    /// Why a choice for `setting` waits, while the small graphics card profile holds it.
    /// A variable goes before the profile.
    pub fn setting_held(&self, setting: &Setting) -> Option<&'static str> {
        (gamesettings::HELD_BY_SMALL_CARD.contains(&setting.key)
            && self.variable(setting).is_none()
            && self.small_card_on())
        .then_some("The small graphics card profile sets this while it is on. A choice here counts once it is off.")
    }
    /// The settings that a line among the variables fixes and that could be in F10's
    /// file instead, with the value they have.
    pub fn fixed_by_variables(&self) -> Vec<(&'static Setting, &'static str)> {
        settings_schema::SETTINGS
            .iter()
            .filter_map(|s| {
                let value = self.in_game_file(s)?.listed(&self.variable(s)?)?;
                Some((s, value))
            })
            .collect()
    }
    /// The game holds F10's files in memory while it runs and writes them whole.
    fn game_open(&self) -> bool {
        self.running.is_some() || gamesettings::in_use(&self.larp_root().join("bin/larp.exe"))
    }
    const GAME_OPEN: &'static str = "The game is open. Change this in its F10 menu, or close the game first: while it runs it would write over what the launcher sets.";

    /// Read the variables that an F10 edit may remove, not a cached copy.
    fn read_game_file_env(&self) -> Result<(PathBuf, KeyValueFile), String> {
        if let Some(why) = self.write_blocked(Target::Env) {
            return Err(why);
        }
        let path = self.places().env_file;
        let env = KeyValueFile::load(&path, larp::env_dialect(self.os))
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        Ok((path, env))
    }

    /// Writes `value` to F10's file and takes the variable of the same meaning out.
    /// This is an explicit new choice made by the player, not a migration.
    fn write_game_file(
        &mut self,
        entry: &'static Shared,
        setting: &'static Setting,
        value: Option<&str>,
    ) -> Result<bool, String> {
        let (path, env) = self.read_game_file_env()?;
        self.write_game_file_from_env(entry, setting, value, &path, env)
    }

    /// Moves a variable without changing its value. Read each variable again,
    /// even if the earlier list had another value or the player removed it.
    fn move_game_file_variable(
        &mut self,
        entry: &'static Shared,
        setting: &'static Setting,
    ) -> Result<Option<&'static str>, String> {
        let (path, env) = self.read_game_file_env()?;
        let Some(value) = env
            .get(setting.key)
            .filter(|raw| !raw.trim().is_empty())
            .and_then(|raw| entry.listed(&raw))
        else {
            // There is nothing F10 can represent now; leave the file alone.
            self.env = env;
            return Ok(None);
        };
        self.write_game_file_from_env(entry, setting, Some(value), &path, env)?;
        Ok(Some(value))
    }

    /// The file goes first: when it cannot be written the freshly read
    /// variable still holds the player's choice.
    fn write_game_file_from_env(
        &mut self,
        entry: &'static Shared,
        setting: &'static Setting,
        value: Option<&str>,
        path: &Path,
        mut env: KeyValueFile,
    ) -> Result<bool, String> {
        self.reload_game_settings();
        let Some(files) = &mut self.game_settings else {
            return Err("The game's settings folder is no longer available.".to_owned());
        };
        files.write(entry, value)?;
        let had = env.remove(setting.key);
        if had {
            env.save(path)
                .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        }
        self.env = env;
        Ok(had)
    }
    /// Moves every choice that `fixed_by_variables` names into F10's file.
    pub fn free_for_f10(&mut self) {
        if self.game_open() {
            self.notify(NoticeKind::Error, Self::GAME_OPEN);
            return;
        }
        self.reread_variables();
        if let Some(why) = self.write_blocked(Target::Env) {
            self.notify(NoticeKind::Error, why);
            return;
        }
        let mut moved = Vec::new();
        for (setting, _) in self.fixed_by_variables() {
            let Some(entry) = self.in_game_file(setting) else {
                continue;
            };
            match self.move_game_file_variable(entry, setting) {
                Ok(Some(value)) => moved.push(format!(
                    "{} ({})",
                    setting.label,
                    setting.describe(Some(value))
                )),
                Ok(None) => {}
                Err(e) => {
                    self.notify(NoticeKind::Error, e);
                    break;
                }
            }
        }
        if !moved.is_empty() {
            self.notify(
                NoticeKind::Success,
                format!(
                    "The F10 menu can change these now, and they keep their values: {}.",
                    moved.join(", ")
                ),
            );
        }
    }
    /// The name of the file with the `LARP_*` lines.
    pub fn variables_file(&self) -> &'static str {
        match self.os {
            Os::Windows => "user.env",
            Os::Linux => "launch.ini",
        }
    }
    pub fn setting_value(&self, setting: &Setting) -> Option<String> {
        if let Some(entry) = self.in_game_file(setting) {
            return match self.variable(setting) {
                Some(raw) => Some(entry.listed(&raw).map_or(raw, str::to_owned)),
                None => self.game_settings.as_ref()?.value(entry),
            };
        }
        let target = setting.file_on(self.os)?;
        let value = self.file(target).get(setting.key)?;
        if target != Target::LinuxEnv {
            return Some(value);
        }
        // linux.env holds a folder as larp.exe is given it; the player is shown their own.
        let prefix = self.places().wine_prefix.unwrap_or_default();
        Some(
            larp::wine_to_host(&value, &prefix)
                .map_or(value, |dir| dir.to_string_lossy().into_owned()),
        )
    }
    /// Writes one LARP setting (`None`: remove the line, LARP's default applies). Returns whether it was saved.
    pub fn set_setting(&mut self, setting: &'static Setting, value: Option<&str>) -> bool {
        if let Some(entry) = self.in_game_file(setting) {
            if self.game_open() {
                self.notify(NoticeKind::Error, Self::GAME_OPEN);
                return false;
            }
            return match self.write_game_file(entry, setting, value) {
                Ok(false) => true,
                Ok(true) => {
                    self.notify(
                        NoticeKind::Info,
                        format!(
                            "{} is now kept where the F10 menu keeps it, so F10 can change it too. Its line {} was taken out of {}.",
                            setting.label,
                            setting.key,
                            self.variables_file()
                        ),
                    );
                    true
                }
                Err(e) => {
                    self.notify(NoticeKind::Error, e);
                    false
                }
            };
        }
        let Some(target) = setting.file_on(self.os) else {
            self.notify(
                NoticeKind::Error,
                format!("{}: {}", setting.label, settings_schema::NOT_ON_LINUX),
            );
            return false;
        };
        if target == Target::Env {
            self.reread_variables();
        }
        if let Some(why) = self.write_blocked(target) {
            self.notify(NoticeKind::Error, why);
            return false;
        }
        let stored = value.map(|v| match target {
            Target::LinuxEnv => larp::host_to_wine(v),
            _ => v.to_owned(),
        });
        if stored
            .as_deref()
            .is_some_and(|v| !self.file(target).can_hold(v))
        {
            self.notify(
                NoticeKind::Error,
                format!(
                    "{}: the settings file cannot hold a value with ; or # in it.",
                    setting.label
                ),
            );
            return false;
        }
        match setting.write(self.file_mut(target), stored.as_deref()) {
            Ok(()) => self.save_file(target),
            Err(e) => {
                self.notify(NoticeKind::Error, e);
                false
            }
        }
    }
    pub fn reset_settings(&mut self) {
        if self.game_settings.is_some() && self.game_open() {
            self.notify(NoticeKind::Error, Self::GAME_OPEN);
            return;
        }
        self.reread_variables();
        let mut n = 0;
        // F10's files first. A setting with a line among the variables as well is
        // counted there.
        for setting in settings_schema::SETTINGS {
            let Some(entry) = self.in_game_file(setting) else {
                continue;
            };
            let Some(files) = &mut self.game_settings else {
                continue;
            };
            if files.value(entry).is_none() {
                continue;
            }
            if let Err(e) = files.write(entry, None) {
                self.notify(NoticeKind::Error, e);
                break;
            }
            n += usize::from(self.env.get(setting.key).is_none());
        }
        for target in [Target::Env, Target::Options, Target::Controls] {
            if self.write_blocked(target).is_some() {
                continue;
            }
            let removed = settings_schema::reset(self.file_mut(target), target);
            if removed > 0 {
                n += removed;
                self.save_file(target);
            }
        }
        // The settings Linux keeps in linux.env are in the table under another file.
        if self.os == Os::Linux && self.write_blocked(Target::LinuxEnv).is_none() {
            let mut removed = 0;
            for setting in settings_schema::SETTINGS {
                if setting.file_on(Os::Linux) == Some(Target::LinuxEnv)
                    && self.linux_env.remove(setting.key)
                {
                    removed += 1;
                }
            }
            if removed > 0 {
                n += removed;
                self.save_file(Target::LinuxEnv);
            }
        }
        self.edits.clear();
        self.notify(
            NoticeKind::Success,
            format!("{n} settings are back to LARP's defaults. Your other lines were kept."),
        );
    }
    /// Whether the input presets do anything here: LARP's Linux start script does
    /// not pass their switches on.
    pub fn input_presets_used(&self) -> bool {
        self.os == Os::Windows
    }
    pub fn apply_input_preset(&mut self, preset: larp::InputPreset) {
        if !self.input_presets_used() {
            self.notify(
                NoticeKind::Error,
                format!("Input preset: {}", settings_schema::NOT_ON_LINUX),
            );
            return;
        }
        self.reread_variables();
        preset.apply(&mut self.env);
        self.save_env();
    }

    // ---------------------------------------------------------------- play

    pub fn can_play(&self) -> Result<(), String> {
        if self.running.is_some() {
            return Err("The game is already running.".into());
        }
        if self.sync.starting() {
            return Err("The launcher is looking for newer saves first.".into());
        }
        if self.copies.starting() {
            return Err("The launcher is copying the saves first.".into());
        }
        if self.task.is_some() {
            return Err("Wait for the current job to finish.".into());
        }
        if self.game.is_none() {
            return Err("Choose your game folder first (Settings).".into());
        }
        if !self.larp_installed() {
            return Err("LARP is not installed yet. Open Versions to install it.".into());
        }
        Ok(())
    }

    /// Starts the game; with the save sync on, newer saves are brought in first.
    pub fn play(&mut self) {
        let ready = self.can_play().is_ok();
        // A sync that runs may be replacing the saves right now: `start_game` looks then.
        if ready && self.sync.idle() && self.asks_about_saves() {
            return;
        }
        if self.sync_on() && ready {
            self.sync_before_play();
        } else {
            self.start_game();
        }
    }

    fn start_game(&mut self) {
        if self.can_play().is_ok()
            && self.sync.let_go()
            && (self.asks_about_saves() || self.copy_before_play())
        {
            return;
        }
        self.start_game_now();
    }

    fn start_game_now(&mut self) {
        let result = (|| {
            self.can_play()?;
            // Also with the sync turned off a moment ago.
            if !self.sync.let_go() {
                return Err("The saves are being put in place. Try again in a moment.".into());
            }
            let game = self.game.clone().ok_or("No game folder.")?;
            let root = self.larp_root();
            // A folder holding files of two versions is never started.
            install::recover(&root)?;
            larp::write_game_dir(&root, &game.dir)
                .map_err(|e| format!("Could not write game-dir.txt: {e}"))?;
            let plan = larp::launch_plan(
                &root,
                self.os,
                self.console_profile(),
                self.cfg.keep_intro,
                &game.exe,
            )?;
            self.console.push(format!(
                "[launcher] starting {} as {}",
                self.larp_version().unwrap_or_else(|| "LARP".into()),
                self.console_profile().label()
            ));
            Running::start(&plan, &self.console, self.wake.clone())
        })();
        if let Some(run) = self.report(result, |_| String::new()) {
            self.safe_mode = None;
            if self.cfg.discord_presence {
                let title = if self.cfg.discord_show_title {
                    self.game
                        .as_ref()
                        .map_or(String::new(), |g| g.title.clone())
                } else {
                    "Playing with LARP".to_owned()
                };
                self.presence = discord::Presence::connect(&self.cfg.discord_client_id).ok();
                let console = self.console_profile().label();
                if let Some(p) = &mut self.presence {
                    let _ = p.set(&title, console, run.started_unix);
                }
            }
            self.running = Some(run);
            if self.cfg.while_playing == crate::core::config::WhilePlaying::Minimise {
                self.window = window::WindowForGame::Minimise;
            }
        }
    }

    /// What the launcher's window is to do now, asked once a frame: `Some(true)` be
    /// minimised, `Some(false)` come back. `minimised` is what the system says of it.
    pub fn window_command(&mut self, minimised: bool) -> Option<bool> {
        if self.window == window::WindowForGame::Free {
            return None;
        }
        // The start script can end before the game does. Coming back takes the
        // keyboard, so it waits for the game itself.
        let playing = self.game_open();
        self.window.step(playing, minimised)
    }

    pub fn stop(&mut self) {
        if let Some(run) = &mut self.running {
            run.stop();
            self.console.push("[launcher] stopped by the player");
        }
    }

    /// Tells the player when the run started at `since` is in safe mode. LARP says it
    /// near the top of its log and nowhere else.
    fn look_for_safe_mode(&mut self, since: std::time::SystemTime) {
        if self.safe_mode.is_some() {
            return;
        }
        if let Some(mode) = safemode::of_run(&self.places().play_log, since) {
            self.safe_mode = Some(mode);
            self.notify(NoticeKind::Info, mode.message());
        }
    }

    fn session_ended(&mut self, run: Running, ended: Ended) {
        let seconds = run.started.elapsed().as_secs();
        self.look_for_safe_mode(run.began);
        // STOP leaves the sign of a crash behind, and the next start would ask about it.
        let forgotten =
            ended.stopped && safemode::forget_stopped_run(&self.places().cache, run.began);
        let log = stats::summarize_log_file(&self.places().play_log).unwrap_or_default();
        // A run the player stopped did not fail, whatever code being stopped left.
        let code = if ended.stopped { 0 } else { ended.code };
        let session = Session {
            started_unix: run.started_unix,
            seconds,
            average_fps: log.average_fps,
            lowest_fps: log.lowest_fps,
            profile: self.console_profile().label().to_owned(),
            build: self.larp_version().unwrap_or_default(),
            exit_code: code,
        };
        if self.stats_frozen {
            // The sessions on disk could not be read: this one is counted for now
            // and the file is left as it is.
            self.stats.add(session.clone());
        } else {
            let stats_file = self.dirs.stats_file();
            let _ = self.stats.record(&stats_file, session.clone());
        }
        self.last_session = Some(session);
        self.disk.forget();
        if let Some(mut p) = self.presence.take() {
            let _ = p.clear();
        }
        if ended.stopped {
            self.notify(
                NoticeKind::Info,
                format!(
                    "Stopped after {}.{}",
                    timefmt::span(seconds),
                    if forgotten {
                        " If the game was stuck, Safe mode in Settings starts it without mods and frame generation."
                    } else {
                        ""
                    }
                ),
            );
        } else if let Some(signal) = ended.signal {
            self.game_failed(format!("The game was ended by signal {signal}."), run.began);
        } else if code == 0 {
            self.notify(
                NoticeKind::Info,
                format!("The game closed after {}.", timefmt::span(seconds)),
            );
        } else {
            self.game_failed(format!("The game ended with code {code}."), run.began);
        }
        let data = self.data_dir();
        self.load_achievements(&data);
        // What F10 changed during the run.
        self.reload_game_settings();
        // However the run ended: the saves it made are there.
        self.copy_after_play();
    }

    /// Says how the run started at `since` failed, why by its log, and offers the zip
    /// for a bug report.
    fn game_failed(&mut self, how: String, since: std::time::SystemTime) {
        let reason = endreason::of_run(
            &self.places().play_log,
            since,
            &self.build_line(),
            &logs::Redactor::for_this_pc(&self.cfg.game_dir),
        );
        self.notify_with(
            NoticeKind::Error,
            how,
            reason,
            Some(("Collect logs", Action::CollectLogs)),
        );
    }

    // ---------------------------------------------------------------- releases

    pub fn refresh_releases(&mut self, force: bool) {
        self.ask_for_releases(force, false);
    }

    /// Asks for the version list once, by itself, when there is an installed LARP to
    /// compare it with. A failure goes to the Console and nowhere else.
    pub fn look_for_new_version(&mut self) {
        if self.cfg.onboarded && self.larp_installed() && !self.cfg.sources.is_empty() {
            self.ask_for_releases(false, true);
        }
    }

    fn ask_for_releases(&mut self, force: bool, by_itself: bool) {
        let (tx, wake, net) = (self.tx.clone(), self.wake.clone(), self.net.clone());
        let (sources, cache) = (self.cfg.sources.clone(), self.dirs.release_cache());
        self.releases_note = "Looking for versions...".into();
        std::thread::spawn(move || {
            let answer =
                releases::load_releases(&sources, &cache, &net, timefmt::now_unix(), force);
            let _ = tx.send(Msg::Releases(answer, by_itself));
            wake();
        });
    }

    /// The newest version there is for the installed build, if it is newer than that:
    /// the same line (NVIDIA, AMD, Intel Arc, Linux), and one that Versions offers.
    pub fn newer_version(&self) -> Option<&Release> {
        let list = self.releases.as_ref()?;
        let offered = self.flavors();
        let line = install::read_record(&self.larp_root())
            .and_then(|r| r.flavor)
            .or_else(|| releases::flavor_of(&self.build_line()))
            .or_else(|| (offered.len() == 1).then(|| offered[0]))
            .filter(|line| offered.contains(line))?;
        let installed = self.larp_version()?;
        releases::newer(&list.releases, &installed, line, self.cfg.show_prereleases)
    }

    pub fn offered(&self) -> Vec<Release> {
        self.releases.as_ref().map_or(Vec::new(), |c| {
            releases::offered(&c.releases, &self.flavors(), self.cfg.show_prereleases)
                .into_iter()
                .cloned()
                .collect()
        })
    }

    /// Downloads (resuming), verifies and installs `release`. `full` forces the whole package.
    pub fn install(&mut self, release: Release, flavor: Flavor, full: bool) {
        if self.running.is_some() || self.task.is_some() {
            self.notify(
                NoticeKind::Error,
                "Close the game and wait for other jobs before installing.",
            );
            return;
        }
        let root = self.larp_root();
        let same_flavor = install::read_record(&root).is_some_and(|r| r.flavor == Some(flavor));
        let kind = if !full && same_flavor && release.asset(flavor, Kind::Update).is_some() {
            Kind::Update
        } else {
            Kind::Full
        };
        let Some(asset) = release.asset(flavor, kind).cloned() else {
            self.notify(
                NoticeKind::Error,
                format!("{} has no {} build.", release.tag, flavor.label()),
            );
            return;
        };
        let task = Task {
            label: format!("Installing {}", release.tag),
            done: Default::default(),
            total: Arc::new(AtomicU64::new(asset.size)),
            cancel: Default::default(),
        };
        let (done, total, cancel) = (task.done.clone(), task.total.clone(), task.cancel.clone());
        let (tx, wake, net, os) = (
            self.tx.clone(),
            self.wake.clone(),
            self.net.clone(),
            self.os,
        );
        let downloads = self.dirs.downloads();
        let game_dir = self.game.as_ref().map(|g| g.dir.clone());
        self.task = Some(task);
        std::thread::spawn(move || {
            let progress = |d: u64, t: u64| {
                done.store(d, Ordering::Relaxed);
                total.store(t, Ordering::Relaxed);
                wake();
            };
            let result = (|| {
                let sha256 = releases::expected_sha256(&release, &asset, &net)?;
                let zip = downloads.join(&asset.name);
                download::download(
                    &net, &asset.url, &zip, &sha256, asset.size, &progress, &cancel,
                )?;
                let record = install::InstallRecord {
                    tag: release.tag.clone(),
                    asset: asset.name.clone(),
                    sha256,
                    flavor: Some(flavor),
                    installed_unix: timefmt::now_unix(),
                };
                let report = install::install_zip(&zip, &root, os, record, &progress, &cancel)?;
                if let Some(dir) = &game_dir {
                    let _ = larp::write_game_dir(&root, dir);
                }
                // Keep only the package just installed, for a repair without another download.
                for old in std::fs::read_dir(&downloads)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.path() != zip)
                {
                    let _ = std::fs::remove_file(old.path());
                }
                Ok(format!(
                    "{} is installed ({} files replaced, {} added, {} of yours kept). The checksum matched.",
                    release.tag, report.replaced, report.added, report.kept
                ))
            })();
            let _ = tx.send(Msg::Installed(result));
            wake();
        });
    }

    pub fn rollback(&mut self) {
        if self.running.is_some() {
            self.notify(NoticeKind::Error, "Close the game first.");
            return;
        }
        if self.task.is_some() {
            self.notify(
                NoticeKind::Error,
                "Wait for the current job to finish.",
            );
            return;
        }
        let result = install::rollback(&self.larp_root());
        self.report(result, |prev| {
            format!(
                "Back on {}.",
                prev.as_ref()
                    .map_or("the previous files", |p| p.tag.as_str())
            )
        });
        self.reload_files();
    }

    /// Registers an existing Larp folder instead of downloading one.
    pub fn use_larp_root(&mut self, dir: &str) {
        let path = PathBuf::from(dir.trim().trim_matches('"'));
        if let Err(e) = self.use_larp_root_path(&path, None) {
            self.larp_root_switch_failed(e);
        }
    }

    // ---------------------------------------------------------------- saves, logs, updates

    pub fn backup_saves(&mut self) {
        let result = saves::backup(
            &self.data_dir(),
            &self.dirs.save_backups(),
            &self.backup_label,
            timefmt::now_unix(),
        );
        self.report(result, |p| {
            format!(
                "Saves backed up to {}.",
                p.file_name().unwrap_or_default().to_string_lossy()
            )
        });
        self.reload_backups();
    }

    pub fn restore_saves(&mut self, archive: &Path) {
        if self.running.is_some() {
            self.notify(NoticeKind::Error, "Close the game before restoring saves.");
            return;
        }
        if self.sync_holds_saves() {
            return;
        }
        // The player goes back to this one: it is theirs from now on.
        if archive.parent().is_some_and(|dir| dir == self.dirs.save_backups()) {
            self.keep_copy(&archive.file_name().unwrap_or_default().to_string_lossy());
        }
        let result = saves::restore(
            archive,
            &self.data_dir(),
            &self.dirs.save_backups(),
            timefmt::now_unix(),
        );
        self.report(result, |safety| match safety {
            Some(p) => format!(
                "Saves restored. What was there before is in {}.",
                p.file_name().unwrap_or_default().to_string_lossy()
            ),
            None => "Saves restored.".to_owned(),
        });
        self.reload_backups();
    }

    /// Looks for saves in the folder chosen and asks before anything is copied.
    pub fn look_for_old_saves(&mut self, dir: &str) {
        let Some(profile) = self.profile() else {
            self.notify(
                NoticeKind::Error,
                "Choose your game folder first: LARP names the folder of the saves after the game.",
            );
            return;
        };
        let dir = Path::new(dir.trim().trim_matches('"'));
        match saves::look_in(dir, &profile) {
            Ok(found) => self.confirm = Some(Confirm::BringInSaves(found)),
            Err(e) => self.notify(NoticeKind::Error, e),
        }
    }

    pub fn bring_in_saves(&mut self, found: &saves::Found) {
        if self.game_open() {
            self.notify(
                NoticeKind::Error,
                "Close the game before bringing in saves.",
            );
            return;
        }
        let Some(profile) = self.profile() else {
            return;
        };
        if self.sync_holds_saves() {
            return;
        }
        let result = saves::bring_in(
            &found.folder,
            &self.data_dir(),
            &profile,
            &self.dirs.save_backups(),
            timefmt::now_unix(),
        );
        self.report(result, |safety| {
            let kept = match safety {
                Some(p) => format!(
                    " What was there before is in {}.",
                    p.file_name().unwrap_or_default().to_string_lossy()
                ),
                None => String::new(),
            };
            format!(
                "{} files copied. The next start uses these saves.{kept} The folder they came from was not changed.",
                found.files
            )
        });
        self.reload_backups();
    }

    pub fn collect_logs(&mut self) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let at = self.places();
        let (root, data, out) = (self.larp_root(), at.data.clone(), self.dirs.reports());
        // The launcher's own starts, and what Linux keeps outside the Larp folder.
        let mut extra: Vec<(String, PathBuf)> = vec![(
            "launcher/start.log".to_owned(),
            crate::core::startup::log_file(&self.dirs.root),
        )];
        if self.os == Os::Linux {
            extra.push(("linux/play.log".to_owned(), at.play_log.clone()));
            extra.push(("linux/launch.ini".to_owned(), at.env_file.clone()));
            if let Some(file) = &at.linux_env {
                extra.push(("linux/linux.env".to_owned(), file.clone()));
            }
        }
        let system_info = sysinfo::report(
            &self.sys,
            &self.gpu,
            &self.build_line(),
            self.console_profile().label(),
        );
        let console = self.console.snapshot();
        let redactor = logs::Redactor::for_this_pc(&self.cfg.game_dir);
        let include_dumps = self.cfg.include_dumps_in_reports;
        std::thread::spawn(move || {
            let req = logs::BundleRequest {
                larp_root: &root,
                data_dir: &data,
                extra_files: &extra,
                out_dir: &out,
                system_info: &system_info,
                console_lines: &console,
                include_dumps,
                redactor: &redactor,
                now: timefmt::now_unix(),
            };
            let _ = tx.send(Msg::Report(logs::bundle(&req)));
            wake();
        });
    }

    pub fn check_update(&mut self) {
        if self.cfg.update_url.trim().is_empty() {
            self.notify(NoticeKind::Info, "No update address is set (Settings, Launcher updates), so nothing was checked. The launcher never updates itself.");
            return;
        }
        let (tx, wake, net, url) = (
            self.tx.clone(),
            self.wake.clone(),
            self.net.clone(),
            self.cfg.update_url.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Update(update::check(&net, &url, crate::APP_VERSION)));
            wake();
        });
    }

    /// Hears of a link or folder that was started on but not opened.
    fn open_failed(&self) -> links::Failed {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        Box::new(move |why| {
            let _ = tx.send(Msg::Problem(why));
            wake();
        })
    }
    pub fn open_url(&mut self, url: &str) {
        let result = if self.dry_open {
            links::check_web_url(url).map(|_| self.opened.push(url.to_owned()))
        } else {
            links::open_url(url, self.open_failed())
        };
        self.report(result, |_| String::new());
    }
    pub fn open_power_settings(&mut self) {
        let result = if self.dry_open {
            self.opened.push(links::POWER_SETTINGS_URI.to_owned());
            Ok(())
        } else {
            links::open_power_settings(self.open_failed())
        };
        self.report(result, |_| String::new());
    }
    pub fn open_folder(&mut self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let result = if self.dry_open {
            self.opened.push(dir.to_string_lossy().into_owned());
            Ok(())
        } else {
            links::open_folder(dir, self.open_failed())
        };
        self.report(result, |_| String::new());
    }

    // ---------------------------------------------------------------- per-frame work

    /// Handles finished background work and the running game. Returns true while
    /// something is in flight (the caller then repaints once a second).
    pub fn poll(&mut self) -> bool {
        self.look_for_old_cache();
        self.look_at_disk();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Releases(Ok((cache, fresh)), by_itself) => {
                    self.releases_note = match fresh {
                        Freshness::Cached => format!("List from {} (checked {}).", cache.source, timefmt::date_time(cache.fetched_unix)),
                        Freshness::NotModified => format!("Nothing new at {}.", cache.source),
                        Freshness::Fetched => format!("List updated from {}.", cache.source),
                        Freshness::Stale => format!("Could not reach {}. Showing the list from {}.", cache.source, timefmt::date_time(cache.fetched_unix)),
                    };
                    if by_itself && fresh == Freshness::Stale {
                        self.console.push(format!("[launcher] {}", self.releases_note));
                    }
                    self.releases = Some(cache);
                }
                Msg::Releases(Err(e), by_itself) => {
                    self.releases_note = "No version list could be loaded.".into();
                    if by_itself {
                        self.console
                            .push(format!("[launcher] {} {e}", self.releases_note));
                    } else {
                        self.notify(NoticeKind::Error, e);
                    }
                }
                Msg::Installed(result) => {
                    self.task = None;
                    match result {
                        Err(e) if e == download::CANCELLED => self.notify(NoticeKind::Info, "Cancelled. The part already downloaded is kept and the next try continues from it."),
                        other => {
                            if self.report(other, |m| m.clone()).is_some() {
                                self.cfg.larp_root = self.larp_root().to_string_lossy().into_owned();
                                self.save_cfg();
                            }
                        }
                    }
                    self.reload_files();
                }
                Msg::Carry(done) => self.carry_done(done),
                Msg::Disk(done) => self.disk_done(done),
                Msg::Report(result) => {
                    if let Some(bundle) = self.report(result, |b| format!("Report written: {} ({} files, personal paths replaced). Check it before you share it.", b.path.display(), b.files.len())) {
                        if let Some(dir) = bundle.path.parent() {
                            let dir = dir.to_owned();
                            self.open_folder(&dir);
                        }
                    }
                }
                Msg::Files(done) => self.files_checked(done),
                Msg::Update(result) => {
                    if let Some(info) = self.report(result, |u| match u {
                        Some(u) => format!("Launcher {} is available. Open About to see where to get it.", u.version),
                        None => "This launcher is up to date.".to_owned(),
                    }) {
                        self.update = info;
                    }
                }
                Msg::Folder(pick, Some(dir)) => self.folder_picked(pick, dir),
                Msg::Folder(_, None) => {}
                Msg::ShaderHeap(exe, request, answer) => self.shader_heap_read(exe, request, answer),
                Msg::Problem(why) => self.notify(NoticeKind::Error, why),
            }
        }
        if let Some((started, began)) = self.running.as_ref().map(|r| (r.started, r.began)) {
            // The banner comes within seconds; later looks would only cost reading.
            if started.elapsed().as_secs() < 120 {
                self.look_for_safe_mode(began);
            }
        }
        // While Settings is open it follows what is changed in the F10 menu, and in the
        // player's own file by hand.
        if self.page == Page::Settings
            && self.game_settings_read.elapsed() > std::time::Duration::from_secs(1)
        {
            self.reread_variables();
            self.reload_game_settings();
        }
        if let Some(ended) = self.running.as_mut().and_then(|r| r.poll()) {
            if let Some(run) = self.running.take() {
                self.session_ended(run, ended);
            }
        }
        self.look_at_shader_heap();
        let copying = self.poll_copies();
        let syncing = self.poll_sync();
        self.running.is_some() || self.task.is_some() || copying || syncing
    }

    pub fn folder_picked(&mut self, pick: Pick, dir: String) {
        match pick {
            Pick::Game => {
                self.path_input = dir.clone();
                if self.choose_game_dir(&dir) && !self.cfg.onboarded {
                    self.onboarding_step = 1;
                } else if let Some(e) = self.onboarding_error.clone().filter(|_| self.cfg.onboarded)
                {
                    self.notify(NoticeKind::Error, e);
                }
            }
            Pick::Saves => self.apply_data_dir(larp::DataFolder::Saves, dir),
            Pick::Cache => self.apply_data_dir(larp::DataFolder::Cache, dir),
            Pick::LarpRoot => self.use_larp_root(&dir),
            Pick::Banner => {
                self.cfg.banner = dir;
                self.save_cfg();
            }
            Pick::OldCache => {
                self.carry.input = dir.clone();
                self.look_for_cache_in(&dir);
            }
            Pick::OldSaves => {
                self.old_saves_input = dir.clone();
                self.look_for_old_saves(&dir);
            }
            Pick::SyncFolder => self.choose_sync_folder(&dir),
            Pick::AchievementPack => {
                self.cfg.achievements_pack = dir;
                self.save_cfg();
                self.reload_files();
            }
        }
    }

    // ---------------------------------------------------------------- search

    pub fn search_entries(&self) -> Vec<Entry<Action>> {
        let e = |title: &str, keywords: &str, hint: &str, action: Action| Entry {
            title: title.to_owned(),
            keywords: keywords.to_owned(),
            hint: hint.to_owned(),
            action,
        };
        let mut out = vec![
            if self.running.is_some() {
                e(
                    "Stop the game",
                    "quit close kill end",
                    "Action",
                    Action::Stop,
                )
            } else {
                e("Play", "start launch run game", "Action", Action::Play)
            },
            e("Home", "main start", "Page", Action::Go(Page::Home)),
            e("Mods", "dll asi plugins", "Page", Action::Go(Page::Mods)),
            e(
                "Browse mods",
                "list links find more plugins",
                "Page",
                Action::BrowseMods,
            ),
            e(
                "Achievements",
                "trophies progress",
                "Page",
                Action::Go(Page::Achievements),
            ),
            e(
                "Settings",
                "options preferences configuration",
                "Page",
                Action::Go(Page::Settings),
            ),
            e(
                "Console",
                "log output terminal",
                "Page",
                Action::Go(Page::Console),
            ),
            e(
                "Versions",
                "install update download rollback release build",
                "Page",
                Action::Go(Page::Versions),
            ),
            e(
                "About",
                "credits license version links",
                "Page",
                Action::Go(Page::About),
            ),
            e(
                "Collect logs for a bug report",
                "zip diagnostics play.log crash dump report debug",
                "Action",
                Action::CollectLogs,
            ),
            e(
                "Back up saves",
                "backup save game progress",
                "Action",
                Action::BackupSaves,
            ),
            e(
                "Copy an old shader cache",
                "import pipeline stutter compile transfer migrate update older version",
                "Action",
                Action::CarryCache,
            ),
            e(
                "See and clear disk space",
                "size storage shader cache leftover old driver delete clean free drive full gb",
                "Action",
                Action::DiskSpace,
            ),
            e(
                "Use recommended settings",
                "best preset optimal graphics card performance",
                "Action",
                Action::Recommended,
            ),
            e(
                "Bring in existing saves",
                "import old save copy transfer migrate move connect",
                "Action",
                Action::BringInSaves,
            ),
            e(
                "Sync saves with another PC",
                "cloud save sync upload download onedrive dropbox drive laptop transfer",
                "Action",
                Action::SyncSaves,
            ),
            e(
                "Open saves folder",
                "data save",
                "Folder",
                Action::OpenSaves,
            ),
            e("Open logs folder", "play.log", "Folder", Action::OpenLogs),
            e("Open mods folder", "dll asi", "Folder", Action::OpenMods),
            e(
                "Open Larp folder",
                "install root bin",
                "Folder",
                Action::OpenLarp,
            ),
            e(
                "Open my settings file",
                &format!("{} edit variables own text", self.variables_file()),
                "File",
                Action::OpenVariables,
            ),
            e(
                "Check game files",
                "verify damaged corrupt missing broken rpf crash repair",
                "Action",
                Action::CheckFiles,
            ),
            e(
                "Check for new LARP versions",
                "update release refresh",
                "Action",
                Action::RefreshReleases,
            ),
            e(
                "Switch between light and dark",
                "theme look appearance",
                "Action",
                Action::ToggleTheme,
            ),
            e(
                "Support on Ko-fi",
                "donate coffee tip",
                "Link",
                Action::OpenUrl(crate::KOFI_URL.to_owned()),
            ),
            e(
                "Website",
                "larpcity.xyz guide docs community",
                "Link",
                Action::OpenUrl(crate::WEBSITE_URL.to_owned()),
            ),
        ];
        if !self.cfg.update_url.trim().is_empty() {
            out.push(e(
                "Check for launcher updates",
                "update self",
                "Action",
                Action::CheckUpdates,
            ));
        }
        out.extend(settings_schema::SETTINGS.iter().map(|s| {
            e(
                s.label,
                &format!("{} {} setting", s.key, s.group),
                "Setting",
                Action::Setting(s.key),
            )
        }));
        out
    }

    pub fn run_action(&mut self, action: Action) {
        match action {
            Action::Go(page) => {
                self.page = page;
                if page == Page::Versions && self.releases.is_none() {
                    self.refresh_releases(false);
                }
            }
            Action::Play => self.play(),
            Action::Stop => self.stop(),
            Action::CollectLogs => self.collect_logs(),
            Action::BackupSaves => self.backup_saves(),
            Action::DiskSpace => self.go_to_section(FOLDERS_SECTION),
            Action::BringInSaves => self.go_to_section(SAVES_SECTION),
            Action::SyncSaves => {
                self.go_to_section(SYNC_SECTION);
                if self.sync_on() {
                    self.sync_now();
                }
            }
            Action::OpenSaves => self.open_folder(&self.data_dir()),
            Action::OpenLogs => self.open_folder(&self.places().logs_dir()),
            Action::OpenMods => self.open_folder(&self.larp_root().join("mods")),
            Action::BrowseMods => {
                self.page = Page::Mods;
                self.mods_tab = ModsTab::Browse;
            }
            Action::CarryCache => {
                self.page = Page::Settings;
                self.jump_to = Some(FOLDERS_SECTION);
                self.jump_asked = std::time::Instant::now();
                self.section_pick = Some(FOLDERS_SECTION);
            }
            Action::OpenLarp => self.open_folder(&self.larp_root()),
            Action::OpenVariables => self.open_variables_file(),
            Action::CheckFiles => {
                self.page = Page::Settings;
                self.jump_to = Some(FOLDERS_SECTION);
                self.jump_asked = std::time::Instant::now();
                self.section_pick = Some(FOLDERS_SECTION);
                self.check_files(larp_archives::Mode::Quick);
            }
            Action::CheckUpdates => self.check_update(),
            Action::RefreshReleases => {
                self.page = Page::Versions;
                self.refresh_releases(true);
            }
            Action::ToggleTheme => {
                self.cfg.theme = if self.cfg.theme == Theme::Dark {
                    Theme::Light
                } else {
                    Theme::Dark
                };
                self.save_cfg();
            }
            Action::OpenUrl(url) => self.open_url(&url),
            Action::Recommended => {
                self.page = Page::Settings;
                self.review_recommended();
            }
            Action::Setting(key) => {
                self.page = Page::Settings;
                self.scroll_to = Some(key);
                self.scroll_asked = std::time::Instant::now();
            }
        }
    }

    /// Opens Settings at one of its sections.
    pub fn go_to_section(&mut self, section: &'static str) {
        self.page = Page::Settings;
        self.jump_to = Some(section);
        self.jump_asked = std::time::Instant::now();
        self.section_pick = Some(section);
    }

    pub fn confirmed(&mut self, what: Confirm) {
        match what {
            Confirm::RestoreSaves(path) => self.restore_saves(&path),
            Confirm::CarryCache(plan) => self.carry_cache(plan),
            Confirm::ClearLeftovers(_) => self.clear_leftovers(),
            Confirm::BringInSaves(found) => self.bring_in_saves(&found),
            Confirm::Rollback => self.rollback(),
            Confirm::ResetSettings => self.reset_settings(),
            Confirm::PutSettingsBack => self.put_settings_back(),
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // The game keeps running when the launcher closes; only the presence is cleared.
        if let Some(mut p) = self.presence.take() {
            let _ = p.clear();
        }
        self.copies_closing();
        self.sync_closing();
    }
}

/// The system's folder dialog. `Ok(None)`: cancelled. `Err`: there is no dialog to
/// show, and why (the text field always works).
#[cfg(windows)]
fn pick_folder_dialog() -> Result<Option<String>, String> {
    Ok(rfd::FileDialog::new()
        .pick_folder()
        .map(|p| p.to_string_lossy().into_owned()))
}

#[cfg(windows)]
fn pick_picture_dialog(start: &str) -> Result<Option<String>, String> {
    let mut dialog = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]);
    if Path::new(start).is_dir() {
        dialog = dialog.set_directory(start);
    }
    Ok(dialog.pick_file().map(|p| p.to_string_lossy().into_owned()))
}

#[cfg(not(windows))]
fn pick_picture_dialog(start: &str) -> Result<Option<String>, String> {
    links::desktop_picture_dialog(Path::new(start))
}

#[cfg(not(windows))]
fn pick_folder_dialog() -> Result<Option<String>, String> {
    links::desktop_folder_dialog()
}
