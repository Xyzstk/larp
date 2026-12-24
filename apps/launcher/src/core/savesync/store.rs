// SPDX-License-Identifier: GPL-3.0-or-later
//! The sync folder: `<folder>/LarpCity saves/<profile>/`, with two files a snapshot,
//! `save-<id>.zip` and `save-<id>.json`.
//!
//! Both are written once, under a name no other PC can pick, and never changed. So
//! two launchers writing at the same time do not meet, and a cloud program has
//! nothing to merge. The record is written after the archive, but a cloud program may
//! deliver them in any order and in pieces: an archive counts only when its size and
//! hash are those of the record.

use super::decide::Record;
use crate::core::{download, failpoint, timefmt};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The folder made inside the one the player chose.
pub const STORE: &str = "LarpCity saves";
/// How many snapshots stay in the sync folder.
pub const KEEP: usize = 5;
pub const FORMAT: u32 = 1;
/// A record is a few kilobytes; anything much larger is not one.
const MAX_RECORD: u64 = 4 << 20;
/// A name a PC gives itself is shown to others: no longer than this.
pub const MAX_NAME: usize = 40;

/// `20261221-140501-` and 16 hexadecimal digits: safe as a file name everywhere.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// The id a file of ours is about, also when a cloud program added to the name:
/// `save-<id>-LAPTOP.zip`, `save-<id> (1).json`, `save-<id>.sync-conflict-...json`.
fn id_in(name: &str) -> Option<&str> {
    let id = name.strip_prefix("save-")?.get(..32)?;
    valid_id(id).then_some(id)
}

/// A name for the screen: one line, no control characters, not too long.
pub fn clean_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    s.trim().to_owned()
}

/// Something in the folder that is not whole yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub id: String,
    pub why: String,
}

/// What is in the sync folder.
#[derive(Clone, Debug, Default)]
pub struct Look {
    pub records: BTreeMap<String, Record>,
    pub unread: Vec<Unread>,
}

pub struct Store {
    root: PathBuf,
    dir: PathBuf,
    profile: String,
}

/// Windows: another program has the file open.
const SHARING_VIOLATION: i32 = 32;

/// Tries again for a moment: cloud programs and virus scanners hold a new file briefly.
fn patiently<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match op() {
            Err(e)
                if tries < 4
                    && (e.kind() == io::ErrorKind::PermissionDenied
                        || (cfg!(windows) && e.raw_os_error() == Some(SHARING_VIOLATION))) =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            other => return other,
        }
    }
}

/// Whether the file is one a cloud program shows but has not downloaded.
#[cfg(windows)]
fn only_in_the_cloud(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}
#[cfg(not(windows))]
fn only_in_the_cloud(_: &fs::Metadata) -> bool {
    false
}

