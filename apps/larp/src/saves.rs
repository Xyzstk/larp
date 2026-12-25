//! `larp saves`: find, check and back up the game's save folders offline.
//!
//! A profile is two folders side by side, `saves\` and `storage\`, under the
//! title's data folder (`data\7952987A\`). Copying only one of them, or
//! nesting the title folder twice, makes the game treat the profile as empty
//! and overwrite it. These commands report those mistakes and archive both
//! folders; importing a backup is a follow-up.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::Subcommand;

use crate::ziplogs;

/// The title's data folder, as `run` writes it (`{:08X}` of the title id).
pub const TITLE_FOLDER: &str = "7952987A";

/// The sentence the docs use for the data loss a missing `storage\` causes.
pub const DATA_LOSS_WARNING: &str = "If you only copy `saves` without `storage`, or accidentally create an \
     extra nested folder (`Larp\\data\\7952987A\\7952987A\\saves`), the game will treat the profile as \
     empty, start from scratch, and overwrite it! Always keep a backup copy first.";

#[derive(Subcommand)]
pub enum SavesCommand {
    /// List the save folders this machine may have, without starting the game.
    Locate {
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check a save folder for the mistakes that reset the profile.
    Verify {
        /// A save root containing `saves` and `storage`, or its parent data
        /// folder (which contains `7952987A`).
        path: PathBuf,
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Archive `saves` and `storage` into a timestamped Store zip. Close the
    /// game first: it refuses while another larp process is running.
    Backup {
        /// Save root to archive (default: `LARP_DATA_DIR`'s `7952987A`).
        #[arg(long, value_name = "PATH")]
        root: Option<PathBuf>,
        /// Destination zip (default:
        /// `%LOCALAPPDATA%\larp\backups\saves-<timestamp>.zip`). Never
        /// overwritten.
        #[arg(long, value_name = "ZIP")]
        out: Option<PathBuf>,
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
        /// Back up even while another larp process runs. The game may write
        /// or hold save files meanwhile, so the backup can fail or a save can.
        #[arg(long)]
        allow_running: bool,
    },
}

pub fn run(command: SavesCommand) -> Result<()> {
    match command {
        SavesCommand::Locate { json } => locate(json),
        SavesCommand::Verify { path, json } => verify(&path, json),
        SavesCommand::Backup {
            root,
            out,
            json,
            allow_running,
        } => backup(root, out, json, allow_running),
    }
}

// ---------------------------------------------------------------------------
// locate

struct Candidate {
    label: String,
    path: PathBuf,
}

struct Located {
    label: String,
    path: PathBuf,
    exists: bool,
    saves: bool,
    storage: bool,
    slots: usize,
    files: usize,
    bytes: u64,
    modified: Option<SystemTime>,
}

fn locate(json: bool) -> Result<()> {
    let located: Vec<Located> = candidate_roots()
        .into_iter()
        .map(|c| {
            let saves = c.path.join("saves");
            let storage = c.path.join("storage");
            let (save_files, save_bytes, save_modified) = measure(&saves);
            let (storage_files, storage_bytes, storage_modified) = measure(&storage);
            let mut slots = Vec::new();
            let mut unreadable = Vec::new();
            collect_slots(&saves, &mut slots, &mut unreadable);
            Located {
                label: c.label,
                exists: c.path.is_dir(),
                saves: saves.is_dir(),
                storage: storage.is_dir(),
                slots: slots.len(),
                files: save_files + storage_files,
                bytes: save_bytes + storage_bytes,
                modified: fs::metadata(&c.path)
                    .and_then(|m| m.modified())
                    .ok()
                    .max(save_modified)
                    .max(storage_modified),
                path: c.path,
            }
        })
        .collect();

    if json {
        println!("{}", located_json(&located));
        return Ok(());
    }
    if located.is_empty() {
        println!("No candidate save folders: LOCALAPPDATA is not set.");
        return Ok(());
    }
    for entry in &located {
        let state = if !entry.exists {
            "not found".to_owned()
        } else {
            format!(
                "saves {}, storage {}",
                yes_no(entry.saves),
                yes_no(entry.storage)
            )
        };
        println!("{:<26} {}", entry.label, entry.path.display());
        if entry.exists {
            println!(
                "{:<26} {}; {} slot(s), {} file(s), {}; modified {}",
                "",
                state,
                entry.slots,
                entry.files,
                human_bytes(entry.bytes),
                format_time(entry.modified).unwrap_or_else(|| "unknown".to_owned())
            );
        } else {
            println!("{:<26} {state}", "");
        }
    }
    Ok(())
}

fn candidate_roots() -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();

    if let Ok(cfg) = larp_core::Config::load() {
        let set = std::env::var_os("LARP_DATA_DIR").is_some_and(|v| !v.is_empty());
        let label = if set {
            "LARP_DATA_DIR"
        } else {
            "larp data (default)"
        };
        push_candidate(&mut out, label, cfg.data_dir.join(TITLE_FOLDER));
    }
    if let Ok(exe) = std::env::current_exe() {
        let bin = exe.parent().unwrap_or_else(|| Path::new("."));
        let root = bin.parent().unwrap_or(bin);
        push_candidate(
            &mut out,
            "beside larp.exe",
            root.join("data").join(TITLE_FOLDER),
        );
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for (folder, label) in [
            ("darner", "Darner"),
            ("victory", "VIctory"),
            ("foxhound", "FoxHound"),
        ] {
            push_candidate(
                &mut out,
                label,
                local.join(folder).join("data").join(TITLE_FOLDER),
            );
        }
    }
    out
}

fn push_candidate(out: &mut Vec<Candidate>, label: &str, path: PathBuf) {
    let key = path_key(&path);
    if let Some(existing) = out.iter_mut().find(|c| path_key(&c.path) == key) {
        if !existing.label.split(", ").any(|l| l == label) {
            existing.label = format!("{}, {label}", existing.label);
        }
    } else {
        out.push(Candidate {
            label: label.to_owned(),
            path,
        });
    }
}

fn path_key(path: &Path) -> String {
    let absolute = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// Files and bytes under `dir`, following folders; unreadable entries are
/// skipped (verification reports those separately).
fn measure(dir: &Path) -> (usize, u64, Option<SystemTime>) {
    fn walk(dir: &Path, files: &mut usize, bytes: &mut u64, latest: &mut Option<SystemTime>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, files, bytes, latest);
            } else if kind.is_file()
                && let Ok(meta) = entry.metadata()
            {
                *files += 1;
                *bytes += meta.len();
                *latest = (*latest).max(meta.modified().ok());
            }
        }
    }
    let mut files = 0;
    let mut bytes = 0;
    let mut latest = fs::metadata(dir).and_then(|m| m.modified()).ok();
    walk(dir, &mut files, &mut bytes, &mut latest);
    (files, bytes, latest)
}

fn located_json(entries: &[Located]) -> String {
    let mut out = String::from(r#"{"roots":["#);
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"label":{},"path":{},"exists":{},"saves":{},"storage":{},"slots":{},"files":{},"bytes":{},"modified":{}}}"#,
            json_string(&e.label),
            json_string(&e.path.to_string_lossy()),
            e.exists,
            e.saves,
            e.storage,
            e.slots,
            e.files,
            e.bytes,
            format_time(e.modified)
                .map_or_else(|| "null".to_owned(), |t| json_string(&t)),
        ));
    }
    out.push_str("]}");
    out
}

// ---------------------------------------------------------------------------
// verify

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        }
    }
}

struct Check {
    status: Status,
    message: String,
    fix: Option<String>,
}

#[derive(Default)]
struct FolderSummary {
    present: bool,
    files: usize,
    bytes: u64,
}

