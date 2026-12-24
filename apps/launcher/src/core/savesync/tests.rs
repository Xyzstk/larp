// SPDX-License-Identifier: GPL-3.0-or-later
//! Two PCs and a folder between them. `Shared` is one folder both see at once (a
//! network share); `carry` moves files between two folders as a cloud program does,
//! in any order and in pieces.

use super::store::{KEEP, STORE};
use super::*;
use crate::core::ziputil::temp_dir;
use std::sync::atomic::AtomicU64;

const PROFILE: &str = "0A1B2C3D";
/// Every job gets a later time; nothing may depend on it but names and what is shown.
static CLOCK: AtomicU64 = AtomicU64::new(1_797_225_583);

struct Pc {
    top: PathBuf,
    folder: PathBuf,
    name: &'static str,
}

impl Pc {
    fn new(dir: &Path, folder: &Path, name: &'static str) -> Self {
        let top = dir.join(name);
        fs::create_dir_all(&top).unwrap();
        fs::create_dir_all(folder).unwrap();
        Self {
            top,
            folder: folder.to_owned(),
            name,
        }
    }
    fn home(&self) -> PathBuf {
        self.top.join("data").join(PROFILE)
    }
    fn backups(&self) -> PathBuf {
        self.top.join("backups")
    }
    fn job(&self, phase: Phase) -> Job {
        Job {
            folder: self.folder.clone(),
            home: self.top.join("launcher"),
            data: self.top.join("data"),
            profile: PROFILE.into(),
            backups: self.backups(),
            larp_exe: self.top.join("larp.exe"),
            pc_name: self.name.into(),
            phase,
            now: CLOCK.fetch_add(60, Ordering::Relaxed),
        }
    }
    fn report(&self, phase: Phase) -> Report {
        run(&self.job(phase), &Gate::default())
    }
    fn sync(&self, phase: Phase) -> Outcome {
        let report = self.report(phase);
        assert_eq!(report.note, None);
        report.outcome.unwrap()
    }
    /// A session: the game writes the save `slot` as its next version, as LARP does.
    fn play(&self, slot: &str, text: &str) {
        let save = self.home().join("saves/user").join(slot);
        let old = fs::read_dir(&save)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?[1..].parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let _ = fs::remove_dir_all(save.join(format!("v{old}")));
        let new = save.join(format!("v{}", old + 1));
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("0"), text).unwrap();
        let settings = self.home().join("storage/settings");
        fs::create_dir_all(&settings).unwrap();
        fs::write(settings.join("settings.xml"), self.name).unwrap();
        fs::create_dir_all(self.home().join("storage/cloudpers")).unwrap();
        fs::create_dir_all(self.home().join("storage/cloudcache")).unwrap();
        fs::write(self.home().join("storage/cloudcache/big"), self.name).unwrap();
    }
    fn slot(&self, slot: &str) -> String {
        let save = self.home().join("saves/user").join(slot);
        let versions: Vec<PathBuf> = fs::read_dir(&save)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        match versions.as_slice() {
            [] => String::new(),
            [one] => fs::read_to_string(one.join("0")).unwrap(),
            many => panic!("saves were merged: {many:?}"),
        }
    }
    /// The text of `slot` in each backup of this PC, by the backup's name.
    fn in_backups(&self, slot: &str) -> Vec<(String, String)> {
        let mut out: Vec<_> = saves::list(&self.backups())
            .into_iter()
            .map(|b| {
                let to = temp_dir("sync-look");
                saves::restore(&b.path, &to, &to.join("none"), 1).unwrap();
                let there = Pc {
                    top: to.clone(),
                    folder: PathBuf::new(),
                    name: "",
                };
                fs::create_dir_all(to.join("data")).unwrap();
                fs::rename(to.join(PROFILE), there.home()).unwrap();
                let text = there.slot(slot);
                fs::remove_dir_all(to).unwrap();
                (b.name, text)
            })
            .collect();
        out.sort();
        out
    }
    fn question(&self, phase: Phase) -> Question {
        match self.sync(phase) {
            Outcome::Ask(q) => q,
            other => panic!("not asked: {other:?}"),
        }
    }
    fn there(q: &Question) -> Choice {
        Choice::There(
            q.sides
                .iter()
                .find_map(|s| s.id.clone())
                .expect("a version from elsewhere"),
        )
    }
}

fn store_of(folder: &Path) -> PathBuf {
    folder.join(STORE).join(PROFILE)
}
fn names(folder: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(store_of(folder))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}
fn snapshots(folder: &Path) -> usize {
    names(folder).iter().filter(|n| n.ends_with(".json")).count()
}

