// SPDX-License-Identifier: GPL-3.0-or-later
//! Installing and updating a `Larp` folder from a verified release zip, and going
//! back to the version before. The package is unpacked to a staging folder beside
//! the target and moved in file by file (as Hi_Voltag3's launcher stages installs);
//! every file it replaces is kept for one rollback.
//!
//! An install and a rollback are each all or nothing. The plan is written down
//! before the first file moves, a file is never removed before its replacement is
//! in place, and the rollback of the version before is only given up when the new
//! install is complete. What a crash leaves half done is settled by `recover`: an
//! install is taken back, a rollback is finished.
//!
//! A rollback folder holds the only copy of the files of the version before. It is
//! deleted only when it is shown to hold none of them: its plan was read and every
//! file in it was put back, or nothing but the plan is in it. A plan that cannot be
//! read is not a plan that is absent: the folder is then left alone and reported.

use super::config::{Unreadable, read_json_strict};
use super::larp;
use super::releases::Flavor;
use super::{Os, failpoint, ziputil};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// What belongs to the player. An update never replaces these when they exist, and
/// the shader cache in `cache` is one of them, so an update keeps it.
pub const USER_OWNED: &[&str] = &[
    "data",
    "cache",
    "logs",
    "mods",
    "user.env",
    "user.ps1",
    "options.ini",
    "controls.ini",
    "bindings.ini",
    "game-dir.txt",
];
pub const ROLLBACK_DIR: &str = ".launcher-rollback";
pub const RECORD_FILE: &str = ".launcher-install.json";
/// The rollback of an install that has not finished. It takes the name of
/// `ROLLBACK_DIR` only when the install is complete.
const PENDING_DIR: &str = ".launcher-rollback.new";
/// The rollback before, for the moment the two change places.
const RETIRED_DIR: &str = ".launcher-rollback.old";
/// The plan of an install, in its rollback folder.
const JOURNAL: &str = "rollback.json";
/// In a rollback folder: what was live while files are being put back. It is there
/// only while going back is under way, or after it was cut short.
const ASIDE: &str = ".undo";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallRecord {
    pub tag: String,
    pub asset: String,
    pub sha256: String,
    pub flavor: Option<Flavor>,
    pub installed_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RollbackRecord {
    previous: Option<InstallRecord>,
    /// Files the update replaced; their old contents are in the rollback folder.
    replaced: Vec<String>,
    /// Files the update added; a rollback removes them.
    added: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub replaced: usize,
    pub added: usize,
    pub kept: usize,
}

pub fn read_record(root: &Path) -> Option<InstallRecord> {
    super::config::read_json(&root.join(RECORD_FILE))
}

/// The version a rollback would return to, when there is one. A plan that is there
/// and cannot be read still counts: going back is offered, and says what is wrong.
pub fn rollback_target(root: &Path) -> Option<String> {
    let previous = match read_journal(&root.join(ROLLBACK_DIR)) {
        Ok(Some(rb)) => rb.previous,
        Ok(None) => return None,
        Err(_) => None,
    };
    Some(
        previous
            .map(|p| p.tag)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "the previous files".into()),
    )
}

/// The plan in a rollback folder. `Ok(None)` only when there is none.
fn read_journal(store: &Path) -> Result<Option<RollbackRecord>, Unreadable> {
    read_json_strict(&store.join(JOURNAL))
}

