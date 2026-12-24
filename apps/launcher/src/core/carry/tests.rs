// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::core::ziputil::temp_dir;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::process::Command;

const PROFILE: &str = "0A1B2C3D";
const BLOBS: &str = "blobs-windows-v1-abcd-0001-plain";

fn put(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Every file under `dir` with its bytes, except explicitly expected empty OS guards.
/// In particular no shader, pipeline, user config, other temp file or source entry is
/// hidden. Reading a held Windows guard itself fails with ERROR_LOCK_VIOLATION.
fn tree_except_guards(dir: &Path, guards: &[PathBuf]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_owned()];
    let root = real(dir);
    while let Some(at) = todo.pop() {
        for e in fs::read_dir(&at).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                todo.push(e.path());
            } else {
                let path = e.path();
                let rel = path.strip_prefix(dir).unwrap();
                if !guards.is_empty() && guards.contains(&root.join(rel)) {
                    assert!(e.file_type().unwrap().is_file(), "guard must be a regular file");
                    assert_eq!(e.metadata().unwrap().len(), 0, "guard cannot contain player data");
                    continue;
                }
                out.insert(rel.to_string_lossy().replace('\\', "/"), fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    tree_except_guards(dir, &[])
}

fn player_tree(dir: &Path, to: &CacheAt) -> BTreeMap<String, Vec<u8>> {
    let guards = to.parts().map(|(_, part)| real(part).join(LOCK));
    tree_except_guards(dir, &guards)
}

fn list(keys: std::ops::Range<u32>) -> String {
    keys.map(|k| format!("{k:032x}\n")).collect()
}

/// A Larp folder as unpacked: no cache.
fn larp_folder(dir: &Path, version: &str) {
    put(&dir.join("bin/larp.exe"), "never run");
    put(&dir.join("linux/run.sh"), "never run");
    put(
        &dir.join("BUILD.txt"),
        format!("LarpCity {version} - fixture\r\n"),
    );
}

/// What is carried over, and what beside it must stay behind.
const LEFT_BEHIND: [&str; 9] = [
    "safe-mode.marker",
    "safe-pipelines/drawn-pipelines.txt",
    "images/larp-image-00.dll",
    "dstorage/data.bin",
    "nv-dxcache/x.bin",
    "shaders/notes.txt",
    "shaders/ab/.tmp-12-0",
    "pipelines/warm-bad.txt",
    "pipelines/created-pipelines.1.tmp",
];

fn played(dir: &Path, version: &str, drawn: u32) {
    larp_folder(dir, version);
    let cache = dir.join("cache");
    put(&cache.join("shaders/ab/cdef"), "shader one");
    put(&cache.join("shaders/cd/ef01"), vec![7u8; 3000]);
    let pipelines = cache.join("pipelines");
    put(&pipelines.join(BLOBS).join("0a/bcde"), "blob one");
    put(&pipelines.join(BLOBS).join("0b/bcde"), "blob two");
    put(&pipelines.join("created-pipelines.bin"), "VICPSOS1 old");
    put(&pipelines.join("created-shaders.bin"), "VICPSHD1 old");
    put(&pipelines.join("warm-manifest-v2-00ff.bin"), "VICMAN02");
    put(&pipelines.join(DRAWN), list(0..drawn));
    put(&pipelines.join("quad-pipelines.txt"), list(0..2));
    for rel in LEFT_BEHIND {
        put(&cache.join(rel), "stays behind");
    }
    for rel in ["data/0A1B2C3D/settings.ini", "logs/play.log", "user.env"] {
        put(&dir.join(rel), "# the player's\n");
    }
}

fn user(dir: &Path) -> UserEnv {
    UserEnv::sandbox(&dir.join("home"))
}

fn on(volume: &str, free: u64) -> Option<Drive> {
    Some(Drive { volume: Some(volume.to_owned()), free })
}

fn plenty(_: &Path) -> Option<Drive> {
    on("one", 100 << 30)
}

fn all_clear() -> Result<(), String> {
    Ok(())
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

struct Setup {
    dir: PathBuf,
    old: PathBuf,
    new: PathBuf,
    to: CacheAt,
}

/// An old folder that was played with and a new one beside it.
fn setup(tag: &str) -> Setup {
    let dir = temp_dir(tag);
    let (old, new) = (dir.join("rc2/Larp"), dir.join("rc3/Larp"));
    played(&old, "v1.4-rc.2", 40);
    larp_folder(&new, "v1.4-rc.3");
    let to = CacheAt::of(&new, Os::Windows, &user(&dir), Some(PROFILE));
    Setup { dir, old, new, to }
}

impl Setup {
    fn plan(&self) -> Plan {
        let found = look_in(&self.old, Os::Windows, &user(&self.dir), Some(PROFILE)).unwrap();
        measure(found, self.to.clone(), &plenty).unwrap()
    }
}

fn run(plan: &Plan) -> Result<(), String> {
    copy(plan, &plenty, &all_clear, &|_, _| {}, &no_cancel())
}

#[test]
fn a_new_folder_gets_the_cache_and_nothing_else() {
    let s = setup("carry-new");
    let before = tree(&s.old);
    let found = look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE)).unwrap();
    assert_eq!(found.folder, s.old);
    assert_eq!(found.version.as_deref(), Some("v1.4-rc.2"));
    assert!(!s.new.join("cache").exists(), "looking makes nothing");

    let plan = measure(found, s.to.clone(), &plenty).unwrap();
    assert_eq!((plan.files, plan.pipelines), (7, 40));
    let seen = Cell::new((0, 0));
    copy(&plan, &plenty, &all_clear, &|d, t| seen.set((d, t)), &no_cancel()).unwrap();
    assert_eq!(seen.get(), (plan.bytes, plan.bytes));

    let mut expected = tree(&s.old.join("cache"));
    for rel in LEFT_BEHIND {
        assert!(expected.remove(rel).is_some(), "{rel}");
    }
    assert_eq!(player_tree(&s.new.join("cache"), &s.to), expected);
    assert!(!s.new.join("data").exists() && !s.new.join("logs").exists());
    assert!(!s.new.join("user.env").exists());
    assert_eq!(tree(&s.old), before, "the old folder is as it was");
    // The date is what the game knows a checked entry by.
    let date = |root: &Path| {
        let file = root.join("cache/pipelines").join(BLOBS).join("0a/bcde");
        fs::metadata(file).unwrap().modified().unwrap()
    };
    assert_eq!(date(&s.new), date(&s.old));

    // Nothing is offered any more, and a second time there is nothing to do.
    assert_eq!(
        look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE)),
        None
    );
    assert!(s.plan().is_empty());
}

