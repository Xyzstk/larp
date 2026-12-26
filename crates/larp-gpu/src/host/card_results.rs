//! Who has which dwords of the card compare's results
//! ([`super::CardWork`]`::differs`, one per piece compared).
//!
//! A plan takes one stretch when it is made. Its stretch is written by the
//! card, read when its submission lands, and free from then on. Plans land in
//! the order they were made, so the stretches in use lie one behind the other
//! and the area is a ring: the next plan goes behind the last one, or at the
//! start of the area where the rest of it is too short.
//!
//! Before, the area started over only when no plan was left. While the card
//! is never without work there is always one, so half of the area filled up
//! however few pieces were in the air, and the submitting thread then waited
//! until every plan had landed.

use std::collections::VecDeque;

use crate::shadow::{CARD_LEAST, CARD_MOST};

/// The bytes of the area: 262,144 pieces, eight times the largest plan.
pub(super) const BYTES: u64 = 1 << 20;

/// The dwords a plan may need, if its submission may write every copy in the
/// card's memory whole: the pieces of [`CARD_MOST`] bytes, and two more for
/// each copy, which need not start and end at a piece's edge.
pub(super) const MOST_OF_A_PLAN: u32 = 1 << 15;
const _: () = assert!(MOST_OF_A_PLAN as u64 >= CARD_MOST / (64 << 10) + 2 * (CARD_MOST / CARD_LEAST));

pub(super) struct Results {
    /// The area's dwords.
    size: u32,
    /// [`MOST_OF_A_PLAN`].
    most: u32,
    /// The dword behind the last plan's.
    next: u32,
    /// The stretches in use, the oldest first.
    held: VecDeque<Held>,
    /// The number of the last plan that took a stretch; from 1 on.
    made: u64,
}

struct Held {
    number: u64,
    from: u32,
    dwords: u32,
    /// Given back, but an older one is not.
    done: bool,
}

impl Results {
    pub(super) fn new(size: u32, most: u32) -> Self {
        Self { size, most: most.min(size), next: 0, held: VecDeque::new(), made: 0 }
    }

    /// The free stretches (from, to), were the `gone` oldest plans done with:
    /// the one behind the last plan, and the one at the start of the area.
    fn free(&self, gone: usize) -> [(u32, u32); 2] {
        match self.held.get(gone).map(|oldest| oldest.from) {
            None => [(0, self.size), (0, 0)],
            Some(oldest) if self.next > oldest => [(self.next, self.size), (0, oldest)],
            // The last plan is ahead of the oldest: past the area's end once.
            Some(oldest) => [(self.next, oldest), (0, 0)],
        }
    }

    /// Where the next plan's dwords go (from, to): behind the last plan's if
    /// the largest plan fits there, else into the longer stretch.
    pub(super) fn room(&self) -> (u32, u32) {
        let [behind, start] = self.free(0);
        let dwords = |(from, to): (u32, u32)| to - from;
        if dwords(behind) >= self.most || dwords(behind) >= dwords(start) { behind } else { start }
    }

    /// The plan that has to be done with before the largest plan surely fits;
    /// `None` if it does now. Not a later one than it takes.
    pub(super) fn short(&self) -> Option<u64> {
        let fits = |gone: usize| self.free(gone).iter().any(|(from, to)| to - from >= self.most);
        let gone = (0..=self.held.len()).find(|&gone| fits(gone))?;
        Some(self.held.get(gone.checked_sub(1)?)?.number)
    }

    /// The first `dwords` of [`Results::room`] are the next plan's: its
    /// number, to give them back with. 0 for a plan that compares nothing.
    pub(super) fn take(&mut self, dwords: u32) -> u64 {
        let (from, to) = self.room();
        debug_assert!(dwords <= to - from);
        if dwords == 0 {
            return 0;
        }
        self.made += 1;
        self.next = from + dwords;
        self.held.push_back(Held { number: self.made, from, dwords, done: false });
        self.made
    }

    /// The results of plan `number` were read, or never will be.
    pub(super) fn give_back(&mut self, number: u64) {
        if let Some(held) = self.held.iter_mut().find(|held| held.number == number) {
            held.done = true;
        }
        while self.held.front().is_some_and(|held| held.done) {
            self.held.pop_front();
        }
    }

