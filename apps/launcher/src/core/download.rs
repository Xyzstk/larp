// SPDX-License-Identifier: GPL-3.0-or-later
//! Resumable downloads that are only accepted when their SHA-256 matches.
//! Streaming verification follows Hi_Voltag3's launcher; resuming is new.

use super::net::Net;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const CANCELLED: &str = "Cancelled.";

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&hasher.finalize()));
        }
        hasher.update(&buf[..n]);
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The partial file of a download. The expected hash is part of the name, so a
/// leftover from another file is never continued.
pub fn part_path(dest: &Path, sha256: &str) -> PathBuf {
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    dest.with_file_name(format!("{name}.{}.part", &sha256[..sha256.len().min(12)]))
}

/// Downloads `url` to `dest`, continuing a partial file when the server allows it.
/// `dest` appears only after the whole file matched `sha256`; a file that does not
/// match is deleted. `progress(done, total)` is called as bytes arrive.
pub fn download(
    net: &Net,
    url: &str,
    dest: &Path,
    sha256: &str,
    size_hint: u64,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "No valid SHA-256 checksum is known for this file, so it will not be downloaded."
                .into(),
        );
    }
    let io = |e: std::io::Error| format!("Could not write the download: {e}");
    if dest.is_file() && sha256_file(dest).map_err(io)? == sha256 {
        return Ok(()); // Already here and intact: nothing to fetch.
    }
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(io)?;
    }
    let part = part_path(dest, &sha256);
    let mut hasher = Sha256::new();
    let mut have = 0u64;
    if let Ok(mut existing) = File::open(&part) {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = existing.read(&mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            have += n as u64;
        }
    }
    let range = format!("bytes={have}-");
    let mut headers = vec![("Accept", "application/octet-stream")];
    if have > 0 {
        headers.push(("Range", range.as_str()));
    }
    let resp = match net.get(url, &headers) {
        Ok(r) => Some(r),
        // 416: the server has no bytes after what we hold, so the part may be complete.
        Err(e) if have > 0 && e.contains("HTTP 416") => None,
        Err(e) => return Err(e),
    };
    if let Some(resp) = resp {
        let resumed = have > 0 && resp.status() == 206;
        if !resumed {
            hasher = Sha256::new();
            have = 0;
        }
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .map(|n| n + have)
            .unwrap_or(size_hint);
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(resumed)
            .truncate(!resumed)
            .open(&part)
            .map_err(io)?;
        let mut reader = resp.into_reader();
        let mut buf = vec![0u8; 1 << 16];
        progress(have, total);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into()); // The part stays for the next attempt.
            }
            let n = reader.read(&mut buf).map_err(|e| format!("The download was interrupted ({e}). Start it again to continue where it stopped."))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(io)?;
            hasher.update(&buf[..n]);
            have += n as u64;
            progress(have, total);
        }
        file.flush().map_err(io)?;
        if total > 0 && have < total {
            return Err(
                "The download stopped early. Start it again to continue where it stopped.".into(),
            );
        }
    }
    let actual = hex(&hasher.finalize());
    if actual != sha256 {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "The downloaded file does not match its published SHA-256 checksum and was deleted.\nExpected {sha256}\nGot      {actual}"
        ));
    }
    // The rename replaces a package of the same name in one step.
    fs::rename(&part, dest).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_files() {
        let dir = std::env::temp_dir().join(format!("lcl-dl-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc.bin");
        fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            part_path(&f, "ba7816bf8f01cfea")
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "abc.bin.ba7816bf8f01.part"
        );
        // A file that is already present and intact needs no network at all.
        let net = Net::new(false);
        let cancel = AtomicBool::new(false);
        download(
            &net,
            "https://unreachable.invalid/abc.bin",
            &f,
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD",
            3,
            &|_, _| {},
            &cancel,
        )
        .unwrap();
        // No checksum, no download.
        let err = download(
            &net,
            "https://unreachable.invalid/x",
            &dir.join("x"),
            "",
            0,
            &|_, _| {},
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("SHA-256"), "{err}");
        fs::remove_dir_all(dir).unwrap();
    }
}
