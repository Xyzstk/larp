// SPDX-License-Identifier: GPL-3.0-or-later
//! Mods. LARP's loader reads `.dll` and `.asi` files from three folders, in this
//! order: `mods` in the Larp folder, `mods` beside `larp.exe` (`bin\mods`), and
//! `%LOCALAPPDATA%\larp\mods`. A file name it has loaded from an earlier folder is
//! skipped in a later one. `LARP_NO_MODS=1` switches the whole loader off.
//!
//! On Linux it is the same loader in the same larp.exe, run under Proton, so the
//! third folder is that profile folder inside LARP's Proton prefix
//! (`larp::places` says where).
//!
//! A file is switched off by adding `.off` to its name and on again by removing it.
//!
//! A script hook installed as a proxy library beside `larp.exe` is not a mod of that
//! loader: Windows loads it when the game starts. The launcher reports it and leaves
//! it alone.

use super::Os;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Which of the folders the loader reads, in the order it reads them.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// `mods` in the Larp folder.
    #[default]
    Larp,
    /// `mods` beside `larp.exe`.
    Bin,
    /// `%LOCALAPPDATA%\larp\mods`: the player's own, shared by every Larp folder.
    Profile,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Larp, Place::Bin, Place::Profile];

    /// The folder as the player knows it on this system.
    pub fn label(self) -> &'static str {
        self.label_on(Os::current())
    }

    pub fn label_on(self, os: Os) -> &'static str {
        match (self, os) {
            (Place::Larp, Os::Windows) => "Larp\\mods",
            (Place::Bin, Os::Windows) => "Larp\\bin\\mods",
            (Place::Profile, Os::Windows) => "%LOCALAPPDATA%\\larp\\mods",
            (Place::Larp, Os::Linux) => "Larp/mods",
            (Place::Bin, Os::Linux) => "Larp/bin/mods",
            (Place::Profile, Os::Linux) => "AppData/Local/larp/mods in the Proton prefix",
        }
    }

    pub fn about(self) -> &'static str {
        match (self, Os::current()) {
            (Place::Larp, _) => "In the Larp folder. Read first.",
            (Place::Bin, _) => "Beside larp.exe. Read second.",
            (Place::Profile, Os::Windows) => {
                "In your Windows profile, shared by every Larp folder. Read last."
            }
            (Place::Profile, Os::Linux) => {
                "In the Windows profile inside LARP's Proton prefix, shared by every Larp folder. Read last."
            }
        }
    }
}

/// The three folders of one Larp folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folders {
    pub larp: PathBuf,
    pub bin: PathBuf,
    /// `None` when it is not known.
    pub profile: Option<PathBuf>,
}

impl Folders {
    pub fn of(larp_root: &Path, profile: Option<PathBuf>) -> Self {
        Self {
            larp: larp_root.join("mods"),
            bin: larp_root.join("bin").join("mods"),
            profile,
        }
    }

    pub fn get(&self, place: Place) -> Option<&Path> {
        match place {
            Place::Larp => Some(&self.larp),
            Place::Bin => Some(&self.bin),
            Place::Profile => self.profile.as_deref(),
        }
    }

