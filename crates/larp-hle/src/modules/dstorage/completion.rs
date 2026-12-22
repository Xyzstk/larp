//! Running-read and status-error bookkeeping. Running order is numeric
//! submission order, even when workers finish out of order.
use std::collections::{BTreeMap, VecDeque};

type Address = Option<(usize, usize)>;

/// A lane's running reads. Starts normally append in order, and completion
/// can remove any sequence. A worker runs one job at a time (at most 64
/// workers), so this keeps a small allocation warm across empty intervals
/// instead of allocating and freeing tree nodes on each burst.
#[derive(Default)]
pub(super) struct RunningReads {
    entries: VecDeque<(u64, Address)>,
}

impl RunningReads {
    /// Record the destination of a started request. Preserve the old map's
    /// numeric ordering and replacement rule even for a nonmonotone sequence.
    #[inline]
    pub fn start(&mut self, seq: u64, dest: Address) {
        if self.entries.back().is_none_or(|&(last, _)| last < seq) {
            self.entries.push_back((seq, dest));
        } else {
            // Normally unreachable: starts follow the submitted read FIFO.
            // Keep exact numeric ordering across sequence rollover, and
            // replace a duplicate just as the old map insertion did.
            match self.entries.binary_search_by_key(&seq, |&(s, _)| s) {
                Ok(at) => self.entries[at].1 = dest,
                Err(at) => self.entries.insert(at, (seq, dest)),
            }
        }
    }

    /// Remove only the exact running sequence, returning its original range.
    /// Outer None is not running; Some(None) is a non-address destination.
    #[inline]
    pub fn finish(&mut self, seq: u64) -> Option<Address> {
        if self.entries.front().is_some_and(|&(first, _)| first == seq) {
            return self.entries.pop_front().map(|(_, dest)| dest);
        }
        if self.entries.back().is_some_and(|&(last, _)| last == seq) {
            return self.entries.pop_back().map(|(_, dest)| dest);
        }
        let at = self.entries.binary_search_by_key(&seq, |&(s, _)| s).ok()?;
        self.entries.remove(at).map(|(_, dest)| dest)
    }

    /// Earliest sequence still running, for status completion and close.
    #[inline]
    pub fn first(&self) -> Option<u64> {
        self.entries.front().map(|&(seq, _)| seq)
    }

