//! `larp zip-logs`: bundles the latest logs and settings into a single `.zip`
//! with the user's own profile path and common profile paths redacted in
//! text entries.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

/// Classic ZIP reserves the all-ones count as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP_ENTRIES: usize = u16::MAX as usize - 1;
/// Classic ZIP reserves the all-ones 32-bit size/offset as the ZIP64 sentinel.
const MAX_CLASSIC_ZIP32_FIELD: u64 = u32::MAX as u64 - 1;

// Wine's Windows user can differ from the host account. Match the profile
// directory itself, including mixed separators and escaped log paths.
pub(crate) fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    let sep = ['/', '\\'];
    for (i, _) in input.match_indices(sep) {
        if i < copied {
            continue;
        }
        // Only absolute paths. Leave ordinary asset folders like data/users/ intact.
        if input[..i]
            .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\'))
        {
            continue;
        }
        if input[i..].starts_with("//")
            && (input[..i].ends_with("http:") || input[..i].ends_with("https:"))
        {
            continue;
        }
        let path = input[i..].trim_start_matches(sep);
        let Some(end) = path.find(sep) else { continue };
        let root = &path[..end];
        if !root.eq_ignore_ascii_case("Users") && !root.eq_ignore_ascii_case("home") {
            continue;
        }
        let rest = path[end..].trim_start_matches(sep);
        let user = rest
            .split(['/', '\\', '"', '\r', '\n', '\t', '\0'])
            .next()
            .unwrap_or_default();
        // Preserve a trailing diagnostic. A space alone can be part of the name.
        let user = user.split_once(": ").map_or(user, |(name, _)| name);
        if user.is_empty() || matches!(user, "." | ".." | "<user>") {
            continue;
        }
        let start = input.len() - rest.len();
        out.push_str(&input[copied..start]);
        out.push_str("<user>");
        copied = start + user.len();
    }
    out.push_str(&input[copied..]);
    out
}

#[cfg(test)]
mod redaction_tests {
    use super::sanitize_text;

    #[test]
    fn masks_profile_components_without_relying_on_the_process_username() {
        for (input, expected) in [
            (r"D:\uSeRs\Example Name\logs", r"D:\uSeRs\<user>\logs"),
            (r"C:/Users/Tést-user\cache", r"C:/Users/<user>\cache"),
            (r"Z:\home\host-user\game", r"Z:\home\<user>\game"),
            (
                r#"{"path":"C:\\Users\\Example\\file"}"#,
                r#"{"path":"C:\\Users\\<user>\\file"}"#,
            ),
            (
                "a=/home/x/a b=/home/y/b",
                "a=/home/<user>/a b=/home/<user>/b",
            ),
            ("\"/home/Example Name\"\r\nnext", "\"/home/<user>\"\r\nnext"),
        ] {
            assert_eq!(sanitize_text(input), expected);
            assert_eq!(sanitize_text(expected), expected);
        }
    }

    #[test]
    fn preserves_unrelated_diagnostics() {
        assert_eq!(
            sanitize_text(r"C:\Users\Example Name: access denied"),
            r"C:\Users\<user>: access denied"
        );
        assert_eq!(
            sanitize_text("https://users/example/log"),
            "https://users/example/log"
        );
        let input = r"data/users/mesh /home/../lib D:\UsersBackup\file C:\Users\";
        assert_eq!(sanitize_text(input), input);
    }
}

/// The components of a profile folder's path (`D:\Profiles\Alice` gives
/// `D:`, `Profiles`, `Alice`), for [`redact_profile`]; `None` for a path
/// with no folder above its last component, where there is nothing to tell
/// the profile's name from any other word.
fn profile_components(profile: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = profile
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    (parts.len() >= 2).then_some(parts)
}

/// Where `component` ends in `text` if `text` starts with it, compared
/// without regard to case.
fn component_end(text: &str, component: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    let mut end = 0;
    for wanted in component.chars() {
        let (at, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        end = at + found.len_utf8();
    }
    Some(end)
}

/// Whether a path component can end where `rest` begins: at the end of the
/// text, at a separator, or at a character that closes a path in a log
/// line. A letter, a digit or another character of a name means a longer
/// name that only starts alike (`Alice2`, `Alice.bak`), which is not the
/// profile's.
fn ends_component(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.') => chars.next().is_none_or(char::is_whitespace),
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | '\\' | '"' | '\'' | '\0' | ':' | ',' | ';' | ')' | ']' | '}' | '<' | '>' | '|' | '?' | '*'
                )
        }
    }
}

/// `input` with the last component of the user's own profile folder
/// replaced by `<user>` wherever the folder's whole path is written:
/// in any case, with either separator, and with separators doubled as an
/// escaped path has them. [`sanitize_text`] knows a profile by the folder
/// above it (`Users`, `home`); this one knows the folder Windows gives
/// (`USERPROFILE`), which can be anywhere (`D:\Profiles\Alice`) and need not
/// be named as the account is.
fn redact_profile(input: &str, profile: &str) -> String {
    let Some(parts) = profile_components(profile) else {
        return input.to_owned();
    };
    let sep = ['/', '\\'];
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for (start, _) in input.char_indices() {
        if start < copied {
            continue;
        }
        // Not in the middle of a longer word (`XD:\Profiles\Alice`).
        if input[..start].ends_with(char::is_alphanumeric) {
            continue;
        }
        let mut at = start;
        let mut name = start;
        let mut matched = true;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                let after = input[at..].trim_start_matches(sep);
                if after.len() == input.len() - at {
                    matched = false;
                    break;
                }
                at = input.len() - after.len();
            }
            name = at;
            match component_end(&input[at..], part) {
                Some(len) => at += len,
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if matched && ends_component(&input[at..]) {
            out.push_str(&input[copied..name]);
            out.push_str("<user>");
            copied = at;
        }
    }
    out.push_str(&input[copied..]);
    out
}

/// The user's profile folder as Windows gives it (`USERPROFILE`), read once.
fn own_profile() -> Option<&'static str> {
    static PROFILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROFILE
        .get_or_init(|| std::env::var("USERPROFILE").ok().filter(|p| !p.trim().is_empty()))
        .as_deref()
}

/// Every redaction of a text entry: the user's own profile folder by its
/// exact path ([`redact_profile`]), then profile folders by where they
/// lie ([`sanitize_text`]).
fn redact(input: &str, profile: Option<&str>) -> String {
    match profile {
        Some(profile) => sanitize_text(&redact_profile(input, profile)),
        None => sanitize_text(input),
    }
}

#[cfg(test)]
mod profile_redaction_tests {
    use super::{redact, redact_profile};

