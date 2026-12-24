// SPDX-License-Identifier: GPL-3.0-or-later
//! What the recommended settings replaced: which line of which file, as it was and as
//! it was written. One choice can be in two files (`options.ini` and F10's, or a
//! variable and F10's), so the files are changed together, and one choice is put back
//! as a whole or not at all.

use super::config::ConsoleProfile;
use super::gamesettings::{GameFile, Store};
use super::inifile::{Dialect, KeyValueFile};
use super::{Os, failpoint, larp};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A line of a settings file as it is, with its place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptLine {
    at: usize,
    text: String,
}

impl KeptLine {
    pub(crate) fn find(lines: &[String], wanted: impl Fn(&str) -> bool) -> Vec<KeptLine> {
        let all = lines.iter().enumerate().filter(|(_, l)| wanted(l));
        all.map(|(at, l)| KeptLine {
            at,
            text: l.clone(),
        })
        .collect()
    }

    /// The same text, wherever it is. F10 ends its lines its own way.
    fn same(a: &[KeptLine], b: &[KeptLine]) -> bool {
        let text = |l: &[KeptLine]| l.iter().map(|l| l.text.trim().to_owned()).collect::<Vec<_>>();
        text(a) == text(b)
    }

    /// Puts `kept` in the place of `now`, both lines of one key. Lines that are still
    /// there keep their place; others go back to the one they had.
    pub(crate) fn put(lines: &mut Vec<String>, now: &[KeptLine], kept: &[KeptLine], nl: &str) {
        let in_place = now.len() == kept.len();
        if !in_place {
            for line in now.iter().rev() {
                lines.remove(line.at);
            }
        }
        for (i, line) in kept.iter().enumerate() {
            if in_place {
                lines[now[i].at].clone_from(&line.text);
            } else {
                lines.insert(line.at.min(lines.len()), line.text.clone());
            }
        }
        // The last line of a file may have no ending, any other needs one.
        let last = lines.len().saturating_sub(1);
        for line in &mut lines[..last] {
            if !line.ends_with('\n') {
                line.push_str(nl);
            }
        }
    }
}

/// A file with settings, in the order they are written: F10's before the variables,
/// so that a choice moved between them is never in neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum At {
    Settings,
    Menu,
    Options,
    Variables,
}

impl From<Store> for At {
    fn from(store: Store) -> At {
        match store {
            Store::Settings => At::Settings,
            Store::Menu => At::Menu,
        }
    }
}

/// The folders of one installation and one profile, with links followed, so that two
/// spellings of a path are the same and another installation is not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folders {
    larp: PathBuf,
    profile: PathBuf,
    variables: PathBuf,
}

impl Folders {
    pub fn of(larp: &Path, profile: &Path, variables: &Path) -> Folders {
        Folders {
            larp: real(larp),
            profile: real(profile),
            variables: real(variables),
        }
    }

    fn file(&self, at: At) -> PathBuf {
        match at {
            At::Settings => self.profile.join(Store::Settings.file_name()),
            At::Menu => self.profile.join(Store::Menu.file_name()),
            At::Options => self.larp.join("options.ini"),
            At::Variables => self.variables.clone(),
        }
    }
}

/// `path` with links followed as far as it exists.
fn real(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = std::fs::canonicalize(at) {
            // Windows gives `\\?\D:\...`; the player is shown the path in messages.
            let plain = found
                .to_str()
                .and_then(|s| s.strip_prefix(r"\\?\"))
                .filter(|s| s.as_bytes().get(1) == Some(&b':'))
                .map(PathBuf::from);
            let mut out = plain.unwrap_or(found);
            out.extend(missing.iter().rev());
            return out;
        }
        let (Some(up), Some(name)) = (at.parent(), at.file_name()) else {
            return path.to_owned();
        };
        missing.push(name);
        at = up;
    }
}

/// One line that was changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    file: At,
    key: String,
    /// The lines of the key before; none when it was not in the file.
    lines: Vec<KeptLine>,
    was: Option<String>,
    /// The lines of the key as they were written, and their value. `None`: noted by a
    /// version that kept the value alone.
    set: Option<Vec<KeptLine>>,
    now: Option<String>,
}

/// The lines of one choice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// The choice, as the table of recommended settings names it.
    pub key: String,
    pub writes: Vec<Write>,
}

/// One time the recommended settings were set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub folders: Folders,
    /// The files are being written. A record still marked so was cut short, and any
    /// of its lines may not have been written.
    pub pending: bool,
    /// The console before and after, if it was changed. Noted once it is in use.
    pub console: Option<(ConsoleProfile, ConsoleProfile)>,
    pub groups: Vec<Group>,
}

