use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        // The clock alone is not enough: tests that start on other threads
        // in the same tick got one folder, and the first to end deleted it
        // under the others (a blob read back as compiled). The count makes
        // each name this process's own.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!(
                "larp-pso-test-{}-{nonce}-{seq}",
                std::process::id()
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tests run on many threads, and each `Scratch` has to be its own: two
/// tests that start in the same clock tick must not share (and then delete)
/// one folder.
#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let start = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let made: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let scratch = Scratch::new();
                        let path = scratch.0.clone();
                        std::mem::forget(scratch);
                        path
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for path in &unique {
            let _ = fs::remove_dir_all(path);
        }
        assert_eq!(
            unique.len(),
            paths.len(),
            "two scratch folders got one name"
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

/// The in-process retention cap tests give their stores: the default's,
/// whatever `LARP_PIPELINE_BLOBS_MEMORY_MB` says in the environment.
const CAP: u64 = RETAINED_MB_DEFAULT << 20;

type Disk = fn(&Path, WindowsIdentity) -> Store;
const DISKS: [Disk; 2] = [loose_disk, disk];

fn loose_disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new_with_pack(root, Scope::NativeWindows(Some(identity)), CAP, pack::SEGMENT_MAX_BYTES, false)
}

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    let store = Store::new_with_segment_limit(root, Scope::NativeWindows(Some(identity)), CAP, pack::SEGMENT_MAX_BYTES);
    // Several compatibility tests create legacy loose blobs after opening the
    // store; mark that shard as potentially loose so the optimized miss path
    // still checks the legacy filename.
    if let (Some(pack), Some(key)) = (&store.pack, pack::hex16(PSO)) {
        pack.note_loose_shard(&key);
    }
    store
}

// The legacy loose-file tests intentionally inspect the old per-blob path.
fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().expect("disk store"), PSO)
}

fn write_loose(dir: &Path, name: &str, blob: &[u8], replace: bool) {
    let _ = write_entry(dir, name, blob, replace).expect("write legacy loose blob");
}

fn pending_drained(store: &Store) -> bool {
    let pending_empty = store
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty();
    let pack_idle = store
        .pack
        .as_ref()
        .is_none_or(|pack| std::sync::Arc::strong_count(pack) == 1);
    pending_empty && pack_idle
}

