//! Safe Mode for `larp run` (`--safe`, `--safe-strict`, `LARP_SAFE_MODE=1`,
//! `LARP_SAFE_STRICT=1`): a start with the optional pieces that are the
//! usual suspects in a crash loop turned off, and with conservative
//! budgets, so a title that crashed with them can be told from one that
//! cannot start here at all.
//!
//! [`plan`] is pure: it decides the overrides, budgets and console from
//! what was asked and what the command line already gave, so every choice
//! is testable without touching the process' environment. [`apply`] puts
//! the overrides in place, before the settings menu, a mod, the advisor
//! or the title reads the environment, and prints the banner that also
//! goes to `play.log`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Console;
use crate::fgtools::{OptiScaler, Route};

/// The stream budget Safe Mode assumes when the command line gave none: an
/// 8 GB card's, where the menu or the title's own choice may be larger.
pub const STREAM_BUDGET_MB: u64 = 2000;

/// The card budget Safe Mode assumes when the command line gave none.
pub const CARD_BUDGET_MB: u64 = 4096;

/// One environment variable Safe Mode sets, its value and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub var: &'static str,
    pub value: String,
    pub why: &'static str,
}

/// What the command line already chose. Safe Mode keeps these; env
/// overrides are its point, but arguments are the user's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Given {
    pub console: Option<Console>,
    pub stream_budget: Option<u64>,
    pub card_budget: Option<u64>,
}

/// What a Safe Mode start does, decided without reading or writing the
/// environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub safe: bool,
    pub strict: bool,
    pub console: Option<Console>,
    pub stream_budget: Option<u64>,
    pub card_budget: Option<u64>,
    /// The variables [`apply`] sets, in the order the banner lists them.
    pub overrides: Vec<Override>,
    /// What Safe Mode leaves alone, with the reason it cannot be applied
    /// early enough.
    pub left_alone: Vec<(&'static str, &'static str)>,
    /// The command line's choices, for the banner's "the command line's".
    pub given: Given,
    /// Safe Mode was chosen after the previous run of this executable did not
    /// exit cleanly (the crash marker in the cache).
    pub from_previous_crash: bool,
    /// OptiScaler beside `larp.exe`, which Safe Mode cannot turn off
    /// ([`Plan::with_optiscaler`]).
    pub optiscaler: Option<OptiScalerBeside>,
}

/// OptiScaler installed beside `larp.exe` under a Windows DLL's name
/// (`dxgi.dll`, ...). Windows loads a DLL of that name from the
/// executable's folder, at start or when larp first uses it, so no
/// variable Safe Mode sets keeps it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptiScalerBeside {
    /// The file name it is installed under.
    pub file: String,
    /// `FGInput` and `FGOutput` where `OptiScaler.ini` has it generate
    /// frames by itself ([`Route::ItsOwn`]): Safe Mode's frame generation
    /// off is larp's, and does not reach that.
    pub own_frame_generation: Option<(String, String)>,
}

impl OptiScalerBeside {
    /// OptiScaler at `dll`, with its `OptiScaler.ini` if one was read.
    /// `None` under OptiScaler's own name (`OptiScaler.dll`,
    /// `OptiScaler.asi`): Windows does not load that by itself, and mods
    /// are off in Safe Mode.
    pub fn of(dll: &Path, ini: Option<&OptiScaler>) -> Option<Self> {
        let file = dll.file_name()?.to_string_lossy().into_owned();
        if file.to_ascii_lowercase().starts_with("optiscaler.") {
            return None;
        }
        let own_frame_generation = ini
            .filter(|ini| ini.route() == Route::ItsOwn)
            .and_then(|ini| Some((ini.input.clone()?, ini.output.clone()?)));
        Some(Self {
            file,
            own_frame_generation,
        })
    }
}

impl Plan {
    /// Says the run is safe because the previous run left a crash marker.
    ///
    /// `asked` is whether Safe Mode was also asked for (`--safe`,
    /// `--safe-strict`, `LARP_SAFE_MODE=1` or `LARP_SAFE_STRICT=1`). Unless it
    /// was, such a start keeps the crash-recovery overrides but leaves three
    /// things as a normal start has them:
    ///
    /// - The budgets: only those the command line gave, so the settings
    ///   menu's or larp's usual ones apply instead of Safe Mode's 2000 MB
    ///   stream and 4096 MB card budgets. With the stream pool cut to
    ///   2000 MB the title stops itself in its streaming deadlock check (a
    ///   breakpoint, `0x80000003`) when a scripted prestream finds the pool
    ///   full. That crash leaves the marker again, so every later start
    ///   would be Safe Mode and end the same way.
    /// - The pipeline cache: the normal one stays in use so compiled blobs and
    ///   drawn-pipeline lists from before the crash are reused, while
    ///   `LARP_WARM_MANIFEST=0` leaves the normal warm manifest untouched on
    ///   disk while Safe Mode's switches are set. Safe Mode asked for still
    ///   isolates into `safe-pipelines`.
    /// - The console: only the command line's, so the settings menu's
    ///   choice applies instead of Safe Mode's Series S.
    pub fn from_previous_crash(mut self, asked: bool) -> Self {
        self.from_previous_crash = true;
        if !asked && !self.strict {
            self.stream_budget = self.given.stream_budget;
            self.card_budget = self.given.card_budget;
            self.console = self.given.console;
            self.overrides.retain(|o| o.var != PIPELINE_CACHE_VAR);
            self.overrides.push(Override {
                var: WARM_MANIFEST_VAR,
                value: "0".to_owned(),
                why: "the normal warm manifest is left untouched while Safe Mode switches are set",
            });
        }
        self
    }

    /// Says OptiScaler is beside `larp.exe` (`beside`), so the banner names
    /// it among what Safe Mode leaves alone.
    pub fn with_optiscaler(mut self, beside: Option<OptiScalerBeside>) -> Self {
        self.optiscaler = beside;
        self
    }

    /// The normal pipeline cache is in use, as it is for a start from the
    /// crash marker alone.
    fn keeps_the_normal_pipeline_cache(&self) -> bool {
        !self.overrides.iter().any(|o| o.var == PIPELINE_CACHE_VAR)
    }
}

/// What a start asks of Safe Mode, from the command line, the environment
/// and the crash marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Requests {
    /// Safe Mode is on, for any reason.
    pub safe_requested: bool,
    /// Strict Safe Mode is on.
    pub strict_requested: bool,
    /// Safe Mode was asked for on the command line or in the environment,
    /// not only by the crash marker ([`Plan::from_previous_crash`]).
    pub safe_asked: bool,
}

/// [`Requests`] for `--safe`, `--safe-strict`, the environment's
/// [`from_env`] pair and whether the crash marker asks for Safe Mode.
pub fn requests(
    cli_safe: bool,
    cli_strict: bool,
    env_safe: bool,
    env_strict: bool,
    previous_crash: bool,
) -> Requests {
    let safe_asked = cli_safe || cli_strict || env_safe || env_strict;
    Requests {
        safe_requested: safe_asked || previous_crash,
        strict_requested: cli_strict || env_strict,
        safe_asked,
    }
}

/// `LARP_SAFE_MODE` and `LARP_SAFE_STRICT` as booleans: `1`, `true`, `on`
/// or `yes`, in any case and with surrounding whitespace. A strict value
/// also asks for the safe one.
pub fn env_flags(safe: Option<&str>, strict: Option<&str>) -> (bool, bool) {
    let strict = is_on(strict);
    (is_on(safe) || strict, strict)
}

/// [`env_flags`] from the process' environment.
pub fn from_env() -> (bool, bool) {
    env_flags(
        std::env::var("LARP_SAFE_MODE").ok().as_deref(),
        std::env::var("LARP_SAFE_STRICT").ok().as_deref(),
    )
}

/// Whether `LARP_SAFE_MODE` is an explicit off (`0`, `false`, `off` or
/// `no`, in any case and with surrounding whitespace): the next start skips
/// the recovery prompt for the previous-run marker (#6366). Unset does not
/// skip it, and explicit Safe Mode requests still apply.
pub fn refuses_auto(safe: Option<&str>) -> bool {
    safe.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// [`refuses_auto`] from the process' environment.
pub fn refuses_auto_from_env() -> bool {
    refuses_auto(std::env::var("LARP_SAFE_MODE").ok().as_deref())
}

/// The player's choice after an unclean previous exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryChoice {
    /// Continue with the user's normal settings.
    Normal,
    /// Apply the existing crash-recovery overrides for this launch.
    SafeMode,
}

/// What became of the recovery prompt on one start. A native non-Windows
/// build has no dialog, so it never makes the answers.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPrompt {
    /// No visible interactive window station (a service, a detached or
    /// headless session, a native non-Windows build): nothing was shown.
    NotInteractive,
    /// The dialog could not be shown.
    NotShown,
    /// The dialog was answered with a normal start.
    Normal,
    /// The dialog was answered with Safe Mode.
    SafeMode,
    /// The dialog was cancelled or closed.
    Dismissed,
}

impl RecoveryPrompt {
    /// The start this outcome asks for: only an explicit Safe Mode answer
    /// changes it.
    pub fn choice(self) -> RecoveryChoice {
        match self {
            Self::SafeMode => RecoveryChoice::SafeMode,
            Self::NotInteractive | Self::NotShown | Self::Normal | Self::Dismissed => {
                RecoveryChoice::Normal
            }
        }
    }
}

/// How one start dealt with the crash marker of the previous run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Nothing to recover: no matching marker, or another live run owns it.
    NoIncident,
    /// `LARP_SAFE_MODE=0` skipped the prompt.
    Refused,
    /// Safe Mode was asked for on the command line or in the environment, so
    /// there was nothing to ask.
    AlreadySafe,
    /// The prompt's outcome.
    Prompted(RecoveryPrompt),
}

impl Recovery {
    /// Decides one start. `marker_asked` is [`CrashMarker::previous`],
    /// `auto_refused` is [`refuses_auto`] and `explicit_safe` is Safe Mode
    /// asked for by `--safe`, `--safe-strict` or the environment. `prompt` is
    /// called at most once, and only for an incident that nothing else has
    /// already decided: a start with no incident never asks.
    pub fn decide(
        marker_asked: bool,
        auto_refused: bool,
        explicit_safe: bool,
        prompt: impl FnOnce() -> RecoveryPrompt,
    ) -> Self {
        if !marker_asked {
            Self::NoIncident
        } else if auto_refused {
            Self::Refused
        } else if explicit_safe {
            Self::AlreadySafe
        } else {
            Self::Prompted(prompt())
        }
    }

    /// Whether the crash marker turns Safe Mode on for this start
    /// ([`Plan::from_previous_crash`]).
    pub fn safe_mode(self) -> bool {
        match self {
            Self::Prompted(prompt) => prompt.choice() == RecoveryChoice::SafeMode,
            Self::NoIncident | Self::Refused | Self::AlreadySafe => false,
        }
    }

    /// The line the log gets for an incident: whether the choice was offered
    /// and how the start went on. `None` without an incident.
    pub fn log_line(self) -> Option<&'static str> {
        Some(match self {
            Self::NoIncident => return None,
            Self::Refused => {
                "safe mode: LARP_SAFE_MODE=0 skipped the recovery prompt from the previous crash \
                 marker; explicit safe-mode requests still apply"
            }
            Self::AlreadySafe => {
                "safe mode: the previous run did not exit cleanly; Safe Mode was asked for \
                 explicitly, so the recovery choice was not offered"
            }
            Self::Prompted(RecoveryPrompt::NotInteractive) => {
                "safe mode: the previous run did not exit cleanly; there is no visible \
                 interactive window station to offer the recovery choice on, so this start is \
                 normal"
            }
            Self::Prompted(RecoveryPrompt::NotShown) => {
                "safe mode: the previous run did not exit cleanly; the recovery dialog could not \
                 be shown, so this start is normal"
            }
            Self::Prompted(RecoveryPrompt::Normal) => {
                "safe mode: the previous run did not exit cleanly; recovery choice: start normally"
            }
            Self::Prompted(RecoveryPrompt::SafeMode) => {
                "safe mode: the previous run did not exit cleanly; recovery choice: start in Safe \
                 Mode (this launch only)"
            }
            Self::Prompted(RecoveryPrompt::Dismissed) => {
                "safe mode: the previous run did not exit cleanly; the recovery dialog was \
                 cancelled or closed, so this start is normal"
            }
        })
    }

    /// Writes [`Recovery::log_line`] to the log.
    pub fn log(self) {
        if let Some(line) = self.log_line() {
            tracing::warn!("{line}");
        }
    }
}

