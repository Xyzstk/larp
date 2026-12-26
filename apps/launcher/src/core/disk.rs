// SPDX-License-Identifier: GPL-3.0-or-later
//! How much disk the folders take that grow by themselves, and which part of the
//! compiled shaders nothing installed here uses any more.
//!
//! Left over is only what the names say for sure:
//!
//! - `pipelines\blobs-windows-v1-<card>-<driver>-<mode>` of a driver that is not
//!   installed, when the same card has a folder for one that is.
//! - `pipelines\blobs` and `pipelines\blobs-pix` on Windows, from before each driver had
//!   a folder, when there is one for a driver that is installed.
//! - What a clearing that was cut short had already moved aside.
//!
//! The rest of the cache stays: a compiled shader does not say which version made it. On
//! Linux nothing is left over in this sense, as the names there do not give the driver.
//! Links are neither followed nor removed. Counting reads every folder, so it is never
//! done on the UI thread.

use super::carry::{CacheAt, Held};
use super::config::AppDirs;
use super::download::CANCELLED;
use super::{Os, failpoint, larp};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The folder beside the drivers' folders that what is cleared is moved to first.
const ASIDE: &str = "cleared-by-launcher.tmp";
const DRIVER_FOLDER: &str = "blobs-windows-v1-";
/// The folders of versions that did not tell drivers apart.
const OLD_FOLDERS: [&str; 2] = ["blobs", "blobs-pix"];

/// What a folder holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    /// Something could not be read, so it is at least this much.
    pub at_least: bool,
}

impl Size {
    fn add(&mut self, other: Size) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.at_least |= other.at_least;
    }
}

/// Adds up the files under `dir`, which may be a link itself; links in it are left out. A
/// folder that is not there is empty.
pub fn size_of(dir: &Path) -> Size {
    let mut size = Size::default();
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return size,
        Err(_) => {
            size.at_least = true;
            return size;
        }
    }
    let mut todo = vec![dir.to_owned()];
    while let Some(at) = todo.pop() {
        let Ok(entries) = fs::read_dir(&at) else {
            size.at_least = true;
            continue;
        };
        for entry in entries {
            let Ok((kind, entry)) = entry.and_then(|e| Ok((e.file_type()?, e))) else {
                size.at_least = true;
                continue;
            };
            if kind.is_dir() {
                todo.push(entry.path());
            } else if kind.is_file() {
                match entry.metadata() {
                    Ok(meta) => size.bytes = size.bytes.saturating_add(meta.len()),
                    Err(_) => size.at_least = true,
                }
            }
        }
    }
    size
}

/// The folders that grow, and what it takes to tell which shaders are left over.
#[derive(Clone, Debug)]
pub struct Folders {
    os: Os,
    /// The cache folder, and the two parts of it with compiled shaders.
    pub cache: PathBuf,
    shaders: CacheAt,
    /// `None` where the logs share a folder with other files.
    logs: Option<PathBuf>,
    own: AppDirs,
    /// The versions of the installed graphics drivers, as Windows writes them.
    drivers: Vec<String>,
}

/// What one line of the page says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub name: &'static str,
    pub size: Size,
}

/// What [`clear`] would delete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Leftovers {
    pub folders: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage {
    pub lines: Vec<Line>,
    pub leftovers: Leftovers,
}

impl Folders {
    pub fn of(places: &larp::Places, shaders: CacheAt, own: &AppDirs, os: Os, drivers: Vec<String>) -> Self {
        let logs = places.logs_dir();
        Self {
            os,
            cache: places.cache.clone(),
            shaders,
            logs: (logs.file_name() == Some("logs".as_ref())).then_some(logs),
            own: own.clone(),
            drivers,
        }
    }

