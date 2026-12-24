// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe zip reading and simple zip writing. Extraction follows Hi_Voltag3's
//! launcher: every entry must pass `enclosed_name()`, symlinks are skipped.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Refuse archives that would unpack to more than this (a real package is about 0.5 GB).
pub const MAX_UNPACKED: u64 = 8 << 30;
pub const MAX_ENTRIES: usize = 200_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Extracted {
    /// Files written, relative to the destination, with `/` separators.
    pub files: Vec<String>,
    pub bytes: u64,
    pub skipped_symlinks: usize,
}

fn rel_string(p: &Path) -> String {
    let mut out = String::with_capacity(p.as_os_str().len());
    for component in p.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name.to_string_lossy().as_ref());
    }
    out
}

/// Windows refuses or reinterprets these; a zip must not smuggle them in.
fn bad_component(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    let bytes = stem.as_bytes();
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
        || (bytes.len() == 4
            && bytes[3].is_ascii_digit()
            && stem.get(..3).is_some_and(|prefix| {
                prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT")
            }));
    name.contains(':')
        || name.ends_with([' ', '.'])
        || name.chars().any(|c| c.is_control())
        || reserved
}

/// The relative path an entry may be written to, or an error naming the entry.
/// Absolute paths, drive letters, `..` and device names all fail.
pub fn safe_entry_path(raw: &str, enclosed: Option<PathBuf>) -> Result<PathBuf, String> {
    let unsafe_path = || format!("The archive has an unsafe path and was not unpacked: {raw}");
    let path = enclosed.ok_or_else(unsafe_path)?;
    if raw.contains("..\\") || raw.starts_with(['/', '\\']) || raw.contains(':') {
        return Err(unsafe_path());
    }
    for c in path.components() {
        match c {
            Component::Normal(s) if !bad_component(&s.to_string_lossy()) => {}
            _ => return Err(unsafe_path()),
        }
    }
    Ok(path)
}

/// Unpacks `zip_path` into `dest`. When `strip_to` names a marker (as `bin/larp.exe`),
/// only what is beside the marker's package root is unpacked and that root is removed
/// from the paths. The whole archive is checked before the first byte is written.
pub fn extract(
    zip_path: &Path,
    dest: &Path,
    strip_to: Option<&[&str]>,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<Extracted, String> {
    let io = |e: io::Error| format!("Could not unpack: {e}");
    let mut zip = zip::ZipArchive::new(File::open(zip_path).map_err(io)?)
        .map_err(|_| "The file is not a valid zip archive.".to_string())?;
    if zip.len() > MAX_ENTRIES {
        return Err("The archive has too many entries and was not unpacked.".into());
    }
    // Pass 1: validate every name, find the package root, add up the size.
    let mut entries: Vec<(usize, PathBuf)> = Vec::with_capacity(zip.len());
    let mut total = 0u64;
    let mut out = Extracted::default();
    for i in 0..zip.len() {
        let f = zip
            .by_index_raw(i)
            .map_err(|e| format!("The archive is damaged: {e}"))?;
        let path = safe_entry_path(f.name(), f.enclosed_name())?;
        if f.is_symlink() {
            out.skipped_symlinks += 1;
            continue;
        }
        if !f.is_dir() {
            total = total.saturating_add(f.size());
            entries.push((i, path));
        }
    }
    if total > MAX_UNPACKED {
        return Err("The archive unpacks to more than is plausible for a LARP package and was not unpacked.".into());
    }
    let prefix = match strip_to {
        None => PathBuf::new(),
        Some(markers) => entries
            .iter()
            .find_map(|(_, p)| {
                let s = rel_string(p);
                markers.iter().find_map(|m| {
                    let root = s.strip_suffix(m)?;
                    (root.is_empty() || root.ends_with('/'))
                        .then(|| PathBuf::from(root.trim_end_matches('/')))
                })
            })
            .ok_or("This archive is not a LARP package for this system.")?,
    };
    out.files.reserve(entries.len());
    // Pass 2: write.
    let mut done = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    for (i, path) in entries {
        let Ok(rel) = path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(super::download::CANCELLED.into());
        }
        let target = dest.join(rel);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).map_err(io)?;
        }
        let mut f = zip
            .by_index(i)
            .map_err(|e| format!("The archive is damaged: {e}"))?;
        let declared = f.size();
        let mut file = File::create(&target).map_err(io)?;
        let mut written = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("The archive is damaged: {e}"))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > declared {
                return Err(
                    "The archive holds more data than it declares and was not unpacked.".into(),
                );
            }
            file.write_all(&buf[..n]).map_err(io)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exec = f.unix_mode().is_some_and(|m| m & 0o111 != 0)
                || target.extension().is_some_and(|e| e == "sh");
            let _ = fs::set_permissions(
                &target,
                fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
            );
        }
        done += written;
        out.bytes += written;
        out.files.push(rel_string(rel));
        progress(done, total);
    }
    Ok(out)
}

