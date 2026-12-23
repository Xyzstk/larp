//! Ordered monitor snapshots. Most queues never register a monitor.
use std::sync::{Arc, OnceLock, RwLock};

type Entry = (u64, usize, usize);
pub(super) type Snapshot = Arc<Vec<Entry>>;

// Keep small registration lists reusable across unregister/register cycles,
// but don't pin a formerly large list for the remaining lifetime of a queue.
const KEEP_IDLE_ENTRIES: usize = 32;

#[derive(Default)]
struct Registry {
    entries: Snapshot,
    // Guarded by the same lock as entries. Readers can test this without
    // touching the Vec allocation, or taking a refcount on an empty list.
    active: bool,
}

#[derive(Default)]
pub(super) struct Monitors {
    // A racing first registration and empty lookup may linearize either way.
    // Once initialized, readers may share the registry lock; an in-flight
    // snapshot stays valid while writers register or remove entries.
    entries: OnceLock<RwLock<Registry>>,
}

impl Monitors {
    pub(super) fn any(&self) -> bool {
        self.entries
            .get()
            .is_some_and(|s| s.read().unwrap_or_else(|e| e.into_inner()).active)
    }
    pub(super) fn snapshot(&self) -> Option<Snapshot> {
        let v = self
            .entries
            .get()?
            .read()
            .unwrap_or_else(|e| e.into_inner());
        v.active.then(|| Arc::clone(&v.entries))
    }
    pub(super) fn register(&self, entry: Entry) {
        let mut v = self
            .entries
            .get_or_init(RwLock::default)
            .write()
            .unwrap_or_else(|e| e.into_inner());
        Arc::make_mut(&mut v.entries).push(entry);
        v.active = true;
    }
    pub(super) fn unregister(&self, token: u64) {
        let Some(slot) = self.entries.get() else {
            return;
        };
        let mut v = slot.write().unwrap_or_else(|e| e.into_inner());
        if !v.active {
            return;
        }
        if let Some(unique) = Arc::get_mut(&mut v.entries) {
            // No in-flight reader. A single pass removes every match even
            // if the registration counter ever wraps, and reuses capacity.
            unique.retain(|m| m.0 != token);
            if unique.is_empty() {
                if unique.capacity() > KEEP_IDLE_ENTRIES {
                    *unique = Vec::new();
                }
                v.active = false;
            }
            return;
        }
        // A missing token must not copy a live reader's whole list. If all
        // entries are retired, leave that reader as the owner of the old list.
        let Some(first) = v.entries.iter().position(|m| m.0 == token) else {
            return;
        };
        if first == 0 && v.entries.iter().all(|m| m.0 == token) {
            v.entries = Arc::new(Vec::new());
            v.active = false;
        } else {
            Arc::make_mut(&mut v.entries).retain(|m| m.0 != token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn registration_churn_reuses_small_storage_but_does_not_pin_a_large_retired_list() {
        let set = Monitors::default();
        set.register((1, 0, 0));
        let ptr = || set.entries.get().unwrap().read().unwrap().entries.as_ptr();
        let initial = ptr();
        set.unregister(1);
        assert!(set.snapshot().is_none());
        for token in 1..16 {
            set.register((token, 0, 0));
            assert_eq!(ptr(), initial);
            set.unregister(token);
        }
        for token in 0..=KEEP_IDLE_ENTRIES as u64 {
            set.register((token, 0, 0));
        }
        for token in 0..=KEEP_IDLE_ENTRIES as u64 {
            set.unregister(token);
        }
        let slot = set.entries.get().unwrap().read().unwrap();
        assert!(!slot.active);
        assert_eq!(slot.entries.capacity(), 0);
    }

    #[test]
    fn empty_queue_allocates_no_snapshot_and_last_removal_releases_an_in_flight_list() {
        let set = Monitors::default();
        assert!(!set.any() && set.snapshot().is_none());
        assert!(set.entries.get().is_none());
        set.unregister(4);
        set.register((4, 17, 16));
        let in_flight = set.snapshot().unwrap();
        assert!(set.any());
        set.unregister(4);
        assert!(set.snapshot().is_none() && !set.any());
        assert!(!set.entries.get().unwrap().read().unwrap().active);
        assert_eq!(&**in_flight, &[(4, 17, 16)]);
        assert_eq!(Arc::strong_count(&in_flight), 1);
    }

    #[test]
    fn missing_tokens_keep_the_snapshot_and_order() {
        let set = Monitors::default();
        for token in [2, 1, 3, 1, 4] {
            set.register((token, 0, 0));
        }
        let old = set.snapshot().unwrap();
        set.unregister(99);
        assert!(Arc::ptr_eq(&old, &set.snapshot().unwrap()));
        set.unregister(1);
        assert_eq!(
            set.snapshot()
                .unwrap()
                .iter()
                .map(|m| m.0)
                .collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert_eq!(old.iter().map(|m| m.0).collect::<Vec<_>>(), [2, 1, 3, 1, 4]);
        for token in [2, 3, 4] {
            set.unregister(token);
        }
        assert!(!set.any());
        for ctx in [1, 2] {
            set.register((1, ctx, 0));
        }
        set.unregister(1);
        assert!(set.snapshot().is_none());
    }

    #[test]
    fn completed_registrations_are_seen_and_snapshots_survive_concurrent_removal() {
        let set = Monitors::default();
        let phase = Barrier::new(5);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut valid = true;
                    for id in 0..32 {
                        phase.wait(); // registration complete
                        let old = set.snapshot();
                        phase.wait(); // every reader holds its snapshot
                        phase.wait(); // removal complete
                        valid &= set.snapshot().is_none();
                        valid &= old.as_deref().is_some_and(|v| v.as_slice() == [(id, 1, 2)]);
                        phase.wait();
                    }
                    assert!(valid, "one of the published transitions was not observed");
                });
            }
            for id in 0..32 {
                set.register((id, 1, 2));
                phase.wait();
                phase.wait();
                set.unregister(id);
                phase.wait();
                phase.wait();
            }
        });
    }
}
