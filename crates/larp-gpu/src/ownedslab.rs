//! Host copies used by the GPU outside the title's alias pool: GPU-owned
//! shadow copies (`crate::shadow`) and CPU-visible mirrored copies, placed
//! in separate heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow_capacity`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.
//!
//! **Concurrent misses.** A miss reserves the candidate heap's bytes
//! (`Counts::reserved`) under the mutex, counted with `kept`, before releasing
//! it to call `make`. A burst of misses therefore cannot all pass [`may_grow_capacity`]
//! with nothing counted as in flight and commit heaps at once past the
//! budget; the bytes committed at once stay within it. The heap placed in now
//! stays in place across `make` while copies still hold it, so its tail can
//! serve smaller concurrent copies. A drained heap that cannot fit this request
//! is retired before the budget check.
//!
//! Optional device-local small size classes use the same zeroed/fresh bump
//! invariant and one aggregate budget, with actual capacities instead of
//! 16 MiB. They trade more heap creations for a smaller maximum per-heap
//! retained range; this does not reclaim holes or change resource lifetime.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

/// Legacy heap size (also the shared/mirrored heap size).
const HEAP: u64 = 16 << 20;
/// The largest copy placed: a legacy heap holds at least 16 of them.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
const SMALL_CLASSES: usize = (LARGEST / ALIGN) as usize;
const SMALL_MAX: u64 = 2 << 20;

/// One fresh-only heap per aligned size class, with 2–8 equal placements.
fn small_layout(bytes: u64) -> (usize, u64) {
    debug_assert!(bytes != 0 && bytes <= LARGEST && bytes % ALIGN == 0);
    (
        (bytes / ALIGN - 1) as usize,
        bytes * (SMALL_MAX / bytes).min(8),
    )
}

fn small_bins_enabled() -> bool {
    static ENABLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_OWNED_SLAB_SMALL_BINS").ok().as_deref() == Some("1")
    });
    *ENABLED
}
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

/// The bytes of copies placed and alive, of the heaps that hold them (with
/// the one placed in now), and of the heaps being made now. A heap being made
/// has its bytes reserved under the slab mutex and counted alongside [`Self::kept`] in the budget check,
/// so a burst of concurrent misses cannot all pass [`may_grow_capacity`] with nothing
/// counted as in flight and commit heaps at once past the budget.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
}

static DEFAULT_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

/// Accounts for a heap being made outside the slab mutex, including unwinding.
struct Reservation(&'static Counts, u64);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.reserved.fetch_sub(self.1, Relaxed);
    }
}

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
    capacity: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.capacity, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_capacity(next, size, HEAP)
}

fn fit_capacity(next: u64, size: u64, capacity: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= capacity).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
#[cfg(test)]
fn may_grow(live: u64, kept: u64, size: u64) -> bool {
    may_grow_capacity(live, kept, size, HEAP)
}

fn may_grow_capacity(live: u64, kept: u64, size: u64, capacity: u64) -> bool {
    kept.saturating_add(capacity)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// The heap placed in now, its next free offset, and whether a previous
/// idle sweep already saw it drained (hysteresis against 1 s churn).
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
    drained_once: bool,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
    bins: [Option<Now<H>>; SMALL_CLASSES],
}

impl<H> Slabs<H> {
    fn slot(&mut self, bin: Option<usize>) -> &mut Option<Now<H>> {
        match bin {
            Some(i) => &mut self.bins[i],
            None => &mut self.now,
        }
    }
}

impl<H: Clone> Slabs<H> {
    /// Tries to place `bytes` (already aligned to [`ALIGN`]) in the current heap without making a
    /// new one.
    fn try_fit(&mut self, bytes: u64, bin: Option<usize>) -> Option<(H, u64, Placed)> {
        let counts = self.counts;
        let n = self.slot(bin).as_mut()?;
        let (at, end) = fit_capacity(n.next, bytes, n.book.capacity)?;
        n.next = end;
        n.drained_once = false;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: n.book.clone(),
            bytes,
        };
        Some((n.heap.clone(), at, placed))
    }
}

/// Places a copy of `size` bytes in `slabs`, releasing the mutex across `make` (`device.CreateHeap`)
/// and across any retired/unused heap drop so concurrent recording threads are never stalled by a
/// kernel heap creation. Concurrent misses reserve the candidate heap's bytes under the mutex,
/// counted with the heaps kept, before releasing it, so a burst of misses cannot all pass [`may_grow_capacity`]
/// and commit heaps at once past the budget. On a miss, `allow_grow` is checked lazily outside the
/// slab mutex before calling `make`: when it returns `false` (for example under card memory
/// pressure), an existing current heap still served fast-path hits without calling `allow_grow`,
/// and no new slab heap is created.
fn place_in_with<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in_layout_with(slabs, size, false, allow_grow, |_| make())
}

fn place_in_layout_with<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    small: bool,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce(u64) -> Option<H>,
) -> Option<(H, u64, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(ALIGN);
    let (bin, capacity) = if small {
        let (i, cap) = small_layout(bytes);
        (Some(i), cap)
    } else {
        (None, HEAP)
    };
    // Retired heap objects are always dropped after the slab mutex is released.
    // Both retirement sites below can fire in one call (a drained current heap
    // before `make`, then another thread's installed heap after it), so they
    // accumulate here rather than overwrite: an overwrite would drop the first
    // retired heap at the assignment, under the mutex.
    let mut retired: Vec<H> = Vec::new();
    let (counts, reservation) = {
        let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = s.try_fit(bytes, bin) {
            return Some(hit);
        }
        // A drained current heap cannot serve this copy and must stop pinning its
        // budget before the pre-make check. Drop its Book under the lock so the
        // kept count reflects the freed heap, but defer the potentially expensive
        // heap drop until after the mutex is released.
        if s.slot(bin)
            .as_ref()
            .is_some_and(|n| Arc::strong_count(&n.book) == 1)
        {
            if let Some(now) = s.slot(bin).take() {
                let Now { heap, book, .. } = now;
                drop(book);
                retired.push(heap);
            }
        }
        // Reserve the candidate under the mutex so concurrent misses cannot all
        // pass the budget check with nothing counted as in flight.
        let pressure = s
            .counts
            .kept
            .load(Relaxed)
            .saturating_add(s.counts.reserved.load(Relaxed));
        if !may_grow_capacity(s.counts.live.load(Relaxed), pressure, bytes, capacity) {
            drop(s);
            drop(retired);
            return None;
        }
        s.counts.reserved.fetch_add(capacity, Relaxed);
        (s.counts, Reservation(s.counts, capacity))
    };
    if !allow_grow() {
        drop(reservation);
        drop(retired);
        return None;
    }
    // make runs unlocked; the reservation is released even if the factory panics.
    // In small-bin mode keep it until an unused candidate has actually dropped
    // (reverse declaration order), or convert to kept under the mutex.
    let mut reservation = Some(reservation);
    let heap = make(capacity);
    let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
    if !small {
        drop(reservation.take());
    }
    if let Some(hit) = s.try_fit(bytes, bin) {
        return Some(hit);
    }
    // The heap placed in now does not fit this copy. If its copies are all gone, retire it: its book
    // goes now (an atomic, so `kept` drops at once and the budget below sees the truth, not a heap
    // pinning bytes that serve nothing); only the heap waits for the lock. It joins any heap the
    // pre-make check retired - both drop after the lock is let go, never under it.
    if s.slot(bin)
        .as_ref()
        .is_some_and(|n| Arc::strong_count(&n.book) == 1)
    {
        if let Some(now) = s.slot(bin).take() {
            retired.push(now.heap);
        }
    }
    // Retain the legacy publication check on the default path. All small
    // bins share this mutex and must include OTHER concurrent reservations.
    let pressure = counts.kept.load(Relaxed).saturating_add(if small {
        counts.reserved.load(Relaxed).saturating_sub(capacity)
    } else {
        0
    });
    if !may_grow_capacity(counts.live.load(Relaxed), pressure, bytes, capacity) {
        return None;
    }
    let Some(heap) = heap else {
        return None;
    };
    drop(reservation.take());
    counts.kept.fetch_add(capacity, Relaxed);
    // The replaced heap (if any) joins `retired` below: it is dropped after the lock
    // is let go, never under it.
    let replaced = s.slot(bin).replace(Now {
        heap,
        next: 0,
        book: Arc::new(Book { counts, capacity }),
        drained_once: false,
    });
    let result = s.try_fit(bytes, bin);
    drop(s);
    if let Some(now) = replaced {
        drop(now);
    }
    drop(retired);
    result
}

