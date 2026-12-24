// SPDX-License-Identifier: GPL-3.0-or-later
//! PLAY after the launcher was closed while it replaced the saves: `saves` and `storage`
//! may be of different days, or one of them missing. The game is not started with them
//! before the player has chosen.

use super::{App, NoticeKind};
use crate::core::{saves, timefmt};

impl App {
    /// Whether the saves are half replaced; the question is up then.
    pub(super) fn asks_about_saves(&mut self) -> bool {
        self.unfinished = saves::unfinished(&self.data_dir(), &self.dirs.save_backups());
        self.unfinished.is_some()
    }

    /// Goes back to the saves from before, then on to the game. Where there were none
    /// the half ones are set aside, and the player brings the saves in again first.
    pub fn go_back_to_saves(&mut self) {
        let Some(asked) = self.unfinished.take() else {
            return;
        };
        if self.game_open() {
            self.notify(NoticeKind::Error, "Close the game before restoring saves.");
            return;
        }
        if self.sync_holds_saves() {
            return;
        }
        let backups = self.dirs.save_backups();
        let result = saves::go_back(&self.data_dir(), &backups, timefmt::now_unix());
        self.backups = saves::list(&backups);
        let set_aside = matches!(result, Ok(true));
        let done = self.report(result, |_| {
            if set_aside {
                "The unfinished saves were set aside. Bring your saves in again before you play. With save sync on, PLAY does that.".to_owned()
            } else {
                "The saves from before are back.".to_owned()
            }
        });
        match done {
            Some(false) => self.play(),
            Some(true) => {}
            None => self.unfinished = Some(asked),
        }
    }

    /// Starts the game with the saves as they are.
    pub fn play_with_these_saves(&mut self) {
        if self.unfinished.take().is_none() {
            return;
        }
        let kept = saves::keep_as_is(&self.data_dir());
        if self.report(kept, |_| String::new()).is_some() {
            self.play();
        }
    }
}