/// What became of a choice that was to be put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    Done,
    /// It had not been written.
    Nothing,
    /// The player may have changed a line, or a legacy record cannot prove it
    /// is still ours, so all of them stay.
    Newer,
}

#[derive(Clone, Debug, PartialEq)]
enum Text {
    Game(GameFile),
    Lines(KeyValueFile),
}

impl Text {
    fn value(&self, key: &str) -> Option<String> {
        match self {
            Text::Game(f) => f.get(key).map(str::to_owned),
            Text::Lines(f) => f.get(key),
        }
    }
    fn lines_of(&self, key: &str) -> Vec<KeptLine> {
        match self {
            Text::Game(f) => f.lines_of(key),
            Text::Lines(f) => f.lines_of(key),
        }
    }
    /// Whether the lines of `key` are still `kept`, which gave `value`. A comment or a
    /// second line of the player's makes them the player's own. `menu_style.ini` has no
    /// comments, and F10 writes all of it anew, so there the value alone tells. For other
    /// files, a legacy record without the written lines cannot prove they are still ours.
    fn is(&self, key: &str, kept: Option<&[KeptLine]>, value: &Option<String>) -> bool {
        let written_anew = matches!(self, Text::Game(f) if f.store() == Store::Menu);
        self.value(key) == *value
            && (written_anew
                || kept.is_some_and(|kept| KeptLine::same(&self.lines_of(key), kept)))
    }
}

struct Open {
    at: At,
    read: Text,
    text: Text,
}

/// The settings files of one installation as they are now, and as they are to be.
/// Nothing is written before `save`.
pub struct Files {
    folders: Folders,
    os: Os,
    open: Vec<Open>,
}

impl Files {
    pub fn new(folders: &Folders, os: Os) -> Files {
        Files {
            folders: folders.clone(),
            os,
            open: Vec::new(),
        }
    }

    fn read(&self, at: At) -> Result<Text, String> {
        let path = self.folders.file(at);
        match at {
            At::Settings => GameFile::load(&path, Store::Settings).map(Text::Game),
            At::Menu => GameFile::load(&path, Store::Menu).map(Text::Game),
            At::Options => KeyValueFile::load(&path, Dialect::Ini).map(Text::Lines),
            At::Variables => {
                KeyValueFile::load(&path, larp::env_dialect(self.os)).map(Text::Lines)
            }
        }
        .map_err(|e| format!("Could not read {}: {e}", path.display()))
    }

    fn text(&mut self, at: At) -> Result<&mut Text, String> {
        let i = match self.open.iter().position(|o| o.at == at) {
            Some(i) => i,
            None => {
                let read = self.read(at)?;
                self.open.push(Open {
                    at,
                    text: read.clone(),
                    read,
                });
                self.open.len() - 1
            }
        };
        Ok(&mut self.open[i].text)
    }

