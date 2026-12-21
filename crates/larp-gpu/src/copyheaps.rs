//! The small host copies of `crate::shadow` packed into heaps they share.
//!
//! A copy of memory the GPU owns and a buffer object's copy (`Shadow`'s
//! `owned_copy` and `uploaded_copy`) are buffers of their bytes on 64 KiB,
//! most of them 64 KiB. Made committed, each takes an allocation of its own
//! on an AMD card of at least [`SLAB`] bytes: a Radeon Memory Visualizer
//! trace of a 6-minute drive (RX 6600 XT, 8 GB, driver 26.11.2) had 5,770
//! such copies alive in 256 KiB allocations each, 1.4 GB of the card's
//! memory for 361 MB of copies. Their pool counts them at 64 KiB
//! (`crate::hostmem`), so the rest was memory nothing named.
//!
//! Here a copy of up to [`MOST`] bytes is placed in a heap of [`SLAB`]
//! bytes of the card's memory, buffers only, from the heap's first byte up:
//! four copies of 64 KiB to a heap. A place is used once. The heap is new
//! and made zeroed, so a copy placed in it is zeroed as a committed one is,
//! with no clear. A heap a copy no longer fits into is let go here; each
//! copy placed in it holds it (private data), so it goes with the last of
//! them, and the pool counts it whole until then.
//!
//! Copies come and go by the thousand a minute, and a heap stays as long as
//! any of its copies: replaying the trace's copies, heaps of 256 KiB held
//! 421 MB at its end, of 1 MiB 530, of 16 MiB 1,264 (1,488 committed).
//!
//! Packing saves memory and nothing else, so it is for a card short of it
//! (`crate::cardmem::pack_copies`); elsewhere every copy is made committed
//! as before. A copy that cannot be placed is made committed too.
//!
//! Heap creation is serialized, but the filling lock is dropped before any
//! call to the host device. Threads waiting for a new heap sleep on its
//! condition variable instead of holding the lock.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

use crate::hostmem::Pool;

/// A heap's bytes: what an AMD driver gives a committed buffer of 64 KiB.
pub(crate) const SLAB: u64 = 256 << 10;
/// The largest copy packed. One of a whole heap's bytes saves nothing.
pub(crate) const MOST: u64 = SLAB - STEP;
/// The step a buffer is placed on in a heap
/// (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where the next copy goes in the heap being filled.
#[derive(Debug, Default)]
struct Cutter {
    used: u64,
}

impl Cutter {
    /// The offset of a copy of `size` bytes in the heap, from where the
    /// last copy ended; `None` where it does not fit (a new heap is due).
    fn cut(&mut self, size: u64) -> Option<u64> {
        // Bounded before rounding: a size near `u64::MAX` would overflow.
        if size > MOST {
            return None;
        }
        let size = size.max(1).next_multiple_of(STEP);
        let at = self.used;
        if at + size > SLAB {
            return None;
        }
        self.used = at + size;
        Some(at)
    }
}

/// Whether a copy of `size` bytes is one to pack. `MOST` is on a step, so a
/// size up to it stays up to it once rounded; nothing is rounded here, so a
/// size near `u64::MAX` cannot overflow.
fn packed(size: u64) -> bool {
    size <= MOST
}

/// Whether `size` should be packed in a 256 KiB copy heap instead of a 16 MiB
/// owned-copy slab when `pack_copies` is enabled.
fn wants_for(size: u64, pack_copies: bool) -> bool {
    pack_copies && packed(size)
}

/// Whether `size` should be packed in a 256 KiB copy heap instead of a 16 MiB
/// owned-copy slab (`crate::cardmem::pack_copies`).
pub(crate) fn wants(size: u64) -> bool {
    wants_for(size, crate::cardmem::pack_copies())
}
const _: () = assert!(MOST % STEP == 0);

/// The heap being filled.
struct Filling<H> {
    heap: H,
    cutter: Cutter,
}

struct FillingState<H> {
    current: Option<Filling<H>>,
    creating: bool,
}

struct Allocator<H> {
    state: Mutex<FillingState<H>>,
    ready: Condvar,
}

impl<H: Clone> Allocator<H> {
    const fn new() -> Self {
        Self {
            state: Mutex::new(FillingState {
                current: None,
                creating: false,
            }),
            ready: Condvar::new(),
        }
    }

