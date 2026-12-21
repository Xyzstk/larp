//! `larp doctor`: checks the replacement-shader folder the runtime will use and prints PASS/WARN/FAIL
//! with a one-line fix. Read-only: no user file is changed.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Pass,
    Warn,
    Fail,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Pass => "PASS",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Check {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Check {
            name,
            level: Level::Pass,
            detail: detail.into(),
            fix: None,
        }
    }

    fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            name,
            level: Level::Warn,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn fail(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            name,
            level: Level::Fail,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    fn push(&mut self, check: Check) {
        self.checks.push(check);
    }

    fn counts(&self) -> (usize, usize, usize) {
        let count = |level| self.checks.iter().filter(|c| c.level == level).count();
        (count(Level::Pass), count(Level::Warn), count(Level::Fail))
    }

    fn failed(&self) -> bool {
        self.checks.iter().any(|c| c.level == Level::Fail)
    }

    pub fn exit_code(&self) -> i32 {
        i32::from(self.failed())
    }

    pub fn print(&self) {
        for check in &self.checks {
            // Shareable by default: mask profile components in any path.
            println!(
                "{:<5} {:<26} {}",
                check.level.as_str(),
                check.name,
                crate::ziplogs::sanitize_text(&check.detail)
            );
            if let Some(fix) = &check.fix {
                println!("      fix: {}", crate::ziplogs::sanitize_text(fix));
            }
        }
        let (pass, warn, fail) = self.counts();
        // The crate's `println!` override (main.rs) needs a format string;
        // an empty one writes the same blank line as the standard `println!()`.
        println!("");
        println!("{pass} passed, {warn} warnings, {fail} failed");
    }

    pub fn json(&self) -> String {
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|c| {
                let fix = c.fix.as_ref().map_or_else(
                    || "null".to_owned(),
                    |f| format!("\"{}\"", json_escape(&crate::ziplogs::sanitize_text(f))),
                );
                format!(
                    "{{\"name\":\"{}\",\"status\":\"{}\",\"detail\":\"{}\",\"fix\":{}}}",
                    json_escape(c.name),
                    c.level.as_str().to_ascii_lowercase(),
                    json_escape(&crate::ziplogs::sanitize_text(&c.detail)),
                    fix
                )
            })
            .collect();
        let (pass, warn, fail) = self.counts();
        format!(
            "{{\"ok\":{},\"pass\":{pass},\"warn\":{warn},\"fail\":{fail},\"checks\":[{}]}}",
            !self.failed(),
            checks.join(",")
        )
    }
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Describes the executable location for the report. Actual replacement-folder
/// resolution is delegated to `larp_gpu::shader_replace`; these paths provide
/// package/source-build context but do not decide whether the runtime can start.
#[derive(Debug)]
pub(crate) struct Layout {
    pub exe: PathBuf,
    pub bin: PathBuf,
    pub root: PathBuf,
}

impl Layout {
    fn new(exe: PathBuf) -> Self {
        let exe = std::path::absolute(&exe).unwrap_or(exe);
        let bin = exe
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let root = bin
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| bin.clone(), Path::to_path_buf);
        Layout { exe, bin, root }
    }
}

pub fn run(json: bool) -> Result<i32> {
    let exe = std::env::current_exe().context("locating larp.exe")?;
    let report = inspect(&Layout::new(exe));
    if json {
        println!("{}", report.json());
    } else {
        report.print();
    }
    Ok(report.exit_code())
}

fn inspect(layout: &Layout) -> Report {
    let override_value = std::env::var_os("LARP_SHADER_REPLACE");
    inspect_with(layout, override_value.as_deref())
}

fn inspect_with(layout: &Layout, override_value: Option<&OsStr>) -> Report {
    let mut report = Report::default();
    report.push(check_shader_replace_folder(layout, override_value));
    report
}

