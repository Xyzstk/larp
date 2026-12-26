// SPDX-License-Identifier: GPL-3.0-or-later
//! Brings the shader cache of an older Larp folder into the one used now. A new
//! version unpacked into a new folder starts without a cache, and without the list
//! of the pipelines earlier runs drew with, so the game compiles them while playing.
//!
//! What is taken is named here, and everything else in a cache folder stays behind.
//! The parts taken are keyed by LARP itself, so one that does not fit the new version
//! is not used by it:
//!
//! - `shaders`: each entry is named by the shader and the translator that made it.
//! - `pipelines\blobs*`: a folder for each card and driver, each entry named by all
//!   that its pipeline is made of, and checked by its hash when it is read.
//! - `pipelines\warm-manifest-v2*.bin`: the build it is for is in its header.
//! - The lists of pipelines: the game's own description of them, or keys made of it.
//!
//! Left behind: `safe-mode.marker` and `safe-pipelines` (they are about one folder's
//! runs), `warm-bad.txt` (an entry in it can hold for every later version), `images`
//! (the game makes them itself), `dstorage` (no shaders, and up to hundreds of GB) and
//! the card drivers' own caches.
//!
//! The old folder is only read. Files are copied to a folder beside their place and
//! moved in when all are there; a file that is there already is never replaced.

use super::gamesettings::{GameFile, Store, in_use};
use super::inifile::{KeyValueFile, shell_assignments};
use super::userenv::UserEnv;
use super::{Os, download::CANCELLED, failpoint, install, larp, timefmt};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Where files wait until all are copied: inside the part they belong to, so that
/// moving them in is a rename. The game does not look at a folder of this name.
const STAGE: &str = "carry-over.tmp";
/// The empty file in each part that is locked during a copy ([`Held`]).
const LOCK: &str = "carry-over.lock";
/// Kept free on the drive beyond what is copied.
const SPARE: u64 = 1 << 30;
/// The game's own description of every pipeline, and the shaders it names.
const CREATED: [&str; 2] = ["created-shaders.bin", "created-pipelines.bin"];
/// Lists with a key a line, joined when both folders have one.
const LISTS: [&str; 3] = [DRAWN, "dispatched-pipelines.txt", "quad-pipelines.txt"];
/// The pipelines earlier runs drew with: preloaded at the start.
const DRAWN: &str = "drawn-pipelines.txt";
/// A key and its line ending.
const LINE: u64 = 33;
/// How many entries of a folder are looked at for other Larp folders, and how many of
/// the folders among them.
const MAX_ENTRIES: usize = 4000;
const MAX_FOLDERS: usize = 400;

/// The two parts of a cache that are carried over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheAt {
    pub shaders: PathBuf,
    /// Can be set to a folder of its own (`LARP_PIPELINE_CACHE_DIR`).
    pub pipelines: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Shaders,
    Pipelines,
}

impl CacheAt {
    fn in_dir(cache: &Path) -> Self {
        Self {
            shaders: cache.join("shaders"),
            pipelines: cache.join("pipelines"),
        }
    }

    /// The cache that the Larp folder `root` uses. `profile` is the name of the
    /// game's folder under `data`, whose settings can move the pipelines.
    pub fn of(root: &Path, os: Os, user: &UserEnv, profile: Option<&str>) -> Self {
        const KEY: &str = "LARP_PIPELINE_CACHE_DIR";
        let places = larp::places(root, os, user);
        let mut at = Self::in_dir(&places.cache);
        let in_env = || {
            KeyValueFile::load(&places.env_file, larp::env_dialect(os))
                .ok()?
                .get(KEY)
        };
        let in_settings = || {
            let file = places.data.join(profile?).join(Store::Settings.file_name());
            let file = GameFile::load(&file, Store::Settings).ok()?;
            file.get("pipeline_cache_dir").map(str::to_owned)
        };
        let set = |v: &String| !v.trim().is_empty();
        let moved = match os {
            Os::Windows => in_env()
                .filter(set)
                .or_else(in_settings)
                .map(|v| root.join(v.trim().trim_matches('"'))),
            Os::Linux => {
                // run.sh only accepts paths from the environment or linux.env.
                // The tuning switches allowed in launch.ini exclude this key.
                let in_linux_env = || {
                    if user.get("LARP_LINUX_CONFIG").as_deref() == Some("/dev/null") {
                        return None;
                    }
                    let text = fs::read_to_string(places.linux_env.as_ref()?).ok()?;
                    shell_assignments(&text, &|name| user.get(name)).remove(KEY)
                };
                let prefix = places.wine_prefix.clone().unwrap_or_default();
                user.get(KEY)
                    .or_else(in_linux_env)
                    .filter(set)
                    .or_else(in_settings)
                    .and_then(|v| larp::wine_to_host(&v, &prefix))
            }
        };
        if let Some(dir) = moved {
            at.pipelines = dir;
        }
        at
    }

