//! The copy of the player's save that the benchmark route
//! (`LARP_BENCH_ROUTE`) runs on.
//!
//! The route moves the player and changes the time, the weather and the
//! wanted level, and the title saves by itself. So the title never gets the
//! player's own folder. Beside it, under `bench-route\<title>\`, are:
//!
//! - `start\`: `saves\` and `storage\` as they were at the first run. Every
//!   run starts from it, also after the player has played on. It is made
//!   anew when it is deleted.
//! - `run\`: what the title gets, made from `start\` before each run. The
//!   settings come from the player's own `settings.ini` each time, as they
//!   are often what is compared.
//! - `lock`: held from before the copy is made until the title's process has
//!   ended, so a second start can neither remove nor share `run\`.
//!
//! A game started without the route knows nothing of the lock and writes the
//! player's own save, so none is made while another game runs.
//!
//! Files are copied, never linked, and any fault ends the launch: the route
//! must not fall back on the player's own save. The copies stay on this PC,
//! in the data folder; `larp zip-logs` does not collect them.
//!
//! A link can make a folder of the player's and one of ours the same. So
//! before anything is made or removed, every file and folder of the player's,
//! links followed, is told by its identity on the disk, and none of ours may
//! be among them. Ours may hold no links at all.

use std::collections::HashSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
};

/// What a profile consists of ([`crate::saves`]).
const PROFILE: [&str; 2] = ["saves", "storage"];
/// Beside them, and taken from the player's folder at every run.
const BESIDE: [&str; 2] = ["settings.ini", "achievements.txt"];
/// Folders in folders, at most: a link may lead back to its own parent.
const DEEPEST: usize = 32;

/// How long a start waits for the game before it to end: a restart from the
/// menu starts the new process first.
const LEASE_WAIT: Duration = Duration::from_secs(15);

pub struct Copy {
    /// Persistent local storage for this run; `saves\` is beside it.
    pub storage: PathBuf,
    /// Names the contents of the save: the same in two logs, the same start.
    pub id: String,
    /// While it is open no other start touches `run\`. To be held for as long
    /// as the title may write.
    pub lease: File,
}

/// Makes this run's copy of the profile in `<data>\<title>`.
pub fn prepare(data: &Path, title: &str) -> Result<Copy> {
    prepare_within(data, title, LEASE_WAIT, crate::saves::running_game)
}

/// `other_game` gives the pid of another game that runs, if one does.
fn prepare_within(data: &Path, title: &str, wait: Duration, other_game: impl Fn() -> Option<u32>) -> Result<Copy> {
    alone(wait, &other_game)?;
    let real = data.join(title);
    let route = data.join("bench-route");
    let bench = route.join(title);
    // Nothing is written before these checks: not even a folder of ours is
    // made through a link.
    let ours = [&route, &bench, &bench.join("lock")];
    for ours in ours {
        no_link(ours)?;
    }
    let live = Live::of(&real, &[data, &route, &bench])?;
    for ours in ours {
        live.not_in(ours)?;
    }
    std::fs::create_dir_all(&bench).with_context(|| format!("creating {}", bench.display()))?;
    let lease = lease(&bench.join("lock"), wait)?;
    live.none_under(&bench, 0)?;

    let (start, run) = (bench.join("start"), bench.join("run"));
    if !start.is_dir() {
        for part in PROFILE {
            ensure!(
                real.join(part).is_dir(),
                "bench route: no save to start from ({} is missing). Play until you walk freely in the city once, then start the route",
                real.join(part).display()
            );
        }
        let new = bench.join("start.new");
        remove(&new)?;
        for part in PROFILE {
            copy_tree(&real.join(part), &new.join(part), 0)?;
        }
        // One started meanwhile may have saved between two files. What was
        // copied is left as `start.new`, which no run uses.
        alone(Duration::ZERO, &other_game)?;
        std::fs::rename(&new, &start).with_context(|| format!("naming {}", start.display()))?;
    }
    remove(&run)?;
    for part in PROFILE {
        copy_tree(&start.join(part), &run.join(part), 0)?;
    }
    for file in BESIDE {
        match copy_file(&real.join(file), &run.join(file)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            done => done.with_context(|| format!("copying {file}"))?,
        }
    }
    Ok(Copy { storage: run.join("storage"), id: id(&run)?, lease })
}