pub struct VerifyReport {
    pub root: PathBuf,
    pub status: Status,
    checks: Vec<Check>,
    saves: FolderSummary,
    storage: FolderSummary,
    pub files: usize,
    pub bytes: u64,
}

impl VerifyReport {
    pub fn failed(&self) -> bool {
        self.status == Status::Fail
    }
}

fn verify(path: &Path, json: bool) -> Result<()> {
    let report = verify_root(path);
    if json {
        println!("{}", verify_json(&report));
    } else {
        print_verify(&report);
    }
    if report.failed() {
        std::process::exit(1);
    }
    Ok(())
}

/// A save root that has `saves` or `storage`, else its `7952987A` child
/// (for a `data` parent), else the parent of a `saves`/`storage` path.
/// A `7952987A` folder is never a `data` parent: the game reads it, not a
/// `7952987A` nested inside it, so it stays the root and verify reports
/// the nested folder.
pub fn resolve_root(path: &Path) -> PathBuf {
    if path.join("saves").is_dir() || path.join("storage").is_dir() {
        return path.to_path_buf();
    }
    let named_title = |p: &Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(TITLE_FOLDER))
    };
    // `.` and `..` have no name of their own: ask the folder they stand for.
    let is_title_folder =
        named_title(path) || fs::canonicalize(path).is_ok_and(|full| named_title(&full));
    let nested = path.join(TITLE_FOLDER);
    if !is_title_folder && nested.is_dir() {
        return nested;
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && (name.eq_ignore_ascii_case("saves") || name.eq_ignore_ascii_case("storage"))
        && let Some(parent) = path.parent()
    {
        return parent.to_path_buf();
    }
    path.to_path_buf()
}

pub fn verify_root(path: &Path) -> VerifyReport {
    let root = resolve_root(path);
    let mut checks = Vec::new();
    let saves_dir = root.join("saves");
    let storage_dir = root.join("storage");

    let mut report = VerifyReport {
        root: root.clone(),
        status: Status::Pass,
        checks: Vec::new(),
        saves: FolderSummary::default(),
        storage: FolderSummary::default(),
        files: 0,
        bytes: 0,
    };

    if !root.is_dir() {
        checks.push(Check {
            status: Status::Fail,
            message: format!("save folder not found: {}", root.display()),
            fix: Some("run `larp saves locate` to find an existing profile".to_owned()),
        });
        return finish(report, checks);
    }

    let has_saves = saves_dir.is_dir();
    let has_storage = storage_dir.is_dir();
    if !has_saves {
        checks.push(Check {
            status: Status::Fail,
            message: format!("saves folder is missing: {}", saves_dir.display()),
            fix: Some("copy your saves folder into this data folder".to_owned()),
        });
    }
    if !has_storage {
        checks.push(Check {
            status: Status::Fail,
            message: format!(
                "storage folder is missing: {}. {DATA_LOSS_WARNING}",
                storage_dir.display()
            ),
            fix: Some(format!(
                "copy storage next to saves ({}) before launching the game",
                storage_dir.display()
            )),
        });
    }

    let nested = root.join(TITLE_FOLDER);
    if nested.is_dir() {
        checks.push(Check {
            status: Status::Fail,
            message: format!("extra nested {TITLE_FOLDER} folder: {}", nested.display()),
            fix: Some(format!(
                "back up {} and the nested folder first; if the nested folder holds the \
                 profile you want, replace (do not merge) the saves and storage here with its \
                 copies; then move the nested folder out of {}",
                root.display(),
                root.display()
            )),
        });
    }

    check_settings(&root, &mut checks);

    if has_saves {
        let summary = folder_summary(&saves_dir, &mut checks, true);
        report.files += summary.files;
        report.bytes += summary.bytes;
        report.saves = summary;
        verify_slots(&saves_dir, &mut checks);
    }
    if has_storage {
        let summary = folder_summary(&storage_dir, &mut checks, false);
        report.files += summary.files;
        report.bytes += summary.bytes;
        report.storage = summary;
    }

    finish(report, checks)
}

fn finish(mut report: VerifyReport, checks: Vec<Check>) -> VerifyReport {
    report.status = checks
        .iter()
        .map(|c| c.status)
        .max()
        .unwrap_or(Status::Pass);
    report.checks = checks;
    report
}

fn check_settings(root: &Path, checks: &mut Vec<Check>) {
    let settings = root.join("settings.ini");
    if settings.is_file() {
        match fs::read(&settings) {
            Ok(bytes) => {
                if let Some(port) = foreign_port_in_settings(&String::from_utf8_lossy(&bytes)) {
                    checks.push(Check {
                        status: Status::Warn,
                        message: format!(
                            "settings.ini mentions another port ({port}); a settings file copied \
                             from another port can crash the game"
                        ),
                        fix: Some(format!(
                            "if it was copied from another port, close the game and move {} to a \
                             backup folder; Larp writes its own",
                            settings.display()
                        )),
                    });
                }
            }
            Err(e) => checks.push(Check {
                status: Status::Warn,
                message: format!("cannot read {}: {e}", settings.display()),
                fix: Some("close the game and run verify again".to_owned()),
            }),
        }
    }
    let temp = root.join("temp");
    if temp.is_dir() {
        checks.push(Check {
            status: Status::Warn,
            message: format!(
                "temp folder is present ({}); it is not part of a save transfer",
                temp.display()
            ),
            fix: Some(format!(
                "move {} to a backup folder if it was copied from another port",
                temp.display()
            )),
        });
    }
}

/// The port a settings file names in a setting, if any. Comment lines are
/// skipped, and so is a value that is only a folder path (a cache folder can
/// sit under any name); a mention is a hint, not proof, so it is a WARN.
fn foreign_port_in_settings(text: &str) -> Option<&'static str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with(';'))
        .filter(|line| {
            let value = line.split_once('=').map_or(*line, |(_, v)| v.trim());
            !(value.contains('\\') || value.contains('/'))
        })
        .find_map(|line| {
            let line = line.to_ascii_lowercase();
            ["darner", "victory", "foxhound"]
                .into_iter()
                .find(|p| line.contains(p))
        })
}

fn folder_summary(dir: &Path, checks: &mut Vec<Check>, slots: bool) -> FolderSummary {
    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    walk_files(dir, &mut files, &mut unreadable);
    let bytes: u64 = files
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    for (path, why, busy) in unreadable {
        // A file the running game holds is in use, not damaged.
        checks.push(if busy {
            Check {
                status: Status::Warn,
                message: format!("file in use {}: {why}", path.display()),
                fix: Some("close the game (and any sync tool) and run verify again".to_owned()),
            }
        } else {
            Check {
                status: Status::Fail,
                message: format!("unreadable file {}: {why}", path.display()),
                fix: Some(
                    "if the game is running, close it and run verify again; otherwise restore \
                     this file from a backup before launching the game"
                        .to_owned(),
                ),
            }
        });
    }
    if slots && files.is_empty() {
        checks.push(Check {
            status: Status::Warn,
            message: format!("no save files found under {}", dir.display()),
            fix: Some("copy saves and storage from the same profile".to_owned()),
        });
    }
    FolderSummary {
        present: true,
        files: files.len(),
        bytes,
    }
}

fn walk_files(dir: &Path, files: &mut Vec<PathBuf>, unreadable: &mut Vec<(PathBuf, String, bool)>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            unreadable.push((dir.to_path_buf(), e.to_string(), in_use(&e)));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                unreadable.push((dir.to_path_buf(), e.to_string(), in_use(&e)));
                continue;
            }
        };
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            unreadable.push((path, "cannot read its type".to_owned(), false));
            continue;
        };
        if kind.is_dir() {
            walk_files(&path, files, unreadable);
        } else if kind.is_file() {
            let mut byte = [0u8; 1];
            match File::open(&path).and_then(|mut f| f.read(&mut byte)) {
                Ok(_) => files.push(path),
                Err(e) => {
                    let busy = in_use(&e);
                    unreadable.push((path, e.to_string(), busy));
                }
            }
        } else {
            unreadable.push((path, "not a regular file".to_owned(), false));
        }
    }
}