    fn parts(&self) -> [(Part, &Path); 2] {
        [
            (Part::Shaders, &self.shaders),
            (Part::Pipelines, &self.pipelines),
        ]
    }

    /// About how many pipelines are on the list of those drawn with.
    pub fn drawn(&self) -> u64 {
        fs::metadata(self.pipelines.join(DRAWN)).map_or(0, |m| m.len() / LINE)
    }

    /// Whether anything in it would be carried over.
    fn has_any(&self) -> bool {
        self.parts().into_iter().any(|(part, dir)| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| taken(part, &e.file_name().to_string_lossy(), e.path().is_dir()))
        })
    }

    /// When the game last wrote one of the files about its pipelines.
    fn last_used(&self) -> Option<std::time::SystemTime> {
        fs::read_dir(&self.pipelines)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name() != LOCK)
            .filter_map(|e| e.metadata().ok())
            .filter(|m| m.is_file())
            .filter_map(|m| m.modified().ok())
            .max()
    }
}

fn hex(name: &str, len: usize) -> bool {
    name.len() == len && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether an entry directly in a part is carried over.
fn taken(part: Part, name: &str, is_dir: bool) -> bool {
    match (part, is_dir) {
        (Part::Shaders, true) => hex(name, 2),
        (Part::Shaders, false) => false,
        (Part::Pipelines, true) => name == "blobs" || name.starts_with("blobs-"),
        (Part::Pipelines, false) => {
            CREATED.contains(&name)
                || LISTS.contains(&name)
                || name == "static-samplers.txt"
                || (name.starts_with("warm-manifest-v2") && name.ends_with(".bin"))
        }
    }
}

/// A file the game was still writing when it ended.
fn unfinished(name: &str) -> bool {
    name.starts_with(".tmp") || name.ends_with(".tmp")
}

/// An older cache that can be carried over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The Larp folder it belongs to, or the cache folder itself.
    pub folder: PathBuf,
    pub cache: CacheAt,
    pub version: Option<String>,
    /// The game's owning program, when known; it must not be running.
    program: Option<PathBuf>,
}

impl Found {
    /// `v1.4-rc.2 in D:\Games\Larp`.
    pub fn name(&self) -> String {
        match &self.version {
            Some(v) => format!("{v} in {}", self.folder.display()),
            None => self.folder.display().to_string(),
        }
    }

    fn larp_folder(dir: &Path, os: Os, user: &UserEnv, profile: Option<&str>) -> Option<Self> {
        if !larp::is_root(dir, os) {
            return None;
        }
        let cache = match os {
            Os::Windows => CacheAt::of(dir, os, user, profile),
            // On Linux every Larp folder uses the one cache in the player's home,
            // unless `LARP_HOME` or the like was set to the folder.
            Os::Linux => CacheAt::in_dir(&dir.join("cache")),
        };
        let version = install::read_record(dir)
            .map(|r| r.tag)
            .filter(|t| !t.is_empty())
            .or_else(|| larp::version_of(&larp::build_line(dir)?).map(str::to_owned));
        cache.has_any().then(|| Self {
            folder: dir.to_owned(),
            cache,
            version,
            program: Some(dir.join("bin").join("larp.exe")),
        })
    }

    fn cache_folder(dir: &Path, os: Os) -> Option<Self> {
        let cache = CacheAt::in_dir(dir);
        cache.has_any().then(|| Self {
            folder: dir.to_owned(),
            cache,
            version: None,
            // A manually chosen cache folder may belong to a still-running older
            // installation. Keep its executable in the same guard as the cache.
            program: dir
                .ancestors()
                .find(|root| larp::is_root(root, os))
                .map(|root| root.join("bin").join("larp.exe")),
        })
    }
}

/// Whether carrying `old` over would help: the cache used now has nothing, or knows
/// far fewer pipelines, as after a short first run of the new version.
fn worth(now: &CacheAt, old: &CacheAt) -> bool {
    old.drawn() > now.drawn() * 4 || (!now.has_any() && old.has_any())
}

