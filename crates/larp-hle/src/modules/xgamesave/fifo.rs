//! Ordered admission for host save I/O. There is no queue lock across disk
//! access, worker dispatch, a title callback, or a previous provider's cleanup.
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refused {
    Busy,
    Sealed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Pending {
    pub(super) jobs: usize,
    pub(super) bytes: usize,
    pub(super) inline_writes: usize,
}

#[derive(Default)]
struct State {
    // Includes snapshots reserved while the XAsync instance is being registered,
    // waiting for an earlier turn, and actively committing.
    jobs: usize,
    bytes: usize,
    // Synchronous fallback writes that bypassed snapshot reservation. Kept separate
    // from `jobs`/`bytes` so they never consume snapshot capacity, while still
    // keeping `seal_and_drain` open until they finish.
    inline_writes: usize,
    sealed: bool,
    queue: VecDeque<Arc<()>>,
}

pub(super) struct Fifo {
    state: Mutex<State>,
    moved: Condvar,
    max_jobs: usize,
    max_bytes: usize,
}

impl Fifo {
    pub(super) fn new(max_jobs: usize, max_bytes: usize) -> Self {
        Self {
            state: Mutex::default(),
            moved: Condvar::new(),
            max_jobs,
            max_bytes,
        }
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.lock().queue.len()
    }
    #[cfg(test)]
    pub(super) fn pending(&self) -> Pending {
        let s = self.lock();
        Pending {
            jobs: s.jobs,
            bytes: s.bytes,
            inline_writes: s.inline_writes,
        }
    }
    /// Reserve snapshot ownership, not a filesystem turn. A refused block may
    /// run a previous provider's cleanup: it must never strand a FIFO ticket.
    fn reserve_locked(&self, s: &mut State, bytes: usize) -> Result<Permit<'_>, Refused> {
        if s.sealed {
            return Err(Refused::Sealed);
        }
        if s.jobs >= self.max_jobs || bytes > self.max_bytes - s.bytes {
            return Err(Refused::Busy);
        }
        s.jobs += 1;
        s.bytes += bytes;
        #[cfg(test)]
        super::latency_bench::reserved(s.jobs, s.bytes);
        Ok(Permit { fifo: self, bytes })
    }
    #[cfg(test)]
    pub(super) fn reserve(&self, bytes: usize) -> Result<Permit<'_>, Refused> {
        self.reserve_locked(&mut self.lock(), bytes)
    }

    /// Atomically account for either a retained snapshot or its synchronous
    /// fallback. A drain must not observe zero writes between refusing the
    /// snapshot and counting the inline transaction. No FIFO turn is taken here,
    /// so previous-provider cleanup during XAsync registration remains free to run.
    pub(super) fn admit(&self, bytes: Option<usize>) -> Admission<'_> {
        let mut s = self.lock();
        if let Some(bytes) = bytes
            && let Ok(permit) = self.reserve_locked(&mut s, bytes)
        {
            return Admission::Snapshot(permit);
        }
        // Inline writes don't consume snapshot bounds and are never refused,
        // even after a finished drain: the title may still run then.
        s.inline_writes += 1;
        Admission::Inline(InlineWrite { fifo: self })
    }

    fn enqueue(&self, s: &mut State) -> Turn<'_> {
        let token = Arc::new(());
        s.queue.push_back(token.clone());
        Turn { fifo: self, token }
    }
    pub(super) fn observer(&self) -> Turn<'_> {
        self.enqueue(&mut self.lock())
    }
    /// Wait for retained write snapshots and in-flight synchronous fallback writes,
    /// never for a title callback or observer. A timeout is incomplete; the caller
    /// must not announce a successful drain.
    pub(super) fn seal_and_drain(&self, limit: Duration) -> Result<(), Pending> {
        let mut s = self.lock();
        s.sealed = true;
        let (s, _) = self
            .moved
            .wait_timeout_while(s, limit, |v| v.jobs != 0 || v.inline_writes != 0)
            .unwrap_or_else(|e| e.into_inner());
        if s.jobs == 0 && s.inline_writes == 0 {
            Ok(())
        } else {
            Err(Pending {
                jobs: s.jobs,
                bytes: s.bytes,
                inline_writes: s.inline_writes,
            })
        }
    }
}