fn check_shader_replace_folder(layout: &Layout, override_value: Option<&OsStr>) -> Check {
    use larp_gpu::shader_replace::FolderResolution;

    match larp_gpu::shader_replace::resolve_folder_for(
        crate::BUILT_SHADER_REPLACEMENTS,
        &layout.exe,
        override_value,
    ) {
        Ok(FolderResolution::Disabled) => Check::warn(
            "replacement shader folder",
            "replacement shaders are disabled by LARP_SHADER_REPLACE; the runtime will use translated shaders only",
            "Unset LARP_SHADER_REPLACE or set it to a readable replacement folder to enable replacements.",
        ),
        Ok(FolderResolution::NotFound { candidates }) => {
            let searched = if candidates.is_empty() {
                "<no candidate paths>".to_owned()
            } else {
                candidates
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            Check::fail(
                "replacement shader folder",
                format!("no readable replacement folder was found; searched: {searched}"),
                "Restore a readable shader-replace/ folder in the package's bin/ or Cargo target/ tree, or set LARP_SHADER_REPLACE to a readable folder.",
            )
        }
        Ok(FolderResolution::Found {
            folder, overridden, ..
        }) => {
            if let Err(error) = larp_gpu::shader_replace::check_replacement_folder(&folder) {
                return Check::fail(
                    "replacement shader folder",
                    error,
                    "Check the folder permissions or set LARP_SHADER_REPLACE to a readable folder.",
                );
            }
            let kind = executable_layout(layout);
            let origin = if overridden {
                "LARP_SHADER_REPLACE override"
            } else {
                "runtime search"
            };
            let detail = format!(
                "{origin} resolved {} ({})",
                folder.display(),
                kind.detail(layout)
            );
            if kind == ExecutableLayout::Nonstandard && !overridden {
                Check::warn(
                    "replacement shader folder",
                    detail,
                    "Move larp.exe into a package bin/ or Cargo target/ layout, or keep LARP_SHADER_REPLACE set to the readable folder.",
                )
            } else {
                Check::pass("replacement shader folder", detail)
            }
        }
        Err(error) => Check::fail(
            "replacement shader folder",
            error,
            "Check that the resolved folder exists and is readable, or set LARP_SHADER_REPLACE to a readable folder.",
        ),
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutableLayout {
    Packaged,
    SourceBuild,
    Nonstandard,
}

impl ExecutableLayout {
    fn detail(self, layout: &Layout) -> String {
        match self {
            ExecutableLayout::Packaged => {
                format!("packaged bin layout (Larp root: {})", layout.root.display())
            }
            ExecutableLayout::SourceBuild => {
                format!("Cargo source-build layout ({})", layout.bin.display())
            }
            ExecutableLayout::Nonstandard => {
                format!("nonstandard executable folder {}", layout.bin.display())
            }
        }
    }
}

fn executable_layout(layout: &Layout) -> ExecutableLayout {
    if path_name_is(&layout.bin, "bin") {
        ExecutableLayout::Packaged
    } else if layout
        .bin
        .parent()
        .is_some_and(|parent| path_name_is(parent, "target"))
        || layout
            .bin
            .parent()
            .and_then(Path::parent)
            .is_some_and(|parent| path_name_is(parent, "target"))
    {
        ExecutableLayout::SourceBuild
    } else {
        ExecutableLayout::Nonstandard
    }
}

fn path_name_is(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("larp-doctor-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn inspect_at(exe: PathBuf, override_value: Option<&OsStr>) -> Report {
        inspect_with(&Layout::new(exe), override_value)
    }

    fn only_check(report: &Report) -> &Check {
        assert_eq!(report.checks.len(), 1);
        &report.checks[0]
    }

    #[test]
    fn packaged_bin_resolves_its_shader_folder_case_insensitively() {
        let temp = TempDir::new("packaged");
        let bin = temp.path().join("BIN");
        let shaders = bin.join("shader-replace");
        fs::create_dir_all(&shaders).unwrap();

        let report = inspect_at(bin.join("larp.exe"), None);
        let check = only_check(&report);
        assert_eq!(check.level, Level::Pass, "{}", check.detail);
        assert!(
            check.detail.contains("packaged bin layout"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains(&shaders.display().to_string()),
            "{}",
            check.detail
        );
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn source_target_resolves_its_shader_folder_case_insensitively() {
        let temp = TempDir::new("source-target");
        let target = temp.path().join("Target");
        let shaders = target.join("shader-replace");
        fs::create_dir_all(&shaders).unwrap();

        let report = inspect_at(target.join("Debug").join("larp.exe"), None);
        let check = only_check(&report);
        assert_eq!(check.level, Level::Pass, "{}", check.detail);
        assert!(
            check.detail.contains("Cargo source-build layout"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains(&shaders.display().to_string()),
            "{}",
            check.detail
        );
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn source_target_triple_resolves_the_runtime_shader_folder() {
        let temp = TempDir::new("source-triple");
        let target = temp.path().join("target");
        let shaders = target.join("shader-replace");
        fs::create_dir_all(&shaders).unwrap();

        let exe = target
            .join("x86_64-pc-windows-msvc")
            .join("debug")
            .join("larp.exe");
        let report = inspect_at(exe, None);
        let check = only_check(&report);
        assert_eq!(check.level, Level::Pass, "{}", check.detail);
        assert!(
            check.detail.contains("Cargo source-build layout"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains(&shaders.display().to_string()),
            "{}",
            check.detail
        );
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn explicit_override_passes_outside_standard_layout() {
        let temp = TempDir::new("override");
        let exe = temp.path().join("custom-build").join("larp.exe");
        let shaders = temp.path().join("custom-replacements");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::create_dir_all(&shaders).unwrap();

        let report = inspect_at(exe, Some(shaders.as_os_str()));
        let check = only_check(&report);
        assert_eq!(check.level, Level::Pass, "{}", check.detail);
        assert!(check.fix.is_none());
        assert!(
            check.detail.contains("LARP_SHADER_REPLACE override"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains(&shaders.display().to_string()),
            "{}",
            check.detail
        );
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn missing_shader_folder_fails_with_every_candidate_path() {
        let temp = TempDir::new("missing");
        let exe = temp.path().join("target").join("debug").join("larp.exe");

        let report = inspect_at(exe, None);
        let check = only_check(&report);
        assert_eq!(check.level, Level::Fail, "{}", check.detail);
        assert!(check.detail.contains("searched:"), "{}", check.detail);
        assert!(check.detail.contains("shader-replace"), "{}", check.detail);
        assert!(check.fix.is_some(), "a fix is offered");
        assert_eq!(report.exit_code(), 1);
    }

    #[test]
    fn unreadable_override_fails_with_folder_path_and_os_error() {
        let temp = TempDir::new("unreadable");
        let exe = temp.path().join("custom-build").join("larp.exe");
        let not_a_folder = temp.path().join("not-a-folder");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&not_a_folder, b"not a directory").unwrap();

        let report = inspect_at(exe, Some(not_a_folder.as_os_str()));
        let check = only_check(&report);
        assert_eq!(check.level, Level::Fail, "{}", check.detail);
        assert!(check.detail.contains("cannot be read"), "{}", check.detail);
        assert!(
            check.detail.contains(&not_a_folder.display().to_string()),
            "{}",
            check.detail
        );
        assert!(check.detail.len() > not_a_folder.display().to_string().len() + 30);
        assert_eq!(report.exit_code(), 1);
    }

    #[test]
    fn explicitly_disabled_replacements_are_a_warning_not_a_failure() {
        let temp = TempDir::new("disabled");
        let exe = temp.path().join("bin").join("larp.exe");
        let report = inspect_at(exe, Some(OsStr::new("0")));
        let check = only_check(&report);
        assert_eq!(check.level, Level::Warn, "{}", check.detail);
        assert!(check.detail.contains("disabled"), "{}", check.detail);
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn pass_json_reports_ok_and_null_fix() {
        let temp = TempDir::new("pass-json");
        let bin = temp.path().join("bin");
        fs::create_dir_all(bin.join("shader-replace")).unwrap();

        let report = inspect_at(bin.join("larp.exe"), None);
        let json = report.json();
        assert!(json.contains("\"ok\":true"), "{json}");
        assert!(json.contains("\"status\":\"pass\""), "{json}");
        assert!(json.contains("\"fix\":null"), "{json}");
    }

    #[test]
    fn json_is_one_line_and_escapes_quotes_and_backslashes() {
        let report = Report {
            checks: vec![Check::fail(
                "x",
                "a \"quote\" \\ path\nand a tab\t",
                "do \"it\"",
            )],
        };
        let json = report.json();
        assert!(!json.contains('\n'), "{json}");
        assert!(json.contains("\"ok\":false"), "{json}");
        assert!(json.contains("\\\"quote\\\""), "{json}");
        assert!(json.contains("\\\\ path"), "{json}");
        assert!(json.contains("\\n"), "{json}");
        assert!(json.contains("\"fix\":\"do \\\"it\\\"\""), "{json}");
    }

    #[test]
    fn shareable_output_masks_user_profile_paths_in_text_and_json() {
        let report = Report {
            checks: vec![Check::fail(
                "cache",
                r"cache is D:\Users\Example Name\game\cache and cannot be written",
                r"allow writes to D:\Users\Example Name\game\cache",
            )],
        };
        let detail = crate::ziplogs::sanitize_text(&report.checks[0].detail);
        let fix = crate::ziplogs::sanitize_text(report.checks[0].fix.as_deref().unwrap());
        assert!(!detail.contains("Example Name"), "{detail}");
        assert!(!fix.contains("Example Name"), "{fix}");
        assert_eq!(detail.matches("<user>").count(), 1, "{detail}");
        assert_eq!(fix.matches("<user>").count(), 1, "{fix}");

        let json = report.json();
        assert!(!json.contains("Example Name"), "{json}");
        assert_eq!(json.matches("<user>").count(), 2, "{json}");
    }
}
