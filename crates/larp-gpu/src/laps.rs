//! The times between the title's presents over one lap of the benchmark
//! route (`LARP_BENCH_ROUTE`), and their figures for the log.
//!
//! The five-second lines of the frame meter cannot be joined into a 99th
//! percentile of a whole lap: that needs every time. Nothing is kept unless
//! a lap has been started; a present then costs one relaxed load.

use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Room for a lap of 320 s at 200 frames a second, so no present waits for
/// the list to grow.
const ROOM: usize = 1 << 16;
/// A frame longer than this is counted as a stutter.
const STUTTER_US: u32 = 50_000;
/// Only intervals longer than one second can account for a third of a route gap >3 s.
const LONG_US: u32 = 1_000_000;

static ON: AtomicBool = AtomicBool::new(false);
static TIMES: Mutex<Times> = Mutex::new(Times::new());

struct Times {
    us: Vec<u32>,
    long: Vec<(Instant, u32)>,
    /// The next time began before the first lap did.
    skip: bool,
}

impl Times {
    const fn new() -> Times {
        Times { us: Vec::new(), long: Vec::new(), skip: false }
    }

    fn start(&mut self) {
        self.us.clear();
        self.long.clear();
        self.us.reserve(ROOM);
        self.skip = true;
    }

    fn note(&mut self, us: u32, at: Instant) {
        if !std::mem::take(&mut self.skip) {
            self.us.push(us);
            if us > LONG_US {
                self.long.push((at, us));
            }
        }
    }

    fn take(&mut self) -> Lap {
        Lap { us: std::mem::replace(&mut self.us, Vec::with_capacity(ROOM)), long: std::mem::take(&mut self.long) }
    }
}

fn times() -> std::sync::MutexGuard<'static, Times> {
    TIMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Begins the first lap.
pub fn start() {
    times().start();
    ON.store(true, Relaxed);
}

/// Ends a lap and begins the next one.
pub fn take() -> Lap {
    times().take()
}

/// Ends the laps: nothing more is kept.
pub fn stop() {
    ON.store(false, Relaxed);
    let mut times = times();
    times.us = Vec::new();
    times.long = Vec::new();
}

/// The time from the present before to this one, from the frame meter.
pub(crate) fn note(us: u32, at: Instant) {
    if ON.load(Relaxed) {
        times().note(us, at);
    }
}

/// The times of one lap, in microseconds and in the order of the presents.
#[derive(Debug, Clone, Default)]
pub struct Lap {
    us: Vec<u32>,
    long: Vec<(Instant, u32)>,
}

impl Lap {
    /// A lap of these times.
    pub fn of(us: &[u32]) -> Lap {
        Lap { us: us.to_vec(), long: Vec::new() }
    }

    /// A lap with known presentation endpoints for long-frame correlation.
    pub fn of_timed(intervals: &[(Instant, u32)]) -> Lap {
        Lap {
            us: intervals.iter().map(|&(_, us)| us).collect(),
            long: intervals.iter().copied().filter(|&(_, us)| us > LONG_US).collect(),
        }
    }

    /// The longest observed present interval overlapping this exact route gap, in seconds.
    /// Only intervals >1 s are retained with timestamps, sufficient for gaps >3 s.
    pub fn longest_overlap_s(&self, begin: Instant, end: Instant) -> f32 {
        self.long.iter().filter_map(|&(at, us)| {
            let from = at.checked_sub(Duration::from_micros(u64::from(us)))?;
            let overlap_start = from.max(begin);
            let overlap_end = at.min(end);
            overlap_end.checked_duration_since(overlap_start).map(|d| d.as_secs_f32())
        }).fold(0.0, f32::max)
    }
}

