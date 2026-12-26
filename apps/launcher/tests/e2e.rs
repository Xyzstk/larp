// SPDX-License-Identifier: GPL-3.0-or-later
//! End to end, against a made-up install and a local HTTP server that serves fixture
//! releases: list, download (interrupted and resumed), checksum, install, update that
//! keeps the player's files, rollback, start and stop of a stand-in "game", log
//! report, update notice. No real release server and no real game are involved.

mod common;

use common::{Server, read, scratch};
use larpcity_launcher::core::config::{AppDirs, Config, ConsoleProfile};
use larpcity_launcher::core::gpu::{Adapter, GpuInfo, Vendor};
use larpcity_launcher::core::net::Net;
use larpcity_launcher::core::releases::Flavor;
use larpcity_launcher::core::ziputil::ZipBuilder;
use larpcity_launcher::core::{Os, download, install, larp};
use larpcity_launcher::demo;
use larpcity_launcher::ui::app::{App, NoticeKind, Page};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn nvidia() -> GpuInfo {
    GpuInfo::from_adapters(vec![Adapter {
        name: "Example RTX".into(),
        vendor: Vendor::Nvidia,
        vram: 12 << 30,
        driver: "1.0".into(),
    }])
}

/// The asset-name infix of the build this machine's tests install.
fn infix() -> &'static str {
    match Os::current() {
        Os::Windows => "windows",
        Os::Linux => "linux",
    }
}
fn flavor() -> Flavor {
    match Os::current() {
        Os::Windows => Flavor::Nvidia,
        Os::Linux => Flavor::Linux,
    }
}

/// A release package like LARP's, whose "game" is a script: the X profile prints and
/// ends, the S profile ticks until it is stopped, or for half a minute: a stand-in
/// ends by itself, so that none stays when a test does not get to stop it. It starts
/// its one program at once, and a test stops it only after that wrote something.
/// Ending `cmd` in the middle of a start can leave it hanging in a driver.
fn package(dir: &Path, tag: &str, kind: &str, padding: usize) -> PathBuf {
    let name = format!("larp-{tag}-{}-{kind}.zip", infix());
    let mut zip = ZipBuilder::create(&dir.join(&name)).unwrap();
    let x = "@echo off\r\necho stand-in launcher TAG profile x %*\r\nset /p GD=<\"%~dp0game-dir.txt\"\r\necho game folder: %GD%\r\nexit /b 0\r\n".replace("TAG", tag);
    let s = "@echo off\r\necho stand-in launcher profile s\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 30 127.0.0.1 >\"%~dp0logs\\ticks.txt\"\r\n";
    let sh = "#!/usr/bin/env bash\nroot=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\ncase \" $* \" in *\" series-s \"*)\n  echo \"stand-in launcher profile s\"\n  for i in $(seq 30); do echo tick >> \"$root/logs/ticks.txt\"; sleep 1; done\n;; esac\necho \"stand-in launcher TAG profile x $*\"\necho \"game folder: $(head -n1 \"$root/game-dir.txt\")\"\n".replace("TAG", tag);
    zip.add_bytes(
        "Larp/bin/larp.exe",
        format!("placeholder for {tag}, never run").as_bytes(),
    )
    .unwrap();
    zip.add_bytes("Larp/series-x.cmd", x.as_bytes()).unwrap();
    zip.add_bytes("Larp/series-s.cmd", s.as_bytes()).unwrap();
    zip.add_bytes("Larp/linux/run.sh", sh.as_bytes()).unwrap();
    zip.add_bytes(
        "Larp/BUILD.txt",
        format!("LarpCity {tag} - fixture ({kind})\r\n").as_bytes(),
    )
    .unwrap();
    zip.add_bytes(
        "Larp/options.ini",
        b"frame_rate = 60\r\nstream_budget = default\r\n",
    )
    .unwrap();
    zip.add_bytes("Larp/user.env", b"# packaged example\r\n")
        .unwrap();
    zip.add_bytes("Larp/logs/readme.txt", b"logs go here")
        .unwrap();
    if kind == "FULL" {
        // Incompressible filler so the transfer takes more than one read.
        let mut filler = Vec::with_capacity(padding);
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        while filler.len() < padding {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            filler.extend_from_slice(&state.to_le_bytes());
        }
        zip.add_bytes("Larp/bin/filler.bin", &filler).unwrap();
    }
    if tag.contains("9.1") {
        zip.add_bytes("Larp/bin/new-in-9.1.dll", b"added by the update")
            .unwrap();
    }
    zip.finish().unwrap()
}

/// The launcher under test. What it started is stopped with it, also when a check
/// fails: the launcher itself leaves a game running when it is closed.
struct TestApp(App);
impl std::ops::Deref for TestApp {
    type Target = App;
    fn deref(&self) -> &App {
        &self.0
    }
}
impl std::ops::DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.0
    }
}
impl Drop for TestApp {
    fn drop(&mut self) {
        self.0.stop();
    }
}

fn has_text(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|b| !b.is_empty())
}

struct Fixture {
    server: Server,
    home: PathBuf,
    app: TestApp,
    root: PathBuf,
}

fn release_json(server: &Server, tag: &str, pre: bool, date: &str, names: &[&str]) -> String {
    let assets: Vec<String> = names
        .iter()
        .map(|n| {
            format!(
                "{{\"name\":\"{n}\",\"size\":{},\"browser_download_url\":\"{}\"}}",
                0,
                server.url(&format!("/dl/{tag}/{n}"))
            )
        })
        .collect();
    format!(
        "{{\"tag_name\":\"{tag}\",\"name\":\"LarpCity {tag}\",\"draft\":false,\"prerelease\":{pre},\"published_at\":\"{date}T10:00:00Z\",\"html_url\":\"\",\"assets\":[{}]}}",
        assets.join(",")
    )
}

fn setup(tag: &str) -> Fixture {
    let home = scratch(tag);
    let server = Server::start();
    let files = home.join("served");
    std::fs::create_dir_all(&files).unwrap();
    let mut sums = String::new();
    let mut publish = |release: &str, path: PathBuf, listed: bool, tamper: bool| -> String {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let mut bytes = std::fs::read(&path).unwrap();
        if listed {
            sums.push_str(&format!(
                "{}  {name}\n",
                download::sha256_file(&path).unwrap()
            ));
        }
        if tamper {
            let last = bytes.len() - 1;
            bytes[last] ^= 0xFF; // What is served differs from what the checksum list promises.
        }
        server.route(&format!("/dl/{release}/{name}"), bytes);
        name
    };
    let full_900 = publish(
        "v9.0.0",
        package(&files, "v9.0.0", "FULL", 600_000),
        true,
        false,
    );
    let full_910 = publish(
        "v9.1.0-rc.1",
        package(&files, "v9.1.0-rc.1", "FULL", 600_000),
        true,
        false,
    );
    let upd_910 = publish(
        "v9.1.0-rc.1",
        package(&files, "v9.1.0-rc.1", "UPDATE", 0),
        true,
        false,
    );
    let bad = publish(
        "v9.0.1",
        package(&files, "v9.0.1", "FULL", 50_000),
        true,
        true,
    );
    let unlisted = publish(
        "v9.0.2",
        package(&files, "v9.0.2", "FULL", 50_000),
        false,
        false,
    );
    // A package whose archive tries to write outside the install folder, with a correct checksum.
    let evil_path = files.join(format!("larp-v9.0.3-{}-FULL.zip", infix()));
    let mut evil = ZipBuilder::create(&evil_path).unwrap();
    evil.add_bytes("Larp/bin/larp.exe", b"placeholder").unwrap();
    evil.add_bytes("Larp/linux/run.sh", b"#!/bin/sh\n").unwrap();
    evil.add_bytes("Larp/../../escaped.txt", b"should never be written")
        .unwrap();
    evil.finish().unwrap();
    let evil = publish("v9.0.3", evil_path, true, false);
    for release in ["v9.0.0", "v9.1.0-rc.1", "v9.0.1", "v9.0.2", "v9.0.3"] {
        server.route(&format!("/dl/{release}/SHA256SUMS.txt"), sums.clone());
    }
    let list = format!(
        "[{},{},{},{},{}]",
        release_json(
            &server,
            "v9.1.0-rc.1",
            true,
            "2026-12-10",
            &[&full_910, &upd_910, "SHA256SUMS.txt"]
        ),
        release_json(
            &server,
            "v9.0.3",
            false,
            "2026-12-04",
            &[&evil, "SHA256SUMS.txt"]
        ),
        release_json(
            &server,
            "v9.0.2",
            false,
            "2026-12-03",
            &[&unlisted, "SHA256SUMS.txt"]
        ),
        release_json(
            &server,
            "v9.0.1",
            false,
            "2026-12-02",
            &[&bad, "SHA256SUMS.txt"]
        ),
        release_json(
            &server,
            "v9.0.0",
            false,
            "2026-12-01",
            &[&full_900, "SHA256SUMS.txt"]
        ),
    );
    server.route_json(
        "/api/v1/repos/larpcity/larp/releases?limit=30",
        &list,
        "\"list-1\"",
    );

    // The made-up game folder comes from the demo builder; LARP itself is not installed yet.
    let d = demo::build(&home.join("demo"));
    let dirs = AppDirs {
        root: home.join("launcher-home"),
    };
    let root = home.join("install").join("Larp");
    let cfg = Config {
        game_dir: d.game_dir.to_string_lossy().into_owned(),
        larp_root: root.to_string_lossy().into_owned(),
        sources: vec![server.url("/larpcity/larp")],
        onboarded: true,
        ..Config::default()
    };
    cfg.save(&dirs).unwrap();
    let mut app = App::new(dirs, Net::new(true), nvidia());
    app.dry_open = true;
    app.cfg.auto_save_copies = false; // PLAY starts at once; the copies have tests of their own.
    Fixture {
        server,
        home,
        app: TestApp(app),
        root,
    }
}

