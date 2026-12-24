//! Every archive here is made up: the open header fields and a filling that
//! has no zeros.

use super::*;
use std::cell::{Cell, RefCell};
use std::fs;

const MIB: u64 = 1 << 20;

/// The open part of a header: 0x1000 bytes long, with a table of 0x800, for
/// 7 files, index size 2.
fn header() -> [u8; HEADER] {
    let mut h = [0xa5; HEADER];
    h[..4].copy_from_slice(b"9FPR");
    h[4..8].copy_from_slice(&0x1000u32.to_le_bytes());
    h[8..12].copy_from_slice(&0x800u32.to_le_bytes());
    h[0x24..0x28].copy_from_slice(&7u32.to_le_bytes());
    h[0x2c] = 2;
    h
}

fn archive(size: usize) -> Vec<u8> {
    let mut bytes = vec![0x5a; size];
    bytes[..HEADER].copy_from_slice(&header());
    bytes
}

/// A file that exists only as a rule, so that large ones cost nothing: a good
/// archive with zeros in the ranges of `holes` and a read error in `broken`.
struct Fake {
    size: u64,
    holes: Vec<std::ops::Range<u64>>,
    broken: std::ops::Range<u64>,
    at: u64,
    read: u64,
}

fn fake(size: u64, holes: &[std::ops::Range<u64>]) -> Fake {
    Fake {
        size,
        holes: holes.to_vec(),
        broken: 0..0,
        at: 0,
        read: 0,
    }
}

impl Read for Fake {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = (out.len() as u64).min(self.size - self.at);
        let (from, to) = (self.at, self.at + n);
        if from < self.broken.end && to > self.broken.start {
            return Err(io::Error::other("data error (cyclic redundancy check)"));
        }
        let out = &mut out[..n as usize];
        out.fill(0x5a);
        for (i, byte) in header().iter().enumerate().skip(from as usize) {
            if let Some(b) = out.get_mut(i - from as usize) {
                *b = *byte;
            }
        }
        for hole in &self.holes {
            let (a, b) = (hole.start.clamp(from, to), hole.end.clamp(from, to));
            out[(a - from) as usize..(b - from) as usize].fill(0);
        }
        self.at = to;
        self.read += n;
        Ok(n as usize)
    }
}

impl Seek for Fake {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(at) = to else {
            unreachable!("only offsets from the start are used")
        };
        self.at = at;
        Ok(at)
    }
}

fn verdict(file: &mut Fake, mode: Mode) -> Verdict {
    let size = file.size;
    inspect(file, size, mode, &|_| true)
        .expect("the fake file can be read")
        .expect("not cancelled")
}

fn of_bytes(bytes: &[u8]) -> Verdict {
    inspect(
        &mut io::Cursor::new(bytes),
        bytes.len() as u64,
        Mode::Full,
        &|_| true,
    )
    .unwrap()
    .unwrap()
}

#[test]
fn a_good_archive_is_fine_in_both_modes() {
    assert_eq!(of_bytes(&archive(0x2000)), Verdict::Fine);
    for mode in [Mode::Quick, Mode::Full] {
        assert_eq!(verdict(&mut fake(64 * MIB, &[]), mode), Verdict::Fine);
    }
}

#[test]
fn each_header_field_is_checked() {
    let with = |at: usize, bytes: &[u8]| {
        let mut a = archive(0x2000);
        a[at..at + bytes.len()].copy_from_slice(bytes);
        of_bytes(&a)
    };
    assert_eq!(with(0, b"9FPR"), Verdict::Fine);
    assert_eq!(with(0, b"MZ\x90\0"), Verdict::NotAnArchive);
    assert_eq!(with(0, &[0; HEADER]), Verdict::StartIsZero);
    // The table may fill the header, and the header the file, but no more.
    assert_eq!(with(8, &0x1000u32.to_le_bytes()), Verdict::Fine);
    assert_eq!(with(8, &0x1001u32.to_le_bytes()), Verdict::HeaderDoesNotFit);
    assert_eq!(with(4, &0x2000u32.to_le_bytes()), Verdict::Fine);
    assert_eq!(with(4, &0x2010u32.to_le_bytes()), Verdict::HeaderDoesNotFit);
    assert_eq!(with(0x24, &[0; 4]), Verdict::HeaderDoesNotFit);
    for (size, verdict) in [
        (0, Verdict::HeaderDoesNotFit),
        (1, Verdict::Fine),
        (2, Verdict::Fine),
        (3, Verdict::HeaderDoesNotFit),
        (4, Verdict::Fine),
    ] {
        assert_eq!(with(0x2c, &[size]), verdict, "index size {size}");
    }
}

#[test]
fn a_file_that_was_cut_off_is_told_by_its_size() {
    let whole = archive(0x2000);
    assert_eq!(of_bytes(&[]), Verdict::TooShort);
    assert_eq!(of_bytes(&whole[..HEADER - 1]), Verdict::TooShort);
    assert_eq!(of_bytes(&whole[..0xff0]), Verdict::HeaderDoesNotFit);
    assert_eq!(of_bytes(&whole[..0x1801]), Verdict::NotAMultipleOf16);
    // What cannot be seen, as `LIMITS` says.
    assert_eq!(of_bytes(&whole[..0x1800]), Verdict::Fine);
}