    /// Reserves a place, making one heap at a time and never holding the
    /// filling lock while `make` calls the host device.
    fn place(&self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64)> {
        if !packed(size) {
            return None;
        }
        let mut make = Some(make);
        loop {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(f) = state.current.as_mut()
                && let Some(offset) = f.cutter.cut(size)
            {
                return Some((f.heap.clone(), offset));
            }
            if state.creating {
                state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
                drop(state);
                continue;
            }

            // This thread owns heap creation. Waiters sleep without holding
            // the lock; a failed creation wakes them to retry the fallback.
            state.creating = true;
            drop(state);
            let creating = Creating {
                allocator: self,
                active: true,
            };
            let make = make.take()?;
            let made = make().and_then(|heap| {
                let mut cutter = Cutter::default();
                let offset = cutter.cut(size)?;
                Some((heap, cutter, offset))
            });

            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some((heap, cutter, offset)) = made else {
                creating.finish(&mut state);
                return None;
            };
            let old = state.current.replace(Filling {
                heap: heap.clone(),
                cutter,
            });
            creating.finish(&mut state);
            drop(state);
            // The last COM reference may be released here; never under the
            // filling lock.
            drop(old);
            return Some((heap, offset));
        }
    }
}

struct Creating<'a, H> {
    allocator: &'a Allocator<H>,
    active: bool,
}

impl<H> Creating<'_, H> {
    fn finish(mut self, state: &mut FillingState<H>) {
        state.creating = false;
        self.active = false;
        self.allocator.ready.notify_all();
    }
}

impl<H> Drop for Creating<'_, H> {
    fn drop(&mut self) {
        if self.active {
            let mut state = self
                .allocator
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.creating = false;
            self.allocator.ready.notify_all();
        }
    }
}

static FILLING: Allocator<ID3D12Heap> = Allocator::new();

/// Copies placed in heaps here, heaps made, and copies made committed for a
/// place refused.
static PLACED: AtomicU64 = AtomicU64::new(0);
static HEAPS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// A place for a copy of `size` bytes: a heap and the offset in it. A new
/// heap where the one being filled has no room.
fn place(size: u64) -> Option<(ID3D12Heap, u64)> {
    FILLING.place(size, || {
        let heap = crate::host::host()?.buffer_heap(Pool::Copies, SLAB)?;
        crate::host::name(&heap, || "small host copies, a heap of them".to_owned());
        if HEAPS.fetch_add(1, Relaxed) == 0 {
            tracing::info!(
                slab = SLAB,
                most = MOST,
                "host copies: copies of up to {} KiB packed into heaps of {} KiB of the card's memory they share \
                 (an AMD card with a budget under 10 GB on Windows, or LARP_PACK_COPIES=1)",
                MOST >> 10,
                SLAB >> 10
            );
        }
        Some(heap)
    })
}

/// The buffer of a copy of `size` bytes, placed by `make` in a heap shared
/// with other copies at the offset given, where copies are packed
/// (`crate::cardmem::pack_copies`) and it is small enough. `None` where it
/// is not packed: the caller makes it committed.
pub(crate) fn buffer(
    size: u64,
    make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    if !packed(size) || !crate::cardmem::pack_copies() {
        return None;
    }
    let placed = place(size)
        .and_then(|(heap, offset)| make(&heap, offset).filter(|buffer| hold(buffer, &heap)));
    match placed {
        Some(_) => PLACED.fetch_add(1, Relaxed),
        None => REFUSED.fetch_add(1, Relaxed),
    };
    placed
}

/// Copies placed, heaps made and places refused, since the start (for the
/// copies' lines).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn counts() -> [u64; 3] {
    [
        PLACED.load(Relaxed),
        HEAPS.load(Relaxed),
        REFUSED.load(Relaxed),
    ]
}