#[test]
fn a_cache_that_is_there_is_added_to_and_never_replaced() {
    let s = setup("carry-existing");
    let pipelines = s.new.join("cache/pipelines");
    // One short run of the new version, stopped while it wrote a key.
    put(&s.new.join("cache/shaders/ab/cdef"), "newer");
    put(&pipelines.join(BLOBS).join("0a/bcde"), "newer blob");
    put(&pipelines.join("created-pipelines.bin"), "VICPSOS1 of its own");
    put(&pipelines.join(DRAWN), format!("{}00ab", list(38..42)));
    let found = look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE));
    assert!(found.is_some(), "4 known pipelines against 40");
    let plan = s.plan();
    assert_eq!(plan.pipelines, 38);
    run(&plan).unwrap();

    let now = tree(&s.new.join("cache"));
    let text = |rel: &str| String::from_utf8(now[rel].clone()).unwrap();
    assert_eq!(text("shaders/ab/cdef"), "newer");
    assert_eq!(text(&format!("pipelines/{BLOBS}/0a/bcde")), "newer blob");
    assert_eq!(text(&format!("pipelines/{BLOBS}/0b/bcde")), "blob two");
    assert_eq!(text("pipelines/created-pipelines.bin"), "VICPSOS1 of its own");
    assert!(
        !now.contains_key("pipelines/created-shaders.bin"),
        "the two files come together or not at all"
    );
    assert_eq!(
        text("pipelines/drawn-pipelines.txt"),
        format!("{}{}", list(38..42), list(0..38))
    );
    assert_eq!(text("pipelines/quad-pipelines.txt"), list(0..2));

    // One that knows enough is left alone.
    put(&pipelines.join(DRAWN), list(0..10));
    assert_eq!(
        look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE)),
        None
    );
}

