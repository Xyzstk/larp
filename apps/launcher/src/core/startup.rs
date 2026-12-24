// SPDX-License-Identifier: GPL-3.0-or-later
//! The time between the start of the program and its window. The window library
//! keeps the window hidden until the first picture is painted, and on Windows the
//! program has no console, so whatever holds the start up or ends it before that
//! picture leaves a player with nothing but an entry in Task Manager. This writes
//! every step to `start.log` and says so when there is no window after a while.

use super::timefmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a start may take before the player is told that it goes on.
pub const PATIENCE: Duration = Duration::from_secs(10);
/// The log is cut to its newer half at a start that finds it larger than this.
const LOG_LIMIT: usize = 64 * 1024;

/// What the launcher is busy with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Reading its own files, the Larp folder and the game folder.
    Files,
    /// Opening the window, still hidden: the graphics driver is loaded here.
    Window,
    /// Drawing the first picture. The window is shown after it.
    Picture,
    /// The window is there.
    Shown,
}

impl Step {
    fn doing(self) -> &'static str {
        match self {
            Step::Files => "reading its settings, the Larp folder and the game folder",
            Step::Window => "opening its window",
            Step::Picture => "drawing its window for the first time",
            Step::Shown => "running",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Step::Files => {
                "A folder on a network or USB drive that does not answer can hold it up, and so can a virus scanner."
            }
            _ => {
                "This is where the graphics driver starts. If it happens again, install the newest driver for your graphics card and close programs that draw over other windows (overlays, recorders)."
            }
        }
    }
}

struct State {
    step: Step,
    /// The start is over, well or not: nobody waits for the window any more.
    over: bool,
}

pub struct Startup {
    log: PathBuf,
    began: Instant,
    state: Mutex<State>,
    changed: Condvar,
}

impl Startup {
    /// Called first of all. `dir` is the launcher's own folder. A log that cannot be
    /// written does not stop the start.
    pub fn begin(dir: &Path) -> Arc<Startup> {
        let log = log_file(dir);
        let _ = std::fs::create_dir_all(dir);
        if let Ok(old) = std::fs::read(&log) {
            if old.len() > LOG_LIMIT {
                let _ = std::fs::write(&log, newer_half(&old));
            }
        }
        let startup = Arc::new(Startup {
            log,
            began: Instant::now(),
            state: Mutex::new(State {
                step: Step::Files,
                over: false,
            }),
            changed: Condvar::new(),
        });
        startup.note(&format!("launcher {} starts", crate::APP_VERSION));
        startup.note(Step::Files.doing());
        startup
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Adds a line to the log: when, which copy of the launcher, how long since its start.
    pub fn note(&self, text: &str) {
        let line = format!(
            "{} [{}] +{} ms: {}\r\n",
            timefmt::date_time(timefmt::now_unix()),
            std::process::id(),
            self.began.elapsed().as_millis(),
            text.replace(['\r', '\n'], " ")
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .and_then(|mut f| f.write_all(line.as_bytes()));
    }

    pub fn reach(&self, step: Step) {
        {
            let mut state = self.state();
            if state.step == step {
                return;
            }
            state.step = step;
            state.over |= step == Step::Shown;
        }
        self.changed.notify_all();
        self.note(match step {
            Step::Shown => "the window is there",
            other => other.doing(),
        });
    }

    /// Waits until the start is over, `patience` at most. The step it is still at
    /// when that was not enough.
    pub fn wait(&self, patience: Duration) -> Option<Step> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.state(), patience, |s| !s.over)
            .unwrap_or_else(|p| p.into_inner());
        (!state.over).then_some(state.step)
    }