/// The figures of `laps` together, one `name=value` each so that two logs
/// can be compared by a script. `None` without a frame.
///
/// `low1_fps` is the frame rate of the slowest 1 % of the frames taken
/// together. `change_p95_ms` is the 95th percentile of the difference from
/// one frame to the next, which is what uneven motion looks like.
pub fn figures(laps: &[Lap]) -> Option<String> {
    let mut all: Vec<u32> = laps.iter().flat_map(|l| l.us.iter().copied()).collect();
    // Within each lap only: the last frame of one and the first of the next
    // need not follow each other.
    let mut change: Vec<u32> = laps
        .iter()
        .flat_map(|l| l.us.windows(2).map(|w| w[0].abs_diff(w[1])))
        .collect();
    all.sort_unstable();
    change.sort_unstable();
    let longest = *all.last()?;
    let sum = |v: &[u32]| v.iter().map(|&us| f64::from(us)).sum::<f64>() / 1e6;
    let fps = |v: &[u32]| v.len() as f64 / sum(v).max(1e-6);
    let at = |v: &[u32], share: f64| match v.len() {
        0 => 0.0,
        n => f64::from(v[((n - 1) as f64 * share).round() as usize]) / 1e3,
    };
    let slowest = &all[all.len() - all.len().div_ceil(100)..];
    let stutters = all.len() - all.partition_point(|&us| us <= STUTTER_US);
    Some(format!(
        "frames={} seconds={:.1} fps={:.2} low1_fps={:.2} median_ms={:.2} p95_ms={:.2} p99_ms={:.2} p999_ms={:.2} \
         longest_ms={:.1} change_p95_ms={:.2} over_50ms={stutters}",
        all.len(),
        sum(&all),
        fps(&all),
        fps(slowest),
        at(&all, 0.5),
        at(&all, 0.95),
        at(&all, 0.99),
        at(&all, 0.999),
        f64::from(longest) / 1e3,
        at(&change, 0.95),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lap(us: &[u32]) -> Lap {
        Lap::of(us)
    }

    #[test]
    fn a_lap_leaves_out_the_time_begun_before_it() {
        let mut times = Times::new();
        times.start();
        let at = Instant::now();
        times.note(90_000, at);
        times.note(16_000, at);
        times.note(17_000, at);
        assert_eq!(times.take().us, [16_000, 17_000]);
        // The next lap goes on without a gap.
        times.note(18_000, at);
        assert_eq!(times.take().us, [18_000]);
    }

    #[test]
    fn the_figures_are_those_of_every_frame() {
        // 990 frames of 10 ms and ten of 60 ms.
        let mut us = vec![10_000; 990];
        us.extend([60_000; 10]);
        assert_eq!(
            figures(&[lap(&us)]).unwrap(),
            "frames=1000 seconds=10.5 fps=95.24 low1_fps=16.67 median_ms=10.00 p95_ms=10.00 p99_ms=10.00 p999_ms=60.00 \
             longest_ms=60.0 change_p95_ms=0.00 over_50ms=10"
        );
    }

    #[test]
    fn two_laps_have_no_change_between_them() {
        let text = figures(&[lap(&[10_000; 3]), lap(&[30_000; 3])]).unwrap();
        assert!(text.starts_with("frames=6 seconds=0.1 fps=50.00 "), "{text}");
        assert!(text.contains(" change_p95_ms=0.00 "), "{text}");
    }

    #[test]
    fn only_recorded_long_intervals_follow_their_lap() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut times = Times::new();
        times.start();
        times.note(4_000_000, at(4)); // before the first lap began
        times.note(10_000, at(5));
        times.note(3_000_000, at(8));
        let first = times.take();
        assert_eq!(first.us, [10_000, 3_000_000]);
        assert_eq!(first.longest_overlap_s(start, at(4)), 0.0);
        assert_eq!(first.longest_overlap_s(at(5), at(8)), 3.0);
        times.note(16_000, at(9));
        assert_eq!(times.take().longest_overlap_s(at(5), at(8)), 0.0);
    }

    #[test]
    fn only_long_intervals_overlapping_the_gap_qualify() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let lap = Lap::of_timed(&[(at(5), 3_000_000), (at(9), 2_000_000), (at(15), 999_999)]);
        assert_eq!(lap.longest_overlap_s(at(2), at(5)), 3.0);
        assert_eq!(lap.longest_overlap_s(at(4), at(8)), 1.0);
        assert_eq!(lap.longest_overlap_s(at(10), at(15)), 0.0);
        assert_eq!(Lap::default().longest_overlap_s(at(2), at(7)), 0.0);
        assert_eq!(Lap::of(&[3_500_000]).longest_overlap_s(at(2), at(7)), 0.0);
    }

    #[test]
    fn a_lap_without_a_frame_has_no_figures() {
        assert_eq!(figures(&[]), None);
        assert_eq!(figures(&[Lap::default()]), None);
        assert!(figures(&[lap(&[16_000])]).unwrap().contains("p99_ms=16.00"));
    }
}
