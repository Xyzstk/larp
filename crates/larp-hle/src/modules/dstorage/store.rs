//! The decoded-result store: the bytes a BCPack request or an opted-in
//! zlib-only request with a file source decoded to, kept across runs so
//! repeated requests can skip decoding.
//!
//! An entry is keyed by what decides its bytes: the file as the title
//! opened it (its path, size and modification time), the source offset and
//! size, the size between the zlib and BCPack stages (with zlib), the
//! options' decoding bits and the destination size. A request from a
//! memory source is never served, and a decode that failed is never
//! stored.
//!
//! Two files in `dstorage` of the cache: `data.bin`, records appended one
//! after another (magic, path length, key, path, decoded bytes), and
//! `index.bin`, one fixed record per entry (key, where its data record
//! starts, its lengths, the decoded bytes' CRC-32, the record's own CRC-32),
//! written after the data record. Both start with the store's identity: a
//! magic and the BLAKE3 of the store's format ([`FORMAT`]) and the BCPack
//! decoder's identity (`larp_formats::bcpack::IDENTITY`: the exactly pinned
//! decoder crate's version and the tables); another identity empties both.
//! Neither this module's sources nor the stages before the decoder are
//! hashed: a change to what a key means or to the bytes those stages give
//! the decoder raises [`FORMAT`] by hand ([`identity`]).
//! At the start the index is read whole: a record whose CRC fails or that
//! points past the data is ignored, a torn record at the end and data no
//! record names (a run killed while writing) are cut off. A hit reads the
//! record and checks its magic, key, path and CRC before it is served; one
//! that fails is dropped from the index and decoded again.
//!
//! Entries are written by one thread from a queue of at most 256 MiB of
//! decoded bytes. One reservation per key covers the copy, the queue, the write
//! and a transient reader using the same decoded allocation. Only a successful
//! destination of the same live read-only file open can enable reuse. A result
//! that does not fit is not stored (counted). The
//! store stops taking entries at its in-memory index limit or
//! `LARP_DSTORAGE_CACHE_GB` of data (256 by default), or sooner when storing more would leave its drive
//! with less than [`KEEP_FREE`] free ([`Room`]).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, Weak};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

/// `LARP_DSTORAGE_CACHE_CHECK`, diagnostics builds: a hit is decoded
/// as well and the two compared.
pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *CHECK.get_or_init(|| larp_core::switch::asked("LARP_DSTORAGE_CACHE_CHECK") == Some(true))
}

const MAGIC: &[u8; 16] = b"larp dstorage\0\0\0";
/// The layout of the two files.
const FORMAT: u32 = 1;
/// Magic and identity.
const HEADER: u64 = 48;
const KEY: usize = 48;
/// Key, data offset, path length, decoded length, decoded CRC, own CRC.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSR");
/// Magic, path length, key.
const RECORD_HEAD: usize = 4 + 4 + KEY;
/// Decoded bytes waiting for the writer.
const QUEUE_BYTES: u64 = 256 << 20;
/// Bound metadata even for tiny or empty results. At 4 KiB per result
/// the byte budget already limits the queue to this many keys.
const QUEUE_KEYS: usize = (QUEUE_BYTES / 4096) as usize;
const DEFAULT_CAP_GB: u64 = 256;
/// What the store leaves free on its drive: the rest of the cache, the
/// logs and a page file on the same drive need room too, and a full drive
/// fails far from the store (#5223).
const KEEP_FREE: u64 = 10 << 30;
/// Bytes stored between two looks at the drive's free space.
const LOOK_EVERY: u64 = 256 << 20;
/// Only when experimental zlib-only caching is enabled: cap the index at
/// this many live keys and prevent allocating a larger hash table (a 48-byte
/// key + 24-byte location and control bytes, roughly 73 MiB of map storage,
/// not a process RSS bound). At the measured ~72 KiB average result, this
/// represents ~63 GiB of data; the disabled path retains the ordinary index.
const MAX_ENTRIES: usize = (1 << 20) / 8 * 7;
/// Largest thread-local read/write scratch buffer retained between requests.
const SCRATCH_RETAIN_CAP: usize = 8 << 20;
/// Payloads up to this size are merged with their record header into one write.
const WRITE_MERGE_MAX: usize = 16 << 10;
/// Records read per chunk when loading `index.bin` at startup (~64 KiB).
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

/// Not opened yet, being read, serving, or failed to open (nothing served
/// or stored).
const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
/// Cleared when a write fails or the cap is reached: nothing more is stored.
static WRITING: AtomicBool = AtomicBool::new(true);
static FULL: AtomicBool = AtomicBool::new(false);

// Counts since the last report (the last two are the store's size).
static HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PENDING_HITS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PENDING_HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

type IndexMap = HashMap<Key, Loc, BuildHasherDefault<KeyHasher>>;

#[derive(Default)]
struct Pending {
    // Empty weak entry reserves the key before copying; a published weak
    // entry owns neither payload nor reservation.
    keys: HashMap<Key, Weak<PendingPayload>, BuildHasherDefault<KeyHasher>>,
    bytes: u64,
}

struct Store {
    data: PathBuf,
    cap: u64,
    /// None preserves ordinary BCPack index growth. Some is experimental.
    max_entries: Option<usize>,
    // Capacity() can fall on deletion without freeing the existing buckets.
    // Once the target allocation has been observed, never reserve again.
    // Read/written under the index lock (Relaxed is sufficient).
    index_at_limit: AtomicBool,
    zlib_only: bool,
    /// By the exact 48-byte request key: where the entry's data record is.
    index: RwLock<IndexMap>,
    pending: Arc<Mutex<Pending>>,
    queue: Mutex<VecDeque<Kept>>,
    wake: Condvar,
}

impl Store {
    fn new(dir: &Path, cap: u64) -> Self {
        Self {
            data: dir.join("data.bin"),
            cap,
            max_entries: None,
            index_at_limit: AtomicBool::new(false),
            zlib_only: false,
            index: RwLock::new(IndexMap::default()),
            pending: Arc::default(),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        // In u64, not usize: a corrupt index record's `path_len` and `len`
        // must not wrap the sum (and thus the bounds check) on 32-bit.
        RECORD_HEAD as u64 + u64::from(self.path_len) + u64::from(self.len)
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Vec<u8>,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

/// Disable writes and detach queued entries under the same lock, so no
/// racing producer can push an entry after the queue is cleared.
fn stop_writing_with(store: &Store, writing: &AtomicBool) {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    writing.store(false, Release);
    // Drop reservations and free payloads outside the queue lock.
    let abandoned = std::mem::take(&mut *queue);
    drop(queue);
    drop(abandoned);
}

/// The queue also owns reservations. Drain it if its only consumer unwinds.
struct WriterGuard<'a> {
    store: &'a Store,
    writing: &'a AtomicBool,
}

impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        stop_writing_with(self.store, self.writing);
    }
}

/// Marks store startup as failed, disables writes, and drains any entries
/// queued while `STATE == LOADING` so their decoded buffers are not leaked
/// for the rest of the process lifetime.
fn fail_open_with(store: &Store, state: &AtomicU8, writing: &AtomicBool) {
    state.store(FAILED, Release);
    stop_writing_with(store, writing);
}

/// Enqueues `entry` if writing is still enabled under `store.queue`'s lock.
/// Returns `false` (dropping `entry` immediately) once `stop_writing_with`
/// has disabled writes.
fn enqueue_entry(store: &Store, writing: &AtomicBool, entry: Kept) -> bool {
    enqueue_entry_with_wake(store, writing, entry, || store.wake.notify_one())
}

fn enqueue_entry_with_wake(store: &Store, writing: &AtomicBool, entry: Kept, wake: impl FnOnce()) -> bool {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    if !writing.load(Acquire) {
        return false;
    }
    // The destination has succeeded before enqueue. Optional reuse cannot
    // wait on another producer/reader. Queue authority is checked above; an
    // explicitly zero persistent cap does not expose a pending hit.
    if store.cap != 0
        && let Ok(mut pending) = store.pending.try_lock()
        && let Some(slot) = pending.keys.get_mut(&entry.entry.key)
    {
        *slot = Arc::downgrade(&entry.entry);
        entry.entry.visible.store(true, Release);
    }
    // The single writer waits only while this same mutex's queue is empty.
    // Once there is work, another push cannot make it start sooner.
    let was_empty = queue.is_empty();
    queue.push_back(entry);
    drop(queue);
    if was_empty {
        wake();
    }
    true
}

/// Keeps decoded results in `dir` (a folder of the cache) across runs. The
/// store is read on a thread of its own; until it is, nothing is served.
pub(crate) fn open(dir: PathBuf) {
    let cap = parse_cap_bytes(std::env::var("LARP_DSTORAGE_CACHE_GB").ok().as_deref());
    let mut store = Store::new(&dir, cap);
    store.zlib_only = larp_core::switch::on("LARP_DSTORAGE_CACHE_ZLIB");
    store.max_entries = store.zlib_only.then_some(MAX_ENTRIES);
    if STORE.set(store).is_err() {
        return;
    }
    STATE.store(LOADING, Release);
    let started = std::thread::Builder::new()
        .name("dstorage store".into())
        .spawn(move || {
            let Some(store) = STORE.get() else { return };
            let _writer = WriterGuard { store, writing: &WRITING };
            match load(store, &dir) {
                Ok(files) => {
                    STATE.store(READY, Release);
                    write(store, files);
                }
                Err(error) => {
                    STATE.store(FAILED, Release);
                    tracing::warn!(dir = %dir.display(), %error, "dstorage store: cannot be opened; nothing is stored or served");
                }
            }
        });
    if started.is_err() {
        if let Some(store) = STORE.get() {
            fail_open_with(store, &STATE, &WRITING);
        } else {
            STATE.store(FAILED, Release);
            WRITING.store(false, Release);
        }
    }
}

/// The store's identity: its format and the decoder (its pinned crate
/// version and its tables), which fix an entry's bytes. A change to what a key means or
/// to the stages before the decoder (`super::unpacked_source`) raises
/// [`FORMAT`].
fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&FORMAT.to_le_bytes());
    for part in larp_formats::bcpack::IDENTITY {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    *hash.finalize().as_bytes()
}

/// The open data and index files and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

/// How far the data may grow and still leave [`KEEP_FREE`] on the drive,
/// as of the last look at its free space; looked at again once
/// [`LOOK_EVERY`] more is stored. A drive whose free space cannot be
/// asked takes nothing more.
struct Room {
    /// Where the data may end.
    limit: u64,
    /// Where the data ends when the free space is looked at again.
    look_at: u64,
}

impl Room {
    /// Nothing looked at yet: the first entry looks.
    fn new() -> Self {
        Self { limit: 0, look_at: 0 }
    }