#[test]
fn a_cancel_leaves_the_folder_as_it_was() {
    let s = setup("carry-cancel");
    let before = tree(&s.dir);
    let plan = s.plan();
    let cancel = AtomicBool::new(false);
    let halfway = |done: u64, total: u64| {
        if done * 2 > total {
            assert!(s.to.shaders.join(STAGE).is_dir(), "copied beside its place");
            assert!(!s.to.shaders.join("ab").exists(), "nothing in place yet");
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let err = copy(&plan, &plenty, &all_clear, &halfway, &cancel).unwrap_err();
    assert_eq!(err, CANCELLED);
    assert_eq!(player_tree(&s.dir, &s.to), before);
    assert!(!s.to.has_any());
    // What is left of it does not stand in the way of a second try.
    run(&plan).unwrap();
    assert!(s.to.has_any());
}

#[test]
fn shared_shader_and_pipeline_destination_is_locked_once() {
    let mut s = setup("carry-shared-target");
    s.to.pipelines = s.to.shaders.clone();
    let plan = s.plan();
    let refused = Cell::new(0);
    let while_locked = |_, _| {
        assert!(run(&plan).unwrap_err().contains("Another launcher"));
        refused.set(refused.get() + 1);
    };
    copy(&plan, &plenty, &all_clear, &while_locked, &no_cancel()).unwrap();
    assert!(refused.get() > 0);
    assert_eq!(fs::read(s.to.shaders.join("ab/cdef")).unwrap(), b"shader one");
    assert_eq!(fs::read(s.to.pipelines.join(BLOBS).join("0a/bcde")).unwrap(), b"blob one");
    assert!(measure(plan.found, s.to.clone(), &plenty).unwrap().is_empty());
}

#[test]
fn a_second_launcher_leaves_a_copy_that_runs_alone() {
    let s = setup("carry-two");
    let plan = s.plan();
    let refused = Cell::new(0);
    // Asked while the first one is at work: another launcher tries the same.
    let second = |_, _| {
        let before = player_tree(&s.new, &s.to);
        assert!(run(&plan).unwrap_err().contains("Another launcher"));
        look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE));
        assert_eq!(player_tree(&s.new, &s.to), before);
        refused.set(refused.get() + 1);
    };
    copy(&plan, &plenty, &all_clear, &second, &no_cancel()).unwrap();
    assert!(refused.get() > 0);
    assert!(measure(plan.found.clone(), s.to.clone(), &plenty).unwrap().is_empty());
}

#[test]
fn what_a_copy_cut_short_left_is_not_used() {
    let s = setup("carry-power-cut");
    // The PC went off while the second file was written.
    let stage = s.to.shaders.join(STAGE);
    put(&stage.join("ab/cdef"), "shader one");
    put(&stage.join("cd/ef01"), "half");
    put(&stage.join("ee/ffff"), "from another folder");
    assert!(!s.to.has_any(), "it does not count as a cache");
    // The next look removes it; a copy without a look before it does as well.
    look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE)).unwrap();
    assert!(!stage.exists());
    put(&stage.join("ee/ffff"), "from another folder");
    run(&s.plan()).unwrap();
    let now = tree(&s.new.join("cache"));
    assert_eq!(now["shaders/cd/ef01"], vec![7u8; 3000]);
    assert!(now.keys().all(|k| !k.contains(STAGE) && !k.contains("ffff")));
}

#[test]
fn a_failure_while_moving_in_leaves_whole_files_and_can_be_tried_again() {
    let s = setup("carry-move");
    let before = tree(&s.old);
    failpoint::arm(&["carry created-pipelines.bin"]);
    let err = run(&s.plan()).unwrap_err();
    failpoint::disarm();
    assert!(err.contains("try again"), "{err}");
    let source = tree(&s.old.join("cache"));
    let half = player_tree(&s.new.join("cache"), &s.to);
    assert!(half.contains_key("shaders/ab/cdef"));
    assert!(!half.contains_key("pipelines/drawn-pipelines.txt"));
    for (rel, bytes) in &half {
        assert_eq!(Some(bytes), source.get(rel), "{rel}");
    }
    run(&s.plan()).unwrap();
    let now = player_tree(&s.new.join("cache"), &s.to);
    for rel in LEFT_BEHIND.iter().filter(|r| source.contains_key(**r)) {
        assert!(!now.contains_key(*rel), "{rel}");
    }
    assert_eq!(now.len(), source.len() - LEFT_BEHIND.len(), "all of it is there");
    assert_eq!(tree(&s.old), before);
}