fn wait(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    loop {
        app.poll();
        if done(app) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}; notices: {:?}",
            app.notices
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn install(f: &mut Fixture, tag: &str) -> String {
    let release = f
        .app
        .offered()
        .into_iter()
        .find(|r| r.tag == tag)
        .unwrap_or_else(|| panic!("{tag} is not offered"));
    f.app.notices.clear();
    f.app.install(release, flavor(), false);
    wait(&mut f.app, "the install", |a| a.task.is_none());
    f.app
        .notices
        .last()
        .map(|n| n.text.clone())
        .unwrap_or_default()
}

fn last_kind(app: &App) -> NoticeKind {
    app.notices.last().expect("a notice").kind
}

#[test]
fn install_update_rollback_and_play() {
    let mut f = setup("flow");
    assert!(!f.app.larp_installed());
    assert!(
        f.app.can_play().is_err(),
        "nothing to play before LARP is installed"
    );

    // --- the release list, fetched once, then answered from the cache and by 304
    f.app.refresh_releases(false);
    wait(&mut f.app, "the release list", |a| a.releases.is_some());
    assert!(
        f.app.releases_note.starts_with("List updated from"),
        "{}",
        f.app.releases_note
    );
    let tags: Vec<String> = f.app.offered().iter().map(|r| r.tag.clone()).collect();
    assert_eq!(
        tags,
        ["v9.1.0-rc.1", "v9.0.3", "v9.0.2", "v9.0.1", "v9.0.0"],
        "newest first, pre-release included by default"
    );
    f.app.cfg.show_prereleases = false;
    assert!(!f.app.offered().iter().any(|r| r.prerelease));
    f.app.cfg.show_prereleases = true;
    f.app.refresh_releases(false);
    wait(&mut f.app, "the cached list", |a| {
        a.releases_note.starts_with("List from")
    });
    assert_eq!(
        f.server.hits_for("/api/v1/").len(),
        1,
        "a fresh cache means no request at all"
    );
    f.app.refresh_releases(true);
    wait(&mut f.app, "the conditional request", |a| {
        a.releases_note.starts_with("Nothing new")
    });
    let api = f.server.hits_for("/api/v1/");
    assert_eq!(
        (api.len(), api[1].status, api[1].if_none_match.as_deref()),
        (2, 304, Some("\"list-1\""))
    );

    // --- first install: the connection drops part-way, the second try resumes
    f.server.cut_next("v9.0.0-", 200_000);
    let message = install(&mut f, "v9.0.0");
    assert_eq!(last_kind(&f.app), NoticeKind::Error, "{message}");
    assert!(message.contains("Start it again to continue"), "{message}");
    assert!(
        !f.app.larp_installed(),
        "a partial download installs nothing"
    );
    let message = install(&mut f, "v9.0.0");
    assert_eq!(last_kind(&f.app), NoticeKind::Success, "{message}");
    assert!(
        message.contains("v9.0.0 is installed") && message.contains("checksum matched"),
        "{message}"
    );
    let zip_hits = f.server.hits_for("/dl/v9.0.0/larp-");
    assert_eq!(zip_hits.len(), 2);
    assert_eq!(
        zip_hits[1].status, 206,
        "the second request continued the first"
    );
    assert!(
        zip_hits[1]
            .range
            .as_deref()
            .is_some_and(|r| r.starts_with("bytes=") && r != "bytes=0-"),
        "{:?}",
        zip_hits[1].range
    );
    assert!(f.app.larp_installed());
    assert_eq!(f.app.larp_version().as_deref(), Some("v9.0.0"));
    assert!(read(&f.root.join("BUILD.txt")).contains("v9.0.0"));
    assert_eq!(
        install::read_record(&f.root).unwrap().flavor,
        Some(flavor())
    );
    assert_eq!(
        larp::read_game_dir(&f.root).unwrap(),
        PathBuf::from(&f.app.cfg.game_dir),
        "game-dir.txt is written at install"
    );
    assert!(
        !std::fs::read(f.root.join("game-dir.txt"))
            .unwrap()
            .starts_with(&[0xEF, 0xBB, 0xBF]),
        "no byte-order mark"
    );
    assert!(
        !f.root
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("staging")),
        "the staging folder is gone"
    );

    // --- downloads that must be refused
    let message = install(&mut f, "v9.0.1");
    assert!(
        message.contains("does not match its published SHA-256"),
        "{message}"
    );
    let message = install(&mut f, "v9.0.2");
    assert!(
        message.contains("no published SHA-256 checksum"),
        "{message}"
    );
    assert!(
        f.server.hits_for("/dl/v9.0.2/larp-").is_empty(),
        "a file without a checksum is not even downloaded"
    );
    let message = install(&mut f, "v9.0.3");
    assert_eq!(last_kind(&f.app), NoticeKind::Error, "{message}");
    assert!(
        !f.home.join("install").join("escaped.txt").exists()
            && !f.home.join("escaped.txt").exists(),
        "{message}"
    );
    assert_eq!(
        f.app.larp_version().as_deref(),
        Some("v9.0.0"),
        "three refused packages changed nothing"
    );
    assert!(read(&f.root.join("BUILD.txt")).contains("v9.0.0"));
    let leftovers: Vec<String> = f
        .app
        .dirs
        .downloads()
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !leftovers.iter().any(|n| n.contains("v9.0.1")),
        "the mismatching file was deleted: {leftovers:?}"
    );

    // --- the player's own files, then an update that must keep them
    // The switches are in user.env in the Larp folder; on Linux in the player's own
    // launch.ini, which is outside it.
    let env_file = f.app.places().env_file;
    let mine = match Os::current() {
        Os::Windows => "# mine\r\nLARP_FRAME_GENERATION=2x\r\n",
        Os::Linux => "; mine\nLARP_FRAME_GENERATION = 2x\n",
    };
    std::fs::create_dir_all(env_file.parent().unwrap()).unwrap();
    std::fs::write(&env_file, mine).unwrap();
    std::fs::write(f.root.join("options.ini"), "frame_rate = 40\r\n").unwrap();
    for (rel, text) in [
        ("data/0A1B/saves/slot.bin", "my save"),
        ("data/0A1B/storage/cloud.bin", "my storage"),
        ("cache/shaders/blob.bin", "compiled shaders"),
        ("mods/Mine.asi", "a mod"),
    ] {
        std::fs::create_dir_all(f.root.join(rel).parent().unwrap()).unwrap();
        std::fs::write(f.root.join(rel), text).unwrap();
    }
    let message = install(&mut f, "v9.1.0-rc.1");
    assert_eq!(last_kind(&f.app), NoticeKind::Success, "{message}");
    assert_eq!(
        f.server.hits_for("-UPDATE.zip").len(),
        1,
        "the small update package is used when the same build is installed"
    );
    assert_eq!(
        f.server
            .hits_for("v9.1.0-rc.1-")
            .iter()
            .filter(|h| h.path.contains("FULL"))
            .count(),
        0
    );
    assert_eq!(f.app.larp_version().as_deref(), Some("v9.1.0-rc.1"));
    assert!(f.root.join("bin/new-in-9.1.dll").is_file());
    assert_eq!(read(&env_file), mine);
    assert_eq!(read(&f.root.join("options.ini")), "frame_rate = 40\r\n");
    assert_eq!(
        read(&f.root.join("cache/shaders/blob.bin")),
        "compiled shaders",
        "the cache survives an update"
    );
    assert_eq!(read(&f.root.join("data/0A1B/saves/slot.bin")), "my save");
    assert_eq!(read(&f.root.join("mods/Mine.asi")), "a mod");
    assert_eq!(
        f.app.env.get("LARP_FRAME_GENERATION").as_deref(),
        Some("2x"),
        "the settings page shows the kept file"
    );

    // --- rollback
    assert_eq!(install::rollback_target(&f.root).as_deref(), Some("v9.0.0"));
    f.app.rollback();
    assert_eq!(last_kind(&f.app), NoticeKind::Success);
    assert_eq!(f.app.larp_version().as_deref(), Some("v9.0.0"));
    assert!(read(&f.root.join("BUILD.txt")).contains("v9.0.0"));
    assert!(
        !f.root.join("bin/new-in-9.1.dll").exists(),
        "files the update added are removed again"
    );
    assert_eq!(read(&f.root.join("data/0A1B/saves/slot.bin")), "my save");
    assert_eq!(
        read(&f.root.join("cache/shaders/blob.bin")),
        "compiled shaders"
    );
    assert!(
        install::rollback_target(&f.root).is_none(),
        "one step back only"
    );

    // --- play: the X profile's stand-in prints and ends
    assert!(f.app.can_play().is_ok(), "{:?}", f.app.can_play());
    let sessions = f.app.stats.count();
    f.app.cfg.profile = ConsoleProfile::SeriesX;
    f.app.play();
    assert!(f.app.running.is_some(), "{:?}", f.app.notices);
    wait(&mut f.app, "the stand-in to end", |a| a.running.is_none());
    std::thread::sleep(Duration::from_millis(200)); // the output reader threads
    let console = f.app.console.snapshot().join("\n");
    assert!(
        console.contains("stand-in launcher v9.0.0 profile x"),
        "{console}"
    );
    assert!(
        console.contains(&format!("game folder: {}", f.app.cfg.game_dir)),
        "{console}"
    );
    assert_eq!(f.app.stats.count(), sessions + 1, "the session is recorded");
    assert_eq!(f.app.last_session.as_ref().unwrap().exit_code, 0);

    // --- stop: the S profile's stand-in runs until the launcher stops its process tree
    f.app.cfg.profile = ConsoleProfile::SeriesS;
    f.app.play();
    let ticks = f.root.join("logs/ticks.txt");
    let started = Instant::now();
    while !has_text(&ticks) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the stand-in never started: {:?}",
            f.app.console.snapshot()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(f.app.poll(), "still running");
    assert!(f.app.can_play().is_err(), "no second copy while one runs");
    f.app.stop();
    wait(&mut f.app, "the stop", |a| a.running.is_none());
    // The player asked for it: it is not said or recorded as a crash.
    let said = f.app.notices.last().expect("a message about the stop");
    assert!(
        said.kind == NoticeKind::Info && said.text.starts_with("Stopped after"),
        "{:?}",
        f.app.notices
    );
    assert_eq!(f.app.last_session.as_ref().unwrap().exit_code, 0);
    std::thread::sleep(Duration::from_millis(500));
    let size = std::fs::metadata(&ticks).unwrap().len();
    std::thread::sleep(Duration::from_millis(3200));
    assert_eq!(
        std::fs::metadata(&ticks).unwrap().len(),
        size,
        "nothing of the stopped process tree is still writing"
    );

    // --- settings written where LARP reads them, not passed through the environment
    use larpcity_launcher::core::settings_schema::Setting;
    f.app
        .set_setting(Setting::by_key("LARP_PRELOAD_THREADS").unwrap(), Some("low"));
    assert_eq!(
        read(&env_file),
        match Os::current() {
            Os::Windows => "# mine\r\nLARP_FRAME_GENERATION=2x\r\nLARP_PRELOAD_THREADS=low\r\n",
            Os::Linux => "; mine\nLARP_FRAME_GENERATION = 2x\nLARP_PRELOAD_THREADS = low\n",
        }
    );
    // One the F10 menu has too goes to that menu's file, so F10 can still change it.
    let upscaler = Setting::by_key("LARP_UPSCALER").unwrap();
    f.app.set_setting(upscaler, Some("fsr"));
    assert_eq!(f.app.env.get("LARP_UPSCALER"), None);
    assert!(read(&f.app.saves_folder().join("settings.ini")).contains("\nupscaler = fsr\n"));
    assert_eq!(f.app.setting_value(upscaler).as_deref(), Some("fsr"));
    // A switch LARP's Linux start script does not pass on is refused there with the
    // reason, not written where it would do nothing.
    let no_mods = Setting::by_key("LARP_NO_MODS").unwrap();
    f.app.set_setting(no_mods, Some("1"));
    match Os::current() {
        Os::Windows => assert_eq!(f.app.env.get("LARP_NO_MODS").as_deref(), Some("1")),
        Os::Linux => {
            assert_eq!(f.app.env.get("LARP_NO_MODS"), None);
            assert!(
                f.app
                    .notices
                    .last()
                    .unwrap()
                    .text
                    .contains("Not used by the Linux build"),
                "{:?}",
                f.app.notices
            );
        }
    }

    // --- one-click report, with personal paths replaced
    f.app.collect_logs();
    wait(&mut f.app, "the report", |a| {
        a.notices
            .iter()
            .any(|n| n.text.starts_with("Report written"))
    });
    let report = f
        .app
        .dirs
        .reports()
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "zip"))
        .expect("a report zip");
    let out = f.home.join("report-unpacked");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    larpcity_launcher::core::ziputil::extract(&report, &out, None, &|_, _| {}, &cancel).unwrap();
    let console_copy = read(&out.join("launcher-console.txt"));
    assert!(
        !console_copy.contains(&f.app.cfg.game_dir),
        "the game folder is replaced in the report: {console_copy}"
    );
    assert!(console_copy.contains("game folder: <"), "{console_copy}");
    assert!(out.join("system-info.txt").is_file() && out.join("BUILD.txt").is_file());
    assert!(
        !walk(&out)
            .iter()
            .any(|p| p.contains("slot.bin") || p.contains("saves")),
        "saves never go into a report"
    );
    assert_eq!(
        f.app.opened.last().map(PathBuf::from),
        Some(f.app.dirs.reports()),
        "the report's folder is shown"
    );
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path().to_string_lossy().replace('\\', "/"));
        }
    }
    out
}

/// A second Larp folder with a newer version, as a player unpacks it, and the
/// launcher in it.
fn newer_folder(d: &demo::Demo, app: &mut App) -> PathBuf {
    let new = d.home.join("New").join("Larp");
    for (rel, text) in [
        ("bin/larp.exe", "placeholder, never run"),
        ("linux/run.sh", "#!/bin/sh\n"),
        (
            "BUILD.txt",
            "LarpCity v1.5 - Windows NVIDIA (FULL)\r\n",
        ),
        ("options.ini", "; v1.5\r\nframe_rate = 30\r\n"),
    ] {
        std::fs::create_dir_all(new.join(rel).parent().unwrap()).unwrap();
        std::fs::write(new.join(rel), text).unwrap();
    }
    app.own_folder.root = Some(new.clone());
    app.reload_files();
    new
}