/// Places a copy of `size` bytes in `slabs` without external memory pressure.
#[cfg(test)]
fn place_in<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in_with(slabs, size, || true, make)
}

/// Detaches the current heap of `slabs` once no live copy references it,
/// returning it so the caller can drop or retire it strictly outside the
/// mutex. A drained slab that still has room for at least one [`ALIGN`]
/// placement is retained for one grace sweep (detached on the second
/// consecutive idle sweep) to avoid creating and zeroing a fresh heap
/// on every ~1 s `host::sweep` when small copies come and go. An exhausted
/// slab (`fit(next, ALIGN).is_none()`) can never be reused and is detached on
/// the first idle sweep. Skips if the mutex is currently held by a recording
/// thread.
fn take_drained<H>(slabs: &Mutex<Slabs<H>>) -> Option<H> {
    let mut s = match slabs.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    take_drained_slot(&mut s.now).map(|(heap, _)| heap)
}

fn take_drained_slot<H>(slot: &mut Option<Now<H>>) -> Option<(H, u64)> {
    let n = slot.as_mut()?;
    if Arc::strong_count(&n.book) != 1 {
        n.drained_once = false;
        return None;
    }
    if fit_capacity(n.next, ALIGN, n.book.capacity).is_some() && !n.drained_once {
        n.drained_once = true;
        return None;
    }
    slot.take().map(|Now { heap, book, .. }| {
        let capacity = book.capacity;
        drop(book);
        (heap, capacity)
    })
}

fn take_drained_bins<H>(slabs: &Mutex<Slabs<H>>) -> Vec<(H, u64)> {
    let mut s = match slabs.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
    };
    let retired = s.bins.iter_mut().filter_map(take_drained_slot).collect();
    drop(s);
    retired
}

/// Releases any drained current slab heap that is either exhausted or has
/// stayed idle across two consecutive sweeps, handing the COM heap release to
/// the background retirement thread so `host::sweep` never blocks submission
/// on kernel heap destruction.
pub(crate) fn trim_idle() {
    if small_bins_enabled() {
        for (heap, capacity) in take_drained_bins(&DEFAULT_SLABS) {
            crate::host::retire_release(capacity as usize, heap);
        }
    } else if let Some(heap) = take_drained(&DEFAULT_SLABS) {
        crate::host::retire_release(HEAP as usize, heap);
    }
    if let Some(heap) = take_drained(&SHARED_SLABS) {
        crate::host::retire_release(HEAP as usize, heap);
    }
}

static DEFAULT_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &DEFAULT_COUNTS,
    now: None,
    bins: [const { None }; SMALL_CLASSES],
});

static SHARED_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &SHARED_COUNTS,
    now: None,
    bins: [const { None }; SMALL_CLASSES],
});

/// A device-local heap and an offset in it, never placed before, for a buffer
/// of `size` bytes, and the place to keep with the copy; `None` for a copy to
/// commit on its own. Under card memory pressure (`copies_shed_target() != 0`),
/// copies that fit the current slab are still placed there without touching
/// `cardmem`, and no new device-local slab is created on a miss.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    place_in_layout_with(
        &DEFAULT_SLABS,
        size,
        small_bins_enabled(),
        || crate::cardmem::copies_shed_target() == 0,
        make_default,
    )
}

/// A CPU-visible `WRITE_BACK` L0 heap and an offset in it, never placed before,
/// for a mirrored buffer of `size` bytes; `None` to commit on its own.
pub(crate) fn place_shared(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    place_in_with(&SHARED_SLABS, size, || true, make_shared)
}

fn make_default(capacity: u64) -> Option<ID3D12Heap> {
    make_heap(
        capacity,
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        crate::residency::Priority::Elevated,
        &DEFAULT_COUNTS,
        &DEFAULT_SAID,
        "host copies of memory the GPU owns",
    )
}

fn make_shared() -> Option<ID3D12Heap> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    let reservation = crate::admission::begin_committed_buffer(crate::hostmem::Place::Pc, HEAP)?;
    let heap = make_heap(
        HEAP,
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        crate::residency::Priority::Low,
        &SHARED_COUNTS,
        &SHARED_SAID,
        "host copies of mirrored buffers (shared)",
    )?;
    reservation.commit();
    Some(heap)
}

/// Per pool: whether a refused heap was logged already, so each pool says so
/// once.
static DEFAULT_SAID: std::sync::Once = std::sync::Once::new();
static SHARED_SAID: std::sync::Once = std::sync::Once::new();