    /// Lets `tell` say it, once, when there is no window after `patience`. On a
    /// thread of its own, as the one that opens the window may be the one that hangs.
    pub fn watch(self: &Arc<Self>, patience: Duration, tell: impl FnOnce(&str) + Send + 'static) {
        let startup = self.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            if let Some(step) = startup.wait(patience) {
                // The log first: a dialog may hang on the same driver.
                startup.note(&format!("no window yet, still {}", step.doing()));
                tell(&startup.slow(step, patience));
            }
        });
    }

    fn slow(&self, step: Step, patience: Duration) -> String {
        let end = if cfg!(windows) {
            "end larpcity-launcher in Task Manager"
        } else {
            "end the program larpcity-launcher"
        };
        format!(
            "The launcher was started {} seconds ago and has no window yet. It is still {}.\n\n{}\n\nYou can wait and close this message. If no window opens, {end} and start it again. LARP itself does not need the launcher: its own start files work without it.\n\n{}",
            patience.as_secs(),
            step.doing(),
            step.hint(),
            self.send_this()
        )
    }

    fn send_this(&self) -> String {
        format!("For a bug report, send this file: {}", self.log.display())
    }

    /// The start failed with `problem`, a text for the player. Logs it, and gives
    /// what to show. Nothing is said about a slow start after that.
    pub fn failed(&self, problem: &str) -> String {
        self.state().over = true;
        self.changed.notify_all();
        self.note(&format!("failed: {problem}"));
        format!("{problem}\n\n{}", self.send_this())
    }

    /// The program ends because of an error in it (a panic). Logs it, and gives what
    /// to show.
    pub fn crashed(&self, error: &str) -> String {
        let step = self.state().step;
        let hint = match step {
            Step::Shown => "A game that is running goes on.",
            step => step.hint(),
        };
        self.failed(&format!(
            "The launcher has to stop because of an error while it was {}. {hint}\n\n{error}",
            step.doing()
        ))
    }
}

/// The log of the starts, in the launcher's own folder.
pub fn log_file(dir: &Path) -> PathBuf {
    dir.join("start.log")
}

/// The second half of a log, from the start of a line.
fn newer_half(log: &[u8]) -> &[u8] {
    let half = &log[log.len() / 2..];
    match half.iter().position(|b| *b == b'\n') {
        Some(end) => &half[end + 1..],
        None => half,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;
    use std::sync::mpsc;

    const LONG: Duration = Duration::from_secs(600);

    fn log(dir: &Path) -> String {
        std::fs::read_to_string(log_file(dir)).unwrap()
    }

    #[test]
    fn a_start_that_opens_its_window_is_logged_and_says_nothing() {
        let dir = temp_dir("start-good");
        let startup = Startup::begin(&dir.join("new folder"));
        let (tx, rx) = mpsc::channel::<String>();
        startup.watch(LONG, move |text| tx.send(text.to_owned()).unwrap());
        startup.reach(Step::Window);
        startup.reach(Step::Picture);
        startup.reach(Step::Shown);
        startup.reach(Step::Shown);
        // The watcher ends without a word: its end of the channel is dropped.
        assert!(rx.recv().is_err());
        assert_eq!(startup.wait(LONG), None);
        let log = log(&dir.join("new folder"));
        assert_eq!(log.lines().count(), 5, "{log}");
        assert!(log.lines().last().unwrap().ends_with("the window is there"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_start_without_a_window_is_said_and_logged() {
        let dir = temp_dir("start-slow");
        let startup = Startup::begin(&dir);
        assert_eq!(startup.wait(Duration::ZERO), Some(Step::Files));
        startup.reach(Step::Window);
        let (tx, rx) = mpsc::channel::<String>();
        startup.watch(Duration::ZERO, move |text| {
            tx.send(text.to_owned()).unwrap()
        });
        let said = rx.recv().unwrap();
        assert!(said.contains("still opening its window"), "{said}");
        assert!(said.contains("graphics driver"), "{said}");
        assert!(said.contains("start.log"), "{said}");
        assert!(log(&dir).contains("no window yet, still opening its window"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_start_is_logged_on_one_line_and_not_called_slow_as_well() {
        let dir = temp_dir("start-failed");
        let startup = Startup::begin(&dir);
        startup.reach(Step::Window);
        let said = startup.crashed("no config\nat line 1");
        assert!(said.contains("while it was opening its window"), "{said}");
        assert!(said.contains("no config\nat line 1") && said.contains("start.log"));
        assert_eq!(startup.wait(LONG), None);
        let log = log(&dir);
        assert!(log.lines().last().unwrap().ends_with("no config at line 1"), "{log}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_error_after_the_start_does_not_blame_the_driver() {
        let dir = temp_dir("start-later");
        let startup = Startup::begin(&dir);
        startup.reach(Step::Shown);
        let said = startup.crashed("oops");
        assert!(said.contains("A game that is running goes on."), "{said}");
        assert!(!said.contains("driver"), "{said}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_long_log_keeps_its_newer_half() {
        let dir = temp_dir("start-long");
        let old: String = (0..9000).map(|i| format!("line {i}\r\n")).collect();
        std::fs::write(log_file(&dir), &old).unwrap();
        Startup::begin(&dir);
        let log = log(&dir);
        assert!(log.len() < old.len() / 2 + 400);
        assert!(log.starts_with("line ") && log.contains("line 8999\r\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
