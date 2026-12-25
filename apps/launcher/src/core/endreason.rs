// SPDX-License-Identifier: GPL-3.0-or-later
//! Why a run ended with an error, in words for the player: the last thing LARP's log
//! says about it, in plain words where the launcher knows the message, and as LARP
//! wrote it where not. Recognized local paths are cut to their last name and known
//! personal roots are replaced. Other text from the log can still be personal.

use super::logs::Redactor;
use super::releases;
use super::safemode::written_since;
use super::stats::without_colours;
use super::timefmt::parse_rfc3339;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

/// How much of the log's end is read. What ends a run is among the last lines, and one
/// line about a lost graphics driver can be tens of kilobytes long.
const TAIL: u64 = 1 << 20;
/// The longest part of a log line that is shown, in characters.
const LONGEST: usize = 240;

const UNSUPPORTED_GPU: &str = "host device: unsupported GPU: ";
const GPU_FAILURE: &str = "larp: host GPU failure: ";
const EXCEPTION: &str = "larp: unhandled exception ";

/// Why the run that was started at `since` ended, by its log. `None` when the log names
/// no error. `build` is the first line of BUILD.txt.
pub fn of_run(
    play_log: &Path,
    since: SystemTime,
    build: &str,
    redactor: &Redactor,
) -> Option<String> {
    // The log of an earlier run says nothing about this one.
    if !written_since(play_log, since) {
        return Some(
            "LARP wrote no log in this run. Console shows what its start script said.".to_owned(),
        );
    }
    explain(&tail(play_log).ok()?, build, redactor)
}

fn tail(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(TAIL);
    // Keep a first line only when it really starts here, not a suffix of a
    // longer line whose middle happens to look like a fatal error.
    let fragment = if start > 0 {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0];
        file.read_exact(&mut previous)?;
        previous[0] != b'\n'
    } else {
        file.seek(SeekFrom::Start(start))?;
        false
    };
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes)?;
    let first = if fragment {
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    Ok(String::from_utf8_lossy(&bytes[first..]).into_owned())
}

fn explain(log: &str, build: &str, redactor: &Redactor) -> Option<String> {
    let lines: Vec<_> = log.lines().map(without_colours).collect();
    let shown = |text: &str| shown(text, redactor);
    if let Some(why) = lines
        .iter()
        .rev()
        .find_map(|l| Some(l.split_once(UNSUPPORTED_GPU)?.1))
    {
        return Some(shown(&format!(
            "LARP does not support this graphics card: {why}"
        )));
    }
    // Before a crash further down, which can follow from it.
    if let Some(at) = lines.iter().rposition(|l| l.starts_with(GPU_FAILURE)) {
        // Windows' own words in it can go on in the next line.
        let said: Vec<&str> = lines[at..].iter().take(3).map(|l| &**l).collect();
        return Some(match removal_code(&said.join(" ")) {
            Some(code) => {
                format!("The graphics driver stopped working while the game ran ({code}).")
            }
            None => shown(&lines[at]["larp: ".len()..]),
        });
    }
    let last = lines.iter().rposition(|l| {
        l.starts_with(EXCEPTION)
            || l.starts_with("Error: ")
            || l.starts_with("error: ")
            || is_panic(l)
    });
    let Some(at) = last else {
        // No line says that it ended the run; the last error is the best there is.
        let message = lines.iter().rev().find_map(|l| logged_error(l))?;
        return Some(shown(&format!("The last error in the log: {message}")));
    };
    let line = &lines[at];
    if line.starts_with(EXCEPTION) {
        return Some(shown(&format!(
            "The game crashed: {}",
            &line["larp: ".len()..]
        )));
    }
    if is_panic(line) {
        let message = lines.get(at + 1).map_or("", |l| &**l);
        return Some(shown(&format!(
            "LARP stopped on an error of its own: {message}"
        )));
    }
    let message = with_causes(&line["Error: ".len()..], &lines[at + 1..]);
    if message.contains("no replacement shaders: none of these folders exists") {
        return Some(missing_shaders(build));
    }
    Some(shown(&message))
}

