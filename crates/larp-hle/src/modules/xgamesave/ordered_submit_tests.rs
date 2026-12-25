use super::*;
fn synthetic(name: &str, data: &[u8], dir: &Path) -> Update {
    Update {
        dir: dir.to_owned(),
        name: name.into(),
        display: None,
        changes: vec![("checkpoint".into(), Some(data.to_vec()))],
    }
}
fn block() -> *mut AsyncBlock {
    give(AsyncBlock {
        queue: std::ptr::null(),
        context: std::ptr::null_mut(),
        callback: None,
        internal: [0; 4],
    })
}
fn wait(b: *mut AsyncBlock) -> HRESULT {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let hr = xasync::XAsyncGetStatus(b, false);
        if hr != xasync::E_PENDING {
            return hr;
        }
        assert!(Instant::now() < until, "save worker didn't complete");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn admitted_save_is_pending_before_disk_and_owns_its_description() {
    // Fresh process: preserve the caller's switch state and do not mutate a
    // process-wide env variable while unrelated tests are running.
    if std::env::var_os("XGAMESAVE_FIFO_TEST_CHILD").is_none() {
        let name = format!(
            "{}::admitted_save_is_pending_before_disk_and_owns_its_description",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env("LARP_ASYNC_SAVE_COMMITS", "1")
            .env("XGAMESAVE_FIFO_TEST_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    assert!(*ASYNC_COMMITS);
    let root = crash_tests::scratch("bounded-snapshot");
    std::fs::create_dir_all(&root).unwrap();
    let name = "slot";
    let dir = container_dir(&root, name);
    let update = give(UpdateHandle::new(synthetic(name, b"old", &dir)));
    let first = block();
    let second = block();
    let raw = raw_saves_lock();
    let this = std::ptr::null();
    assert_eq!(submit_async(this, update, first), S_OK);
    assert_eq!(xasync::XAsyncGetStatus(first, false), xasync::E_PENDING);
    assert!(!dir.exists(), "caller must not perform save writes");
    // The real read registers its own turn between the two submissions.
    let waiter = Container {
        dir: dir.clone(),
        name: name.into(),
    };
    let observer = std::thread::spawn(move || read(&waiter, None));
    let until = Instant::now() + Duration::from_secs(60);
    while SAVE_FIFO.queued() != 2 {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    // The large immutable payload allocation must not be copied by a later
    // change to this handle. Compare allocations, not just decoded bytes.
    let first_blob = match get(update).unwrap() {
        UpdateHandle::Shared(u) => Arc::clone(u.changes[0].1.as_ref().unwrap()),
        _ => unreachable!(),
    };
    // Mutate and resubmit the same handle. Cancellation ends only the wait
    // for first; it does not cancel the accepted write or signal second.
    assert_eq!(
        write_blob(this, update, c"new".as_ptr(), b"later".as_ptr(), 5),
        S_OK
    );
    match get(update).unwrap() {
        UpdateHandle::Shared(u) => {
            assert!(Arc::ptr_eq(&first_blob, u.changes[0].1.as_ref().unwrap()))
        }
        _ => unreachable!(),
    }
    drop(first_blob);
    assert_eq!(submit_async(this, update, second), S_OK);
    close_update(this, update);
    xasync::XAsyncCancel(first);
    assert_eq!(xasync::XAsyncGetStatus(first, false), xasync::E_ABORT);
    assert_eq!(xasync::XAsyncGetStatus(second, false), xasync::E_PENDING);
    drop(raw);
    assert_eq!(
        observer.join().unwrap().unwrap(),
        [("checkpoint".into(), b"old".to_vec())]
    );
    assert_eq!(wait(second), S_OK);
    let container = Container {
        dir: dir.clone(),
        name: name.into(),
    };
    assert_eq!(
        read(&container, None).unwrap(),
        [
            ("checkpoint".into(), b"old".to_vec()),
            ("new".into(), b"later".to_vec())
        ]
    );
    assert!(dir.join("v2").is_dir(), "both FIFO writes committed");
    // Reject new version 3 while a real Windows handle excludes reads of
    // the committed manifest. A failed worker cannot displace version 2.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("v2/manifest"))
            .unwrap();
        let bad = give(UpdateHandle::new(synthetic(name, b"failed", &dir)));
        let failed = block();
        assert_eq!(submit_async(this, bad, failed), S_OK);
        close_update(this, bad);
        assert_eq!(wait(failed), NO_ACCESS);
        drop(lock);
        assert_eq!(read(&container, None).unwrap()[0].1, b"old");
        assert!(!dir.join("v3").exists());
        take(failed);
    }

    // A callback may make a synchronous read on the same thread while a
    // newer write is already queued. It must not be running under our turn.
    struct Observe {
        container: Container,
        done: std::sync::mpsc::Sender<Vec<u8>>,
    }
    extern "system" fn after(b: *mut AsyncBlock) {
        // SAFETY: this test owns both arguments until receipt.
        let ctx = unsafe { &*((*b).context.cast::<Observe>()) };
        let visible = read(&ctx.container, None)
            .ok()
            .and_then(|v| v.into_iter().find(|(k, _)| k == "checkpoint"))
            .map(|(_, data)| data)
            .unwrap_or_default();
        let done = ctx.done.clone();
        let _ = done.send(visible);
    }
    let (sent, received) = std::sync::mpsc::channel();
    let ctx = give(Observe {
        container: Container {
            dir: dir.clone(),
            name: name.into(),
        },
        done: sent,
    });
    let mut q = std::ptr::null();
    assert_eq!(xasync::XTaskQueueCreate(3, 3, &mut q), S_OK);
    let cb = give(AsyncBlock {
        queue: q,
        context: ctx.cast(),
        callback: Some(after),
        internal: [0; 4],
    });
    let latest = block();
    let a = give(UpdateHandle::new(synthetic(name, b"before", &dir)));
    let b = give(UpdateHandle::new(synthetic(name, b"latest", &dir)));
    let raw = raw_saves_lock();
    assert_eq!(submit_async(this, a, cb), S_OK);
    assert_eq!(submit_async(this, b, latest), S_OK);
    close_update(this, a);
    close_update(this, b);
    drop(raw);
    assert_eq!(
        received.recv_timeout(Duration::from_secs(60)).unwrap(),
        b"latest"
    );
    assert_eq!(wait(latest), S_OK);
    assert_eq!(wait(cb), S_OK);
    take(ctx);
    take(cb);
    take(latest);
    xasync::XTaskQueueCloseHandle(q);
    let p = Provider { root: root.clone() };
    assert!(p.remaining() < QUOTA);
    assert_eq!(delete(&root, name), S_OK);
    assert_eq!(read(&container, None), Err(BLOB_NOT_FOUND));
    delete_quota_capacity_and_shutdown(&root, name, &dir);
    take(first);
    take(second);
    std::fs::remove_dir_all(&root).unwrap();
}

fn wait_for_arrivals(count: usize) {
    let end = Instant::now() + Duration::from_secs(60);
    while SAVE_FIFO.queued() != count {
        assert!(
            Instant::now() < end,
            "synchronous observer did not enter the FIFO"
        );
        std::thread::yield_now();
    }
}

fn delete_quota_capacity_and_shutdown(root: &Path, name: &'static str, dir: &Path) {
    let space = storage::disk_free(root).unwrap_or(0);
    let this = std::ptr::null();
    let raw = raw_saves_lock();
    let u = give(UpdateHandle::new(synthetic(name, b"snapshot", dir)));
    let mut admitted = Vec::new();
    let first = block();
    assert_eq!(submit_async(this, u, first), S_OK);
    admitted.push(first);
    let delete_root = root.to_owned();
    let del = std::thread::spawn(move || delete(&delete_root, name));
    wait_for_arrivals(2);
    let p = Provider {
        root: root.to_owned(),
    };
    let quota = std::thread::spawn(move || p.remaining());
    wait_for_arrivals(3);
    for _ in 0..3 {
        let b = block();
        assert_eq!(submit_async(this, u, b), S_OK);
        admitted.push(b);
    }
    // One past the bound, and one made while the title ends, are not refused:
    // the title's thread writes each in its turn, as without the switch.
    let here = |data: &'static [u8]| {
        let dir = dir.to_owned();
        std::thread::spawn(move || {
            let u = give(UpdateHandle::new(synthetic(name, data, &dir)));
            let b = block();
            assert_eq!(submit_async(std::ptr::null(), u, b), S_OK);
            let hr = xasync::XAsyncGetStatus(b, false);
            close_update(std::ptr::null(), u);
            take(b);
            hr
        })
    };
    let busy = here(b"past the bound");
    wait_for_arrivals(7);
    let (active, bytes) = SAVE_FIFO.seal_and_drain(Duration::ZERO).unwrap_err();
    assert_eq!(active, 4, "what the title's own thread writes is not queued");
    assert!(bytes >= 4 * 8);
    let sealed = here(b"while ending");
    wait_for_arrivals(8);
    close_update(this, u);
    drop(raw);
    assert_eq!(del.join().unwrap(), S_OK);
    let reported = quota.join().unwrap();
    // On a volume with ample disk, quota must be completely clear at this
    // exact turn after delete and before the three recreating writes.
    if space > QUOTA * 2 {
        assert_eq!(reported, QUOTA);
    } else {
        assert!(reported <= QUOTA);
    }
    assert_eq!(busy.join().unwrap(), S_OK);
    assert_eq!(sealed.join().unwrap(), S_OK);
    // The exit waits two seconds; a busy test machine may need longer for the three writes.
    drain_pending_commits();
    assert_eq!(SAVE_FIFO.seal_and_drain(Duration::from_secs(60)), Ok(()));
    for b in admitted {
        assert_eq!(wait(b), S_OK);
        take(b);
    }
    assert!(
        dir.join("v5").is_dir(),
        "three admissions and the title's own two writes followed delete"
    );
    assert!(!dir.join("v6").exists());
    let c = Container {
        dir: dir.to_owned(),
        name: name.into(),
    };
    assert_eq!(
        read(&c, None).unwrap(),
        [("checkpoint".into(), b"while ending".to_vec())]
    );
}

#[test]
fn snapshot_bound_includes_padding_for_small_shared_blobs() {
    // All headers/capacities are equal in the two descriptions. The only
    // difference charged here must be the full padded Rust allocation for
    // each Arc<[u8]>, before allocator-specific overhead.
    fn example(len: usize, count: usize, populated: bool) -> Update<Arc<[u8]>> {
        Update {
            dir: PathBuf::new(),
            name: String::new(),
            display: None,
            changes: (0..count)
                .map(|_| {
                    (
                        String::new(),
                        populated.then(|| Arc::<[u8]>::from(vec![0u8; len])),
                    )
                })
                .collect(),
        }
    }
    let word = size_of::<std::sync::atomic::AtomicUsize>();
    for len in [0, 1, 7, 8, 9, 16, 17] {
        let empty = snapshot_bytes(&example(len, 1, false)).unwrap();
        let data = snapshot_bytes(&example(len, 1, true)).unwrap();
        assert_eq!(
            data - empty,
            2 * word + len.div_ceil(word) * word,
            "payload {len}"
        );
    }
    let count = 2048;
    let empty = snapshot_bytes(&example(1, count, false)).unwrap();
    let size = snapshot_bytes(&example(1, count, true)).unwrap();
    let required = empty + count * 3 * word;
    assert_eq!(size, required);
    let fifo = fifo::Fifo::new(1, required - 1);
    assert_eq!(fifo.reserve(size).err(), Some(fifo::Refused::Busy));
    let enough = fifo::Fifo::new(1, required);
    assert!(enough.reserve(size).is_ok());
}