fn write_through(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

impl Store {
    pub fn at(folder: &Path, profile: &str) -> Self {
        // The folder the launcher made, or one in it, was chosen itself, as may happen
        // on the second PC.
        let root = folder
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == STORE))
            .and_then(Path::parent)
            .unwrap_or(folder);
        Self {
            root: root.to_owned(),
            dir: root.join(STORE).join(profile),
            profile: profile.to_owned(),
        }
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn zip(&self, id: &str) -> PathBuf {
        self.dir.join(format!("save-{id}.zip"))
    }
    fn record(&self, id: &str) -> PathBuf {
        self.dir.join(format!("save-{id}.json"))
    }

    /// The chosen folder is never created: a USB stick that is not plugged in must not
    /// turn into a folder of that name.
    fn reach(&self) -> Result<(), String> {
        failpoint::check("sync reach", "folder")
            .and_then(|_| fs::read_dir(&self.root).map(|_| ()))
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    format!(
                        "The sync folder {} is not there. Plug the drive in or start the cloud program, then press Sync now.",
                        self.root.display()
                    )
                } else {
                    format!("The sync folder {} cannot be read: {e}", self.root.display())
                }
            })
    }

    fn parse(&self, id: &str, path: &Path) -> Result<Option<Record>, String> {
        let shown = path.file_name().unwrap_or_default().to_string_lossy();
        let not_whole = |e: String| format!("{shown} has not fully arrived ({e})");
        let bytes = (|| {
            failpoint::check("sync read", "record")?;
            let meta = fs::metadata(path)?;
            if meta.len() > MAX_RECORD {
                return Err(io::Error::other("it is too large"));
            }
            fs::read(path)
        })()
        .map_err(|e| not_whole(e.to_string()))?;
        #[derive(serde::Deserialize)]
        struct Version {
            format: u32,
        }
        if serde_json::from_slice::<Version>(&bytes).is_ok_and(|v| v.format > FORMAT) {
            return Err(format!(
                "{shown} was written by a newer launcher. Update this one"
            ));
        }
        let mut record: Record =
            serde_json::from_slice(&bytes).map_err(|e| not_whole(e.to_string()))?;
        if record.id != id || record.profile != self.profile {
            return Ok(None);
        }
        record.pc_name = clean_name(&record.pc_name);
        Ok(Some(record))
    }

    /// Reads the folder. Only a folder that cannot be read is an error; files in it
    /// that cannot are listed as such.
    pub fn look(&self) -> Result<Look, String> {
        self.reach()?;
        let mut look = Look::default();
        let mut zips: Vec<String> = Vec::new();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(look),
            Err(e) => {
                return Err(format!(
                    "The sync folder {} cannot be read: {e}",
                    self.dir.display()
                ));
            }
        };
        let mut names: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry
                .map_err(|e| format!("The sync folder {} cannot be read: {e}", self.dir.display()))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        for name in &names {
            let Some(id) = id_in(name) else { continue };
            if name.ends_with(".zip") {
                zips.push(id.to_owned());
            } else if name.ends_with(".json") && !look.records.contains_key(id) {
                match self.parse(id, &self.dir.join(name)) {
                    Ok(Some(record)) => {
                        look.records.insert(id.to_owned(), record);
                    }
                    Ok(None) => {}
                    Err(why) => look.unread.push(Unread {
                        id: id.to_owned(),
                        why,
                    }),
                }
            }
        }
        for id in zips {
            if !look.records.contains_key(&id) && !look.unread.iter().any(|u| u.id == id) {
                look.unread.push(Unread {
                    why: format!("save-{id}.zip is here, but not yet its record"),
                    id,
                });
            }
        }
        // A copy of the same record could be read, or a later upload replaced it.
        let records = &look.records;
        look.unread.retain(|u| {
            !records.contains_key(&u.id)
                && !records
                    .values()
                    .any(|r| r.history.iter().any(|p| p.id == u.id))
        });
        Ok(look)
    }

    /// Copies the archive of `record` to `to` and checks it on the way. The error says
    /// what is missing.
    pub fn fetch(&self, record: &Record, to: &Path) -> Result<(), String> {
        let mut candidates = vec![self.zip(&record.id)];
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if id_in(&name) == Some(record.id.as_str())
                && name.ends_with(".zip")
                && entry.path() != candidates[0]
            {
                candidates.push(entry.path());
            }
        }
        let mut why = "its archive is not there yet".to_owned();
        for from in candidates {
            match self.copy_checked(&from, to, record) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => why = e.to_string(),
            }
        }
        let _ = fs::remove_file(to);
        Err(why)
    }

    fn copy_checked(&self, from: &Path, to: &Path, record: &Record) -> io::Result<()> {
        let meta = fs::metadata(from)?;
        if meta.len() != record.zip_bytes {
            return Err(io::Error::other(format!(
                "{} of {} are there",
                timefmt::size(meta.len()),
                timefmt::size(record.zip_bytes)
            )));
        }
        let cloud = only_in_the_cloud(&meta);
        let copied = (|| {
            failpoint::check("sync fetch", "zip")?;
            if let Some(dir) = to.parent() {
                fs::create_dir_all(dir)?;
            }
            // Reading a file that is only in the cloud makes the cloud program get it.
            fs::copy(from, to)?;
            download::sha256_file(to)
        })();
        match copied {
            Ok(hash) if hash == record.zip_sha256 => Ok(()),
            Ok(_) => Err(io::Error::other("its content is not complete")),
            Err(e) if cloud => Err(io::Error::other(format!(
                "it is still in the cloud and could not be downloaded: {e}"
            ))),
            Err(e) => Err(e),
        }
    }

    /// Puts a snapshot into the folder: the archive, read back and checked, and then
    /// its record. When anything fails, or `stopped` says so before the record is in
    /// place, what was written is removed again.
    pub fn put(
        &self,
        record: &Record,
        zip: &Path,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        self.reach()?;
        let result = self.write_both(record, zip, stopped);
        if result.is_err() {
            self.remove_unfinished(&record.id);
        }
        result.map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
            ) {
                "The sync folder is full. Your saves are safe on this PC, but they were not sent. Make room and press Sync now.".to_owned()
            } else {
                format!(
                    "The saves could not be written to the sync folder: {e}. They are safe on this PC."
                )
            }
        })
    }

    fn write_both(
        &self,
        record: &Record,
        zip: &Path,
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let go_on = || {
            if stopped() {
                Err(io::Error::other("the game was started"))
            } else {
                Ok(())
            }
        };
        fs::create_dir_all(&self.dir)?;
        // Cloud programs leave .tmp files alone, or pass them on as such.
        let tmp = self.dir.join(format!("save-{}.zip.tmp", record.id));
        failpoint::check("sync write", "zip")?;
        {
            let mut from = fs::File::open(zip)?;
            let mut file = fs::File::create(&tmp)?;
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                failpoint::check("sync write", "zip halfway")?;
                file.write_all(&buf[..n])?;
            }
            file.sync_all()?;
        }
        if download::sha256_file(&tmp)? != record.zip_sha256 {
            return Err(io::Error::other(
                "what was written does not read back the same",
            ));
        }
        go_on()?;
        failpoint::check("sync rename", "zip")?;
        patiently(|| fs::rename(&tmp, self.zip(&record.id)))?;
        let tmp = self.dir.join(format!("save-{}.json.tmp", record.id));
        failpoint::check("sync write", "record")?;
        write_through(
            &tmp,
            &serde_json::to_vec_pretty(record).map_err(io::Error::other)?,
        )?;
        go_on()?;
        failpoint::check("sync rename", "record")?;
        patiently(|| fs::rename(&tmp, self.record(&record.id)))
    }

    /// Removes what an upload of this PC that never got its record left behind.
    pub fn remove_unfinished(&self, id: &str) {
        if !valid_id(id) || self.record(id).exists() {
            return;
        }
        for name in ["zip", "zip.tmp", "json.tmp"] {
            let _ = fs::remove_file(self.dir.join(format!("save-{id}.{name}")));
        }
    }

    /// Removes the oldest snapshots over `KEEP`: only ones that `newest` came after,
    /// by the exact names this launcher gives them.
    pub fn clean_up(&self, records: &BTreeMap<String, Record>, newest: &Record) {
        let mut old: Vec<&Record> = records
            .values()
            .filter(|r| r.id != newest.id && newest.history.iter().any(|p| p.id == r.id))
            .collect();
        old.sort_by(|a, b| (a.number, &a.id).cmp(&(b.number, &b.id)));
        let total = records.len() + usize::from(!records.contains_key(&newest.id));
        for r in old.into_iter().take(total.saturating_sub(KEEP)) {
            // The record first: an archive without one that the history names is ignored.
            if fs::remove_file(self.record(&r.id)).is_ok() {
                let _ = fs::remove_file(self.zip(&r.id));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_shared_folder_are_not_trusted() {
        let id = "20261221-140501-0123456789abcdef";
        assert!(valid_id(id));
        for bad in ["", "..", "20261221-140501-0123456789abcde/", "../../../../../../../../../../../x"] {
            assert!(!valid_id(bad), "{bad}");
        }
        for copy in [
            format!("save-{id}.json"),
            format!("save-{id}-LAPTOP.json"),
            format!("save-{id} (1).zip"),
            format!("save-{id} (Anna's conflicted copy 2026-12-21).zip"),
            format!("save-{id}.sync-conflict-20261221-140501-ABCDEFG.json"),
        ] {
            assert_eq!(id_in(&copy), Some(id), "{copy}");
        }
        assert_eq!(id_in("notes.txt"), None);
        assert_eq!(id_in("save-game.zip"), None);
        assert_eq!(id_in("save-ä261221-140501-0123456789abcdef.zip"), None);
        assert_eq!(clean_name(" My\nPC\t"), "MyPC");
        assert_eq!(clean_name(&"x".repeat(99)).len(), MAX_NAME);
    }
}
