// SPDX-License-Identifier: GPL-3.0-or-later
//! The `Larp` folder and how the game is started from it. The launch contract is
//! the packaged launchers' own, as worked out in Hi_Voltag3's launcher:
//! Windows `cmd /D /S /C call <root>\series-x.cmd`, Linux `bash linux/run.sh <exe>`.
//! Windows settings go to `user.env` because the packaged launchers clear inherited
//! `LARP_*` variables; Linux settings go to `launch.ini`, and folders to `linux.env`.
//!
//! Where the player's files are is worked out in one place, `places`: beside the
//! program on Windows, and on Linux by the rules of `linux/run.sh`.

use super::Os;
use super::config::ConsoleProfile;
use super::inifile::{Dialect, KeyValueFile, shell_assignments};
use super::userenv::UserEnv;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Files that mark the package root inside a release zip.
pub fn package_markers(os: Os) -> &'static [&'static str] {
    match os {
        Os::Windows => &["bin/larp.exe"],
        Os::Linux => &["linux/run.sh"],
    }
}

pub fn is_root(dir: &Path, os: Os) -> bool {
    package_markers(os).iter().any(|m| dir.join(m).is_file())
}

/// The first line of BUILD.txt, e.g. `LarpCity v1.4-rc.2 - Windows NVIDIA (UPDATE)`.
pub fn build_line(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("BUILD.txt")).ok()?;
    text.lines()
        .next()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
}

/// `v1.4-rc.2` out of a build line.
pub fn version_of(build_line: &str) -> Option<&str> {
    build_line
        .split_whitespace()
        .find(|w| w.len() > 1 && w.starts_with('v') && w.as_bytes()[1].is_ascii_digit())
}

/// Writes `game-dir.txt` the way the packaged folder picker does: UTF-8 without a
/// BOM, the folder without a trailing separator, one CRLF.
pub fn write_game_dir(root: &Path, game_dir: &Path) -> std::io::Result<()> {
    let text = game_dir.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    // Through a file beside it, so a write that fails leaves the old one whole.
    let tmp = root.join("game-dir.launcher-tmp");
    std::fs::write(&tmp, format!("{trimmed}\r\n"))
        .and_then(|_| std::fs::rename(&tmp, root.join("game-dir.txt")))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

pub fn read_game_dir(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join("game-dir.txt")).ok()?;
    let line = text
        .trim_start_matches('\u{feff}')
        .lines()
        .next()?
        .trim()
        .trim_matches('"');
    (!line.is_empty()).then(|| PathBuf::from(line))
}

/// How the file of `LARP_*` switches is written on `os`.
pub fn env_dialect(os: Os) -> Dialect {
    match os {
        Os::Windows => Dialect::Env,
        Os::Linux => Dialect::LaunchIni,
    }
}

/// Where LARP keeps what belongs to the player, for one Larp folder. On Windows
/// that is the Larp folder itself. On Linux `linux/run.sh` keeps all of it outside
/// the folder, and this follows its rules (`larp_load_dirs` in `linux/common.sh`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// The file the launcher writes `LARP_*` switches to: `user.env`, on Linux the
    /// player's own `launch.ini`.
    pub env_file: PathBuf,
    /// Linux: `linux.env`, the shell file that names folders.
    pub linux_env: Option<PathBuf>,
    /// Saves: one folder for each profile.
    pub data: PathBuf,
    /// Compiled shaders and the like.
    pub cache: PathBuf,
    /// The log of the last run.
    pub play_log: PathBuf,
    /// The third folder LARP's loader reads mods from, where it is known.
    pub profile_mods: Option<PathBuf>,
    /// Linux: the Proton prefix larp.exe runs in.
    pub wine_prefix: Option<PathBuf>,
}

impl Places {
    /// The folder the play log is in.
    pub fn logs_dir(&self) -> PathBuf {
        self.play_log
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_owned)
    }
}

/// The player's files for the Larp folder `root`, looked up through `user`.
pub fn places(root: &Path, os: Os, user: &UserEnv) -> Places {
    match os {
        Os::Windows => {
            let env_file = root.join("user.env");
            let file = KeyValueFile::load(&env_file, Dialect::Env).ok();
            let folder = |key: &str| {
                file.as_ref()
                    .and_then(|f| f.get(key))
                    .filter(|v| !v.trim().is_empty())
                    // LARP starts in its own folder, so a relative one counts from there.
                    .map(|v| root.join(v))
            };
            Places {
                data: folder("LARP_DATA_DIR").unwrap_or_else(|| root.join("data")),
                cache: folder("LARP_CACHE_DIR").unwrap_or_else(|| root.join("cache")),
                play_log: root.join("logs").join("play.log"),
                profile_mods: user
                    .path("LOCALAPPDATA")
                    .map(|local| local.join("larp").join("mods")),
                linux_env: None,
                wine_prefix: None,
                env_file,
            }
        }
        Os::Linux => linux_places(root, user),
    }
}

fn linux_places(root: &Path, user: &UserEnv) -> Places {
    // With no home at all (a broken session) everything falls back to the Larp folder.
    let home = user.path("HOME").unwrap_or_else(|| root.to_owned());
    let config = user
        .path("XDG_CONFIG_HOME")
        .unwrap_or_else(|| home.join(".config"));
    // LARP_LINUX_CONFIG=/dev/null tells run.sh to read no configuration at all; the
    // launcher's files then stay in the usual place.
    let linux_env = user
        .path("LARP_LINUX_CONFIG")
        .filter(|p| p != Path::new("/dev/null"))
        .unwrap_or_else(|| config.join("larp").join("linux.env"));
    let env_file = linux_env
        .parent()
        .unwrap_or(config.as_path())
        .join("launch.ini");
    // linux.env is a shell file: it is read for plain assignments and never run.
    let text = std::fs::read_to_string(&linux_env).unwrap_or_default();
    let in_file = shell_assignments(&text, &|name| user.get(name));
    // run.sh keeps the LARP_* variables and the prefix it was started with over what
    // linux.env says. For the rest, as the XDG folders, linux.env is what counts.
    let var = |name: &str| {
        let started_with = || user.get(name);
        let file = || in_file.get(name).cloned();
        if name.starts_with("LARP_") || name == "WINEPREFIX" {
            started_with().or_else(file)
        } else {
            file().or_else(started_with)
        }
        .filter(|v| !v.is_empty())
    };
    let folder = |name: &str| var(name).map(PathBuf::from);
    let larp_home = folder("LARP_HOME");
    let data_root = folder("LARP_LINUX_DATA")
        .or_else(|| larp_home.clone())
        .unwrap_or_else(|| {
            folder("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local").join("share"))
                .join("larp")
        });
    let cache_root = folder("LARP_LINUX_CACHE")
        .or_else(|| larp_home.map(|h| h.join("cache")))
        .unwrap_or_else(|| {
            folder("XDG_CACHE_HOME")
                .unwrap_or_else(|| home.join(".cache"))
                .join("larp")
        });
    let prefix = folder("WINEPREFIX").unwrap_or_else(|| data_root.join("pfx"));
    // These two are given to larp.exe, so they are paths as Wine sees them.
    let on_host = |name: &str| var(name).and_then(|v| wine_to_host(&v, &prefix));
    // The profile of the user Proton runs larp.exe as, inside the prefix.
    let profile_mods = ["pfx", "drive_c", "users", "steamuser", "AppData", "Local"]
        .iter()
        .fold(prefix.clone(), |dir, part| dir.join(part))
        .join("larp")
        .join("mods");
    Places {
        data: on_host("LARP_DATA_DIR").unwrap_or_else(|| data_root.join("data")),
        cache: on_host("LARP_CACHE_DIR").unwrap_or(cache_root),
        play_log: folder("LARP_LINUX_LOG").unwrap_or_else(|| data_root.join("play.log")),
        profile_mods: Some(profile_mods),
        linux_env: Some(linux_env),
        wine_prefix: Some(prefix),
        env_file,
    }
}

