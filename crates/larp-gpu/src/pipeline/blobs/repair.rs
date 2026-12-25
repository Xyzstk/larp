//! A durable override of one packed record, kept in the same scoped cache.
//! The predecessor's payload digest and full key are in the same checksummed
//! file as its replacement. No separate tombstone can outlive a failed repair,
//! and a repair for an older record cannot supersede a newer packed digest.
//! The scoped cache is owned by the current user and its directories must
//! remain in place while writers hold locks. Path checks reject unsuitable
//! entries, but do not pin a directory against a concurrent rename or swap.
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const DIRECTORY: &str = "repairs-v1";
const TAG: &[u8; 8] = b"VICREP01";
const PREFIX: usize = 8 + 16 + 16 + 8;
const HEADER: usize = PREFIX + 16;
const MAX_BLOB: usize = 16 << 20;
const MAX_FILE: u64 = (HEADER + MAX_BLOB) as u64;
const TOTAL_BYTES: u64 = 256 << 20;
const MAX_FILES: usize = 4096;
const LOCK: &str = "pack.lock";

/// An exact scoped key's validated repair; its predecessor identifies the
/// packed bytes this repair replaces. A missing pack may still use the repair.
pub(super) struct Repair {
    pub(super) predecessor: [u8; 16],
    pub(super) bytes: Vec<u8>,
}