    /// Whether `len` more bytes after `end` leave the drive [`KEEP_FREE`],
    /// with `free` asked when it is time to look.
    fn allows(&mut self, end: u64, len: u64, free: impl FnOnce() -> Option<u64>) -> bool {
        let after = end.saturating_add(len);
        if after > self.look_at {
            self.limit = free().map_or(end, |free| end.saturating_add(free.saturating_sub(KEEP_FREE)));
            self.look_at = end.saturating_add(LOOK_EVERY);
        }
        after <= self.limit
    }
}

fn read_all_at(file: &std::fs::File, out: &mut [u8], at: u64) -> std::io::Result<()> {
    read_all_at_with(out, at, |buf, at| file.seek_read(buf, at))
}

fn read_all_at_with(
    mut out: &mut [u8],
    mut at: u64,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
) -> std::io::Result<()> {
    while !out.is_empty() {
        match read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// Opens the two files (emptied if another identity made them) and reads
/// the index.
fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            // A second process does not write the same store.
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    let ours = |file: &std::fs::File| {
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0).is_ok() && found == header
    };
    if !(ours(&data) && ours(&index)) {
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        return Ok(Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
        });
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut map =
        IndexMap::with_capacity_and_hasher(whole.min(store.max_entries.unwrap_or(usize::MAX)), Default::default());
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&index, &mut chunk[..bytes], at)?;
        for record in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let word = |off: usize| u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            // Keep the on-disk extent even when this launch does not serve
            // previously written experimental zlib-only entries.
            data_end = data_end.max(loc.offset + loc.record_len());
            if !store.zlib_only && key.zlib_only() {
                continue;
            }
            // A later record of a key (one stored again after a bad read)
            // wins. Past the entry limit (a store written by a build
            // without one) the rest stay on disk, not in memory.
            if let Some(previous) = map.get_mut(&key) {
                // Replacing with insert can reserve another table when this one is full.
                *previous = loc;
            } else if store.max_entries.is_none_or(|max| map.len() < max) {
                map.insert(key, loc);
            }
        }
        remaining -= take;
        at += bytes as u64;
    }
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    ENTRIES.store(map.len() as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    tracing::info!(
        dir = %dir.display(),
        entries = map.len(),
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    let mut live_index = store.index.write().unwrap_or_else(|e| e.into_inner());
    store.index_at_limit.store(store.max_entries.is_some_and(|max| map.capacity() >= max), Relaxed);
    *live_index = map;
    drop(live_index);
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
    })
}

enum WriteOutcome {
    Stored,
    Duplicate,
    OverCap,
    Oversized,
}

const WRITE_INDEX_BATCH: usize = 32;

#[derive(Default)]
struct IndexBatch {
    records: Vec<u8>,
    pending: Vec<(Key, Loc)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexAdmission { Fits, Reserve(usize), Refuse }

/// Count staged unpublished keys too. HashMap::capacity is the number of
/// entries that fit without reallocating, not the number of allocated buckets:
/// after a tombstone the old allocation can be full despite len < max.
fn index_admission(index: &IndexMap, max: usize, at_limit: bool, staged: usize) -> IndexAdmission {
    let Some(needed) = staged.checked_add(1) else { return IndexAdmission::Refuse };
    if needed > max.saturating_sub(index.len()) {
        IndexAdmission::Refuse
    } else if needed <= index.capacity().saturating_sub(index.len()) {
        IndexAdmission::Fits
    } else if at_limit {
        IndexAdmission::Refuse
    } else {
        IndexAdmission::Reserve(needed)
    }
}

/// Reserve the entire staged group plus its next key before data is written.
/// Only the writer inserts. Reader evictions cannot consume insertion room.
/// Recheck under the write lock; a reserve is permitted only below the target
/// allocation, and record its high-water immediately (even if later evicted).
fn reserve_index_room(store: &Store, max: usize, staged: usize) -> std::io::Result<bool> {
    let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
    match index_admission(&index, max, store.index_at_limit.load(Relaxed), staged) {
        IndexAdmission::Fits => Ok(true),
        IndexAdmission::Refuse => Ok(false),
        IndexAdmission::Reserve(needed) => {
            index.try_reserve(needed).map_err(std::io::Error::other)?;
            if index.capacity() >= max {
                store.index_at_limit.store(true, Relaxed);
            }
            Ok(true)
        }
    }
}

/// Writes data first. The writer publishes its index records as a group.
fn stage_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
    batch: &mut IndexBatch,
) -> std::io::Result<WriteOutcome> {
    if batch.pending.iter().any(|(key, _)| *key == entry.key) {
        return Ok(WriteOutcome::Duplicate);
    }
    let reserve = {
        let index = store.index.read().unwrap_or_else(|e| e.into_inner());
        if index.contains_key(&entry.key) {
            return Ok(WriteOutcome::Duplicate);
        }
        match store.max_entries.map(|max| index_admission(
            &index, max, store.index_at_limit.load(Relaxed), batch.pending.len()
        )) {
            Some(IndexAdmission::Refuse) => return Ok(WriteOutcome::OverCap),
            Some(IndexAdmission::Reserve(_)) => store.max_entries,
            _ => None,
        }
    };
    let bytes = &entry.bytes;
    let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
        return Ok(WriteOutcome::Oversized);
    };
    let loc = Loc {
        offset: files.data_end,
        path_len,
        len,
        crc: zlib_rs::crc32::crc32(0, bytes),
    };
    let Some(data_end) = files.data_end.checked_add(loc.record_len()).filter(|&end| end <= store.cap) else {
        return Ok(WriteOutcome::OverCap);
    };
    if let Some(max) = reserve {
        if !reserve_index_room(store, max, batch.pending.len())? {
            return Ok(WriteOutcome::OverCap);
        }
    }
    let head_len = RECORD_HEAD + entry.path.len();
    let merge = bytes.len() <= WRITE_MERGE_MAX;
    write_buf.clear();
    write_buf.reserve(if merge { head_len + bytes.len() } else { head_len });
    write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
    write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
    write_buf.extend_from_slice(&entry.key.0);
    write_buf.extend_from_slice(entry.path.as_bytes());
    if merge {
        write_buf.extend_from_slice(bytes);
    }
    let mut record = [0u8; INDEX_RECORD];
    record[..KEY].copy_from_slice(&entry.key.0);
    record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
    record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
    record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
    record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
    let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
    record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());

    if merge {
        write_all_at(&files.data, write_buf, loc.offset)?;
    } else {
        write_all_at(&files.data, write_buf, loc.offset)?;
        write_all_at(&files.data, bytes, loc.offset + head_len as u64)?;
    }
    batch.records.extend_from_slice(&record);
    batch.pending.push((entry.key, loc));
    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    files.data_end = data_end;
    Ok(WriteOutcome::Stored)
}

impl IndexBatch {
    fn publish(&mut self, store: &Store, files: &mut Files) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        // Every referenced data record has already been written. Do not
        // publish to readers, or advance the index cursor, on a write error.
        write_all_at(&files.index, &self.records, files.index_end)?;
        files.index_end += self.records.len() as u64;
        self.records.clear();
        let count = self.pending.len() as u64;
        let mut bytes = 0u64;
        let entries = {
            let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
            if store.max_entries.is_some() {
                // Bounded mode reserved the entire batch before data writes.
                // Only readers can remove, never insert, in the interval.
                debug_assert!(self.pending.len() <= index.capacity().saturating_sub(index.len()));
            }
            for (key, loc) in self.pending.drain(..) {
                bytes += u64::from(loc.len);
                index.insert(key, loc);
            }
            index.len()
        };
        STORED.fetch_add(count, Relaxed);
        STORED_BYTES.fetch_add(bytes, Relaxed);
        ENTRIES.store(entries as u64, Relaxed);
        DATA_END.store(files.data_end, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
fn append_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    let mut batch = IndexBatch::default();
    let result = stage_entry(store, files, entry, write_buf, &mut batch)?;
    batch.publish(store, files)?;
    Ok(result)
}

/// The writer: appends each queued entry not already stored, data record
/// first, then its index record, then makes it visible. Stops cleanly after
/// any write error so late-enqueued entries do not overwrite or spam logs.
fn write(store: &Store, mut files: Files) {
    let mut write_buf = Vec::new();
    let mut batch = IndexBatch::default();
    let mut entries = Vec::new();
    let mut room = Room::new();
    let dir = store.data.parent().map(Path::to_path_buf).unwrap_or_default();
    loop {
        {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !WRITING.load(Acquire) {
                    return;
                }
                match queue.pop_front() {
                    Some(entry) => {
                        entries.push(entry);
                        break;
                    }
                    None => queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
            for _ in 1..WRITE_INDEX_BATCH {
                let Some(entry) = queue.pop_front() else { break };
                entries.push(entry);
            }
        }
        for kept in &entries {
            let entry = &kept.entry;
            let len = (RECORD_HEAD + entry.path.len() + entry.bytes.len()) as u64;
            if !room.allows(files.data_end, len, || crate::modules::storage::disk_free(&dir)) {
                if !FULL.swap(true, Relaxed) {
                    tracing::warn!(
                        dir = %dir.display(),
                        gb = files.data_end >> 30,
                        keep_free_gb = KEEP_FREE >> 30,
                        "dstorage store: its drive is nearly full; nothing more is stored"
                    );
                }
                OVER_CAP.fetch_add(1, Relaxed);
                continue;
            }
            match stage_entry(store, &mut files, entry, &mut write_buf, &mut batch) {
                Ok(WriteOutcome::Stored) => {}
                Ok(WriteOutcome::Duplicate) => {
                    DUPLICATES.fetch_add(1, Relaxed);
                }
                Ok(WriteOutcome::OverCap) => {
                    if !FULL.swap(true, Relaxed) {
                        tracing::debug!(
                            cap_gb = store.cap >> 30,
                            max_entries = ?store.max_entries,
                            "dstorage store: full (LARP_DSTORAGE_CACHE_GB or the index entry limit); nothing more is stored"
                        );
                    }
                    OVER_CAP.fetch_add(1, Relaxed);
                }
                Ok(WriteOutcome::Oversized) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Err(error) => {
                    tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
                    return;
                }
            }
        }
        if let Err(error) = batch.publish(store, &mut files) {
            tracing::warn!(%error, "dstorage store: an index write failed; nothing more is stored in this run");
            return;
        }
        entries.clear();
    }
}

/// A file the title opened, as the store tells it apart: its path as the
/// title gave it (lower case), its size and its modification time.
pub(crate) struct FileId {
    path: Box<str>,
    path_hash: u64,
    size: u64,
    time: u64,
    // Transient hits are valid only for this exact open, not another file
    // with an equal path, size and timestamp after replacement/reopen.
    generation: Arc<()>,
}

impl FileId {
    /// The title's path as it opened the file (lower case).
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// The file's size in bytes.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    /// A weak proof tied to the exact live read-only source open. Callers
    /// must not retain an archive object or a handle for intermediate reuse.
    pub(super) fn live_generation(&self) -> &Arc<()> {
        &self.generation
    }

    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Box<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
            generation: Arc::new(()),
        })
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What decides a request's decoded bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    fn zlib_only(self) -> bool {
        self.0[KEY - 4..] == (ZLIB as u32).to_le_bytes()
    }

    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }
}