    #[test]
    fn a_profile_outside_users_is_redacted_by_its_exact_path() {
        // No `Users` or `home` above it, and not named as the account is:
        // only the path Windows gives finds it.
        let profile = r"D:\Profiles\Alice";
        for (input, expected) in [
            (r"cache D:\Profiles\Alice\AppData\Local\larp", r"cache D:\Profiles\<user>\AppData\Local\larp"),
            (r"d:/profiles/ALICE/x", r"d:/profiles/<user>/x"),
            (r#"{"path":"D:\\Profiles\\Alice\\file"}"#, r#"{"path":"D:\\Profiles\\<user>\\file"}"#),
            ("folder=D:\\Profiles\\Alice\r\nnext", "folder=D:\\Profiles\\<user>\r\nnext"),
            (r"D:\Profiles\Alice: access denied", r"D:\Profiles\<user>: access denied"),
            (r"D:\Profiles\Alice", r"D:\Profiles\<user>"),
            (r"a D:\Profiles\Alice\x b D:/Profiles/Alice/y", r"a D:\Profiles\<user>\x b D:/Profiles/<user>/y"),
            (r"left D:\Profiles\Alice.", r"left D:\Profiles\<user>."),
        ] {
            assert_eq!(redact_profile(input, profile), expected);
            // What is redacted stays as it is.
            assert_eq!(redact_profile(expected, profile), expected);
            assert_eq!(redact(input, Some(profile)), expected);
        }
    }

    #[test]
    fn a_longer_name_that_starts_alike_is_left_alone() {
        let profile = r"D:\Profiles\Alice";
        for input in [
            r"D:\Profiles\Alice2\file",
            r"D:\Profiles\Alice.bak\file",
            r"D:\Profiles\Alice_old",
            r"D:\Profiles\Alicia\file",
            r"XD:\Profiles\Alice\file",
            r"D:\Profiles2\Alice\file",
            r"D:\Profiles",
            r"Alice opened D:\Profiles",
            "",
        ] {
            assert_eq!(redact_profile(input, profile), input, "{input}");
        }
    }

    #[test]
    fn short_and_unicode_names_and_other_drives_are_redacted() {
        assert_eq!(redact_profile(r"E:\P\A\log", r"E:\P\A"), r"E:\P\<user>\log");
        assert_eq!(redact_profile(r"E:\P\AB\log", r"E:\P\A"), r"E:\P\AB\log");
        assert_eq!(
            redact_profile(r"x:\хранилище\ЖЕНЯ\play.log", r"X:\Хранилище\Женя"),
            r"x:\хранилище\<user>\play.log"
        );
        assert_eq!(
            redact_profile(r"\\server\share\Tést-user\cache", r"\\server\share\Tést-user"),
            r"\\server\share\<user>\cache"
        );
    }

    #[test]
    fn a_profile_with_no_folder_above_it_redacts_nothing() {
        for profile in ["", "Alice", r"D:\", "/"] {
            assert_eq!(redact_profile(r"D:\ Alice D:\Alice", profile), r"D:\ Alice D:\Alice");
        }
    }

    #[test]
    fn the_exact_path_and_the_common_folders_are_both_redacted() {
        // The account's name differs from its folder's, and a second
        // profile is named on the same line.
        let line = r"C:\Users\Bob\x and D:\Profiles\Alice\y";
        assert_eq!(
            redact(line, Some(r"D:\Profiles\Alice")),
            r"C:\Users\<user>\x and D:\Profiles\<user>\y"
        );
        // Without a profile folder to go by, the common folders still are.
        assert_eq!(redact(line, None), r"C:\Users\<user>\x and D:\Profiles\Alice\y");
        // A profile under `Users` is redacted once, not twice.
        assert_eq!(
            redact(r"C:\Users\Alice\x", Some(r"C:\Users\Alice")),
            r"C:\Users\<user>\x"
        );
    }
}

/// CRC-32 state for data read in chunks.
pub(crate) struct Crc32(u32);

impl Crc32 {
    pub(crate) fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        self.0 = crc;
    }

    pub(crate) fn finish(self) -> u32 {
        !self.0
    }
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.finish()
}

/// Writes a standard uncompressed (Store) ZIP file containing `(name, bytes)` entries.
/// The text of a log or settings file whatever its encoding: UTF-16 by its
/// byte order mark (LE or BE), UTF-8 without its mark, and anything else as
/// UTF-8 with the bytes that are not UTF-8 replaced, so no file is left out of
/// the zip for its encoding. A UTF-16 file cut off after an odd byte ends
/// in U+FFFD for it.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        let mut text: String = char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect();
        if !rest.len().is_multiple_of(2) {
            text.push('\u{FFFD}');
        }
        text
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn text_entry(zip_name: String, path: &Path) -> io::Result<(String, Vec<u8>)> {
    let bytes = fs::read(path)?;
    Ok((zip_name, redact(&decode_text(&bytes), own_profile()).into_bytes()))
}

/// Adds the file at `path`, decoded ([`decode_text`]) and redacted
/// ([`redact`]), to `entries` as `zip_name`; a file that cannot be
/// read is left out.
fn add_text_file(entries: &mut Vec<(String, Vec<u8>)>, zip_name: String, path: &Path) {
    if let Ok(entry) = text_entry(zip_name, path) {
        entries.push(entry);
    }
}