/// Collects files into a new zip. Paths in the archive use `/`.
pub struct ZipBuilder {
    writer: zip::ZipWriter<File>,
    tmp: PathBuf,
    dest: PathBuf,
    pub entries: usize,
}

impl ZipBuilder {
    /// Writes to `<dest>.tmp`; `finish` renames it to `dest`.
    pub fn create(dest: &Path) -> io::Result<Self> {
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension("zip.tmp");
        Ok(Self {
            writer: zip::ZipWriter::new(File::create(&tmp)?),
            tmp,
            dest: dest.to_owned(),
            entries: 0,
        })
    }
    fn options() -> zip::write::SimpleFileOptions {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true)
    }
    pub fn add_bytes(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        self.writer
            .start_file(name, Self::options())
            .map_err(io::Error::other)?;
        self.entries += 1;
        self.writer.write_all(bytes)
    }
    pub fn add_file(&mut self, name: &str, path: &Path) -> io::Result<()> {
        let mut f = File::open(path)?;
        self.writer
            .start_file(name, Self::options())
            .map_err(io::Error::other)?;
        self.entries += 1;
        io::copy(&mut f, &mut self.writer).map(|_| ())
    }
    /// Adds a folder and everything in it under `prefix/`. An empty folder is kept as an entry.
    pub fn add_dir(&mut self, prefix: &str, dir: &Path) -> io::Result<()> {
        let mut any = false;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.add_dir(&name, &entry.path())?;
            } else if kind.is_file() {
                self.add_file(&name, &entry.path())?;
            }
            any = true;
        }
        if !any {
            self.writer
                .add_directory(format!("{prefix}/"), Self::options())
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
    /// Records an empty folder.
    pub fn add_empty_dir(&mut self, name: &str) -> io::Result<()> {
        self.entries += 1;
        self.writer
            .add_directory(format!("{name}/"), Self::options())
            .map_err(io::Error::other)
    }
    /// Gives up: removes the unfinished file.
    pub fn abandon(self) {
        let tmp = self.tmp.clone();
        drop(self);
        let _ = fs::remove_file(tmp);
    }
    pub fn finish(self) -> io::Result<PathBuf> {
        // On the disk before the name says it is whole: a save backup must outlive a
        // power cut right after the saves it was made of were replaced.
        self.writer
            .finish()
            .map_err(io::Error::other)?
            .sync_all()?;
        fs::rename(&self.tmp, &self.dest)?;
        Ok(self.dest)
    }
}

