//! Focused lock-contention benchmark for the Bink movie-state lookup.
//!
//! Run with:
//! `cargo test --release -p larp-hle bink_movie_state_lock_contention -- --ignored --nocapture`
//!
//! The baseline serializes every callback through one Mutex and rewrites the
//! skipped movie's terminal frame fields on every hit. Alternatives are:
//! - RwLock + per-movie Mutex, preserving those repeated writes;
//! - RwLock read-only hits, assuming terminal fields are initialized once when
//!   the movie is first classified;
//! - sharded Mutexes, preserving repeated writes while allowing distinct
//!   handles to proceed independently.
//!
//! Slot atomics model frame-field stores without an unsafe shared Movie pointer.
//! Reported ns/op is wall-clock time divided by total worker operations
//! (aggregate throughput, not single-call latency).

use std::collections::HashMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Barrier, Mutex, RwLock};
use std::time::{Duration, Instant};

const SHARDS: usize = 16;
const ITERATIONS: usize = 40_000;
const SAMPLES: usize = 5;
const FRAMES: u32 = 300;

#[repr(align(64))]
struct Slot {
    frame_num: AtomicU32,
    last_frame_num: AtomicU32,
}

impl Slot {
    fn new() -> Self {
        Self {
            frame_num: AtomicU32::new(1),
            last_frame_num: AtomicU32::new(0),
        }
    }
}

struct ReadState {
    skip: bool,
    frame_lock: Mutex<()>,
}

fn mutex_hit(movies: &Mutex<HashMap<usize, bool>>, key: usize, slot: &Slot) -> bool {
    let movies = movies.lock().unwrap_or_else(|e| e.into_inner());
    let skip = *movies.get(&key).expect("benchmark key is pre-populated");
    if skip {
        slot.frame_num.store(FRAMES, Ordering::Relaxed);
        slot.last_frame_num.store(FRAMES, Ordering::Relaxed);
    }
    skip
}

fn rwlock_locked_hit(movies: &RwLock<HashMap<usize, ReadState>>, key: usize, slot: &Slot) -> bool {
    let movies = movies.read().unwrap_or_else(|e| e.into_inner());
    let state = movies.get(&key).expect("benchmark key is pre-populated");
    if state.skip {
        // Keep the map read guard until per-movie writes finish: close() takes
        // the map write lock before removing this handle.
        let _frame = state.frame_lock.lock().unwrap_or_else(|e| e.into_inner());
        slot.frame_num.store(FRAMES, Ordering::Relaxed);
        slot.last_frame_num.store(FRAMES, Ordering::Relaxed);
    }
    state.skip
}

fn rwlock_read_hit(movies: &RwLock<HashMap<usize, bool>>, key: usize) -> bool {
    let movies = movies.read().unwrap_or_else(|e| e.into_inner());
    *movies.get(&key).expect("benchmark key is pre-populated")
}

fn shard_for(key: usize) -> usize {
    (key >> 4) & (SHARDS - 1)
}

fn sharded_hit(shards: &[Mutex<HashMap<usize, bool>>; SHARDS], key: usize, slot: &Slot) -> bool {
    let movies = shards[shard_for(key)]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let skip = *movies.get(&key).expect("benchmark key is pre-populated");
    if skip {
        slot.frame_num.store(FRAMES, Ordering::Relaxed);
        slot.last_frame_num.store(FRAMES, Ordering::Relaxed);
    }
    skip
}

fn measure<F>(threads: usize, keys: &[usize], slots: &[Slot], hit: F) -> Duration
where
    F: Fn(usize, &Slot) -> bool + Sync,
{
    let barrier = Barrier::new(threads + 1);
    let started = std::thread::scope(|scope| {
        for worker in 0..threads {
            let key = keys[worker % keys.len()];
            let slot = &slots[worker % slots.len()];
            let hit = &hit;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for _ in 0..ITERATIONS {
                    black_box(hit(key, slot));
                }
            });
        }
        let started = Instant::now();
        barrier.wait();
        started
    });
    started.elapsed()
}