/// Chooses a fresh archive name without replacing an earlier diagnostic bundle.
fn next_zip_path(out_dir: &Path, stamp: u64) -> PathBuf {
    let first = out_dir.join(format!("larp-logs-{stamp}.zip"));
    if !first.exists() {
        return first;
    }
    for suffix in 1u64.. {
        let candidate = out_dir.join(format!("larp-logs-{stamp}-{suffix}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("the finite directory cannot contain every u64 suffix")
}

/// Rejects entries whose size, or the running archive offset they push past
/// [`MAX_CLASSIC_ZIP32_FIELD`], cannot be represented in a classic zip, instead
/// of silently truncating them in the headers or writing a ZIP64 sentinel.
/// Pure: takes `(name, len)` pairs, no data. [`write_zip`] calls it first.
fn validate_zip_sizes(entries: &[(&str, usize)]) -> Result<()> {
    // The EOCD entry counts are 16-bit fields.
    ensure_zip_entry_count(entries.len())?;
    let mut offset: u64 = 0;
    // Central directory bytes: 46-byte header + name, per entry. The EOCD
    // central-directory size is a 32-bit field.
    let mut central: u64 = 0;
    for (name, len) in entries {
        let len = u64::try_from(*len).unwrap_or(u64::MAX);
        let name_len = u64::try_from(name.len()).unwrap_or(u64::MAX);
        // The local and central headers write the name length as u16.
        if name_len > u64::from(u16::MAX) {
            anyhow::bail!(
                "zip entry {name:?} has a name of {name_len} bytes, longer than u16::MAX ({})",
                u16::MAX
            );
        }
        // Local header (30 bytes) + name + data, the bytes this entry adds.
        // Saturating: a fabricated len near usize::MAX must not overflow here.
        let entry = 30u64.saturating_add(name_len).saturating_add(len);
        offset = offset.saturating_add(entry);
        central = central.saturating_add(46u64.saturating_add(name_len));
        if len > MAX_CLASSIC_ZIP32_FIELD || offset > MAX_CLASSIC_ZIP32_FIELD {
            anyhow::bail!(
                "zip entry {name:?} does not fit in a 32-bit zip (size {len} bytes, running offset {offset})"
            );
        }
    }
    // The EOCD central-directory size is a 32-bit field.
    if central > MAX_CLASSIC_ZIP32_FIELD {
        anyhow::bail!(
            "zip central directory would be {central} bytes, exceeding the classic ZIP32 limit ({})",
            MAX_CLASSIC_ZIP32_FIELD
        );
    }
    Ok(())
}

fn ensure_zip_entry_count(count: usize) -> Result<()> {
    if count > MAX_CLASSIC_ZIP_ENTRIES {
        anyhow::bail!(
            "zip has {count} entries; classic ZIP supports at most {MAX_CLASSIC_ZIP_ENTRIES}"
        );
    }
    Ok(())
}

/// One uncompressed entry's measured payload.
pub(crate) struct EntryDigest {
    pub size: u64,
    pub crc: u32,
}

/// The MS-DOS directory attribute bit; set on directory entries so
/// extractors recreate folders that hold no files.
const MS_DOS_DIRECTORY: u32 = 0x10;

/// Writes a Store zip entry by entry; file entries are streamed once through
/// the local-header placeholder, then the header is patched with the measured
/// CRC and size.
pub(crate) struct ZipWriter {
    file: File,
    central: Vec<u8>,
    offset: u32,
    count: usize,
}

impl ZipWriter {
    pub(crate) fn create(dest: &Path) -> Result<Self> {
        // create_new closes the race between choosing a free name and creating it.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .with_context(|| format!("creating {}", dest.display()))?;
        Ok(Self {
            file,
            central: Vec::new(),
            offset: 0,
            count: 0,
        })
    }

    pub(crate) fn add_bytes(&mut self, name: &str, data: &[u8]) -> Result<EntryDigest> {
        let crc = crc32(data);
        let size = data.len() as u64;
        let start = self.write_local(name, crc, size)?;
        self.file.write_all(data)?;
        self.finish_entry(name, crc, size, start, 0)
    }

    /// Writes a directory entry so extractors recreate the folder even when
    /// it holds no files. The name must end with '/', the zip convention for
    /// directories.
    pub(crate) fn add_directory(&mut self, name: &str) -> Result<()> {
        debug_assert!(name.ends_with('/'), "directory entries end with '/'");
        let start = self.write_local(name, 0, 0)?;
        self.finish_entry(name, 0, 0, start, MS_DOS_DIRECTORY)?;
        Ok(())
    }

    /// Streams `reader` into a new entry, measuring CRC and size from the same
    /// bytes written, then patches the local header.
    pub(crate) fn add_reader(&mut self, name: &str, reader: &mut impl Read) -> Result<EntryDigest> {
        let start = self.write_local(name, 0, 0)?;
        let mut crc = Crc32::new();
        let size = copy_until_eof(reader, &mut self.file, &mut crc)?;
        let crc = crc.finish();
        let end = self.file.stream_position()?;
        self.patch_local(start, crc, size)?;
        self.file.seek(SeekFrom::Start(end))?;
        self.finish_entry(name, crc, size, start, 0)
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        let cd_offset = self.offset;
        let cd_size = u32::try_from(self.central.len())
            .context("zip central directory is larger than 4 GiB (zip64 is not supported)")?;
        let count = u16::try_from(self.count)
            .context("zip has more entries than a classic zip can hold")?;
        self.file.write_all(&self.central)?;

        // End of central directory record
        self.file.write_all(&0x0605_4B50u32.to_le_bytes())?;
        self.file.write_all(&0u16.to_le_bytes())?;
        self.file.write_all(&0u16.to_le_bytes())?;
        self.file.write_all(&count.to_le_bytes())?;
        self.file.write_all(&count.to_le_bytes())?;
        self.file.write_all(&cd_size.to_le_bytes())?;
        self.file.write_all(&cd_offset.to_le_bytes())?;
        self.file.write_all(&0u16.to_le_bytes())?;
        // On disk before anyone is told the archive exists.
        self.file.sync_all()?;
        Ok(())
    }

    fn write_local(&mut self, name: &str, crc: u32, size: u64) -> Result<u64> {
        let start = self.file.stream_position()?;
        let size = u32::try_from(size)
            .context("archive entry is larger than 4 GiB (zip64 is not supported)")?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .with_context(|| format!("zip entry {name:?} has a name longer than u16::MAX"))?;
        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        const UTF8_NAMES: u16 = 1 << 11;
        local.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&name_len.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);
        self.file.write_all(&local)?;
        Ok(start)
    }

    fn patch_local(&mut self, start: u64, crc: u32, size: u64) -> Result<()> {
        let size = u32::try_from(size)
            .context("archive entry is larger than 4 GiB (zip64 is not supported)")?;
        let mut patch = [0u8; 12];
        patch[..4].copy_from_slice(&crc.to_le_bytes());
        patch[4..8].copy_from_slice(&size.to_le_bytes());
        patch[8..12].copy_from_slice(&size.to_le_bytes());
        self.file.seek(SeekFrom::Start(start + 14))?;
        self.file.write_all(&patch)?;
        Ok(())
    }

    fn finish_entry(
        &mut self,
        name: &str,
        crc: u32,
        size: u64,
        start: u64,
        external: u32,
    ) -> Result<EntryDigest> {
        // 0xFFFF and 0xFFFFFFFF mean "see the ZIP64 record" to a reader, so a
        // classic zip stops one short of each.
        if self.count >= usize::from(u16::MAX - 1) {
            bail!(
                "zip has more entries than the {} a classic zip can hold",
                u16::MAX - 1
            );
        }
        let end = self.file.stream_position()?;
        let size = classic_u32(size)
            .context("archive entry is larger than 4 GiB (zip64 is not supported)")?;
        let start = classic_u32(start)
            .context("archive is larger than 4 GiB (zip64 is not supported)")?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .with_context(|| format!("zip entry {name:?} has a name longer than u16::MAX"))?;
        let mut central = Vec::with_capacity(46 + name_bytes.len());
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        const UTF8_NAMES: u16 = 1 << 11;
        central.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&external.to_le_bytes()); // external attrs
        central.extend_from_slice(&start.to_le_bytes());
        central.extend_from_slice(name_bytes);
        classic_u32(self.central.len().saturating_add(central.len()) as u64)
            .context("zip central directory is larger than 4 GiB (zip64 is not supported)")?;
        self.central.extend_from_slice(&central);
        self.offset =
            classic_u32(end).context("archive is larger than 4 GiB (zip64 is not supported)")?;
        self.count += 1;
        Ok(EntryDigest {
            size: u64::from(size),
            crc,
        })
    }
}

/// A classic zip's 32-bit size or offset: 0xFFFFFFFF is the ZIP64 sentinel.
fn classic_u32(value: u64) -> Option<u32> {
    u32::try_from(value).ok().filter(|&v| v != u32::MAX)
}

pub(crate) fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let sizes: Vec<(&str, usize)> = entries.iter().map(|(n, d)| (n.as_str(), d.len())).collect();
    validate_zip_sizes(&sizes)?;
    let mut zip = ZipWriter::create(dest)?;
    for (name, data) in entries {
        zip.add_bytes(name, data)?;
    }
    zip.finish()
}

/// Copies from `reader` to `writer` until EOF through one bounded buffer,
/// updating the entry's CRC-32 as it goes.
fn copy_until_eof(
    reader: &mut impl Read,
    writer: &mut impl Write,
    crc: &mut Crc32,
) -> io::Result<u64> {
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            return Ok(size);
        }
        crc.update(&buffer[..n]);
        writer.write_all(&buffer[..n])?;
        size += n as u64;
    }
}

/// Writes an archive without losing a name if another collector wins the race.
fn write_zip_unique(out_dir: &Path, stamp: u64, entries: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    write_zip_unique_with(out_dir, stamp, entries, write_zip)
}

fn write_zip_unique_with(
    out_dir: &Path,
    stamp: u64,
    entries: &[(String, Vec<u8>)],
    mut write: impl FnMut(&Path, &[(String, Vec<u8>)]) -> Result<()>,
) -> Result<PathBuf> {
    loop {
        let dest = next_zip_path(out_dir, stamp);
        match write(&dest, entries) {
            Ok(()) => return Ok(dest),
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<io::Error>()
                        .is_some_and(|io_error| io_error.kind() == io::ErrorKind::AlreadyExists)
                }) =>
            {
                // Another process created this candidate after next_zip_path checked it.
            }
            Err(error) => return Err(error),
        }
    }
}
/// The controls file larp reads, the first of its places that is a file,
/// in the order `gameinput::mouse` tries them: `LARP_CONTROLS_INI`
/// (`explicit`, trimmed), `<root>\controls.ini`,
/// `<root>\data\7952987A\controls.ini`, `<bin>\controls.ini`, the working
/// folder's (`cwd`), then the folder of the title's `settings.ini`
/// (`settings_dir`: `<data>\7952987A` of the data folder larp uses).
fn controls_file(
    explicit: Option<&str>,
    root: &Path,
    bin_dir: &Path,
    cwd: Option<&Path>,
    settings_dir: Option<&Path>,
) -> Option<PathBuf> {
    let explicit = explicit.and_then(|p| larp_core::config::env_path_value(std::ffi::OsStr::new(p)));
    explicit
        .into_iter()
        .chain([
            root.join("controls.ini"),
            root.join("data").join("7952987A").join("controls.ini"),
            bin_dir.join("controls.ini"),
        ])
        .chain(cwd.map(|d| d.join("controls.ini")))
        .chain(settings_dir.map(|d| d.join("controls.ini")))
        .find(|p| p.is_file())
}

