//! Bounded preference among already-admitted graphics work only. This policy
//! does not own pipelines, permits, or resource residency.

/// At most this many hot picks before preferring an eligible ordinary entry.
pub(super) const HOT_BURST: u8 = 3;

/// A selection and the earliest possible index of a historical entry.
pub(super) struct Choice {
    pub(super) index: usize,
    pub(super) first_possible: usize,
}

/// Pick within the supplied, already bounded window. The caller maintains
/// a conservative lower bound on the first marked entry, measured in the
/// same deque. Skipping the unmarked prefix avoids rescanning it on every
/// pop when history is sparse. A stale bound may cost work, never coverage.
pub(super) fn pick(
    len: usize,
    first_possible: usize,
    streak: u8,
    mut historical: impl FnMut(usize) -> bool,
    mut eligible: impl FnMut(usize) -> bool,
) -> Choice {
    if streak < HOT_BURST {
        let mut first = None;
        for i in first_possible..len {
            if !historical(i) {
                continue;
            }
            first.get_or_insert(i);
            if eligible(i) {
                return Choice {
                    index: i,
                    first_possible: first.unwrap_or(i),
                };
            }
        }
        // No eligible hot entry in view. Preserve the old conflict-aware
        // fallback, and remember the prefix proven not to contain a mark.
        Choice {
            index: (0..len).find(|&i| eligible(i)).unwrap_or(0),
            first_possible: first.unwrap_or(first_possible.max(len)),
        }
    } else {
        let mut first = None;
        for i in 0..len {
            // The prefix below the bound is ordinary without a lookup.
            let ordinary = i < first_possible || !historical(i);
            if (ordinary || first.is_none()) && eligible(i) {
                if ordinary {
                    return Choice {
                        index: i,
                        first_possible,
                    };
                }
                first = Some(i);
            }
        }
        Choice {
            index: first.unwrap_or(0),
            first_possible,
        }
    }
}

/// A deque removal shifts the lower bound only when it was before it.
pub(super) fn removed_before(first_possible: usize, index: usize) -> usize {
    first_possible - usize::from(index < first_possible)
}