/// A folder of this system the way larp.exe is given it under Proton, which maps
/// `Z:` to `/`: `/home/me/saves` becomes `Z:\home\me\saves`. A path that already
/// names a drive is kept.
pub fn host_to_wine(path: &str) -> String {
    let path = path.trim();
    if path.starts_with('/') {
        format!("Z:{}", path.replace('/', "\\"))
    } else {
        path.to_owned()
    }
}

/// The folder on this system behind a path as larp.exe is given it, by the drive
/// links of the Proton prefix. Before the prefix exists `Z:` is taken to be `/`, as
/// `run.sh` takes it.
pub fn wine_to_host(path: &str, prefix: &Path) -> Option<PathBuf> {
    let path = path.trim().trim_matches('"').trim();
    if path.starts_with('/') {
        return Some(PathBuf::from(path));
    }
    let bytes = path.as_bytes();
    let drive_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !drive_path {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let tail = path[3..].replace('\\', "/");
    let devices = [
        prefix.join("pfx").join("dosdevices"),
        prefix.join("dosdevices"),
    ]
    .into_iter()
    .find(|dir| dir.is_dir());
    let root = match devices {
        // Where the link leads, so the player is shown /home/me/saves and not a
        // path through the prefix.
        Some(devices) => std::fs::canonicalize(devices.join(format!("{drive}:"))).ok()?,
        None if drive == 'z' => PathBuf::from("/"),
        None => return None,
    };
    Some(root.join(tail))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPreset {
    /// LARP follows the device used last.
    Auto,
    KeyboardMouse,
    GamepadXbox,
    GamepadPlayStation,
}

type Switches = &'static [(&'static str, Option<&'static str>)];

impl InputPreset {
    pub const ALL: [InputPreset; 4] = [
        InputPreset::Auto,
        InputPreset::KeyboardMouse,
        InputPreset::GamepadXbox,
        InputPreset::GamepadPlayStation,
    ];
    pub fn label(self) -> &'static str {
        match self {
            InputPreset::Auto => "Automatic",
            InputPreset::KeyboardMouse => "Keyboard and mouse",
            InputPreset::GamepadXbox => "Gamepad, Xbox prompts",
            InputPreset::GamepadPlayStation => "Gamepad, PlayStation prompts",
        }
    }
    /// The switches the matching packaged `.bat` launcher sets (docs/launchers).
    pub fn switches(self) -> Switches {
        match self {
            InputPreset::Auto => &[
                ("LARP_CONTROLS", None),
                ("LARP_PROMPTS", None),
                ("LARP_MOUSE_CAMERA", None),
                ("LARP_KEYBOARD_DRIVING", None),
                ("LARP_VEHICLE_AUTO_CENTER", None),
                ("LARP_DS_TRIGGERS", None),
            ],
            InputPreset::KeyboardMouse => &[
                ("LARP_CONTROLS", Some("mnk")),
                ("LARP_PROMPTS", Some("keys")),
                ("LARP_MOUSE_CAMERA", Some("direct")),
                ("LARP_KEYBOARD_DRIVING", Some("1")),
                ("LARP_VEHICLE_AUTO_CENTER", Some("0")),
                ("LARP_DS_TRIGGERS", None),
            ],
            InputPreset::GamepadXbox => &[
                ("LARP_CONTROLS", Some("pad")),
                ("LARP_PROMPTS", Some("xbox")),
                ("LARP_MOUSE_CAMERA", None),
                ("LARP_KEYBOARD_DRIVING", None),
                ("LARP_VEHICLE_AUTO_CENTER", None),
                ("LARP_DS_TRIGGERS", None),
            ],
            InputPreset::GamepadPlayStation => &[
                ("LARP_CONTROLS", Some("pad")),
                ("LARP_PROMPTS", Some("playstation")),
                ("LARP_MOUSE_CAMERA", None),
                ("LARP_KEYBOARD_DRIVING", None),
                ("LARP_VEHICLE_AUTO_CENTER", None),
                ("LARP_DS_TRIGGERS", Some("1")),
            ],
        }
    }
    pub fn apply(self, file: &mut KeyValueFile) {
        for (key, value) in self.switches() {
            file.set_or_remove(key, *value);
        }
    }
    /// Which preset the file currently amounts to, if any.
    pub fn detect(file: &KeyValueFile) -> Option<InputPreset> {
        Self::ALL.into_iter().find(|p| {
            p.switches()
                .iter()
                .all(|(k, v)| file.get(k).as_deref() == *v)
        })
    }
}

/// The two independently edited user folders. Changing one must not clear
/// a pre-existing, manually configured value of the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataFolder {
    Saves,
    Cache,
}

impl DataFolder {
    pub fn key(self) -> &'static str {
        match self {
            Self::Saves => "LARP_DATA_DIR",
            Self::Cache => "LARP_CACHE_DIR",
        }
    }
}

/// Points LARP at one selected folder (`None` or blank: back to its default).
pub fn set_data_dir(file: &mut KeyValueFile, folder: DataFolder, value: Option<&str>) {
    file.set_or_remove(folder.key(), value.filter(|s| !s.trim().is_empty()));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// The command that starts the game. Nothing is passed through the environment.
pub fn launch_plan(
    root: &Path,
    os: Os,
    profile: ConsoleProfile,
    keep_intro: bool,
    game_exe: &Path,
) -> Result<LaunchPlan, String> {
    let missing = |script: &Path| {
        format!(
            "{} is missing from the Larp folder. Install or repair LARP first.",
            script.display()
        )
    };
    match os {
        Os::Windows => {
            let script = root.join(match profile {
                ConsoleProfile::SeriesX => "series-x.cmd",
                ConsoleProfile::SeriesS => "series-s.cmd",
            });
            if !script.is_file() {
                return Err(missing(&script));
            }
            // Separate arguments: Rust quotes each one, so cmd never sees a hand-built string.
            let mut args: Vec<String> = ["/D", "/S", "/C", "call"].map(String::from).to_vec();
            args.push(script.to_string_lossy().into_owned());
            if keep_intro {
                args.push("-Intro".into());
            }
            Ok(LaunchPlan {
                program: std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into()),
                args,
                cwd: root.to_owned(),
            })
        }
        Os::Linux => {
            let script = root.join("linux").join("run.sh");
            if !script.is_file() {
                return Err(missing(&script));
            }
            // What follows the first `--` is larp's own: run.sh hands it on as it
            // is, so an option run.sh gains later cannot take these words. The
            // console is always named, as the Windows launchers name it by their
            // file; left out, larp would go by the choice in its own menu.
            let console = match profile {
                ConsoleProfile::SeriesX => "series-x",
                ConsoleProfile::SeriesS => "series-s",
            };
            let mut args = vec![
                script.to_string_lossy().into_owned(),
                game_exe.to_string_lossy().into_owned(),
                "--".to_owned(),
                "--console".to_owned(),
                console.to_owned(),
            ];
            if !keep_intro {
                // After larp's own `--` come the game's arguments. This one is what
                // the Windows launchers pass unless they are asked to keep the intro.
                args.extend(["--".to_owned(), "-skipToIIS".to_owned()]);
            }
            Ok(LaunchPlan {
                program: "bash".into(),
                args,
                cwd: root.to_owned(),
            })
        }
    }
}

/// Lines the game's launcher printed, newest last, capped.
#[derive(Clone, Default)]
pub struct ConsoleBuffer(Arc<Mutex<VecDeque<String>>>);