    /// The dwords of the plans not done with.
    pub(super) fn taken(&self) -> u32 {
        self.held.iter().map(|held| held.dwords).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes `dwords` as a plan does: its first dword and its number.
    fn plan(results: &mut Results, dwords: u32) -> (u32, u64) {
        let (from, to) = results.room();
        assert!(to - from >= dwords, "{dwords} dwords do not fit into {from}..{to}");
        (from, results.take(dwords))
    }

    /// The card always has a plan or more: before, the area then filled up to
    /// its half and every plan had to land.
    #[test]
    fn the_area_is_used_again_while_plans_are_always_in_the_air() {
        let mut results = Results::new(1000, 100);
        let mut air = VecDeque::new();
        let mut dwords = 7u32;
        let mut wrapped = 0;
        for _ in 0..10_000 {
            assert_eq!(results.short(), None, "less than four plans of 100 are in the air");
            dwords = (dwords * 37 + 11) % 100 + 1;
            let (from, number) = plan(&mut results, dwords);
            for &(other, len, _) in &air {
                assert!(from + dwords <= other || other + len <= from, "a stretch in use was given out again");
            }
            wrapped += u32::from(air.back().is_some_and(|&(last, ..)| from < last));
            air.push_back((from, dwords, number));
            if air.len() == 4 {
                let (_, _, oldest) = air.pop_front().unwrap();
                results.give_back(oldest);
            }
            assert_eq!(results.taken(), air.iter().map(|(_, len, _)| len).sum::<u32>());
        }
        assert!(wrapped > 100);
    }

    #[test]
    fn the_wait_is_for_the_oldest_plans_that_make_room_and_for_no_later_one() {
        let mut results = Results::new(100, 30);
        let numbers: Vec<u64> = [10, 15, 20, 40].map(|dwords| plan(&mut results, dwords).1).to_vec();
        // 85 are in use and 15 left. The first plan leaves 10 at the start,
        // the second 25, the third 45.
        assert_eq!(results.short(), Some(numbers[2]));
        results.give_back(numbers[0]);
        results.give_back(numbers[1]);
        assert_eq!(results.short(), Some(numbers[2]));
        results.give_back(numbers[2]);
        assert_eq!(results.short(), None);
        assert_eq!(plan(&mut results, 30).0, 0, "the end is too short: from the start again");
        // 15 are left between it and the plan of 40.
        assert_eq!(results.short(), Some(numbers[3]));
        results.give_back(numbers[3]);
        assert_eq!((results.short(), results.room()), (None, (30, 100)));
    }

    #[test]
    fn a_plan_goes_behind_the_last_one_while_the_largest_fits_there() {
        let mut results = Results::new(100, 30);
        let first = plan(&mut results, 60).1;
        let second = plan(&mut results, 5).1;
        results.give_back(first);
        assert_eq!(results.room(), (65, 100), "60 are free at the start, but 35 do here");
        plan(&mut results, 10);
        assert_eq!(results.room(), (0, 60), "25 do not");
        results.give_back(second);
        assert_eq!(results.room(), (0, 65));
    }

    #[test]
    fn a_full_area_has_no_room_and_an_empty_one_starts_at_the_front() {
        let mut results = Results::new(64, 16);
        let numbers = [16, 16, 16, 16].map(|dwords| plan(&mut results, dwords).1);
        assert_eq!((results.short(), results.room()), (Some(numbers[0]), (64, 64)));
        results.give_back(numbers[0]);
        assert_eq!((results.short(), results.room()), (None, (0, 16)));
        // The new plan ends where the oldest one starts: full, not empty.
        let last = plan(&mut results, 16).1;
        assert_eq!((results.short(), results.room()), (Some(numbers[1]), (16, 16)));
        for number in [numbers[1], numbers[2], numbers[3], last] {
            results.give_back(number);
        }
        assert_eq!((results.taken(), results.short(), results.room()), (0, None, (0, 64)));
    }

    #[test]
    fn a_plan_done_out_of_turn_keeps_its_dwords_until_the_older_ones_are() {
        let mut results = Results::new(64, 16);
        let numbers = [16, 16, 16, 16].map(|dwords| plan(&mut results, dwords).1);
        results.give_back(numbers[1]);
        assert_eq!((results.short(), results.taken()), (Some(numbers[0]), 64));
        results.give_back(numbers[0]);
        assert_eq!((results.room(), results.taken()), ((0, 32), 32));
    }

    #[test]
    fn a_plan_that_compares_nothing_takes_and_gives_back_nothing() {
        let mut results = Results::new(64, 16);
        let first = plan(&mut results, 8).1;
        assert_eq!(results.take(0), 0);
        results.give_back(0);
        assert_eq!((results.room(), results.taken()), ((8, 64), 8));
        results.give_back(first);
        assert_eq!(results.taken(), 0);
    }

    /// The largest plan has room in a whole area, with seven like it in the
    /// air.
    #[test]
    fn the_real_area_holds_eight_of_the_largest_plan() {
        let mut results = Results::new((BYTES / 4) as u32, MOST_OF_A_PLAN);
        for _ in 0..8 {
            assert_eq!(results.short(), None);
            plan(&mut results, MOST_OF_A_PLAN);
        }
        assert_eq!(results.short(), Some(1));
    }
}