    /// Counts everything. Slow: tens of thousands of files.
    pub fn count(&self) -> Usage {
        let game_data = self.cache.join("dstorage");
        let mut compiled = size_of(&self.shaders.shaders);
        if self.shaders.pipelines != self.shaders.shaders {
            compiled.add(size_of(&self.shaders.pipelines));
        }
        let mut rest = Size::default();
        for entry in fs::read_dir(&self.cache).into_iter().flatten().flatten() {
            let path = entry.path();
            if [&self.shaders.shaders, &self.shaders.pipelines, &game_data].contains(&&path) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => rest.add(size_of(&path)),
                Ok(kind) if kind.is_file() => rest.add(Size {
                    bytes: entry.metadata().map_or(0, |m| m.len()),
                    at_least: false,
                }),
                Ok(_) => {}
                Err(_) => rest.at_least = true,
            }
        }
        let mut lines = vec![
            Line { name: "Compiled shaders", size: compiled },
            Line { name: "Game data kept ready for loading", size: size_of(&game_data) },
            Line { name: "The rest of the cache", size: rest },
        ];
        if let Some(logs) = &self.logs {
            lines.push(Line { name: "Logs and crash dumps", size: size_of(logs) });
        }
        lines.push(Line { name: "Save backups", size: size_of(&self.own.save_backups()) });
        let mut packages = size_of(&self.own.downloads());
        packages.add(size_of(&self.own.reports()));
        lines.push(Line { name: "Downloaded packages and reports", size: packages });
        let found = self.leftovers();
        Usage {
            lines,
            leftovers: Leftovers {
                folders: found.len(),
                bytes: found.iter().map(|dir| size_of(dir).bytes).sum(),
            },
        }
    }

    /// The folders nothing here uses. None when the cache is reached through a link: the
    /// folder behind it may belong to something else as well.
    fn leftovers(&self) -> Vec<PathBuf> {
        let pipelines = &self.shaders.pipelines;
        let own_folder = |dir: &Path| fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
        if !own_folder(pipelines) || !pipelines.parent().is_none_or(own_folder) {
            return Vec::new();
        }
        // The type is that of the entry itself: a link to a folder is not one.
        let mut names: Vec<String> = fs::read_dir(pipelines)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        left_over(&names, self.os, &self.drivers)
            .into_iter()
            .map(|name| pipelines.join(name))
            .collect()
    }
}

/// The card and the driver a folder of pipelines is for.
fn driver_folder(name: &str) -> Option<(&str, u64)> {
    let (card, rest) = name.strip_prefix(DRIVER_FOLDER)?.split_once('-')?;
    let (driver, mode) = rest.split_once('-')?;
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    (hex(card, 64) && hex(driver, 16) && matches!(mode, "plain" | "pix"))
        .then(|| u64::from_str_radix(driver, 16).ok())
        .flatten()
        .map(|driver| (card, driver))
}

/// `32.0.15.7270` as the one number the folders are named by: 16 bits for each part.
fn driver_number(version: &str) -> Option<u64> {
    let parts: Vec<u16> = version.trim().split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    (parts.len() == 4).then(|| parts.iter().fold(0, |n, &part| n << 16 | u64::from(part)))
}

/// Which of the folders `names` beside each other are left over, see the top of the file.
fn left_over<'a>(names: &'a [String], os: Os, drivers: &[String]) -> Vec<&'a str> {
    let installed: Option<Vec<u64>> = drivers.iter().map(|d| driver_number(d)).collect();
    // With one driver unknown, a folder for it would look like one of a driver that is gone.
    let installed = installed.filter(|_| os == Os::Windows).unwrap_or_default();
    let in_use: Vec<&str> = names
        .iter()
        .filter_map(|name| driver_folder(name))
        .filter(|(_, driver)| installed.contains(driver))
        .map(|(card, _)| card)
        .collect();
    names
        .iter()
        .map(String::as_str)
        .filter(|name| match driver_folder(name) {
            Some((card, driver)) => in_use.contains(&card) && !installed.contains(&driver),
            None => *name == ASIDE || (OLD_FOLDERS.contains(name) && !in_use.is_empty()),
        })
        .collect()
}

