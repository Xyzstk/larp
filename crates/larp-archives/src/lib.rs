//! Finds damaged `.rpf` archives in the player's game folder before the game
//! crashes on them: files that are missing, cut off, or partly zeros after an
//! interrupted copy or extraction.
//!
//! Only sizes, the few header fields that are not encrypted, and blocks of
//! zeros are looked at. Nothing is decrypted or unpacked and nothing is
//! written. An archive does not say how long it should be, so a file that was
//! cut off at a multiple of 16 bytes and has no zeros is not noticed:
//! [`LIMITS`] tells the player so.
//!
//! `larp check-files` and the launcher both use this crate.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The archives LARP's own documentation names; a folder without one of them
/// is not complete. Every other `.rpf` that is found is checked as well.
pub const REQUIRED: [&str; 6] = [
    "appdata0.rpf",
    "common.rpf",
    "data.rpf",
    "levels.rpf",
    "packs.rpf",
    "pack/story000_restofworld/story000_restofworld.rpf",
];

/// What to do about a file that is not fine.
pub const ADVICE: &str = "Copy that file again from your own backup of the game, then check again. If the new copy has the same problem, the backup is damaged too.";

/// What to do about a file the disk could not give.
pub const READ_ADVICE: &str = "Close other programs that may use the file and check again. If it still cannot be read, check the drive for errors, then copy the file again from your own backup.";

/// What a check without findings does not prove.
pub const LIMITS: &str = "This check finds missing files, damaged headers and large blocks of zeros. It cannot see every kind of damage: if the game still crashes, compare the sizes and SHA-256 hashes with your backup.";

/// What a quick check without findings does not prove either.
pub const QUICK_LIMITS: &str = "This was the quick check, which reads samples of each file. It can miss a block of zeros that lies between two samples; only the full check reads every byte, which takes minutes.";

const PAGE: usize = 4096;

/// This many zero bytes in a row are damage. Good archives have zeros too:
/// the longest run in a complete copy of the game, every byte of its 22
/// archives (161 GB) read, is 58,732 bytes.
pub const HOLE: u64 = 1 << 20;

/// How many places of a file the quick check looks at.
const PROBES: u64 = 1024;

/// How much the full check reads at a time.
const CHUNK: usize = 4 << 20;

/// The part of the header that is not encrypted.
const HEADER: usize = 0x40;

/// How much of the end is looked at for zeros. None of the 22 archives of a
/// complete copy ends in even one zero byte.
const END: u64 = PAGE as u64;

/// How thoroughly the inside of a file is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Evenly spaced places: seconds on an SSD. Finds every block of zeros
    /// longer than a thousandth of its file and [`HOLE`]; smaller ones by luck.
    Quick,
    /// Every byte: finds every block of zeros of [`HOLE`] bytes and a page.
    Full,
}

/// What is known of one archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Fine,
    /// A [`REQUIRED`] archive that is not there; `renamed` is a file beside
    /// its place that looks like a copy of it (`appdata0 (1).rpf`).
    Missing { renamed: Option<String> },
    TooShort,
    NotAnArchive,
    /// The header's own numbers make no sense, or need a longer file.
    HeaderDoesNotFit,
    NotAMultipleOf16,
    StartIsZero,
    EndIsZero,
    /// At least [`HOLE`] bytes of zeros around this offset.
    Hole { at: u64 },
    /// The system could not read the file.
    CannotRead(String),
}

impl Verdict {
    pub fn is_fine(&self) -> bool {
        *self == Verdict::Fine
    }