pub(super) fn await_pending_drain(store: &Store) {
    let began = Instant::now();
    while !pending_drained(store) {
        assert!(
            began.elapsed() < HANG_GUARD,
            "the writer still had pending blobs or a pack handle for {:?} after {HANG_GUARD:?}",
            store.entries
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn await_pending_drain_waits_for_writer_job_to_drop_pack_handle() {
    let scratch = Scratch::new();
    let store = Store::new_with_pack(
        &scratch.0,
        Scope::NativeWindows(Some(A)),
        CAP,
        pack::SEGMENT_MAX_BYTES,
        true,
    );
    let queue = WriterQueue::new();
    assert!(matches!(
        keep_in(
            &store,
            Some(&queue),
            CAP,
            PSO,
            std::sync::Arc::from(BLOB_A),
            false,
        ),
        Admitted::Queued
    ));

    let job = queue.take().expect("take queued blob job");
    run_job(&job);
    assert!(store.pending.lock().unwrap().is_empty());
    assert!(
        !pending_drained(&store),
        "pending can be empty while the writer job still owns the pack"
    );
    queue.finish(&job);
    assert!(
        !pending_drained(&store),
        "queue accounting does not release the writer job's pack handle"
    );
    drop(job);
    assert!(pending_drained(&store));
    await_pending_drain(&store);

    drop(store);
    let reopened = Store::new_with_pack(
        &scratch.0,
        Scope::NativeWindows(Some(A)),
        CAP,
        pack::SEGMENT_MAX_BYTES,
        true,
    );
    assert!(
        !reopened.pack.as_ref().unwrap().is_locked_fallback(),
        "the pack lock is released after the final writer job drops its handle"
    );
}

/// Waits until the writer has finished with every entry `store` gave it
/// (it takes each off `store.pending` once written, or once its write
/// failed), then asserts that `name` is persisted in the packfile store.
fn await_persistence_for(store: &Store, blob_name: &str, blob: &[u8]) {
    await_pending_drain(store);
    let entries = store.entries.as_deref().unwrap();
    if store.pack.is_some() {
        assert!(entries.join("pack-0000.idx").is_file() && entries.join("pack-0000.bin").is_file());
    } else {
        assert!(path_of(entries, blob_name).is_file(), "missing loose blob {blob_name}");
        assert!(!entries.join("pack-0000.idx").exists());
    }
    assert!(
        store.on_disk(blob_name),
        "entry missing from index: {blob_name}"
    );
    assert!(
        matches!(read(store, blob_name), Found::Blob(ref actual) if &**actual == blob),
        "entry did not round-trip from store: {blob_name}"
    );
}

fn await_persistence(store: &Store, blob: &[u8]) {
    await_persistence_for(store, PSO, blob);
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    DISKS.into_iter().for_each(resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips_in);
}

fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips_in(disk: Disk) {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    for disk in DISKS { a_b_a_on(identity_b, disk); }
}

fn a_b_a_on(identity_b: WindowsIdentity, disk: Disk) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    DISKS.into_iter().for_each(legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory_in);
}

fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory_in(disk: Disk) {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write_loose(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn creation_failure_preserves_healthy_errors_and_recognizes_confirmed_removal() {
    use windows::Win32::Foundation::E_FAIL;

    let healthy = creation_failure(E_INVALIDARG.into(), || Ok(()));
    assert_eq!(healthy.code(), E_INVALIDARG);
    assert!(!device_lost(healthy.code()));

    let hung = creation_failure(E_FAIL.into(), || Err(DXGI_ERROR_DEVICE_HUNG.into()));
    assert_eq!(hung.code(), DXGI_ERROR_DEVICE_HUNG);

    let generic = creation_failure(E_INVALIDARG.into(), || Err(E_FAIL.into()));
    assert_eq!(generic.code(), E_INVALIDARG);
    assert!(!device_lost(generic.code()));

    let removed = creation_failure(DXGI_ERROR_DEVICE_REMOVED.into(), || {
        panic!("explicit device removal needs no follow-up query")
    });
    assert_eq!(removed.code(), DXGI_ERROR_DEVICE_REMOVED);
}

#[test]
fn device_loss_does_not_retry_a_cached_pso() {
    DISKS.into_iter().for_each(device_loss_does_not_retry_a_cached_pso_in);
}

fn device_loss_does_not_retry_a_cached_pso_in(disk: Disk) {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    write(store.entries.as_deref().unwrap(), PSO, BLOB_A, false);
    let bytes = fs::read(entry(&store)).unwrap();
    for code in [
        DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET,
        DXGI_ERROR_DEVICE_HUNG,
        DXGI_ERROR_DRIVER_INTERNAL_ERROR,
    ] {
        let calls = RefCell::new(Vec::new());
        let result = pipeline_in(
            Some(&store),
            PSO,
            "graphics",
            |cached| -> windows::core::Result<()> {
                calls.borrow_mut().push(cached.is_some());
                Err(code.into())
            },
            |_| panic!("a failed PSO has no blob to persist"),
        );
        assert_eq!(result.unwrap_err().code(), code);
        assert_eq!(fs::read(entry(&store)).unwrap(), bytes);
        assert_eq!(
            calls.into_inner(),
            [true],
            "cached vs fresh attempts for {code:?}"
        );
    }
}

pub(in crate::pipeline) fn reset_after_cached_creation() -> windows::core::Result<()> {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    write(store.entries.as_deref().unwrap(), PSO, BLOB_A, false);
    let bytes = fs::read(entry(&store)).unwrap();
    let result = pipeline_in(
        Some(&store),
        PSO,
        "graphics",
        |cached| -> windows::core::Result<()> {
            assert_eq!(cached, Some(BLOB_A), "must not retry on the reset device");
            Err(creation_failure(E_INVALIDARG.into(), || {
                Err(DXGI_ERROR_DEVICE_RESET.into())
            }))
        },
        |_| panic!("a failed PSO has no blob to persist"),
    );
    assert_eq!(fs::read(entry(&store)).unwrap(), bytes);
    result
}

#[test]
fn cached_oom_on_a_healthy_device_retries_without_the_blob() {
    DISKS.into_iter().for_each(cached_oom_on_a_healthy_device_retries_without_the_blob_in);
}

fn cached_oom_on_a_healthy_device_retries_without_the_blob_in(disk: Disk) {
    use windows::Win32::Foundation::E_OUTOFMEMORY;

    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    write(store.entries.as_deref().unwrap(), PSO, BLOB_A, false);
    let calls = RefCell::new(Vec::new());
    let result = pipeline_in(
        Some(&store),
        PSO,
        "graphics",
        |cached| {
            calls.borrow_mut().push(cached.is_some());
            if cached.is_some() {
                return Err(creation_failure(E_OUTOFMEMORY.into(), || Ok(())));
            }
            Ok(7)
        },
        |_| Ok(Arc::from(BLOB_B)),
    );
    assert_eq!(calls.into_inner(), [true, false]);
    assert_eq!(result.unwrap(), 7);
    await_persistence(&store, BLOB_B);
}

#[test]
fn verified_saves_exclude_other_savers_but_allow_warmup_during_publish() {
    DISKS.into_iter().for_each(verified_saves_exclude_other_savers_but_allow_warmup_during_publish_in);
}

fn verified_saves_exclude_other_savers_but_allow_warmup_during_publish_in(disk: Disk) {
    let scratch = Scratch::new();
    let store = Arc::new(disk(&scratch.0, A));
    let dir = store.entries.as_deref().unwrap();
    write(dir, PSO, BLOB_A, false);
    assert!(store.on_disk(PSO));

    const SECOND: &str = "99999999999999999999999999999999";
    write(dir, SECOND, BLOB_B, false);
    // A loose file made after the store opened: its shard is noted, as `disk` does for PSO.
    if let Some(pack) = &store.pack { pack.note_loose_shard(&pack::hex16(SECOND).unwrap()); }
    let (ready, updated) = channel();
    let (done, saved) = channel();
    let other = store.clone();
    store.save_verified_with(|path, bytes| {
        std::thread::spawn(move || {
            assert!(matches!(other.save_lock.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
            assert!(other.on_disk(SECOND));
            ready.send(()).unwrap();
            done.send(other.save_verified()).unwrap();
        });
        updated.recv_timeout(HANG_GUARD).unwrap();
        super::super::manifest::write_whole(path, bytes)
    }).unwrap();
    saved.recv_timeout(HANG_GUARD).unwrap().unwrap();
    let latest = Verified::load(dir);
    assert_eq!(latest.entries.len(), 2);
    assert!(latest.entries.contains_key(&[0x99; 16]));
}

#[test]
fn verified_index_preserves_the_last_readable_snapshot_on_overflow() {
    DISKS.into_iter().for_each(verified_index_preserves_the_last_readable_snapshot_on_overflow_in);
}

fn verified_index_preserves_the_last_readable_snapshot_on_overflow_in(disk: Disk) {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.as_deref().unwrap();
    // 16 MiB holds 524,288 32-byte blocks, including the final digest.
    const LIMIT: u128 = 524_287;
    let index = store.verified.get_or_init(|| Mutex::new(Verified {
        entries: (0..LIMIT).map(|key| (key.to_le_bytes(), [7; 16])).collect(),
        dirty: true,
    }));
    store.save_verified().unwrap();
    let path = dir.join(VERIFIED_FILE);
    assert_eq!(fs::metadata(&path).unwrap().len(), 16 << 20);
    assert_eq!(Verified::load(dir).entries.len(), LIMIT as usize);

    {
        let mut verified = index.lock().unwrap();
        verified.entries.insert(LIMIT.to_le_bytes(), [8; 16]);
        verified.dirty = true;
    }
    store.save_verified().unwrap();
    assert_eq!(fs::metadata(path).unwrap().len(), 16 << 20);
    let saved = Verified::load(dir);
    assert_eq!(saved.entries.len(), LIMIT as usize);
    assert!(!saved.entries.contains_key(&LIMIT.to_le_bytes()));
}

#[test]
fn verified_index_rebuilds_after_checksum_damage() {
    DISKS.into_iter().for_each(verified_index_rebuilds_after_checksum_damage_in);
}

fn verified_index_rebuilds_after_checksum_damage_in(disk: Disk) {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.as_deref().unwrap();
    write(dir, PSO, BLOB_A, false);
    assert!(store.on_disk(PSO));
    store.save_verified().unwrap();
    let path = dir.join(VERIFIED_FILE);
    let original = fs::read(&path).unwrap();
    let mut broken = original.clone();
    *broken.last_mut().unwrap() ^= 1;
    fs::write(&path, broken).unwrap();

    let rebuilding = disk(&scratch.0, A);
    assert!(rebuilding.on_disk(PSO));
    assert!(rebuilding.verified.get().unwrap().lock().unwrap().dirty);
    rebuilding.save_verified().unwrap();
    assert_eq!(fs::read(path).unwrap(), original);
    let reopened = disk(&scratch.0, A);
    assert!(reopened.on_disk(PSO));
    assert!(!reopened.verified.get().unwrap().lock().unwrap().dirty);
}

#[test]
fn warm_verification_index_is_scoped_and_torn_data_is_ignored() {
    DISKS.into_iter().for_each(warm_verification_index_is_scoped_and_torn_data_is_ignored_in);
}

fn warm_verification_index_is_scoped_and_torn_data_is_ignored_in(disk: Disk) {
    let scratch = Scratch::new();
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, WindowsIdentity { driver: 20, ..A });
    let dir = a.entries.as_deref().unwrap();
    write(dir, PSO, BLOB_A, false);
    assert!(a.on_disk(PSO));
    a.save_verified().unwrap();
    assert_eq!(Verified::load(dir).entries.len(), 1);
    assert!(Verified::load(b.entries.as_deref().unwrap()).entries.is_empty());
    assert!(!b.on_disk(PSO));
    let reopened = disk(&scratch.0, A);
    assert!(reopened.on_disk(PSO));
    assert!(!reopened.verified.get().unwrap().lock().unwrap().dirty);
    fs::write(dir.join(VERIFIED_FILE), b"torn").unwrap();
    assert!(Verified::load(dir).entries.is_empty());
    let reopened = disk(&scratch.0, A);
    assert!(reopened.on_disk(PSO));
    assert!(reopened.verified.get().unwrap().lock().unwrap().dirty);
    fs::write(entry(&reopened), b"damaged entry with a different length and no valid header").unwrap();
    assert!(!reopened.on_disk(PSO));
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    DISKS.into_iter().for_each(corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm_in);
}

fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm_in(disk: Disk) {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    // A damaged legacy loose file is rejected by checksum before calling the
    // driver and repaired using the selected backend.
    let loose_id = WindowsIdentity { driver: 30, ..A };
    let loose_store = disk(&scratch.0, loose_id);
    let loose_dir = loose_store.entries.clone().unwrap();
    drop(loose_store);
    write_loose(&loose_dir, PSO, BLOB_A, false);
    let loose_path = path_of(&loose_dir, PSO);
    let mut broken = fs::read(&loose_path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&loose_path, broken).unwrap();
    let loose_store = disk(&scratch.0, loose_id);
    assert!(
        !loose_store.on_disk(PSO),
        "warmup must reject same-length damage before the first draw"
    );
    assert!(!driver.request(&loose_store, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&loose_store, BLOB_A);
    drop(loose_store);

    let loose_store = disk(&scratch.0, loose_id);
    driver.request(&loose_store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(loose_store);

    // An incompatible entry refused by the driver is compiled anew
    // and repaired atomically while other scopes stay warm.
    let incompatible = b"intact blob the test driver will reject";
    let a = disk(&scratch.0, A);
    if let Some(pack) = &a.pack {
        let written = pack.write(pack::hex16(PSO).unwrap(), incompatible, true);
        assert!(matches!(written, pack::PackWrite::Written(_)));
    } else {
        write_loose(a.entries.as_deref().unwrap(), PSO, incompatible, true);
    }
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    for packs in [false, true] {
        wine_preserves_existing_blob_paths_and_reads_with(packs);
    }
}

fn wine_preserves_existing_blob_paths_and_reads_with(packs: bool) {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write_loose(&legacy, PSO, BLOB_A, false);
        let store = Store::new_with_pack(&scratch.0, Scope::Wine { pix, vkd3d }, CAP, pack::SEGMENT_MAX_BYTES, packs);
        assert_eq!(store.pack.is_some(), packs);
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

fn retained_names(retained: &Retained) -> Vec<&str> {
    retained
        .order
        .iter()
        .map(|(name, _)| name.as_str())
        .collect()
}

/// The ledger matches the map: the same names, and bytes the sum of both.
fn assert_ledger(map: &HashMap<String, Arc<[u8]>>, retained: &Retained) {
    let mut names = retained_names(retained);
    names.sort_unstable();
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(names, keys);
    let ledger: u64 = retained.order.iter().map(|(_, len)| *len as u64).sum();
    let held: u64 = map.values().map(|blob| blob.len() as u64).sum();
    assert_eq!(retained.bytes, ledger);
    assert_eq!(retained.bytes, held);
}

fn blob(len: usize) -> Arc<[u8]> {
    vec![0xAB; len].into()
}

#[test]
fn retained_blobs_evict_oldest_first_within_the_cap() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "b"]);
    assert_eq!(retained.bytes, 8);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["b", "c"]);
    assert!(!map.contains_key("a"));
    assert_ledger(&map, &retained);
    // Exactly at the cap stays.
    retain(&mut map, &mut retained, "d", blob(2), 10);
    assert_eq!(retained_names(&retained), ["b", "c", "d"]);
    assert_eq!(retained.bytes, 10);
    // One that needs two evicted.
    retain(&mut map, &mut retained, "e", blob(7), 10);
    assert_eq!(retained_names(&retained), ["d", "e"]);
    assert_eq!(retained.bytes, 9);
    assert_ledger(&map, &retained);
}

#[test]
fn a_retained_blob_replaced_is_counted_once_and_as_the_newest() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    let replacement = blob(3);
    retain(&mut map, &mut retained, "a", replacement.clone(), 10);
    assert_eq!(retained_names(&retained), ["b", "a"]);
    assert_eq!(retained.bytes, 7);
    assert!(Arc::ptr_eq(&map["a"], &replacement));
    assert_ledger(&map, &retained);
    // The oldest is now "b", not the replaced "a".
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_ledger(&map, &retained);
    // The same name again and again never drifts.
    for len in [1, 5, 2, 6] {
        retain(&mut map, &mut retained, "c", blob(len), 10);
        assert_ledger(&map, &retained);
    }
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_eq!(retained.bytes, 9);
}

#[test]
fn a_blob_over_the_cap_is_not_retained_and_drops_the_one_it_replaces() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "big", blob(11), 10);
    assert_eq!(retained_names(&retained), ["a"]);
    assert!(!map.contains_key("big"));
    // A refused blob's replacement too large: the refused one goes as well.
    retain(&mut map, &mut retained, "a", blob(11), 10);
    assert!(map.is_empty());
    assert_eq!(retained.bytes, 0);
    assert_ledger(&map, &retained);
}

#[test]
fn a_cap_of_zero_retains_nothing() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 0);
    retain(&mut map, &mut retained, "empty", blob(0), 0);
    assert!(map.is_empty());
    assert!(retained.order.is_empty());
    assert_eq!(retained.bytes, 0);
}