#[test]
fn two_folders_on_one_drive_need_room_for_both() {
    const GIB: u64 = 1 << 30;
    let s = setup("carry-one-drive");
    let apart = CacheAt {
        shaders: s.dir.join("a/shaders"),
        pipelines: s.dir.join("b/pipelines"),
    };
    // `a` and `b` are what the system says of the folder of each part.
    let fits = |to: &CacheAt, a: Option<Drive>, b: Option<Drive>| {
        let shaders = to.shaders.clone();
        let room = move |p: &Path| if p == shaders { a.clone() } else { b.clone() };
        enough_room(to, 5 * GIB, 5 * GIB, &room)
    };
    let need = 10 * GIB + SPARE;
    assert!(fits(&apart, on("one", need), on("one", need)).is_ok());
    let err = fits(&apart, on("one", need - 1), on("one", need - 1)).unwrap_err();
    assert!(err.contains("not enough room"), "{err}");
    // Something else wrote between the two answers: still one drive, and the smaller counts.
    assert!(fits(&apart, on("one", 8 * GIB), on("one", 8 * GIB - 4096)).is_err());
    assert!(fits(&apart, on("one", need), on("one", need - 4096)).is_err());
    assert!(fits(&apart, on("one", need - 4096), on("one", need)).is_err());
    // Two drives that happen to have the same room: each holds its own part only.
    assert!(fits(&apart, on("one", 8 * GIB), on("two", 8 * GIB)).is_ok());
    assert!(fits(&apart, on("one", 8 * GIB), on("two", 6 * GIB - 1)).is_err());
    // So do two drives mounted beside each other in one folder.
    let beside = CacheAt {
        shaders: s.dir.join("c/shaders"),
        pipelines: s.dir.join("c/pipelines"),
    };
    assert!(fits(&beside, on("one", 8 * GIB), on("two", 8 * GIB)).is_ok());
    assert!(fits(&beside, on("one", 8 * GIB), on("one", 8 * GIB)).is_err());
    // Where the system does not name the drive, it may be one.
    let unnamed = |free| Some(Drive { volume: None, free });
    assert!(fits(&apart, unnamed(8 * GIB), on("two", 8 * GIB)).is_err());
    assert!(fits(&apart, unnamed(need), unnamed(need)).is_ok());
    // An unreadable sample may also be the same volume; count both needs
    // against any known capacity. Preserve the existing both-unknown case.
    assert!(fits(&apart, None, on("one", 8 * GIB)).is_err());
    assert!(fits(&apart, on("one", 8 * GIB), None).is_err());
    assert!(fits(&apart, None, None).is_ok());
    assert!(fits(&apart, None, on("one", need)).is_ok());
    // An empty part needs no space of its own.
    let a = apart.shaders.clone();
    let room = |p: &Path| unnamed(if p == a { 6 * GIB } else { 0 });
    assert!(enough_room(&apart, 5 * GIB, 0, &room).is_ok());
    // If both identities prove one volume, use the smaller reading even
    // when the second part is empty. The minimum reflects concurrent writes
    // on that volume, not space required by the second part.
    for (shaders, pipelines) in [(5 * GIB, 0), (0, 5 * GIB)] {
        let needed = |p: &Path| (p == a) == (shaders != 0);
        let room = |p: &Path| on("one", if needed(p) { 6 * GIB } else { 6 * GIB - 1 });
        assert!(enough_room(&apart, shaders, pipelines, &room).is_err());
        assert!(enough_room(&apart, shaders, pipelines, &|_| on("one", 6 * GIB)).is_ok());
        let distinct = |p: &Path| {
            on(
                if needed(p) { "destination" } else { "other" },
                if needed(p) { 6 * GIB } else { 0 },
            )
        };
        assert!(enough_room(&apart, shaders, pipelines, &distinct).is_ok());
    }
}

/// With the system's own answers: folders of one drive name the same one, not yet made
/// or behind a link too.
#[test]
fn the_folders_of_one_drive_name_the_same_drive() {
    let s = setup("carry-drive-name");
    let volume = |p: &Path| drive(p).expect("the free space is known").volume;
    let here = volume(&s.dir);
    #[cfg(windows)]
    if std::env::var_os("WINEPREFIX").is_none() {
        assert!(here.is_some(), "native local drive needs a volume ID");
    }
    assert_eq!(volume(&s.dir.join("not/made/yet")), here);
    let (target, link) = (s.dir.join("target"), s.dir.join("link"));
    fs::create_dir_all(&target).unwrap();
    let file = target.join("file");
    fs::write(&file, b"file").unwrap();
    assert!(drive(&file).is_none());
    if link_folder(&target, &link) {
        assert_eq!(volume(&link.join("cache")), here);
        fs::remove_dir_all(&target).unwrap();
        assert!(drive(&link.join("cache")).is_none());
        unlink_folder(&link);
    }
}