impl ConsoleBuffer {
    pub const CAP: usize = 4000;
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn push(&self, line: impl Into<String>) {
        let mut q = self.lock();
        if q.len() >= Self::CAP {
            q.pop_front();
        }
        q.push_back(line.into());
    }
    pub fn snapshot(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }
    /// Copies only the requested rows. Clamp against the length under the lock:
    /// the producer may have appended or the buffer may have been cleared
    /// since the caller measured it. Reversed ranges are empty.
    pub fn snapshot_range(&self, range: std::ops::Range<usize>) -> Vec<String> {
        let q = self.lock();
        let end = range.end.min(q.len());
        let start = range.start.min(end);
        q.range(start..end).cloned().collect()
    }
    pub fn len(&self) -> usize {
        self.lock().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn clear(&self) {
        self.lock().clear();
    }
}

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A running game: the process the launcher started and everything it started in turn.
pub struct Running {
    child: Child,
    pub started: std::time::Instant,
    pub started_unix: u64,
    /// By the clock that dates files, from before the process began: a file it wrote is
    /// not older. In full, as a run before it may have ended in the same second.
    pub began: std::time::SystemTime,
    /// The player pressed Stop.
    stopped: bool,
    ended: Option<Ended>,
    #[cfg(windows)]
    job: isize,
    #[cfg(windows)]
    console: ConsoleBuffer,
    #[cfg(windows)]
    job_query_failed_at: Option<std::time::Instant>,
    #[cfg(windows)]
    job_termination_requested_at: Option<std::time::Instant>,
    #[cfg(windows)]
    job_query_error_logged: bool,
    #[cfg(windows)]
    job_query_retry_at: Option<std::time::Instant>,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// The exit code, or -1 where there is none.
    pub code: i32,
    /// Unix: the signal that ended it.
    pub signal: Option<i32>,
    /// The player pressed Stop, so whatever the code says this was not a crash.
    pub stopped: bool,
}

/// What `stop_group` does to the process group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    /// Nothing: only asks whether any process of the group is still there.
    Check,
    /// Asks every process to end.
    Term,
    /// Ends every process at once.
    Kill,
}

/// How long a group is given to end by itself after being asked.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

#[cfg(windows)]
const JOB_QUERY_BACKOFF_AFTER: Duration = Duration::from_secs(2);
#[cfg(windows)]
const JOB_TERMINATION_GRACE: Duration = Duration::from_secs(5);
#[cfg(windows)]
const JOB_QUERY_RETRY_INTERVAL: Duration = Duration::from_millis(250);
#[cfg(windows)]
const JOB_QUERY_SLOW_RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(windows)]
fn job_query_retry_interval(failed_at: std::time::Instant, now: std::time::Instant) -> Duration {
    if now.duration_since(failed_at) < JOB_QUERY_BACKOFF_AFTER {
        JOB_QUERY_RETRY_INTERVAL
    } else {
        JOB_QUERY_SLOW_RETRY_INTERVAL
    }
}

/// Ends a process group the polite way first. It is asked to end, so that LARP's
/// start script can tidy up after itself (its temporary file, the log follower, the
/// screen-saver block); it is given `grace` for every process to go; whatever is
/// left then is killed, so a process that ignores being asked does not stay.
/// `signal` sends one signal to the group and says whether there was anything to
/// send it to. Returns whether anything had to be killed.
pub fn stop_group(
    signal: &dyn Fn(StopSignal) -> bool,
    grace: Duration,
    step: Duration,
    sleep: &dyn Fn(Duration),
) -> bool {
    if !signal(StopSignal::Term) {
        return false;
    }
    let mut waited = Duration::ZERO;
    while waited < grace {
        sleep(step);
        waited += step;
        if !signal(StopSignal::Check) {
            return false;
        }
    }
    signal(StopSignal::Kill)
}

fn pump(stream: impl Read + Send + 'static, out: ConsoleBuffer, wake: Wake) {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).split(b'\n').map_while(Result::ok) {
            out.push(String::from_utf8_lossy(&line).trim_end().to_owned());
            wake();
        }
    });
}

impl Running {
    /// Starts `plan` with its output going to `console`. `wake` is called when a line arrives.
    pub fn start(
        plan: &LaunchPlan,
        console: &ConsoleBuffer,
        wake: Wake,
    ) -> Result<Running, String> {
        let mut cmd = Command::new(&plan.program);
        cmd.args(&plan.args)
            .current_dir(&plan.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0); // Its own group, so Stop reaches what it starts.
        }
        let began = std::time::SystemTime::now();
        let failed = |e| format!("Could not start {}: {e}", plan.program);
        #[cfg(windows)]
        let (mut child, job, start_warning) = win::spawn(&mut cmd, win::job_for).map_err(failed)?;
        #[cfg(windows)]
        if let Some(warning) = start_warning {
            console.push(warning);
            wake();
        }
        #[cfg(not(windows))]
        let mut child = cmd.spawn().map_err(failed)?;
        if let Some(s) = child.stdout.take() {
            pump(s, console.clone(), wake.clone());
        }
        if let Some(s) = child.stderr.take() {
            pump(s, console.clone(), wake);
        }
        Ok(Running {
            child,
            started: std::time::Instant::now(),
            started_unix: super::timefmt::now_unix(),
            began,
            stopped: false,
            ended: None,
            #[cfg(windows)]
            job,
            #[cfg(windows)]
            console: console.clone(),
            #[cfg(windows)]
            job_query_failed_at: None,
            #[cfg(windows)]
            job_termination_requested_at: None,
            #[cfg(windows)]
            job_query_error_logged: false,
            #[cfg(windows)]
            job_query_retry_at: None,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The run ends when its root process and, on Windows, its job have ended.
    pub fn poll(&mut self) -> Option<Ended> {
        if self.ended.is_none() {
            let status = match self.child.try_wait() {
                Ok(Some(status)) => Some(status),
                Ok(None) => return None,
                Err(_) => None,
            };
            #[cfg(unix)]
            let signal = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s));
            #[cfg(not(unix))]
            let signal = None;
            self.ended = Some(Ended {
                code: status.and_then(|s| s.code()).unwrap_or(-1),
                signal,
                stopped: self.stopped,
            });
        }
        #[cfg(windows)]
        if self.job != 0 {
            let now = std::time::Instant::now();
            if self
                .job_query_retry_at
                .is_some_and(|retry_at| now < retry_at)
            {
                return None;
            }
            match win::active_processes(self.job) {
                Ok(0) => {
                    self.job_query_failed_at = None;
                    self.job_termination_requested_at = None;
                    self.job_query_error_logged = false;
                    self.job_query_retry_at = None;
                }
                Ok(active) => {
                    self.job_query_failed_at = None;
                    self.job_query_error_logged = false;
                    self.job_query_retry_at = None;
                    if self.stopped {
                        if let Some(terminated_at) = self.job_termination_requested_at {
                            if now.duration_since(terminated_at) >= JOB_TERMINATION_GRACE {
                                self.console.push(format!(
                                    "Windows game job still has {active} active process(es) after termination; retrying termination."
                                ));
                                if let Err(error) = win::terminate(self.job) {
                                    self.console.push(format!(
                                        "Could not terminate remaining game processes: {error}. Press Stop to retry."
                                    ));
                                }
                                self.job_termination_requested_at = Some(now);
                            }
                        }
                    }
                    return None;
                }
                Err(error) => {
                    let failed_at = *self.job_query_failed_at.get_or_insert(now);
                    if !self.job_query_error_logged {
                        self.console.push(format!(
                            "Could not query the Windows game job: {error}; game state is unknown. The launcher remains locked to prevent duplicate launches; press Stop to attempt termination."
                        ));
                        self.job_query_error_logged = true;
                    }
                    self.job_query_retry_at = Some(now + job_query_retry_interval(failed_at, now));
                    return None;
                }
            }
        }
        self.ended.take()
    }

