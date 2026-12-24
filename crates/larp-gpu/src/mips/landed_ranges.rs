//! Tracks which parts of one mip read have arrived. The usual whole or
//! contiguous read needs no tree allocation while the mip store is locked.

use std::collections::BTreeMap;

/// The union of nonempty, disjoint landed ranges, with touching ones joined.
#[derive(Default)]
pub(super) enum LandedRanges {
    #[default]
    Empty,
    One {
        start: usize,
        end: usize,
    },
    Sparse(BTreeMap<usize, usize>),
}

impl LandedRanges {
    /// Adds the half-open range, returning newly covered bytes and whether
    /// any bytes overlapped a prior delivery. Empty ranges add nothing.
    /// The caller bounds both endpoints by the owning buffer's size.
    pub(super) fn add(&mut self, from: usize, to: usize) -> (usize, bool) {
        if from >= to {
            return (0, false);
        }
        let len = to - from;
        match self {
            Self::Empty => {
                *self = Self::One {
                    start: from,
                    end: to,
                };
                (len, false)
            }
            Self::One { start, end } if from <= *end && to >= *start => {
                let left = from.max(*start);
                let right = to.min(*end);
                let overlap = if left < right { right - left } else { 0 };
                *start = from.min(*start);
                *end = to.max(*end);
                (len - overlap, overlap != 0)
            }
            Self::One { start, end } => {
                // A real gap: preserve both intervals in the existing sparse
                // representation. Keep it thereafter, even if a bridge
                // merges the ranges, so disjoint deliveries cannot thrash
                // between representations.
                let mut sparse = BTreeMap::new();
                sparse.insert(*start, *end);
                sparse.insert(from, to);
                *self = Self::Sparse(sparse);
                (len, false)
            }
            Self::Sparse(sparse) => cover_sparse(sparse, from, to),
        }
    }
}

