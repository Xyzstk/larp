// SPDX-License-Identifier: GPL-3.0-or-later
//! The game, as described by the player's own files. The title, version, icon and
//! banner are read from `appxmanifest.xml` in the folder the player chooses and the
//! images it names. Nothing about any game is compiled into the launcher.

use super::Os;
use super::userenv::UserEnv;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameInfo {
    pub dir: PathBuf,
    pub title: String,
    pub version: String,
    pub exe: PathBuf,
    /// Square logo, when the manifest names one that exists.
    pub icon: Option<PathBuf>,
    /// Wide splash or tile image, when the manifest names one that exists.
    pub hero: Option<PathBuf>,
}

/// Finds a file in `dir` by name, ignoring case (manifests are written on Windows).
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
        })
}

/// A file the manifest names, only if it stays inside the game folder. Also tries the
/// `name.scale-100.ext` form that packages use for images.
fn resource(dir: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim().replace('\\', "/");
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains(':')
        || rel.split('/').any(|c| c == ".." || c.is_empty())
    {
        return None;
    }
    let mut at = dir.to_owned();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        if i + 1 < parts.len() {
            at = at.join(part);
        } else if let Some(found) = find_file(&at, part) {
            return Some(found);
        } else if let Some((stem, ext)) = part.rsplit_once('.') {
            return ["scale-100", "scale-200", "scale-400"]
                .iter()
                .find_map(|s| find_file(&at, &format!("{stem}.{s}.{ext}")));
        }
    }
    None
}

/// Reads the game folder. Errors say what the player should do next.
pub fn read(dir: &Path) -> Result<GameInfo, String> {
    if !dir.is_dir() {
        return Err("That folder does not exist.".into());
    }
    let manifest = find_file(dir, "appxmanifest.xml").ok_or("There is no appxmanifest.xml in this folder. Choose the folder that contains appxmanifest.xml and the game's executable.")?;
    let bytes =
        std::fs::read(&manifest).map_err(|e| format!("Could not read appxmanifest.xml: {e}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("appxmanifest.xml could not be read ({e})."))?;
    let by_name = |name: &str| {
        doc.descendants()
            .find(|n| n.is_element() && n.tag_name().name() == name)
    };
    let text_of = |name: &str| {
        by_name(name)
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|t| !t.is_empty() && !t.starts_with("ms-resource:"))
            .map(str::to_owned)
    };

    let app = by_name("Application").ok_or("appxmanifest.xml names no application.")?;
    let exe_name = app
        .attribute("Executable")
        .filter(|e| !e.is_empty())
        .ok_or("appxmanifest.xml names no executable.")?;
    let exe = resource(dir, exe_name)
        .ok_or_else(|| format!("The game's executable ({exe_name}) is not in this folder."))?;

    let visual = by_name("VisualElements");
    let attr = |name: &str| {
        visual
            .and_then(|v| v.attribute(name))
            .filter(|v| !v.starts_with("ms-resource:"))
    };
    let title = text_of("DisplayName")
        .or_else(|| attr("DisplayName").map(str::to_owned))
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Game".into());
    let version = by_name("Identity")
        .and_then(|i| i.attribute("Version"))
        .unwrap_or("")
        .to_owned();
    let child_attr = |element: &str, name: &str| by_name(element).and_then(|n| n.attribute(name));
    let icon = [
        attr("Square150x150Logo"),
        attr("Square44x44Logo"),
        by_name("Logo").and_then(|n| n.text()),
    ]
    .into_iter()
    .flatten()
    .find_map(|rel| resource(dir, rel));
    let hero = [
        child_attr("SplashScreen", "Image"),
        child_attr("DefaultTile", "Wide310x150Logo"),
        attr("Square150x150Logo"),
    ]
    .into_iter()
    .flatten()
    .find_map(|rel| resource(dir, rel));
    Ok(GameInfo {
        dir: dir.to_owned(),
        title,
        version,
        exe,
        icon,
        hero,
    })
}

/// Where a game is looked for. On Windows: the `XboxGames` folder the Xbox app makes
/// on each drive. On Linux: that folder on each mounted drive, and `Games` in the
/// home folder.
pub fn usual_roots(os: Os, user: &UserEnv) -> Vec<PathBuf> {
    match os {
        Os::Windows => (b'C'..=b'Z')
            .map(|letter| PathBuf::from(format!("{}:\\XboxGames", letter as char)))
            .filter(|p| p.is_dir())
            .collect(),
        Os::Linux => linux_roots(Path::new("/"), user),
    }
}

/// Where drives are mounted on Linux: by hand under `/mnt`, by the desktop under
/// `/media/<user>` or `/run/media/<user>`. `top` is `/` (a folder of their own in tests).
pub fn linux_roots(top: &Path, user: &UserEnv) -> Vec<PathBuf> {
    let mut mounts = vec![top.join("mnt")];
    if let Some(name) = user.get("USER") {
        mounts.push(top.join("media").join(&name));
        mounts.push(top.join("run").join("media").join(&name));
    }
    let mut out = Vec::new();
    for mount in mounts {
        let mut drives: Vec<PathBuf> = std::fs::read_dir(&mount)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("XboxGames"))
            .filter(|games| games.is_dir())
            .collect();
        drives.sort();
        out.extend(drives);
    }
    out.extend(
        user.path("HOME")
            .map(|home| home.join("Games"))
            .filter(|games| games.is_dir()),
    );
    out
}

