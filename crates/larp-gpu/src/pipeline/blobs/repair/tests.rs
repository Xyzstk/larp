use super::*;

use super::super::tests::Scratch;

const KEY: [u8; 16] = [1; 16];
const OLD: [u8; 16] = [2; 16];
const NEW: [u8; 16] = [3; 16];
const GOOD: &[u8] = b"compatible replacement bytes";
fn symlink_creation_unavailable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
    ) || (cfg!(windows) && error.raw_os_error() == Some(1314))
}

#[test]
fn symlink_creation_unavailable_recognizes_capability_errors() {
    assert!(symlink_creation_unavailable(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )));
    assert!(symlink_creation_unavailable(&std::io::Error::from(
        std::io::ErrorKind::Unsupported,
    )));
    #[cfg(windows)]
    assert!(symlink_creation_unavailable(
        &std::io::Error::from_raw_os_error(1314)
    ));
    assert!(!symlink_creation_unavailable(&std::io::Error::new(
        std::io::ErrorKind::Other,
        "unexpected symlink failure",
    )));
}
fn raw(key: &[u8; 16], prior: &[u8; 16], blob: &[u8]) -> Vec<u8> {
    [header(key, prior, blob).as_slice(), blob].concat()
}

#[test]
fn repair_directory_symlink_race_never_creates_target() {
    let dir = Scratch::new();
    let repair_dir = directory(&dir.0);
    let target = dir.0.join("missing-repair-target");
    let mut link_result = None;
    let result = ensure_repair_directory(&repair_dir, || {
        link_result = Some({
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target, &repair_dir)
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_dir(&target, &repair_dir)
            }
        });
    });
    let link_result = link_result.expect("missing directory must reach the create hook");
    if let Err(error) = link_result {
        if symlink_creation_unavailable(&error) {
            return;
        }
        panic!("could not create dangling repair-directory symlink: {error}");
    }

    assert!(
        result.is_err(),
        "a symlink installed after the metadata check must be rejected"
    );
    assert!(
        !target.exists(),
        "repair writer followed a symlink installed between check and create"
    );
}

#[test]
fn same_key_and_predecessor_required_on_each_reopen() {
    let dir = Scratch::new();
    assert!(matches!(
        write(&dir.0, &KEY, &OLD, GOOD).unwrap(),
        Written::Published(_)
    ));
    // No persistent Store/PackStore object is reused between calls.
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
    assert_eq!(read(&dir.0, &KEY, None).unwrap().bytes, GOOD);
    assert!(read(&dir.0, &KEY, Some(NEW)).is_none());
    assert!(read(&dir.0, &[4; 16], Some(OLD)).is_none());
    // Copy an intact frame into another name: key is inside the checksum.
    fs::copy(
        directory(&dir.0).join(name(&KEY)),
        directory(&dir.0).join(name(&[4; 16])),
    )
    .unwrap();
    assert!(read(&dir.0, &[4; 16], Some(OLD)).is_none());
}

#[test]
fn torn_and_corrupt_frames_never_shadow_a_pack() {
    let valid = raw(&KEY, &OLD, GOOD);
    assert_eq!(decode(valid.clone(), &KEY).unwrap().bytes, GOOD);
    for n in 0..valid.len() {
        assert!(
            decode(valid[..n].to_vec(), &KEY).is_none(),
            "prefix length {n}"
        );
    }
    for i in [0, 8, 24, 40, PREFIX, HEADER, valid.len() - 1] {
        let mut bad = valid.clone();
        bad[i] ^= 1;
        assert!(decode(bad, &KEY).is_none(), "corrupted byte {i}");
    }
    let mut extended = valid.clone();
    extended.push(0);
    assert!(decode(extended, &KEY).is_none());
    let dir = Scratch::new();
    let root = directory(&dir.0);
    fs::create_dir(&root).unwrap();
    fs::write(root.join(name(&KEY)), &valid[..valid.len() - 1]).unwrap();
    assert!(read(&dir.0, &KEY, Some(OLD)).is_none());
    assert!(matches!(
        write(&dir.0, &KEY, &OLD, GOOD).unwrap(),
        Written::Published(_)
    ));
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
}

#[test]
fn repeated_same_predecessor_repairs_replace_one_file() {
    let dir = Scratch::new();
    for i in 0..50u8 {
        let v = [i; 32];
        assert!(matches!(
            write(&dir.0, &KEY, &OLD, &v).unwrap(),
            Written::Published(_)
        ));
        assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, v);
    }
    let files = fs::read_dir(directory(&dir.0))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != LOCK)
        .collect::<Vec<_>>();
    assert_eq!(files, vec![std::ffi::OsString::from(name(&KEY))]);
}

#[test]
fn different_predecessor_peer_cannot_overwrite_existing_valid_repair() {
    let dir = Scratch::new();
    assert!(matches!(
        write(&dir.0, &KEY, &NEW, GOOD).unwrap(),
        Written::Published(_)
    ));
    assert_eq!(
        write(&dir.0, &KEY, &OLD, b"stale peer").unwrap(),
        Written::Conflict
    );
    assert_eq!(read(&dir.0, &KEY, Some(NEW)).unwrap().bytes, GOOD);
    assert!(read(&dir.0, &KEY, Some(OLD)).is_none());
}