/// The folders that may hold an older version: the ones the launcher knows, and those
/// beside this Larp folder or beside the folder it is in, each also with a `Larp`
/// folder in it, as the packages unpack. Two folders are listed, nothing below them.
fn nearby(root: &Path, known: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = known.to_vec();
    let around = root.parent();
    for up in around.into_iter().chain(around.and_then(Path::parent)) {
        let folders = fs::read_dir(up)
            .into_iter()
            .flatten()
            .take(MAX_ENTRIES)
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .take(MAX_FOLDERS);
        for e in folders {
            out.push(e.path());
            out.push(e.path().join("Larp"));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|d| d != root && seen.insert(d.clone()));
    out
}

/// The older cache to offer for the Larp folder `root`, if there is one: of those that
/// know the most pipelines, give or take half, the one played with last. What an
/// earlier copy that was cut short left behind is removed.
pub fn look_around(
    root: &Path,
    known: &[PathBuf],
    os: Os,
    user: &UserEnv,
    profile: Option<&str>,
) -> Option<Found> {
    let now = CacheAt::of(root, os, user, profile);
    clear_cut_short(&now);
    let mut found: Vec<Found> = nearby(root, known)
        .iter()
        .filter_map(|dir| Found::larp_folder(dir, os, user, profile))
        .collect();
    if os == Os::Linux {
        // Where the cache is while no variable moves it.
        let usual = user
            .path("XDG_CACHE_HOME")
            .or_else(|| Some(user.path("HOME")?.join(".cache")));
        found.extend(usual.and_then(|dir| Found::cache_folder(&dir.join("larp"), os)));
    }
    found.retain(|f| worth(&now, &f.cache) && apart(&f.cache, &now).is_ok());
    let most = found.iter().map(|f| f.cache.drawn()).max()?;
    found
        .into_iter()
        .filter(|f| f.cache.drawn() * 2 >= most)
        .max_by_key(|f| f.cache.last_used())
}

/// Removes what a copy to the cache of the Larp folder `root` left when it was cut
/// short. For a folder that is not looked around for: the player wants no offer there,
/// but may have copied from Settings.
pub fn tidy(root: &Path, os: Os, user: &UserEnv, profile: Option<&str>) {
    clear_cut_short(&CacheAt::of(root, os, user, profile));
}

/// [`clear_leftovers`] when there is something left, and no launcher is copying there
/// at the moment: what that one has copied so far is no leftover. Makes no folder and
/// no lock where nothing was left.
fn clear_cut_short(now: &CacheAt) {
    if now.parts().iter().any(|(_, dir)| dir.join(STAGE).is_dir())
        && let Ok(_held) = Held::of(now)
    {
        clear_leftovers(now);
    }
}

/// The cache in a folder the player chose: a Larp folder, the folder it was unpacked
/// to, a cache folder, or one of the two parts in it.
pub fn look_in(
    chosen: &Path,
    os: Os,
    user: &UserEnv,
    profile: Option<&str>,
) -> Result<Found, String> {
    if !chosen.is_dir() {
        return Err("That folder does not exist.".into());
    }
    let is_part = chosen
        .file_name()
        .is_some_and(|n| n == "shaders" || n == "pipelines");
    Found::larp_folder(chosen, os, user, profile)
        .or_else(|| Found::larp_folder(&chosen.join("Larp"), os, user, profile))
        .or_else(|| Found::cache_folder(chosen, os))
        .or_else(|| Found::cache_folder(&chosen.join("cache"), os))
        .or_else(|| Found::cache_folder(chosen.parent().filter(|_| is_part)?, os))
        .ok_or_else(|| {
            format!(
                "No shader cache was found in {}. Choose the Larp folder you played from before, or its cache folder.",
                chosen.display()
            )
        })
}

/// `path` without links, also when its last folders do not exist yet.
fn real(path: &Path) -> PathBuf {
    for up in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (fs::canonicalize(up), path.strip_prefix(up)) {
            return if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            };
        }
    }
    path.to_owned()
}

/// Refuses a cache that is the one used now, or that lies in it or around it.
fn apart(from: &CacheAt, to: &CacheAt) -> Result<(), String> {
    for (_, a) in from.parts() {
        for (_, b) in to.parts() {
            let (a, b) = (real(a), real(b));
            if a.starts_with(&b) || b.starts_with(&a) {
                return Err(
                    "That is the cache LARP uses already. Choose the folder of the older version."
                        .into(),
                );
            }
        }
    }
    Ok(())
}

