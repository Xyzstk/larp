//! Once a second while above the actual budget, try to empty whole heaps.
//! The store lock freezes eligibility. Only unused cache entries can go,
//! and no driver calls or GPU waits are needed to identify their heaps.

use std::collections::{HashMap, HashSet};

use super::{Store, StoreTexture};
use crate::cardmem::Figures;
use crate::texheap::{self, Block, ResidencyBlock};

const SWEEP_MS: u64 = 1000;
const WHOLE_HEAP_MILLI: u64 = 1000;

/// Soft cold-heap residency thresholds (percentage of DXGI local budget).
const COLD_ENGAGE_PCT: u64 = 85;
const COLD_RELEASE_PCT: u64 = 80;
const COLD_EVERY_FRAMES: u64 = 16;
const COLD_MOST_PER_LOOK: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColdStep {
    Idle,
    Demote { need: u64 },
    Release,
}

#[inline]
fn budget_share(budget: u64, pct: u64) -> u64 {
    ((u128::from(budget) * u128::from(pct)) / 100) as u64
}

/// Hysteresis state machine for soft WDDM `LOW` demotion of completely cold
/// texture heaps: engages at >= 85% of budget, releases all back to `NORMAL`
/// below 80% or when budget figures are unavailable.
#[derive(Default)]
pub(super) struct ColdResidency {
    engaged: bool,
    last_frame: Option<u64>,
    /// Currently demoted heap identities `(pool, heap, gen)` tracked under `MIPS`.
    pub(super) cold_heaps: HashSet<(u32, u64, u64)>,
}

impl ColdResidency {
    fn step(&mut self, frame: u64, card: Option<Figures>) -> ColdStep {
        let Some(f) = card.filter(|f| f.budget > 0) else {
            if self.engaged || !self.cold_heaps.is_empty() {
                self.engaged = false;
                self.last_frame = None;
                return ColdStep::Release;
            }
            return ColdStep::Idle;
        };
        let engage_at = budget_share(f.budget, COLD_ENGAGE_PCT);
        let release_at = budget_share(f.budget, COLD_RELEASE_PCT);
        if f.used < release_at {
            if self.engaged || !self.cold_heaps.is_empty() {
                self.engaged = false;
                self.last_frame = None;
                return ColdStep::Release;
            }
            return ColdStep::Idle;
        }
        if !self.engaged {
            if f.used < engage_at {
                return ColdStep::Idle;
            }
            self.engaged = true;
        }
        if let Some(prev) = self.last_frame
            && frame.saturating_sub(prev) < COLD_EVERY_FRAMES
        {
            return ColdStep::Idle;
        }
        self.last_frame = Some(frame);
        ColdStep::Demote {
            need: f.used.saturating_sub(release_at),
        }
    }
}

/// Selects completely cold blocks (empty blocks first, then cache-only blocks
/// ordered by oldest `newest` kept tick) up to `need` bytes and `limit` blocks.
///
/// Bytes already held by blocks currently marked `cold` are subtracted from
/// `need` first so repeated looks under steady pressure do not keep demoting
/// additional heaps past the target deficit.
fn choose_cold(
    blocks: impl IntoIterator<Item = ResidencyBlock>,
    kept: impl IntoIterator<Item = KeptPiece>,
    need: u64,
    limit: usize,
) -> Vec<ResidencyBlock> {
    if need == 0 || limit == 0 {
        return Vec::new();
    }
    let mut already_cold = 0u64;
    let mut eligible_blocks = Vec::new();
    for b in blocks {
        if b.cold {
            already_cold = already_cold.saturating_add(b.bytes);
            continue;
        }
        if b.heap == 0 || b.draining || b.retiring != 0 {
            continue;
        }
        eligible_blocks.push(b);
    }
    let remaining_need = need.saturating_sub(already_cold);
    if remaining_need == 0 || eligible_blocks.is_empty() {
        return Vec::new();
    }
    let mut groups = HashMap::<u64, (u64, u64)>::new();
    for KeptPiece { since, heap, bytes } in kept {
        let g = groups.entry(heap).or_insert((0, 0));
        g.0 = g.0.saturating_add(bytes);
        g.1 = g.1.max(since);
    }
    // Sort key: (is_nonempty, newest_kept_tick, Reverse(bytes))
    let mut candidates: Vec<(bool, u64, std::cmp::Reverse<u64>, ResidencyBlock)> = eligible_blocks
        .into_iter()
        .filter_map(|b| {
            if b.taken == 0 {
                return Some((false, 0, std::cmp::Reverse(b.bytes), b));
            }
            let &(kept_bytes, newest) = groups.get(&b.heap)?;
            (kept_bytes == b.taken).then_some((true, newest, std::cmp::Reverse(b.bytes), b))
        })
        .collect();
    candidates.sort_unstable_by_key(|&(nonempty, newest, rev_bytes, b)| (nonempty, newest, rev_bytes, b.generation));
    let mut picked = Vec::new();
    let mut covered = 0u64;
    for (_, _, _, b) in candidates {
        if picked.len() >= limit || covered >= remaining_need {
            break;
        }
        covered = covered.saturating_add(b.bytes);
        picked.push(b);
    }
    picked
}