/// Two PCs that see the same folder.
fn shared(tag: &str) -> (PathBuf, Pc, Pc) {
    let dir = temp_dir(tag);
    let folder = dir.join("shared");
    let (a, b) = (Pc::new(&dir, &folder, "DESK"), Pc::new(&dir, &folder, "LAPTOP"));
    (dir, a, b)
}
/// Two PCs with a folder each, which only `carry` brings together.
fn apart(tag: &str) -> (PathBuf, Pc, Pc) {
    let dir = temp_dir(tag);
    let a = Pc::new(&dir, &dir.join("cloud-a"), "DESK");
    let b = Pc::new(&dir, &dir.join("cloud-b"), "LAPTOP");
    (dir, a, b)
}
/// What a cloud program does with the files whose names pass `which`.
fn carry(from: &Pc, to: &Pc, which: impl Fn(&str) -> bool) {
    fs::create_dir_all(store_of(&to.folder)).unwrap();
    for name in names(&from.folder).iter().filter(|n| which(n)) {
        fs::copy(
            store_of(&from.folder).join(name),
            store_of(&to.folder).join(name),
        )
        .unwrap();
    }
}

#[test]
fn play_here_then_go_on_there_and_back() {
    let (dir, desk, laptop) = shared("sync-relay");
    desk.play("auto", "day one");
    assert_eq!(desk.sync(Phase::BeforePlay), Outcome::Unsent);
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Sent);
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Same, "nothing new to send");
    assert_eq!(snapshots(&desk.folder), 1);

    // The laptop never had the game's saves.
    assert_eq!(
        laptop.sync(Phase::Start),
        Outcome::Newer {
            pc_name: "DESK".into()
        }
    );
    assert_eq!(laptop.slot("auto"), "", "opening the launcher changes no saves");
    assert_eq!(
        laptop.sync(Phase::BeforePlay),
        Outcome::Took {
            pc_name: "DESK".into(),
            backup: None
        }
    );
    assert_eq!(laptop.slot("auto"), "day one");
    assert!(laptop.home().join("storage/cloudpers").is_dir());
    // The description of the display goes to a PC that has none, and stays as it is
    // on one that has; a cache does not travel.
    let xml = |pc: &Pc| fs::read_to_string(pc.home().join("storage/settings/settings.xml")).unwrap();
    assert_eq!(xml(&laptop), "DESK");
    assert!(!laptop.home().join("storage/cloudcache/big").exists());
    laptop.play("auto", "day two");
    assert_eq!(laptop.sync(Phase::AfterPlay), Outcome::Sent);

    let Outcome::Took { pc_name, backup } = desk.sync(Phase::BeforePlay) else {
        panic!("the newer saves were not brought in");
    };
    assert_eq!(pc_name, "LAPTOP");
    assert_eq!(desk.slot("auto"), "day two");
    assert_eq!(xml(&desk), "DESK");
    assert_eq!(desk.sync(Phase::Asked), Outcome::Same, "nothing goes back and forth");
    let backup = backup.expect("a backup of day one");
    assert!(backup.to_string_lossy().ends_with("-before-sync.zip"));
    assert_eq!(desk.in_backups("auto")[0].1, "day one");
    let last = last(&desk.top.join("launcher"), PROFILE).unwrap();
    assert_eq!((last.pc_name.as_str(), last.this_pc), ("LAPTOP", false));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pc_keeps_its_settings_when_the_remote_snapshot_has_none() {
    let (dir, desk, laptop) = shared("sync-settings-missing");
    desk.play("auto", "day one");
    fs::remove_file(desk.home().join("storage/settings/settings.xml")).unwrap();
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Sent);

    let local = laptop.home().join("storage/settings/settings.xml");
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    fs::write(&local, "LAPTOP").unwrap();
    let backup = match laptop.sync(Phase::BeforePlay) {
        Outcome::Took {
            pc_name,
            backup: Some(backup),
        } => {
            assert_eq!(pc_name, "DESK");
            backup
        }
        other => panic!("expected the remote snapshot to be brought in, got {other:?}"),
    };
    assert!(PathBuf::from(backup).is_file());
    assert_eq!(fs::read_to_string(local).unwrap(), "LAPTOP");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn both_played_and_the_player_chooses() {
    for keep_here in [true, false] {
        let (dir, desk, laptop) = shared("sync-both");
        desk.play("auto", "common");
        desk.sync(Phase::AfterPlay);
        laptop.sync(Phase::BeforePlay);
        laptop.play("auto", "laptop");
        assert_eq!(laptop.sync(Phase::AfterPlay), Outcome::Sent);
        desk.play("auto", "desk");

        // PLAY asks and changes nothing.
        let before = names(&desk.folder);
        let q = desk.question(Phase::BeforePlay);
        assert_eq!(q.why, Why::Both);
        let shown: Vec<_> = q.sides.iter().map(|s| (s.pc_name.as_str(), s.id.is_some())).collect();
        assert_eq!(shown, [("DESK", false), ("LAPTOP", true)]);
        assert!(q.sides.iter().all(|s| s.files > 0 && s.bytes > 0 && s.unix > 0));
        assert_eq!((desk.slot("auto").as_str(), names(&desk.folder)), ("desk", before));

        // Played on without choosing: both versions are in the folder.
        desk.play("auto", "desk again");
        let q = desk.question(Phase::AfterPlay);
        assert_eq!(snapshots(&desk.folder), 3);
        assert_eq!(desk.question(Phase::Asked), q, "and it is not sent twice");
        assert_eq!(snapshots(&desk.folder), 3);

        let choice = if keep_here { Choice::Here } else { Pc::there(&q) };
        let done = desk.sync(Phase::Answer(q, choice));
        let (stays, goes) = if keep_here {
            assert!(matches!(done, Outcome::Kept(ref b) if b.len() == 1), "{done:?}");
            ("desk again", "laptop")
        } else {
            assert!(matches!(done, Outcome::Took { .. }), "{done:?}");
            ("laptop", "desk again")
        };
        assert_eq!(desk.slot("auto"), stays);
        assert!(
            desk.in_backups("auto").iter().any(|b| b.1 == goes),
            "what was not chosen can be restored: {:?}",
            desk.in_backups("auto")
        );
        assert_eq!(desk.sync(Phase::BeforePlay), Outcome::Same, "settled");
        // The other PC follows without being asked.
        let there = laptop.sync(Phase::BeforePlay);
        if keep_here {
            assert!(matches!(there, Outcome::Took { .. }), "{there:?}");
        } else {
            assert_eq!(there, Outcome::Same);
        }
        assert_eq!(laptop.slot("auto"), stays);

        // The version not chosen can still be taken back, and is then the newest.
        let backup = saves::list(&desk.backups())
            .into_iter()
            .find(|b| desk.in_backups("auto").iter().any(|(n, t)| *n == b.name && t == goes))
            .unwrap();
        saves::restore(&backup.path, &desk.top.join("data"), &desk.backups(), 5).unwrap();
        assert_eq!(desk.slot("auto"), goes);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_question_that_is_out_of_date_is_put_again() {
    let (dir, desk, laptop) = shared("sync-stale");
    desk.play("auto", "desk");
    desk.sync(Phase::AfterPlay);
    laptop.play("auto", "laptop");
    let q = laptop.question(Phase::BeforePlay);
    assert_eq!(q.why, Why::First, "never synced, and there is something else there");
    // Meanwhile the desk played on.
    desk.play("auto", "desk later");
    desk.sync(Phase::AfterPlay);
    let again = laptop.sync(Phase::Answer(q.clone(), Pc::there(&q)));
    let Outcome::Ask(new) = again else {
        panic!("the answer was about other saves: {again:?}");
    };
    assert_ne!(new, q);
    assert_eq!(laptop.slot("auto"), "laptop");
    // The same when the saves here changed.
    laptop.play("auto", "laptop later");
    assert!(matches!(
        laptop.sync(Phase::Answer(new.clone(), Pc::there(&new))),
        Outcome::Ask(_)
    ));
    let q = laptop.question(Phase::Asked);
    laptop.sync(Phase::Answer(q.clone(), Pc::there(&q)));
    assert_eq!(laptop.slot("auto"), "desk later");
    assert!(laptop.in_backups("auto").iter().any(|b| b.1 == "laptop later"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_snapshot_that_is_still_arriving_is_not_used() {
    let (dir, desk, laptop) = apart("sync-partial");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    carry(&desk, &laptop, |_| true);
    laptop.sync(Phase::BeforePlay);
    desk.play("auto", "two");
    desk.sync(Phase::AfterPlay);
    let waits = |what: &str| {
        let got = laptop.sync(Phase::BeforePlay);
        assert!(matches!(got, Outcome::Arriving(_)), "{what}: {got:?}");
        assert_eq!(laptop.slot("auto"), "one", "{what}");
    };

    // Record first, then the archive in pieces, of the right size but with a hole.
    carry(&desk, &laptop, |n| n.ends_with(".json"));
    waits("the archive is missing");
    let news: Vec<String> = names(&desk.folder)
        .into_iter()
        .filter(|n| !names(&laptop.folder).contains(n))
        .collect();
    assert_eq!(news.len(), 1);
    let (from, to) = (
        store_of(&desk.folder).join(&news[0]),
        store_of(&laptop.folder).join(&news[0]),
    );
    let whole = fs::read(&from).unwrap();
    fs::write(&to, &whole[..whole.len() / 2]).unwrap();
    waits("half of the archive");
    let mut hole = whole.clone();
    hole[40..80].fill(0);
    fs::write(&to, &hole).unwrap();
    waits("an archive with a hole");
    // In the cloud, and the cloud program does not deliver.
    fs::write(&to, &whole).unwrap();
    failpoint::arm(&["sync fetch zip"]);
    waits("not on this disk");
    failpoint::disarm();

    // The archive first, then the record in pieces.
    let record = to.with_extension("json");
    let text = fs::read(&record).unwrap();
    fs::remove_file(&record).unwrap();
    waits("no record yet");
    fs::write(&record, &text[..text.len() / 2]).unwrap();
    waits("half a record");
    fs::write(&record, b"").unwrap();
    waits("an empty record");

    // Playing on meanwhile is allowed. It ends in a question, not in a loss.
    laptop.play("auto", "meanwhile");
    assert!(matches!(laptop.sync(Phase::AfterPlay), Outcome::Arriving(_)));
    fs::write(&record, &text).unwrap();
    let q = laptop.question(Phase::BeforePlay);
    assert_eq!(q.sides.len(), 2);
    assert_eq!(laptop.slot("auto"), "meanwhile");
    // A choice needs every version whole, so that each can be kept.
    fs::write(&to, &whole[..10]).unwrap();
    let refused = laptop.report(Phase::Answer(q.clone(), Choice::Here));
    assert!(refused.outcome.unwrap_err().contains("Nothing was changed"));
    fs::write(&to, &whole).unwrap();
    laptop.sync(Phase::Answer(q.clone(), Choice::Here));
    assert!(laptop.in_backups("auto").iter().any(|b| b.1 == "two"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn conflict_copies_of_a_cloud_program_do_no_harm() {
    let (dir, desk, laptop) = apart("sync-copies");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    carry(&desk, &laptop, |_| true);
    let store = store_of(&laptop.folder);
    for name in names(&laptop.folder) {
        let (stem, ext) = name.rsplit_once('.').unwrap();
        fs::copy(store.join(&name), store.join(format!("{stem}-LAPTOP.{ext}"))).unwrap();
        fs::copy(store.join(&name), store.join(format!("{stem} (1).{ext}"))).unwrap();
        // The file under its own name is the damaged one.
        fs::write(store.join(&name), b"{").unwrap();
    }
    fs::write(store.join("notes.txt"), b"of the player").unwrap();
    let copies = names(&laptop.folder);
    assert!(matches!(laptop.sync(Phase::BeforePlay), Outcome::Took { .. }));
    assert_eq!(laptop.slot("auto"), "one");
    // They stay, also when their snapshot is cleaned up, and do not count as newer.
    for i in 0..KEEP + 3 {
        laptop.play("auto", &format!("later {i}"));
        assert_eq!(laptop.sync(Phase::AfterPlay), Outcome::Sent);
    }
    let now = names(&laptop.folder);
    for name in copies.iter().filter(|n| n.contains("LAPTOP") || n.contains("(1)")) {
        assert!(now.contains(name), "{name} was not ours to delete");
    }
    assert!(now.contains(&"notes.txt".to_owned()));
    assert_eq!(laptop.sync(Phase::BeforePlay), Outcome::Same);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_launchers_writing_at_the_same_time_keep_both() {
    let (dir, desk, laptop) = apart("sync-race");
    desk.play("auto", "common");
    desk.sync(Phase::AfterPlay);
    carry(&desk, &laptop, |_| true);
    laptop.sync(Phase::BeforePlay);
    // Neither sees the upload of the other.
    desk.play("auto", "desk");
    laptop.play("auto", "laptop");
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Sent);
    assert_eq!(laptop.sync(Phase::AfterPlay), Outcome::Sent);
    carry(&desk, &laptop, |_| true);
    carry(&laptop, &desk, |_| true);
    assert_eq!(names(&desk.folder), names(&laptop.folder));
    let (at_desk, at_laptop) = (desk.question(Phase::BeforePlay), laptop.question(Phase::BeforePlay));
    // Both choose, and choose differently: that is one more question, not a loss.
    desk.sync(Phase::Answer(at_desk, Choice::Here));
    laptop.sync(Phase::Answer(at_laptop, Choice::Here));
    carry(&desk, &laptop, |_| true);
    carry(&laptop, &desk, |_| true);
    let q = desk.question(Phase::BeforePlay);
    desk.sync(Phase::Answer(q.clone(), Pc::there(&q)));
    carry(&desk, &laptop, |_| true);
    laptop.sync(Phase::BeforePlay);
    assert_eq!((desk.slot("auto"), laptop.slot("auto")), ("laptop".into(), "laptop".into()));
    assert!(desk.in_backups("auto").iter().any(|b| b.1 == "desk"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn threads_writing_into_one_folder() {
    let (dir, desk, laptop) = shared("sync-threads");
    desk.play("auto", "common");
    desk.sync(Phase::AfterPlay);
    laptop.sync(Phase::BeforePlay);
    desk.play("auto", "desk");
    laptop.play("auto", "laptop");
    std::thread::scope(|s| {
        for pc in [&desk, &laptop] {
            s.spawn(move || pc.report(Phase::AfterPlay).outcome.unwrap());
        }
    });
    assert_eq!(snapshots(&desk.folder), 3);
    assert_eq!(desk.question(Phase::Asked).sides.len(), 2);
    assert_eq!(laptop.question(Phase::Asked).sides.len(), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_upload_that_fails_leaves_the_folder_as_it_was() {
    let (dir, desk, laptop) = shared("sync-full");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    let before = names(&desk.folder);
    desk.play("auto", "two");
    for place in [
        "sync pack zip",
        "sync write zip",
        "sync write zip halfway",
        "sync rename zip",
        "sync write record",
        "sync rename record",
        "sync state save",
        "sync reach folder",
    ] {
        failpoint::arm(&[place]);
        let failed = desk.report(Phase::AfterPlay).outcome;
        failpoint::disarm();
        assert!(failed.is_err(), "{place}");
        assert_eq!(names(&desk.folder), before, "{place}");
        assert_eq!(desk.slot("auto"), "two", "{place}");
    }
    // Trying again works, and the other PC sees one line of saves.
    assert_eq!(desk.sync(Phase::Asked), Outcome::Sent);
    assert!(matches!(laptop.sync(Phase::BeforePlay), Outcome::Took { .. }));
    assert_eq!(laptop.slot("auto"), "two");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_upload_cut_short_by_a_crash_is_settled_later() {
    let (dir, desk, _) = shared("sync-crash");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    let state = state_file(&desk.top.join("launcher"));
    let first = names(&desk.folder);
    let edit = |change: &dyn Fn(&mut Kept)| {
        let mut s: State = super::super::config::read_json(&state).unwrap();
        change(s.profiles.get_mut(PROFILE).unwrap());
        write_json(&state, &s).unwrap();
    };
    // Ended after the archive was in place and before the record was.
    let id = "20261221-140501-00000000deadbeef";
    edit(&|k| {
        k.pending = Some(Base {
            id: id.into(),
            ..k.base.clone().unwrap()
        });
    });
    for name in ["zip", "json.tmp"] {
        fs::write(store_of(&desk.folder).join(format!("save-{id}.{name}")), "x").unwrap();
    }
    assert_eq!(desk.sync(Phase::BeforePlay), Outcome::Same);
    assert_eq!(names(&desk.folder), first, "the rest of it is removed");

    // Ended after the record was in place and before the launcher noted it: the
    // upload counts, and playing on from it is not taken for a second line.
    let old: State = super::super::config::read_json(&state).unwrap();
    let old = old.profiles[PROFILE].base.clone();
    desk.play("auto", "two");
    desk.sync(Phase::AfterPlay);
    edit(&|k| {
        k.pending = k.base.take();
        k.base = old.clone();
    });
    desk.play("auto", "three");
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Sent);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bringing_in_is_all_or_nothing() {
    let (dir, desk, laptop) = shared("sync-swap");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    laptop.sync(Phase::BeforePlay);
    desk.play("auto", "two");
    desk.play("slot", "new");
    desk.sync(Phase::AfterPlay);
    failpoint::arm(&["restore swap 0A1B2C3D/storage"]);
    let gate = Gate::default();
    let failed = run(&laptop.job(Phase::BeforePlay), &gate).outcome;
    failpoint::disarm();
    assert!(!gate.replacing() && !gate.stop(), "it had begun, and is over");
    assert!(failed.unwrap_err().contains("as they were"));
    assert_eq!((laptop.slot("auto").as_str(), laptop.slot("slot").as_str()), ("one", ""));

    // Stopped by the window: nothing is touched, however far it had come.
    let gate = Gate::default();
    assert!(gate.stop() && gate.stop());
    let stopped = run(&laptop.job(Phase::BeforePlay), &gate).outcome;
    assert_eq!(stopped.unwrap_err(), STOPPED);
    assert_eq!(laptop.slot("auto"), "one");
    // And the other way round: once the saves are being replaced it is too late to stop.
    let gate = Gate::default();
    run(&laptop.job(Phase::BeforePlay), &gate).outcome.unwrap();
    assert!(!gate.stop() && !gate.stopped());
    assert!(!gate.replacing(), "and then it is over");
    assert_eq!((laptop.slot("auto").as_str(), laptop.slot("slot").as_str()), ("two", "new"));
    fs::remove_dir_all(dir).unwrap();
}

/// Killed between `saves` and `storage`: the mixed saves are not sent, and once the
/// player went back the newer ones come in as before.
#[test]
fn saves_that_were_half_replaced_are_not_sent() {
    let (dir, desk, laptop) = shared("sync-killed");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    laptop.sync(Phase::BeforePlay);
    desk.play("auto", "two");
    desk.sync(Phase::AfterPlay);
    failpoint::arm(&["kill restore set aside 0A1B2C3D/storage"]);
    let killed = std::panic::catch_unwind(|| laptop.report(Phase::BeforePlay));
    failpoint::disarm();
    assert!(killed.is_err());
    assert_eq!(laptop.slot("auto"), "two", "only `saves` was replaced");

    let sent = names(&laptop.folder);
    for phase in [Phase::Start, Phase::BeforePlay, Phase::AfterPlay, Phase::Asked] {
        assert_eq!(laptop.report(phase).outcome.unwrap_err(), UNFINISHED);
    }
    assert_eq!(names(&laptop.folder), sent);

    let data = laptop.top.join("data");
    assert_eq!(saves::go_back(&data, &laptop.backups(), 5), Ok(false));
    assert_eq!(laptop.slot("auto"), "one");
    assert!(matches!(laptop.sync(Phase::BeforePlay), Outcome::Took { .. }));
    assert_eq!(laptop.slot("auto"), "two");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_folder_that_is_missing_stops_nothing_and_is_not_made() {
    let (dir, desk, _) = shared("sync-missing");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    let away = dir.join("in the drawer");
    fs::rename(&desk.folder, &away).unwrap();
    desk.play("auto", "two");
    for phase in [Phase::BeforePlay, Phase::AfterPlay] {
        let e = desk.report(phase).outcome.unwrap_err();
        assert!(e.contains("is not there"), "{e}");
        assert!(!desk.folder.exists(), "a stick that is out is not replaced by a folder");
    }
    fs::rename(&away, &desk.folder).unwrap();
    assert_eq!(desk.sync(Phase::Start), Outcome::Sent, "sent when it is back");

    // The folder was emptied by somebody: the saves are sent again.
    fs::remove_dir_all(desk.folder.join(STORE)).unwrap();
    assert_eq!(desk.sync(Phase::Asked), Outcome::Sent);
    // The second PC may choose the folder the first one made, or one in it.
    for inner in [desk.folder.join(STORE), store_of(&desk.folder)] {
        let other = Pc::new(&dir, &inner, "OTHER");
        assert!(matches!(other.sync(Phase::BeforePlay), Outcome::Took { .. }));
        fs::remove_dir_all(&other.top).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_new_game_never_replaces_the_synced_saves_by_itself() {
    let (dir, desk, laptop) = shared("sync-anew");
    for i in 0..9 {
        desk.play("auto", &format!("hour {i}"));
        desk.play("player", "x");
    }
    desk.sync(Phase::AfterPlay);

    // The saves are gone from this PC: they come back.
    fs::remove_dir_all(desk.home()).unwrap();
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Took { pc_name: "DESK".into(), backup: None });
    assert_eq!(desk.slot("auto"), "hour 8");

    // Gone, and a new game was started before the launcher looked.
    fs::remove_dir_all(desk.home()).unwrap();
    desk.play("auto", "new game");
    desk.play("player", "x");
    let q = desk.question(Phase::AfterPlay);
    assert_eq!(q.why, Why::Back);
    assert_eq!(snapshots(&desk.folder), 1, "the new game was not sent");
    desk.sync(Phase::Answer(q.clone(), Pc::there(&q)));
    assert_eq!(desk.slot("auto"), "hour 8");
    assert!(desk.in_backups("auto").iter().any(|b| b.1 == "new game"));
    assert_eq!(desk.sync(Phase::AfterPlay), Outcome::Same);

    // Another Larp folder with a new game in it is not what was synced before.
    let elsewhere = Pc {
        top: desk.top.join("second"),
        folder: desk.folder.clone(),
        name: "DESK",
    };
    elsewhere.play("auto", "another new game");
    let mut job = elsewhere.job(Phase::AfterPlay);
    job.home = desk.top.join("launcher");
    let got = run(&job, &Gate::default()).outcome.unwrap();
    assert!(matches!(got, Outcome::Ask(ref q) if q.why == Why::First), "{got:?}");
    assert!(matches!(laptop.sync(Phase::BeforePlay), Outcome::Ask(_)));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saves_without_storage_are_not_sent() {
    let (dir, desk, _) = shared("sync-half");
    desk.play("auto", "one");
    fs::remove_dir_all(desk.home().join("storage")).unwrap();
    let e = desk.report(Phase::AfterPlay).outcome.unwrap_err();
    assert!(e.contains("no storage folder"), "{e}");
    assert_eq!(snapshots(&desk.folder), 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_few_snapshots_and_backups_are_kept() {
    let (dir, desk, laptop) = shared("sync-keep");
    let mine = desk.backups().join("saves-20260101-000000-mine.zip");
    fs::create_dir_all(desk.backups()).unwrap();
    fs::write(&mine, b"the player's own").unwrap();
    for i in 0..KEEP_BACKUPS + 4 {
        for pc in [&desk, &laptop] {
            pc.sync(Phase::BeforePlay);
            pc.play("auto", &format!("{} {i}", pc.name));
            assert_eq!(pc.sync(Phase::AfterPlay), Outcome::Sent);
        }
    }
    assert_eq!(snapshots(&desk.folder), KEEP);
    assert_eq!(names(&desk.folder).len(), KEEP * 2);
    assert_eq!(fs::read_dir(desk.backups()).unwrap().count(), KEEP_BACKUPS + 1);
    assert!(mine.is_file());

    // A PC that was away all the time still fits in, although what it knew is gone.
    let (_, old, _) = shared("sync-keep-old");
    let old = Pc {
        folder: desk.folder.clone(),
        ..old
    };
    old.play("auto", "from long ago");
    // An unsettled version is never cleaned up.
    let q = old.question(Phase::AfterPlay);
    for i in 0..KEEP + 2 {
        laptop.play("auto", &format!("more {i}"));
        laptop.report(Phase::AfterPlay).outcome.unwrap();
    }
    assert_eq!(laptop.question(Phase::Asked).sides.len(), 2);
    assert!(matches!(old.sync(Phase::Answer(q, Choice::Here)), Outcome::Ask(_)));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_damaged_or_hostile_snapshot_changes_nothing() {
    let (dir, desk, laptop) = shared("sync-evil");
    laptop.play("auto", "mine");
    laptop.sync(Phase::AfterPlay);
    let own = names(&laptop.folder);
    desk.sync(Phase::BeforePlay);
    desk.play("auto", "next");
    desk.sync(Phase::AfterPlay);
    let record = names(&desk.folder)
        .into_iter()
        .find(|n| n.ends_with(".json") && !own.contains(n))
        .map(|n| store_of(&desk.folder).join(n))
        .unwrap();
    let good: Record = super::super::config::read_json(&record).unwrap();
    let zip = record.with_extension("zip");
    let send = |entries: &[(&str, &[u8])], change: &dyn Fn(&mut Record)| {
        ziputil::tests::raw_zip(&zip, entries);
        let mut r = good.clone();
        r.zip_bytes = fs::metadata(&zip).unwrap().len();
        r.zip_sha256 = download::sha256_file(&zip).unwrap();
        change(&mut r);
        write_json(&record, &r).unwrap();
        let got = laptop.report(Phase::BeforePlay).outcome;
        assert!(got.is_err(), "{got:?}");
        assert_eq!(laptop.slot("auto"), "mine");
        assert!(!dir.join("out.txt").exists());
    };
    let (slot, cfg) = ("0A1B2C3D/saves/user/auto/v2/0", "0A1B2C3D/storage/x");
    send(&[(slot, b"other"), (cfg, b"x")], &|_| {});
    send(&[(slot, b"x"), (cfg, b"x"), ("0A1B2C3D/../../../out.txt", b"x")], &|_| {});
    send(&[(slot, b"x"), (cfg, b"x"), ("11111111/saves/a", b"x")], &|_| {});
    send(&[("readme.txt", b"x")], &|_| {});
    send(&[(slot, b"x"), (cfg, b"x")], &|r| r.empty = vec!["../../../out.txt".into()]);
    assert!(saves::list(&laptop.backups()).is_empty());

    // Written by a launcher that is newer than this one.
    let text = fs::read_to_string(&record).unwrap().replace("\"format\": 1", "\"format\": 2");
    fs::write(&record, text).unwrap();
    let got = laptop.sync(Phase::BeforePlay);
    assert!(matches!(got, Outcome::Arriving(ref why) if why.contains("newer launcher")), "{got:?}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_record_of_the_last_sync_can_be_lost() {
    let (dir, desk, laptop) = shared("sync-forgot");
    desk.play("auto", "one");
    desk.sync(Phase::AfterPlay);
    laptop.sync(Phase::BeforePlay);
    laptop.play("auto", "two");
    laptop.sync(Phase::AfterPlay);
    let state = state_file(&desk.top.join("launcher"));
    // Held by another program: nothing is synced and nothing is written over it.
    let text = fs::read(&state).unwrap();
    failpoint::arm(&["read save-sync.json"]);
    assert!(desk.report(Phase::BeforePlay).outcome.is_err());
    failpoint::disarm();
    assert_eq!(fs::read(&state).unwrap(), text);
    // Gone: the history in the folder says that these saves are the older ones.
    fs::remove_file(&state).unwrap();
    assert!(matches!(desk.sync(Phase::BeforePlay), Outcome::Took { .. }));
    // Damaged, and played on: that cannot be told any more, so the player is asked.
    fs::write(&state, b"{").unwrap();
    desk.play("auto", "three");
    let report = desk.report(Phase::BeforePlay);
    assert!(report.note.unwrap().contains("could not be understood"));
    assert!(matches!(report.outcome, Ok(Outcome::Ask(_))));
    fs::remove_dir_all(dir).unwrap();
}

/// The copy stands for the one a program started during a sync holds for an instant.
#[test]
fn a_copy_of_the_lock_file_does_not_keep_the_lock() {
    let dir = temp_dir("sync-lock-copy");
    let turn = Turn::take(&dir).unwrap();
    assert!(Turn::take(&dir).is_err(), "taken");
    let copy = turn.0.try_clone().unwrap();
    drop(turn);
    assert!(Turn::take(&dir).is_ok(), "given back though a copy is open");
    drop(copy);
}

#[test]
fn a_second_launcher_window_waits_its_turn() {
    let (dir, desk, _) = shared("sync-lock");
    desk.play("auto", "one");
    let (job, gate) = (desk.job(Phase::Asked), Gate::default());
    let first = Sync::open(&job, &gate).ok().unwrap();
    let e = desk.report(Phase::Asked).outcome.unwrap_err();
    assert!(e.contains("Another launcher window"), "{e}");
    drop(first);
    assert_eq!(desk.sync(Phase::Asked), Outcome::Sent);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_running_game_is_seen_on_linux_too() {
    let proc = temp_dir("sync-proc");
    let process = |pid: &str, line: &[u8]| {
        fs::create_dir_all(proc.join(pid)).unwrap();
        fs::write(proc.join(pid).join("cmdline"), line).unwrap();
    };
    process("1", b"/sbin/init\0");
    process("self", b"Z:\\Larp\\bin\\larp.exe\0");
    process("77", b"/opt/larpcity-launcher\0/games/larp.exe.txt\0");
    assert!(!runs_in(&proc));
    process("4242", b"Z:\\Larp\\bin\\LARP.exe\0run\0");
    assert!(runs_in(&proc));
    assert!(!runs_in(&proc.join("gone")));
    fs::remove_dir_all(proc).unwrap();
}

#[test]
fn versions_are_read_from_the_folders_larp_makes() {
    assert_eq!(
        version_in("saves/0009/id/Auto~ab/v371/0"),
        Some(("saves/0009/id/Auto~ab".into(), 371))
    );
    for none in ["saves/0001/slot.bin", "saves/video/0", "saves/v/0", "storage/v1x/a"] {
        assert_eq!(version_in(none), None, "{none}");
    }
}

#[test]
fn lock_errors_other_than_contention_fail_closed() {
    let error = lock_error(fs::TryLockError::Error(std::io::Error::other(
        "lock unavailable",
    )));
    assert!(error.contains("lock unavailable"));
    assert!(lock_error(fs::TryLockError::WouldBlock).contains("Another launcher window"));
}

/// Puts a link to `real` at `link`. False where this PC lets a program make none.
fn link_to(real: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(real, link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(real, link);
    match made {
        Ok(()) => true,
        // Windows asks for a right most accounts lack: ERROR_PRIVILEGE_NOT_HELD.
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(1314) => false,
        Err(e) => panic!("could not make a link for the test: {e}"),
    }
}

/// The profile's folder, or one of its two parts, is a link to somewhere else.
#[test]
fn a_link_in_place_of_a_folder_is_not_synced() {
    for part in ["", "saves", "storage"] {
        let (dir, desk, _) = shared("sync-link");
        desk.play("auto", "day one");
        let at = if part.is_empty() { desk.home() } else { desk.home().join(part) };
        let real = dir.join("elsewhere");
        fs::rename(&at, &real).unwrap();
        if link_to(&real, &at) {
            let error = desk.report(Phase::AfterPlay).outcome.unwrap_err();
            assert!(error.contains("is a link"), "{part:?}: {error}");
            assert!(real.is_dir(), "{part:?}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