/// The cap a store is given is the one it keeps to, whatever the
/// environment says (`retained_cap_now` is read only for the run's store):
/// with 0, a store without a folder reuses nothing, and with room, the same
/// store reuses its blob.
#[test]
fn a_process_store_keeps_to_the_cap_it_is_given() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let none = Store::new(&scratch.0, Scope::NativeWindows(None), 0);
    assert!(none.entries.is_none());
    for _ in 0..2 {
        assert!(
            !driver.request(&none, BLOB_A, true),
            "nothing retained to pass over for"
        );
        driver.assert_calls(&[Call::Compiled]);
        assert!(!none.on_disk(PSO));
    }
    assert!(none.pending.lock().unwrap().is_empty());

    let room = Store::new(&scratch.0, Scope::NativeWindows(None), BLOB_A.len() as u64);
    assert!(!driver.request(&room, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(room.on_disk(PSO));
    assert!(driver.request(&room, BLOB_A, true), "retained: passed over");
    assert!(!driver.request(&room, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn retained_cap_reads_megabytes_with_a_default() {
    assert_eq!(retained_cap(None), RETAINED_MB_DEFAULT << 20);
    assert_eq!(
        retained_cap(Some("not a number")),
        RETAINED_MB_DEFAULT << 20
    );
    assert_eq!(retained_cap(Some(" 16 ")), 16 << 20);
    assert_eq!(retained_cap(Some("0")), 0);
    assert_eq!(retained_cap(Some(&u64::MAX.to_string())), u64::MAX);
    // Past `u64` megabytes: saturates to `u64::MAX` like the valid huge
    // value above (effectively unbounded), not the default a failed
    // `u64` parse gave.
    let over_u64_mb = (u128::from(u64::MAX) + 1).to_string();
    assert_eq!(retained_cap(Some(&over_u64_mb)), u64::MAX);
    // Past `u128::MAX`: still a positive overflow, so it saturates to
    // `u64::MAX` bytes instead of reading as the default (`u128::MAX + 1`).
    assert_eq!(retained_cap(Some(&u128::MAX.to_string())), u64::MAX);
    assert_eq!(
        retained_cap(Some("340282366920938463463374607431768211456")),
        u64::MAX
    );
    assert_eq!(retained_cap(Some("-1")), RETAINED_MB_DEFAULT << 20);
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

#[test]
fn raw_blob_bytes_handles_null_empty_oversize_and_valid_slices() {
    let payload = b"vkd3d-cached-pso";
    // SAFETY: null, zero and oversize inputs return `&[]` without dereferencing `ptr`; the
    // last call reads `payload`, a static of `payload.len()` bytes.
    unsafe {
        assert!(raw_blob_bytes(std::ptr::null(), 0).is_empty());
        assert!(raw_blob_bytes(std::ptr::null(), 64).is_empty());
        assert!(raw_blob_bytes(payload.as_ptr(), 0).is_empty());
        assert!(raw_blob_bytes(payload.as_ptr(), usize::MAX).is_empty());
        // The first length over the bound: the bound is `isize::MAX`, not anything above it.
        assert!(raw_blob_bytes(payload.as_ptr(), isize::MAX as usize + 1).is_empty());
        assert_eq!(raw_blob_bytes(payload.as_ptr(), payload.len()), payload);
    }
}

#[test]
fn prepare_host_skips_vkd3d_app_cache_when_blobs_are_off() {
    assert_eq!(vkd3d_app_cache_config(true, true, false, ""), None);
    assert_eq!(
        vkd3d_app_cache_config(true, true, false, "no_descriptor_heap"),
        None
    );
    assert_eq!(vkd3d_app_cache_config(false, true, true, ""), None);
    assert_eq!(vkd3d_app_cache_config(true, false, true, ""), None);
    assert_eq!(
        vkd3d_app_cache_config(true, true, true, ""),
        Some(APP_CACHE.to_owned())
    );
    assert_eq!(
        vkd3d_app_cache_config(true, true, true, "no_descriptor_heap"),
        Some(format!("no_descriptor_heap,{APP_CACHE}"))
    );
    assert_eq!(
        vkd3d_app_cache_config(
            true,
            true,
            true,
            "no_descriptor_heap,pipeline_library_app_cache"
        ),
        None
    );
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    DISKS.into_iter().for_each(in_play_splits_creations_from_their_blob_and_compiled_in);
}

fn in_play_splits_creations_from_their_blob_and_compiled_in(disk: Disk) {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| true, || driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| true, || driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Nobody waited for it: not counted, inside `in_play` or outside.
    in_play(|| false, || driver.request(&store, BLOB_A, false));
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));

    // A title thread started waiting while the creation was under way (a
    // worker in the driver's call): asked after it, so counted.
    let waited = std::cell::Cell::new(false);
    in_play(
        || waited.get(),
        || {
            let made = driver.request(&store, BLOB_A, false);
            waited.set(true);
            made
        },
    );
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    let (after_from_blob, after_compiled) = in_play_counts();
    assert_eq!(after_from_blob.n, from_blob.n + 1);
    assert_eq!(after_compiled.n, compiled.n);
}

/// The driver's time is given for a creation from a blob, and neither for one
/// compiled without nor for one that came before.
#[test]
fn the_drivers_time_is_told_only_for_a_creation_from_a_blob() {
    let scratch = Scratch::new();
    let store = loose_disk(&scratch.0, A);
    let driver = Driver::default();
    let (_, compiled) = created_from_blob(|| driver.request(&store, BLOB_A, false));
    assert_eq!(compiled, None);
    let (_, loaded) = created_from_blob(|| driver.request(&store, BLOB_A, false));
    assert!(loaded.is_some());
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);
    // One created before and not asked about is not told of now.
    driver.request(&store, BLOB_A, false);
    assert_eq!(created_from_blob(|| ()), ((), None));
}

/// How long the writer may take to finish a store's entries before the
/// test calls it hung. Only a guard against a hang: the writer is one
/// thread below normal priority behind every test's entries, which a
/// loaded runner has taken more than 5 s to reach, so no test asserts how
/// soon an entry is written.
const HANG_GUARD: Duration = Duration::from_secs(120);

fn pso_named(tag: &[u8]) -> String {
    name(
        "compute",
        tag,
        &super::super::samplers::Places::none(),
        &[tag],
        "",
    )
}

fn pipeline_store_write(store: &Store, blob_name: &str, payload: &[u8]) {
    let res = pipeline_in(
        Some(store),
        blob_name,
        "compute",
        |cached| {
            assert!(cached.is_none(), "unexpected cached hit for {blob_name}");
            Ok(Arc::<[u8]>::from(payload))
        },
        |pso| Ok(pso.clone()),
    );
    assert_eq!(&*res.unwrap(), payload);
}

#[test]
fn packfile_write_reopen_has_and_read_round_trip() {
    let scratch = Scratch::new();
    let name1 = pso_named(b"pack-rt-1");
    let name2 = pso_named(b"pack-rt-2");
    let name3 = pso_named(b"pack-rt-3");
    let missing = pso_named(b"pack-missing");
    let data1 = b"first compiled PSO payload with non-16 length";
    let data2 = vec![0x5Au8; 4096 + 7];
    let data3 = b"appended while earlier segment slice is mapped";

    let store = disk(&scratch.0, A);
    pipeline_store_write(&store, &name1, data1);
    pipeline_store_write(&store, &name2, &data2);
    await_persistence_for(&store, &name1, data1);
    await_persistence_for(&store, &name2, &data2);

    let entries = store.entries.as_deref().unwrap();
    assert!(
        !path_of(entries, &name1).exists(),
        "must not create loose shard files"
    );
    assert!(
        !path_of(entries, &name2).exists(),
        "must not create loose shard files"
    );
    drop(store);

    // Reopen fresh store: both blobs must be present and mapped on Windows.
    let reopened = disk(&scratch.0, A);
    assert!(reopened.on_disk(&name1));
    assert!(reopened.on_disk(&name2));
    assert!(!reopened.on_disk(&missing));

    let read1 = match read(&reopened, &name1) {
        Found::Blob(b) => b,
        _ => panic!("expected blob 1 on reopen"),
    };
    let read2 = match read(&reopened, &name2) {
        Found::Blob(b) => b,
        _ => panic!("expected blob 2 on reopen"),
    };
    assert_eq!(&*read1, data1);
    assert_eq!(&*read2, data2.as_slice());
    #[cfg(windows)]
    {
        assert!(
            read1.is_mapped(),
            "reopened segment must serve via MapViewOfFile"
        );
        assert!(
            read2.is_mapped(),
            "reopened segment must serve via MapViewOfFile"
        );
    }

    // Append another blob into the reopened active segment while read1/read2 are mapped.
    pipeline_store_write(&reopened, &name3, data3);
    await_persistence_for(&reopened, &name3, data3);
    assert_eq!(&*read1, data1);
    assert!(reopened.on_disk(&name3));
    let read3 = match read(&reopened, &name3) {
        Found::Blob(b) => b,
        _ => panic!("expected newly appended blob 3"),
    };
    assert_eq!(&*read3, data3);
    drop(read1);
    drop(read2);
    drop(read3);
    drop(reopened);

    // Third reopen: all three blobs are present and mapped.
    let final_store = disk(&scratch.0, A);
    for (blob_name, expected) in [
        (&name1, data1.as_slice()),
        (&name2, data2.as_slice()),
        (&name3, data3.as_slice()),
    ] {
        assert!(final_store.on_disk(blob_name));
        let got = match read(&final_store, blob_name) {
            Found::Blob(b) => b,
            _ => panic!("expected {blob_name} on final reopen"),
        };
        assert_eq!(&*got, expected);
        #[cfg(windows)]
        assert!(got.is_mapped());
    }
}

#[test]
fn packfile_torn_tail_recovery_truncates_corrupt_tails_and_recovers_valid_blobs() {
    use std::io::Write;

    let scratch = Scratch::new();
    let name1 = pso_named(b"torn-1");
    let name2 = pso_named(b"torn-2");
    let name3 = pso_named(b"torn-3");
    let data1 = b"valid blob one";
    let data2 = b"valid blob two with more bytes";
    let data3 = b"valid blob three appended after recovery";

    let store = disk(&scratch.0, A);
    pipeline_store_write(&store, &name1, data1);
    pipeline_store_write(&store, &name2, data2);
    await_persistence_for(&store, &name1, data1);
    await_persistence_for(&store, &name2, data2);
    let entries = store.entries.clone().unwrap();
    drop(store);

    let bin_path = entries.join("pack-0000.bin");
    let idx_path = entries.join("pack-0000.idx");
    let clean_bin_len = fs::metadata(&bin_path).unwrap().len();
    let clean_idx_len = fs::metadata(&idx_path).unwrap().len();

    // Case 1: torn trailing bytes appended to data file only.
    fs::OpenOptions::new()
        .append(true)
        .open(&bin_path)
        .unwrap()
        .write_all(b"PKR2partial_torn_record_bytes")
        .unwrap();
    assert!(fs::metadata(&bin_path).unwrap().len() > clean_bin_len);
    {
        let recovered = disk(&scratch.0, A);
        assert_eq!(fs::metadata(&bin_path).unwrap().len(), clean_bin_len);
        assert_eq!(fs::metadata(&idx_path).unwrap().len(), clean_idx_len);
        assert!(matches!(read(&recovered, &name1), Found::Blob(ref b) if &**b == data1));
        assert!(matches!(read(&recovered, &name2), Found::Blob(ref b) if &**b == data2));
    }

    // Case 2: torn partial index record appended to index file only.
    fs::OpenOptions::new()
        .append(true)
        .open(&idx_path)
        .unwrap()
        .write_all(&[0xAB; 19])
        .unwrap();
    assert!(fs::metadata(&idx_path).unwrap().len() > clean_idx_len);
    {
        let recovered = disk(&scratch.0, A);
        assert_eq!(fs::metadata(&bin_path).unwrap().len(), clean_bin_len);
        assert_eq!(fs::metadata(&idx_path).unwrap().len(), clean_idx_len);
        assert!(matches!(read(&recovered, &name1), Found::Blob(ref b) if &**b == data1));
        assert!(matches!(read(&recovered, &name2), Found::Blob(ref b) if &**b == data2));
    }

    // Case 3: full corrupt index record pointing past EOF + trailing garbage in .bin.
    {
        let mut idx_f = fs::OpenOptions::new().append(true).open(&idx_path).unwrap();
        idx_f.write_all(&[0x42; pack::IDX_RECORD]).unwrap();
        let mut bin_f = fs::OpenOptions::new().append(true).open(&bin_path).unwrap();
        bin_f.write_all(&[0u8; 64]).unwrap();
    }
    {
        let recovered = disk(&scratch.0, A);
        assert_eq!(fs::metadata(&bin_path).unwrap().len(), clean_bin_len);
        assert_eq!(fs::metadata(&idx_path).unwrap().len(), clean_idx_len);
        assert!(recovered.on_disk(&name1));
        assert!(recovered.on_disk(&name2));
        assert!(!recovered.on_disk(&name3));

        // Subsequent writes continue appending cleanly after truncation.
        pipeline_store_write(&recovered, &name3, data3);
        await_persistence_for(&recovered, &name3, data3);
    }

    let final_store = disk(&scratch.0, A);
    assert!(matches!(read(&final_store, &name1), Found::Blob(ref b) if &**b == data1));
    assert!(matches!(read(&final_store, &name2), Found::Blob(ref b) if &**b == data2));
    assert!(matches!(read(&final_store, &name3), Found::Blob(ref b) if &**b == data3));
}

#[test]
fn packfile_falls_back_to_preexisting_loose_blob_and_migrates_repairs() {
    let scratch = Scratch::new();
    let loose_good = pso_named(b"loose-good");
    let loose_bad = pso_named(b"loose-bad");
    let packed_new = pso_named(b"packed-new");

    let initial = disk(&scratch.0, A);
    let entries_dir = initial.entries.clone().unwrap();
    drop(initial);

    // Pre-populate legacy 256-subdir loose blobs inside the scoped folder.
    write_loose(&entries_dir, &loose_good, BLOB_A, false);
    write_loose(&entries_dir, &loose_bad, BLOB_B, false);
    let bad_path = path_of(&entries_dir, &loose_bad);
    let mut bad_bytes = fs::read(&bad_path).unwrap();
    bad_bytes[HEADER] ^= 0xFF;
    fs::write(&bad_path, bad_bytes).unwrap();

    // Opening should serve the good loose blob without creating any packfile yet.
    let store = disk(&scratch.0, A);
    assert!(store.on_disk(&loose_good));
    assert!(!entries_dir.join("pack-0000.bin").exists());
    assert!(matches!(read(&store, &loose_good), Found::Blob(ref b) if &**b == BLOB_A));

    // A new blob writes into the packfile while the good loose blob stays readable.
    pipeline_store_write(&store, &packed_new, b"new packed blob");
    await_persistence_for(&store, &packed_new, b"new packed blob");
    assert!(matches!(read(&store, &loose_good), Found::Blob(ref b) if &**b == BLOB_A));

    // Damaged loose blob is repaired into the packfile.
    assert!(matches!(read(&store, &loose_bad), Found::Damaged));
    pipeline_store_write(&store, &loose_bad, BLOB_B);
    await_persistence_for(&store, &loose_bad, BLOB_B);
    drop(store);

    let reopened = disk(&scratch.0, A);
    assert!(matches!(read(&reopened, &loose_good), Found::Blob(ref b) if &**b == BLOB_A));
    assert!(
        matches!(read(&reopened, &packed_new), Found::Blob(ref b) if &**b == b"new packed blob")
    );
    let repaired = match read(&reopened, &loose_bad) {
        Found::Blob(b) => b,
        _ => panic!("expected repaired loose blob in packfile"),
    };
    assert_eq!(&*repaired, BLOB_B);
    #[cfg(windows)]
    assert!(
        repaired.is_mapped(),
        "repaired entry now lives in mmapped packfile"
    );
}

#[test]
fn packfile_rotates_segments_across_threshold_and_maps_closed_segments() {
    let scratch = Scratch::new();
    // 256-byte cap: 16B header + 2 * (48B rec header + 64B payload) = 240B <= 256B;
    // 3rd 64B payload pushes to 352B > 256B -> rotates to pack-0001;
    // 4th oversized 300B payload rotates to pack-0002 and still succeeds.
    let store = Store::new_with_segment_limit(&scratch.0, Scope::NativeWindows(Some(A)), CAP, 256);
    let n1 = pso_named(b"rot-1");
    let n2 = pso_named(b"rot-2");
    let n3 = pso_named(b"rot-3");
    let n4 = pso_named(b"rot-4");
    let b1 = vec![0x11u8; 64];
    let b2 = vec![0x22u8; 64];
    let b3 = vec![0x33u8; 64];
    let b4 = vec![0x44u8; 300];

    // Two writers may reach the pack in either order: the oversized record
    // is queued only once the small ones are written, so it comes last.
    for (k, v) in [(&n1, &b1), (&n2, &b2), (&n3, &b3)] {
        pipeline_store_write(&store, k, v);
    }
    await_pending_drain(&store);
    pipeline_store_write(&store, &n4, &b4);
    await_pending_drain(&store);

    let entries = store.entries.as_deref().unwrap();
    assert!(entries.join("pack-0000.bin").is_file());
    assert!(entries.join("pack-0000.idx").is_file());
    assert!(entries.join("pack-0001.bin").is_file());
    assert!(entries.join("pack-0001.idx").is_file());
    assert!(entries.join("pack-0002.bin").is_file());
    assert!(entries.join("pack-0002.idx").is_file());
    assert!(!entries.join("pack-0003.bin").exists());
    assert!(fs::metadata(entries.join("pack-0000.bin")).unwrap().len() <= 256);
    assert!(fs::metadata(entries.join("pack-0001.bin")).unwrap().len() <= 256);

    // Closed segments (0 and 1) are already mmapped in the writing process on Windows.
    for (k, expected, should_be_mapped) in [
        (&n1, b1.as_slice(), true),
        (&n2, b2.as_slice(), true),
        (&n3, b3.as_slice(), true),
        (&n4, b4.as_slice(), false),
    ] {
        assert!(store.on_disk(k));
        let got = match read(&store, k) {
            Found::Blob(b) => b,
            _ => panic!("missing {k}"),
        };
        assert_eq!(&*got, expected);
        #[cfg(windows)]
        if should_be_mapped {
            assert!(
                got.is_mapped(),
                "closed rotated segment for {k} should be mapped"
            );
        }
    }
    drop(store);

    let reopened =
        Store::new_with_segment_limit(&scratch.0, Scope::NativeWindows(Some(A)), CAP, 256);
    for (k, expected) in [
        (&n1, b1.as_slice()),
        (&n2, b2.as_slice()),
        (&n3, b3.as_slice()),
        (&n4, b4.as_slice()),
    ] {
        assert!(reopened.on_disk(k));
        let got = match read(&reopened, k) {
            Found::Blob(b) => b,
            _ => panic!("missing {k} after reopen"),
        };
        assert_eq!(&*got, expected);
        #[cfg(windows)]
        assert!(got.is_mapped(), "{k} should be mapped after reopen");
    }
}

#[test]
fn pack_bit_flip_returns_damaged_and_replacement_recovers() {
    use std::io::{Read, Seek, SeekFrom, Write};

    let scratch = Scratch::new();
    let n1 = pso_named(b"bitflip-1");
    let n2 = pso_named(b"bitflip-2");
    let d1 = vec![0x33u8; 64];
    let d2 = vec![0x55u8; 64];
    let repaired = b"repaired driver blob after bit-flip";

    let store = disk(&scratch.0, A);
    // n1 is written before n2 is queued, so it is the segment's first record.
    pipeline_store_write(&store, &n1, &d1);
    await_persistence_for(&store, &n1, &d1);
    pipeline_store_write(&store, &n2, &d2);
    await_persistence_for(&store, &n2, &d2);
    let bin_path = store.entries.as_deref().unwrap().join("pack-0000.bin");
    drop(store);

    // Flip a byte inside n1's payload while leaving trailing record n2 intact.
    {
        let mut f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bin_path)
            .unwrap();
        let flip_at = 16u64 + pack::REC_HEADER as u64 + 5;
        let mut b = [0u8; 1];
        f.seek(SeekFrom::Start(flip_at)).unwrap();
        f.read_exact(&mut b).unwrap();
        b[0] ^= 0xFF;
        f.seek(SeekFrom::Start(flip_at)).unwrap();
        f.write_all(&b).unwrap();
        f.sync_data().unwrap();
    }

    let opened = disk(&scratch.0, A);
    assert!(matches!(read(&opened, &n2), Found::Blob(ref b) if &**b == d2.as_slice()));
    assert!(matches!(read(&opened, &n1), Found::Damaged));
    assert!(!opened.on_disk(&n1), "warmup must not skip the damaged packed payload");

    // Repairing the damaged record publishes an exact override, served now and on reopen.
    pipeline_store_write(&opened, &n1, repaired);
    await_persistence_for(&opened, &n1, repaired);
    assert!(matches!(read(&opened, &n1), Found::Blob(ref b) if &**b == repaired));
    assert!(opened.on_disk(&n1));
    drop(opened);

    let reopened = disk(&scratch.0, A);
    assert!(matches!(read(&reopened, &n1), Found::Blob(ref b) if &**b == repaired));
    assert!(matches!(read(&reopened, &n2), Found::Blob(ref b) if &**b == d2.as_slice()));
}

#[test]
fn pack_recovery_truncates_valid_header_with_zeroed_payload() {
    use std::io::Write;

    let scratch = Scratch::new();
    let n1 = pso_named(b"zpay-1");
    let n2 = pso_named(b"zpay-2");
    let n3 = pso_named(b"zpay-3");
    let d1 = b"first committed record";
    let d2 = b"second committed record";

    let store = disk(&scratch.0, A);
    pipeline_store_write(&store, &n1, d1);
    pipeline_store_write(&store, &n2, d2);
    await_persistence_for(&store, &n1, d1);
    await_persistence_for(&store, &n2, d2);
    let entries = store.entries.clone().unwrap();
    drop(store);

    let bin_path = entries.join("pack-0000.bin");
    let idx_path = entries.join("pack-0000.idx");
    let clean_bin_len = fs::metadata(&bin_path).unwrap().len();
    let clean_idx_len = fs::metadata(&idx_path).unwrap().len();

    // Synthesize a valid header + valid idx tag for n3, but write zeroed payload bytes to .bin.
    let key3 = pack::hex16(&n3).unwrap();
    let fake_hash = pack::blob_hash16(b"expected non-zero payload");
    let rec_hdr = pack::encode_rec_header(&key3, 64, &fake_hash);
    let blob_offset = clean_bin_len + pack::REC_HEADER as u64;
    let idx_rec = pack::encode_idx_record(&key3, blob_offset, 64, &fake_hash);
    {
        let mut bin_f = fs::OpenOptions::new().append(true).open(&bin_path).unwrap();
        bin_f.write_all(&rec_hdr).unwrap();
        bin_f.write_all(&[0u8; 64]).unwrap();
        bin_f.sync_data().unwrap();
        let mut idx_f = fs::OpenOptions::new().append(true).open(&idx_path).unwrap();
        idx_f.write_all(&idx_rec).unwrap();
        idx_f.sync_data().unwrap();
    }

    let recovered = disk(&scratch.0, A);
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), clean_bin_len);
    assert_eq!(fs::metadata(&idx_path).unwrap().len(), clean_idx_len);
    // Tail loop verifies n3 (fails payload digest) then n2 (passes) and stops in O(1).
    assert_eq!(
        recovered.pack.as_ref().unwrap().recovery_records_verified(),
        2
    );
    assert!(matches!(read(&recovered, &n1), Found::Blob(ref b) if &**b == d1));
    assert!(matches!(read(&recovered, &n2), Found::Blob(ref b) if &**b == d2));
    assert!(!recovered.on_disk(&n3));
}