/// Drops entries from `cold_heaps` whose block is no longer marked `cold` in
/// the current allocator snapshot (e.g. woken by an allocation or freed).
fn prune_cold_heaps(cold_heaps: &mut HashSet<(u32, u64, u64)>, blocks: &[ResidencyBlock]) {
    if cold_heaps.is_empty() {
        return;
    }
    let live_cold: HashSet<(u32, u64, u64)> = blocks
        .iter()
        .filter(|b| b.cold)
        .map(|b| (b.pool, b.heap, b.generation))
        .collect();
    cold_heaps.retain(|id| live_cold.contains(id));
}

/// Cached occupancy and store eligibility at the last pressure sweep.
#[derive(Default)]
pub(super) struct Sweep {
    last_sparse: texheap::Sparse,
    next_ms: u64,
    checked_tick: Option<u64>,
}

impl Sweep {
    // Fragmented free bytes can hide a real device deficit. The cache's
    // reserve alone, or an unreported (zero) local budget, must never start
    // a block drain.
    fn due(&mut self, card: Figures, now: impl FnOnce() -> u64) -> Option<u64> {
        if card.budget == 0 || card.used <= card.budget {
            return None;
        }
        let now = now();
        if now < self.next_ms {
            return None;
        }
        self.next_ms = now.saturating_add(SWEEP_MS);
        Some(card.used - card.budget)
    }
}

impl<T: StoreTexture> Store<T> {
    /// Drop complete cache-only heaps up to the device deficit.
    pub(super) fn compact(&mut self, frame: u64, card: Figures) -> u64 {
        if self.kept.is_empty() {
            return 0;
        }
        let Some(over) = self.sweep.due(card, crate::host::now_ms) else {
            return 0;
        };
        let Some((draining, changed)) = self.sweep.last_sparse.refresh(WHOLE_HEAP_MILLI) else {
            return 0;
        };
        let need = over.saturating_sub(draining);
        // A newly kept texture can complete a heap even with no pool mutation.
        if need == 0 {
            self.sweep.checked_tick = None;
            return 0;
        }
        if !changed && self.sweep.checked_tick == Some(self.tick) {
            return 0;
        }
        self.sweep.checked_tick = Some(self.tick);
        let kept = self.kept.iter().filter_map(|(&since, name)| {
            let entry = self.by_name.get(name)?;
            let placement = entry.hosted.placement()?;
            let heap = placement.heap();
            (heap != 0 && entry.users == 0).then_some(KeptPiece {
                since,
                heap,
                bytes: placement.bytes(),
            })
        });
        let mut selected = Vec::new();
        let rejected = select(
            self.sweep.last_sparse.blocks(),
            kept,
            texheap::block(),
            need,
            texheap::drain,
            |since| selected.push(since),
        );
        if rejected != 0 {
            crate::cardmem::Refusal::Rejected.record(rejected);
        }
        selected
            .into_iter()
            .filter_map(|since| self.drop_kept(frame, since, crate::cardmem::KeptDrop::Target))
            .sum()
    }