    /// The finding, for the player.
    pub fn text(&self) -> String {
        match self {
            Verdict::Fine => "no damage found".into(),
            Verdict::Missing { renamed: None } => "missing".into(),
            Verdict::Missing { renamed: Some(name) } => {
                format!("missing, but there is a file named \"{name}\"")
            }
            Verdict::TooShort => "too short to be an archive: it was cut off".into(),
            Verdict::NotAnArchive => "does not start like an .rpf archive".into(),
            Verdict::HeaderDoesNotFit => {
                "its header does not fit its size: it was cut off or is damaged".into()
            }
            Verdict::NotAMultipleOf16 => {
                "its size is not a multiple of 16 bytes: it was cut off".into()
            }
            Verdict::StartIsZero => "its start is all zeros".into(),
            Verdict::EndIsZero => "its end is all zeros: the copy was not finished".into(),
            Verdict::Hole { at } => format!(
                "a large block of zeros at {:.1} MiB: part of the copy is missing",
                *at as f64 / (1 << 20) as f64
            ),
            Verdict::CannotRead(why) => format!("could not be read ({why})"),
        }
    }

    /// What the player can do about it; empty for a file that is fine.
    pub fn advice(&self) -> String {
        match self {
            Verdict::Fine => String::new(),
            Verdict::Missing { renamed: Some(name) } => format!(
                "If \"{name}\" is that file, give it back its name. Otherwise copy the missing file from your own backup of the game. Then check again."
            ),
            Verdict::CannotRead(_) => READ_ADVICE.into(),
            _ => ADVICE.into(),
        }
    }
}

/// One archive of the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The path inside the game folder, with `/`.
    pub name: String,
    pub size: u64,
    pub verdict: Verdict,
}

/// The result for a whole folder, ordered by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub mode: Mode,
    pub files: Vec<Checked>,
}

impl Report {
    pub fn problems(&self) -> impl Iterator<Item = &Checked> {
        self.files.iter().filter(|f| !f.verdict.is_fine())
    }
}

/// Why there is no report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopped {
    Cancelled,
    /// The folder cannot be opened, or has no archive: not a game folder.
    NotAGameFolder(String),
}

/// Checks every `.rpf` under `folder` and that the [`REQUIRED`] ones are
/// there. `progress` gets the bytes looked at so far and in all.
pub fn check_folder(
    folder: &Path,
    mode: Mode,
    progress: &dyn Fn(u64, u64),
    cancel: &AtomicBool,
) -> Result<Report, Stopped> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err(Stopped::Cancelled);
    }
    if let Err(e) = std::fs::read_dir(folder) {
        return Err(Stopped::NotAGameFolder(format!(
            "The folder {} cannot be opened ({e}).",
            folder.display()
        )));
    }
    let mut found = Found::default();
    found.walk(folder, "", &cancelled)?;
    if cancelled() {
        return Err(Stopped::Cancelled);
    }
    if found.archives.is_empty() && found.failed.is_empty() {
        return Err(Stopped::NotAGameFolder(format!(
            "There is no .rpf file in {}. Choose the folder that has the game's executable and its .rpf files.",
            folder.display()
        )));
    }
    let total = found.archives.iter().map(|a| to_read(a.size, mode)).sum();
    let mut before = 0;
    let mut files = found.failed;
    for name in REQUIRED {
        let same = |other: &str| other.eq_ignore_ascii_case(name);
        if !found.archives.iter().any(|a| same(&a.name)) && !files.iter().any(|f| same(&f.name)) {
            files.push(Checked {
                name: name.to_owned(),
                size: 0,
                verdict: Verdict::Missing {
                    renamed: renamed(name, &found.archives),
                },
            });
        }
    }
    for archive in found.archives {
        let step = |bytes: u64| {
            progress(before + bytes, total);
            !cancel.load(Ordering::Relaxed)
        };
        if !step(0) {
            return Err(Stopped::Cancelled);
        }
        let result = File::open(&archive.path)
            .and_then(|mut file| inspect(&mut file, archive.size, mode, &step));
        let verdict = match result {
            Ok(Some(verdict)) => verdict,
            Ok(None) => return Err(Stopped::Cancelled),
            Err(e) => Verdict::CannotRead(e.to_string()),
        };
        before += to_read(archive.size, mode);
        files.push(Checked {
            name: archive.name,
            size: archive.size,
            verdict,
        });
    }
    progress(total, total);
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Report { mode, files })
}

