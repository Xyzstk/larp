// SPDX-License-Identifier: GPL-3.0-or-later
//! Save backup and restore. A profile is a folder under LARP's data folder holding
//! `saves` and `storage`; the two are always backed up and restored together, as
//! LARP's setup guide requires. A restore first backs up what is there now, and
//! replaces the two folders of a profile together or not at all. Saves from another
//! folder are brought in the same way; that folder is only read.

use super::failpoint;
use super::timefmt;
use super::ziputil::{self, ZipBuilder};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub(super) const PARTS: [&str; 2] = ["saves", "storage"];

/// Profile folder names under `data_dir` that hold saves.
pub fn profiles(data_dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir() && PARTS.iter().any(|p| e.path().join(p).is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// Whether a profile under `data_dir` holds a save or storage. What is there and cannot
/// be read counts as one.
pub fn any(data_dir: &Path) -> bool {
    match fs::read_dir(data_dir) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).any(holds_saves),
        Err(e) => unread(&e),
    }
}

/// [`any`] for one entry of the data folder. An entry the listing failed at counts too.
fn holds_saves(entry: std::io::Result<PathBuf>) -> bool {
    let Ok(profile) = entry else { return true };
    // (Follows links: a profile may be a link to a folder on another drive.)
    match fs::metadata(&profile) {
        Ok(meta) if !meta.is_dir() => return false,
        Ok(_) => {}
        Err(e) => return unread(&e),
    }
    PARTS
        .iter()
        .any(|part| match fs::read_dir(profile.join(part)) {
            Ok(mut held) => held.next().is_some(),
            Err(e) => unread(&e),
        })
}

/// Whether what failed with `e` is there all the same.
fn unread(e: &std::io::Error) -> bool {
    e.kind() != std::io::ErrorKind::NotFound
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified_unix: u64,
}

/// Backups in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<Backup> {
    let mut out: Vec<Backup> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "zip"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified_unix = meta
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some(Backup {
                path: e.path(),
                name: e.file_name().to_string_lossy().into_owned(),
                size: meta.len(),
                modified_unix,
            })
        })
        .collect();
    out.sort_by(|a, b| (b.modified_unix, &b.name).cmp(&(a.modified_unix, &a.name)));
    out
}

pub(super) fn clean_label(label: &str) -> String {
    let s: String = label
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    s.trim_matches('-').to_owned()
}

/// Zips `saves` and `storage` of every profile into `backups/saves-<time>[-label].zip`.
/// Fails when there is nothing to back up or a profile has only one of the two folders.
pub fn backup(data_dir: &Path, backups: &Path, label: &str, now: u64) -> Result<PathBuf, String> {
    backup_with(data_dir, backups, label, now, true)
}

/// A name in `backups` that no archive has yet: `saves-<time>[-label][-2].zip`.
pub(super) fn free_name(backups: &Path, label: &str, now: u64) -> PathBuf {
    let label = clean_label(label);
    let base = format!(
        "saves-{}{}",
        timefmt::stamp(now),
        if label.is_empty() {
            String::new()
        } else {
            format!("-{label}")
        }
    );
    let mut dest = backups.join(format!("{base}.zip"));
    let mut n = 2;
    while dest.exists() {
        dest = backups.join(format!("{base}-{n}.zip"));
        n += 1;
    }
    dest
}

/// `strict`: refuse a profile that has only one of the two folders. The safety copy made
/// before a restore is not strict: whatever is there is kept, and a folder that is missing
/// is recorded as an empty one so the copy can itself be restored.
fn backup_with(
    data_dir: &Path,
    backups: &Path,
    label: &str,
    now: u64,
    strict: bool,
) -> Result<PathBuf, String> {
    let found = profiles(data_dir);
    if found.is_empty() {
        return Err("There are no saves to back up yet.".into());
    }
    let mut missing = Vec::new();
    for profile in &found {
        for part in PARTS {
            if !data_dir.join(profile).join(part).is_dir() {
                if strict {
                    return Err(format!(
                        "Profile {profile} has no {part} folder. Saves and storage belong together, so no backup was made."
                    ));
                }
                missing.push(format!("{profile}/{part}"));
            }
        }
    }
    let dest = free_name(backups, label, now);
    let io = |e: std::io::Error| format!("Could not write the backup: {e}");
    let mut zip = ZipBuilder::create(&dest).map_err(io)?;
    let mut write = || -> std::io::Result<()> {
        for profile in &found {
            for part in PARTS {
                let dir = data_dir.join(profile).join(part);
                if dir.is_dir() {
                    zip.add_dir(&format!("{profile}/{part}"), &dir)?;
                } else {
                    zip.add_empty_dir(&format!("{profile}/{part}"))?;
                }
            }
        }
        let mut note = format!(
            "LarpCity Launcher save backup\r\nmade: {}\r\nprofiles: {}\r\n",
            timefmt::date_time(now),
            found.join(", ")
        );
        for m in &missing {
            note.push_str(&format!("was missing when this copy was made: {m}\r\n"));
        }
        zip.add_bytes("backup.txt", note.as_bytes())
    };
    match write() {
        Ok(()) => zip.finish().map_err(io),
        Err(e) => {
            // No half-written archive is left where a backup is expected.
            zip.abandon();
            Err(io(e))
        }
    }
}