fn make_heap(
    capacity: u64,
    properties: D3D12_HEAP_PROPERTIES,
    priority: crate::residency::Priority,
    counts: &Counts,
    said: &'static std::sync::Once,
    label: &'static str,
) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: capacity,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        said.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in ({label}): each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(&host.device, &heap, priority);
    crate::host::name(&heap, || label.to_owned());
    tracing::debug!(
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + capacity) >> 20,
        heap_kib = capacity >> 10,
        "host copies: a heap made ({label})"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    fn small_slabs(c: &'static Counts) -> Mutex<Slabs<u32>> {
        Mutex::new(Slabs {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        })
    }

    #[test]
    fn small_classes_fit_fresh_only_and_reclaim_exact_capacity() {
        for k in 1..=SMALL_CLASSES {
            let c = counts();
            let slabs = small_slabs(c);
            let bytes = ALIGN * k as u64;
            let (class, capacity) = small_layout(bytes);
            assert_eq!(class, k - 1);
            assert!((2..=8).contains(&(capacity / bytes)));
            assert_eq!(capacity % bytes, 0);
            assert!(capacity <= SMALL_MAX);
            let mut placed = Vec::new();
            for index in 0..capacity / bytes {
                let (heap, at, token) = place_in_layout_with(
                    &slabs,
                    bytes,
                    true,
                    || true,
                    |cap| {
                        assert_eq!(cap, capacity);
                        assert_eq!(index, 0);
                        Some(1)
                    },
                )
                .unwrap();
                assert_eq!((heap, at), (1, index * bytes));
                placed.push(token);
            }
            // Even a released first slot must never be reused.
            drop(placed.remove(0));
            let (heap, at, token) =
                place_in_layout_with(&slabs, bytes, true, || true, |_| Some(2)).unwrap();
            assert_eq!((heap, at), (2, 0));
            assert_eq!(c.kept.load(Relaxed), 2 * capacity);
            assert_eq!(c.reserved.load(Relaxed), 0);
            assert!(take_drained_bins(&slabs).is_empty());
            drop(placed);
            assert_eq!(c.kept.load(Relaxed), capacity);
            drop(token);
            assert_eq!(c.live.load(Relaxed), 0);
            assert!(take_drained_bins(&slabs).is_empty());
            assert_eq!(take_drained_bins(&slabs), vec![(2, capacity)]);
            assert_eq!(c.kept.load(Relaxed), 0);
        }
    }

    #[test]
    fn small_bins_fail_cancel_and_unwind_reservations() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(ALIGN);
        assert!(
            place_in_layout_with(&slabs, 0, true, || unreachable!(), |_| unreachable!()).is_none()
        );
        assert!(
            place_in_layout_with(
                &slabs,
                LARGEST + 1,
                true,
                || unreachable!(),
                |_| unreachable!()
            )
            .is_none()
        );
        assert!(place_in_layout_with(&slabs, ALIGN, true, || false, |_| unreachable!()).is_none());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert!(
            place_in_layout_with(
                &slabs,
                ALIGN,
                true,
                || true,
                |n| {
                    assert_eq!(n, cap);
                    assert_eq!(c.reserved.load(Relaxed), cap);
                    None
                }
            )
            .is_none()
        );
        assert_eq!(c.reserved.load(Relaxed), 0);
        let panic = std::panic::catch_unwind(|| {
            place_in_layout_with(
                &slabs,
                ALIGN,
                true,
                || true,
                |_| panic!("injected factory failure"),
            )
        });
        assert!(panic.is_err());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn small_bins_share_one_budget_and_losing_factory_does_not_publish() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(ALIGN);
        let other_bytes = LARGEST;
        let (_, other_cap) = small_layout(other_bytes);
        // Model the rest of the aggregate envelope occupied by previously
        // live slab generations. No production counter is touched.
        c.kept.store(SLACK - other_cap + 2 * ALIGN, Relaxed);
        assert!(
            place_in_layout_with(
                &slabs,
                other_bytes,
                true,
                || true,
                |n| {
                    assert_eq!(n, other_cap);
                    assert_eq!(c.reserved.load(Relaxed), other_cap);
                    // Without the in-flight reservation this second class would fit:
                    // the larger class reservation consumes the remaining envelope.
                    assert_eq!(other_cap, 2 * LARGEST);
                    assert!(
                        place_in_layout_with(
                            &slabs,
                            ALIGN,
                            true,
                            || unreachable!(),
                            |_| unreachable!()
                        )
                        .is_none()
                    );
                    None
                }
            )
            .is_none()
        );
        assert_eq!(c.reserved.load(Relaxed), 0);
        c.kept.store(0, Relaxed);

        let mut inner = None;
        let outer = place_in_layout_with(
            &slabs,
            ALIGN,
            true,
            || true,
            |_| {
                inner = place_in_layout_with(
                    &slabs,
                    ALIGN,
                    true,
                    || true,
                    |n| {
                        assert_eq!(c.reserved.load(Relaxed), 2 * n);
                        Some(5)
                    },
                );
                assert_eq!(c.reserved.load(Relaxed), cap);
                Some(6)
            },
        )
        .unwrap();
        let inner = inner.unwrap();
        assert_eq!((inner.0, inner.1, outer.0, outer.1), (5, 0, 5, ALIGN));
        assert_eq!(c.kept.load(Relaxed), cap);
        assert_eq!(c.reserved.load(Relaxed), 0);
        drop((inner, outer));
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(5, cap)]);
    }

    #[test]
    fn small_bins_pressure_keeps_existing_fresh_fit_and_separate_classes() {
        let c = counts();
        let slabs = small_slabs(c);
        let a = place_in_layout_with(&slabs, ALIGN, true, || true, |_| Some(1)).unwrap();
        let b = place_in_layout_with(&slabs, ALIGN, true, || false, |_| unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert!(
            place_in_layout_with(&slabs, LARGEST, true, || false, |_| unreachable!()).is_none()
        );
        let big = place_in_layout_with(&slabs, LARGEST, true, || true, |_| Some(2)).unwrap();
        assert_eq!((big.0, big.1), (2, 0));
        let (_, cap1) = small_layout(ALIGN);
        let (_, cap2) = small_layout(LARGEST);
        assert_eq!(c.kept.load(Relaxed), cap1 + cap2);
        // Only the idle class is retired, with the exact sized receipt.
        drop((a, b));
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(1, cap1)]);
        assert_eq!(c.kept.load(Relaxed), cap2);
        drop(big);
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(2, cap2)]);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn small_bins_recheck_publication_after_live_credit_disappears() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(LARGEST);
        c.kept.store(SLACK, Relaxed);
        c.live.store(ALIGN, Relaxed);
        // Keep another in-flight reservation: initial admission sees live
        // credit, publication after a drop must not consume that reservation.
        c.reserved.store(2 * ALIGN, Relaxed);
        let result = place_in_layout_with(&slabs, LARGEST, true, || true, |n| {
            assert_eq!(n, cap);
            assert_eq!(c.reserved.load(Relaxed), cap + 2 * ALIGN);
            c.live.store(0, Relaxed);
            Some(9)
        });
        assert!(result.is_none());
        assert_eq!(c.kept.load(Relaxed), SLACK);
        assert_eq!(c.reserved.load(Relaxed), 2 * ALIGN);
        assert!(slabs.lock().unwrap().bins.iter().all(Option::is_none));
        c.kept.store(0, Relaxed);
        c.reserved.store(0, Relaxed);
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let a = place_in(&slabs, 1, || Some(1)).unwrap();
        let b = place_in(&slabs, ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(place_in(&slabs, LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.lock().unwrap().now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match place_in(&slabs, ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn slabs_mutex_is_released_across_heap_creation() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let placed = place_in(&slabs, ALIGN, || {
            assert!(
                slabs.try_lock().is_ok(),
                "SLABS mutex must not be held during CreateHeap"
            );
            Some(42)
        })
        .unwrap();
        assert_eq!((placed.0, placed.1), (42, 0));
        assert_eq!(c.live.load(Relaxed), ALIGN);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        drop(placed);
        slabs.lock().unwrap().now = None;
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn failed_creation_can_still_use_a_concurrent_placement() {
        let c = counts();
        let slabs = Mutex::new(Slabs {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let second = place_in(&slabs, ALIGN, || {
            let first = place_in(&slabs, ALIGN, || Some(7)).expect("other heap");
            assert_eq!((first.0, first.1), (7, 0));
            None
        })
        .expect("reuse the installed heap");
        assert_eq!((second.0, second.1), (7, ALIGN));
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.live.load(Relaxed), ALIGN);
    }

    #[test]
    fn concurrent_heap_creation_reuses_winner_without_double_counting_kept() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let mut winner_placed = None;
        let loser_placed = place_in(&slabs, ALIGN, || {
            // Simulate a second thread racing to create and install heap #100 while
            // this thread is unlocked inside CreateHeap.
            winner_placed = place_in(&slabs, ALIGN, || Some(100));
            Some(200)
        })
        .unwrap();
        let winner_placed = winner_placed.unwrap();
        // Both placements land in heap #100 at disjoint 64 KiB offsets, and heap #200
        // is dropped without adding to `kept`.
        assert_eq!((winner_placed.0, winner_placed.1), (100, 0));
        assert_eq!((loser_placed.0, loser_placed.1), (100, ALIGN));
        assert_eq!(c.live.load(Relaxed), 2 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), HEAP);
    }

    /// A heap stand-in whose every clone counts its drops under its own heap id,
    /// so a test can say which heap dropped. Its `try_lock` probe asserts a drop
    /// never runs with the SLABS mutex held.
    #[derive(Clone)]
    struct DropProbe {
        id: usize,
        drops: Arc<Mutex<Vec<usize>>>,
        slabs: Weak<Mutex<Slabs<DropProbe>>>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(slabs) = self.slabs.upgrade() {
                assert!(
                    slabs.try_lock().is_ok(),
                    "a retired heap must be dropped after releasing the SLABS mutex"
                );
            }
            let mut drops = self.drops.lock().unwrap_or_else(|e| e.into_inner());
            if drops.len() <= self.id {
                drops.resize(self.id + 1, 0);
            }
            drops[self.id] += 1;
        }
    }

    #[test]
    fn retired_heap_is_dropped_after_slabs_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));

        // Install heap #0, then let its copy go: the heap is then claimed only by
        // the slab itself, so a miss retires it.
        let first = place_in(&slabs, LARGEST, || {
            Some(DropProbe {
                id: 0,
                drops: Arc::clone(&drops),
                slabs: Arc::downgrade(&slabs),
            })
        })
        .unwrap();
        drop(first);
        // Fill the heap so the next copy misses.
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
        let before = drops.lock().unwrap()[0];

        let next = place_in(&slabs, LARGEST, || {
            Some(DropProbe {
                id: 1,
                drops: Arc::clone(&drops),
                slabs: Arc::downgrade(&slabs),
            })
        })
        .unwrap();
        // Heap #0 is retired (no copies left): it is dropped, and the drop ran
        // after the SLABS mutex was let go (the probe's `try_lock` asserted that).
        // Heap #1 is the one installed, so it has not dropped.
        assert_eq!(
            drops.lock().unwrap()[0],
            before + 1,
            "the retired heap is dropped"
        );
        assert_eq!(c.kept.load(Relaxed), HEAP);

        drop(next);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// The heap a new installation replaces, and a candidate left unused when a
    /// concurrent placement wins the tail, are both dropped after the SLABS mutex
    /// is released (each probe's `try_lock` asserts that at its drop). The unused
    /// candidate goes on the early return after `make`, so both drop paths are
    /// covered here, not only the retired-heap one.
    #[test]
    fn replaced_and_unused_heaps_are_dropped_after_slabs_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let next = AtomicUsize::new(0);
        let probe = || DropProbe {
            id: next.fetch_add(1, Relaxed),
            drops: Arc::clone(&drops),
            slabs: Arc::downgrade(&slabs),
        };

        // Install heap #0 with a live copy, then fill it so the next copy misses.
        let first = place_in(&slabs, LARGEST, || Some(probe())).unwrap();
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;

        // A miss installs heap #1: heap #0 is replaced. Its copy is still alive, so
        // its book stays, but the heap itself is dropped after the lock is let go.
        let second = place_in(&slabs, LARGEST, || Some(probe())).unwrap();
        assert_eq!(drops.lock().unwrap()[0], 1, "heap #0 is the replaced one");
        assert_eq!(c.kept.load(Relaxed), 2 * HEAP);

        // Fill heap #1, then miss again. A concurrent placement inside this call's
        // factory installs heap #2 (replacing heap #1), so this call's own candidate
        // (heap #3) is unused and drops on the early return after `make`. Both drop
        // after the lock is let go; heap #2 stays in place.
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
        let mut inner = None;
        let third = place_in(&slabs, LARGEST, || {
            inner = Some(place_in(&slabs, ALIGN, || Some(probe())).unwrap());
            Some(probe()) // unused: the inner placement already took the tail
        })
        .unwrap();
        {
            let d = drops.lock().unwrap();
            assert_eq!(d[1], 1, "heap #1 is the replaced one");
            assert_eq!(d[2], 0, "heap #2 is installed, not dropped");
            assert_eq!(d[3], 1, "the unused candidate (heap #3) is dropped");
        }
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().heap.id, 2);
        assert_eq!(c.kept.load(Relaxed), 3 * HEAP);

        drop((first, second, third, inner.unwrap()));
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// One `place_in` call can retire twice: its pre-make check retires a drained
    /// current heap, then while the call runs unlocked in `make` another placement
    /// installs a heap that the post-make check retires too. Both retired heaps
    /// must drop after the mutex is released - the post-make site must not
    /// overwrite (and so drop under the lock) the pre-make retirement. Every
    /// DropProbe drop asserts via `try_lock` that it ran with the mutex free, so
    /// a drop under the lock (the overwrite) panics here whatever the counts say.
    ///
    /// A heap's value is cloned into the returned tuple, and each copy counts its
    /// own drop, so a heap fully released counts twice: its tuple copy when the
    /// tuple is let go, and the slab's own copy when it is retired.
    #[test]
    fn both_retirement_sites_drop_their_heaps_after_the_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let probe = |id: usize| DropProbe {
            id,
            drops: Arc::clone(&drops),
            slabs: Arc::downgrade(&slabs),
        };

        // Install heap #0 and let the whole tuple go: its copy counts its drop,
        // and the slab's own copy is left as the one a miss retires. Fill the heap
        // so the miss cannot fit its tail.
        let first = place_in(&slabs, LARGEST, || Some(probe(0))).unwrap();
        drop(first);
        assert_eq!(drops.lock().unwrap()[0], 1, "heap #0's tuple copy is dropped");
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;

        // A miss retires heap #0's slab copy before `make`. Inside the unlocked
        // `make`, a nested placement installs heap #1; its whole tuple is let go
        // and the heap is filled, so the outer call's post-make check retires
        // heap #1's slab copy too. Heap #2 is the outer candidate, installed.
        let placed = place_in(&slabs, LARGEST, || {
            let inner_copy = place_in(&slabs, ALIGN, || Some(probe(1))).unwrap();
            drop(inner_copy);
            slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
            Some(probe(2))
        })
        .unwrap();
        {
            let d = drops.lock().unwrap();
            // Each retired heap counted both copies: its tuple's (let go above)
            // and the slab's (retired, dropped after the mutex - the probe
            // asserted that at each drop). Heap #2 is installed, not dropped.
            assert_eq!(d.len(), 2, "heaps #0 and #1 released, #2 installed: {:?}", d);
            assert_eq!(d[0], 2, "heap #0's copies are both dropped");
            assert_eq!(d[1], 2, "heap #1's copies are both dropped");
        }
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().heap.id, 2);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.live.load(Relaxed), LARGEST);

        drop(placed);
        assert_eq!(drops.lock().unwrap()[2], 1, "heap #2's tuple copy is dropped");
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(drops.lock().unwrap()[2], 2, "heap #2's slab copy is dropped");
    }

    /// Five threads miss together from a fresh slab. No wall-clock deadline: a
    /// barrier starts them together and the joins wait as long as scheduling
    /// needs, so a loaded runner cannot fail this spuriously (the earlier
    /// `recv_timeout(1 s)` could). A regression that calls `make` under SLABS is
    /// caught immediately and deterministically by
    /// `slabs_mutex_is_released_across_heap_creation`'s `try_lock` probe.
    #[test]
    fn concurrent_misses_coalesce_on_one_heap_without_a_deadline() {
        const THREADS: usize = 5;
        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for id in 0..THREADS {
            let slabs = Arc::clone(&slabs);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                place_in(&slabs, ALIGN, || Some(id as u32 + 1))
            }));
        }
        let results: Vec<Option<(u32, u64, Placed)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        // The first miss always creates and installs; the rest coalesce on it or
        // reserve alongside it. How many land depends only on scheduling, so the
        // assertions are on the invariants, not the counts.
        let placed: Vec<(u32, u64)> = results
            .iter()
            .filter_map(|r| r.as_ref().map(|(heap, offset, _)| (*heap, *offset)))
            .collect();
        assert!(!placed.is_empty(), "at least one copy is placed");
        let winner = placed[0].0;
        assert!(
            placed.iter().all(|(heap, _)| *heap == winner),
            "every placed copy shares the one heap"
        );
        let mut offsets: Vec<u64> = placed.iter().map(|(_, offset)| *offset).collect();
        offsets.sort_unstable();
        offsets.dedup();
        assert_eq!(offsets.len(), placed.len(), "offsets are distinct");
        // Exactly one heap is kept, whatever the interleaving: a second install
        // would need a post-make miss, and the installed heap's tail fits all of
        // them. Nothing is left reserved.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), placed.len() as u64 * ALIGN);

        drop(results);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Near the budget (48 MiB kept of the 64 MiB slack), a burst of five
    /// concurrent misses reserves under SLABS: only the headroom for one heap is
    /// in flight, the rest fall back to their own buffers, and the committed
    /// bytes never pass the cap. Without the reservation all five would pass
    /// `may_grow` with nothing counted and commit 16 MiB heaps at once (a 128 MiB
    /// peak, twice the cap).
    #[test]
    fn concurrent_misses_near_the_budget_create_at_most_one_heap() {
        const THREADS: usize = 5;
        let c = counts();
        c.kept.store(3 * HEAP, Relaxed);
        let slabs = Arc::new(Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let creators = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for id in 0..THREADS {
            let slabs = Arc::clone(&slabs);
            let creators = Arc::clone(&creators);
            let peak = Arc::clone(&peak);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                place_in(&slabs, ALIGN, || {
                    creators.fetch_add(1, Relaxed);
                    let in_flight = (c.kept.load(Relaxed) + c.reserved.load(Relaxed)) as usize;
                    peak.fetch_max(in_flight, Relaxed);
                    Some(id as u32 + 1)
                })
            }));
        }
        let results: Vec<Option<(u32, u64, Placed)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        // The headroom is one heap: the first miss reserves it, every other miss
        // is refused at the budget check or placed in the installed heap. At most
        // one `CreateHeap` runs per burst.
        assert!(
            creators.load(Relaxed) <= 1,
            "creators {}",
            creators.load(Relaxed)
        );
        // Kept plus reserved, as seen inside a factory, never passes four heaps:
        // a stampede of five would show 48 + 80 MiB here.
        assert!(
            peak.load(Relaxed) <= 4 * HEAP as usize,
            "peak {}",
            peak.load(Relaxed)
        );
        // Every miss is placed or falls back to its own buffer; nothing stranded.
        let placed = results.iter().filter(|r| r.is_some()).count();
        assert!(placed >= 1, "the creating miss is placed");
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.live.load(Relaxed), placed as u64 * ALIGN);

        drop(results);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
    }

    /// A full current heap with no live copies must be retired before the
    /// pre-make budget check. Three older heaps remain pinned by one copy each.
    /// The fourth heap is drained through ordinary placements, so this reaches
    /// the production state without injecting internal state from the factory.
    #[test]
    fn a_drained_full_current_heap_is_retired_before_the_budget_check() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let mut pinned = Vec::new();

        for heap_id in 0..4 {
            let mut copies = Vec::with_capacity((HEAP / ALIGN) as usize);
            for _ in 0..(HEAP / ALIGN) {
                let (heap, _, placed) =
                    place_in(&slabs, ALIGN, || Some(heap_id)).expect("each heap fits");
                assert_eq!(heap, heap_id);
                copies.push(placed);
            }
            if heap_id < 3 {
                pinned.push(copies.pop().expect("keep one copy in each older heap"));
            }
            drop(copies);
        }

        {
            let s = slabs.lock().unwrap();
            let now = s.now.as_ref().expect("the fourth heap remains current");
            assert_eq!(now.next, HEAP);
            assert_eq!(Arc::strong_count(&now.book), 1);
        }
        assert_eq!(c.live.load(Relaxed), 3 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);

        let placed = place_in(&slabs, ALIGN, || Some(4))
            .expect("retiring the drained current heap frees one heap of budget");
        assert_eq!((placed.0, placed.1), (4, 0));
        assert_eq!(c.live.load(Relaxed), 4 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);

        drop(placed);
        drop(pinned);
        let now = slabs.lock().unwrap().now.take();
        drop(now);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn a_panicking_heap_factory_releases_its_reservation() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = place_in(&slabs, ALIGN, || -> Option<u32> {
                panic!("simulated heap creation panic");
            });
        }));
        assert!(result.is_err());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), 0);
    }

    #[test]
    fn default_and_shared_pool_accounting_is_independent() {
        let default_wired = DEFAULT_SLABS.lock().unwrap().counts;
        let shared_wired = SHARED_SLABS.lock().unwrap().counts;
        assert!(std::ptr::eq(default_wired, &DEFAULT_COUNTS));
        assert!(std::ptr::eq(shared_wired, &SHARED_COUNTS));
        assert!(!std::ptr::eq(default_wired, shared_wired));

        let default_counts = counts();
        let shared_counts = counts();
        assert!(!std::ptr::eq(default_counts, shared_counts));
        let default_slabs = Mutex::new(Slabs::<u32> {
            counts: default_counts,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let shared_slabs = Mutex::new(Slabs::<u32> {
            counts: shared_counts,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });

        let default_a = place_in(&default_slabs, ALIGN, || Some(11)).unwrap();
        let default_b = place_in(&default_slabs, ALIGN, || Some(11)).unwrap();
        let shared_a = place_in(&shared_slabs, ALIGN, || Some(77)).unwrap();
        assert_eq!((default_a.0, default_a.1), (11, 0));
        assert_eq!((default_b.0, default_b.1), (11, ALIGN));
        assert_eq!((shared_a.0, shared_a.1), (77, 0));
        assert_eq!(default_counts.live.load(Relaxed), 2 * ALIGN);
        assert_eq!(shared_counts.live.load(Relaxed), ALIGN);
        assert_eq!(default_counts.kept.load(Relaxed), HEAP);
        assert_eq!(shared_counts.kept.load(Relaxed), HEAP);
        assert_eq!(default_counts.reserved.load(Relaxed), 0);
        assert_eq!(shared_counts.reserved.load(Relaxed), 0);

        drop((default_a, default_b, shared_a));
        let default_now = default_slabs.lock().unwrap().now.take();
        let shared_now = shared_slabs.lock().unwrap().now.take();
        drop((default_now, shared_now));
        assert_eq!(default_counts.live.load(Relaxed), 0);
        assert_eq!(shared_counts.live.load(Relaxed), 0);
        assert_eq!(default_counts.kept.load(Relaxed), 0);
        assert_eq!(shared_counts.kept.load(Relaxed), 0);
    }

    /// The debug layer's stored messages of severity warning or worse, as
    /// text; the queue is emptied.
    fn warnings_or_worse(queue: &windows::Win32::Graphics::Direct3D12::ID3D12InfoQueue) -> Vec<String> {
        use windows::Win32::Graphics::Direct3D12::{D3D12_MESSAGE, D3D12_MESSAGE_SEVERITY_WARNING};
        let mut said = Vec::new();
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        said.push(format!("{}: {}", m.Severity.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        said
    }

    /// Copies placed in both pools, as `crate::shadow` places them
    /// (`owned_copy`: a device-local unordered-access buffer;
    /// `mirrored`: a mapped `WRITE_BACK` L0 buffer), held by their heaps,
    /// past more than one heap each, then let go out of order: the debug
    /// layer says nothing. Run alone: the host is made with the debug layer
    /// on, and the pools' counts are the process's.
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn placed_copies_of_both_pools_draw_no_debug_layer_message() {
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
        use windows::core::Interface;
        // SAFETY: set before the host is made, on the one test thread that uses it.
        unsafe { std::env::set_var("LARP_D3D12_DEBUG", "1") };
        let Some(host) = crate::host::host() else {
            eprintln!("skipping placed_copies_of_both_pools_draw_no_debug_layer_message: no D3D12 host available");
            return;
        };
        let Ok(queue) = host.device.cast::<windows::Win32::Graphics::Direct3D12::ID3D12InfoQueue>() else {
            eprintln!(
                "skipping placed_copies_of_both_pools_draw_no_debug_layer_message: ID3D12InfoQueue unavailable (D3D12 Debug Layer / Graphics Tools not enabled)"
            );
            return;
        };
        let _ = warnings_or_worse(&queue);
        let sizes = [ALIGN, 300 << 10, LARGEST, 5 << 10, 700 << 10];
        let (mut default_heaps, mut shared_heaps) = (Vec::new(), Vec::new());
        let mut copies: Vec<(ID3D12Resource, Placed)> = Vec::new();
        for i in 0..48 {
            let size = sizes[i % sizes.len()];
            let (heap, offset, placed) = place(size).expect("a default heap");
            let buffer = host.uav_buffer_from(&heap, offset, size).expect("a placed buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            if !default_heaps.iter().any(|h: &ID3D12Heap| h.as_raw() == heap.as_raw()) {
                default_heaps.push(heap.clone());
            }
            copies.push((buffer, placed));

            let (heap, offset, placed) = place_shared(size).expect("a shared heap");
            let (buffer, data) = host.shared_buffer_from(&heap, offset, size).expect("a placed mapped buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            // SAFETY: the mapping covers `size` bytes; a heap's range is
            // zeroed when made and never placed twice.
            unsafe {
                assert_eq!(*data, 0, "a fresh range starts zeroed");
                std::ptr::write_bytes(data, i as u8 + 1, size as usize);
                assert_eq!(*data.add(size as usize - 1), i as u8 + 1);
            }
            if !shared_heaps.iter().any(|h: &ID3D12Heap| h.as_raw() == heap.as_raw()) {
                shared_heaps.push(heap.clone());
            }
            copies.push((buffer, placed));
        }
        assert!(default_heaps.len() > 1, "the copies did not pass one default heap");
        assert!(shared_heaps.len() > 1, "the copies did not pass one shared heap");
        // The heaps live on only in the copies that hold them.
        drop(default_heaps);
        drop(shared_heaps);
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "placing");
        // Out of order: every third, then the rest from the back.
        let mut rest = Vec::new();
        for (i, copy) in copies.into_iter().enumerate() {
            if i % 3 == 0 {
                drop(copy);
            } else {
                rest.push(copy);
            }
        }
        while let Some(copy) = rest.pop() {
            drop(copy);
        }
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "letting go");
        // Small mirrored buffers allocated before and after an older copy retires
        // must each receive a fresh zeroed range and never alias or contaminate.
        let (heap_a, off_a, placed_a) = place_shared(ALIGN).expect("mirrored A");
        let (buf_a, ptr_a) = host.shared_buffer_from(&heap_a, off_a, ALIGN).expect("mapped A");
        assert!(crate::poolheap::hold(&buf_a, &heap_a));
        // SAFETY: `ptr_a` maps `ALIGN` bytes of a newly placed range.
        let slice_a = unsafe { std::slice::from_raw_parts_mut(ptr_a, ALIGN as usize) };
        assert!(slice_a.iter().all(|&b| b == 0), "mirrored A must start zeroed");
        slice_a.fill(0xA5);

        // Allocate B while A is still live (simulating before GPU retirement).
        let (heap_b, off_b, placed_b) = place_shared(ALIGN).expect("mirrored B");
        let (buf_b, ptr_b) = host.shared_buffer_from(&heap_b, off_b, ALIGN).expect("mapped B");
        assert!(crate::poolheap::hold(&buf_b, &heap_b));
        if heap_a.as_raw() == heap_b.as_raw() {
            assert_ne!(off_a, off_b, "concurrent mirrored buffers must not share an offset");
        }
        // SAFETY: `ptr_b` maps `ALIGN` bytes of a distinct range.
        let slice_b = unsafe { std::slice::from_raw_parts_mut(ptr_b, ALIGN as usize) };
        assert!(slice_b.iter().all(|&b| b == 0), "mirrored B must start zeroed");
        slice_b.fill(0x5A);
        assert!(slice_a.iter().all(|&b| b == 0xA5), "writing B must not affect A");

        // Retire A, then allocate C and verify fresh zeroed memory and B intact.
        drop((buf_a, placed_a, heap_a));
        assert!(slice_b.iter().all(|&b| b == 0x5A), "retiring A must not affect B");

        let (heap_c, off_c, placed_c) = place_shared(ALIGN).expect("mirrored C");
        let (buf_c, ptr_c) = host.shared_buffer_from(&heap_c, off_c, ALIGN).expect("mapped C");
        assert!(crate::poolheap::hold(&buf_c, &heap_c));
        if heap_b.as_raw() == heap_c.as_raw() {
            assert_ne!(off_b, off_c, "post-retire mirrored C must not share B's offset");
        }
        // SAFETY: `ptr_c` maps `ALIGN` bytes of a fresh range.
        let slice_c = unsafe { std::slice::from_raw_parts_mut(ptr_c, ALIGN as usize) };
        assert!(slice_c.iter().all(|&b| b == 0), "mirrored C must start zeroed");
        slice_c.fill(0x3C);
        assert!(slice_b.iter().all(|&b| b == 0x5A), "writing C must not affect B");
        assert!(slice_c.iter().all(|&b| b == 0x3C));

        drop((buf_b, placed_b, heap_b));
        drop((buf_c, placed_c, heap_c));
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "mirrored lifecycle");
        // SAFETY: the device made above.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        // The control, last: a placement off 64 KiB, which the layer reports.
        let (heap, offset, _placed) = place(ALIGN).expect("a default heap");
        assert!(host.uav_buffer_from(&heap, offset + 256, ALIGN).is_none());
        assert!(!warnings_or_worse(&queue).is_empty(), "the debug layer is not on: the test told nothing");
    }

    /// Measures 210 mirrored-buffer allocations against the committed fallback.
    /// Run alone on a D3D12 device:
    /// cargo test --locked --offline -p larp-gpu --lib mirrored_shared_slab_allocation_benchmark -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "manual D3D12 allocation benchmark; run alone on the target GPU"]
    fn mirrored_shared_slab_allocation_benchmark() {
        use std::time::Instant;

        let Some(host) = crate::host::host() else {
            eprintln!("skipping mirrored shared-slab benchmark: no D3D12 host");
            return;
        };
        let Some((heap, offset, placed)) = place_shared(ALIGN) else {
            eprintln!("skipping mirrored shared-slab benchmark: WRITE_BACK L0 heaps unavailable");
            return;
        };
        let Some((buffer, _data)) = host.shared_buffer_from(&heap, offset, ALIGN) else {
            let retired = SHARED_SLABS.lock().unwrap_or_else(|e| e.into_inner()).now.take();
            drop(retired);
            eprintln!("skipping mirrored shared-slab benchmark: placed WRITE_BACK buffer unavailable");
            return;
        };
        if !crate::poolheap::hold(&buffer, &heap) {
            // SAFETY: this test is the sole owner of the mapping and no CPU access follows.
            unsafe { buffer.Unmap(0, None) };
            drop((buffer, placed));
            let retired = SHARED_SLABS.lock().unwrap_or_else(|e| e.into_inner()).now.take();
            drop(retired);
            eprintln!("skipping mirrored shared-slab benchmark: could not retain test heap");
            return;
        }
        // SAFETY: this test is the sole owner of the mapping and no CPU access follows.
        unsafe { buffer.Unmap(0, None) };
        drop((buffer, placed));
        let retired = SHARED_SLABS.lock().unwrap_or_else(|e| e.into_inner()).now.take();
        drop(retired);

        let (warm, _data) = host
            .shared_buffer(crate::hostmem::Pool::Copies, ALIGN)
            .expect("committed warm-up buffer");
        // SAFETY: this test is the sole owner of the mapping and no CPU access follows.
        unsafe { warm.Unmap(0, None) };
        drop(warm);

        const COUNT: usize = 210;
        const ROUNDS: usize = 5;
        for size in [ALIGN, 256 << 10] {
            let mut committed_us = Vec::with_capacity(ROUNDS);
            let mut placed_us = Vec::with_capacity(ROUNDS);
            for round in 0..ROUNDS {
                let measure_committed = || {
                    let mut buffers = Vec::with_capacity(COUNT);
                    let started = Instant::now();
                    for _ in 0..COUNT {
                        let (buffer, _data) = host
                            .shared_buffer(crate::hostmem::Pool::Copies, size)
                            .expect("committed mirrored buffer");
                        buffers.push(buffer);
                    }
                    let elapsed = started.elapsed().as_micros();
                    for buffer in buffers {
                        // SAFETY: each resource was mapped by shared_buffer and is no longer accessed.
                        unsafe { buffer.Unmap(0, None) };
                    }
                    elapsed
                };
                let measure_placed = || {
                    let mut buffers = Vec::with_capacity(COUNT);
                    let started = Instant::now();
                    for _ in 0..COUNT {
                        let (heap, offset, placed) =
                            place_shared(size).expect("shared-slab placement");
                        let (buffer, _data) = host
                            .shared_buffer_from(&heap, offset, size)
                            .expect("placed mirrored buffer");
                        assert!(crate::poolheap::hold(&buffer, &heap));
                        crate::host::note_buffer("shared", &buffer, size);
                        buffers.push((buffer, placed));
                    }
                    let elapsed = started.elapsed().as_micros();
                    for (buffer, placed) in buffers {
                        // SAFETY: each resource was mapped by shared_buffer_from and is no longer accessed.
                        unsafe { buffer.Unmap(0, None) };
                        drop((buffer, placed));
                    }
                    let retired = SHARED_SLABS.lock().unwrap_or_else(|e| e.into_inner()).now.take();
                    drop(retired);
                    assert_eq!(SHARED_COUNTS.live.load(Relaxed), 0);
                    assert_eq!(SHARED_COUNTS.kept.load(Relaxed), 0);
                    assert_eq!(SHARED_COUNTS.reserved.load(Relaxed), 0);
                    elapsed
                };
                if round % 2 == 0 {
                    committed_us.push(measure_committed());
                    placed_us.push(measure_placed());
                } else {
                    placed_us.push(measure_placed());
                    committed_us.push(measure_committed());
                }
            }
            committed_us.sort_unstable();
            placed_us.sort_unstable();
            let committed = committed_us[ROUNDS / 2];
            let placed = placed_us[ROUNDS / 2].max(1);
            println!(
                "mirrored buffers: {COUNT} x {size} bytes; committed median {committed} us, shared-slab median {placed} us, speedup {:.2}x",
                committed as f64 / placed as f64,
            );
        }
    }

    #[test]
    fn pressure_blocks_new_slab_creation_but_reuses_room_in_current_slab() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let made = AtomicUsize::new(0);
        let checked = AtomicUsize::new(0);
        // Oversized or empty requests must reject before touching the pressure predicate.
        assert!(
            place_in_with(&slabs, 0, || { checked.fetch_add(1, Relaxed); true }, || unreachable!())
                .is_none()
        );
        assert!(
            place_in_with(&slabs, LARGEST + 1, || { checked.fetch_add(1, Relaxed); true }, || unreachable!())
                .is_none()
        );
        assert_eq!(checked.load(Relaxed), 0);

        // Under pressure with no current slab: must check lazily and refuse to allocate a new 16 MiB heap.
        assert!(
            place_in_with(&slabs, ALIGN, || { checked.fetch_add(1, Relaxed); false }, || {
                made.fetch_add(1, Relaxed);
                Some(1)
            })
            .is_none()
        );
        assert_eq!(checked.load(Relaxed), 1);
        assert_eq!(made.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.reserved.load(Relaxed), 0);

        // Normal allocation creates one slab.
        let a = place_in_with(&slabs, LARGEST, || { checked.fetch_add(1, Relaxed); true }, || {
            made.fetch_add(1, Relaxed);
            Some(10)
        })
        .unwrap();
        assert_eq!(checked.load(Relaxed), 2);
        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Fast-path hits in the current slab must NOT call the pressure predicate or make.
        let b = place_in_with(&slabs, LARGEST, || { checked.fetch_add(1, Relaxed); false }, || {
            made.fetch_add(1, Relaxed);
            Some(11)
        })
        .unwrap();
        assert_eq!((b.0, b.1), (10, LARGEST));
        assert_eq!(checked.load(Relaxed), 2);
        assert_eq!(made.load(Relaxed), 1);

        // Fill the rest of the 16 MiB slab.
        let mut rest = Vec::new();
        for _ in 0..14 {
            rest.push(place_in_with(&slabs, LARGEST, || unreachable!(), || unreachable!()).unwrap());
        }
        // Now full: under pressure, must check lazily and refuse to grow instead of calling make.
        assert!(
            place_in_with(&slabs, ALIGN, || { checked.fetch_add(1, Relaxed); false }, || {
                made.fetch_add(1, Relaxed);
                Some(12)
            })
            .is_none()
        );
        assert_eq!(checked.load(Relaxed), 3);
        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.reserved.load(Relaxed), 0);

        // Once every copy in the full slab is dropped, a pressured miss still retires the drained slab.
        drop((a, b, rest));
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert!(place_in_with(&slabs, ALIGN, || false, || unreachable!()).is_none());
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.reserved.load(Relaxed), 0);
    }

    #[test]
    fn take_drained_releases_drained_heap_outside_mutex_and_keeps_live_heap() {
        #[derive(Clone)]
        struct DropCheck {
            dropped: Arc<AtomicUsize>,
            unlocked_on_drop: Arc<AtomicUsize>,
            slabs: Weak<Mutex<Slabs<DropCheck>>>,
        }
        impl Drop for DropCheck {
            fn drop(&mut self) {
                self.dropped.fetch_add(1, Relaxed);
                if let Some(slabs) = self.slabs.upgrade() {
                    if slabs.try_lock().is_ok() {
                        self.unlocked_on_drop.fetch_add(1, Relaxed);
                    }
                }
            }
        }

        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::<DropCheck> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let dropped = Arc::new(AtomicUsize::new(0));
        let unlocked = Arc::new(AtomicUsize::new(0));
        let weak_slabs = Arc::downgrade(&slabs);

        let placed = place_in(&slabs, ALIGN, || {
            Some(DropCheck {
                dropped: Arc::clone(&dropped),
                unlocked_on_drop: Arc::clone(&unlocked),
                slabs: weak_slabs.clone(),
            })
        })
        .unwrap();
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Live copy still pins the slab: take_drained must keep it.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Drop the only live copy; the slab is now drained.
        drop(placed);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // While the mutex is held, take_drained skips without blocking.
        {
            let _busy = slabs.lock().unwrap();
            assert!(take_drained(&slabs).is_none());
        }

        // First uncontended drained sweep retains the slab (one-sweep hysteresis).
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Second consecutive drained sweep detaches the slab so the caller drops it off-lock.
        let detached = take_drained(&slabs);
        assert!(detached.is_some());
        assert_eq!(c.kept.load(Relaxed), 0);
        drop(detached);
        assert!(dropped.load(Relaxed) >= 1);
        assert_eq!(unlocked.load(Relaxed), dropped.load(Relaxed));
        assert!(take_drained(&slabs).is_none());
    }

    #[test]
    fn take_drained_retains_for_one_sweep_and_resets_hysteresis_on_reuse() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        });
        let made = AtomicUsize::new(0);

        let a = place_in(&slabs, ALIGN, || {
            made.fetch_add(1, Relaxed);
            Some(1)
        })
        .unwrap();
        assert_eq!(made.load(Relaxed), 1);
        drop(a);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // First drained sweep marks the slab idle once and retains it.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Reusing the retained slab (even if released before the next sweep)
        // resets the idle hysteresis without creating a replacement heap.
        let b = place_in(&slabs, ALIGN, || {
            made.fetch_add(1, Relaxed);
            Some(2)
        })
        .unwrap();
        assert_eq!((b.0, b.1), (1, ALIGN));
        assert_eq!(made.load(Relaxed), 1);
        drop(b);

        // The next drained sweep sees a freshly drained slab, so it retains again.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Only a second consecutive drained sweep without intervening reuse detaches it.
        assert_eq!(take_drained(&slabs), Some(1));
        assert_eq!(c.kept.load(Relaxed), 0);
        assert!(take_drained(&slabs).is_none());
    }

    #[test]
    fn take_drained_detaches_exhausted_slab_on_first_sweep() {
        const ONE_MIB: u64 = 1024 * 1024;
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            bins: [const { None }; SMALL_CLASSES],
        }));
        let made = AtomicUsize::new(0);

        for i in 0..16 {
            let placed = place_in(&slabs, ONE_MIB, || {
                let id = made.fetch_add(1, Relaxed);
                Some(DropProbe {
                    id,
                    drops: Arc::clone(&drops),
                    slabs: Arc::downgrade(&slabs),
                })
            })
            .unwrap();
            assert_eq!(placed.0.id, 0);
            assert_eq!(placed.1, i * ONE_MIB);
            drop(placed);
        }

        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().next, HEAP);

        // Exhausted slab (`next == HEAP`, `fit(next, ALIGN).is_none()`) cannot
        // serve any future placement and must detach on the first idle sweep.
        let detached = take_drained(&slabs);
        assert!(detached.is_some());
        assert_eq!(c.kept.load(Relaxed), 0);
        let drops_before = drops.lock().unwrap()[0];
        drop(detached);
        assert_eq!(drops.lock().unwrap()[0], drops_before + 1);
        assert!(take_drained(&slabs).is_none());
    }
}