/// A sharing or lock violation: another process (the running game) holds
/// the file. Windows only; elsewhere nothing is reported as in use.
fn in_use(error: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}

struct Slot {
    dir: PathBuf,
    versions: Vec<(u64, PathBuf)>,
    /// A container of the layout before versions (blob files named by the
    /// encoded blob name); the game moves it to a version when it starts.
    legacy: bool,
}

fn version_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn looks_like_container(name: &str) -> bool {
    name.rsplit_once('~').is_some_and(|(base, hash)| {
        !base.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// The folder the game keeps container `name` in, as `container_dir` in
/// `larp-hle`'s `xgamesave.rs` names it: letters, digits, `-` and `_` kept,
/// other bytes `%XX`, cut to 100 bytes, then `~` and the 64-bit FNV-1a of
/// the exact name.
fn container_folder(name: &str) -> String {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    readable.truncate(100);
    format!("{readable}~{hash:016x}")
}

/// Slots under `saves\<user>\<provider>\`. A `<container>.gone` folder is
/// what a crash during a delete leaves; the game removes it, so it is no slot.
fn collect_slots(dir: &Path, slots: &mut Vec<Slot>, unreadable: &mut Vec<(PathBuf, String)>) {
    collect_slots_at(dir, 0, slots, unreadable);
}

fn collect_slots_at(
    dir: &Path,
    depth: usize,
    slots: &mut Vec<Slot>,
    unreadable: &mut Vec<(PathBuf, String)>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            unreadable.push((dir.to_path_buf(), e.to_string()));
            return;
        }
    };
    let mut versions = Vec::new();
    let mut children = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                unreadable.push((dir.to_path_buf(), e.to_string()));
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || name.ends_with(".gone") {
            continue;
        }
        if let Some(number) = version_number(&name) {
            versions.push((number, path));
        } else {
            children.push(path);
        }
    }
    if !versions.is_empty() {
        versions.sort_by_key(|(n, _)| *n);
        slots.push(Slot {
            dir: dir.to_path_buf(),
            versions,
            legacy: false,
        });
        return;
    }
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if looks_like_container(&name) {
        slots.push(Slot {
            dir: dir.to_path_buf(),
            versions: Vec::new(),
            legacy: false,
        });
        return;
    }
    // `saves\<user>\<provider>\<name>`: a folder without `~` or `.` there is
    // an old-layout container, as the game's own scan treats it.
    if depth == 3 && !name.contains('~') && !name.contains('.') {
        slots.push(Slot {
            dir: dir.to_path_buf(),
            versions: Vec::new(),
            legacy: true,
        });
        return;
    }
    for child in children {
        collect_slots_at(&child, depth + 1, slots, unreadable);
    }
}

/// The newest version the game would load, by the rule of `current` in
/// `larp-hle`'s `xgamesave.rs`: a readable manifest, a `blobs` count that
/// matches it when that file exists, a manifest name that hashes to the
/// slot's folder, and every blob present. A newer version that fails one of
/// these is skipped, not fatal. `Err` names why the newest one failed.
fn loadable_version(slot: &Slot) -> std::result::Result<(PathBuf, Vec<String>), String> {
    let mut newest_problem = None;
    for (number, version) in slot.versions.iter().rev() {
        match check_version(&slot.dir, version) {
            Ok(names) => return Ok((version.clone(), names)),
            Err(why) => {
                newest_problem.get_or_insert_with(|| format!("v{number}: {why}"));
            }
        }
    }
    Err(newest_problem.unwrap_or_else(|| "no versions".to_owned()))
}

fn check_version(slot_dir: &Path, version: &Path) -> std::result::Result<Vec<String>, String> {
    let bytes = fs::read(version.join("manifest"))
        .map_err(|e| format!("the manifest is not readable: {e}"))?;
    let names = parse_manifest(&bytes).ok_or("the manifest is not readable")?;
    let blobs = &names[2..];
    match fs::read(version.join("blobs")) {
        Ok(count) if count == (blobs.len() as u32).to_le_bytes() => {}
        Ok(_) => return Err("the manifest is cut short (blob count does not match)".to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("the blob count is not readable: {e}")),
    }
    let folder = slot_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !folder.eq_ignore_ascii_case(&container_folder(&names[0])) {
        return Err(format!(
            "the folder name does not match the slot name {:?} inside, so the game ignores it",
            names[0]
        ));
    }
    for (i, blob) in blobs.iter().enumerate() {
        if !version.join(i.to_string()).is_file() {
            return Err(format!("blob {blob:?} (file {i}) is missing"));
        }
    }
    Ok(names)
}

fn verify_slots(saves: &Path, checks: &mut Vec<Check>) {
    let mut slots = Vec::new();
    let mut unreadable = Vec::new();
    collect_slots(saves, &mut slots, &mut unreadable);
    for (path, why) in unreadable {
        checks.push(Check {
            status: Status::Fail,
            message: format!("cannot list {}: {why}", path.display()),
            fix: Some("check the folder's permissions or restore it from a backup".to_owned()),
        });
    }
    if slots.is_empty() {
        checks.push(Check {
            status: Status::Warn,
            message: format!("no save slots found under {}", saves.display()),
            fix: Some("copy both saves and storage from the same profile".to_owned()),
        });
        return;
    }

    // Duplicates only matter inside one provider folder; the same container
    // name in two service configurations is legitimate.
    let mut seen: BTreeSet<(PathBuf, String)> = BTreeSet::new();
    for slot in &slots {
        if slot.legacy {
            continue;
        }
        let Some(parent) = slot.dir.parent().filter(|_| !slot.versions.is_empty()) else {
            checks.push(Check {
                status: Status::Warn,
                message: format!("empty slot: {}", slot.dir.display()),
                fix: Some(
                    "move the empty container folder to a backup folder if no save is expected"
                        .to_owned(),
                ),
            });
            continue;
        };
        let names = match loadable_version(slot) {
            Ok((_, names)) => names,
            Err(why) => {
                checks.push(Check {
                    status: Status::Fail,
                    message: format!(
                        "slot {} has no complete version the game can load ({why})",
                        slot.dir.display()
                    ),
                    fix: Some(
                        "restore this slot from a backup before launching the game".to_owned(),
                    ),
                });
                continue;
            }
        };
        let name = &names[0];
        if !seen.insert((parent.to_path_buf(), name.clone())) {
            checks.push(Check {
                status: Status::Fail,
                message: format!("duplicate slot {name:?} in {}", parent.display()),
                fix: Some("keep one copy and move the other out before launching".to_owned()),
            });
        }
        if names.len() == 2 {
            checks.push(Check {
                status: Status::Warn,
                message: format!("slot {name:?} has no saved files (empty slot)"),
                fix: Some(
                    "move the empty container folder to a backup folder if no save is expected"
                        .to_owned(),
                ),
            });
        }
    }
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

fn print_verify(report: &VerifyReport) {
    println!("{}  {}", report.status.as_str(), report.root.display());
    if report.saves.present {
        println!(
            "  saves:   {} file(s), {}",
            report.saves.files,
            human_bytes(report.saves.bytes)
        );
    }
    if report.storage.present {
        println!(
            "  storage: {} file(s), {}",
            report.storage.files,
            human_bytes(report.storage.bytes)
        );
    }
    for check in &report.checks {
        println!("  {:<4}  {}", check.status.as_str(), check.message);
        if let Some(fix) = &check.fix {
            println!("        fix: {fix}");
        }
    }
    if report.status == Status::Pass && report.checks.is_empty() {
        println!("  profiles look complete; keep a backup before moving anything");
    }
}

fn verify_json(report: &VerifyReport) -> String {
    let mut out = String::from(r#"{"root":"#);
    out.push_str(&json_string(&report.root.to_string_lossy()));
    out.push_str(r#","status":"#);
    out.push_str(&json_string(report.status.as_str()));
    out.push_str(r#","saves":{"present":"#);
    out.push_str(&report.saves.present.to_string());
    out.push_str(&format!(
        r#","files":{},"bytes":{}}}"#,
        report.saves.files, report.saves.bytes
    ));
    out.push_str(r#","storage":{"present":"#);
    out.push_str(&report.storage.present.to_string());
    out.push_str(&format!(
        r#","files":{},"bytes":{}}}"#,
        report.storage.files, report.storage.bytes
    ));
    out.push_str(&format!(
        r#","files":{},"bytes":{},"checks":["#,
        report.files, report.bytes
    ));
    for (i, check) in report.checks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"status":{},"message":{},"fix":{}}}"#,
            json_string(check.status.as_str()),
            json_string(&check.message),
            check
                .fix
                .as_deref()
                .map_or_else(|| "null".to_owned(), json_string),
        ));
    }
    out.push_str("]}");
    out
}

