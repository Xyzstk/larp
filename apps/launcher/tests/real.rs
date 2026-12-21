// SPDX-License-Identifier: GPL-3.0-or-later
//! Checks against real LARP packages and the real release server. Both are skipped
//! unless asked for, because the first needs release zips on disk and the second
//! uses the network:
//!
//! - `LARPCITY_REAL_PACKAGES=<folder>`: a folder holding one release's
//!   `larp-<tag>-windows-FULL.zip`, `larp-<tag>-windows-UPDATE.zip` and
//!   `SHA256SUMS.txt`. They are served from a local server and installed into a
//!   scratch folder. Nothing in them is ever started.
//! - `LARPCITY_REAL_MIRROR=1`: reads the release list and one checksum list from the
//!   default source (two small requests; no package is downloaded).

mod common;

use common::Server;
use larpcity_launcher::core::config::{self, AppDirs, Config};
use larpcity_launcher::core::gpu::{Adapter, GpuInfo, Vendor};
use larpcity_launcher::core::net::Net;
use larpcity_launcher::core::releases::{self, Flavor, Kind};
use larpcity_launcher::core::{Os, install, larp, timefmt};
use larpcity_launcher::ui::app::{App, NoticeKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn out_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            out.extend(files_under(&e.path()));
        } else {
            out.push(e.path().to_string_lossy().replace('\\', "/"));
        }
    }
    out
}