/// Every file of a part that is carried over, relative to the part, with its size.
/// Links are left out: a cache entry that is missing is made again.
fn files(part: Part, dir: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let at = dir.join(&rel);
        let error = |e: io::Error| format!("Could not read {}: {e}", at.display());
        for entry in fs::read_dir(&at).map_err(error)? {
            let entry = entry.map_err(error)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry.file_type().map_err(error)?;
            let top = rel.as_os_str().is_empty();
            if unfinished(&name) || (top && !taken(part, &name, kind.is_dir())) {
                continue;
            }
            let rel = rel.join(entry.file_name());
            if kind.is_dir() {
                todo.push(rel);
            } else if kind.is_file() {
                out.push((rel, entry.metadata().map_err(error)?.len()));
            }
        }
    }
    Ok(out)
}

/// The files of a part that `to` lacks. The lists are not among them: they are joined.
fn lacking(part: Part, from: &Path, to: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    let there = |rel: &Path| fs::symlink_metadata(to.join(rel)).is_ok();
    // The two belong together, so they are left out when the game has begun its own.
    // One of the same size is ours, from a copy that did not get to the end.
    let size = |dir: &Path, name: &str| fs::metadata(dir.join(name)).ok().map(|m| m.len());
    let own_created = CREATED
        .iter()
        .any(|n| size(to, n).is_some_and(|own| Some(own) != size(from, n)));
    let mut out = files(part, from)?;
    out.retain(|(rel, _)| {
        let is = |names: &[&str]| names.iter().any(|n| rel.as_path() == Path::new(n));
        !is(&LISTS) && !(own_created && is(&CREATED)) && !there(rel)
    });
    no_links(&out, to)?;
    Ok(out)
}

/// Refuses files that would go through a link inside `to`: the folder it leads to is
/// not the cache, and can be on another drive, where nothing can be moved in. Said
/// before anything is copied. `to` itself may be a link.
fn no_links(files: &[(PathBuf, u64)], to: &Path) -> Result<(), String> {
    let mut seen = HashSet::new();
    for (rel, _) in files {
        for dir in rel.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()) {
            if !seen.insert(dir) {
                break;
            }
            let at = to.join(dir);
            if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!(
                    "{} is a link to another folder, and the copy does not go through links inside the cache. Put a real folder there, or make the whole cache folder the link. Nothing was copied.",
                    at.display()
                ));
            }
        }
    }
    Ok(())
}

#[path = "carry/lists.rs"]
mod lists;

fn read_if_there(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        other => other,
    }
}

/// Count the difference without allocating a merged text that the preview discards.
fn count_new(name: &str, from: &Path, to: &Path) -> io::Result<u64> {
    let source = read_if_there(&from.join(name))?;
    let current = read_if_there(&to.join(name))?;
    Ok(lists::count(&source, &current))
}

fn joined(name: &str, from: &Path, to: &Path) -> io::Result<(Vec<u8>, u64)> {
    let source = read_if_there(&from.join(name))?;
    let current = read_if_there(&to.join(name))?;
    Ok(lists::merge(&source, current))
}

/// What carrying a cache over would do, for the player to agree to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub found: Found,
    pub to: CacheAt,
    pub files: usize,
    pub bytes: u64,
    /// Pipelines drawn with before that this cache does not know.
    pub pipelines: u64,
    /// Keys this cache lacks, of all the lists: those of [`Plan::pipelines`] too.
    pub keys: u64,
    /// Free on the drive it goes to, where the system says.
    pub free: Option<u64>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.files == 0 && self.keys == 0
    }
}

/// The room on the drive a folder is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// The same for two folders if they are on one drive, whatever their paths; `None`
    /// where the system does not say.
    pub volume: Option<String>,
    /// Free for this user.
    pub free: u64,
}

/// The drive of a folder; `None` where its free space cannot be told.
pub type Room<'a> = &'a dyn Fn(&Path) -> Option<Drive>;