#[test]
fn a_new_version_in_its_own_folder_is_taken_up_with_settings_and_saves() {
    use larpcity_launcher::ui::app::Confirm;
    let (d, mut app) = windows_app("own-folder-new");
    assert_eq!(app.own_folder.offer, None);
    let env = read(&d.larp_root.join("user.env"));
    let new = newer_folder(&d, &mut app);
    let offer = app.own_folder.offer.clone().expect("the new folder is offered");
    assert_eq!(offer.version.as_deref(), Some("v1.5"));
    assert_eq!(offer.used_version.as_deref(), Some("v1.4-rc.2"));
    assert_eq!(app.larp_root(), d.larp_root, "nothing changes unasked");

    app.use_own_folder();
    assert_eq!(app.larp_root(), new);
    assert_eq!(app.own_folder.offer, None);
    assert_eq!(app.larp_version().as_deref(), Some("v1.5"));
    // Its shader cache can be offered later.
    assert_eq!(app.cfg.earlier_roots, [d.larp_root.to_string_lossy()]);
    assert_eq!(read(&new.join("user.env")), env);
    assert_eq!(app.env.get("LARP_REFLEX").as_deref(), Some("boost"));
    assert_eq!(
        read(&new.join("options.ini")),
        "; v1.5\r\nframe_rate = 60\r\nstream_budget = default\r\n"
    );
    assert_eq!(
        larp::read_game_dir(&new),
        Some(PathBuf::from(&app.cfg.game_dir))
    );
    let mine = new.join("data").join(demo::PROFILE);
    assert_eq!(read(&mine.join("playtime.txt")), "45240\n");
    assert_eq!(app.achievements.len(), 7);
    // The saves are asked about, and copied only after a yes.
    let slot = mine.join("saves/0001/slot.bin");
    assert!(!slot.exists());
    let Some(Confirm::BringInSaves(found)) = app.confirm.take() else {
        panic!("the saves are not asked about: {:?}", app.notices);
    };
    app.confirmed(Confirm::BringInSaves(found));
    assert_eq!(read(&slot), "demo save");
    // The old folder is as it was, and the choice lasts.
    let old = d.larp_root.join("data").join(demo::PROFILE);
    assert_eq!(read(&old.join("saves/0001/slot.bin")), "demo save");
    assert_eq!(read(&d.larp_root.join("user.env")), env);
    assert_eq!(Config::load(&d.dirs).larp_root, new.to_string_lossy());

    // Back to the old one by hand, on purpose: the launcher does not ask again.
    app.use_larp_root(&d.larp_root.to_string_lossy());
    assert_eq!(app.own_folder.offer, None);
    // The new folder has been played from by now. It keeps what it has.
    app.set_setting(setting("LARP_REFLEX"), Some("off"));
    assert_ne!(read(&d.larp_root.join("user.env")), env);
    std::fs::write(new.join("BUILD.txt"), "LarpCity v1.6 - Windows NVIDIA\r\n").unwrap();
    app.reload_files();
    assert!(app.own_folder.offer.is_some(), "a newer version is a new question");
    app.use_own_folder();
    assert_eq!(app.larp_root(), new);
    assert_eq!(read(&new.join("user.env")), env);
    assert!(app.confirm.is_none());
}

#[test]
fn keeping_the_larp_folder_in_use_is_asked_once() {
    let (d, mut app) = windows_app("own-folder-kept");
    let new = newer_folder(&d, &mut app);
    app.keep_larp_root();
    assert_eq!(app.own_folder.offer, None);
    app.reload_files();
    assert_eq!(app.own_folder.offer, None);
    // The next start reads the answer from the settings file.
    let mut next = App::new(d.dirs.clone(), Net::new(true), nvidia());
    next.os = Os::Windows;
    next.own_folder.root = Some(new.clone());
    next.reload_files();
    assert_eq!(next.own_folder.offer, None);
    assert_eq!(next.larp_root(), d.larp_root);
    assert!(!new.join("user.env").exists(), "nothing was copied");
    // Without LARP in the folder in use there is nothing to keep.
    std::fs::remove_file(d.larp_root.join("bin/larp.exe")).unwrap();
    next.reload_files();
    assert!(next.own_folder.offer.is_some());
    next.use_own_folder();
    assert_eq!(next.larp_root(), new);
}

