//! Which dropped kept textures the title asks for again: the measure of a
//! limit on the kept side. A drop that is asked for again within a minute was a
//! read and a copy to the card that room for it would have saved. Only the last
//! [`NAMES_MOST`] drops are remembered, so with more than that in a minute the
//! count is less than the true one.

use std::collections::{HashMap, VecDeque};

use super::Name;
use crate::cardmem::KeptDrop;

/// A name asked for again later than this after its drop is not counted.
const AGAIN_MS: u64 = 60_000;
/// The most names remembered; the oldest goes first.
const NAMES_MOST: usize = 4096;

/// The names of the kept textures dropped last. Under the handles' lock.
#[derive(Default)]
pub(super) struct Dropped {
    /// The last drop of each name: its place in `order`, when, and why.
    names: HashMap<Name, (u64, u64, KeptDrop)>,
    /// Every drop remembered, oldest first: its number and name.
    order: VecDeque<(u64, Name)>,
    drops: u64,
}

impl Dropped {
    /// `name`'s kept texture was dropped for `why` at `now` (ms).
    pub(super) fn note(&mut self, name: Name, why: KeptDrop, now: u64) {
        if self.order.len() >= NAMES_MOST
            && let Some((drop, oldest)) = self.order.pop_front()
            // Dropped again since: that drop has a place of its own.
            && self.names.get(&oldest).is_some_and(|last| last.0 == drop)
        {
            self.names.remove(&oldest);
        }
        self.drops += 1;
        self.order.push_back((self.drops, name));
        self.names.insert(name, (self.drops, now, why));
    }

    /// `name` is asked for at `now` (ms) and is not on the card: why it was
    /// dropped, if that was within the last minute. Told once a drop.
    pub(super) fn asked(&mut self, name: Name, now: u64) -> Option<KeptDrop> {
        let (_, at, why) = self.names.remove(&name)?;
        (now.saturating_sub(at) <= AGAIN_MS).then_some(why)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(index: u32) -> Name {
        Name { path: 7, index, first: 0 }
    }

    #[test]
    fn a_drop_is_told_once_with_its_reason_within_a_minute() {
        let mut dropped = Dropped::default();
        dropped.note(name(1), KeptDrop::Target, 1_000);
        dropped.note(name(2), KeptDrop::Ceiling, 1_000);
        dropped.note(name(3), KeptDrop::Ceiling, 1_000);
        assert_eq!(dropped.asked(name(9), 1_000), None, "never dropped");
        assert_eq!(dropped.asked(name(1), 61_000), Some(KeptDrop::Target));
        assert_eq!(dropped.asked(name(1), 61_000), None, "told once");
        assert_eq!(dropped.asked(name(2), 5_000), Some(KeptDrop::Ceiling));
        assert_eq!(dropped.asked(name(3), 61_001), None, "too long ago");
        assert!(dropped.is_empty());
    }

    #[test]
    fn the_oldest_name_goes_first_and_a_later_drop_of_it_stays() {
        let mut dropped = Dropped::default();
        dropped.note(name(0), KeptDrop::Target, 0);
        for index in 1..NAMES_MOST as u32 {
            dropped.note(name(index), KeptDrop::Target, 0);
        }
        // Full: name 0's first drop goes for its second, then name 1's only one.
        dropped.note(name(0), KeptDrop::Ceiling, 0);
        dropped.note(name(5_000), KeptDrop::Target, 0);
        assert_eq!(dropped.order.len(), NAMES_MOST);
        assert_eq!(dropped.asked(name(0), 0), Some(KeptDrop::Ceiling));
        assert_eq!(dropped.asked(name(1), 0), None);
        assert_eq!(dropped.asked(name(2), 0), Some(KeptDrop::Target));
    }
}
