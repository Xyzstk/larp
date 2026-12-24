// SPDX-License-Identifier: GPL-3.0-or-later
//! The variables that say where a player's own folders are (`HOME`, the `XDG_*`
//! folders, `LOCALAPPDATA`, LARP's `LARP_*` folder overrides).
//!
//! Everything that finds a player's file asks here, never `std::env` itself. The
//! program proper is given the real environment; tests and `--demo` are given a
//! made-up player whose home is a folder of their own, so on no system can they
//! read or change a real player's settings, saves or mods.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserEnv {
    /// `None`: the environment this process was started with.
    vars: Option<BTreeMap<String, String>>,
}

impl UserEnv {
    /// The environment of the person running the launcher.
    pub fn real() -> Self {
        Self { vars: None }
    }

    /// A made-up player whose home folder is `home`. Nothing else is set, so every
    /// folder worked out from it lies under `home`.
    pub fn sandbox(home: &Path) -> Self {
        let text = |p: PathBuf| p.to_string_lossy().into_owned();
        let vars = [
            ("HOME", text(home.to_owned())),
            ("USERPROFILE", text(home.to_owned())),
            ("LOCALAPPDATA", text(home.join("AppData").join("Local"))),
        ];
        Self {
            vars: Some(vars.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
        }
    }

    pub fn is_real(&self) -> bool {
        self.vars.is_none()
    }

    /// With one more variable set. The result is always a made-up player: adding to
    /// the real environment gives one that knows only `name`.
    pub fn with(mut self, name: &str, value: &str) -> Self {
        self.vars
            .get_or_insert_with(BTreeMap::new)
            .insert(name.to_owned(), value.to_owned());
        self
    }

    /// The value of `name`; a variable that is set but empty counts as not set.
    pub fn get(&self, name: &str) -> Option<String> {
        match &self.vars {
            Some(vars) => vars.get(name).cloned(),
            None => std::env::var(name).ok(),
        }
        .filter(|v| !v.is_empty())
    }

    /// A filesystem path from `name`, preserving non-Unicode OS strings.
    /// Empty values are treated as unset.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        match &self.vars {
            Some(vars) => vars
                .get(name)
                .filter(|value| !value.is_empty())
                .map(|value| PathBuf::from(value.as_str())),
            None => path_from_os(std::env::var_os(name)),
        }
    }
}

fn path_from_os(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_os_path_is_unset() {
        assert_eq!(path_from_os(Some(OsString::new())), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_os_path_is_preserved() {
        use std::os::unix::ffi::OsStringExt;

        let value = OsString::from_vec(vec![b'/', b't', b'm', b'p', b'/', 0xFF]);
        let expected = PathBuf::from(value.clone());
        assert_eq!(path_from_os(Some(value)), Some(expected));
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_os_path_is_preserved() {
        use std::os::windows::ffi::OsStringExt;

        let value = OsString::from_wide(&[0xD800]);
        let expected = PathBuf::from(value.clone());
        assert_eq!(path_from_os(Some(value)), Some(expected));
    }

    #[test]
    fn a_made_up_player_knows_only_its_own_folder() {
        let home = Path::new("made-up-home");
        let user = UserEnv::sandbox(home);
        assert!(!user.is_real() && UserEnv::real().is_real());
        assert_eq!(user.path("HOME").as_deref(), Some(home));
        assert_eq!(
            user.path("LOCALAPPDATA"),
            Some(home.join("AppData").join("Local"))
        );
        // PATH is set for every process; the made-up player does not see it.
        assert!(UserEnv::real().get("PATH").is_some());
        for name in ["PATH", "XDG_CONFIG_HOME", "LARP_HOME", "WINEPREFIX"] {
            assert_eq!(user.get(name), None, "{name}");
        }
        let user = user.with("LARP_HOME", "/games/larp").with("EMPTY", "");
        assert_eq!(user.get("LARP_HOME").as_deref(), Some("/games/larp"));
        assert_eq!(user.get("EMPTY"), None, "set but empty is not set");
        assert!(!UserEnv::real().with("A", "b").is_real());
    }
}