fn check_own_folder_spacing(tag: &str, name: &str) {
    let (d, mut app) = windows_app(tag);
    let env = read(&d.larp_root.join("user.env"));
    let trimmed = d.home.join("own");
    let spaced = d.home.join(name);
    for folder in [&trimmed, &spaced] {
        std::fs::create_dir_all(folder.join("bin")).unwrap();
        std::fs::create_dir_all(folder.join("linux")).unwrap();
        std::fs::write(folder.join("bin/larp.exe"), b"stub").unwrap();
        std::fs::write(folder.join("linux/run.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(folder.join("BUILD.txt"), "LarpCity v1.5 - Windows NVIDIA\r\n").unwrap();
    }
    app.own_folder.root = Some(spaced.clone());
    app.reload_files();
    assert!(app.own_folder.offer.is_some());

    app.use_own_folder();
    assert_eq!(app.larp_root(), spaced);
    assert_eq!(Config::load(&d.dirs).larp_root, spaced.to_string_lossy());
    assert_eq!(read(&spaced.join("user.env")), env);
    assert!(!trimmed.join("user.env").exists());
}

#[test]
fn own_folder_keeps_leading_space_and_skips_trimmed_sibling() {
    check_own_folder_spacing("own-folder-leading-space", " own");
}

#[test]
fn own_folder_keeps_trailing_unicode_space_and_skips_trimmed_sibling() {
    // Win32 normalizes trailing ASCII spaces, but not a non-breaking space.
    check_own_folder_spacing("own-folder-trailing-nbsp", "own\u{00a0}");
}

#[cfg(unix)]
#[test]
fn own_folder_keeps_trailing_space_and_skips_trimmed_sibling() {
    check_own_folder_spacing("own-folder-trailing-space", "own ");
}

#[test]
fn use_own_folder_does_not_rewrite_config_when_carry_fails() {
    let (d, mut app) = windows_app("own-folder-carry-fails");
    let new = newer_folder(&d, &mut app);
    let config = d.dirs.config_file();
    let mut json = serde_json::to_value(&app.cfg).unwrap();
    json["future_launcher_setting"] = serde_json::json!(true);
    let before = serde_json::to_vec(&json).unwrap();
    std::fs::write(&config, &before).unwrap();

    // A directory in place of the lock file fails before any settings are copied.
    std::fs::create_dir(new.join(".larp-own-folder.lock")).unwrap();
    app.notices.clear();
    app.use_own_folder();

    assert_eq!(std::fs::read(&config).unwrap(), before);
    assert_eq!(app.larp_root(), d.larp_root);
    assert!(!new.join("user.env").exists());
    assert!(app.confirm.is_none());
    assert!(app.notices.iter().any(|n| n.text.contains("Could not open")));
}

#[test]
fn use_own_folder_keeps_current_root_when_config_cannot_be_saved_or_root_vanished() {
    // 1. Frozen launcher settings: refuse before copying anything.
    let (d, mut app) = windows_app("own-folder-frozen");
    let new = newer_folder(&d, &mut app);
    app.settings_frozen = true;
    app.notices.clear();
    app.use_own_folder();
    assert_eq!(app.larp_root(), d.larp_root);
    assert!(!new.join("user.env").exists());
    assert!(app.confirm.is_none());
    assert!(
        app.notices
            .iter()
            .any(|n| n.text.contains("The Larp folder was not changed.")),
        "{:?}",
        app.notices
    );

    // 2. The final save fails: put back existing settings and remove newly copied files.
    let (d, mut app) = windows_app("own-folder-unwritable-cfg");
    let new = newer_folder(&d, &mut app);
    std::fs::write(d.larp_root.join("options.ini"), "frame_rate = 40\r\n").unwrap();
    let options = std::fs::read(new.join("options.ini")).unwrap();
    let before = app.cfg.clone();
    let config = d.dirs.config_file();
    if config.exists() {
        std::fs::remove_file(&config).unwrap();
    }
    std::fs::create_dir_all(config.join("kept")).unwrap();
    app.notices.clear();
    app.use_own_folder();
    assert_eq!(app.cfg, before);
    assert_eq!(app.larp_root(), d.larp_root);
    assert!(config.join("kept").is_dir());
    assert!(!config.with_extension("tmp").exists());
    // The carry started, but the real configuration save failed.
    assert!(new.join(".larp-own-folder.lock").is_file());
    assert_eq!(std::fs::read(new.join("options.ini")).unwrap(), options);
    assert!(!new.join("user.env").exists());
    assert!(!new.join("data").exists());
    assert!(app.confirm.is_none());
    assert!(
        app.notices
            .iter()
            .any(|n| n.text.contains("Could not save the launcher's settings")),
        "{:?}",
        app.notices
    );

    // 3. Target folder disappeared after offer: no migration and no success notice.
    let (d, mut app) = windows_app("own-folder-vanished");
    let new = newer_folder(&d, &mut app);
    std::fs::remove_file(new.join("bin/larp.exe")).unwrap();
    app.notices.clear();
    app.use_own_folder();
    assert_eq!(app.larp_root(), d.larp_root);
    assert!(!new.join("user.env").exists());
    assert!(app.confirm.is_none());
    assert!(
        !app.notices
            .iter()
            .any(|n| n.text.contains("came along")),
        "{:?}",
        app.notices
    );
}

#[test]
fn the_launcher_looks_for_a_new_version_by_itself_and_installs_nothing() {
    const LIST: &str = "/api/v1/repos/larpcity/larp/releases?limit=30";
    let mut f = setup("newer");
    let ctx = eframe::egui::Context::default();
    // Without a LARP there is nothing to compare with, and nobody but a real player
    // has the launcher look by itself.
    f.app.look_at_start = true;
    f.app.attach(&ctx);
    assert!(f.server.hits().is_empty());
    for (file, text) in [
        ("bin/larp.exe", "placeholder, never run"),
        ("series-x.cmd", ""),
        ("series-s.cmd", ""),
        ("linux/run.sh", ""),
    ] {
        let file = f.root.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let line = match flavor() {
        Flavor::Linux => "Linux/Proton",
        _ => "Windows NVIDIA",
    };
    let build = format!("LarpCity v9.0.0 - {line} (FULL)\r\n");
    std::fs::write(f.root.join("BUILD.txt"), &build).unwrap();
    assert!(f.app.larp_installed());
    f.app.attach(&ctx);
    assert!(f.server.hits().is_empty(), "only when it was asked to");

    f.app.look_at_start = true;
    f.app.attach(&ctx);
    wait(&mut f.app, "the list", |a| a.releases.is_some());
    assert_eq!(f.app.newer_version().map(|r| r.tag.as_str()), Some("v9.1.0-rc.1"));
    f.app.cfg.show_prereleases = false;
    assert_eq!(f.app.newer_version().map(|r| r.tag.as_str()), Some("v9.0.3"));
    f.app.cfg.show_prereleases = true;
    let hits = f.server.hits();
    assert_eq!(
        hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
        [LIST],
        "one plain request, and no package"
    );
    assert!(hits[0].authorization.is_none());
    assert!(f.app.task.is_none() && f.app.notices.is_empty());
    assert_eq!(read(&f.root.join("BUILD.txt")), build, "nothing is changed");
}

#[test]
fn a_look_that_fails_is_only_in_the_console() {
    let mut f = setup("newer-fails");
    let d = f.home.join("demo");
    f.app.cfg.larp_root = demo::existing(&d).unwrap().larp_root.to_string_lossy().into_owned();
    f.app.cfg.sources = vec![f.server.url("/nobody/here")];
    f.app.look_for_new_version();
    wait(&mut f.app, "the failure", |a| a.releases_note.starts_with("No version list"));
    assert!(f.app.notices.is_empty(), "{:?}", f.app.notices);
    let log = f.app.console.snapshot().join("\n");
    assert!(log.contains("[launcher] No version list could be loaded."), "{log}");
    assert!(f.app.newer_version().is_none());

    // Asked for by the player, the same failure is said.
    f.app.refresh_releases(true);
    wait(&mut f.app, "the message", |a| !a.notices.is_empty());
    assert_eq!(last_kind(&f.app), NoticeKind::Error);
}

#[test]
fn a_minimised_launcher_comes_back_when_the_game_is_really_over() {
    use larpcity_launcher::core::config::WhilePlaying;
    let (d, mut app) = windows_app("minimise");
    if Os::current() != Os::Windows {
        return; // The stand-in started here is a .cmd.
    }
    // As it comes, the window stays as it is.
    app.play();
    assert!(app.running.is_some(), "{:?}", app.notices);
    assert_eq!(app.window_command(false), None);
    wait(&mut app, "the stand-in to end", |a| a.running.is_none());
    assert_eq!(app.window_command(false), None);

    app.cfg.while_playing = WhilePlaying::Minimise;
    // Nothing starts: the window stays, with the reason in it.
    let game = app.game.take();
    app.play();
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert_eq!(app.window_command(false), None);
    app.game = game;

    // A start that fails with an error, while a program of it still runs.
    std::fs::write(
        d.larp_root.join("series-x.cmd"),
        "@echo off\r\nexit /b 7\r\n",
    )
    .unwrap();
    app.play();
    assert!(app.running.is_some(), "{:?}", app.notices);
    assert_eq!(app.window_command(false), Some(true));
    #[cfg(windows)]
    let game = {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared for reading only, as Windows holds a program that runs.
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(d.larp_root.join("bin/larp.exe"))
            .unwrap()
    };
    wait(&mut app, "the script to end", |a| a.running.is_none());
    #[cfg(windows)]
    {
        assert_eq!(app.window_command(true), None, "the game is still open");
        drop(game);
    }
    assert_eq!(app.window_command(true), Some(false));
    assert_eq!(app.window_command(false), None);
    assert!(app.notices.last().unwrap().text.contains("code 7"));
}

#[test]
fn network_policy_and_update_notice() {
    let mut f = setup("policy");
    let net = Net::new(true);
    // Plain HTTP is refused for anything but the test server, before any connection is made.
    assert!(
        Net::new(false)
            .get_text(
                &f.server
                    .url("/api/v1/repos/larpcity/larp/releases?limit=30"),
                1000
            )
            .unwrap_err()
            .contains("Only https://")
    );
    assert!(f.server.hits().is_empty(), "the refused request never left");
    // A redirect to a place the policy does not allow is not followed.
    f.server.redirect("/hop", "http://192.0.2.1/elsewhere");
    let err = net.get_text(&f.server.url("/hop"), 1000).unwrap_err();
    assert!(err.contains("Only https://"), "{err}");
    // A release source that is not https is ignored with a reason.
    f.app.net = Net::new(false);
    f.app.refresh_releases(true);
    wait(&mut f.app, "the refusal", |a| !a.notices.is_empty());
    assert!(
        f.app.notices[0].text.contains("Only https://"),
        "{:?}",
        f.app.notices
    );
    assert!(f.app.releases.is_none());
    f.app.net = net;
    f.app.notices.clear();

    // No address configured: nothing is requested.
    assert!(f.app.cfg.update_url.is_empty(), "off by default");
    let before = f.server.hits().len();
    f.app.check_update();
    assert!(
        f.app
            .notices
            .last()
            .unwrap()
            .text
            .contains("nothing was checked")
    );
    assert_eq!(f.server.hits().len(), before);

    // Configured: one small request, a notice, and nothing downloaded or replaced.
    f.server.route_json("/launcher.json", "{\"version\":\"99.0.0\",\"url\":\"https://larpcity.xyz/launcher\",\"notes\":\"Example notes\",\"download\":\"http://192.0.2.1/setup.exe\"}", "\"u1\"");
    f.app.cfg.update_url = f.server.url("/launcher.json");
    f.app.check_update();
    wait(&mut f.app, "the update answer", |a| a.update.is_some());
    let info = f.app.update.clone().unwrap();
    assert_eq!(
        (info.version.as_str(), info.page_url.as_deref()),
        ("99.0.0", Some("https://larpcity.xyz/launcher"))
    );
    assert_eq!(
        f.server.hits().len(),
        before + 1,
        "exactly one request; the launcher never fetches a new copy of itself"
    );
    assert!(
        f.app.opened.is_empty(),
        "and nothing is opened until the player asks"
    );
    f.server.route_json(
        "/launcher.json",
        &format!("{{\"version\":\"{}\"}}", larpcity_launcher::APP_VERSION),
        "\"u2\"",
    );
    f.app.update = None;
    f.app.check_update();
    wait(&mut f.app, "the second answer", |a| {
        a.notices.iter().any(|n| n.text.contains("up to date"))
    });
    assert!(f.app.update.is_none());

    // Links: only https pages are ever handed to the system.
    f.app.open_url("file:///C:/Windows/System32/calc.exe");
    f.app.open_url("https://larpcity.xyz/ & calc");
    f.app.open_url(larpcity_launcher::KOFI_URL);
    assert_eq!(f.app.opened, [larpcity_launcher::KOFI_URL]);
    f.app.page = Page::Home;
}

#[test]
fn tests_and_the_demo_keep_to_their_own_folder() {
    use larpcity_launcher::core::settings_schema::Setting;
    let home = scratch("own-folder");
    let d = demo::build(&home.join("demo"));
    let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
    app.dry_open = true;
    // The player it runs as is a made-up one, and every file of theirs is in the demo.
    assert!(!app.user.is_real());
    let at = app.places();
    for path in [&at.env_file, &at.data, &at.cache, &at.play_log]
        .into_iter()
        .chain(&at.linux_env)
        .chain(&at.profile_mods)
        .chain(&at.wine_prefix)
    {
        assert!(path.starts_with(&d.home), "{}", path.display());
    }
    assert_eq!(at.profile_mods.as_ref(), Some(&d.profile_mods));
    // What the demo shows is its own stand-in for them.
    assert_eq!(app.env.get("LARP_FRAME_GENERATION").as_deref(), Some("2x"));
    assert!(
        at.data
            .join(demo::PROFILE)
            .join("saves/0001/slot.bin")
            .is_file()
    );
    assert!(at.play_log.is_file());
    assert!(app.mods.iter().any(|m| m.name == "MyOwnMod.asi"));
    // And what is changed in it is written there.
    app.set_setting(Setting::by_key("LARP_PRELOAD_THREADS").unwrap(), Some("low"));
    assert!(read(&at.env_file).contains("LARP_PRELOAD_THREADS"));
    assert!(read(&at.env_file).contains("LARP_FRAME_GENERATION"));
    app.set_setting(Setting::by_key("LARP_UPSCALER").unwrap(), Some("fsr"));
    let own = at.data.join(demo::PROFILE).join("settings.ini");
    assert!(read(&own).contains("upscaler = fsr"));
    // A demo folder opened again is the same one.
    let again = demo::existing(&d.home).expect("the demo is there");
    assert_eq!(again.profile_mods, d.profile_mods);
}

/// The Linux rules, tried on any system: the made-up player's folders are only
/// joined to, so nothing here needs Linux.
#[test]
fn on_linux_a_setting_goes_to_the_file_the_start_script_reads() {
    use larpcity_launcher::core::settings_schema::Setting;
    let home = scratch("linux-settings");
    let d = demo::build(&home.join("demo"));
    let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
    app.dry_open = true;
    app.os = Os::Linux;
    app.reload_files();
    let at = app.places();
    let linux_env = at.linux_env.clone().expect("linux.env has a place");
    assert!(at.env_file.ends_with(".config/larp/launch.ini"));
    assert!(linux_env.ends_with(".config/larp/linux.env"));
    assert!(at.data.ends_with(".local/share/larp/data"));
    assert!(at.play_log.ends_with(".local/share/larp/play.log"));
    assert!(at.cache.ends_with(".cache/larp"));
    for path in [&at.env_file, &linux_env, &at.data, &at.cache, &at.play_log] {
        assert!(path.starts_with(&d.home), "{}", path.display());
    }

    // A switch the start script passes on is written to launch.ini, in its form.
    app.set_setting(Setting::by_key("LARP_PRELOAD_THREADS").unwrap(), Some("low"));
    assert!(
        read(&at.env_file).contains("LARP_PRELOAD_THREADS = low\n"),
        "{:?}",
        read(&at.env_file)
    );
    // The two that the start script gives a value of its own stay there: it would
    // win over the F10 menu's file. The others go to that file, those the script does
    // not pass on included.
    app.set_setting(Setting::by_key("LARP_REFLEX").unwrap(), Some("off"));
    assert!(read(&at.env_file).contains("LARP_REFLEX = off\n"));
    let nits = Setting::by_key("LARP_HDR_MAX_NITS").unwrap();
    assert_eq!(app.setting_unused(nits), None);
    app.set_setting(nits, Some("1000"));
    app.set_setting(Setting::by_key("LARP_UPSCALER").unwrap(), Some("fsr"));
    let own = read(&at.data.join(demo::PROFILE).join("settings.ini"));
    assert!(own.contains("hdr_peak_nits = 1000\nupscaler = fsr\n"), "{own}");
    assert!(!read(&at.env_file).contains("NITS") && !read(&at.env_file).contains("UPSCALER"));
    // One it does not pass on is refused with the reason, and written nowhere.
    let no_mods = Setting::by_key("LARP_NO_MODS").unwrap();
    assert!(app.setting_unused(no_mods).is_some());
    app.set_setting(no_mods, Some("1"));
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert!(
        app.notices
            .last()
            .unwrap()
            .text
            .contains("Not used by the Linux build")
    );
    assert!(!read(&at.env_file).contains("LARP_NO_MODS"));
    assert!(!linux_env.exists());
    assert_eq!(app.setting_value(no_mods), None);

    // A folder of the player's goes to linux.env, as larp.exe is given it, and
    // the launcher then looks for the saves there.
    app.apply_data_dir(larp::DataFolder::Saves, "/home/alex/my saves");
    assert_eq!(
        read(&linux_env),
        "LARP_DATA_DIR='Z:\\home\\alex\\my saves'\n"
    );
    assert!(!read(&at.env_file).contains("LARP_DATA_DIR"));
    assert_eq!(app.data_dir(), PathBuf::from("/home/alex/my saves"));
    // Back to the default: the line is taken out again.
    app.apply_data_dir(larp::DataFolder::Saves, "");
    assert!(!read(&linux_env).contains("LARP_DATA_DIR"));
    assert!(app.data_dir().ends_with(".local/share/larp/data"));
}

/// Only the explicitly selected folder changes, even when the sibling was
/// installed by hand or edited after the launcher loaded its settings.
#[test]
fn folder_edits_keep_the_other_runtime_override_and_refuse_unreadable_files() {
    use larpcity_launcher::core::inifile::{Dialect, KeyValueFile};
    use larp::DataFolder::{Cache, Saves};

    for os in [Os::Windows, Os::Linux] {
        let home = scratch(if os == Os::Windows { "folder-sibling-win" } else { "folder-sibling-linux" });
        let d = demo::build(&home.join("demo"));
        let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
        app.os = os;
        app.reload_files();
        let at = app.places();
        let (path, dialect, old_cache_line, new_saves, new_cache, external_saves) = match os {
            Os::Windows => (
                at.env_file,
                Dialect::Env,
                format!("LARP_CACHE_DIR=\"{}\"", d.home.join("existing-cache").display()),
                d.home.join("chosen saves").to_string_lossy().into_owned(),
                d.home.join("chosen cache").to_string_lossy().into_owned(),
                d.home.join("external saves").to_string_lossy().into_owned(),
            ),
            Os::Linux => (
                at.linux_env.unwrap(),
                Dialect::Shell,
                "LARP_CACHE_DIR='Z:\\fixture-cache'".to_owned(),
                "/fixture/chosen saves".to_owned(),
                "/fixture/chosen cache".to_owned(),
                "Z:\\fixture-external-saves".to_owned(),
            ),
        };
        assert!(path.starts_with(&d.home), "{}", path.display());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("# keep this comment\n{old_cache_line}\nLARP_UNRELATED=1\n")).unwrap();
        // Only the cache points away from the fixture's default data. No
        // real save/cache directory is opened or created by any edit.
        app.reload_files();
        assert!(app.data_folder_value(Cache).unwrap().is_some(), "display the loaded override");
        let read_file = || KeyValueFile::load(&path, dialect).unwrap();
        let saved_preferences = || {
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(d.dirs.config_file()).unwrap()
            ).unwrap()
        };
        let old_cache = read_file().get(Cache.key()).unwrap();
        app.apply_data_dir(Saves, new_saves.clone());
        assert_eq!(read_file().get(Cache.key()), Some(old_cache));
        assert!(read(&path).contains(&old_cache_line));
        let prefs = saved_preferences();
        assert_eq!(
            prefs.get("saves_dir").and_then(|v| v.as_str()),
            app.data_folder_value(Saves).unwrap().as_deref()
        );
        assert_eq!(
            prefs.get("cache_dir").and_then(|v| v.as_str()),
            app.data_folder_value(Cache).unwrap().as_deref()
        );

        // External edit after reload: the next folder action must use the
        // fresh settings file, not reconstruct it from cfg or cached lines.
        let mut external = read_file();
        larp::set_data_dir(&mut external, Saves, Some(&external_saves));
        external.save(&path).unwrap();
        let externally_saved = read_file().get(Saves.key()).unwrap();
        app.apply_data_dir(Cache, new_cache.clone());
        assert_eq!(read_file().get(Saves.key()), Some(externally_saved));
        assert!(app.data_folder_value(Saves).unwrap().is_some());
        assert!(app.data_folder_value(Cache).unwrap().is_some());

        let cache_after_choice = read_file().get(Cache.key()).unwrap();
        app.apply_data_dir(Saves, "  ");
        assert_eq!(read_file().get(Saves.key()), None);
        assert_eq!(read_file().get(Cache.key()), Some(cache_after_choice));
        assert_eq!(app.data_folder_value(Saves).unwrap(), None);

        // Resetting Cache similarly leaves an externally chosen Saves
        // override intact, and keeps unrelated bytes.
        let mut external = read_file();
        larp::set_data_dir(&mut external, Saves, Some(&external_saves));
        external.save(&path).unwrap();
        app.apply_data_dir(Cache, "");
        assert_eq!(read_file().get(Saves.key()).as_deref(), Some(external_saves.as_str()));
        assert_eq!(read_file().get(Cache.key()), None);
        assert!(read(&path).contains("# keep this comment\n"));
        assert!(read(&path).contains("LARP_UNRELATED=1\n"));
        assert_eq!(app.data_folder_value(Cache).unwrap(), None);

        // A newly unreadable revision cannot be replaced by cached/default
        // settings; the attempted preference must not be saved either.
        let cfg_before = app.cfg.clone();
        let encoded_before = saved_preferences();
        assert!(encoded_before.get("cache_dir").is_none());
        assert_eq!(
            encoded_before.get("saves_dir").and_then(|v| v.as_str()),
            app.data_folder_value(Saves).unwrap().as_deref()
        );
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        app.apply_data_dir(Cache, "unwritten");
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe, 0x00]);
        assert_eq!(app.cfg, cfg_before);
        assert_eq!(saved_preferences(), encoded_before);
        assert_eq!(last_kind(&app), NoticeKind::Error);
        assert!(app.data_folder_value(Cache).is_err());
    }
}

