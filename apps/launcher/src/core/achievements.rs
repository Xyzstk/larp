// SPDX-License-Identifier: GPL-3.0-or-later
//! Local achievements. LARP records progress in `achievements.txt` in the profile
//! folder as `<id><tab><percent>` lines. Names, descriptions and icons are never
//! part of the launcher: they come from an optional pack the player supplies
//! (`achievements.json` with icons beside it), and without one only numbers show.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Achievement {
    pub id: u32,
    /// 0 to 100.
    pub percent: u8,
    pub name: Option<String>,
    pub description: Option<String>,
    pub icon: Option<PathBuf>,
}

impl Achievement {
    pub fn unlocked(&self) -> bool {
        self.percent >= 100
    }
    pub fn title(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("Achievement {}", self.id))
    }
}

/// Parses LARP's progress file. Lines that are not `<id> <percent>` are skipped.
pub fn parse_progress(text: &str) -> BTreeMap<u32, u8> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let id = it.next()?.parse().ok()?;
            let pct: f32 = it.next()?.trim_end_matches('%').parse().ok()?;
            Some((id, pct.clamp(0.0, 100.0) as u8))
        })
        .collect()
}

#[derive(Deserialize)]
struct PackEntry {
    id: u32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Deserialize)]
struct Pack {
    achievements: Vec<PackEntry>,
}

/// Progress from the profile folders under `data_dir`, joined with the player's pack
/// when `pack_dir` has one. With a pack, achievements not started yet are listed too.
pub fn load(data_dir: &Path, pack_dir: Option<&Path>) -> Vec<Achievement> {
    let mut progress = BTreeMap::new();
    for profile in std::fs::read_dir(data_dir).into_iter().flatten().flatten() {
        if let Ok(text) = std::fs::read_to_string(profile.path().join("achievements.txt")) {
            for (id, pct) in parse_progress(&text) {
                let slot = progress.entry(id).or_insert(0u8);
                *slot = (*slot).max(pct);
            }
        }
    }
    let pack: Option<(PathBuf, Pack)> = pack_dir.and_then(|dir| {
        let text = std::fs::read_to_string(dir.join("achievements.json")).ok()?;
        Some((dir.to_owned(), serde_json::from_str(&text).ok()?))
    });
    let mut out: BTreeMap<u32, Achievement> = progress
        .iter()
        .map(|(&id, &percent)| {
            (
                id,
                Achievement {
                    id,
                    percent,
                    name: None,
                    description: None,
                    icon: None,
                },
            )
        })
        .collect();
    if let Some((dir, pack)) = pack {
        for e in pack.achievements {
            let entry = out.entry(e.id).or_insert(Achievement {
                id: e.id,
                percent: 0,
                name: None,
                description: None,
                icon: None,
            });
            entry.name = e.name.filter(|n| !n.trim().is_empty());
            entry.description = e.description.filter(|n| !n.trim().is_empty());
            // An icon is a plain file name inside the pack folder.
            entry.icon = e
                .icon
                .filter(|i| !i.contains(['/', '\\', ':']) && i != "..")
                .map(|i| dir.join(i))
                .filter(|p| p.is_file());
        }
    }
    out.into_values().collect()
}

/// Why every achievement shows as a number, and what to do about it. `pack` is the
/// chosen pack folder, empty for none.
pub fn missing_names(pack: &str) -> String {
    const FORMAT: &str = r#"The file looks like this: {"achievements":[{"id":1,"name":"...","description":"...","icon":"1.png"}]}, with the icons beside it."#;
    if pack.is_empty() {
        return format!("LARP records only a number and a percentage for each achievement. To see names and pictures, choose a folder that has an achievements.json. {FORMAT}");
    }
    let file = Path::new(pack).join("achievements.json");
    match std::fs::read_to_string(&file) {
        Err(_) => format!("The chosen folder has no achievements.json that can be read. {FORMAT}"),
        Ok(text) => match serde_json::from_str::<Pack>(&text) {
            Err(e) => format!("achievements.json in the chosen folder cannot be used: {e}. {FORMAT}"),
            Ok(_) => "achievements.json in the chosen folder has no names for these achievements.".to_owned(),
        },
    }
}

/// `(unlocked, total)`.
pub fn summary(list: &[Achievement]) -> (usize, usize) {
    (list.iter().filter(|a| a.unlocked()).count(), list.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_why_there_are_no_names() {
        assert!(missing_names("").contains("choose a folder"));
        let dir = crate::core::ziputil::temp_dir("ach-names");
        let said = || missing_names(&dir.to_string_lossy());
        assert!(said().contains("has no achievements.json"), "{}", said());
        std::fs::write(dir.join("achievements.json"), "[1,").unwrap();
        assert!(said().contains("cannot be used"), "{}", said());
        std::fs::write(dir.join("achievements.json"), r#"{"achievements":[]}"#).unwrap();
        assert!(said().contains("has no names"), "{}", said());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_larps_progress_file() {
        let p = parse_progress(
            "# id\tpercent, written by the layer\n1\t100\n13\t28\n15 44%\nbad line\n99\tabc\n7\t250\n",
        );
        assert_eq!(
            p.into_iter().collect::<Vec<_>>(),
            [(1, 100), (7, 100), (13, 28), (15, 44)]
        );
    }

    #[test]
    fn shows_numbers_alone_and_names_only_from_a_players_pack() {
        let dir = crate::core::ziputil::temp_dir("ach");
        let data = dir.join("data");
        std::fs::create_dir_all(data.join("P1")).unwrap();
        std::fs::write(data.join("P1/achievements.txt"), "1\t100\n2\t40\n").unwrap();
        let plain = load(&data, None);
        assert_eq!(plain.len(), 2);
        assert_eq!(plain[0].title(), "Achievement 1");
        assert_eq!(summary(&plain), (1, 2));

        let pack = dir.join("pack");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join("one.png"), "png").unwrap();
        std::fs::write(pack.join("achievements.json"), r#"{"achievements":[{"id":1,"name":"First Steps","description":"Start.","icon":"one.png"},{"id":2,"name":" ","icon":"..\\..\\secret.png"},{"id":3,"name":"Later"}]}"#).unwrap();
        let named = load(&data, Some(&pack));
        assert_eq!(named.len(), 3);
        assert_eq!(named[0].title(), "First Steps");
        assert_eq!(
            named[0].icon.as_deref(),
            Some(pack.join("one.png").as_path())
        );
        assert_eq!(named[1].title(), "Achievement 2");
        assert_eq!(
            named[1].icon, None,
            "an icon outside the pack folder is ignored"
        );
        assert_eq!((named[2].title().as_str(), named[2].percent), ("Later", 0));
        assert_eq!(summary(&named), (1, 3));
        assert!(load(&dir.join("none"), Some(&dir.join("none"))).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
