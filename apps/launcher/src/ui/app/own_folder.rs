// SPDX-License-Identifier: GPL-3.0-or-later
//! The Larp folder the launcher sits in, when another one is set.

use super::{App, Confirm, NoticeKind};
use crate::core::own_folder::{self, Declined, Offer};
use crate::core::{larp, saves};
use std::path::{Path, PathBuf};

/// How many answers are remembered.
const REMEMBERED: usize = 20;

#[derive(Default)]
pub struct OwnFolder {
    /// The Larp folder this launcher sits in or beside.
    pub root: Option<PathBuf>,
    /// What Home asks about it.
    pub offer: Option<Offer>,
}

impl OwnFolder {
    /// The player chose `root`. If the launcher sits in another folder, that one is
    /// not brought up again for the build it holds now.
    fn remember_choice(&self, root: &Path, declined: &mut Vec<Declined>) {
        let Some(own) = &self.root else {
            return;
        };
        let name = own.to_string_lossy().into_owned();
        declined.retain(|d| d.root != name);
        if !own_folder::same_folder(own, root) {
            declined.insert(
                0,
                Declined {
                    root: name,
                    build: own_folder::build(own),
                },
            );
            declined.truncate(REMEMBERED);
        }
    }
}

impl App {
    pub(super) fn look_at_own_folder(&mut self) {
        let used = self.larp_root();
        self.own_folder.offer = self.own_folder.root.as_deref().and_then(|own| {
            own_folder::offer(own, &used, self.os, &self.cfg.own_folder_declined)
        });
    }

    /// "Keep" on Home.
    pub fn keep_larp_root(&mut self) {
        let root = self.larp_root();
        self.own_folder
            .remember_choice(&root, &mut self.cfg.own_folder_declined);
        self.own_folder.offer = None;
        self.save_cfg();
    }

    /// Switches to the exact path and, for an unplayed build, brings the old settings.
    pub(super) fn use_larp_root_path(
        &mut self,
        path: &Path,
        carry_from: Option<(&Path, Option<&str>)>,
    ) -> Result<Vec<String>, String> {
        let check_root = || {
            if larp::is_root(path, self.os) {
                Ok(())
            } else {
                let marker = larp::package_markers(self.os)[0];
                Err(format!(
                    "That folder is not a Larp folder (it has no {marker})"
                ))
            }
        };
        check_root()?;
        if self.settings_frozen {
            return Err("The launcher's settings file could not be read at startup".to_owned());
        }
        let root = path
            .to_str()
            .ok_or_else(|| "The Larp folder path is not valid Unicode".to_owned())?;
        let mut cfg = self.cfg.clone();
        cfg.larp_root = root.to_owned();
        self.own_folder
            .remember_choice(path, &mut cfg.own_folder_declined);
        self.remember_root(path, &mut cfg);

        let commit = || {
            // The new folder could disappear while settings are being carried.
            check_root()?;
            cfg.save(&self.dirs)
                .map_err(|e| format!("Could not save the launcher's settings: {e}"))
        };
        let brought = match carry_from {
            Some((old, profile)) => {
                let say = |text: String| self.console.push(format!("[launcher] {text}"));
                own_folder::carry_settings_said(
                    old, path, self.os, &self.user, profile, &say, commit,
                )?
            }
            None => {
                commit()?;
                Vec::new()
            }
        };

        self.cfg = cfg;
        if let Some(g) = &self.game {
            let _ = larp::write_game_dir(path, &g.dir);
        }
        self.reload_files();
        self.notify(
            NoticeKind::Success,
            format!("Using the LARP in {}.", path.display()),
        );
        Ok(brought)
    }

    pub(super) fn larp_root_switch_failed(&mut self, error: String) {
        self.notify(
            NoticeKind::Error,
            format!("{error}. The Larp folder was not changed."),
        );
    }

    /// "Use" on Home. Settings and saves are in the Larp folder, so a folder nobody
    /// has played from gets the settings, and the player is asked about the saves.
    pub fn use_own_folder(&mut self) {
        let Some(offer) = self.own_folder.offer.clone() else {
            return;
        };
        if self.task.is_some() || self.game_open() {
            self.notify(
                NoticeKind::Error,
                "Close the game and wait for other jobs before changing the Larp folder.",
            );
            return;
        }
        let (old, new) = (offer.used, offer.root);
        let profile = self.profile();
        let from = larp::places(&old, self.os, &self.user);
        let unplayed =
            own_folder::unplayed(&from, &larp::places(&new, self.os, &self.user));
        let carry_from =
            (offer.used_build.is_some() && unplayed).then_some((old.as_path(), profile.as_deref()));
        let brought = match self.use_larp_root_path(&new, carry_from) {
            Ok(brought) => brought,
            Err(e) => {
                self.larp_root_switch_failed(e);
                return;
            }
        };
        if offer.used_build.is_none() {
            return;
        }
        if !unplayed {
            self.notify(
                NoticeKind::Info,
                format!(
                    "This folder has been played from, so its own settings and saves are used. Those in {} are still there.",
                    old.display()
                ),
            );
            return;
        }
        if !brought.is_empty() {
            self.notify(
                NoticeKind::Success,
                format!(
                    "Your settings and records came along ({}). The old folder was not changed. Mods are not copied.",
                    brought.join(", ")
                ),
            );
        }
        let Some(profile) = profile.filter(|_| self.data_dir() != from.data) else {
            return;
        };
        let theirs = from.data.join(&profile);
        if !theirs.join("saves").is_dir() {
            return;
        }
        // For later, should the answer be no.
        self.old_saves_input = old.to_string_lossy().into_owned();
        match saves::look_in(&theirs, &profile) {
            Ok(found) => self.confirm = Some(Confirm::BringInSaves(found)),
            Err(e) => self.notify(NoticeKind::Error, e),
        }
    }
}