/// The button for the player's own file makes it once, and what is written there by
/// hand while the launcher is open is neither lost nor overlooked.
#[test]
fn the_players_own_settings_file_is_made_once_and_hand_edits_are_kept() {
    for (os, name, comment) in [(Os::Windows, "user.env", '#'), (Os::Linux, "launch.ini", ';')] {
        let (_, mut app) = app_here(name);
        app.os = os;
        let path = app.places().env_file;
        assert_eq!(path.file_name().unwrap(), name);
        let _ = std::fs::remove_file(&path);
        app.reload_files();

        app.open_variables_file();
        assert_eq!(app.opened.last().unwrap(), &path.to_string_lossy());
        let made = read(&path);
        assert!(made.starts_with(comment) && made.lines().count() == 1, "{made}");
        assert!(app.env.keys().is_empty(), "a comment sets nothing");

        // Written by hand while the launcher is open, then a row is changed.
        std::fs::write(&path, format!("{made}LARP_MINE=7\n")).unwrap();
        assert!(app.set_setting(setting("LARP_PRELOAD_THREADS"), Some("low")));
        let both = read(&path);
        assert!(
            both.contains("LARP_MINE=7") && both.contains("LARP_PRELOAD_THREADS"),
            "{both}"
        );
        // Opened again, the file is as it was.
        app.open_variables_file();
        assert_eq!(read(&path), both);

        // Settings follows the file while it is open.
        std::fs::write(&path, "LARP_PRELOAD_THREADS=high\n").unwrap();
        app.page = Page::Settings;
        wait(&mut app, "the value written by hand", |a| {
            a.setting_value(setting("LARP_PRELOAD_THREADS")).as_deref() == Some("high")
        });

        // A file that is no text any more is left alone.
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(!app.set_setting(setting("LARP_PRELOAD_THREADS"), Some("low")));
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe, 0x00]);
    }

    // With no LARP there is no folder to put it in.
    let (d, mut app) = app_here("own-file-no-larp");
    let empty = d.home.join("nothing here");
    app.cfg.larp_root = empty.to_string_lossy().into_owned();
    app.open_variables_file();
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert!(app.opened.is_empty() && !empty.exists());
}

#[test]
fn settings_and_statistics_that_cannot_be_read_are_not_written_over() {
    let home = scratch("own-files-kept");
    let d = demo::build(&home.join("demo"));
    let (config, stats) = (d.dirs.config_file(), d.dirs.stats_file());
    let aside = larpcity_launcher::core::config::set_aside_name;
    assert!(read(&stats).contains("sessions"), "the demo has statistics");

    // Not what the launcher wrote (edited by hand, a disk fault): the player is
    // told, and the file as it was is kept before the defaults are saved.
    std::fs::write(&config, "{ \"game_dir\": \"D:/Games/Title\", oops").unwrap();
    std::fs::write(&stats, "{ \"sessions\": [ oops").unwrap();
    let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
    let said: Vec<&str> = app.notices.iter().map(|n| n.text.as_str()).collect();
    assert!(
        app.notices.iter().all(|n| n.kind == NoticeKind::Error)
            && said.iter().any(|t| t.contains("settings")
                && t.contains("could not be understood")
                && t.contains("config.unreadable.json"))
            && said.iter().any(|t| t.contains("statistics")
                && t.contains("could not be understood")
                && t.contains("stats.unreadable.json")),
        "{said:?}"
    );
    assert!(!app.settings_frozen && !app.stats_frozen);
    assert_eq!(
        read(&aside(&config)),
        "{ \"game_dir\": \"D:/Games/Title\", oops"
    );
    assert_eq!(read(&aside(&stats)), "{ \"sessions\": [ oops");
    app.cfg.reduced_motion = true;
    app.save_cfg();
    assert!(Config::load(&d.dirs).reduced_motion);

    // There and not readable at all (a folder of that name cannot be read as a
    // file on any system): the defaults are used and nothing is saved over it.
    for file in [&config, &stats] {
        std::fs::remove_file(file).unwrap();
        std::fs::create_dir_all(file.join("kept")).unwrap();
    }
    let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
    assert!(app.settings_frozen && app.stats_frozen);
    let said: Vec<&str> = app.notices.iter().map(|n| n.text.as_str()).collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said.iter()
            .all(|t| t.contains("could not be read") && t.contains("changes are not saved")),
        "{said:?}"
    );
    assert_eq!(app.cfg, Config::default());
    app.cfg.reduced_motion = true;
    app.save_cfg();
    assert_eq!(app.notices.len(), 2, "no save was tried: {:?}", app.notices);
    for file in [&config, &stats] {
        assert!(file.join("kept").is_dir());
        assert!(!file.with_extension("tmp").exists());
    }
}

#[test]
fn saves_backup_and_restore_through_the_app() {
    let home = scratch("saves");
    let d = demo::build(&home.join("demo"));
    let mut app = App::new(
        AppDirs {
            root: d.dirs.root.clone(),
        },
        Net::new(true),
        nvidia(),
    );
    app.dry_open = true;
    let profile = app.data_dir().join(demo::PROFILE);
    app.backup_label = "before test".into();
    app.backup_saves();
    assert_eq!(app.backups.len(), 1, "{:?}", app.notices);
    let first = app.backups[0].path.clone();
    // The player loses progress, then restores: saves and storage come back together.
    std::fs::write(profile.join("saves/0001/slot.bin"), b"overwritten").unwrap();
    std::fs::remove_dir_all(profile.join("storage")).unwrap();
    app.restore_saves(&first);
    assert_eq!(last_kind(&app), NoticeKind::Success, "{:?}", app.notices);
    assert_eq!(read(&profile.join("saves/0001/slot.bin")), "demo save");
    assert_eq!(
        read(&profile.join("storage/settings/user.cfg")),
        "demo storage"
    );
    assert_eq!(
        app.backups.len(),
        2,
        "what was there before the restore was backed up first"
    );
    assert!(
        app.backups
            .iter()
            .any(|b| b.name.contains("before-restore")),
        "{:?}",
        app.backups
    );
    // Mods: disabling renames, never deletes.
    let photo = app
        .mods
        .iter()
        .find(|m| m.name == "PhotoMode.dll")
        .unwrap()
        .clone();
    larpcity_launcher::core::mods::set_enabled(&photo, false).unwrap();
    app.reload_files();
    assert!(d.larp_root.join("mods/PhotoMode.dll.off").is_file());
    assert!(
        !app.mods
            .iter()
            .find(|m| m.name == "PhotoMode.dll")
            .unwrap()
            .enabled
    );

    // controls.ini belongs to the game's own menu: the launcher never creates one,
    // and in an existing one it changes only the line asked for.
    use larpcity_launcher::core::settings_schema::Setting;
    let profile_setting = Setting::by_key("profile").unwrap();
    let controls = d.larp_root.join("controls.ini");
    app.set_setting(profile_setting, Some("modern"));
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert!(!controls.exists(), "no controls.ini is invented");
    std::fs::write(
        &controls,
        "; my keys\r\nprofile = classic\r\nmove_up = W, UP\r\n",
    )
    .unwrap();
    app.reload_files();
    app.set_setting(profile_setting, Some("modern"));
    assert_eq!(
        read(&controls),
        "; my keys\r\nprofile = modern\r\nmove_up = W, UP\r\n"
    );
    // A settings file the launcher cannot read as text is left exactly as it is.
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(
            "frame_rate = 40\r\n"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        )
        .collect();
    std::fs::write(d.larp_root.join("options.ini"), &utf16).unwrap();
    app.reload_files();
    app.set_setting(Setting::by_key("frame_rate").unwrap(), Some("30"));
    assert_eq!(last_kind(&app), NoticeKind::Error);
    app.reset_settings();
    assert_eq!(
        std::fs::read(d.larp_root.join("options.ini")).unwrap(),
        utf16
    );
    assert_eq!(
        read(&controls),
        "; my keys\r\nmove_up = W, UP\r\n",
        "a reset removes managed lines and keeps bindings"
    );
}

/// A launcher over the made-up setup, as this system has it.
fn app_here(tag: &str) -> (demo::Demo, TestApp) {
    let d = demo::build(&scratch(tag).join("demo"));
    let mut app = App::new(d.dirs.clone(), Net::new(true), nvidia());
    app.dry_open = true;
    app.cfg.auto_save_copies = false; // PLAY starts at once; the copies have tests of their own.
    (d, TestApp(app))
}

/// The same for Windows' files on any system.
fn windows_app(tag: &str) -> (demo::Demo, TestApp) {
    let (d, mut app) = app_here(tag);
    // The demo made its profile in the host's data folder.
    if app.os != Os::Windows {
        std::fs::rename(app.data_dir(), d.larp_root.join("data")).unwrap();
    }
    app.os = Os::Windows;
    std::fs::write(
        d.larp_root.join("user.env"),
        "# My own switches\r\nLARP_FRAME_GENERATION=2x\r\nLARP_REFLEX=boost\r\nLARP_DLSS_PRESET=K\r\nLARP_HDR_MAX_NITS=1200\r\n",
    )
    .unwrap();
    app.reload_files();
    (d, app)
}

fn setting(key: &str) -> &'static larpcity_launcher::core::settings_schema::Setting {
    larpcity_launcher::core::settings_schema::Setting::by_key(key).unwrap()
}

