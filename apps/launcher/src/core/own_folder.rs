// SPDX-License-Identifier: GPL-3.0-or-later
//! A release carries the launcher inside its `Larp` folder. A player who unpacks a
//! new version beside the old one starts the new launcher, which remembers the old
//! folder. This tells the two apart, and brings a player's settings into the new one.

use super::gamesettings::Store;
use super::inifile::{Dialect, KeyValueFile};
use super::settings_schema::{SETTINGS, Target};
use super::userenv::UserEnv;
use super::{Os, install, larp, saves};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The player keeps another Larp folder although the launcher sits in this one. For
/// one build: a newer version unpacked over it is asked about again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Declined {
    pub root: String,
    pub build: String,
}

/// The launcher sits in a Larp folder that is not the one it uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub root: PathBuf,
    pub version: Option<String>,
    pub used: PathBuf,
    /// `None`: there is no LARP in the folder in use any more.
    pub used_build: Option<String>,
    pub used_version: Option<String>,
}

/// `v1.4-rc.2`, from the install record or BUILD.txt.
pub fn version(root: &Path) -> Option<String> {
    install::read_record(root)
        .map(|r| r.tag)
        .filter(|t| !t.is_empty())
        .or_else(|| larp::version_of(&larp::build_line(root)?).map(str::to_owned))
}

/// The version and the card it is built for. The FULL and the UPDATE package of a
/// version are the same build.
pub fn build(root: &Path) -> String {
    let line = larp::build_line(root).unwrap_or_default();
    line.split(" (").next().unwrap_or_default().to_owned()
}

/// Whether two paths, however they are written, lead to one folder.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Whether to ask about `own`, the folder the launcher sits in, while `used` is set.
pub fn offer(own: &Path, used: &Path, os: Os, declined: &[Declined]) -> Option<Offer> {
    if !larp::is_root(own, os) || same_folder(own, used) {
        return None;
    }
    let used_build = larp::is_root(used, os).then(|| build(used));
    if let Some(used_build) = &used_build {
        let mine = build(own);
        let known = !mine.is_empty() && mine == *used_build;
        let kept = declined
            .iter()
            .any(|d| d.build == mine && same_folder(Path::new(&d.root), own));
        if known || kept {
            return None;
        }
    }
    Some(Offer {
        root: own.to_owned(),
        version: version(own),
        used: used.to_owned(),
        used_version: used_build.as_ref().and_then(|_| version(used)),
        used_build,
    })
}

/// Whether nobody has played from `new` yet. Where both folders share their data (on
/// Linux it is outside them) that cannot be told, and nothing there needs copying.
pub fn unplayed(old: &larp::Places, new: &larp::Places) -> bool {
    old.data == new.data || (saves::profiles(&new.data).is_empty() && !new.play_log.is_file())
}

const CARRY_LOCK_FILE: &str = ".larp-own-folder.lock";

/// Serializes migrations into one destination across launcher processes.
/// Keep the lock file in place: unlinking it can split locks across two inodes.
struct CarryLock {
    file: fs::File,
}

impl CarryLock {
    fn acquire(root: &Path) -> Result<Self, String> {
        let path = root.join(CARRY_LOCK_FILE);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)
            .map_err(|e| format!("Could not open {}: {e}", path.display()))?;
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => format!(
                "Another launcher is already carrying settings into {}",
                root.display()
            ),
            fs::TryLockError::Error(error) => {
                format!("Could not lock {}: {error}", path.display())
            }
        })?;
        Ok(Self { file })
    }
}

impl Drop for CarryLock {
    fn drop(&mut self) {
        // On Linux a program being started has a copy of the open file until it runs, and
        // the lock would last as long as that copy.
        let _ = self.file.unlock();
    }
}

const DATA_LOCK_FILE: &str = ".larp-own-folder-data.lock";

/// The same for the profile folder the settings go to. Several Larp folders can name one
/// data folder (`LARP_DATA_DIR`), so [`CarryLock`] does not keep two launchers apart
/// there. The file is in the very folder that is written to, which makes it the same one
/// for both however each of them spells or links the way there. It goes again with the
/// lock, and so do the folders that were made for it and are still empty. (They stay if
/// another launcher has gone in by then.)
struct DataLock {
    /// `None`: not held.
    file: Option<fs::File>,
    path: PathBuf,
    /// The folders that this one has made, and no other launcher.
    made: Vec<PathBuf>,
}

