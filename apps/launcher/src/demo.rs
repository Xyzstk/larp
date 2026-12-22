// SPDX-License-Identifier: GPL-3.0-or-later
//! A self-contained stand-in for a player's setup: a made-up game folder, a `Larp`
//! folder whose "game" is a script that prints a few lines, and a launcher home.
//! Used by the tests, the screenshot tour and `--demo`. Nothing here is taken from
//! any real game; the title and pictures are invented.

use crate::core::config::{AppDirs, Config};
use crate::core::stats::{Session, Stats};
use crate::core::userenv::UserEnv;
use crate::core::{Os, config, larp, releases, timefmt};
use std::fs;
use std::path::{Path, PathBuf};

pub const TITLE: &str = "Sample Title";
pub const PROFILE: &str = "0A1B2C3D";

pub struct Demo {
    pub home: PathBuf,
    pub game_dir: PathBuf,
    pub larp_root: PathBuf,
    pub dirs: AppDirs,
    /// Stands for `%LOCALAPPDATA%\larp\mods`, the third folder LARP reads mods from.
    pub profile_mods: PathBuf,
}

fn dirs(home: &Path) -> AppDirs {
    AppDirs {
        root: home.join("launcher-home"),
    }
}

/// Where the stand-in player's own files are, by the rules the launcher itself goes
/// by. The player is a made-up one whose home is inside the demo folder, so the
/// demo is whole on every system and nothing of it is a real player's.
fn places(home: &Path) -> larp::Places {
    larp::places(
        &home.join("Larp"),
        Os::current(),
        &UserEnv::sandbox(&dirs(home).made_up_home()),
    )
}

fn profile_mods(home: &Path) -> PathBuf {
    places(home)
        .profile_mods
        .expect("a made-up player has a profile folder on every system")
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(path, content).unwrap();
}

/// Mods outside `Larp\mods`: one in the profile folder, a namesake of a mod in
/// `Larp\mods` there too, and a stand-in for a script hook beside larp.exe. Only
/// what is missing is written, so a demo folder from an earlier version gets them.
fn mods_elsewhere(home: &Path, larp_root: &Path) {
    let profile = profile_mods(home);
    let files: [(PathBuf, usize); 5] = [
        (profile.join("MyOwnMod.asi"), 31_000),
        (profile.join("PhotoMode.dll"), 52_000),
        (larp_root.join("bin").join("xinput1_4.dll"), 9_000),
        (
            larp_root
                .join("bin")
                .join("plugins")
                .join("ExamplePlugin.asi"),
            4_000,
        ),
        (
            larp_root.join("bin").join("scripts").join("example.luau"),
            400,
        ),
    ];
    for (path, size) in files {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::write(&path, vec![0u8; size]);
        }
    }
}

fn picture(path: &Path, w: u32, h: u32) {
    // A dusk gradient with a few soft stripes: our own placeholder art.
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let stripe = (((fx * 9.0 + fy * 3.0).sin() + 1.0) * 14.0) as u8;
        image::Rgba([
            (70.0 + 150.0 * fy) as u8 + stripe,
            (40.0 + 70.0 * fx) as u8 + stripe / 2,
            (120.0 + 90.0 * (1.0 - fy)) as u8,
            255,
        ])
    });
    img.save(path).expect("demo picture");
}

/// The stand-in banner: a made-up dusk landscape (sky, a low sun, three rows of
/// hills), so the demo shows how a game's own picture sits in the window.
fn landscape(path: &Path, w: u32, h: u32) {
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| {
        let t = t.clamp(0.0, 1.0);
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };
    let aspect = w as f32 / h as f32;
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let mut c = if fy < 0.5 {
            mix([34.0, 26.0, 78.0], [168.0, 62.0, 132.0], fy / 0.5)
        } else {
            mix(
                [168.0, 62.0, 132.0],
                [246.0, 150.0, 112.0],
                (fy - 0.5) / 0.25,
            )
        };
        let (dx, dy) = ((fx - 0.70) * aspect, fy - 0.62);
        let d = (dx * dx + dy * dy).sqrt();
        if d < 0.20 {
            c = mix(c, [255.0, 228.0, 186.0], 0.92);
        } else {
            c = mix(c, [255.0, 204.0, 170.0], (0.55 - d) / 0.35 * 0.3);
        }
        for (base, amp, freq, phase, colour) in [
            (0.70, 0.06, 5.3, 0.4, [104.0, 50.0, 112.0]),
            (0.80, 0.07, 3.1, 1.9, [64.0, 34.0, 84.0]),
            (0.91, 0.06, 2.2, 4.0, [32.0, 21.0, 48.0]),
        ] {
            let wave =
                (fx * freq + phase).sin() * 0.6 + (fx * freq * 2.3 + phase * 1.7).sin() * 0.4;
            if fy > base - amp * wave {
                c = colour;
            }
        }
        image::Rgba([c[0] as u8, c[1] as u8, c[2] as u8, 255])
    });
    img.save(path).expect("demo picture");
}

