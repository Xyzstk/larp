// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening web pages, folders and the player's own settings file, and asking the
//! desktop for a folder. Only `https://` addresses, existing folders, that one file,
//! and the fixed Windows Power Settings URI are handed to the system, never through a shell.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

/// `Ok` for an `https://` address with a host and nothing a shell or a browser's
/// command line could misread.
pub fn check_web_url(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("Only https:// links are opened, not {url}"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let bad = url.len() > 2000
        || url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "\"'`<>|^%!&;$(){}[]\\".contains(c));
    if host.is_empty() || host.contains('@') || !host.contains('.') || bad {
        return Err(format!("This link is not safe to open: {url}"));
    }
    Ok(())
}

/// Hears, from another thread, why something that was started did not open.
pub type Failed = Box<dyn FnOnce(String) + Send>;

/// The program that opens a link or a folder with whatever the player has set up.
fn opener() -> &'static str {
    if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    }
}

/// Why `program` could not be started, saying what to install where that is known.
pub fn not_started(program: &str, error: &std::io::Error) -> String {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    if program == "xdg-open" && matches!(error.kind(), NotFound | PermissionDenied) {
        "Nothing could be opened: xdg-open is not installed. Install the package xdg-utils to open links and folders from the launcher.".to_owned()
    } else {
        format!("Could not start {program}: {error}")
    }
}

/// Whether the opener did what it was asked, by its exit code. Windows' explorer
/// ends with 1 even after opening a folder, so only xdg-open is judged.
pub fn opened(program: &str, code: Option<i32>) -> bool {
    program != "xdg-open" || code == Some(0)
}

/// Starts `program` and waits for it on a thread of its own, so the finished
/// process is collected rather than left behind. Having started is not success:
/// `failed` hears of it when the program ends saying (by `ok`) that it opened nothing.
fn start(
    program: &str,
    args: &[&OsStr],
    what: &str,
    ok: fn(&str, Option<i32>) -> bool,
    failed: Failed,
) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| not_started(program, &e))?;
    let (program, what) = (program.to_owned(), what.to_owned());
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        if !ok(&program, code) {
            let ended = code.map_or(String::new(), |c| format!(" (it ended with code {c})"));
            failed(format!(
                "{what} was not opened: {program} found no program set up for it{ended}."
            ));
        }
    });
    Ok(())
}

pub fn open_url(url: &str, failed: Failed) -> Result<(), String> {
    check_web_url(url)?;
    start(opener(), &[url.as_ref()], url, opened, failed)
}

/// The one Windows Settings URI exposed by the launcher; never accept an arbitrary scheme.
pub const POWER_SETTINGS_URI: &str = "ms-settings:powersleep";

#[cfg(windows)]
pub fn open_power_settings(failed: Failed) -> Result<(), String> {
    start(
        opener(),
        &[OsStr::new(POWER_SETTINGS_URI)],
        "Windows Power Settings",
        opened,
        failed,
    )
}

#[cfg(not(windows))]
pub fn open_power_settings(_failed: Failed) -> Result<(), String> {
    Err("Windows Power Settings are only available on Windows".to_owned())
}

pub fn open_folder(dir: &Path, failed: Failed) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} does not exist yet.", dir.display()));
    }
    start(
        opener(),
        &[dir.as_os_str()],
        &dir.to_string_lossy(),
        opened,
        failed,
    )
}

/// Opens a text file for editing. Windows knows no program for a name like `user.env`
/// and would ask for one, so there it is Notepad, which every Windows has.
pub fn open_text_file(path: &Path, failed: Failed) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("{} does not exist yet.", path.display()));
    }
    let editor = if cfg!(windows) {
        "notepad.exe"
    } else {
        opener()
    };
    start(
        editor,
        &[path.as_os_str()],
        &path.to_string_lossy(),
        opened,
        failed,
    )
}

/// Asks the first installed program of `tries` (the desktop's own dialogs) for a
/// path. `Ok(None)`: the player closed the dialog without choosing. `Err`: none of
/// the programs could be started, which is said rather than taken for a cancel.
pub fn ask_dialog(
    tries: &[(&str, &[&str])],
    start_in: Option<&Path>,
) -> Result<Option<String>, String> {
    for (program, args) in tries {
        let mut cmd = Command::new(program);
        cmd.args(*args).stdin(Stdio::null()).stderr(Stdio::null());
        if let Some(dir) = start_in.filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        if let Ok(out) = cmd.output() {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            return Ok((out.status.success() && !path.is_empty()).then_some(path));
        }
    }
    let names: Vec<&str> = tries.iter().map(|(program, _)| *program).collect();
    Err(format!(
        "No file dialog was found. Install {}, or type the path in instead.",
        names.join(" or ")
    ))
}

/// The Linux desktop's dialog for choosing a folder: zenity, else kdialog.
pub fn desktop_folder_dialog() -> Result<Option<String>, String> {
    let zenity: &[&str] = &["--file-selection", "--directory"];
    let kdialog: &[&str] = &["--getexistingdirectory"];
    ask_dialog(&[("zenity", zenity), ("kdialog", kdialog)], None)
}