/// Deletes what is left over and returns how much that was. Looked up anew, as a count
/// can be old. `free` is asked before each folder: an error from it (the game was
/// started) stops there. Each folder is first moved aside in one step, which Windows
/// refuses while a file in it is open, so none is ever half there under its own name.
pub fn clear(
    folders: &Folders,
    free: &dyn Fn() -> Result<(), String>,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<u64, String> {
    free()?;
    let _held = Held::of(&folders.shaders)?;
    let found: Vec<(PathBuf, u64)> = folders
        .leftovers()
        .into_iter()
        .map(|dir| {
            let bytes = size_of(&dir).bytes;
            (dir, bytes)
        })
        .collect();
    let total: u64 = found.iter().map(|f| f.1).sum();
    let aside = folders.shaders.pipelines.join(ASIDE);
    let mut done = 0;
    let result = (|| -> Result<u64, String> {
        for (dir, bytes) in found {
            free()?;
            let error = |e: io::Error| format!("Could not clear {}: {e}", dir.display());
            let gone = if dir == aside {
                aside.clone()
            } else {
                fs::create_dir_all(&aside).map_err(error)?;
                let to = (0..).map(|n: u32| aside.join(n.to_string())).find(|to| fs::symlink_metadata(to).is_err());
                let to = to.ok_or("Could not clear the old shaders.")?;
                failpoint::check("clear", "aside").and_then(|()| fs::rename(&dir, &to)).map_err(error)?;
                to
            };
            // One subfolder after the other, to be able to stop and to show how far it is.
            let parts: Vec<PathBuf> = fs::read_dir(&gone)
                .map_err(error)?
                .filter_map(|e| e.ok().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())))
                .map(|e| e.path())
                .collect();
            for (i, part) in parts.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.into());
                }
                // (A link in it is removed itself, never what it leads to.)
                fs::remove_dir_all(part).map_err(error)?;
                progress(done + bytes / parts.len() as u64 * (i as u64 + 1), total);
            }
            fs::remove_dir_all(&gone).map_err(error)?;
            done += bytes;
            progress(done, total);
        }
        Ok(done)
    })();
    // Only when it is empty.
    let _ = fs::remove_dir(&aside);
    result
}

#[cfg(test)]
mod tests {
    use super::super::ziputil::temp_dir;
    use super::*;
    use std::cell::Cell;

    const CARD: &str = "aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11";
    const OTHER: &str = "bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22";
    /// 32.0.15.7270 and the one before it, worked out by hand.
    const NEW: &str = "00200000000f1c66";
    const OLD: &str = "00200000000f1bbc";

    fn folder(card: &str, driver: &str, mode: &str) -> String {
        format!("blobs-windows-v1-{card}-{driver}-{mode}")
    }

