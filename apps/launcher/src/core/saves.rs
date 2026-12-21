// SPDX-License-Identifier: GPL-3.0-or-later
//! Save backup and restore. A profile is a folder under LARP's data folder holding
//! `saves` and `storage`; the two are always backed up and restored together, as
//! LARP's setup guide requires. A restore first backs up what is there now, and
//! replaces the two folders of a profile together or not at all.

use super::failpoint;
use super::timefmt;
use super::ziputil::{self, ZipBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const PARTS: [&str; 2] = ["saves", "storage"];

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

fn clean_label(label: &str) -> String {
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
        let safety = if profiles(data_dir).is_empty() {
            None
        } else {
            Some(backup_with(
                data_dir,
                backups,
                "before-restore",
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
    let pid = std::process::id();
    // Where the folders from before wait. One left by a restore that could not be
    // undone still holds the player's saves: it is never reused or deleted.
    let mut held = data_dir.join(format!(".before-restore-{pid}"));
    let mut n = 2;
    while held.exists() {
        held = data_dir.join(format!(".before-restore-{pid}-{n}"));
        n += 1;
    }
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

        // The backup the message names brings back everything from before.
        restore(&safety, &data, &backups, 3000).unwrap();
        assert_eq!(read(data.join("AB12/saves/0001/slot.bin")), "day two");
        assert_eq!(read(data.join("AB12/storage/settings/cfg")), "cfg day two");
        assert!(
            held.exists(),
            "a later restore does not delete what was kept"
        );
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