    /// Stops the process tree the launcher started, and nothing else. On Windows
    /// the tree is gone when this returns. On Linux it is asked to end and given
    /// `STOP_GRACE`, on a thread of its own so the window stays live; `poll` says
    /// when the Windows job has emptied, or the Linux start script has ended.
    pub fn stop(&mut self) {
        self.stopped = true;
        if let Some(ended) = &mut self.ended {
            ended.stopped = true;
        }
        #[cfg(windows)]
        {
            // No wait for the end here: a program that is ended while it starts another
            // can take minutes to go, and the window would stand still. `poll` sees it.
            {
                let now = std::time::Instant::now();
                if let Err(error) = win::terminate(self.job) {
                    self.console
                        .push(format!("Could not terminate Windows game job: {error}"));
                }
                self.job_termination_requested_at = Some(now);
                self.job_query_retry_at = None;
            }
            let _ = self.child.kill();
        }
        #[cfg(unix)]
        {
            let group = self.child.id() as i32;
            let signal = move |what: StopSignal| {
                let number = match what {
                    StopSignal::Check => 0,
                    StopSignal::Term => libc::SIGTERM,
                    StopSignal::Kill => libc::SIGKILL,
                };
                // SAFETY: signals only the process group created for this child in `start`.
                unsafe { libc::kill(-group, number) == 0 }
            };
            std::thread::spawn(move || {
                stop_group(
                    &signal,
                    STOP_GRACE,
                    Duration::from_millis(100),
                    &std::thread::sleep,
                );
            });
        }
    }
}

#[cfg(windows)]
impl Drop for Running {
    fn drop(&mut self) {
        win::close(self.job);
    }
}

#[cfg(windows)]
mod win {
    use std::io;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JobObjectBasicAccountingInformation, QueryInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// Starts `cmd` in a job of its own, which every program it starts is in too. It
    /// waits before its first instruction until it is in the job: a program started
    /// earlier would be outside. Without its job it does not run at all: Stop would not
    /// reach the game, and nothing would say when it ends. `job_for` is [`job_for`]
    /// outside the tests.
    pub fn spawn(
        cmd: &mut Command,
        job_for: impl FnOnce(&Child) -> io::Result<isize>,
    ) -> io::Result<(Child, isize, Option<String>)> {
        spawn_with(cmd, job_for, |child| resume(child.id()), terminate)
    }

    pub(super) fn spawn_with(
        cmd: &mut Command,
        job_for: impl FnOnce(&Child) -> io::Result<isize>,
        resume: impl FnOnce(&mut Child) -> io::Result<Option<io::Error>>,
        terminate: impl FnOnce(isize) -> io::Result<()>,
    ) -> io::Result<(Child, isize, Option<String>)> {
        use std::os::windows::process::CommandExt;
        // No console window; the game opens its own.
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = cmd.spawn()?;
        let end = |mut child: Child, e| {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        };
        let job = match job_for(&child) {
            Ok(job) => job,
            Err(e) => return end(child, e),
        };
        // A thread resumed before a later failure may already have started a
        // descendant. Retain the job until poll confirms it is empty, even
        // when requesting termination succeeds; a failed request leaves Stop
        // available rather than reporting a failed launch with no live handle.
        let warning = match resume(&mut child) {
            Ok(passed) => passed.map(|error| format!(
                "One thread in the start script could not be woken: {error}. It is most likely one that a security program added. If the game does not start, press Stop."
            )),
            Err(error) => Some(match terminate(job) {
                Ok(()) => format!("Could not resume the start script: {error}. Ending the incomplete game job."),
                Err(cleanup) => format!("Could not resume the start script: {error}. Could not end the incomplete game job: {cleanup}. Press Stop to retry."),
            }),
        };
        Ok((child, job, warning))
    }