#[test]
fn a_drive_without_room_is_refused_before_anything_is_written() {
    let s = setup("carry-room");
    let before = tree(&s.dir);
    let plan = s.plan();
    let bytes = plan.bytes;
    let just_short = move |_: &Path| on("one", bytes + SPARE - 1);
    let err = measure(plan.found.clone(), s.to.clone(), &just_short).unwrap_err();
    assert!(err.contains("not enough room"), "{err}");
    // It filled up while the question was open.
    let err = copy(&plan, &just_short, &all_clear, &|_, _| {}, &no_cancel()).unwrap_err();
    assert!(err.contains("Nothing was copied"), "{err}");
    assert_eq!(player_tree(&s.dir, &s.to), before);
    assert!(!s.to.has_any());
    let enough = move |_: &Path| on("one", bytes + SPARE);
    assert!(measure(plan.found.clone(), s.to.clone(), &enough).is_ok());
    // Where the system does not say, the player is still asked.
    let plan = measure(plan.found, s.to.clone(), &|_| None).unwrap();
    assert_eq!(plan.free, None);
    // The pipelines on a drive of their own are counted there.
    let mut apart = s.to.clone();
    apart.pipelines = s.dir.join("other drive/pipelines");
    let full = apart.pipelines.clone();
    let room = move |p: &Path| if p == full { on("two", 0) } else { on("one", 100 << 30) };
    let err = measure(plan.found, apart, &room).unwrap_err();
    assert!(err.contains("other drive"), "{err}");
    assert!(drive(&s.dir.join("not/made/yet")).is_some_and(|d| d.free > 0));
}

#[test]
fn the_same_cache_is_refused() {
    let s = setup("carry-same");
    let user = user(&s.dir);
    let own = CacheAt::of(&s.old, Os::Windows, &user, Some(PROFILE));
    let before = tree(&s.dir);
    for chosen in ["", "cache", "cache/pipelines", "../../rc2/Larp"] {
        let found = look_in(&s.old.join(chosen), Os::Windows, &user, Some(PROFILE)).unwrap();
        let err = measure(found.clone(), own.clone(), &plenty).unwrap_err();
        assert!(err.contains("uses already"), "{chosen}: {err}");
        let plan = Plan {
            found,
            to: own.clone(),
            files: 1,
            bytes: 1,
            pipelines: 0,
            keys: 0,
            free: None,
        };
        assert_eq!(run(&plan).unwrap_err(), err);
    }
    // One inside the other would copy into itself.
    let inside = CacheAt::in_dir(&s.old.join("cache/shaders/ab"));
    let found = look_in(&s.old, Os::Windows, &user, Some(PROFILE)).unwrap();
    assert!(measure(found, inside, &plenty).is_err());
    assert_eq!(tree(&s.dir), before);
}

#[test]
fn a_game_that_runs_stops_it_at_both_ends() {
    let s = setup("carry-running");
    let before = tree(&s.dir);
    let plan = s.plan();
    let asked = Cell::new(0);
    // Closed at the start, open again when the files are to be moved in.
    let opened = || {
        asked.set(asked.get() + 1);
        if asked.get() > 1 { Err("the game is open".to_owned()) } else { Ok(()) }
    };
    let err = copy(&plan, &plenty, &opened, &|_, _| {}, &no_cancel()).unwrap_err();
    assert_eq!((err.as_str(), asked.get()), ("the game is open", 2));
    assert_eq!(player_tree(&s.dir, &s.to), before);
    assert!(!s.to.has_any());
    assert_eq!(
        plan.programs(&s.new),
        [s.new.join("bin").join("larp.exe"), s.old.join("bin").join("larp.exe")]
    );

    // Linux: by the command lines of the processes.
    let proc_dir = s.dir.join("proc");
    put(&proc_dir.join("12/cmdline"), "bash\0linux/run.sh\0/games/title.exe\0");
    put(&proc_dir.join("self/cmdline"), "Z:\\Larp\\bin\\larp.exe\0");
    assert!(!larp_in_proc(&proc_dir));
    put(&proc_dir.join("34/cmdline"), "Z:\\home\\me\\Larp\\bin\\larp.exe\0run\0");
    assert!(larp_in_proc(&proc_dir));
}

#[test]
fn looks_only_near_and_takes_the_best() {
    let s = setup("carry-near");
    let user = user(&s.dir);
    let look = |known: &[PathBuf]| look_around(&s.new, known, Os::Windows, &user, Some(PROFILE));
    // Too deep to be found, but known to the launcher or chosen by hand.
    let far = s.dir.join("a/b/c/Larp");
    played(&far, "v1.4-rc.1", 200);
    assert_eq!(look(&[]).unwrap().folder, s.old);
    assert_eq!(look(std::slice::from_ref(&far)).unwrap().folder, far);
    let chosen = look_in(far.parent().unwrap(), Os::Windows, &user, None).unwrap();
    assert_eq!(chosen.folder, far, "the folder around it does too");
    // Of two that know about as much, the one played with last.
    let last = s.dir.join("Larp newest");
    played(&last, "v1.4-rc.2b", 30);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    File::options()
        .write(true)
        .open(last.join("cache/pipelines").join(DRAWN))
        .and_then(|f| f.set_modified(later))
        .unwrap();
    assert_eq!(look(&[]).unwrap().folder, last);

    let empty = s.dir.join("empty");
    larp_folder(&empty, "v1");
    for wrong in [empty, s.dir.join("not there")] {
        assert!(look_in(&wrong, Os::Windows, &user, None).is_err());
    }
}

