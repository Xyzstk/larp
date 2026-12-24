//! Manual multi-threaded measurement of the default XMem allocation registry.
//! Run in release mode with:
//! cargo test -p larp-hle --lib xmem_alloc_free_contention_bench --release -- --ignored --nocapture --test-threads=1

use super::*;
use std::hint::black_box;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

const SIZE: usize = 64;
const BATCH: usize = 8;
const ITERATIONS: usize = 10_000;
const SAMPLES: usize = 5;
const WORKERS: [usize; 4] = [1, 2, 4, 8];

fn xmem_pairs(workers: usize, iterations: usize) -> Duration {
    let gate = Arc::new(Barrier::new(workers + 1));
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                let mut blocks = Vec::with_capacity(BATCH);
                gate.wait();
                for _ in 0..iterations {
                    for _ in 0..BATCH {
                        let block = XMemAllocDefault(SIZE, 0);
                        assert!(!block.is_null(), "XMem allocation failed");
                        blocks.push(black_box(block));
                    }
                    for block in blocks.iter().copied() {
                        XMemFreeDefault(black_box(block), 0);
                    }
                    blocks.clear();
                }
            })
        })
        .collect();

    let start = Instant::now();
    gate.wait();
    for handle in handles {
        handle.join().expect("XMem worker panicked");
    }
    start.elapsed()
}

fn raw_pairs(workers: usize, iterations: usize, layout: Layout) -> Duration {
    let gate = Arc::new(Barrier::new(workers + 1));
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                let mut blocks = Vec::with_capacity(BATCH);
                gate.wait();
                for _ in 0..iterations {
                    for _ in 0..BATCH {
                        // SAFETY: layout is non-zero and each returned block is
                        // deallocated exactly once with the same layout below.
                        let block = unsafe { std::alloc::alloc(layout) };
                        assert!(!block.is_null(), "raw allocation failed");
                        blocks.push(black_box(block));
                    }
                    for block in blocks.iter().copied() {
                        // SAFETY: every block came from alloc(layout) above.
                        unsafe { std::alloc::dealloc(black_box(block), layout) };
                    }
                    blocks.clear();
                }
            })
        })
        .collect();

    let start = Instant::now();
    gate.wait();
    for handle in handles {
        handle.join().expect("raw allocator worker panicked");
    }
    start.elapsed()
}

#[test]
#[ignore = "manual release-mode multi-thread contention benchmark"]
fn xmem_alloc_free_contention_bench() {
    // Keep the global byte counter stable relative to other XMem unit tests.
    let _guard = super::tests::heap_bytes_guard();
    let layout = layout(SIZE, 0).expect("benchmark allocation layout");

    // Grow the registry deterministically to the largest concurrent batch and
    // warm the system allocator before collecting measurements.
    let warm_count = WORKERS[WORKERS.len() - 1] * BATCH;
    let mut warm = Vec::with_capacity(warm_count);
    for _ in 0..warm_count {
        let block = XMemAllocDefault(SIZE, 0);
        assert!(!block.is_null(), "XMem warmup allocation failed");
        warm.push(block);
    }
    for block in warm {
        XMemFreeDefault(block, 0);
    }
    let _ = raw_pairs(8, 1_000, layout);
    let before = HEAP_BYTES.load(Ordering::Relaxed);

    for workers in WORKERS {
        let pairs = (workers * ITERATIONS * BATCH) as u128;
        let mut xmem = Vec::with_capacity(SAMPLES);
        let mut raw = Vec::with_capacity(SAMPLES);

        // Alternate the two paths to reduce frequency and thermal drift.
        for sample in 0..SAMPLES {
            if sample % 2 == 0 {
                xmem.push(xmem_pairs(workers, ITERATIONS).as_nanos() / pairs);
                raw.push(raw_pairs(workers, ITERATIONS, layout).as_nanos() / pairs);
            } else {
                raw.push(raw_pairs(workers, ITERATIONS, layout).as_nanos() / pairs);
                xmem.push(xmem_pairs(workers, ITERATIONS).as_nanos() / pairs);
            }
        }
        xmem.sort_unstable();
        raw.sort_unstable();
        let xmem_spread = xmem[SAMPLES - 1] - xmem[0];
        let raw_spread = raw[SAMPLES - 1] - raw[0];
        println!(
            "xmem contention workers={workers} xmem_ns/pair_median={} spread={} samples={xmem:?} raw_ns/pair_median={} spread={} samples={raw:?}",
            xmem[SAMPLES / 2],
            xmem_spread,
            raw[SAMPLES / 2],
            raw_spread,
        );
    }

    assert_eq!(
        HEAP_BYTES.load(Ordering::Relaxed),
        before,
        "all benchmark allocations must be freed"
    );
}