/// BCPack with or without zlib is unchanged. Zlib-only is opt-in; a plain
/// copy never uses the decoded result store.
fn decodes(options: u64, zlib_only: bool) -> bool {
    options & BCPACK != 0 || (options & ZLIB != 0 && zlib_only)
}

/// A request the store could serve or keep.
pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

/// A BCPack request or opted-in zlib-only request from a known file.
pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    let state = STATE.load(Acquire);
    let zlib_only = request.options & (BCPACK | ZLIB) == ZLIB
        && STORE.get().is_some_and(|store| store.zlib_only);
    wanted_in(state, request, file, zlib_only)
}

/// [`wanted`] with the store in `state` and the selected mode.
fn wanted_in<'a>(
    state: u8,
    request: &Request,
    file: Option<&'a FileId>,
    zlib_only: bool,
) -> Option<Wanted<'a>> {
    if !decodes(request.options, zlib_only) {
        return None;
    }
    match state {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

/// Per-thread reader handle and reusable scratch buffer for cache hits.
struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            self.open = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(path)
                .ok()
                .map(|file| (path.to_path_buf(), file));
        }
        self.open.as_ref().map(|(_, file)| file)
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= SCRATCH_RETAIN_CAP && buf.capacity() > self.scratch.capacity() {
            self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

/// Lets an idle worker trim its cache buffer without losing the open file.
pub(super) fn with_reader_scratch(f: impl FnOnce(&mut Vec<u8>)) {
    READER.with_borrow_mut(|reader| f(&mut reader.scratch));
}

/// A checked persistent record, or the writer's exact immutable payload.
/// A persistent record returns its scratch buffer on drop; a transient hit
/// shares the writer's existing allocation and reservation.
pub(crate) struct Stored {
    source: StoredSource,
}

enum StoredSource {
    Record { bytes: Vec<u8>, start: usize, end: usize },
    Pending(Arc<PendingPayload>),
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        match &self.source {
            StoredSource::Record { bytes, start, end } => &bytes[*start..*end],
            StoredSource::Pending(entry) => &entry.bytes,
        }
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let StoredSource::Record { bytes, .. } = &mut self.source else { return };
        let buf = std::mem::take(bytes);
        if buf.capacity() <= SCRATCH_RETAIN_CAP && !buf.is_empty() {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut() {
                    reader.return_scratch(buf);
                }
            });
        }
    }
}

/// Why a stored result was not served: this thread has no handle on the
/// data file, or the record did not check (dropped from the index).
enum Unread {
    NoReader,
    Bad,
}

/// The key and budget are held even if a pending reader outlives the writer.
struct Reservation {
    key: Key,
    pending: Arc<Mutex<Pending>>,
    reserved: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.keys.remove(&self.key);
        pending.bytes -= self.reserved;
    }
}

struct PendingPayload {
    entry: Entry,
    generation: Arc<()>,
    // Published only when the successful destination hands it to the
    // writer. A reader's successful Acquire RMW linearizes before the
    // writer's final false store and may use its Arc after that store.
    visible: AtomicBool,
    // Drop the decoded allocation before giving back the reservation.
    _reservation: Reservation,
}

impl std::ops::Deref for PendingPayload {
    type Target = Entry;

    fn deref(&self) -> &Entry {
        &self.entry
    }
}

/// Ownership of a queued or in-flight write, distinct from readers' Arcs.
pub(crate) struct Kept {
    entry: Arc<PendingPayload>,
}

impl Kept {
    /// Hand the decoded bytes to the writer after the destination succeeds.
    pub(crate) fn put(self) {
        let Some(store) = STORE.get() else { return };
        let _ = enqueue_entry(store, &WRITING, self);
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        // Release pairs with pending readers' Acquire RMW. This is the
        // final false store: a new reader cannot claim an earlier true
        // after it, even with another reader retaining the allocation.
        self.entry.visible.store(false, Release);
    }
}

impl Wanted<'_> {
    /// The stored result, checked, if there is one.
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        self.get_from(store, WRITING.load(Acquire))
    }

    fn get_from(&self, store: &Store, serve_pending: bool) -> Option<Stored> {
        let loc = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&self.key).copied();
        let Some(loc) = loc else {
            if serve_pending
                && let Some(stored) = self.get_pending(store)
            {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(stored.bytes().len() as u64, Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    PENDING_HITS.fetch_add(1, Relaxed);
                    PENDING_HIT_BYTES.fetch_add(stored.bytes().len() as u64, Relaxed);
                }
                return Some(stored);
            }
            MISSES.fetch_add(1, Relaxed);
            return None;
        };
        match self.read(store, loc) {
            Ok(stored) => {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                Some(stored)
            }
            Err(Unread::NoReader) => {
                UNREADY.fetch_add(1, Relaxed);
                None
            }
            Err(Unread::Bad) => {
                BAD.fetch_add(1, Relaxed);
                let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&self.key) == Some(&loc) {
                    index.remove(&self.key);
                }
                None
            }
        }
    }

    // A key includes path hash, size, time, offset, source/intermediate/
    // destination sizes and compression. The path and live-open token
    // additionally reject collisions and same-metadata replacement files.
    // The title opens its archive FILE_SHARE_READ only; it cannot be
    // overwritten/replaced while that same File owns the read handle.
    fn get_pending(&self, store: &Store) -> Option<Stored> {
        let entry = {
            let pending = store.pending.try_lock().ok()?;
            pending.keys.get(&self.key)?.upgrade()?
        };
        // Do not drop a strong Arc while holding pending's lock: the last
        // reader may give its reservation back.
        if !Arc::ptr_eq(&entry.generation, &self.file.generation)
            || entry.path != self.file.path
        {
            return None;
        }
        // A load alone can observe an earlier true while another reader
        // retains the Arc. Successful compare_exchange is an RMW, which
        // reads the preceding modification in the atomic's modification
        // order. Once the writer stores false, no successful claim can
        // follow it: publication cannot turn visible on again. A claim
        // preceding the close may finish with its own charged Arc.
        if entry.visible.compare_exchange(true, true, Acquire, Relaxed).is_err() {
            return None;
        }
        Some(Stored { source: StoredSource::Pending(entry) })
    }

    /// Reads and checks the record at `loc`, through this thread's own
    /// handle on the data file and reusable scratch buffer.
    fn read(&self, store: &Store, loc: Loc) -> Result<Stored, Unread> {
        let need = loc.record_len() as usize;
        let (mut record, read) = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = std::mem::take(&mut reader.scratch);
            let Some(file) = reader.file_for(&store.data) else {
                reader.return_scratch(record);
                return (Vec::new(), None);
            };
            if record.len() < need {
                record.resize(need, 0);
            }
            let ok = super::io_tally::measure(super::io_tally::Kind::StoreRecord, |tally| {
                read_all_at_with(&mut record[..need], loc.offset, |buf, at| {
                    tally.read(buf, |buf| file.seek_read(buf, at))
                })
            }).is_ok();
            (record, Some(ok))
        });
        let Some(read) = read else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let slice = &record[..need];
        let ok = read
            && slice[..4] == RECORD_MAGIC.to_le_bytes()
            && slice[4..8] == loc.path_len.to_le_bytes()
            && slice[8..RECORD_HEAD] == self.key.0
            && slice[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && zlib_rs::crc32::crc32(0, &slice[start..]) == loc.crc;
        if ok {
            Ok(Stored { source: StoredSource::Record { bytes: record, start, end: need } })
        } else {
            READER.with(|cell| cell.borrow_mut().return_scratch(std::mem::take(&mut record)));
            Err(Unread::Bad)
        }
    }

    /// A copy of `bytes` for the writer, if its queue has room for them.
    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !WRITING.load(Acquire) || STATE.load(Acquire) == FAILED {
            return None;
        }
        if FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        self.keep_in(STORE.get()?, bytes, <[u8]>::to_vec)
    }

    fn keep_in(&self, store: &Store, bytes: &[u8], copy: impl FnOnce(&[u8]) -> Vec<u8>) -> Option<Kept> {
        let n = bytes.len() as u64;
        let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.keys.len() >= QUEUE_KEYS || n > QUEUE_BYTES - pending.bytes {
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        match pending.keys.entry(self.key) {
            std::collections::hash_map::Entry::Occupied(_) => {
                DUPLICATES.fetch_add(1, Relaxed);
                return None;
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Weak::new());
            }
        }
        pending.bytes += n;
        drop(pending);

        // Arm Drop before either allocation. No pending lock across the
        // index lookup, payload copy or enqueue.
        let reservation = Reservation {
            key: self.key,
            pending: Arc::clone(&store.pending),
            reserved: n,
        };
        // A write may have finished between the miss and this reservation.
        // The writer still checks for records loaded during startup.
        if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&self.key) {
            DUPLICATES.fetch_add(1, Relaxed);
            return None;
        }
        let entry = Entry { key: self.key, path: self.file.path.clone(), bytes: copy(bytes) };
        Some(Kept {
            entry: Arc::new(PendingPayload {
                entry,
                generation: Arc::clone(&self.file.generation),
                visible: AtomicBool::new(false),
                _reservation: reservation,
            }),
        })
    }

    /// The check's result: the stored bytes against a decode of the same
    /// request (`None`: the decode failed). The first mismatches are said.
    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