#[test]
fn moved_caches_are_found_where_larp_keeps_them() {
    let dir = temp_dir("carry-moved");
    let root = dir.join("Larp");
    let me = user(&dir);
    larp_folder(&root, "v1");
    let settings = root.join("data").join(PROFILE).join("settings.ini");
    let by_settings = dir.join("by settings");
    put(
        &settings,
        format!("pipeline_cache_dir = {}\n", by_settings.display()),
    );
    let at = |profile| CacheAt::of(&root, Os::Windows, &me, profile);
    assert_eq!(at(Some(PROFILE)).pipelines, by_settings);
    assert_eq!(at(None).pipelines, root.join("cache").join("pipelines"));
    let by_env = dir.join("by env");
    put(
        &root.join("user.env"),
        format!(
            "LARP_PIPELINE_CACHE_DIR={}\r\nLARP_CACHE_DIR={}\r\n",
            by_env.display(),
            dir.join("all").display()
        ),
    );
    assert_eq!(at(Some(PROFILE)).pipelines, by_env, "the variable wins");
    assert_eq!(at(None).shaders, dir.join("all").join("shaders"));
}

#[test]
fn linux_uses_the_same_pipeline_folder_as_the_start_script() {
    let dir = temp_dir("carry-linux-ini");
    let me = user(&dir);
    let config = dir.join("home/.config/larp");
    let at = || CacheAt::of(&dir, Os::Linux, &me, None).pipelines;
    put(&config.join("launch.ini"), "LARP_PIPELINE_CACHE_DIR = Z:\\ignored\n");
    assert_eq!(at(), dir.join("home/.cache/larp/pipelines"));
    put(&config.join("linux.env"), "LARP_PIPELINE_CACHE_DIR=/moved\n");
    assert_eq!(at(), Path::new("/moved"));
    let disabled = me.clone().with("LARP_LINUX_CONFIG", "/dev/null");
    assert_eq!(
        CacheAt::of(&dir, Os::Linux, &disabled, None).pipelines,
        dir.join("home/.cache/larp/pipelines")
    );
    let env = me.with("LARP_PIPELINE_CACHE_DIR", "/also-moved");
    assert_eq!(CacheAt::of(&dir, Os::Linux, &env, None).pipelines, Path::new("/also-moved"));
}

#[test]
fn a_list_can_be_the_only_thing_left_to_bring_over() {
    for name in ["dispatched-pipelines.txt", "quad-pipelines.txt"] {
        let s = setup("carry-list");
        run(&s.plan()).unwrap();
        assert!(s.plan().is_empty());
        put(&s.old.join("cache/pipelines").join(name), list(0..3));
        let plan = s.plan();
        assert!(!plan.is_empty(), "{name}");
        run(&plan).unwrap();
        assert_eq!(fs::read_to_string(s.to.pipelines.join(name)).unwrap(), list(0..3));
        assert!(s.plan().is_empty());
    }
}

#[test]
fn linux_keeps_one_cache_for_all_folders() {
    let dir = temp_dir("carry-linux");
    let (old, new) = (dir.join("old/Larp"), dir.join("new/Larp"));
    larp_folder(&old, "v1.4-rc.2");
    larp_folder(&new, "v1.4-rc.3");
    let me = user(&dir);
    let usual = dir.join("home/.cache/larp");
    put(&usual.join("pipelines").join(DRAWN), list(0..40));
    put(&usual.join("shaders/ab/cdef"), "shader");
    // The new version uses the same cache by itself.
    let at = CacheAt::of(&new, Os::Linux, &me, None);
    assert_eq!(at.shaders, usual.join("shaders"));
    assert_eq!(look_around(&new, &[], Os::Linux, &me, None), None);
    // Moved with a variable: the usual place is the old one then.
    let moved = me.with("LARP_LINUX_CACHE", &dir.join("fast").to_string_lossy());
    let found = look_around(&new, &[], Os::Linux, &moved, None).unwrap();
    assert_eq!(found.folder, usual);
    let to = CacheAt::of(&new, Os::Linux, &moved, None);
    run(&measure(found, to.clone(), &plenty).unwrap()).unwrap();
    assert_eq!(player_tree(&dir.join("fast"), &to), tree(&usual));
    // A cache in the Larp folder itself, as LARP_HOME makes it.
    played(&old, "v1.4-rc.2", 900);
    let found = look_around(&new, &[], Os::Linux, &moved, None).unwrap();
    assert_eq!(found.folder, old);
}

