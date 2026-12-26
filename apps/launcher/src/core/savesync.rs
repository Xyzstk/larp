// SPDX-License-Identifier: GPL-3.0-or-later
//! Save sync between PCs through a folder they all see: a cloud program's, a network
//! share or a USB stick. There is no server and no account: the launcher reads and
//! writes files in that folder, and whatever keeps the folder the same on both PCs is
//! not its business.
//!
//! `decide` works out what to do from content and history, `store` is the folder,
//! `places` finds cloud folders to offer, and `run` here does the work: always off the
//! UI thread, never while the game is open. No save is ever replaced without a backup
//! of it, and two sets of saves that went on apart are settled by the player only.
//!
//! What a snapshot holds: the game's `saves` and `storage`, whole. Two things in
//! `storage` are special (see `special`): a cache is left out, and the file that
//! describes this PC's display goes along but never replaces one that is there.

pub mod decide;
pub mod places;
pub mod store;

use super::config::{load_own, write_json};
use super::saves::{self, PARTS};
use super::ziputil::{self, ZipBuilder};
use super::{download, failpoint, gamesettings, timefmt};
use decide::{Base, Decision, Here, Record, Why};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};
use store::{Look, Store};

/// How many of the backups are kept that a sync makes by itself, and of the automatic
/// copies.
pub(super) const KEEP_BACKUPS: usize = 10;
/// How long the game's program may take to go after the run has ended.
const CLOSING: Duration = Duration::from_secs(20);
/// The answer of a sync that was told to stop.
const STOPPED: &str = "The sync was stopped.";
const GAME_OPEN: &str = "The game is open, so the saves were not synced.";
const UNFINISHED: &str = "The saves on this PC were only half replaced the last time. Press PLAY to choose how to go on. Until then nothing is synced.";

// ------------------------------------------------------------------ the launcher's record

/// `save-sync.json` in the launcher's own folder.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Tells this PC from the others, whatever they are called.
    pc_id: String,
    profiles: BTreeMap<String, Kept>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    base: Option<Base>,
    /// An upload that was begun. Written before the first file of it, so that one cut
    /// short is recognised: it either has its record in the folder or is removed.
    pending: Option<Base>,
    last: Option<Last>,
    /// Backups made by a sync alone, oldest first: only these are ever cleaned up.
    backups: Vec<String>,
}

/// The last time both sides were the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Last {
    pub unix: u64,
    /// The PC the saves came from.
    pub pc_name: String,
    pub this_pc: bool,
}

pub fn state_file(home: &Path) -> PathBuf {
    home.join("save-sync.json")
}

/// When these saves were last synced, for the page. `None`: never, or not known.
pub fn last(home: &Path, profile: &str) -> Option<Last> {
    let state: State = super::config::read_json(&state_file(home))?;
    state.profiles.get(profile)?.last.clone()
}

/// 16 hexadecimal digits that no other PC and no other moment gives.
fn unique(salt: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // The standard library seeds each of these at random.
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let text = format!("{salt} {nanos} {} {random}", std::process::id());
    download::hex(&Sha256::digest(text.as_bytes())[..8])
}

// ------------------------------------------------------------------ the saves on this PC

#[derive(Clone, Copy, PartialEq, Eq)]
enum Special {
    /// Copied from the network by the title; it gets it again.
    Cache,
    /// Describes the display, resolution and console this PC plays with. The game must
    /// find one, so it goes along for a PC that has none.
    ThisPc,
}

/// Files of `storage` that are not the player's progress, by their path in the profile.
/// Everything else is synced: a file nobody knows is better sent than lost.
fn special(rel: &str) -> Option<Special> {
    let rel = rel.to_ascii_lowercase();
    if rel.starts_with("storage/cloudcache/") {
        Some(Special::Cache)
    } else if rel == "storage/settings/settings.xml" {
        Some(Special::ThisPc)
    } else {
        None
    }
}

/// The saves of a profile folder as they are now.
#[derive(Debug, Clone)]
pub(super) struct Local {
    /// Path in the profile with `/`, and the hash of the content. Sorted.
    pub(super) files: Vec<(String, String)>,
    pub(super) empty: Vec<String>,
    /// Of every file but the special ones: names and content, no times.
    pub(super) hash: String,
    pub(super) bytes: u64,
    newest_unix: u64,
    versions: BTreeMap<String, u64>,
}

