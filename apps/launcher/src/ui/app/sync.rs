// SPDX-License-Identifier: GPL-3.0-or-later
//! Save sync as the window sees it: when a sync runs, what is said about it, and how
//! the start of the game waits for it. The work itself is `core::savesync`, on a
//! thread of its own.

use super::{App, NoticeKind};
use crate::core::savesync::decide::Why;
use crate::core::savesync::places::{self, Place};
use crate::core::savesync::{self, Choice, Gate, Job, Last, Outcome, Phase, Question, Report};
use crate::core::timefmt;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// How long PLAY waits for the sync folder before the game starts without it.
const PATIENCE: Duration = Duration::from_secs(8);
/// How long a closing window waits for saves that are on their way out.
const CLOSING: Duration = Duration::from_secs(5);

/// A sync that is running.
struct Active {
    phase: Phase,
    gate: Arc<Gate>,
    rx: mpsc::Receiver<Report>,
}

/// What a dialog is up about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    /// Two sets of saves went on apart. `starting`: PLAY was pressed.
    Choose { starting: bool },
    /// PLAY was pressed and the newest saves have not fully arrived.
    Arriving(String),
}

/// What the page says about the sync.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub text: String,
    pub problem: bool,
}

pub struct SaveSync {
    active: Option<Active>,
    /// To run once `active` is done.
    next: Option<Phase>,
    /// PLAY was pressed and waits for the sync folder since then.
    starting: Option<Instant>,
    pub patience: Duration,
    pub status: Status,
    pub last: Option<Last>,
    /// Not answered yet.
    pub question: Option<Question>,
    pub dialog: Option<Dialog>,
    pub folder_input: String,
    pub places: Vec<Place>,
    places_rx: Option<mpsc::Receiver<Vec<Place>>>,
}

impl Default for SaveSync {
    fn default() -> Self {
        Self {
            active: None,
            next: None,
            starting: None,
            patience: PATIENCE,
            status: Status::default(),
            last: None,
            question: None,
            dialog: None,
            folder_input: String::new(),
            places: Vec::new(),
            places_rx: None,
        }
    }
}

impl SaveSync {
    pub fn busy(&self) -> bool {
        self.active.is_some() || self.next.is_some()
    }
    /// No sync is at work on the saves.
    pub(super) fn idle(&self) -> bool {
        self.active.is_none()
    }
    fn answering(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| matches!(a.phase, Phase::Answer(..)))
    }
    /// PLAY was pressed and the game has not started yet.
    pub fn starting(&self) -> bool {
        self.starting.is_some()
    }
    /// Tells a running sync to leave the saves on this PC alone. `false`: it is
    /// putting saves in place already and cannot be stopped.
    pub(super) fn let_go(&self) -> bool {
        self.active.as_ref().is_none_or(|a| a.gate.let_play())
    }
    /// A sync that is putting saves in place, for a test: it ends when the sender goes.
    #[doc(hidden)]
    pub fn replacing_for_test(&mut self) -> mpsc::Sender<Report> {
        let (tx, rx) = mpsc::channel();
        let gate = Arc::new(Gate::default());
        assert!(gate.take());
        self.active = Some(Active { phase: Phase::Asked, gate, rx });
        tx
    }
}

/// How often a closing window looks whether the saves are in place.
const LOOK: Duration = Duration::from_millis(50);

/// Stops a sync, or waits while it replaces the saves on this PC, however long that takes:
/// ended in the middle, it would leave half of them. What the sync does after that, in a
/// folder that may be on a network, is not waited for.
fn end_safely(active: &Active) {
    active.gate.stop();
    while active.gate.replacing() {
        match active.rx.recv_timeout(LOOK) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => return,
        }
    }
}

impl App {
    pub fn sync_on(&self) -> bool {
        !self.cfg.sync_folder.is_empty()
    }
    /// What the other PCs are told: the player's own name for this PC, or the system's.
    pub fn sync_pc_name(&self) -> String {
        if self.cfg.sync_pc_name.trim().is_empty() {
            places::pc_name(&self.user)
        } else {
            self.cfg.sync_pc_name.trim().to_owned()
        }
    }

