// SPDX-License-Identifier: GPL-3.0-or-later
//! Folders on this PC that a cloud program keeps, to offer; and this PC's name.
//! Nothing here chooses anything.

use super::store::clean_name;
use crate::core::logs;
use crate::core::userenv::UserEnv;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub name: &'static str,
    pub dir: PathBuf,
}

/// The folders Dropbox names in its own `info.json`.
fn dropbox(info: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(info) else {
        return Vec::new();
    };
    let Ok(all) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    ["personal", "business"]
        .iter()
        .filter_map(|kind| all.get(kind)?.get("path")?.as_str().map(PathBuf::from))
        .collect()
}

/// Cloud folders that exist. Asks the disks, so it is called off the UI thread.
pub fn suggestions(user: &UserEnv) -> Vec<Place> {
    let mut found: Vec<(&'static str, PathBuf)> = Vec::new();
    for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        found.extend(user.path(var).map(|dir| ("OneDrive", dir)));
    }
    let home = user.path(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let mut infos: Vec<PathBuf> = ["LOCALAPPDATA", "APPDATA"]
        .iter()
        .filter_map(|v| Some(user.path(v)?.join("Dropbox").join("info.json")))
        .collect();
    infos.extend(home.iter().map(|h| h.join(".dropbox").join("info.json")));
    for info in infos {
        found.extend(dropbox(&info).into_iter().map(|dir| ("Dropbox", dir)));
    }
    if let Some(home) = &home {
        for (name, folder) in [
            ("OneDrive", "OneDrive"),
            ("Dropbox", "Dropbox"),
            ("Google Drive", "Google Drive"),
            ("Google Drive", "My Drive"),
            ("Nextcloud", "Nextcloud"),
            ("Syncthing", "Sync"),
        ] {
            found.push((name, home.join(folder)));
        }
    }
    // Google Drive shows itself as a drive of its own.
    if cfg!(windows) && user.is_real() {
        for letter in b'D'..=b'Z' {
            let dir = PathBuf::from(format!("{}:\\My Drive", letter as char));
            found.push(("Google Drive", dir));
        }
    }
    let mut out: Vec<Place> = Vec::new();
    for (name, dir) in found {
        if dir.is_dir() && !out.iter().any(|p| p.dir == dir) {
            out.push(Place { name, dir });
        }
    }
    out
}

/// What the system calls this PC; the player can write something else in Settings.
pub fn pc_name(user: &UserEnv) -> String {
    let name = if cfg!(windows) {
        user.get("COMPUTERNAME").unwrap_or_default()
    } else if user.is_real() {
        logs::host_name(
            &user.get("HOSTNAME").unwrap_or_default(),
            Path::new("/proc/sys/kernel/hostname"),
        )
    } else {
        user.get("HOSTNAME").unwrap_or_default()
    };
    let name = clean_name(&name);
    if name.is_empty() {
        "This PC".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    #[test]
    fn only_folders_that_exist_are_offered() {
        let home = temp_dir("sync-places");
        let user = UserEnv::sandbox(&home);
        assert_eq!(suggestions(&user), []);
        assert_eq!(pc_name(&user), "This PC");

        let (one, drop) = (home.join("Cloud One"), home.join("Box"));
        for dir in [&one, &drop, &home.join("Sync"), &home.join(".dropbox")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            home.join(".dropbox/info.json"),
            serde_json::json!({"personal": {"path": drop}}).to_string(),
        )
        .unwrap();
        let user = user
            .with("OneDrive", &one.to_string_lossy())
            .with("OneDriveConsumer", &one.to_string_lossy())
            .with("OneDriveCommercial", &home.join("gone").to_string_lossy())
            .with(
                if cfg!(windows) { "COMPUTERNAME" } else { "HOSTNAME" },
                "DESK",
            );
        let names: Vec<_> = suggestions(&user)
            .into_iter()
            .map(|p| (p.name, p.dir))
            .collect();
        assert_eq!(
            names,
            [
                ("OneDrive", one),
                ("Dropbox", drop),
                ("Syncthing", home.join("Sync"))
            ]
        );
        assert_eq!(pc_name(&user), "DESK");
        std::fs::remove_dir_all(home).unwrap();
    }
}
