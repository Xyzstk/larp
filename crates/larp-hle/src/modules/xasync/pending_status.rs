use super::*;

/// Register a no-result operation before `prepare` accepts its owned work.
/// Reusing a busy block never accepts a job. Preparing/dispatching a job
/// may fail: retire only the original call and drop its captured resources
/// before running a completion routine. Neither path publishes early success.
pub(crate) fn pending_status<W>(
    block: *mut AsyncBlock,
    identity: *const c_void,
    prepare: impl FnOnce() -> Result<W, HRESULT>,
) -> HRESULT
where
    W: FnOnce() -> HRESULT + Send + 'static,
{
    pending_status_on(
        block,
        identity,
        || {
            prepare().map(|work| {
                move || {
                    larp_tracy::thread_name("xasync: game save");
                    super::super::placement::title_thread();
                    work()
                }
            })
        },
        |job| {
            std::thread::Builder::new()
                .name("XGameSave commit".into())
                .spawn(job)
                .map(|_| ())
                .map_err(|_| E_OUTOFMEMORY)
        },
    )
}

fn pending_status_on<W>(
    block: *mut AsyncBlock,
    identity: *const c_void,
    prepare: impl FnOnce() -> Result<W, HRESULT>,
    dispatch: impl FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), HRESULT>,
) -> HRESULT
where
    W: FnOnce() -> HRESULT + Send + 'static,
{
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        if op == OP_CLEANUP {
            // SAFETY: exactly one raw strong reference belongs to this provider.
            let context = unsafe { (*data).context.cast::<()>() };
            drop(unsafe { Arc::from_raw(context) });
        }
        S_OK
    }
    // A live allocation identity, not just a block address. Keep this owner
    // through begin, rejection, and worker dispatch, even if a concurrent
    // cancel finishes the first call and the title immediately reuses its block.
    let identity_token = Arc::new(());
    let context = Arc::into_raw(identity_token.clone());
    let hr = XAsyncBegin(
        block,
        context.cast_mut().cast(),
        identity,
        std::ptr::null(),
        Some(provider),
    );
    if hr < 0 {
        // Refused before registration: the provider will not receive CLEANUP.
        drop(unsafe { Arc::from_raw(context) });
        return hr;
    }
    let id = context as usize;
    let address = block as usize;
    let dispatched = prepare().and_then(|work| {
        let worker_token = identity_token.clone();
        dispatch(Box::new(move || {
            // FnOnce releases the save's turn and snapshot before this can
            // invoke an immediate title completion (which may call us again).
            // In an unwinding build an unexpected worker failure releases
            // the owned work before failing its call. Never wrap a title
            // completion routine or leave an accepted operation pending.
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(E_FAIL);
            complete_with_context(
                address as *mut AsyncBlock,
                Arc::as_ptr(&worker_token) as usize,
                result,
                0,
            );
        }))
    });
    if let Err(hr) = dispatched {
        complete_with_context(block, id, hr, 0);
    }
    S_OK
}

#[cfg(test)]
mod pending_save_tests {
    use super::*;
    fn block() -> AsyncBlock {
        AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        }
    }

    #[test]
    fn cancelled_write_finishes_without_signalling_a_reused_block() {
        let mut b = block();
        let id = std::ptr::null();
        let mut tasks: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        let writes = Arc::new(AtomicUsize::new(0));
        let copy = writes.clone();
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(move || {
                    copy.fetch_add(1, Ordering::SeqCst);
                    S_OK
                }),
                |f| {
                    tasks.push(f);
                    Ok(())
                }
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut b, false), E_PENDING);
        XAsyncCancel(&mut b);
        assert_eq!(XAsyncGetStatus(&mut b, false), E_ABORT);
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(|| E_FAIL),
                |f| {
                    tasks.push(f);
                    Ok(())
                }
            ),
            S_OK
        );
        tasks.remove(0)();
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(XAsyncGetStatus(&mut b, false), E_PENDING);
        tasks.remove(0)();
        assert_eq!(XAsyncGetStatus(&mut b, false), E_FAIL);
    }

    #[test]
    fn invalid_block_or_dispatch_failure_never_commits() {
        let mut b = block();
        let id = std::ptr::null();
        let mut tasks = Vec::new();
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(|| S_OK),
                |f| {
                    tasks.push(f);
                    Ok(())
                }
            ),
            S_OK
        );
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || -> Result<fn() -> HRESULT, _> {
                    panic!("busy block must not accept a snapshot")
                },
                |_| unreachable!()
            ),
            E_INVALIDARG
        );
        tasks.pop().unwrap()();
        let held = Arc::new(());
        let snapshot = held.clone();
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(move || {
                    drop(snapshot);
                    panic!("failed dispatch must not write")
                }),
                |_| Err(E_OUTOFMEMORY)
            ),
            S_OK
        );
        assert_eq!(Arc::strong_count(&held), 1);
        assert_eq!(XAsyncGetStatus(&mut b, false), E_OUTOFMEMORY);
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Err::<fn() -> HRESULT, _>(E_FAIL),
                |_| unreachable!()
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut b, false), E_FAIL);
    }
    #[cfg(panic = "unwind")]
    #[test]
    fn panicking_work_releases_its_snapshot_and_finishes_only_its_call() {
        let id = std::ptr::null();
        let mut b = block();
        let owner = Arc::new(());
        let captured = owner.clone();
        let mut tasks = Vec::new();
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(move || {
                    let _snapshot = captured;
                    panic!("injected worker failure, no file touched")
                }),
                |f| {
                    tasks.push(f);
                    Ok(())
                }
            ),
            S_OK
        );
        let caught =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(tasks.pop().unwrap())).is_err();
        let hr = XAsyncGetStatus(&mut b, false);
        if hr == E_PENDING {
            XAsyncCancel(&mut b);
        }
        assert_eq!((caught, hr, Arc::strong_count(&owner)), (false, E_FAIL, 1));
        assert_eq!(
            pending_status_on(
                &mut b,
                id,
                || Ok(|| S_OK),
                |f| {
                    tasks.push(f);
                    Ok(())
                }
            ),
            S_OK
        );
        tasks.pop().unwrap()();
        assert_eq!(XAsyncGetStatus(&mut b, false), S_OK);
    }
}