impl DataLock {
    /// Never waits for another launcher, so two of them cannot wait for each other. A
    /// failure also says whether another one may hold it: `false` when this user cannot
    /// write there at all.
    fn acquire(dir: &Path) -> Result<Self, (bool, String)> {
        use std::io::ErrorKind;

        let mut lock = Self {
            file: None,
            path: dir.join(DATA_LOCK_FILE),
            made: Vec::new(),
        };
        let mut tries = 0;
        loop {
            match lock.make(dir).and_then(|()| open_alone(&lock.path)) {
                Ok(Some(file)) => {
                    lock.file = Some(file);
                    return Ok(lock);
                }
                Ok(None) => {
                    return Err((
                        true,
                        format!(
                            "Another launcher is already carrying settings into {}",
                            dir.display()
                        ),
                    ));
                }
                // One that has just finished may be taking its file and folders away.
                Err(e)
                    if tries < 5
                        && matches!(e.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) =>
                {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => {
                    return Err((
                        lock.path.exists(),
                        format!("Could not lock {}: {e}", lock.path.display()),
                    ));
                }
            }
        }
    }

    /// Makes `dir`, one folder at a time, to know which of them were not there.
    fn make(&mut self, dir: &Path) -> io::Result<()> {
        let missing: Vec<_> = dir.ancestors().take_while(|d| !d.exists()).collect();
        for folder in missing.into_iter().rev() {
            match fs::create_dir(folder) {
                Ok(()) => self.made.push(folder.to_owned()),
                // Another launcher was faster.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl Drop for DataLock {
    fn drop(&mut self) {
        // While it is still locked. Windows removes it when it is closed.
        #[cfg(unix)]
        if self.file.is_some() {
            let _ = fs::remove_file(&self.path);
        }
        drop(self.file.take());
        // The inner ones first.
        for folder in self.path.ancestors() {
            if self.made.iter().any(|made| made == folder) {
                let _ = fs::remove_dir(folder);
            }
        }
    }
}

/// Opens a lock file that exists only while it is held. `None`: somebody else has it.
#[cfg(windows)]
fn open_alone(path: &Path) -> io::Result<Option<fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path);
    match file {
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(None),
        other => other.map(Some),
    }
}

/// Opens a lock file that exists only while it is held. `None`: somebody else has it.
#[cfg(unix)]
fn open_alone(path: &Path) -> io::Result<Option<fs::File>> {
    use std::os::unix::fs::MetadataExt;

    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    // Whoever had it can have removed it after it was opened here. Then this is a lock on
    // a file without a name, and the next one would get another.
    let (here, there) = (file.metadata()?, fs::symlink_metadata(path)?);
    if (here.dev(), here.ino()) == (there.dev(), there.ino()) {
        Ok(Some(file))
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// What was written into the new folder so far. Unless [`Written::keep`] is called it
/// is taken back, so a carry that fails half way leaves the folder as it was.
#[derive(Default)]
struct Written {
    /// Files made, and files changed with what was in them, oldest first.
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
    /// Folders made, the outer ones first.
    folders: Vec<PathBuf>,
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn tempfile_in(dir: &Path) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".larp-own-folder-{}-{n}.tmp", std::process::id()))
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(windows)]
fn publish_new(temp: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    // Canonicalize the existing temp file to get the extended-length Windows path prefix.
    let from = temp.canonicalize()?;
    let to = from.with_file_name(destination.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(&from), wide(&to));
    // SAFETY: both buffers are NUL-terminated and live for the duration of the call.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new(temp: &Path, destination: &Path) -> io::Result<()> {
    // A hard link is an atomic no-replace publication on Unix.
    fs::hard_link(temp, destination)
}

impl Written {
    /// Copies a complete staged file and publishes it without replacing an existing destination.
    fn copy_missing(&mut self, from: &Path, to: &Path) -> Result<bool, String> {
        self.copy_missing_with_publish(from, to, publish_new)
    }

    fn copy_missing_with_publish(
        &mut self,
        from: &Path,
        to: &Path,
        publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<bool, String> {
        use std::io::ErrorKind;

        if !from.is_file() || to.exists() {
            return Ok(false);
        }
        let failed = |e| format!("Could not copy {} to {}: {e}", from.display(), to.display());
        let bytes = fs::read(from).map_err(failed)?;
        let parent = to.parent().unwrap_or(to);
        let missing: Vec<_> = parent.ancestors().take_while(|d| !d.exists()).collect();
        self.folders
            .extend(missing.iter().rev().map(|d| d.to_path_buf()));
        fs::create_dir_all(parent).map_err(failed)?;

        // Stage beside the destination. A crash can leave a temp file, never a partial destination.
        let (temp, mut file) = loop {
            let path = tempfile_in(parent);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => break (TempFile(path), file),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(failed(e)),
            }
        };
        file.write_all(&bytes).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        drop(file);

        match publish(&temp.0, to) {
            Ok(()) => self.files.push((to.to_owned(), None)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(failed(e)),
        }
        Ok(true)
    }

    fn keep(mut self) {
        self.files.clear();
        self.folders.clear();
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        for (path, before) in self.files.drain(..).rev() {
            let _ = match before {
                Some(bytes) => fs::write(path, bytes),
                None => fs::remove_file(path),
            };
        }
        // Only empty ones go.
        for folder in self.folders.drain(..).rev() {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// The player's values in `old`'s options.ini, written into the one that comes with
/// `new`. Its other lines and comments stay.
fn carry_options(old: &Path, new: &Path, written: &mut Written) -> Result<bool, String> {
    let load = |path: &Path| {
        KeyValueFile::load(path, Dialect::Ini)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))
    };
    let (from, path) = (load(&old.join("options.ini"))?, new.join("options.ini"));
    let mut to = load(&path)?;
    let mut changed = false;
    for setting in SETTINGS.iter().filter(|s| s.target == Target::Options) {
        let Some(value) = from.get(setting.key).filter(|v| setting.accepts(v)) else {
            continue;
        };
        if to.get(setting.key).as_deref() != Some(value.as_str()) {
            to.set(setting.key, &value);
            changed = true;
        }
    }
    if changed {
        let before = fs::read(&path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        written.files.push((path.clone(), Some(before)));
        to.save(&path)
            .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    }
    Ok(changed)
}

/// Brings the player's settings, play time and achievements from `old` into `new`,
/// which has not been played from. `old` is only read, and a file that is in `new`
/// already is not replaced. The names of what was brought along; after an error nothing was.
pub fn carry_settings(
    old: &Path,
    new: &Path,
    os: Os,
    user: &UserEnv,
    profile: Option<&str>,
) -> Result<Vec<String>, String> {
    carry_settings_then(old, new, os, user, profile, || Ok(()))
}

/// Runs the final switch while holding the locks of the destination. If the switch
/// fails, the migration is rolled back before they are released: until then nobody else
/// can take a file for settled that is about to go again.
pub(crate) fn carry_settings_then(
    old: &Path,
    new: &Path,
    os: Os,
    user: &UserEnv,
    profile: Option<&str>,
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<Vec<String>, String> {
    carry_settings_said(old, new, os, user, profile, &|_| {}, commit)
}

/// [`carry_settings_then`], with `say` for what belongs in the console.
pub(crate) fn carry_settings_said(
    old: &Path,
    new: &Path,
    os: Os,
    user: &UserEnv,
    profile: Option<&str>,
    say: &dyn Fn(String),
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<Vec<String>, String> {
    let _lock = CarryLock::acquire(new)?;
    // Before `written`, which is dropped, and so taken back, first.
    let mut _data_lock = None;
    let mut brought = Vec::new();
    let mut written = Written::default();
    let own: &[&str] = match os {
        Os::Windows => &["user.env", "user.ps1", "controls.ini", "bindings.ini", "options.ini"],
        // The switches are in the player's home folder there.
        Os::Linux => &["controls.ini", "bindings.ini", "options.ini"],
    };
    for name in own {
        if written.copy_missing(&old.join(name), &new.join(name))?
            || (*name == "options.ini"
                && old.join(name).is_file()
                && carry_options(old, new, &mut written)?)
        {
            brought.push((*name).to_owned());
        }
    }
    // What the F10 menu wrote, and what Home shows. Asked for after user.env is there:
    // that may name the same data folder for both.
    let data = |root: &Path| larp::places(root, os, user).data;
    let (from, to) = (data(old), data(new));
    if let Some(profile) = profile {
        // Even a switch with no settings to copy adopts this profile. Do not
        // commit it while another launcher can still remove its published files.
        let (from, to) = (from.join(profile), to.join(profile));
        let mut names = vec![
            Store::Settings.file_name(),
            Store::Menu.file_name(),
            "playtime.txt",
            "achievements.txt",
        ];
        names.retain(|name| from != to && from.join(name).is_file());
        match DataLock::acquire(&to) {
            Ok(lock) => _data_lock = Some(lock),
            // Where nobody can write, nothing is about to go again either. That is no
            // reason against a switch that writes nothing there.
            Err((false, e)) if names.iter().all(|name| to.join(name).exists()) => {
                say(format!("{e}. No settings had to be copied there."));
                names.clear();
            }
            Err((_, e)) => return Err(e),
        }
        for name in names {
            if written.copy_missing(&from.join(name), &to.join(name))? {
                brought.push(name.to_owned());
            }
        }
    }
    commit()?;
    written.keep();
    Ok(brought)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    fn root(dir: &Path, name: &str, build: &str) -> PathBuf {
        let root = dir.join(name);
        for marker in ["bin/larp.exe", "linux/run.sh"] {
            let file = root.join(marker);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "placeholder").unwrap();
        }
        fs::write(root.join("BUILD.txt"), format!("{build}\r\n")).unwrap();
        root
    }

    #[test]
    fn another_build_in_the_launchers_folder_is_offered_until_it_is_declined() {
        let dir = temp_dir("own-offer");
        let old = root(&dir, "Old", "LarpCity v1.4 - Windows NVIDIA (FULL) [Test]");
        let new = root(&dir, "New", "LarpCity v1.5 - Windows NVIDIA (FULL)");
        let os = Os::Windows;
        let found = offer(&new, &old, os, &[]).unwrap();
        assert_eq!(found.version.as_deref(), Some("v1.5"));
        assert_eq!(found.used_version.as_deref(), Some("v1.4"));
        // The folder in use, however it is written, and one without LARP.
        assert_eq!(offer(&new, &new, os, &[]), None);
        assert_eq!(offer(&new, &old.join("../New"), os, &[]), None);
        assert_eq!(offer(&dir, &old, os, &[]), None);
        // The same version unpacked twice, whichever package it came in.
        let twin = root(&dir, "Twin", "LarpCity v1.4 - Windows NVIDIA (UPDATE)");
        assert_eq!(offer(&twin, &old, os, &[]), None);
        let other_card = root(&dir, "Card", "LarpCity v1.4 - Windows AMD (FULL)");
        assert!(offer(&other_card, &old, os, &[]).is_some());

        let declined = [Declined {
            root: new.to_string_lossy().into_owned(),
            build: build(&new),
        }];
        assert_eq!(offer(&new, &old, os, &declined), None);
        assert!(offer(&other_card, &old, os, &declined).is_some());
        // A newer version over it is another question.
        fs::write(new.join("BUILD.txt"), "LarpCity v1.6 - Windows NVIDIA\r\n").unwrap();
        assert!(offer(&new, &old, os, &declined).is_some());
        // Nothing can be played from a folder that is gone, declined or not.
        let declined = [Declined {
            root: new.to_string_lossy().into_owned(),
            build: build(&new),
        }];
        assert_eq!(offer(&new, &old, os, &declined), None);
        fs::remove_dir_all(&old).unwrap();
        let found = offer(&new, &old, os, &declined).unwrap();
        assert_eq!((found.used_build, found.used_version), (None, None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_come_along_and_nothing_in_either_folder_is_lost() {
        let dir = temp_dir("own-carry");
        let user = UserEnv::sandbox(&dir.join("home"));
        let (old, new) = (root(&dir, "Old", "v1.4"), root(&dir, "New", "v1.5"));
        let profile = old.join("data/0A1B2C3D");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("settings.ini"), "[video]\r\nhdr = 1\r\n").unwrap();
        fs::write(old.join("user.env"), "LARP_HDR=1\r\n").unwrap();
        fs::write(old.join("controls.ini"), "profile = 2\r\n").unwrap();
        fs::write(old.join("options.ini"), "frame_rate = 40\r\nstream_budget = lots\r\nwave_lanes = 2\r\n").unwrap();
        fs::write(new.join("controls.ini"), "profile = 1\r\n").unwrap();
        fs::write(new.join("options.ini"), "; new text\r\nframe_rate = 60\r\nstream_budget = default\r\n").unwrap();
        let carry = |os| carry_settings(&old, &new, os, &user, Some("0A1B2C3D"));

        assert_eq!(carry(Os::Windows).unwrap(), ["user.env", "options.ini", "settings.ini"]);
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        assert_eq!(read(new.join("user.env")), "LARP_HDR=1\r\n");
        assert_eq!(read(new.join("controls.ini")), "profile = 1\r\n");
        // Only what this version knows, in the file it came with.
        assert_eq!(
            read(new.join("options.ini")),
            "; new text\r\nframe_rate = 40\r\nstream_budget = default\r\n"
        );
        assert!(read(new.join("data/0A1B2C3D/settings.ini")).contains("hdr = 1"));
        assert!(read(old.join("options.ini")).contains("wave_lanes"));
        // A second time there is nothing left to bring.
        assert!(carry(Os::Windows).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_carry_that_fails_leaves_the_new_folder_as_it_was() {
        let dir = temp_dir("own-carry-fails");
        let user = UserEnv::sandbox(&dir.join("home"));
        let (old, new) = (root(&dir, "Old", "v1.4"), root(&dir, "New", "v1.5"));
        let profile = old.join("data/0A1B2C3D");
        fs::create_dir_all(&profile).unwrap();
        fs::write(old.join("user.env"), "LARP_HDR=1\r\n").unwrap();
        fs::write(old.join("options.ini"), "frame_rate = 40\r\n").unwrap();
        fs::write(profile.join("settings.ini"), "[video]\r\nhdr = 1\r\n").unwrap();
        fs::write(profile.join("playtime.txt"), "60\r\n").unwrap();
        fs::write(new.join("options.ini"), "frame_rate = 60\r\n").unwrap();
        let carry = || carry_settings(&old, &new, Os::Windows, &user, Some("0A1B2C3D"));

        // The last of all steps fails: its place is in a "folder" that is a file.
        let mut written = Written::default();
        assert!(written.copy_missing(&old.join("user.env"), &new.join("user.env")).unwrap());
        assert!(carry_options(&old, &new, &mut written).unwrap());
        let deep = new.join("data/0A1B2C3D/playtime.txt");
        assert!(written.copy_missing(&profile.join("playtime.txt"), &deep).unwrap());
        assert!(written.copy_missing(&old.join("user.env"), &deep.join("x")).is_err());
        drop(written);
        let as_it_was = || {
            assert!(!new.join("user.env").exists());
            assert!(!new.join("data").exists(), "a profile there reads as played");
            assert_eq!(fs::read(new.join("options.ini")).unwrap(), b"frame_rate = 60\r\n");
        };
        as_it_was();

        // An options.ini that cannot be read comes after user.env.
        fs::write(old.join("options.ini"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(carry().is_err());
        as_it_was();

        let left = |dir: &Path| {
            let names = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name());
            names.filter(|n| n.to_string_lossy().ends_with(".tmp")).count()
        };
        assert_eq!(left(&new), 0);

        // The next try brings everything.
        fs::write(old.join("options.ini"), "frame_rate = 40\r\n").unwrap();
        let all = ["user.env", "options.ini", "settings.ini", "playtime.txt"];
        assert_eq!(carry().unwrap(), all);
        assert_eq!(left(&new) + left(&new.join("data/0A1B2C3D")), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_somebody_has_played_from_is_known() {
        let dir = temp_dir("own-played");
        let user = UserEnv::sandbox(&dir.join("home"));
        let (old, new) = (dir.join("Old"), dir.join("New"));
        let at = |root: &Path| larp::places(root, Os::Windows, &user);
        fs::create_dir_all(&new).unwrap();
        assert!(unplayed(&at(&old), &at(&new)));
        fs::create_dir_all(new.join("data/0A1B2C3D/saves")).unwrap();
        assert!(!unplayed(&at(&old), &at(&new)));
        fs::remove_dir_all(new.join("data")).unwrap();
        fs::create_dir_all(new.join("logs")).unwrap();
        fs::write(new.join("logs/play.log"), "").unwrap();
        assert!(!unplayed(&at(&old), &at(&new)));
        // On Linux the two share their data.
        let at = |root: &Path| larp::places(root, Os::Linux, &user);
        assert!(unplayed(&at(&old), &at(&new)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_launcher_cannot_enter_the_same_carry_transaction() {
        let dir = temp_dir("own-carry-lock");
        let user = UserEnv::sandbox(&dir.join("home"));
        let (old, new) = (dir.join("Old"), dir.join("New"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("user.env"), "LARP_HDR=1\r\n").unwrap();

        // Without this lock, a later rollback could remove a file this instance accepted.
        let held = CarryLock::acquire(&new).unwrap();
        let error = carry_settings(&old, &new, Os::Windows, &user, None).unwrap_err();
        assert!(error.contains("Another launcher"), "{error}");
        assert!(!new.join("user.env").exists());
        drop(held);

        // Committing the switch still holds the lock; a failed commit undoes the copy.
        let error = carry_settings_then(&old, &new, Os::Windows, &user, None, || {
            assert!(new.join("user.env").is_file());
            let error = carry_settings(&old, &new, Os::Windows, &user, None).unwrap_err();
            assert!(error.contains("Another launcher"), "{error}");
            Err("switch failed".to_owned())
        })
        .unwrap_err();
        assert_eq!(error, "switch failed");
        assert!(!new.join("user.env").exists());

        assert_eq!(
            carry_settings(&old, &new, Os::Windows, &user, None).unwrap(),
            ["user.env"]
        );
        assert_eq!(
            fs::read_to_string(new.join("user.env")).unwrap(),
            "LARP_HDR=1\r\n"
        );
        assert!(new.join(CARRY_LOCK_FILE).is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    fn link(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        // A junction, for which no rights are needed.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .args([link, target])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }

    /// Two new Larp folders whose `user.env` names one data folder: while the first can
    /// still be taken back, the second must not take its files for settled.
    #[test]
    fn two_new_folders_with_one_data_folder_do_not_lose_each_others_settings() {
        const PROFILE: &str = "0A1B2C3D";
        // How the second one names it, and whether it is there before.
        for (way, there) in [
            ("Shared", false),
            ("Shared", true),
            ("Old/../Shared", false),
            ("Old/../Shared", true),
            ("Linked", true),
        ] {
            let dir = temp_dir("own-shared-data");
            let user = UserEnv::sandbox(&dir.join("home"));
            let (old, a, b) = (dir.join("Old"), dir.join("A"), dir.join("B"));
            let shared = dir.join("Shared");
            let source = old.join("data").join(PROFILE);
            fs::create_dir_all(&source).unwrap();
            fs::write(source.join("settings.ini"), "hdr = on\n").unwrap();
            fs::write(old.join("controls.ini"), "profile = 2\r\n").unwrap();
            for (root, data) in [(&a, "Shared"), (&b, way)] {
                fs::create_dir_all(root).unwrap();
                let line = format!("LARP_DATA_DIR={}\r\n", dir.join(data).display());
                fs::write(root.join("user.env"), line).unwrap();
            }
            if there {
                fs::create_dir_all(&shared).unwrap();
                link(&shared, &dir.join("Linked"));
            }
            let settings = shared.join(PROFILE).join("settings.ini");
            let into = |root: &Path, commit: &dyn Fn() -> Result<(), String>| {
                carry_settings_then(&old, root, Os::Windows, &user, Some(PROFILE), commit)
            };

            let error = into(&a, &|| {
                assert!(settings.is_file());
                let error = into(&b, &|| Ok(())).expect_err("the first is not done");
                assert!(error.contains("Another launcher"), "{error}");
                assert!(!b.join("controls.ini").exists(), "taken back as a whole");
                assert!(settings.is_file(), "that of the first stays");
                Err("switch failed".to_owned())
            })
            .unwrap_err();
            assert_eq!(error, "switch failed", "{way}");
            assert!(!a.join("controls.ini").exists());
            // As it was: not there, or there and empty.
            assert_eq!(shared.exists(), there, "{way}");
            assert!(!there || fs::read_dir(&shared).unwrap().next().is_none());

            // Now the second gets all of it, and the first accepts what is there.
            assert_eq!(into(&b, &|| Ok(())).unwrap(), ["controls.ini", "settings.ini"]);
            fs::write(&settings, "hdr = off\n").unwrap();
            assert_eq!(into(&a, &|| Ok(())).unwrap(), ["controls.ini"]);
            assert!(into(&a, &|| Err("switch failed".to_owned())).is_err());
            assert_eq!(fs::read_to_string(&settings).unwrap(), "hdr = off\n");
            let left = fs::read_dir(shared.join(PROFILE)).unwrap().count();
            assert_eq!(left, 1, "the lock is gone");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A copy of the open file, as a program that is just being started has one on Linux,
    /// does not keep the folder locked.
    #[test]
    fn a_copy_of_the_lock_file_does_not_keep_the_lock() {
        let dir = temp_dir("own-lock-copy");
        let lock = CarryLock::acquire(&dir).unwrap();
        let copy = lock.file.try_clone().unwrap();
        assert!(CarryLock::acquire(&dir).is_err(), "held");
        drop(lock);
        assert!(CarryLock::acquire(&dir).is_ok(), "given back");
        drop(copy);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Even a switch that has no settings to copy must not adopt a provisional
    /// profile while another launcher can still roll it back.
    #[test]
    fn a_switch_without_profile_writes_refuses_provisional_shared_data() {
        const PROFILE: &str = "0A1B2C3D";
        for same_data in [false, true] {
            let dir = temp_dir("own-shared-no-writes");
            let user = UserEnv::sandbox(&dir.join("home"));
            let (old_a, old_b, a, b) =
                (dir.join("Old A"), dir.join("Old B"), dir.join("A"), dir.join("B"));
            let shared = dir.join("Shared");
            let source = old_a.join("data").join(PROFILE);
            fs::create_dir_all(&source).unwrap();
            fs::write(source.join("settings.ini"), "hdr = on\n").unwrap();
            for root in [&old_b, &a, &b] {
                fs::create_dir_all(root).unwrap();
            }
            fs::write(old_b.join("controls.ini"), "profile = 2\r\n").unwrap();
            let line = format!("LARP_DATA_DIR={}\r\n", shared.display());
            for root in [&a, &b] {
                fs::write(root.join("user.env"), &line).unwrap();
            }
            if same_data {
                fs::write(old_b.join("user.env"), &line).unwrap();
            }
            let settings = shared.join(PROFILE).join("settings.ini");
            let into_b = |commit: &dyn Fn() -> Result<(), String>| {
                carry_settings_then(&old_b, &b, Os::Windows, &user, Some(PROFILE), commit)
            };
            let committed = std::cell::Cell::new(false);
            let error = carry_settings_then(&old_a, &a, Os::Windows, &user, Some(PROFILE), || {
                assert!(settings.is_file(), "the first has published provisional settings");
                let second = into_b(&|| {
                    committed.set(true);
                    Ok(())
                });
                assert!(second.unwrap_err().contains("Another launcher"), "{same_data}");
                assert!(!committed.get());
                assert!(!b.join("controls.ini").exists(), "the second is taken back");
                assert!(settings.is_file(), "the first's settings remain until its rollback");
                Err("switch failed".to_owned())
            })
            .unwrap_err();
            assert_eq!(error, "switch failed");
            assert!(!shared.exists(), "no provisional files or empty folders remain");
            assert_eq!(into_b(&|| Ok(())).unwrap(), ["controls.ini"]);
            assert!(!shared.exists(), "a switch with no profile writes leaves no folder");
            assert!(b.join("controls.ini").is_file());
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A data folder that cannot be written to stops a switch only when something has to
    /// be written there.
    #[test]
    fn a_data_folder_without_write_access_does_not_stop_a_switch_that_writes_nothing() {
        const PROFILE: &str = "0A1B2C3D";
        // Whether this user may write new files into `dir`.
        #[cfg(windows)]
        fn may_write(dir: &Path, may: bool) {
            // S-1-1-0 is everyone, WD and AD are new files and new folders.
            let how = if may {
                ["/remove:d", "*S-1-1-0"]
            } else {
                ["/deny", "*S-1-1-0:(WD,AD)"]
            };
            let done = std::process::Command::new("icacls").arg(dir).args(how).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        }
        #[cfg(unix)]
        fn may_write(dir: &Path, may: bool) {
            use std::os::unix::fs::PermissionsExt;
            let mode = if may { 0o755 } else { 0o555 };
            fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
        }

        // Whether the old folder names the same data folder, what is in its profile, and
        // what is in the shared one. `None`: there is no folder, and none can be made.
        for (same, source, there, goes) in [
            (false, None, Some("hdr = off\n"), true),
            (true, None, Some("hdr = off\n"), true),
            (false, Some("hdr = on\n"), Some("hdr = off\n"), true),
            (false, None, None, true),
            (true, None, None, true),
            (false, Some("hdr = on\n"), None, false),
        ] {
            let case = format!("{same} {source:?} {there:?}");
            let dir = temp_dir("own-no-access");
            let user = UserEnv::sandbox(&dir.join("home"));
            let (old, new, shared) = (dir.join("Old"), dir.join("New"), dir.join("Shared"));
            let line = format!("LARP_DATA_DIR={}\r\n", shared.display());
            for root in [&old, &new] {
                fs::create_dir_all(root).unwrap();
            }
            fs::write(new.join("user.env"), &line).unwrap();
            if same {
                fs::write(old.join("user.env"), &line).unwrap();
            }
            fs::write(old.join("controls.ini"), "profile = 2\r\n").unwrap();
            if let Some(text) = source {
                let from = old.join("data").join(PROFILE);
                fs::create_dir_all(&from).unwrap();
                fs::write(from.join("settings.ini"), text).unwrap();
            }
            let into = shared.join(PROFILE);
            match there {
                Some(text) => {
                    fs::create_dir_all(&into).unwrap();
                    fs::write(into.join("settings.ini"), text).unwrap();
                    may_write(&into, false);
                    // Someone who may write everywhere has no such folder.
                    if fs::write(into.join("probe"), "").is_ok() {
                        may_write(&into, true);
                        fs::remove_dir_all(dir).unwrap();
                        continue;
                    }
                }
                None => fs::write(&shared, "a file").unwrap(),
            }

            let said = std::cell::RefCell::new(Vec::new());
            let say = |text: String| said.borrow_mut().push(text);
            let commit = || Ok(());
            let profile = Some(PROFILE);
            let result =
                carry_settings_said(&old, &new, Os::Windows, &user, profile, &say, commit);
            let text = fs::read_to_string(into.join("settings.ini")).ok();
            if there.is_some() {
                may_write(&into, true);
            }
            assert_eq!(text.as_deref(), there, "{case}");
            if goes {
                assert_eq!(result.unwrap(), ["controls.ini"], "{case}");
                assert!(said.borrow()[0].contains("Could not lock"), "{case}");
            } else {
                assert!(result.unwrap_err().contains("Could not lock"), "{case}");
                assert!(!new.join("controls.ini").exists(), "{case}");
                assert!(said.borrow().is_empty(), "{case}");
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// The lock file and its folder come and go, and still only one has them at a time.
    #[test]
    fn a_data_folder_that_comes_and_goes_has_one_holder() {
        use std::sync::atomic::AtomicBool;

        let dir = temp_dir("own-data-lock");
        let data = dir.join("data/0A1B2C3D");
        let (held, times) = (AtomicBool::new(false), AtomicU64::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let began = std::time::Instant::now();
                    // Half a second, and on a slow machine until enough turns were taken.
                    while began.elapsed().as_millis() < 500
                        || (times.load(Ordering::SeqCst) <= 4 && began.elapsed().as_secs() < 60)
                    {
                        let Ok(lock) = DataLock::acquire(&data) else {
                            continue;
                        };
                        assert!(!held.swap(true, Ordering::SeqCst), "two at once");
                        assert!(lock.path.parent().unwrap().is_dir());
                        times.fetch_add(1, Ordering::SeqCst);
                        held.store(false, Ordering::SeqCst);
                    }
                });
            }
        });
        assert!(times.load(Ordering::SeqCst) > 4);
        assert!(!data.join(DATA_LOCK_FILE).exists());
        // One that is alone leaves nothing of what it made, and all that was there.
        drop(DataLock::acquire(&dir.join("alone/0A1B2C3D")).unwrap());
        assert!(!dir.join("alone").exists());
        fs::create_dir(dir.join("there")).unwrap();
        drop(DataLock::acquire(&dir.join("there/0A1B2C3D")).unwrap());
        assert_eq!(fs::read_dir(dir.join("there")).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_missing_recovers_from_a_stale_partial_temp_file() {
        let dir = temp_dir("own-copy-interrupted");
        let (old, new) = (dir.join("Old"), dir.join("New"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        let from = old.join("user.env");
        let to = new.join("user.env");
        fs::write(&from, b"complete settings").unwrap();

        // Simulate a temp file left by a process that stopped before publication.
        let stale = tempfile_in(&new);
        fs::write(&stale, b"partial settings").unwrap();

        let mut written = Written::default();
        assert!(written.copy_missing(&from, &to).unwrap());
        assert_eq!(fs::read(&to).unwrap(), b"complete settings");
        assert_eq!(fs::read(&stale).unwrap(), b"partial settings");
        written.keep();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_missing_does_not_replace_a_destination_created_before_publish() {
        let dir = temp_dir("own-copy-race");
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("source");
        let to = dir.join("destination");
        fs::write(&from, b"new bytes").unwrap();

        let mut written = Written::default();
        let copied = written
            .copy_missing_with_publish(&from, &to, |temp, destination| {
                assert_eq!(fs::read(temp).unwrap(), b"new bytes");
                fs::write(destination, b"raced bytes").unwrap();
                publish_new(temp, destination)
            })
            .unwrap();

        assert!(!copied);
        assert_eq!(fs::read(&to).unwrap(), b"raced bytes");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            2,
            "the staged temp is cleaned up",
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