#[cfg(windows)]
fn recovery_prompt_from_message_box_result(result: i32) -> RecoveryPrompt {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, IDYES};

    match result {
        0 => RecoveryPrompt::NotShown,
        IDYES => RecoveryPrompt::Normal,
        IDNO => RecoveryPrompt::SafeMode,
        _ => RecoveryPrompt::Dismissed,
    }
}

#[cfg(windows)]
fn recovery_message_box_style() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_DEFBUTTON1, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNOCANCEL,
    };

    MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON1 | MB_SETFOREGROUND
}

/// The recovery prompt, given its two system calls: whether the process has
/// a visible interactive window station, and the dialog (a message box's
/// result). The dialog is shown only on a visible station, so a start
/// without one never waits for an answer nobody can give.
#[cfg(windows)]
fn recovery_prompt_with(
    station_visible: impl FnOnce() -> bool,
    dialog: impl FnOnce() -> i32,
) -> RecoveryPrompt {
    if !station_visible() {
        return RecoveryPrompt::NotInteractive;
    }
    recovery_prompt_from_message_box_result(dialog())
}

/// Whether this process runs on a visible interactive window station.
#[cfg(windows)]
fn window_station_is_visible() -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::WSF_VISIBLE;

    // SAFETY: this API returns the current process window-station handle.
    let station = unsafe { GetProcessWindowStation() };
    if station.is_null() {
        return false;
    }
    let mut flags = USEROBJECTFLAGS::default();
    // SAFETY: `station` is the current process window-station handle returned
    // above; `flags` is writable for its exact size.
    let read = unsafe {
        GetUserObjectInformationW(
            station,
            UOI_FLAGS,
            (&mut flags as *mut USEROBJECTFLAGS).cast(),
            std::mem::size_of::<USEROBJECTFLAGS>() as u32,
            std::ptr::null_mut(),
        ) != 0
    };
    read && flags.dwFlags & WSF_VISIBLE as u32 != 0
}

/// Shows the recovery dialog in the player's language and gives the message
/// box's result (0 when it could not be shown). Windows names the buttons.
#[cfg(windows)]
fn show_recovery_dialog() -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;

    let wide = |key: &str| -> Vec<u16> {
        larp_core::i18n::text(key).encode_utf16().chain(std::iter::once(0)).collect()
    };
    let (message, title) = (wide("recovery.body"), wide("recovery.title"));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that remain
    // alive for the call; a null owner is permitted for a message box.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            recovery_message_box_style(),
        )
    }
}

/// Asks before applying crash-recovery overrides. Windows builds use a Win32
/// dialog only on a visible interactive window station; otherwise the launch
/// continues normally. The supported Linux launcher runs this Windows build
/// under Proton, so it uses this same Win32 path.
#[cfg(windows)]
pub fn prompt_recovery() -> RecoveryPrompt {
    recovery_prompt_with(window_station_is_visible, show_recovery_dialog)
}

/// Native non-Windows builds have no supported crash-recovery UI. The
/// supported Linux launcher runs the Windows executable under Proton, where
/// the Win32 dialog above is used when Wine exposes a visible window station.
#[cfg(not(windows))]
pub fn prompt_recovery() -> RecoveryPrompt {
    RecoveryPrompt::NotInteractive
}

fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

/// The variable that points larp at another pipeline cache.
const PIPELINE_CACHE_VAR: &str = "LARP_PIPELINE_CACHE_DIR";
/// The variable that controls reading and writing the pipeline warm manifest.
const WARM_MANIFEST_VAR: &str = "LARP_WARM_MANIFEST";

/// The folder Safe Mode asked for keeps compiled pipelines in, beside the
/// normal one: a cache left over from a non-safe run (or a corrupt one) is
/// not read.
pub fn pipelines_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("safe-pipelines")
}

/// The crash marker's file name in the cache.
const MARKER_FILE: &str = "safe-mode.marker";

/// The identity of the executable a crash marker belongs to: its path, size
/// and modification time. An update that changes any of them makes an older
/// marker stale, so a fixed title is not forced into Safe Mode by a marker
/// from before the fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executable {
    pub path: PathBuf,
    pub size: u64,
    /// Nanoseconds since the Unix epoch, when the filesystem gives one.
    pub modified: Option<u128>,
}

impl Executable {
    /// The identity of `exe` now, with its path made absolute and resolved
    /// where the filesystem allows it.
    pub fn of(exe: &Path) -> std::io::Result<Self> {
        let path = std::fs::canonicalize(exe)
            .or_else(|_| std::path::absolute(exe))
            .unwrap_or_else(|_| exe.to_path_buf());
        let metadata = std::fs::metadata(&path)?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|age| age.as_nanos());
        Ok(Self {
            path,
            size: metadata.len(),
            modified,
        })
    }
}

/// A parsed marker. Older version-1 markers have no run identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MarkerData {
    exe: Executable,
    run_id: Option<String>,
    /// The run that left it was itself a start after a crash.
    after_crash: bool,
}

/// The marker's text: a format line, the executable identity, a unique run
/// identifier, and a last line for a run that was itself a start after a
/// crash. The identifier distinguishes two runs of the same build. `None` for
/// a path this format cannot carry.
fn marker_text(exe: &Executable, run_id: &str, after_crash: bool) -> Option<String> {
    let path = exe.path.to_str()?;
    if path.contains(['\n', '\r'])
        || run_id.is_empty()
        || !run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    let modified = exe
        .modified
        .map_or_else(|| "none".to_owned(), |nanos| nanos.to_string());
    Some(format!(
        "larp-safe-mode-marker=1\npath={path}\nsize={}\nmodified={modified}\nrun={run_id}\n{}",
        exe.size,
        if after_crash { "after=crash\n" } else { "" }
    ))
}

/// Parses version-1 markers, including older ones without a run identifier.
/// Every required field must occur exactly once; malformed markers are absent.
fn parse_marker(text: &str) -> Option<MarkerData> {
    let mut lines = text.lines();
    if lines.next()? != "larp-safe-mode-marker=1" {
        return None;
    }
    let (mut path, mut size, mut modified, mut run_id) = (None, None, None, None);
    let (mut run_seen, mut after_crash) = (false, false);
    for line in lines.filter(|line| !line.is_empty()) {
        let (key, value) = line.split_once('=')?;
        match key {
            "path" if path.is_none() => path = Some(PathBuf::from(value)),
            "size" if size.is_none() => size = Some(value.parse::<u64>().ok()?),
            "modified" if modified.is_none() => {
                modified = Some(if value == "none" {
                    None
                } else {
                    Some(value.parse::<u128>().ok()?)
                });
            }
            "run" if !run_seen => {
                run_seen = true;
                if value.is_empty()
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    return None;
                }
                run_id = Some(value.to_owned());
            }
            "after" if !after_crash && value == "crash" => after_crash = true,
            _ => return None,
        }
    }
    Some(MarkerData {
        exe: Executable {
            path: path?,
            size: size?,
            modified: modified?,
        },
        run_id,
        after_crash,
    })
}

/// How the run before this one ended, by its marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LastRun {
    /// Cleanly, or nothing is known of it.
    #[default]
    Ended,
    Crashed,
    /// It crashed, and was itself the start after a crash.
    CrashedAgain,
}

impl LastRun {
    pub fn crashed(self) -> bool {
        self != LastRun::Ended
    }

    /// What the start after it goes by: `refused` (`LARP_SAFE_MODE=0`,
    /// [`refuses_auto`]) counts a crash as a clean end.
    pub fn counted(self, refused: bool) -> Self {
        if refused { LastRun::Ended } else { self }
    }
}

static NEXT_MARKER_ID: AtomicU64 = AtomicU64::new(0);

/// Unique across simultaneous processes and repeated arms in one process.
fn next_marker_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT_MARKER_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// The sidecar lock: the run that holds it owns the marker, from its
/// recovery check through its own marker to its clean exit.
fn marker_lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    path.with_file_name(name)
}

fn open_marker_lock_file(path: &Path) -> std::io::Result<File> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    larp_core::ensure_outside_repo(dir).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(marker_lock_path(path))
}

/// Takes the sidecar lock without waiting. `Ok(None)`: another live run
/// holds it.
fn try_lock_marker(path: &Path) -> std::io::Result<Option<File>> {
    let file = open_marker_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Logged once when another run owns the marker.
fn log_marker_busy(path: &Path) {
    tracing::warn!(
        "safe mode: another larp run is using the crash marker in {}; crash recovery is skipped \
         for this start (no prompt, no marker written)",
        path.parent().unwrap_or(path).display()
    );
}

/// The marker's path in the cache.
pub fn marker_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(MARKER_FILE)
}

#[derive(Default)]
struct MarkerState {
    /// The sidecar lock. Taken without waiting by `previous` (or `arm`) and
    /// held through the recovery choice and this run's own marker until the
    /// clean exit's `clear`. The OS releases it if the process dies.
    lock: Option<File>,
    /// Another live run held the lock: this start skipped recovery and never
    /// writes or removes a marker.
    busy: bool,
    claimed: bool,
    claimed_run_id: Option<String>,
    /// What the claimed marker says of the run that left it.
    claimed_run: LastRun,
    armed_run_id: Option<String>,
}

/// A crash marker for one executable in a cache. One live run per cache owns
/// the marker through a sidecar lock; a run only removes the marker it wrote.
#[derive(Clone)]
pub struct CrashMarker {
    path: PathBuf,
    exe: Executable,
    /// This run is a start after a crash.
    after_crash: bool,
    state: Arc<Mutex<MarkerState>>,
}

impl CrashMarker {
    /// The marker for exe under cache_dir; None when the executable cannot
    /// be identified (the run then starts without one).
    pub fn new(cache_dir: &Path, exe: &Path) -> Option<Self> {
        Executable::of(exe).ok().map(|exe| Self {
            path: marker_path(cache_dir),
            exe,
            after_crash: false,
            state: Arc::new(Mutex::new(MarkerState::default())),
        })
    }

    /// The marker of a run that is itself a start after a crash (`crashed`),
    /// so that the next start can tell a second crash from a first.
    pub fn after(self, crashed: bool) -> Self {
        Self { after_crash: crashed, ..self }
    }

    /// Takes the sidecar lock without waiting and keeps it whether or not a
    /// marker is there, so no other launch can write a marker between this
    /// check and this run's own (`arm_for_run`). A matching marker is claimed
    /// until the recovery choice is resolved; if this process dies first, the
    /// OS releases the lock and the incident stays for the next start.
    ///
    /// When another live run holds the lock, its marker is not a crash: this
    /// start skips recovery (no prompt) and never writes or removes a marker.
    pub fn previous(&self) -> LastRun {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.claimed {
            return state.claimed_run;
        }
        if !self.hold_lock(&mut state) {
            return LastRun::Ended;
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return LastRun::Ended,
            Err(error) => {
                tracing::warn!(
                    "safe mode: crash marker {} not read ({error})",
                    self.path.display()
                );
                return LastRun::Ended;
            }
        };
        let Some(previous) = parse_marker(&text) else {
            if let Err(error) = remove_marker_file(&self.path) {
                tracing::warn!(
                    "safe mode: corrupt crash marker {} not removed ({error})",
                    self.path.display()
                );
            }
            return LastRun::Ended;
        };
        if previous.exe != self.exe {
            if let Err(error) = remove_marker_file(&self.path) {
                tracing::warn!(
                    "safe mode: stale crash marker {} not removed ({error})",
                    self.path.display()
                );
            }
            return LastRun::Ended;
        }
        state.claimed = true;
        state.claimed_run_id = previous.run_id;
        state.claimed_run = if previous.after_crash { LastRun::CrashedAgain } else { LastRun::Crashed };
        state.claimed_run
    }

    /// Holds the sidecar lock in `state`, taking it without waiting. False
    /// when another run holds it (logged once) or it cannot be opened.
    fn hold_lock(&self, state: &mut MarkerState) -> bool {
        if state.lock.is_some() {
            return true;
        }
        if state.busy {
            return false;
        }
        match try_lock_marker(&self.path) {
            Ok(Some(lock)) => {
                state.lock = Some(lock);
                true
            }
            Ok(None) => {
                state.busy = true;
                log_marker_busy(&self.path);
                false
            }
            Err(error) => {
                tracing::warn!(
                    "safe mode: crash marker {} not locked ({error})",
                    self.path.display()
                );
                false
            }
        }
    }