/// The folder is part of every package, so it is gone because somebody deleted it. LARP
/// starts with an empty one too, and then has no ray traced shadows and reflections.
fn missing_shaders(build: &str) -> String {
    let yours = match (super::larp::version_of(build), releases::flavor_of(build)) {
        (Some(version), Some(flavor)) => format!(" ({version}, {})", flavor.label()),
        _ => String::new(),
    };
    format!(
        "The folder shader-replace is missing from LARP's bin folder. Unpack the UPDATE zip of the version and platform you have{yours} over your Larp folder again. An empty folder with that name is not enough."
    )
}

/// `thread 'name' panicked at file:line:column:`; the message is the next line.
fn is_panic(line: &str) -> bool {
    line.starts_with("thread '") && line.contains(" panicked at ")
}

/// The code Windows gives for a lost graphics device: the reason of the removal where
/// the line has one, else the first code in it.
fn removal_code(text: &str) -> Option<&str> {
    fn code(text: &str) -> Option<&str> {
        text.match_indices("0x").find_map(|(at, _)| {
            let end = at + "0x887A0005".len();
            let candidate = text.get(at..end)?;
            // Other DXGI HRESULTs (invalid call, unsupported, not found)
            // describe failures too, but do not say the device was lost.
            let removed = ["0x887A0005", "0x887A0006", "0x887A0007", "0x887A0020"]
                .iter()
                .any(|known| candidate.eq_ignore_ascii_case(known));
            (removed && !text.as_bytes().get(end).is_some_and(u8::is_ascii_hexdigit))
                .then_some(candidate)
        })
    }
    let failure = text
        .split_once("; debug layer: ")
        .map_or(text, |(first, _)| first);
    if let Some((before, reason)) = failure.split_once("device removed: ") {
        code(reason).or_else(|| code(before))
    } else {
        code(failure)
    }
}

/// `first` and, after it, the reasons LARP lists under "Caused by:".
fn with_causes(first: &str, after: &[std::borrow::Cow<'_, str>]) -> String {
    let mut all = first.trim().to_owned();
    let mut rest = after.iter().skip_while(|l| l.trim().is_empty());
    if rest.next().is_some_and(|l| l.trim() == "Caused by:") {
        for cause in rest.take_while(|l| l.starts_with(' ')) {
            let cause = cause.trim();
            // More than one are numbered: `0: the first`.
            let cause = cause
                .split_once(": ")
                .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .map_or(cause, |(_, text)| text);
            all.push_str(": ");
            all.push_str(cause);
        }
    }
    all
}

/// The message of a `<time> ERROR <module>: <message>` line.
fn logged_error(line: &str) -> Option<&str> {
    parse_rfc3339(line)?;
    let (_, rest) = line.split_once(' ')?;
    let (_, message) = rest.trim_start().strip_prefix("ERROR ")?.split_once(": ")?;
    Some(message)
}

/// `text` for the screen: one line, not too long, with recognized personal paths shortened.
fn shown(text: &str, redactor: &Redactor) -> String {
    let text = without_folders(&redactor.apply(text));
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => format!("{}.", line.trim_end_matches('.')),
    }
}

/// `text` with recognized full paths cut to their last name. A folder can have a space
/// in it, so an unquoted path goes on to its last separator before the next path or URL.
fn without_folders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    while let Some(start) = path_start(text, rest) {
        out.push_str(&text[rest..start]);
        if let Some(scheme) = web_scheme(&text.as_bytes()[start..]) {
            // A web address separates paths but its own slashes are not folder names.
            let end = path_start(text, start + scheme).unwrap_or(text.len());
            out.push_str(&text[start..end]);
            rest = end;
            continue;
        }
        let file = file_scheme(&text.as_bytes()[start..]);
        let from = start + if file { "file://".len() } else { 1 };
        let end = quoted_path_end(text, start)
            .unwrap_or_else(|| path_start(text, from).unwrap_or(text.len()));
        let last = text[start..end]
            .rfind(['\\', '/'])
            .map_or(start, |i| start + i);
        if file {
            out.push_str(&text[start..start + "file:".len()]);
        }
        if let Some(root) = redacted_root(&text[start..]) {
            out.push_str(root);
        } else {
            out.push('…');
        }
        // The redactor does not know a home folder written with `%20` and the like: the last
        // name of such an address can be the user's, so nothing of it is kept.
        if !(file && text[start..end].contains('%')) {
            out.push_str(&text[last..end]);
        }
        rest = end;
    }
    out.push_str(&text[rest..]);
    out
}