    /// Lets a process that was started suspended run. Security software can have put a
    /// thread of its own into it by then, and the list does not say which is the
    /// program's: all of them are resumed, which does nothing to one that runs. Gives
    /// the error of one that was passed over, see [`resumed`].
    pub fn resume(pid: u32) -> io::Result<Option<io::Error>> {
        let mut ids = Vec::new();
        // SAFETY: a snapshot read with an entry of the right size; its handle is
        // checked and closed once.
        unsafe {
            let threads = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if threads == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(threads, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    ids.push(entry.th32ThreadID);
                }
                more = Thread32Next(threads, &mut entry) != 0;
            }
            CloseHandle(threads);
        }
        resumed(ids.into_iter().map(resume_thread))
    }

    /// Whether a process that was held back runs, from what [`resume_thread`] gave for
    /// each of its threads. The program's own thread was held back, and one that another
    /// program put there runs as a rule: so waking one that ran already is no sign of a
    /// start where another failed. Where a held-back one was woken, the first error is
    /// given for the player to see, as it is not known for certain whose thread that was.
    pub(super) fn resumed(
        threads: impl Iterator<Item = io::Result<Option<u32>>>,
    ) -> io::Result<Option<io::Error>> {
        let (mut woken, mut ran, mut failed) = (false, false, None);
        for thread in threads {
            match thread {
                Ok(Some(0)) => ran = true,
                Ok(Some(_)) => woken = true,
                Ok(None) => {}
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        // All that are left run: somebody else has woken them.
        if woken || (ran && failed.is_none()) {
            return Ok(failed);
        }
        Err(failed.unwrap_or_else(|| io::Error::other("its thread was not found")))
    }

    /// How many times the thread was held back before, 0 for one that ran. `None`: it
    /// has ended since it was listed.
    fn resume_thread(id: u32) -> io::Result<Option<u32>> {
        // SAFETY: the handle is checked, used here only and closed once.
        unsafe {
            let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, id);
            if thread.is_null() {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(code) if code == ERROR_INVALID_PARAMETER as i32 => Ok(None),
                    _ => Err(error),
                };
            }
            let done = match ResumeThread(thread) {
                u32::MAX => Err(io::Error::last_os_error()),
                held => Ok(Some(held)),
            };
            CloseHandle(thread);
            done
        }
    }

    /// A job object holding the child; processes it starts join the job on their own.
    pub fn job_for(child: &Child) -> io::Result<isize> {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the child handle is valid for the life of `child`; the job handle is owned by the caller.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            if AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0 {
                let error = io::Error::last_os_error();
                CloseHandle(job);
                return Err(error);
            }
            Ok(job as isize)
        }
    }
    /// Active descendants keep the launch session alive after its script exits.
    pub fn active_processes(job: isize) -> io::Result<u32> {
        if job == 0 {
            return Ok(0);
        }
        // SAFETY: this accounting structure contains only integer fields.
        let mut info = unsafe { std::mem::zeroed::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() };
        // SAFETY: `job` is the live job handle from `job_for`; `info` is a writable
        // buffer of the exact size required by JobObjectBasicAccountingInformation.
        let ok = unsafe {
            QueryInformationJobObject(
                job as HANDLE,
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses)
    }
    pub fn terminate(job: isize) -> io::Result<()> {
        if job == 0 {
            return Ok(());
        }
        // SAFETY: `job` is a job handle from `job_for` that has not been closed.
        if unsafe { TerminateJobObject(job as HANDLE, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    pub fn close(job: isize) {
        // SAFETY: closes the handle `job_for` returned, once, from Drop.
        unsafe {
            CloseHandle(job as HANDLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    #[test]
    fn console_snapshot_range_matches_full_snapshot_and_retention() {
        let console = ConsoleBuffer::default();
        assert!(console.snapshot_range(0..40).is_empty());
        for i in 0..ConsoleBuffer::CAP + 37 {
            console.push(format!("line {i}"));
        }
        let full = console.snapshot();
        assert_eq!(full.len(), ConsoleBuffer::CAP);
        assert_eq!(full.first().unwrap(), "line 37");
        assert_eq!(full.last().unwrap(), "line 4036");
        for (start, end) in [
            (0, 40),
            (19, 42),
            (1999, 2039),
            (3980, 4020),
            (4000, 4000),
            (4001, usize::MAX),
            (12, 3),
            (0, usize::MAX),
        ] {
            let end_clamped = end.min(full.len());
            let start_clamped = start.min(end_clamped);
            assert_eq!(
                console.snapshot_range(start..end),
                full[start_clamped..end_clamped]
            );
        }
        assert_eq!(
            console.snapshot(),
            full,
            "range reads do not mutate history"
        );

        // A producer can append after the UI captures a row count. The current
        // range stays ordered, and an owned snapshot survives another append.
        let producer = console.clone();
        let count = console.len();
        producer.push("new line");
        let tail = console.snapshot_range(count - 2..count);
        assert_eq!(tail, ["line 4036", "new line"]);
        producer.clear();
        assert!(console.snapshot_range(count - 2..count).is_empty());
        assert_eq!(tail, ["line 4036", "new line"]);
        producer.push("after clear");
        assert_eq!(console.snapshot_range(0..usize::MAX), ["after clear"]);
        assert_eq!(console.snapshot(), ["after clear"]);
    }

    /// Run: cargo test --manifest-path apps/launcher/Cargo.toml --release
    /// --lib console_snapshot_range_benchmark -- --ignored --nocapture
    #[test]
    #[ignore]
    fn console_snapshot_range_benchmark() {
        use std::{hint::black_box, time::Instant};

        let console = ConsoleBuffer::default();
        for i in 0..ConsoleBuffer::CAP {
            console.push(format!(
                "2026-12-24T09:00:00.000Z INFO larp_gpu::pager: frame {i} resource budget 4096 MiB, streamed 2000 MiB, pending {} bytes",
                i * 64
            ));
        }
        let rows = 3960..4000;
        for _ in 0..64 {
            black_box(console.snapshot());
            black_box(console.snapshot_range(rows.clone()));
        }
        let mut baseline = Vec::new();
        let mut bounded = Vec::new();
        const ITERS: usize = 512;
        for round in 0..10 {
            for new in [round % 2 == 0, round % 2 != 0] {
                let started = Instant::now();
                for _ in 0..ITERS {
                    if new {
                        let count = black_box(console.len());
                        let end = rows.end.min(count);
                        black_box(console.snapshot_range(rows.start..end));
                    } else {
                        let all = console.snapshot();
                        black_box(&all[rows.clone()]);
                    }
                }
                let ns = started.elapsed().as_nanos() as f64 / ITERS as f64;
                if new {
                    bounded.push(ns);
                } else {
                    baseline.push(ns);
                }
            }
        }
        baseline.sort_by(f64::total_cmp);
        bounded.sort_by(f64::total_cmp);
        let median = |samples: &[f64]| (samples[4] + samples[5]) * 0.5;
        eprintln!(
            "4000 lines, 40 visible; median ns/frame: full={:.1} bounded={:.1}, samples full={baseline:?} bounded={bounded:?}",
            median(&baseline),
            median(&bounded)
        );
    }

    #[test]
    fn reads_build_lines() {
        let line = "LarpCity v1.4-rc.2 - Windows NVIDIA (UPDATE) [Test]";
        assert_eq!(version_of(line), Some("v1.4-rc.2"));
        assert_eq!(version_of("LarpCity very new build"), None);
        let dir = temp_dir("build");
        assert_eq!(build_line(&dir), None);
        std::fs::write(dir.join("BUILD.txt"), format!("{line}\r\nBranch: main\r\n")).unwrap();
        assert_eq!(build_line(&dir).as_deref(), Some(line));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn game_dir_file_is_utf8_without_bom() {
        let dir = temp_dir("gamedir");
        let game = PathBuf::from("D:\\Игры\\Game Folder\\");
        write_game_dir(&dir, &game).unwrap();
        let bytes = std::fs::read(dir.join("game-dir.txt")).unwrap();
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "D:\\Игры\\Game Folder\r\n"
        );
        assert_eq!(
            read_game_dir(&dir),
            Some(PathBuf::from("D:\\Игры\\Game Folder"))
        );
        std::fs::write(dir.join("game-dir.txt"), "\u{feff}\"E:\\G\"\n").unwrap();
        assert_eq!(read_game_dir(&dir), Some(PathBuf::from("E:\\G")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn launch_plans_match_the_packaged_launchers() {
        let dir = temp_dir("plan");
        let exe = Path::new("D:\\Game\\title.exe");
        assert!(
            launch_plan(&dir, Os::Windows, ConsoleProfile::SeriesX, false, exe)
                .unwrap_err()
                .contains("series-x.cmd")
        );
        std::fs::write(dir.join("series-x.cmd"), "").unwrap();
        std::fs::write(dir.join("series-s.cmd"), "").unwrap();
        let x = launch_plan(&dir, Os::Windows, ConsoleProfile::SeriesX, false, exe).unwrap();
        assert_eq!(x.args[..4], ["/D", "/S", "/C", "call"]);
        assert_eq!(x.args[4], dir.join("series-x.cmd").to_string_lossy());
        assert_eq!(x.args.len(), 5);
        assert_eq!(x.cwd, dir);
        let s = launch_plan(&dir, Os::Windows, ConsoleProfile::SeriesS, true, exe).unwrap();
        assert!(s.args[4].ends_with("series-s.cmd"));
        assert_eq!(s.args[5], "-Intro");

        assert!(launch_plan(&dir, Os::Linux, ConsoleProfile::SeriesX, false, exe).is_err());
        std::fs::create_dir_all(dir.join("linux")).unwrap();
        std::fs::write(dir.join("linux/run.sh"), "").unwrap();
        let l = launch_plan(
            &dir,
            Os::Linux,
            ConsoleProfile::SeriesS,
            false,
            Path::new("/games/t/title.exe"),
        )
        .unwrap();
        assert_eq!(l.program, "bash");
        // The console and the intro switch go to larp, past run.sh's own options.
        assert_eq!(
            l.args[1..],
            [
                "/games/t/title.exe",
                "--",
                "--console",
                "series-s",
                "--",
                "-skipToIIS"
            ]
        );
        let lx = launch_plan(
            &dir,
            Os::Linux,
            ConsoleProfile::SeriesX,
            true,
            Path::new("/g/t.exe"),
        )
        .unwrap();
        assert_eq!(
            lx.args[1..],
            ["/g/t.exe", "--", "--console", "series-x"],
            "Series X is named too, and the intro is kept by leaving its switch out"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn input_presets_write_what_the_bat_launchers_set() {
        let mut f = KeyValueFile::parse("# mine\r\nLARP_HDR=1\r\n", Dialect::Env);
        assert_eq!(InputPreset::detect(&f), Some(InputPreset::Auto));
        InputPreset::KeyboardMouse.apply(&mut f);
        assert_eq!(f.get("LARP_CONTROLS").as_deref(), Some("mnk"));
        assert_eq!(f.get("LARP_PROMPTS").as_deref(), Some("keys"));
        assert_eq!(f.get("LARP_MOUSE_CAMERA").as_deref(), Some("direct"));
        assert_eq!(InputPreset::detect(&f), Some(InputPreset::KeyboardMouse));
        InputPreset::GamepadPlayStation.apply(&mut f);
        assert_eq!(f.get("LARP_PROMPTS").as_deref(), Some("playstation"));
        assert_eq!(f.get("LARP_DS_TRIGGERS").as_deref(), Some("1"));
        assert_eq!(f.get("LARP_MOUSE_CAMERA"), None);
        InputPreset::Auto.apply(&mut f);
        assert_eq!(
            f.to_string(),
            "# mine\r\nLARP_HDR=1\r\n",
            "Automatic removes only what a preset added"
        );
        f.set("LARP_PROMPTS", "nintendo");
        assert_eq!(
            InputPreset::detect(&f),
            None,
            "a hand-made mix is shown as custom"
        );
    }

    #[test]
    fn data_dirs_follow_the_settings_file() {
        let dir = temp_dir("datadir");
        let user = UserEnv::sandbox(&dir.join("home"));
        let at = places(&dir, Os::Windows, &user);
        assert_eq!(at.env_file, dir.join("user.env"));
        assert_eq!(at.linux_env, None);
        assert_eq!(at.data, dir.join("data"));
        assert_eq!(at.cache, dir.join("cache"));
        assert_eq!(at.play_log, dir.join("logs").join("play.log"));
        assert_eq!(at.logs_dir(), dir.join("logs"));
        assert_eq!(
            at.profile_mods,
            Some(dir.join("home/AppData/Local/larp/mods"))
        );
        let mut f = KeyValueFile::parse("", Dialect::Env);
        // Path::join uses the host's rules even when testing the Windows layout.
        let saves = std::path::absolute(dir.join("Saves")).unwrap();
        set_data_dir(&mut f, DataFolder::Saves, Some(saves.to_str().unwrap()));
        set_data_dir(&mut f, DataFolder::Cache, Some(" "));
        assert_eq!(f.get("LARP_CACHE_DIR"), None);
        f.save(&at.env_file).unwrap();
        let moved = places(&dir, Os::Windows, &user);
        assert_eq!(moved.data, saves);
        assert_eq!(moved.cache, dir.join("cache"));
        // A relative folder is one in the Larp folder, not in the launcher's own.
        set_data_dir(&mut f, DataFolder::Saves, Some("my saves"));
        f.save(&at.env_file).unwrap();
        assert_eq!(places(&dir, Os::Windows, &user).data, dir.join("my saves"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linux_folders_follow_the_start_script() {
        let dir = temp_dir("linux-places");
        let (root, home) = (dir.join("Larp"), dir.join("home"));
        // Nothing set: the XDG folders under the home folder.
        let plain = UserEnv::sandbox(&home);
        let at = places(&root, Os::Linux, &plain);
        assert_eq!(at.env_file, home.join(".config/larp/launch.ini"));
        assert_eq!(at.linux_env, Some(home.join(".config/larp/linux.env")));
        assert_eq!(at.data, home.join(".local/share/larp/data"));
        assert_eq!(at.cache, home.join(".cache/larp"));
        assert_eq!(at.play_log, home.join(".local/share/larp/play.log"));
        assert_eq!(at.logs_dir(), home.join(".local/share/larp"));
        assert_eq!(
            at.profile_mods,
            Some(
                home.join(
                    ".local/share/larp/pfx/pfx/drive_c/users/steamuser/AppData/Local/larp/mods"
                )
            ),
            "the prefix holds a pfx folder of its own"
        );
        assert_ne!(env_dialect(Os::Linux), env_dialect(Os::Windows));

        // The XDG folders moved.
        let xdg = plain
            .clone()
            .with("XDG_CONFIG_HOME", "/x/config")
            .with("XDG_DATA_HOME", "/x/data")
            .with("XDG_CACHE_HOME", "/x/cache");
        let at = places(&root, Os::Linux, &xdg);
        assert_eq!(at.env_file, PathBuf::from("/x/config/larp/launch.ini"));
        assert_eq!(at.data, PathBuf::from("/x/data/larp/data"));
        assert_eq!(at.cache, PathBuf::from("/x/cache/larp"));

        // linux.env names a home for everything, and one folder apart from it.
        let cfg = home.join(".config/larp");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("linux.env"),
            "# mine\nexport LARP_HOME=\"$HOME/larp-all\"\nLARP_LINUX_LOG='/var/log/larp play.log'\n",
        )
        .unwrap();
        let at = places(&root, Os::Linux, &plain);
        let all = home.join("larp-all");
        assert_eq!(at.data, all.join("data"));
        assert_eq!(at.cache, all.join("cache"));
        assert_eq!(at.play_log, PathBuf::from("/var/log/larp play.log"));
        assert_eq!(at.logs_dir(), PathBuf::from("/var/log"));
        assert_eq!(
            at.profile_mods
                .as_deref()
                .map(|p| p.starts_with(all.join("pfx/pfx"))),
            Some(true)
        );

        // What the launcher was started with wins over the file, as in run.sh.
        let started_with = plain
            .clone()
            .with("LARP_LINUX_DATA", "/mnt/big/larp")
            .with("LARP_LINUX_CACHE", "/mnt/fast/cache")
            .with("WINEPREFIX", "/mnt/big/prefix")
            .with("LARP_DATA_DIR", "Z:\\mnt\\big\\my saves")
            .with("LARP_CACHE_DIR", "D:\\cache");
        let at = places(&root, Os::Linux, &started_with);
        assert_eq!(at.data, PathBuf::from("/mnt/big/my saves"));
        assert_eq!(
            at.cache,
            PathBuf::from("/mnt/fast/cache"),
            "a drive the prefix does not have is not guessed at"
        );
        assert!(
            at.profile_mods
                .unwrap()
                .starts_with("/mnt/big/prefix/pfx/drive_c")
        );

        // The XDG folders are not kept that way: linux.env has the last word on them.
        std::fs::write(
            cfg.join("linux.env"),
            "XDG_CACHE_HOME=/file/cache LARP_LINUX_DATA=\"${LARP_HOME:-$HOME/mine}\"\n",
        )
        .unwrap();
        let session = plain
            .clone()
            .with("XDG_CACHE_HOME", "/session/cache")
            .with("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy());
        let at = places(&root, Os::Linux, &session);
        assert_eq!(at.cache, PathBuf::from("/file/cache/larp"));
        assert_eq!(at.data, home.join("mine").join("data"));

        // Another linux.env altogether: launch.ini is looked for beside it.
        let elsewhere = plain.clone().with("LARP_LINUX_CONFIG", "/etc/larp/my.env");
        let at = places(&root, Os::Linux, &elsewhere);
        assert_eq!(at.linux_env, Some(PathBuf::from("/etc/larp/my.env")));
        assert_eq!(at.env_file, PathBuf::from("/etc/larp/launch.ini"));

        // The two spellings of a folder.
        assert_eq!(host_to_wine("/home/me/my saves"), "Z:\\home\\me\\my saves");
        assert_eq!(host_to_wine("D:\\saves"), "D:\\saves");
        let no_prefix = dir.join("no-prefix");
        assert_eq!(
            wine_to_host("\"Z:\\home\\me\\my saves\"", &no_prefix),
            Some(PathBuf::from("/home/me/my saves"))
        );
        assert_eq!(wine_to_host("saves", &no_prefix), None);
        assert_eq!(wine_to_host("D:\\saves", &no_prefix), None);
        // In a prefix, a drive is where its link leads. (Windows has no file names
        // with a colon in them, so this part runs where a prefix can exist.)
        if cfg!(unix) {
            let devices = no_prefix.join("pfx/dosdevices");
            std::fs::create_dir_all(devices.join("d:")).unwrap();
            assert_eq!(
                wine_to_host("D:\\saves", &no_prefix),
                Some(
                    std::fs::canonicalize(devices.join("d:"))
                        .unwrap()
                        .join("saves")
                )
            );
            assert_eq!(wine_to_host("E:\\saves", &no_prefix), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_place_of_a_made_up_player_is_in_its_own_folder() {
        // What tests and --demo are given: on no system does a path leave the folder.
        let dir = temp_dir("sandbox");
        let (root, home) = (dir.join("Larp"), dir.join("home"));
        for os in [Os::Windows, Os::Linux] {
            let at = places(&root, os, &UserEnv::sandbox(&home));
            let mut all = vec![at.env_file, at.data, at.cache, at.play_log];
            all.extend(at.linux_env);
            all.extend(at.profile_mods);
            all.extend(at.wine_prefix);
            for path in all {
                assert!(path.starts_with(&dir), "{os:?}: {}", path.display());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stop_asks_first_waits_and_then_kills_what_is_left() {
        use std::cell::{Cell, RefCell};
        // A group that is gone at the `gone_at`-th check after being asked, or never.
        let run = |gone_at: Option<u32>| {
            let sent = RefCell::new(Vec::new());
            let checks = Cell::new(0u32);
            let slept = Cell::new(Duration::ZERO);
            let killed = stop_group(
                &|what| {
                    sent.borrow_mut().push(what);
                    if what == StopSignal::Check {
                        checks.set(checks.get() + 1);
                    }
                    gone_at.is_none_or(|n| checks.get() < n)
                },
                Duration::from_secs(5),
                Duration::from_millis(100),
                &|time| slept.set(slept.get() + time),
            );
            (killed, sent.into_inner(), slept.get())
        };
        use StopSignal::{Check, Kill, Term};
        // It ends when asked: it is never killed, and the wait ends as soon as it has.
        let (killed, sent, slept) = run(Some(3));
        assert!(!killed);
        assert_eq!(sent, [Term, Check, Check, Check]);
        assert_eq!(slept, Duration::from_millis(300));
        // It ignores being asked: five seconds, then everything left is killed.
        let (killed, sent, slept) = run(None);
        assert!(killed);
        assert_eq!(slept, STOP_GRACE);
        assert_eq!(sent.len(), 52);
        assert_eq!((sent[0], sent[51]), (Term, Kill));
        assert!(sent[1..51].iter().all(|s| *s == Check));
        // It had already ended: nothing more is sent.
        let (killed, sent, slept) = run(Some(0));
        assert!(!killed);
        assert_eq!(sent, [Term]);
        assert_eq!(slept, Duration::ZERO);
    }

    #[test]
    fn runs_and_stops_only_its_own_process_tree() {
        let dir = temp_dir("run");
        let console = ConsoleBuffer::default();
        let wake: Wake = Arc::new(|| {});
        let os = Os::current();
        if cfg!(windows) {
            std::fs::write(
                dir.join("series-x.cmd"),
                "@echo off\r\necho stub game: %~nx0 %*\r\nexit /b 7\r\n",
            )
            .unwrap();
            // `start /b` lets cmd exit while ping remains in its job. `poll` must keep
            // the run alive until that child is gone; Stop must still kill it.
            std::fs::write(
                dir.join("series-s.cmd"),
                "@echo off\r\nstart \"\" /b \"%SystemRoot%\\System32\\ping.exe\" -n 30 127.0.0.1\r\necho child started\r\n",
            )
            .unwrap();
        } else {
            std::fs::create_dir_all(dir.join("linux")).unwrap();
            std::fs::write(dir.join("linux/run.sh"), "echo \"stub game: $*\"\ncase \" $* \" in *\" series-s \"*) echo started; sleep 30;; esac\nexit 7\n").unwrap();
        }
        let quick = launch_plan(&dir, os, ConsoleProfile::SeriesX, true, Path::new("x")).unwrap();
        let slow = launch_plan(&dir, os, ConsoleProfile::SeriesS, false, Path::new("x")).unwrap();
        let mut run = Running::start(&quick, &console, wake.clone()).unwrap();
        let ended = loop {
            if let Some(e) = run.poll() {
                break e;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(
            ended,
            Ended {
                code: 7,
                signal: None,
                stopped: false
            }
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        let lines = console.snapshot();
        assert!(
            lines.iter().any(|l| l.starts_with("stub game:")),
            "{lines:?}"
        );

        console.clear();
        /// Stops it also when a check fails.
        struct Stopped(Running);
        impl Drop for Stopped {
            fn drop(&mut self) {
                self.0.stop();
            }
        }
        let mut long = Stopped(Running::start(&slow, &console, wake).unwrap());
        let long = &mut long.0;
        let t0 = std::time::Instant::now();
        #[cfg(windows)]
        {
            while long.child.try_wait().unwrap().is_none() {
                assert!(t0.elapsed().as_secs() < 20, "the start script did not exit");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(
                win::active_processes(long.job).is_ok_and(|active| active > 0),
                "the detached child remains in the launch job"
            );
            assert_eq!(long.poll(), None, "the child keeps the Windows job alive");
        }
        #[cfg(unix)]
        {
            while !console.snapshot().iter().any(|l| !l.trim().is_empty()) {
                assert!(t0.elapsed().as_secs() < 20, "the stub never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(long.poll(), None);
        }
        long.stop();
        let ended = loop {
            if let Some(e) = long.poll() {
                break e;
            }
            assert!(
                t0.elapsed().as_secs() < 20,
                "Stop must not wait for the 30 s child"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(ended.stopped, "a stop by the player is known as one");
        // The folder can be removed: no process of the tree still holds it.
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_program_started_at_once_is_in_the_job() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "start /b ping.exe -n 30 127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Time enough for the script to start ping, were it not held back.
        let late = |child: &Child| {
            std::thread::sleep(Duration::from_secs(1));
            win::job_for(child)
        };
        let (mut script, job, warning) = win::spawn(&mut cmd, late).unwrap();
        script.wait().unwrap();
        let left = win::active_processes(job);
        let _ = win::terminate(job);
        win::close(job);
        assert!(warning.is_none(), "{warning:?}");
        assert!(
            left.as_ref().is_ok_and(|n| *n > 0),
            "ping is outside the job: {left:?}"
        );
    }

    /// A later resume error does not hand an already started descendant back
    /// to the system untracked. Exercise both outcomes of the job cleanup request.
    #[cfg(windows)]
    #[test]
    fn partial_resume_failure_retains_the_job_until_empty() {
        for fail_cleanup in [false, true] {
            use std::cell::{Cell, RefCell};
            use std::os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle};
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/d", "/c", "start /b ping.exe -n 15 127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let known_job = Cell::new(0);
            let cleanup_job = RefCell::new(None::<OwnedHandle>);
            let active_before = Cell::new(None);
            let cleanup_called = Cell::new(false);
            let started = win::spawn_with(
                &mut cmd,
                |child| {
                    let job = win::job_for(child)?;
                    known_job.set(job);
                    // SAFETY: job_for made and still owns the live job handle.
                    let copy = unsafe { BorrowedHandle::borrow_raw(job as _) }.try_clone_to_owned();
                    match copy {
                        Ok(copy) => *cleanup_job.borrow_mut() = Some(copy),
                        Err(error) => {
                            win::close(job);
                            return Err(error);
                        }
                    }
                    Ok(job)
                },
                |child| {
                    win::resume(child.id())?;
                    child.wait()?;
                    active_before.set(win::active_processes(known_job.get()).ok());
                    Err(std::io::Error::other("injected late resume error"))
                },
                |job| {
                    cleanup_called.set(true);
                    if fail_cleanup {
                        Err(std::io::Error::other("injected cleanup error"))
                    } else {
                        win::terminate(job)
                    }
                },
            );
            let cleanup = cleanup_job.into_inner().expect("assigned job has a fixture cleanup handle");
            // If the implementation erroneously discards the original handle,
            // clean up the fixture with its independent handle before failing.
            let (mut child, job, warning) = match started {
                Ok(started) => started,
                Err(error) => {
                    let retained = cleanup.as_raw_handle() as isize;
                    let abandoned = win::active_processes(retained);
                    let ended = win::terminate(retained);
                    let start = std::time::Instant::now();
                    let empty = loop {
                        match win::active_processes(retained) {
                            Ok(0) => break true,
                            Ok(_) if start.elapsed() < Duration::from_secs(10) => {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            _ => break false,
                        }
                    };
                    panic!("assigned job was abandoned: {error}; active={abandoned:?}, fixture cleanup={ended:?}, empty={empty}");
                }
            };
            let active_after = win::active_processes(job);
            // Clean up this fixture's own process tree, even if an assertion fails.
            let ended = win::terminate(job);
            let root = child.wait();
            let start = std::time::Instant::now();
            let empty = loop {
                match win::active_processes(job) {
                    Ok(0) => break true,
                    Ok(_) if start.elapsed() < Duration::from_secs(10) => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break false,
                }
            };
            win::close(job);
            assert!(active_before.get().is_some_and(|n| n > 0), "descendant was running");
            assert!(cleanup_called.get());
            assert_eq!(job, known_job.get());
            assert!(active_after.is_ok(), "job handle remains valid");
            if fail_cleanup {
                assert!(active_after.is_ok_and(|n| n > 0), "failed cleanup did not end the descendant");
            }
            let warning = warning.expect("resume failure is reported");
            assert!(warning.contains("injected late resume error"));
            assert_eq!(warning.contains("Press Stop"), fail_cleanup);
            assert!(ended.is_ok() && root.is_ok() && empty);
        }
    }

    /// The threads of this process stand for those of a held-back one: two are
    /// suspended, and neither is the first in the list.
    #[cfg(windows)]
    #[test]
    fn every_thread_of_a_held_back_program_is_resumed() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, CreateThread, WaitForSingleObject,
        };
        static RAN: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn run(_: *mut std::ffi::c_void) -> u32 {
            RAN.fetch_add(1, Ordering::SeqCst);
            0
        }
        let threads = [(); 2].map(|()| {
            // SAFETY: `run` takes no data and lives as long as the program.
            let thread = unsafe {
                CreateThread(
                    std::ptr::null(),
                    0,
                    Some(run),
                    std::ptr::null(),
                    CREATE_SUSPENDED,
                    std::ptr::null_mut(),
                )
            };
            assert!(!thread.is_null());
            thread
        });
        // SAFETY: both handles are open until the end of this test.
        let wait = |ms| threads.map(|t| unsafe { WaitForSingleObject(t, ms) });
        assert_eq!(wait(0), [WAIT_TIMEOUT; 2], "held back");
        win::resume(std::process::id()).unwrap();
        assert_eq!(wait(20_000), [WAIT_OBJECT_0; 2]);
        assert_eq!(RAN.load(Ordering::SeqCst), 2);
        for thread in threads {
            // SAFETY: closed once.
            unsafe { CloseHandle(thread) };
        }
        // No process has this number: they are multiples of four.
        assert!(win::resume(3).is_err());
    }

    /// A thread that another program put there and that this user may not open does
    /// not keep the script's own from running, whichever is listed first. But it is said.
    #[cfg(windows)]
    #[test]
    fn a_thread_that_cannot_be_opened_does_not_stop_the_start() {
        let denied = || Err(std::io::Error::from_raw_os_error(5));
        let (held, ran, gone) = (|| Ok(Some(1)), || Ok(Some(0)), || Ok(None));
        for threads in [
            vec![held(), denied()],
            vec![denied(), held()],
            vec![gone(), denied(), ran(), held(), denied()],
        ] {
            let passed = win::resumed(threads.into_iter()).unwrap().expect("it is said");
            assert_eq!(passed.raw_os_error(), Some(5));
        }
        assert!(win::resumed([held(), ran()].into_iter()).unwrap().is_none());
        assert!(win::resumed([ran()].into_iter()).unwrap().is_none(), "woken by others");
        // None was resumed: the start fails with the reason.
        let error = win::resumed([denied(), gone()].into_iter()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert!(win::resumed([gone()].into_iter()).is_err());
        assert!(win::resumed(std::iter::empty()).is_err());
    }

    /// The script's own thread is held back. That another one runs, which was never held
    /// back, does not make a start of its failure.
    #[cfg(windows)]
    #[test]
    fn a_thread_that_ran_already_does_not_hide_that_the_script_was_not_woken() {
        let denied = || Err(std::io::Error::from_raw_os_error(5));
        for threads in [[denied(), Ok(Some(0))], [Ok(Some(0)), denied()]] {
            let error = win::resumed(threads.into_iter()).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(5));
        }
    }

    /// A thread that was passed over is told to the player, and the game goes on.
    #[cfg(windows)]
    #[test]
    fn a_passed_over_thread_is_said_and_ends_nothing() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "exit 7"]).stdin(Stdio::null());
        let (mut child, job, warning) = win::spawn_with(
            &mut cmd,
            win::job_for,
            |child| {
                win::resume(child.id())?;
                Ok(Some(std::io::Error::from_raw_os_error(5)))
            },
            |_| panic!("nothing is to be ended"),
        )
        .unwrap();
        let code = child.wait().unwrap().code();
        win::close(job);
        assert_eq!(code, Some(7));
        let warning = warning.expect("it is said");
        assert!(warning.contains("could not be woken") && warning.contains("os error 5"), "{warning}");
    }

    #[cfg(windows)]
    #[test]
    fn job_query_failure_backs_off_without_terminating() {
        let failed_at = std::time::Instant::now();
        assert_eq!(
            job_query_retry_interval(failed_at, failed_at),
            Duration::from_millis(250)
        );
        assert_eq!(
            job_query_retry_interval(failed_at, failed_at + JOB_QUERY_BACKOFF_AFTER),
            Duration::from_secs(5)
        );
    }

    #[cfg(windows)]
    #[test]
    fn active_processes_reports_invalid_handle() {
        assert!(win::active_processes(1).is_err());
    }

    /// The answer is missing, not zero: the run goes on until Windows says that the job
    /// is empty, also after Stop, and nothing but Stop asks for an end.
    #[cfg(windows)]
    #[test]
    fn a_run_with_an_unanswered_job_ends_only_after_an_answer() {
        let plan = LaunchPlan {
            program: "cmd.exe".into(),
            args: ["/d", "/c", "exit 7"].map(String::from).into(),
            cwd: std::env::temp_dir(),
        };
        let console = ConsoleBuffer::default();
        let mut run = Running::start(&plan, &console, Arc::new(|| {})).unwrap();
        run.child.wait().unwrap();
        // Not a handle of a job: asking about it and ending it both fail.
        let job = std::mem::replace(&mut run.job, 1);
        let before = run.poll();
        let asked_to_end = run.job_termination_requested_at.is_some();
        run.job_query_retry_at = None;
        let again = run.poll();
        run.stop();
        let after_stop = run.poll();
        run.job = job; // Before the checks: closed when `run` is dropped.
        assert_eq!((before, again, after_stop), (None, None, None));
        assert!(!asked_to_end, "nobody has pressed Stop");
        let said = |text: &str| console.snapshot().iter().filter(|l| l.contains(text)).count();
        assert_eq!(said("Could not query the Windows game job"), 1, "said once, not at every try");
        assert_eq!(said("Could not terminate Windows game job"), 1, "only by Stop");
        run.job_query_retry_at = None;
        // The console host the script had can end a moment after it.
        let t0 = std::time::Instant::now();
        let ended = loop {
            if let Some(ended) = run.poll() {
                break ended;
            }
            assert!(t0.elapsed().as_secs() < 20, "the job is empty");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!((ended.code, ended.stopped), (7, true));
    }

    #[cfg(windows)]
    #[test]
    fn a_program_that_gets_no_job_is_ended_before_it_runs() {
        use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let start = |job_for: &dyn Fn(&Child) -> std::io::Result<isize>| {
            let mut cmd = Command::new("ping.exe");
            cmd.args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut held: Option<OwnedHandle> = None;
            let error = win::spawn(&mut cmd, |child| {
                held = Some(child.as_handle().try_clone_to_owned()?);
                job_for(child)
            })
            .unwrap_err();
            // SAFETY: `held` is a live handle of the process, only asked about.
            let state = unsafe { WaitForSingleObject(held.unwrap().as_raw_handle(), 0) };
            assert_eq!(state, WAIT_OBJECT_0, "it still runs outside a job");
            error
        };
        // No job can be made.
        let error = start(&|_| Err(std::io::Error::from_raw_os_error(8)));
        assert_eq!(error.raw_os_error(), Some(8));
        // Windows does not take the process into the job: it has ended already.
        let error = start(&|child| {
            // SAFETY: the child's own handle, valid while `child` lives.
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(child.as_raw_handle(), 1);
                WaitForSingleObject(child.as_raw_handle(), 10_000);
            }
            win::job_for(child)
        });
        assert!(error.raw_os_error().is_some(), "{error}");
    }
}