    /// Takes the marker a previous run may have left. A stale, truncated or
    /// corrupt marker is removed and gives [`LastRun::Ended`]. For the tests:
    /// a start keeps the claim until `arm_for_run` replaces it.
    #[cfg(test)]
    fn take_previous(&self) -> LastRun {
        let current = self.previous();
        self.clear();
        current
    }

    /// Writes a unique marker for this run atomically and keeps the sidecar
    /// lock for the run. The rename replaces a claimed incident in the same
    /// step, so resolving the choice and arming leave no gap for another
    /// launch. If the write fails, the claimed incident is still resolved and
    /// the lock is released: the run goes on without a marker.
    fn arm(&self) {
        let run_id = next_marker_id();
        let text = marker_text(&self.exe, &run_id, self.after_crash);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.hold_lock(&mut state) {
            return;
        }
        let Some(text) = text else {
            tracing::warn!(
                "safe mode: crash marker not written: the executable path cannot be stored"
            );
            self.clear_locked(&mut state);
            return;
        };
        if let Err(error) = write_atomic(&self.path, &text) {
            tracing::warn!(
                "safe mode: crash marker {} not written ({error})",
                self.path.display()
            );
            self.clear_locked(&mut state);
            return;
        }
        state.armed_run_id = Some(run_id);
        state.claimed = false;
        state.claimed_run_id = None;
    }

    /// Resolves the recovery choice and arms this run in one step, right
    /// after the choice and before mods load. Both orderly title shutdown
    /// and preload completion bypass the return from run().
    pub fn arm_for_run(&self) {
        use larp_hle::modules::lifecycle;

        self.arm();
        let marker = self.clone();
        lifecycle::on_orderly_shutdown(Box::new(move || marker.clear()));
        larp_gpu::pipeline::on_preload_exit(lifecycle::run_orderly_shutdown_hooks);
    }

    /// Removes only the marker this object claimed or armed, then releases
    /// the sidecar lock. A replacement written by another process is left
    /// untouched, even on a later clean shutdown of this run.
    pub fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.clear_locked(&mut state);
    }

    fn clear_locked(&self, state: &mut MarkerState) {
        let claimed = state.claimed;
        let expected_run_id = if claimed {
            state.claimed_run_id.clone()
        } else {
            state.armed_run_id.clone()
        };
        if !claimed && expected_run_id.is_none() {
            state.lock = None;
            return;
        }
        if !self.hold_lock(state) {
            return;
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                finish_marker_clear(state, claimed, &expected_run_id);
                state.lock = None;
                return;
            }
            Err(error) => {
                tracing::warn!(
                    "safe mode: crash marker {} not read for removal ({error})",
                    self.path.display()
                );
                state.lock = None;
                return;
            }
        };
        let owned = parse_marker(&text)
            .is_some_and(|marker| marker.exe == self.exe && marker.run_id == expected_run_id);
        if owned {
            if let Err(error) = remove_marker_file(&self.path) {
                tracing::warn!(
                    "safe mode: crash marker {} not removed ({error})",
                    self.path.display()
                );
                state.lock = None;
                return;
            }
        }
        finish_marker_clear(state, claimed, &expected_run_id);
        state.lock = None;
    }
}

fn finish_marker_clear(state: &mut MarkerState, claimed: bool, expected_run_id: &Option<String>) {
    if claimed {
        state.claimed = false;
        state.claimed_run_id = None;
        if state.armed_run_id == *expected_run_id {
            state.armed_run_id = None;
        }
    } else {
        state.armed_run_id = None;
    }
}

fn remove_marker_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    // The cache's own writes are checked the same way `cache_subdir` checks
    // them: a marker never creates a folder inside the source tree.
    larp_core::ensure_outside_repo(dir).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".{MARKER_FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// The overrides a Safe Mode start makes. `strict` implies `safe`.
///
/// Budgets and the console come from `given` where the command line set
/// them; where it did not, Safe Mode takes the conservative values. Safe
/// Mode is applied before the settings menu's choices, so it wins over
/// those (and over the environment) as intended.
pub fn plan(safe: bool, strict: bool, cache_dir: &Path, given: Given) -> Plan {
    let safe = safe || strict;
    if !safe {
        return Plan {
            safe: false,
            strict: false,
            console: given.console,
            stream_budget: given.stream_budget,
            card_budget: given.card_budget,
            overrides: Vec::new(),
            left_alone: Vec::new(),
            given,
            from_previous_crash: false,
            optiscaler: None,
        };
    }

    let mut overrides = vec![
        Override {
            var: "LARP_DRIVER_CACHE_FILL",
            value: "0".to_owned(),
            why: "no background driver pipeline creation while recovering a crash",
        },
        Override {
            var: "LARP_BIND_SPARE_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary spare-pool retention policy",
        },
        Override {
            var: "LARP_OVERLAY_CARD_IDLE_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary overlay card-copy retention policy",
        },
        Override {
            var: "LARP_NO_MODS",
            value: "1".to_owned(),
            why: "no mods are loaded; a mod can crash the title",
        },
        Override {
            var: "LARP_RR_IDLE_GUIDES_TRIM",
            value: "0".to_owned(),
            why: "keep the normal RR guide lifetime",
        },
        Override {
            var: "LARP_MFG_UNLOCKER",
            value: "0".to_owned(),
            why: "MFG Unlocker off: its loader is not asked",
        },
        Override {
            var: "LARP_RT_DECODE_IDLE_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary ray-tracing decode page cache policy",
        },
        Override {
            var: "LARP_MFG_UNLOCKER_DLL",
            value: String::new(),
            why: "no external MFG Unlocker DLL is named",
        },
        Override {
            var: "LARP_NIS_IDLE_COPY_TRIM",
            value: "0".to_owned(),
            why: "the sharpening copy keeps its established lifetime",
        },
        Override {
            var: "LARP_ADAPTIVE_CARD_HEAPS",
            value: "0".to_owned(),
            why: "restore normal device-local heap growth while recovering",
        },
        // It only saves card memory, so it is off while recovering.
        Override {
            var: "LARP_LOCAL_SPARE_PRESSURE_TRIM",
            value: "0".to_owned(),
            why: "restore ordinary empty heap retirement while recovering",
        },
        Override {
            var: "LARP_STABILISE_LAZY_HISTORY",
            value: "0".to_owned(),
            why: "experimental stabiliser history allocation off",
        },
        Override {
            var: "LARP_FRAME_GENERATION",
            value: "off".to_owned(),
            why: "frame generation off; its path touches the upscaler and reflex hooks",
        },
        // It only saves card memory, so it is off while recovering.
        Override {
            var: "LARP_SL_UI_IDLE_SPARES",
            value: "0".to_owned(),
            why: "keep the ordinary Streamline UI ring lifetime",
        },
        Override {
            var: "LARP_MVFG_SCALED_DEPTH_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary MVFG scaled depth scratch lifetime",
        },
        Override {
            var: "LARP_MVFG_HISTORY_MEMBER_REUSE",
            value: "0".to_owned(),
            why: "experimental MVFG history copy reuse off",
        },
        Override {
            var: "LARP_FG_PICTURE_REUSE",
            value: "0".to_owned(),
            why: "experimental frame-generation picture reuse off",
        },
        // It only saves card memory, so it is off while recovering.
        Override {
            var: "LARP_FG_PARKED_MVFG_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary manual MVFG context lifetime",
        },
        Override {
            var: "LARP_STAGING_CARD_CAP",
            value: "0".to_owned(),
            why: "restore uncapped staging and normal idle retirement while recovering",
        },
        Override {
            var: "LARP_DISPLAY_MODE",
            value: "windowed".to_owned(),
            why: "windowed, so a swap-chain or fullscreen mode is not the cause",
        },
        Override {
            var: "LARP_FG_HUDLESS_LAZY",
            value: "0".to_owned(),
            why: "experimental leased HUD-less capture off",
        },
        Override {
            var: "LARP_RT_SPARSE_PREBUILT",
            value: "0".to_owned(),
            why: "restore whole prebuilt ray tracing slabs instead of experimental tile backing",
        },
        Override {
            var: "LARP_RT_POSITIONS_STEP_KB",
            value: "1024".to_owned(),
            why: "restore the default ray tracing positions backing granularity",
        },
        Override {
            var: "LARP_RT_COMPACT_PREBUILT",
            value: "0".to_owned(),
            why: "keep prebuilt ray tracing structures as they are built, with no copies on the card",
        },
        Override {
            var: PIPELINE_CACHE_VAR,
            value: pipelines_dir(cache_dir).to_string_lossy().into_owned(),
            why: "a separate pipeline cache; stale or corrupt normal caches are not read",
        },
        Override {
            var: "LARP_RR_HIT_IDLE_TRIM",
            value: "0".to_owned(),
            why: "keep the ordinary ray reconstruction hit snapshot cache policy",
        },
    ];
    if strict {
        overrides.extend([
            Override {
                var: "LARP_UPSCALER",
                value: "off".to_owned(),
                why: "the title's own upscaler path; DLSS/FSR is off",
            },
            Override {
                var: "LARP_SHADER_REPLACE",
                value: "0".to_owned(),
                why: "every shader as translated, no replacement shaders",
            },
        ]);
    }

    // Chosen in `main` before the arguments are parsed, so `--safe-strict`
    // cannot set it; leave it out rather than move `agility::choose`.
    let mut left_alone = Vec::new();
    if strict {
        left_alone.push((
            "LARP_AGILITY",
            "the Agility SDK runtime is chosen before the command line is read",
        ));
    }

    Plan {
        safe: true,
        strict,
        console: given.console.or(Some(Console::SeriesS)),
        stream_budget: given.stream_budget.or(Some(STREAM_BUDGET_MB)),
        card_budget: given.card_budget.or(Some(CARD_BUDGET_MB)),
        overrides,
        left_alone,
        given,
        from_previous_crash: false,
        optiscaler: None,
    }
}

/// Puts the plan's variables in place and prints its banner to stdout and
/// the log. Call at the start of `run`, before the settings menu reads or
/// writes the environment and before a mod, the advisor or the title does.
pub fn apply(plan: &Plan) {
    if !plan.safe {
        return;
    }
    for o in &plan.overrides {
        // SAFETY: at the start of `run`, before any thread of ours reads
        // the environment.
        unsafe { std::env::set_var(o.var, &o.value) };
    }
    // The settings menu says of these that Safe Mode set them.
    larp_hle::settings::set_by_safe_mode(plan.overrides.iter().map(|o| o.var).collect());
    for line in banner(plan).lines() {
        println!("{line}");
        tracing::info!("{line}");
    }
}

/// The banner: every override and why, the budgets and console in effect,
/// and anything Safe Mode could not turn off. Empty when not in Safe Mode.
pub fn banner(plan: &Plan) -> String {
    if !plan.safe {
        return String::new();
    }
    let mut text = String::new();
    text.push_str(if plan.strict {
        "SAFE MODE (strict): crash-recovery overrides for this run only\n"
    } else {
        "SAFE MODE: crash-recovery overrides for this run only\n"
    });
    if plan.from_previous_crash {
        text.push_str(
            "  reason                        the previous run of this executable ended without a clean exit (crash marker)\n",
        );
        text.push_str(
            "  skip recovery prompt         set LARP_SAFE_MODE=0 before the next start\n",
        );
        if !plan.strict {
            match (plan.stream_budget, plan.card_budget) {
                (None, None) => text.push_str(&format!(
                    "  budgets                       not lowered: the settings menu's or larp's usual ones; Safe Mode's {STREAM_BUDGET_MB} MB stream budget stops the title in its streaming deadlock check\n",
                )),
                (None, Some(_)) => text.push_str(&format!(
                    "  stream budget                 not lowered: the settings menu's or larp's usual one; Safe Mode's {STREAM_BUDGET_MB} MB stream budget stops the title in its streaming deadlock check\n",
                )),
                (Some(_), None) => text.push_str(
                    "  card budget                   not lowered: the settings menu's or larp's usual one\n",
                ),
                (Some(_), Some(_)) => {}
            }
        }
        if !plan.strict && plan.keeps_the_normal_pipeline_cache() {
            text.push_str(
                "  pipeline cache                the normal one is kept (blobs and drawn list reused); --safe uses a separate safe-pipelines cache\n",
            );
        }
        if !plan.strict && plan.console.is_none() {
            text.push_str(
                "  console                       not changed: the settings menu's choice, else Series X\n",
            );
        }
    }
    for o in &plan.overrides {
        let shown = if o.value.is_empty() {
            format!("{}=", o.var)
        } else {
            format!("{}={}", o.var, o.value)
        };
        text.push_str(&format!("  {shown:<32}  {}\n", o.why));
    }
    let from = |given: bool| {
        if given {
            "the command line's"
        } else {
            "the command line gave none"
        }
    };
    if let Some(mb) = plan.stream_budget {
        text.push_str(&format!(
            "  {:<32}  {} MB ({})\n",
            "stream budget",
            mb,
            from(plan.given.stream_budget.is_some())
        ));
    }
    if let Some(mb) = plan.card_budget {
        text.push_str(&format!(
            "  {:<32}  {} MB ({})\n",
            "card budget",
            mb,
            from(plan.given.card_budget.is_some())
        ));
    }
    if let Some(console) = plan.console {
        text.push_str(&format!(
            "  {:<32}  {} ({})\n",
            "console",
            console_name(console),
            from(plan.given.console.is_some())
        ));
    }
    for (var, why) in &plan.left_alone {
        text.push_str(&format!("  {:<32}  not changed: {why}\n", var));
    }
    if let Some(opti) = &plan.optiscaler {
        let file = &opti.file;
        let label = format!("{file} (OptiScaler)");
        text.push_str(&format!(
            "  {label:<32}  not changed: Windows loads a DLL of this name from larp.exe's folder; Safe Mode cannot keep it out. \
             Rename {file} (e.g. to {file}.off) to start without OptiScaler\n"
        ));
        if let Some((input, output)) = &opti.own_frame_generation {
            text.push_str(&format!(
                "  {:<32}  not changed: on in OptiScaler.ini (FGInput={input}, FGOutput={output}); \
                 it generates frames whatever LARP_FRAME_GENERATION says\n",
                "OptiScaler frame generation"
            ));
        }
    }
    text
}