#[test]
fn real_packages_install_update_and_roll_back() {
    let Some(folder) = std::env::var_os("LARPCITY_REAL_PACKAGES").map(PathBuf::from) else {
        eprintln!("skipped: LARPCITY_REAL_PACKAGES is not set");
        return;
    };
    let names: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let full = names
        .iter()
        .find(|n| releases::classify_asset(n) == Some((Flavor::Nvidia, Kind::Full)))
        .expect("a windows FULL package");
    let update = names
        .iter()
        .find(|n| releases::classify_asset(n) == Some((Flavor::Nvidia, Kind::Update)))
        .expect("a windows UPDATE package");
    let tag = full
        .strip_prefix("larp-")
        .and_then(|n| n.strip_suffix("-windows-FULL.zip"))
        .expect("larp-<tag>-windows-FULL.zip")
        .to_owned();

    let server = Server::start();
    for name in [full.as_str(), update.as_str(), "SHA256SUMS.txt"] {
        server.route(
            &format!("/dl/{name}"),
            std::fs::read(folder.join(name)).unwrap(),
        );
    }
    let asset = |name: &str| {
        format!(
            "{{\"name\":\"{name}\",\"size\":{},\"browser_download_url\":\"{}\"}}",
            std::fs::metadata(folder.join(name)).unwrap().len(),
            server.url(&format!("/dl/{name}"))
        )
    };
    // The same real files offered as two versions, so the second install is an update.
    let list = format!(
        "[{{\"tag_name\":\"{tag}-again\",\"name\":\"update\",\"prerelease\":true,\"published_at\":\"2026-12-15T00:00:00Z\",\"assets\":[{},{},{}]}},{{\"tag_name\":\"{tag}\",\"name\":\"full\",\"prerelease\":true,\"published_at\":\"2026-12-14T00:00:00Z\",\"assets\":[{},{}]}}]",
        asset(full),
        asset(update),
        asset("SHA256SUMS.txt"),
        asset(full),
        asset("SHA256SUMS.txt"),
    );
    server.route_json(
        "/api/v1/repos/larpcity/larp/releases?limit=30",
        &list,
        "\"real\"",
    );

    let home = out_dir("real-packages");
    let dirs = AppDirs {
        root: home.join("launcher-home"),
    };
    let root = home.join("install").join("Larp");
    Config {
        larp_root: root.to_string_lossy().into_owned(),
        sources: vec![server.url("/larpcity/larp")],
        onboarded: true,
        ..Config::default()
    }
    .save(&dirs)
    .unwrap();
    let gpu = GpuInfo::from_adapters(vec![Adapter {
        name: "Example RTX".into(),
        vendor: Vendor::Nvidia,
        vram: 12 << 30,
        driver: "1.0".into(),
    }]);
    let mut app = App::new(dirs, Net::new(true), gpu);
    app.dry_open = true;
    app.os = Os::Windows; // The packages are the Windows ones, whatever runs the test.
    fn wait(app: &mut App, what: &str, done: &dyn Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(app) {
            app.poll();
            assert!(
                start.elapsed() < Duration::from_secs(600),
                "timed out: {what}: {:?}",
                app.notices
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    app.refresh_releases(true);
    wait(&mut app, "the list", &|a| a.releases.is_some());

    // A fresh install from the FULL package.
    let started = Instant::now();
    let first = app.offered().into_iter().find(|r| r.tag == tag).unwrap();
    app.install(first, Flavor::Nvidia, false);
    wait(&mut app, "the install", &|a| a.task.is_none());
    let note = app.notices.last().unwrap().clone();
    assert_eq!(note.kind, NoticeKind::Success, "{}", note.text);
    let full_seconds = started.elapsed().as_secs_f32();
    assert!(larp::is_root(&root, Os::Windows));
    for must in [
        "bin/larp.exe",
        "bin/launch.ps1",
        "series-x.cmd",
        "series-s.cmd",
        "BUILD.txt",
        "options.ini",
    ] {
        assert!(root.join(must).is_file(), "{must} is installed");
    }
    assert_eq!(app.larp_version().as_deref(), Some(tag.as_str()));
    let build = larp::build_line(&root).unwrap();
    assert_eq!(
        larp::version_of(&build),
        Some(tag.as_str()),
        "BUILD.txt agrees: {build}"
    );
    let launch = larp::launch_plan(
        &root,
        Os::Windows,
        config::ConsoleProfile::SeriesS,
        true,
        Path::new("unused.exe"),
    )
    .unwrap();
    assert!(
        launch.args.iter().any(|a| a.ends_with("series-s.cmd"))
            && launch.args.last().unwrap() == "-Intro"
    );
    let installed = files_under(&root).len();
    let outside: Vec<String> = files_under(&home.join("install"))
        .into_iter()
        .filter(|p| !p.contains("/install/Larp/"))
        .collect();
    assert!(
        outside.is_empty(),
        "nothing lands outside the Larp folder: {outside:?}"
    );

    // The player's own files, then the UPDATE package over them.
    std::fs::write(
        root.join("options.ini"),
        "frame_rate = 40\r\nstream_budget = 3000\r\n",
    )
    .unwrap();
    std::fs::write(root.join("user.env"), "LARP_FRAME_GENERATION=2x\r\n").unwrap();
    std::fs::create_dir_all(root.join("cache/pipelines")).unwrap();
    std::fs::write(root.join("cache/pipelines/blob"), "compiled").unwrap();
    let second = app
        .offered()
        .into_iter()
        .find(|r| r.tag == format!("{tag}-again"))
        .unwrap();
    app.install(second, Flavor::Nvidia, false);
    wait(&mut app, "the update", &|a| a.task.is_none());
    let note = app.notices.last().unwrap().clone();
    assert_eq!(note.kind, NoticeKind::Success, "{}", note.text);
    assert_eq!(
        server.hits_for("UPDATE.zip").len(),
        1,
        "the UPDATE package was used"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("options.ini")).unwrap(),
        "frame_rate = 40\r\nstream_budget = 3000\r\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("user.env")).unwrap(),
        "LARP_FRAME_GENERATION=2x\r\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("cache/pipelines/blob")).unwrap(),
        "compiled"
    );
    assert!(
        !root.join("INSTALL-UPDATE.txt").exists(),
        "files beside the package folder are not installed"
    );
    assert_eq!(
        install::rollback_target(&root).as_deref(),
        Some(tag.as_str())
    );
    app.rollback();
    assert_eq!(app.notices.last().unwrap().kind, NoticeKind::Success);
    assert_eq!(app.larp_version().as_deref(), Some(tag.as_str()));
    assert!(root.join("bin/larp.exe").is_file());

    let summary = format!(
        "real packages from {}: tag {tag}; FULL installed {installed} files in {full_seconds:.1} s (download over loopback, SHA-256, unpack, debug build); UPDATE applied over it with options.ini, user.env and cache kept; rollback returned to {tag}\n",
        folder.display()
    );
    drop(app);
    // The scratch install holds real program files: do not leave them lying around.
    std::fs::remove_dir_all(&home).unwrap();
    std::fs::write(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("real-packages-summary.txt"),
        summary,
    )
    .unwrap();
}

#[test]
fn real_mirror_list_and_checksums() {
    if std::env::var_os("LARPCITY_REAL_MIRROR").is_none() {
        eprintln!("skipped: LARPCITY_REAL_MIRROR is not set");
        return;
    }
    let home = out_dir("real-mirror");
    let cache = home.join("releases-cache.json");
    let net = Net::new(false);
    let sources = vec![config::DEFAULT_SOURCE.to_owned()];
    let now = timefmt::now_unix();
    let (list, fresh) = releases::load_releases(&sources, &cache, &net, now, true).unwrap();
    assert_eq!(fresh, releases::Freshness::Fetched);
    assert!(!list.releases.is_empty());
    let mut summary = format!(
        "{}: {} releases; etag {:?}; last-modified {:?}\n",
        list.source,
        list.releases.len(),
        list.etag,
        list.last_modified
    );
    for (os, vendor) in [
        (Os::Windows, Vendor::Nvidia),
        (Os::Windows, Vendor::Amd),
        (Os::Windows, Vendor::Intel),
        (Os::Linux, Vendor::Unknown),
    ] {
        let flavors = releases::flavors_for(os, vendor);
        let offered = releases::offered(&list.releases, &flavors, true);
        let newest = offered
            .first()
            .unwrap_or_else(|| panic!("a release for {os:?} {vendor:?}"));
        let asset = newest
            .asset(flavors[0], Kind::Full)
            .or_else(|| flavors.iter().find_map(|f| newest.asset(*f, Kind::Full)));
        summary.push_str(&format!(
            "{os:?} {vendor:?}: {} offered, newest {} -> {}\n",
            offered.len(),
            newest.tag,
            asset.map_or("no FULL package", |a| a.name.as_str())
        ));
    }
    // One checksum list (about a kilobyte): every package of the newest release has a hash.
    let newest = &list.releases[0];
    let first = newest
        .assets
        .iter()
        .find(|a| releases::classify_asset(&a.name).is_some())
        .expect("a package in the newest release");
    let sha = releases::expected_sha256(newest, first, &net).unwrap();
    assert_eq!(sha.len(), 64);
    summary.push_str(&format!(
        "{}: {} has a published SHA-256 ({}...)\n",
        newest.tag,
        first.name,
        &sha[..12]
    ));
    // Asking again within the freshness window makes no request at all.
    let (_, again) = releases::load_releases(&sources, &cache, &net, now + 60, false).unwrap();
    assert_eq!(again, releases::Freshness::Cached);
    std::fs::write(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("real-mirror-summary.txt"),
        summary,
    )
    .unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}