struct Archive {
    name: String,
    path: PathBuf,
    size: u64,
}

#[derive(Default)]
struct Found {
    archives: Vec<Archive>,
    /// Files and folders the system would not open.
    failed: Vec<Checked>,
    seen: HashSet<PathBuf>,
}

impl Found {
    /// Links are followed wherever they lead, another drive or a network
    /// folder included: the game reads its archives through them too (a player
    /// may keep `pack` on another drive). A folder is entered once.
    fn walk(
        &mut self,
        folder: &Path,
        prefix: &str,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), Stopped> {
        if cancelled() {
            return Err(Stopped::Cancelled);
        }
        let entries = std::fs::canonicalize(folder).and_then(|real| {
            let new = self.seen.insert(real);
            new.then(|| std::fs::read_dir(folder)).transpose()
        });
        let entries = match entries {
            Ok(None) => return Ok(()),
            Ok(Some(entries)) => entries,
            Err(e) => {
                self.fail(prefix.trim_end_matches('/').to_owned(), &e);
                return Ok(());
            }
        };
        for entry in entries {
            // Discovery has no byte total yet. Honour Stop even in a
            // large directory of ordinary files, before resolving another path.
            if cancelled() {
                return Err(Stopped::Cancelled);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    self.fail(prefix.trim_end_matches('/').to_owned(), &e);
                    return Ok(());
                }
            };
            let leaf = entry.file_name();
            let archive = Path::new(&leaf)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("rpf"));
            // Almost all entries can stop at the name and listing kind. Build neither
            // an absolute path nor the report name for those files. If kind is unknown
            // or a link, keep the metadata fallback, including linked directories.
            if !archive && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let path = folder.join(&leaf);
            let name = || format!("{prefix}{}", leaf.to_string_lossy());
            match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => {
                    let mut next = name();
                    next.push('/');
                    self.walk(&path, &next, cancelled)?;
                }
                Ok(m) if archive => self.archives.push(Archive {
                    name: name(),
                    path,
                    size: m.len(),
                }),
                Err(e) if archive => self.fail(name(), &e),
                _ => {}
            }
        }
        Ok(())
    }

    fn fail(&mut self, name: String, why: &io::Error) {
        self.failed.push(Checked {
            name,
            size: 0,
            verdict: Verdict::CannotRead(why.to_string()),
        });
    }
}

/// A copy of the missing `name` beside its place: `appdata0 (1).rpf`.
fn renamed(name: &str, archives: &[Archive]) -> Option<String> {
    let stem = name.strip_suffix(".rpf")?.to_ascii_lowercase();
    archives.iter().find_map(|a| {
        let rest = a.name.to_ascii_lowercase();
        let rest = rest.strip_prefix(&stem)?;
        let copy = rest.starts_with([' ', '(', '-']) && !rest.contains('/');
        copy.then(|| a.name.rsplit('/').next().unwrap_or(&a.name).to_owned())
    })
}

/// How many bytes [`inspect`] looks at inside a file, for the progress.
fn to_read(size: u64, mode: Mode) -> u64 {
    match mode {
        Mode::Quick => size.min(PROBES * PAGE as u64),
        Mode::Full => size,
    }
}

/// Checks one archive of `size` bytes. `step` gets the bytes looked at so far
/// and answers whether to go on; `None` when it said no.
fn inspect(
    file: &mut (impl Read + Seek),
    size: u64,
    mode: Mode,
    step: &dyn Fn(u64) -> bool,
) -> io::Result<Option<Verdict>> {
    if size < HEADER as u64 {
        return Ok(Some(Verdict::TooShort));
    }
    let mut header = [0; HEADER];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    if let Some(problem) = header_problem(&header, size) {
        return Ok(Some(problem));
    }
    let mut end = vec![0; size.min(END) as usize];
    file.seek(SeekFrom::Start(size - end.len() as u64))?;
    file.read_exact(&mut end)?;
    if is_zero(&end) {
        return Ok(Some(Verdict::EndIsZero));
    }
    match mode {
        Mode::Quick if to_read(size, mode) < size => probe(file, size, step),
        _ => read_all(file, size, step),
    }
}