/// `buffer`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// buffer go and makes the copy committed.
fn hold(buffer: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // {3C7B1E52-9A40-4F0D-8B6E-2D5A91C0F7A3}
    const KEY: windows::core::GUID =
        windows::core::GUID::from_u128(0x3c7b1e52_9a40_4f0d_8b6e_2d5a91c0f7a3);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the buffer.
    match unsafe { buffer.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "host copies: a copy placed in a shared heap could not be made to hold it: made committed (said once)")
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cutter, MOST, SLAB, packed, wants_for};

    const K64: u64 = 64 << 10;

    #[test]
    fn four_copies_of_64_kib_fill_a_heap_and_a_fifth_needs_another() {
        let mut c = Cutter::default();
        assert_eq!(c.cut(K64), Some(0));
        assert_eq!(c.cut(K64), Some(K64));
        assert_eq!(c.cut(K64), Some(2 * K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn copies_are_placed_on_64_kib_and_never_past_the_heap() {
        let mut c = Cutter::default();
        // A copy's size is on 64 KiB; anything less takes a whole step.
        assert_eq!(c.cut(1), Some(0));
        assert_eq!(c.cut(K64 + 1), Some(K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(1), None);

        let mut c = Cutter::default();
        assert_eq!(c.cut(3 * K64), Some(0));
        assert_eq!(c.cut(2 * K64), None, "no room left: a new heap");
        assert_eq!(c.cut(K64), Some(3 * K64), "what fits still goes in");
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn only_copies_smaller_than_a_heap_are_packed() {
        assert!(packed(0));
        assert!(packed(K64));
        assert!(packed(MOST));
        assert!(!packed(MOST + 1));
        assert!(!packed(SLAB));
        assert!(!packed(16 << 20));
        assert_eq!(Cutter::default().cut(SLAB), None);
    }

    #[test]
    fn sizes_near_the_largest_u64_are_refused_without_overflow() {
        // Rounding these up to 64 KiB would overflow (the second is the
        // first that does; the third is the last step below it).
        for size in [u64::MAX, u64::MAX - K64 + 2, u64::MAX - K64 + 1] {
            assert!(!packed(size), "{size:#x}");
            assert_eq!(Cutter::default().cut(size), None, "{size:#x}");
            let mut c = Cutter::default();
            assert_eq!(c.cut(K64), Some(0));
            assert_eq!(c.cut(size), None, "{size:#x}");
            assert_eq!(
                c.cut(K64),
                Some(K64),
                "a refused size leaves the heap as it was"
            );
        }
    }

    #[test]
    fn wants_respects_pack_copies_and_size_bound() {
        assert!(!wants_for(K64, false));
        assert!(!wants_for(MOST, false));
        assert!(wants_for(0, true));
        assert!(wants_for(K64, true));
        assert!(wants_for(MOST, true));
        assert!(!wants_for(MOST + 1, true));
        assert!(!wants_for(SLAB, true));
    }
}

#[cfg(test)]
mod allocator_tests {
    use super::{Allocator, SLAB};
    use std::sync::{
        Arc, Barrier, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::thread;

    const K64: u64 = 64 << 10;
    const PER_HEAP: usize = (SLAB / K64) as usize;

    #[derive(Clone)]
    struct DropProbe {
        allocator: Weak<Allocator<DropProbe>>,
        dropped_while_locked: Arc<AtomicBool>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(allocator) = self.allocator.upgrade()
                && allocator.state.try_lock().is_err()
            {
                self.dropped_while_locked.store(true, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn host_creation_and_old_heap_release_happen_outside_the_lock() {
        let allocator = Arc::new(Allocator::<DropProbe>::new());
        let dropped_while_locked = Arc::new(AtomicBool::new(false));

        // The fifth copy rolls over the first heap. Both creation of the new
        // heap and release of the allocator's old heap reference must be
        // outside the filling mutex.
        for _ in 0..=PER_HEAP {
            let allocator_ref = Arc::clone(&allocator);
            let dropped_ref = Arc::clone(&dropped_while_locked);
            let (heap, _) = allocator
                .place(K64, || {
                    assert!(allocator_ref.state.try_lock().is_ok());
                    Some(DropProbe {
                        allocator: Arc::downgrade(&allocator_ref),
                        dropped_while_locked: dropped_ref,
                    })
                })
                .expect("a 64 KiB copy fits in a fresh heap");
            drop(heap);
        }

        assert!(!dropped_while_locked.load(Ordering::Relaxed));
    }

    #[test]
    fn concurrent_copies_share_exactly_four_slots_per_heap() {
        const THREADS: usize = 8;
        let allocator = Arc::new(Allocator::<usize>::new());
        let created = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(THREADS));

        let workers = (0..THREADS)
            .map(|_| {
                let allocator = Arc::clone(&allocator);
                let created = Arc::clone(&created);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    allocator
                        .place(K64, || Some(created.fetch_add(1, Ordering::Relaxed)))
                        .expect("a 64 KiB copy fits in a fresh heap")
                })
            })
            .collect::<Vec<_>>();

        let mut places = workers
            .into_iter()
            .map(|worker| worker.join().expect("copy allocator worker"))
            .collect::<Vec<_>>();
        places.sort_unstable();

        let mut expected = Vec::new();
        for heap in 0..(THREADS / PER_HEAP) {
            for slot in 0..PER_HEAP {
                expected.push((heap, slot as u64 * K64));
            }
        }
        assert_eq!(created.load(Ordering::Relaxed), THREADS / PER_HEAP);
        assert_eq!(places, expected);
    }

    #[test]
    fn failed_heap_creation_does_not_leave_allocator_stuck() {
        let allocator = Allocator::<usize>::new();
        assert!(allocator.place(K64, || None).is_none());
        assert!(
            !allocator
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .creating
        );

        assert_eq!(allocator.place(K64, || Some(42)), Some((42, 0)));
    }
}