/// An error if another game still runs after `wait`.
fn alone(wait: Duration, other_game: &impl Fn() -> Option<u32>) -> Result<()> {
    let until = Instant::now() + wait;
    while let Some(pid) = other_game() {
        ensure!(
            Instant::now() < until,
            "bench route: another larp process (pid {pid}) is running. A game writes its save while it runs. Quit it and start again. Your save was not changed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The lock file at `at`, locked. Windows lets go of it when the process
/// ends, however it ends.
fn lease(at: &Path, wait: Duration) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(at)
        .with_context(|| format!("opening {}", at.display()))?;
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => {
                bail!("bench route: another benchmark run of this game is still open. Quit it first")
            }
            Err(TryLockError::Error(e)) => return Err(e).with_context(|| format!("locking {}", at.display())),
        }
    }
}

/// A file or folder whatever path leads to it: its volume and its number
/// there. Two may share one on a file system with 128-bit numbers; that can
/// only refuse a run too many.
type Identity = (u32, u64);

/// The identity of what `path` leads to, links followed.
fn identity(path: &Path) -> io::Result<Identity> {
    // No access is asked for, so a file another program holds is told too.
    let file = OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
    // SAFETY: plain data, filled by the call below.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle, and a struct of ours to fill.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.dwVolumeSerialNumber, u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)))
}

/// Whether there is something at `path`, a link that leads nowhere included.
fn there(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(what) => Ok(Some(what)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// [`there`] for a path of ours, which may be no link.
fn no_link(ours: &Path) -> Result<Option<std::fs::Metadata>> {
    let what = there(ours)?;
    ensure!(
        !what.as_ref().is_some_and(|w| w.file_type().is_symlink()),
        "bench route: {} is a link. Remove the link and start again. Your save was not changed",
        ours.display()
    );
    Ok(what)
}

/// The player's own files and folders.
struct Live(HashSet<Identity>);

impl Live {
    /// All under `real`, links followed. An error if one leads to a folder
    /// in `ours` (those that exist), or nowhere.
    fn of(real: &Path, ours: &[&Path]) -> Result<Live> {
        let mut known = HashSet::new();
        for path in ours {
            if there(path)?.is_some() {
                known.insert(identity(path).with_context(|| format!("resolving {}", path.display()))?);
            }
        }
        let mut live = Live(HashSet::new());
        if there(real)?.is_some() {
            live.add(real, &known, 0)?;
        }
        Ok(live)
    }

    fn add(&mut self, at: &Path, ours: &HashSet<Identity>, depth: usize) -> Result<()> {
        ensure!(depth < DEEPEST, "bench route: {} has too many folders in folders", at.display());
        let who = identity(at).with_context(|| format!("resolving {}", at.display()))?;
        ensure!(
            !ours.contains(&who),
            "bench route: {} in your own save folder leads to the benchmark's folder. Your save was not changed",
            at.display()
        );
        // One already seen through another link is not walked again.
        if self.0.insert(who) && std::fs::metadata(at).with_context(|| format!("reading {}", at.display()))?.is_dir() {
            for entry in std::fs::read_dir(at).with_context(|| format!("reading {}", at.display()))? {
                self.add(&entry?.path(), ours, depth + 1)?;
            }
        }
        Ok(())
    }

    /// An error if `ours` is a link, or one of the player's under another
    /// name. `None` if nothing is there.
    fn not_in(&self, ours: &Path) -> Result<Option<std::fs::Metadata>> {
        let Some(what) = no_link(ours)? else { return Ok(None) };
        let who = identity(ours).with_context(|| format!("resolving {}", ours.display()))?;
        ensure!(
            !self.0.contains(&who),
            "bench route: {} is part of your own save folder. Your save was not changed",
            ours.display()
        );
        Ok(Some(what))
    }

    /// [`Self::not_in`] for all of a folder of ours.
    fn none_under(&self, ours: &Path, depth: usize) -> Result<()> {
        ensure!(depth < DEEPEST, "bench route: {} has too many folders in folders", ours.display());
        if self.not_in(ours)?.is_some_and(|what| what.is_dir()) {
            for entry in std::fs::read_dir(ours).with_context(|| format!("reading {}", ours.display()))? {
                self.none_under(&entry?.path(), depth + 1)?;
            }
        }
        Ok(())
    }
}

/// Removes a folder of ours. A link in it is removed, not what it leads to.
fn remove(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {} (is a benchmark still running?)", dir.display()))
        }
        _ => Ok(()),
    }
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::copy(from, to)?;
    // A write-protected copy could not be removed before the next run.
    let mut rights = std::fs::metadata(to)?.permissions();
    if rights.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(to, rights)?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, depth: usize) -> Result<()> {
    ensure!(depth < DEEPEST, "bench route: {} has too many folders in folders", from.display());
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let (at, name) = entry.map(|e| (e.path(), e.file_name()))?;
        // Links are followed: the copy holds the bytes.
        if std::fs::metadata(&at).with_context(|| format!("reading {}", at.display()))?.is_dir() {
            copy_tree(&at, &to.join(name), depth + 1)?;
        } else {
            copy_file(&at, &to.join(name)).with_context(|| format!("copying {}", at.display()))?;
        }
    }
    Ok(())
}

