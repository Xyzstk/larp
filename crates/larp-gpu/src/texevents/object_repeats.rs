//! Counts potentially repeated uploads, not redundant writes or equal contents.
//! Only observed graphics pre-list sends are included. A successful ahead-slot
//! graphics present-copy submission delimits an interval, not a displayed frame.
//! Fallback presents don't delimit intervals; a sampled interval can span those.
//! Keep two consecutive intervals out of sixteen, then discard their history.
//! Counts describe those intervals only, not a population-wide estimate.
//! Enabled only with diagnostics and the process-latched LARP_CARD_TIMES switch.
//! No content comparison: other queues/title writes can change destination pixels.
//! Weak keys keep up to LIMIT history Arc allocations plus LIMIT staged weak
//! keys alive only as CPU backing storage, never the texture or its GPU memory.

use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use crate::resource::HostTexture;

const LIMIT: usize = 1024;
const SAMPLE_PERIOD: u64 = 16;

pub(crate) fn captures_interval(interval: u64) -> bool {
    matches!(interval % SAMPLE_PERIOD, 1 | 2)
}

fn changes_history(interval: u64) -> bool {
    matches!(interval % SAMPLE_PERIOD, 1 | 2 | 3)
}

static INTERVALS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn boundary_observed(next_interval: u64) -> bool {
    let sampled = captures_interval(next_interval.wrapping_sub(1));
    INTERVALS[usize::from(sampled)].fetch_add(1, Relaxed);
    changes_history(next_interval)
}
type Shape = [u32; 6];
type Key = (usize, u32);
type Sample = Option<(Shape, u64)>;

struct Record<T> {
    host: Weak<T>,
    subresource: u32,
    full: Sample,
}

pub(crate) struct Batch<T = HostTexture> {
    copies: Vec<Record<T>>,
    dropped: usize,
}

impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self { copies: Vec::new(), dropped: 0 }
    }
}

impl<T> Batch<T> {
    fn push(&mut self, host: &Arc<T>, subresource: u32, full: Sample) {
        if self.copies.len() < LIMIT {
            self.copies.push(Record { host: Arc::downgrade(host), subresource, full });
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }
}

impl Batch<HostTexture> {
    pub(crate) fn record(&mut self, uploads: &[super::TakenObjectUpload]) {
        for u in uploads {
            for c in &u.copies {
                let f = c.footprint.Footprint;
                let full = c.full
                    .then(|| crate::texture::part_slice_bytes(&c.footprint, c.rows))
                    .flatten()
                    .filter(|&bytes| bytes != 0)
                    .map(|bytes| ([f.Width, f.Height, f.Depth, f.Format.0 as u32, f.RowPitch, c.rows], bytes));
                self.push(&u.host, c.subresource, full);
            }
        }
    }
}

struct Previous<T> {
    host: Weak<T>,
    full: Sample,
    interval: u64,
}

pub(crate) struct Tracker<T = HostTexture> {
    history: HashMap<Key, Previous<T>>,
    interval: u64,
}

impl<T> Default for Tracker<T> {
    fn default() -> Self {
        Self { history: HashMap::new(), interval: 0 }
    }
}

const ADJACENT: usize = 0;
const PITCHED_BYTES: usize = 1;
const SAME: usize = 2;
const PARTIAL_OR_INVALID: usize = 3;
const SHAPE_CHANGED: usize = 4;
const NO_PRIOR: usize = 5;
const OVERFLOW: usize = 6;
const COUNTS: usize = 7;

impl<T> Tracker<T> {
    pub(crate) fn sampled_boundary(&mut self, interval: u64) {
        if interval % SAMPLE_PERIOD == 2 {
            self.prune_for(interval);
        } else {
            self.history.clear();
            self.interval = interval;
        }
    }

    fn prune_for(&mut self, interval: u64) {
        self.interval = interval;
        let previous = interval.checked_sub(1);
        self.history.retain(|_, entry| Some(entry.interval) == previous && entry.host.strong_count() != 0);
    }

    #[cfg(test)]
    fn present_copy_sent(&mut self) {
        self.prune_for(self.interval.wrapping_add(1));
    }