fn with_slashes(rel: &Path) -> Result<String, String> {
    rel.to_str()
        .map(|s| s.replace('\\', "/"))
        .ok_or_else(|| format!("{} has a name that cannot be copied.", rel.display()))
}

/// Whether `dir` is there. A link is refused: a sync sends what lies in the profile's
/// folder, not what a link in its place leads to, and replaces the folder as a whole.
/// (A link inside of it is refused by `saves::walk`.)
fn is_there(dir: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(dir) {
        Ok(found) if found.file_type().is_dir() => Ok(true),
        Ok(_) => Err(format!(
            "{} is a link or not a folder. Copy the real files into that folder first.",
            dir.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Could not read {}: {e}", dir.display())),
    }
}

/// Reads and hashes the saves in `home`. `None` when there are none: no file in
/// `saves`. Saves without `storage` are refused, as for a backup.
pub(super) fn scan(home: &Path) -> Result<Option<Local>, String> {
    if !is_there(home)? {
        return Ok(None);
    }
    let mut found = Vec::new();
    let mut empty = Vec::new();
    let mut newest_unix = 0;
    for part in PARTS {
        let dir = home.join(part);
        if !is_there(&dir)? {
            if part == PARTS[0] {
                return Ok(None);
            }
            return Err(format!(
                "{} has no {part} folder. Saves and storage belong together, so one is not copied without the other.",
                home.display()
            ));
        }
        let (files, folders) = saves::walk(&dir)?;
        if part == PARTS[0] {
            if files.is_empty() {
                return Ok(None);
            }
            newest_unix = files.iter().map(|f| f.2).max().unwrap_or(0);
        }
        for (rel, size, _) in files {
            found.push((format!("{part}/{}", with_slashes(&rel)?), size));
        }
        for rel in folders {
            let rel = with_slashes(&rel)?;
            empty.push(if rel.is_empty() {
                part.to_owned()
            } else {
                format!("{part}/{rel}")
            });
        }
    }
    found.sort();
    empty.sort();
    let mut all = Sha256::new();
    all.update(b"larp saves 1\n");
    let mut local = Local {
        files: Vec::new(),
        empty,
        hash: String::new(),
        bytes: 0,
        newest_unix,
        versions: BTreeMap::new(),
    };
    for (rel, size) in found {
        let kind = special(&rel);
        if kind == Some(Special::Cache) {
            continue;
        }
        let hash = download::sha256_file(&home.join(&rel))
            .map_err(|e| format!("Could not read {}: {e}", home.join(&rel).display()))?;
        if kind.is_none() {
            all.update(format!("{rel}\n{size}\n{hash}\n").as_bytes());
        }
        if let Some((save, version)) = version_in(&rel) {
            let highest = local.versions.entry(save).or_insert(0);
            *highest = version.max(*highest);
        }
        local.bytes += size;
        local.files.push((rel, hash));
    }
    local.hash = download::hex(&all.finalize());
    Ok(Some(local))
}

/// The save a file belongs to and its version, from LARP's `<save>/v<number>/<file>`.
fn version_in(rel: &str) -> Option<(String, u64)> {
    let mut at = 0;
    for part in rel.split('/') {
        if let Some(n) = part.strip_prefix('v').and_then(|d| d.parse().ok()) {
            return Some((rel[..at].trim_end_matches('/').to_owned(), n));
        }
        at += part.len() + 1;
    }
    None
}

/// Packs exactly what `scan` read: a file that changed since fails it.
pub(super) fn pack(home: &Path, profile: &str, local: &Local, dest: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| format!("Could not pack the saves: {e}");
    let mut zip = ZipBuilder::create(dest).map_err(io)?;
    let mut write = || -> Result<(), String> {
        failpoint::check("sync pack", "zip").map_err(io)?;
        // Each part has an entry of its own: an archive without one is refused.
        for part in PARTS {
            zip.add_empty_dir(&format!("{profile}/{part}")).map_err(io)?;
        }
        for rel in local.empty.iter().filter(|e| !PARTS.contains(&e.as_str())) {
            zip.add_empty_dir(&format!("{profile}/{rel}")).map_err(io)?;
        }
        for (rel, hash) in &local.files {
            let bytes = fs::read(home.join(rel)).map_err(io)?;
            if download::hex(&Sha256::digest(&bytes)) != *hash {
                return Err(format!("{rel} changed while it was read. Close the game and try again."));
            }
            zip.add_bytes(&format!("{profile}/{rel}"), &bytes).map_err(io)?;
        }
        Ok(())
    };
    match write() {
        Ok(()) => zip.finish().map(|_| ()).map_err(io),
        Err(e) => {
            zip.abandon();
            Err(e)
        }
    }
}

// ------------------------------------------------------------------ a sync

/// What the player picks when two sets of saves went on apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Here,
    /// The upload with this id.
    There(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The launcher was opened: what an earlier run could not send is sent.
    Start,
    /// PLAY was pressed: newer saves are brought in, nothing is sent.
    BeforePlay,
    AfterPlay,
    /// "Sync now".
    Asked,
    /// The player answered this question.
    Answer(Question, Choice),
}

#[derive(Clone, Debug)]
pub struct Job {
    /// The folder the player chose.
    pub folder: PathBuf,
    /// The launcher's own folder.
    pub home: PathBuf,
    /// LARP's data folder, and the game's folder name in it.
    pub data: PathBuf,
    pub profile: String,
    pub backups: PathBuf,
    /// The game's program, to see whether it is open.
    pub larp_exe: PathBuf,
    pub pc_name: String,
    pub phase: Phase,
    pub now: u64,
}

/// One of the versions the player can choose from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    /// `None`: the saves on this PC.
    pub id: Option<String>,
    pub pc_name: String,
    /// When the game last saved (this PC), or when it was sent.
    pub unix: u64,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub why: Why,
    /// This PC's saves first, if it has any.
    pub sides: Vec<Side>,
    /// Of this PC's saves when the question was put.
    hash: Option<String>,
}

impl Question {
    /// A question that no sync put, for a picture of the dialog.
    pub fn sample(why: Why, sides: Vec<Side>) -> Self {
        Self {
            why,
            sides,
            hash: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do, or nothing that this phase does.
    Same,
    /// This PC's saves are in the folder now.
    Sent,
    /// Saves of this PC were brought in, and where the ones from before are.
    Took {
        pc_name: String,
        backup: Option<PathBuf>,
    },
    /// The player chose this PC's saves; the others are in these backups.
    Kept(Vec<PathBuf>),
    /// Newer saves are waiting for the next start of the game.
    Newer { pc_name: String },
    /// This PC has saves that are not sent yet.
    Unsent,
    Ask(Question),
    /// Something in the folder has not fully arrived.
    Arriving(String),
}

#[derive(Debug)]
pub struct Report {
    pub outcome: Result<Outcome, String>,
    /// Went wrong beside it, without harm to any save.
    pub note: Option<String>,
}

/// Lets the window stop a sync that takes too long. A sync that is about to replace
/// the saves takes the gate first; from then on it is not stopped, and the game must
/// not start before it is done. One that was stopped replaces nothing any more.
#[derive(Debug, Default)]
pub struct Gate(AtomicU8);

const TAKEN: u8 = 1;
const SHUT: u8 = 2;
/// Was taken, and the saves on this PC are done with; the sync may still write to its folder.
const PLACED: u8 = 3;

impl Gate {
    fn turn(&self, to: u8) -> bool {
        match self
            .0
            .compare_exchange(0, to, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => true,
            Err(now) => now == to,
        }
    }
    /// `true`: the saves on this PC will not be touched by this sync.
    pub fn stop(&self) -> bool {
        self.turn(SHUT)
    }
    /// Lets PLAY skip a remote upload once the local replacement finished.
    /// Before placement it has the same exclusion as stop; TAKEN cannot be cancelled.
    pub(crate) fn let_play(&self) -> bool {
        // Acquire the worker's published PLACED state before PLAY reads the saves.
        // Release SHUT so a worker still writing to the sync folder sees the stop.
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| match state {
                0 | PLACED | SHUT => Some(SHUT),
                _ => None,
            })
            .is_ok()
    }
    pub(crate) fn take(&self) -> bool {
        self.turn(TAKEN)
    }
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst) == SHUT
    }
    /// Whether the saves on this PC are being replaced at this moment. Only that must not
    /// be cut short: an upload that was is settled by a later sync.
    pub fn replacing(&self) -> bool {
        self.0.load(Ordering::SeqCst) == TAKEN
    }
    /// The replacement is over, whether it worked or not.
    pub(crate) fn placed(&self) {
        let _ = self
            .0
            .compare_exchange(TAKEN, PLACED, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Whether a program with the file name of LARP's runs, from the folder of processes
/// Linux shows (`/proc`). Under Wine its command line names the `.exe`.
pub fn runs_in(proc: &Path) -> bool {
    fs::read_dir(proc)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .any(|e| {
            fs::read(e.path().join("cmdline")).is_ok_and(|line| {
                line.split(|b| *b == 0).any(|arg| {
                    let arg = String::from_utf8_lossy(arg);
                    arg.rsplit(['/', '\\'])
                        .next()
                        .is_some_and(|name| name.eq_ignore_ascii_case("larp.exe"))
                })
            })
        })
}

pub(super) fn game_open(exe: &Path) -> bool {
    gamesettings::in_use(exe) || (cfg!(target_os = "linux") && runs_in(Path::new("/proc")))
}

/// Does what `job` asks for. Slow (it reads and writes the sync folder): never on the
/// UI thread.
pub fn run(job: &Job, gate: &Gate) -> Report {
    let mut sync = match Sync::open(job, gate) {
        Ok(sync) => sync,
        Err(e) => {
            return Report {
                outcome: Err(e),
                note: None,
            };
        }
    };
    let outcome = sync.go();
    let _ = fs::remove_dir_all(&sync.work);
    Report {
        outcome,
        note: sync.note.take(),
    }
}

fn lock_error(error: fs::TryLockError) -> String {
    match error {
        fs::TryLockError::WouldBlock => {
            "Another launcher window is syncing the saves. Try again in a moment.".into()
        }
        fs::TryLockError::Error(error) => format!("Could not lock save sync: {error}"),
    }
}

/// The lock of the sync, given back when dropped. On Linux closing the file is
/// not enough: a program started at that moment holds a copy of it for an
/// instant, and with it the lock, so the next sync would find it taken.
struct Turn(fs::File);

impl Turn {
    fn take(home: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(home.join("save-sync.lock"))
            .map_err(|e| format!("Could not write the launcher's own folder: {e}"))?;
        file.try_lock().map_err(lock_error)?;
        Ok(Self(file))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // (Where this fails, closing the file gives it back.)
        let _ = self.0.unlock();
    }
}

struct Sync<'a> {
    job: &'a Job,
    gate: &'a Gate,
    store: Store,
    state: State,
    /// The profile folder, and how it is written in the state.
    home: PathBuf,
    /// For archives on their way.
    work: PathBuf,
    note: Option<String>,
    /// Held while a sync runs: another launcher on this PC waits its turn.
    _turn: Turn,
}

impl<'a> Sync<'a> {
    fn open(job: &'a Job, gate: &'a Gate) -> Result<Self, String> {
        let own = |e: std::io::Error| format!("Could not write the launcher's own folder: {e}");
        fs::create_dir_all(&job.home).map_err(own)?;
        let turn = Turn::take(&job.home)?;
        let loaded = load_own::<State>(&state_file(&job.home), "record of the last save sync");
        if !loaded.may_write {
            return Err(loaded.problem.unwrap_or_default());
        }
        let mut state = loaded.value;
        if state.pc_id.is_empty() {
            state.pc_id = unique("pc");
        }
        let work = job.home.join("save-sync-work");
        let _ = fs::remove_dir_all(&work);
        Ok(Self {
            store: Store::at(&job.folder, &job.profile),
            home: job.data.join(&job.profile),
            work,
            note: loaded.problem,
            state,
            job,
            gate,
            _turn: turn,
        })
    }

    fn kept(&mut self) -> &mut Kept {
        self.state
            .profiles
            .entry(self.job.profile.clone())
            .or_default()
    }
    fn save_state(&self) -> Result<(), String> {
        failpoint::check("sync state", "save")
            .and_then(|_| write_json(&state_file(&self.job.home), &self.state))
            .map_err(|e| format!("The launcher could not note the state of the save sync: {e}"))
    }
    fn folder_text(&self) -> String {
        self.home.to_string_lossy().into_owned()
    }
    /// The last sync, if it was about the saves in this very folder. A new Larp folder
    /// with a new game in it is not what was synced before.
    fn base(&self) -> Option<&Base> {
        self.state
            .profiles
            .get(&self.job.profile)?
            .base
            .as_ref()
            .filter(|b| b.folder == self.folder_text())
    }
    fn is_mine(&self, record: &Record) -> bool {
        record.pc_id == self.state.pc_id
    }
    fn went_back(&self, local: Option<&Local>) -> bool {
        match (self.base(), local) {
            (Some(b), Some(l)) => decide::went_back(&b.versions, &l.versions),
            _ => false,
        }
    }

    fn wait_for_the_game(&self) -> Result<(), String> {
        let limit = if self.job.phase == Phase::AfterPlay {
            CLOSING
        } else {
            Duration::ZERO
        };
        let since = Instant::now();
        while game_open(&self.job.larp_exe) {
            if self.gate.stopped() {
                return Err(STOPPED.into());
            }
            if since.elapsed() >= limit {
                return Err(GAME_OPEN.into());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }

    fn go(&mut self) -> Result<Outcome, String> {
        self.wait_for_the_game()?;
        // Half of one version and half of another must not reach the other PC.
        if saves::unfinished(&self.job.data, &self.job.backups).is_some() {
            return Err(UNFINISHED.into());
        }
        let mut look = self.store.look()?;
        // Snapshots among the saves would be saves themselves the next time.
        if let (Ok(folder), Ok(home)) = (
            fs::canonicalize(&self.job.folder),
            fs::canonicalize(&self.home),
        ) {
            if folder.starts_with(home) {
                return Err("The sync folder is inside the folder with the saves. Choose one that your cloud program, a network share or a USB stick provides.".into());
            }
        }
        self.settle_pending(&mut look)?;
        let local = scan(&self.home)?;
        let decision = decide::decide(
            Here {
                hash: local.as_ref().map(|l| l.hash.as_str()),
                base: self.base(),
                went_back: self.went_back(local.as_ref()),
            },
            &look.records,
        );
        if self.gate.stopped() {
            return Err(STOPPED.into());
        }
        // Starting the game now would leave newer saves behind without a word.
        if self.job.phase == Phase::BeforePlay {
            if let Some(unread) = look.unread.first() {
                return Ok(Outcome::Arriving(unread.why.clone()));
            }
        }
        let outcome = match decision {
            Decision::Nothing => {
                self.still_the_same();
                Outcome::Same
            }
            Decision::Same(ids) => {
                let local = local.as_ref().expect("saves that are the same as others");
                self.adopt(&look.records, &ids, local);
                self.save_state()?;
                Outcome::Same
            }
            Decision::Upload if self.job.phase == Phase::BeforePlay => Outcome::Unsent,
            Decision::Upload => {
                let local = local.as_ref().expect("saves to send");
                self.publish(&look.records, &[], local)?;
                Outcome::Sent
            }
            Decision::BringIn(ids) => {
                let record = look.records[&ids[0]].clone();
                if self.job.phase == Phase::Start {
                    return Ok(Outcome::Newer {
                        pc_name: record.pc_name,
                    });
                }
                let zip = match self.fetch(&record) {
                    Ok(zip) => zip,
                    Err(why) => return Ok(Outcome::Arriving(why)),
                };
                let backup = self.bring_in(&look.records, &record, &zip, &ids)?;
                Outcome::Took {
                    pc_name: record.pc_name,
                    backup,
                }
            }
            Decision::Ask(why, ids) => {
                let question = self.question(why, &look.records, &ids, local.as_ref());
                if let Phase::Answer(asked, choice) = &self.job.phase {
                    if asked.same_as(&question) {
                        let choice = choice.clone();
                        return self.settle(&look.records, &ids, local.as_ref(), &choice);
                    }
                }
                self.send_beside(&look.records, why, local.as_ref())?;
                Outcome::Ask(question)
            }
        };
        if let (Some(unread), Outcome::Same | Outcome::Sent) = (look.unread.first(), &outcome) {
            return Ok(Outcome::Arriving(unread.why.clone()));
        }
        Ok(outcome)
    }

    /// An upload that was cut short: it counts when its record made it to the folder,
    /// and what is left of it is removed when not.
    fn settle_pending(&mut self, look: &mut Look) -> Result<(), String> {
        let Some(pending) = self.kept().pending.clone() else {
            return Ok(());
        };
        if look.records.contains_key(&pending.id) {
            self.kept().base = Some(pending);
        } else {
            self.store.remove_unfinished(&pending.id);
            look.unread.retain(|u| u.id != pending.id);
        }
        self.kept().pending = None;
        self.save_state()
    }

    /// Notes that both sides were found the same.
    fn still_the_same(&mut self) {
        let now = self.job.now;
        if let Some(last) = &mut self.kept().last {
            last.unix = now;
        }
        // Only a time for the page: not worth a message when it cannot be written.
        let _ = self.save_state();
    }

    /// Makes `ids` this PC's last sync: the first one is what the saves here are now.
    fn adopt(&mut self, records: &BTreeMap<String, Record>, ids: &[String], local: &Local) {
        let settled: Vec<&Record> = ids.iter().filter_map(|id| records.get(id)).collect();
        let Some(now) = settled.first().copied() else {
            return;
        };
        let mut history = decide::history_after(self.base(), &settled);
        history.retain(|p| p.id != now.id);
        let base = Base {
            id: now.id.clone(),
            hash: now.hash.clone(),
            number: settled.iter().map(|r| r.number).max().unwrap_or(0),
            history,
            versions: local.versions.clone(),
            folder: self.folder_text(),
        };
        let last = Last {
            unix: self.job.now,
            pc_name: now.pc_name.clone(),
            this_pc: self.is_mine(now),
        };
        let kept = self.kept();
        kept.base = Some(base);
        kept.last = Some(last);
    }

    fn fetch(&self, record: &Record) -> Result<PathBuf, String> {
        let to = self.work.join(format!("{}.zip", record.id));
        self.store.fetch(record, &to).map(|_| to).map_err(|why| {
            format!(
                "the saves {} sent on {}: {why}",
                shown_name(&record.pc_name),
                timefmt::date_time(record.made_unix)
            )
        })
    }

    /// Replaces the saves here by those of `record`, whose archive `zip` was checked.
    /// All of `ids` count as settled by it.
    fn bring_in(
        &mut self,
        records: &BTreeMap<String, Record>,
        record: &Record,
        zip: &Path,
        ids: &[String],
    ) -> Result<Option<PathBuf>, String> {
        // When the state cannot be written, better to find out before than after.
        self.save_state()?;
        let staged: RefCell<Option<Local>> = RefCell::new(None);
        let ready = |stage: &Path| -> Result<(), String> {
            let damaged = "The snapshot in the sync folder is damaged. Nothing was changed.";
            if saves::profiles(stage) != [self.job.profile.clone()] {
                return Err(damaged.into());
            }
            let new = stage.join(&self.job.profile);
            for rel in &record.empty {
                let rel = ziputil::safe_entry_path(rel, Some(PathBuf::from(rel)))?;
                fs::create_dir_all(new.join(rel)).map_err(|e| format!("Could not unpack: {e}"))?;
            }
            let local = scan(&new)?.ok_or(damaged)?;
            if local.hash != record.hash {
                return Err(damaged.into());
            }
            // The folders from before are deleted right after the swap, so the new files
            // must be on the disk by then and not only in memory.
            for (rel, _) in &local.files {
                fs::OpenOptions::new()
                    .write(true)
                    .open(new.join(rel))
                    .and_then(|file| file.sync_all())
                    .map_err(|e| format!("Could not unpack: {e}"))?;
            }
            let mine = self.home.join("storage/settings/settings.xml");
            match fs::symlink_metadata(&mine) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    let target = new.join("storage/settings/settings.xml");
                    let parent = target.parent().expect("settings path has a parent");
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Could not keep this PC's settings: {e}"))?;
                    fs::copy(&mine, &target)
                        .map_err(|e| format!("Could not keep this PC's settings: {e}"))?;
                }
                Ok(_) => {
                    return Err(format!("{} is a link or not a file.", mine.display()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Could not read {}: {e}", mine.display())),
            }
            if game_open(&self.job.larp_exe) {
                return Err(GAME_OPEN.into());
            }
            // From here on the window waits for this to finish.
            if !self.gate.take() {
                return Err(STOPPED.into());
            }
            *staged.borrow_mut() = Some(local);
            Ok(())
        };
        fs::create_dir_all(&self.job.data)
            .map_err(|e| format!("Could not make {}: {e}", self.job.data.display()))?;
        let backup = saves::replace_from(
            zip,
            &self.job.data,
            &self.job.backups,
            "before-sync",
            self.job.now,
            &ready,
        )
        .inspect_err(|_| self.gate.placed())?;
        let local = staged.into_inner().expect("the saves were looked at");
        self.adopt(records, ids, &local);
        // What the player did not choose is kept for good.
        if let (Some(path), false) = (&backup, matches!(self.job.phase, Phase::Answer(..))) {
            self.note_backup(path);
        }
        // The saves are in place. Without the note the next sync finds that they are
        // those of the upload and catches up.
        if let Err(e) = self.save_state() {
            self.note = Some(e);
        }
        self.gate.placed();
        Ok(backup)
    }

    /// Remembers a backup that a sync made without being asked, and removes the oldest
    /// of those. Backups the player made, and those of a choice, are never removed.
    fn note_backup(&mut self, path: &Path) {
        let dir = self.job.backups.clone();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        let kept = self.kept();
        kept.backups.push(name);
        let over = kept.backups.len().saturating_sub(KEEP_BACKUPS);
        for old in kept.backups.drain(..over) {
            let own = old.starts_with("saves-") && !old.contains(['/', '\\', ':']);
            if own {
                let _ = fs::remove_file(dir.join(old));
            }
        }
    }

    /// Sends `local` as the upload that comes after the last sync and `settled`.
    fn publish(
        &mut self,
        records: &BTreeMap<String, Record>,
        settled: &[&Record],
        local: &Local,
    ) -> Result<(), String> {
        let zip = self.work.join("out.zip");
        fs::create_dir_all(&self.work).map_err(|e| format!("Could not pack the saves: {e}"))?;
        pack(&self.home, &self.job.profile, local, &zip)?;
        let zip_io = |e: std::io::Error| format!("Could not pack the saves: {e}");
        let base = self.base().cloned();
        let mut follows: Vec<String> = base.iter().map(|b| b.id.clone()).collect();
        // Uploads that this PC took into account and that nothing came after yet.
        let known: Vec<&Record> = decide::heads(records)
            .into_iter()
            .filter(|r| base.as_ref().is_some_and(|b| b.knows(&r.id)))
            .collect();
        let settled: Vec<&Record> = settled.iter().copied().chain(known).collect();
        for r in &settled {
            if !follows.contains(&r.id) {
                follows.push(r.id.clone());
            }
        }
        let number = settled
            .iter()
            .map(|r| r.number)
            .chain(base.iter().map(|b| b.number))
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let record = Record {
            format: store::FORMAT,
            id: format!(
                "{}-{}",
                timefmt::stamp(self.job.now),
                unique(&self.state.pc_id)
            ),
            profile: self.job.profile.clone(),
            hash: local.hash.clone(),
            follows,
            history: decide::history_after(base.as_ref(), &settled),
            number,
            pc_id: self.state.pc_id.clone(),
            pc_name: store::clean_name(&self.job.pc_name),
            made_unix: self.job.now,
            files: local.files.len(),
            bytes: local.bytes,
            zip_bytes: fs::metadata(&zip).map_err(zip_io)?.len(),
            zip_sha256: download::sha256_file(&zip).map_err(zip_io)?,
            empty: local.empty.clone(),
        };
        let new_base = Base {
            id: record.id.clone(),
            hash: record.hash.clone(),
            number,
            history: record.history.clone(),
            versions: local.versions.clone(),
            folder: self.folder_text(),
        };
        self.kept().pending = Some(new_base.clone());
        self.save_state()?;
        let sent = self.store.put(&record, &zip, &|| self.gate.stopped());
        self.kept().pending = None;
        if let Err(e) = sent {
            let _ = self.save_state();
            return Err(if self.gate.stopped() { STOPPED.into() } else { e });
        }
        let last = Last {
            unix: self.job.now,
            pc_name: record.pc_name.clone(),
            this_pc: true,
        };
        let kept = self.kept();
        kept.base = Some(new_base);
        kept.last = Some(last);
        // On disk the upload is still noted as begun, and its record is in the folder:
        // the next sync settles it.
        if let Err(e) = self.save_state() {
            self.note = Some(e);
        }
        self.store.clean_up(records, &record);
        Ok(())
    }

    /// While the player has not chosen, this PC's saves are still sent, beside the
    /// others: the other PC can then show both, and there is a second copy of them.
    fn send_beside(
        &mut self,
        records: &BTreeMap<String, Record>,
        why: Why,
        local: Option<&Local>,
    ) -> Result<(), String> {
        let Some(local) = local else { return Ok(()) };
        let sent = self.base().is_some_and(|b| b.hash == local.hash)
            || decide::heads(records).iter().any(|r| r.hash == local.hash);
        if self.job.phase == Phase::BeforePlay || why == Why::Back || sent {
            return Ok(());
        }
        self.publish(records, &[], local)
    }

    fn question(
        &self,
        why: Why,
        records: &BTreeMap<String, Record>,
        ids: &[String],
        local: Option<&Local>,
    ) -> Question {
        let here = local.map(|l| Side {
            id: None,
            pc_name: store::clean_name(&self.job.pc_name),
            unix: l.newest_unix,
            files: l.files.len(),
            bytes: l.bytes,
        });
        let there = ids.iter().filter_map(|id| records.get(id)).map(|r| Side {
            id: Some(r.id.clone()),
            pc_name: shown_name(&r.pc_name).to_owned(),
            unix: r.made_unix,
            files: r.files,
            bytes: r.bytes,
        });
        Question {
            why,
            sides: here.into_iter().chain(there).collect(),
            hash: local.map(|l| l.hash.clone()),
        }
    }

    /// Carries out the player's choice. Every version that was not chosen is in the
    /// backups before anything else happens.
    fn settle(
        &mut self,
        records: &BTreeMap<String, Record>,
        ids: &[String],
        local: Option<&Local>,
        choice: &Choice,
    ) -> Result<Outcome, String> {
        let chosen = match choice {
            Choice::Here => None,
            Choice::There(id) if ids.contains(id) => records.get(id),
            Choice::There(_) => return Err("These saves are not in the sync folder any more.".into()),
        };
        let not_yet = |why: String| {
            format!("Nothing was changed, because not everything has arrived yet: {why}. Try again in a moment.")
        };
        let mut chosen_zip = None;
        let mut others = Vec::new();
        for id in ids {
            let record = &records[id];
            let zip = self.fetch(record).map_err(not_yet)?;
            if chosen.is_some_and(|c| c.id == *id) {
                chosen_zip = Some(zip);
            } else {
                others.push((record, zip));
            }
        }
        let mut backups = Vec::new();
        for (record, zip) in &others {
            let label = format!("from-{}", record.pc_name);
            let dest = saves::free_name(&self.job.backups, &label, self.job.now);
            let tmp = dest.with_extension("zip.tmp");
            fs::create_dir_all(&self.job.backups)
                .and_then(|_| failpoint::check("sync keep", "zip"))
                .and_then(|_| {
                    let mut to = fs::File::create(&tmp)?;
                    std::io::copy(&mut fs::File::open(zip)?, &mut to)?;
                    to.sync_all()
                })
                .and_then(|_| fs::rename(&tmp, &dest))
                .map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    format!("Nothing was changed, because the other saves could not be backed up: {e}")
                })?;
            backups.push(dest);
        }
        match (chosen, chosen_zip) {
            (Some(record), Some(zip)) => {
                let record = record.clone();
                let mut order = vec![record.id.clone()];
                order.extend(ids.iter().filter(|id| **id != record.id).cloned());
                let backup = self.bring_in(records, &record, &zip, &order)?;
                // A choice between uploads is written down, so no other PC is asked again.
                // When that fails the next sync does it: the saves are in place already.
                if decide::heads(records).iter().any(|r| r.id != record.id) {
                    let written = scan(&self.home).and_then(|local| match local {
                        Some(local) => self.publish(records, &[], &local),
                        None => Ok(()),
                    });
                    if let Err(e) = written {
                        self.note = Some(e);
                    }
                }
                Ok(Outcome::Took {
                    pc_name: record.pc_name,
                    backup,
                })
            }
            _ => {
                let local = local.ok_or("There are no saves on this PC to keep.")?;
                let settled: Vec<&Record> = ids.iter().filter_map(|id| records.get(id)).collect();
                self.publish(records, &settled, local)?;
                Ok(Outcome::Kept(backups))
            }
        }
    }
}

impl Question {
    /// Whether nothing the player saw has changed since: the same versions there and
    /// the same saves here.
    fn same_as(&self, now: &Question) -> bool {
        let ids = |q: &Question| q.sides.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        self.hash == now.hash && ids(self) == ids(now)
    }
}

fn shown_name(name: &str) -> &str {
    if name.is_empty() { "another PC" } else { name }
}

#[cfg(test)]
mod tests;