// ---------------------------------------------------------------------------
// backup

#[derive(Debug)]
pub struct BackupReport {
    pub path: PathBuf,
    pub root: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub manifest_hash: String,
    /// Links, junctions and entries that resolve outside the root: never
    /// followed, so not in the archive.
    pub skipped: Vec<PathBuf>,
}

pub const MANIFEST_ENTRY: &str = "manifest.txt";

fn backup(
    root: Option<PathBuf>,
    out: Option<PathBuf>,
    json: bool,
    allow_running: bool,
) -> Result<()> {
    if !allow_running && let Some(pid) = running_game() {
        bail!(
            "another larp process (pid {pid}) is running. Close the game before backing up: \
             it writes saves while it runs, and an open backup can make a save fail. \
             Pass --allow-running to back up anyway"
        );
    }
    let root = match root {
        Some(root) => root,
        None => larp_core::Config::load()?.data_dir.join(TITLE_FOLDER),
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out = match out {
        Some(out) => {
            if out.exists() {
                bail!("refusing to overwrite {}", out.display());
            }
            out
        }
        None => fresh_path(default_backup_dir()?.join(format!("saves-{timestamp}.zip"))),
    };
    let report = backup_at(&root, &out)?;
    if json {
        println!("{}", backup_json(&report));
    } else {
        println!(
            "Backed up {} file(s), {} from {} to {}",
            report.files,
            human_bytes(report.bytes),
            report.root.display(),
            report.path.display()
        );
        println!("manifest BLAKE3: {}", report.manifest_hash);
        for skipped in &report.skipped {
            println!(
                "not archived (a link, or outside the save folder): {}",
                skipped.display()
            );
        }
        println!("Importing a backup is a follow-up; this MVP only archives safely.");
    }
    Ok(())
}

/// The pid of another process running the same program as this one (or a
/// `larp.exe`), which may be the game writing its saves.
#[cfg(windows)]
pub(crate) fn running_game() -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "larp.exe".to_owned());
    let mut processes = Vec::new();
    // SAFETY: a process snapshot read with a correctly sized entry, then closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            processes.push((
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..len]),
            ));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    other_instance(processes, std::process::id(), &own)
}

#[cfg(not(windows))]
pub(crate) fn running_game() -> Option<u32> {
    None
}

fn other_instance(
    processes: impl IntoIterator<Item = (u32, String)>,
    own_pid: u32,
    own_name: &str,
) -> Option<u32> {
    processes
        .into_iter()
        .find(|(pid, name)| {
            *pid != own_pid
                && (name.eq_ignore_ascii_case(own_name) || name.eq_ignore_ascii_case("larp.exe"))
        })
        .map(|(pid, _)| pid)
}

fn default_backup_dir() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .context("cannot determine a backup folder; pass --out")?;
    Ok(base.join("larp").join("backups"))
}

fn fresh_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "saves".to_owned());
    for n in 2.. {
        let candidate = parent.join(format!("{stem}-{n}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("an unused suffix exists")
}

/// Archives `root` (or its parent's `7952987A`) to `out`. `out` must be
/// outside every larp source tree and the save root, and must not exist yet.
pub fn backup_at(root: &Path, out: &Path) -> Result<BackupReport> {
    backup_at_with_hook(root, out, None)
}

fn backup_at_with_hook<'a>(
    root: &Path,
    out: &Path,
    mut hook: Option<Box<dyn FnMut() + 'a>>,
) -> Result<BackupReport> {
    let root = resolve_root(root);
    let saves = root.join("saves");
    let storage = root.join("storage");
    if !saves.is_dir() {
        bail!("saves folder is missing: {}", saves.display());
    }
    if !storage.is_dir() {
        bail!(
            "storage folder is missing: {}. {DATA_LOSS_WARNING}",
            storage.display()
        );
    }
    if out.exists() {
        bail!("refusing to overwrite {}", out.display());
    }
    larp_core::ensure_outside_repo(out)
        .with_context(|| format!("refusing to write {}", out.display()))?;

    let canonical_root =
        fs::canonicalize(&root).with_context(|| format!("resolving {}", root.display()))?;
    for dir in [&saves, &storage] {
        let canonical =
            fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;
        if !canonical.starts_with(&canonical_root) {
            bail!(
                "refusing to archive {}: it resolves outside {}",
                dir.display(),
                root.display()
            );
        }
    }
    // An archive inside the live tree would be a folder the game scans and
    // part of the next backup.
    let out_at =
        std::path::absolute(out).with_context(|| format!("resolving {}", out.display()))?;
    let existing = out_at.ancestors().find(|a| a.exists()).unwrap_or(&out_at);
    let existing = fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
    if existing.starts_with(&canonical_root) {
        bail!(
            "refusing to write {} inside the save folder {}",
            out.display(),
            root.display()
        );
    }

    let mut skipped = Vec::new();
    let files = inventory(&saves, &storage, &canonical_root, &mut skipped)?;

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }

    // Written under a temporary name and moved into place only when complete
    // and on disk, so an interrupted backup never leaves a zip under the
    // final name. Only this run's own temporary file is ever removed.
    let file_name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "saves.zip".to_owned());
    let partial = out.with_file_name(format!("{file_name}.{}.partial", std::process::id()));
    let mut created = false;
    let result = write_archive(&partial, &files, &mut hook, &mut created).and_then(|written| {
        // The source must be the same tree it was when listed: nothing added,
        // removed, resized or rewritten since.
        let mut skipped_again = Vec::new();
        let now = inventory(&saves, &storage, &canonical_root, &mut skipped_again)?;
        if now != files {
            bail!(
                "the save folder changed while it was being backed up (close the game and try \
                 again); the archive was removed"
            );
        }
        publish(&partial, out)?;
        Ok(written)
    });
    match result {
        Ok((bytes, manifest_hash)) => Ok(BackupReport {
            path: out.to_path_buf(),
            root,
            files: files.len(),
            bytes,
            manifest_hash,
            skipped,
        }),
        Err(error) => {
            if created {
                let _ = fs::remove_file(&partial);
            }
            Err(error)
        }
    }
}

/// One source file as listed: where it is, its archive name, and the size
/// and time it had, to tell whether it changed before the archive is used.
#[derive(Debug, PartialEq, Eq)]
struct SourceFile {
    path: PathBuf,
    name: String,
    len: u64,
    modified: Option<SystemTime>,
}