fn name(key: &[u8; 16]) -> String {
    use std::fmt::Write as _;
    let mut name = String::with_capacity(32);
    for byte in key {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

fn directory(scope: &Path) -> PathBuf {
    scope.join(DIRECTORY)
}

fn no_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: includes junctions, not just symlinks.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}

fn safe_directory(dir: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && no_link(&meta) => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "repair directory is not an ordinary directory",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn ensure_repair_directory(dir: &Path, after_check: impl FnOnce()) -> io::Result<()> {
    if !safe_directory(dir)? {
        // Test hook models another process replacing the missing path after the
        // metadata check. create_dir must not follow that new symlink.
        after_check();
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    if !safe_directory(dir)? {
        return Err(io::Error::other("repair directory unavailable"));
    }
    Ok(())
}

fn file_meta(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && no_link(&meta) => Ok(Some(meta)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "repair entry is not an ordinary file",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn digest(prefix: &[u8], bytes: &[u8]) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(prefix);
    h.update(bytes);
    let mut out = [0; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

fn header(key: &[u8; 16], predecessor: &[u8; 16], bytes: &[u8]) -> [u8; HEADER] {
    let mut h = [0; HEADER];
    h[..8].copy_from_slice(TAG);
    h[8..24].copy_from_slice(key);
    h[24..40].copy_from_slice(predecessor);
    h[40..PREFIX].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    let checksum = digest(&h[..PREFIX], bytes);
    h[PREFIX..].copy_from_slice(&checksum);
    h
}

fn decode(mut data: Vec<u8>, key: &[u8; 16]) -> Option<Repair> {
    if data.len() <= HEADER
        || data.len() > HEADER + MAX_BLOB
        || &data[..8] != TAG
        || &data[8..24] != key
    {
        return None;
    }
    let len = u64::from_le_bytes(data[40..PREFIX].try_into().ok()?);
    if len != (data.len() - HEADER) as u64 {
        return None;
    }
    if data[PREFIX..HEADER] != digest(&data[..PREFIX], &data[HEADER..]) {
        return None;
    }
    let predecessor = data[24..40].try_into().ok()?;
    data.copy_within(HEADER.., 0);
    data.truncate(data.len() - HEADER);
    Some(Repair {
        predecessor,
        bytes: data,
    })
}

fn read_raw(path: &Path, key: &[u8; 16]) -> io::Result<Option<Repair>> {
    let Some(meta) = file_meta(path)? else {
        return Ok(None);
    };
    if meta.len() <= HEADER as u64 || meta.len() > MAX_FILE {
        return Ok(None);
    }
    // A concurrent atomic replacement can change the length; cap the actual
    // read, not only the preliminary metadata. Same-format checksum is final.
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut data = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut data)?;
    Ok(decode(data, key))
}

/// Looks for a validated repair only at this exact key and scope. No cached
/// shard-presence bit: another process may have just published the repair.
/// If the pack digest changed, the newer pack wins. If no pack remains (for
/// example a maintenance reset), a valid same-key repair is still useful.
pub(super) fn read(scope: &Path, key: &[u8; 16], packed: Option<[u8; 16]>) -> Option<Repair> {
    let dir = directory(scope);
    if safe_directory(&dir).ok() != Some(true) {
        return None;
    }
    let repair = read_raw(&dir.join(name(key)), key).ok().flatten()?;
    if packed.is_some_and(|prior| prior != repair.predecessor) {
        return None;
    }
    Some(repair)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Written {
    /// Exactly these bytes were atomically published.
    Published(u64),
    /// Existing valid repair for another predecessor: a stale peer must not
    /// overwrite it. Without a persisted ordering proof choose no write.
    Conflict,
    /// Full budget or payload too large. Never evict a valid repair to make
    /// room: that would silently resurrect its stale packed predecessor.
    Budget,
    /// Another repair writer owns this directory. Skip, no waiting on it.
    Busy,
}

fn budget(dir: &Path, target: &Path, new_size: u64, cap: u64, file_cap: usize) -> io::Result<bool> {
    let mut total = 0u64;
    let mut files = 0usize;
    let mut old = 0u64;
    let mut present = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name() == LOCK {
            continue;
        }
        let Some(meta) = file_meta(&path)? else {
            continue;
        };
        total = total
            .checked_add(meta.len())
            .ok_or_else(|| io::Error::other("repair byte count overflow"))?;
        files = files
            .checked_add(1)
            .ok_or_else(|| io::Error::other("repair file count overflow"))?;
        if path == target {
            old = meta.len();
            present = true;
        }
    }
    // Include abandoned temp files and unknown ordinary files, fail closed on
    // links/dirs, never delete existing files. At most one extra temporary
    // file (<= MAX_FILE) is written while holding the repair writer lock.
    let final_bytes = total.checked_sub(old).and_then(|n| n.checked_add(new_size));
    let transient_bytes = total.checked_add(new_size);
    let final_files = files.checked_add(usize::from(!present));
    Ok(final_bytes.is_some_and(|n| n <= cap)
        && transient_bytes.is_some_and(|n| n <= cap.saturating_add(MAX_FILE))
        && final_files.is_some_and(|n| n <= file_cap))
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Held around the directory's lock, which is tried once and never waited for:
/// the writer threads of this process take turns, so that [`Written::Busy`]
/// means another process.
static TURN: Mutex<()> = Mutex::new(());

/// Writes one bounded repair atomically. Different predecessor repairs are
/// not overwritten: without owning the pack writer's generation a peer
/// cannot prove which snapshot is newer. A writer may fail to persist (cache
/// is disposable); it never removes a previously published repair on error.
pub(super) fn write(
    scope: &Path,
    key: &[u8; 16],
    predecessor: &[u8; 16],
    bytes: &[u8],
) -> io::Result<Written> {
    write_with_budget(scope, key, predecessor, bytes, TOTAL_BYTES, MAX_FILES)
}

fn write_with_budget(
    scope: &Path,
    key: &[u8; 16],
    predecessor: &[u8; 16],
    bytes: &[u8],
    cap: u64,
    file_cap: usize,
) -> io::Result<Written> {
    if bytes.is_empty() || bytes.len() > MAX_BLOB {
        return Ok(Written::Budget);
    }
    let dir = directory(scope);
    ensure_repair_directory(&dir, || {})?;
    // Existing process-owned lock mechanism, in the separate repair directory.
    // No pack mutex/lock is taken here and no title/driver call is inside it.
    // The look at the lock file belongs to the turn: it opens that file too.
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let _ = file_meta(&dir.join(LOCK))?;
    let Some(_lock) = super::pack::try_pack_lock(&dir)? else {
        return Ok(Written::Busy);
    };
    let target = dir.join(name(key));
    if read_raw(&target, key)?.is_some_and(|old| old.predecessor != *predecessor) {
        return Ok(Written::Conflict);
    }
    let len = (HEADER + bytes.len()) as u64;
    if !budget(&dir, &target, len, cap, file_cap)? {
        return Ok(Written::Budget);
    }
    let (temp, mut file) = {
        let mut candidate = None;
        for _ in 0..16 {
            let path = dir.join(format!(
                ".tmp-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Relaxed)
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => {
                    candidate = Some((path, f));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        candidate.ok_or_else(|| io::Error::other("repair temporary name unavailable"))?
    };
    let written = (|| {
        file.write_all(&header(key, predecessor, bytes))?;
        file.write_all(bytes)?;
        file.sync_data()?;
        Ok::<(), io::Error>(())
    })();
    drop(file);
    let published = written.and_then(|()| fs::rename(&temp, &target));
    if published.is_err() {
        let _ = fs::remove_file(&temp);
    }
    published.map(|()| Written::Published(len))
}

#[cfg(test)]
#[path = "repair/tests.rs"]
mod tests;
