// SPDX-License-Identifier: GPL-3.0-or-later
//! The question of the first setup how the game is to open: over the whole screen or in
//! a window. The answer is LARP's own setting for it (`display_mode`, "Window mode" in
//! Settings and in F10). Who has settings or saves already is not asked, and nothing of
//! theirs is changed.

use super::App;
use crate::core::gamesettings::Store;
use crate::core::saves;
use crate::core::settings_schema::Setting;

const DISPLAY_MODE: &str = "LARP_DISPLAY_MODE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Folder,
    Game,
    Window,
    Look,
}

pub struct FirstWindow {
    /// Whether the setup has this question.
    pub asked: bool,
    /// The marked answer.
    pub full_screen: bool,
}

impl Default for FirstWindow {
    fn default() -> Self {
        Self {
            asked: false,
            full_screen: true,
        }
    }
}

impl App {
    /// The steps of the first setup; `onboarding_step` is the place in it.
    pub fn setup_steps(&self) -> &'static [SetupStep] {
        use SetupStep::{Folder, Game, Look, Window};
        if self.first_window.asked {
            &[Folder, Game, Window, Look]
        } else {
            &[Folder, Game, Look]
        }
    }

    pub(super) fn see_whether_window_is_asked(&mut self) {
        self.first_window.asked = !self.cfg.onboarded && !self.has_settings();
    }

    /// Whether there are saves or settings in the data folder in use, or a window mode
    /// among the variables.
    fn has_settings(&self) -> bool {
        let data = self.places().data;
        let files = [Store::Settings.file_name(), Store::Menu.file_name()];
        let variable = Setting::by_key(DISPLAY_MODE).and_then(|s| self.variable(s));
        saves::any(&data)
            || std::fs::read_dir(&data)
                .into_iter()
                .flatten()
                .flatten()
                .any(|profile| files.iter().any(|f| profile.path().join(f).exists()))
            || variable.is_some()
            || self
                .set_elsewhere
                .iter()
                .any(|(key, _)| *key == DISPLAY_MODE)
    }

    /// Writes the answer of the first setup into LARP's settings, as soon as there is a
    /// LARP. Until then the launcher keeps it.
    pub(super) fn write_first_window(&mut self) {
        let Some(full_screen) = self.cfg.first_full_screen else {
            return;
        };
        if !self.larp_installed() || self.profile().is_none() || self.game_open() {
            return;
        }
        // A LARP folder chosen since then may have been played from.
        let Some(setting) = Setting::by_key(DISPLAY_MODE) else {
            return;
        };
        if !self.has_settings() {
            let mode = if full_screen {
                "borderless"
            } else {
                "windowed"
            };
            if !self.set_setting(setting, Some(mode)) {
                return;
            }
        }
        self.cfg.first_full_screen = None;
        self.save_cfg();
    }
}