fn inventory(
    saves: &Path,
    storage: &Path,
    canonical_root: &Path,
    skipped: &mut Vec<PathBuf>,
) -> Result<Vec<SourceFile>> {
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    files_under(saves, canonical_root, &mut found, skipped)?;
    files_under(storage, canonical_root, &mut found, skipped)?;
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
        .into_iter()
        .map(|(path, name)| {
            let meta =
                fs::metadata(&path).with_context(|| format!("reading {}", path.display()))?;
            Ok(SourceFile {
                len: meta.len(),
                modified: meta.modified().ok(),
                path,
                name,
            })
        })
        .collect()
}

/// Moves the finished archive to `out` without ever replacing a file there.
#[cfg(windows)]
fn publish(partial: &Path, out: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (from, to) = (wide(partial), wide(out));
    // SAFETY: two NUL-terminated paths; no MOVEFILE_REPLACE_EXISTING, so an
    // existing `out` makes the move fail.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("moving the finished archive to {}", out.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish(partial: &Path, out: &Path) -> Result<()> {
    // A hard link fails if `out` exists, unlike a rename.
    fs::hard_link(partial, out)
        .with_context(|| format!("moving the finished archive to {}", out.display()))?;
    let _ = fs::remove_file(partial);
    Ok(())
}

/// Streams every source file once, hashes exactly the bytes written, and
/// builds the manifest from those measurements.
fn write_archive<'a>(
    out: &Path,
    files: &[SourceFile],
    hook: &mut Option<Box<dyn FnMut() + 'a>>,
    created: &mut bool,
) -> Result<(u64, String)> {
    let mut zip = ziplogs::ZipWriter::create(out)?;
    *created = true;
    // Preserve both required folders even when empty: an extracted backup
    // must pass `larp saves verify`, which fails without `storage`.
    zip.add_directory("saves/")?;
    zip.add_directory("storage/")?;
    let mut manifest = String::from("# larp saves backup manifest v1\n# blake3\tsize\tcrc\tpath\n");
    let mut bytes = 0u64;
    const MUTATE_AFTER: u64 = 64 * 1024;

    for SourceFile {
        path,
        name,
        len,
        modified,
    } in files
    {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let file_hook = if *len >= MUTATE_AFTER {
            hook.take()
        } else {
            None
        };
        let mut reader = DigestReader::new(BufReader::new(file), file_hook, MUTATE_AFTER);
        let digest = zip
            .add_reader(name, &mut reader)
            .with_context(|| format!("archiving {}", path.display()))?;
        let after = reader
            .metadata()
            .with_context(|| format!("reading {}", path.display()))?;
        let changed =
            digest.size != *len || after.len() != *len || after.modified().ok() != *modified;
        if changed {
            bail!(
                "{} changed while it was being backed up; the archive was removed",
                path.display()
            );
        }
        let hash = reader.finish();
        bytes += digest.size;
        manifest.push_str(&format!(
            "{hash}\t{}\t{:08x}\t{name}\n",
            digest.size, digest.crc
        ));
    }

    let manifest_bytes = manifest.into_bytes();
    let manifest_hash = blake3::hash(&manifest_bytes).to_hex().to_string();
    zip.add_bytes(MANIFEST_ENTRY, &manifest_bytes)?;
    zip.finish()?;
    Ok((bytes, manifest_hash))
}

/// A reader that hashes and optionally mutates the source partway through,
/// so tests can prove a changed file aborts the backup.
struct DigestReader<'a> {
    inner: BufReader<File>,
    hasher: blake3::Hasher,
    hook: Option<Box<dyn FnMut() + 'a>>,
    mutate_after: u64,
    read: u64,
    fired: bool,
}

impl<'a> DigestReader<'a> {
    fn new(inner: BufReader<File>, hook: Option<Box<dyn FnMut() + 'a>>, mutate_after: u64) -> Self {
        Self {
            inner,
            hasher: blake3::Hasher::new(),
            hook,
            mutate_after,
            read: 0,
            fired: false,
        }
    }

    fn metadata(&self) -> io::Result<fs::Metadata> {
        self.inner.get_ref().metadata()
    }

    fn finish(self) -> String {
        self.hasher.finalize().to_hex().to_string()
    }
}

impl Read for DigestReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buffer)?;
        if n > 0 {
            self.hasher.update(&buffer[..n]);
            self.read += n as u64;
        }
        if !self.fired && self.read >= self.mutate_after {
            self.fired = true;
            if let Some(hook) = self.hook.as_mut() {
                hook();
            }
        }
        Ok(n)
    }
}

fn files_under(
    dir: &Path,
    root: &Path,
    files: &mut Vec<(PathBuf, String)>,
    skipped: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))? {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let path = entry.path();
        let kind = entry
            .file_type()
            .with_context(|| format!("reading {}", path.display()))?;
        // Never follow a link or junction: canonicalizing one is exactly how
        // a backup could be steered outside the save root.
        if kind.is_symlink() {
            skipped.push(path);
            continue;
        }
        let canonical =
            fs::canonicalize(&path).with_context(|| format!("resolving {}", path.display()))?;
        if !canonical.starts_with(root) {
            skipped.push(path);
            continue;
        }
        if kind.is_dir() {
            files_under(&path, root, files, skipped)?;
        } else if kind.is_file() {
            match relative_name(root, &canonical) {
                Some(name) => files.push((path, name)),
                None => skipped.push(path),
            }
        }
    }
    Ok(())
}