/// A fresh, empty folder under the system temp folder (tests and staging).
pub fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::AtomicU32;
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "lcl-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    dir
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a zip with raw entry names, bypassing every check a normal writer makes.
    pub(crate) fn raw_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                w.add_directory(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
            } else {
                w.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(data).unwrap();
            }
        }
        w.finish().unwrap();
    }

    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn unpacks_a_package_and_strips_its_top_folder() {
        let dir = temp_dir("zip-ok");
        let zip = dir.join("p.zip");
        raw_zip(
            &zip,
            &[
                ("Larp/", b""),
                ("Larp/bin/larp.exe", b"MZ"),
                ("Larp/series-x.cmd", b"@echo off\r\n"),
                ("Larp/bin/dlss/readme.txt", b"x"),
                ("README-outside.txt", b"no"),
            ],
        );
        let out = extract(
            &zip,
            &dir.join("out"),
            Some(&["bin/larp.exe"]),
            &|_, _| {},
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(
            out.files,
            ["bin/larp.exe", "series-x.cmd", "bin/dlss/readme.txt"]
        );
        assert_eq!(fs::read(dir.join("out/bin/larp.exe")).unwrap(), b"MZ");
        assert!(
            !dir.join("out/README-outside.txt").exists(),
            "files outside the package root are not unpacked"
        );
        // A package whose files sit at the top level works too.
        raw_zip(&zip, &[("bin/larp.exe", b"MZ"), ("options.ini", b"a")]);
        let flat = extract(
            &zip,
            &dir.join("flat"),
            Some(&["bin/larp.exe"]),
            &|_, _| {},
            &no_cancel(),
        )
        .unwrap();
        assert_eq!(flat.files, ["bin/larp.exe", "options.ini"]);
        // Not a package for this system.
        raw_zip(&zip, &[("linux/run.sh", b"#!")]);
        assert!(
            extract(
                &zip,
                &dir.join("no"),
                Some(&["bin/larp.exe"]),
                &|_, _| {},
                &no_cancel()
            )
            .unwrap_err()
            .contains("not a LARP package")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_malicious_zip_writes_nothing_anywhere() {
        let dir = temp_dir("zip-evil");
        let outside = dir.join("escaped.txt");
        for evil in [
            "../escaped.txt",
            "Larp/../../escaped.txt",
            "..\\escaped.txt",
            "Larp\\..\\..\\escaped.txt",
            "/escaped.txt",
            "\\escaped.txt",
            "C:/escaped.txt",
            "C:\\escaped.txt",
            "Larp/bin/x.txt:stream",
            "Larp/NUL",
            "Larp/con.txt",
            "Larp/COM1",
            "Larp/PRN",
            "Larp/AUX",
            "Larp/LPT9",
            "Larp/trailing./a",
        ] {
            let zip = dir.join("evil.zip");
            raw_zip(&zip, &[("Larp/bin/larp.exe", b"MZ"), (evil, b"pwned")]);
            let dest = dir.join("out");
            let err = extract(
                &zip,
                &dest,
                Some(&["bin/larp.exe"]),
                &|_, _| {},
                &no_cancel(),
            )
            .unwrap_err();
            assert!(err.contains("unsafe path"), "{evil}: {err}");
            assert!(
                !dest.exists(),
                "{evil}: nothing may be written before the whole archive is checked"
            );
            assert!(!outside.exists(), "{evil}");
        }
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "only evil.zip is in the folder"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn builds_zips_with_folders_and_stops_on_cancel() {
        let dir = temp_dir("zip-build");
        fs::create_dir_all(dir.join("src/saves/slot")).unwrap();
        fs::create_dir_all(dir.join("src/storage")).unwrap();
        fs::write(dir.join("src/saves/slot/a.bin"), b"save").unwrap();
        let mut b = ZipBuilder::create(&dir.join("b.zip")).unwrap();
        b.add_dir("p/saves", &dir.join("src/saves")).unwrap();
        b.add_dir("p/storage", &dir.join("src/storage")).unwrap();
        b.add_bytes("manifest.json", b"{}").unwrap();
        let zip = b.finish().unwrap();
        let out = extract(&zip, &dir.join("out"), None, &|_, _| {}, &no_cancel()).unwrap();
        assert_eq!(out.files, ["p/saves/slot/a.bin", "manifest.json"]);
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            extract(&zip, &dir.join("c"), None, &|_, _| {}, &cancelled).unwrap_err(),
            super::super::download::CANCELLED
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[ignore = "manual CPU microbenchmark for archive path normalization"]
    fn path_normalization_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        let paths: Vec<PathBuf> = (0..20_000)
            .map(|i| PathBuf::from(format!("Larp/assets/zone_{}/model_{i:05}.bin", i % 128)))
            .collect();
        let start = Instant::now();
        let mut path_checksum = 0usize;
        for _ in 0..10 {
            for path in &paths {
                path_checksum = path_checksum.wrapping_add(black_box(rel_string(path)).len());
            }
        }
        let path_elapsed = start.elapsed();

        let names = [
            "CON",
            "con.txt",
            "PRN",
            "aux.bin",
            "NUL",
            "COM1",
            "lpt9",
            "normal.bin",
            "asset-01.bin",
        ];
        let start = Instant::now();
        let mut bad_count = 0usize;
        for _ in 0..200_000 {
            for name in names {
                bad_count += black_box(bad_component(name)) as usize;
            }
        }
        let component_elapsed = start.elapsed();

        assert_eq!(bad_count, 1_400_000);
        eprintln!(
            "rel_string: {} paths x 10 in {:?}; bad_component: 1.8M checks in {:?}; checksum={path_checksum}",
            paths.len(),
            path_elapsed,
            component_elapsed
        );
    }
}