/// The first 12 digits of a hash over the names and contents of the profile.
fn id(root: &Path) -> Result<String> {
    fn files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                files(&entry.path(), out)?;
            } else {
                out.push(entry.path());
            }
        }
        Ok(())
    }
    let mut all = Vec::new();
    for part in PROFILE {
        files(&root.join(part), &mut all).with_context(|| format!("reading {}", root.join(part).display()))?;
    }
    all.sort();
    let mut hash = blake3::Hasher::new();
    for file in all {
        let name = file.strip_prefix(root).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        let mut from = std::fs::File::open(&file).with_context(|| format!("reading {}", file.display()))?;
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(&from.metadata()?.len().to_le_bytes());
        io::copy(&mut from, &mut hash).with_context(|| format!("reading {}", file.display()))?;
    }
    Ok(hash.finalize().to_hex()[..12].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    struct Folders(PathBuf);

    impl Folders {
        fn new(name: &str) -> Folders {
            let root = std::env::temp_dir().join(format!("larp-benchsave-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Folders(root)
        }

        fn real(&self) -> PathBuf {
            self.0.join("real")
        }

        fn bench(&self) -> PathBuf {
            self.0.join("bench-route").join("real")
        }

        /// The title's folder is `real` here.
        fn prepare(&self) -> Result<Copy> {
            prepare_within(&self.0, "real", Duration::ZERO, || None)
        }

        /// What `prepare` refused with. The save must be as `profile` made it.
        fn refused(&self) -> String {
            let why = format!("{:#}", self.prepare().err().expect("the run is refused"));
            for (file, text) in [("saves/user/slot/v1/0", "first"), ("storage/profile", "stored"), ("settings.ini", "a=1")] {
                let is = fs::read_to_string(self.real().join(file));
                assert_eq!(is.ok().as_deref(), Some(text), "{file} after: {why}");
            }
            why
        }

        /// Moves `from` to `to` and leaves a junction (a directory link that
        /// needs no rights) in its place.
        fn redirect(&self, from: &str, to: &str) {
            let (from, to) = (self.0.join(from), self.0.join(to));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(&from, &to).unwrap();
            junction(&from, &to);
        }

        fn write(&self, at: &str, text: &str) {
            let at = self.0.join(at);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        }

        fn profile(&self) {
            self.write("real/saves/user/slot/v1/0", "first");
            self.write("real/storage/profile", "stored");
            self.write("real/settings.ini", "a=1");
        }
    }

    fn junction(link: &Path, target: &Path) {
        // `mklink` takes a slash for a switch.
        let native = |p: &Path| p.to_string_lossy().replace('/', "\\");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", &native(link), &native(target)])
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J: {}", String::from_utf8_lossy(&made.stderr));
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    }

    impl Drop for Folders {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn what_the_title_writes_stays_in_the_copy() {
        let f = Folders::new("writes");
        f.profile();
        let copy = f.prepare().unwrap();
        let saves = copy.storage.with_file_name("saves");
        // Written over in place, the case a linked file would not survive.
        fs::write(saves.join("user/slot/v1/0"), "changed by the run").unwrap();
        fs::write(copy.storage.join("profile"), "changed by the run").unwrap();
        fs::write(copy.storage.with_file_name("settings.ini"), "a=2").unwrap();
        fs::remove_dir_all(saves.join("user/slot")).unwrap();
        assert_eq!(fs::read_to_string(f.real().join("saves/user/slot/v1/0")).unwrap(), "first");
        assert_eq!(fs::read_to_string(f.real().join("storage/profile")).unwrap(), "stored");
        assert_eq!(fs::read_to_string(f.real().join("settings.ini")).unwrap(), "a=1");
    }

    #[test]
    fn every_run_starts_the_same_while_the_player_plays_on() {
        let f = Folders::new("same");
        f.profile();
        let first = f.prepare().unwrap();
        fs::write(first.storage.join("profile"), "left by the run").unwrap();
        fs::write(first.storage.join("more"), "left by the run").unwrap();
        // The player goes on, and changes a setting to compare.
        f.write("real/saves/user/slot/v1/0", "later");
        f.write("real/settings.ini", "a=3");
        drop(first.lease);
        let second = f.prepare().unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(fs::read_to_string(second.storage.join("profile")).unwrap(), "stored");
        assert!(!second.storage.join("more").exists());
        assert_eq!(fs::read_to_string(second.storage.with_file_name("saves").join("user/slot/v1/0")).unwrap(), "first");
        assert_eq!(fs::read_to_string(second.storage.with_file_name("settings.ini")).unwrap(), "a=3");
        // Without `start` the next run takes the save of now, and says so.
        drop(second.lease);
        fs::remove_dir_all(f.bench().join("start")).unwrap();
        assert_ne!(f.prepare().unwrap().id, first.id);
    }

    #[test]
    fn the_files_beside_the_saves_are_those_the_title_gets() {
        let title = larp_hle::runtime::Title { storage: PathBuf::from("run/storage"), ..Default::default() };
        let names = [title.settings_file(), title.achievements_file()].map(|p| p.file_name().unwrap().to_owned());
        assert_eq!(names, BESIDE.map(std::ffi::OsString::from));
        assert_eq!(title.saves(), Path::new("run/saves"));
    }

    #[test]
    fn half_a_profile_is_refused_and_leaves_nothing() {
        let f = Folders::new("half");
        f.write("real/saves/user/slot/v1/0", "first");
        assert!(f.prepare().is_err());
        assert!(!f.bench().join("start").exists() && !f.bench().join("run").exists());
    }

    #[test]
    fn a_broken_first_copy_is_made_again() {
        let f = Folders::new("broken");
        f.profile();
        f.write("bench-route/real/start.new/saves/junk", "cut off");
        let copy = f.prepare().unwrap();
        assert!(!copy.storage.with_file_name("saves").join("junk").exists());
        assert!(!f.bench().join("start.new").exists());
    }

    #[test]
    fn a_write_protected_save_does_not_stop_the_second_run() {
        let f = Folders::new("protected");
        f.profile();
        let file = f.real().join("storage/profile");
        let mut rights = fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&file, rights.clone()).unwrap();
        // One after the other: the first lets go of the folder.
        let runs = [f.prepare().map(drop), f.prepare().map(drop)];
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        fs::set_permissions(&file, rights).unwrap();
        for run in runs {
            run.unwrap();
        }
    }

    /// The player's saves were moved to where the benchmark makes and removes
    /// its folders, and linked back.
    #[test]
    fn a_save_that_lies_in_the_benchmarks_folder_is_refused_untouched() {
        for part in ["saves", "storage", "saves/user", "saves/user/slot/v1"] {
            for ours in ["run", "run/deeper/still", "start", "start.new"] {
                let f = Folders::new("redirected-save");
                f.profile();
                f.redirect(&format!("real/{part}"), &format!("bench-route/real/{ours}"));
                let why = f.refused();
                assert!(why.contains("part of your own save folder"), "{part} in {ours}: {why}");
            }
        }
    }

    #[test]
    fn a_save_folder_that_is_or_holds_the_benchmarks_is_refused_untouched() {
        for to in ["bench-route/real", "bench-route/real/run"] {
            let f = Folders::new("redirected-profile");
            f.profile();
            f.redirect("real", to);
            f.refused();
        }
        // A link in the save leads above the benchmark's folder.
        let f = Folders::new("save-leads-above");
        f.profile();
        fs::create_dir_all(f.bench()).unwrap();
        junction(&f.real().join("saves/user/up"), &f.0.join("bench-route"));
        assert!(f.refused().contains("leads to the benchmark's folder"));
    }

    /// The benchmark's folder, or one above it, was linked into the save. No
    /// folder and no lock file is made there either.
    #[test]
    fn a_benchmark_folder_that_leads_into_the_save_is_refused_untouched() {
        for ours in ["bench-route", "bench-route/real", "bench-route/real/run", "bench-route/real/start", "bench-route/real/start.new"] {
            let f = Folders::new("redirected-bench");
            f.profile();
            let link = f.0.join(ours);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            junction(&link, &f.real().join("saves"));
            assert!(f.refused().contains("is a link"), "{ours}");
            let names: Vec<_> = fs::read_dir(f.real().join("saves")).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(names, ["user"], "{ours}");
        }
    }

    /// Saves kept on another drive through a link are no reason to refuse:
    /// the copy holds the bytes, and the linked folder is only read.
    #[test]
    fn a_save_linked_to_elsewhere_is_copied() {
        let f = Folders::new("elsewhere");
        f.profile();
        f.redirect("real/saves", "other drive/saves");
        for _ in 0..2 {
            let copy = f.prepare().unwrap();
            let file = copy.storage.with_file_name("saves").join("user/slot/v1/0");
            assert_eq!(fs::read_to_string(&file).unwrap(), "first");
            fs::write(&file, "changed by the run").unwrap();
        }
        assert_eq!(fs::read_to_string(f.0.join("other drive/saves/user/slot/v1/0")).unwrap(), "first");
    }

    /// The backstop behind the checks: a link met while removing goes, what
    /// it leads to stays.
    #[test]
    fn removing_a_folder_does_not_follow_links() {
        let f = Folders::new("remove");
        f.profile();
        f.write("run/saves/old", "old");
        junction(&f.0.join("run/saves/link"), &f.real().join("saves"));
        junction(&f.0.join("top"), &f.real());
        remove(&f.0.join("run")).unwrap();
        let _ = remove(&f.0.join("top"));
        assert!(!f.0.join("run").exists());
        assert_eq!(fs::read_to_string(f.real().join("saves/user/slot/v1/0")).unwrap(), "first");
        assert_eq!(fs::read_to_string(f.real().join("storage/profile")).unwrap(), "stored");
    }

    #[test]
    fn nothing_is_copied_or_removed_while_another_game_runs() {
        let f = Folders::new("running");
        f.profile();
        let start = |wait, other: &dyn Fn() -> Option<u32>| prepare_within(&f.0, "real", wait, other);
        let why = format!("{:#}", start(Duration::ZERO, &|| Some(4711)).err().expect("the run is refused"));
        assert!(why.contains("pid 4711"), "{why}");
        assert!(!f.0.join("bench-route").exists(), "not even a folder is made");

        // The game before this one ends while the start waits, as at a restart.
        let looks = Cell::new(0);
        let ends = || {
            looks.set(looks.get() + 1);
            (looks.get() < 3).then_some(4711)
        };
        let copy = start(Duration::from_secs(60), &ends).unwrap();
        fs::write(copy.storage.join("profile"), "left by the run").unwrap();
        drop(copy);

        // With a first copy there already, the folder of the last run stays.
        assert!(start(Duration::ZERO, &|| Some(4711)).is_err());
        assert_eq!(fs::read_to_string(f.bench().join("run/storage/profile")).unwrap(), "left by the run");
    }

    /// A game that starts while the first copy is made may save between two
    /// of its files.
    #[test]
    fn a_first_copy_during_which_a_game_started_is_not_used() {
        let f = Folders::new("started-meanwhile");
        f.profile();
        let copied = || f.bench().join("start.new").exists().then_some(4711);
        assert!(prepare_within(&f.0, "real", Duration::ZERO, copied).is_err());
        assert!(!f.bench().join("start").exists() && !f.bench().join("run").exists());
        f.write("real/storage/profile", "saved by that game");
        let next = f.prepare().unwrap();
        assert_eq!(fs::read_to_string(next.storage.join("profile")).unwrap(), "saved by that game");
    }

    #[test]
    fn a_second_start_leaves_the_first_ones_folder_alone() {
        let f = Folders::new("lease");
        f.profile();
        let first = f.prepare().unwrap();
        fs::write(first.storage.join("profile"), "written by the first").unwrap();
        // Also where `start` is gone and would be made anew.
        fs::rename(f.bench().join("start"), f.0.join("start")).unwrap();
        let why = format!("{:#}", f.prepare().err().expect("the second start is refused"));
        assert!(why.contains("still open"), "{why}");
        assert_eq!(fs::read_to_string(first.storage.join("profile")).unwrap(), "written by the first");
        assert!(!f.bench().join("start").exists());
        // The first has ended.
        drop(first.lease);
        let next = f.prepare().unwrap();
        assert_eq!(fs::read_to_string(next.storage.join("profile")).unwrap(), "stored");
    }
}