fn enough_room(to: &CacheAt, shaders: u64, pipelines: u64, room: Room) -> Result<(), String> {
    let (a, b) = (room(&to.shaders), room(&to.pipelines));
    // Two known names establish whether the budget is shared. In that case
    // use the smaller reading even if only one part needs space; something may
    // have written to the same volume between the two readings. Unknown
    // identities can share a budget, but a zero-byte part needs no space of
    // its own on a possibly different volume.
    let same_volume = match (&a, &b) {
        (Some(a), Some(b)) => a.volume.as_ref().zip(b.volume.as_ref()).map(|(x, y)| x == y),
        _ => None,
    };
    let (a, b) = (a.map(|d| d.free), b.map(|d| d.free));
    let shared = same_volume.unwrap_or(shaders != 0 && pipelines != 0);
    let needs = if shared {
        [
            (
                &to.shaders,
                a.into_iter().chain(b).min(),
                shaders.saturating_add(pipelines),
            ),
            (&to.pipelines, None, 0),
        ]
    } else {
        [(&to.shaders, a, shaders), (&to.pipelines, b, pipelines)]
    };
    for (dir, free, need) in needs {
        if let Some(free) = free.filter(|&free| need > 0 && free < need.saturating_add(SPARE)) {
            return Err(format!(
                "There is not enough room for {}: the cache needs {} and {} to spare, and {} is free. Nothing was copied.",
                dir.display(),
                timefmt::size(need),
                timefmt::size(SPARE),
                timefmt::size(free)
            ));
        }
    }
    Ok(())
}

fn total(files: &[(PathBuf, u64)]) -> u64 {
    files.iter().map(|f| f.1).sum()
}

/// Counts what would be copied. Nothing is changed. A cache that is the same one, or
/// that does not fit on the drive, is refused.
pub fn measure(found: Found, to: CacheAt, room: Room) -> Result<Plan, String> {
    apart(&found.cache, &to)?;
    let shaders = lacking(Part::Shaders, &found.cache.shaders, &to.shaders)?;
    let pipelines = lacking(Part::Pipelines, &found.cache.pipelines, &to.pipelines)?;
    let (a, b) = (total(&shaders), total(&pipelines));
    enough_room(&to, a, b, room)?;
    let (mut new, mut keys) = (0, 0);
    for name in LISTS {
        let added = count_new(name, &found.cache.pipelines, &to.pipelines)
            .map_err(|e| format!("Could not read {name}: {e}"))?;
        keys += added;
        if name == DRAWN {
            new = added;
        }
    }
    Ok(Plan {
        files: shaders.len() + pipelines.len(),
        bytes: a + b,
        pipelines: new,
        keys,
        free: room(&to.shaders).map(|d| d.free),
        found,
        to,
    })
}

/// Removes what a copy that was cut short left. Only its own folder is touched.
fn clear_leftovers(at: &CacheAt) {
    for (_, dir) in at.parts() {
        let _ = fs::remove_dir_all(dir.join(STAGE));
    }
}

/// Keeps a second launcher from copying to the same cache or clearing in it: an empty
/// file in each part, locked while this lives. It is in the part itself because a copy has to write there
/// anyway: a folder above it may be closed to the player, and one that depends on the
/// launcher (such as the temporary folder) would not be the same file for both. The file
/// stays: were it removed, a launcher that had it open and one that made it anew could
/// both hold a lock.
pub(super) struct Held(Vec<File>);

impl Held {
    /// Makes the parts' folders where they are missing.
    pub(super) fn of(at: &CacheAt) -> Result<Self, String> {
        let mut held = Self(Vec::new());
        let mut seen = HashSet::new();
        for (_, dir) in at.parts() {
            fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
            let path = dir.join(LOCK);
            let error = |e: io::Error| format!("Could not lock {}: {e}", path.display());
            let file = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(error)?;
            // Both parts can be one folder, also by another spelling or a link.
            if !seen.insert(fs::canonicalize(&path).map_err(error)?) {
                continue;
            }
            match file.try_lock() {
                Ok(()) => held.0.push(file),
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(
                        "Another launcher is working on this cache. Wait until it is done.".into(),
                    );
                }
                Err(fs::TryLockError::Error(e)) => return Err(error(e)),
            }
        }
        Ok(held)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // On Linux a program being started has a copy of the open files until it runs, and
        // the locks would last as long as that copy.
        for file in &self.0 {
            let _ = file.unlock();
        }
    }
}

struct Copier<'a> {
    done: u64,
    total: u64,
    progress: &'a dyn Fn(u64, u64),
    cancel: &'a AtomicBool,
    buffer: Vec<u8>,
}