/// The data folders to take each title's `crashes.log` and `settings.ini`
/// from, with the folder name they get in the zip: the one larp uses
/// (`configured`, `larp_core::Config`'s: `LARP_DATA_DIR`, else the user's
/// folder) as `data`, and without the variable (`env_set`) the folder beside
/// larp as well, which the launchers point the variable at.
fn data_dirs(configured: Option<PathBuf>, env_set: bool, root: &Path) -> Vec<(&'static str, PathBuf)> {
    let beside = root.join("data");
    match configured {
        Some(dir) if env_set || dir == beside => vec![("data", dir)],
        Some(dir) => vec![("data", dir), ("data-beside-larp", beside)],
        None => vec![("data", beside)],
    }
}

/// Whether a file in a logs folder goes into the zip: the logs, text files
/// diagnostics leave there (`*.txt`), and the launcher's separate stderr
/// sidecar (`play.log.err`).
fn is_log_text(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("play.log.err"))
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("log") || e.eq_ignore_ascii_case("txt"))
}

/// The text files the layer keeps beside its compiled pipelines, which a
/// report on pipelines compiled again or drawn wrong needs and which are in
/// no logs folder: the static samplers' order (Wine) and the pipelines
/// lists.
const PIPELINE_NOTES: [&str; 3] = ["static-samplers.txt", "quad-pipelines.txt", "drawn-pipelines.txt"];
/// The largest of them taken: they are lists of names, a few hundred KB.
const PIPELINE_NOTE_MAX: u64 = 8 << 20;