#[test]
fn pack_exclusive_lock_falls_back_cleanly_without_corrupting_active_writer() {
    let scratch = Scratch::new();
    let n1 = pso_named(b"lock-1");
    let n2 = pso_named(b"lock-2-peer");
    let n3 = pso_named(b"lock-3-writer");
    let d1 = b"initial packed blob";
    let d2 = b"peer loose fallback blob";
    let d3 = b"active writer later packed blob";

    let writer_store = disk(&scratch.0, A);
    assert!(!writer_store.pack.as_ref().unwrap().is_locked_fallback());
    pipeline_store_write(&writer_store, &n1, d1);
    await_persistence_for(&writer_store, &n1, d1);

    let entries = writer_store.entries.clone().unwrap();
    let bin_before_peer = fs::metadata(entries.join("pack-0000.bin")).unwrap().len();
    let idx_before_peer = fs::metadata(entries.join("pack-0000.idx")).unwrap().len();

    // Opening a second store on the same scoped folder falls back to read-only pack + loose writes.
    let peer_store = disk(&scratch.0, A);
    assert!(peer_store.pack.as_ref().unwrap().is_locked_fallback());
    assert!(matches!(read(&peer_store, &n1), Found::Blob(ref b) if &**b == d1));

    pipeline_store_write(&peer_store, &n2, d2);
    await_pending_drain(&peer_store);
    assert!(
        path_of(&entries, &n2).is_file(),
        "contended peer must write to loose shard"
    );
    assert_eq!(
        fs::metadata(entries.join("pack-0000.bin")).unwrap().len(),
        bin_before_peer
    );
    assert_eq!(
        fs::metadata(entries.join("pack-0000.idx")).unwrap().len(),
        idx_before_peer
    );
    assert!(peer_store.on_disk(&n2));
    assert!(matches!(read(&peer_store, &n2), Found::Blob(ref b) if &**b == d2));

    // Original active writer continues appending to pack-0000 safely.
    pipeline_store_write(&writer_store, &n3, d3);
    await_persistence_for(&writer_store, &n3, d3);

    drop(peer_store);
    drop(writer_store);

    let final_store = disk(&scratch.0, A);
    assert!(!final_store.pack.as_ref().unwrap().is_locked_fallback());
    assert!(matches!(read(&final_store, &n1), Found::Blob(ref b) if &**b == d1));
    assert!(matches!(read(&final_store, &n2), Found::Blob(ref b) if &**b == d2));
    assert!(matches!(read(&final_store, &n3), Found::Blob(ref b) if &**b == d3));
}