#[test]
fn an_unfinished_copy_ends_in_zeros() {
    for mode in [Mode::Quick, Mode::Full] {
        // Just what is looked at, and one byte less than that.
        let size = 64 * MIB;
        let zeros = size - END..size;
        assert_eq!(verdict(&mut fake(size, &[zeros]), mode), Verdict::EndIsZero);
        let fewer = size - END + 1..size;
        assert_eq!(verdict(&mut fake(size, &[fewer]), mode), Verdict::Fine);
    }
    // A small file has room for no hole, but its end tells.
    let mut small = archive(0x2000);
    small[0x1000..].fill(0);
    assert_eq!(of_bytes(&small), Verdict::EndIsZero);
}

#[test]
fn short_runs_of_zeros_are_no_damage() {
    // More than the longest run of a complete game folder, everywhere the
    // quick check looks and in between.
    let size = 256 * MIB;
    let runs: Vec<_> = (1..255).map(|i| i * MIB..i * MIB + HOLE - 1).collect();
    for mode in [Mode::Quick, Mode::Full] {
        assert_eq!(verdict(&mut fake(size, &runs), mode), Verdict::Fine);
    }
}

#[test]
fn the_full_check_finds_a_hole_anywhere() {
    let size = 64 * MIB;
    // Across two reads, and not at a multiple of a page.
    for start in [CHUNK as u64 - 5000, 33 * MIB + 1, 5 * MIB] {
        let hole = start..start + HOLE + PAGE as u64;
        assert_eq!(
            verdict(&mut fake(size, &[hole]), Mode::Full),
            Verdict::Hole {
                at: start.next_multiple_of(PAGE as u64)
            }
        );
    }
}

#[test]
fn the_quick_check_finds_every_large_hole_and_reads_little() {
    let size = 80_000 * MIB;
    let mut clean = fake(size, &[]);
    assert_eq!(verdict(&mut clean, Mode::Quick), Verdict::Fine);
    assert!(clean.read < 5 * MIB, "{} bytes read", clean.read);
    // The largest distance between two places, and a page for the alignment.
    let long = size / PROBES + 2 * PAGE as u64;
    for start in [MIB, 7_777 * MIB + 123, 79_000 * MIB, 79_900 * MIB] {
        let hole = start..start + long;
        let found = verdict(&mut fake(size, &[hole]), Mode::Quick);
        let Verdict::Hole { at } = found else {
            panic!("the hole at {start} was not found: {found:?}")
        };
        assert!((start..start + long).contains(&at), "{at} for {start}");
    }
}

/// [`QUICK_LIMITS`] says so to the player.
#[test]
fn only_the_full_check_finds_a_hole_between_two_samples() {
    let size = 8192 * MIB;
    let apart = size / PROBES;
    assert_eq!(apart, 8 * MIB);
    let start = 100 * apart + 2 * MIB;
    let hole = start..start + HOLE;
    let quick = verdict(&mut fake(size, std::slice::from_ref(&hole)), Mode::Quick);
    assert_eq!(quick, Verdict::Fine);
    let full = verdict(&mut fake(size, &[hole]), Mode::Full);
    assert_eq!(full, Verdict::Hole { at: start });
}

#[test]
fn a_disk_error_is_not_damage() {
    for mode in [Mode::Quick, Mode::Full] {
        let mut file = fake(64 * MIB, &[]);
        file.broken = 32 * MIB..33 * MIB;
        let error = inspect(&mut file, 64 * MIB, mode, &|_| true).unwrap_err();
        assert!(error.to_string().contains("redundancy"), "{error}");
    }
}

#[test]
fn progress_grows_to_the_announced_size_and_cancel_stops() {
    for (mode, size) in [
        (Mode::Quick, 64 * MIB),
        (Mode::Quick, 3 * MIB),
        (Mode::Full, 64 * MIB),
    ] {
        let seen = RefCell::new(vec![0]);
        let all = inspect(&mut fake(size, &[]), size, mode, &|n| {
            seen.borrow_mut().push(n);
            true
        });
        assert_eq!(all.unwrap(), Some(Verdict::Fine));
        assert!(seen.borrow().is_sorted());
        assert_eq!(seen.borrow().last(), Some(&to_read(size, mode)));

        let steps = Cell::new(0);
        let cancelled = inspect(&mut fake(size, &[]), size, mode, &|_| {
            steps.set(steps.get() + 1);
            false
        });
        assert_eq!((cancelled.unwrap(), steps.get()), (None, 1));
    }
}