/// The pipelines folders to look in, the one in use first: the folder
/// `larp run` takes, `LARP_PIPELINE_CACHE_DIR` (`env`) else
/// `pipeline_cache_dir` of the title's settings file (`setting`), read as
/// run reads them (`larp_core::config::pipelines_override`); then
/// `cache_pipelines` (effective pipelines folder first, followed by preferred
/// and fallback candidates), and finally `cache/pipelines` beside larp.
fn pipeline_dirs(
    env: Option<&OsStr>,
    setting: Option<&str>,
    cache_pipelines: &[PathBuf],
    root: &Path,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let explicit = larp_core::config::pipelines_override(env, setting).map(|(dir, _)| dir);
    for dir in explicit
        .into_iter()
        .chain(cache_pipelines.iter().cloned())
        .chain([root.join("cache").join("pipelines")])
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Builds candidate pipeline folders in search order for `zip-logs`, putting
/// the active override (only if usable) or effective fallback cache folder
/// ahead of unwritable/stale game-volume candidates.
fn collect_pipeline_dirs(
    cfg: Option<&larp_core::Config>,
    env: Option<&OsStr>,
    setting: Option<&str>,
    root: &Path,
) -> Vec<PathBuf> {
    let Some(cfg) = cfg else {
        return pipeline_dirs(env, setting, &[], root);
    };
    let (resolved, _, rejected) = crate::resolved_pipelines(cfg, env, setting, None);
    let mut cache_pipelines = Vec::new();
    if rejected.is_none() && larp_core::config::pipelines_override(env, setting).is_some() {
        cache_pipelines.push(resolved);
    }
    cache_pipelines.push(cfg.effective_cache_subdir("pipelines"));
    cache_pipelines.push(cfg.cache_dir.join("pipelines"));
    if let Some(fallback) = &cfg.cache_fallback {
        cache_pipelines.push(fallback.join("pipelines"));
    }
    pipeline_dirs(None, None, &cache_pipelines, root)
}

/// Adds each of [`PIPELINE_NOTES`] from the first of `dirs` that has it,
/// as `cache/pipelines/<name>`.
fn add_pipeline_notes(entries: &mut Vec<(String, Vec<u8>)>, dirs: &[PathBuf]) {
    for name in PIPELINE_NOTES {
        let found = dirs.iter().map(|dir| dir.join(name)).find(|p| p.is_file());
        if let Some(path) = found
            && fs::metadata(&path).is_ok_and(|m| m.len() <= PIPELINE_NOTE_MAX)
        {
            add_text_file(entries, format!("cache/pipelines/{name}"), &path);
        }
    }
}

fn add_logs(
    entries: &mut Vec<(String, Vec<u8>)>,
    root: &Path,
    bin_dir: &Path,
    play_log: Option<&Path>,
    data_dir: Option<&Path>,
) -> Result<()> {
    let selected = if let Some(path) = play_log {
        anyhow::ensure!(path.is_file(), "play log is not a regular file: {}", path.display());
        entries.push(text_entry("launcher/play.log".into(), path)
            .with_context(|| format!("reading the launcher play log {}", path.display()))?);
        Some(path.canonicalize()?)
    } else {
        None
    };
    let stall = data_dir
        .and_then(|dir| dir.join("stalls.log").canonicalize().ok())
        .filter(|path| path.is_file() && Some(path) != selected.as_ref());
    if let Some(path) = &stall {
        add_text_file(entries, "data/stalls.log".into(), path);
    }
    let selected_logs = [selected, stall];
    for (dir, prefix) in [
        (root.join("logs"), "logs"),
        (bin_dir.join("logs"), "bin/logs"),
    ] {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file() && is_log_text(&p) {
                    if selected_logs.iter().any(Option::is_some)
                        && p.canonicalize().is_ok_and(|file| selected_logs.contains(&Some(file)))
                    {
                        continue;
                    }
                    if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                        add_text_file(entries, format!("{prefix}/{name}"), &p);
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn run(play_log: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe().context("locating larp.exe")?;
    let bin_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_dir.parent().unwrap_or(bin_dir);

    // The data folder larp uses, and whether `LARP_DATA_DIR` names it, read
    // as larp reads the variable (spaces and quotes trimmed, empty = unset).
    let cfg = larp_core::Config::load().ok();
    let configured = cfg.as_ref().map(|c| c.data_dir.clone());
    let explicit_data = larp_core::config::env_path("LARP_DATA_DIR");
    let mut entries = Vec::new();
    add_logs(&mut entries, root, bin_dir, play_log, explicit_data.as_deref())?;
    let mut add_file = |zip_name: String, path: &Path| add_text_file(&mut entries, zip_name, path);

    // 2. options.ini & controls.ini, and the package's build note
    for name in ["options.ini", "BUILD.txt"] {
        let path = root.join(name);
        if path.is_file() {
            add_file(name.to_owned(), &path);
        }
    }
    let explicit = std::env::var("LARP_CONTROLS_INI").ok();
    let cwd = std::env::current_dir().ok();
    let title_settings = cfg.as_ref().and_then(crate::title_settings_file);
    let settings_dir = title_settings
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(|| configured.as_ref().map(|d| d.join("7952987A")));
    if let Some(controls) =
        controls_file(explicit.as_deref(), root, bin_dir, cwd.as_deref(), settings_dir.as_deref())
    {
        add_file("controls.ini".to_owned(), &controls);
    }

    // 3. data\*\crashes.log & settings.ini
    for (prefix, data_dir) in data_dirs(configured, explicit_data.is_some(), root) {
        if let Ok(rd) = fs::read_dir(&data_dir) {
            for ent in rd.flatten() {
                let sub = ent.path();
                if sub.is_dir() {
                    let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                    for fname in ["crashes.log", "settings.ini"] {
                        let p = sub.join(fname);
                        if p.is_file() {
                            add_file(format!("{prefix}/{title_id}/{fname}"), &p);
                        }
                    }
                }
            }
        }
    }

    // 4. the text files beside the compiled pipelines
    let env = std::env::var_os("LARP_PIPELINE_CACHE_DIR");
    let setting = settings_dir
        .as_ref()
        .and_then(|d| larp_hle::settings::layer_value(&d.join("settings.ini"), "pipeline_cache_dir"));
    add_pipeline_notes(
        &mut entries,
        &collect_pipeline_dirs(cfg.as_ref(), env.as_deref(), setting.as_deref(), root),
    );

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out_dir = if root.join("logs").is_dir() {
        root.join("logs")
    } else {
        root.to_path_buf()
    };
    let zip_path = write_zip_unique(&out_dir, stamp, &entries)?;

    for (name, _) in &entries {
        println!("in the zip: {name}");
    }
    if entries.is_empty() {
        println!("No log files found yet.");
    }
    let kb = fs::metadata(&zip_path)
        .map_or(0, |m| m.len())
        .div_ceil(1024);
    println!("Logs zipped ({kb} KB): {}", zip_path.display());
    println!("Review the ZIP before sharing. File names and other personal information may remain.");
    Ok(())
}

#[cfg(test)]
mod launcher_stderr_tests {
    use super::add_logs;

    #[test]
    fn collects_separate_launcher_stderr_and_preserves_each_log_directory() {
        let root = std::env::temp_dir().join(format!("larp-zip-stderr-{}", std::process::id()));
        let bin = root.join("bin");
        let root_logs = root.join("logs");
        let bin_logs = bin.join("logs");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root_logs).unwrap();
        std::fs::create_dir_all(&bin_logs).unwrap();

        std::fs::write(root_logs.join("play.log"), b"stdout\n").unwrap();
        std::fs::write(root_logs.join("PLAY.LOG.ERR"), b"stderr\n").unwrap();
        std::fs::write(root_logs.join("unrelated.err"), b"not a log\n").unwrap();
        std::fs::write(root_logs.join("other.log.err"), b"not the launcher sidecar\n").unwrap();
        std::fs::write(bin_logs.join("play.log.err"), b"bin stderr\n").unwrap();

        let mut entries = Vec::new();
        add_logs(&mut entries, &root, &bin, None, None).unwrap();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            entries,
            vec![
                ("bin/logs/play.log.err".to_owned(), b"bin stderr\n".to_vec()),
                ("logs/PLAY.LOG.ERR".to_owned(), b"stderr\n".to_vec()),
                ("logs/play.log".to_owned(), b"stdout\n".to_vec()),
            ]
        );

        // After the launcher merges stderr into stdout, the ordinary log is
        // still collected and the now-absent sidecar contributes no entry.
        std::fs::write(root_logs.join("play.log"), b"stdout\nstderr\n").unwrap();
        std::fs::remove_file(root_logs.join("PLAY.LOG.ERR")).unwrap();
        entries.clear();
        add_logs(&mut entries, &root, &bin, None, None).unwrap();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            entries,
            vec![
                ("bin/logs/play.log.err".to_owned(), b"bin stderr\n".to_vec()),
                ("logs/play.log".to_owned(), b"stdout\nstderr\n".to_vec()),
            ]
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod zip_path_tests {
    use super::{
        MAX_CLASSIC_ZIP_ENTRIES, MAX_CLASSIC_ZIP32_FIELD, ensure_zip_entry_count, next_zip_path,
        validate_zip_sizes, write_zip, write_zip_unique, write_zip_unique_with,
    };

    /// The checked-arithmetic guard must not change a byte for valid inputs:
    /// two small Store entries, with the exact bytes the format prescribes
    /// (signatures, sizes, offsets 37 and 77, central dir of 102 bytes, EOCD).
    #[test]
    fn write_zip_bytes_match_the_store_format_for_valid_entries() {
        let dir = std::env::temp_dir().join(format!("larp-zip-golden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("golden.zip");
        let entries = vec![
            ("a.txt".to_owned(), b"hi".to_vec()),
            ("b.txt".to_owned(), b"there".to_vec()),
        ];
        write_zip(&dest, &entries).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let local = |name: &[u8], data: &[u8]| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&(1u16 << 11).to_le_bytes()); // UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // method = Store
            v.extend_from_slice(&0u16.to_le_bytes()); // mod time
            v.extend_from_slice(&0u16.to_le_bytes()); // mod date
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra len
            v.extend_from_slice(name);
            v
        };
        let central = |name: &[u8], data: &[u8], offset: u32| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes()); // version made by
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&(1u16 << 11).to_le_bytes()); // UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // method = Store
            v.extend_from_slice(&0u16.to_le_bytes()); // mod time
            v.extend_from_slice(&0u16.to_le_bytes()); // mod date
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra len
            v.extend_from_slice(&0u16.to_le_bytes()); // comment len
            v.extend_from_slice(&0u16.to_le_bytes()); // disk start
            v.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            v.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            v.extend_from_slice(&offset.to_le_bytes());
            v.extend_from_slice(name);
            v
        };
        let mut want = Vec::new();
        want.extend(local(b"a.txt", b"hi"));
        want.extend(b"hi"); // entry 1 starts at 0, ends at offset 37
        want.extend(local(b"b.txt", b"there"));
        want.extend(b"there"); // entry 2 starts at 37, ends at offset 77
        want.extend(central(b"a.txt", b"hi", 0));
        want.extend(central(b"b.txt", b"there", 37));
        want.extend_from_slice(&0x0605_4B50u32.to_le_bytes()); // EOCD
        want.extend_from_slice(&0u16.to_le_bytes()); // disk number
        want.extend_from_slice(&0u16.to_le_bytes()); // start disk
        want.extend_from_slice(&2u16.to_le_bytes()); // entries on disk
        want.extend_from_slice(&2u16.to_le_bytes()); // total entries
        want.extend_from_slice(&102u32.to_le_bytes()); // central dir size
        want.extend_from_slice(&77u32.to_le_bytes()); // central dir offset
        want.extend_from_slice(&0u16.to_le_bytes()); // comment len
        assert_eq!(zip, want, "the zip bytes for valid entries are unchanged");
    }

    /// Sizes that cannot be represented in a 32-bit zip are rejected, not
    /// silently truncated by the `as u32` casts they replace.
    #[test]
    fn oversized_entries_are_rejected_instead_of_truncated() {
        // A size past u32::MAX: rejected (pre-fix this truncated to 16).
        let huge: usize = (1usize << 32) + 16;
        let error = validate_zip_sizes(&[("big.log", huge)]).unwrap_err();
        assert!(error.to_string().contains("big.log"), "{error}");
        // The largest classic offset is one below the ZIP64 sentinel.
        let fits = MAX_CLASSIC_ZIP32_FIELD as usize - 30 - "max.log".len();
        assert!(validate_zip_sizes(&[("max.log", fits)]).is_ok());
        // An exact 0xFFFF_FFFF running offset is the ZIP64 sentinel.
        let sentinel = u32::MAX as usize - 30 - "max.log".len();
        assert!(validate_zip_sizes(&[("max.log", sentinel)]).is_err());
        assert!(validate_zip_sizes(&[("max.log", u32::MAX as usize)]).is_err());
    }

    /// The 16-bit name-length field (`name_bytes.len() as u16`) must not
    /// truncate: names longer than u16::MAX bytes are rejected.
    #[test]
    fn oversized_names_are_rejected_instead_of_truncated() {
        // u16::MAX bytes of 'a': the largest name that fits, ok.
        let max_name = "a".repeat(u16::MAX as usize);
        let max_data = MAX_CLASSIC_ZIP32_FIELD as usize - 30 - max_name.len();
        assert!(validate_zip_sizes(&[(&max_name, max_data)]).is_ok());
        let sentinel_data = u32::MAX as usize - 30 - max_name.len();
        assert!(validate_zip_sizes(&[(&max_name, sentinel_data)]).is_err());
        // One byte longer: the header's u16 name length would wrap to 0.
        let over_name = "a".repeat(u16::MAX as usize + 1);
        let error = validate_zip_sizes(&[(&over_name, 1)]).unwrap_err();
        assert!(error.to_string().contains("u16::MAX"), "{error}");
    }

    /// The EOCD value 0xFFFF is the ZIP64 sentinel; classic archives stop at
    /// 0xFFFE entries and larger counts are rejected instead of wrapped.
    #[test]
    fn too_many_entries_are_rejected_instead_of_truncated() {
        // 0xFFFE entries is the largest count that does not signal ZIP64.
        let max_entries: Vec<(&str, usize)> =
            (0..MAX_CLASSIC_ZIP_ENTRIES).map(|_| ("e", 0)).collect();
        assert_eq!(max_entries.len(), MAX_CLASSIC_ZIP_ENTRIES);
        assert!(validate_zip_sizes(&max_entries).is_ok());
        // One entry more is exactly 0xFFFF, the sentinel.
        let over_entries: Vec<(&str, usize)> =
            (0..=MAX_CLASSIC_ZIP_ENTRIES).map(|_| ("e", 0)).collect();
        let error = validate_zip_sizes(&over_entries).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
    }

    /// The all-ones 32-bit central-directory size is the ZIP64 sentinel, so
    /// classic archives must stay below it instead of truncating the size.
    #[test]
    fn oversized_central_directory_is_rejected_instead_of_truncated() {
        // The local-data offset stays below the ZIP32 limit, but the
        // central directory exceeds it; only the central check catches this.
        let big_name = "b".repeat(65_500);
        let entries: Vec<(&str, usize)> = vec![(&big_name, 0); MAX_CLASSIC_ZIP_ENTRIES];
        let error = validate_zip_sizes(&entries).unwrap_err();
        assert!(error.to_string().contains("central directory"), "{error}");
    }

    #[test]
    fn exact_zip64_central_directory_size_sentinel_is_rejected() {
        // With 65,534 entries, these names make the central directory exactly
        // 0xFFFF_FFFF bytes while the local-data offset remains below the limit.
        let base_name = "b".repeat(65_492);
        let first_name = "b".repeat(65_495);
        let mut entries: Vec<(&str, usize)> = vec![(&base_name, 0); MAX_CLASSIC_ZIP_ENTRIES];
        entries[0] = (&first_name, 0);
        let error = validate_zip_sizes(&entries).unwrap_err();
        assert!(error.to_string().contains("central directory"), "{error}");
    }

    #[test]
    fn the_entry_limit_is_the_classic_zip_limit() {
        assert!(ensure_zip_entry_count(MAX_CLASSIC_ZIP_ENTRIES).is_ok());
        let error = ensure_zip_entry_count(MAX_CLASSIC_ZIP_ENTRIES + 1).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
    }

    /// The writer that builds real bundles stops at the same limit: the last
    /// count that fits is written and reads back, one more is refused before
    /// anything is created.
    #[test]
    fn write_zip_writes_the_last_classic_count_and_refuses_the_sentinel() {
        let dir = std::env::temp_dir().join(format!("larp-zip-count-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut entries: Vec<(String, Vec<u8>)> = (0..MAX_CLASSIC_ZIP_ENTRIES)
            .map(|i| (format!("{i}"), Vec::new()))
            .collect();
        let fits = dir.join("fits.zip");
        write_zip(&fits, &entries).unwrap();
        let bytes = std::fs::read(&fits).unwrap();
        let eocd = &bytes[bytes.len() - 22..];
        assert_eq!(&eocd[..4], &0x0605_4B50u32.to_le_bytes());
        let count = u16::from_le_bytes([eocd[10], eocd[11]]);
        assert_eq!(usize::from(count), MAX_CLASSIC_ZIP_ENTRIES);

        entries.push(("one-more".to_owned(), Vec::new()));
        let over = dir.join("over.zip");
        let error = write_zip(&over, &entries).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
        assert!(!over.exists(), "nothing is created for a refused archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zip_path_uses_a_suffix_instead_of_replacing_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("larp-zip-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let first = next_zip_path(&dir, 42);
        assert_eq!(first.file_name().unwrap(), "larp-logs-42.zip");
        std::fs::write(&first, b"keep this archive").unwrap();

        let second = next_zip_path(&dir, 42);
        assert_eq!(second.file_name().unwrap(), "larp-logs-42-1.zip");
        std::fs::write(&second, b"keep this archive too").unwrap();

        let third = next_zip_path(&dir, 42);
        assert_eq!(third.file_name().unwrap(), "larp-logs-42-2.zip");
        assert_eq!(std::fs::read(&first).unwrap(), b"keep this archive");
        assert_eq!(std::fs::read(&second).unwrap(), b"keep this archive too");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_skips_names_claimed_before_it_starts() {
        let dir = std::env::temp_dir().join(format!("larp-zip-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("larp-logs-42.zip");
        let second = dir.join("larp-logs-42-1.zip");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();

        let path = write_zip_unique(&dir, 42, &[]).unwrap();
        assert_eq!(path.file_name().unwrap(), "larp-logs-42-2.zip");
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_retries_when_another_process_claims_the_name() {
        let dir = std::env::temp_dir().join(format!("larp-zip-race-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut attempts = 0;
        let path = write_zip_unique_with(&dir, 42, &[], |dest, entries| {
            attempts += 1;
            if attempts == 1 {
                std::fs::write(dest, b"created by racing process").unwrap();
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
            }
            write_zip(dest, entries)
        })
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(path.file_name().unwrap(), "larp-logs-42-1.zip");
        assert_eq!(
            std::fs::read(dir.join("larp-logs-42.zip")).unwrap(),
            b"created by racing process"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_zip_never_truncates_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("larp-zip-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("existing.zip");
        std::fs::write(&dest, b"keep this archive").unwrap();

        assert!(write_zip(&dest, &[]).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep this archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod stream_tests {
    use super::{Crc32, copy_until_eof};
    use std::io::{self, Read, Write};

    struct Generated {
        left: usize,
        max_request: usize,
    }

    impl Read for Generated {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.max_request = self.max_request.max(buf.len());
            let n = self.left.min(buf.len());
            buf[..n].fill(b'x');
            self.left -= n;
            Ok(n)
        }
    }

    struct Discard {
        written: usize,
        max_write: usize,
    }

    impl Write for Discard {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.max_write = self.max_write.max(buf.len());
            self.written += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A large entry goes through a fixed 64 KiB buffer: the writer never
    /// asks for, or writes, a whole file in one call.
    #[test]
    fn a_large_entry_streams_without_a_full_size_buffer() {
        let size = 8 * 1024 * 1024;
        let mut reader = Generated {
            left: size,
            max_request: 0,
        };
        let mut sink = Discard {
            written: 0,
            max_write: 0,
        };
        let mut crc = Crc32::new();
        let copied = copy_until_eof(&mut reader, &mut sink, &mut crc).unwrap();
        assert_eq!(copied, size as u64);
        assert_eq!(sink.written, size);
        assert!(reader.max_request <= 64 * 1024);
        assert!(sink.max_write <= 64 * 1024);
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::{add_text_file, decode_text};

    #[test]
    fn unicode_entry_names_are_marked_as_utf8_in_both_headers() {
        let name = "logs/日本語.log";
        let dest = std::env::temp_dir().join(format!("larp-zip-utf8-{}.zip", std::process::id()));
        super::write_zip(&dest, &[(name.to_owned(), Vec::new())]).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_file(dest).unwrap();
        let central = 30 + name.len();
        for (flags, filename) in [(6, 30), (central + 8, central + 46)] {
            assert_ne!(u16::from_le_bytes([zip[flags], zip[flags + 1]]) & (1 << 11), 0);
            assert_eq!(&zip[filename..filename + name.len()], name.as_bytes());
        }
    }

    #[test]
    fn same_named_logs_keep_their_source_directories() {
        let root = std::env::temp_dir().join(format!("larp-log-paths-{}", std::process::id()));
        let bin = root.join("bin");
        for (dir, data) in [(&root, "root"), (&bin, "bin")] {
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("logs/play.log"), data).unwrap();
        }
        let mut entries = Vec::new();
        super::add_logs(&mut entries, &root, &bin, None, None).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            entries,
            [
                ("logs/play.log".into(), b"root".to_vec()),
                ("bin/logs/play.log".into(), b"bin".to_vec()),
            ]
        );
    }

    #[test]
    fn launcher_log_outside_the_package_is_collected_once_without_its_neighbors() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("larp-zip-external-{}", std::process::id()));
        let logs = root.join("logs");
        let external = root.join("external logs");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&external).unwrap();
        let active = external.join("custom run.txt");
        let log = r"/home/host-user/session Z:\home\another-user\data";
        let utf16: Vec<u8> = [0xfeff].into_iter()
            .chain(log.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        fs::write(&active, utf16).unwrap();
        fs::write(external.join("unrelated.log"), "other application").unwrap();
        let packaged = logs.join("play.log");
        fs::write(&packaged, "packaged").unwrap();
        let collect = |path| {
            let mut entries = Vec::new();
            super::add_logs(&mut entries, &root, &root.join("bin"), path, None).unwrap();
            entries.sort();
            entries
        };
        assert_eq!(collect(Some(active.as_path())), vec![
            ("launcher/play.log".to_owned(), br"/home/<user>/session Z:\home\<user>\data".to_vec()),
            ("logs/play.log".to_owned(), b"packaged".to_vec()),
        ]);
        assert_eq!(collect(Some(packaged.as_path())), vec![("launcher/play.log".to_owned(), b"packaged".to_vec())]);
        assert_eq!(collect(None), vec![("logs/play.log".to_owned(), b"packaged".to_vec())]);
        fs::remove_dir_all(root).unwrap();
    }

    /// A play.log written as UTF-16 LE (with its byte order mark) goes into
    /// the zip, decoded, with the profile path in it redacted. It was left
    /// out before: `fs::read_to_string` refused it and nothing said so.
    #[test]
    fn a_utf16_play_log_is_included_and_redacted() {
        let text = r"INFO mods: C:\Users\Example Name\Larp\bin\larp.exe".to_owned()
            + "\r\nERROR device removed\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let dir = std::env::temp_dir().join(format!("larp-ziplogs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("play.log");
        std::fs::write(&path, &bytes).expect("the log written");
        let mut entries = Vec::new();
        add_text_file(&mut entries, "logs/play.log".to_owned(), &path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(entries.len(), 1, "the log is in the zip");
        let got = String::from_utf8(entries[0].1.clone()).expect("UTF-8 in the zip");
        assert_eq!(
            got,
            r"INFO mods: C:\Users\<user>\Larp\bin\larp.exe".to_owned()
                + "\r\nERROR device removed\r\n"
        );
    }

    #[test]
    fn every_encoding_decodes() {
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("é ok".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&be), "é ok", "UTF-16 BE");
        // Cut off after an odd byte, and a lone surrogate: each a U+FFFD.
        assert_eq!(
            decode_text(&[0xFF, 0xFE, b'o', 0, b'k', 0, b'!']),
            "ok\u{FFFD}"
        );
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), "\u{FFFD}a");
        assert_eq!(
            decode_text(b"\xEF\xBB\xBFkey = 1"),
            "key = 1",
            "UTF-8 without its mark"
        );
        assert_eq!(decode_text("plain é".as_bytes()), "plain é");
        // A code-page byte (0xE9, é in Windows-1252) is replaced, the rest kept.
        assert_eq!(
            decode_text(b"caf\xE9 crash at +0x19f4f58"),
            "caf\u{FFFD} crash at +0x19f4f58"
        );
    }
}

#[cfg(test)]
mod place_tests {
    use super::{controls_file, data_dirs};
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-ziplogs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        dir
    }

    #[test]
    fn configured_stall_log_is_optional_redacted_and_collected_once() {
        let root = scratch("stall");
        let data = root.join("run data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("private.log"), "unrelated").unwrap();
        let collect = |play_log, data_dir: &Path| {
            let mut entries = Vec::new();
            super::add_logs(&mut entries, &root, &root.join("bin"), play_log, Some(data_dir)).unwrap();
            entries
        };
        assert!(collect(None, &data).is_empty());
        let stall = data.join("stalls.log");
        std::fs::write(&stall, "GPU stall in /home/player/run").unwrap();
        let redacted = b"GPU stall in /home/<user>/run".to_vec();
        assert_eq!(collect(None, &data), vec![("data/stalls.log".into(), redacted.clone())]);
        assert_eq!(collect(Some(&stall), &data), vec![("launcher/play.log".into(), redacted.clone())]);
        let logs = root.join("logs");
        std::fs::create_dir(&logs).unwrap();
        std::fs::copy(&stall, logs.join("stalls.log")).unwrap();
        assert_eq!(collect(None, &logs), vec![("data/stalls.log".into(), redacted)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The controls file larp loads, in larp's order: `LARP_CONTROLS_INI`,
    /// beside the folder of `bin`, the title's data folder there, then `bin`.
    #[test]
    fn the_controls_file_is_the_one_larp_reads() {
        let root = scratch("controls");
        let bin = root.join("bin");
        let title = root.join("data").join("7952987A");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&title).unwrap();
        assert_eq!(controls_file(None, &root, &bin, None, None), None);
        // The working folder comes last, as in the game's loader.
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("controls.ini"), "w").unwrap();
        assert_eq!(controls_file(None, &root, &bin, Some(&cwd), None), Some(cwd.join("controls.ini")));
        std::fs::write(bin.join("controls.ini"), "a").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None, None), Some(bin.join("controls.ini")));
        assert_eq!(controls_file(None, &root, &bin, Some(&cwd), None), Some(bin.join("controls.ini")));
        std::fs::write(title.join("controls.ini"), "b").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None, None), Some(title.join("controls.ini")));
        std::fs::write(root.join("controls.ini"), "c").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None, None), Some(root.join("controls.ini")));
        let elsewhere = root.join("mine.ini");
        std::fs::write(&elsewhere, "d").unwrap();
        let given = format!(" {} ", elsewhere.display());
        assert_eq!(controls_file(Some(&given), &root, &bin, None, None), Some(elsewhere.clone()));
        // cmd keeps the quotes of `set LARP_CONTROLS_INI="D:\my keys\controls.ini"`.
        let quoted = format!("\"{}\" ", elsewhere.display());
        assert_eq!(controls_file(Some(&quoted), &root, &bin, None, None), Some(elsewhere.clone()));
        // A path given that is not there: larp goes on to its own places.
        let missing = root.join("missing.ini").display().to_string();
        assert_eq!(
            controls_file(Some(&missing), &root, &bin, None, None),
            Some(root.join("controls.ini"))
        );
        // The folder of the title's settings.ini comes after them all, as in the
        // game's loader: a file there is the one taken when no other place has one.
        let data = root.join("user-data").join("7952987A");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("controls.ini"), "e").unwrap();
        assert_eq!(
            controls_file(None, &root, &bin, None, Some(&data)),
            Some(root.join("controls.ini"))
        );
        for p in [root.join("controls.ini"), title.join("controls.ini"), bin.join("controls.ini")] {
            std::fs::remove_file(p).unwrap();
        }
        assert_eq!(
            controls_file(None, &root, &bin, None, Some(&data)),
            Some(data.join("controls.ini"))
        );
        assert_eq!(
            controls_file(None, &root, &bin, Some(&cwd), Some(&data)),
            Some(cwd.join("controls.ini"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without `LARP_DATA_DIR` larp keeps its data in the user's folder
    /// (`larp_core::Config`): that one is taken, and the folder beside larp
    /// too, as the launchers use it. With the variable, that folder only.
    #[test]
    fn the_data_folders_are_the_ones_larp_writes() {
        let root = Path::new("L:/Larp");
        let user = PathBuf::from("U:/AppData/Local/larp/data");
        assert_eq!(
            data_dirs(Some(user.clone()), false, root),
            vec![("data", user.clone()), ("data-beside-larp", root.join("data"))]
        );
        let set = PathBuf::from("D:/saves");
        assert_eq!(data_dirs(Some(set.clone()), true, root), vec![("data", set)]);
        // The launchers point the variable beside larp: one folder, once.
        assert_eq!(data_dirs(Some(root.join("data")), false, root), vec![("data", root.join("data"))]);
        assert_eq!(data_dirs(None, false, root), vec![("data", root.join("data"))]);
    }
}

#[cfg(test)]
mod contents_tests {
    use super::{PIPELINE_NOTES, add_logs, add_pipeline_notes, collect_pipeline_dirs, pipeline_dirs};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-zip-contents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Diagnostics' text files in a logs folder go in beside the logs;
    /// an earlier zip and other files there do not.
    #[test]
    fn text_files_in_the_logs_folder_are_taken_with_the_logs() {
        let root = scratch("logs");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        for name in ["play.log", "stacks.TXT", "larp-logs-1.zip", "frame.png"] {
            std::fs::write(logs.join(name), name).unwrap();
        }
        let mut entries = Vec::new();
        add_logs(&mut entries, &root, &root.join("bin"), None, None).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let mut names: Vec<_> = entries.into_iter().map(|(name, _)| name).collect();
        names.sort();
        assert_eq!(names, ["logs/play.log", "logs/stacks.TXT"]);
    }

    /// The folder in use comes first, and one named twice is looked in once.
    #[test]
    fn the_pipelines_folder_in_use_is_looked_in_first() {
        let root = Path::new("root");
        let env = |v: &'static str| Some(OsStr::new(v));
        let cache = vec![PathBuf::from("cache").join("pipelines")];
        assert_eq!(
            pipeline_dirs(env(" elsewhere "), None, &cache, root),
            [PathBuf::from("elsewhere"), Path::new("cache").join("pipelines"), root.join("cache").join("pipelines")]
        );
        let root_cache = vec![root.join("cache").join("pipelines")];
        assert_eq!(
            pipeline_dirs(env(""), None, &root_cache, root),
            [root.join("cache").join("pipelines")]
        );
        assert_eq!(
            pipeline_dirs(None, None, &[], root),
            [root.join("cache").join("pipelines")]
        );
    }

    /// The folder `larp run` keeps pipelines in comes first however it was
    /// named: a quoted variable (cmd keeps the quotes of
    /// `set LARP_PIPELINE_CACHE_DIR="D:\my pso"`), or the settings file's
    /// `pipeline_cache_dir` when the variable is
    /// unset or blank; the variable wins over the file, `default` names none.
    #[test]
    fn the_pipelines_folder_is_the_one_run_uses() {
        let root = Path::new("root");
        let first = |env: Option<&str>, setting: Option<&str>| {
            pipeline_dirs(env.map(OsStr::new), setting, &[], root).remove(0)
        };
        assert_eq!(first(Some("\"D:\\my pso\" "), None), PathBuf::from(r"D:\my pso"));
        assert_eq!(first(None, Some(r"E:\pso")), PathBuf::from(r"E:\pso"));
        assert_eq!(first(Some(" "), Some(r"E:\pso")), PathBuf::from(r"E:\pso"));
        assert_eq!(first(Some(r"D:\env"), Some(r"E:\pso")), PathBuf::from(r"D:\env"));
        assert_eq!(first(None, Some("default")), root.join("cache").join("pipelines"));
    }

    #[test]
    fn fallback_cache_pipelines_is_searched_ahead_of_unwritable_game_cache() {
        let root = scratch("fallback-notes");
        let blocked = root.join("Game.larp-cache");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let fallback = root.join("user-cache");
        std::fs::create_dir_all(fallback.join("pipelines")).unwrap();
        std::fs::write(fallback.join("pipelines").join("drawn-pipelines.txt"), "from fallback").unwrap();
        let cfg = larp_core::Config {
            cache_dir: blocked.clone(),
            cache_fallback: Some(fallback.clone()),
            data_dir: root.join("data"),
            ..Default::default()
        };

        let dirs = collect_pipeline_dirs(Some(&cfg), None, None, &root);
        assert_eq!(
            dirs,
            [
                fallback.join("pipelines"),
                blocked.join("pipelines"),
                root.join("cache").join("pipelines"),
            ]
        );
        let mut entries = Vec::new();
        add_pipeline_notes(&mut entries, &dirs);
        assert_eq!(
            entries,
            [("cache/pipelines/drawn-pipelines.txt".to_owned(), b"from fallback".to_vec())]
        );

        // An unusable override also leaves the effective fallback folder first.
        let blocked_str = blocked.to_string_lossy().into_owned();
        let dirs_bad_override = collect_pipeline_dirs(
            Some(&cfg),
            Some(OsStr::new(&blocked_str)),
            None,
            &root,
        );
        assert_eq!(dirs_bad_override[0], fallback.join("pipelines"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// `static-samplers.txt` and the pipelines lists are taken from the
    /// first folder that has each, redacted like every text; the compiled
    /// pipelines beside them are not.
    #[test]
    fn the_notes_beside_the_pipelines_are_taken_and_nothing_else_there() {
        let root = scratch("notes");
        let (first, second) = (root.join("first"), root.join("second"));
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(second.join("static-samplers.txt"), "second").unwrap();
        std::fs::write(first.join("quad-pipelines.txt"), r"C:\Users\Example Name\x").unwrap();
        std::fs::write(second.join("quad-pipelines.txt"), "not this one").unwrap();
        std::fs::write(first.join("created-pipelines.bin"), [0u8; 8]).unwrap();
        let mut entries = Vec::new();
        add_pipeline_notes(&mut entries, &[first, second, root.join("missing")]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            entries,
            [
                ("cache/pipelines/static-samplers.txt".to_owned(), b"second".to_vec()),
                ("cache/pipelines/quad-pipelines.txt".to_owned(), br"C:\Users\<user>\x".to_vec()),
            ]
        );
        assert!(PIPELINE_NOTES.contains(&"static-samplers.txt"));
    }
}