    fn observe(&mut self, batch: Batch<T>) -> [u64; COUNTS] {
        let mut counts = [0u64; COUNTS];
        if batch.dropped != 0 {
            self.history.clear();
            counts[OVERFLOW] = batch.dropped.saturating_add(batch.copies.len()) as u64;
            return counts;
        }
        for r in batch.copies {
            let key = (r.host.as_ptr() as usize, r.subresource);
            let previous = self.history.get(&key).filter(|p| Weak::ptr_eq(&p.host, &r.host));
            let (reason, pitched) = match (r.full, previous) {
                (None, _) | (Some(_), Some(Previous { full: None, .. })) => (PARTIAL_OR_INVALID, 0),
                (Some(_), None) => (NO_PRIOR, 0),
                (Some(full), Some(p)) if Some(full) != p.full => (SHAPE_CHANGED, 0),
                (Some(_), Some(p)) if p.interval == self.interval => (SAME, 0),
                (Some((_, bytes)), Some(p))
                    if p.interval != 0 && p.interval.checked_add(1) == Some(self.interval) =>
                {
                    (ADJACENT, bytes)
                }
                (Some(_), Some(_)) => (NO_PRIOR, 0),
            };
            if !self.history.contains_key(&key) && self.history.len() >= LIMIT {
                counts[if r.full.is_some() { OVERFLOW } else { PARTIAL_OR_INVALID }] += 1;
                continue;
            }
            self.history.insert(key, Previous { host: r.host, full: r.full, interval: self.interval });
            counts[reason] += 1;
            counts[PITCHED_BYTES] = counts[PITCHED_BYTES].saturating_add(pitched);
        }
        counts
    }
}

static WINDOW: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

impl Tracker<HostTexture> {
    pub(crate) fn commit(&mut self, batch: Batch) {
        for (sum, n) in WINDOW.iter().zip(self.observe(batch)) {
            if n != 0 {
                sum.fetch_add(n, Relaxed);
            }
        }
    }
}

pub(crate) fn line() {
    // Independent relaxed counters can straddle two report windows.
    let [adjacent, potential_pitched_bytes, same, partial_or_invalid, shape_changed, no_prior, overflow] =
        WINDOW.each_ref().map(|n| n.swap(0, Relaxed));
    // Intervals closed by a successful slot-backed graphics submission,
    // not by observed GPU completion or a displayed title frame.
    let [skipped_closed_intervals, sampled_closed_intervals] = INTERVALS.each_ref().map(|n| n.swap(0, Relaxed));
    if (adjacent | same | partial_or_invalid | shape_changed | no_prior | overflow | potential_pitched_bytes
        | sampled_closed_intervals | skipped_closed_intervals) != 0 {
        tracing::debug!(
            adjacent, potential_pitched_bytes, same, partial_or_invalid, shape_changed, no_prior, overflow,
            sampled_closed_intervals, skipped_closed_intervals,
            "object uploads in paired ahead-slot graphics present-copy intervals: repeated destinations, contents unknown"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: Sample = Some(([16, 16, 1, 28, 256, 16], 4096));

    fn next(tracker: &mut Tracker<u8>, host: &Arc<u8>, subresource: u32, sample: Sample) -> [u64; COUNTS] {
        let mut b = Batch::default();
        b.push(host, subresource, sample);
        tracker.observe(b)
    }

    #[test]
    fn only_adjacent_observed_boundaries_count_potential_bytes() {
        let mut t = Tracker::default();
        let host = Arc::new(1);
        assert_eq!(next(&mut t, &host, 0, FULL)[NO_PRIOR], 1);
        t.present_copy_sent();
        assert_eq!(next(&mut t, &host, 0, FULL)[NO_PRIOR], 1); // unbounded startup
        assert_eq!(next(&mut t, &host, 0, FULL)[SAME], 1);
        t.present_copy_sent();
        let adjacent = next(&mut t, &host, 0, FULL);
        assert_eq!((adjacent[ADJACENT], adjacent[PITCHED_BYTES]), (1, 4096));
        assert_eq!(next(&mut t, &host, 0, FULL)[PITCHED_BYTES], 0);
        t.present_copy_sent();
        t.present_copy_sent();
        assert_eq!(next(&mut t, &host, 0, FULL)[NO_PRIOR], 1);
    }

    #[test]
    fn replacement_subresource_partial_and_shape_never_inherit_repeat() {
        let mut t = Tracker::default();
        let old = Arc::new(1);
        t.present_copy_sent();
        next(&mut t, &old, 0, FULL);
        next(&mut t, &old, 1, FULL);
        let new = Arc::new(1);
        t.present_copy_sent();
        assert_eq!(next(&mut t, &new, 0, FULL)[NO_PRIOR], 1);
        assert_eq!(next(&mut t, &old, 2, FULL)[NO_PRIOR], 1);
        assert_eq!(next(&mut t, &old, 0, None)[PARTIAL_OR_INVALID], 1);
        assert_eq!(next(&mut t, &old, 0, FULL)[PARTIAL_OR_INVALID], 1);
        assert_eq!(next(&mut t, &old, 1, Some(([8, 8, 1, 28, 256, 8], 2048)))[SHAPE_CHANGED], 1);
        assert_eq!(Arc::strong_count(&old), 1);
        drop(old);
        t.present_copy_sent();
        assert_eq!(t.history.len(), 1);
    }

    /// Projects the existing upload fixture's destination, subresource and
    /// optional full footprint after same-drain supersession, not GPU pixels.
    struct ReplayCopy {
        host: Arc<u64>,
        subresource: u32,
        full: Sample,
    }

    fn replay_input(count: usize, churn: bool) -> Vec<Vec<ReplayCopy>> {
        let steady = Arc::new(0);
        (0..2 * SAMPLE_PERIOD)
            .map(|interval| {
                let replacement = Arc::new(interval + 1);
                (0..count)
                    .map(|i| {
                        let host = if churn && i % 4 == 1 { &replacement } else { &steady };
                        let full = match (churn, i % 4, interval % 2) {
                            (true, 2, 1) => None,
                            (true, 3, 1) => Some(([8, 8, 1, 28, 256, 8], 2048)),
                            _ => FULL,
                        };
                        ReplayCopy { host: host.clone(), subresource: i as u32, full }
                    })
                    .collect()
            })
            .collect()
    }

    #[derive(Clone, Copy)]
    enum ReplayMode {
        Off,
        Full,
        Sampled,
    }

    fn replay(
        input: &[Vec<ReplayCopy>],
        mode: ReplayMode,
        mut emit: impl FnMut((u64, u32, Sample)),
    ) -> [u64; COUNTS] {
        let tracker = std::sync::Mutex::new(Tracker::default());
        let totals: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
        let local_intervals: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        for (interval, copies) in input.iter().enumerate() {
            let interval = interval as u64;
            let capture = match mode {
                ReplayMode::Off => false,
                ReplayMode::Full => true,
                ReplayMode::Sampled => captures_interval(interval),
            };
            let mut batch = Batch::default();
            for r in copies {
                emit((*r.host, r.subresource, r.full));
                if capture {
                    batch.push(&r.host, r.subresource, r.full);
                }
            }
            if capture {
                let mut t = tracker.lock().unwrap();
                // Model the submit commit, after the same list was emitted.
                for (sum, n) in totals.iter().zip(t.observe(batch)) {
                    if n != 0 {
                        sum.fetch_add(n, Relaxed);
                    }
                }
            }
            // The independent graphics present-copy boundary hook.
            let next_interval = interval + 1;
            match mode {
                ReplayMode::Full => tracker.lock().unwrap().present_copy_sent(),
                ReplayMode::Sampled => {
                    // Measure a matching boundary tally without touching the runtime report.
                    local_intervals[usize::from(capture)].fetch_add(1, Relaxed);
                    if changes_history(next_interval) {
                        tracker.lock().unwrap().sampled_boundary(next_interval);
                    }
                }
                _ => {}
            }
        }
        std::hint::black_box(local_intervals.each_ref().map(|n| n.load(Relaxed)));
        totals.each_ref().map(|n| n.load(Relaxed))
    }

    fn verify_replay(input: &[Vec<ReplayCopy>], count: usize, churn: bool) {
        let mut baseline = Vec::new();
        let mut observed = Vec::new();
        assert_eq!(replay(input, ReplayMode::Off, |copy| baseline.push(copy)), [0; COUNTS]);
        let stats = replay(input, ReplayMode::Full, |copy| observed.push(copy));
        assert_eq!(observed, baseline);
        assert_eq!(observed.len(), input.len() * count);
        if count > LIMIT {
            assert_eq!(stats[OVERFLOW], observed.len() as u64);
            assert_eq!(stats[PITCHED_BYTES], 0);
        } else if !churn {
            let adjacent = ((input.len() - 2) * count) as u64;
            assert_eq!(stats[ADJACENT], adjacent);
            assert_eq!(stats[PITCHED_BYTES], adjacent * 4096);
        } else {
            // At least the stable quarter survives churn; changed footprints
            // and partials cannot reach the positive-byte bucket.
            assert!(stats[ADJACENT] >= ((input.len() - 2) * count.div_ceil(4)) as u64);
            assert!(stats[ADJACENT] < ((input.len() - 2) * count) as u64);
            assert_eq!(stats[PITCHED_BYTES], stats[ADJACENT] * 4096);
            assert!(stats[PARTIAL_OR_INVALID] > 0);
            assert!(stats[SHAPE_CHANGED] > 0);
        }

        observed.clear();
        let stats = replay(input, ReplayMode::Sampled, |copy| observed.push(copy));
        assert_eq!(observed, baseline);
        let pairs = input.len() as u64 / SAMPLE_PERIOD;
        if count > LIMIT {
            assert_eq!(stats[OVERFLOW], pairs * 2 * count as u64);
            assert_eq!(stats[PITCHED_BYTES], 0);
        } else if !churn {
            assert_eq!(stats[ADJACENT], pairs * count as u64);
            assert_eq!(stats[PITCHED_BYTES], pairs * count as u64 * 4096);
        } else {
            assert!(stats[ADJACENT] >= pairs * count.div_ceil(4) as u64);
            assert!(stats[ADJACENT] < pairs * count as u64);
            assert_eq!(stats[PITCHED_BYTES], stats[ADJACENT] * 4096);
        }
    }

    #[test]
    fn replay_preserves_emission_and_classifies_steady_churn_and_cap() {
        for count in [8, 128, 1024, 1025] {
            for churn in [false, true] {
                verify_replay(&replay_input(count, churn), count, churn);
            }
        }
    }

    /// Optimized CPU fixture only. No title assets, no D3D calls or GPU clocks.
    /// Input generation and exact output validation are outside timed samples.
    #[test]
    #[ignore = "CPU microbenchmark"]
    fn object_observer_replay_cost() {
        use std::{hint::black_box, time::Instant};

        for count in [8, 128, 1024, 1025] {
            for churn in [false, true] {
                let input = replay_input(count, churn);
                verify_replay(&input, count, churn);
                let mut samples = [Vec::new(), Vec::new(), Vec::new()];
                let modes = [ReplayMode::Off, ReplayMode::Full, ReplayMode::Sampled];
                let loops = (4096 / count).max(4);
                for sample in 0..21 {
                    let start_mode = sample % modes.len();
                    for j in 0..modes.len() {
                        let idx = (start_mode + j) % modes.len();
                        let start = Instant::now();
                        for _ in 0..loops {
                            let totals = replay(black_box(&input), modes[idx], |copy| {
                                black_box(copy);
                            });
                            black_box(totals);
                        }
                        let ns = start.elapsed().as_nanos() / (loops * input.len()) as u128;
                        if sample != 0 {
                            samples[idx].push(ns);
                        }
                    }
                }
                for v in &mut samples {
                    v.sort_unstable();
                }
                eprintln!(
                    "count={count} churn={churn}: off p50/p95 {} / {}, full {} / {}, sampled {} / {} ns/batch",
                    samples[0][9], samples[0][18], samples[1][9], samples[1][18], samples[2][9], samples[2][18],
                );
            }
        }
    }

    #[test]
    fn truncated_batch_clears_history_and_table_stays_bounded() {
        let mut t = Tracker::default();
        let handle = Arc::new(1);
        t.present_copy_sent();
        for sub in 0..LIMIT {
            next(&mut t, &handle, sub as u32, FULL);
        }
        assert_eq!(t.history.len(), LIMIT);
        assert_eq!(next(&mut t, &handle, LIMIT as u32, FULL)[OVERFLOW], 1);
        t.present_copy_sent();
        let mut batch = Batch::default();
        for i in 0..=LIMIT {
            batch.push(&handle, i as u32, FULL);
        }
        assert_eq!(t.observe(batch)[OVERFLOW], LIMIT as u64 + 1);
        assert!(t.history.is_empty());
        assert_eq!(next(&mut t, &handle, 0, FULL)[NO_PRIOR], 1);
    }
}