/// A new version in a new folder: the launcher finds the old folder beside it.
#[test]
fn an_old_shader_cache_is_copied_after_asking() {
    use larpcity_launcher::ui::app::{Confirm, Pick};
    let (d, mut app) = windows_app("old-cache");
    app.cfg.onboarded = true;
    let old = d.home.join("Larp rc.1");
    std::fs::create_dir_all(old.join("bin")).unwrap();
    std::fs::create_dir_all(old.join("linux")).unwrap();
    std::fs::write(old.join("bin/larp.exe"), "never run").unwrap();
    std::fs::write(old.join("linux/run.sh"), "never run").unwrap();
    std::fs::write(old.join("BUILD.txt"), "LarpCity v1.4-rc.1 - fixture\r\n").unwrap();
    let theirs = old.join("cache");
    let key = "0123456789abcdef0123456789abcdef\n";
    for (rel, text) in [
        ("shaders/ab/cdef", "shader"),
        ("pipelines/blobs-x/0a/bcde", "blob"),
        ("pipelines/drawn-pipelines.txt", key),
        ("safe-mode.marker", "of the old folder"),
    ] {
        std::fs::create_dir_all(theirs.join(rel).parent().unwrap()).unwrap();
        std::fs::write(theirs.join(rel), text).unwrap();
    }
    let cache = app.places().cache;
    let drawn = cache.join("pipelines").join("drawn-pipelines.txt");
    let _ = std::fs::remove_file(cache.join("safe-mode.marker"));

    wait(&mut app, "the offer", |a| a.carry.offer.is_some());
    let offer = app.carry.offer.clone().unwrap();
    assert_eq!(offer.folder, old);
    assert_eq!(offer.version.as_deref(), Some("v1.4-rc.1"));
    app.measure_cache(offer);
    wait(&mut app, "the question", |a| a.confirm.is_some());
    assert!(!drawn.exists(), "nothing happens before the answer");
    let Some(Confirm::CarryCache(plan)) = app.confirm.take() else {
        panic!("another question");
    };
    assert_eq!((plan.files, plan.pipelines), (2, 1));
    app.confirmed(Confirm::CarryCache(plan));
    assert!(app.can_play().is_err(), "no start while the cache is copied");
    wait(&mut app, "the copy", |a| a.task.is_none());
    assert_eq!(last_kind(&app), NoticeKind::Success, "{:?}", app.notices);
    assert_eq!(read(&drawn), key);
    assert_eq!(read(&cache.join("shaders/ab/cdef")), "shader");
    assert!(!cache.join("safe-mode.marker").exists());
    assert_eq!(read(&theirs.join("safe-mode.marker")), "of the old folder");
    assert!(app.carry.offer.is_none());

    // By hand: the folder in use is refused, and one with no cache too.
    for wrong in [cache, d.home.join("mods")] {
        app.confirm = None;
        app.notices.clear();
        app.folder_picked(Pick::OldCache, wrong.to_string_lossy().into_owned());
        wait(&mut app, "the refusal", |a| !a.notices.is_empty());
        assert_eq!(last_kind(&app), NoticeKind::Error, "{:?}", app.notices);
        assert!(app.confirm.is_none());
    }
}

/// Settings says what the folders take, and clears old drivers' shaders after asking.
#[test]
fn leftovers_of_an_old_driver_are_cleared_after_asking() {
    use larpcity_launcher::ui::app::Confirm;
    let (_, mut app) = windows_app("leftovers");
    app.gpu.adapters[0].driver = "32.0.15.7270".into();
    let pipelines = app.places().cache.join("pipelines");
    let card = "ab".repeat(32);
    let of = |driver: &str| pipelines.join(format!("blobs-windows-v1-{card}-{driver}-plain/0a"));
    // The driver above in the game's own writing, and the one before it.
    let (now, before) = (of("00200000000f1c66"), of("00200000000f1bbc"));
    for dir in [&now, &before] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("entry"), [1; 2048]).unwrap();
    }
    let slot = app.saves_folder().join("saves/0001/slot.bin");

    app.poll();
    assert!(app.disk.usage.is_none() && !app.disk.counting(), "only Settings asks for it");
    app.page = Page::Settings;
    wait(&mut app, "the count", |a| a.disk.usage.is_some() && a.cannot_clear().is_none());
    let found = app.disk.usage.clone().unwrap().leftovers;
    assert_eq!((found.folders, found.bytes), (1, 2048));

    // Never beside the game. Windows keeps a running program's file from being written.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let game = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(app.larp_exe());
        app.confirmed(Confirm::ClearLeftovers(found));
        assert_eq!(last_kind(&app), NoticeKind::Error);
        assert!(app.task.is_none() && before.is_dir());
        drop(game.unwrap());
    }

    app.confirmed(Confirm::ClearLeftovers(found));
    assert!(app.can_play().is_err(), "no start while folders are cleared");
    wait(&mut app, "the clearing", |a| a.task.is_none());
    assert_eq!(last_kind(&app), NoticeKind::Success, "{:?}", app.notices);
    assert!(now.join("entry").is_file() && !before.exists());
    assert_eq!(read(&slot), "demo save");
    wait(&mut app, "a new count", |a| a.disk.usage.as_ref().is_some_and(|u| u.leftovers.folders == 0));
}

/// The report: frame generation chosen in the launcher could not be changed in F10,
/// because the launcher kept it as a variable, and a variable fixes F10's row.
#[test]
fn a_choice_in_the_launcher_leaves_f10_free_to_change_it() {
    let (d, mut app) = windows_app("f10-free");
    let env = d.larp_root.join("user.env");
    let own = d.larp_root.join("data").join(demo::PROFILE).join("settings.ini");
    let written = "; mine\r\n[picture]\r\nframe_generation = 3x ; best\r\nof_a_later_build = 7\r\n\r\n[untested]\r\nlod = 2\r\n";
    std::fs::write(&own, written).unwrap();
    app.reload_files();
    let fg = setting("LARP_FRAME_GENERATION");
    // The line in user.env wins, in LARP and so on the page.
    assert_eq!(app.setting_value(fg).as_deref(), Some("2x"));

    app.set_setting(fg, Some("4x"));
    assert_eq!(app.setting_value(fg).as_deref(), Some("4x"));
    assert_eq!(read(&own), written.replace("= 3x ;", "= 4x ;"));
    assert_eq!(
        read(&env),
        "# My own switches\r\nLARP_REFLEX=boost\r\nLARP_DLSS_PRESET=K\r\nLARP_HDR_MAX_NITS=1200\r\n"
    );
    let said = &app.notices.last().unwrap().text;
    assert!(said.contains("LARP_FRAME_GENERATION") && said.contains("user.env"), "{said}");

    // F10 changes it and writes the file its own way: the launcher shows that.
    std::fs::write(&own, "[picture]\nframe_generation = off\n").unwrap();
    app.reload_files();
    assert_eq!(app.setting_value(fg).as_deref(), Some("off"));
    app.set_setting(fg, None);
    assert_eq!(read(&own), "[picture]\nframe_generation = default\n");
    assert_eq!(app.setting_value(fg), None);

    // The menu's other file.
    app.set_setting(setting("LARP_DISPLAY_MODE"), Some("borderless"));
    assert_eq!(
        read(&own.with_file_name("menu_style.ini")),
        "display_mode = borderless\n"
    );
    // A reset covers F10's files as well, and only what the page manages.
    app.set_setting(setting("LARP_HDR"), Some("1"));
    assert!(read(&own).contains("hdr = on\n"));
    app.reset_settings();
    assert_eq!(
        read(&own),
        "[picture]\nframe_generation = default\nhdr = default\n"
    );
    assert_eq!(read(&own.with_file_name("menu_style.ini")), "");
    assert_eq!(read(&env), "# My own switches\r\nLARP_DLSS_PRESET=K\r\n");
}

/// The parser's cached preview can be stale if the editor saved just before
/// the player asks to move values to F10, rather than choosing new values.
#[test]
fn moving_variables_to_f10_uses_the_hand_edited_value() {
    let (d, mut app) = windows_app("f10-move-fresh");
    let env = d.larp_root.join("user.env");
    let own = app.saves_folder().join("settings.ini");
    assert_eq!(
        app.setting_value(setting("LARP_FRAME_GENERATION")).as_deref(),
        Some("2x")
    );
    let before = read(&env);
    assert!(before.contains("LARP_FRAME_GENERATION=2x"));
    let changed = before.replace("LARP_FRAME_GENERATION=2x", "LARP_FRAME_GENERATION=4x");
    std::fs::write(&env, format!("{changed}LARP_MINE=7\r\n")).unwrap();
    // Do not poll/reload: the app still has 2x in its preview.
    assert_eq!(
        app.setting_value(setting("LARP_FRAME_GENERATION")).as_deref(),
        Some("2x")
    );
    app.free_for_f10();
    let text = read(&own);
    assert!(text.contains("frame_generation = 4x"), "{text}");
    assert!(!text.contains("frame_generation = 2x"), "{text}");
    let kept = read(&env);
    assert!(!kept.contains("LARP_FRAME_GENERATION="), "{kept}");
    assert!(kept.contains("LARP_MINE=7"), "{kept}");
}

#[test]
fn moving_variables_to_f10_leaves_new_unlisted_or_unreadable_values_alone() {
    for (tag, replacement) in [
        ("f10-move-unlisted", "LARP_FRAME_GENERATION=not-a-choice\r\n"),
        ("f10-move-empty", "LARP_FRAME_GENERATION=\r\n"),
        ("f10-move-removed", ""),
    ] {
        let (d, mut app) = windows_app(tag);
        let env = d.larp_root.join("user.env");
        let own = app.saves_folder().join("settings.ini");
        let before = read(&env);
        assert!(before.contains("LARP_FRAME_GENERATION=2x\r\n"));
        let changed = before.replace("LARP_FRAME_GENERATION=2x\r\n", replacement);
        std::fs::write(&env, &changed).unwrap();
        app.free_for_f10();
        let text = read(&own);
        assert!(!text.contains("frame_generation"), "{text}");
        assert!(text.contains("reflex = boost"), "{text}");
        assert_eq!(read(&env), changed.replace("LARP_REFLEX=boost\r\n", ""));
    }

    let (d, mut app) = windows_app("f10-move-unreadable");
    let env = d.larp_root.join("user.env");
    let own = app.saves_folder().join("settings.ini");
    let bytes = [0xff, 0xfe, 0x00];
    std::fs::write(&env, bytes).unwrap();
    app.free_for_f10();
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert_eq!(std::fs::read(&env).unwrap(), bytes);
    assert!(!own.exists());
}

/// Lines already in user.env, from the launcher of v1.4-rc.3 or from the player.
#[test]
fn lines_in_user_env_move_to_f10s_file_only_when_asked() {
    let (d, mut app) = windows_app("f10-move");
    let env = d.larp_root.join("user.env");
    let before = read(&env);
    let own = app.saves_folder().join("settings.ini");
    let fixed: Vec<_> = app
        .fixed_by_variables()
        .iter()
        .map(|(s, v)| (s.key, *v))
        .collect();
    // 1200 nits is no step of F10's list: it stays a variable.
    assert_eq!(
        fixed,
        [("LARP_FRAME_GENERATION", "2x"), ("LARP_REFLEX", "boost")]
    );
    assert_eq!(read(&env), before, "looking changes nothing");
    assert!(!own.exists());

    app.free_for_f10();
    assert_eq!(
        read(&env),
        "# My own switches\r\nLARP_DLSS_PRESET=K\r\nLARP_HDR_MAX_NITS=1200\r\n"
    );
    let text = read(&own);
    assert!(
        text.ends_with("\n[picture]\nframe_generation = 2x\nreflex = boost\n"),
        "{text}"
    );
    let said = &app.notices.last().unwrap().text;
    assert!(
        said.contains("Frame generation (2x)") && said.contains("NVIDIA Reflex (On + boost)"),
        "{said}"
    );
    assert!(app.fixed_by_variables().is_empty());
    assert_eq!(app.setting_value(setting("LARP_REFLEX")).as_deref(), Some("boost"));
    let nits = setting("LARP_HDR_MAX_NITS");
    assert_eq!(nits.describe(app.setting_value(nits).as_deref()), "1200 (set by hand)");

    // What a script of the player's sets is said and not touched.
    std::fs::write(
        d.larp_root.join("user.ps1"),
        "# $env:LARP_HDR = 1\n$env:LARP_REFLEX = 'on'\n",
    )
    .unwrap();
    app.reload_files();
    assert!(
        app.setting_overruled(setting("LARP_REFLEX"))
            .is_some_and(|why| why.contains("user.ps1"))
    );
    assert_eq!(app.setting_overruled(setting("LARP_HDR")), None);

    // A build from before F10 had the HDR rows would not know their keys.
    std::fs::write(d.larp_root.join("BUILD.txt"), "LarpCity v1.3 - Windows\r\n").unwrap();
    app.reload_files();
    app.set_setting(setting("LARP_HDR_PAPER_WHITE"), Some("203"));
    assert!(read(&env).contains("LARP_HDR_PAPER_WHITE=203\r\n"));
    assert!(!read(&own).contains("paper"));
}