/// The files in a rollback folder that are not its own bookkeeping (the plan, and
/// the name the plan has while it is being written). Each is, or may be, a file of
/// the version before. Empty folders count for nothing.
fn payload_in(store: &Path) -> std::io::Result<Vec<String>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) -> std::io::Result<()> {
        let being_written = Path::new(JOURNAL).with_extension("tmp");
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let path = if rel.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                format!("{rel}/{}", name.to_string_lossy())
            };
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), &path, out)?;
            } else if !(rel.is_empty() && (name == JOURNAL || name == being_written.as_os_str())) {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(store, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// Deletes a rollback folder that holds no file of the version before, and only
/// then. One that does, or that cannot be looked into, is left exactly as it is.
fn discard_spent(store: &Path) -> Result<(), String> {
    let shown = store.display();
    match payload_in(store) {
        Ok(files) if files.is_empty() => {
            let _ = fs::remove_dir_all(store);
            Ok(())
        }
        Ok(files) => {
            let more = files.len() - 1;
            Err(format!(
                "There are files in {shown} that no plan of an install accounts for: {}{}. They may be the files of the version before, so nothing was removed. Copy them back over the Larp folder by hand if they are, then move that folder away to go on.",
                files[0],
                if more == 0 {
                    String::new()
                } else {
                    format!(" and {more} more")
                }
            ))
        }
        Err(e) => Err(format!(
            "The folder {shown} could not be looked into ({e}), so it was left as it is. Close whatever holds it and try again."
        )),
    }
}

/// What to say when the plan in `store` is there and gave nothing. The folder is
/// named, because the files of the version before are in it and nowhere else.
fn plan_unreadable(store: &Path, why: &Unreadable) -> String {
    let shown = store.display();
    let mut text = format!(
        "The plan rollback.json in {shown} is there, but {why}.\nThat folder holds the files of the version before, and nothing in it was removed or changed. Close whatever may hold the file (the game, an editor, a virus scanner) and try again."
    );
    if matches!(why, Unreadable::Invalid(_)) {
        text.push_str(
            " If this message stays, the plan is damaged: the files in that folder can be copied back over the Larp folder by hand.",
        );
    }
    text
}

fn user_owned(rel: &str) -> bool {
    let top = rel.split('/').next().unwrap_or(rel);
    USER_OWNED.iter().any(|u| u.eq_ignore_ascii_case(top))
}

/// Moves a file. One that is at `to` is replaced in the same step; it is never
/// removed first, so a move that fails leaves it as it was.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::rename(from, to)
}

/// Writes the version record, or removes it when there was none.
fn put_record(root: &Path, record: Option<&InstallRecord>) -> std::io::Result<()> {
    let path = root.join(RECORD_FILE);
    match record {
        Some(r) if read_record(root).as_ref() == Some(r) => Ok(()),
        Some(r) => super::config::write_json(&path, r),
        None => match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// What `undo` moved. Nothing is deleted until `commit`, so `revert` can still
/// return the folder to how `undo` found it.
struct Undone {
    root: PathBuf,
    store: PathBuf,
    /// Files whose earlier contents are live again; the newer ones wait aside.
    restored: Vec<String>,
    /// Files of the update that were taken out; they wait aside.
    removed: Vec<String>,
}

impl Undone {
    /// Takes the step back: the newer files are live again and the earlier ones are
    /// back in the store, ready for another try.
    fn revert(self) -> Result<(), String> {
        let aside = self.store.join(ASIDE);
        let mut problems = Vec::new();
        for rel in self.restored.iter().rev() {
            let live = self.root.join(rel);
            let step = move_file(&live, &self.store.join(rel)).and_then(|_| {
                if aside.join(rel).exists() {
                    move_file(&aside.join(rel), &live)
                } else {
                    Ok(())
                }
            });
            if let Err(e) = step {
                problems.push(format!("{rel}: {e}"));
            }
        }
        for rel in self.removed.iter().rev() {
            if let Err(e) = move_file(&aside.join(rel), &self.root.join(rel)) {
                problems.push(format!("{rel}: {e}"));
            }
        }
        if problems.is_empty() {
            let _ = fs::remove_dir_all(&aside);
            Ok(())
        } else {
            Err(format!(
                "These files are not as they were; go back again to finish:\n{}",
                problems.join("\n")
            ))
        }
    }

    /// Makes the step final: what waited aside is deleted.
    fn commit(self) {
        let _ = fs::remove_dir_all(self.store.join(ASIDE));
    }
}

/// Why `undo` stopped.
struct UndoFailed {
    /// The file and the error.
    what: String,
    /// `None`: the folder is as `undo` found it. Otherwise what is not.
    left: Option<String>,
}

/// Puts the files in `store` back in place of the ones an install put there, and
/// takes out the files that install added. All or nothing: when a file cannot be put
/// back, the ones already put back are returned and the folder is as it was.
///
/// It can be run again after a failure or a crash: a file whose earlier contents are
/// no longer in the store was put back already and is left alone.
///
/// `keep_player_files`: leave what belongs to the player even when the install
/// brought it (a first install brings `options.ini`; going back must not remove it).
fn undo(
    root: &Path,
    store: &Path,
    rb: &RollbackRecord,
    keep_player_files: bool,
) -> Result<Undone, UndoFailed> {
    let aside = store.join(ASIDE);
    // Left by a try that was cut short: what that try put back stays put back.
    let _ = fs::remove_dir_all(&aside);
    let mut done = Undone {
        root: root.to_owned(),
        store: store.to_owned(),
        restored: Vec::new(),
        removed: Vec::new(),
    };
    let mut failed = None;
    for rel in &rb.replaced {
        let (earlier, live) = (store.join(rel), root.join(rel));
        if !earlier.is_file() {
            continue;
        }
        let step = (|| -> std::io::Result<()> {
            if live.exists() {
                move_file(&live, &aside.join(rel))?;
            }
            failpoint::check("put back", rel)?;
            move_file(&earlier, &live)
        })();
        match step {
            Ok(()) => done.restored.push(rel.clone()),
            Err(e) => {
                if !live.exists() && aside.join(rel).exists() {
                    let _ = move_file(&aside.join(rel), &live);
                }
                failed = Some(format!("{rel}: {e}"));
                break;
            }
        }
    }
    if failed.is_none() {
        // Every earlier file is back. Only now go the files the install added.
        for rel in &rb.added {
            let live = root.join(rel);
            if !live.exists() || (keep_player_files && user_owned(rel)) {
                continue;
            }
            match move_file(&live, &aside.join(rel)) {
                Ok(()) => done.removed.push(rel.clone()),
                Err(e) => {
                    failed = Some(format!("{rel}: {e}"));
                    break;
                }
            }
        }
    }
    match failed {
        None => Ok(done),
        Some(what) => Err(UndoFailed {
            what,
            left: done.revert().err(),
        }),
    }
}

/// Takes an install that did not finish back: its files, then the version record.
/// Its rollback folder is removed only when both are as they were.
fn abandon(root: &Path, pending: &Path, rb: &RollbackRecord) -> Result<(), String> {
    const LATER: &str = "Part of the new version is still in place. Close the game and start the launcher again: it takes the unfinished install back before anything else.";
    undo(root, pending, rb, false)
        .map_err(|f| format!("Could not put back {}.\n{LATER}", f.what))?
        .commit();
    put_record(root, rb.previous.as_ref())
        .map_err(|e| format!("The version record could not be put back: {e}.\n{LATER}"))?;
    // Every file the plan names is back in place: nothing but the plan is left.
    discard_spent(pending)
}

/// The finished install's rollback takes the place of the one before it. The one
/// before is deleted only when the new one has its name.
fn commit_rollback(root: &Path) -> std::io::Result<()> {
    let (live, pending, retired) = (
        root.join(ROLLBACK_DIR),
        root.join(PENDING_DIR),
        root.join(RETIRED_DIR),
    );
    let _ = fs::remove_dir_all(&retired);
    let had = live.exists();
    if had {
        fs::rename(&live, &retired)?;
    }
    if let Err(e) = failpoint::check("install", "commit").and_then(|_| fs::rename(&pending, &live))
    {
        if had {
            // If this fails too, `recover` gives the folder its name back later.
            let _ = fs::rename(&retired, &live);
        }
        return Err(e);
    }
    let _ = fs::remove_dir_all(&retired);
    Ok(())
}

/// Whether an install or a rollback was cut short and `recover` has work to do.
pub fn interrupted(root: &Path) -> bool {
    root.join(PENDING_DIR).is_dir()
        || root.join(RETIRED_DIR).is_dir()
        || root.join(ROLLBACK_DIR).join(ASIDE).is_dir()
}

/// Takes back what an interrupted install left behind, and gives a rollback folder
/// caught between its two names its name back. `true` when there was something to do.
fn settle_install(root: &Path) -> Result<bool, String> {
    let (live, pending, retired) = (
        root.join(ROLLBACK_DIR),
        root.join(PENDING_DIR),
        root.join(RETIRED_DIR),
    );
    let found = pending.is_dir() || retired.is_dir();
    const NOT_TAKEN_BACK: &str = "An install that did not finish could not be taken back.";
    let unfinished = if pending.is_dir() {
        match read_journal(&pending) {
            Ok(Some(rb)) => abandon(root, &pending, &rb),
            // No plan: the install stopped before its first file moved, so the
            // folder should be empty. It goes only if it is.
            Ok(None) => discard_spent(&pending)
                .map_err(|e| format!("Its plan (rollback.json) is missing.\n{e}")),
            // A plan that cannot be read says nothing about what moved. The folder
            // may hold every file of the version before: it stays.
            Err(why) => Err(plan_unreadable(&pending, &why)),
        }
        .map_err(|e| format!("{NOT_TAKEN_BACK}\n{e}"))
    } else {
        Ok(())
    };
    // The rollback before gets its name back whatever became of the unfinished one.
    if retired.is_dir() {
        if live.exists() {
            let _ = fs::remove_dir_all(&retired);
        } else {
            fs::rename(&retired, &live)
                .map_err(|e| format!("The files of the version before could not be kept: {e}"))?;
        }
    }
    unfinished?;
    Ok(found)
}

/// Settles what was cut short by a crash or a failure that could not be undone: an
/// unfinished install is taken back, an unfinished rollback is finished. Returns
/// whether there was anything to do; does nothing when nothing was interrupted.
/// Until it succeeds the folder may hold files of two versions and must not be started.
pub fn recover(root: &Path) -> Result<bool, String> {
    let mut found = settle_install(root)?;
    if root.join(ROLLBACK_DIR).join(ASIDE).is_dir() {
        go_back(root).map_err(|e| {
            format!("Going back to the earlier version did not finish, and still cannot be finished.\n{e}")
        })?;
        found = true;
    }
    Ok(found)
}

/// Installs or updates `root` from `zip_path` (already verified against its SHA-256).
/// On any failure the folder, its version record and the rollback of the version
/// before are returned to the state they were in.
pub fn install_zip(
    zip_path: &Path,
    root: &Path,
    os: Os,
    record: InstallRecord,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<InstallReport, String> {
    let io = |e: std::io::Error| format!("Could not install: {e}");
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("The install folder has no name.")?;
    let parent = root
        .parent()
        .ok_or("The install folder has no parent folder.")?;
    fs::create_dir_all(root).map_err(io)?;
    recover(root)?;
    // The version to return to goes into the plan. A record that is there and cannot
    // be read would be written down as "none" and lost when going back: stop instead.
    let previous = match read_json_strict::<InstallRecord>(&root.join(RECORD_FILE)) {
        Ok(record) => record,
        Err(Unreadable::Io(e)) => {
            return Err(format!(
                "Could not install: the record of the installed version, {}, could not be read ({e}). Close whatever holds it and try again.\nNothing was changed.",
                root.join(RECORD_FILE).display()
            ));
        }
        // A file that is not a record names no version to return to. Refusing would
        // leave no way to repair the folder; going back then restores the files and
        // leaves no record, which is the state it is in now.
        Err(Unreadable::Invalid(_)) => None,
    };
    let staging = parent.join(format!(".{name}.staging-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    let result = (|| {
        let unpacked = ziputil::extract(
            zip_path,
            &staging,
            Some(larp::package_markers(os)),
            progress,
            cancel,
        )?;
        let pending = root.join(PENDING_DIR);
        // `recover` settled any earlier try. A folder still here is one it could
        // not delete, and goes only if no file of an earlier version is in it.
        if pending.exists() {
            discard_spent(&pending).map_err(|e| format!("{e}\nNothing was changed."))?;
        }
        fs::create_dir_all(&pending).map_err(io)?;
        let mut rb = RollbackRecord {
            previous,
            ..Default::default()
        };
        let mut report = InstallReport::default();
        for rel in &unpacked.files {
            let exists = root.join(rel).exists();
            if exists && user_owned(rel) {
                report.kept += 1;
            } else if exists {
                rb.replaced.push(rel.clone());
            } else {
                rb.added.push(rel.clone());
            }
        }
        report.replaced = rb.replaced.len();
        report.added = rb.added.len();
        // The plan is on disk before the first file moves, so whatever happens next
        // can be taken back, by this run or by `recover` after a crash.
        if let Err(e) = failpoint::check("install", "journal")
            .and_then(|_| super::config::write_json(&pending.join(JOURNAL), &rb))
        {
            // Made just above, and no file has moved into it.
            let _ = discard_spent(&pending);
            return Err(format!("{}\nNothing was changed.", io(e)));
        }
        let moved = (|| -> Result<(), String> {
            for rel in &rb.replaced {
                let target = root.join(rel);
                move_file(&target, &pending.join(rel))
                    .and_then(|_| move_file(&staging.join(rel), &target))
                    .map_err(|e| {
                        format!("Could not replace {rel}: {e}. Close the game and try again.")
                    })?;
            }
            for rel in &rb.added {
                move_file(&staging.join(rel), &root.join(rel))
                    .map_err(|e| format!("Could not add {rel}: {e}."))?;
            }
            failpoint::check("install", "record")
                .and_then(|_| super::config::write_json(&root.join(RECORD_FILE), &record))
                .map_err(|e| format!("Could not record the new version: {e}."))?;
            commit_rollback(root)
                .map_err(|e| format!("Could not keep the files of the version before: {e}."))
        })();
        match moved {
            Ok(()) => Ok(report),
            Err(message) => Err(match abandon(root, &pending, &rb) {
                Ok(()) => format!("{message}\nNothing was changed."),
                Err(more) => format!("{message}\n{more}"),
            }),
        }
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Returns the folder to the version before the last install. Player files are not
/// touched. All or nothing: when it fails the newer version is still complete and
/// going back can be tried again.
pub fn rollback(root: &Path) -> Result<Option<InstallRecord>, String> {
    settle_install(root)?;
    go_back(root)
}

/// The rollback itself. Also finishes one that was cut short: the files it had put
/// back by then are left alone.
fn go_back(root: &Path) -> Result<Option<InstallRecord>, String> {
    let store = root.join(ROLLBACK_DIR);
    let rb = match read_journal(&store) {
        Ok(Some(rb)) => rb,
        Ok(None) => return Err("There is no earlier version to go back to.".into()),
        Err(why) => return Err(plan_unreadable(&store, &why)),
    };
    let undone = undo(root, &store, &rb, true).map_err(|f| match f.left {
        None => format!(
            "Could not put back {}. Close the game and try again.\nNothing was changed.",
            f.what
        ),
        Some(left) => format!("Could not put back {}.\n{left}", f.what),
    })?;
    if let Err(e) =
        failpoint::check("rollback", "record").and_then(|_| put_record(root, rb.previous.as_ref()))
    {
        let message = format!("Could not record the earlier version: {e}.");
        return Err(match undone.revert() {
            Ok(()) => format!("{message}\nNothing was changed."),
            Err(more) => format!("{message}\n{more}"),
        });
    }
    undone.commit();
    // Every file the plan names is back in place. Should anything else be in the
    // folder, it is not the launcher's to delete, and the folder stays.
    let _ = discard_spent(&store);
    Ok(rb.previous)
}

/// A `Larp` folder the launcher sits in or beside: the release zip carries the
/// launcher inside its `Larp` folder, and that copy is used instead of downloading another.
pub fn bundled_root(launcher_exe: &Path, os: Os) -> Option<PathBuf> {
    let dir = launcher_exe.parent()?;
    [
        Some(dir.to_owned()),
        dir.parent().map(Path::to_owned),
        Some(dir.join("Larp")),
    ]
    .into_iter()
    .flatten()
    .find(|d| larp::is_root(d, os))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::tests::raw_zip;

    fn rec(tag: &str) -> InstallRecord {
        InstallRecord {
            tag: tag.into(),
            asset: format!("larp-{tag}-windows-FULL.zip"),
            sha256: "00".repeat(32),
            flavor: Some(Flavor::Nvidia),
            installed_unix: 1,
        }
    }
    fn go(zip: &Path, root: &Path, tag: &str) -> Result<InstallReport, String> {
        install_zip(
            zip,
            root,
            Os::Windows,
            rec(tag),
            &|_, _| {},
            &AtomicBool::new(false),
        )
    }
    fn read(p: PathBuf) -> String {
        String::from_utf8(fs::read(p).unwrap()).unwrap()
    }

    #[test]
    fn fresh_install_update_and_rollback() {
        let dir = ziputil::temp_dir("install");
        let root = dir.join("Larp");
        let v1 = dir.join("v1.zip");
        raw_zip(
            &v1,
            &[
                ("Larp/bin/larp.exe", b"exe v1"),
                ("Larp/bin/old-only.dll", b"old"),
                ("Larp/series-x.cmd", b"x v1"),
                ("Larp/options.ini", b"frame_rate = 60\r\n"),
                ("Larp/BUILD.txt", b"LarpCity v1 - Windows NVIDIA\r\n"),
            ],
        );
        assert_eq!(
            go(&v1, &root, "v1").unwrap(),
            InstallReport {
                replaced: 0,
                added: 5,
                kept: 0
            }
        );
        assert_eq!(read_record(&root).unwrap().tag, "v1");
        assert!(larp::is_root(&root, Os::Windows));

        // The player sets things up and plays.
        fs::write(root.join("options.ini"), "frame_rate = 40\r\n").unwrap();
        fs::write(root.join("user.env"), "LARP_HDR=1\r\n").unwrap();
        fs::create_dir_all(root.join("cache/shaders")).unwrap();
        fs::write(root.join("cache/shaders/blob"), "compiled").unwrap();
        fs::create_dir_all(root.join("data/P1/saves")).unwrap();
        fs::write(root.join("data/P1/saves/slot"), "progress").unwrap();

        // An UPDATE package: fewer files, some new, and its own options.ini.
        let v2 = dir.join("v2.zip");
        raw_zip(
            &v2,
            &[
                ("Larp/bin/larp.exe", b"exe v2"),
                ("Larp/bin/new.dll", b"new"),
                ("Larp/series-x.cmd", b"x v2"),
                ("Larp/options.ini", b"frame_rate = 60\r\n"),
                ("Larp/cache/shaders/blob", b"SHIPPED"),
                ("Larp/BUILD.txt", b"LarpCity v2 - Windows NVIDIA\r\n"),
            ],
        );
        assert_eq!(
            go(&v2, &root, "v2").unwrap(),
            InstallReport {
                replaced: 3,
                added: 1,
                kept: 2
            }
        );
        assert_eq!(read(root.join("bin/larp.exe")), "exe v2");
        assert_eq!(
            read(root.join("bin/old-only.dll")),
            "old",
            "an update package leaves files it does not carry"
        );
        assert_eq!(
            read(root.join("options.ini")),
            "frame_rate = 40\r\n",
            "the player's options survive"
        );
        assert_eq!(read(root.join("user.env")), "LARP_HDR=1\r\n");
        assert_eq!(
            read(root.join("cache/shaders/blob")),
            "compiled",
            "the shader cache is kept"
        );
        assert_eq!(read(root.join("data/P1/saves/slot")), "progress");
        assert_eq!(read_record(&root).unwrap().tag, "v2");
        assert_eq!(rollback_target(&root).as_deref(), Some("v1"));
        assert!(
            !dir.join(format!(".Larp.staging-{}", std::process::id()))
                .exists()
        );

        // Back to v1: program files return, the added file goes, player files stay.
        assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
        assert_eq!(read(root.join("bin/larp.exe")), "exe v1");
        assert_eq!(read(root.join("series-x.cmd")), "x v1");
        assert_eq!(
            read(root.join("BUILD.txt")),
            "LarpCity v1 - Windows NVIDIA\r\n"
        );
        assert!(!root.join("bin/new.dll").exists());
        assert_eq!(read(root.join("options.ini")), "frame_rate = 40\r\n");
        assert_eq!(read(root.join("cache/shaders/blob")), "compiled");
        assert_eq!(read_record(&root).unwrap().tag, "v1");
        assert!(rollback_target(&root).is_none());
        assert!(rollback(&root).unwrap_err().contains("no earlier version"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_package_leaves_the_folder_as_it_was() {
        let dir = ziputil::temp_dir("install-bad");
        let root = dir.join("Larp");
        let v1 = dir.join("v1.zip");
        raw_zip(&v1, &[("Larp/bin/larp.exe", b"exe v1")]);
        go(&v1, &root, "v1").unwrap();
        let evil = dir.join("evil.zip");
        raw_zip(
            &evil,
            &[
                ("Larp/bin/larp.exe", b"exe evil"),
                ("Larp/../../outside.txt", b"x"),
            ],
        );
        assert!(
            go(&evil, &root, "evil")
                .unwrap_err()
                .contains("unsafe path")
        );
        let wrong = dir.join("linux.zip");
        raw_zip(&wrong, &[("larp/linux/run.sh", b"#!/bin/sh")]);
        assert!(
            go(&wrong, &root, "linux")
                .unwrap_err()
                .contains("not a LARP package")
        );
        assert_eq!(read(root.join("bin/larp.exe")), "exe v1");
        assert_eq!(read_record(&root).unwrap().tag, "v1");
        assert!(!dir.join("outside.txt").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_the_larp_folder_the_launcher_ships_in() {
        let dir = ziputil::temp_dir("bundled");
        let root = dir.join("Larp");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/larp.exe"), "MZ").unwrap();
        assert_eq!(
            bundled_root(&root.join("larpcity-launcher.exe"), Os::Windows),
            Some(root.clone())
        );
        assert_eq!(
            bundled_root(&root.join("bin").join("larpcity-launcher.exe"), Os::Windows),
            Some(root.clone())
        );
        assert_eq!(
            bundled_root(&dir.join("larpcity-launcher.exe"), Os::Windows),
            Some(root.clone())
        );
        assert_eq!(
            bundled_root(&dir.join("elsewhere").join("x.exe"), Os::Windows),
            None
        );
        assert_eq!(
            bundled_root(&root.join("larpcity-launcher"), Os::Linux),
            None
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// v1 and v2 of a small package, installed one after the other: `a` and `b` are
    /// replaced by v2 and `c` is new in it.
    fn two_versions(dir: &Path) -> PathBuf {
        let root = dir.join("Larp");
        let v1 = dir.join("v1.zip");
        raw_zip(
            &v1,
            &[
                ("Larp/bin/larp.exe", b"exe v1"),
                ("Larp/bin/a.dll", b"a v1"),
                ("Larp/bin/b.dll", b"b v1"),
            ],
        );
        go(&v1, &root, "v1").unwrap();
        let v2 = dir.join("v2.zip");
        raw_zip(
            &v2,
            &[
                ("Larp/bin/larp.exe", b"exe v2"),
                ("Larp/bin/a.dll", b"a v2"),
                ("Larp/bin/b.dll", b"b v2"),
                ("Larp/bin/c.dll", b"c v2"),
            ],
        );
        go(&v2, &root, "v2").unwrap();
        root
    }
    fn is_v2(root: &Path) {
        assert_eq!(read(root.join("bin/larp.exe")), "exe v2");
        assert_eq!(read(root.join("bin/a.dll")), "a v2");
        assert_eq!(read(root.join("bin/b.dll")), "b v2");
        assert_eq!(read(root.join("bin/c.dll")), "c v2");
        assert_eq!(read_record(root).unwrap().tag, "v2", "the version shown");
        assert_eq!(
            rollback_target(root).as_deref(),
            Some("v1"),
            "the way back to v1 is still there"
        );
    }
    fn is_v1(root: &Path) {
        assert_eq!(read(root.join("bin/larp.exe")), "exe v1");
        assert_eq!(read(root.join("bin/a.dll")), "a v1");
        assert_eq!(read(root.join("bin/b.dll")), "b v1");
        assert!(!root.join("bin/c.dll").exists());
        assert_eq!(read_record(root).unwrap().tag, "v1");
    }

    #[test]
    fn a_failed_metadata_write_leaves_the_version_and_its_rollback_as_they_were() {
        use crate::core::failpoint;
        for place in ["install journal", "install record"] {
            let dir = ziputil::temp_dir(&format!("install-meta-{}", place.replace(' ', "-")));
            let root = two_versions(&dir);
            let v3 = dir.join("v3.zip");
            raw_zip(
                &v3,
                &[
                    ("Larp/bin/larp.exe", b"exe v3"),
                    ("Larp/bin/a.dll", b"a v3"),
                    ("Larp/bin/d.dll", b"d v3"),
                ],
            );
            failpoint::arm(&[place]);
            let failed = go(&v3, &root, "v3");
            failpoint::disarm();
            let message = failed.expect_err(place);
            // The files, the version shown and the rollback before it: all as they were.
            is_v2(&root);
            assert!(
                message.contains("Nothing was changed"),
                "{place}: {message}"
            );
            assert!(!root.join("bin/d.dll").exists(), "{place}");
            assert!(!root.join(".launcher-rollback.new").exists(), "{place}");
            // And that rollback still works: it holds v1's files, not v3's leftovers.
            assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
            is_v1(&root);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_rollback_stopped_halfway_can_be_tried_again() {
        use crate::core::failpoint;
        let dir = ziputil::temp_dir("install-retry");
        let root = two_versions(&dir);
        // The second of the files to put back is busy.
        failpoint::arm(&["put back bin/b.dll"]);
        let failed = rollback(&root);
        failpoint::disarm();
        assert!(failed.is_err());
        // Trying again finishes the job. The file that the first try had already put
        // back must come through it: it is not removed for a backup that is gone.
        assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
        is_v1(&root);
        assert!(rollback_target(&root).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_rollback_leaves_the_newer_version_whole() {
        use crate::core::failpoint;
        for (n, place) in ["put back bin/b.dll", "rollback record"]
            .into_iter()
            .enumerate()
        {
            let dir = ziputil::temp_dir(&format!("install-whole-{n}"));
            let root = two_versions(&dir);
            failpoint::arm(&[place]);
            let failed = rollback(&root);
            failpoint::disarm();
            let message = failed.expect_err(place);
            // Not half of each: v2 is complete and going back is still on offer.
            is_v2(&root);
            assert!(
                message.contains("Nothing was changed"),
                "{place}: {message}"
            );
            assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
            is_v1(&root);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_failure_while_the_rollbacks_change_places_is_taken_back() {
        use crate::core::failpoint;
        let dir = ziputil::temp_dir("install-commit");
        let root = two_versions(&dir);
        let v3 = dir.join("v3.zip");
        raw_zip(
            &v3,
            &[
                ("Larp/bin/larp.exe", b"exe v3"),
                ("Larp/bin/d.dll", b"d v3"),
            ],
        );
        failpoint::arm(&["install commit"]);
        let failed = go(&v3, &root, "v3");
        failpoint::disarm();
        assert!(failed.unwrap_err().contains("Nothing was changed"));
        is_v2(&root);
        assert!(!root.join("bin/d.dll").exists());
        assert!(!root.join(RETIRED_DIR).exists() && !root.join(PENDING_DIR).exists());
        // Afterwards the same install goes through, and its rollback leads to v2.
        go(&v3, &root, "v3").unwrap();
        assert_eq!(read_record(&root).unwrap().tag, "v3");
        assert_eq!(rollback_target(&root).as_deref(), Some("v2"));
        assert_eq!(rollback(&root).unwrap().unwrap().tag, "v2");
        assert_eq!(read(root.join("bin/larp.exe")), "exe v2");
        assert!(!root.join("bin/d.dll").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_install_cut_short_is_taken_back_before_the_next_step() {
        let dir = ziputil::temp_dir("install-recover");
        let root = two_versions(&dir);
        // What a crash in the middle of installing v3 leaves: the plan, one file
        // swapped, one file added, the record not yet written.
        let pending = root.join(PENDING_DIR);
        let plan = RollbackRecord {
            previous: read_record(&root),
            replaced: vec!["bin/a.dll".into(), "bin/b.dll".into()],
            added: vec!["bin/d.dll".into()],
        };
        crate::core::config::write_json(&pending.join(JOURNAL), &plan).unwrap();
        move_file(&root.join("bin/a.dll"), &pending.join("bin/a.dll")).unwrap();
        fs::write(root.join("bin/a.dll"), "a v3").unwrap();
        fs::write(root.join("bin/d.dll"), "d v3").unwrap();
        assert!(interrupted(&root));

        assert!(recover(&root).unwrap());
        assert!(!interrupted(&root));
        assert!(!recover(&root).unwrap(), "nothing is left to do");
        is_v2(&root);
        assert!(!root.join("bin/d.dll").exists());

        // A crash between the two renames of the rollback folders: it gets its name back.
        fs::rename(root.join(ROLLBACK_DIR), root.join(RETIRED_DIR)).unwrap();
        assert!(rollback_target(&root).is_none());
        assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
        is_v1(&root);
        fs::remove_dir_all(dir).unwrap();
    }

    /// What a crash in the middle of installing v3 over v2 leaves: the plan, the v2
    /// copies of two files held in the unfinished rollback folder with v3 in their
    /// place, a file v3 added, and the record not yet written.
    fn cut_short(root: &Path) -> PathBuf {
        let pending = root.join(PENDING_DIR);
        let plan = RollbackRecord {
            previous: read_record(root),
            replaced: vec!["bin/a.dll".into(), "bin/b.dll".into()],
            added: vec!["bin/d.dll".into()],
        };
        crate::core::config::write_json(&pending.join(JOURNAL), &plan).unwrap();
        for file in ["bin/a.dll", "bin/b.dll"] {
            move_file(&root.join(file), &pending.join(file)).unwrap();
            fs::write(root.join(file), "v3").unwrap();
        }
        fs::write(root.join("bin/d.dll"), "d v3").unwrap();
        pending
    }
    /// The only copies of the version before are still held, untouched, and the
    /// folder is still known to need settling.
    fn still_held(root: &Path) {
        let pending = root.join(PENDING_DIR);
        assert_eq!(read(pending.join("bin/a.dll")), "a v2");
        assert_eq!(read(pending.join("bin/b.dll")), "b v2");
        assert_eq!(read(root.join("bin/a.dll")), "v3", "nothing was moved");
        assert!(interrupted(root));
    }

    #[test]
    fn a_plan_that_cannot_be_read_keeps_the_files_of_the_version_before() {
        let dir = ziputil::temp_dir("install-plan-held");
        let root = two_versions(&dir);
        let pending = cut_short(&root);
        let plan = fs::read(pending.join(JOURNAL)).unwrap();
        // Also caught between its two names: the rollback of the version before.
        fs::rename(root.join(ROLLBACK_DIR), root.join(RETIRED_DIR)).unwrap();

        // Another program holds the plan. Not being able to read it is not the same
        // as there being none: every step that settles first refuses and says why.
        let refused = |said: String| {
            assert!(said.contains("could not be taken back"), "{said}");
            assert!(
                said.contains(&pending.display().to_string()),
                "the folder is named: {said}"
            );
            assert!(
                said.contains("could not be read")
                    && said.contains("Close whatever may hold the file")
                    && said.contains("try again"),
                "{said}"
            );
            still_held(&root);
            assert_eq!(fs::read(pending.join(JOURNAL)).unwrap(), plan);
        };
        failpoint::arm(&["read rollback.json"]);
        refused(recover(&root).expect_err("nothing was recovered"));
        refused(rollback(&root).expect_err("nothing to go back with"));
        refused(go(&dir.join("v2.zip"), &root, "v2").expect_err("no install over it"));
        failpoint::disarm();
        assert!(
            root.join(ROLLBACK_DIR).join(JOURNAL).is_file() && !root.join(RETIRED_DIR).exists(),
            "the rollback before has its name back all the same"
        );

        // The other program let go: the same step now puts everything back.
        assert!(recover(&root).unwrap());
        assert!(!interrupted(&root));
        is_v2(&root);
        assert!(!root.join("bin/d.dll").exists());

        // A plan that is there and is not a plan.
        let pending = cut_short(&root);
        fs::write(pending.join(JOURNAL), b"{ \"replaced\": [\"bin/a.dll\"").unwrap();
        let said = recover(&root).expect_err("nothing was recovered");
        assert!(
            said.contains("could not be understood")
                && said.contains(&pending.display().to_string())
                && said.contains("by hand"),
            "{said}"
        );
        still_held(&root);
        fs::write(pending.join(JOURNAL), &plan).unwrap();
        assert!(recover(&root).unwrap());
        is_v2(&root);

        // The plan is gone and files are in the folder: they are kept, not judged.
        let pending = cut_short(&root);
        fs::remove_file(pending.join(JOURNAL)).unwrap();
        let said = recover(&root).expect_err("nothing was recovered");
        assert!(
            said.contains("plan (rollback.json) is missing")
                && said.contains("bin/a.dll and 1 more")
                && said.contains(&pending.display().to_string()),
            "{said}"
        );
        still_held(&root);
        fs::write(pending.join(JOURNAL), &plan).unwrap();
        assert!(recover(&root).unwrap());
        is_v2(&root);
        assert!(!root.join("bin/d.dll").exists());

        // Cleared away without a plan is only what an install leaves that stopped
        // before its plan was written: empty folders and the plan's unfinished copy.
        fs::create_dir_all(pending.join("bin")).unwrap();
        fs::write(pending.join("rollback.tmp"), b"{").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!pending.exists() && !interrupted(&root));
        is_v2(&root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn going_back_with_a_plan_that_cannot_be_read_changes_nothing() {
        let dir = ziputil::temp_dir("install-back-held");
        let root = two_versions(&dir);
        let store = root.join(ROLLBACK_DIR);
        failpoint::arm(&["read rollback.json"]);
        assert_eq!(
            rollback_target(&root).as_deref(),
            Some("the previous files"),
            "going back is still offered, so the player hears what is wrong"
        );
        let said = rollback(&root).expect_err("nothing to go back with");
        failpoint::disarm();
        assert!(
            said.contains(&store.display().to_string())
                && said.contains("nothing in it was removed")
                && said.contains("try again"),
            "{said}"
        );
        assert_eq!(read(store.join("bin/a.dll")), "a v1");
        is_v2(&root);
        assert_eq!(rollback(&root).unwrap().unwrap().tag, "v1");
        is_v1(&root);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_version_record_that_cannot_be_read_stops_the_install() {
        let dir = ziputil::temp_dir("install-record-held");
        let root = two_versions(&dir);
        // Written into the plan as "no version before", it would be lost on going back.
        failpoint::arm(&["read .launcher-install.json"]);
        let said = go(&dir.join("v1.zip"), &root, "v1-again").expect_err("no install");
        failpoint::disarm();
        assert!(
            said.contains("could not be read") && said.contains("Nothing was changed"),
            "{said}"
        );
        assert!(!interrupted(&root));
        is_v2(&root);
        // A file that is not a record names no version: the install goes on, and
        // going back restores the files and leaves no record.
        fs::write(root.join(RECORD_FILE), b"not a record").unwrap();
        go(&dir.join("v1.zip"), &root, "v1-again").unwrap();
        assert_eq!(read_record(&root).unwrap().tag, "v1-again");
        assert!(rollback(&root).unwrap().is_none());
        assert_eq!(read(root.join("bin/a.dll")), "a v2");
        assert_eq!(read(root.join("bin/c.dll")), "c v2");
        assert!(read_record(&root).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn going_back_from_a_first_install_keeps_the_players_files() {
        let dir = ziputil::temp_dir("install-first");
        let root = dir.join("Larp");
        let v1 = dir.join("v1.zip");
        raw_zip(
            &v1,
            &[
                ("Larp/bin/larp.exe", b"exe v1"),
                ("Larp/options.ini", b"frame_rate = 60\r\n"),
            ],
        );
        go(&v1, &root, "v1").unwrap();
        fs::write(root.join("options.ini"), "frame_rate = 40\r\n").unwrap();
        assert!(rollback(&root).unwrap().is_none());
        assert!(!root.join("bin/larp.exe").exists());
        assert!(read_record(&root).is_none());
        assert_eq!(
            read(root.join("options.ini")),
            "frame_rate = 40\r\n",
            "the package brought this file, but it is the player's now"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rollback_cut_short_is_finished_before_the_next_step() {
        let dir = ziputil::temp_dir("install-recover-back");
        let root = two_versions(&dir);
        // What a crash in the middle of going back leaves: `a` is put back (its newer
        // copy waits aside), `b` was moved aside and its earlier copy is not in yet.
        let store = root.join(ROLLBACK_DIR);
        let aside = store.join(ASIDE);
        move_file(&root.join("bin/a.dll"), &aside.join("bin/a.dll")).unwrap();
        move_file(&store.join("bin/a.dll"), &root.join("bin/a.dll")).unwrap();
        move_file(&root.join("bin/b.dll"), &aside.join("bin/b.dll")).unwrap();
        assert!(interrupted(&root));
        assert_eq!(
            read_record(&root).unwrap().tag,
            "v2",
            "the record is not to be trusted yet"
        );

        assert!(recover(&root).unwrap());
        is_v1(&root);
        assert!(!interrupted(&root));
        assert!(rollback_target(&root).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