/// Stay saturated if ordinary entries are all absent or conflicting. Reset
/// only on an ordinary pick, allowing it promptly when it becomes eligible.
pub(super) fn after_pick(streak: u8, historical: bool) -> u8 {
    if historical {
        streak.saturating_add(1).min(HOT_BURST)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Candidate {
        Historical,
        Ineligible,
        Ordinary,
    }
    use Candidate::{Historical as Hot, Ineligible as X, Ordinary as Cold};

    fn pick_cases(candidates: impl IntoIterator<Item = Candidate>, streak: u8) -> usize {
        let candidates: Vec<_> = candidates.into_iter().collect();
        pick(
            candidates.len(),
            0,
            streak,
            |i| candidates[i] == Hot,
            |i| candidates[i] != X,
        )
        .index
    }

    #[test]
    fn prefer_history_without_crossing_conflicts() {
        assert_eq!(pick_cases([Cold, X, Hot, Hot], 0), 2);
        assert_eq!(pick_cases([X, Cold, Hot], HOT_BURST), 1);
        assert_eq!(pick_cases([X, Cold, X], 0), 1);
        assert_eq!(pick_cases([X, X, Hot], HOT_BURST), 2);
        assert_eq!(pick_cases([X, X], 0), 0);
        assert_eq!(pick_cases([], 0), 0);
    }

    #[test]
    fn bounded_burst_and_saturated_fairness() {
        let mut streak = 0;
        for _ in 0..HOT_BURST {
            assert_eq!(pick_cases([Cold, Hot], streak), 1);
            streak = after_pick(streak, true);
        }
        assert_eq!(pick_cases([Cold, Hot], streak), 0);
        assert_eq!(pick_cases([X, Hot], streak), 1);
        assert_eq!(after_pick(streak, true), HOT_BURST);
        assert_eq!(after_pick(streak, false), 0);
    }

    #[test]
    fn historical_admission_rank_is_improved_in_bounded_window() {
        let mut queue = [Cold; 256];
        queue[64] = Hot;
        // The baseline chooses the first eligible entry; the previously
        // drawn PSO would otherwise be the 65th graphics admission.
        assert_eq!(queue.iter().position(|&x| x == Hot), Some(64));
        assert_eq!(pick_cases(queue, 0), 64);
        assert_eq!(pick_cases(queue, HOT_BURST), 0);
    }

    #[test]
    fn known_prefix_is_skipped_and_stale_bound_advances_conservatively() {
        let mut probes = Vec::new();
        let choice = pick(
            256,
            64,
            0,
            |i| {
                probes.push(i);
                i == 64
            },
            |_| true,
        );
        assert_eq!(choice.index, 64);
        assert_eq!(choice.first_possible, 64);
        assert_eq!(probes, [64]);

        // Promotion removed the first mark and a later hot entry is not
        // visible yet. Advance the bound without inventing a candidate.
        let choice = pick(256, 64, 0, |_| false, |_| true);
        assert_eq!(choice.index, 0);
        assert_eq!(choice.first_possible, 256);
        assert_eq!(removed_before(choice.first_possible, 0), 255);
        assert_eq!(removed_before(10, 10), 10);
        assert_eq!(removed_before(10, 12), 10);
        // Conflicting but still marked entry keeps its place in the bound.
        let choice = pick(256, 64, 0, |i| i == 64 || i == 90, |i| i != 64);
        assert_eq!(choice.index, 90);
        assert_eq!(choice.first_possible, 64);
    }

    #[test]
    fn lower_bound_matches_reference_for_exhaustive_small_windows() {
        // Four independent classes: cold/hot x eligible/conflicting.
        // Every conservative lower bound and every burst state must pick
        // exactly what the unoptimized full-lookahead policy would pick.
        const N: usize = 6;
        for encoded in 0..(1usize << (N * 2)) {
            let entries: Vec<_> = (0..N).map(|i| (encoded >> (i * 2)) & 3).collect();
            let hot = |i: usize| entries[i] & 1 != 0;
            let eligible = |i: usize| entries[i] & 2 == 0;
            let first_hot = (0..N).find(|&i| hot(i)).unwrap_or(N);
            for floor in 0..=first_hot {
                for streak in 0..=HOT_BURST {
                    let want_hot = streak < HOT_BURST;
                    let reference = (0..N)
                        .find(|&i| hot(i) == want_hot && eligible(i))
                        .or_else(|| (0..N).find(|&i| eligible(i)))
                        .unwrap_or(0);
                    let actual = pick(N, floor, streak, hot, eligible);
                    assert_eq!(
                        actual.index, reference,
                        "entries={entries:?} floor={floor} streak={streak}"
                    );
                    assert!(actual.first_possible <= first_hot);
                    let mut remaining = entries.clone();
                    remaining.remove(actual.index);
                    let earliest_remaining =
                        remaining.iter().position(|v| v & 1 != 0).unwrap_or(N - 1);
                    assert!(
                        removed_before(actual.first_possible, actual.index) <= earliest_remaining
                    );
                }
            }
        }
    }

    // One background worker, 32 ordinary creations and one historically
    // requested creation. The same draw asks for the historical job at 15
    // time units. Urgent work preempts pending (not in-flight) background
    // work in both paths. All values are illustrative service times, not
    // timings inferred for a real set of PSOs.
    fn virtual_replay(prioritise: bool) -> (u64, u64) {
        use std::collections::VecDeque;
        const ASK: u64 = 15;
        let mut jobs = VecDeque::from([false; 32]);
        jobs.push_back(true);
        let mut floor = 32;
        let mut now = 0;
        let mut hot_ready = 0;
        while !jobs.is_empty() {
            let at = if now >= ASK && hot_ready == 0 {
                jobs.iter().position(|&hot| hot).unwrap_or(0)
            } else if prioritise && hot_ready == 0 {
                pick(jobs.len(), floor, 0, |i| jobs[i], |_| true).index
            } else {
                0
            };
            let hot = jobs.remove(at).unwrap();
            floor = removed_before(floor, at);
            now += if hot { 40 } else { 2 };
            if hot {
                hot_ready = now;
            }
        }
        (hot_ready.saturating_sub(ASK), now)
    }

    #[test]
    fn controlled_replay_reduces_first_use_residual_without_more_work() {
        // Baseline starts the requested job at 16, completes at 56; the
        // earlier priority path starts it at 0 and completes at 40.
        assert_eq!(virtual_replay(false), (41, 104));
        assert_eq!(virtual_replay(true), (25, 104));
    }

    /// Run: cargo test -p larp-gpu --release history_policy::tests::first_use_replay_cost -- --ignored --nocapture
    /// Controlled wall-time experiment, not actual driver timings: sleep
    /// models a non-preemptible worker. Both versions perform the same
    /// jobs, with the same request point and one simulated compile permit.
    /// No time-dependent assertions; report the spread of alternating pairs.
    #[test]
    #[ignore = "controlled synthetic worker timing"]
    fn first_use_replay_cost() {
        use std::{
            collections::VecDeque,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
                mpsc,
            },
            thread,
            time::{Duration, Instant},
        };
        fn run(prioritise: bool) -> (f64, f64) {
            let requested = Arc::new(AtomicBool::new(false));
            let (start_tx, start_rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::channel();
            let job_requested = requested.clone();
            let worker = thread::spawn(move || {
                let mut jobs = VecDeque::from([false; 32]);
                jobs.push_back(true);
                let mut floor = 32;
                let mut hot_ready = false;
                let began = Instant::now();
                start_tx.send(began).unwrap();
                while !jobs.is_empty() {
                    let at = if job_requested.load(Ordering::Acquire) && !hot_ready {
                        jobs.iter().position(|&hot| hot).unwrap_or(0)
                    } else if prioritise && !hot_ready {
                        pick(jobs.len(), floor, 0, |i| jobs[i], |_| true).index
                    } else {
                        0
                    };
                    let hot = jobs.remove(at).unwrap();
                    floor = removed_before(floor, at);
                    thread::sleep(Duration::from_millis(if hot { 40 } else { 2 }));
                    if hot {
                        hot_ready = true;
                        ready_tx.send(Instant::now()).unwrap();
                    }
                }
                began.elapsed()
            });
            let began = start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            thread::sleep(Duration::from_millis(15).saturating_sub(began.elapsed()));
            let ask = Instant::now();
            requested.store(true, Ordering::Release);
            let ready = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let startup = worker.join().unwrap();
            (
                ready.saturating_duration_since(ask).as_secs_f64() * 1000.0,
                startup.as_secs_f64() * 1000.0,
            )
        }
        for turn in 0..5 {
            let (base, head) = if turn % 2 == 0 {
                (run(false), run(true))
            } else {
                let head = run(true);
                (run(false), head)
            };
            println!(
                "controlled pair {turn}: base wait {:.2} ms/startup {:.2} ms; historical wait {:.2} ms/startup {:.2} ms",
                base.0, base.1, head.0, head.1
            );
        }
    }

    /// Run: cargo test -p larp-gpu --release history_policy::tests::selector_cost -- --ignored --nocapture
    /// Synthetic policy cost only. Compare the same queue and eligibility
    /// predicate; the cost includes iterating, classifying and choosing an
    /// index, not queue ownership, driver calls or graph preparation.
    #[test]
    #[ignore = "component microbenchmark"]
    fn selector_cost() {
        use std::{
            collections::{HashSet, VecDeque},
            hint::black_box,
            time::Instant,
        };
        const REPS: usize = 200_000;
        for (scenario, historical, first) in [
            ("near", 4, 4),
            ("sparse", 64, 64),
            ("end", 255, 255),
            ("stale", 255, 0),
        ] {
            let entries: VecDeque<_> = (0..256usize).collect();
            let hot = HashSet::from([historical]);
            let conflicting = HashSet::from([0usize, 1, 2]);
            let run = |prioritise| {
                let began = Instant::now();
                let mut sum = 0;
                for _ in 0..REPS {
                    let entries = black_box(&entries);
                    let hot = black_box(&hot);
                    let conflicting = black_box(&conflicting);
                    let i = if prioritise {
                        pick(
                            entries.len(),
                            black_box(first),
                            black_box(0),
                            |i| hot.contains(&entries[i]),
                            |i| !conflicting.contains(&entries[i]),
                        )
                        .index
                    } else {
                        entries
                            .iter()
                            .position(|k| !conflicting.contains(k))
                            .unwrap_or(0)
                    };
                    sum += black_box(i);
                }
                black_box(sum);
                began.elapsed().as_nanos() as f64 / REPS as f64
            };
            for turn in 0..5 {
                let (base, head) = if turn % 2 == 0 {
                    (run(false), run(true))
                } else {
                    let head = run(true);
                    (run(false), head)
                };
                println!("{scenario} {turn}: base {base:.1} ns, historical {head:.1} ns");
            }
        }
    }
}