/// A root already replaced by the redactor, followed by a path separator.
fn redacted_root(text: &str) -> Option<&'static str> {
    ["<home>", "<game-folder>"].into_iter().find(|root| {
        text.strip_prefix(*root)
            .is_some_and(|rest| rest.starts_with(['\\', '/']))
    })
}

/// Length of an HTTP(S) scheme at the start of a web address. Other schemes,
/// in particular a local file URI, do not exempt its folders from redaction.
fn web_scheme(bytes: &[u8]) -> Option<usize> {
    [b"http://".as_slice(), b"https://".as_slice()]
        .into_iter()
        .find(|scheme| bytes.get(..scheme.len()).is_some_and(|p| p.eq_ignore_ascii_case(scheme)))
        .map(<[u8]>::len)
}

/// A file URI is a local path, not a web address to retain.
fn file_scheme(bytes: &[u8]) -> bool {
    bytes.get(.."file://".len()).is_some_and(|p| p.eq_ignore_ascii_case(b"file://"))
}

/// A quoted path can contain punctuation that would otherwise begin another path.
fn quoted_path_end(text: &str, start: usize) -> Option<usize> {
    let quote = *text.as_bytes().get(start.checked_sub(1)?)?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    text.as_bytes()[start..]
        .iter()
        .position(|&b| b == quote)
        .map(|at| start + at)
}

