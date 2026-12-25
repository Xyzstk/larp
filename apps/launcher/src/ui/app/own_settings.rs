// SPDX-License-Identifier: GPL-3.0-or-later
//! The player's own file of `LARP_*` lines, opened in a text editor: `user.env`, on
//! Linux `launch.ini`. What is written there by hand is taken over again before the
//! launcher writes the file itself.

use super::{App, NoticeKind};
use crate::core::inifile::KeyValueFile;
use crate::core::settings_schema::Target;
use crate::core::{Os, larp, links};
use std::io::Write;
use std::path::Path;

/// The one line of a new file, a comment for `os`.
fn first_line(os: Os) -> &'static str {
    match os {
        Os::Windows => {
            "# Your own settings for LARP, read at every start: one NAME=value on each line. A line that starts with # does nothing.\r\n"
        }
        Os::Linux => {
            "; Your own settings for LARP, read at every start: one NAME = value on each line. A line that starts with ; does nothing.\n"
        }
    }
}

/// Makes the file with `line` in it. One that is there is never touched.
fn make_if_missing(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::File::create_new(path) {
        Ok(mut file) => file.write_all(line.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

impl App {
    /// Opens the file for editing, and makes it first when there is none.
    pub fn open_variables_file(&mut self) {
        if !self.larp_installed() {
            self.notify(
                NoticeKind::Error,
                "LARP is not installed yet. Open Versions to install it.",
            );
            return;
        }
        let path = self.places().env_file;
        if let Err(e) = make_if_missing(&path, first_line(self.os)) {
            self.notify(
                NoticeKind::Error,
                format!("Could not make {}: {e}", path.display()),
            );
            return;
        }
        let result = if self.dry_open {
            self.opened.push(path.to_string_lossy().into_owned());
            Ok(())
        } else {
            links::open_text_file(&path, self.open_failed())
        };
        self.report(result, |_| String::new());
    }

    /// Takes over what the file says now. The launcher writes it whole, from what it
    /// read last, so without this a line added by hand meanwhile would be lost.
    pub(super) fn reread_variables(&mut self) {
        let at = self.places();
        let read = KeyValueFile::load(&at.env_file, larp::env_dialect(self.os));
        self.unreadable.retain(|(target, _)| *target != Target::Env);
        match read {
            Ok(file) if file != self.env => {
                self.env = file;
                self.refresh_folder_display(at.wine_prefix.as_deref());
                // The text fields show what is in the file.
                self.edits.clear();
            }
            Ok(_) => {}
            Err(e) => self.unreadable.push((
                Target::Env,
                format!(
                    "{} could not be read ({e}), so the launcher will not change it.",
                    at.env_file.display()
                ),
            )),
        }
    }
}