#[test]
fn manually_chosen_cache_folder_keeps_its_game_guard() {
    let s = setup("carry-manual-cache");
    let me = user(&s.dir);
    for chosen in [s.old.join("cache"), s.old.join("cache/pipelines")] {
        let found = look_in(&chosen, Os::Windows, &me, Some(PROFILE)).unwrap();
        assert_eq!(
            found.program,
            Some(s.old.join("bin").join("larp.exe")),
            "the owning executable must remain part of the running-game guard"
        );
    }
}

// The cache lock must not depend on TEMP/TMP/TMPDIR: separate launchers can have
// different temporary folders while still targeting the same destination cache.
#[test]
fn cache_lock_is_shared_across_three_launchers_with_different_temp_dirs() {
    const CHILD_CACHE: &str = "LARP_CARRY_LOCK_TEST_CACHE";
    if let Some(cache) = std::env::var_os(CHILD_CACHE) {
        let cache = PathBuf::from(cache);
        let error = match Held::of(&CacheAt::in_dir(&cache)) {
            Err(error) => error,
            Ok(_held) => panic!("another launcher acquired the cache lock"),
        };
        assert!(
            error.starts_with("Another launcher is copying to this cache."),
            "unexpected lock error: {error}"
        );
        println!("child could not acquire shared cache lock");
        return;
    }

    let root = temp_dir("carry-lock-contenders");
    let cache = root.join("cache");
    let held = Held::of(&CacheAt::in_dir(&cache)).unwrap();
    let test_name = std::thread::current().name().unwrap().to_owned();
    let exe = std::env::current_exe().unwrap();
    let mut children = Vec::new();
    for index in 0..2 {
        let temp = root.join(format!("temp-{index}"));
        fs::create_dir_all(&temp).unwrap();
        children.push(
            Command::new(&exe)
                .arg("--exact")
                .arg(&test_name)
                .arg("--nocapture")
                .env(CHILD_CACHE, &cache)
                .env("TEMP", &temp)
                .env("TMP", &temp)
                .env("TMPDIR", &temp)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    for child in children {
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "child stdout: {stdout}\nchild stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("child could not acquire shared cache lock"),
            "child did not execute the lock assertion: {stdout}"
        );
    }

    drop(held);
    for (_, part) in CacheAt::in_dir(&cache).parts() {
        assert!(part.join(LOCK).is_file(), "the lock file stays: {}", part.display());
    }
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(windows)]
#[test]
fn not_yet_created_destinations_share_the_lock_across_case_spellings() {
    let root = temp_dir("carry-missing-case");
    let a = CacheAt {
        shaders: root.join("Cache/ShADerS"),
        pipelines: root.join("cache/shaders"),
    };
    let b = CacheAt {
        shaders: root.join("cache/SHADERS"),
        pipelines: root.join("CaChe/ShAdErS"),
    };
    assert!(!a.shaders.exists());
    let held = Held::of(&a).unwrap();
    let error = Held::of(&b).err().expect("one owner for every spelling");
    assert!(error.contains("Another launcher"), "{error}");
    drop(held);
    drop(Held::of(&b).unwrap());
    fs::remove_dir_all(root).unwrap();
}

/// A player's cache folder can lie in one they cannot write to.
#[test]
fn the_lock_needs_no_folder_but_the_cache_itself() {
    let root = temp_dir("carry-closed-parent");
    let at = CacheAt { shaders: root.join("closed/shaders"), pipelines: root.join("closed/pipelines") };
    fs::create_dir_all(&at.shaders).unwrap();
    fs::create_dir_all(&at.pipelines).unwrap();
    #[cfg(unix)]
    let open = {
        use std::os::unix::fs::PermissionsExt;
        let closed = root.join("closed");
        let open = fs::metadata(&closed).unwrap().permissions();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o555)).unwrap();
        open
    };
    let held = Held::of(&at);
    #[cfg(unix)]
    fs::set_permissions(root.join("closed"), open).unwrap();
    held.unwrap();
    let files: Vec<_> = tree(&root).into_iter().collect();
    let lock = |part: &str| (format!("closed/{part}/{LOCK}"), Vec::new());
    assert_eq!(files, [lock("pipelines"), lock("shaders")]);
    fs::remove_dir_all(root).unwrap();
}

/// A copy of the open lock files, as a program that is just being started has one on
/// Linux, does not keep the cache locked.
#[test]
fn a_copy_of_the_lock_files_does_not_keep_the_cache() {
    let root = temp_dir("carry-lock-copy");
    let at = CacheAt::in_dir(&root);
    let held = Held::of(&at).unwrap();
    let copies: Vec<_> = held.0.iter().map(|f| f.try_clone().unwrap()).collect();
    assert_eq!(copies.len(), 2);
    assert!(Held::of(&at).is_err(), "held");
    drop(held);
    assert!(Held::of(&at).is_ok(), "given back");
    drop(copies);
    fs::remove_dir_all(root).unwrap();
}