/// The script that stands in for the game: prints what it was started with and ends.
fn stub_launcher(root: &Path) {
    let cmd = "@echo off\r\necho LarpCity demo build - this is a stand-in, no game is started\r\necho profile script: %~nx0 %*\r\nif exist \"%~dp0game-dir.txt\" (set /p GD=<\"%~dp0game-dir.txt\") \r\necho game folder: %GD%\r\necho exit 0\r\n";
    fs::write(root.join("series-x.cmd"), cmd).unwrap();
    fs::write(root.join("series-s.cmd"), cmd).unwrap();
    fs::create_dir_all(root.join("linux")).unwrap();
    fs::write(root.join("linux/run.sh"), "#!/usr/bin/env bash\necho \"LarpCity demo build - this is a stand-in, no game is started\"\necho \"arguments: $*\"\necho \"game folder: $(head -n1 \"$(dirname \"$0\")/../game-dir.txt\" 2>/dev/null)\"\necho \"exit 0\"\n").unwrap();
}

/// Marks a folder as one this module made, and so may empty.
pub const MARKER: &str = ".larpcity-launcher-demo";

/// The setup already built under `home`, if there is one.
pub fn existing(home: &Path) -> Option<Demo> {
    home.join(MARKER).is_file().then(|| {
        mods_elsewhere(home, &home.join("Larp"));
        Demo {
            home: home.to_owned(),
            game_dir: home.join("Sample Game Folder"),
            larp_root: home.join("Larp"),
            dirs: dirs(home),
            profile_mods: profile_mods(home),
        }
    })
}

/// Builds the stand-in setup under `home`. Only a folder that is new, empty or an
/// earlier demo is used: anything else is refused, so a mistyped path loses nothing.
pub fn try_build(home: &Path) -> Result<Demo, String> {
    let foreign = home.exists()
        && !home.join(MARKER).is_file()
        && fs::read_dir(home)
            .map(|mut d| d.next().is_some())
            .unwrap_or(true);
    if foreign {
        return Err(format!(
            "{} is not empty and is not a demo folder. Choose a new folder.",
            home.display()
        ));
    }
    Ok(build_in(home))
}

/// As `try_build`, for tests.
pub fn build(home: &Path) -> Demo {
    try_build(home).expect("demo folder")
}