    /// Evaluates soft cold-heap residency under `MIPS` without calling D3D12:
    /// queues `ResidencyOp`s in `self.pending_residency` for `with_locked_mips`
    /// to apply strictly after dropping `MIPS`.
    pub(super) fn maintain_cold_residency(&mut self, frame: u64, card: Option<Figures>) {
        if !crate::residency::cold_heaps() {
            return;
        }
        match self.cold_residency.step(frame, card) {
            ColdStep::Idle => {}
            ColdStep::Release => {
                self.cold_residency.cold_heaps.clear();
                self.pending_residency.extend(texheap::warm_all());
            }
            ColdStep::Demote { need } => {
                let blocks = texheap::residency_blocks();
                prune_cold_heaps(&mut self.cold_residency.cold_heaps, &blocks);
                let already_cold: u64 = blocks.iter().filter(|b| b.cold).map(|b| b.bytes).sum();
                if need <= already_cold {
                    return;
                }
                let kept = self.kept.iter().filter_map(|(&since, name)| {
                    let entry = self.by_name.get(name)?;
                    let placement = entry.hosted.placement()?;
                    let heap = placement.heap();
                    (heap != 0 && entry.users == 0).then_some(KeptPiece {
                        since,
                        heap,
                        bytes: placement.bytes(),
                    })
                });
                let picked = choose_cold(blocks, kept, need, COLD_MOST_PER_LOOK);
                for b in picked {
                    if let Some(op) = texheap::mark_cold(b.pool, b.heap, b.generation, b.taken) {
                        self.cold_residency.cold_heaps.insert((b.pool, b.heap, b.generation));
                        self.pending_residency.push(op);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct KeptPiece {
    since: u64,
    heap: u64,
    bytes: u64,
}

#[derive(Default)]
struct Group {
    bytes: u64,
    newest: u64,
    entries: Vec<u64>,
}

fn select(
    blocks: impl IntoIterator<Item = Block>,
    kept: impl IntoIterator<Item = KeptPiece>,
    size: u64,
    need: u64,
    mut drain: impl FnMut(Block) -> bool,
    mut evict: impl FnMut(u64),
) -> u64 {
    if need == 0 {
        return 0;
    }
    let mut rejected = 0;
    let mut groups = HashMap::<u64, Group>::new();
    for KeptPiece { since, heap, bytes } in kept {
        let group = groups.entry(heap).or_default();
        group.bytes = group.bytes.saturating_add(bytes);
        group.newest = group.newest.max(since);
        group.entries.push(since);
    }
    let mut candidates: Vec<_> = blocks
        .into_iter()
        .filter_map(|b| {
            let group = groups.get(&b.heap)?;
            (group.bytes == b.taken).then_some((b, group.newest))
        })
        .collect();
    // For equal bytes, do not evict a recently returned texture when
    // an entirely older heap will cover the same deficit.
    candidates.sort_unstable_by_key(|(b, newest)| (b.taken, *newest, b.pool, b.heap));
    let mut left = need;
    for (block, _) in candidates {
        if !drain(block) {
            rejected += 1;
            continue;
        }
        for &since in &groups[&block.heap].entries {
            evict(since);
        }
        left = left.saturating_sub(size);
        if left == 0 {
            break;
        }
    }
    rejected
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIB: u64 = 1 << 20;

    #[test]
    fn block_evict_ignores_the_reserve_and_checks_at_most_once_a_second() {
        let mut sweep = Sweep::default();
        for gib in [8, 12, 24, 32] {
            let budget = gib << 30;
            let mut card = Figures {
                budget,
                system: budget,
                used: budget - MIB,
            };
            assert_eq!(sweep.due(card, || panic!("under budget")), None);
            card.used = budget;
            assert_eq!(sweep.due(card, || panic!("at budget")), None);
        }
        let zero_budget = Figures {
            budget: 0,
            system: 0,
            used: 4 << 30,
        };
        assert_eq!(sweep.due(zero_budget, || panic!("zero budget")), None);
        let card = Figures {
            budget: 8 << 30,
            system: 8 << 30,
            used: (8 << 30) + MIB,
        };
        assert_eq!(sweep.due(card, || 100), Some(MIB));
        assert_eq!(sweep.due(card, || 1099), None);
        assert_eq!(sweep.due(card, || 1100), Some(MIB));
    }

    #[test]
    fn block_evict_uses_whole_thinnest_heaps_across_pools_only_over_budget() {
        let blocks = [
            Block {
                heap: 1,
                pool: 0,
                taken: 20 * MIB,
            },
            Block {
                heap: 2,
                pool: 2,
                taken: 4 * MIB,
            },
            Block {
                heap: 3,
                pool: 0,
                taken: MIB,
            },
            Block {
                heap: 4,
                pool: 2,
                taken: 6 * MIB,
            },
        ];
        // Block 3 also holds a live texture, so dropping its cache cannot empty it.
        let kept = [
            (10, 1, 20 * MIB),
            (11, 2, MIB),
            (12, 3, MIB / 2),
            (13, 4, 6 * MIB),
            (14, 2, 3 * MIB),
        ]
        .map(|(since, heap, bytes)| KeptPiece { since, heap, bytes });
        for size in [32 * MIB, 64 * MIB] {
            for (over, pending, expected) in [
                (0, 0, vec![]),
                (size, size, vec![]),
                (size, 0, vec![11, 14]),
                (size + 1, 0, vec![11, 14, 13]),
                (2 * size, size, vec![11, 14]),
            ] {
                let mut selected = Vec::new();
                let rejected = select(
                    blocks,
                    kept,
                    size,
                    over.saturating_sub(pending),
                    |_| true,
                    |id| selected.push(id),
                );
                assert_eq!(rejected, 0);
                assert_eq!(
                    selected, expected,
                    "size={size}, over={over}, pending={pending}"
                );
            }
        }
    }

    #[test]
    fn equal_size_prefers_the_heap_with_the_oldest_last_return() {
        let blocks = [1, 2].map(|heap| Block { pool: 0, heap, taken: 2 * MIB });
        let kept = [(1, 1), (8, 1), (4, 2), (5, 2)]
            .map(|(since, heap)| KeptPiece { since, heap, bytes: MIB });
        let mut dropped = Vec::new();
        select(blocks, kept, 64 * MIB, 1, |_| true, |id| dropped.push(id));
        assert_eq!(dropped, [4, 5]);
    }

    #[test]
    fn compaction_refusals_count_only_the_attempted_reason() {
        let blocks = [1, 2, 3, 4].map(|heap| Block {
            pool: 0,
            heap,
            taken: MIB,
        });
        let mut selected = Vec::new();
        let rejected = select(
            blocks,
            [1, 2, 3, 4].map(|id| KeptPiece {
                since: id,
                heap: id,
                bytes: MIB,
            }),
            32 * MIB,
            1,
            |b| b.heap == 3,
            |id| selected.push(id),
        );
        assert_eq!(selected, [3]);
        assert_eq!(rejected, 2, "the fourth heap was never tried");
    }

    #[test]
    fn cold_residency_hysteresis_engages_at_85_and_releases_below_80_or_on_none() {
        let budget = 8 * 1024 * MIB;
        let fig = |pct: u64| Figures {
            budget,
            system: budget,
            used: budget_share(budget, pct),
        };
        let mut cr = ColdResidency::default();
        assert_eq!(cr.step(1, Some(fig(84))), ColdStep::Idle);
        let step1 = cr.step(2, Some(fig(85)));
        assert!(matches!(step1, ColdStep::Demote { need } if need > 0));
        // Throttled for COLD_EVERY_FRAMES frames.
        assert_eq!(cr.step(10, Some(fig(86))), ColdStep::Idle);
        // Remains engaged in [80%, 85%) window once throttle passes.
        assert!(matches!(cr.step(20, Some(fig(82))), ColdStep::Demote { need } if need > 0));
        // Drops below 80%: releases all back to NORMAL.
        assert_eq!(cr.step(21, Some(fig(79))), ColdStep::Release);
        assert_eq!(cr.step(22, Some(fig(79))), ColdStep::Idle);
        // Re-engage, then lose budget figures -> Release.
        assert!(matches!(cr.step(40, Some(fig(88))), ColdStep::Demote { .. }));
        assert_eq!(cr.step(41, None), ColdStep::Release);
    }

    #[test]
    fn choose_cold_prioritizes_empty_then_oldest_cache_only_and_skips_unsafe_blocks() {
        let mk = |heap: u64, generation: u64, taken: u64, retiring: u64, draining: bool, cold: bool| ResidencyBlock {
            pool: 0,
            heap,
            generation,
            bytes: 32 * MIB,
            taken,
            retiring,
            draining,
            cold,
        };
        let blocks = [
            mk(1, 1, 0, 0, false, false),          // empty -> 1st
            mk(2, 2, 16 * MIB, 0, false, false),   // cache-only older (tick 10) -> 2nd
            mk(3, 3, 16 * MIB, 0, false, false),   // cache-only newer (tick 50) -> 3rd
            mk(4, 4, 16 * MIB, 0, false, false),   // partially live (only 8 MiB kept) -> skipped
            mk(5, 5, 16 * MIB, 4 * MIB, false, false), // retiring > 0 -> skipped
            mk(6, 6, 0, 0, true, false),           // draining -> skipped
            mk(7, 7, 0, 0, false, true),           // already cold -> skipped
        ];
        let kept = [
            KeptPiece { since: 10, heap: 2, bytes: 16 * MIB },
            KeptPiece { since: 50, heap: 3, bytes: 16 * MIB },
            KeptPiece { since: 5, heap: 4, bytes: 8 * MIB },
            KeptPiece { since: 5, heap: 5, bytes: 16 * MIB },
        ];
        let picked = choose_cold(blocks, kept, 96 * MIB, COLD_MOST_PER_LOOK);
        let ids: Vec<u64> = picked.into_iter().map(|b| b.heap).collect();
        assert_eq!(ids, vec![1, 2], "96 MiB need minus 32 MiB already cold (heap 7) stops after 2 x 32 MiB blocks");
    }

    #[test]
    fn repeated_looks_at_steady_pressure_do_not_demote_past_need() {
        let mk = |heap: u64, generation: u64, cold: bool| ResidencyBlock {
            pool: 0,
            heap,
            generation,
            bytes: 32 * MIB,
            taken: 16 * MIB,
            retiring: 0,
            draining: false,
            cold,
        };
        let kept = [
            KeptPiece { since: 10, heap: 1, bytes: 16 * MIB },
            KeptPiece { since: 20, heap: 2, bytes: 16 * MIB },
            KeptPiece { since: 30, heap: 3, bytes: 16 * MIB },
            KeptPiece { since: 40, heap: 4, bytes: 16 * MIB },
        ];
        // First look at need = 64 MiB picks the two oldest blocks (1 and 2).
        let look1 = [mk(1, 1, false), mk(2, 2, false), mk(3, 3, false), mk(4, 4, false)];
        let picked1: Vec<u64> = choose_cold(look1, kept, 64 * MIB, COLD_MOST_PER_LOOK)
            .into_iter()
            .map(|b| b.heap)
            .collect();
        assert_eq!(picked1, vec![1, 2]);

        // Second look 16 frames later at the same figures (1 and 2 are now cold) picks nothing.
        let look2 = [mk(1, 1, true), mk(2, 2, true), mk(3, 3, false), mk(4, 4, false)];
        let picked2 = choose_cold(look2, kept, 64 * MIB, COLD_MOST_PER_LOOK);
        assert!(picked2.is_empty(), "already-cold blocks satisfy the 64 MiB deficit");

        // If pressure rises to 96 MiB, only one more oldest block (3) is demoted.
        let picked3: Vec<u64> = choose_cold(look2, kept, 96 * MIB, COLD_MOST_PER_LOOK)
            .into_iter()
            .map(|b| b.heap)
            .collect();
        assert_eq!(picked3, vec![3]);
    }

    #[test]
    fn prune_cold_heaps_drops_warmed_and_freed_generations() {
        let mut tracked = HashSet::from([(0, 1, 10), (0, 2, 20), (0, 3, 30)]);
        let snapshot = [
            ResidencyBlock {
                pool: 0,
                heap: 1,
                generation: 10,
                bytes: 32 * MIB,
                taken: 0,
                retiring: 0,
                draining: false,
                cold: true, // still cold -> keep
            },
            ResidencyBlock {
                pool: 0,
                heap: 2,
                generation: 20,
                bytes: 32 * MIB,
                taken: 16 * MIB,
                retiring: 0,
                draining: false,
                cold: false, // woken by allocator -> prune
            },
            // (0, 3, 30) was freed and is absent from snapshot -> prune
        ];
        prune_cold_heaps(&mut tracked, &snapshot);
        assert_eq!(tracked, HashSet::from([(0, 1, 10)]));
    }
}