#[test]
fn a_replacement_a_peer_writes_loose_wins_over_the_refused_pack_record() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let incompatible = b"intact blob the test driver will reject";
    let owner = disk(&scratch.0, A);
    let written = owner
        .pack
        .as_ref()
        .unwrap()
        .write(pack::hex16(PSO).unwrap(), incompatible, true);
    assert!(matches!(written, pack::PackWrite::Written(_)));

    // Another process opens the folder while the owner holds pack.lock.
    let peer = disk(&scratch.0, A);
    assert!(peer.pack.as_ref().unwrap().is_locked_fallback());
    driver.request(&peer, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_pending_drain(&peer);
    assert!(repair::read(peer.entries.as_deref().unwrap(), &pack::hex16(PSO).unwrap(), peer.pack.as_ref().unwrap().record_hash(&pack::hex16(PSO).unwrap())).is_some(), "the peer publishes a durable scoped repair");

    // The next lookup takes the repair instead of the refused record, in the
    // same scope folder, without compiling again.
    driver.request(&peer, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    // An already-open owner and a third peer see the atomic repair despite
    // opening their pack index before or after its publication.
    driver.request(&owner, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    let third = disk(&scratch.0, A);
    driver.request(&third, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(third); drop(peer); drop(owner);
    let reopened = disk(&scratch.0, A);
    driver.request(&reopened, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn rejected_pack_jobs_never_need_the_writer_lock_and_only_admitted_jobs_commit() {
    use std::sync::mpsc;

    const ENTRY_BYTES: usize = 64;
    const CAP: u64 = (ENTRY_BYTES * 2) as u64;
    // The timeout is only a deadlock guard on the test's explicit mutex
    // dependency. It is not a timing or throughput assertion.
    const PROGRESS: Duration = Duration::from_secs(10);

    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let pack = store.pack.as_ref().unwrap();
    let queue = WriterQueue::new();
    let first = pso_named(b"admitted-first");
    let last = pso_named(b"admitted-last");
    let rejected = pso_named(b"rejected-while-writer-locked");
    let first_blob: Arc<[u8]> = Arc::from(vec![1; ENTRY_BYTES]);
    let last_blob: Arc<[u8]> = Arc::from(vec![2; ENTRY_BYTES]);
    let before = pack.commits();
    assert_eq!(
        keep_in(&store, Some(&queue), CAP, &first, first_blob, false),
        Admitted::Queued
    );
    assert_eq!(
        keep_in(&store, Some(&queue), CAP, &last, last_blob, false),
        Admitted::Queued
    );
    assert_eq!(pack.queued_jobs(), 2);

    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let store_ref = &store;
    let queue_ref = &queue;
    let pack_ref = pack.as_ref();
    let rejected_ref = rejected.as_str();
    let (phases, outcomes) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            // Drive the real worker job handler; pause between run_job
            // and finish exactly as a writer interrupted by scheduling
            // could be paused. The byte reservation for the final job
            // remains, even though its pack batch count has reached zero.
            let job = queue_ref.take().expect("first admitted job");
            run_job(&job);
            queue_ref.finish(&job);
            drop(job);
            let first_done = (pack_ref.queued_jobs(), pack_ref.commits());
            let job = queue_ref.take().expect("last admitted job");
            run_job(&job);
            assert!(store_ref.pending.lock().unwrap().is_empty());
            assert!(
                !pending_drained(store_ref),
                "the finished write still owns the pack until the Job is dropped"
            );
            let last_done = (pack_ref.queued_jobs(), pack_ref.commits());
            let _ = ready_tx.send((first_done, last_done, queue_ref.now().bytes));
            let _ = release_rx.recv_timeout(HANG_GUARD);
            queue_ref.finish(&job);
        });

        let phases = ready_rx.recv_timeout(HANG_GUARD);
        let outcomes = if phases.is_ok() {
            let (tx, rx) = mpsc::channel();
            // The producer must return both rejection reasons even while
            // we hold the real writer mutex. The old speculative count
            // calls finish_queued (and commit) on the producer here.
            Some(pack.with_writer_held(|| {
                scope.spawn(move || {
                    let full = keep_in(
                        store_ref,
                        Some(queue_ref),
                        CAP,
                        rejected_ref,
                        Arc::from(vec![3; ENTRY_BYTES + 1]),
                        false,
                    );
                    let oversized = keep_in(
                        store_ref,
                        Some(queue_ref),
                        CAP,
                        rejected_ref,
                        Arc::from(vec![4; CAP as usize + 1]),
                        false,
                    );
                    let _ = tx.send((full, oversized));
                });
                rx.recv_timeout(PROGRESS)
            }))
        } else {
            None
        };
        // Release all gates before asserting; a regression must fail
        // rather than leave a scoped worker or producer blocked.
        let _ = release_tx.send(());
        writer.join().unwrap();
        assert!(pending_drained(&store));
        (phases, outcomes)
    });

    assert_eq!(
        phases.unwrap(),
        ((1, before), (0, before + 1), ENTRY_BYTES as u64)
    );
    assert_eq!(
        outcomes
            .expect("worker finished both jobs")
            .expect("rejection waited for writer lock"),
        (Admitted::Full, Admitted::Oversized)
    );
    assert_eq!(queue.now().bytes, 0);
    assert_eq!(pack.queued_jobs(), 0);
    assert_eq!(pack.commits(), before + 1);
    assert!(store.pending.lock().unwrap().is_empty());
    assert!(!store.on_disk(&rejected));

    // Closing a drained queue is the same no-admission contract.
    queue.close();
    let closed = std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        pack.with_writer_held(|| {
            scope.spawn(move || {
                let result = keep_in(
                    store_ref,
                    Some(queue_ref),
                    CAP,
                    rejected_ref,
                    Arc::from(vec![5; ENTRY_BYTES]),
                    false,
                );
                let _ = tx.send(result);
            });
            rx.recv_timeout(PROGRESS)
        })
    });
    assert_eq!(
        closed.expect("closed queue waited for writer lock"),
        Admitted::Closed
    );
    assert_eq!(pack.queued_jobs(), 0);
    assert_eq!(pack.commits(), before + 1);

    // Reopening, with no pending handoff or extra commit, sees exactly the
    // two admitted records and no rejected entry.
    drop(store);
    let reopened = disk(&scratch.0, A);
    assert!(matches!(read(&reopened, &first), Found::Blob(ref b) if &**b == &[1; ENTRY_BYTES]));
    assert!(matches!(read(&reopened, &last), Found::Blob(ref b) if &**b == &[2; ENTRY_BYTES]));
    assert!(!reopened.on_disk(&rejected));
}

#[test]
fn queued_writes_commit_once_per_batch_and_a_crash_loses_only_the_batch() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let pack = store.pack.as_ref().unwrap();
    let names: Vec<String> = (0u8..10).map(|i| pso_named(&[b'g', b'c', i])).collect();

    // A batch of ten queued entries: one sync of data and one of index.
    for _ in &names {
        pack.note_queued();
    }
    let before = pack.commits();
    for (i, name) in names.iter().enumerate() {
        let written = pack.write(pack::hex16(name).unwrap(), &[i as u8 + 1; 64], false);
        assert!(matches!(written, pack::PackWrite::Written(_)));
        assert_eq!(pack.commits(), before, "nothing is committed while the batch runs");
        // Readers of this process see a record before its commit.
        assert!(matches!(read(&store, name), Found::Blob(ref b) if b[0] == i as u8 + 1));
    }
    for _ in &names {
        pack.finish_queued();
    }
    assert_eq!(pack.commits(), before + 1, "the last job of the batch commits it");

    // A second batch is cut short by a crash before its commit.
    let lost = pso_named(b"gc-lost");
    pack.note_queued();
    let written = pack.write(pack::hex16(&lost).unwrap(), &[0xEE; 64], false);
    assert!(matches!(written, pack::PackWrite::Written(_)));
    pack.abandon_uncommitted();
    drop(store);

    let reopened = disk(&scratch.0, A);
    for (i, name) in names.iter().enumerate() {
        assert!(matches!(read(&reopened, name), Found::Blob(ref b) if b[0] == i as u8 + 1));
    }
    assert!(!reopened.on_disk(&lost), "the uncommitted record is dropped at recovery");
}

