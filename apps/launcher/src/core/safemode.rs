// SPDX-License-Identifier: GPL-3.0-or-later
//! LARP's safe mode as the player meets it. When a run did not end cleanly LARP asks at
//! the next start whether to have mods, frame generation and full screen off, for that
//! run only, and says in its log what came of it. The launcher reads it there and tells
//! the player.
//!
//! LARP knows an unclean end by a marker file in its cache folder, written at each
//! start and removed at a clean end. STOP in the launcher ends the game at once, so it
//! leaves the marker too; that was the player's wish and no crash, and the launcher
//! takes the marker of that run away again.

use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

/// `MARKER_FILE` in LARP's `safe_mode.rs`.
const MARKER: &str = "safe-mode.marker";
/// The banner is printed before the game starts, so it is near the top of the log.
const HEAD: u64 = 128 * 1024;

/// How a run in safe mode came to be one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeMode {
    /// The run before it did not end cleanly.
    AfterCrash,
    /// It was asked for: the setting, or the command line.
    Asked,
}

impl SafeMode {
    pub fn message(self) -> &'static str {
        match self {
            SafeMode::AfterCrash => {
                "LARP started in safe mode, because the run before did not end cleanly: no mods, no frame generation, and in a window. Your settings are unchanged and count again at the next start."
            }
            SafeMode::Asked => {
                "LARP started in safe mode, as asked for: no mods, no frame generation, and in a window. If you did not mean to, set Safe mode back to its default in Settings."
            }
        }
    }
}

/// Whether `path` was last written at or after `since`.
pub(super) fn written_since(path: &Path, since: SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t >= since)
}

/// What the log of the run started at `since` says about safe mode. A log that was not
/// written since then is the one of an earlier run, and says nothing.
pub fn of_run(play_log: &Path, since: SystemTime) -> Option<SafeMode> {
    if !written_since(play_log, since) {
        return None;
    }
    let mut head = Vec::new();
    std::fs::File::open(play_log)
        .ok()?
        .take(HEAD)
        .read_to_end(&mut head)
        .ok()?;
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.split_inclusive('\n').skip_while(|l| {
        !(l.contains("SAFE MODE") && l.contains("crash-recovery overrides"))
    });
    lines.next()?;
    // The line after the title tells the reason, when it is a crash. The game may be
    // about to write it: without a whole line there, nothing is said yet.
    let reason = lines.next().filter(|l| l.ends_with('\n'))?;
    Some(if reason.contains("(crash marker)") {
        SafeMode::AfterCrash
    } else {
        SafeMode::Asked
    })
}

/// After STOP: removes the marker that the stopped run left. One from before `since`
/// is of an earlier run that did end badly, and stays. Returns whether it was removed.
pub fn forget_stopped_run(cache: &Path, since: SystemTime) -> bool {
    let marker = cache.join(MARKER);
    written_since(&marker, since) && std::fs::remove_file(&marker).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;
    use std::time::{Duration, UNIX_EPOCH};

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn reads_the_banner_of_this_run_only() {
        let dir = temp_dir("safe-mode");
        let log = dir.join("play.log");
        let now = SystemTime::now();
        assert_eq!(of_run(&log, now), None);
        std::fs::write(&log, "larp build v9\nos demo\n").unwrap();
        assert_eq!(of_run(&log, now - 5 * SECOND), None);
        let crash = "larp build v9\r\nSAFE MODE: crash-recovery overrides for this run only\r\n  reason                        the previous run of this executable ended without a clean exit (crash marker)\r\n";
        for cut in [crash.find("  reason").unwrap(), crash.len() - 5] {
            std::fs::write(&log, &crash[..cut]).unwrap();
            assert_eq!(of_run(&log, now - 5 * SECOND), None, "still being written");
        }
        std::fs::write(&log, crash).unwrap();
        assert_eq!(of_run(&log, now - 5 * SECOND), Some(SafeMode::AfterCrash));
        assert_eq!(of_run(&log, now + 60 * SECOND), None, "the log of an earlier run");
        std::fs::write(
            &log,
            "SAFE MODE (strict): crash-recovery overrides for this run only\n  LARP_NO_MODS=1  no mods\n",
        )
        .unwrap();
        assert_eq!(of_run(&log, now - 5 * SECOND), Some(SafeMode::Asked));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_marker_of_the_stopped_run_is_removed() {
        let dir = temp_dir("marker");
        let now = SystemTime::now();
        assert!(!forget_stopped_run(&dir, now - 5 * SECOND), "there is none");
        std::fs::write(dir.join(MARKER), "x").unwrap();
        assert!(!forget_stopped_run(&dir, now + 60 * SECOND));
        assert!(dir.join(MARKER).is_file());
        assert!(forget_stopped_run(&dir, now - 5 * SECOND));
        assert!(!dir.join(MARKER).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_of_an_earlier_run_in_the_same_second_is_not_of_this_run() {
        let dir = temp_dir("marker-second");
        let (marker, log) = (dir.join(MARKER), dir.join("play.log"));
        let write = |path: &Path, text: &str, at: SystemTime| {
            std::fs::write(path, text).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(at).unwrap();
        };
        let banner = "SAFE MODE: crash-recovery overrides for this run only\n  reason  (crash marker)\n";
        let second = UNIX_EPOCH + 1_700_000_000 * SECOND;
        let began = second + Duration::from_millis(600);
        // The run before crashed in the second in which this one began.
        let before = second + Duration::from_millis(200);
        write(&marker, "x", before);
        write(&log, banner, before);
        assert!(!forget_stopped_run(&dir, began));
        assert!(marker.is_file(), "the sign of the earlier crash stays");
        assert_eq!(of_run(&log, began), None);
        // This run writes them later in that second.
        let after = second + Duration::from_millis(900);
        write(&marker, "x", after);
        write(&log, banner, after);
        assert_eq!(of_run(&log, began), Some(SafeMode::AfterCrash));
        assert!(forget_stopped_run(&dir, began));
        assert!(!marker.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