/// Puts a backup back. The current saves are backed up first (the returned path); if
/// that backup cannot be made, nothing is touched. Both folders of each profile in
/// the archive are replaced together, all or nothing: the folders that were there are
/// set aside, not deleted, until every new one is in place, and are moved back when
/// one cannot be.
pub fn restore(
    archive: &Path,
    data_dir: &Path,
    backups: &Path,
    now: u64,
) -> Result<Option<PathBuf>, String> {
    replace_from(archive, data_dir, backups, "before-restore", now, &|_| Ok(()))
}

/// As `restore`; the backup of what is there is named after `label`. `ready` is given
/// the unpacked archive before anything of the player's is touched: it may add to it,
/// and an error from it ends the restore with nothing changed.
pub(super) fn replace_from(
    archive: &Path,
    data_dir: &Path,
    backups: &Path,
    label: &str,
    now: u64,
    ready: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    let io = |e: std::io::Error| format!("Could not restore: {e}");
    let stage = data_dir.join(format!(".restore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let result = (|| {
        ziputil::extract(archive, &stage, None, &|_, _| {}, &AtomicBool::new(false))?;
        let incoming = profiles(&stage);
        if incoming.is_empty() {
            return Err(
                "This archive holds no saves (no profile with saves and storage).".to_string(),
            );
        }
        for profile in &incoming {
            // An empty folder is not stored as a file; the builder records it as an entry.
            for part in PARTS {
                if !stage.join(profile).join(part).is_dir()
                    && !archive_has_dir(archive, &format!("{profile}/{part}/"))
                {
                    return Err(format!(
                        "The archive's profile {profile} has no {part} folder, so it was not restored."
                    ));
                }
                fs::create_dir_all(stage.join(profile).join(part)).map_err(io)?;
            }
        }
        ready(&stage)?;
        let safety = if profiles(data_dir).is_empty() {
            None
        } else {
            Some(backup_with(
                data_dir,
                backups,
                label,
                now,
                false,
            )?)
        };
        swap_in(&stage, data_dir, &incoming, safety.as_deref())?;
        Ok(safety)
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

/// In the data folder while saves are replaced: written before the first folder is
/// moved, gone when all are in place or back. A launcher that is killed in between
/// leaves it behind, and one that could not put everything back does too.
const NOTE: &str = ".saves-unfinished.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    /// The profiles whose folders may be half replaced.
    profiles: Vec<String>,
    /// The backup with the saves from before, by its name. `None`: there were none.
    backup: Option<String>,
}

impl Note {
    /// `Err`: there is one, and it cannot be read.
    fn read(data_dir: &Path) -> Result<Option<Self>, String> {
        let bytes = match fs::read(data_dir.join(NOTE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let note: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        // Names only, never a way to another folder.
        let named = |name: &String| Path::new(name).file_name() == Some(name.as_ref());
        if !note.profiles.iter().chain(&note.backup).all(named) {
            return Err(format!("{NOTE} names another folder"));
        }
        Ok(Some(note))
    }
    /// On the disk before any folder is moved.
    fn write(&self, data_dir: &Path) -> std::io::Result<()> {
        let (path, tmp) = (data_dir.join(NOTE), data_dir.join(format!("{NOTE}.tmp")));
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)
    }
    fn remove(data_dir: &Path) -> std::io::Result<()> {
        match fs::remove_file(data_dir.join(NOTE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
    /// Leaves the note for the profiles in it, or none when there are none.
    fn keep(&self, data_dir: &Path) -> std::io::Result<()> {
        if self.profiles.is_empty() {
            Self::remove(data_dir)
        } else {
            self.write(data_dir)
        }
    }
}

/// What there is of the saves from before a replacement that was cut short.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Before {
    Backup(PathBuf),
    /// There were no saves then.
    Nothing,
    /// The backup is gone, or its name cannot be read.
    Lost,
}

/// Whether saves in `data_dir` were being replaced when the launcher ended. `saves` and
/// `storage` can then be of different days, or one of them missing.
pub fn unfinished(data_dir: &Path, backups: &Path) -> Option<Before> {
    let note = match Note::read(data_dir) {
        Ok(note) => note?,
        Err(_) => return Some(Before::Lost),
    };
    Some(match note.backup.map(|name| backups.join(name)) {
        None => Before::Nothing,
        Some(path) if path.is_file() => Before::Backup(path),
        Some(_) => Before::Lost,
    })
}

/// Goes back to the saves from before a replacement that was cut short: from the
/// backup, after one of what is there now. A profile that had no saves then has none
/// again; its half ones are set aside, not deleted. Returns whether there was such a one.
pub fn go_back(data_dir: &Path, backups: &Path, now: u64) -> Result<bool, String> {
    match unfinished(data_dir, backups) {
        None => return Ok(false),
        Some(Before::Lost) => {
            return Err("The backup of the saves from before was not found.".into());
        }
        Some(Before::Backup(archive)) => {
            restore(&archive, data_dir, backups, now)?;
        }
        Some(Before::Nothing) => {}
    }
    let Some(note) = Note::read(data_dir)? else {
        return Ok(false);
    };
    let io = |e: std::io::Error| format!("Could not set the unfinished saves aside: {e}");
    let held = free_held(data_dir);
    for profile in &note.profiles {
        for part in PARTS {
            let from = data_dir.join(profile).join(part);
            if from.exists() {
                fs::create_dir_all(held.join(profile)).map_err(io)?;
                fs::rename(&from, held.join(profile).join(part)).map_err(io)?;
            }
        }
    }
    Note::remove(data_dir).map_err(io)?;
    Ok(true)
}

/// The player goes on with the saves as they are: they are not asked about again.
pub fn keep_as_is(data_dir: &Path) -> Result<(), String> {
    Note::remove(data_dir).map_err(|e| format!("Could not write the data folder: {e}"))
}

/// Where the folders from before wait. One left by a restore that could not be undone
/// still holds the player's saves: it is never reused or deleted.
fn free_held(data_dir: &Path) -> PathBuf {
    let pid = std::process::id();
    let mut held = data_dir.join(format!(".before-restore-{pid}"));
    let mut n = 2;
    while held.exists() {
        held = data_dir.join(format!(".before-restore-{pid}-{n}"));
        n += 1;
    }
    held
}

/// Replaces the `saves` and `storage` folders of the `incoming` profiles with the ones
/// in `stage`. When a folder cannot be replaced, every folder already replaced is put
/// back, so a profile never ends up with the saves of one day and the storage of another.
/// If putting back fails as well, the message names the `safety` archive.
fn swap_in(
    stage: &Path,
    data_dir: &Path,
    incoming: &[String],
    safety: Option<&Path>,
) -> Result<(), String> {
    let held = free_held(data_dir);
    // Where an earlier one was cut short, the backup made then is the one that counts:
    // the one made now holds what that left behind.
    let before = Note::read(data_dir).ok().flatten();
    let mut note = before.clone().unwrap_or_else(|| Note {
        profiles: Vec::new(),
        backup: safety
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned()),
    });
    for profile in incoming {
        if !note.profiles.contains(profile) {
            note.profiles.push(profile.clone());
        }
    }
    note.write(data_dir)
        .map_err(|e| format!("Could not restore: {e}.\nYour saves are as they were."))?;
    // "<profile>/<part>" of every folder taken in hand, and whether one was there before.
    let mut swapped: Vec<(String, bool)> = Vec::new();
    // Profile folders that did not exist before.
    let mut made: Vec<PathBuf> = Vec::new();
    let failed = (|| -> Result<(), String> {
        let io = |e: std::io::Error| format!("Could not restore: {e}.");
        for profile in incoming {
            let home = data_dir.join(profile);
            if !home.exists() {
                fs::create_dir_all(&home).map_err(io)?;
                made.push(home.clone());
            }
            for part in PARTS {
                let rel = format!("{profile}/{part}");
                let target = home.join(part);
                let had = target.exists();
                if had {
                    fs::create_dir_all(held.join(profile))
                        .and_then(|_| failpoint::check("restore set aside", &rel))
                        .and_then(|_| fs::rename(&target, held.join(&rel)))
                        .map_err(|e| {
                            format!(
                                "Could not replace {profile}\\{part}: {e}. Close the game and try again."
                            )
                        })?;
                }
                swapped.push((rel.clone(), had));
                failpoint::check("restore swap", &rel)
                    .and_then(|_| fs::rename(stage.join(&rel), &target))
                    .map_err(io)?;
            }
        }
        Ok(())
    })()
    .err();
    let Some(why) = failed else {
        // Whole again, but for a profile of an earlier one that this did not bring.
        let mut left = before.unwrap_or_default();
        left.profiles.retain(|profile| !incoming.contains(profile));
        let _ = left.keep(data_dir);
        let _ = fs::remove_dir_all(&held);
        return Ok(());
    };

    // Back out, newest step first. A new folder is moved out of the way, not deleted,
    // so a failure here cannot leave half a folder behind either.
    let discard = stage.join(".undone");
    let mut stuck = Vec::new();
    for (i, (rel, had)) in swapped.iter().enumerate().rev() {
        let target = data_dir.join(rel);
        let step = (|| -> std::io::Result<()> {
            failpoint::check("restore put back", rel)?;
            if target.exists() {
                fs::create_dir_all(&discard)?;
                fs::rename(&target, discard.join(i.to_string()))?;
            }
            if *had {
                fs::rename(held.join(rel), &target)?;
            }
            Ok(())
        })();
        if let Err(e) = step {
            stuck.push(format!("{rel}: {e}"));
        }
    }
    for home in made.iter().rev() {
        // Only an empty folder goes.
        let _ = fs::remove_dir(home);
    }
    if stuck.is_empty() {
        let _ = before.unwrap_or_default().keep(data_dir);
        let _ = fs::remove_dir_all(&held);
        return Err(format!("{why}\nYour saves are as they were."));
    }
    let mut message = format!(
        "{why}\nThese folders could not be put back as they were:\n{}",
        stuck.join("\n")
    );
    if let Some(safety) = safety {
        message.push_str(&format!(
            "\nEverything from before the restore is in this backup: {}\nClose the game and restore that backup to get your saves back.",
            safety.display()
        ));
    }
    if held.exists() {
        message.push_str(&format!(
            "\nThe folders themselves were kept in {}",
            held.display()
        ));
    }
    Err(message)
}

/// Saves found in a folder the player chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The folder that holds `saves` and `storage`.
    pub folder: PathBuf,
    pub files: usize,
    pub bytes: u64,
    /// When the newest file under `saves` was written.
    pub newest_unix: u64,
}

fn has_part(dir: &Path) -> bool {
    PARTS.iter().any(|p| dir.join(p).is_dir())
}

/// Visits regular files under `dir` without materializing the file list.
/// The callback receives the relative parent directory, entry, and metadata.
/// A link is refused: what it leads to is not in the folder, and leaving it out quietly
/// would bring in half a save. Returns the folders under `dir` with nothing in them
/// (`dir` itself is the empty path).
fn walk_files(
    dir: &Path,
    mut visit: impl FnMut(&Path, &fs::DirEntry, &fs::Metadata) -> Result<(), String>,
) -> Result<Vec<PathBuf>, String> {
    let io = |at: &Path, e: std::io::Error| format!("Could not read {}: {e}", at.display());
    let (mut todo, mut empty) = (vec![PathBuf::new()], Vec::new());
    while let Some(rel) = todo.pop() {
        let at = dir.join(&rel);
        let mut any = false;
        for entry in fs::read_dir(&at).map_err(|e| io(&at, e))? {
            let entry = entry.map_err(|e| io(&at, e))?;
            any = true;
            let kind = entry.file_type().map_err(|e| io(&entry.path(), e))?;
            if kind.is_dir() {
                todo.push(rel.join(entry.file_name()));
            } else if kind.is_file() {
                let meta = entry.metadata().map_err(|e| io(&entry.path(), e))?;
                visit(&rel, &entry, &meta)?;
            } else {
                return Err(format!(
                    "{} is a link. Copy the real files into that folder first.",
                    entry.path().display()
                ));
            }
        }
        if !any {
            empty.push(rel);
        }
    }
    Ok(empty)
}

fn file_written_unix(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// Each file under `dir`, relative to it, with its size and the time it was written.
fn files_under(dir: &Path) -> Result<Vec<(PathBuf, u64, u64)>, String> {
    walk(dir).map(|(files, _)| files)
}

/// As [`files_under`], and the folders with nothing in them ([`walk_files`]).
pub(super) fn walk(dir: &Path) -> Result<(Vec<(PathBuf, u64, u64)>, Vec<PathBuf>), String> {
    let mut out = Vec::new();
    let empty = walk_files(dir, |rel, entry, meta| {
        out.push((
            rel.join(entry.file_name()),
            meta.len(),
            file_written_unix(meta),
        ));
        Ok(())
    })?;
    Ok((out, empty))
}

#[derive(Default)]
struct TreeSummary {
    files: usize,
    bytes: u64,
    newest_unix: u64,
}

fn summarize_tree(dir: &Path) -> Result<TreeSummary, String> {
    let mut summary = TreeSummary::default();
    walk_files(dir, |_, _, meta| {
        summary.files = summary.files.saturating_add(1);
        summary.bytes = summary.bytes.saturating_add(meta.len());
        summary.newest_unix = summary.newest_unix.max(file_written_unix(meta));
        Ok(())
    })?;
    Ok(summary)
}

/// Looks for the saves of `profile` in `chosen`: that profile's folder itself, its
/// `saves` or `storage`, the `data` folder around it, or a whole Larp folder. The
/// message for one that cannot be used says what to do. Nothing is changed.
pub fn look_in(chosen: &Path, profile: &str) -> Result<Found, String> {
    if !chosen.is_dir() {
        return Err("That folder does not exist.".into());
    }
    let is_part = chosen.file_name().is_some_and(|n| {
        PARTS
            .iter()
            .any(|p| n.to_string_lossy().eq_ignore_ascii_case(p))
    });
    let folder = [
        Some(chosen.to_owned()),
        Some(chosen.join(profile)),
        Some(chosen.join("data").join(profile)),
        Some(chosen.join("Larp").join("data").join(profile)),
        chosen.parent().filter(|_| is_part).map(Path::to_owned),
    ]
    .into_iter()
    .flatten()
    .find(|d| has_part(d))
    .ok_or_else(|| {
        format!(
            "No saves of this game were found in {}. Choose the Larp folder you played from before, its data folder, or the folder {profile} in it.",
            chosen.display()
        )
    })?;
    // LARP names the folder of each game after its id. One named after another id
    // holds the saves of another game.
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_id = name.len() == 8 && name.chars().all(|c| c.is_ascii_hexdigit());
    if is_id && !name.eq_ignore_ascii_case(profile) {
        return Err(format!(
            "The saves in {} belong to another game: this one's are in a folder named {profile}.",
            folder.display()
        ));
    }
    for part in PARTS {
        if !folder.join(part).is_dir() {
            return Err(format!(
                "{} has no {part} folder. Saves and storage belong together: without both the game may start anew. Copy the missing folder there from where you played before, then try again.",
                folder.display()
            ));
        }
    }
    // The game reads the outer one; which of the two is wanted is the player's to say.
    let inner = folder.join(profile);
    if !is_part && has_part(&inner) {
        return Err(format!(
            "There are two sets of saves here: one in {} and one in {} inside it. Choose the one you want by its own saves folder.",
            folder.display(),
            inner.display()
        ));
    }
    count(folder)
}

fn count(folder: PathBuf) -> Result<Found, String> {
    let saves = summarize_tree(&folder.join(PARTS[0]))?;
    if saves.files == 0 {
        return Err(format!(
            "The saves folder in {} is empty, so there is nothing to bring in.",
            folder.display()
        ));
    }
    let storage = summarize_tree(&folder.join(PARTS[1]))?;
    Ok(Found {
        files: saves.files.saturating_add(storage.files),
        bytes: saves.bytes.saturating_add(storage.bytes),
        newest_unix: saves.newest_unix,
        folder,
    })
}

/// Copies the saves in `from` (a folder `look_in` found) to `profile` under
/// `data_dir`. What is there now is backed up first (the returned path) and then
/// replaced as a whole, all or nothing, as in `restore`. `from` is only read.
pub fn bring_in(
    from: &Path,
    data_dir: &Path,
    profile: &str,
    backups: &Path,
    now: u64,
) -> Result<Option<PathBuf>, String> {
    let io = |e: std::io::Error| format!("Could not copy the saves: {e}");
    let home = data_dir.join(profile);
    if let (Ok(a), Ok(b)) = (fs::canonicalize(from), fs::canonicalize(&home)) {
        if a == b {
            return Err(
                "These are the saves LARP uses already, so there is nothing to bring in.".into(),
            );
        }
        if PARTS.iter().any(|p| a.starts_with(b.join(p))) {
            return Err(
                "That folder is inside the saves LARP uses now. Move it out of there first.".into(),
            );
        }
    }
    let stage = data_dir.join(format!(".bring-in-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let result = (|| {
        for part in PARTS {
            let (source, target) = (from.join(part), stage.join(profile).join(part));
            fs::create_dir_all(&target).map_err(io)?;
            for (rel, size, _) in files_under(&source)? {
                let to = target.join(&rel);
                if let Some(dir) = to.parent() {
                    fs::create_dir_all(dir).map_err(io)?;
                }
                let copied = failpoint::check("bring in", &rel.to_string_lossy())
                    .and_then(|_| fs::copy(source.join(&rel), &to))
                    .map_err(io)?;
                if copied != size {
                    return Err(format!(
                        "{} changed while it was copied. Close the game that uses it and try again.",
                        source.join(&rel).display()
                    ));
                }
            }
        }
        let safety = if profiles(data_dir).is_empty() {
            None
        } else {
            Some(backup_with(
                data_dir,
                backups,
                "before-bringing-in",
                now,
                false,
            )?)
        };
        swap_in(&stage, data_dir, &[profile.to_owned()], safety.as_deref())?;
        Ok(safety)
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

fn archive_has_dir(archive: &Path, name: &str) -> bool {
    fs::File::open(archive)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
        .is_some_and(|z| z.file_names().any(|n| n == name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    fn seed(data: &Path, profile: &str, slot: &str) {
        fs::create_dir_all(data.join(profile).join("saves/0001")).unwrap();
        fs::create_dir_all(data.join(profile).join("storage/settings")).unwrap();
        fs::write(data.join(profile).join("saves/0001/slot.bin"), slot).unwrap();
        fs::write(
            data.join(profile).join("storage/settings/cfg"),
            format!("cfg {slot}"),
        )
        .unwrap();
        fs::write(data.join(profile).join("settings.ini"), "keep me").unwrap();
    }
    fn read(p: PathBuf) -> String {
        String::from_utf8(fs::read(p).unwrap()).unwrap()
    }

    #[test]
    fn backs_up_and_restores_saves_and_storage_together() {
        let dir = temp_dir("saves");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        assert!(
            backup(&data, &backups, "", 1000)
                .unwrap_err()
                .contains("no saves")
        );
        seed(&data, "AB12", "day one");
        assert_eq!(profiles(&data), ["AB12"]);
        let first = backup(&data, &backups, "before boss!", 1_797_225_583).unwrap();
        assert_eq!(
            first.file_name().unwrap(),
            "saves-20261214-051943-before-boss.zip"
        );

        // Play on, then go back to the backup.
        seed(&data, "AB12", "day two");
        fs::write(data.join("AB12/saves/0001/extra.bin"), "new file").unwrap();
        let safety = restore(&first, &data, &backups, 1_797_225_600)
            .unwrap()
            .expect("the current saves are backed up first");
        assert!(
            safety
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("before-restore.zip")
        );
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day one");
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day one");
        assert!(
            !data.join("AB12/saves/0001/extra.bin").exists(),
            "the folders are replaced, not merged"
        );
        assert_eq!(
            read(data.join("AB12/settings.ini")),
            "keep me",
            "other files of the profile stay"
        );
        assert!(
            !data
                .join(format!(".restore-{}", std::process::id()))
                .exists()
        );

        // The safety backup holds what was there before the restore.
        restore(&safety, &data, &backups, 1_797_225_700).unwrap();
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day two");
        assert_eq!(read(data.join("AB12/saves/0001/extra.bin")), "new file");
        assert_eq!(list(&backups).len(), 3);
        assert!(list(&backups).iter().all(|b| b.size > 0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_cannot_be_read_counts_as_a_save() {
        use std::io::{Error, ErrorKind};
        assert!(holds_saves(Err(Error::from(ErrorKind::PermissionDenied))));
        assert!(unread(&Error::from(ErrorKind::PermissionDenied)));
        assert!(!unread(&Error::from(ErrorKind::NotFound)));

        let dir = temp_dir("saves-unread");
        assert!(!holds_saves(Ok(dir.join("gone"))));
        fs::write(dir.join("file"), "x").unwrap();
        assert!(!holds_saves(Ok(dir.join("file"))));
        fs::create_dir_all(dir.join("P/saves")).unwrap();
        assert!(!holds_saves(Ok(dir.join("P"))));
        assert!(!any(&dir));
        // A file where the folder should be cannot be listed.
        fs::write(dir.join("P/storage"), "x").unwrap();
        assert!(holds_saves(Ok(dir.join("P"))));
        assert!(any(&dir));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_half_a_profile_and_foreign_archives() {
        let dir = temp_dir("saves-bad");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        fs::create_dir_all(data.join("P/saves")).unwrap();
        assert!(
            backup(&data, &backups, "", 5)
                .unwrap_err()
                .contains("no storage folder")
        );
        assert!(
            list(&backups).is_empty(),
            "a failed backup leaves no zip behind"
        );

        seed(&data, "P", "mine");
        let half = dir.join("half.zip");
        crate::core::ziputil::tests::raw_zip(&half, &[("P/saves/0001/slot.bin", b"theirs")]);
        assert!(
            restore(&half, &data, &backups, 6)
                .unwrap_err()
                .contains("no storage folder")
        );
        let other = dir.join("other.zip");
        crate::core::ziputil::tests::raw_zip(&other, &[("readme.txt", b"hello")]);
        assert!(
            restore(&other, &data, &backups, 7)
                .unwrap_err()
                .contains("holds no saves")
        );
        let evil = dir.join("evil.zip");
        crate::core::ziputil::tests::raw_zip(
            &evil,
            &[("P/saves/a", b"x"), ("P/storage/../../../out.txt", b"x")],
        );
        assert!(
            restore(&evil, &data, &backups, 8)
                .unwrap_err()
                .contains("unsafe path")
        );
        assert_eq!(
            read(data.join("P/saves/0001/slot.bin")),
            "mine",
            "nothing was touched"
        );
        assert!(
            list(&backups).is_empty(),
            "no safety backup is made for a refused archive"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_storage_folder_survives_the_round_trip() {
        let dir = temp_dir("saves-empty");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        fs::create_dir_all(data.join("P/saves")).unwrap();
        fs::create_dir_all(data.join("P/storage")).unwrap();
        fs::write(data.join("P/saves/s"), "1").unwrap();
        let zip = backup(&data, &backups, "", 9).unwrap();
        fs::remove_dir_all(data.join("P")).unwrap();
        assert_eq!(
            restore(&zip, &data, &backups, 10).unwrap(),
            None,
            "nothing to protect, so no safety backup"
        );
        assert!(data.join("P/storage").is_dir());
        assert_eq!(read(data.join("P/saves/s")), "1");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_works_when_half_of_the_current_state_is_gone() {
        let dir = temp_dir("saves-half");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        seed(&data, "P", "good");
        let good = backup(&data, &backups, "good", 10).unwrap();
        // The storage folder is lost and the save damaged: restoring must still work,
        // and what was there is kept first.
        fs::remove_dir_all(data.join("P/storage")).unwrap();
        fs::write(data.join("P/saves/0001/slot.bin"), "damaged").unwrap();
        let safety = restore(&good, &data, &backups, 11)
            .unwrap()
            .expect("a safety copy");
        assert_eq!(read(data.join("P/saves/0001/slot.bin")), "good");
        assert_eq!(read(data.join("P/storage/settings/cfg")), "cfg good");
        // The safety copy holds the damaged state and can itself be restored.
        restore(&safety, &data, &backups, 12).unwrap();
        assert_eq!(read(data.join("P/saves/0001/slot.bin")), "damaged");
        assert!(data.join("P/storage").is_dir());
        assert!(!data.join("P/storage/settings/cfg").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restore_that_fails_halfway_puts_both_folders_back() {
        use crate::core::failpoint;
        let dir = temp_dir("saves-half");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        seed(&data, "AB12", "day one");
        let first = backup(&data, &backups, "", 1000).unwrap();
        seed(&data, "AB12", "day two");
        fs::write(data.join("AB12/saves/0001/extra.bin"), "new file").unwrap();

        // `saves` has been swapped already when `storage` cannot be.
        failpoint::arm(&["restore swap AB12/storage"]);
        let failed = restore(&first, &data, &backups, 2000);
        failpoint::disarm();
        let message = failed.unwrap_err();
        // Not the saves of day one beside the storage of day two: both are from day two.
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day two");
        assert_eq!(read(data.join("AB12/saves/0001/extra.bin")), "new file");
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day two");
        assert_eq!(read(data.join("AB12/settings.ini")), "keep me");
        assert!(message.contains("as they were"), "{message}");
        let left: Vec<String> = fs::read_dir(&data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["AB12"], "nothing is left lying beside the profile");

        // The safety copy was made all the same, and trying again works.
        assert_eq!(list(&backups).len(), 2);
        restore(&first, &data, &backups, 3000).unwrap();
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day one");
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day one");
        assert!(!data.join("AB12/saves/0001/extra.bin").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Runs `f` until the launcher is "killed" at `place`.
    fn killed_at(place: &str, f: impl FnOnce()) {
        use crate::core::failpoint;
        failpoint::arm(&[&format!("kill {place}")]);
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        failpoint::disarm();
        assert!(ended.is_err(), "{place} was not reached");
    }

    /// The first leaves no `saves`, the second the saves of one day beside the storage
    /// of another, the third no `storage`.
    #[test]
    fn a_launcher_killed_while_it_replaces_saves_can_go_back() {
        for place in [
            "restore swap AB12/saves",
            "restore set aside AB12/storage",
            "restore swap AB12/storage",
        ] {
            let dir = temp_dir("saves-killed");
            let (data, backups) = (dir.join("data"), dir.join("backups"));
            seed(&data, "AB12", "day one");
            let first = backup(&data, &backups, "", 1000).unwrap();
            seed(&data, "AB12", "day two");
            assert_eq!(unfinished(&data, &backups), None);
            killed_at(place, || {
                let _ = restore(&first, &data, &backups, 2000);
            });
            let Some(Before::Backup(before)) = unfinished(&data, &backups) else {
                panic!("{place}: nothing is offered");
            };
            assert!(before.to_string_lossy().ends_with("before-restore.zip"));
            // Killed again on the way back: the backup offered is still the first one,
            // not the one of what the first left behind.
            killed_at("restore swap AB12/storage", || {
                let _ = go_back(&data, &backups, 3000);
            });
            assert_eq!(unfinished(&data, &backups), Some(Before::Backup(before)));

            assert_eq!(go_back(&data, &backups, 4000), Ok(false), "{place}");
            assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day two");
            assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day two");
            assert_eq!(unfinished(&data, &backups), None);
            assert_eq!(go_back(&data, &backups, 5000), Ok(false), "nothing to do");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn half_brought_in_saves_are_set_aside_where_there_were_none() {
        let dir = temp_dir("saves-killed-new");
        let (from, data, backups) = (dir.join("from"), dir.join("data"), dir.join("backups"));
        seed(&from, "AB12", "theirs");
        let bring = |now| bring_in(&from.join("AB12"), &data, "AB12", &backups, now);
        killed_at("restore swap AB12/storage", || {
            let _ = bring(1000);
        });
        assert_eq!(unfinished(&data, &backups), Some(Before::Nothing));
        assert_eq!(go_back(&data, &backups, 2000), Ok(true));
        assert!(profiles(&data).is_empty() && unfinished(&data, &backups).is_none());
        let held = data.join(format!(".before-restore-{}", std::process::id()));
        assert_eq!(read(held.join("AB12/saves/0001/slot.bin")), "theirs");

        // Beside another game's saves: those are put back, the new ones set aside.
        seed(&data, "CD34", "other");
        killed_at("restore swap AB12/storage", || {
            let _ = bring(3000);
        });
        assert_eq!(go_back(&data, &backups, 4000), Ok(true));
        assert_eq!(profiles(&data), ["CD34"]);
        assert_eq!(read(data.join("CD34/saves/0001/slot.bin")), "other");
        bring(5000).unwrap();
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg theirs");
        assert_eq!(unfinished(&data, &backups), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lost_backup_is_said_and_a_note_leads_nowhere_else() {
        let dir = temp_dir("saves-note");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        seed(&data, "AB12", "mine");
        for text in [
            r#"{"profiles":["AB12"],"backup":"saves-gone.zip"}"#,
            r#"{"profiles":["../AB12"],"backup":null}"#,
            r#"{"profiles":["AB12"],"backup":"../other.zip"}"#,
            "",
        ] {
            fs::write(data.join(NOTE), text).unwrap();
            assert_eq!(unfinished(&data, &backups), Some(Before::Lost), "{text}");
            assert!(go_back(&data, &backups, 1000).unwrap_err().contains("not found"));
            assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "mine");
        }
        keep_as_is(&data).unwrap();
        assert_eq!(unfinished(&data, &backups), None);
        keep_as_is(&data).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restore_that_cannot_be_undone_names_the_safety_backup() {
        use crate::core::failpoint;
        let dir = temp_dir("saves-stuck");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        seed(&data, "AB12", "day one");
        let first = backup(&data, &backups, "", 1000).unwrap();
        seed(&data, "AB12", "day two");

        // `storage` cannot be swapped, and then `saves` cannot be moved back.
        failpoint::arm(&["restore swap AB12/storage", "restore put back AB12/saves"]);
        let failed = restore(&first, &data, &backups, 2000);
        failpoint::disarm();
        let message = failed.unwrap_err();
        let safety = list(&backups)
            .into_iter()
            .find(|b| b.name.contains("before-restore"))
            .expect("the safety copy")
            .path;
        assert!(
            message.contains(&safety.display().to_string()),
            "the whole path of the safety backup is in the message: {message}"
        );
        // What could be put back was, and the folder that could not be was not deleted.
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day two");
        let held = data.join(format!(".before-restore-{}", std::process::id()));
        assert_eq!(read(held.join("AB12/saves/0001/slot.bin")), "day two");
        assert!(message.contains(&held.display().to_string()), "{message}");

        assert_eq!(unfinished(&data, &backups), Some(Before::Backup(safety.clone())));

        // The backup the message names brings back everything from before.
        restore(&safety, &data, &backups, 3000).unwrap();
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day two");
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day two");
        assert!(
            held.exists(),
            "a later restore does not delete what was kept"
        );
        assert_eq!(unfinished(&data, &backups), None);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Every file under `dir` with its content.
    fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out: Vec<_> = files_under(dir)
            .unwrap()
            .into_iter()
            .map(|(rel, ..)| (rel.clone(), fs::read(dir.join(rel)).unwrap()))
            .collect();
        out.sort();
        out
    }

    /// Run with `cargo test --manifest-path apps/launcher/Cargo.toml --locked --lib core::saves::tests::bench_look_in_large_tree -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual filesystem traversal benchmark"]
    fn bench_look_in_large_tree() {
        use std::hint::black_box;
        use std::time::Instant;

        let dir = temp_dir("saves-bench");
        let profile = "0A1B2C3D";
        let folder = dir.join(profile);
        for part in ["saves", "storage"] {
            let root = folder.join(part);
            for bucket in 0..64 {
                fs::create_dir_all(root.join(format!("bucket-{bucket:02}"))).unwrap();
            }
            for file in 0..5_000 {
                let path = root
                    .join(format!("bucket-{:02}", file % 64))
                    .join(format!("slot-{file:05}.bin"));
                fs::write(path, [file as u8]).unwrap();
            }
        }

        let warm = look_in(&folder, profile).unwrap();
        assert_eq!((warm.files, warm.bytes), (10_000, 10_000));
        black_box(warm);
        for sample in 0..7 {
            let start = Instant::now();
            let found = look_in(&folder, profile).unwrap();
            black_box((found.files, found.bytes, found.newest_unix));
            eprintln!(
                "sample={} files={} ns_per_scan={}",
                sample + 1,
                found.files,
                start.elapsed().as_nanos()
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_are_found_from_any_folder_around_them() {
        let dir = temp_dir("look");
        let profile = "0A1B2C3D";
        let old = dir.join("old");
        let data = old.join("Larp").join("data");
        seed(&data, profile, "old");
        let home = data.join(profile);
        for chosen in [
            old.clone(),
            old.join("Larp"),
            data.clone(),
            home.clone(),
            home.join("saves"),
            home.join("storage"),
        ] {
            let found = look_in(&chosen, profile).expect(&chosen.display().to_string());
            assert_eq!((&found.folder, found.files, found.bytes), (&home, 2, 10));
            assert!(found.newest_unix > 1_700_000_000);
        }
        let refused = |chosen: &Path| look_in(chosen, profile).unwrap_err();
        assert!(refused(&dir.join("gone")).contains("does not exist"));
        assert!(refused(&dir).contains(profile), "says which folder to look for");
        // The saves of another game, however they were pointed at.
        seed(&data, "11111111", "other");
        assert!(refused(&data.join("11111111")).contains("another game"));
        assert!(look_in(&data, profile).is_ok(), "this game's are beside them");
        // A copy made into itself: which of the two is meant has to be said.
        seed(&home, profile, "inner");
        assert!(refused(&home).contains("two sets of saves"));
        assert!(refused(&data).contains("two sets of saves"));
        assert_eq!(look_in(&home.join("saves"), profile).unwrap().folder, home);
        let inner = home.join(profile);
        assert_eq!(look_in(&inner, profile).unwrap().folder, inner);
        // Half a profile, and an empty one.
        fs::remove_dir_all(inner.join("storage")).unwrap();
        assert!(refused(&inner).contains("no storage folder"));
        fs::create_dir_all(inner.join("storage")).unwrap();
        fs::remove_dir_all(inner.join("saves/0001")).unwrap();
        assert!(refused(&inner).contains("is empty"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_brought_in_replace_the_old_ones_after_a_backup_and_stay_where_they_were() {
        use crate::core::failpoint;
        let dir = temp_dir("bring");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        let profile = "0A1B2C3D";
        let from = dir.join("elsewhere");
        seed(&dir, "elsewhere", "old game");
        fs::create_dir_all(from.join("storage/empty")).unwrap();
        fs::write(from.join("settings.ini"), "of the other copy").unwrap();
        let source = tree(&from);

        // Nothing there yet: no backup is needed.
        assert_eq!(bring_in(&from, &data, profile, &backups, 1000), Ok(None));
        let slot = data.join(profile).join("saves/0001/slot.bin");
        assert_eq!(read(slot.clone()), "old game");
        assert!(
            !data.join(profile).join("settings.ini").exists(),
            "only saves and storage are copied"
        );

        // A new game was started meanwhile: it is kept in a backup, not merged.
        seed(&data, profile, "new game");
        fs::write(data.join(profile).join("saves/0001/new.bin"), "n").unwrap();
        let now = tree(&data);

        // A copy that fails halfway changes nothing.
        for place in ["bring in cfg", "restore swap 0A1B2C3D/storage"] {
            let place = place.replace("cfg", &Path::new("settings").join("cfg").to_string_lossy());
            failpoint::arm(&[place.as_str()]);
            let failed = bring_in(&from, &data, profile, &backups, 1500);
            failpoint::disarm();
            assert!(failed.is_err(), "{place}");
            assert_eq!(tree(&data), now, "{place}");
        }

        let safety = bring_in(&from, &data, profile, &backups, 2000)
            .unwrap()
            .expect("a backup of the new game");
        assert!(safety.to_string_lossy().ends_with("before-bringing-in.zip"));
        assert_eq!(read(slot.clone()), "old game");
        assert!(!data.join(profile).join("saves/0001/new.bin").exists());
        assert_eq!(read(data.join(profile).join("settings.ini")), "keep me");
        assert_eq!(tree(&from), source, "the source is only read");
        assert_eq!(profiles(&data), [profile]);
        assert_eq!(fs::read_dir(&data).unwrap().count(), 1, "nothing left over");
        restore(&safety, &data, &backups, 3000).unwrap();
        assert_eq!(read(slot), "new game");

        // The saves in use are not brought into themselves.
        let used = data.join(profile);
        let before = list(&backups).len();
        assert!(
            bring_in(&used, &data, profile, &backups, 4000)
                .unwrap_err()
                .contains("uses already")
        );
        assert_eq!(list(&backups).len(), before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_restore_of_a_new_profile_leaves_no_trace() {
        use crate::core::failpoint;
        let dir = temp_dir("saves-new");
        let (data, backups) = (dir.join("data"), dir.join("backups"));
        seed(&data, "AB12", "day one");
        let first = backup(&data, &backups, "", 1000).unwrap();
        fs::remove_dir_all(&data).unwrap();
        fs::create_dir_all(&data).unwrap();
        failpoint::arm(&["restore swap AB12/storage"]);
        let failed = restore(&first, &data, &backups, 2000);
        failpoint::disarm();
        assert!(failed.is_err());
        assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
        assert_eq!(restore(&first, &data, &backups, 3000).unwrap(), None);
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day one");
        fs::remove_dir_all(dir).unwrap();
    }
}