    fn put(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; bytes]).unwrap();
    }

    fn folders(root: &Path) -> Folders {
        let cache = root.join("Larp").join("cache");
        Folders {
            os: Os::Windows,
            shaders: CacheAt { shaders: cache.join("shaders"), pipelines: cache.join("pipelines") },
            cache,
            logs: Some(root.join("Larp/logs")),
            own: AppDirs { root: root.join("own") },
            drivers: vec!["32.0.15.7270".into()],
        }
    }

    /// A cache with folders of two drivers, an old one without a driver, and saves beside it.
    fn seed(root: &Path) -> Folders {
        let f = folders(root);
        let p = &f.shaders.pipelines;
        put(&p.join(folder(CARD, NEW, "plain")).join("0a/one"), 1000);
        put(&p.join(folder(CARD, OLD, "plain")).join("0a/one"), 200);
        put(&p.join(folder(CARD, OLD, "plain")).join("0b/two"), 30);
        put(&p.join(folder(OTHER, OLD, "plain")).join("0a/one"), 4);
        put(&p.join("blobs/0a/one"), 5000);
        put(&p.join("drawn-pipelines.txt"), 60_000);
        put(&f.shaders.shaders.join("ab/cdef"), 700_000);
        put(&f.cache.join("dstorage/data.bin"), 11);
        put(&f.cache.join("images/a"), 13);
        put(&root.join("Larp/logs/play.log"), 17);
        put(&f.own.save_backups().join("saves-1.zip"), 19);
        put(&f.own.downloads().join("larp.zip"), 23);
        put(&root.join("Larp/data/GAME/saves/0001/slot.bin"), 29);
        put(&root.join("Larp/data/GAME/storage/a.cfg"), 31);
        f
    }

    #[test]
    fn a_driver_version_is_the_number_in_the_folder_names() {
        assert_eq!(driver_number("32.0.15.7270"), u64::from_str_radix(NEW, 16).ok());
        assert_eq!(driver_number(" 32.0.15.7100 "), u64::from_str_radix(OLD, 16).ok());
        for wrong in ["", "32.0.15", "32.0.15.7270.1", "32.0.15.70000", "32.0.x.1"] {
            assert_eq!(driver_number(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn only_folders_of_drivers_that_are_gone_are_left_over() {
        let current = folder(CARD, NEW, "plain");
        let names: Vec<String> = [
            current.clone(),
            folder(CARD, OLD, "plain"),
            folder(CARD, OLD, "pix"),
            // Another card, which may only be unplugged.
            folder(OTHER, OLD, "plain"),
            // Not a name the game gives.
            folder(CARD, OLD, "mine"),
            format!("blobs-windows-v1-{CARD}-{OLD}"),
            "blobs-windows-v1-x-y-plain".into(),
            "blobs".into(),
            "blobs-pix".into(),
            "blobs-0123".into(),
            "safe-pipelines".into(),
            "saves".into(),
            ASIDE.into(),
        ]
        .into();
        let of = |os, drivers: &[&str]| -> Vec<String> {
            let drivers: Vec<String> = drivers.iter().map(|d| (*d).to_owned()).collect();
            left_over(&names, os, &drivers).into_iter().map(str::to_owned).collect()
        };
        assert_eq!(
            of(Os::Windows, &["32.0.15.7270"]),
            [folder(CARD, OLD, "plain"), folder(CARD, OLD, "pix"), "blobs".into(), "blobs-pix".into(), ASIDE.into()]
        );
        // A driver nobody knows, or one without a folder yet: everything may still be wanted.
        let unsure: [&[&str]; 3] = [&[], &["32.0.15.7270", ""], &["33.0.1.1"]];
        for drivers in unsure {
            assert_eq!(of(Os::Windows, drivers), [ASIDE], "{drivers:?}");
        }
        assert_eq!(of(Os::Linux, &["32.0.15.7270"]), [ASIDE]);
    }

    #[test]
    fn each_folder_is_counted_once() {
        let dir = temp_dir("disk-count");
        let usage = seed(&dir).count();
        let bytes: Vec<(&str, u64)> = usage.lines.iter().map(|l| (l.name, l.size.bytes)).collect();
        assert_eq!(
            bytes,
            [
                ("Compiled shaders", 766_234),
                ("Game data kept ready for loading", 11),
                ("The rest of the cache", 13),
                ("Logs and crash dumps", 17),
                ("Save backups", 19),
                ("Downloaded packages and reports", 23),
            ]
        );
        assert!(usage.lines.iter().all(|l| !l.size.at_least));
        assert_eq!(usage.leftovers, Leftovers { folders: 2, bytes: 5230 });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clearing_takes_only_what_is_left_over() {
        let dir = temp_dir("disk-clear");
        let f = seed(&dir);
        let p = f.shaders.pipelines.clone();
        // From a clearing that was cut short.
        put(&p.join(ASIDE).join("0/0a/one"), 6);
        let last = Cell::new((0, 0));
        let cleared = clear(&f, &|| Ok(()), &|d, t| last.set((d, t)), &AtomicBool::new(false));
        assert_eq!(cleared, Ok(5236));
        assert_eq!(last.get(), (5236, 5236));
        for gone in ["blobs".to_owned(), folder(CARD, OLD, "plain"), ASIDE.to_owned()] {
            assert!(!p.join(&gone).exists(), "{gone}");
        }
        for kept in [
            p.join(folder(CARD, NEW, "plain")).join("0a/one"),
            p.join(folder(OTHER, OLD, "plain")).join("0a/one"),
            p.join("drawn-pipelines.txt"),
            f.shaders.shaders.join("ab/cdef"),
            f.cache.join("dstorage/data.bin"),
            f.own.save_backups().join("saves-1.zip"),
            dir.join("Larp/data/GAME/saves/0001/slot.bin"),
            dir.join("Larp/data/GAME/storage/a.cfg"),
        ] {
            assert!(kept.is_file(), "{}", kept.display());
        }
        assert_eq!(f.count().leftovers, Leftovers::default());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_is_cleared_while_the_game_runs() {
        let dir = temp_dir("disk-running");
        let f = seed(&dir);
        let before = f.count();
        let runs = || Err("The game is open.".to_owned());
        assert!(clear(&f, &runs, &|_, _| {}, &AtomicBool::new(false)).is_err());
        assert_eq!(f.count(), before);
        // Started after the first folder: the second stays whole under its own name.
        let asked = Cell::new(0);
        let later = || {
            asked.set(asked.get() + 1);
            if asked.get() < 3 { Ok(()) } else { runs() }
        };
        assert!(clear(&f, &later, &|_, _| {}, &AtomicBool::new(false)).is_err());
        assert_eq!(f.count().leftovers, Leftovers { folders: 1, bytes: 230 });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_that_cannot_be_moved_stays_whole_and_a_stopped_clearing_goes_on_later() {
        let dir = temp_dir("disk-stopped");
        let f = seed(&dir);
        failpoint::arm(&["clear aside"]);
        let failed = clear(&f, &|| Ok(()), &|_, _| {}, &AtomicBool::new(false));
        failpoint::disarm();
        assert!(failed.is_err_and(|e| e.contains("Could not clear")));
        assert_eq!(f.count().leftovers.bytes, 5230);

        let stopped = clear(&f, &|| Ok(()), &|_, _| {}, &AtomicBool::new(true));
        assert_eq!(stopped, Err(CANCELLED.to_owned()));
        assert_eq!(f.count().leftovers.bytes, 5230, "what was moved aside still counts");
        assert_eq!(clear(&f, &|| Ok(()), &|_, _| {}, &AtomicBool::new(false)), Ok(5230));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A folder link that needs no administrator. False under Wine, which makes none.
    fn link(to: &Path, at: &Path) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if std::env::var_os("WINEPREFIX").is_some() {
                eprintln!("skipped under Wine: no junctions");
                return false;
            }
            let command = format!("/C mklink /J \"{}\" \"{}\"", at.display(), to.display());
            let done = std::process::Command::new("cmd.exe").raw_arg(&command).status().unwrap();
            assert!(done.success(), "{command}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        true
    }

    #[test]
    fn links_are_neither_counted_nor_cleared() {
        let dir = temp_dir("disk-links");
        let f = seed(&dir);
        let p = f.shaders.pipelines.clone();
        let mine = dir.join("mine");
        put(&mine.join("0a/photo"), 900);
        let before = f.count();
        // In the place of a folder that would be left over, and inside of one.
        if !link(&mine, &p.join(folder(CARD, "0000000000000001", "plain"))) {
            return;
        }
        assert!(link(&mine, &p.join("blobs").join("link")));
        assert_eq!(f.count(), before);
        assert_eq!(clear(&f, &|| Ok(()), &|_, _| {}, &AtomicBool::new(false)), Ok(5230));
        assert!(mine.join("0a/photo").is_file());

        // The whole folder is a link: nothing behind it is cleared.
        let away = dir.join("away");
        put(&p.join("blobs/0a/one"), 5000);
        fs::rename(&p, &away).unwrap();
        assert!(link(&away, &p));
        assert_eq!(f.count().leftovers, Leftovers::default());
        assert_eq!(clear(&f, &|| Ok(()), &|_, _| {}, &AtomicBool::new(false)), Ok(0));
        assert!(away.join("blobs/0a/one").is_file());
        // The links go first, so that removing the folder has none to deal with.
        for at in [&p, &away.join(folder(CARD, "0000000000000001", "plain"))] {
            fs::remove_dir(at).or_else(|_| fs::remove_file(at)).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
