// SPDX-License-Identifier: GPL-3.0-or-later
//! One-click report bundle: the logs and settings a bug report needs, zipped,
//! with personal paths replaced before anything is written.

use super::timefmt;
use super::ziputil::ZipBuilder;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Text files larger than this are cut to their first and last halves of it.
pub const MAX_TEXT: usize = 24 << 20;
/// A crash dump larger than this is left out even when dumps are asked for.
pub const MAX_DUMP: u64 = 256 << 20;

/// Replaces what identifies the player in a line of text: the home folder, the user
/// name inside other paths, the computer name and the game folder.
#[derive(Clone, Debug, Default)]
pub struct Redactor {
    /// (text to find, replacement), longest first.
    rules: Vec<(String, String)>,
}

impl Redactor {
    pub fn new(home: &str, user: &str, computer: &str, game_dir: &str) -> Self {
        let mut rules = Vec::new();
        let mut add = |find: &str, with: &str| {
            let find = find.trim().trim_end_matches(['\\', '/']);
            if find.len() >= 3 {
                rules.push((find.to_owned(), with.to_owned()));
                // Logs written through Wine or JSON use the other separator or doubled ones.
                if find.contains('\\') {
                    rules.push((find.replace('\\', "/"), with.to_owned()));
                    rules.push((find.replace('\\', "\\\\"), with.to_owned()));
                }
            }
        };
        add(game_dir, "<game-folder>");
        add(home, "<home>");
        add(computer, "<computer>");
        if user.trim().len() >= 3 {
            for sep in ['\\', '/'] {
                rules.push((
                    format!("{sep}Users{sep}{}", user.trim()),
                    format!("{sep}Users{sep}<user>"),
                ));
                rules.push((
                    format!("{sep}home{sep}{}", user.trim()),
                    format!("{sep}home{sep}<user>"),
                ));
            }
        }
        rules.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        rules.dedup();
        Self { rules }
    }

    /// From this process's environment and the configured game folder.
    pub fn for_this_pc(game_dir: &str) -> Self {
        let var = |n: &str| std::env::var(n).unwrap_or_default();
        let home = if cfg!(windows) {
            var("USERPROFILE")
        } else {
            var("HOME")
        };
        let user = if cfg!(windows) {
            var("USERNAME")
        } else {
            var("USER")
        };
        let computer = if cfg!(windows) {
            var("COMPUTERNAME")
        } else {
            host_name(&var("HOSTNAME"), Path::new("/proc/sys/kernel/hostname"))
        };
        Self::new(&home, &user, &computer, game_dir)
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (find, with) in &self.rules {
            out = replace_ignore_case(&out, find, with);
        }
        out
    }
}

/// Windows paths differ in case from one tool to the next; match them all.
fn replace_ignore_case(text: &str, find: &str, with: &str) -> String {
    if !text.is_ascii() || !find.is_ascii() {
        return text.replace(find, with);
    }
    let (lower, needle) = (text.to_ascii_lowercase(), find.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + i]);
        out.push_str(with);
        at += i + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

fn read_trimmed<R: Read + Seek>(mut input: R, limit: usize) -> io::Result<String> {
    debug_assert!(limit >= 2);
    let len = input.seek(SeekFrom::End(0))?;
    let half = limit / 2;
    if len <= limit as u64 {
        input.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::with_capacity(len as usize);
        input
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() <= limit {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        // The log grew after its length was read. Keep only the head before seeking to its tail.
        bytes.truncate(half);
        return format_trimmed(input, bytes, limit);
    }
    input.seek(SeekFrom::Start(0))?;
    let mut head = Vec::with_capacity(half);
    input.by_ref().take(half as u64).read_to_end(&mut head)?;
    format_trimmed(input, head, limit)
}

fn format_trimmed<R: Read + Seek>(
    mut input: R,
    mut head: Vec<u8>,
    limit: usize,
) -> io::Result<String> {
    let half = limit / 2;
    let end = input.seek(SeekFrom::End(0))?;
    if end <= limit as u64 {
        input.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::with_capacity(end as usize);
        input
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() <= limit {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.truncate(half);
        head = bytes;
    }
    let end = input.seek(SeekFrom::End(0))?;
    input.seek(SeekFrom::Start(end.saturating_sub(half as u64)))?;
    let mut tail = Vec::with_capacity(half);
    input.take(half as u64).read_to_end(&mut tail)?;
    let omitted = end
        .saturating_sub(head.len() as u64)
        .saturating_sub(tail.len() as u64);
    Ok(format!(
        "{}\n\n[... {} bytes left out by the launcher ...]\n\n{}",
        String::from_utf8_lossy(&head),
        omitted,
        String::from_utf8_lossy(&tail)
    ))
}

fn read_trimmed_text(path: &Path) -> io::Result<String> {
    read_trimmed(std::fs::File::open(path)?, MAX_TEXT)
}

pub struct BundleRequest<'a> {
    pub larp_root: &'a Path,
    pub data_dir: &'a Path,
    /// Text files kept outside the Larp folder (on Linux the play log, `launch.ini`
    /// and `linux.env`): the name each gets in the zip, and where it is.
    pub extra_files: &'a [(String, PathBuf)],
    pub out_dir: &'a Path,
    /// Already-formatted system information (see `sysinfo::report`).
    pub system_info: &'a str,
    pub console_lines: &'a [String],
    pub include_dumps: bool,
    pub redactor: &'a Redactor,
    pub now: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Bundle {
    pub path: PathBuf,
    pub files: Vec<String>,
}

fn text_files_in(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
        })
        .collect();
    out.sort();
    out
}