    /// The folders that are known, in the loader's order.
    pub fn each(&self) -> impl Iterator<Item = (Place, &Path)> {
        Place::ALL
            .into_iter()
            .filter_map(|p| self.get(p).map(|dir| (p, dir)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mod {
    /// File name without the `.off` / `.disabled` suffix.
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub size: u64,
    pub place: Place,
    /// Switched on, but a file of the same name in this earlier folder is switched
    /// on too: the loader takes that one and skips this.
    pub shadowed_by: Option<Place>,
}

const OFF_SUFFIXES: [&str; 2] = [".off", ".disabled"];

fn loadable(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".dll") || n.ends_with(".asi")
}

/// Mods in `dir`, by name. Folders and other files (data a mod keeps) are not listed.
pub fn list(dir: &Path) -> Vec<Mod> {
    list_in(dir, Place::Larp)
}

fn list_in(dir: &Path, place: Place) -> Vec<Mod> {
    let mut out: Vec<Mod> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let lower = file.to_ascii_lowercase();
            let (name, enabled) = match OFF_SUFFIXES.iter().find(|s| lower.ends_with(*s)) {
                Some(s) => (file[..file.len() - s.len()].to_owned(), false),
                None => (file.clone(), true),
            };
            loadable(&name).then(|| Mod {
                name,
                path: e.path(),
                enabled,
                size: e.metadata().map(|m| m.len()).unwrap_or(0),
                place,
                shadowed_by: None,
            })
        })
        .collect();
    out.sort_by_key(|m| m.name.to_ascii_lowercase());
    out
}

/// The mods of all three folders, folder by folder in the loader's order.
pub fn list_all(folders: &Folders) -> Vec<Mod> {
    let mut out: Vec<Mod> = Vec::new();
    for (place, dir) in folders.each() {
        // Two of the three can be one folder (a Larp folder set up that way): once only.
        if folders.each().any(|(p, d)| p < place && d == dir) {
            continue;
        }
        for mut m in list_in(dir, place) {
            if m.enabled {
                m.shadowed_by = out
                    .iter()
                    .find(|earlier| earlier.enabled && earlier.name.eq_ignore_ascii_case(&m.name))
                    .map(|earlier| earlier.place);
            }
            out.push(m);
        }
    }
    out
}

/// Renames the file so LARP loads it (`enabled`) or skips it. Returns the new path.
pub fn set_enabled(m: &Mod, enabled: bool) -> Result<PathBuf, String> {
    if m.enabled == enabled {
        return Ok(m.path.clone());
    }
    let dir = m.path.parent().ok_or("The mod has no folder.")?;
    let target = dir.join(if enabled {
        m.name.clone()
    } else {
        format!("{}.off", m.name)
    });
    if target.exists() {
        return Err(format!(
            "{} already exists; remove one of the two copies first.",
            target.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    fs::rename(&m.path, &target)
        .map_err(|e| format!("Could not rename {}: {e}. Close the game first.", m.name))?;
    Ok(target)
}

/// Copies a `.dll` or `.asi` file the player dropped on the Mods page into the
/// `target` folder. Nothing is replaced: a mod of the same name (on or off, in any
/// of the three folders) has to be removed first, because the loader would only
/// ever take one of the two.
pub fn add(folders: &Folders, target: Place, source: &Path) -> Result<String, String> {
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("That is not a file.")?;
    if !source.is_file() {
        return Err(format!("{name} is not a file."));
    }
    if !loadable(&name) {
        return Err(format!("{name} is not a .dll or .asi file."));
    }
    let dir = folders
        .get(target)
        .ok_or_else(|| format!("{} is not known on this system.", target.label()))?;
    if let Some(there) = list_all(folders)
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(&name))
    {
        return Err(format!(
            "A mod named {name} is already in {}.",
            there.place.label()
        ));
    }
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", target.label()))?;
    // Copied under a name the game does not load, and given its own name only when
    // the whole file is there: a copy that stops halfway leaves no broken mod.
    let (tmp, dest) = (dir.join(format!("{name}.launcher-tmp")), dir.join(&name));
    let copied = fs::copy(source, &tmp)
        .and_then(|_| super::failpoint::check("mod copy", &name))
        .and_then(|_| fs::rename(&tmp, &dest));
    if let Err(e) = copied {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not copy {name}: {e}"));
    }
    Ok(name)
}

/// The file name a script hook uses to be loaded with the game: Windows looks for
/// this library beside the program before it looks in its own folders.
const HOOK_PROXY: &str = "xinput1_4.dll";

/// A script hook installed beside `larp.exe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinHook {
    /// The proxy library, as it is spelled on disk.
    pub proxy: PathBuf,
    /// Entries in `bin\plugins` and `bin\scripts`, the folders such a hook loads from.
    pub plugins: usize,
    pub scripts: usize,
}

impl BinHook {
    /// What the Mods page says about it.
    pub fn note(&self) -> String {
        let count = |n: usize, folder: &str| match n {
            0 => None,
            1 => Some(format!("1 entry in bin\\{folder}")),
            n => Some(format!("{n} entries in bin\\{folder}")),
        };
        let with: Vec<String> = [
            count(self.plugins, "plugins"),
            count(self.scripts, "scripts"),
        ]
        .into_iter()
        .flatten()
        .collect();
        format!(
            "{} is beside larp.exe{}. Windows loads it when the game starts, whatever LARP's own loader does, so \"Start without any mods\" does not switch it off. The launcher does not manage, rename or remove it: to take it out, follow the uninstall steps of the hook you installed.",
            self.proxy.file_name().unwrap_or_default().to_string_lossy(),
            if with.is_empty() {
                String::new()
            } else {
                format!(" (with {})", with.join(" and "))
            },
        )
    }
}

/// Looks for a script hook beside `larp.exe`. Nothing is opened, renamed or changed.
pub fn bin_hook(larp_root: &Path) -> Option<BinHook> {
    let bin = larp_root.join("bin");
    let proxy = fs::read_dir(&bin)
        .ok()?
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(HOOK_PROXY)
                && e.path().is_file()
        })?
        .path();
    let entries = |name: &str| fs::read_dir(bin.join(name)).map_or(0, |d| d.flatten().count());
    Some(BinHook {
        proxy,
        plugins: entries("plugins"),
        scripts: entries("scripts"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(dir: &Path) -> Folders {
        Folders {
            larp: dir.to_owned(),
            bin: dir.join("no-bin-mods"),
            profile: None,
        }
    }

    #[test]
    fn adds_a_dropped_mod_without_replacing_one() {
        let dir = crate::core::ziputil::temp_dir("mods-add");
        let from = dir.join("from");
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("Trainer.asi"), b"one").unwrap();
        fs::write(from.join("readme.txt"), b"text").unwrap();
        let mods = dir.join("mods");
        let add = |source: &Path| super::add(&only(&mods), Place::Larp, source);
        assert_eq!(add(&from.join("Trainer.asi")).unwrap(), "Trainer.asi");
        assert_eq!(fs::read(mods.join("Trainer.asi")).unwrap(), b"one");
        // The same name again, also when the first copy is switched off: refused, nothing replaced.
        fs::write(from.join("Trainer.asi"), b"two").unwrap();
        assert!(add(&from.join("Trainer.asi")).is_err());
        set_enabled(&list(&mods)[0], false).unwrap();
        assert!(add(&from.join("trainer.ASI")).is_err());
        assert_eq!(fs::read(mods.join("Trainer.asi.off")).unwrap(), b"one");
        assert!(add(&from.join("readme.txt")).is_err());
        assert!(add(&from).is_err());
        assert_eq!(list(&mods).len(), 1);
    }

    #[test]
    fn lists_toggles_and_adds_in_all_three_folders() {
        let dir = crate::core::ziputil::temp_dir("mods-three");
        let root = dir.join("Larp");
        let folders = Folders::of(&root, Some(dir.join("profile/larp/mods")));
        assert_eq!(folders.larp, root.join("mods"));
        assert_eq!(folders.bin, root.join("bin").join("mods"));
        for (folder, file) in [
            (&folders.larp, "Shared.asi"),
            (&folders.larp, "RootOnly.dll.off"),
            (&folders.bin, "BesideExe.dll"),
            (&folders.bin, "Shared.asi"),
            (folders.profile.as_ref().unwrap(), "Mine.asi"),
            (folders.profile.as_ref().unwrap(), "shared.ASI"),
            (folders.profile.as_ref().unwrap(), "RootOnly.dll"),
            (folders.profile.as_ref().unwrap(), "notes.txt"),
        ] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join(file), "x").unwrap();
        }
        let all = list_all(&folders);
        let view: Vec<(Place, &str, bool, Option<Place>)> = all
            .iter()
            .map(|m| (m.place, m.name.as_str(), m.enabled, m.shadowed_by))
            .collect();
        assert_eq!(
            view,
            [
                (Place::Larp, "RootOnly.dll", false, None),
                (Place::Larp, "Shared.asi", true, None),
                (Place::Bin, "BesideExe.dll", true, None),
                // The loader has this name from Larp\mods already.
                (Place::Bin, "Shared.asi", true, Some(Place::Larp)),
                (Place::Profile, "Mine.asi", true, None),
                // Its namesake in Larp\mods is switched off, so this one is loaded.
                (Place::Profile, "RootOnly.dll", true, None),
                (Place::Profile, "shared.ASI", true, Some(Place::Larp)),
            ],
            "every folder is listed, in the order the loader reads them"
        );

        // Off and on work where the file is.
        let mine = all.iter().find(|m| m.name == "Mine.asi").unwrap();
        let off = set_enabled(mine, false).unwrap();
        assert_eq!(off, folders.profile.as_ref().unwrap().join("Mine.asi.off"));
        let beside = all.iter().find(|m| m.name == "BesideExe.dll").unwrap();
        assert_eq!(
            set_enabled(beside, false).unwrap(),
            folders.bin.join("BesideExe.dll.off")
        );
        // With the copy in Larp\mods off, the next folder's copy is the one loaded.
        set_enabled(&all[1], false).unwrap();
        let again = list_all(&folders);
        let shared: Vec<(Place, bool, Option<Place>)> = again
            .iter()
            .filter(|m| m.name.eq_ignore_ascii_case("Shared.asi"))
            .map(|m| (m.place, m.enabled, m.shadowed_by))
            .collect();
        assert_eq!(
            shared,
            [
                (Place::Larp, false, None),
                (Place::Bin, true, None),
                (Place::Profile, true, Some(Place::Bin)),
            ]
        );

        // A dropped file goes to the folder asked for, and never beside a namesake
        // in another of the three.
        let from = dir.join("from");
        fs::create_dir_all(&from).unwrap();
        for file in ["New.asi", "Mine.asi", "Other.dll"] {
            fs::write(from.join(file), "new").unwrap();
        }
        assert_eq!(
            add(&folders, Place::Profile, &from.join("New.asi")).unwrap(),
            "New.asi"
        );
        assert!(folders.profile.as_ref().unwrap().join("New.asi").is_file());
        assert_eq!(
            add(&folders, Place::Bin, &from.join("Other.dll")).unwrap(),
            "Other.dll"
        );
        assert!(folders.bin.join("Other.dll").is_file());
        let refused = add(&folders, Place::Larp, &from.join("Mine.asi")).unwrap_err();
        assert!(refused.contains(Place::Profile.label()), "{refused}");
        // Each folder is named the way this system writes paths.
        for place in Place::ALL {
            assert!(!place.label_on(Os::Linux).contains('\\'), "{place:?}");
            assert!(!place.label_on(Os::Windows).contains('/'), "{place:?}");
        }
        assert!(!folders.larp.join("Mine.asi").exists());

        // Where the profile folder is not known, the other two still work.
        let two = Folders::of(&root, None);
        assert!(list_all(&two).iter().all(|m| m.place != Place::Profile));
        assert!(
            add(&two, Place::Profile, &from.join("New.asi"))
                .unwrap_err()
                .contains("not known")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reports_a_script_hook_beside_the_program_and_leaves_it_alone() {
        let dir = crate::core::ziputil::temp_dir("mods-hook");
        let root = dir.join("Larp");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/larp.exe"), "MZ").unwrap();
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::write(root.join("mods/Plain.asi"), "x").unwrap();
        assert_eq!(bin_hook(&root), None, "mods alone are not a hook");
        // The folders without the proxy library are not loaded by anything.
        fs::create_dir_all(root.join("bin/plugins")).unwrap();
        assert_eq!(bin_hook(&root), None);

        fs::write(root.join("bin/XInput1_4.dll"), "proxy").unwrap();
        fs::write(root.join("bin/plugins/one.asi"), "p").unwrap();
        fs::write(root.join("bin/plugins/two.asi"), "p").unwrap();
        fs::create_dir_all(root.join("bin/scripts/pack")).unwrap();
        let hook = bin_hook(&root).expect("the hook is seen");
        assert_eq!(hook.proxy.file_name().unwrap(), "XInput1_4.dll");
        assert_eq!((hook.plugins, hook.scripts), (2, 1));
        let note = hook.note();
        assert!(
            note.contains("XInput1_4.dll")
                && note.contains("2 entries in bin\\plugins")
                && note.contains("1 entry in bin\\scripts")
                && note.contains("does not switch it off"),
            "{note}"
        );
        // It is not one of the loader's mods, and looking at it changed nothing.
        let all = list_all(&Folders::of(&root, None));
        assert_eq!(all.len(), 1);
        assert_eq!(fs::read(root.join("bin/XInput1_4.dll")).unwrap(), b"proxy");
        assert!(root.join("bin/plugins/two.asi").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_and_toggles_mods() {
        let dir = crate::core::ziputil::temp_dir("mods");
        for f in [
            "Zeta.asi",
            "alpha.dll",
            "Bench.dll.off",
            "Old.ASI.disabled",
            "notes.txt",
            "Bench.ini",
            "data.off",
        ] {
            fs::write(dir.join(f), "x").unwrap();
        }
        fs::create_dir_all(dir.join("folder.dll")).unwrap();
        let mods = list(&dir);
        let view: Vec<(&str, bool)> = mods.iter().map(|m| (m.name.as_str(), m.enabled)).collect();
        assert_eq!(
            view,
            [
                ("alpha.dll", true),
                ("Bench.dll", false),
                ("Old.ASI", false),
                ("Zeta.asi", true)
            ]
        );

        let off = set_enabled(&mods[0], false).unwrap();
        assert_eq!(off.file_name().unwrap(), "alpha.dll.off");
        let on = set_enabled(&mods[2], true).unwrap();
        assert_eq!(on.file_name().unwrap(), "Old.ASI");
        assert_eq!(
            set_enabled(&mods[3], true).unwrap(),
            mods[3].path,
            "already on: nothing to do"
        );
        let again: Vec<(String, bool)> = list(&dir)
            .into_iter()
            .map(|m| (m.name, m.enabled))
            .collect();
        assert_eq!(
            again,
            [
                ("alpha.dll".into(), false),
                ("Bench.dll".into(), false),
                ("Old.ASI".into(), true),
                ("Zeta.asi".into(), true)
            ]
        );

        // Two copies of one mod: refuse rather than overwrite.
        fs::write(dir.join("Bench.dll"), "y").unwrap();
        let bench_off = list(&dir)
            .into_iter()
            .find(|m| m.name == "Bench.dll" && !m.enabled)
            .unwrap();
        assert!(
            set_enabled(&bench_off, true)
                .unwrap_err()
                .contains("already exists")
        );
        assert!(list(&dir.join("missing")).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_mod_that_could_not_be_copied_whole_is_not_left_to_be_loaded() {
        use crate::core::failpoint;
        let dir = crate::core::ziputil::temp_dir("mods-half");
        let from = dir.join("from");
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("Trainer.asi"), b"one").unwrap();
        let mods = dir.join("mods");
        let add = |source: &Path| super::add(&only(&mods), Place::Larp, source);
        failpoint::arm(&["mod copy Trainer.asi"]);
        let failed = add(&from.join("Trainer.asi"));
        failpoint::disarm();
        assert!(failed.is_err());
        assert_eq!(
            fs::read_dir(&mods).unwrap().count(),
            0,
            "no file is left, least of all one the game would load"
        );
        assert_eq!(add(&from.join("Trainer.asi")).unwrap(), "Trainer.asi");
        assert_eq!(fs::read(mods.join("Trainer.asi")).unwrap(), b"one");
        fs::remove_dir_all(dir).unwrap();
    }
}