/// A folder of its own under the system's temporary folder, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("larp-archives-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn complete(tag: &str) -> Self {
        let folder = Folder::new(tag);
        for name in REQUIRED {
            folder.write(name, &archive(0x2000));
        }
        folder
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn check(&self) -> Result<Report, Stopped> {
        check_folder(&self.0, Mode::Quick, &|_, _| {}, &AtomicBool::new(false))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_folder_is_reported_file_by_file() {
    let folder = Folder::complete("report");
    assert_eq!(folder.check().unwrap().problems().count(), 0);

    folder.write("pack/extra/EXTRA.RPF", &archive(0x2000)[..0x1808]);
    folder.write("readme.txt", b"not an archive, and not looked at");
    fs::remove_file(folder.0.join("levels.rpf")).unwrap();
    let report = folder.check().unwrap();
    // Every archive, the required ones and the one nobody asked for.
    assert_eq!(report.files.len(), REQUIRED.len() + 1);
    let problems: Vec<_> = report
        .problems()
        .map(|f| (f.name.as_str(), f.size, f.verdict.clone()))
        .collect();
    assert_eq!(
        problems,
        [
            ("levels.rpf", 0, Verdict::Missing { renamed: None }),
            ("pack/extra/EXTRA.RPF", 0x1808, Verdict::NotAMultipleOf16),
        ]
    );
    for file in &report.files {
        assert_eq!(file.verdict.advice().is_empty(), file.verdict.is_fine());
    }
}

/// A link to a folder that needs no rights to make.
fn link_folder(link: &Path, to: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

#[test]
fn links_out_of_the_game_folder_are_followed_once() {
    let (game, other) = (Folder::complete("links"), Folder::new("links-other"));
    other.write("extra.rpf", &archive(0x2001));
    link_folder(&game.0.join("elsewhere"), &other.0);
    link_folder(&game.0.join("again"), &other.0);
    // Back into the game folder: a circle.
    link_folder(&other.0.join("back"), &game.0);
    let report = game.check().unwrap();
    let outside: Vec<_> = report.files.iter().filter(|f| f.name.ends_with("extra.rpf")).collect();
    assert_eq!(outside.len(), 1, "{:?}", outside.iter().map(|f| &f.name).collect::<Vec<_>>());
    assert_ne!(outside[0].verdict, Verdict::Fine, "the file behind the link is looked at");
    assert_eq!(report.files.len(), REQUIRED.len() + 1);
}

#[test]
fn a_renamed_copy_is_named() {
    let folder = Folder::complete("renamed");
    let rename = |from: &str, to: &str| {
        fs::rename(folder.0.join(from), folder.0.join(to)).unwrap();
    };
    rename("appdata0.rpf", "appdata0 (1).rpf");
    rename("data.rpf", "data2.rpf");
    let report = folder.check().unwrap();
    let missing: Vec<_> = report.problems().map(|f| (&*f.name, &f.verdict)).collect();
    assert_eq!(
        missing,
        [
            (
                "appdata0.rpf",
                &Verdict::Missing {
                    renamed: Some("appdata0 (1).rpf".into())
                }
            ),
            ("data.rpf", &Verdict::Missing { renamed: None }),
        ]
    );
}

#[test]
fn a_folder_without_archives_is_not_a_game_folder() {
    let folder = Folder::new("empty");
    folder.write("appxmanifest.xml", b"<Package/>");
    let nowhere = Folder(folder.0.join("not there"));
    for wrong in [&folder, &nowhere] {
        assert!(matches!(wrong.check(), Err(Stopped::NotAGameFolder(_))));
    }
}

#[test]
fn a_cancelled_check_has_no_report() {
    let folder = Folder::complete("cancel");
    let cancel = AtomicBool::new(false);
    let stop = |_: u64, _: u64| cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        check_folder(&folder.0, Mode::Full, &stop, &cancel),
        Err(Stopped::Cancelled)
    );
}

#[test]
fn pre_cancelled_discovery_does_not_visit_a_directory_or_call_byte_progress() {
    let dir = Folder::new("cancel-before-list");
    dir.write("readme.txt", b"not an archive");
    for folder in [&dir.0, &dir.0.join("missing")] {
        assert_eq!(
            check_folder(
                folder, Mode::Quick, &|_, _| panic!("byte checks should not start"),
                &AtomicBool::new(true),
            ),
            Err(Stopped::Cancelled),
        );
    }
}

#[test]
fn discovery_honours_stop_midway_through_an_ordinary_directory() {
    let dir = Folder::new("cancel-during-list");
    for i in 0..64 {
        dir.write(&format!("readme-{i}.txt"), b"ignored");
    }
    let polls = Cell::new(0);
    let cancel = || {
        polls.set(polls.get() + 1);
        polls.get() == 8
    };
    let mut found = Found::default();
    assert_eq!(found.walk(&dir.0, "", &cancel), Err(Stopped::Cancelled));
    assert_eq!(polls.get(), 8);
    assert!(found.archives.is_empty() && found.failed.is_empty());
}

#[test]
fn early_extension_filter_keeps_nested_mixed_case_and_extensionless_directories() {
    let dir = Folder::new("lazy-names");
    dir.write("readme", b"ignored");
    dir.write("nested.rpf/readme.txt", b"ignored");
    dir.write("nested.rpf/dir/KEEP.RpF", &archive(0x2000));
    let report = dir.check().unwrap();
    let seen: Vec<_> = report.files.iter().filter(|f| f.verdict.is_fine()).collect();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].name, "nested.rpf/dir/KEEP.RpF");
}