    /// Number of running reads (including non-address destinations).
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is no running read to wait for.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Consume failures strictly before the status, returning the earliest
/// failure. Later failures remain available for the next status. The common
/// empty/no-earlier case avoids splitting a tree; an actual failed prefix
/// keeps the original efficient split/drop behavior, including large bursts.
#[inline]
pub(super) fn take_first_failure_before<T>(
    failures: &mut BTreeMap<u64, T>,
    status_seq: u64,
) -> Option<T> {
    if failures
        .first_key_value()
        .is_none_or(|(&seq, _)| seq >= status_seq)
    {
        return None;
    }
    let later = failures.split_off(&status_seq);
    std::mem::replace(failures, later).into_values().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(seq: u64) -> Address {
        if seq % 3 == 0 {
            None
        } else {
            Some(((seq & 0x7fff) as usize * 16, 16))
        }
    }

    #[test]
    fn exact_numeric_order_duplicate_and_wrap_match_map() {
        let mut running = RunningReads::default();
        let mut old = BTreeMap::new();
        for (seq, dest) in [
            (u64::MAX - 1, Some((8, 16))),
            (u64::MAX, None),
            (0, Some((32, 16))),
            (1, Some((64, 16))),
            (u64::MAX, Some((96, 16))),
            (0, None),
        ] {
            running.start(seq, dest);
            old.insert(seq, dest);
            assert_eq!(running.len(), old.len());
            assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
        }
        for seq in [3, u64::MAX, 1, 0, u64::MAX - 1, 0] {
            assert_eq!(running.finish(seq), old.remove(&seq));
            assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
            assert_eq!(running.len(), old.len());
        }
        assert!(running.is_empty());
    }

    #[test]
    fn out_of_order_completions_keep_exact_address_and_first_sequence() {
        let mut running = RunningReads::default();
        let mut old = BTreeMap::new();
        let mut serial = 0u64;
        for width in [1usize, 2, 4, 8, 16, 32, 64] {
            for _ in 0..8 {
                let base = serial;
                for i in 0..width {
                    let seq = base + i as u64;
                    running.start(seq, range(seq));
                    old.insert(seq, range(seq));
                }
                serial += width as u64;
                for i in 0..width {
                    let seq = base + ((i * 5 + 3) % width) as u64;
                    assert_eq!(running.finish(seq), old.remove(&seq));
                    assert_eq!(running.first(), old.first_key_value().map(|(&s, _)| s));
                    assert_eq!(running.len(), old.len());
                }
                assert!(running.is_empty());
                assert!(old.is_empty());
            }
        }
    }

    #[test]
    fn idle_bursts_retain_allocation_without_retaining_entries() {
        let mut running = RunningReads::default();
        for i in 0..64 {
            running.start(i, range(i));
        }
        let capacity = running.entries.capacity();
        for i in 0..64 {
            assert_eq!(running.finish(i), Some(range(i)));
        }
        assert_eq!(running.entries.capacity(), capacity);
        for i in 64..128 {
            running.start(i, range(i));
        }
        assert_eq!(running.entries.capacity(), capacity);
        for i in 64..128 {
            assert_eq!(running.finish(i), Some(range(i)));
        }
        assert!(running.is_empty());
        assert_eq!(running.first(), None);
        assert!(running.finish(127).is_none());
    }

    #[test]
    fn status_error_drain_matches_split_off_and_keeps_later_failures() {
        let mut old = BTreeMap::from([(0, -8), (1, -3), (5, -1), (7, -4), (u64::MAX, -2)]);
        let mut next = old.clone();
        for seq in [0, 2, 2, 6, 6, 8, u64::MAX] {
            let later = old.split_off(&seq);
            let want = std::mem::replace(&mut old, later).into_values().next();
            assert_eq!(take_first_failure_before(&mut next, seq), want);
            assert_eq!(next, old);
        }
        assert_eq!(next, BTreeMap::from([(u64::MAX, -2)]));
    }

    /// Compare the old unconditional split with the no-earlier fast path.
    /// Input construction/destruction is excluded; actual consumed prefix
    /// destruction remains inside the timed function, as in Lane::flush.
    #[test]
    #[ignore]
    fn failure_prefix_selection_cost() {
        use std::{hint::black_box, time::Instant};
        const STATUS: u64 = 1024;
        for (earlier, later) in [
            (0usize, 0usize),
            (0, 64),
            (1, 0),
            (1, 8),
            (8, 8),
            (64, 16),
            (512, 64),
        ] {
            let count = if earlier + later > 128 { 128 } else { 1024 };
            let run = |fast: bool| {
                let mut maps: Vec<BTreeMap<u64, i32>> = (0..count)
                    .map(|_| {
                        (0..earlier as u64)
                            .map(|k| (k, -1))
                            .chain((0..later as u64).map(|k| (STATUS + k, -2)))
                            .collect()
                    })
                    .collect();
                let start = Instant::now();
                let mut observed = 0;
                for map in &mut maps {
                    let seq = black_box(STATUS);
                    let first = if fast {
                        take_first_failure_before(map, seq)
                    } else {
                        let after = map.split_off(&seq);
                        std::mem::replace(map, after).into_values().next()
                    };
                    observed += usize::from(black_box(first).is_some());
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(observed, if earlier == 0 { 0 } else { count });
                assert!(
                    maps.iter()
                        .all(|m| m.len() == later && m.keys().all(|&s| s >= STATUS))
                );
                elapsed / count as u128
            };
            let mut a = Vec::new();
            let mut b = Vec::new();
            for i in 0..7 {
                if i % 2 == 0 {
                    a.push(run(false));
                    b.push(run(true));
                } else {
                    b.push(run(true));
                    a.push(run(false));
                }
            }
            a.sort_unstable();
            b.sort_unstable();
            eprintln!(
                "earlier={earlier} later={later} old ns/status {}/{}/{} new {}/{}/{}",
                a[0], a[3], a[6], b[0], b[3], b[6]
            );
        }
    }

    /// Actual old BTreeMap vs new running-read bookkeeping, isolated from
    /// read/decode and scheduler lock. Quiet release run:
    /// cargo test --release -p larp-hle --lib running_reads_cost -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore]
    fn running_reads_cost() {
        use std::{hint::black_box, time::Instant};
        // Fixed deterministic completion sequences outside each timed loop.
        // Each event removes one running request and may append one new one.
        #[derive(Clone, Copy)]
        enum Event {
            Start(u64),
            Finish(u64),
        }
        fn events(width: usize, out_of_order: bool, continuous: bool, count: usize) -> Vec<Event> {
            let mut out = Vec::new();
            if continuous {
                let mut active = Vec::new();
                for i in 0..width {
                    out.push(Event::Start(i as u64));
                    active.push(i as u64);
                }
                for i in 0..count {
                    let at = if out_of_order {
                        (i.wrapping_mul(13).wrapping_add(3)) % width
                    } else {
                        0
                    };
                    out.push(Event::Finish(active.remove(at)));
                    let seq = (width + i) as u64;
                    out.push(Event::Start(seq));
                    active.push(seq);
                }
                out.extend(active.into_iter().map(Event::Finish));
            } else {
                for round in 0..count / width {
                    let base = (round * width) as u64;
                    out.extend((0..width).map(|i| Event::Start(base + i as u64)));
                    out.extend((0..width).map(|i| {
                        Event::Finish(
                            base + if out_of_order {
                                ((i * 5 + 3) % width) as u64
                            } else {
                                i as u64
                            },
                        )
                    }));
                }
            }
            out
        }
        let old = |events: &[Event]| {
            let mut running = BTreeMap::new();
            let start = Instant::now();
            let mut check = 0u64;
            for &event in black_box(events) {
                match event {
                    Event::Start(s) => {
                        running.insert(s, range(s));
                    }
                    Event::Finish(s) => {
                        check += u64::from(black_box(running.remove(&s)).is_some());
                        black_box(running.first_key_value().map(|(&s, _)| s));
                    }
                }
            }
            assert!(running.is_empty());
            (start.elapsed().as_nanos(), check)
        };
        let new = |events: &[Event]| {
            let mut running = RunningReads::default();
            let start = Instant::now();
            let mut check = 0u64;
            for &event in black_box(events) {
                match event {
                    Event::Start(s) => running.start(s, range(s)),
                    Event::Finish(s) => {
                        check += u64::from(black_box(running.finish(s)).is_some());
                        black_box(running.first());
                    }
                }
            }
            assert!(running.is_empty());
            (start.elapsed().as_nanos(), check)
        };
        // At least three alternating samples; 20k starts per case, both
        // repeated idle bursts and a continuously busy lane.
        const N: usize = 20_000;
        for width in [1, 2, 4, 8, 16, 32, 64] {
            for continuous in [false, true] {
                for unordered in [false, true] {
                    let events = events(width, unordered, continuous, N);
                    let (_, want) = old(&events);
                    let (_, got) = new(&events);
                    assert_eq!(got, want);
                    let mut a = Vec::new();
                    let mut b = Vec::new();
                    for sample in 0..7 {
                        if sample % 2 == 0 {
                            a.push(old(&events).0);
                            b.push(new(&events).0);
                        } else {
                            b.push(new(&events).0);
                            a.push(old(&events).0);
                        }
                    }
                    a.sort_unstable();
                    b.sort_unstable();
                    eprintln!(
                        "workers={width} continuous={continuous} unordered={unordered} events={} old ns/event min/median/max {}/{}/{} new {}/{}/{}",
                        events.len(),
                        a[0] / events.len() as u128,
                        a[3] / events.len() as u128,
                        a[6] / events.len() as u128,
                        b[0] / events.len() as u128,
                        b[3] / events.len() as u128,
                        b[6] / events.len() as u128
                    );
                }
            }
        }
    }
}