/// The store's line of the diagnostics report.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let state = match STATE.load(Acquire) {
        OFF => "off",
        LOADING => "being read",
        READY if FULL.load(Relaxed) => "full",
        READY if !WRITING.load(Acquire) => "on, not writing",
        READY => "on",
        _ => "failed",
    };
    let mb = |b: u64| b as f64 / 1e6;
    tracing::debug!(
        "dstorage store ({state}): decoded requests served {} ({:.1} MB), not found {}, bad entries {}, \
         not looked up: memory source {}, store not read yet {}, file not known {}; stored {} ({:.1} MB), \
         pending or already stored {}, not stored: writer's queue full {}, over the cap {}; in the store {} entries, \
         {:.2} GB; checked {}, different {}",
        take(&HITS),
        mb(take(&HIT_BYTES)),
        take(&MISSES),
        take(&BAD),
        take(&MEMORY),
        take(&UNREADY),
        take(&UNKNOWN_FILE),
        take(&STORED),
        mb(take(&STORED_BYTES)),
        take(&DUPLICATES),
        take(&DROPPED),
        take(&OVER_CAP),
        ENTRIES.load(Relaxed),
        DATA_END.load(Relaxed) as f64 / 1e9,
        take(&CHECKED),
        take(&DIFFERENT),
    );
    let pending = take(&PENDING_HITS);
    let bytes = take(&PENDING_HIT_BYTES);
    if pending != 0 {
        tracing::debug!(pending, mb = mb(bytes), "dstorage store: decoded results served from pending writer payloads");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn record_read_tally_preserves_partial_bytes_on_eof() {
        let mut tally = super::super::io_tally::ReadTally::default();
        let mut output = [0; 8];
        let mut calls = Vec::new();
        let result = read_all_at_with(&mut output, 100, |buf, at| {
            calls.push(at);
            tally.read(buf, |out| match calls.len() {
                1 => {
                    out[..2].copy_from_slice(b"bc");
                    Ok(2)
                }
                _ => Ok(0),
            })
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(calls, [100, 102]);
        assert_eq!(tally.counts(), (2, 2));
        assert_eq!(&output[..2], b"bc");
    }

    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_store_leaves_its_drive_keep_free() {
        // 12 GB free with 3 GB stored: 2 GB more may go, the rest stays free.
        let mut room = Room::new();
        assert!(room.allows(3 * GB, GB, || Some(12 * GB)));
        assert!(room.allows(3 * GB + (64 << 20), 128 << 20, || unreachable!("looked again too soon")));
        let mut room = Room::new();
        assert!(!room.allows(3 * GB, 2 * GB + 1, || Some(12 * GB)));
        // Already short of KEEP_FREE: nothing more.
        let mut room = Room::new();
        assert!(!room.allows(0, 1, || Some(KEEP_FREE - 1)));
    }

    #[test]
    fn free_space_is_looked_at_again_after_look_every() {
        let mut room = Room::new();
        let mut looks = 0;
        let mut free = |gb: u64| {
            looks += 1;
            Some(gb * GB)
        };
        assert!(room.allows(0, 1 << 20, || free(100)));
        // Within LOOK_EVERY of the last look: the limit then still holds.
        assert!(room.allows(LOOK_EVERY - (1 << 20), 1 << 20, || free(0)));
        // Past it: the drive has filled up from elsewhere since.
        assert!(!room.allows(LOOK_EVERY, 1 << 20, || free(KEEP_FREE / GB)));
        assert_eq!(looks, 2);
    }

    #[test]
    fn a_drive_whose_free_space_is_unknown_takes_nothing_more() {
        let mut room = Room::new();
        assert!(!room.allows(5 * GB, 1, || None));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "larp-dstorage-store-{label}-{}-{stamp}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut()
                    && reader.open.as_ref().is_some_and(|(p, _)| p.starts_with(&self.0))
                {
                    reader.open = None;
                }
            });
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_file(path: &str) -> FileId {
        let lower: Box<str> = path.to_lowercase().into();
        FileId {
            path_hash: fnv(lower.as_bytes()),
            path: lower,
            size: 123_456,
            time: 789_012,
            generation: Arc::new(()),
        }
    }

    fn fake_request(options: u64, offset: u64, len: u32) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn fake_key(file: &FileId, offset: u64, len: u32) -> Key {
        Key::of(file, &fake_request(BCPACK, offset, len))
    }

    fn make_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_key(file, offset, payload.len() as u32);
        Entry {
            key,
            path: file.path.clone(),
            bytes: payload,
        }
    }

    #[test]
    fn zlib_alone_bcpack_and_both_are_stored_a_plain_copy_is_not() {
        assert!(decodes(ZLIB, true));
        assert!(!decodes(ZLIB, false));
        assert!(decodes(BCPACK, false));
        assert!(decodes(ZLIB | BCPACK, false));
        assert!(decodes(BCPACK, true));
        assert!(decodes(ZLIB | BCPACK, true));
        assert!(!decodes(0, true));
        assert!(!decodes(MEMORY_SOURCE, true));
    }

    /// The whole gate, not only `decodes`: a zlib-only request from a known
    /// file is wanted while the store is open, under a key of its own.
    #[test]
    fn a_zlib_only_request_from_a_known_file_is_wanted() {
        let file = fake_file(r"C:\game\a.rpf");
        let zlib = fake_request(ZLIB, 4096, 8192);
        assert!(wanted_in(READY, &zlib, Some(&file), false).is_none());
        let bcpack = fake_request(BCPACK | ZLIB, 4096, 8192);
        assert!(wanted_in(READY, &bcpack, Some(&file), false).is_some());
        for state in [LOADING, READY] {
            let w = wanted_in(state, &zlib, Some(&file), true).expect("zlib alone is wanted");
            assert!(w.key == Key::of(&file, &zlib));
            assert!(w.key != fake_key(&file, 4096, 8192), "BCPack keys apart");
        }
        assert!(wanted_in(READY, &fake_request(BCPACK | ZLIB, 0, 64), Some(&file), true).is_some());
        assert!(wanted_in(READY, &fake_request(0, 0, 64), Some(&file), true).is_none());
        let from_memory = fake_request(ZLIB | MEMORY_SOURCE, 0, 64);
        assert!(wanted_in(READY, &from_memory, Some(&file), true).is_none());
        assert!(wanted_in(READY, &zlib, None, true).is_none());
        assert!(wanted_in(FAILED, &zlib, Some(&file), true).is_none());
        assert!(wanted_in(OFF, &zlib, Some(&file), true).is_none());
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }

    #[test]
    fn reopening_a_torn_index_batch_keeps_only_complete_records() {
        let dir = TempDir::new("index-batch-torn");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        let a = make_entry(&file, 0x1000, vec![1; 16]);
        let b = make_entry(&file, 0x2000, vec![2; 32]);
        let mut scratch = Vec::new();
        let mut batch = IndexBatch::default();
        for entry in [&a, &b] {
            assert!(matches!(
                stage_entry(&store, &mut files, entry, &mut scratch, &mut batch)
                    .expect("write data records"),
                WriteOutcome::Stored
            ));
        }
        let first_data_end = batch.pending[0].1.record_len() + batch.pending[0].1.offset;
        let first_index_end = files.index_end + INDEX_RECORD as u64;
        write_all_at(&files.index, &batch.records[..INDEX_RECORD + 1], files.index_end)
            .expect("leave a complete index record plus a torn suffix");
        assert!(store.index.read().unwrap().is_empty());
        drop(files);

        let reopened = Store::new(&dir.0, 64 << 20);
        let files = load(&reopened, &dir.0).expect("reload valid index prefix");
        assert_eq!(files.index_end, first_index_end);
        assert_eq!(files.data_end, first_data_end);
        let first = Wanted { key: a.key, file: &file };
        let second = Wanted { key: b.key, file: &file };
        assert_eq!(first.get_from(&reopened, false).expect("first remains readable").bytes(), &a.bytes);
        assert!(second.get_from(&reopened, false).is_none());
    }

    #[test]
    fn index_batch_is_invisible_until_published_and_reloads_both_entries() {
        let dir = TempDir::new("index-batch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        let a = make_entry(&file, 0x1000, vec![1; 16]);
        let b = make_entry(&file, 0x2000, vec![2; WRITE_MERGE_MAX + 1]);
        let mut scratch = Vec::new();
        let mut batch = IndexBatch::default();
        let start = files.index_end;

        assert!(matches!(stage_entry(&store, &mut files, &a, &mut scratch, &mut batch).unwrap(), WriteOutcome::Stored));
        assert!(matches!(stage_entry(&store, &mut files, &a, &mut scratch, &mut batch).unwrap(), WriteOutcome::Duplicate));
        assert!(matches!(stage_entry(&store, &mut files, &b, &mut scratch, &mut batch).unwrap(), WriteOutcome::Stored));
        assert_eq!(files.index_end, start);
        assert!(store.index.read().unwrap().is_empty());

        batch.publish(&store, &mut files).expect("publish both entries");
        assert_eq!(files.index_end, start + 2 * INDEX_RECORD as u64);
        assert_eq!(store.index.read().unwrap().len(), 2);
        drop(files);
        let reopened = Store::new(&dir.0, 64 << 20);
        let _files = load(&reopened, &dir.0).expect("reload index");
        assert_eq!(reopened.index.read().unwrap().len(), 2);
        for entry in [&a, &b] {
            let wanted = Wanted { key: entry.key, file: &file };
            assert_eq!(wanted.get_from(&reopened, false).expect("reloaded bytes").bytes(), &entry.bytes);
        }
    }

    #[test]
    fn roundtrip_write_reload_and_read_small_and_large_entries() {
        let dir = TempDir::new("roundtrip");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\textures.rpf");

        let small: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..(WRITE_MERGE_MAX + 8192))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();

        let e_small = make_entry(&file, 0x1000, small.clone());
        let e_large = make_entry(&file, 0x2000, large.clone());
        let mut write_buf = Vec::new();
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("write small"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("dup small"),
            WriteOutcome::Duplicate
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_large, &mut write_buf).expect("write large"),
            WriteOutcome::Stored
        ));

        let w_small = Wanted { key: e_small.key, file: &file };
        let w_large = Wanted { key: e_large.key, file: &file };
        assert_eq!(w_small.get_from(&store, false).expect("hit small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&store, false).expect("hit large").bytes(), large.as_slice());

        // Append torn trailing bytes to both files and verify reload truncates cleanly.
        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        let expected_index_end = files.index_end;
        let expected_data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded_files.index_end, expected_index_end);
        assert_eq!(reloaded_files.data_end, expected_data_end);
        assert_eq!(w_small.get_from(&reloaded, false).expect("reloaded small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&reloaded, false).expect("reloaded large").bytes(), large.as_slice());
    }

    /// The opt-in index holds at most `max_entries`, however much room
    /// the data cap leaves: past it nothing more is stored, and a store with more
    /// (written without the limit) loads only that many into memory.
    #[test]
    fn staged_entries_fill_the_cap_before_publication() {
        let dir = TempDir::new("batch-entry-limit");
        let file = fake_file("ordinary-cache.bin");
        let entries: Vec<_> = (0..3)
            .map(|i| make_entry(&file, 4096 * (i + 1), vec![i as u8; 64]))
            .collect();
        let mut store = Store::new(&dir.0, u64::MAX);
        store.max_entries = Some(2);
        let mut files = load(&store, &dir.0).unwrap();
        let mut batch = IndexBatch::default();
        let mut buf = Vec::new();
        for entry in &entries[..2] {
            assert!(matches!(stage_entry(&store, &mut files, entry, &mut buf, &mut batch), Ok(WriteOutcome::Stored)));
        }
        let ends = (files.data_end, files.index_end);
        assert!(matches!(stage_entry(&store, &mut files, &entries[0], &mut buf, &mut batch), Ok(WriteOutcome::Duplicate)));
        assert!(matches!(stage_entry(&store, &mut files, &entries[2], &mut buf, &mut batch), Ok(WriteOutcome::OverCap)));
        assert_eq!((files.data_end, files.index_end), ends);
        assert_eq!(files.data.metadata().unwrap().len(), ends.0);
        assert_eq!(files.index.metadata().unwrap().len(), ends.1);
        assert!(store.index.read().unwrap().is_empty());
        batch.publish(&store, &mut files).unwrap();
        assert_eq!(files.index_end, ends.1 + (2 * INDEX_RECORD) as u64);
        assert!(matches!(stage_entry(&store, &mut files, &entries[0], &mut buf, &mut batch), Ok(WriteOutcome::Duplicate)));
        drop(files);

        let mut reopened = Store::new(&dir.0, u64::MAX);
        reopened.max_entries = Some(2);
        let mut files = load(&reopened, &dir.0).unwrap();
        let index = reopened.index.read().unwrap();
        assert_eq!(index.len(), 2);
        assert!(entries[..2].iter().all(|e| index.contains_key(&e.key)));
        assert!(!index.contains_key(&entries[2].key));
        drop(index);

        // A cursor whose next end cannot fit in u64 must fail before trying IO.
        reopened.max_entries = Some(3);
        let actual_size = files.data.metadata().unwrap().len();
        files.data_end = u64::MAX - 1;
        assert!(matches!(stage_entry(&reopened, &mut files, &entries[2], &mut buf, &mut batch), Ok(WriteOutcome::OverCap)));
        assert_eq!(files.data_end, u64::MAX - 1);
        assert_eq!(files.data.metadata().unwrap().len(), actual_size);
        assert!(batch.pending.is_empty());
    }

    #[test]
    fn a_tombstone_at_the_allocation_limit_refuses_before_writing() {
        // Same KeyHasher/request shape as the reviewed 917,504-key
        // reproducer, one lower-sized full load-factor table for fast CI.
        const LIMIT: usize = 896;
        let dir = TempDir::new("index-tombstone");
        let mut store = Store::new(&dir.0, u64::MAX);
        store.max_entries = Some(LIMIT);
        let mut files = load(&store, &dir.0).unwrap();
        let mut file = fake_file("ordinary-cache.bin");
        file.path_hash = 1;
        file.size = 1 << 34;
        file.time = 23;
        let key = |i: usize| {
            let mut r = fake_request(ZLIB, i as u64 * 1024, 4096);
            r.source_size = 1024;
            r.intermediate_size = 4096;
            Key::of(&file, &r)
        };
        // Exercise actual reserve/high-water path, then synthesize the full
        // index without writing hundreds of individual records.
        assert!(reserve_index_room(&store, LIMIT, LIMIT-1).unwrap());
        assert!(store.index_at_limit.load(Relaxed));
        {
            let mut index = store.index.write().unwrap();
            assert_eq!(index.capacity(), LIMIT);
            for i in 0..LIMIT {
                index.insert(key(i), Loc { offset: HEADER, path_len: 1, len: 1, crc: 0 });
            }
            assert_eq!(index.len(), LIMIT);
            index.remove(&key(0)).expect("reviewed tombstone");
            assert_eq!((index.len(),index.capacity()), (LIMIT-1,LIMIT-1));
        }
        let entry = Entry {key:key(LIMIT),path:file.path.clone(),bytes:vec![0;64]};
        let ends=(files.data_end,files.index_end);
        let mut batch=IndexBatch::default();
        assert!(matches!(stage_entry(&store,&mut files,&entry,&mut Vec::new(),&mut batch), Ok(WriteOutcome::OverCap)));
        assert_eq!((files.data_end,files.index_end),ends);
        assert_eq!((files.data.metadata().unwrap().len(),files.index.metadata().unwrap().len()),ends);
        assert!(batch.pending.is_empty());
        let index=store.index.read().unwrap();
        assert_eq!((index.len(),index.capacity()),(LIMIT-1,LIMIT-1));
        assert!(!index.contains_key(&entry.key));
    }

    #[test]
    fn disabled_zlib_records_do_not_fill_the_live_index_after_reopen() {
        let dir = TempDir::new("batch-zlib-opt-out");
        let file = fake_file("ordinary-cache.bin");
        let mut zlib = make_entry(&file, 4096, vec![1; 64]);
        zlib.key = Key::of(&file, &fake_request(ZLIB, 4096, 64));
        let bcpack = make_entry(&file, 8192, vec![2; 64]);
        let mut tail = make_entry(&file, 12288, vec![3; 64]);
        tail.key = Key::of(&file, &fake_request(ZLIB, 12288, 64));
        let second_bcpack = make_entry(&file, 16384, vec![4;64]);
        // Simulate a historical experimental cache written without the cap.
        let mut store = Store::new(&dir.0, 64 << 20);
        store.zlib_only = true;
        let mut files = load(&store, &dir.0).unwrap();
        let mut buf = Vec::new();
        let mut batch = IndexBatch::default();
        for entry in [&zlib, &bcpack, &tail, &second_bcpack] {
            assert!(matches!(stage_entry(&store, &mut files, entry, &mut buf, &mut batch), Ok(WriteOutcome::Stored)));
        }
        batch.publish(&store, &mut files).unwrap();
        let ends = (files.data_end, files.index_end);
        drop(files);

        let disabled = Store::new(&dir.0, 64 << 20);
        // The default path does not inherit even a tiny experimental cap.
        let files = load(&disabled, &dir.0).unwrap();
        assert_eq!((files.data_end, files.index_end), ends);
        assert!(disabled.max_entries.is_none());
        assert_eq!(disabled.index.read().unwrap().len(), 2);
        assert!(disabled.index.read().unwrap().contains_key(&bcpack.key));
        assert!(disabled.index.read().unwrap().contains_key(&second_bcpack.key));
        assert!(!disabled.index.read().unwrap().contains_key(&zlib.key));
        drop(files);

        let mut enabled = Store::new(&dir.0, 64 << 20);
        enabled.zlib_only = true;
        enabled.max_entries = Some(2);
        let files = load(&enabled, &dir.0).unwrap();
        assert_eq!((files.data_end, files.index_end), ends);
        assert_eq!(enabled.index.read().unwrap().len(), 2);
        assert!(enabled.index.read().unwrap().contains_key(&zlib.key));
        assert!(!enabled.index.read().unwrap().contains_key(&second_bcpack.key));
    }

    #[test]
    fn index_entries_are_limited_apart_from_the_data_cap() {
        // What `MAX_ENTRIES`' memory bound counts an entry as.
        assert_eq!(std::mem::size_of::<(Key, Loc)>(), 72);

        let dir = TempDir::new("entry-limit");
        let file = fake_file("G:\\data\\small.rpf");
        let entries: Vec<Entry> = (0..5u64)
            .map(|i| make_entry(&file, 0x1000 * (i + 1), vec![i as u8; 64]))
            .collect();
        let mut write_buf = Vec::new();

        // Written without a limit (as before it), then limited to 3.
        let unlimited = Store::new(&dir.0, 64 << 20);
        let mut files = load(&unlimited, &dir.0).expect("load new store");
        for e in &entries {
            assert!(matches!(
                append_entry(&unlimited, &mut files, e, &mut write_buf).expect("write"),
                WriteOutcome::Stored
            ));
        }
        // A bad read drops a key. A successful retry appends a newer record for it.
        unlimited.index.write().unwrap().remove(&entries[0].key);
        let repair_offset = files.data_end;
        assert!(matches!(
            append_entry(&unlimited, &mut files, &entries[0], &mut write_buf).expect("repair"),
            WriteOutcome::Stored
        ));
        let data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let mut limited = Store::new(&dir.0, 64 << 20);
        limited.max_entries = Some(3);
        let mut files = load(&limited, &dir.0).expect("reload limited");
        {
            let index = limited.index.read().unwrap();
            assert_eq!(index.len(), 3, "only the limit is held in memory");
            assert_eq!(index[&entries[0].key].offset, repair_offset, "the latest repair wins");
            let initial = IndexMap::with_capacity_and_hasher(limited.max_entries.unwrap(), Default::default());
            assert_eq!(index.capacity(), initial.capacity(), "a repair must not grow a full index");
        }
        assert_eq!(
            files.data_end, data_end,
            "records past the limit are kept on disk, not overwritten"
        );
        let held = Wanted {
            key: entries[0].key,
            file: &file,
        };
        assert_eq!(
            held.get_from(&limited, false).expect("a held entry").bytes(),
            &[0u8; 64][..]
        );

        let more = make_entry(&file, 0x9000, vec![9; 64]);
        assert!(matches!(
            append_entry(&limited, &mut files, &more, &mut write_buf).expect("over the limit"),
            WriteOutcome::OverCap
        ));
        assert!(matches!(
            append_entry(&limited, &mut files, &entries[1], &mut write_buf).expect("a held key"),
            WriteOutcome::Duplicate
        ));
        assert_eq!(files.data_end, data_end, "nothing written past the limit");

        // A fresh store with room under the data cap still stops at the limit.
        let dir = TempDir::new("entry-limit-fresh");
        let mut fresh = Store::new(&dir.0, 64 << 20);
        fresh.max_entries = Some(2);
        let mut files = load(&fresh, &dir.0).expect("load fresh");
        let outcomes: Vec<bool> = entries
            .iter()
            .map(|e| {
                matches!(
                    append_entry(&fresh, &mut files, e, &mut write_buf).expect("write"),
                    WriteOutcome::Stored
                )
            })
            .collect();
        assert_eq!(outcomes, [true, true, false, false, false]);
        assert_eq!(fresh.index.read().unwrap().len(), 2);
    }

    #[test]
    fn reader_scratch_buffer_reused_and_outlier_not_retained() {
        let dir = TempDir::new("scratch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\mips.rpf");

        let normal = vec![0x5Au8; 256 << 10];
        let outlier = vec![0xA5u8; SCRATCH_RETAIN_CAP + 4096];
        let e_normal = make_entry(&file, 0x100, normal.clone());
        let e_outlier = make_entry(&file, 0x200, outlier.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_normal, &mut write_buf).expect("write normal");
        append_entry(&store, &mut files, &e_outlier, &mut write_buf).expect("write outlier");

        READER.with(|c| c.borrow_mut().scratch.clear());
        READER.with(|c| c.borrow_mut().scratch.shrink_to_fit());

        let w_normal = Wanted { key: e_normal.key, file: &file };
        let first_ptr = {
            let s = w_normal.get_from(&store, false).expect("first read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.bytes().as_ptr() as usize
        };
        let second_ptr = {
            let s = w_normal.get_from(&store, false).expect("second read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.bytes().as_ptr() as usize
        };
        assert_eq!(first_ptr, second_ptr, "steady-state cache hits must reuse the scratch buffer");

        let w_outlier = Wanted { key: e_outlier.key, file: &file };
        {
            let s = w_outlier.get_from(&store, false).expect("outlier read");
            assert_eq!(s.bytes(), outlier.as_slice());
            assert!(matches!(&s.source, StoredSource::Record { bytes, .. } if bytes.capacity() > SCRATCH_RETAIN_CAP));
        }
        let retained_cap = READER.with(|c| c.borrow().scratch.capacity());
        assert!(
            retained_cap <= SCRATCH_RETAIN_CAP,
            "oversized buffer ({retained_cap}) must not be retained in TLS"
        );
    }

    #[test]
    fn reader_recovers_after_transient_open_failure() {
        let dir = TempDir::new("recover");
        let store = Store::new(&dir.0, 16 << 20);
        let file = fake_file("G:\\data\\transient.rpf");
        let payload = vec![0x33u8; 4096];
        let entry = make_entry(&file, 0x400, payload.clone());
        let wanted = Wanted { key: entry.key, file: &file };

        // Before `data.bin` exists, `read` returns `NoReader` without permanently
        // poisoning the thread-local reader handle.
        let dummy_loc = Loc {
            offset: HEADER,
            path_len: file.path.len() as u32,
            len: payload.len() as u32,
            crc: zlib_rs::crc32::crc32(0, &payload),
        };
        assert!(matches!(wanted.read(&store, dummy_loc), Err(Unread::NoReader)));

        // Once the store is created, the same thread immediately succeeds.
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        let stored = wanted.get_from(&store, false).expect("reader must recover and hit");
        assert_eq!(stored.bytes(), payload.as_slice());
    }

    #[test]
    fn corrupt_record_evicted_without_affecting_other_keys() {
        let dir = TempDir::new("corrupt");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\crc.rpf");

        let a = vec![0x11u8; 1024];
        let b = vec![0x22u8; 1024];
        let e_a = make_entry(&file, 0x10, a);
        let e_b = make_entry(&file, 0x20, b.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut write_buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut write_buf).expect("write b");

        // Flip one byte inside `a`'s payload.
        let loc_a = store.index.read().unwrap()[&e_a.key];
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store, false).is_none());
        assert!(!store.index.read().unwrap().contains_key(&e_a.key));
        assert_eq!(w_b.get_from(&store, false).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn record_len_sums_in_u64_so_corrupt_lengths_cannot_wrap_the_bounds_check() {
        // A corrupt index record with valid own-CRC but u32::MAX lengths.
        let loc = Loc {
            offset: HEADER,
            path_len: u32::MAX,
            len: u32::MAX,
            crc: 0,
        };
        // The pre-fix sum in usize wrapped on 32-bit (56 + u32::MAX + u32::MAX
        // is 54 mod 2^32), making `offset + record_len()` fit inside a small
        // data file.
        assert_eq!(loc.record_len(), RECORD_HEAD as u64 + 2 * u64::from(u32::MAX));
        assert!(loc.offset.saturating_add(loc.record_len()) > 1024);

        // End to end: load() must reject the record regardless of pointer width.
        let dir = TempDir::new("record-len-u64");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\wrap.rpf");
        let payload = vec![0x7Eu8; 256];
        let entry = make_entry(&file, 0x100, payload.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        // Rewrite the single index record with the corrupt lengths, keeping a
        // valid own-CRC over record[..INDEX_RECORD - 4].
        let mut record = vec![0u8; INDEX_RECORD];
        read_all_at(&OpenOptions::new().read(true).open(dir.0.join("index.bin")).expect("open index"), &mut record, HEADER).expect("read record");
        record[KEY + 8..KEY + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        record[KEY + 12..KEY + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
        record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());
        write_all_at(&OpenOptions::new().write(true).open(dir.0.join("index.bin")).expect("open index"), &record, HEADER).expect("write record");

        let reloaded = Store::new(&dir.0, 16 << 20);
        let files = load(&reloaded, &dir.0).expect("reload store");
        // The corrupt record is rejected: the index holds no entry at all.
        assert!(reloaded.index.read().unwrap().is_empty());
        // The only record was rejected, so the data was cut back to the
        // header: a wrapped `data_end` would have left bytes past it.
        assert_eq!(files.data_end, HEADER);
    }

    #[test]
    fn streaming_index_load_spans_multiple_chunks() {
        let dir = TempDir::new("chunks");
        let count = INDEX_CHUNK_RECORDS + 37;
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\many.rpf");
        let mut write_buf = Vec::new();
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let payload = vec![(i & 0xff) as u8; 64];
            let entry = make_entry(&file, (i as u64) * 64, payload);
            keys.push(entry.key);
            append_entry(&store, &mut files, &entry, &mut write_buf).expect("write");
        }
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded.index.read().unwrap().len(), count);
        for &idx in &[0, INDEX_CHUNK_RECORDS - 1, INDEX_CHUNK_RECORDS, count - 1] {
            let w = Wanted { key: keys[idx], file: &file };
            let got = w.get_from(&reloaded, false).expect("entry present");
            assert_eq!(got.bytes(), vec![(idx & 0xff) as u8; 64].as_slice());
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_read_and_write_throughput() {
        use std::time::Instant;

        let dir = TempDir::new("bench");
        let store = Store::new(&dir.0, 256 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\bench.rpf");

        // 1. Read benchmark: 512 KiB entry, 1,000 hits (512 MiB total).
        let payload_len = 512 << 10;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let entry = make_entry(&file, 0x1000, payload);
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("seed");
        let loc = store.index.read().unwrap()[&entry.key];
        let wanted = Wanted { key: entry.key, file: &file };
        let iters = 1000usize;

        // Baseline read (old implementation: fresh `vec![0u8; need]` every hit).
        let reader_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&store.data)
            .expect("open data");
        let start = RECORD_HEAD + loc.path_len as usize;
        let need = loc.record_len() as usize;
        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            let mut record = vec![0u8; need];
            read_all_at(&reader_file, &mut record, loc.offset).unwrap();
            assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
            sink = sink.wrapping_add(u64::from(record[start]));
        }
        let old_read = t0.elapsed();

        // Optimized read (reused thread-local scratch buffer).
        let _ = wanted.get_from(&store, false).expect("warmup");
        let t1 = Instant::now();
        for _ in 0..iters {
            let s = wanted.get_from(&store, false).expect("hit");
            sink = sink.wrapping_add(u64::from(s.bytes()[0]));
        }
        let new_read = t1.elapsed();

        // 1b. Concurrent read benchmark: 8 worker threads x 250 hits x 512 KiB (1000 MiB total).
        let threads = 8usize;
        let per_thread = 250usize;
        let t_mt_old = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let f = OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&store.data)
                        .expect("open data");
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let mut record = vec![0u8; need];
                        read_all_at(&f, &mut record, loc.offset).unwrap();
                        assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
                        local = local.wrapping_add(u64::from(record[start]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let old_mt_read = t_mt_old.elapsed();

        let t_mt_new = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let w = Wanted { key: entry.key, file: &file };
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let st = w.get_from(&store, false).expect("hit");
                        local = local.wrapping_add(u64::from(st.bytes()[0]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let new_mt_read = t_mt_new.elapsed();

        // 2. Fair write benchmark (including index insert in both): 500 x 64 KiB + 1000 x 4 KiB.
        let run_write_bench = |label: &str, count: usize, bytes_len: usize| {
            let chunk = vec![0x42u8; bytes_len];
            let dir_old = TempDir::new(&format!("bench-old-{label}"));
            let store_old = Store::new(&dir_old.0, 256 << 20);
            let mut files_old = load(&store_old, &dir_old.0).expect("load old");
            let mut old_index: HashMap<u64, Loc> = HashMap::new();
            let t2 = Instant::now();
            for i in 0..count {
                let key = fake_key(&file, (i as u64 + 1) * 0x10000, chunk.len() as u32);
                let h = fnv(&key.0);
                let loc = Loc {
                    offset: files_old.data_end,
                    path_len: file.path.len() as u32,
                    len: chunk.len() as u32,
                    crc: zlib_rs::crc32::crc32(0, &chunk),
                };
                let mut head = Vec::with_capacity(RECORD_HEAD + file.path.len());
                head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                head.extend_from_slice(&loc.path_len.to_le_bytes());
                head.extend_from_slice(&key.0);
                head.extend_from_slice(file.path.as_bytes());
                let mut rec = Vec::with_capacity(INDEX_RECORD);
                rec.extend_from_slice(&key.0);
                rec.extend_from_slice(&loc.offset.to_le_bytes());
                for w in [loc.path_len, loc.len, loc.crc] {
                    rec.extend_from_slice(&w.to_le_bytes());
                }
                rec.extend_from_slice(&zlib_rs::crc32::crc32(0, &rec).to_le_bytes());
                write_all_at(&files_old.data, &head, loc.offset).unwrap();
                write_all_at(&files_old.data, &chunk, loc.offset + head.len() as u64).unwrap();
                write_all_at(&files_old.index, &rec, files_old.index_end).unwrap();
                files_old.data_end += loc.record_len();
                files_old.index_end += INDEX_RECORD as u64;
                old_index.insert(h, loc);
            }
            let old_write = t2.elapsed();

            let dir_new = TempDir::new(&format!("bench-new-{label}"));
            let store_new = Store::new(&dir_new.0, 256 << 20);
            let mut files_new = load(&store_new, &dir_new.0).expect("load new");
            let entries_new: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf = Vec::new();
            let t3 = Instant::now();
            for e in &entries_new {
                append_entry(&store_new, &mut files_new, e, &mut wbuf).unwrap();
            }
            let new_write = t3.elapsed();
            let mb = (count * bytes_len) as f64 / (1024.0 * 1024.0);
            eprintln!(
                "write {label} ({mb:.1} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
                old_write.as_secs_f64() * 1e3,
                mb / old_write.as_secs_f64(),
                new_write.as_secs_f64() * 1e3,
                mb / new_write.as_secs_f64(),
                old_write.as_secs_f64() / new_write.as_secs_f64(),
            );
        };

        let read_mb = (iters * payload_len) as f64 / (1024.0 * 1024.0);
        let mt_read_mb = (threads * per_thread * payload_len) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "sink={sink}\n\
             read 1T ({read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x\n\
             read 8T ({mt_read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
            old_read.as_secs_f64() * 1e3,
            read_mb / old_read.as_secs_f64(),
            new_read.as_secs_f64() * 1e3,
            read_mb / new_read.as_secs_f64(),
            old_read.as_secs_f64() / new_read.as_secs_f64(),
            old_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / old_mt_read.as_secs_f64(),
            new_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / new_mt_read.as_secs_f64(),
            old_mt_read.as_secs_f64() / new_mt_read.as_secs_f64(),
        );
        run_write_bench("4K", 1000, 4 << 10);
        run_write_bench("64K", 500, 64 << 10);
    }

    fn pending_entry(store: &Store, file: &FileId, offset: u64, bytes: &[u8]) -> Kept {
        let wanted = Wanted { key: fake_key(file, offset, bytes.len() as u32), file };
        wanted.keep_in(store, bytes, <[u8]>::to_vec).expect("new pending write")
    }

    fn assert_drained(store: &Store) {
        let pending = store.pending.lock().unwrap();
        assert!(pending.keys.is_empty());
        assert_eq!(pending.bytes, 0);
    }

    #[test]
    fn writer_is_woken_only_when_backlog_becomes_nonempty() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wakes = std::cell::Cell::new(0);
        let enqueue = |offset| {
            let entry = pending_entry(&store, &file, offset, b"bytes");
            enqueue_entry_with_wake(&store, &writing, entry, || {
                assert!(store.queue.try_lock().is_ok(), "notification outside queue lock");
                wakes.set(wakes.get() + 1);
            })
        };
        assert!(enqueue(0));
        assert_eq!(wakes.get(), 1);
        assert!(enqueue(1));
        assert_eq!(wakes.get(), 1);
        let first = store.queue.lock().unwrap().pop_front().unwrap();
        drop(first);
        assert!(enqueue(2));
        assert_eq!(wakes.get(), 1);
        let consumed = std::mem::take(&mut *store.queue.lock().unwrap());
        drop(consumed);
        assert!(enqueue(3));
        assert_eq!(wakes.get(), 2);
        stop_writing_with(&store, &writing);
        assert!(!enqueue(4));
        assert_eq!(wakes.get(), 2);
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn first_entry_wakes_an_actual_waiting_writer() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let (ready, waiting) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let consumer = scope.spawn(|| {
                let queue = store.queue.lock().unwrap();
                assert!(queue.is_empty());
                ready.send(()).unwrap();
                let (mut queue, time) = store.wake.wait_timeout_while(
                    queue, std::time::Duration::from_secs(10), |q| q.is_empty(),
                ).unwrap();
                assert!(!time.timed_out(), "writer did not observe the notification");
                let got = queue.pop_front().expect("empty-to-nonempty notification");
                drop(queue);
                drop(got);
            });
            waiting.recv().unwrap();
            assert!(enqueue_entry(&store, &writing, pending_entry(&store, &file, 0, b"one")));
            consumer.join().unwrap();
        });
        assert_drained(&store);
    }

    #[test]
    fn pending_write_copies_once_until_the_writer_drops_it() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let bytes = vec![0x5a; 512 << 10];
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        let mut copied = 0;
        let mut keep = || wanted.keep_in(&store, &bytes, |src| {
            copied += src.len();
            src.to_vec()
        });
        let first = keep().expect("first decode");
        assert!(keep().is_none(), "copy already reserved");
        assert!(enqueue_entry(&store, &writing, first));
        assert!(keep().is_none(), "already queued");
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        let in_flight = store.queue.lock().unwrap().pop_front().expect("queued write");
        assert!(keep().is_none(), "writer still owns it");
        assert_eq!(copied, bytes.len());
        assert_eq!(in_flight.entry.bytes, bytes);
        assert_eq!(store.pending.lock().unwrap().bytes, bytes.len() as u64);
        let other = pending_entry(&store, &file, 1, &bytes);
        drop(in_flight);
        assert!(wanted.keep_in(&store, &bytes, <[u8]>::to_vec).is_some());
        drop(other);
        assert_drained(&store);
    }

    #[test]
    fn zero_store_cap_never_publishes_pending_reuse() {
        let store = Store::new(Path::new(""), 0);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        // The existing writer admission/queue path is unchanged, but zero
        // explicitly disables new storage and must not expose a pending hit.
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
        assert!(wanted.get_from(&store, true).is_none());
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        stop_writing_with(&store, &writing);
        assert_drained(&store);
    }

    #[test]
    fn pending_reuse_obeys_zlib_opt_in_and_writer_index_admission() {
        let dir = TempDir::new("pending-zlib-authority");
        let mut store = Store::new(&dir.0, 64 << 20);
        store.zlib_only = true;
        store.max_entries = Some(0);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let request = fake_request(ZLIB, 0, 4);
        assert!(wanted_in(READY, &request, Some(&file), false).is_none());
        let wanted = wanted_in(READY, &request, Some(&file), true).unwrap();
        let data = b"data";
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, data, <[u8]>::to_vec).unwrap()));
        assert!(wanted.get_from(&store, false).is_none(), "transient result is not persistent");
        let read = wanted.get_from(&store, true).expect("same live opt-in zlib request");
        assert_eq!(read.bytes(), data);
        let writer = store.queue.lock().unwrap().pop_front().unwrap();
        let mut files = load(&store, &dir.0).unwrap();
        let out = stage_entry(&store, &mut files, &writer.entry, &mut Vec::new(), &mut IndexBatch::default()).unwrap();
        assert!(!matches!(out, WriteOutcome::Stored), "transient hit did not change disk admission");
        drop(writer);
        assert!(wanted.get_from(&store, true).is_none());
        assert_eq!(read.bytes(), data);
        drop(read);
        assert_drained(&store);
    }

    #[test]
    fn pending_read_shares_one_payload_only_during_writer_ownership() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let bytes = b"decoded";
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        let kept = wanted.keep_in(&store, bytes, <[u8]>::to_vec).unwrap();
        let pointer = kept.entry.bytes.as_ptr();
        // Destination not yet known to have succeeded: a reservation alone is not a hit.
        assert!(wanted.get_from(&store, true).is_none());
        assert!(enqueue_entry(&store, &writing, kept));
        let queued = wanted.get_from(&store, true).expect("queued hit");
        assert_eq!(queued.bytes(), bytes);
        assert_eq!(queued.bytes().as_ptr(), pointer, "no second payload allocation");
        assert!(wanted.get_from(&store, false).is_none(), "persistent record not published");
        let writer = store.queue.lock().unwrap().pop_front().unwrap();
        let reading = wanted.get_from(&store, true).expect("writer-owned hit");
        assert_eq!(reading.bytes().as_ptr(), pointer);
        drop(writer);
        // Existing readers may finish, but a new request must not keep an abandoned
        // or already-published transient result alive indefinitely.
        assert!(wanted.get_from(&store, true).is_none());
        assert_eq!(reading.bytes(), bytes);
        assert_eq!(store.pending.lock().unwrap().bytes, bytes.len() as u64);
        assert!(wanted.keep_in(&store, bytes, |_| panic!("still reserved")).is_none());
        drop(queued);
        assert_eq!(store.pending.lock().unwrap().bytes, bytes.len() as u64);
        drop(reading);
        assert_drained(&store);
    }

    #[test]
    fn pending_read_checks_live_generation_full_path_and_exact_request() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let reopened = fake_file("stream");
        let key = fake_key(&file, 42, 4);
        assert_eq!(key.0, fake_key(&reopened, 42, 4).0);
        let wanted = Wanted { key, file: &file };
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
        assert_eq!(wanted.get_from(&store, true).unwrap().bytes(), b"data");
        let wrong_generation = Wanted { key, file: &reopened };
        assert!(wrong_generation.get_from(&store, true).is_none());
        // Deliberate full-key hash collision, with all metadata and token equal.
        let mut other_path = fake_file("another");
        other_path.path_hash = file.path_hash;
        other_path.generation = Arc::clone(&file.generation);
        assert_eq!(key.0, fake_key(&other_path, 42, 4).0);
        assert!(Wanted { key, file: &other_path }.get_from(&store, true).is_none());
        for byte in [24, 32, 36, 40, 44] {
            let mut other = key;
            other.0[byte] ^= 1;
            assert!(Wanted { key: other, file: &file }.get_from(&store, true).is_none());
        }
        stop_writing_with(&store, &writing);
        assert_drained(&store);
    }

    #[test]
    fn pending_read_is_tied_to_a_read_only_file_open_not_a_reopen() {
        let dir = TempDir::new("pending-open");
        let path = dir.0.join("archive");
        std::fs::write(&path, b"source").unwrap();
        let open_read = || OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).unwrap();
        let open_write = || OpenOptions::new().write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path);
        let source = open_read();
        // This is the sharing mode of DirectStorage's open_file and ReOpenFile.
        assert!(open_write().is_err(), "a writer must not change this open archive");
        let file = FileId::of("archive", &source).unwrap();
        let store = Store::new(&dir.0, 64 << 20);
        let writing = AtomicBool::new(true);
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
        assert_eq!(wanted.get_from(&store, true).unwrap().bytes(), b"data");
        drop(source);
        drop(open_write().expect("writer can open after title's handle closes"));
        let new_source = open_read();
        let reopened = FileId::of("archive", &new_source).unwrap();
        let key = fake_key(&reopened, 0, 4);
        assert_eq!(key.0, wanted.key.0, "same unchanged file metadata");
        assert!(Wanted { key, file: &reopened }.get_from(&store, true).is_none());
        stop_writing_with(&store, &writing);
        assert_drained(&store);
    }

    #[test]
    fn pending_read_does_not_wait_for_reservation_or_writer_queue() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 1, 4), file: &file };
        let kept = wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap();
        // A contended publication may be skipped. It still queues the original write.
        let guard = store.pending.lock().unwrap();
        assert!(enqueue_entry(&store, &writing, kept));
        assert!(wanted.get_from(&store, true).is_none());
        drop(guard);
        assert!(wanted.get_from(&store, true).is_none());
        let next = Wanted { key: fake_key(&file, 2, 4), file: &file };
        assert!(enqueue_entry(&store, &writing, next.keep_in(&store, b"more", <[u8]>::to_vec).unwrap()));
        let guard = store.pending.lock().unwrap();
        assert!(next.get_from(&store, true).is_none(), "contended lookup falls back");
        drop(guard);
        let queue = store.queue.lock().unwrap();
        assert_eq!(next.get_from(&store, true).unwrap().bytes(), b"more");
        drop(queue);
        stop_writing_with(&store, &writing);
        assert_drained(&store);
    }

    #[test]
    fn pending_read_keeps_budget_across_publish_and_failed_writer_drain() {
        let dir = TempDir::new("pending-reader");
        let store = Store::new(&dir.0, 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
        let reader = wanted.get_from(&store, true).unwrap();
        let writer = store.queue.lock().unwrap().pop_front().unwrap();
        let mut files = load(&store, &dir.0).unwrap();
        append_entry(&store, &mut files, &writer.entry, &mut Vec::new()).unwrap();
        drop(writer);
        // A fully published disk hit is still preferred even while a prior reader lives.
        let disk = wanted.get_from(&store, true).unwrap();
        assert!(matches!(&disk.source, StoredSource::Record { .. }));
        assert_eq!(disk.bytes(), reader.bytes());
        assert_eq!(store.pending.lock().unwrap().bytes, 4);
        drop(reader);
        assert_drained(&store);

        let wanted = Wanted { key: fake_key(&file, 1, 4), file: &file };
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"more", <[u8]>::to_vec).unwrap()));
        let reader = wanted.get_from(&store, true).unwrap();
        stop_writing_with(&store, &writing);
        assert!(wanted.get_from(&store, true).is_none());
        assert_eq!(reader.bytes(), b"more");
        assert_eq!(store.pending.lock().unwrap().bytes, 4);
        drop(reader);
        assert_drained(&store);
    }

    #[test]
    fn pending_reader_on_another_thread_keeps_the_byte_limit_after_writer_exit() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        let other = Wanted { key: fake_key(&file, 1, 4), file: &file };
        // Represent other occupied reservations without allocating 256 MiB.
        store.pending.lock().unwrap().bytes = QUEUE_BYTES - 4;
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
        std::thread::scope(|scope| {
            let (entered, await_reader) = std::sync::mpsc::channel();
            let (done, await_writer) = std::sync::mpsc::channel();
            let wanted = &wanted;
            let store = &store;
            let reader = scope.spawn(move || {
                let read = wanted.get_from(store, true).expect("reader sees queued allocation");
                entered.send(()).unwrap();
                await_writer.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                assert_eq!(read.bytes(), b"data");
            });
            await_reader.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let writer = store.queue.lock().unwrap().pop_front().unwrap();
            drop(writer);
            assert!(wanted.get_from(&store, true).is_none());
            assert_eq!(store.pending.lock().unwrap().bytes, QUEUE_BYTES);
            assert!(other.keep_in(&store, b"next", |_| panic!("still charged")).is_none());
            done.send(()).unwrap();
            reader.join().unwrap();
        });
        assert_eq!(store.pending.lock().unwrap().bytes, QUEUE_BYTES - 4);
        drop(other.keep_in(&store, b"next", <[u8]>::to_vec).expect("capacity released by last reader"));
        store.pending.lock().unwrap().bytes = 0;
        assert_drained(&store);
    }

    #[test]
    fn pending_visibility_closes_when_reader_claims_race_writer_retirement() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        for _ in 0..64 {
            assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, b"data", <[u8]>::to_vec).unwrap()));
            let held = wanted.get_from(&store, true).unwrap();
            let writer = store.queue.lock().unwrap().pop_front().unwrap();
            std::thread::scope(|scope| {
                let (started, wait_reader) = std::sync::mpsc::channel();
                let (closed, wait_close) = std::sync::mpsc::channel();
                let wanted = &wanted;
                let store = &store;
                let reader = scope.spawn(move || {
                    started.send(()).unwrap();
                    let raced = wanted.get_pending(store);
                    // A claim concurrent with closing may succeed or miss, but
                    // a successful claim must retain the correct immutable bytes.
                    if let Some(read) = &raced {
                        assert_eq!(read.bytes(), b"data");
                    }
                    wait_close.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                    for _ in 0..16 {
                        assert!(wanted.get_pending(store).is_none());
                    }
                });
                wait_reader.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                drop(writer);
                closed.send(()).unwrap();
                reader.join().unwrap();
            });
            assert_eq!(held.bytes(), b"data");
            assert_eq!(store.pending.lock().unwrap().bytes, 4);
            drop(held);
            assert_drained(&store);
        }
    }

    /// cargo test --release -p larp-hle --lib pending_decode_reuse_cost -- --ignored --nocapture
    ///
    /// The actual BC1 regression stream from larp-formats, with the old
    /// persistent-index-only miss path reading and decoding the same file
    /// range. This measures a repeated pending request, not a title frame.
    #[test]
    #[ignore]
    fn pending_decode_reuse_cost() {
        use larp_formats::bcpack::{self, Tables};
        use std::{hint::black_box, time::Instant};

        let dir = TempDir::new("pending-bench");
        let store = Store::new(&dir.0, 64 << 20);
        let writing = AtomicBool::new(true);
        let hex = "101010101010101003030303030303030101204020204020010104100404100400000000000000000202051105051105101010100303030301010101010101010000000002020202";
        let packed: Vec<u8> = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2], 16).unwrap()).collect();
        let path = dir.0.join("packed.bin");
        std::fs::write(&path, &packed).unwrap();
        let source = std::fs::File::open(&path).unwrap();
        let file = FileId::of("packed.bin", &source).unwrap();
        let tables = Tables::builtin().unwrap();
        let mut decoded = [0; 8];
        bcpack::decode(1, &packed, &mut decoded, &tables).unwrap();
        assert_eq!(decoded, [0, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa]);
        let request = Request {
            options: 1 << 1, // BC1
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: 8,
            source: std::ptr::null(),
            offset: 0,
            source_size: packed.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let wanted = Wanted { key: Key::of(&file, &request), file: &file };
        assert!(enqueue_entry(&store, &writing, wanted.keep_in(&store, &decoded, <[u8]>::to_vec).unwrap()));

        let run = |reuse, count: usize| {
            let mut input = vec![0; packed.len()];
            let mut out = [0; 8];
            let mut read_decode = 0;
            let start = Instant::now();
            for _ in 0..count {
                if let Some(hit) = wanted.get_from(&store, reuse) {
                    out.copy_from_slice(black_box(hit.bytes()));
                } else {
                    read_all_at(&source, &mut input, 0).unwrap();
                    bcpack::decode(1, &input, &mut out, &tables).unwrap();
                    read_decode += 1;
                }
                black_box(&out);
            }
            assert_eq!(out, decoded);
            assert_eq!(read_decode, if reuse { 0 } else { count });
            start.elapsed().as_nanos() / count as u128
        };
        const N: usize = 10_000;
        run(false, 1000);
        run(true, 1000);
        let mut samples = [Vec::new(), Vec::new()];
        for i in 0..9 {
            for mode in [i % 2, 1 - i % 2] {
                samples[mode].push(run(mode == 1, N));
            }
        }
        for sample in &mut samples { sample.sort_unstable(); }
        eprintln!("Repeated pending BC1 ns/request (min/median/max): index-only {}/{}/{}; reuse {}/{}/{}; logical read/decode loops per {} queries: {} vs 0",
            samples[0][0], samples[0][4], samples[0][8], samples[1][0], samples[1][4], samples[1][8], N, N);
        let miss = Wanted { key: fake_key(&file, 1, 8), file: &file };
        let mut overhead = [Vec::new(), Vec::new()];
        for i in 0..9 {
            for mode in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                for _ in 0..100_000 {
                    assert!(black_box(miss.get_from(&store, mode == 1)).is_none());
                }
                overhead[mode].push(start.elapsed().as_nanos() / 100_000);
            }
        }
        for sample in &mut overhead { sample.sort_unstable(); }
        eprintln!("Unrelated index miss ns/request (min/median/max): index-only {}/{}/{}; with transient lookup {}/{}/{}",
            overhead[0][0], overhead[0][4], overhead[0][8], overhead[1][0], overhead[1][4], overhead[1][8]);
        stop_writing_with(&store, &writing);
        assert_drained(&store);
    }

    #[test]
    fn pending_write_racing_producers_enqueue_once_and_writer_unwind_drains_the_queue() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    if let Some(kept) = wanted.keep_in(&store, b"data", <[u8]>::to_vec) {
                        assert!(enqueue_entry(&store, &writing, kept));
                    }
                });
            }
        });
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        assert_eq!(store.pending.lock().unwrap().bytes, 4);
        let result = std::panic::catch_unwind(|| {
            let _writer = WriterGuard { store: &store, writing: &writing };
            panic!("injected writer failure");
        });
        assert!(result.is_err());
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn pending_write_releases_key_and_bytes_on_unwind_and_write_error() {
        let dir = TempDir::new("pending");
        let store = Store::new(&dir.0, 64 << 20);
        let file = fake_file("stream");
        let bytes = b"decoded";
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        let result = std::panic::catch_unwind(|| {
            wanted.keep_in(&store, bytes, |_| panic!("injected copy failure"))
        });
        assert!(result.is_err());
        assert_drained(&store);

        let mut files = load(&store, &dir.0).expect("load store");
        let mut buf = Vec::new();
        let read_only = std::fs::File::open(&store.data).expect("read-only handle");
        let writable = std::mem::replace(&mut files.data, read_only);
        let failed = pending_entry(&store, &file, 0, bytes);
        assert!(append_entry(&store, &mut files, &failed.entry, &mut buf).is_err());
        drop(failed);
        assert_drained(&store);
        files.data = writable;
        let retry = pending_entry(&store, &file, 0, bytes);
        assert!(matches!(
            append_entry(&store, &mut files, &retry.entry, &mut buf).expect("retry write"),
            WriteOutcome::Stored
        ));
        drop(retry);
        assert!(wanted.keep_in(&store, bytes, |_| panic!("already published")).is_none());
        assert_drained(&store);
        assert_eq!(wanted.get_from(&store, false).expect("retry readable").bytes(), bytes);
    }

    #[test]
    fn pending_write_checks_byte_budget_before_copying() {
        let store = Store::new(Path::new(""), 64 << 20);
        let file = fake_file("stream");
        // Model the occupied part of the queue without allocating 256 MiB.
        store.pending.lock().unwrap().bytes = QUEUE_BYTES - 4;
        let fits = pending_entry(&store, &file, 0, b"data");
        assert_eq!(store.pending.lock().unwrap().bytes, QUEUE_BYTES);
        let next = Wanted { key: fake_key(&file, 4, 1), file: &file };
        assert!(next.keep_in(&store, b"x", |_| panic!("byte limit")).is_none());
        drop(fits);
        assert!(next.keep_in(&store, b"x", <[u8]>::to_vec).is_some());
        let pending = store.pending.lock().unwrap();
        assert!(pending.keys.is_empty());
        assert_eq!(pending.bytes, QUEUE_BYTES - 4);
    }

    #[test]
    fn pending_write_bounds_empty_results_and_reuses_freed_slots() {
        let store = Store::new(Path::new(""), 64 << 20);
        let file = fake_file("stream");
        let mut held: Vec<_> = (0..QUEUE_KEYS)
            .map(|i| pending_entry(&store, &file, i as u64, &[]))
            .collect();
        let wanted = Wanted { key: fake_key(&file, u64::MAX, 0), file: &file };
        assert!(wanted.keep_in(&store, &[], |_| panic!("key limit")).is_none());
        drop(held.pop());
        assert!(wanted.keep_in(&store, &[], <[u8]>::to_vec).is_some());
        drop(held);
        assert_drained(&store);
    }

    #[test]
    fn failed_open_drains_queued_entries_and_rejects_late_puts() {
        let dir = TempDir::new("failed-open");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\stream.rpf");

        for i in 0..3u64 {
            let entry = pending_entry(&store, &file, i * 0x1000, &[0xAB; 4096]);
            assert!(enqueue_entry(&store, &writing, entry));
        }
        assert_eq!(store.queue.lock().unwrap().len(), 3);

        fail_open_with(&store, &state, &writing);
        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());

        // A worker that already passed `keep()` before open failed must not
        // leave an orphaned entry behind in `store.queue`.
        let late = pending_entry(&store, &file, 0x9000, &[0xCD; 8192]);
        assert!(!enqueue_entry(&store, &writing, late));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn concurrent_enqueue_and_fail_open_never_leaves_orphaned_entries() {
        let dir = TempDir::new("failed-open-race");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\race.rpf");

        std::thread::scope(|s| {
            for t in 0..4u64 {
                let store = &store;
                let writing = &writing;
                let file = &file;
                s.spawn(move || {
                    for i in 0..64u64 {
                        let entry = pending_entry(store, file, (t << 16) + i, &[t as u8; 512]);
                        let _ = enqueue_entry(store, writing, entry);
                    }
                });
            }
            s.spawn(|| {
                std::thread::yield_now();
                fail_open_with(&store, &state, &writing);
            });
        });

        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }
}