/// While the small graphics card profile is on, Settings says why a choice there waits,
/// except for one that a variable makes: that goes before the profile.
#[test]
fn settings_the_small_card_profile_holds_say_so() {
    let (d, mut app) = windows_app("small-card-held");
    std::fs::write(d.larp_root.join("BUILD.txt"), "LarpCity v1.4-rc.4 - Windows\r\n").unwrap();
    app.reload_files();
    let held = |app: &TestApp| -> Vec<&str> {
        larpcity_launcher::core::settings_schema::SETTINGS
            .iter()
            .filter(|s| app.setting_held(s).is_some())
            .map(|s| s.key)
            .collect()
    };
    app.set_setting(setting("LARP_RESOLUTION"), Some("2560x1440"));
    assert!(held(&app).is_empty());
    app.set_setting(setting("LARP_SMALL_CARD"), Some("1"));
    let own = app.saves_folder().join("settings.ini");
    assert!(read(&own).contains("small_card = on\n"), "{}", read(&own));
    assert!(read(&own).contains("resolution = 2560x1440\n"), "the player's own is kept");
    // Frame generation has a line in this player's user.env.
    assert_eq!(held(&app), ["LARP_RESOLUTION", "LARP_UPSCALER_SCALE", "stream_budget"]);
    app.set_setting(setting("LARP_SMALL_CARD"), None);
    assert!(held(&app).is_empty());
}

/// The game holds F10's files in memory and writes them whole.
#[test]
fn f10s_files_are_not_written_while_the_game_is_open() {
    let (d, mut app) = windows_app("f10-open");
    if Os::current() != Os::Windows {
        return; // The stand-in started here is a .cmd.
    }
    std::fs::write(
        d.larp_root.join("series-x.cmd"),
        "@echo off\r\n>\"%~dp0logs\\play.log\" (\r\necho larp demo\r\necho SAFE MODE: crash-recovery overrides for this run only\r\necho   reason   the previous run of this executable ended without a clean exit ^(crash marker^)\r\n)\r\necho x>\"%~dp0cache\\safe-mode.marker\"\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 30 127.0.0.1 >\"%~dp0logs\\ticks.txt\"\r\n",
    )
    .unwrap();
    let env = read(&d.larp_root.join("user.env"));
    let own = app.saves_folder().join("settings.ini");
    app.play();
    wait(&mut app, "the word about safe mode", |a| {
        a.notices.iter().any(|n| n.text.contains("safe mode"))
    });
    // Home keeps saying it, with the reason.
    assert_eq!(
        app.safe_mode,
        Some(larpcity_launcher::core::safemode::SafeMode::AfterCrash)
    );
    let marker = d.larp_root.join("cache").join("safe-mode.marker");
    let ticks = d.larp_root.join("logs").join("ticks.txt");
    wait(&mut app, "the stand-in's program", |_| has_text(&ticks));
    assert!(marker.is_file());
    app.set_setting(setting("LARP_FRAME_GENERATION"), Some("4x"));
    assert_eq!(last_kind(&app), NoticeKind::Error);
    assert!(app.notices.last().unwrap().text.contains("F10"));
    app.free_for_f10();
    app.reset_settings();
    assert_eq!(read(&d.larp_root.join("user.env")), env);
    assert!(!own.exists());

    // STOP is no crash: the next start is not one in safe mode for it.
    app.stop();
    wait(&mut app, "the stop", |a| a.running.is_none());
    assert!(!marker.exists());
    app.set_setting(setting("LARP_FRAME_GENERATION"), Some("4x"));
    assert!(read(&own).contains("frame_generation = 4x"));
}

#[test]
fn old_saves_are_brought_in_after_asking() {
    use larpcity_launcher::ui::app::{Confirm, Pick};
    let (d, mut app) = windows_app("old-saves");
    let old = d.home.join("Old Larp");
    let theirs = old.join("data").join(demo::PROFILE);
    for (rel, text) in [("saves/0001/slot.bin", "old save"), ("storage/user.cfg", "old")] {
        std::fs::create_dir_all(theirs.join(rel).parent().unwrap()).unwrap();
        std::fs::write(theirs.join(rel), text).unwrap();
    }
    let slot = app.saves_folder().join("saves/0001/slot.bin");
    app.folder_picked(Pick::OldSaves, old.to_string_lossy().into_owned());
    let Some(Confirm::BringInSaves(found)) = app.confirm.take() else {
        panic!("nothing was found: {:?}", app.notices);
    };
    assert_eq!((&found.folder, found.files), (&theirs, 2));
    assert_eq!(read(&slot), "demo save", "nothing happens before the answer");
    app.confirmed(Confirm::BringInSaves(found));
    assert_eq!(last_kind(&app), NoticeKind::Success, "{:?}", app.notices);
    assert_eq!(read(&slot), "old save");
    assert_eq!(read(&theirs.join("saves/0001/slot.bin")), "old save");
    // Back again from the backup that was made.
    let backup = app.backups[0].path.clone();
    app.restore_saves(&backup);
    assert_eq!(read(&slot), "demo save");

    app.look_for_old_saves(&d.home.join("mods").to_string_lossy());
    assert!(app.confirm.is_none());
    assert_eq!(last_kind(&app), NoticeKind::Error);
}

/// A second launcher with its own made-up install, for the same game.
fn second_pc(tag: &str, shared: &Path, slot: &str) -> TestApp {
    let (_, mut app) = windows_app(tag);
    app.cfg.sync_pc_name = "LAPTOP".into();
    std::fs::write(app.saves_folder().join("saves/0001/slot.bin"), slot).unwrap();
    app.choose_sync_folder(&shared.to_string_lossy());
    wait(&mut app, "the first sync", |a| !a.sync.busy());
    app
}

/// As it comes: a copy before the game and one after it, then the sync.
#[test]
fn saves_are_copied_around_the_game_when_they_changed() {
    let (d, mut app) = app_here("save-copies");
    app.cfg.auto_save_copies = Config::default().auto_save_copies;
    let slot = app.saves_folder().join("saves/0001/slot.bin");
    let shared = d.home.join("Shared");
    std::fs::create_dir_all(&shared).unwrap();
    app.choose_sync_folder(&shared.to_string_lossy());
    wait(&mut app, "the first sync", |a| !a.sync.busy());

    let sessions = app.stats.count();
    let over = |n: usize| move |a: &App| a.stats.count() == n && !a.copies.busy() && !a.sync.busy();
    app.play();
    wait(&mut app, "the copy", |a| a.copies.starting());
    assert!(app.running.is_none() && app.can_play().is_err());
    wait(&mut app, "the start", |a| a.running.is_some());
    assert_eq!(app.copies.names.len(), 1, "{:?}", app.copies.status);
    // The game saves.
    std::fs::write(&slot, "played").unwrap();
    wait(&mut app, "the first run", over(sessions + 1));
    assert_eq!(app.copies.names.len(), 2, "{:?}", app.copies.status);
    assert!(app.copies.names[0].contains("-auto-before") && app.copies.names[1].contains("-auto-after"));
    assert!(app.sync.status.text.contains("in the sync folder"), "{:?}", app.sync.status);

    // Nothing new: no more copies.
    app.play();
    wait(&mut app, "the second run", over(sessions + 2));
    assert_eq!(app.copies.names.len(), 2);

    // Going back to one makes it the player's.
    let first = app.dirs.save_backups().join(&app.copies.names[0]);
    app.restore_saves(&first);
    assert_eq!(read(&slot), "demo save");
    assert!(first.is_file() && app.copies.names.len() == 1);

    // Switched off, there is no waiting either.
    app.sync_off();
    app.cfg.auto_save_copies = false;
    app.play();
    assert!(app.running.is_some(), "{:?}", app.notices);
    wait(&mut app, "the third run", over(sessions + 3));
    assert_eq!(app.copies.names.len(), 1);
}

#[test]
fn a_copy_that_fails_or_hangs_never_keeps_the_game_from_starting() {
    let (_, mut app) = app_here("save-copies-fail");
    app.cfg.auto_save_copies = true;
    let said = |a: &App| a.notices.iter().filter(|n| n.text.contains("could not be copied")).count();
    // A folder in the place of the launcher's list: it can be neither read nor written.
    let list = app.dirs.root.join("save-copies.json");
    std::fs::create_dir_all(&list).unwrap();
    let sessions = app.stats.count();
    for n in 1..=2 {
        app.play();
        wait(&mut app, "a run without a copy", |a| a.stats.count() == sessions + n && !a.copies.busy());
        assert!(app.copies.status.problem);
    }
    assert_eq!(said(&app), 1, "{:?}", app.notices);
    assert!(app.backups.is_empty(), "{:?}", app.backups);

    std::fs::remove_dir(&list).unwrap();
    let (_never_ends, given_up) = app.copies.hanging_for_test();
    app.copies.patience = Duration::ZERO;
    app.play();
    assert!(app.running.is_none());
    wait(&mut app, "the start", |a| a.running.is_some());
    assert!(given_up.load(std::sync::atomic::Ordering::SeqCst), "it must not appear later");
    wait(&mut app, "the last run", |a| a.stats.count() == sessions + 3 && !a.copies.busy());
    assert!(!app.copies.status.problem && app.backups.len() == 1, "{:?}", app.copies.status);
}

#[test]
fn saves_go_from_one_pc_to_the_other_around_the_game() {
    use larpcity_launcher::core::savesync::Choice;
    use larpcity_launcher::ui::app::sync::Dialog;
    let (d, mut app) = app_here("sync-play");
    app.cfg.sync_pc_name = "DESK".into();
    let slot = app.saves_folder().join("saves/0001/slot.bin");
    let shared = d.home.join("Shared");
    std::fs::create_dir_all(&shared).unwrap();
    app.play();
    wait(&mut app, "the stand-in to end", |a| a.running.is_none());
    assert!(!app.sync.busy() && app.sync.status.text.is_empty(), "off until chosen");

    // Choosing the folder sends the saves.
    app.choose_sync_folder(&shared.to_string_lossy());
    wait(&mut app, "the first sync", |a| !a.sync.busy());
    assert!(!app.sync.status.problem, "{:?}", app.sync.status);
    assert!(app.sync.last.as_ref().is_some_and(|l| l.this_pc));

    // The other PC has saves of its own: it is asked, and takes these.
    let mut other = second_pc("sync-play-2", &shared, "laptop save");
    let theirs = other.saves_folder().join("saves/0001/slot.bin");
    assert_eq!(other.sync.dialog, Some(Dialog::Choose { starting: false }));
    assert_eq!(read(&theirs), "laptop save", "nothing happens before the answer");
    let id = other.sync.question.as_ref().unwrap().sides[1].id.clone().unwrap();
    other.sync_answer(Choice::There(id));
    wait(&mut other, "the answer", |a| !a.sync.busy());
    assert_eq!(read(&theirs), "demo save");
    assert!(other.backups.iter().any(|b| b.name.contains("before-sync")));
    std::fs::write(&theirs, "played on the laptop").unwrap();
    other.sync_now();
    wait(&mut other, "the laptop's saves to go out", |a| !a.sync.busy());

    // PLAY brings them in first, then starts the game.
    let sessions = app.stats.count();
    app.play();
    assert!(app.running.is_none() && app.sync.starting());
    assert!(app.can_play().is_err(), "PLAY twice starts it once");
    wait(&mut app, "the run", |a| a.stats.count() == sessions + 1);
    assert_eq!(read(&slot), "played on the laptop");

    // What a run changed is sent when it has ended.
    std::fs::write(&slot, "played on the desk").unwrap();
    app.play();
    wait(&mut app, "the second run", |a| {
        a.stats.count() == sessions + 2 && !a.sync.busy()
    });
    assert!(app.sync.last.as_ref().is_some_and(|l| l.this_pc), "{:?}", app.sync.status);
    other.sync_now();
    wait(&mut other, "the desk's saves", |a| !a.sync.busy());
    assert_eq!(read(&theirs), "played on the desk");

    // A folder that is gone does not stop the game, and turning off leaves the files.
    std::fs::rename(&shared, d.home.join("away")).unwrap();
    app.play();
    wait(&mut app, "a run without the folder", |a| {
        a.stats.count() == sessions + 3 && !a.sync.busy()
    });
    assert!(app.sync.status.problem);
    std::fs::rename(d.home.join("away"), &shared).unwrap();
    app.sync_off();
    assert!(!app.sync_on() && shared.join("LarpCity saves").is_dir());
}