    /// Sets a line (`None`: back to the default). Gives what that replaces, if anything.
    pub fn set(
        &mut self,
        file: At,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<Write>, String> {
        let text = self.text(file)?;
        let (was, lines) = (text.value(key), text.lines_of(key));
        match text {
            Text::Game(f) => f.set(key, value),
            Text::Lines(f) => f.set_or_remove(key, value),
        }
        let (now, set) = (text.value(key), text.lines_of(key));
        Ok((lines != set).then(|| Write {
            file,
            key: key.to_owned(),
            lines,
            was,
            set: Some(set),
            now,
        }))
    }

    /// Puts the lines of one choice back, all or none. `cut_short`: some of them may
    /// not have been written.
    pub fn put_back(&mut self, group: &Group, cut_short: bool) -> Result<Back, String> {
        let mut written = Vec::new();
        for write in &group.writes {
            let text = self.text(write.file)?;
            if text.is(&write.key, write.set.as_deref(), &write.now) {
                written.push(write);
            } else if !(cut_short && text.is(&write.key, Some(&write.lines), &write.was)) {
                return Ok(Back::Newer);
            }
        }
        for write in &written {
            match self.text(write.file)? {
                Text::Game(f) => f.put_lines(&write.key, &write.lines),
                Text::Lines(f) => f.put_lines(&write.key, &write.lines),
            }
        }
        Ok(if written.is_empty() {
            Back::Nothing
        } else {
            Back::Done
        })
    }

    /// Writes every file that changes, each as a whole. On a failure, also says
    /// whether one was written before it.
    pub fn save(mut self) -> Result<(), (bool, String)> {
        self.open.sort_by_key(|o| o.at);
        let mut any = false;
        for open in self.open.iter().filter(|o| o.text != o.read) {
            let path = self.folders.file(open.at);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let failed = |any, e: std::io::Error| {
                (any, format!("Could not write {}: {e}", path.display()))
            };
            if self.read(open.at).map_err(|e| (any, e))? != open.read {
                return Err((
                    any,
                    format!("{} was changed by another program just now.", path.display()),
                ));
            }
            failpoint::check("write", &name)
                .and_then(|_| match &open.text {
                    Text::Game(f) => f.save(&path),
                    Text::Lines(f) => f.save(&path),
                })
                .map_err(|e| failed(any, e))?;
            any = true;
            failpoint::check("written", &name).map_err(|e| failed(any, e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;

    fn put_back(before: &str, key: &str, value: Option<&str>, since: fn(String) -> String) -> String {
        let mut file = KeyValueFile::parse(before, Dialect::Ini);
        let lines = file.lines_of(key);
        file.set_or_remove(key, value);
        let mut file = KeyValueFile::parse(&since(file.to_string()), Dialect::Ini);
        file.put_lines(key, &lines);
        file.to_string()
    }

    #[test]
    fn lines_go_back_to_their_place_with_their_comments() {
        let same = |s: String| s;
        for before in [
            "a = 1\r\nb = 2 ; mine\r\nc = 3\r\n",
            "b = 2",
            "a = 1\nb = 2",
            "b = 1\na = 1\nb = 2\n",
            "a = 1\n",
        ] {
            for value in [None, Some("9")] {
                assert_eq!(put_back(before, "b", value, same), before, "{value:?}");
            }
        }
        // The rest of the file is as the player has it now.
        let shorter = |s: String| s.replace("a = 1\n", "") + "d = 4";
        assert_eq!(
            put_back("a = 1\nc = 3\nb = 2\n", "b", None, shorter),
            "c = 3\nd = 4\nb = 2\n"
        );
    }

    #[test]
    fn legacy_raw_lines_cannot_be_proven_by_value_but_menu_lines_can() {
        let key = "stream_budget";
        let value = Some("4000".to_owned());
        let known = Text::Lines(KeyValueFile::parse(
            "stream_budget = 4000 ; tried\n",
            Dialect::Ini,
        ));
        let kept = known.lines_of(key);
        assert!(known.is(key, Some(&kept), &value));
        assert!(!known.is(key, None, &value));
        for text in [
            "stream_budget = 4000 ; newer choice\n",
            "stream_budget = 4000 ; tried\nstream_budget = 4000\n",
        ] {
            let raw = Text::Lines(KeyValueFile::parse(text, Dialect::Ini));
            assert_eq!(raw.value(key), value);
            assert!(!raw.is(key, None, &value));
            assert!(!raw.is(key, Some(&kept), &value));
        }
        let settings = Text::Game(GameFile::parse(
            "upscaler_mode = balanced ; newer comment\n",
            Store::Settings,
        ));
        let value = Some("balanced".to_owned());
        assert_eq!(settings.value("upscaler_mode"), value);
        assert!(!settings.is("upscaler_mode", None, &value));

        let menu = Text::Game(GameFile::parse("stream_budget=4000\n", Store::Menu));
        assert!(menu.is(key, None, &Some("4000".to_owned())));
        assert!(!menu.is(key, None, &Some("5000".to_owned())));
    }

    #[test]
    fn a_file_that_changes_at_the_last_moment_is_not_written_over() {
        let dir = temp_dir("rec-moment");
        let folders = Folders::of(&dir, &dir.join("data").join("1"), &dir.join("user.env"));
        let options = dir.join("options.ini");
        std::fs::write(&options, "frame_rate = 30\nstream_budget = 5000\n").unwrap();
        let mut files = Files::new(&folders, Os::Windows);
        files.set(At::Options, "stream_budget", None).unwrap();
        std::fs::write(&options, "frame_rate = 60\nstream_budget = 5000\n").unwrap();
        let (written, why) = files.save().unwrap_err();
        assert!(!written && why.contains("options.ini"), "{why}");
        assert_eq!(
            std::fs::read_to_string(&options).unwrap(),
            "frame_rate = 60\nstream_budget = 5000\n"
        );
        // The profile folder is known by the same name once it is there.
        std::fs::create_dir_all(dir.join("data").join("1")).unwrap();
        let again = Folders::of(&dir, &dir.join("data").join("1"), &dir.join("user.env"));
        assert_eq!(folders, again);
    }
}
