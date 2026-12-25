// SPDX-License-Identifier: GPL-3.0-or-later
//! Play statistics. Average FPS comes from the five-second frame reports LARP
//! writes to `play.log`; sessions are recorded by the launcher when the game it
//! started ends; total playtime prefers LARP's own `playtime.txt`.

use super::timefmt;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::Path;

/// One frame report line of play.log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameReport {
    pub time: f64,
    pub fps: f32,
    pub draws: u32,
}

/// Parses `<time>  INFO larp_gpu::host: 50.2 fps, 19.9 ms/frame (...), 1 draws/frame; ...`.
pub fn parse_frame_report(line: &str) -> Option<FrameReport> {
    let rest = &line[line.find("larp_gpu::host: ")? + 16..];
    let fps: f32 = rest.split(" fps,").next()?.trim().parse().ok()?;
    let draws = rest
        .split(" draws/frame")
        .next()?
        .rsplit([' ', ','])
        .next()?
        .parse()
        .ok()?;
    Some(FrameReport {
        time: timefmt::parse_rfc3339(line)?,
        fps,
        draws,
    })
}

/// `line` without the colour codes (`ESC [ ... m`) LARP writes between the parts of its
/// log lines.
pub(super) fn without_colours(line: &str) -> Cow<'_, str> {
    if !line.contains('\u{1b}') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("\u{1b}[") {
        out.push_str(&rest[..at]);
        let code = &rest[at + 2..];
        // The code ends at its first letter; one cut off takes the rest of the line.
        rest = code
            .find(|c: char| !c.is_ascii_digit() && c != ';')
            .map_or("", |end| {
                &code[end + code[end..].chars().next().map_or(0, char::len_utf8)..]
            });
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogSummary {
    /// Mean FPS over reports that are in the 3D scene.
    pub average_fps: Option<f32>,
    /// The lowest five-second report in the 3D scene.
    pub lowest_fps: Option<f32>,
    pub reports: usize,
    /// First to last time stamp in the log.
    pub seconds: u64,
    /// The `larp build ...` line at the top of the log.
    pub build: Option<String>,
}

/// LARP's own rule for "the 3D scene has started": a report averaging at least 500 draws a frame.
pub const SCENE_DRAWS: u32 = 500;

pub fn summarize_log(text: &str) -> LogSummary {
    let mut s = LogSummary::default();
    let (mut first, mut last) = (None, None);
    let (mut sum, mut low) = (0.0f64, f32::MAX);
    for line in text.lines() {
        let line = &*without_colours(line);
        if s.build.is_none() {
            if let Some(b) = line
                .strip_prefix("larp ")
                .map(str::trim)
                .and_then(|l| l.strip_prefix("build "))
            {
                s.build = Some(b.trim().to_owned());
            }
        }
        if let Some(t) = timefmt::parse_rfc3339(line) {
            first.get_or_insert(t);
            last = Some(t);
        }
        if let Some(r) = parse_frame_report(line).filter(|r| r.draws >= SCENE_DRAWS) {
            s.reports += 1;
            sum += f64::from(r.fps);
            low = low.min(r.fps);
        }
    }
    if s.reports > 0 {
        s.average_fps = Some((sum / s.reports as f64) as f32);
        s.lowest_fps = Some(low);
    }
    if let (Some(a), Some(b)) = (first, last) {
        s.seconds = (b - a).max(0.0).round() as u64;
    }
    s
}

pub fn summarize_log_file(path: &Path) -> Option<LogSummary> {
    let bytes = std::fs::read(path).ok()?;
    Some(summarize_log(&String::from_utf8_lossy(&bytes)))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub started_unix: u64,
    pub seconds: u64,
    pub average_fps: Option<f32>,
    pub lowest_fps: Option<f32>,
    pub profile: String,
    pub build: String,
    pub exit_code: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub sessions: Vec<Session>,
}

impl Stats {
    pub const KEEP: usize = 500;
    /// For a reader that does not save afterwards; the launcher itself starts from
    /// `load_checked`.
    pub fn load(path: &Path) -> Stats {
        super::config::read_json(path).unwrap_or_default()
    }
    /// As `load`, and says when the file was there and gave nothing, and whether
    /// sessions may be saved over it (see `config::load_own`).
    pub fn load_checked(path: &Path) -> super::config::Loaded<Stats> {
        super::config::load_own(path, "statistics")
    }
    /// Adds a session (the oldest drop off after `KEEP`) without saving.
    pub fn add(&mut self, session: Session) {
        self.sessions.push(session);
        let extra = self.sessions.len().saturating_sub(Self::KEEP);
        self.sessions.drain(..extra);
    }
    /// Adds a session and saves.
    pub fn record(&mut self, path: &Path, session: Session) -> std::io::Result<()> {
        self.add(session);
        super::config::write_json(path, self)
    }
    pub fn count(&self) -> usize {
        self.sessions.len()
    }
    pub fn longest(&self) -> Option<u64> {
        self.sessions
            .iter()
            .map(|s| s.seconds)
            .max()
            .filter(|s| *s > 0)
    }
    pub fn last_played(&self) -> u64 {
        self.sessions
            .iter()
            .map(|s| s.started_unix)
            .max()
            .unwrap_or(0)
    }
    pub fn launcher_seconds(&self) -> u64 {
        self.sessions.iter().map(|s| s.seconds).sum()
    }
    /// Average FPS over sessions that measured one, weighted by their length.
    pub fn average_fps(&self) -> Option<f32> {
        let (mut sum, mut weight) = (0.0f64, 0.0f64);
        for s in &self.sessions {
            if let Some(f) = s.average_fps {
                let w = s.seconds.max(1) as f64;
                sum += f64::from(f) * w;
                weight += w;
            }
        }
        (weight > 0.0).then(|| (sum / weight) as f32)
    }
}

/// Total seconds played: the largest `playtime.txt` among LARP's profiles, else what
/// the launcher itself recorded.
pub fn playtime_seconds(data_dir: &Path, stats: &Stats) -> u64 {
    std::fs::read_dir(data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            std::fs::read_to_string(e.path().join("playtime.txt"))
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()
        })
        .max()
        .unwrap_or_else(|| stats.launcher_seconds())
}