fn build_in(home: &Path) -> Demo {
    let _ = fs::remove_dir_all(home);
    fs::create_dir_all(home).unwrap();
    fs::write(
        home.join(MARKER),
        "Made by larpcity-launcher --demo. Safe to delete.\n",
    )
    .unwrap();
    let game_dir = home.join("Sample Game Folder");
    let larp_root = home.join("Larp");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(
        game_dir.join("appxmanifest.xml"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\r\n  <Identity Name=\"Example.SampleTitle\" Version=\"1.0.2.1\" />\r\n  <Properties><DisplayName>{TITLE}</DisplayName><Logo>logo.png</Logo></Properties>\r\n  <Applications><Application Id=\"App\" Executable=\"sample_title.exe\">\r\n    <uap:VisualElements DisplayName=\"{TITLE}\" Square150x150Logo=\"logo.png\"><uap:SplashScreen Image=\"splash.png\" /></uap:VisualElements>\r\n  </Application></Applications>\r\n</Package>\r\n"
        ),
    )
    .unwrap();
    fs::write(
        game_dir.join("sample_title.exe"),
        b"not a program: a placeholder for tests",
    )
    .unwrap();
    // LARP names the profile folder after the title id in this file.
    fs::write(
        game_dir.join("MicrosoftGame.config"),
        format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<Game configVersion=\"1\">\r\n  <TitleId>{PROFILE}</TitleId>\r\n</Game>\r\n"),
    )
    .unwrap();
    picture(&game_dir.join("logo.png"), 150, 150);
    landscape(&game_dir.join("splash.png"), 1280, 420);

    for dir in ["bin", "logs", "mods", "cache/shaders"] {
        fs::create_dir_all(larp_root.join(dir)).unwrap();
    }
    fs::write(larp_root.join("bin/larp.exe"), b"placeholder, never run").unwrap();
    stub_launcher(&larp_root);
    fs::write(
        larp_root.join("BUILD.txt"),
        "LarpCity v1.4-rc.2 - Windows NVIDIA (FULL) [Demo]\r\nBranch: main\r\n",
    )
    .unwrap();
    fs::write(larp_root.join("options.ini"), "; What series-x.cmd and series-s.cmd start the game with.\r\nframe_rate = 60\r\n\r\n; default, or a number of MB\r\nstream_budget = default\r\n").unwrap();
    // The player's own files go where LARP keeps them on this system.
    let at = places(home);
    let switches = match Os::current() {
        Os::Windows => "# My own switches\r\nLARP_FRAME_GENERATION=2x\r\nLARP_REFLEX=boost\r\n",
        Os::Linux => "; My own switches\nLARP_FRAME_GENERATION = 2x\nLARP_REFLEX = boost\n",
    };
    write(&at.env_file, switches);
    for m in ["ExampleTrainer.asi", "PhotoMode.dll", "OldTweak.dll.off"] {
        fs::write(larp_root.join("mods").join(m), vec![0u8; 48_000]).unwrap();
    }
    fs::write(
        larp_root.join("cache/shaders/blob.bin"),
        b"compiled shaders",
    )
    .unwrap();
    let profile = at.data.join(PROFILE);
    fs::create_dir_all(profile.join("saves/0001")).unwrap();
    fs::create_dir_all(profile.join("storage/settings")).unwrap();
    fs::write(profile.join("saves/0001/slot.bin"), b"demo save").unwrap();
    fs::write(profile.join("storage/settings/user.cfg"), b"demo storage").unwrap();
    fs::write(
        profile.join("achievements.txt"),
        "# <id>\\t<percent>\n1\t100\n2\t100\n3\t100\n7\t64\n13\t28\n15\t44\n24\t12\n",
    )
    .unwrap();
    fs::write(profile.join("playtime.txt"), "45240\n").unwrap();
    fs::write(
        profile.join("crashes.log"),
        "unix time 1797225583, process 5332\r\nlarp: example crash entry\r\n",
    )
    .unwrap();
    let mut log = String::from(
        "larp           build v1.4-rc.2 (demo), commit 000000000000\nos             demo\n",
    );
    for i in 0..24u32 {
        log.push_str(&format!("2026-12-20T18:{:02}:{:02}.000000Z  INFO larp_gpu::host: {:.1} fps, 16.9 ms/frame (0.2 ms preparing), {} draws/frame; the card about 88% busy\n", i / 12, i % 12 * 5, 57.0 + (i % 5) as f32, 1900 + i * 7));
    }
    write(&at.play_log, log);

    let dirs = dirs(home);
    let cfg = Config {
        game_dir: game_dir.to_string_lossy().into_owned(),
        larp_root: larp_root.to_string_lossy().into_owned(),
        ..Config::default()
    };
    cfg.save(&dirs).unwrap();
    let now = timefmt::now_unix();
    let mut stats = Stats::default();
    for (ago, seconds, fps) in [
        (5 * 86_400, 5400, 57.5),
        (2 * 86_400, 9100, 59.0),
        (86_400, 3300, 60.5),
    ] {
        stats
            .record(
                &dirs.stats_file(),
                Session {
                    started_unix: now - ago,
                    seconds,
                    average_fps: Some(fps),
                    lowest_fps: Some(fps - 14.0),
                    profile: "Series X".into(),
                    build: "v1.4-rc.2".into(),
                    exit_code: 0,
                },
            )
            .unwrap();
    }
    config::write_json(&dirs.release_cache(), &release_cache(now)).unwrap();
    mods_elsewhere(home, &larp_root);
    Demo {
        home: home.to_owned(),
        game_dir,
        larp_root,
        dirs,
        profile_mods: profile_mods(home),
    }
}

/// A release list shaped like the real mirror's, so the Versions page has content offline.
pub fn release_cache(now: u64) -> releases::ReleaseCache {
    let asset = |tag: &str, infix: &str, kind: &str, size: u64| releases::Asset {
        name: format!("larp-{tag}-{infix}-{kind}.zip"),
        url: format!(
            "https://git.larpcity.xyz/larpcity/larp/releases/download/{tag}/larp-{tag}-{infix}-{kind}.zip"
        ),
        size,
        sha256: None,
    };
    let release = |tag: &str, pre: bool, date: &str| releases::Release {
        tag: tag.to_owned(),
        name: format!("LarpCity {tag}"),
        prerelease: pre,
        published: format!("{date}T12:00:00Z"),
        notes: String::new(),
        page_url: format!("https://git.larpcity.xyz/larpcity/larp/releases/tag/{tag}"),
        assets: vec![
            asset(tag, "windows", "FULL", 141_559_351),
            asset(tag, "windows", "UPDATE", 23_354_158),
            asset(tag, "windows-amd", "FULL", 140_268_208),
            asset(tag, "windows-arc", "FULL", 140_267_326),
            asset(tag, "linux", "FULL", 140_329_835),
            releases::Asset {
                name: "SHA256SUMS.txt".into(),
                url: format!(
                    "https://git.larpcity.xyz/larpcity/larp/releases/download/{tag}/SHA256SUMS.txt"
                ),
                size: 832,
                sha256: None,
            },
        ],
    };
    releases::ReleaseCache {
        source: config::DEFAULT_SOURCE.to_owned(),
        etag: String::new(),
        last_modified: String::new(),
        fetched_unix: now,
        releases: vec![
            release("v1.4-rc.2", true, "2026-12-16"),
            release("v1.4-rc.1", true, "2026-12-14"),
            release("v1.3.1", false, "2026-12-11"),
        ],
    }
}