    /// Looks for cloud folders to offer, once, off the UI thread.
    pub fn find_sync_places(&mut self) {
        if self.sync.places_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (user, wake) = (self.user.clone(), self.wake.clone());
        self.sync.places_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(places::suggestions(&user));
            wake();
        });
    }

    /// Takes the folder for the sync and syncs at once. Whether the folder is there and
    /// can be used is for the sync to say: asking a network share can take a while.
    pub fn choose_sync_folder(&mut self, dir: &str) {
        let dir = dir.trim().trim_matches('"');
        let path = Path::new(dir);
        if !path.is_absolute() {
            self.notify(
                NoticeKind::Error,
                "Type the whole path of the folder, with its drive.",
            );
            return;
        }
        self.cfg.sync_folder = dir.to_owned();
        self.save_cfg();
        self.sync.folder_input.clear();
        self.sync.question = None;
        self.sync_now();
    }

    /// The files in the folder stay, and so does what this PC knows of them.
    pub fn sync_off(&mut self) {
        self.cfg.sync_folder.clear();
        self.save_cfg();
        // Saves that are being put in place are finished; anything else ends here.
        self.sync.let_go();
        self.sync.next = None;
        self.sync.question = None;
        self.sync.dialog = None;
        self.sync.status = Status::default();
        self.notify(
            NoticeKind::Info,
            "Save sync is off. The files in the sync folder were left there.",
        );
    }

    /// Opens the sync folder. Unlike the launcher's own folders it is never created: a
    /// drive that is not plugged in is reported by the file manager.
    pub fn open_sync_folder(&mut self, dir: &Path) {
        let result = if self.dry_open {
            self.opened.push(dir.to_string_lossy().into_owned());
            Ok(())
        } else {
            crate::core::links::open_folder(dir, self.open_failed())
        };
        self.report(result, |_| String::new());
    }

    pub fn sync_now(&mut self) {
        if self.running.is_some() {
            self.notify(
                NoticeKind::Info,
                "The saves are synced when the game has closed.",
            );
            return;
        }
        if self.sync.busy() {
            return;
        }
        self.sync_in(Phase::Asked);
    }

    /// Runs a sync now, or after the one that is running or the copy that is being made: a
    /// sync can replace the saves.
    pub(super) fn sync_in(&mut self, phase: Phase) {
        if !self.sync_on() {
            return;
        }
        if self.sync.active.is_some() || self.copies.busy() {
            self.sync.next = Some(phase);
            return;
        }
        let Some(profile) = self.profile() else {
            self.sync.status = Status {
                text: "Choose your game folder first: LARP names the folder of the saves after the game.".into(),
                problem: true,
            };
            return;
        };
        let job = Job {
            folder: self.cfg.sync_folder.clone().into(),
            home: self.dirs.root.clone(),
            data: self.data_dir(),
            profile,
            backups: self.dirs.save_backups(),
            larp_exe: self.larp_root().join("bin").join("larp.exe"),
            pc_name: self.sync_pc_name(),
            phase: phase.clone(),
            now: timefmt::now_unix(),
        };
        let (tx, rx) = mpsc::channel();
        let gate = Arc::new(Gate::default());
        let (at, wake) = (gate.clone(), self.wake.clone());
        self.sync.active = Some(Active { phase, gate, rx });
        std::thread::spawn(move || {
            let _ = tx.send(savesync::run(&job, &at));
            wake();
        });
    }

    /// PLAY with the sync on: newer saves first, then the game.
    pub(super) fn sync_before_play(&mut self) {
        self.sync.starting = Some(Instant::now());
        self.sync.dialog = None;
        self.sync_in(Phase::BeforePlay);
        if !self.sync.busy() {
            self.start_after_sync();
        }
    }

    fn start_after_sync(&mut self) {
        self.sync.starting = None;
        self.sync.dialog = None;
        self.start_game();
    }

    /// Starts the game with the saves on this PC, whatever the folder holds. `false`
    /// while saves are being put in place: that takes a moment and is not interrupted.
    pub fn start_without_sync(&mut self) -> bool {
        if !self.sync.let_go() {
            return false;
        }
        self.sync.next = None;
        self.start_after_sync();
        true
    }

    /// Leaves the question for later. PLAY that waits for it starts with these saves.
    pub fn sync_later(&mut self) {
        let starting = match self.sync.dialog.take() {
            Some(Dialog::Choose { starting }) => starting,
            Some(Dialog::Arriving(_)) => true,
            None => false,
        };
        if starting {
            self.start_without_sync();
        }
    }

    pub fn sync_answer(&mut self, choice: Choice) {
        // LARP's start script runs for a while before `larp.exe` can be seen, so the
        // sync itself would not notice a game that is just starting.
        if self.running.is_some() || self.copies.starting() {
            self.sync.dialog = None;
            self.notify(
                NoticeKind::Info,
                "Close the game first, then choose the saves.",
            );
            return;
        }
        let Some(question) = self.sync.question.take() else {
            return;
        };
        if self.sync.dialog.take() == Some(Dialog::Choose { starting: true }) {
            self.sync.starting = Some(Instant::now());
        }
        self.sync_in(Phase::Answer(question, choice));
    }

    /// Whether the saves must be left alone now, with a word to the player.
    pub(super) fn sync_holds_saves(&mut self) -> bool {
        // One that was told to stop does not touch them, however long it hangs.
        let busy = self
            .sync
            .active
            .as_ref()
            .is_some_and(|a| !a.gate.stopped());
        let copying = self.copies.busy();
        if busy || copying {
            self.notify(
                NoticeKind::Info,
                if copying {
                    "The saves are being copied. Try again in a moment."
                } else {
                    "The saves are being synced. Try again in a moment."
                },
            );
        }
        busy || copying
    }

    /// What finished since the last frame. Returns true while a sync is going on.
    pub(super) fn poll_sync(&mut self) -> bool {
        if let Some(found) = self.sync.places_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if !found.is_empty() {
                self.sync.places = found;
            }
        }
        let done = match &self.sync.active {
            Some(active) => match active.rx.try_recv() {
                Ok(report) => Some(report),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Report {
                    outcome: Err("The save sync ended unexpectedly.".into()),
                    note: None,
                }),
            },
            None => None,
        };
        if let Some(report) = done {
            if let Some(active) = self.sync.active.take() {
                self.sync_done(active, report);
            }
        }
        self.sync_next();
        if self
            .sync
            .starting
            .is_some_and(|since| since.elapsed() > self.sync.patience)
            // The player's own choice is carried out, however long it takes.
            && !self.sync.answering()
            && self.start_without_sync()
        {
            self.notify(
                NoticeKind::Info,
                "The sync folder did not answer in time, so the game starts with this PC's saves. Nothing is lost: if the other PC has newer ones, you will be asked.",
            );
            self.sync.status = Status {
                text: "The sync folder did not answer in time at the last start.".into(),
                problem: true,
            };
        }
        self.sync.busy() || self.sync.starting()
    }

    /// Starts the sync that waited, if nothing is in its way any more.
    pub(super) fn sync_next(&mut self) {
        if self.sync.active.is_none() && self.running.is_none() && !self.copies.busy() {
            if let Some(phase) = self.sync.next.take() {
                self.sync_in(phase);
            }
        }
    }

    fn sync_done(&mut self, active: Active, report: Report) {
        if let Some(note) = report.note {
            self.notify(NoticeKind::Error, note);
        }
        if let Some(profile) = self.profile() {
            self.sync.last = savesync::last(&self.dirs.root, &profile);
        }
        // Told to stop, and the game went on without it: there is nothing to say.
        if active.gate.stopped() {
            return;
        }
        // An answer given at PLAY leads on to the game, any other sync does not: the
        // one for this start is still to come.
        let starting = self.sync.starting()
            && self.sync.next.is_none()
            && matches!(active.phase, Phase::BeforePlay | Phase::Answer(..));
        let asked = matches!(active.phase, Phase::Asked | Phase::Answer(..));
        let say = |text: String, problem: bool| Status { text, problem };
        let mut go = starting;
        match report.outcome {
            Ok(Outcome::Same) => {
                self.sync.question = None;
                self.sync.status = say("The saves are the same on both sides.".into(), false);
            }
            Ok(Outcome::Sent) => {
                self.sync.question = None;
                self.sync.status = say("This PC's saves are in the sync folder.".into(), false);
                self.notify(
                    NoticeKind::Success,
                    "Saves sent to the sync folder. Give your cloud program time to upload them before you switch the PC off.",
                );
            }
            Ok(Outcome::Unsent) => {
                self.sync.question = None;
                self.sync.status = say(
                    "This PC has newer saves. They are sent when the game has closed.".into(),
                    false,
                );
            }
            Ok(Outcome::Took { pc_name, backup }) => {
                self.sync.question = None;
                self.sync.status = say("This PC has the newest saves.".into(), false);
                let kept = backup
                    .map(|p| {
                        format!(
                            " What was here before is in the backup {}.",
                            p.file_name().unwrap_or_default().to_string_lossy()
                        )
                    })
                    .unwrap_or_default();
                self.notify(
                    NoticeKind::Success,
                    format!("Took the saves from {pc_name}.{kept}"),
                );
            }
            Ok(Outcome::Kept(backups)) => {
                self.sync.question = None;
                self.sync.status = say("This PC's saves are in the sync folder.".into(), false);
                let names: Vec<_> = backups
                    .iter()
                    .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
                    .collect();
                self.notify(
                    NoticeKind::Success,
                    format!(
                        "This PC's saves count now. The others are kept as a backup: {}.",
                        names.join(", ")
                    ),
                );
            }
            Ok(Outcome::Newer { pc_name }) => {
                self.sync.question = None;
                self.sync.status = say(
                    format!("There are newer saves from {pc_name}. PLAY or \"Sync now\" brings them in."),
                    false,
                );
            }
            Ok(Outcome::Ask(question)) => {
                let why = match question.why {
                    Why::Both => "There are new saves on both sides. Choose which ones to go on with.",
                    Why::First => "The sync folder has other saves than this PC. Choose which ones to go on with.",
                    Why::Back => "This PC's saves look older than the synced ones, or belong to a new game. Choose which ones to go on with.",
                };
                self.sync.status = say(why.into(), true);
                self.sync.question = Some(question);
                go = false;
                if starting || asked {
                    self.sync.starting = None;
                    self.sync.dialog = Some(Dialog::Choose { starting });
                } else {
                    self.notify(
                        NoticeKind::Info,
                        format!("Save sync: {why} You can do it at the next start or in Settings."),
                    );
                }
            }
            Ok(Outcome::Arriving(why)) => {
                self.sync.status = say(
                    format!("Not everything has arrived in the sync folder yet: {why}."),
                    true,
                );
                if starting {
                    self.sync.starting = None;
                    self.sync.dialog = Some(Dialog::Arriving(why));
                    go = false;
                }
            }
            // A choice that could not be carried out is still to be made.
            Err(e) if matches!(active.phase, Phase::Answer(..)) => {
                self.sync.status = say(e, true);
                if let Phase::Answer(question, _) = active.phase {
                    self.sync.question = Some(question);
                }
                self.sync.starting = None;
                self.sync.dialog = Some(Dialog::Choose { starting });
                go = false;
            }
            Err(e) => {
                self.sync.status = say(e.clone(), true);
                let then = if starting {
                    " The game starts with this PC's saves."
                } else {
                    ""
                };
                self.notify(NoticeKind::Error, format!("Save sync: {e}{then}"));
            }
        }
        self.reload_backups();
        if go {
            self.start_after_sync();
        }
    }

    /// Closing the window right after the game: the saves get a moment to go out. What
    /// does not make it is sent at the next start of the launcher.
    pub(super) fn sync_closing(&mut self) {
        if let Some(active) = &self.sync.active {
            if matches!(active.phase, Phase::AfterPlay | Phase::Answer(..)) {
                if active.rx.recv_timeout(CLOSING).is_ok() {
                    return;
                }
            }
            end_safely(active);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> (mpsc::Sender<Report>, Active) {
        let (tx, rx) = mpsc::channel();
        let gate = Arc::new(Gate::default());
        (tx, Active { phase: Phase::Asked, gate, rx })
    }

    #[test]
    fn play_can_skip_the_remote_upload_after_local_replacement() {
        let (_pending_report, active) = running();
        let gate = active.gate.clone();
        let sync = SaveSync { active: Some(active), ..SaveSync::default() };
        assert!(gate.take());
        assert!(!sync.let_go(), "PLAY must wait for the local replacement");
        gate.placed();
        assert!(sync.let_go(), "PLAY need not wait for the shared folder");
        assert!(gate.stopped(), "the remaining upload sees the cancellation");
        assert!(!gate.take(), "a cancelled worker cannot replace local saves");
    }

    #[test]
    fn closing_stops_a_sync_that_has_not_touched_the_saves() {
        let (_tx, active) = running();
        end_safely(&active);
        assert!(active.gate.stopped());
    }

    /// The report never comes, as with a shared folder that hangs.
    #[test]
    fn closing_waits_for_the_saves_and_not_for_the_folder() {
        let (_tx, active) = running();
        assert!(active.gate.take());
        let gate = active.gate.clone();
        let closing = std::thread::spawn(move || {
            end_safely(&active);
            active.gate.replacing()
        });
        assert!(!closing.is_finished(), "the saves are being replaced");
        gate.placed();
        assert!(!closing.join().expect("it ends"), "it ended once they were in place");
    }

    #[test]
    fn closing_ends_with_a_sync_that_broke_off() {
        let (tx, active) = running();
        assert!(active.gate.take());
        drop(tx);
        end_safely(&active);
    }
}