/// Game folders under `roots`: `<root>/<name>/Content` or `<root>/<name>` when it reads
/// as a game (a manifest and the executable it names). Which game it is plays no part.
pub fn find_under(roots: &[PathBuf]) -> Vec<GameInfo> {
    let mut found = Vec::new();
    for root in roots {
        let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        for folder in folders {
            if let Some(info) = [folder.join("Content"), folder]
                .iter()
                .find_map(|dir| read(dir).ok())
            {
                found.push(info);
            }
        }
    }
    found
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    /// A stand-in game folder with a made-up title: the launcher knows no real one.
    pub(crate) fn fake_game(dir: &Path) {
        std::fs::create_dir_all(dir.join("Assets")).unwrap();
        std::fs::write(
            dir.join("appxmanifest.xml"),
            "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\r\n  <Identity Name=\"Example.Studio.SampleTitle\" Version=\"1.0.2.1\" />\r\n  <Properties><DisplayName>Sample Title</DisplayName><Logo>store.png</Logo></Properties>\r\n  <Applications><Application Id=\"App\" Executable=\"sample_title.exe\">\r\n    <uap:VisualElements DisplayName=\"Sample Title\" Square150x150Logo=\"Assets\\Logo150.png\" Square44x44Logo=\"logo44.png\">\r\n      <uap:SplashScreen Image=\"SPLASH.png\" /><uap:DefaultTile Wide310x150Logo=\"wide.png\" />\r\n    </uap:VisualElements></Application></Applications>\r\n</Package>\r\n",
        )
        .unwrap();
        std::fs::write(dir.join("sample_title.exe"), b"MZ stub").unwrap();
        std::fs::write(dir.join("Assets/logo150.scale-100.png"), b"png").unwrap();
        std::fs::write(dir.join("splash.png"), b"png").unwrap();
    }

    #[test]
    fn reads_title_version_and_images_from_the_players_folder() {
        let dir = temp_dir("game");
        fake_game(&dir);
        let g = read(&dir).unwrap();
        assert_eq!(g.title, "Sample Title");
        assert_eq!(g.version, "1.0.2.1");
        assert_eq!(g.exe.file_name().unwrap(), "sample_title.exe");
        assert_eq!(
            g.icon
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_lowercase(),
            "logo150.scale-100.png"
        );
        assert_eq!(
            g.hero
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_lowercase(),
            "splash.png"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explains_what_is_missing() {
        let dir = temp_dir("game-bad");
        assert!(
            read(&dir.join("nope"))
                .unwrap_err()
                .contains("does not exist")
        );
        assert!(read(&dir).unwrap_err().contains("no appxmanifest.xml"));
        fake_game(&dir);
        std::fs::remove_file(dir.join("sample_title.exe")).unwrap();
        assert!(read(&dir).unwrap_err().contains("sample_title.exe"));
        std::fs::write(dir.join("appxmanifest.xml"), "<Package><broken").unwrap();
        assert!(read(&dir).unwrap_err().contains("could not be read"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn falls_back_to_the_folder_name_and_never_leaves_the_folder() {
        let dir = temp_dir("game-res");
        let game = dir.join("My Game Folder");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(dir.join("outside.png"), b"png").unwrap();
        std::fs::write(game.join("g.exe"), b"MZ").unwrap();
        std::fs::write(
            game.join("AppxManifest.xml"),
            "<Package><Properties><DisplayName>ms-resource:AppName</DisplayName><Logo>..\\outside.png</Logo></Properties><Applications><Application Executable=\"g.exe\"><VisualElements DisplayName=\"ms-resource:AppName\" Square150x150Logo=\"C:\\Windows\\x.png\"><SplashScreen Image=\"/etc/passwd\"/></VisualElements></Application></Applications></Package>",
        )
        .unwrap();
        let g = read(&game).unwrap();
        assert_eq!(g.title, "My Game Folder");
        assert_eq!(g.version, "");
        assert_eq!(g.icon, None);
        assert_eq!(g.hero, None);
        // An executable outside the folder is refused too.
        std::fs::write(game.join("AppxManifest.xml"), "<Package><Applications><Application Executable=\"..\\evil.exe\"/></Applications></Package>").unwrap();
        assert!(read(&game).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linux_looks_on_mounted_drives_and_in_the_home_folder() {
        let top = temp_dir("linux-roots");
        let home = top.join("home/alex");
        for dir in [
            "mnt/d/XboxGames",
            "mnt/c/Windows",
            "mnt/e/XboxGames",
            "media/alex/USB/XboxGames",
            "media/someone-else/USB/XboxGames",
            "run/media/alex/Deck Card/XboxGames",
            "home/alex/Games",
        ] {
            std::fs::create_dir_all(top.join(dir)).unwrap();
        }
        let alex = UserEnv::sandbox(&home).with("USER", "alex");
        assert_eq!(
            linux_roots(&top, &alex),
            [
                top.join("mnt/d/XboxGames"),
                top.join("mnt/e/XboxGames"),
                top.join("media/alex/USB/XboxGames"),
                top.join("run/media/alex/Deck Card/XboxGames"),
                home.join("Games"),
            ]
        );
        // A game in one of them is found the usual way.
        fake_game(&top.join("mnt/e/XboxGames/Sample Title/Content"));
        let found = find_under(&linux_roots(&top, &alex));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Sample Title");
        // With no user name known, only /mnt and the home folder are looked in.
        assert_eq!(linux_roots(&top, &UserEnv::sandbox(&home)).len(), 3);
        // Windows: only folders that exist are returned, whatever this PC has.
        assert!(
            usual_roots(Os::Windows, &alex)
                .iter()
                .all(|p| p.ends_with("XboxGames"))
        );
        std::fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn finds_game_folders_in_the_usual_layout() {
        let root = temp_dir("game-find");
        fake_game(&root.join("First").join("Content"));
        fake_game(&root.join("Second"));
        std::fs::create_dir_all(root.join("Empty").join("Content")).unwrap();
        std::fs::write(root.join("file.txt"), b"x").unwrap();
        let found = find_under(&[root.clone(), root.join("missing")]);
        let dirs: Vec<_> = found.iter().map(|g| g.dir.clone()).collect();
        assert_eq!(
            dirs,
            [root.join("First").join("Content"), root.join("Second")]
        );
        assert_eq!(found[0].title, "Sample Title");
    }
}
