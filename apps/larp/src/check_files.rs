//! `larp check-files`: looks for damaged `.rpf` archives in the game folder
//! (`larp_archives`) and prints what to do about each. Read-only; it does not
//! start the game.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_archives::{LIMITS, Mode, QUICK_LIMITS, Report, Stopped};

/// Exit codes: nothing found, problems found, no check done.
const FINE: i32 = 0;
const PROBLEMS: i32 = 1;
const NOT_CHECKED: i32 = 2;

pub(crate) fn run(folder: Option<PathBuf>, full: bool) -> i32 {
    let package = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("game-dir.txt")));
    let chosen = folder.or_else(|| {
        configured(
            std::env::var_os("LARP_GAME_DIR"),
            package.and_then(|file| std::fs::read_to_string(file).ok()),
        )
    });
    let Some(folder) = chosen else {
        eprintln!(
            "No game folder is set. Name it: larp check-files \"D:\\Games\\MyGame\" (or set LARP_GAME_DIR)."
        );
        return NOT_CHECKED;
    };
    let mode = if full { Mode::Full } else { Mode::Quick };
    println!("Checking the .rpf files in {}", folder.display());
    let shown = AtomicU64::new(0);
    let terminal = std::io::stderr().is_terminal();
    let progress = |done: u64, total: u64| {
        let percent = done * 100 / total.max(1);
        if terminal && shown.swap(percent, Ordering::Relaxed) != percent {
            eprintln!("  {percent} %");
        }
    };
    match larp_archives::check_folder(&folder, mode, &progress, &AtomicBool::new(false)) {
        Ok(report) => {
            println!("{}", text(&report));
            exit_code(&report)
        }
        Err(Stopped::NotAGameFolder(why)) => {
            eprintln!("{why}");
            NOT_CHECKED
        }
        Err(Stopped::Cancelled) => NOT_CHECKED,
    }
}

/// The folder the start scripts would use: `LARP_GAME_DIR`, else the first
/// line of the package's `game-dir.txt`.
fn configured(variable: Option<OsString>, file: Option<String>) -> Option<PathBuf> {
    let set = |path: &Path| !path.as_os_str().is_empty();
    variable.map(PathBuf::from).filter(|p| set(p)).or_else(|| {
        let text = file?;
        let line = text.trim_start_matches('\u{feff}').lines().next()?;
        Some(PathBuf::from(line.trim().trim_matches('"'))).filter(|p| set(p))
    })
}

fn exit_code(report: &Report) -> i32 {
    if report.problems().next().is_some() {
        PROBLEMS
    } else {
        FINE
    }
}

fn text(report: &Report) -> String {
    let mut lines = Vec::new();
    for file in &report.files {
        let mark = if file.verdict.is_fine() { "OK     " } else { "PROBLEM" };
        lines.push(format!(
            "{mark} {} ({} bytes): {}",
            file.name,
            file.size,
            file.verdict.text()
        ));
        if !file.verdict.is_fine() {
            lines.push(format!("        {}", file.verdict.advice()));
        }
    }
    lines.push(String::new());
    lines.push(match report.problems().count() {
        0 => format!("{} files checked, no damage found.", report.files.len()),
        n => format!("{} files checked, {n} with a problem.", report.files.len()),
    });
    lines.push(LIMITS.to_owned());
    if report.mode == Mode::Quick {
        lines.push(format!("{QUICK_LIMITS} To run it, add --full."));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_archives::{Checked, Verdict};

    fn report(verdicts: &[(&str, Verdict)]) -> Report {
        Report {
            mode: Mode::Quick,
            files: verdicts
                .iter()
                .map(|(name, verdict)| Checked {
                    name: (*name).to_owned(),
                    size: 4096,
                    verdict: verdict.clone(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_problem_is_named_with_its_remedy_and_sets_the_exit_code() {
        let bad = report(&[("one.rpf", Verdict::Fine), ("two.rpf", Verdict::EndIsZero)]);
        let said = text(&bad);
        assert_eq!(exit_code(&bad), PROBLEMS);
        assert!(said.contains("OK      one.rpf"), "{said}");
        assert!(said.contains("PROBLEM two.rpf"), "{said}");
        assert_eq!(said.matches(larp_archives::ADVICE).count(), 1, "{said}");
        assert!(said.contains("2 files checked, 1 with a problem"), "{said}");

        let good = report(&[("one.rpf", Verdict::Fine)]);
        assert_eq!(exit_code(&good), FINE);
        assert!(!text(&good).contains("PROBLEM"));
        // A clean result never claims more than was looked at.
        assert!(text(&good).contains(LIMITS));
    }

    #[test]
    fn the_folder_comes_from_the_variable_then_from_the_package() {
        let file = || Some("\u{feff}D:\\From File\r\nsecond line\r\n".to_owned());
        let path = |p: &str| Some(PathBuf::from(p));
        assert_eq!(configured(Some("D:\\Set".into()), file()), path("D:\\Set"));
        assert_eq!(configured(None, file()), path("D:\\From File"));
        assert_eq!(configured(Some("".into()), file()), path("D:\\From File"));
        assert_eq!(configured(None, Some("\r\n".into())), None);
        assert_eq!(configured(None, None), None);
    }
}