fn console_name(console: Console) -> &'static str {
    match console {
        Console::SeriesX => "Series X",
        Console::SeriesS => "Series S",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_off_refuses_the_markers_automatic_safe_mode() {
        // #6366: under Proton the process is killed, the marker stays, and
        // every start is Safe Mode with nothing able to refuse it.
        assert!(refuses_auto(Some("0")));
        assert!(refuses_auto(Some(" off ")));
        assert!(refuses_auto(Some("False")));
        assert!(refuses_auto(Some("NO")));
        // Unset is not a refusal: an absent variable cannot mean "never".
        assert!(!refuses_auto(None));
        assert!(!refuses_auto(Some("")));
        assert!(!refuses_auto(Some("1")));
        assert!(!refuses_auto(Some("yes")));
        // The same string, read as a request: `0` asks for no Safe Mode.
        assert_eq!(env_flags(Some("0"), None), (false, false));
        assert_eq!(env_flags(Some("0"), Some("1")), (true, true));
    }

    fn cache() -> PathBuf {
        std::env::temp_dir().join("larp-safe-mode-cache")
    }

    fn value<'a>(plan: &'a Plan, var: &str) -> Option<&'a str> {
        plan.overrides
            .iter()
            .find(|o| o.var == var)
            .map(|o| o.value.as_str())
    }

    fn safe_plan() -> Plan {
        plan(true, false, &cache(), Given::default())
    }

    #[test]
    fn without_safe_mode_nothing_is_overridden() {
        let given = Given {
            console: Some(Console::SeriesX),
            stream_budget: Some(3000),
            card_budget: Some(5000),
        };
        let plan = plan(false, false, &cache(), given);
        assert!(!plan.safe);
        assert!(plan.overrides.is_empty());
        assert!(plan.left_alone.is_empty());
        assert_eq!(plan.console, Some(Console::SeriesX));
        assert_eq!(plan.stream_budget, Some(3000));
        assert_eq!(plan.card_budget, Some(5000));
        assert_eq!(banner(&plan), "");
    }

    #[test]
    fn safe_mode_forces_staging_card_policy_off() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_STAGING_CARD_CAP"), None);
        for strict in [false, true] {
            let safe = plan(true, strict, &cache(), Given::default());
            assert_eq!(value(&safe, "LARP_STAGING_CARD_CAP"), Some("0"));
        }
        let marker = plan(true, false, &cache(), Given::default()).from_previous_crash(false);
        assert_eq!(value(&marker, "LARP_PIPELINE_CACHE_DIR"), None);
        assert_eq!(value(&marker, "LARP_STAGING_CARD_CAP"), Some("0"));
    }

    #[test]
    fn safe_turns_off_the_optional_pieces() {
        let plan = safe_plan();
        assert_eq!(value(&plan, "LARP_RR_IDLE_GUIDES_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_BIND_SPARE_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_NO_MODS"), Some("1"));
        assert_eq!(value(&plan, "LARP_STABILISE_LAZY_HISTORY"), Some("0"));
        assert_eq!(value(&plan, "LARP_MFG_UNLOCKER"), Some("0"));
        assert_eq!(value(&plan, "LARP_FG_PARKED_MVFG_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_MFG_UNLOCKER_DLL"), Some(""));
        assert_eq!(value(&plan, "LARP_NIS_IDLE_COPY_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_FRAME_GENERATION"), Some("off"));
        assert_eq!(value(&plan, "LARP_MVFG_HISTORY_MEMBER_REUSE"), Some("0"));
        assert_eq!(value(&plan, "LARP_FG_PICTURE_REUSE"), Some("0"));
        assert_eq!(value(&plan, "LARP_FG_HUDLESS_LAZY"), Some("0"));
        assert_eq!(value(&plan, "LARP_DISPLAY_MODE"), Some("windowed"));
        assert_eq!(value(&plan, "LARP_SL_UI_IDLE_SPARES"), Some("0"));
        assert_eq!(
            value(&plan, "LARP_PIPELINE_CACHE_DIR"),
            Some(cache().join("safe-pipelines").to_string_lossy().as_ref())
        );
        // The upscaler and the replacement shaders are strict's.
        assert_eq!(value(&plan, "LARP_UPSCALER"), None);
        assert_eq!(value(&plan, "LARP_SHADER_REPLACE"), None);
        assert!(plan.left_alone.is_empty());
    }

    #[test]
    fn safe_mode_forces_adaptive_card_heaps_off() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_ADAPTIVE_CARD_HEAPS"), None);
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let mode = plan(safe, strict, &cache(), Given::default());
            assert_eq!(value(&mode, "LARP_ADAPTIVE_CARD_HEAPS"), Some("0"));
            assert_eq!(mode.overrides.iter().filter(|o| o.var == "LARP_ADAPTIVE_CARD_HEAPS").count(), 1);

        }
        let marker = plan(true, false, &cache(), Given::default()).from_previous_crash(false);
        assert_eq!(value(&marker, "LARP_ADAPTIVE_CARD_HEAPS"), Some("0"));
        assert_eq!(marker.overrides.iter().filter(|o| o.var == "LARP_ADAPTIVE_CARD_HEAPS").count(), 1);
    }

    #[test]
    fn safe_mode_forces_local_spare_pressure_trim_off() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_LOCAL_SPARE_PRESSURE_TRIM"), None);
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let mode = plan(safe, strict, &cache(), Given::default());
            assert_eq!(value(&mode, "LARP_LOCAL_SPARE_PRESSURE_TRIM"), Some("0"));
        }
        let marker = plan(true, false, &cache(), Given::default()).from_previous_crash(false);
        assert_eq!(value(&marker, "LARP_LOCAL_SPARE_PRESSURE_TRIM"), Some("0"));
    }

    #[test]
    fn strict_adds_no_upscaler_and_no_replacement_shaders() {
        let plan = plan(true, true, &cache(), Given::default());
        assert!(plan.strict);
        assert_eq!(value(&plan, "LARP_UPSCALER"), Some("off"));
        assert_eq!(value(&plan, "LARP_SHADER_REPLACE"), Some("0"));
        // Already safe's, not a duplicate.
        assert_eq!(
            plan.overrides
                .iter()
                .filter(|o| o.var == "LARP_MFG_UNLOCKER")
                .count(),
            1
        );
        // The one thing strict cannot apply early enough is said.
        assert_eq!(plan.left_alone.len(), 1);
        assert_eq!(plan.left_alone[0].0, "LARP_AGILITY");
    }

    #[test]
    fn safe_recovery_disables_experimental_decode_idle_trim() {
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let p = plan(safe, strict, &cache(), Given::default());
            for p in [p.clone(), p.clone().from_previous_crash(false), p.from_previous_crash(true)] {
                assert_eq!(value(&p, "LARP_RT_DECODE_IDLE_TRIM"), Some("0"));
                assert_eq!(p.overrides.iter().filter(|o| o.var == "LARP_RT_DECODE_IDLE_TRIM").count(), 1);
            }
        }
        assert_eq!(value(&plan(false, false, &cache(), Given::default()), "LARP_RT_DECODE_IDLE_TRIM"), None);
    }

    #[test]
    fn strict_alone_is_safe_too() {
        let plan = plan(false, true, &cache(), Given::default());
        assert!(plan.safe && plan.strict);
        assert_eq!(value(&plan, "LARP_NIS_IDLE_COPY_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_BIND_SPARE_TRIM"), Some("0"));
        assert_eq!(value(&plan, "LARP_NO_MODS"), Some("1"));
        assert_eq!(value(&plan, "LARP_UPSCALER"), Some("off"));
    }

    #[test]
    fn safe_recovery_disables_experimental_sparse_prebuilt() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_RT_SPARSE_PREBUILT"), None);
        for safe in [
            plan(true, false, &cache(), Given::default()),
            plan(true, true, &cache(), Given::default()),
            plan(false, true, &cache(), Given::default()),
            plan(true, false, &cache(), Given::default()).from_previous_crash(false),
            plan(true, false, &cache(), Given::default()).from_previous_crash(true),
            plan(true, true, &cache(), Given::default()).from_previous_crash(false),
        ] {
            let entries: Vec<_> = safe.overrides.iter()
                .filter(|o| o.var == "LARP_RT_SPARSE_PREBUILT")
                .map(|o| o.value.as_str())
                .collect();
            assert_eq!(entries, ["0"]);
        }
    }

    #[test]
    fn safe_recovery_restores_default_positions_backing_step() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_RT_POSITIONS_STEP_KB"), None);
        for safe in [
            plan(true, false, &cache(), Given::default()),
            plan(true, true, &cache(), Given::default()),
            plan(false, true, &cache(), Given::default()),
            plan(true, false, &cache(), Given::default()).from_previous_crash(false),
            plan(true, false, &cache(), Given::default()).from_previous_crash(true),
            plan(true, true, &cache(), Given::default()).from_previous_crash(false),
        ] {
            let entries: Vec<_> = safe.overrides.iter()
                .filter(|o| o.var == "LARP_RT_POSITIONS_STEP_KB")
                .map(|o| o.value.as_str())
                .collect();
            assert_eq!(entries, ["1024"]);
        }
    }

    #[test]
    fn safe_mode_compacts_no_prebuilt_structures() {
        assert_eq!(value(&plan(false, false, &cache(), Given::default()), "LARP_RT_COMPACT_PREBUILT"), None);
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let mode = plan(safe, strict, &cache(), Given::default());
            assert_eq!(value(&mode, "LARP_RT_COMPACT_PREBUILT"), Some("0"));
        }
    }

    #[test]
    fn safe_defaults_the_budgets_and_the_console() {
        let plan = safe_plan();
        assert_eq!(plan.stream_budget, Some(STREAM_BUDGET_MB));
        assert_eq!(plan.card_budget, Some(CARD_BUDGET_MB));
        assert_eq!(plan.console, Some(Console::SeriesS));
        assert_eq!(STREAM_BUDGET_MB, 2000);
        assert_eq!(CARD_BUDGET_MB, 4096);
    }

    #[test]
    fn safe_recovery_disables_experimental_hit_snapshot_trim() {
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let p = plan(safe, strict, &cache(), Given::default());
            for p in [p.clone(), p.clone().from_previous_crash(false), p.from_previous_crash(true)] {
                assert_eq!(value(&p, "LARP_RR_HIT_IDLE_TRIM"), Some("0"));
                assert_eq!(p.overrides.iter().filter(|o| o.var == "LARP_RR_HIT_IDLE_TRIM").count(), 1);
            }
        }
        assert_eq!(value(&plan(false, false, &cache(), Given::default()), "LARP_RR_HIT_IDLE_TRIM"), None);
    }

    #[test]
    fn the_command_lines_budgets_and_console_are_kept() {
        let given = Given {
            console: Some(Console::SeriesX),
            stream_budget: Some(3000),
            card_budget: Some(5000),
        };
        let plan = plan(true, false, &cache(), given);
        assert_eq!(plan.stream_budget, Some(3000));
        assert_eq!(plan.card_budget, Some(5000));
        assert_eq!(plan.console, Some(Console::SeriesX));
        // Every safe override is still applied.
        assert_eq!(value(&plan, "LARP_NO_MODS"), Some("1"));
        assert_eq!(value(&plan, "LARP_FRAME_GENERATION"), Some("off"));
    }

    #[test]
    fn driver_cache_fill_is_disabled_only_in_safe_mode() {
        let normal = plan(false, false, &cache(), Given::default());
        assert_eq!(value(&normal, "LARP_DRIVER_CACHE_FILL"), None);
        for strict in [false, true] {
            let safe = plan(true, strict, &cache(), Given::default());
            assert_eq!(value(&safe, "LARP_DRIVER_CACHE_FILL"), Some("0"));
        }
        let marker = plan(true, false, &cache(), Given::default()).from_previous_crash(false);
        assert_eq!(value(&marker, "LARP_PIPELINE_CACHE_DIR"), None);
        assert_eq!(value(&marker, "LARP_DRIVER_CACHE_FILL"), Some("0"));
    }

    #[test]
    fn the_safe_pipeline_cache_is_beside_the_normal_one_and_outside_the_tree() {
        let safe = pipelines_dir(&cache());
        assert_eq!(safe, cache().join("safe-pipelines"));
        assert_ne!(safe, cache().join("pipelines"));
        assert!(!safe.starts_with(env!("CARGO_MANIFEST_DIR")));
        assert!(larp_core::ensure_outside_repo(&safe).is_ok());
    }

    #[test]
    fn safe_recovery_disables_experimental_scaled_depth_trim() {
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let p = plan(safe, strict, &cache(), Given::default());
            for p in [p.clone(), p.clone().from_previous_crash(false), p.from_previous_crash(true)] {
                assert_eq!(value(&p, "LARP_MVFG_SCALED_DEPTH_TRIM"), Some("0"));
                assert_eq!(p.overrides.iter().filter(|o| o.var == "LARP_MVFG_SCALED_DEPTH_TRIM").count(), 1);
            }
        }
        assert_eq!(value(&plan(false, false, &cache(), Given::default()), "LARP_MVFG_SCALED_DEPTH_TRIM"), None);
    }

    #[test]
    fn the_banner_lists_every_override_budget_and_console() {
        let text = banner(&safe_plan());
        for important in [
            "SAFE MODE",
            "LARP_BIND_SPARE_TRIM=0",
            "LARP_NO_MODS=1",
            "LARP_MFG_UNLOCKER=0",
            "LARP_STABILISE_LAZY_HISTORY=0",
            "LARP_ADAPTIVE_CARD_HEAPS=0",
            "LARP_LOCAL_SPARE_PRESSURE_TRIM=0",
            "LARP_FRAME_GENERATION=off",
            "LARP_MVFG_HISTORY_MEMBER_REUSE=0",
            "LARP_FG_PICTURE_REUSE=0",
            "LARP_FG_HUDLESS_LAZY=0",
            "LARP_DISPLAY_MODE=windowed",
            "LARP_STAGING_CARD_CAP=0",
            "safe-pipelines",
            "2000 MB",
            "4096 MB",
            "Series S",
        ] {
            assert!(text.contains(important), "{important} not in:\n{text}");
        }
        assert!(!text.contains("LARP_UPSCALER=off"), "{text}");
    }

    #[test]
    fn the_strict_banner_names_what_it_adds_and_what_it_leaves_alone() {
        let text = banner(&plan(true, true, &cache(), Given::default()));
        assert!(text.contains("SAFE MODE (strict)"), "{text}");
        assert!(text.contains("LARP_UPSCALER=off"), "{text}");
        assert!(text.contains("LARP_SHADER_REPLACE=0"), "{text}");
        assert!(text.contains("LARP_AGILITY"), "{text}");
        assert!(text.contains("not changed"), "{text}");
    }

    #[test]
    fn safe_recovery_turns_off_overlay_idle_card_trim() {
        for (safe, strict) in [(true, false), (true, true), (false, true)] {
            let p = plan(safe, strict, &cache(), Given::default());
            for p in [p.clone(), p.from_previous_crash(false)] {
                assert_eq!(value(&p, "LARP_OVERLAY_CARD_IDLE_TRIM"), Some("0"));
                assert_eq!(p.overrides.iter().filter(|o| o.var == "LARP_OVERLAY_CARD_IDLE_TRIM").count(), 1);
            }
        }
        assert_eq!(value(&plan(false, false, &cache(), Given::default()), "LARP_OVERLAY_CARD_IDLE_TRIM"), None);
    }

    #[test]
    fn the_banner_says_when_the_command_line_gave_a_value() {
        let given = Given {
            console: Some(Console::SeriesX),
            stream_budget: Some(3000),
            card_budget: Some(5000),
        };
        let text = banner(&plan(true, false, &cache(), given));
        assert!(text.contains("3000 MB (the command line's)"), "{text}");
        assert!(text.contains("5000 MB (the command line's)"), "{text}");
        assert!(text.contains("Series X (the command line's)"), "{text}");
        assert!(
            !text.contains("2000 MB"),
            "the default replaced the command line's: {text}"
        );
    }

    fn beside(name: &str) -> PathBuf {
        Path::new("Larp").join("bin").join(name)
    }

    #[test]
    fn optiscaler_beside_larp_is_named_with_how_to_start_without_it() {
        let without = banner(&safe_plan());
        assert!(!without.contains("OptiScaler"), "{without}");
        // Off, or answering for larp's own frame generation (off in Safe
        // Mode): the DLL is named, no frame generation of its own.
        for ini in [
            None,
            Some("[FrameGen]\nEnabled=false\nFGInput=upscaler\nFGOutput=fsrfg\n"),
            Some("[FrameGen]\nEnabled=true\nFGInput=dlssg\nFGOutput=xefg\n"),
        ] {
            let ini = ini.map(crate::fgtools::parse_ini);
            let found = OptiScalerBeside::of(&beside("dxgi.dll"), ini.as_ref());
            assert_eq!(
                found.as_ref().map(|o| o.own_frame_generation.is_some()),
                Some(false),
                "{ini:?}"
            );
            let text = banner(&safe_plan().with_optiscaler(found));
            assert!(text.contains("dxgi.dll (OptiScaler)"), "{text}");
            assert!(text.contains("not changed: Windows loads"), "{text}");
            assert!(text.contains("Safe Mode cannot keep it out"), "{text}");
            assert!(text.contains("Rename dxgi.dll"), "{text}");
            assert!(!text.contains("OptiScaler frame generation"), "{text}");
        }
        // Generating by itself: also said, with what its file says.
        let ini = crate::fgtools::parse_ini(
            "[FrameGen]\nEnabled=true\nFGInput=upscaler\nFGOutput=fsrfg\n",
        );
        let found = OptiScalerBeside::of(&beside("dxgi.dll"), Some(&ini));
        assert_eq!(
            found.as_ref().and_then(|o| o.own_frame_generation.clone()),
            Some(("upscaler".to_owned(), "fsrfg".to_owned()))
        );
        let text = banner(&safe_plan().with_optiscaler(found));
        assert!(text.contains("dxgi.dll (OptiScaler)"), "{text}");
        assert!(text.contains("OptiScaler frame generation"), "{text}");
        assert!(text.contains("FGInput=upscaler, FGOutput=fsrfg"), "{text}");
    }

    #[test]
    fn optiscaler_under_its_own_name_or_outside_safe_mode_adds_nothing() {
        assert_eq!(OptiScalerBeside::of(&beside("OptiScaler.dll"), None), None);
        assert_eq!(OptiScalerBeside::of(&beside("optiscaler.asi"), None), None);
        // Another Windows DLL name is said as it is installed.
        assert_eq!(
            OptiScalerBeside::of(&beside("winmm.dll"), None).map(|o| o.file),
            Some("winmm.dll".to_owned())
        );
        let found = OptiScalerBeside::of(&beside("dxgi.dll"), None);
        assert!(found.is_some());
        let not_safe = plan(false, false, &cache(), Given::default()).with_optiscaler(found);
        assert_eq!(banner(&not_safe), "");
    }

    #[test]
    fn safe_mode_and_strict_mode_come_from_the_environment() {
        for on in ["1", "true", "on", "yes", " TRUE "] {
            assert_eq!(env_flags(Some(on), None), (true, false), "{on:?}");
            assert_eq!(env_flags(None, Some(on)), (true, true), "{on:?}");
        }
        for off in ["", "0", "false", "no", "off"] {
            assert_eq!(env_flags(Some(off), Some(off)), (false, false), "{off:?}");
        }
        assert_eq!(env_flags(None, None), (false, false));
    }

    #[cfg(windows)]
    #[test]
    fn windows_recovery_dialog_includes_a_cancel_button() {
        use windows_sys::Win32::UI::WindowsAndMessaging::MB_YESNOCANCEL;

        assert_eq!(
            recovery_message_box_style() & MB_YESNOCANCEL,
            MB_YESNOCANCEL
        );
    }

    #[cfg(windows)]
    #[test]
    fn cancelling_or_closing_the_windows_recovery_dialog_starts_normally() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDNO, IDYES};

        for (result, prompt, choice) in [
            (IDYES, RecoveryPrompt::Normal, RecoveryChoice::Normal),
            (IDNO, RecoveryPrompt::SafeMode, RecoveryChoice::SafeMode),
            (IDCANCEL, RecoveryPrompt::Dismissed, RecoveryChoice::Normal),
            (0, RecoveryPrompt::NotShown, RecoveryChoice::Normal),
        ] {
            assert_eq!(
                recovery_prompt_from_message_box_result(result),
                prompt,
                "{result}"
            );
            assert_eq!(prompt.choice(), choice, "{result}");
        }
        assert_eq!(
            RecoveryPrompt::NotInteractive.choice(),
            RecoveryChoice::Normal
        );
    }

    /// The reviewer's noninteractive start: without a visible window station
    /// the dialog is never opened, so the start cannot wait on it.
    #[cfg(windows)]
    #[test]
    fn the_recovery_dialog_is_only_opened_on_a_visible_window_station() {
        use std::cell::Cell;
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDNO, IDYES};

        let opened = Cell::new(0);
        let dialog = |result: i32| {
            opened.set(opened.get() + 1);
            result
        };
        assert_eq!(
            recovery_prompt_with(|| false, || dialog(IDNO)),
            RecoveryPrompt::NotInteractive
        );
        assert_eq!(
            opened.get(),
            0,
            "no dialog without a visible window station"
        );

        for (result, prompt) in [
            (IDYES, RecoveryPrompt::Normal),
            (IDNO, RecoveryPrompt::SafeMode),
            (IDCANCEL, RecoveryPrompt::Dismissed),
            (0, RecoveryPrompt::NotShown),
        ] {
            opened.set(0);
            assert_eq!(
                recovery_prompt_with(|| true, || dialog(result)),
                prompt,
                "{result}"
            );
            assert_eq!(opened.get(), 1, "{result}: the dialog is opened once");
        }
    }

    /// Every outcome of the prompt, for the tests that go through them all.
    const PROMPTS: [RecoveryPrompt; 5] = [
        RecoveryPrompt::Normal,
        RecoveryPrompt::SafeMode,
        RecoveryPrompt::Dismissed,
        RecoveryPrompt::NotInteractive,
        RecoveryPrompt::NotShown,
    ];

    #[test]
    fn the_recovery_choice_is_offered_once_and_only_for_an_undecided_incident() {
        use std::cell::Cell;

        let asked = Cell::new(0);
        let decide = |marker_asked, auto_refused, explicit_safe, answer| {
            asked.set(0);
            let recovery = Recovery::decide(marker_asked, auto_refused, explicit_safe, || {
                asked.set(asked.get() + 1);
                answer
            });
            (recovery, asked.get())
        };

        for answer in PROMPTS {
            // No incident: nothing is asked, whatever else is set.
            for (auto_refused, explicit_safe) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                assert_eq!(
                    decide(false, auto_refused, explicit_safe, answer),
                    (Recovery::NoIncident, 0)
                );
            }
            // An explicit off, or Safe Mode asked for, decides without asking.
            assert_eq!(decide(true, true, false, answer), (Recovery::Refused, 0));
            assert_eq!(decide(true, true, true, answer), (Recovery::Refused, 0));
            assert_eq!(
                decide(true, false, true, answer),
                (Recovery::AlreadySafe, 0)
            );
            // Otherwise the incident is offered exactly once.
            assert_eq!(
                decide(true, false, false, answer),
                (Recovery::Prompted(answer), 1)
            );
            assert_eq!(
                Recovery::Prompted(answer).safe_mode(),
                answer == RecoveryPrompt::SafeMode,
                "{answer:?}: only the Safe Mode answer turns it on"
            );
        }
        for decided in [
            Recovery::NoIncident,
            Recovery::Refused,
            Recovery::AlreadySafe,
        ] {
            assert!(
                !decided.safe_mode(),
                "{decided:?} leaves Safe Mode to the request"
            );
        }
    }

    #[test]
    fn every_incident_is_named_in_the_log_and_a_clean_start_is_silent() {
        assert_eq!(Recovery::NoIncident.log_line(), None);
        let mut lines: Vec<&str> = [Recovery::Refused, Recovery::AlreadySafe]
            .into_iter()
            .chain(PROMPTS.map(Recovery::Prompted))
            .map(|recovery| recovery.log_line().expect("a line for every incident"))
            .collect();
        assert!(
            lines.iter().all(|line| line.starts_with("safe mode: ")),
            "{lines:?}"
        );
        let normal = Recovery::Prompted(RecoveryPrompt::Normal)
            .log_line()
            .unwrap();
        let safe = Recovery::Prompted(RecoveryPrompt::SafeMode)
            .log_line()
            .unwrap();
        assert!(
            normal.ends_with("recovery choice: start normally"),
            "{normal}"
        );
        assert!(
            safe.contains("recovery choice: start in Safe Mode"),
            "{safe}"
        );
        let count = lines.len();
        lines.sort_unstable();
        lines.dedup();
        assert_eq!(lines.len(), count, "each outcome has its own line");
    }

    #[test]
    fn a_previous_marker_stays_available_until_the_recovery_choice_is_resolved() {
        let dir = Scratch::new("pending-choice");
        let exe = write_exe(dir.path(), b"build 1");
        let marker = CrashMarker::new(dir.path(), &exe).expect("a marker");
        marker.arm();

        assert!(marker.previous().crashed(), "the matching marker is detected");
        assert!(
            marker.path.exists(),
            "reading the marker does not consume it"
        );
        assert!(
            marker.take_previous().crashed(),
            "the decision consumes the old marker"
        );
        assert!(!marker.path.exists(), "the resolved marker is removed");
        assert!(!marker.previous().crashed(), "the same incident cannot prompt again");
    }

    /// A folder of this test's own, removed at the end.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "larp-safe-mode-marker-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("the test folder");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_exe(dir: &Path, bytes: &[u8]) -> PathBuf {
        let exe = dir.join("game_scarlett_master.exe");
        std::fs::write(&exe, bytes).expect("the test executable");
        exe
    }

    #[test]
    fn a_clean_exit_clears_the_crash_marker() {
        let dir = Scratch::new("clean");
        let exe = write_exe(dir.path(), b"build 1");
        // The cache folder is made by the first marker write.
        let cache = dir.path().join("cache");
        let marker = CrashMarker::new(&cache, &exe).expect("a marker");
        marker.arm();
        assert!(marker.path.exists(), "armed before the title starts");
        marker.clear();
        assert!(!marker.path.exists(), "removed on a clean return");
        assert!(
            !marker.take_previous().crashed(),
            "nothing is left to ask for safe mode"
        );
    }

    #[test]
    fn preload_exit_only_clears_the_marker_on_success() {
        // Run the real process exit in a child, with its own shutdown hooks.
        let exe = std::env::current_exe().unwrap();
        if let Some(cache) = std::env::var_os("TEST_PRELOAD_MARKER_DIR") {
            let cache = PathBuf::from(cache);
            let marker = CrashMarker::new(&cache, &exe).unwrap();
            marker.arm_for_run();
            assert!(marker.path.exists());
            if cache.ends_with("interrupted") {
                std::process::exit(17);
            }
            larp_gpu::pipeline::preload_done(0);
        }

        let dir = Scratch::new("preload");
        for (case, code) in [("interrupted", 17), ("complete", 0)] {
            let cache = dir.path().join(case);
            let status = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "safe_mode::tests::preload_exit_only_clears_the_marker_on_success",
                ])
                .env("TEST_PRELOAD_MARKER_DIR", &cache)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(code));
            assert!(cache.is_dir(), "the child armed the marker");
            let next = CrashMarker::new(&cache, &exe).unwrap();
            assert_eq!(next.path.exists(), code != 0);
            assert_eq!(next.take_previous().crashed(), code != 0);
        }
    }

    #[test]
    fn the_titles_own_exit_clears_the_marker_whatever_its_code() {
        // The title's CRT `exit` never returns to `run`, so the clear after
        // `run` is skipped: the real title-facing exit runs in a child, with
        // its own shutdown hooks. A plain process exit is the control, and
        // leaves the marker; so does the title's exit after an unhandled
        // exception was reported, whichever filter reported it: both go
        // through the loader's report, called here as a filter calls it
        // (null pointers are reported as such and nothing is dumped).
        let exe = std::env::current_exe().unwrap();
        if let Some(cache) = std::env::var_os("TEST_TITLE_EXIT_MARKER_DIR") {
            let cache = PathBuf::from(cache);
            let marker = CrashMarker::new(&cache, &exe).unwrap();
            marker.arm_for_run();
            assert!(marker.path.exists());
            if cache.ends_with("killed") {
                std::process::exit(17);
            }
            if cache.ends_with("crashed") {
                // SAFETY: the report takes null exception pointers.
                unsafe { larp_loader::report_unhandled(std::ptr::null()) };
                larp_hle::modules::kernel::exit(29);
            }
            // Not 3: a C runtime abort ends the process with that code.
            larp_hle::modules::kernel::exit(23);
        }

        let dir = Scratch::new("title-exit");
        // (case, the child's exit code, whether the marker is left)
        let cases = [("killed", 17, true), ("crashed", 29, true), ("title-exit", 23, false)];
        for (case, code, left) in cases {
            let cache = dir.path().join(case);
            let status = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "safe_mode::tests::the_titles_own_exit_clears_the_marker_whatever_its_code",
                ])
                .env("TEST_TITLE_EXIT_MARKER_DIR", &cache)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(code), "{case}: the child's exit code");
            assert!(cache.is_dir(), "{case}: the child armed the marker");
            let next = CrashMarker::new(&cache, &exe).unwrap();
            assert_eq!(next.path.exists(), left, "{case}: marker left behind");
            assert_eq!(next.take_previous().crashed(), left, "{case}: next start is Safe Mode");
        }
    }

    #[test]
    fn a_forced_termination_triggers_one_recovery_prompt() {
        let dir = Scratch::new("killed");
        let exe = write_exe(dir.path(), b"build 1");
        let running = CrashMarker::new(dir.path(), &exe).expect("a marker");
        running.arm();
        // The process is killed: nothing clears the marker.
        drop(running);

        let next = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(next.take_previous().crashed(), "the next start is Safe Mode");
        assert!(!next.path.exists(), "the marker is consumed");
        assert!(!next.take_previous().crashed(), "only one start is forced");
    }

    #[test]
    fn a_crash_of_the_start_after_a_crash_is_told_from_the_first() {
        let dir = Scratch::new("again");
        let exe = write_exe(dir.path(), b"build 1");
        // Each start as `main` makes it; none of them ends cleanly until `clear`.
        let start = || {
            let marker = CrashMarker::new(dir.path(), &exe).expect("a marker");
            let last = marker.take_previous();
            let marker = marker.after(last.crashed());
            marker.arm();
            (last, marker)
        };
        assert_eq!(start().0, LastRun::Ended);
        assert_eq!(start().0, LastRun::Crashed);
        assert_eq!(start().0, LastRun::CrashedAgain);
        let (last, marker) = start();
        assert_eq!(last, LastRun::CrashedAgain);
        marker.clear();
        assert_eq!(start().0, LastRun::Ended, "a clean end starts the count anew");
        assert_eq!(start().0, LastRun::Crashed);
    }

    #[test]
    fn an_orderly_close_clears_the_marker_before_the_next_launch() {
        let dir = Scratch::new("orderly-close");
        let exe = write_exe(dir.path(), b"build 1");
        let cache = dir.path().join("cache");
        let marker = CrashMarker::new(&cache, &exe).expect("a marker");
        marker.arm();
        assert!(marker.path.exists(), "armed before the title starts");

        // What an orderly title close does before it ends the process: the
        // launcher registers this very hook (`main.rs`), and the shutdown
        // runs it before `TerminateProcess` skips the cleanup after `run`
        // returns. A normal window close must not force Safe Mode on the
        // next launch.
        let registered = marker.clone();
        larp_hle::modules::lifecycle::on_orderly_shutdown(Box::new(move || registered.clear()));
        larp_hle::modules::lifecycle::run_orderly_shutdown_hooks();
        assert!(
            !marker.path.exists(),
            "removed when the orderly shutdown begins"
        );

        // The relaunch (or any next start) reads no marker: it starts plain.
        let relaunched = CrashMarker::new(&cache, &exe).expect("a marker");
        assert!(
            !relaunched.take_previous().crashed(),
            "a normal close does not ask for Safe Mode"
        );
    }

    #[test]
    fn an_updated_executable_invalidates_an_old_marker() {
        let dir = Scratch::new("updated");
        let exe = write_exe(dir.path(), b"old build");
        let old = CrashMarker::new(dir.path(), &exe).expect("a marker");
        old.arm();
        drop(old); // The old run crashes and its OS lock is released.

        // A new build: same path, other size (and usually other time).
        std::fs::write(&exe, b"new build with a different size").expect("the updated executable");
        let updated = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(!updated.take_previous().crashed(), "an older build's marker is stale");
        assert!(!updated.path.exists(), "the stale marker is cleared");

        // A marker for another executable at the same cache path is stale too.
        let other = dir.path().join("other.exe");
        std::fs::write(&other, b"same bytes").expect("the other executable");
        let other_marker = CrashMarker::new(dir.path(), &other).expect("a marker");
        other_marker.arm();
        drop(other_marker); // The next start then finds the stale marker.
        let current = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(
            !current.take_previous().crashed(),
            "another executable's marker is stale"
        );
        assert!(!current.path.exists(), "the stale marker is cleared");
    }

    #[test]
    fn partial_and_corrupt_markers_are_ignored_and_cleared() {
        let dir = Scratch::new("partial");
        let exe = write_exe(dir.path(), b"build 1");
        let marker = CrashMarker::new(dir.path(), &exe).expect("a marker");
        for text in [
            "",
            "larp-safe-mode-marker=1\n",
            "larp-safe-mode-marker=1\npath=C:\\game.exe\nsize=12\n",
            "larp-safe-mode-marker=2\npath=C:\\game.exe\nsize=12\nmodified=3\n",
            "larp-safe-mode-marker=1\npath=C:\\game.exe\nsize=not-a-number\nmodified=3\n",
            "larp-safe-mode-marker=1\npath=C:\\game.exe\nsize=12\nmodified=3\nextra=4\n",
            "not a marker at all\n",
        ] {
            std::fs::write(&marker.path, text).expect("the test marker");
            assert!(!marker.take_previous().crashed(), "treated as absent: {text:?}");
            assert!(!marker.path.exists(), "cleared: {text:?}");
        }
    }

    #[test]
    fn marker_writes_are_atomic_and_replace_an_older_marker() {
        let dir = Scratch::new("atomic");
        let exe = write_exe(dir.path(), b"build 1");
        let marker = CrashMarker::new(dir.path(), &exe).expect("a marker");
        marker.arm();
        let first = std::fs::read_to_string(&marker.path).expect("the marker");
        let data = |text: &str| parse_marker(text).map(|data| (data.exe, data.after_crash));
        assert_eq!(data(&first), Some((marker.exe.clone(), false)), "{first}");
        marker.arm();
        let second = std::fs::read_to_string(&marker.path).expect("the marker");
        assert_eq!(data(&second), Some((marker.exe.clone(), false)), "{second}");
        let temporary: Vec<_> = std::fs::read_dir(dir.path())
            .expect("the test folder")
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.contains(MARKER_FILE) && name.ends_with(".tmp")
            })
            .collect();
        assert!(temporary.is_empty(), "a temporary write was left behind");

        // A partial temp file from a killed writer is not the marker.
        let partial = dir
            .path()
            .join(format!(".{MARKER_FILE}.{}.tmp", std::process::id()));
        std::fs::write(&partial, "larp-safe-mode-marker=1\npath=half").expect("the partial file");
        marker.clear();
        assert!(
            !marker.take_previous().crashed(),
            "a partial temporary file is never read as the marker"
        );
    }

    /// The run id in the cache's marker, if there is a marker.
    fn run_id_in(cache: &Path) -> Option<String> {
        std::fs::read_to_string(marker_path(cache))
            .ok()
            .and_then(|text| parse_marker(&text))
            .and_then(|marker| marker.run_id)
    }

    /// Another launch, on a thread of its own as another process would be:
    /// its recovery check, its arm and its clean exit. Gives what the check
    /// found and whether the lock was busy; fails if the launch waited.
    fn second_launch(cache: &Path, exe: &Path) -> (bool, bool) {
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let (cache, exe) = (cache.to_path_buf(), exe.to_path_buf());
        let launch = std::thread::spawn(move || {
            let launch = CrashMarker::new(&cache, &exe).expect("a marker");
            let previous = launch.previous().crashed();
            let busy = launch.state.lock().unwrap().busy;
            launch.arm();
            launch.clear();
            result_tx
                .send((previous, busy))
                .expect("the launch's result");
        });
        let result = result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a launch never waits for the marker lock");
        launch.join().expect("the second launch completes");
        result
    }

    #[test]
    fn a_busy_lock_skips_recovery_without_waiting() {
        let dir = Scratch::new("busy-skip");
        let exe = write_exe(dir.path(), b"build 1");
        let other = dir.path().join("other.exe");
        std::fs::write(&other, b"build 1").expect("the other executable");
        let crashed = CrashMarker::new(dir.path(), &exe).expect("a marker");
        crashed.arm();
        drop(crashed); // Process death releases the OS lock; the marker stays.
        let incident = std::fs::read_to_string(marker_path(dir.path())).expect("the incident");

        let prompt = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(prompt.previous().crashed(), "the previous run is detected");
        assert!(
            prompt.state.lock().unwrap().lock.is_some(),
            "the exclusive marker lock stays held while the choice is pending"
        );

        // The same and another executable start while the choice is open.
        for launched in [&exe, &other] {
            let (previous, busy) = second_launch(dir.path(), launched);
            assert!(busy, "{}: the lock is busy", launched.display());
            assert!(
                !previous,
                "{}: a busy lock skips recovery",
                launched.display()
            );
            assert_eq!(
                std::fs::read_to_string(marker_path(dir.path())).expect("the incident"),
                incident,
                "{}: a skipped launch neither replaces nor removes the marker",
                launched.display()
            );
        }

        // The prompter dies before the answer: the incident is offered again.
        drop(prompt);
        let next = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(next.previous().crashed(), "the same crash remains recoverable");
        next.arm();
        next.clear();
        let after = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(
            !after.take_previous().crashed(),
            "an answered incident is offered once"
        );
    }

    #[test]
    fn the_no_marker_path_takes_the_lock() {
        let dir = Scratch::new("no-marker-lock");
        let exe = write_exe(dir.path(), b"build 1");
        let first = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(!first.previous().crashed(), "the first run has no previous marker");
        assert!(
            first.state.lock().unwrap().lock.is_some(),
            "the lock is held from the check even without a marker"
        );

        // A launch between this check and this run's arm can neither prompt
        // nor arm a marker the first run would then overwrite.
        assert_eq!(second_launch(dir.path(), &exe), (false, true));
        assert!(
            !marker_path(dir.path()).exists(),
            "the skipped launch wrote no marker"
        );

        first.arm();
        let armed = run_id_in(dir.path());
        assert!(armed.is_some(), "the first run is armed");
        assert!(
            first.state.lock().unwrap().lock.is_some(),
            "the lock stays held for the live run"
        );
        assert_eq!(
            second_launch(dir.path(), &exe),
            (false, true),
            "a live run's marker is never taken for a crash"
        );
        assert_eq!(
            run_id_in(dir.path()),
            armed,
            "the live run's marker is kept"
        );

        drop(first); // The first run crashes.
        let next = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(next.previous().crashed(), "the crashed run is recoverable");
        assert_eq!(next.state.lock().unwrap().claimed_run_id, armed);
        next.clear();
    }

    #[test]
    fn resolving_the_choice_arms_this_run_with_no_gap() {
        let dir = Scratch::new("choice-to-arm");
        let exe = write_exe(dir.path(), b"build 1");
        let crashed = CrashMarker::new(dir.path(), &exe).expect("a marker");
        crashed.arm();
        let incident = run_id_in(dir.path());
        drop(crashed);

        let running = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(running.previous().crashed(), "the previous run is detected");
        // The answer: this run's marker replaces the incident in one rename,
        // under the lock taken by the check.
        running.arm();
        let armed = run_id_in(dir.path());
        assert!(
            armed.is_some() && armed != incident,
            "the incident is replaced by this run's marker"
        );
        assert_eq!(
            second_launch(dir.path(), &exe),
            (false, true),
            "no launch gets in after the choice"
        );
        assert_eq!(
            run_id_in(dir.path()),
            armed,
            "nothing replaced this run's marker"
        );

        // A clean exit removes this run's marker and frees the lock.
        running.clear();
        assert!(
            !marker_path(dir.path()).exists(),
            "the clean exit removes its marker"
        );
        assert_eq!(
            second_launch(dir.path(), &exe),
            (false, false),
            "after a clean exit the next launch owns the marker and is not prompted"
        );
    }

    #[test]
    fn a_failed_write_resolves_the_incident_and_releases_the_lock() {
        let dir = Scratch::new("failed-write");
        let exe = write_exe(dir.path(), b"build 1");
        let crashed = CrashMarker::new(dir.path(), &exe).expect("a marker");
        crashed.arm();
        drop(crashed);

        let running = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(running.previous().crashed(), "the previous run is detected");
        // A folder where the write's temporary file goes makes the write fail.
        let temporary = dir
            .path()
            .join(format!(".{MARKER_FILE}.{}.tmp", std::process::id()));
        std::fs::create_dir(&temporary).expect("the blocking folder");
        running.arm();
        assert!(
            running.state.lock().unwrap().lock.is_none(),
            "a failed write releases the lock"
        );
        assert!(
            !marker_path(dir.path()).exists(),
            "the answered incident is resolved, not offered again"
        );
        std::fs::remove_dir(&temporary).expect("the blocking folder is removed");
        assert_eq!(
            second_launch(dir.path(), &exe),
            (false, false),
            "the next launch is neither blocked nor prompted"
        );
    }

    /// One executing start, in `main`'s order: the recovery check, the
    /// decision with `answer` as the prompt's outcome, then this run's marker
    /// (`arm`: `arm_for_run` without the process-wide shutdown hooks). Gives
    /// the live run, what was decided and how often the prompt was opened.
    fn start(
        cache: &Path,
        exe: &Path,
        auto_refused: bool,
        explicit_safe: bool,
        answer: RecoveryPrompt,
    ) -> (CrashMarker, Recovery, u32) {
        let run = CrashMarker::new(cache, exe).expect("a marker");
        let mut prompts = 0;
        let last = run.previous();
        let recovery = Recovery::decide(last.crashed(), auto_refused, explicit_safe, || {
            prompts += 1;
            answer
        });
        run.arm();
        (run, recovery, prompts)
    }

    /// A start with nothing set that would decide for the player.
    fn plain_start(
        cache: &Path,
        exe: &Path,
        answer: RecoveryPrompt,
    ) -> (CrashMarker, Recovery, u32) {
        start(cache, exe, false, false, answer)
    }

    #[test]
    fn a_crash_is_offered_once_and_a_clean_exit_keeps_the_next_start_silent() {
        for answer in PROMPTS {
            let dir = Scratch::new(&format!("offered-once-{answer:?}"));
            let exe = write_exe(dir.path(), b"build 1");

            // No incident yet: the first start asks nothing; then it crashes.
            let (first, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!((recovery, prompts), (Recovery::NoIncident, 0), "{answer:?}");
            let incident = run_id_in(dir.path());
            assert!(incident.is_some(), "{answer:?}: the run is armed");
            drop(first);

            // The start after the crash: the choice comes up once, and only
            // the Safe Mode answer changes how the title starts.
            let (second, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!(
                (recovery, prompts),
                (Recovery::Prompted(answer), 1),
                "{answer:?}"
            );
            assert_eq!(
                recovery.safe_mode(),
                answer == RecoveryPrompt::SafeMode,
                "{answer:?}"
            );
            let armed = run_id_in(dir.path());
            assert!(
                armed.is_some() && armed != incident,
                "{answer:?}: the answered incident is replaced by this run's marker"
            );

            // A start beside the live run asks nothing and changes nothing.
            let (beside, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!((recovery, prompts), (Recovery::NoIncident, 0), "{answer:?}");
            beside.clear();
            assert_eq!(run_id_in(dir.path()), armed, "{answer:?}");

            // A clean exit: the next start is silent.
            second.clear();
            let (third, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!((recovery, prompts), (Recovery::NoIncident, 0), "{answer:?}");

            // That run crashes in turn: a new incident, offered once again.
            drop(third);
            let (fourth, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!(
                (recovery, prompts),
                (Recovery::Prompted(answer), 1),
                "{answer:?}"
            );
            fourth.clear();
            let (fifth, recovery, prompts) = plain_start(dir.path(), &exe, answer);
            assert_eq!((recovery, prompts), (Recovery::NoIncident, 0), "{answer:?}");
            fifth.clear();
        }
    }

    /// The answer decides on Safe Mode alone. What a start after a crash leaves out
    /// of the performance options, and what the next one is told of this one, go by
    /// the crash, whichever way the player starts.
    #[test]
    fn a_normal_start_after_a_crash_still_counts_as_a_start_after_a_crash() {
        use crate::fast_defaults::Part;

        // One start as `main` makes it; it crashes unless its marker is cleared.
        let start = |cache: &Path, exe: &Path, refused, answer: RecoveryPrompt| {
            let run = CrashMarker::new(cache, exe).expect("a marker");
            let last = run.previous();
            let recovery = Recovery::decide(last.crashed(), refused, false, || answer);
            let last = last.counted(refused);
            let run = run.after(last.crashed());
            run.arm();
            (run, recovery.safe_mode(), Part::of(last, false))
        };
        for answer in PROMPTS {
            let dir = Scratch::new(&format!("counts-{answer:?}"));
            let exe = write_exe(dir.path(), b"build 1");
            let safe = answer == RecoveryPrompt::SafeMode;
            let next = |refused| {
                let (run, safe_mode, part) = start(dir.path(), &exe, refused, answer);
                drop(run); // It crashes.
                (safe_mode, part)
            };
            assert_eq!(next(false), (false, Part::All), "{answer:?}");
            assert_eq!(next(false), (safe, Part::Shaders), "{answer:?}: the first crash");
            assert_eq!(next(false), (safe, Part::AfterCrashes), "{answer:?}: that start crashed too");
            // `LARP_SAFE_MODE=0` takes no crash into account, nor passes one on.
            assert_eq!(next(true), (false, Part::All), "{answer:?}");
            assert_eq!(next(false), (safe, Part::Shaders), "{answer:?}: a first crash again");
            let (run, ..) = start(dir.path(), &exe, false, answer);
            run.clear();
            assert_eq!(next(false), (false, Part::All), "{answer:?}: after a clean end");
        }
    }

    #[test]
    fn the_recovery_dialog_has_its_texts() {
        for key in ["recovery.title", "recovery.body"] {
            assert!(larp_core::i18n::lookup(key).is_some(), "{key}");
        }
    }

    #[test]
    fn a_start_that_decides_without_asking_still_resolves_the_incident() {
        for (auto_refused, explicit_safe, decided) in [
            (true, false, Recovery::Refused),
            (false, true, Recovery::AlreadySafe),
            (true, true, Recovery::Refused),
        ] {
            let dir = Scratch::new(&format!("decided-{auto_refused}-{explicit_safe}"));
            let exe = write_exe(dir.path(), b"build 1");
            let (crashed, ..) = plain_start(dir.path(), &exe, RecoveryPrompt::SafeMode);
            drop(crashed);

            let (run, recovery, prompts) = start(
                dir.path(),
                &exe,
                auto_refused,
                explicit_safe,
                RecoveryPrompt::SafeMode,
            );
            assert_eq!((recovery, prompts), (decided, 0));
            assert!(
                !recovery.safe_mode(),
                "{decided:?}: the marker itself asks for nothing"
            );
            run.clear();

            // The incident was this start's to resolve: it is not kept for a
            // later start that could ask.
            let (next, recovery, prompts) = plain_start(dir.path(), &exe, RecoveryPrompt::SafeMode);
            assert_eq!((recovery, prompts), (Recovery::NoIncident, 0));
            next.clear();
        }
    }

    #[test]
    fn an_old_run_cannot_clear_a_replacement_marker() {
        let dir = Scratch::new("replacement");
        let exe = write_exe(dir.path(), b"build 1");
        let old = CrashMarker::new(dir.path(), &exe).expect("a marker");
        old.arm();
        let old_run = parse_marker(&std::fs::read_to_string(&old.path).expect("the old marker"))
            .and_then(|marker| marker.run_id)
            .expect("a run identifier");
        // The old run's process ends without its clear: the OS releases the
        // lock, and the stale cleanup below is still exercised.
        drop(old.state.lock().unwrap().lock.take());

        let replacement = CrashMarker::new(dir.path(), &exe).expect("a marker");
        replacement.arm();
        let replacement_run = parse_marker(
            &std::fs::read_to_string(&replacement.path).expect("the replacement marker"),
        )
        .and_then(|marker| marker.run_id)
        .expect("a run identifier");
        assert_ne!(
            old_run, replacement_run,
            "identical builds still have distinct run identities"
        );

        drop(replacement); // The replacement run crashes before the stale cleanup.
        old.clear();
        let next = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(
            next.previous().crashed(),
            "the old run's clean shutdown must not remove the newer run's marker"
        );
        next.clear();
    }

    #[test]
    fn resolving_a_prompt_does_not_clear_a_marker_armed_afterward() {
        let dir = Scratch::new("prompt-replacement");
        let exe = write_exe(dir.path(), b"build 1");
        let crashed = CrashMarker::new(dir.path(), &exe).expect("a marker");
        crashed.arm();
        drop(crashed);

        let prompt = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(prompt.previous().crashed());
        prompt.clear();

        let next_run = CrashMarker::new(dir.path(), &exe).expect("a marker");
        next_run.arm();
        prompt.clear();
        drop(next_run); // The newer run crashes and its OS lock is released.

        let next = CrashMarker::new(dir.path(), &exe).expect("a marker");
        assert!(
            next.previous().crashed(),
            "a resolved prompt cannot erase a marker from a newer run"
        );
        next.clear();
    }

    #[test]
    fn legacy_markers_without_run_ids_remain_recoverable() {
        let dir = Scratch::new("legacy-marker");
        let exe = write_exe(dir.path(), b"build 1");
        let marker = CrashMarker::new(dir.path(), &exe).expect("a marker");
        let modified = marker
            .exe
            .modified
            .map_or_else(|| "none".to_owned(), |nanos| nanos.to_string());
        let legacy = format!(
            "larp-safe-mode-marker=1\npath={}\nsize={}\nmodified={modified}\n",
            marker.exe.path.display(),
            marker.exe.size
        );
        std::fs::write(&marker.path, legacy).expect("the legacy marker is written");

        assert!(
            marker.previous().crashed(),
            "version-1 markers without a run id remain readable"
        );
        marker.clear();
        assert!(
            !marker.path.exists(),
            "the resolved legacy marker is removed"
        );
    }

    #[test]
    fn a_marker_is_never_written_inside_the_source_tree() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("safe-mode-marker-never-made");
        let marker = CrashMarker {
            path: marker_path(&dir),
            exe: Executable {
                path: PathBuf::from("game.exe"),
                size: 1,
                modified: None,
            },
            after_crash: false,
            state: Arc::new(Mutex::new(MarkerState::default())),
        };
        marker.arm();
        assert!(!dir.exists(), "the marker policy refused the source tree");
    }

    #[test]
    fn a_previous_crash_is_named_in_the_banner() {
        let plan = safe_plan().from_previous_crash(false);
        assert!(plan.from_previous_crash);
        let text = banner(&plan);
        assert!(text.contains("previous run"), "{text}");
        assert!(text.contains("crash marker"), "{text}");
        assert!(
            text.contains("set LARP_SAFE_MODE=0 before the next start"),
            "{text}"
        );
    }

    #[test]
    fn a_crash_marker_start_keeps_the_titles_budgets_unless_strict() {
        // Safe Mode asked for keeps its conservative budgets.
        let asked = safe_plan();
        assert_eq!(asked.stream_budget, Some(STREAM_BUDGET_MB));
        assert_eq!(asked.card_budget, Some(CARD_BUDGET_MB));

        // From the crash marker alone: no budget the command line did not give.
        let marker = safe_plan().from_previous_crash(false);
        assert_eq!(marker.stream_budget, None);
        assert_eq!(marker.card_budget, None);
        assert!(banner(&marker).contains("budgets"), "{}", banner(&marker));
        // The rest of Safe Mode is unchanged.
        assert_eq!(value(&marker, "LARP_NO_MODS"), Some("1"));

        // Budgets the command line gave are kept either way.
        let given = Given {
            console: None,
            stream_budget: Some(3000),
            card_budget: Some(6000),
        };
        let kept = plan(true, false, &cache(), given).from_previous_crash(false);
        assert_eq!(kept.stream_budget, Some(3000));
        assert_eq!(kept.card_budget, Some(6000));

        // Strict keeps the conservative budgets.
        let strict = plan(true, true, &cache(), Given::default()).from_previous_crash(false);
        assert_eq!(strict.stream_budget, Some(STREAM_BUDGET_MB));
        assert_eq!(strict.card_budget, Some(CARD_BUDGET_MB));
    }

    #[test]

    fn a_crash_marker_start_keeps_the_normal_pipeline_cache_and_the_users_console() {
        // From the crash marker alone, nothing given on the command line.
        let r = requests(false, false, false, false, true);
        let marker = plan(
            r.safe_requested,
            r.strict_requested,
            &cache(),
            Given::default(),
        )
        .from_previous_crash(r.safe_asked);
        assert!(marker.safe && marker.from_previous_crash && !marker.strict);
        assert_eq!(
            value(&marker, "LARP_PIPELINE_CACHE_DIR"),
            None,
            "the pipelines compiled so far stay in use: {:?}",
            marker.overrides
        );
        assert_eq!(
            value(&marker, "LARP_WARM_MANIFEST"),
            Some("0"),
            "the normal warm manifest must not be overwritten with Safe Mode switches: {:?}",
            marker.overrides
        );
        assert_eq!(
            marker.console, None,
            "the settings menu's console stays in effect"
        );
        // The rest of the crash-recovery overrides stay.
        assert_eq!(value(&marker, "LARP_NIS_IDLE_COPY_TRIM"), Some("0"));
        assert_eq!(value(&marker, "LARP_NO_MODS"), Some("1"));
        assert_eq!(value(&marker, "LARP_MFG_UNLOCKER"), Some("0"));
        assert_eq!(value(&marker, "LARP_FRAME_GENERATION"), Some("off"));
        assert_eq!(value(&marker, "LARP_MVFG_HISTORY_MEMBER_REUSE"), Some("0"));
        assert_eq!(value(&marker, "LARP_FG_PICTURE_REUSE"), Some("0"));
        assert_eq!(value(&marker, "LARP_FG_HUDLESS_LAZY"), Some("0"));
        assert_eq!(value(&marker, "LARP_DISPLAY_MODE"), Some("windowed"));
        assert_eq!(value(&marker, "LARP_STABILISE_LAZY_HISTORY"), Some("0"));

        let text = banner(&marker);
        assert!(!text.contains("LARP_PIPELINE_CACHE_DIR="), "{text}");
        assert!(text.contains("LARP_WARM_MANIFEST=0"), "{text}");
        assert!(text.contains("the normal one is kept"), "{text}");
        assert!(!text.contains("the title's own"), "{text}");
        assert!(text.contains("budgets"), "{text}");
        assert!(text.contains("streaming deadlock check"), "{text}");
        assert!(!text.contains("Series S"), "{text}");

        // A console the command line gave is kept.
        let given = Given {
            console: Some(Console::SeriesX),
            ..Given::default()
        };
        let x = plan(true, false, &cache(), given).from_previous_crash(false);
        assert_eq!(x.console, Some(Console::SeriesX));
        assert!(
            banner(&x).contains("Series X (the command line's)"),
            "{}",
            banner(&x)
        );
    }

    #[test]
    fn safe_mode_asked_for_still_isolates_the_pipeline_cache_and_defaults_the_console() {
        let isolated = cache().join("safe-pipelines");
        let isolated = isolated.to_string_lossy();
        let (env_safe, env_strict) = env_flags(Some("1"), None);
        let (strict_env_safe, strict_env_strict) = env_flags(None, Some("1"));
        let cases = [
            ("--safe", false, requests(true, false, false, false, false)),
            (
                "--safe after a crash",
                true,
                requests(true, false, false, false, true),
            ),
            (
                "LARP_SAFE_MODE=1",
                false,
                requests(false, false, env_safe, env_strict, false),
            ),
            (
                "LARP_SAFE_MODE=1 after a crash",
                true,
                requests(false, false, env_safe, env_strict, true),
            ),
            (
                "--safe-strict",
                false,
                requests(false, true, false, false, false),
            ),
            (
                "--safe-strict after a crash",
                true,
                requests(false, true, false, false, true),
            ),
            (
                "LARP_SAFE_STRICT=1 after a crash",
                true,
                requests(false, false, strict_env_safe, strict_env_strict, true),
            ),
        ];
        for (case, previous_crash, r) in cases {
            assert!(r.safe_requested && r.safe_asked, "{case}: {r:?}");
            let mut p = plan(
                r.safe_requested,
                r.strict_requested,
                &cache(),
                Given::default(),
            );
            if previous_crash {
                p = p.from_previous_crash(r.safe_asked);
            }
            assert_eq!(p.from_previous_crash, previous_crash, "{case}");
            assert_eq!(
                value(&p, "LARP_PIPELINE_CACHE_DIR"),
                Some(isolated.as_ref()),
                "{case}"
            );
            assert_eq!(value(&p, "LARP_WARM_MANIFEST"), None, "{case}");
            assert_eq!(p.console, Some(Console::SeriesS), "{case}");
            assert_eq!(p.stream_budget, Some(STREAM_BUDGET_MB), "{case}");
            assert_eq!(p.card_budget, Some(CARD_BUDGET_MB), "{case}");
            let text = banner(&p);
            assert!(!text.contains("the normal one is kept"), "{case}: {text}");
            assert!(text.contains("LARP_PIPELINE_CACHE_DIR="), "{case}: {text}");
            assert!(text.contains("safe-pipelines"), "{case}: {text}");
            assert!(!text.contains("LARP_WARM_MANIFEST="), "{case}: {text}");
        }
    }

    #[test]
    fn the_recovery_choice_enables_safe_mode_without_marking_it_as_explicit() {
        let r = requests(false, false, false, false, true);
        assert_eq!(
            r,
            Requests {
                safe_requested: true,
                strict_requested: false,
                safe_asked: false
            }
        );
        let marker = plan(
            r.safe_requested,
            r.strict_requested,
            &cache(),
            Given::default(),
        )
        .from_previous_crash(r.safe_asked);
        assert_eq!(marker.stream_budget, None);
        assert_eq!(marker.card_budget, None);
        // Strict from the environment only.
        let strict = requests(false, false, true, true, true);
        assert!(strict.strict_requested && strict.safe_asked);
        // Nothing asked, no marker.
        assert!(!requests(false, false, false, false, false).safe_requested);
    }

    #[test]
    fn a_crash_marker_with_safe_mode_also_asked_keeps_the_conservative_budgets() {
        // `--safe` on the command line, with a crash marker left behind.
        let r = requests(true, false, false, false, true);
        assert!(r.safe_requested && r.safe_asked && !r.strict_requested);
        let cli = plan(
            r.safe_requested,
            r.strict_requested,
            &cache(),
            Given::default(),
        )
        .from_previous_crash(r.safe_asked);
        assert!(cli.from_previous_crash);
        assert_eq!(cli.stream_budget, Some(STREAM_BUDGET_MB));
        assert_eq!(cli.card_budget, Some(CARD_BUDGET_MB));

        // `LARP_SAFE_MODE=1`, with a crash marker left behind.
        let (env_safe, env_strict) = env_flags(Some("1"), None);
        let r = requests(false, false, env_safe, env_strict, true);
        assert!(r.safe_requested && r.safe_asked && !r.strict_requested);
        let env = plan(
            r.safe_requested,
            r.strict_requested,
            &cache(),
            Given::default(),
        )
        .from_previous_crash(r.safe_asked);
        assert_eq!(env.stream_budget, Some(STREAM_BUDGET_MB));
        assert_eq!(env.card_budget, Some(CARD_BUDGET_MB));
        assert!(
            !banner(&env).contains("streaming deadlock check"),
            "{}",
            banner(&env)
        );
    }
}
