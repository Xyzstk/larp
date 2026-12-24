use super::{Arc, InstanceUploads, REUSE_INSTANCE_TABLE_WORDS};

// Model the recording call: failed scratch allocation exits the job before publication.
fn address(
    store: &mut InstanceUploads<[u64; 2]>,
    snapshot: Arc<[u64; 2]>,
    reusable: bool,
    alloc: impl FnOnce() -> Option<[u64; 2]>,
) -> Option<[u64; 2]> {
    let (pair, remember) = store.resolve(&snapshot, reusable, alloc)?;
    if remember {
        store.remember(snapshot, pair);
    }
    Some(pair)
}

#[test]
fn only_a_complete_pair_from_the_same_snapshot_is_reused() {
    let a = Arc::new([1u64, 2]);
    let b = Arc::new(*a); // Equal contents do not imply an identical snapshot.
    let mut uploads = InstanceUploads { last: None };
    assert_eq!(
        address(&mut uploads, a.clone(), true, || Some([1, 2])),
        Some([1, 2])
    );
    assert_eq!(
        address(&mut uploads, a.clone(), true, || panic!("duplicate upload")),
        Some([1, 2])
    );
    assert_eq!(address(&mut uploads, b.clone(), true, || None), None);
    assert_eq!(
        address(&mut uploads, a.clone(), true, || panic!("lost pair")),
        Some([1, 2])
    );
    assert_eq!(
        address(&mut uploads, b.clone(), true, || Some([3, 4])),
        Some([3, 4])
    );
    assert_eq!(
        address(&mut uploads, b.clone(), true, || panic!("duplicate retry")),
        Some([3, 4])
    );
    assert_eq!(
        address(&mut uploads, a, true, || Some([5, 6])),
        Some([5, 6])
    );
}

#[test]
fn one_job_takes_no_reference_and_each_recording_uses_its_own_address() {
    let snapshot = Arc::new([1, 2]);
    let mut one = InstanceUploads { last: None };
    let weak = Arc::downgrade(&snapshot);
    assert_eq!(
        address(&mut one, snapshot.clone(), false, || Some([1, 2])),
        Some([1, 2])
    );
    assert!(one.last.is_none());
    assert_eq!(weak.strong_count(), 1);
    assert_eq!(
        address(&mut one, snapshot, true, || Some([11, 12])),
        Some([11, 12])
    );
    assert_eq!(weak.strong_count(), 1);
    let mut another = InstanceUploads { last: None };
    assert_eq!(
        address(&mut another, weak.upgrade().unwrap(), true, || Some([
            21, 22
        ])),
        Some([21, 22])
    );
    assert_eq!(weak.strong_count(), 2);
    drop(one);
    drop(another);
    assert!(weak.upgrade().is_none());
}

use std::{hint::black_box, time::Instant};