#[test]
fn packs_mostly_of_replaced_records_start_over() {
    let scratch = Scratch::new();
    let key = pack::hex16(PSO).unwrap();
    let other = pso_named(b"dead-other");
    let dir = {
        let store = disk(&scratch.0, A);
        let pack = store.pack.as_ref().unwrap();
        // One live record of the other key, and five records of PSO of
        // which four are dead.
        assert!(matches!(pack.write(pack::hex16(&other).unwrap(), &[7; 64], false), pack::PackWrite::Written(_)));
        for round in 0u8..5 {
            assert!(matches!(pack.write(key, &[round; 256], true), pack::PackWrite::Written(_)));
        }
        store.entries.clone().unwrap()
    };

    // Below the limit nothing changes.
    let kept = pack::PackStore::open(dir.clone(), pack::SEGMENT_MAX_BYTES);
    assert!(kept.contains(&key) && kept.contains(&pack::hex16(&other).unwrap()));
    assert!(matches!(kept.get(&key), pack::PackRead::Hit(ref b) if b[0] == 4));
    drop(kept);

    // Dead bytes (4 * (48 + 256)) outweigh live ones (48 + 256 + 48 + 64) and
    // pass a 1 KiB limit: the packs start over.
    let reset = pack::PackStore::open_with(dir.clone(), pack::SEGMENT_MAX_BYTES, 1024);
    assert!(!reset.contains(&key));
    assert!(!dir.join("pack-0000.bin").exists() && !dir.join("pack-0000.idx").exists());
    assert!(matches!(reset.write(key, &[9; 64], false), pack::PackWrite::Written(_)));
    drop(reset);
    let after = pack::PackStore::open(dir, pack::SEGMENT_MAX_BYTES);
    assert!(matches!(after.get(&key), pack::PackRead::Hit(ref b) if b[0] == 9));
}

#[test]
fn pack_cold_open_multi_segment_verifies_only_tail() {
    let scratch = Scratch::new();
    // 1024-byte cap: 16B header + 9 * (48B + 64B = 112B) = 1024B -> 27 blobs = 3 segments.
    let store = Store::new_with_segment_limit(&scratch.0, Scope::NativeWindows(Some(A)), CAP, 1024);
    let items: Vec<(String, Vec<u8>)> = (0u8..27)
        .map(|i| (pso_named(&[b'm', b's', i]), vec![i.wrapping_add(1); 64]))
        .collect();
    for (k, v) in &items {
        pipeline_store_write(&store, k, v);
    }
    await_pending_drain(&store);
    drop(store);

    let reopened =
        Store::new_with_segment_limit(&scratch.0, Scope::NativeWindows(Some(A)), CAP, 1024);
    let pack = reopened.pack.as_ref().unwrap();
    // Exactly 1 trailing record verified per segment (3 segments, 27 total records).
    assert_eq!(pack.recovery_records_verified(), 3);
    for (k, v) in &items {
        assert!(reopened.on_disk(k));
        assert!(matches!(read(&reopened, k), Found::Blob(ref b) if &**b == v.as_slice()));
    }
}

