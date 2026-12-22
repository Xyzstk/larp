//! Diagnostic counts for loaded-texture placement, not retained source data
//! or reuse evidence. Use the existing loaded/detile Tracy zones for timing.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
struct Counts {
    no_source: AtomicU64,
    unavailable: AtomicU64,
    zero_output: AtomicU64,
    partial: AtomicU64,
    complete: AtomicU64,
    output_pieces: AtomicU64,
}

static COUNTS: Counts = Counts {
    no_source: AtomicU64::new(0),
    unavailable: AtomicU64::new(0),
    zero_output: AtomicU64::new(0),
    partial: AtomicU64::new(0),
    complete: AtomicU64::new(0),
    output_pieces: AtomicU64::new(0),
};

impl Counts {
    fn not_attempted(&self, empty: bool) {
        let reason = if empty {
            &self.no_source
        } else {
            &self.unavailable
        };
        reason.fetch_add(1, Relaxed);
    }

    fn attempt(&self, upload: bool, incomplete: bool, pieces: usize) {
        let outcome = if !upload || pieces == 0 {
            &self.zero_output
        } else {
            self.output_pieces.fetch_add(pieces as u64, Relaxed);
            if incomplete {
                &self.partial
            } else {
                &self.complete
            }
        };
        outcome.fetch_add(1, Relaxed);
    }

    fn take_nonempty(&self) -> Option<[u64; 6]> {
        // Relaxed, overlapping producers can straddle the sampled window.
        let counts = [
            &self.no_source,
            &self.unavailable,
            &self.zero_output,
            &self.partial,
            &self.complete,
            &self.output_pieces,
        ]
        .map(|counter| counter.swap(0, Relaxed));
        counts.iter().any(|&count| count != 0).then_some(counts)
    }
}

pub(super) fn not_attempted(empty: bool) {
    COUNTS.not_attempted(empty);
}

pub(super) fn attempt(upload: bool, incomplete: bool, pieces: usize) {
    COUNTS.attempt(upload, incomplete, pieces);
}

pub(super) fn take_nonempty() -> Option<[u64; 6]> {
    COUNTS.take_nonempty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_placement_counts_actual_output_and_resets_window() {
        let c = Counts::default();
        c.not_attempted(true);
        c.not_attempted(false);
        c.attempt(false, true, 0);
        c.attempt(false, false, 3); // No upload: do not count pieces.
        c.attempt(true, true, 2);
        c.attempt(true, false, 5);
        assert_eq!(c.take_nonempty(), Some([1, 1, 2, 1, 1, 7]));
        assert_eq!(c.take_nonempty(), None);
        c.attempt(true, false, 1);
        assert_eq!(c.take_nonempty(), Some([0, 0, 0, 0, 1, 1]));
    }

    #[test]
    fn output_pieces_only_keeps_the_window() {
        let c = Counts::default();
        // Sample between the producer's two increments, without racing a thread.
        c.output_pieces.fetch_add(3, Relaxed);
        assert_eq!(c.take_nonempty(), Some([0, 0, 0, 0, 0, 3]));
        c.partial.fetch_add(1, Relaxed);
        assert_eq!(c.take_nonempty(), Some([0, 0, 0, 1, 0, 0]));
        assert_eq!(c.take_nonempty(), None);
    }
}
