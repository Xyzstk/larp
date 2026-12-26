// SPDX-License-Identifier: GPL-3.0-or-later
//! Copies of the saves that the launcher makes by itself, before the game starts and
//! after it has closed.
//!
//! A copy is made only while the game is closed, and only of saves that stayed the same
//! from before it was begun until it was packed: what is written meanwhile makes it start
//! over. Saves of which there is an automatic copy already are not copied again. The
//! newest [`KEEP_BACKUPS`] are kept, by the launcher's own list of them: a backup that is
//! not in that list was made or chosen by the player and is never deleted.

use super::config::{load_own, write_json};
use super::savesync::{self, KEEP_BACKUPS, Local};
use super::{carry, failpoint, saves, timefmt};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long the game's program may take to go after the run has ended.
const CLOSING: Duration = Duration::from_secs(20);
/// Free space that a copy leaves on the drive.
const SPARE: u64 = 256 << 20;
/// How often a copy is begun when the saves change under it.
const TRIES: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    BeforePlay,
    AfterPlay,
}

impl When {
    fn label(self) -> &'static str {
        match self {
            When::BeforePlay => "auto-before",
            When::AfterPlay => "auto-after",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    /// The launcher's own folder.
    pub home: PathBuf,
    /// LARP's data folder, and the game's folder name in it.
    pub data: PathBuf,
    pub profile: String,
    pub backups: PathBuf,
    /// The game's program, to see whether it is open.
    pub larp_exe: PathBuf,
    pub when: When,
    pub now: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Made(PathBuf),
    /// There is an automatic copy of these very saves.
    Same,
    /// Nothing to copy, or not the moment for it, and why.
    Not(&'static str),
}

/// One copy the launcher made by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AutoCopy {
    name: String,
    profile: String,
    hash: String,
}

/// `save-copies.json` in the launcher's own folder.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Oldest first.
    copies: Vec<AutoCopy>,
}

fn state_file(home: &Path) -> PathBuf {
    home.join("save-copies.json")
}

/// The list, for one launcher at a time. The lock goes when this is dropped.
struct Held {
    file: PathBuf,
    state: State,
    lock: fs::File,
}

impl Held {
    fn take(home: &Path, backups: &Path) -> Result<Self, String> {
        let own = |e: io::Error| format!("The launcher's own folder cannot be written: {e}");
        fs::create_dir_all(home).map_err(own)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(home.join("save-copies.lock"))
            .map_err(own)?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => {
                "The launcher is still copying saves. Try again in a moment.".to_owned()
            }
            fs::TryLockError::Error(e) => own(e),
        })?;
        let file = state_file(home);
        let loaded = load_own::<State>(&file, "list of automatic save copies");
        if !loaded.may_write {
            return Err(loaded.problem.unwrap_or_default());
        }
        let mut state = loaded.value;
        state.copies.retain(|c| is_own(&c.name) && backups.join(&c.name).is_file());
        Ok(Self { file, state, lock })
    }

    fn save(&self) -> Result<(), String> {
        failpoint::check("save copies", "list")
            .and_then(|()| write_json(&self.file, &self.state))
            .map_err(|e| format!("The list of copies cannot be written: {e}"))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // On Linux a program started at this moment holds the file for an instant, and
        // with it the lock, so closing it is not enough.
        let _ = self.lock.unlock();
    }
}

/// Whether `name` is one this file gives. The list is a file that anybody can change, and
/// what it names gets deleted.
fn is_own(name: &str) -> bool {
    name.starts_with("saves-")
        && name.ends_with(".zip")
        && name.contains("-auto-")
        && !name.contains(['/', '\\', ':'])
}

/// The names of the automatic copies, for the page.
pub fn names(home: &Path) -> Vec<String> {
    super::config::read_json::<State>(&state_file(home))
        .map(|s| s.copies.into_iter().map(|c| c.name).collect())
        .unwrap_or_default()
}

/// The player wants to have this copy: from now on it is one of theirs.
pub fn keep(home: &Path, backups: &Path, name: &str) -> Result<(), String> {
    if !names(home).iter().any(|n| n == name) {
        return Ok(());
    }
    let mut held = Held::take(home, backups)?;
    held.state.copies.retain(|c| c.name != name);
    held.save()
}