impl Copier<'_> {
    fn go_on(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        Ok(())
    }

    /// Copies one file with its date, by which the game knows a checked entry again.
    fn file(&mut self, from: &Path, to: &Path, sync: bool) -> Result<(), String> {
        let error = |e: io::Error| format!("Could not copy {}: {e}", from.display());
        self.go_on()?;
        let mut source = File::open(from).map_err(error)?;
        let mut target = File::create(to).map_err(error)?;
        loop {
            let n = source.read(&mut self.buffer).map_err(error)?;
            if n == 0 {
                break;
            }
            target.write_all(&self.buffer[..n]).map_err(error)?;
            self.done += n as u64;
            (self.progress)(self.done, self.total.max(self.done));
            self.go_on()?;
        }
        if let Ok(time) = source.metadata().and_then(|m| m.modified()) {
            let _ = target.set_modified(time);
        }
        if sync {
            target.sync_all().map_err(error)?;
        }
        Ok(())
    }
}

/// Moves what is in `stage` to `to`: a folder that is not there yet in one step, else
/// what is in it. Whatever is there already stays. Folders of entries go first and
/// the files that speak of them last.
fn move_in(stage: &Path, to: &Path) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(stage)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| {
        let name = e.file_name();
        let created = CREATED.iter().position(|n| name == *n);
        (!e.path().is_dir(), created.unwrap_or(CREATED.len()), name)
    });
    for entry in entries {
        let (from, to) = (entry.path(), to.join(entry.file_name()));
        failpoint::check("carry", &entry.file_name().to_string_lossy())?;
        match fs::symlink_metadata(&to) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(&from, &to)?,
            Err(error) => return Err(error),
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Refusing to follow a link at {}", to.display()),
                ));
            }
            Ok(metadata) if from.is_dir() && metadata.is_dir() => move_in(&from, &to)?,
            Ok(_) => {}
        }
    }
    Ok(())
}

fn join_lists(from: &Path, to: &Path) -> io::Result<()> {
    for name in LISTS {
        let (text, added) = joined(name, from, to)?;
        if added == 0 {
            continue;
        }
        let tmp = to.join(format!("{name}.carry.tmp"));
        let written = File::create(&tmp)
            .and_then(|mut f| f.write_all(&text).and_then(|_| f.sync_all()))
            .and_then(|_| fs::rename(&tmp, to.join(name)));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written?;
    }
    Ok(())
}

/// Copies what `measure` counted. `clear` is asked right before the files are moved
/// in: an error from it (the game was started meanwhile) stops there. After a cancel
/// or an error before that point the cache has what it had. One while files are moved in
/// leaves some of them there, each whole and good by itself, and a second try brings
/// the rest.
pub fn copy(
    plan: &Plan,
    room: Room,
    clear: &dyn Fn() -> Result<(), String>,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let (from, to) = (&plan.found.cache, &plan.to);
    apart(from, to)?;
    clear()?;
    let _held = Held::of(to)?;
    fill(from, to, room, clear, progress, cancel)
}

/// [`copy`] with the cache held.
fn fill(
    from: &CacheAt,
    to: &CacheAt,
    room: Room,
    clear: &dyn Fn() -> Result<(), String>,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    clear_leftovers(to);
    // Counted again: the answer can have taken a while.
    let shaders = lacking(Part::Shaders, &from.shaders, &to.shaders)?;
    let pipelines = lacking(Part::Pipelines, &from.pipelines, &to.pipelines)?;
    enough_room(to, total(&shaders), total(&pipelines), room)?;
    let mut copier = Copier {
        done: 0,
        total: total(&shaders) + total(&pipelines),
        progress,
        cancel,
        buffer: vec![0; 1 << 20],
    };
    let parts = [
        (&from.shaders, &to.shaders, shaders),
        (&from.pipelines, &to.pipelines, pipelines),
    ];
    let result = (|| {
        for (from, to, files) in &parts {
            let stage = to.join(STAGE);
            let mut made = HashSet::new();
            for (rel, _) in files {
                let target = stage.join(rel);
                let folder = target.parent().unwrap_or(&stage).to_owned();
                if !made.contains(&folder) {
                    fs::create_dir_all(&folder)
                        .map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
                    made.insert(folder);
                }
                // The many small entries are checked by the game when it reads them;
                // the few files beside their folders are made sure of here.
                let sync = rel.components().count() == 1;
                copier.file(&from.join(rel), &target, sync)?;
            }
        }
        copier.go_on()?;
        clear()?;
        let error = |e: io::Error| {
            format!(
                "Not everything could be put in place: {e}. What is there is good to use; try again for the rest."
            )
        };
        for (_, to, files) in &parts {
            if !files.is_empty() {
                move_in(&to.join(STAGE), to).map_err(error)?;
            }
        }
        fs::create_dir_all(&to.pipelines).map_err(error)?;
        join_lists(&from.pipelines, &to.pipelines).map_err(error)
    })();
    clear_leftovers(to);
    result
}

