// SPDX-License-Identifier: GPL-3.0-or-later
//! The copies of the saves around a session as the window sees them: PLAY waits a moment
//! for one, and what goes wrong is said once and never keeps the game from starting. The
//! work itself is `core::savecopies`, on a thread of its own.

use super::{App, NoticeKind, sync::Status};
use crate::core::savecopies::{self, Job, Outcome, When};
use crate::core::{saves, savesync, timefmt};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// How long PLAY waits for the copy before the game starts without it.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long a closing window waits for a copy.
const CLOSING: Duration = Duration::from_secs(5);

struct Active {
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Outcome, String>>,
}

pub struct SaveCopies {
    active: Option<Active>,
    /// PLAY was pressed and waits for the copy since then.
    starting: Option<Instant>,
    pub patience: Duration,
    /// What the page says of the last copy.
    pub status: Status,
    /// A failure was said; the next one is only shown on the page and in the Console.
    said: bool,
    /// The names of the copies made by the launcher alone.
    pub names: Vec<String>,
}

impl Default for SaveCopies {
    fn default() -> Self {
        Self {
            active: None,
            starting: None,
            patience: PATIENCE,
            status: Status::default(),
            said: false,
            names: Vec::new(),
        }
    }
}

impl SaveCopies {
    pub fn busy(&self) -> bool {
        self.active.is_some()
    }
    /// PLAY was pressed and the game has not started yet.
    pub fn starting(&self) -> bool {
        self.starting.is_some()
    }
    /// A copy that does not end, for a test, and the sign that nobody waits for it.
    #[doc(hidden)]
    pub fn hanging_for_test(&mut self) -> (impl Sized + use<>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.active = Some(Active { cancel: cancel.clone(), rx });
        (tx, cancel)
    }
}

impl App {
    /// Begins a copy. `false`: there is none to wait for.
    fn copy_saves(&mut self, when: When) -> bool {
        if self.copies.busy() {
            return true;
        }
        let Some(profile) = self.profile().filter(|_| self.cfg.auto_save_copies) else {
            return false;
        };
        let job = Job {
            home: self.dirs.root.clone(),
            data: self.data_dir(),
            profile,
            backups: self.dirs.save_backups(),
            larp_exe: self.larp_root().join("bin").join("larp.exe"),
            when,
            now: timefmt::now_unix(),
        };
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (at, wake) = (cancel.clone(), self.wake.clone());
        self.copies.active = Some(Active { cancel, rx });
        std::thread::spawn(move || {
            let _ = tx.send(savecopies::run(&job, &at));
            wake();
        });
        true
    }

    /// PLAY: `true` when the game starts later, once the copy is made.
    pub(super) fn copy_before_play(&mut self) -> bool {
        let waits = self.copy_saves(When::BeforePlay);
        self.copies.starting = waits.then(Instant::now);
        waits
    }

    /// The session is over: a copy of its saves, and then they are synced. In this order,
    /// as a sync can bring in others.
    pub(super) fn copy_after_play(&mut self) {
        self.copy_saves(When::AfterPlay);
        // (Waits by itself while saves are copied.)
        self.sync_in(savesync::Phase::AfterPlay);
    }

    /// What finished since the last frame. Returns true while saves are copied.
    pub(super) fn poll_copies(&mut self) -> bool {
        let done = self.copies.active.as_ref().and_then(|a| match a.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("the copy ended unexpectedly".into())),
        });
        let late = self.copies.starting.is_some_and(|since| since.elapsed() > self.copies.patience);
        if let Some(result) = done {
            self.copies.active = None;
            self.copied(result);
        } else if late {
            // From here on no copy appears, so nobody has to wait for the thread.
            if let Some(active) = self.copies.active.take() {
                active.cancel.store(true, Ordering::SeqCst);
            }
            self.copied(Err("it took too long".into()));
        }
        if !self.copies.busy() && self.copies.starting.take().is_some() {
            self.start_game_now();
        }
        self.copies.busy()
    }

    fn copied(&mut self, result: Result<Outcome, String>) {
        self.reload_backups();
        let (text, problem) = match result {
            Ok(Outcome::Made(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                (format!("Saves copied to {name}."), false)
            }
            Ok(Outcome::Same) => ("There is a copy of the saves as they are now.".into(), false),
            Ok(Outcome::Not(why)) => (format!("No copy was made: {why}."), false),
            Err(e) => (format!("The saves could not be copied: {}.", e.trim_end_matches('.')), true),
        };
        self.console.push(format!("[launcher] {text}"));
        if !problem {
            self.copies.said = false;
        } else if !std::mem::replace(&mut self.copies.said, true) {
            self.notify(
                NoticeKind::Error,
                format!("{text} You can play as always. The saves themselves were not touched."),
            );
        }
        self.copies.status = Status { text, problem };
    }

    pub(super) fn reload_backups(&mut self) {
        self.backups = saves::list(&self.dirs.save_backups());
        self.copies.names = savecopies::names(&self.dirs.root);
    }

    /// From now on this automatic copy is one of the player's own and is never deleted.
    pub fn keep_copy(&mut self, name: &str) {
        let result = savecopies::keep(&self.dirs.root, &self.dirs.save_backups(), name);
        self.report(result, |_| String::new());
        self.copies.names = savecopies::names(&self.dirs.root);
    }

    /// Closing the window right after the game: the copy gets a moment, then the sync that
    /// waited for it begins.
    pub(super) fn copies_closing(&mut self) {
        let Some(active) = self.copies.active.take() else {
            return;
        };
        // Nothing starts any more, so there is no copy to make for it.
        if self.copies.starting.take().is_none() {
            let _ = active.rx.recv_timeout(CLOSING);
        }
        active.cancel.store(true, Ordering::SeqCst);
        self.sync_next();
    }
}