/// What the open part of the header says against the file. The layout is
/// known from Nenkai's RPFPackLib (MIT), <https://github.com/Nenkai/RPFPackLib>.
fn header_problem(header: &[u8; HEADER], size: u64) -> Option<Verdict> {
    let word = |at: usize| {
        u64::from(u32::from_le_bytes([
            header[at],
            header[at + 1],
            header[at + 2],
            header[at + 3],
        ]))
    };
    let (header_size, table_size, files) = (word(4), word(8), word(0x24));
    if is_zero(header) {
        Some(Verdict::StartIsZero)
    } else if &header[..4] != b"9FPR" {
        Some(Verdict::NotAnArchive)
    } else if table_size > header_size
        || header_size > size
        || files == 0
        || !matches!(header[0x2c], 1 | 2 | 4)
    {
        Some(Verdict::HeaderDoesNotFit)
    } else if !size.is_multiple_of(16) {
        Some(Verdict::NotAMultipleOf16)
    } else {
        None
    }
}

fn is_zero(bytes: &[u8]) -> bool {
    // Whole blocks without a branch per byte: the full check reads every one.
    let (blocks, rest) = bytes.as_chunks::<64>();
    blocks.iter().all(|b| b.iter().fold(0, |all, x| all | x) == 0) && rest.iter().all(|x| *x == 0)
}

/// Looks at one page in [`PROBES`] evenly spaced places of a file that has
/// more pages than that. A page of zeros is
/// common in good archives, so its surroundings are read before it counts.
fn probe(
    file: &mut (impl Read + Seek),
    size: u64,
    step: &dyn Fn(u64) -> bool,
) -> io::Result<Option<Verdict>> {
    let pages = size / PAGE as u64;
    let mut page = [0; PAGE];
    let mut around = Vec::new();
    for i in 0..PROBES {
        let at = i * pages / PROBES * PAGE as u64;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut page)?;
        if is_zero(&page) {
            let from = at.saturating_sub(HOLE);
            let to = (at + HOLE).min(size);
            around.resize((to - from) as usize, 0);
            file.seek(SeekFrom::Start(from))?;
            file.read_exact(&mut around)?;
            if let Some(at) = Zeros::default().find(&around, from) {
                return Ok(Some(Verdict::Hole { at }));
            }
        }
        if !step((i + 1) * PAGE as u64) {
            return Ok(None);
        }
    }
    Ok(Some(Verdict::Fine))
}

fn read_all(
    file: &mut (impl Read + Seek),
    size: u64,
    step: &dyn Fn(u64) -> bool,
) -> io::Result<Option<Verdict>> {
    file.seek(SeekFrom::Start(0))?;
    let mut chunk = vec![0; CHUNK];
    let mut zeros = Zeros::default();
    let mut at = 0;
    while at < size {
        let part = &mut chunk[..(size - at).min(CHUNK as u64) as usize];
        file.read_exact(part)?;
        if let Some(at) = zeros.find(part, at) {
            return Ok(Some(Verdict::Hole { at }));
        }
        at += part.len() as u64;
        if !step(at) {
            return Ok(None);
        }
    }
    Ok(Some(Verdict::Fine))
}

/// The zero pages that end where the last call stopped.
#[derive(Default)]
struct Zeros {
    run: u64,
}

impl Zeros {
    /// Where a run of [`HOLE`] zero bytes begins, once `bytes` (at offset
    /// `at`, a multiple of the page size) completes one.
    fn find(&mut self, bytes: &[u8], at: u64) -> Option<u64> {
        for (i, page) in bytes.chunks(PAGE).enumerate() {
            if !is_zero(page) {
                self.run = 0;
                continue;
            }
            self.run += page.len() as u64;
            if self.run >= HOLE {
                return Some(at + i as u64 * PAGE as u64 + page.len() as u64 - self.run);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