#[test]
fn budget_refusal_does_not_evict_or_overwrite_predecessor_repair() {
    let dir = Scratch::new();
    let cap = (HEADER + GOOD.len()) as u64;
    assert!(matches!(
        write_with_budget(&dir.0, &KEY, &OLD, GOOD, cap, 1).unwrap(),
        Written::Published(_)
    ));
    assert_eq!(
        write_with_budget(&dir.0, &[4; 16], &OLD, b"x", cap, 1).unwrap(),
        Written::Budget
    );
    assert_eq!(
        write_with_budget(&dir.0, &KEY, &OLD, &vec![0; GOOD.len() + 1], cap, 1).unwrap(),
        Written::Budget
    );
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
    assert!(read(&dir.0, &[4; 16], Some(OLD)).is_none());
    // A previous interrupted temp consumes the budget; never delete it or a
    // valid repair to "make room" automatically.
    fs::write(directory(&dir.0).join(".tmp-123-456"), b"x").unwrap();
    assert_eq!(
        write_with_budget(&dir.0, &KEY, &OLD, GOOD, cap, 1).unwrap(),
        Written::Budget
    );
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
}

#[test]
fn contention_never_destroys_published_record_and_temp_is_not_visible() {
    let dir = Scratch::new();
    assert!(matches!(
        write(&dir.0, &KEY, &OLD, GOOD).unwrap(),
        Written::Published(_)
    ));
    let root = directory(&dir.0);
    let lock = super::super::pack::acquire_pack_lock(&root).unwrap();
    assert_eq!(write(&dir.0, &KEY, &OLD, b"other").unwrap(), Written::Busy);
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
    drop(lock);
    // A fully written but unrenamed temporary file is not a published repair.
    fs::write(root.join(".tmp-555-555"), raw(&KEY, &OLD, b"unpublished")).unwrap();
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
}

#[test]
fn concurrent_duplicate_repairs_publish_at_most_one_file_and_never_partial_bytes() {
    use std::{sync::Barrier, thread};
    let dir = Scratch::new();
    let ready = Barrier::new(4);
    let outcomes = thread::scope(|s| {
        let mut threads = Vec::new();
        for i in 0..4u8 {
            let scope = &dir.0;
            let ready = &ready;
            threads.push(s.spawn(move || {
                ready.wait();
                (i, write(scope, &KEY, &OLD, &[i; 64]).unwrap())
            }));
        }
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    let published = outcomes
        .iter()
        .filter_map(|(i, w)| matches!(w, Written::Published(_)).then_some(*i))
        .collect::<Vec<_>>();
    assert!(!published.is_empty());
    assert!(
        outcomes
            .iter()
            .all(|(_, w)| matches!(w, Written::Published(_) | Written::Busy))
    );
    let final_blob = read(&dir.0, &KEY, Some(OLD)).unwrap().bytes;
    assert!(published.iter().any(|i| final_blob == vec![*i; 64]));
    let files = fs::read_dir(directory(&dir.0))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != LOCK)
        .count();
    assert_eq!(files, 1);
}

/// A lock that cannot be opened is an error with its reason, not `Busy`.
#[test]
fn a_lock_that_cannot_be_opened_is_not_reported_as_busy() {
    let dir = Scratch::new();
    let root = directory(&dir.0);
    fs::create_dir_all(root.join(LOCK)).unwrap();
    assert!(super::super::pack::try_pack_lock(&root).is_err());
    assert!(super::super::pack::acquire_pack_lock(&root).is_none());
    assert!(write(&dir.0, &KEY, &OLD, GOOD).is_err());
}

/// The two writer threads of one process take turns: a repair for another key
/// is not lost because its neighbour holds the directory's lock.
#[test]
fn concurrent_repairs_of_different_keys_are_all_published() {
    use std::{sync::Barrier, thread};
    const EACH: u8 = 50;
    let dir = Scratch::new();
    let ready = Barrier::new(2);
    let key = |writer: u8, n: u8| [[writer; 8], [n; 8]].concat().try_into().unwrap();
    let busy: usize = thread::scope(|s| {
        let writers = [1u8, 2].map(|writer| {
            let (scope, ready) = (&dir.0, &ready);
            s.spawn(move || {
                ready.wait();
                (0..EACH)
                    .filter(|n| write(scope, &key(writer, *n), &OLD, &[*n; 64]).unwrap() == Written::Busy)
                    .count()
            })
        });
        writers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    assert_eq!(busy, 0, "of {} repairs", 2 * EACH);
    for writer in [1, 2] {
        for n in 0..EACH {
            assert_eq!(read(&dir.0, &key(writer, n), Some(OLD)).unwrap().bytes, [n; 64]);
        }
    }
}

#[cfg(windows)]
#[test]
fn failed_atomic_rename_preserves_previous_valid_repair() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Scratch::new();
    assert!(matches!(
        write(&dir.0, &KEY, &OLD, GOOD).unwrap(),
        Written::Published(_)
    ));
    let target = directory(&dir.0).join(name(&KEY));
    // FILE_SHARE_READ | FILE_SHARE_WRITE, deliberately no FILE_SHARE_DELETE:
    // another reader may still verify the bytes, but atomic replace fails.
    let reader = OpenOptions::new()
        .read(true)
        .share_mode(0x3)
        .open(&target)
        .unwrap();
    assert!(write(&dir.0, &KEY, &OLD, b"replacement denied by live reader").is_err());
    assert_eq!(read(&dir.0, &KEY, Some(OLD)).unwrap().bytes, GOOD);
    drop(reader);
    assert_eq!(
        fs::read_dir(directory(&dir.0))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != LOCK)
            .count(),
        1
    );
    assert!(matches!(
        write(&dir.0, &KEY, &OLD, b"after reader closed").unwrap(),
        Written::Published(_)
    ));
    assert_eq!(
        read(&dir.0, &KEY, Some(OLD)).unwrap().bytes,
        b"after reader closed"
    );
}