/// A plain-text result that reads the same from any launcher, for comparing numbers.
/// Only frames the game rendered are counted (LARP's reports do not include generated frames).
pub fn result_card(session: &Session, gpu: &str, title: &str) -> String {
    let fps = |v: Option<f32>| v.map_or("not measured".to_owned(), |f| format!("{f:.1}"));
    format!(
        "LARP run summary\r\nBuild: {}\r\nProfile: {}\r\nGraphics card: {}\r\nTitle: {}\r\nLength: {}\r\nAverage FPS (3D scene): {}\r\nLowest 5 s report: {}\r\nExit code: {}\r\n",
        if session.build.is_empty() {
            "unknown"
        } else {
            &session.build
        },
        session.profile,
        gpu,
        title,
        timefmt::duration(session.seconds),
        fps(session.average_fps),
        fps(session.lowest_fps),
        session.exit_code
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "larp           build v1.4-rc.2 (release line), commit abcdef\n\
os             Windows 10.0 build 26100\n\
2026-12-21T05:29:44.932527Z  INFO larp_gpu::host: 0.1 fps, 8647.5 ms/frame (1.6 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU), 0 draws/frame; dropped per frame: 0\n\
2026-12-21T05:29:50.052529Z  INFO larp_gpu::host: 50.2 fps, 19.9 ms/frame (0.2 ms preparing), 1 draws/frame; dropped per frame: 0\n\
2026-12-21T05:30:00.000000Z  INFO larp_gpu::host: 58.0 fps, 17.2 ms/frame (0.2 ms preparing), 2400 draws/frame; the card about 90% busy\n\
2026-12-21T05:30:05.000000Z  INFO larp_gpu::host: 62.0 fps, 16.1 ms/frame (0.2 ms preparing), 2610 draws/frame; the card about 92% busy\n\
2026-12-21T05:30:10.000000Z  WARN larp_gpu::host: something else entirely\n\
2026-12-21T06:29:44.932527Z  INFO larp_hle::modules::lifecycle: title: ending (suspended)\n";

    #[test]
    fn reads_frame_reports() {
        let r = parse_frame_report(LOG.lines().nth(4).unwrap()).unwrap();
        assert_eq!((r.fps, r.draws), (58.0, 2400));
        assert!(parse_frame_report(LOG.lines().nth(6).unwrap()).is_none());
        assert!(
            parse_frame_report("no time larp_gpu::host: 60.0 fps, x, 900 draws/frame").is_none()
        );
    }

    #[test]
    fn averages_only_the_3d_scene() {
        let s = summarize_log(LOG);
        assert_eq!(s.reports, 2, "menus and loading (few draws) are left out");
        assert_eq!(s.average_fps, Some(60.0));
        assert_eq!(s.lowest_fps, Some(58.0));
        assert_eq!(s.seconds, 3600);
        assert_eq!(
            s.build.as_deref(),
            Some("v1.4-rc.2 (release line), commit abcdef")
        );
        let empty = summarize_log("nothing useful\n");
        assert_eq!(
            (empty.average_fps, empty.seconds, empty.reports),
            (None, 0, 0)
        );
    }

    #[test]
    fn reads_a_log_with_colour_codes() {
        // As larp.exe writes them, on Windows and on Linux alike.
        let coloured = LOG
            .lines()
            .map(|l| match l.split_once("  INFO larp_gpu::host: ") {
                Some((time, rest)) => format!(
                    "\u{1b}[2m{time}\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mlarp_gpu::host\u{1b}[0m\u{1b}[2m:\u{1b}[0m {rest}\n"
                ),
                None => format!("{l}\n"),
            })
            .collect::<String>();
        assert_ne!(coloured, LOG);
        assert_eq!(summarize_log(&coloured), summarize_log(LOG));
        assert_eq!(without_colours("plain"), "plain");
        assert_eq!(without_colours("a\u{1b}[2"), "a");
        assert_eq!(without_colours("a\u{1b}[1;31mé\u{1b}[0m"), "aé");
    }

    #[test]
    fn records_sessions_and_totals() {
        let dir = crate::core::ziputil::temp_dir("stats");
        let file = dir.join("stats.json");
        let mut st = Stats::load(&file);
        assert_eq!(
            (st.count(), st.longest(), st.last_played(), st.average_fps()),
            (0, None, 0, None)
        );
        st.record(
            &file,
            Session {
                started_unix: 100,
                seconds: 600,
                average_fps: Some(30.0),
                profile: "Series S".into(),
                ..Default::default()
            },
        )
        .unwrap();
        st.record(
            &file,
            Session {
                started_unix: 900,
                seconds: 1800,
                average_fps: Some(60.0),
                ..Default::default()
            },
        )
        .unwrap();
        st.record(
            &file,
            Session {
                started_unix: 5000,
                seconds: 5,
                average_fps: None,
                exit_code: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let st = Stats::load(&file);
        assert_eq!(
            (st.count(), st.longest(), st.last_played()),
            (3, Some(1800), 5000)
        );
        assert_eq!(st.average_fps(), Some(52.5), "weighted by session length");
        // LARP's own counter wins when it exists.
        assert_eq!(playtime_seconds(&dir.join("data"), &st), 2405);
        std::fs::create_dir_all(dir.join("data/P")).unwrap();
        std::fs::write(dir.join("data/P/playtime.txt"), "139977\n").unwrap();
        assert_eq!(playtime_seconds(&dir.join("data"), &st), 139_977);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn result_card_is_plain_and_complete() {
        let s = Session {
            seconds: 3900,
            average_fps: Some(59.96),
            lowest_fps: Some(41.0),
            profile: "Series X".into(),
            build: "v1.4-rc.2".into(),
            ..Default::default()
        };
        let card = result_card(&s, "Example GPU (12 GB)", "Sample Title");
        for want in [
            "Build: v1.4-rc.2",
            "Profile: Series X",
            "Graphics card: Example GPU (12 GB)",
            "Length: 1 h 05 min",
            "Average FPS (3D scene): 60.0",
            "Lowest 5 s report: 41.0",
        ] {
            assert!(card.contains(want), "{want}\n{card}");
        }
        assert!(result_card(&Session::default(), "g", "t").contains("not measured"));
    }
}