/// Leaves the saves as a launcher does that is killed between `saves` and `storage`.
fn half_replaced(app: &mut App) {
    let had = app.backups.clone();
    app.backup_saves();
    let backup = app.backups.iter().find(|b| !had.contains(b)).unwrap().name.clone();
    let home = app.saves_folder();
    std::fs::write(home.join("saves/0001/slot.bin"), "half").unwrap();
    std::fs::remove_dir_all(home.join("storage")).unwrap();
    std::fs::write(
        app.data_dir().join(".saves-unfinished.json"),
        format!(r#"{{"profiles":["{}"],"backup":"{backup}"}}"#, demo::PROFILE),
    )
    .unwrap();
}

#[test]
fn play_asks_first_when_the_saves_were_half_replaced() {
    use larpcity_launcher::core::saves::Before;
    let (d, mut app) = app_here("half-replaced");
    let home = app.saves_folder();
    let slot = home.join("saves/0001/slot.bin");
    half_replaced(&mut app);
    let sessions = app.stats.count();
    app.play();
    assert!(app.running.is_none(), "the game waits for the answer");
    assert!(matches!(app.unfinished, Some(Before::Backup(_))), "{:?}", app.unfinished);
    // Closed without an answer: nothing is lost, and the next PLAY asks again.
    app.unfinished = None;
    app.play();
    assert!(app.running.is_none() && app.unfinished.is_some());
    app.go_back_to_saves();
    wait(&mut app, "the run", |a| a.stats.count() == sessions + 1);
    assert_eq!(read(&slot), "demo save");
    assert!(home.join("storage").is_dir());

    // The player goes on with what is there, and is not asked again.
    half_replaced(&mut app);
    app.play();
    assert!(app.running.is_none());
    app.play_with_these_saves();
    wait(&mut app, "the second run", |a| a.stats.count() == sessions + 2);
    assert_eq!(read(&slot), "half");
    app.play();
    wait(&mut app, "the third run", |a| a.stats.count() == sessions + 3);

    // With the save sync on: nothing of it is sent, and PLAY asks before it syncs.
    std::fs::create_dir_all(home.join("storage")).unwrap();
    std::fs::write(&slot, "whole").unwrap();
    half_replaced(&mut app);
    let shared = d.home.join("Shared");
    std::fs::create_dir_all(&shared).unwrap();
    app.choose_sync_folder(&shared.to_string_lossy());
    wait(&mut app, "the sync", |a| !a.sync.busy());
    assert!(app.sync.status.problem && app.sync.last.is_none(), "{:?}", app.sync.status);
    app.play();
    assert!(app.running.is_none() && !app.sync.starting() && app.unfinished.is_some());
    app.go_back_to_saves();
    wait(&mut app, "the last run", |a| {
        a.stats.count() == sessions + 4 && !a.sync.busy()
    });
    assert_eq!(read(&slot), "whole");
    assert!(app.sync.last.is_some(), "{:?}", app.sync.status);
}

/// Turning the sync off does not let the game start into an active replacement.
#[test]
fn saves_being_put_in_place_are_not_interrupted_by_sync_off_or_play() {
    let (d, mut app) = windows_app("sync-replacing");
    app.os = Os::current();
    app.reload_files();
    app.cfg.sync_folder = d.home.join("Shared").to_string_lossy().into_owned();
    let sessions = app.stats.count();
    let replacing = app.sync.replacing_for_test();
    app.sync_off();
    app.play();
    assert!(app.running.is_none(), "the game waits");
    assert_eq!(last_kind(&app), NoticeKind::Error);
    drop(replacing);
    wait(&mut app, "the end of it", |a| !a.sync.busy());
    app.play();
    wait(&mut app, "the run", |a| a.stats.count() == sessions + 1);
}

#[test]
fn a_question_at_play_waits_for_the_player() {
    use larpcity_launcher::core::savesync::Choice;
    use larpcity_launcher::ui::app::sync::Dialog;
    let (d, mut app) = app_here("sync-ask");
    let slot = app.saves_folder().join("saves/0001/slot.bin");
    let shared = d.home.join("Shared");
    std::fs::create_dir_all(&shared).unwrap();
    app.choose_sync_folder(&shared.to_string_lossy());
    wait(&mut app, "the first sync", |a| !a.sync.busy());
    let mut other = second_pc("sync-ask-2", &shared, "laptop save");
    other.sync_answer(Choice::Here);
    wait(&mut other, "the answer", |a| !a.sync.busy());
    std::fs::write(&slot, "desk save").unwrap();

    let sessions = app.stats.count();
    app.play();
    wait(&mut app, "the question", |a| a.sync.dialog.is_some());
    assert_eq!(app.sync.dialog, Some(Dialog::Choose { starting: true }));
    assert!(app.running.is_none(), "the game waits for the answer");
    // Later: the game starts with this PC's saves, and the question stays.
    app.sync_later();
    // An answer while the game starts or runs moves no saves and is not lost.
    assert!(app.running.is_some());
    let id = app.sync.question.as_ref().unwrap().sides[1].id.clone().unwrap();
    app.sync.dialog = Some(Dialog::Choose { starting: false });
    app.sync_answer(Choice::There(id));
    assert!(!app.sync.busy() && app.sync.question.is_some() && app.sync.dialog.is_none());
    wait(&mut app, "the run", |a| a.stats.count() == sessions + 1 && !a.sync.busy());
    assert_eq!(read(&slot), "desk save");
    assert!(app.sync.question.is_some() && app.sync.dialog.is_none());

    // Answered at the next start: the choice is carried out, then the game starts.
    app.play();
    wait(&mut app, "the question again", |a| a.sync.dialog.is_some());
    app.sync_answer(Choice::Here);
    wait(&mut app, "the second run", |a| a.stats.count() == sessions + 2 && !a.sync.busy());
    assert_eq!(read(&slot), "desk save");
    assert!(app.sync.question.is_none(), "{:?}", app.sync.status);
    assert!(app.backups.iter().any(|b| b.name.contains("from-LAPTOP")), "{:?}", app.backups);

    // A folder that does not answer: the game does not wait for it for long.
    app.sync.patience = Duration::ZERO;
    app.play();
    wait(&mut app, "a run without waiting", |a| a.stats.count() == sessions + 3 && !a.sync.busy());
    assert_eq!(read(&slot), "desk save");
}

/// A card of 8 GB, for which the table changes the most.
fn card_8_gb() -> GpuInfo {
    GpuInfo::from_adapters(vec![Adapter {
        name: "NVIDIA GeForce RTX 3070".into(),
        vendor: Vendor::Nvidia,
        vram: 8 << 30,
        driver: String::new(),
    }])
}

fn reviewed(app: &mut App) -> larpcity_launcher::core::recommend::Review {
    app.review_recommended();
    app.recommended.take().expect("there is something to change")
}

#[test]
fn recommended_settings_are_shown_first_then_set_and_can_be_undone() {
    let (d, mut app) = windows_app("recommended");
    app.gpu = card_8_gb();
    let own = d.larp_root.join("data").join(demo::PROFILE).join("settings.ini");
    let menu = own.with_file_name("menu_style.ini");
    let options = d.larp_root.join("options.ini");
    let env = d.larp_root.join("user.env");
    let settings = "; mine\n[picture]\nresolution = 3840x2160 ; big\nupscaler_mode = quality\nhdr = on\n";
    std::fs::write(&own, settings).unwrap();
    std::fs::write(&menu, "stream_budget = 6000\nstyle = new\n").unwrap();
    std::fs::write(&options, "frame_rate = 60\nstream_budget = 5000\n").unwrap();
    app.reload_files();
    let variables = read(&env);

    let mut review = reviewed(&mut app);
    let keys: Vec<&str> = review.items.iter().map(|i| i.change.line.key).collect();
    assert_eq!(
        keys,
        ["console", "resolution", "upscaler_mode", "texture_detail", "stream_budget"]
    );
    assert!(review.items.iter().all(|i| i.left.is_none()));
    // There are saves, so the player decides about the console. All else is ticked.
    for item in &review.items {
        let console = item.change.line.key == "console";
        assert_eq!((item.on, item.note.is_some()), (!console, console));
    }
    review.items[0].on = true;
    assert_eq!(read(&own), settings, "looking changes nothing");
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);

    app.apply_recommended(&review);
    assert_eq!(last_kind(&app), NoticeKind::Success);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesS);
    assert_eq!(
        read(&own),
        "; mine\n[picture]\nresolution = 1920x1080 ; big\nupscaler_mode = balanced\nhdr = on\ntexture_detail = 1 level down\n"
    );
    assert_eq!(read(&menu), "style = new\nrecommend_prompt = done\n");
    assert_eq!(read(&options), "frame_rate = 60\n");
    assert_eq!(read(&env), variables);
    app.review_recommended();
    assert!(app.recommended.is_none(), "nothing is left to change");

    // The player picks another mode, closes the launcher, and wants the rest back.
    app.set_setting(setting("LARP_UPSCALER_SCALE"), Some("performance"));
    let saved = larpcity_launcher::core::config::Config::load(&d.dirs);
    assert_eq!(saved.recommended_undo, app.cfg.recommended_undo);
    app.cfg = saved;
    app.undo_recommended();
    // The console goes back too, and there are saves.
    let asked = app.confirm.take().expect("a question");
    app.confirmed(asked);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
    assert_eq!(
        read(&own),
        "; mine\n[picture]\nresolution = 3840x2160 ; big\nupscaler_mode = performance\nhdr = on\n"
    );
    assert_eq!(read(&menu), "stream_budget = 6000\nstyle = new\n");
    assert_eq!(read(&options), "frame_rate = 60\nstream_budget = 5000\n");
    assert!(app.cfg.recommended_undo.is_empty());
    assert!(app.notices.last().unwrap().text.contains("left as they are"));
}

#[test]
fn the_console_is_ticked_for_a_player_without_saves() {
    let (d, mut app) = windows_app("recommended-new");
    app.gpu = card_8_gb();
    let profile = d.larp_root.join("data").join(demo::PROFILE);
    for part in ["saves", "storage"] {
        std::fs::remove_dir_all(profile.join(part)).unwrap();
    }
    let review = reviewed(&mut app);
    assert_eq!(review.items[0].change.line.key, "console");
    assert!(review.items.iter().all(|i| i.on && i.note.is_none()));
    app.apply_recommended(&review);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesS);
}

#[test]
fn recommended_settings_leave_alone_what_is_unticked_or_fixed() {
    let (d, mut app) = windows_app("recommended-fixed");
    app.gpu = card_8_gb();
    std::fs::write(
        d.larp_root.join("user.ps1"),
        "$env:LARP_UPSCALER_SCALE = 'quality'\n",
    )
    .unwrap();
    let env = d.larp_root.join("user.env");
    std::fs::write(&env, "LARP_TEXTURE_DETAIL=full\n").unwrap();
    app.reload_files();
    let mut review = reviewed(&mut app);
    let left = |r: &larpcity_launcher::core::recommend::Review, key: &str| {
        let item = r.items.iter().find(|i| i.change.line.key == key);
        item.unwrap().left.clone()
    };
    assert!(left(&review, "upscaler_mode").unwrap().contains("user.ps1"));
    assert!(left(&review, "texture_detail").unwrap().contains("user.env"));
    assert_eq!(left(&review, "console"), None);
    for item in &mut review.items {
        item.on = item.change.line.key != "console";
    }
    app.apply_recommended(&review);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
    assert!(app.cfg.recommended_undo.is_empty(), "nothing was changed");
    assert_eq!(read(&env), "LARP_TEXTURE_DETAIL=full\n");
    // Positive control: the console alone, ticked again.
    for item in &mut review.items {
        item.on = true;
    }
    app.apply_recommended(&review);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesS);
}

#[test]
fn a_second_recommendation_still_goes_back_to_the_players_own_values() {
    let (d, mut app) = windows_app("recommended-twice");
    let own = d.larp_root.join("data").join(demo::PROFILE).join("settings.ini");
    std::fs::write(&own, "[picture]\nupscaler_mode = performance\n").unwrap();
    for (name, gb, mode) in [("3070", 8, "balanced"), ("4080", 16, "quality")] {
        app.gpu = GpuInfo::from_adapters(vec![Adapter {
            name: format!("NVIDIA GeForce RTX {name}"),
            vendor: Vendor::Nvidia,
            vram: gb << 30,
            driver: String::new(),
        }]);
        let review = reviewed(&mut app);
        app.apply_recommended(&review);
        assert!(read(&own).contains(&format!("upscaler_mode = {mode}\n")));
    }
    app.undo_recommended();
    assert!(read(&own).contains("upscaler_mode = performance\n"));
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX);
}