struct Snapshot {
    table: Vec<u64>,
    offsets: Vec<u32>,
}
struct Arena {
    bytes: Vec<u64>,
    next: usize,
    copies: usize,
    actual: usize,
}
impl Arena {
    #[inline]
    fn upload(&mut self, snap: &Snapshot) -> Option<[u64; 2]> {
        let mut p = [0u64; 2];
        for (i, (src, n)) in [
            (snap.table.as_ptr().cast::<u8>(), snap.table.len() * 8),
            (snap.offsets.as_ptr().cast::<u8>(), snap.offsets.len() * 4),
        ]
        .into_iter()
        .enumerate()
        {
            let at = self.next;
            self.next += n.max(16).next_multiple_of(256);
            assert!(self.next <= self.bytes.len() * 8);
            // SAFETY: n is the initialized source slice length in bytes. The independent
            // scratch allocation is bounded above and both ranges are disjoint.
            unsafe {
                std::ptr::copy_nonoverlapping(src, self.bytes.as_mut_ptr().cast::<u8>().add(at), n);
            }
            p[i] = at as u64;
            self.copies += 1;
            self.actual += n;
        }
        Some(p)
    }
}
#[inline(never)]
fn run<const REUSE: bool>(
    data: &[Arc<Snapshot>; 2],
    jobs: usize,
    alt: bool,
    arena: &mut Arena,
    repeat: usize,
) -> (u128, usize, usize, u64) {
    let start = Instant::now();
    let mut ck = 0u64;
    arena.actual = 0;
    arena.copies = 0;
    for _ in 0..repeat {
        let mut cache = InstanceUploads { last: None };
        arena.next = 0;
        for j in 0..jobs {
            let s = black_box(&data[if alt { j % 2 } else { 0 }]).clone();
            let reusable = REUSE && jobs > 1 && s.table.len() >= REUSE_INSTANCE_TABLE_WORDS;
            let pair = if REUSE {
                let (pair, remember) = cache.resolve(&s, reusable, || arena.upload(&s)).unwrap();
                if remember {
                    cache.remember(s, pair);
                }
                pair
            } else {
                arena.upload(&s).unwrap()
            };
            // An unseen command consumer can read the entire scratch region.
            black_box(&arena.bytes[..arena.next / 8]);
            ck = ck
                .wrapping_add(arena.bytes[pair[0] as usize / 8])
                .wrapping_add(arena.bytes[pair[1] as usize / 8] & 0xffffffff);
        }
    }
    (start.elapsed().as_nanos(), arena.copies, arena.actual, ck)
}
/// CPU-copy proxy, not a GPU submission, memory-pressure test, or gameplay benchmark.
/// No duration is asserted; comparable scratch bytes, addresses and contents are checked.
#[test]
#[ignore = "opt-in CPU-copy microbenchmark; run optimized, serially"]
fn benchmark_instance_upload_pairs() {
    for n in [64usize, 256, 512, 1024, 4096] {
        let make = |k: u64| {
            Arc::new(Snapshot {
                table: (0..2 * n as u64).map(|i| i ^ k).collect(),
                offsets: (0..n as u32).map(|i| i ^ (k as u32)).collect(),
            })
        };
        let d = [make(5), make(77)];
        for jobs in [1usize, 4, 16] {
            for alt in [false, true] {
                if jobs == 1 && alt {
                    continue;
                }
                let mut arena = Arena {
                    bytes: vec![0; (20 * n + 512) * jobs / 8],
                    next: 0,
                    actual: 0,
                    copies: 0,
                };
                let rounds = (24_000_000 / (n * 20 * jobs)).clamp(128, 16000);
                let mut qs = Vec::<f64>::new();
                let (mut old, mut new) = (0, 0);
                for t in 0..9 {
                    let (a, b) = if t % 2 == 0 {
                        let a = run::<false>(&d, jobs, alt, &mut arena, rounds);
                        let b = run::<true>(&d, jobs, alt, &mut arena, rounds);
                        (a, b)
                    } else {
                        let b = run::<true>(&d, jobs, alt, &mut arena, rounds);
                        let a = run::<false>(&d, jobs, alt, &mut arena, rounds);
                        (a, b)
                    };
                    assert_eq!(a.3, b.3);
                    let expected = if alt || jobs == 1 || n * 2 < REUSE_INSTANCE_TABLE_WORDS {
                        jobs
                    } else {
                        1
                    };
                    assert_eq!(a.1, rounds * jobs * 2);
                    assert_eq!(b.1, rounds * expected * 2);
                    assert_eq!(a.2, rounds * jobs * 20 * n);
                    assert_eq!(b.2, rounds * expected * 20 * n);
                    old = a.2 / rounds;
                    new = b.2 / rounds;
                    qs.push(b.0 as f64 / a.0 as f64);
                }
                qs.sort_by(f64::total_cmp);
                println!(
                    "{n:4} jobs={jobs:2} alt={alt:5} bytes={old}/{new} medianB/A={:.3} spread {:.3}..{:.3}",
                    qs[4], qs[0], qs[8]
                );
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
#[test]
fn report_window_keeps_singletons_misses_and_hit_bytes_distinct() {
    use super::InstanceUploadStats;
    let mut first = InstanceUploadStats::default();
    first.job(false, false, 1_280); // singleton or small table
    first.job(true, false, 81_920); // first upload in a qualifying run
    first.job(true, true, 81_920);
    let mut second = InstanceUploadStats::default();
    second.job(true, false, 20_480); // new recording still starts with its own upload
    second.job(true, true, 20_480);
    let mut window = InstanceUploadStats::default();
    window.add_run(first);
    window.add_run(second);
    assert_eq!(
        std::mem::take(&mut window),
        InstanceUploadStats {
            jobs: 5,
            eligible: 4,
            reused: 2,
            skipped_bytes: 102_400
        }
    );
    assert_eq!(window, InstanceUploadStats::default());
}