fn relative_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            // A name that is not Unicode could map onto another's entry.
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn backup_json(report: &BackupReport) -> String {
    format!(
        r#"{{"path":{},"root":{},"files":{},"bytes":{},"manifest_hash":{},"manifest":{},"skipped":[{}]}}"#,
        json_string(&report.path.to_string_lossy()),
        json_string(&report.root.to_string_lossy()),
        report.files,
        report.bytes,
        json_string(&report.manifest_hash),
        json_string(MANIFEST_ENTRY),
        report
            .skipped
            .iter()
            .map(|p| json_string(&p.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(","),
    )
}

// ---------------------------------------------------------------------------
// small formatting helpers

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn format_time(time: Option<SystemTime>) -> Option<String> {
    let secs = time?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(utc_text(secs))
}

/// `YYYY-MM-DD HH:MM:SSZ` from Unix seconds, without a date dependency.
fn utc_text(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, min, sec) = (rem / 3_600, (rem / 60) % 60, rem % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-saves-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch folder");
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the parent folder");
        }
        fs::write(path, bytes).expect("a scratch file");
    }

    /// `larp saves verify .` typed inside the title folder is the title
    /// folder too: the nested profile is reported, not checked in its place.
    #[test]
    fn a_title_folder_given_without_its_name_is_not_a_data_parent() {
        let base = scratch("dot-root");
        let outer = base.join(TITLE_FOLDER);
        for sub in ["saves", "storage"] {
            fs::create_dir_all(outer.join(TITLE_FOLDER).join(sub)).expect("the nested profile");
        }
        fs::create_dir_all(outer.join("other")).expect("a folder to step out of");
        let unnamed = outer.join("other").join("..");
        assert_eq!(resolve_root(&unnamed), unnamed);
        assert!(verify_root(&unnamed).failed());
        assert_eq!(resolve_root(&base), outer);
        fs::remove_dir_all(&base).expect("the scratch folder goes");
    }

    #[cfg(windows)]
    fn make_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[cfg(unix)]
    fn make_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(not(any(windows, unix)))]
    fn make_file_symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlinks are unsupported",
        ))
    }

    #[cfg(windows)]
    fn make_dir_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    #[cfg(unix)]
    fn make_dir_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(not(any(windows, unix)))]
    fn make_dir_symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlinks are unsupported",
        ))
    }

    fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for s in [name, display].into_iter().chain(blobs.iter().copied()) {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    fn slot(root: &Path, provider: &str, dir: &str, name: &str, files: &[&[u8]]) {
        let latest = root
            .join("saves")
            .join("0000000000000001")
            .join(provider)
            .join(dir)
            .join("v1");
        let blobs = (0..files.len()).map(|i| i.to_string()).collect::<Vec<_>>();
        let blobs = blobs.iter().map(String::as_str).collect::<Vec<_>>();
        put(&latest.join("manifest"), &manifest(name, name, &blobs));
        for (i, data) in files.iter().enumerate() {
            put(&latest.join(i.to_string()), data);
        }
    }

    fn complete(root: &Path) -> PathBuf {
        slot(
            root,
            "default",
            &container_folder("game"),
            "game",
            &[b"one", b"two"],
        );
        put(&root.join("storage").join("cache.bin"), b"storage");
        root.to_path_buf()
    }

    fn statuses(report: &VerifyReport) -> Vec<Status> {
        report.checks.iter().map(|c| c.status).collect()
    }

    fn messages(report: &VerifyReport) -> String {
        report
            .checks
            .iter()
            .map(|c| c.message.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_complete_tree_passes_and_accepts_its_data_parent() {
        let base = scratch("complete");
        let root = complete(&base.join("data").join(TITLE_FOLDER));
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Pass, "{}", messages(&report));
        let manifest_len = manifest("game", "game", &["0", "1"]).len() as u64;
        assert_eq!(report.files, 4);
        assert_eq!(report.bytes, 6 + manifest_len + 7);
        let parent = verify_root(root.parent().unwrap());
        assert_eq!(parent.status, Status::Pass);
        assert_eq!(parent.root, root);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_storage_is_a_fail_with_the_data_loss_warning() {
        let base = scratch("no-storage");
        let root = base.join(TITLE_FOLDER);
        slot(
            &root,
            "default",
            &container_folder("game"),
            "game",
            &[b"one"],
        );
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(messages(&report).contains(DATA_LOSS_WARNING));
        assert!(
            report.checks.iter().any(
                |c| c.status == Status::Fail && c.message.contains("storage folder is missing")
            )
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_nested_title_folder_is_a_fail() {
        let base = scratch("nested");
        let root = complete(&base.join(TITLE_FOLDER));
        put(&root.join(TITLE_FOLDER).join("saves").join("junk"), b"x");
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(messages(&report).contains("extra nested 7952987A folder"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn another_ports_name_in_settings_is_only_a_warning_and_never_says_delete() {
        let base = scratch("settings");
        let root = complete(&base.join(TITLE_FOLDER));
        // A folder path or a comment naming a port is Larp's own file.
        put(
            &root.join("settings.ini"),
            b"pipeline_cache_dir = C:\\Users\\me\\AppData\\Local\\Darner\\cache\n# moved from victory\n",
        );
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Pass, "{}", messages(&report));

        put(&root.join("settings.ini"), b"renderer = FoxHound\n");
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Warn);
        assert!(messages(&report).contains("another port (foxhound)"));
        let fix = report.checks[0].fix.as_deref().unwrap();
        assert!(fix.contains("move") && !fix.contains("delete"), "{fix}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn temp_is_a_warning() {
        let base = scratch("temp");
        let root = complete(&base.join(TITLE_FOLDER));
        fs::create_dir_all(root.join("temp")).unwrap();
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Warn);
        assert!(statuses(&report).contains(&Status::Warn));
        assert!(messages(&report).contains("temp folder is present"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_unreadable_blob_is_a_fail() {
        let base = scratch("unreadable");
        let root = complete(&base.join(TITLE_FOLDER));
        // Blob 0 is a folder, so opening it as the saved file fails.
        let blob = root
            .join("saves")
            .join("0000000000000001")
            .join("default")
            .join(container_folder("game"))
            .join("v1")
            .join("0");
        fs::remove_file(&blob).unwrap();
        fs::create_dir_all(&blob).unwrap();
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(messages(&report).contains("no complete version"));
        assert!(
            messages(&report).contains("is missing"),
            "{}",
            messages(&report)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_empty_slot_is_a_warning() {
        let base = scratch("empty");
        let root = complete(&base.join(TITLE_FOLDER));
        fs::create_dir_all(
            root.join("saves")
                .join("0000000000000001")
                .join("default")
                .join("old~fedcba9876543210"),
        )
        .unwrap();
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Warn);
        assert!(messages(&report).contains("empty slot"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_slot_copied_under_another_folder_name_is_a_fail() {
        // The game finds a container by the hash of its name, so a copy in a
        // folder named for another name is never loaded.
        let base = scratch("duplicate");
        let root = complete(&base.join(TITLE_FOLDER));
        slot(
            &root,
            "default",
            "copy~0123456789abcdef",
            "game",
            &[b"one", b"two"],
        );
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(
            messages(&report).contains("does not match the slot name"),
            "{}",
            messages(&report)
        );
        let _ = fs::remove_dir_all(&base);
    }

    fn version_dir(root: &Path, number: u64) -> PathBuf {
        root.join("saves")
            .join("0000000000000001")
            .join("default")
            .join(container_folder("game"))
            .join(format!("v{number}"))
    }

    #[test]
    fn an_empty_outer_title_folder_with_a_nested_profile_fails_verify_and_backup() {
        let base = scratch("nested-outer-empty");
        let data = base.join("data");
        let outer = data.join(TITLE_FOLDER);
        complete(&outer.join(TITLE_FOLDER));
        for given in [&outer, &data] {
            let report = verify_root(given);
            assert_eq!(report.root, outer, "the game reads the outer folder");
            assert_eq!(report.status, Status::Fail);
            assert!(messages(&report).contains("extra nested 7952987A folder"));
            assert!(messages(&report).contains("saves folder is missing"));
        }
        for given in [&outer, &data] {
            let out = base.join("out.zip");
            let err = backup_at(given, &out).unwrap_err().to_string();
            assert!(err.contains("saves folder is missing"), "{err}");
            assert!(!out.exists());
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_torn_newer_version_over_a_complete_older_one_passes() {
        let base = scratch("torn-newer");
        let root = complete(&base.join(TITLE_FOLDER));
        // v2 lost its second blob, as a crash mid-write leaves it.
        let v2 = version_dir(&root, 2);
        put(&v2.join("manifest"), &manifest("game", "game", &["0", "1"]));
        put(&v2.join("0"), b"new");
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Pass, "{}", messages(&report));

        // With v1 gone as well, nothing is loadable.
        fs::remove_dir_all(version_dir(&root, 1)).unwrap();
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(messages(&report).contains("no complete version"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_blob_count_that_does_not_match_the_manifest_is_a_fail() {
        let base = scratch("blob-count");
        let root = complete(&base.join(TITLE_FOLDER));
        // The manifest lost its last name at a string boundary; the count
        // written before it still says two.
        let v1 = version_dir(&root, 1);
        put(&v1.join("manifest"), &manifest("game", "game", &["0"]));
        put(&v1.join("blobs"), &2u32.to_le_bytes());
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Fail);
        assert!(
            messages(&report).contains("blob count"),
            "{}",
            messages(&report)
        );

        put(&v1.join("blobs"), &1u32.to_le_bytes());
        assert_eq!(verify_root(&root).status, Status::Pass);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_containers_and_gone_folders_are_not_reported() {
        let base = scratch("legacy");
        let root = base.join(TITLE_FOLDER);
        let provider = root.join("saves").join("0000000000000001").join("default");
        put(&provider.join("game").join("slot0"), b"old layout");
        put(&root.join("storage").join("cache.bin"), b"storage");
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Pass, "{}", messages(&report));

        // What a crash during a delete leaves: the game removes it.
        complete(&root);
        let gone = provider.join(format!("{}.gone", container_folder("game")));
        put(
            &gone.join("v1").join("manifest"),
            &manifest("game", "game", &[]),
        );
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Pass, "{}", messages(&report));
        let _ = fs::remove_dir_all(&base);
    }

    // --- backup ---

    fn read_zip(bytes: &[u8]) -> Vec<(String, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 30 <= bytes.len() && bytes[pos..pos + 4] == [0x50, 0x4b, 0x03, 0x04] {
            let crc = u32::from_le_bytes([
                bytes[pos + 14],
                bytes[pos + 15],
                bytes[pos + 16],
                bytes[pos + 17],
            ]);
            let name_len = u16::from_le_bytes([bytes[pos + 26], bytes[pos + 27]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
            let size = u32::from_le_bytes([
                bytes[pos + 18],
                bytes[pos + 19],
                bytes[pos + 20],
                bytes[pos + 21],
            ]) as usize;
            let start = pos + 30 + name_len + extra_len;
            let name = String::from_utf8(bytes[pos + 30..pos + 30 + name_len].to_vec()).unwrap();
            out.push((name, crc, bytes[start..start + size].to_vec()));
            pos = start + size;
        }
        out
    }

    #[test]
    fn backup_contains_both_folders_and_a_matching_manifest() {
        let base = scratch("backup");
        let root = complete(&base.join(TITLE_FOLDER));
        let out = base.join("out").join("saves.zip");
        let report = backup_at(&root, &out).expect("a complete tree backs up");
        let manifest_len = manifest("game", "game", &["0", "1"]).len() as u64;
        assert_eq!(report.files, 4);
        assert_eq!(report.bytes, 6 + manifest_len + 7);

        let entries = read_zip(&fs::read(&out).unwrap());
        let names = entries
            .iter()
            .map(|(n, _, _)| n.as_str())
            .collect::<Vec<_>>();
        let blob = format!(
            "saves/0000000000000001/default/{}/v1/0",
            container_folder("game")
        );
        assert!(names.contains(&blob.as_str()));
        assert!(names.contains(&"storage/cache.bin"));
        assert!(names.contains(&MANIFEST_ENTRY));

        let manifest = entries
            .iter()
            .find(|(n, _, _)| n == MANIFEST_ENTRY)
            .map(|(_, _, d)| d.clone())
            .unwrap();
        assert_eq!(
            report.manifest_hash,
            blake3::hash(&manifest).to_hex().to_string()
        );
        for line in String::from_utf8(manifest).unwrap().lines() {
            if line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            let hash = fields.next().unwrap();
            let size = fields.next().unwrap();
            let crc = fields.next().unwrap();
            let name = fields.next().unwrap();
            let (_, zip_crc, data) = entries.iter().find(|(n, _, _)| n == name).unwrap();
            assert_eq!(size.parse::<usize>().unwrap(), data.len());
            assert_eq!(hash, blake3::hash(data).to_hex().as_str());
            assert_eq!(u32::from_str_radix(crc, 16).unwrap(), *zip_crc);
            assert_eq!(*zip_crc, ziplogs::crc32(data));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_empty_storage_folder_survives_backup_extract_and_verify() {
        let base = scratch("backup-empty-storage");
        let root = base.join(TITLE_FOLDER);
        // The reviewer's repro: a valid slot with an empty storage/ passes
        // verify and the backup succeeds, but the archive kept no directory
        // entries, so extracting it lost storage/ and verify then failed.
        slot(
            &root,
            "default",
            &container_folder("game"),
            "game",
            &[b"one"],
        );
        fs::create_dir_all(root.join("storage")).unwrap();
        assert_eq!(verify_root(&root).status, Status::Pass);

        let out = base.join("out.zip");
        let report = backup_at(&root, &out).expect("an empty storage folder still backs up");
        assert_eq!(report.files, 2); // the slot manifest and its one blob

        // Extract the way an extractor does: directory entries become
        // folders, file entries are written under their parents.
        let entries = read_zip(&fs::read(&out).unwrap());
        let extracted = base.join("extracted");
        for (name, _, data) in &entries {
            let dest = extracted.join(name);
            if name.ends_with('/') {
                fs::create_dir_all(&dest).unwrap();
            } else {
                put(&dest, data);
            }
        }
        let after = verify_root(&extracted);
        assert_eq!(after.status, Status::Pass, "{}", messages(&after));

        // Both required folders are explicit directory entries, not just
        // implied by file paths.
        let names = entries
            .iter()
            .map(|(n, _, _)| n.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"saves/"));
        assert!(names.contains(&"storage/"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backup_aborts_and_removes_the_archive_when_a_file_changes_mid_stream() {
        let base = scratch("backup-changed");
        let root = base.join(TITLE_FOLDER);
        fs::create_dir_all(root.join("saves")).unwrap();
        let big = root.join("storage").join("big.bin");
        put(&big, &vec![7u8; 256 * 1024]);
        let out = base.join("out.zip");

        let target = big.clone();
        let hook = move || {
            let file = fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .expect("a write handle for the mutation test");
            file.set_len(128 * 1024).unwrap();
        };
        let error = backup_at_with_hook(&root, &out, Some(Box::new(hook))).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("changed while it was being backed up"),
            "{error}"
        );
        assert!(!out.exists(), "the partial archive must be removed");
        assert_eq!(leftovers(&base), Vec::<String>::new());
        let _ = fs::remove_dir_all(&base);
    }

    /// Files left beside the archive: a temporary one must never survive.
    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".partial") || n.ends_with(".zip"))
            .collect()
    }

    fn big_tree(base: &Path) -> PathBuf {
        let root = complete(&base.join(TITLE_FOLDER));
        put(
            &root.join("storage").join("big.bin"),
            &vec![7u8; 256 * 1024],
        );
        root
    }

    #[test]
    fn an_interrupted_backup_leaves_nothing_under_the_final_name() {
        let base = scratch("backup-interrupted");
        let root = big_tree(&base);
        let out = base.join("saves.zip");
        let seen = std::cell::Cell::new(None);
        let (out_at, base_at) = (out.clone(), base.clone());
        // Partway through the stream: where a crash or Ctrl+C would stop it.
        let hook = || seen.set(Some((out_at.exists(), leftovers(&base_at))));
        let report = backup_at_with_hook(&root, &out, Some(Box::new(hook))).unwrap();
        let (final_existed, during) = seen.take().expect("the hook ran mid-stream");
        assert!(
            !final_existed,
            "nothing may sit under the final name mid-write"
        );
        assert_eq!(during.len(), 1);
        assert!(during[0].ends_with(".partial"), "{during:?}");
        assert_eq!(report.path, out);
        assert!(out.exists());
        assert_eq!(leftovers(&base), vec!["saves.zip".to_owned()]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_competing_creator_of_the_final_name_is_never_replaced() {
        let base = scratch("backup-competing");
        let root = big_tree(&base);
        let out = base.join("saves.zip");
        let target = out.clone();
        let hook = move || fs::write(&target, b"someone else's").unwrap();
        assert!(backup_at_with_hook(&root, &out, Some(Box::new(hook))).is_err());
        assert_eq!(fs::read(&out).unwrap(), b"someone else's");
        assert_eq!(leftovers(&base), vec!["saves.zip".to_owned()]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_file_added_during_the_backup_aborts_it() {
        let base = scratch("backup-added");
        let root = big_tree(&base);
        let out = base.join("saves.zip");
        let added = root.join("storage").join("added.bin");
        let hook = move || fs::write(&added, b"new").unwrap();
        let err = backup_at_with_hook(&root, &out, Some(Box::new(hook))).unwrap_err();
        assert!(err.to_string().contains("changed while"), "{err}");
        assert!(!out.exists());
        assert_eq!(leftovers(&base), Vec::<String>::new());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backup_refuses_an_output_inside_the_save_root() {
        let base = scratch("backup-inside");
        let root = complete(&base.join(TITLE_FOLDER));
        let out = root.join("saves").join("backups").join("saves.zip");
        let err = backup_at(&root, &out).unwrap_err().to_string();
        assert!(err.contains("inside the save folder"), "{err}");
        assert!(!root.join("saves").join("backups").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn only_another_process_of_this_program_counts_as_the_game() {
        let list = |names: &[(u32, &str)]| {
            names
                .iter()
                .map(|(p, n)| (*p, (*n).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            other_instance(list(&[(7, "larp.exe")]), 7, "larp.exe"),
            None
        );
        assert_eq!(
            other_instance(list(&[(7, "larp.exe"), (9, "LARP.EXE")]), 7, "larp.exe"),
            Some(9)
        );
        assert_eq!(
            other_instance(
                list(&[(7, "victory.exe"), (9, "Victory.exe")]),
                7,
                "victory.exe"
            ),
            Some(9)
        );
        assert_eq!(
            other_instance(
                list(&[(7, "victory.exe"), (9, "larp.exe")]),
                7,
                "victory.exe"
            ),
            Some(9)
        );
        assert_eq!(
            other_instance(list(&[(9, "explorer.exe")]), 7, "larp.exe"),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_file_the_game_holds_is_in_use_for_verify_and_stops_backup() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = scratch("locked");
        let root = complete(&base.join(TITLE_FOLDER));
        let held = root.join("storage").join("cache.bin");
        // No sharing at all, as a title may open its own files.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();
        let report = verify_root(&root);
        assert_eq!(report.status, Status::Warn, "{}", messages(&report));
        assert!(messages(&report).contains("file in use"));
        assert!(!messages(&report).contains("restore"));
        let out = base.join("out.zip");
        assert!(backup_at(&root, &out).is_err());
        assert!(!out.exists());
        assert_eq!(leftovers(&base), Vec::<String>::new());
        drop(lock);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_zip_writer_stops_short_of_the_zip64_entry_sentinel() {
        let base = scratch("zip-entries");
        let mut zip = ziplogs::ZipWriter::create(&base.join("many.zip")).unwrap();
        for i in 0..u16::MAX - 1 {
            zip.add_directory(&format!("{i}/")).unwrap();
        }
        // Entry 0xFFFF would put the sentinel into the end record.
        assert!(zip.add_directory("last/").is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backup_refuses_a_missing_storage_folder() {
        let base = scratch("backup-no-storage");
        let root = base.join(TITLE_FOLDER);
        slot(
            &root,
            "default",
            &container_folder("game"),
            "game",
            &[b"one"],
        );
        let err = backup_at(&root, &base.join("out.zip")).unwrap_err();
        assert!(err.to_string().contains(DATA_LOSS_WARNING));
        assert!(!base.join("out.zip").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backup_never_follows_a_link_outside_the_save_root() {
        let base = scratch("backup-symlink");
        let root = complete(&base.join(TITLE_FOLDER));
        let outside_file = base.join("outside.txt");
        put(&outside_file, b"outside-secret");
        let outside_dir = base.join("outside-dir");
        put(&outside_dir.join("leak.bin"), b"outside-leak");

        let mut made_link = false;
        let file_link = root.join("storage").join("escape.txt");
        if make_file_symlink(&outside_file, &file_link).is_ok() {
            made_link = true;
        }
        let dir_link = root.join("storage").join("escape-dir");
        if make_dir_symlink(&outside_dir, &dir_link).is_ok() {
            made_link = true;
        }
        if !made_link {
            eprintln!("skipping symlink traversal test: symlinks are not permitted here");
            let _ = fs::remove_dir_all(&base);
            return;
        }

        let out = base.join("out.zip");
        let report = backup_at(&root, &out).expect("a complete tree with links backs up");
        let entries = read_zip(&fs::read(&out).unwrap());
        let names = entries
            .iter()
            .map(|(n, _, _)| n.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"storage/cache.bin"));
        assert!(
            !names
                .iter()
                .any(|n| n.contains("escape") || n.contains("leak.bin"))
        );
        let secret = b"outside-secret";
        assert!(
            !entries
                .iter()
                .any(|(_, _, data)| data.windows(secret.len()).any(|w| w == secret))
        );
        assert_eq!(report.files, 4, "only regular files are archived");
        assert!(!report.skipped.is_empty(), "the links are reported");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn relative_names_reject_parent_components() {
        let root = Path::new("save-root");
        assert_eq!(
            relative_name(root, Path::new("save-root/a/b")).as_deref(),
            Some("a/b")
        );
        assert_eq!(relative_name(root, Path::new("save-root/a/../b")), None);
    }

    #[test]
    fn backup_refuses_to_overwrite() {
        let base = scratch("backup-overwrite");
        let root = complete(&base.join(TITLE_FOLDER));
        let out = base.join("out.zip");
        put(&out, b"keep me");
        assert!(backup_at(&root, &out).is_err());
        assert_eq!(fs::read(&out).unwrap(), b"keep me");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backup_refuses_an_output_inside_a_larp_source_tree() {
        let base = scratch("backup-policy");
        let root = complete(&base.join(TITLE_FOLDER));
        let tree = base.join("clone");
        fs::create_dir_all(&tree).unwrap();
        put(&tree.join(larp_core::policy::ROOT_MARKER), b"");
        let out = tree.join("backups").join("saves.zip");
        let err = backup_at(&root, &out).unwrap_err().to_string();
        assert!(err.contains("refusing"), "{err}");
        assert!(!out.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn json_escapes_quotes_backslashes_and_controls() {
        assert_eq!(json_string("a\"b\\c\n\t\u{1}"), r#""a\"b\\c\n\t\u0001""#);
        let base = scratch("json");
        let root = complete(&base.join(TITLE_FOLDER));
        let json = verify_json(&verify_root(&root));
        assert!(json.starts_with("{\"root\":\""));
        assert!(json.contains("\"status\":\"PASS\""));
        assert!(json.contains("\"checks\":[]"));
        let located = located_json(&[Located {
            label: "a \"quoted\" label".to_owned(),
            path: PathBuf::from(r"C:\a\b"),
            exists: true,
            saves: true,
            storage: false,
            slots: 0,
            files: 0,
            bytes: 0,
            modified: None,
        }]);
        assert!(located.contains(r#""label":"a \"quoted\" label""#));
        assert!(located.contains(r#""path":"C:\\a\\b""#));
        let backup = backup_json(&BackupReport {
            path: PathBuf::from(r"C:\out\saves.zip"),
            root: PathBuf::from(r"C:\data\7952987A"),
            files: 2,
            bytes: 3,
            manifest_hash: "abc".to_owned(),
            skipped: vec![PathBuf::from(r"C:\data\link")],
        });
        assert!(backup.contains(r#""path":"C:\\out\\saves.zip""#));
        assert!(backup.contains(r#""files":2"#));
        assert!(backup.contains(r#""manifest_hash":"abc""#));
        assert!(backup.contains(r#""skipped":["C:\\data\\link"]"#));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn utc_text_is_iso_like() {
        assert_eq!(utc_text(0), "1970-01-01 00:00:00Z");
        assert_eq!(utc_text(1_700_000_000), "2023-11-14 22:13:20Z");
    }
}