fn ns_per_op(elapsed: Duration, threads: usize) -> f64 {
    elapsed.as_secs_f64() * 1e9 / (threads * ITERATIONS) as f64
}

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn run_case(threads: usize, distinct_movies: bool, skip: bool) {
    let movie_count = if distinct_movies { threads } else { 1 };
    // 0x30-byte spacing resembles small heap-allocated handles and distributes
    // these keys across the 16 pointer-hash shards.
    let keys: Vec<usize> = (0..movie_count).map(|i| 0x10000 + i * 0x30).collect();
    let slots: Vec<Slot> = (0..movie_count).map(|_| Slot::new()).collect();

    let mutex = Mutex::new(
        keys.iter()
            .copied()
            .map(|key| (key, skip))
            .collect::<HashMap<_, _>>(),
    );
    let rwlock_locked = RwLock::new(
        keys.iter()
            .copied()
            .map(|key| {
                (
                    key,
                    ReadState {
                        skip,
                        frame_lock: Mutex::new(()),
                    },
                )
            })
            .collect::<HashMap<_, _>>(),
    );
    let rwlock_read = RwLock::new(
        keys.iter()
            .copied()
            .map(|key| (key, skip))
            .collect::<HashMap<_, _>>(),
    );
    let shards: [Mutex<HashMap<usize, bool>>; SHARDS] =
        std::array::from_fn(|_| Mutex::new(HashMap::new()));
    for &key in &keys {
        shards[shard_for(key)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, skip);
    }

    // Warm all four paths before collecting samples.
    let _ = measure(threads, &keys, &slots, |key, slot| {
        mutex_hit(&mutex, key, slot)
    });
    let _ = measure(threads, &keys, &slots, |key, slot| {
        rwlock_locked_hit(&rwlock_locked, key, slot)
    });
    let _ = measure(threads, &keys, &slots, |key, _slot| {
        rwlock_read_hit(&rwlock_read, key)
    });
    let _ = measure(threads, &keys, &slots, |key, slot| {
        sharded_hit(&shards, key, slot)
    });

    let mut mutex_ns = Vec::with_capacity(SAMPLES);
    let mut rwlock_locked_ns = Vec::with_capacity(SAMPLES);
    let mut rwlock_read_ns = Vec::with_capacity(SAMPLES);
    let mut sharded_ns = Vec::with_capacity(SAMPLES);
    for sample in 0..SAMPLES {
        if sample % 2 == 0 {
            mutex_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    mutex_hit(&mutex, key, slot)
                }),
                threads,
            ));
            rwlock_locked_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    rwlock_locked_hit(&rwlock_locked, key, slot)
                }),
                threads,
            ));
            rwlock_read_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, _slot| {
                    rwlock_read_hit(&rwlock_read, key)
                }),
                threads,
            ));
            sharded_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    sharded_hit(&shards, key, slot)
                }),
                threads,
            ));
        } else {
            sharded_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    sharded_hit(&shards, key, slot)
                }),
                threads,
            ));
            rwlock_read_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, _slot| {
                    rwlock_read_hit(&rwlock_read, key)
                }),
                threads,
            ));
            rwlock_locked_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    rwlock_locked_hit(&rwlock_locked, key, slot)
                }),
                threads,
            ));
            mutex_ns.push(ns_per_op(
                measure(threads, &keys, &slots, |key, slot| {
                    mutex_hit(&mutex, key, slot)
                }),
                threads,
            ));
        }
    }

    let mutex = median(mutex_ns);
    let rwlock_locked = median(rwlock_locked_ns);
    let rwlock_read = median(rwlock_read_ns);
    let sharded = median(sharded_ns);
    println!(
        "bink-lock: threads={threads} movies={movie_count} skip={skip} calls/thread={ITERATIONS} median aggregate ns/op: mutex={mutex:.1} rwlock-per-movie={rwlock_locked:.1} rwlock-read-only={rwlock_read:.1} sharded16={sharded:.1}; speedup read-only={:.2}x sharded={:.2}x",
        mutex / rwlock_read,
        mutex / sharded,
    );
}

#[test]
#[ignore = "benchmark"]
fn bink_movie_state_lock_contention() {
    for threads in [1, 4, 8] {
        for distinct_movies in [true, false] {
            for skip in [false, true] {
                run_case(threads, distinct_movies, skip);
            }
        }
    }
}