/// Makes the copy `job` asks for. Slow: never on the UI thread. Once `cancel` is set no
/// new copy appears.
pub fn run(job: &Job, cancel: &AtomicBool) -> Result<Outcome, String> {
    run_with(job, cancel, &carry::drive, &|| {})
}

/// `packed` is called after the saves were packed, for a test to change them there.
fn run_with(
    job: &Job,
    cancel: &AtomicBool,
    room: carry::Room,
    packed: &dyn Fn(),
) -> Result<Outcome, String> {
    let stopped = || cancel.load(Ordering::SeqCst);
    let open = || savesync::game_open(&job.larp_exe);
    let limit = match job.when {
        When::BeforePlay => Duration::ZERO,
        When::AfterPlay => CLOSING,
    };
    let since = Instant::now();
    while open() {
        if stopped() || since.elapsed() >= limit {
            return Ok(Outcome::Not("the game is open"));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if saves::unfinished(&job.data, &job.backups).is_some() {
        return Ok(Outcome::Not("the saves are only half replaced"));
    }
    // The profile may be a link to another drive: the game's saves are there then, and
    // they are only read.
    let profile = job.data.join(&job.profile);
    let from = match fs::symlink_metadata(&profile).and_then(|m| {
        if m.is_dir() { Ok(profile.clone()) } else { fs::canonicalize(&profile) }
    }) {
        Ok(from) => from,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Outcome::Not("there are no saves yet"));
        }
        Err(e) => return Err(format!("Could not read {}: {e}", profile.display())),
    };
    let mut held = Held::take(&job.home, &job.backups)?;
    let work = job.home.join("save-copies-work");
    let _ = fs::remove_dir_all(&work);
    let result = (|| {
        let mut why = String::new();
        for _ in 0..TRIES {
            let Some(local) = savesync::scan(&from)? else {
                return Ok(Outcome::Not("there are no saves yet"));
            };
            if stopped() {
                return Ok(Outcome::Not("it took too long"));
            }
            let there = |c: &AutoCopy| c.profile == job.profile && c.hash == local.hash;
            if let Some(at) = held.state.copies.iter().position(there) {
                // It is the newest again, so it is not the next to be deleted.
                let copy = held.state.copies.remove(at);
                held.state.copies.push(copy);
                held.save()?;
                return Ok(Outcome::Same);
            }
            let zip = work.join("copy.zip");
            match pack_unchanged(&from, job, &local, &zip, room, packed) {
                Ok(()) if open() => return Ok(Outcome::Not("the game is open")),
                Ok(()) if stopped() => return Ok(Outcome::Not("it took too long")),
                Ok(()) => return put(&mut held, job, &local, &zip).map(Outcome::Made),
                Err(Failed::Changed(e)) => why = e,
                Err(Failed::Other(e)) => return Err(e),
            }
        }
        Err(why)
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

enum Failed {
    /// The saves were written meanwhile.
    Changed(String),
    Other(String),
}

/// Packs the saves as `local` has them, and looks whether they still are like that.
fn pack_unchanged(
    from: &Path,
    job: &Job,
    local: &Local,
    zip: &Path,
    room: carry::Room,
    packed: &dyn Fn(),
) -> Result<(), Failed> {
    let need = local.bytes.saturating_add(SPARE);
    if let Some(free) = room(&job.home).map(|d| d.free).filter(|&free| free < need) {
        return Err(Failed::Other(format!(
            "only {} are free on the drive of {}",
            timefmt::size(free),
            job.home.display()
        )));
    }
    let done = savesync::pack(from, &job.profile, local, zip);
    packed();
    // A file that is new or gone is not noticed while the known ones are packed.
    let same = |now: &Local| {
        (&now.hash, &now.files, &now.empty) == (&local.hash, &local.files, &local.empty)
    };
    match (savesync::scan(from), done) {
        (Ok(Some(now)), done) if same(&now) => done.map_err(Failed::Other),
        (Ok(_), _) => Err(Failed::Changed("the saves changed while they were copied".into())),
        (Err(e), _) => Err(Failed::Other(e)),
    }
}

/// Gives the packed copy its place among the backups, and deletes the oldest automatic
/// ones that are too many.
fn put(held: &mut Held, job: &Job, local: &Local, zip: &Path) -> Result<PathBuf, String> {
    let io = |e: io::Error| format!("the copy could not be put in its place: {e}");
    fs::create_dir_all(&job.backups).map_err(io)?;
    let to = saves::free_name(&job.backups, job.when.label(), job.now);
    // In the list first: a copy that is not in it would never be deleted.
    held.state.copies.push(AutoCopy {
        name: to.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        profile: job.profile.clone(),
        hash: local.hash.clone(),
    });
    held.save()?;
    fs::rename(zip, &to).map_err(io)?;
    let of_profile = held.state.copies.iter().filter(|c| c.profile == job.profile).count();
    let mut over = of_profile.saturating_sub(KEEP_BACKUPS);
    if over > 0 {
        held.state.copies.retain(|c| {
            if over == 0 || c.profile != job.profile {
                return true;
            }
            over -= 1;
            // One that cannot be deleted now stays in the list for the next time.
            fs::remove_file(job.backups.join(&c.name)).is_err()
        });
        // (Names of files that are gone are dropped when the list is read.)
        let _ = held.save();
    }
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::super::ziputil::temp_dir;
    use super::*;
    use std::cell::Cell;

    fn job(root: &Path, when: When) -> Job {
        Job {
            home: root.join("own"),
            data: root.join("data"),
            profile: "GAME".into(),
            backups: root.join("own/save-backups"),
            larp_exe: root.join("bin/larp.exe"),
            when,
            now: 1_766_700_000,
        }
    }

    fn slot(root: &Path) -> PathBuf {
        root.join("data/GAME/saves/0001/slot.bin")
    }

    fn save(root: &Path, text: &str) {
        fs::create_dir_all(slot(root).parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("data/GAME/storage")).unwrap();
        fs::write(slot(root), text).unwrap();
        fs::write(root.join("data/GAME/storage/user.cfg"), "storage").unwrap();
    }

    fn copy(root: &Path, when: When) -> Result<Outcome, String> {
        run(&job(root, when), &AtomicBool::new(false))
    }

    fn made(result: Result<Outcome, String>) -> PathBuf {
        match result {
            Ok(Outcome::Made(path)) => path,
            other => panic!("no copy: {other:?}"),
        }
    }

    fn zips(root: &Path) -> Vec<String> {
        saves::list(&root.join("own/save-backups")).into_iter().map(|b| b.name).collect()
    }

    #[test]
    fn a_copy_can_be_restored_and_unchanged_saves_are_copied_once() {
        let dir = temp_dir("copies-once");
        assert_eq!(copy(&dir, When::BeforePlay), Ok(Outcome::Not("there are no saves yet")));
        save(&dir, "first");
        let first = made(copy(&dir, When::BeforePlay));
        assert!(first.to_string_lossy().ends_with("-auto-before.zip"), "{}", first.display());
        assert_eq!(copy(&dir, When::AfterPlay), Ok(Outcome::Same));
        assert_eq!(zips(&dir).len(), 1);
        save(&dir, "second");
        made(copy(&dir, When::AfterPlay));
        assert_eq!(zips(&dir).len(), 2);
        assert!(!dir.join("own/save-copies-work").exists());

        let j = job(&dir, When::BeforePlay);
        saves::restore(&first, &j.data, &j.backups, j.now).unwrap();
        assert_eq!(fs::read_to_string(slot(&dir)).unwrap(), "first");
        assert_eq!(fs::read_to_string(dir.join("data/GAME/storage/user.cfg")).unwrap(), "storage");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_oldest_automatic_copies_are_deleted() {
        let dir = temp_dir("copies-limit");
        save(&dir, "mine");
        let j = job(&dir, When::BeforePlay);
        // Named like an automatic one, by the player.
        let mine = saves::backup(&j.data, &j.backups, "auto-before", j.now).unwrap();
        let mut all = Vec::new();
        for n in 0..=KEEP_BACKUPS {
            save(&dir, &format!("save {n}"));
            all.push(made(copy(&dir, When::BeforePlay)));
            if n == 1 {
                let name = all[1].file_name().unwrap().to_string_lossy();
                keep(&j.home, &j.backups, &name).unwrap();
            }
        }
        assert!(all.iter().all(|c| c.is_file()), "one of them is the player's now");
        // The oldest was seen again: the one after it that is not kept goes first.
        save(&dir, "save 0");
        assert_eq!(copy(&dir, When::AfterPlay), Ok(Outcome::Same));
        for n in 0..2 {
            save(&dir, &format!("later {n}"));
            all.push(made(copy(&dir, When::AfterPlay)));
        }
        let gone: Vec<usize> = (0..all.len()).filter(|&i| !all[i].exists()).collect();
        assert_eq!(gone, [2, 3]);
        assert!(mine.is_file());
        assert_eq!(names(&j.home).len(), KEEP_BACKUPS);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_list_that_names_other_files_deletes_none_of_them() {
        for wrong in ["../saves-auto-x.zip", "saves-1-mine.zip", "C:saves-auto-x.zip", "a-auto-b.zip", "saves-1-auto-x/../../b.zip"] {
            assert!(!is_own(wrong), "{wrong}");
        }
        assert!(is_own("saves-20261226-120000-auto-after-2.zip"));
    }

    #[test]
    fn saves_that_change_meanwhile_are_copied_whole_or_not_at_all() {
        let dir = temp_dir("copies-change");
        save(&dir, "before");
        let j = job(&dir, When::BeforePlay);
        let go = |packed: &dyn Fn()| run_with(&j, &AtomicBool::new(false), &|_| None, packed);
        // A new file each time: what is packed already has none of it.
        let times = Cell::new(0);
        let always = go(&|| {
            times.set(times.get() + 1);
            fs::write(slot(&dir).with_file_name(format!("new{}", times.get())), "x").unwrap();
        });
        assert_eq!(always, Err("the saves changed while they were copied".into()));
        assert_eq!(times.get(), TRIES);
        assert!(zips(&dir).is_empty() && names(&j.home).is_empty());

        // Once: the second try has the saves as they were left.
        let written = Cell::new(false);
        let once = go(&|| {
            if !written.replace(true) {
                fs::write(slot(&dir), "after").unwrap();
            }
        });
        saves::restore(&made(once), &j.data, &j.backups, j.now).unwrap();
        assert_eq!(fs::read_to_string(slot(&dir)).unwrap(), "after");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copy_that_fails_or_is_stopped_leaves_nothing_behind() {
        let dir = temp_dir("copies-fail");
        save(&dir, "save");
        let j = job(&dir, When::BeforePlay);
        let full = |_: &Path| Some(carry::Drive { volume: None, free: SPARE });
        let result = run_with(&j, &AtomicBool::new(false), &full, &|| {});
        assert!(result.is_err_and(|e| e.contains("are free")));
        for place in ["sync pack zip", "save copies list"] {
            failpoint::arm(&[place]);
            let result = copy(&dir, When::BeforePlay);
            failpoint::disarm();
            assert!(result.is_err(), "{place}");
        }
        // PLAY did not wait any longer, after the saves were packed.
        let cancel = AtomicBool::new(false);
        let late = run_with(&j, &cancel, &|_| None, &|| cancel.store(true, Ordering::SeqCst));
        assert_eq!(late, Ok(Outcome::Not("it took too long")));
        assert!(zips(&dir).is_empty() && names(&j.home).is_empty());
        assert!(!j.home.join("save-copies-work").exists());
        // With nothing in the way there is one.
        made(copy(&dir, When::BeforePlay));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Windows holds the file of a program that runs for reading only.
    #[cfg(windows)]
    #[test]
    fn no_copy_is_made_while_the_game_is_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("copies-open");
        save(&dir, "save");
        let j = job(&dir, When::BeforePlay);
        fs::create_dir_all(j.larp_exe.parent().unwrap()).unwrap();
        fs::write(&j.larp_exe, "game").unwrap();
        let start = || fs::OpenOptions::new().read(true).share_mode(1).open(&j.larp_exe).unwrap();
        let game = start();
        assert_eq!(copy(&dir, When::BeforePlay), Ok(Outcome::Not("the game is open")));
        drop(game);
        // Started while the saves were packed.
        let game = Cell::new(None);
        let late = run_with(&j, &AtomicBool::new(false), &|_| None, &|| game.set(Some(start())));
        assert_eq!(late, Ok(Outcome::Not("the game is open")));
        assert!(zips(&dir).is_empty());
        drop(game.take());
        made(copy(&dir, When::BeforePlay));
        fs::remove_dir_all(dir).unwrap();
    }
}