/// The PC's name on Linux. `HOSTNAME` is a variable of the shell that is seldom
/// passed on to programs, so when it is empty the kernel's own record is read.
pub fn host_name(from_env: &str, kernel_file: &Path) -> String {
    let name = from_env.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    std::fs::read_to_string(kernel_file)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// Writes `larp-report-<time>.zip` into `out_dir`: play logs, LARP's settings files,
/// each profile's crash list and settings, system information and the launcher's
/// console. Saves are never included; crash dumps only when asked for.
pub fn bundle(req: &BundleRequest) -> Result<Bundle, String> {
    let io = |e: std::io::Error| format!("Could not write the report: {e}");
    let dest = req
        .out_dir
        .join(format!("larp-report-{}.zip", timefmt::stamp(req.now)));
    let mut zip = ZipBuilder::create(&dest).map_err(io)?;
    let mut files = Vec::new();
    let mut add_text = |zip: &mut ZipBuilder, name: String, path: &Path| -> Result<(), String> {
        if let Ok(text) = read_trimmed_text(path) {
            let redacted = req.redactor.apply(&text);
            zip.add_bytes(&name, redacted.as_bytes()).map_err(io)?;
            files.push(name);
        }
        Ok(())
    };
    for (folder, dir) in [
        ("logs", req.larp_root.join("logs")),
        ("bin-logs", req.larp_root.join("bin").join("logs")),
    ] {
        for path in text_files_in(&dir, &["log", "txt"]) {
            add_text(
                &mut zip,
                format!(
                    "{folder}/{}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
                &path,
            )?;
        }
    }
    for name in ["BUILD.txt", "options.ini", "controls.ini", "user.env"] {
        add_text(&mut zip, name.to_owned(), &req.larp_root.join(name))?;
    }
    for (name, path) in req.extra_files {
        add_text(&mut zip, name.clone(), path)?;
    }
    let mut dumps: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    let mut profiles: Vec<PathBuf> = std::fs::read_dir(req.data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    profiles.sort();
    for profile in profiles {
        let id = profile
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        for name in ["crashes.log", "settings.ini", "stalls.log"] {
            add_text(
                &mut zip,
                format!("profile-{id}/{name}"),
                &profile.join(name),
            )?;
        }
        for dump in text_files_in(&profile, &["dmp"]) {
            if let Ok(meta) = dump.metadata() {
                if meta.len() <= MAX_DUMP {
                    dumps.push((
                        meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                        format!(
                            "profile-{id}/{}",
                            dump.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        dump,
                    ));
                }
            }
        }
    }
    drop(add_text);
    if req.include_dumps {
        // Only the newest dump: they are large and hold a copy of the game's memory.
        if let Some((_, name, path)) = dumps.into_iter().max_by_key(|d| d.0) {
            zip.add_file(&name, &path).map_err(io)?;
            files.push(name);
        }
    }
    zip.add_bytes(
        "system-info.txt",
        req.redactor.apply(req.system_info).as_bytes(),
    )
    .map_err(io)?;
    files.push("system-info.txt".into());
    if !req.console_lines.is_empty() {
        zip.add_bytes(
            "launcher-console.txt",
            req.redactor
                .apply(&req.console_lines.join("\r\n"))
                .as_bytes(),
        )
        .map_err(io)?;
        files.push("launcher-console.txt".into());
    }
    let path = zip.finish().map_err(io)?;
    Ok(Bundle { path, files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ziputil::{extract, temp_dir};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn bounded_text_read_keeps_small_files_whole_and_large_files_edges_only() {
        let small = read_trimmed(std::io::Cursor::new(b"small"), 10).unwrap();
        assert_eq!(small, "small");

        let large = read_trimmed(std::io::Cursor::new(b"0123456789abcdefghij"), 10).unwrap();
        assert!(large.starts_with("01234"), "{large}");
        assert!(large.ends_with("fghij"), "{large}");
        assert!(
            large.contains("[... 10 bytes left out by the launcher ...]"),
            "{large}"
        );
    }

    #[test]
    fn redacts_personal_paths_in_every_spelling() {
        let r = Redactor::new(
            "C:\\Users\\Alex Doe",
            "Alex Doe",
            "ALEX-PC",
            "D:\\Games\\My Game\\",
        );
        let text = "game: D:\\Games\\My Game\\title.exe\nlog: c:\\users\\alex doe\\AppData\\x.log\njson: \"C:\\\\Users\\\\Alex Doe\\\\a\"\nwine: C:/Users/Alex Doe/b and /home/Alex Doe/c\nhost ALEX-PC, other user E:\\Users\\Alex Doe\\d\nunrelated: Alexander";
        let out = r.apply(text);
        assert!(!out.to_lowercase().contains("alex doe"), "{out}");
        assert!(
            !out.contains("ALEX-PC") && !out.contains("My Game"),
            "{out}"
        );
        assert!(out.contains("game: <game-folder>\\title.exe"));
        assert!(out.contains("log: <home>\\AppData\\x.log"));
        assert!(out.contains("E:\\Users\\<user>\\d"));
        assert!(
            out.contains("unrelated: Alexander"),
            "plain words are left alone"
        );
        // Empty or tiny inputs make no rules (nothing like replacing every "a").
        assert_eq!(
            Redactor::new("", "ab", "", "").apply("ab C:\\x"),
            "ab C:\\x"
        );
    }

    #[test]
    fn bundles_logs_settings_and_system_info_without_saves() {
        let dir = temp_dir("logs");
        let (root, data) = (dir.join("Larp"), dir.join("Larp").join("data"));
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::create_dir_all(data.join("P1/saves")).unwrap();
        std::fs::write(
            root.join("logs/play.log"),
            "game: D:\\Games\\My Game\\title.exe\r\nuser C:\\Users\\Alex Doe\\x\r\n",
        )
        .unwrap();
        std::fs::write(root.join("logs/old.txt"), "old").unwrap();
        std::fs::write(root.join("logs/skip.bin"), "bin").unwrap();
        std::fs::write(root.join("BUILD.txt"), "LarpCity v1").unwrap();
        std::fs::write(
            root.join("user.env"),
            "LARP_DLSS_PATH=C:\\Users\\Alex Doe\\dlss\r\n",
        )
        .unwrap();
        std::fs::write(data.join("P1/crashes.log"), "unix time 1, process 2").unwrap();
        std::fs::write(data.join("P1/saves/slot.bin"), "SAVE").unwrap();
        std::fs::write(data.join("P1/crash-1.dmp"), "old dump").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(data.join("P1/crash-2.dmp"), "new dump").unwrap();
        let redactor = Redactor::new(
            "C:\\Users\\Alex Doe",
            "Alex Doe",
            "ALEX-PC",
            "D:\\Games\\My Game",
        );
        let console = vec![
            "exit 1".to_owned(),
            "path C:\\Users\\Alex Doe\\y".to_owned(),
        ];
        // What Linux keeps outside the Larp folder is named by the caller.
        let outside = dir.join("home/.local/share/larp");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("play.log"),
            "prefix C:\\Users\\Alex Doe\\pfx on ALEX-PC\n",
        )
        .unwrap();
        let extra = vec![
            ("linux/play.log".to_owned(), outside.join("play.log")),
            ("linux/launch.ini".to_owned(), outside.join("not-there.ini")),
        ];
        let mut req = BundleRequest {
            larp_root: &root,
            data_dir: &data,
            extra_files: &extra,
            out_dir: &dir.join("out"),
            system_info: "PC ALEX-PC\r\nGPU x",
            console_lines: &console,
            include_dumps: false,
            redactor: &redactor,
            now: 1_797_225_583,
        };
        let b = bundle(&req).unwrap();
        assert_eq!(
            b.path.file_name().unwrap(),
            "larp-report-20261214-051943.zip"
        );
        assert_eq!(
            b.files,
            [
                "logs/old.txt",
                "logs/play.log",
                "BUILD.txt",
                "user.env",
                "linux/play.log",
                "profile-P1/crashes.log",
                "system-info.txt",
                "launcher-console.txt"
            ]
        );

        let out = dir.join("unzipped");
        extract(&b.path, &out, None, &|_, _| {}, &AtomicBool::new(false)).unwrap();
        let mut all = String::new();
        for f in &b.files {
            all.push_str(&std::fs::read_to_string(out.join(f)).unwrap());
        }
        assert!(
            !all.contains("Alex Doe") && !all.contains("ALEX-PC") && !all.contains("My Game"),
            "{all}"
        );
        assert!(
            all.contains("<game-folder>\\title.exe") && all.contains("LARP_DLSS_PATH=<home>\\dlss")
        );
        assert!(!all.contains("SAVE"));
        assert!(all.contains("prefix <home>\\pfx on <computer>"), "{all}");

        // The PC's name on Linux: the variable when it is passed on, else the kernel's.
        let kernel = dir.join("hostname");
        std::fs::write(&kernel, "alex-desktop\n").unwrap();
        assert_eq!(host_name("", &kernel), "alex-desktop");
        assert_eq!(host_name(" from-shell ", &kernel), "from-shell");
        assert_eq!(host_name("", &dir.join("absent")), "");

        req.include_dumps = true;
        req.now += 1;
        let with_dump = bundle(&req).unwrap();
        assert!(
            with_dump
                .files
                .contains(&"profile-P1/crash-2.dmp".to_owned()),
            "{:?}",
            with_dump.files
        );
        assert!(
            !with_dump
                .files
                .contains(&"profile-P1/crash-1.dmp".to_owned()),
            "only the newest dump"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