#[test]
fn key_hasher_uses_16_byte_fast_path() {
    use std::hash::{Hash, Hasher};

    let samples = [
        [0u8; 16],
        [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        [0xFF; 16],
    ];
    for key in samples {
        let mut h = pack::KeyHasher::default();
        PackKeyHashCheck::check(key, &mut h);
        let a = u64::from_le_bytes(key[..8].try_into().unwrap());
        let b = u64::from_le_bytes(key[8..16].try_into().unwrap());
        assert_eq!(h.finish(), a ^ b.rotate_left(17));
    }

    let sample = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let mut bytewise = pack::KeyHasher::default();
    sample.hash(&mut bytewise);
    let mut packed = pack::KeyHasher::default();
    pack::PackKey(sample).hash(&mut packed);
    assert_ne!(packed.finish(), bytewise.finish());

    struct PackKeyHashCheck;
    impl PackKeyHashCheck {
        fn check(key: [u8; 16], hasher: &mut pack::KeyHasher) {
            pack::PackKey(key).hash(hasher);
        }
    }
}

#[test]
#[ignore = "microbenchmark: run with cargo test --release -- --ignored --nocapture"]
fn bench_packfile_cold_start_multi_segment() {
    // Same names, sizes, contents and writer queue in both arms. Every
    // reopened read goes through the production reader's predecessor/repair checks.
    const SIZES: [usize; 5] = [512, 2048, 8192, 16384, 32768];
    const COUNT: usize = 500;
    const SEG_CAP: u64 = 128 << 10;
    let items: Vec<_> = (0..COUNT).map(|i| {
        let name = pso_named(&i.to_le_bytes());
        let data: Arc<[u8]> = vec![(i & 255) as u8; SIZES[i % SIZES.len()]].into();
        (name, data)
    }).collect();
    let queue = writers().expect("native blob writer queue");
    for round in 0..4 {
        for packs in [round % 2 == 0, round % 2 != 0] {
            let scratch = Scratch::new();
            let open = || Store::new_with_pack(
                &scratch.0, Scope::NativeWindows(Some(A)), 0, SEG_CAP, packs,
            );
            let writer = open();
            let began = Instant::now();
            for (name, blob) in &items {
                assert!(matches!(keep_in(&writer, Some(queue), CAP, name, blob.clone(), false), Admitted::Queued));
            }
            let submitted = Instant::now();
            await_pending_drain(&writer);
            let finished = Instant::now();
            drop(writer);
            let reopen = Instant::now();
            let reader = open();
            assert_eq!(reader.pack.is_some(), packs);
            if let Some(pack) = &reader.pack {
                assert!(!pack.is_locked_fallback(), "fresh reopen is not a read-only peer");
            }
            let opened = Instant::now();
            for (name, expected) in &items {
                assert!(matches!(read(&reader, name), Found::Blob(actual) if &*actual == &**expected));
            }
            let read_time = opened.elapsed();
            eprintln!("round={round} packs={packs} n={COUNT} submit={:?} drain={:?} write_total={:?} open={:?} read={read_time:?}",
                submitted.duration_since(began), finished.duration_since(submitted),
                finished.duration_since(began), opened.duration_since(reopen));
        }
    }
}

/// Pins a blob's name on disk, root signature and static sampler places
/// included: a change renames every cached pipeline, compiled once more.
#[test]
fn a_blob_name_is_its_parts_hashed() {
    let root = b"serialized root signature";
    let places = [
        b"sampler places".as_slice(),
        &3u32.to_le_bytes(),
        &0u32.to_le_bytes(),
    ]
    .concat();
    let places = super::super::samplers::Places::of(places);
    let name = name("compute", root, &places, &[b"dxil"], "state");
    assert_eq!(name, "d614f05c94c4ccf8a59f1f9ebd83b4e8");
}

#[test]
fn preload_timeout_during_active_write_leaves_valid_or_absent_blob_and_next_run_recovers() {
    const PHASE_ENV: &str = "TEST_PRELOAD_SUBPROCESS_PHASE";
    const DIR_ENV: &str = "TEST_PRELOAD_SUBPROCESS_DIR";
    const TEST_NAME: &str = "pipeline::blobs::tests::preload_timeout_during_active_write_leaves_valid_or_absent_blob_and_next_run_recovers";

    if let Ok(phase) = std::env::var(PHASE_ENV) {
        if phase == "pipe-fill" {
            let stdout_bytes = vec![b'x'; 256 * 1024];
            let stderr_bytes = vec![b'y'; 256 * 1024];
            let mut stdout = std::io::stdout();
            std::io::Write::write_all(&mut stdout, &stdout_bytes).unwrap();
            std::io::Write::flush(&mut stdout).unwrap();
            let mut stderr = std::io::stderr();
            std::io::Write::write_all(&mut stderr, &stderr_bytes).unwrap();
            std::io::Write::flush(&mut stderr).unwrap();
            std::process::exit(0);
        }
        let root = PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
        let mut store = disk(&root, A);
        // Keep this subprocess test focused on the legacy atomic loose writer;
        // pack-specific interruption/recovery is covered by the pack tests.
        store.pack = None;
        let driver = Driver::default();
        match phase.as_str() {
            "timeout-fresh" => {
                let (tx, rx) = channel();
                pause_mid_write_with(tx);
                assert!(!driver.request(&store, BLOB_A, true));
                driver.assert_calls(&[Call::Compiled]);
                let _tmp = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("writer did not enter mid-write");
                super::super::make::preload_done(1);
            }
            "recover" => {
                assert!(
                    !store.on_disk(PSO),
                    "stale temp file must not be treated as an on-disk blob"
                );
                assert!(matches!(read(&store, PSO), Found::Absent));
                assert!(!driver.request(&store, BLOB_A, true));
                driver.assert_calls(&[Call::Compiled]);
                super::super::make::preload_done(1);
            }
            "timeout-complete-fresh" => {
                let mut store = disk(&root.join("complete"), A);
                store.pack = None;
                let (tx, rx) = channel();
                pause_before_publish_with(tx);
                assert!(!driver.request(&store, BLOB_A, true));
                driver.assert_calls(&[Call::Compiled]);
                let _tmp = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("writer did not reach pre-publication pause");
                super::super::make::preload_done(1);
            }
            "recover-complete" => {
                let mut store = disk(&root.join("complete"), A);
                store.pack = None;
                assert!(
                    !store.on_disk(PSO),
                    "complete stale temp file must not be treated as an on-disk blob"
                );
                assert!(matches!(read(&store, PSO), Found::Absent));
                assert!(!driver.request(&store, BLOB_A, true));
                driver.assert_calls(&[Call::Compiled]);
                super::super::make::preload_done(1);
            }
            "timeout-replace" => {
                let (tx, rx) = channel();
                pause_mid_write_with(tx);
                assert!(!driver.request(&store, BLOB_B, false));
                driver.assert_calls(&[Call::Rejected(BLOB_A), Call::Compiled]);
                let _tmp = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("writer did not enter mid-write");
                super::super::make::preload_done(1);
            }
            other => panic!("unexpected subprocess phase: {other}"),
        }
    }

    let scratch = Scratch::new();
    let exe = std::env::current_exe().unwrap();
    let mut run_phase = |phase: &str, flush_s: &str| -> (u32, std::process::Output) {
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(PHASE_ENV, phase)
            .env(DIR_ENV, &scratch.0)
            .env("LARP_PRELOAD_FLUSH_S", flush_s)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn preload subprocess");
        let pid = child.id();
        let mut stdout = child.stdout.take().expect("pipe preload subprocess stdout");
        let stdout_reader = std::thread::spawn(move || {
            let mut output = Vec::new();
            std::io::Read::read_to_end(&mut stdout, &mut output)
                .expect("collect preload subprocess stdout");
            output
        });
        let mut stderr = child.stderr.take().expect("pipe preload subprocess stderr");
        let stderr_reader = std::thread::spawn(move || {
            let mut output = Vec::new();
            std::io::Read::read_to_end(&mut stderr, &mut output)
                .expect("collect preload subprocess stderr");
            output
        });
        let timeout = Duration::from_secs(30);
        let began = std::time::Instant::now();
        loop {
            if child.try_wait().expect("poll preload subprocess").is_some() {
                break;
            }
            if began.elapsed() >= timeout {
                // Recheck before killing: the child may have exited between polls.
                if child
                    .try_wait()
                    .expect("recheck preload subprocess")
                    .is_none()
                {
                    let _ = child.kill();
                    let output = std::process::Output {
                        status: child.wait().expect("reap timed-out preload subprocess"),
                        stdout: stdout_reader
                            .join()
                            .expect("collect preload subprocess stdout"),
                        stderr: stderr_reader
                            .join()
                            .expect("collect preload subprocess stderr"),
                    };
                    panic!(
                        "preload subprocess phase {phase:?} exceeded {timeout:?}; stdout: {}\nstderr: {}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = std::process::Output {
            status: child.wait().expect("collect preload subprocess status"),
            stdout: stdout_reader
                .join()
                .expect("collect preload subprocess stdout"),
            stderr: stderr_reader
                .join()
                .expect("collect preload subprocess stderr"),
        };
        (pid, output)
    };

    let (_, pipe_output) = run_phase("pipe-fill", "10");
    assert_eq!(
        pipe_output.status.code(),
        Some(0),
        "pipe-fill stderr: {}",
        String::from_utf8_lossy(&pipe_output.stderr)
    );
    assert!(
        pipe_output.stdout.len() >= 256 * 1024,
        "stdout pipe was not drained fully"
    );
    assert!(
        pipe_output.stderr.len() >= 256 * 1024,
        "stderr pipe was not drained fully"
    );

    let final_path = entry(&disk(&scratch.0, A));

    // 1. Fresh write interrupted by preload timeout: exits 1, final blob stays absent, partial PID temp remains.
    let (pid1, out1) = run_phase("timeout-fresh", "0");
    assert_eq!(
        out1.status.code(),
        Some(1),
        "timeout-fresh stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stale_tmp1 = final_path.with_extension(format!("{pid1}.tmp"));
    assert!(
        !final_path.exists(),
        "interrupted fresh write must not leave a final blob"
    );
    assert!(
        stale_tmp1.is_file(),
        "expected partial PID-specific temp file: {stale_tmp1:?}"
    );
    assert_eq!(fs::metadata(&stale_tmp1).unwrap().len(), HEADER as u64);

    // 2. Next preload run ignores the stale temp file, writes a valid blob, and exits 0.
    let (_pid2, out2) = run_phase("recover", "10");
    assert_eq!(
        out2.status.code(),
        Some(0),
        "recover stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let expected_a = [header(BLOB_A).as_slice(), BLOB_A].concat();
    assert_eq!(fs::read(&final_path).unwrap(), expected_a);

    let after_recover = disk(&scratch.0, A);
    assert!(after_recover.on_disk(PSO));
    let driver = Driver::default();
    assert!(!driver.request(&after_recover, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    // 3. A complete but unpublished temp is ignored, and the next run writes a valid blob.
    let complete_final_path = entry(&disk(&scratch.0.join("complete"), A));
    let (pid4, out4) = run_phase("timeout-complete-fresh", "0");
    assert_eq!(
        out4.status.code(),
        Some(1),
        "timeout-complete-fresh stderr: {}",
        String::from_utf8_lossy(&out4.stderr)
    );
    let stale_tmp4 = complete_final_path.with_extension(format!("{pid4}.tmp"));
    let expected_complete = [header(BLOB_A).as_slice(), BLOB_A].concat();
    assert!(
        !complete_final_path.exists(),
        "unpublished blob must not appear at the final path"
    );
    assert!(
        stale_tmp4.is_file(),
        "expected complete PID-specific temp file: {stale_tmp4:?}"
    );
    assert_eq!(fs::read(&stale_tmp4).unwrap(), expected_complete);

    let (_pid5, out5) = run_phase("recover-complete", "10");
    assert_eq!(
        out5.status.code(),
        Some(0),
        "recover-complete stderr: {}",
        String::from_utf8_lossy(&out5.stderr)
    );

    assert_eq!(fs::read(&complete_final_path).unwrap(), expected_complete);
    let after_complete_recover = disk(&scratch.0.join("complete"), A);
    assert!(after_complete_recover.on_disk(PSO));
    let complete_driver = Driver::default();
    assert!(!complete_driver.request(&after_complete_recover, BLOB_A, false));
    complete_driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    // 4. Replacement write interrupted by preload timeout: exits 1, prior valid blob stays intact.
    let (pid3, out3) = run_phase("timeout-replace", "0");
    assert_eq!(
        out3.status.code(),
        Some(1),
        "timeout-replace stderr: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
    let stale_tmp3 = final_path.with_extension(format!("{pid3}.tmp"));
    assert!(
        stale_tmp3.is_file(),
        "expected partial PID-specific temp file: {stale_tmp3:?}"
    );
    assert_eq!(fs::metadata(&stale_tmp3).unwrap().len(), HEADER as u64);
    assert_eq!(fs::read(&final_path).unwrap(), expected_a);

    let after_replace_timeout = disk(&scratch.0, A);
    assert!(after_replace_timeout.on_disk(PSO));
    assert!(!driver.request(&after_replace_timeout, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn writer_recreates_a_parent_removed_after_it_was_cached() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("entries");
    assert!(write_entry(&dir, PSO, BLOB_A, false).unwrap());

    let path = path_of(&dir, PSO);
    let parent = path.parent().unwrap().to_path_buf();
    assert!(parent.is_dir());
    fs::remove_dir_all(&parent).unwrap();

    // The cache hit is stale now; File::create must invalidate it, recreate
    // the parent, and retry instead of losing this pipeline blob.
    assert!(write_entry(&dir, PSO, BLOB_B, false).unwrap());
    let expected = [header(BLOB_B).as_slice(), BLOB_B].concat();
    assert_eq!(fs::read(&path).unwrap(), expected);
    forget_parent_dir(&parent);
}

#[test]
fn write_entry_truncates_a_stale_pid_temp_file_before_publish() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("entries");
    let path = path_of(&dir, PSO);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::create_dir_all(tmp.parent().unwrap()).unwrap();

    // Simulate a partial file left by an earlier writer whose PID was reused.
    fs::write(&tmp, vec![0xA5; HEADER + BLOB_B.len() + 128]).unwrap();

    assert!(write_entry(&dir, PSO, BLOB_B, false).unwrap());
    let expected = [header(BLOB_B).as_slice(), BLOB_B].concat();
    assert_eq!(fs::read(&path).unwrap(), expected);
    assert!(!tmp.exists(), "the stale temp file should be renamed away");
}

#[test]
fn trim_write_buf_caps_retained_capacity_after_large_blob() {
    let mut small = Vec::with_capacity(64 * 1024);
    small.extend_from_slice(BLOB_A);
    let small_cap = small.capacity();
    trim_write_buf(&mut small);
    assert!(small.is_empty());
    assert_eq!(small.capacity(), small_cap);

    let mut buf = Vec::new();
    let large = vec![0x5Au8; WRITE_BUF_MAX + 1024];
    buf.reserve(HEADER + large.len());
    buf.extend_from_slice(&header(&large));
    buf.extend_from_slice(&large);
    assert!(buf.capacity() > WRITE_BUF_MAX);

    trim_write_buf(&mut buf);
    assert!(buf.is_empty());
    assert!(
        buf.capacity() <= WRITE_BUF_TRIM_TO,
        "retained capacity {} exceeded 1 MiB cap",
        buf.capacity()
    );
}
#[test]
fn reserve_write_buf_caps_geometric_growth_at_retention_limit() {
    let mut buf = Vec::new();
    let medium = 3 * 1024 * 1024 + HEADER;
    let writes = [medium, WRITE_BUF_MAX, medium, WRITE_BUF_MAX, medium, WRITE_BUF_MAX];
    let mut capacities = Vec::with_capacity(writes.len());

    for required in writes {
        buf.clear();
        reserve_write_buf(&mut buf, required);
        buf.resize(required, 0);
        capacities.push(buf.capacity());
        trim_write_buf(&mut buf);
    }

    assert!(capacities[0] >= medium);
    assert_eq!(capacities[1], WRITE_BUF_MAX);
    assert!(capacities[2..].iter().all(|&capacity| capacity == WRITE_BUF_MAX));
    assert_eq!(buf.capacity(), WRITE_BUF_MAX);
}

#[test]
fn packs_off_keeps_the_existing_loose_cache_and_never_opens_repair_directory() {
    let scratch=Scratch::new();
    let store=Store::new_with_pack(&scratch.0,Scope::NativeWindows(Some(A)),CAP,pack::SEGMENT_MAX_BYTES,false);
    assert!(store.pack.is_none());
    let driver=Driver::default();
    driver.request(&store,BLOB_A,false);
    driver.assert_calls(&[Call::Compiled]);
    await_pending_drain(&store);
    let entries=store.entries.as_ref().unwrap();
    assert!(path_of(entries,PSO).is_file());
    assert!(!entries.join("pack.lock").exists());
    assert!(!entries.join("repairs-v1").exists());
    driver.request(&store,BLOB_A,false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn owner_replacement_does_not_append_dead_records_and_reopen_uses_repair() {
    let scratch=Scratch::new();
    let old=b"intact but driver-refused payload";
    let store=disk(&scratch.0,A);
    let pack=store.pack.as_ref().unwrap();
    let key=pack::hex16(PSO).unwrap();
    assert!(matches!(pack.write(key,old,true),pack::PackWrite::Written(_)));
    let entries=store.entries.as_ref().unwrap();
    let bin=entries.join("pack-0000.bin");let idx=entries.join("pack-0000.idx");
    let before=(fs::metadata(&bin).unwrap().len(),fs::metadata(&idx).unwrap().len());
    let driver=Driver::default();
    driver.request(&store,BLOB_A,false);
    driver.assert_calls(&[Call::Rejected(old),Call::Compiled]);
    await_pending_drain(&store);
    for _ in 0..10 {write_with_pack(entries,Some(pack),PSO,BLOB_A,true);}
    assert_eq!((fs::metadata(&bin).unwrap().len(),fs::metadata(&idx).unwrap().len()),before);
    assert!(matches!(pack.get(&key),pack::PackRead::Hit(ref blob) if &**blob==old));
    assert_eq!(repair::read(entries,&key,pack.record_hash(&key)).unwrap().bytes,BLOB_A);
    drop(store);
    let reopened=disk(&scratch.0,A);
    driver.request(&reopened,BLOB_A,false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    // No repair can cross into another adapter/driver/pix scope.
    let other=disk(&scratch.0,WindowsIdentity{driver:20,..A});
    assert!(matches!(read(&other,PSO),Found::Absent));
}

fn pack_segments(entries: &Path) -> usize {
    fs::read_dir(entries)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".bin"))
        .count()
}

/// A disk that stays full made a new segment for every blob of the run: two
/// files each, one of them kept open. After a few failed appends in a row the
/// run writes loose files, like a process without the lock.
#[test]
fn appends_that_keep_failing_stop_making_segments_and_the_blobs_go_loose() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let pack = store.pack.as_ref().unwrap();
    let entries = store.entries.as_ref().unwrap();
    let before = pso_named(b"full-before");
    write_with_pack(entries, Some(pack), &before, BLOB_A, false);
    assert_eq!(pack_segments(entries), 1);

    pack.fail_appends(true);
    let limit = pack::APPEND_FAILURES_MAX as usize;
    let names: Vec<String> = (0..12u8).map(|i| pso_named(&[b'f', i])).collect();
    for name in &names {
        write_with_pack(entries, Some(pack), name, BLOB_B, false);
    }
    assert_eq!(
        pack_segments(entries),
        limit,
        "the first failure is in the open segment and each later one makes a segment, up to the limit"
    );
    for (at, name) in names.iter().enumerate() {
        assert_eq!(path_of(entries, name).is_file(), at >= limit, "{at}: loose only past the limit");
        if at >= limit {
            assert!(store.on_disk(name));
            assert!(matches!(read(&store, name), Found::Blob(ref blob) if &**blob == BLOB_B));
        } else {
            assert!(matches!(read(&store, name), Found::Absent));
        }
    }
    assert!(matches!(read(&store, &before), Found::Blob(ref blob) if &**blob == BLOB_A));

    // The disk has room again: this run stays with loose files.
    pack.fail_appends(false);
    let same_run = pso_named(b"full-same-run");
    write_with_pack(entries, Some(pack), &same_run, BLOB_A, false);
    assert!(path_of(entries, &same_run).is_file());
    assert_eq!(pack_segments(entries), limit);
    drop(store);

    // The next run appends again, and reads what the last one wrote loose.
    let reopened = disk(&scratch.0, A);
    let pack = reopened.pack.as_ref().unwrap();
    let entries = reopened.entries.as_ref().unwrap();
    assert!(matches!(read(&reopened, &before), Found::Blob(ref blob) if &**blob == BLOB_A));
    assert!(matches!(read(&reopened, &names[limit]), Found::Blob(ref blob) if &**blob == BLOB_B));
    let after = pso_named(b"full-after");
    write_with_pack(entries, Some(pack), &after, BLOB_A, false);
    assert!(!path_of(entries, &after).exists());
    assert!(matches!(pack.get(&pack::hex16(&after).unwrap()), pack::PackRead::Hit(ref blob) if &**blob == BLOB_A));
}

/// What failed creations and appends leave behind held no record and was
/// kept for good: every later run opened each of them again. The process
/// with the lock removes them; one without it changes nothing.
#[test]
fn the_lock_holder_removes_segments_that_hold_no_record() {
    let scratch = Scratch::new();
    let kept = pso_named(b"empty-kept");
    let entries = {
        let store = disk(&scratch.0, A);
        let entries = store.entries.clone().unwrap();
        write_with_pack(&entries, store.pack.as_deref(), &kept, BLOB_A, false);
        entries
    };
    let file = |id: u32, ext: &str| entries.join(format!("pack-{id:04}.{ext}"));
    let bin_magic = fs::read(file(0, "bin")).unwrap()[..16].to_vec();
    let idx_magic = fs::read(file(0, "idx")).unwrap()[..8].to_vec();
    // 1: made, nothing written. 2: both headers and a torn record. 3: data
    // without an index. 4: an index without data. 5: not a pack of ours.
    fs::write(file(1, "bin"), b"").unwrap();
    fs::write(file(1, "idx"), b"").unwrap();
    fs::write(file(2, "bin"), [&bin_magic[..], &[0x5A; 40][..]].concat()).unwrap();
    fs::write(file(2, "idx"), &idx_magic).unwrap();
    fs::write(file(3, "bin"), [&bin_magic[..], &[0x5A; 200][..]].concat()).unwrap();
    fs::write(file(4, "idx"), &idx_magic).unwrap();
    fs::write(file(5, "bin"), [0u8; 64]).unwrap();
    fs::write(file(5, "idx"), &idx_magic).unwrap();
    let left = || {
        let mut names: Vec<String> = fs::read_dir(&entries)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("pack-"))
            .collect();
        names.sort();
        names
    };
    let before = left();
    assert_eq!(before.len(), 10);

    {
        let lock = pack::acquire_pack_lock(&entries).expect("the lock is free");
        let peer = disk(&scratch.0, A);
        assert!(peer.pack.as_ref().unwrap().is_locked_fallback());
        assert!(matches!(read(&peer, &kept), Found::Blob(ref blob) if &**blob == BLOB_A));
        assert_eq!(left(), before, "a process without the lock removes nothing");
        drop(peer);
        drop(lock);
    }

    let owner = disk(&scratch.0, A);
    assert!(!owner.pack.as_ref().unwrap().is_locked_fallback());
    assert_eq!(
        left(),
        ["pack-0000.bin", "pack-0000.idx", "pack-0005.bin", "pack-0005.idx"],
        "the pack with a record and the foreign file stay"
    );
    assert!(matches!(read(&owner, &kept), Found::Blob(ref blob) if &**blob == BLOB_A));
    // A number is not used twice in a run, also not a removed one.
    let next = pso_named(b"empty-next");
    write_with_pack(&entries, owner.pack.as_deref(), &next, BLOB_B, false);
    assert!(file(6, "bin").is_file() && file(6, "idx").is_file());
    drop(owner);
    let reopened = disk(&scratch.0, A);
    assert!(matches!(read(&reopened, &kept), Found::Blob(ref blob) if &**blob == BLOB_A));
    assert!(matches!(read(&reopened, &next), Found::Blob(ref blob) if &**blob == BLOB_B));
}

/// Another program holds a pack with a torn tail, so the tail cannot be cut
/// off: the pack is read all the same, new records go to the next one, and the
/// open after that cuts the tail.
#[cfg(windows)]
#[test]
fn a_torn_pack_another_program_holds_is_still_read() {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;
    let scratch = Scratch::new();
    let (first, second) = (pso_named(b"held-1"), pso_named(b"held-2"));
    let entries = {
        let store = disk(&scratch.0, A);
        let entries = store.entries.clone().unwrap();
        write_with_pack(&entries, store.pack.as_deref(), &first, BLOB_A, false);
        entries
    };
    let bin = entries.join("pack-0000.bin");
    let clean = fs::metadata(&bin).unwrap().len();
    fs::OpenOptions::new().append(true).open(&bin).unwrap().write_all(&[0x5A; 29]).unwrap();
    let held = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&bin).unwrap();

    {
        let store = disk(&scratch.0, A);
        assert!(!store.pack.as_ref().unwrap().is_locked_fallback());
        assert_eq!(fs::metadata(&bin).unwrap().len(), clean + 29);
        assert!(store.on_disk(&first));
        assert!(matches!(read(&store, &first), Found::Blob(ref blob) if &**blob == BLOB_A));
        write_with_pack(&entries, store.pack.as_deref(), &second, BLOB_B, false);
        assert!(matches!(read(&store, &second), Found::Blob(ref blob) if &**blob == BLOB_B));
    }
    assert_eq!(fs::metadata(&bin).unwrap().len(), clean + 29, "nothing follows a torn tail");
    assert!(entries.join("pack-0001.bin").is_file());

    drop(held);
    let store = disk(&scratch.0, A);
    assert_eq!(fs::metadata(&bin).unwrap().len(), clean);
    assert!(matches!(read(&store, &first), Found::Blob(ref blob) if &**blob == BLOB_A));
    assert!(matches!(read(&store, &second), Found::Blob(ref blob) if &**blob == BLOB_B));
}

/// A pack whose index is missing or broken goes away with all its data. The
/// log names it, once, so a cache that is suddenly made again is explained;
/// a pack that held no data goes without a word.
#[test]
fn a_pack_removed_with_its_data_is_named_in_the_log() {
    use tracing::span::{Attributes, Id, Record};

    /// The text and the path of every warning about the packs.
    struct Warnings(Arc<Mutex<Vec<(String, String)>>>);

    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            #[derive(Default)]
            struct Fields(String, String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    match field.name() {
                        "message" => self.0 = format!("{value:?}"),
                        "path" => self.1 = format!("{value:?}"),
                        _ => {}
                    }
                }
            }
            let mut fields = Fields::default();
            event.record(&mut fields);
            if fields.0.contains("packfile") {
                self.0.lock().unwrap().push((fields.0, fields.1));
            }
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    let scratch = Scratch::new();
    let kept = pso_named(b"named-kept");
    let entries = {
        let store = disk(&scratch.0, A);
        let entries = store.entries.clone().unwrap();
        write_with_pack(&entries, store.pack.as_deref(), &kept, BLOB_A, false);
        entries
    };
    let file = |id: u32, ext: &str| entries.join(format!("pack-{id:04}.{ext}"));
    let whole = fs::read(file(0, "bin")).unwrap();
    let idx_magic = fs::read(file(0, "idx")).unwrap()[..8].to_vec();
    // 1: a whole record, its index lost. 2: the same with a broken index.
    // 3: made, but nothing written. 4: an index without data.
    fs::write(file(1, "bin"), &whole).unwrap();
    fs::write(file(2, "bin"), &whole).unwrap();
    fs::write(file(2, "idx"), [0x5Au8; 64]).unwrap();
    fs::write(file(3, "bin"), &whole[..16]).unwrap();
    fs::write(file(3, "idx"), &idx_magic).unwrap();
    fs::write(file(4, "idx"), &idx_magic).unwrap();

    let open = || {
        let said = Arc::new(Mutex::new(Vec::new()));
        let store = tracing::subscriber::with_default(Warnings(Arc::clone(&said)), || {
            disk(&scratch.0, A)
        });
        assert!(matches!(read(&store, &kept), Found::Blob(ref blob) if &**blob == BLOB_A));
        said.lock().unwrap().clone()
    };

    let lock = pack::acquire_pack_lock(&entries).expect("the lock is free");
    assert_eq!(open(), [], "a process without the lock removes nothing");
    drop(lock);

    let removed = "pipeline blobs: removing a packfile no index record stands for; its blobs are made again";
    assert_eq!(
        open(),
        [1, 2].map(|id| (removed.to_owned(), file(id, "bin").display().to_string())),
    );
    for id in 1..=4 {
        assert!(!file(id, "bin").exists() && !file(id, "idx").exists(), "pack {id}");
    }
    assert_eq!(open(), [], "nothing is left to name");
}