/// A folder for which the player wants no offer is not looked around for, but what a
/// copy from Settings left there when it was cut short is removed all the same.
#[test]
fn a_folder_without_an_offer_is_still_tidied() {
    let s = setup("carry-tidy");
    let before = tree(&s.dir);
    tidy(&s.new, Os::Windows, &user(&s.dir), Some(PROFILE));
    assert_eq!(tree(&s.dir), before, "nothing left: no folder and no lock");
    let stage = s.to.pipelines.join(STAGE);
    put(&stage.join("blobs/0123"), "half");
    tidy(&s.new, Os::Windows, &user(&s.dir), Some(PROFILE));
    assert!(!stage.exists());
    assert!(!s.to.has_any());
}

/// Looking for an older cache at each start leaves a folder without one alone.
#[test]
fn a_look_makes_no_folder_and_no_lock() {
    let s = setup("carry-look");
    let before = tree(&s.dir);
    look_around(&s.new, &[], Os::Windows, &user(&s.dir), Some(PROFILE)).unwrap();
    assert_eq!(tree(&s.dir), before);
    assert!(!s.new.join("cache").exists());
}

/// Makes `link` a link to the folder `target`: a junction on Windows, which needs no
/// rights. False under Wine, which has no `mklink /J`.
fn link_folder(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if std::env::var_os("WINEPREFIX").is_some() {
            eprintln!("skipped under Wine: no junctions");
            return false;
        }
        let command = format!("/C mklink /J \"{}\" \"{}\"", link.display(), target.display());
        let status = Command::new("cmd.exe").raw_arg(&command).status().unwrap();
        assert!(status.success(), "could not create test junction: {status}");
    }
    true
}

/// Takes the link away and leaves what it leads to.
fn unlink_folder(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

#[test]
fn move_in_refuses_to_follow_a_directory_link_in_the_destination() {
    let root = temp_dir("carry-destination-link");
    let stage = root.join("stage");
    let to = root.join("to");
    let outside = root.join("outside");
    put(&stage.join("ab/cdef"), b"cache data");
    fs::create_dir_all(&to).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let link = to.join("ab");
    if !link_folder(&outside, &link) {
        return;
    }

    let result = move_in(&stage, &to);
    assert!(
        !outside.join("cdef").exists(),
        "copy followed a destination link and wrote outside the cache"
    );
    let error = result.unwrap_err();
    assert!(error.to_string().contains("link"), "{error}");
    assert_eq!(fs::read(stage.join("ab/cdef")).unwrap(), b"cache data");

    unlink_folder(&link);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_inside_the_cache_is_refused_before_anything_is_copied() {
    let s = setup("carry-inner-link");
    let plan = s.plan();
    let outside = s.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&s.to.shaders).unwrap();
    let link = s.to.shaders.join("ab");
    if !link_folder(&outside, &link) {
        return;
    }
    let before = player_tree(&s.dir, &s.to);

    // The preview says it, and so does the copy when the link came after the preview.
    let preview = measure(plan.found.clone(), s.to.clone(), &plenty).unwrap_err();
    let copied = Cell::new(false);
    let copy = copy(&plan, &plenty, &all_clear, &|_, _| copied.set(true), &no_cancel()).unwrap_err();
    for err in [preview, copy] {
        assert!(err.contains("is a link") && err.contains("Nothing was copied"), "{err}");
    }
    assert!(!copied.get(), "refused before the first byte");
    assert_eq!(player_tree(&s.dir, &s.to), before);

    // With everything behind the link there already, nothing has to go through it.
    put(&outside.join("cdef"), "shader one");
    run(&s.plan()).unwrap();
    assert!(s.to.shaders.join("cd/ef01").is_file());
    unlink_folder(&link);
    fs::remove_dir_all(&s.dir).unwrap();
}

#[test]
fn a_part_of_the_cache_that_is_a_link_itself_is_copied_to() {
    let s = setup("carry-linked-part");
    let elsewhere = s.dir.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(s.to.shaders.parent().unwrap()).unwrap();
    if !link_folder(&elsewhere, &s.to.shaders) {
        return;
    }
    run(&s.plan()).unwrap();
    assert_eq!(fs::read(elsewhere.join("ab/cdef")).unwrap(), b"shader one");
    unlink_folder(&s.to.shaders);
    fs::remove_dir_all(&s.dir).unwrap();
}
