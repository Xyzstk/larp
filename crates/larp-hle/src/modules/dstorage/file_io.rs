//! Per-open source metadata and independently reopened reader handles.
//! No cache spans different archive opens or volume identities.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// A successful identity query already includes the immutable length of the
/// read-only open archive. Errors are not cached; the first read can retry.
pub(super) fn cached_length(known: Option<u64>) -> OnceLock<u64> {
    known.map_or_else(OnceLock::new, OnceLock::from)
}

pub(super) fn length<E>(cached: &OnceLock<u64>, query: impl FnOnce() -> Result<u64, E>) -> Result<u64, E> {
    if let Some(&len) = cached.get() {
        return Ok(len);
    }
    let len = query()?;
    Ok(*cached.get_or_init(|| len))
}

/// Exists only on a drive known not to pay a seek penalty. Once a reopen
/// fails, existing idle/in-flight readers are still usable but no more
/// readers are opened. The mutex only protects the idle list, never IO.
pub(super) struct ReaderPool<T> {
    idle: Mutex<Vec<T>>,
    no_reopen: AtomicBool,
}

impl<T> ReaderPool<T> {
    pub fn for_drive(seeks: Option<bool>) -> Option<Self> {
        (seeks == Some(false)).then(|| Self {
            idle: Mutex::new(Vec::new()),
            no_reopen: AtomicBool::new(false),
        })
    }

    pub fn take<E>(&self, reopen: impl FnOnce() -> Result<T, E>, failed: impl FnOnce(E)) -> Option<T> {
        if let Some(reader) = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Some(reader);
        }
        if self.no_reopen.load(Relaxed) {
            return None;
        }
        match reopen() {
            Ok(reader) => Some(reader),
            Err(error) => {
                if !self.no_reopen.swap(true, Relaxed) {
                    failed(error);
                }
                None
            }
        }
    }

    pub fn put(&self, reader: T) {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).push(reader);
    }

    #[cfg(test)]
    pub fn idle_len(&self) -> usize {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub fn reopen_disabled(&self) -> bool {
        self.no_reopen.load(Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn known_archive_length_never_queries_again_including_empty_file() {
        for len in [0, 4096, u64::MAX] {
            let cache = cached_length(Some(len));
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    let cache = &cache;
                    scope.spawn(move || {
                        assert_eq!(length::<()>(cache, || panic!("duplicate metadata query")), Ok(len));
                    });
                }
            });
        }
    }

    #[test]
    fn unavailable_metadata_can_retry_and_then_becomes_cached() {
        let cache = cached_length(None);
        assert_eq!(length(&cache, || Err::<u64, _>("late metadata")), Err("late metadata"));
        assert_eq!(cache.get(), None);
        assert_eq!(length(&cache, || Ok::<u64, &str>(42)), Ok(42));
        assert_eq!(length::<()>(&cache, || panic!("duplicate metadata query")), Ok(42));
    }

    #[test]
    fn seeking_and_unknown_drives_have_no_reader_pool() {
        assert!(ReaderPool::<u64>::for_drive(Some(true)).is_none());
        assert!(ReaderPool::<u64>::for_drive(None).is_none());
        assert!(ReaderPool::<u64>::for_drive(Some(false)).is_some());
    }

    #[test]
    fn failed_reopen_does_not_discard_handles_returned_after_failure() {
        let pool = ReaderPool::for_drive(Some(false)).unwrap();
        let failures = Cell::new(0);
        let a = pool.take(|| Ok::<_, ()>(1), |_| panic!("unexpected failure")).unwrap();
        assert_eq!(pool.take(|| Err("reopen failed"), |e| {
            assert_eq!(e, "reopen failed");
            failures.set(failures.get() + 1);
        }), None);
        assert!(pool.reopen_disabled());
        pool.put(a);
        let no_open = || -> Result<u64, ()> { panic!("reopening after failure") };
        assert_eq!(pool.take(no_open, |_| panic!("duplicate warning")), Some(1));
        assert_eq!(pool.take(no_open, |_| panic!("duplicate warning")), None);
        assert_eq!(failures.get(), 1);
    }

    #[test]
    fn an_in_progress_reopen_does_not_hold_the_idle_list_lock() {
        let pool = ReaderPool::for_drive(Some(false)).unwrap();
        std::thread::scope(|scope| {
            let (entered, wait) = std::sync::mpsc::channel();
            let (finish, end) = std::sync::mpsc::channel();
            let pool_ref = &pool;
            let opener = scope.spawn(move || pool_ref.take(|| {
                entered.send(()).unwrap();
                end.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
                Ok::<_, ()>(5)
            }, |_| panic!("unexpected failure")));
            wait.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            pool.put(3);
            assert_eq!(pool.take(|| panic!("must use idle reader"), |_: ()| panic!()), Some(3));
            finish.send(()).unwrap();
            assert_eq!(opener.join().unwrap(), Some(5));
        });
        assert_eq!(pool.idle_len(), 0);
    }

    /// Component-only comparison of the old never-reopen empty lock/pop
    /// and the new absent pool. No disk or game work.
    #[test]
    #[ignore]
    fn never_reopen_selection_cost() {
        use std::{hint::black_box, time::Instant};
        const N: usize = 1_000_000;
        let old = Mutex::new(Vec::<u64>::new());
        let disabled = AtomicBool::new(true);
        let new = ReaderPool::<u64>::for_drive(Some(true));
        let fast = || {
            let start = Instant::now();
            for _ in 0..N {
                assert!(black_box(black_box(&new).as_ref().and_then(|p|
                    p.take(|| -> Result<u64, ()> { panic!("should not reopen") }, |_| panic!()))).is_none());
            }
            start.elapsed().as_nanos() / N as u128
        };
        let slow = || {
            let start = Instant::now();
            for _ in 0..N {
                assert!(black_box(black_box(&old).lock().unwrap().pop()).is_none());
                assert!(black_box(&disabled).load(Relaxed));
            }
            start.elapsed().as_nanos() / N as u128
        };
        let (mut before, mut after) = ([0; 7], [0; 7]);
        for i in 0..7 {
            if i % 2 == 0 { before[i] = slow(); after[i] = fast(); }
            else { after[i] = fast(); before[i] = slow(); }
        }
        before.sort_unstable(); after.sort_unstable();
        eprintln!("never-reopen old {}/{}/{} -> absent pool {}/{}/{} ns/selection",
            before[0], before[3], before[6], after[0], after[3], after[6]);
    }
}