pub(super) enum Admission<'a> {
    Snapshot(Permit<'a>),
    Inline(InlineWrite<'a>),
}

pub(super) struct Permit<'a> {
    fifo: &'a Fifo,
    bytes: usize,
}
impl<'a> Permit<'a> {
    /// Successful activation (after XAsyncBegin validation) is the write's
    /// linearization point. Synchronous observers arrive in the same FIFO.
    pub(super) fn activate(&self) -> Result<Turn<'a>, Refused> {
        let mut s = self.fifo.lock();
        if s.sealed {
            return Err(Refused::Sealed);
        }
        Ok(self.fifo.enqueue(&mut s))
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut s = self.fifo.lock();
        s.jobs -= 1;
        s.bytes -= self.bytes;
        if s.sealed && s.jobs == 0 && s.inline_writes == 0 {
            self.fifo.moved.notify_all();
        }
    }
}

pub(super) struct InlineWrite<'a> {
    fifo: &'a Fifo,
}
impl Drop for InlineWrite<'_> {
    fn drop(&mut self) {
        let mut s = self.fifo.lock();
        s.inline_writes -= 1;
        if s.sealed && s.jobs == 0 && s.inline_writes == 0 {
            self.fifo.moved.notify_all();
        }
    }
}

pub(super) struct Turn<'a> {
    fifo: &'a Fifo,
    token: Arc<()>,
}
impl Turn<'_> {
    pub(super) fn wait(&self) {
        let _s = self
            .fifo
            .moved
            .wait_while(self.fifo.lock(), |s| {
                !s.queue
                    .front()
                    .is_some_and(|head| Arc::ptr_eq(&self.token, head))
            })
            .unwrap_or_else(|e| e.into_inner());
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut s = self.fifo.lock();
        let pos = s
            .queue
            .iter()
            .position(|v| Arc::ptr_eq(&self.token, v))
            .expect("only this turn releases its slot");
        s.queue.remove(pos);
        if pos == 0 {
            self.fifo.moved.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    #[test]
    fn both_bounds_include_prepared_active_and_queued_snapshots() {
        let q = Fifo::new(2, 20);
        let a = q.reserve(12).unwrap();
        assert_eq!(q.reserve(9).err(), Some(Refused::Busy));
        let turn = a.activate().unwrap();
        turn.wait();
        let b = q.reserve(8).unwrap();
        assert_eq!(q.reserve(0).err(), Some(Refused::Busy));
        drop(turn);
        assert!(
            q.reserve(1).is_err(),
            "finishing disk work alone is not dropping the snapshot"
        );
        drop(a);
        assert!(q.reserve(12).is_ok());
        drop(b);
        assert_eq!(q.lock().jobs, 0);
        assert_eq!(q.lock().bytes, 0);
    }
    #[test]
    fn observer_between_writes_cannot_overtake_a_preceding_commit() {
        let q = Fifo::new(3, 64);
        let a = q.reserve(5).unwrap();
        let first = a.activate().unwrap();
        let observe = q.observer();
        let b = q.reserve(8).unwrap();
        let last = b.activate().unwrap();
        let order = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            let order = &order;
            s.spawn(move || {
                last.wait();
                order.lock().unwrap().push(3);
                drop(last);
            });
            s.spawn(move || {
                observe.wait();
                order.lock().unwrap().push(2);
                drop(observe);
            });
            first.wait();
            order.lock().unwrap().push(1);
            drop(first);
        });
        assert_eq!(*order.lock().unwrap(), [1, 2, 3]);
    }
    #[test]
    fn rejected_dispatch_drops_a_middle_ticket_without_leaving_a_hole() {
        let q = Fifo::new(2, 16);
        let a = q.observer();
        let rejected = q.reserve(16).unwrap();
        let middle = rejected.activate().unwrap();
        let last = q.observer();
        drop(middle);
        drop(rejected);
        assert!(q.reserve(16).is_ok());
        drop(a);
        last.wait();
    }
    #[test]
    fn reentrant_observer_during_block_registration_cannot_deadlock() {
        let q = Fifo::new(2, 16);
        let admitted = q.reserve(8).unwrap();
        let previous_provider_cleanup = q.observer();
        previous_provider_cleanup.wait();
        drop(previous_provider_cleanup);
        let active = admitted.activate().unwrap();
        active.wait();
    }
    #[test]
    fn sealed_drain_is_timed_and_does_not_count_callbacks_or_observers() {
        let q = Fifo::new(2, 30);
        let reserve_only = q.reserve(7).unwrap();
        let job = q.reserve(17).unwrap();
        let t = job.activate().unwrap();
        assert_eq!(
            q.seal_and_drain(Duration::ZERO),
            Err(Pending {
                jobs: 2,
                bytes: 24,
                inline_writes: 0,
            })
        );
        assert_eq!(q.reserve(1).err(), Some(Refused::Sealed));
        assert_eq!(reserve_only.activate().err(), Some(Refused::Sealed));
        drop(reserve_only);
        t.wait();
        drop(t);
        let (ready, entered) = mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                ready.send(()).unwrap();
                assert_eq!(q.seal_and_drain(Duration::from_secs(2)), Ok(()));
            });
            entered.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(job);
        });
        let callback = q.observer();
        callback.wait();
        assert_eq!(q.seal_and_drain(Duration::ZERO), Ok(()));
    }
    #[test]
    fn fallback_admission_is_counted_before_the_caller_can_enter_its_fifo_turn() {
        let q = Fifo::new(1, 16);
        let held = q.reserve(8).unwrap();
        let (admitted, wait_admitted) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        let (queued, observed) = std::thread::scope(|s| {
            let q = &q;
            let writer = s.spawn(move || {
                let Admission::Inline(inline) = q.admit(Some(8)) else {
                    panic!("full queue must fall back inline");
                };
                // Pause after routing but before the synchronous transaction
                // takes its turn. No disk work or title code is run.
                admitted.send(()).unwrap();
                wait_resume.recv().unwrap();
                let turn = q.observer();
                turn.wait();
                drop(turn);
                drop(inline);
            });
            wait_admitted.recv().unwrap();
            let queued = q.queued();
            drop(held);
            // The old two-call route could report success at this boundary:
            // a refused snapshot was not yet registered as an inline write.
            let observed = q.seal_and_drain(Duration::ZERO);
            resume.send(()).unwrap();
            writer.join().unwrap();
            (queued, observed)
        });
        assert_eq!(queued, 0, "admission must not hold a FIFO ticket");
        assert_eq!(
            observed,
            Err(Pending {
                jobs: 0,
                bytes: 0,
                inline_writes: 1
            }),
        );
        assert_eq!(q.seal_and_drain(Duration::ZERO), Ok(()));
    }

    #[test]
    fn atomic_admission_preserves_snapshot_limits_and_post_drain_writes() {
        let q = Fifo::new(2, 16);
        let Admission::Snapshot(first) = q.admit(Some(12)) else {
            panic!("first snapshot should fit");
        };
        let Admission::Inline(too_large) = q.admit(Some(17)) else {
            panic!("oversized snapshot should fall back");
        };
        let Admission::Inline(not_countable) = q.admit(None) else {
            panic!("unrepresentable snapshot size should fall back");
        };
        assert_eq!(
            q.pending(),
            Pending {
                jobs: 1,
                bytes: 12,
                inline_writes: 2
            }
        );
        assert_eq!(q.queued(), 0);
        // No snapshot turn was activated; rejected registration releases its
        // reservation without blocking or leaving a hole in FIFO order.
        drop(first);
        drop(too_large);
        drop(not_countable);
        assert_eq!(q.seal_and_drain(Duration::ZERO), Ok(()));
        let Admission::Inline(late) = q.admit(Some(8)) else {
            panic!("late save must be written synchronously, not refused");
        };
        assert_eq!(
            q.seal_and_drain(Duration::ZERO),
            Err(Pending {
                jobs: 0,
                bytes: 0,
                inline_writes: 1
            })
        );
        drop(late);
        assert_eq!(q.seal_and_drain(Duration::ZERO), Ok(()));
    }

    #[test]
    fn sealed_drain_waits_for_inline_writes_after_queued_jobs_drop() {
        let q = Fifo::new(1, 16);
        let job = q.reserve(8).unwrap();
        let t = job.activate().unwrap();
        t.wait();
        let Admission::Inline(inline) = q.admit(Some(8)) else {
            panic!("full queue must fall back inline");
        };
        assert_eq!(q.reserve(8).err(), Some(Refused::Busy));
        drop(t);
        drop(job);
        let obs = q.observer();
        obs.wait();
        assert_eq!(
            q.seal_and_drain(Duration::ZERO),
            Err(Pending {
                jobs: 0,
                bytes: 0,
                inline_writes: 1,
            })
        );
        let (ready, entered) = mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                ready.send(()).unwrap();
                assert_eq!(q.seal_and_drain(Duration::from_secs(2)), Ok(()));
            });
            entered.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(inline);
        });
        // A write after the drain is taken, and a later drain waits for it.
        let Admission::Inline(after) = q.admit(Some(1)) else {
            panic!("sealed queue must fall back inline, even after drain");
        };
        assert_eq!(
            q.seal_and_drain(Duration::ZERO)
                .map_err(|p| p.inline_writes),
            Err(1)
        );
        drop(after);
        assert_eq!(q.seal_and_drain(Duration::ZERO), Ok(()));
        drop(obs);
    }
}