/// Adds a nonempty range to the sparse union. The predecessor is the
/// only earlier interval that can reach the left boundary.
fn cover_sparse(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    if landed
        .range(..=to)
        .next_back()
        .is_none_or(|(_, &end)| end < from)
    {
        landed.insert(from, to);
        return (to - from, false);
    }
    let first = landed
        .range(..from)
        .next_back()
        .filter(|&(_, &e)| e >= from)
        .map_or(from, |(&s, _)| s);
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in landed.extract_if(first..=to, |_, _| true) {
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    #[test]
    fn contiguous_delivery_stays_inline_in_both_directions() {
        let mut landed = LandedRanges::default();
        for (from, to, expected) in [
            (4, 8, (4, false)),
            (0, 4, (4, false)),
            (8, 12, (4, false)),
            (2, 10, (0, true)),
            (10, 16, (4, true)),
            (3, 3, (0, false)),
        ] {
            assert_eq!(landed.add(from, to), expected);
            assert!(matches!(landed, LandedRanges::One { .. }));
        }
        assert!(matches!(landed, LandedRanges::One { start: 0, end: 16 }));
    }

    #[test]
    fn sparse_delivery_bridges_and_counts_only_new_bytes() {
        let mut landed = LandedRanges::default();
        assert_eq!(landed.add(0, 4), (4, false));
        assert_eq!(landed.add(16, 20), (4, false));
        assert!(
            matches!(&landed, LandedRanges::Sparse(s) if *s == BTreeMap::from([(0, 4), (16, 20)]))
        );
        assert_eq!(landed.add(8, 12), (4, false));
        assert_eq!(landed.add(4, 8), (4, false));
        assert!(
            matches!(&landed, LandedRanges::Sparse(s) if *s == BTreeMap::from([(0, 12), (16, 20)]))
        );
        assert_eq!(landed.add(11, 17), (4, true));
        assert_eq!(landed.add(20, 24), (4, false));
        assert!(matches!(&landed, LandedRanges::Sparse(s) if *s == BTreeMap::from([(0, 24)])));
        // A later gap must not require rebuilding another tree.
        assert_eq!(landed.add(28, 32), (4, false));
        assert_eq!(landed.add(24, 28), (4, false));
        assert!(matches!(&landed, LandedRanges::Sparse(s) if *s == BTreeMap::from([(0, 32)])));
    }

    #[test]
    fn empty_and_max_endpoints_never_overflow() {
        let mut landed = LandedRanges::default();
        let top = usize::MAX;
        assert_eq!(landed.add(top, top), (0, false));
        assert!(matches!(landed, LandedRanges::Empty));
        assert_eq!(landed.add(top - 8, top - 4), (4, false));
        assert_eq!(landed.add(top - 4, top), (4, false));
        assert_eq!(landed.add(top - 5, top), (0, true));
        assert_eq!(landed.add(0, top - 8), (top - 8, false));
        assert_eq!(landed.add(0, top), (0, true));
        assert!(matches!(
            landed,
            LandedRanges::One {
                start: 0,
                end: usize::MAX
            }
        ));

        let mut sparse = LandedRanges::default();
        assert_eq!(sparse.add(0, 1), (1, false));
        assert_eq!(sparse.add(top - 1, top), (1, false));
        assert_eq!(sparse.add(0, top), (top - 2, true));
        assert!(matches!(&sparse, LandedRanges::Sparse(s) if *s == BTreeMap::from([(0, top)])));
    }

    fn assert_oracle(landed: &mut LandedRanges, bytes: &mut [bool], from: usize, to: usize) {
        let mut added = 0;
        let mut overlap = false;
        for seen in &mut bytes[from..to] {
            if *seen {
                overlap = true;
            } else {
                added += 1;
                *seen = true;
            }
        }
        assert_eq!(landed.add(from, to), (added, overlap), "{from}..{to}");
        for (at, &seen) in bytes.iter().enumerate() {
            let tracked = match landed {
                LandedRanges::Empty => false,
                LandedRanges::One { start, end } => *start <= at && at < *end,
                LandedRanges::Sparse(s) => s.range(..=at).next_back().is_some_and(|(_, &e)| at < e),
            };
            assert_eq!(tracked, seen, "coverage at byte {at}");
        }
    }

    #[test]
    fn every_three_range_order_agrees_with_independent_byte_oracle() {
        let ranges: Vec<_> = (0..=6)
            .flat_map(|from| (from..=6).map(move |to| (from, to)))
            .collect();
        for &a in &ranges {
            for &b in &ranges {
                for &c in &ranges {
                    let mut landed = LandedRanges::default();
                    let mut seen = [false; 6];
                    for (from, to) in [a, b, c] {
                        assert_oracle(&mut landed, &mut seen, from, to);
                    }
                }
            }
        }
    }

    #[test]
    fn fragmented_delivery_agrees_with_independent_oracle() {
        let mut seed = 0x7142_7e21_u32;
        for _ in 0..256 {
            let mut landed = LandedRanges::default();
            let mut seen = [false; 64];
            for _ in 0..64 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let a = ((seed >> 16) % 65) as usize;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let b = ((seed >> 16) % 65) as usize;
                assert_oracle(&mut landed, &mut seen, a.min(b), a.max(b));
            }
        }
    }

    /// Run with `cargo test --release --locked -p larp-gpu --lib landed_range_coverage_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn landed_range_coverage_benchmark() {
        const N: usize = 200_000;
        const RUNS: usize = 9;
        let cases: [(&str, &[(usize, usize)]); 5] = [
            ("whole", &[(0, 65536)]),
            (
                "forward",
                &[(0, 16384), (16384, 32768), (32768, 49152), (49152, 65536)],
            ),
            (
                "reverse",
                &[(49152, 65536), (32768, 49152), (16384, 32768), (0, 16384)],
            ),
            (
                "gap",
                &[(0, 16384), (32768, 49152), (16384, 32768), (49152, 65536)],
            ),
            (
                "fragmented",
                &[
                    (0, 8192),
                    (16384, 24576),
                    (32768, 40960),
                    (49152, 57344),
                    (8192, 16384),
                    (24576, 32768),
                    (40960, 49152),
                    (57344, 65536),
                ],
            ),
        ];
        fn measure<T>(
            ranges: &[(usize, usize)],
            new: impl Fn() -> T,
            add: impl Fn(&mut T, usize, usize) -> (usize, bool),
        ) -> f64 {
            let start = std::time::Instant::now();
            let mut checksum = 0usize;
            for _ in 0..N {
                let mut landed = new();
                for &(from, to) in black_box(ranges) {
                    let (bytes, twice) = black_box(add(&mut landed, from, to));
                    checksum = checksum.wrapping_add(bytes ^ (if twice { 1 } else { 0 }));
                }
                black_box(landed);
            }
            black_box(checksum);
            start.elapsed().as_nanos() as f64 / N as f64
        }
        eprintln!(
            "metadata bytes: tree={} inline={}",
            std::mem::size_of::<BTreeMap<usize, usize>>(),
            std::mem::size_of::<LandedRanges>()
        );
        for (name, ranges) in cases {
            let mut before = [0.0; RUNS];
            let mut after = [0.0; RUNS];
            for i in 0..RUNS {
                let old = || measure(ranges, BTreeMap::new, cover_sparse);
                let new = || measure(ranges, LandedRanges::default, LandedRanges::add);
                if i % 2 == 0 {
                    before[i] = old();
                    after[i] = new();
                } else {
                    after[i] = new();
                    before[i] = old();
                }
            }
            before.sort_by(f64::total_cmp);
            after.sort_by(f64::total_cmp);
            eprintln!(
                "{name}: old {:.2} ns/buffer [{:.2}..{:.2}], new {:.2} [{:.2}..{:.2}], {:.3}x",
                before[RUNS / 2],
                before[0],
                before[RUNS - 1],
                after[RUNS / 2],
                after[0],
                after[RUNS - 1],
                before[RUNS / 2] / after[RUNS / 2]
            );
        }
    }
}