/// The Linux desktop's dialog for choosing a picture, opened in `start_in`.
pub fn desktop_picture_dialog(start_in: &Path) -> Result<Option<String>, String> {
    let zenity: &[&str] = &[
        "--file-selection",
        "--file-filter=Pictures | *.png *.jpg *.jpeg",
    ];
    let kdialog: &[&str] = &["--getopenfilename", ".", "*.png *.jpg *.jpeg"];
    ask_dialog(&[("zenity", zenity), ("kdialog", kdialog)], Some(start_in))
}

/// Shows `text` in a dialog of the desktop, for a problem met before the launcher
/// has a window of its own. Best effort: with no dialog program there is only the
/// terminal the launcher was started from.
#[cfg(not(windows))]
pub fn show_error(text: &str) {
    let tries = [
        (
            "zenity",
            vec![
                "--error".to_owned(),
                "--no-markup".to_owned(),
                format!("--text={text}"),
            ],
        ),
        ("kdialog", vec!["--error".to_owned(), text.to_owned()]),
    ];
    for (program, args) in tries {
        let shown = Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .status();
        if shown.is_ok() {
            return;
        }
    }
}

/// Shows `text` in a message box, for a problem met before the launcher has a window
/// of its own. A program without a console has no other place to say it.
#[cfg(windows)]
pub fn show_error(text: &str) {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(crate::APP_NAME)
        .set_description(text)
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_https_links_pass() {
        for ok in [
            crate::KOFI_URL,
            crate::WEBSITE_URL,
            "https://fluxer.gg/AbC123",
            "https://git.larpcity.xyz/larpcity/larp/releases/tag/v1.4-rc.2",
            "https://example.org/a?b=c#d",
        ] {
            assert!(check_web_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://larpcity.xyz/",
            "file:///C:/Windows/System32/calc.exe",
            "C:\\Windows\\System32\\calc.exe",
            "https://",
            "https://localhost",
            "https://user@evil.example/",
            "https://example.org/a b",
            "https://example.org/\" & calc.exe",
            "https://example.org/%windir%",
            "https://example.org/$(id)",
            "ms-settings:privacy",
            "javascript:alert(1)",
            "",
        ] {
            assert!(check_web_url(bad).is_err(), "{bad}");
        }
        assert!(open_folder(Path::new("Z:\\no\\such\\folder\\here"), Box::new(|_| {})).is_err());
        assert!(open_text_file(Path::new("Z:\\no\\such\\user.env"), Box::new(|_| {})).is_err());
    }

    #[test]
    fn a_missing_program_is_named_and_a_failed_open_is_said() {
        use std::sync::mpsc;
        use std::time::Duration;
        let none = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(not_started("xdg-open", &none).contains("Install the package xdg-utils"));
        assert!(not_started("explorer.exe", &none).starts_with("Could not start explorer.exe"));
        assert!(opened("xdg-open", Some(0)));
        assert!(!opened("xdg-open", Some(3)) && !opened("xdg-open", None));
        assert!(
            opened("explorer.exe", Some(1)),
            "explorer ends with 1 after opening a folder"
        );

        let hear = |tx: &mpsc::Sender<String>| -> Failed {
            let tx = tx.clone();
            Box::new(move |why| {
                let _ = tx.send(why);
            })
        };
        // A program that is not there: an error at once, with its name.
        let (tx, rx) = mpsc::channel();
        let missing = start("larpcity-no-such-program", &[], "it", opened, hear(&tx));
        assert!(missing.unwrap_err().contains("larpcity-no-such-program"));
        // One that starts and then says it opened nothing: waited for, and said.
        let (shell, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };
        let args: [&OsStr; 2] = [flag.as_ref(), "exit 3".as_ref()];
        start(
            shell,
            &args,
            "https://example.org/page",
            |_, code| code == Some(0),
            hear(&tx),
        )
        .unwrap();
        let why = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(
            why.starts_with("https://example.org/page was not opened") && why.contains("code 3"),
            "{why}"
        );
        // One that ends well: nothing is said, and the thread that waited is done.
        start(shell, &args, "it", |_, _| true, hear(&tx)).unwrap();
        drop(tx);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(20)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_dialog_that_cannot_be_started_is_not_a_cancel() {
        let none: [(&str, &[&str]); 2] = [
            ("larpcity-no-dialog-one", &["--directory"]),
            ("larpcity-no-dialog-two", &[]),
        ];
        let said = ask_dialog(&none, None).unwrap_err();
        assert!(
            said.contains("larpcity-no-dialog-one or larpcity-no-dialog-two")
                && said.contains("type the path"),
            "{said}"
        );
        // The first program that is installed answers; one that is not is passed over.
        let (shell, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };
        let print: &[&str] = &[flag, "echo picked-folder"];
        let close: &[&str] = &[flag, "exit 1"];
        assert_eq!(
            ask_dialog(&[none[0], (shell, print)], None)
                .unwrap()
                .as_deref(),
            Some("picked-folder")
        );
        assert_eq!(
            ask_dialog(&[(shell, close)], None).unwrap(),
            None,
            "closing the dialog is a cancel"
        );
    }
}

#[cfg(test)]
#[path = "links_power_tests.rs"]
mod power_settings_tests;
