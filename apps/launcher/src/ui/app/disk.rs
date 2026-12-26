// SPDX-License-Identifier: GPL-3.0-or-later
//! What Settings knows of the disk space LARP takes, and the clearing of what is left
//! over. The work itself is in `core::disk`, on a thread of its own.

use super::{App, Msg, NoticeKind, Page, Task};
use crate::core::disk::{self, Folders, Leftovers, Usage};
use crate::core::{Os, carry, download, gpu, timefmt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub enum Done {
    /// The count that was asked for with this number.
    Counted(u64, Usage),
    Cleared(Result<u64, String>),
}

#[derive(Default)]
pub struct State {
    /// The last count; while it is counted again the numbers from before stay.
    pub usage: Option<Usage>,
    /// The count under way, by its number.
    counting: Option<u64>,
    asked: u64,
    /// `usage` is of these folders, as they are now.
    fresh: bool,
}

impl State {
    pub fn counting(&self) -> bool {
        self.counting.is_some()
    }
    /// The folders have changed: they are counted again when Settings is there.
    pub(super) fn forget(&mut self) {
        self.fresh = false;
        self.counting = None;
    }
}

const GAME_RUNS: &str = "The game is open. Close it before clearing its old shaders.";

impl App {
    fn grown_folders(&self) -> Folders {
        // Only the folders on Windows name a driver. Never the graphics card of the person
        // at the keyboard for a made-up player.
        let cards = if self.os == Os::Windows && self.user.is_real() {
            gpu::detect_now()
        } else {
            self.gpu.clone()
        };
        let drivers = cards.adapters.into_iter().map(|a| a.driver).collect();
        Folders::of(&self.places(), self.cache_now(), &self.dirs, self.os, drivers)
    }

    /// Counts once Settings is open, and never beside the game or another job: that would
    /// only make the drive slower for them. Called with every frame.
    pub(super) fn look_at_disk(&mut self) {
        if self.page == Page::Settings
            && !self.disk.fresh
            && !self.disk.counting()
            && self.task.is_none()
            && self.running.is_none()
        {
            self.count_disk();
        }
    }

    pub fn count_disk(&mut self) {
        self.disk.asked += 1;
        let number = self.disk.asked;
        self.disk.counting = Some(number);
        let folders = self.grown_folders();
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Disk(Done::Counted(number, folders.count())));
            wake();
        });
    }

    /// Why nothing can be cleared now, if so.
    pub fn cannot_clear(&self) -> Option<&'static str> {
        if self.running.is_some() {
            Some(GAME_RUNS)
        } else if self.task.is_some() || self.carry.busy {
            Some("Wait for the current job to finish.")
        } else {
            None
        }
    }

    pub(super) fn clear_leftovers(&mut self) {
        // The cache can be shared with a Larp folder used before.
        let programs: Vec<PathBuf> = std::iter::once(self.larp_root())
            .chain(self.cfg.earlier_roots.iter().map(PathBuf::from))
            .map(|root| root.join("bin").join("larp.exe"))
            .collect();
        let why = self
            .cannot_clear()
            .or_else(|| carry::game_runs(&programs).then_some(GAME_RUNS));
        if let Some(why) = why {
            self.notify(NoticeKind::Error, why);
            return;
        }
        let task = Task {
            label: "Clearing old shaders".into(),
            done: Default::default(),
            total: Arc::new(AtomicU64::new(0)),
            cancel: Default::default(),
        };
        let (done, total, cancel) = (task.done.clone(), task.total.clone(), task.cancel.clone());
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        self.task = Some(task);
        let folders = self.grown_folders();
        std::thread::spawn(move || {
            let progress = |d: u64, t: u64| {
                done.store(d, Ordering::Relaxed);
                total.store(t, Ordering::Relaxed);
                wake();
            };
            let free = || match carry::game_runs(&programs) {
                true => Err(GAME_RUNS.to_owned()),
                false => Ok(()),
            };
            let result = disk::clear(&folders, &free, &progress, &cancel);
            let _ = tx.send(Msg::Disk(Done::Cleared(result)));
            wake();
        });
    }

    pub(super) fn disk_done(&mut self, done: Done) {
        match done {
            // One asked for before the folders changed says nothing about them now.
            Done::Counted(number, usage) if self.disk.counting == Some(number) => {
                self.disk.counting = None;
                self.disk.fresh = true;
                self.disk.usage = Some(usage);
            }
            Done::Counted(..) => {}
            Done::Cleared(result) => {
                self.task = None;
                self.disk.forget();
                match result {
                    Ok(bytes) => self.notify(
                        NoticeKind::Success,
                        format!("{} of old shaders were cleared.", timefmt::size(bytes)),
                    ),
                    Err(e) if e == download::CANCELLED => self.notify(
                        NoticeKind::Info,
                        "Stopped. What is still there can be cleared later.",
                    ),
                    Err(e) => self.notify(NoticeKind::Error, e),
                }
            }
        }
    }
}

/// What the dialog says before anything is deleted.
pub fn question(found: &Leftovers) -> String {
    format!(
        "{} in {} are deleted: compiled shaders for graphics drivers that are not installed any more, and those of older LARP versions that this one does not read. Saves, settings and the shaders in use stay.\nIf you go back to the older driver or version, its next start takes longer, because its shaders are compiled again.",
        timefmt::size(found.bytes),
        if found.folders == 1 { "one folder".to_owned() } else { format!("{} folders", found.folders) },
    )
}
