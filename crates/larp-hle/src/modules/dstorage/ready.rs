//! Dense ready-head index used only by the many-lane scheduler. The class
//! clock is deliberately not stored here: it changes on every start.
use std::num::NonZeroUsize;

pub(super) const ENABLE_AT: usize = 16;
pub(super) const DISABLE_AT: usize = 8;
pub(super) type Slot = Option<NonZeroUsize>;
pub(super) type Key = (u64, usize, u64, u64);
pub(super) type Candidate = (Key, u64, u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Head {
    pub lane: u64,
    pub class: usize,
    pub clock: u64,
    pub seq: u64,
    pub staging: u64,
}

impl Head {
    fn key(self, clocks: &[u64; super::PRIORITY_CLASSES]) -> Key {
        (clocks[self.class], self.class, self.clock, self.seq)
    }
}

#[derive(Default)]
pub(super) struct Ready {
    heads: Vec<Head>,
}

impl Ready {
    /// Update one lane's front. Only a removal can move another lane's
    /// position; return its id and the new slot to the owner.
    pub fn refresh(&mut self, slot: &mut Slot, head: Option<Head>) -> Option<(u64, Slot)> {
        match (slot.map(|s| s.get() - 1), head) {
            (None, None) => None,
            (None, Some(head)) => {
                self.heads.push(head);
                *slot = NonZeroUsize::new(self.heads.len());
                None
            }
            (Some(i), Some(head)) => {
                debug_assert_eq!(self.heads[i].lane, head.lane);
                self.heads[i] = head;
                None
            }
            (Some(i), None) => {
                self.heads.swap_remove(i);
                *slot = None;
                self.heads.get(i).map(|h| (h.lane, NonZeroUsize::new(i + 1)))
            }
        }
    }

    pub fn winner(&self, clocks: &[u64; super::PRIORITY_CLASSES]) -> Option<Candidate> {
        self.heads.iter().map(|&h| (h.key(clocks), h.lane, h.seq, h.staging))
            .min_by_key(|&(key, ..)| key)
    }

    pub fn bypass(&self, clocks: &[u64; super::PRIORITY_CLASSES], fits: impl Fn(u64) -> bool) -> Option<u64> {
        self.heads.iter().filter(|h| fits(h.staging))
            .min_by_key(|&&h| h.key(clocks)).map(|h| h.lane)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn swap_remove_preserves_the_moved_lane_and_total_order() {
        let mut ready = Ready::default();
        let mut slots = [None; 3];
        let head = |lane, class, clock, seq, staging| Head { lane, class, clock, seq, staging };
        ready.refresh(&mut slots[0], Some(head(0, 0, 50, 0, 20)));
        ready.refresh(&mut slots[1], Some(head(1, 0, 50, 1, 3)));
        ready.refresh(&mut slots[2], Some(head(2, 1, 0, 2, 2)));
        let clocks = [0, 0, 0, 0];
        assert_eq!(ready.winner(&clocks).unwrap().1, 0);
        assert_eq!(ready.bypass(&clocks, |n| n <= 3), Some(1));
        let (moved, slot) = ready.refresh(&mut slots[0], None).unwrap();
        assert_eq!(moved, 2);
        slots[moved as usize] = slot;
        ready.refresh(&mut slots[2], Some(head(2, 1, 0, 3, 1)));
        assert_eq!(ready.winner(&[1, 0, 0, 0]).unwrap().1, 2);
        assert_eq!(ready.refresh(&mut slots[1], None), None);
        assert_eq!(ready.refresh(&mut slots[2], None), None);
        assert_eq!(ready.winner(&clocks), None);
    }

    #[test]
    fn ready_matches_independent_map_order_across_sparse_updates_and_clock_changes() {
        let mut ready = Ready::default();
        let mut slots = [None; 128];
        let mut map = BTreeMap::new();
        let mut seed = 0x9ca82119_u64;
        for seq in 0..80_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let lane = (seed >> 32) % slots.len() as u64;
            let head = (seed & 3 != 0).then_some(Head {
                lane, class: ((seed >> 10) % 4) as usize, clock: (seed >> 16) % 32,
                seq, staging: (seed >> 24) % 128,
            });
            if let Some(head) = head { map.insert(lane, head); } else { map.remove(&lane); }
            if let Some((moved, slot)) = ready.refresh(&mut slots[lane as usize], head) {
                slots[moved as usize] = slot;
            }
            let clocks = [seed % 19, (seed >> 4) % 19, (seed >> 8) % 19, (seed >> 12) % 19];
            let room = (seed >> 17) % 128;
            let key = |h: &Head| (clocks[h.class], h.class, h.clock, h.seq);
            let expected = map.values().min_by_key(|h| key(h)).map(|h| (key(h), h.lane, h.seq, h.staging));
            let bypass = map.values().filter(|h| h.staging <= room).min_by_key(|h| key(h)).map(|h| h.lane);
            assert_eq!(ready.winner(&clocks), expected);
            assert_eq!(ready.bypass(&clocks, |n| n <= room), bypass);
            assert_eq!(ready.heads.len(), map.len());
        }
    }
}
