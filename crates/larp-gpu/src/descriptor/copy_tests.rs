//! The device's `CopyDescriptors` ([`super::copy`]).

use super::{SAMPLERS, VIEWS_KIND, copy, increment};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// This thread's allocations. Const-initialised and never dropped, so the
    /// allocator may count in it at any time.
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

/// The system's allocator, counting for the thread that calls it.
struct Counted;

#[global_allocator]
static ALLOCATOR: Counted = Counted;

fn count() {
    let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
}

// SAFETY: every call goes to `System` with the caller's own arguments, and
// counting neither allocates nor unwinds.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        // SAFETY: as above.
        unsafe { System.realloc(at, layout, size) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(at, layout) }
    }
}

fn allocations(f: impl FnOnce()) -> usize {
    let before = ALLOCATIONS.get();
    f();
    ALLOCATIONS.get() - before
}

/// The device's call, with a size per range or none (one descriptor each).
fn call(dst: &[u64], dst_sizes: Option<&[u32]>, src: &[u64], src_sizes: Option<&[u32]>, kind: u32) {
    for (starts, sizes) in [(dst, dst_sizes), (src, src_sizes)] {
        assert!(sizes.is_none_or(|s| s.len() == starts.len()));
    }
    let at = |sizes: Option<&[u32]>| sizes.map_or(std::ptr::null(), <[u32]>::as_ptr);
    copy(
        std::ptr::null(),
        dst.len() as u32,
        dst.as_ptr(),
        at(dst_sizes),
        src.len() as u32,
        src.as_ptr(),
        at(src_sizes),
        kind,
    );
}

/// A copy of any number of ranges allocates nothing.
#[test]
fn a_copy_of_many_ranges_allocates_nothing() {
    let step = u64::from(increment(SAMPLERS).unwrap());
    let from: [[u8; 16]; 8] = std::array::from_fn(|i| [i as u8 + 1; 16]);
    let mut to = [[0u8; 16]; 8];
    let (src, dst) = (from.as_ptr() as u64, to.as_mut_ptr() as u64);
    let sources: [u64; 8] = std::array::from_fn(|i| src + i as u64 * step);
    let targets = [dst, dst + 3 * step];
    let mut run = || call(&targets, Some(&[3, 5]), &sources, None, SAMPLERS);
    // What is set up once per process is set up here.
    run();
    assert_eq!(allocations(&mut run), 0);
    assert_eq!(to, from);
    // The count itself counts.
    assert_eq!(allocations(|| drop(std::hint::black_box(Box::new(7u64)))), 1);
}

/// The sources are laid end to end and cut to the targets' lengths, in order:
/// ranges of no length are passed over on both sides, and what finds no more
/// room is left out.
#[test]
fn ranges_are_gathered_and_scattered_in_order() {
    let step = u64::from(increment(VIEWS_KIND).unwrap());
    let from: [[u8; 32]; 6] = std::array::from_fn(|i| [i as u8 + 1; 32]);
    let src = from.as_ptr() as u64;
    let at = |base: u64, i: u64| base + i * step;
    let firsts = |to: &[[u8; 32]]| to.iter().map(|d| d[0]).collect::<Vec<_>>();

    let mut to = [[0u8; 32]; 7];
    let dst = to.as_mut_ptr() as u64;
    call(
        &[at(dst, 5), at(dst, 0), at(dst, 1)],
        Some(&[1, 0, 3]),
        &[at(src, 0), at(src, 5), at(src, 3)],
        Some(&[2, 0, 3]),
        VIEWS_KIND,
    );
    // Descriptors 1 and 2, then 4, 5 and 6, of which the last has no room.
    assert_eq!(firsts(&to), [0, 2, 4, 5, 0, 1, 0]);
    assert!(to.iter().all(|d| d.iter().all(|&b| b == d[0])), "whole descriptors");

    // Without sizes every range is one descriptor.
    let mut to = [[0u8; 32]; 3];
    let dst = to.as_mut_ptr() as u64;
    call(&[at(dst, 2), at(dst, 0)], None, &[at(src, 5), at(src, 2), at(src, 1)], None, VIEWS_KIND);
    assert_eq!(firsts(&to), [3, 0, 6]);
}