/// Whether the game is running from one of these programs. On Linux a file does not
/// tell, so there any running `larp.exe` counts.
pub fn game_runs(programs: &[PathBuf]) -> bool {
    programs.iter().any(|p| in_use(p))
        || (cfg!(target_os = "linux") && larp_in_proc(Path::new("/proc")))
}

fn larp_in_proc(proc_dir: &Path) -> bool {
    fs::read_dir(proc_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().parse::<u32>().is_ok())
        .filter_map(|e| fs::read(e.path().join("cmdline")).ok())
        .any(|line| {
            line.split(|&b| b == 0).any(|word| {
                let word = String::from_utf8_lossy(word).to_ascii_lowercase();
                word.rsplit(['/', '\\']).next() == Some("larp.exe")
            })
        })
}

impl Plan {
    /// The programs that must not run while this is copied.
    pub fn programs(&self, root: &Path) -> Vec<PathBuf> {
        let own = root.join("bin").join("larp.exe");
        std::iter::once(own)
            .chain(self.found.program.clone())
            .collect()
    }
}

/// The drive `path` is on, links and mounted folders followed. It need not exist yet.
pub fn drive(path: &Path) -> Option<Drive> {
    // Do not climb past a dangling link, a file, or an inaccessible folder.
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let there = fs::canonicalize(ancestor).ok()?;
                if !there.is_dir() {
                    return None;
                }
                return Some(Drive {
                    volume: volume(&there),
                    free: free_space(&there)?,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

/// The volume GUID of a resolved local directory. Share or mount names alone
/// do not prove that the underlying volumes differ.
#[cfg(windows)]
fn volume(there: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    let text = |wide: &[u16]| {
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end])
    };
    let wide: Vec<u16> = there.as_os_str().encode_wide().chain([0]).collect();
    // A mount point is part of the path, with a backslash behind it.
    let mut mount = vec![0u16; wide.len() + 2];
    // SAFETY: `wide` ends in a zero, `mount` is as long as said; both outlive the call.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0 {
        return None;
    }
    // `\\?\Volume{...}\` is 49 characters and the zero.
    let mut name = [0u16; 64];
    // SAFETY: as above, for `mount` and `name`.
    let named = unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    (named != 0).then(|| text(&name).to_ascii_lowercase())
}

#[cfg(target_os = "linux")]
fn volume(there: &Path) -> Option<String> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let name = std::ffi::CString::new(there.as_os_str().as_bytes()).ok()?;
    // SAFETY: statfs is a plain C struct; both buffers live through the call.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: name is NUL-terminated and stat is writable.
    if unsafe { libc::statfs(name.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    // Btrfs subvolumes and multiple remote/overlay mounts can have different
    // device numbers but share space. Use only known local filesystem IDs.
    if !matches!(
        stat.f_type,
        libc::EXT4_SUPER_MAGIC
            | libc::XFS_SUPER_MAGIC
            | libc::MSDOS_SUPER_MAGIC
            | libc::TMPFS_MAGIC
    ) {
        return None;
    }
    Some(fs::metadata(there).ok()?.dev().to_string())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn volume(_: &Path) -> Option<String> {
    None
}

/// The free space for this user on the drive of `there`, a folder that exists.
fn free_space(there: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = there.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `wide` ends in a zero and outlives the call; `free` is written to
        // during it only; the two other results are optional and not asked for.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(there.as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` is plain numbers, for which all zeros is a value.
        let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `name` ends in a zero and `info` is ours, both for the whole call.
        let ok = unsafe { libc::statvfs(name.as_ptr(), &mut info) };
        #[allow(clippy::unnecessary_cast)] // Their width differs between systems.
        (ok == 0).then_some(info.f_bavail as u64 * info.f_frsize as u64)
    }
}

#[cfg(test)]
#[path = "carry/tests.rs"]
mod tests;