/// Where the first full path or HTTP(S) address at or after `from` starts:
/// not in the middle of a word or of another path.
fn path_start(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let separator = |i: usize| matches!(bytes.get(i), Some(b'\\' | b'/'));
    let boundary = |i: usize| {
        i == 0
            || bytes[i - 1].is_ascii_whitespace()
            || matches!(
                bytes[i - 1],
                b'"' | b'\'' | b'`' | b'(' | b'[' | b'=' | b',' | b':' | b'<'
            )
    };
    (from..bytes.len()).find(|&i| {
        // A separator after a drive colon is not another path (also inside file:///C:/).
        let in_drive =
            i >= 2 && bytes[i - 1] == b':' && bytes[i - 2].is_ascii_alphabetic()
                && (boundary(i - 2) || (i >= 3 && separator(i - 3)));
        boundary(i)
            && !in_drive
            && match bytes[i] {
                b'<' => redacted_root(&text[i..]).is_some(),
                b'\\' => bytes.get(i + 1) == Some(&b'\\'),
                b'/' => bytes.get(i + 1).is_some_and(|b| !b.is_ascii_whitespace()),
                drive => {
                    web_scheme(&bytes[i..]).is_some()
                        || file_scheme(&bytes[i..])
                        || (drive.is_ascii_alphabetic()
                            && bytes.get(i + 1) == Some(&b':')
                            && separator(i + 2))
                }
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::temp_dir;
    use std::time::Duration;

    const BUILD: &str = "LarpCity v1.4-rc.4 - Windows AMD (UPDATE)";

    #[test]
    fn an_encoded_file_address_keeps_no_name() {
        for address in [
            "file:///C:/Users/Alex%20Doe",
            "FILE:///C:/Users/Alex%20Doe#part",
            "file:///C%3A/Users/Alex",
            "file://localhost/C:/Users/J%C3%BCrgen?x=1",
            "file:///home/my%20user",
            "file:///home/my%20user/PrivateProject/settings.xml",
        ] {
            let scheme = &address[.."file:".len()];
            assert_eq!(
                without_folders(&format!("cannot open {address}")),
                format!("cannot open {scheme}…")
            );
            // The text after a quoted one stays.
            let quoted = format!("cannot open \"{address}\": access denied");
            assert_eq!(
                without_folders(&quoted),
                format!("cannot open \"{scheme}…\": access denied")
            );
        }
        // Without an encoded character the last name helps and is not a home folder's.
        assert_eq!(without_folders("cannot open file:///opt/larp/settings.xml"), "cannot open file:…/settings.xml");
        // A web address is no folder.
        assert_eq!(without_folders("see https://example.org/a%20b"), "see https://example.org/a%20b");
    }

    #[test]
    fn unrelated_dxgi_codes_are_not_device_removal_reasons() {
        for code in [
            "0x887A0001",
            "0x887A0004",
            "0x887A0005F",
            "0x887Aabcd",
            "0x887A000",
        ] {
            assert_eq!(removal_code(code), None, "{code}");
        }
        assert_eq!(
            removal_code("failure (0x887A0001); debug layer: unrelated (0x887A0005)"),
            None
        );
        for code in ["0x887A0005", "0x887A0006", "0x887A0007", "0x887A0020"] {
            assert_eq!(removal_code(code), Some(code));
        }
        assert_eq!(
            removal_code("failure (0x887A0005); device removed: hung (0x887A0006)"),
            Some("0x887A0006")
        );
    }

    #[test]
    fn clipped_log_does_not_invent_error_from_first_line_fragment() {
        let dir = temp_dir("end-reason-clipped");
        let log = dir.join("play.log");
        let mut tail_bytes = b"Error: false reason\n".to_vec();
        tail_bytes.resize(TAIL as usize, b'a');
        for (prefix, starts) in [
            (b"INFO prefix ".as_slice(), false),
            (b"INFO prefix\n".as_slice(), true),
        ] {
            let bytes = [prefix, &tail_bytes].concat();
            std::fs::write(&log, bytes).unwrap();
            assert_eq!(
                tail(&log).unwrap().starts_with("Error: false reason"),
                starts
            );
        }
        // Every byte of the tail is inside a single partly-read line.
        std::fs::write(&log, vec![b'a'; TAIL as usize + 1]).unwrap();
        assert_eq!(tail(&log).unwrap(), "");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn alex() -> Redactor {
        Redactor::new(
            "C:\\Users\\Alex Doe",
            "Alex Doe",
            "ALEX-PC",
            "D:\\Games\\My Game",
        )
    }

    fn why(log: &str) -> Option<String> {
        explain(log, BUILD, &alex())
    }

    /// The line as `missing_folder` in `crates/larp-gpu/src/shader_replace.rs` writes it.
    #[test]
    fn a_missing_shader_folder_says_which_zip_to_unpack() {
        let log = "larp           build v1.4-rc.4\r\nError: no replacement shaders: none of these folders exists: C:\\Users\\Alex Doe\\Larp\\bin\\shader-replace, C:\\Users\\Alex Doe\\shader-replace (LARP_SHADER_REPLACE=<folder> names another)\r\n";
        let said = why(log).unwrap();
        assert!(said.contains("shader-replace is missing"), "{said}");
        assert!(
            said.contains("UPDATE zip") && said.contains("(v1.4-rc.4, Windows, AMD)"),
            "{said}"
        );
        assert!(!said.contains("Alex") && !said.contains('\\'), "{said}");
        // The same as the cause of another error, and without a BUILD.txt.
        let deeper = "Error: could not start\n\nCaused by:\n    0: the shaders\n    1: no replacement shaders: none of these folders exists: /opt/larp\n";
        let said = explain(deeper, "", &alex()).unwrap();
        assert!(said.contains("platform you have over your Larp"), "{said}");
    }

    #[test]
    fn a_lost_graphics_driver_is_told_with_the_reason_of_the_removal() {
        let log = "2026-12-24T17:14:58.564448Z ERROR larp_gpu::host: a host command list did not reset\nlarp: host GPU failure: a host command list did not reset (The GPU device instance has been suspended. (0x887A0005)); device removed: The driver was at fault.\r\nThe calling application should re-create the device. (0x887A0007); no breadcrumbs (0x887A0004)\nlarp: unhandled exception 0xc0000005 at game.dll+0x1\n";
        assert_eq!(
            why(log).unwrap(),
            "The graphics driver stopped working while the game ran (0x887A0007)."
        );
        let first = "larp: host GPU failure: the fence could not be signalled (0x887A0006)";
        assert!(why(first).unwrap().contains("0x887A0006"));
        assert_eq!(
            why("larp: host GPU failure: no list for the copy\n").unwrap(),
            "host GPU failure: no list for the copy."
        );
    }

    #[test]
    fn the_last_error_that_ends_a_run_is_shown_without_colours() {
        let log = "Error: an old one\n\u{1b}[2m2026-12-24T17:14:58.564448Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m \u{1b}[2mlarp_gpu::texheap\u{1b}[0m\u{1b}[2m:\u{1b}[0m not the end\nlarp: unhandled exception 0xc0000005 at game.dll+0x56edab (read 0xe)\n  rax 0x0\nlarp: no memory dump: the disk is full\n";
        assert_eq!(
            why(log).unwrap(),
            "The game crashed: unhandled exception 0xc0000005 at game.dll+0x56edab (read 0xe)."
        );
        let panic = "thread 'main' panicked at apps/larp/src/run.rs:9:5:\nno window\n";
        assert_eq!(
            why(panic).unwrap(),
            "LARP stopped on an error of its own: no window."
        );
        let card = "2026-12-24T17:14:58.564448Z ERROR larp_gpu::host: host device: unsupported GPU: it reports no DirectX ray tracing";
        assert_eq!(
            why(card).unwrap(),
            "LARP does not support this graphics card: it reports no DirectX ray tracing."
        );
        let logged = "2026-12-24T17:14:58.564448Z ERROR larp_gpu::texheap: a texture could not be placed\n2026-12-24T17:14:59.564448Z  INFO larp_gpu::host: 50.2 fps\n";
        assert_eq!(
            why(logged).unwrap(),
            "The last error in the log: a texture could not be placed."
        );
        assert_eq!(
            why("2026-12-24T17:14:59.5Z  INFO x: no ERROR y: here\n"),
            None
        );
    }

    #[test]
    fn no_folder_and_no_name_is_shown() {
        for (said, want) in [
            (
                "could not read E:\\Alex\\My Larp (old)\\data\\a.ini (os error 5)",
                "could not read …\\a.ini (os error 5).",
            ),
            (
                "no game at \"D:\\Games\\My Game\\title.exe\" or D:\\Old, Alex\\b.exe",
                "no game at \"<game-folder>\\title.exe\" or …\\b.exe.",
            ),
            ("\\\\ALEX-NAS\\Alex\\c.txt: gone", "…\\c.txt: gone."),
            (
                "cannot open /mnt/alex/Larp/x.so: gone",
                "cannot open …/x.so: gone.",
            ),
            (
                "read 5 / 6 and/or C: is full",
                "read 5 / 6 and/or C: is full.",
            ),
        ] {
            let got = why(&format!("Error: {said}\n")).unwrap();
            assert!(!got.to_lowercase().contains("alex"), "{got}");
            assert_eq!(got, want);
        }
        let long = why(&format!("Error: {}\n", "é ".repeat(900))).unwrap();
        assert!(long.ends_with('…') && long.chars().count() <= LONGEST + 1);
    }

    #[test]
    fn web_addresses_separate_local_paths_but_file_uris_hide_folders() {
        for (text, want) in [
            (
                r"cannot read E:\PrivateProject\a.ini, help https://example.org/guide/start",
                r"cannot read …\a.ini, help https://example.org/guide/start.",
            ),
            (
                r"guide HTTPS://example.org/start, cannot read E:\PrivateProject\a.ini",
                r"guide HTTPS://example.org/start, cannot read …\a.ini.",
            ),
            (
                "cannot load file:///var/PrivateProject/ClientSecret/settings.xml",
                "cannot load file:…/settings.xml.",
            ),
            (
                "cannot load file:///D:/Other/PrivateProject/settings.xml",
                "cannot load file:…/settings.xml.",
            ),
            (
                r#"cannot load "file:///var/PrivateProject:/ClientSecret/settings.xml""#,
                r#"cannot load "file:…/settings.xml"."#,
            ),
            (
                "cannot load FILE:///C:/Users/Alex Doe/PrivateProject/settings.xml",
                "cannot load FILE:…/settings.xml.",
            ),
        ] {
            assert_eq!(shown(text, &alex()), want, "{text}");
        }
    }

    #[test]
    fn quoted_posix_paths_keep_punctuation_inside_the_path() {
        let linux = Redactor::new("/home/alex", "alex", "ALEX-PC", "/opt/larp");
        assert_eq!(
            shown(
                r#"cannot load "/home/alex/PrivateProject:/ClientSecret/settings.xml" or "/opt/larp/Other, Client/next.ini""#,
                &linux
            ),
            r#"cannot load "<home>/settings.xml" or "<game-folder>/next.ini"."#
        );
    }

    #[test]
    fn nested_redacted_roots_and_unspaced_path_boundaries_hide_folders() {
        for (text, want) in [
            (
                r"cannot read C:\Users\Alex Doe\Private Project\ClientSecret\config.ini",
                r"cannot read <home>\config.ini.",
            ),
            (
                r"cannot read D:\Games\My Game\Private Project\ClientSecret\title.exe",
                r"cannot read <game-folder>\title.exe.",
            ),
            (
                r"cannot open:C:\Private Project\ClientSecret\x.ini",
                r"cannot open:…\x.ini.",
            ),
            (
                r"cannot open:<\\OTHER-NAS\Private Project\ClientSecret\x.ini>",
                r"cannot open:<…\x.ini>.",
            ),
            (
                r"cannot open C:\\Private Project\\ClientSecret\\x.ini",
                r"cannot open …\x.ini.",
            ),
        ] {
            let got = shown(text, &alex());
            assert_eq!(got, want, "{text}");
        }
        let linux = Redactor::new("/home/alex", "alex", "ALEX-PC", "/opt/larp");
        assert_eq!(
            shown(
                "cannot read /home/alex/Private Project/ClientSecret/config.ini",
                &linux
            ),
            "cannot read <home>/config.ini."
        );
        assert_eq!(
            shown(
                "cannot open:/opt/other/Private Project/ClientSecret/config.ini",
                &linux
            ),
            "cannot open:…/config.ini."
        );
        // The home folder alone: nothing of the user's name.
        assert_eq!(
            shown(r"cannot open C:\Users\Alex Doe", &alex()),
            "cannot open <home>."
        );
        assert_eq!(shown("cannot open /home/alex", &linux), "cannot open <home>.");
        // One path does not take the next one with it.
        assert_eq!(
            shown(
                r"cannot copy E:\Private\a.ini to C:\Users\Alex Doe\Private Project\b.ini",
                &alex()
            ),
            r"cannot copy …\a.ini to <home>\b.ini."
        );
        assert_eq!(
            shown("cannot load https://example.org/guide/start", &alex()),
            "cannot load https://example.org/guide/start."
        );
        assert_eq!(
            shown("Error code:0x887A0005 and 5 / 6", &alex()),
            "Error code:0x887A0005 and 5 / 6."
        );
    }

    #[test]
    fn only_the_log_of_this_run_counts() {
        let dir = temp_dir("end-reason");
        let log = dir.join("play.log");
        let now = SystemTime::now();
        let ask = |since| of_run(&log, since, BUILD, &alex());
        let none = "LARP wrote no log in this run";
        assert!(ask(now).unwrap().starts_with(none), "there is no log");
        // Longer than what is read of it.
        let mut text = "INFO line\n".repeat(TAIL as usize / 5);
        text.push_str("Error: the reason\n");
        std::fs::write(&log, &text).unwrap();
        assert_eq!(
            ask(now - Duration::from_secs(5)).as_deref(),
            Some("the reason.")
        );
        assert!(
            ask(now + Duration::from_secs(60))
                .unwrap()
                .starts_with(none)
        );
        std::fs::write(&log, "all is well\n").unwrap();
        assert_eq!(ask(now - Duration::from_secs(5)), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
