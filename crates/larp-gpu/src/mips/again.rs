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

/// A remembered drop, consumed by the first request within the time window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), repr(transparent))]
pub(super) struct Asked {
    /// Why the texture was dropped.
    pub(super) why: KeptDrop,
    /// Bytes of its dropped allocation, not measured reads or copies.
    #[cfg(feature = "diagnostics")]
    pub(super) bytes: u64,
}

/// The names of the kept textures dropped last. Under the handles' lock.
#[derive(Default)]
pub(super) struct Dropped {
    /// The last drop of each name: its place in `order`, when, and why.
    names: HashMap<Name, (u64, u64, Asked)>,
    /// Every drop remembered, oldest first: its number and name.
    order: VecDeque<(u64, Name)>,
    drops: u64,
}

impl Dropped {
    /// `name`'s kept texture was dropped at `now` (ms).
    pub(super) fn note(&mut self, name: Name, drop: Asked, now: u64) {
        if self.order.len() >= NAMES_MOST
            && let Some((drop, oldest)) = self.order.pop_front()
            // Dropped again since: that drop has a place of its own.
            && self.names.get(&oldest).is_some_and(|last| last.0 == drop)
        {
            self.names.remove(&oldest);
        }
        self.drops += 1;
        self.order.push_back((self.drops, name));
        self.names.insert(name, (self.drops, now, drop));
    }

    /// `name` is asked for at `now` (ms) and is not on the card: why it was
    /// dropped and (in diagnostics) its old bytes, if within the last minute. Told once a drop.
    pub(super) fn asked(&mut self, name: Name, now: u64) -> Option<Asked> {
        let (_, at, drop) = self.names.remove(&name)?;
        (now.saturating_sub(at) <= AGAIN_MS).then_some(drop)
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

    fn info(why: KeptDrop, _bytes: u64) -> Asked {
        Asked {
            why,
            #[cfg(feature = "diagnostics")]
            bytes: _bytes,
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    #[test]
    fn ordinary_history_has_no_bytes_field_cost() {
        assert_eq!(std::mem::size_of::<(u64, u64, Asked)>(), std::mem::size_of::<(u64, u64, KeptDrop)>());
        assert_eq!(std::mem::size_of::<Option<Asked>>(), std::mem::size_of::<Option<KeptDrop>>());
    }

    #[test]
    fn a_drop_is_told_once_with_its_reason_within_a_minute() {
        let mut dropped = Dropped::default();
        dropped.note(name(1), info(KeptDrop::Target, 12_345), 1_000);
        dropped.note(name(2), info(KeptDrop::Ceiling, 67_890), 1_000);
        dropped.note(name(3), info(KeptDrop::Ceiling, 987), 1_000);
        assert_eq!(dropped.asked(name(9), 1_000), None, "never dropped");
        assert_eq!(dropped.asked(name(1), 61_000), Some(info(KeptDrop::Target, 12_345)));
        assert_eq!(dropped.asked(name(1), 61_000), None, "told once");
        assert_eq!(dropped.asked(name(2), 5_000), Some(info(KeptDrop::Ceiling, 67_890)));
        assert_eq!(dropped.asked(name(3), 61_001), None, "too long ago");
        assert!(dropped.is_empty());
    }

    #[test]
    fn the_oldest_name_goes_first_and_a_later_drop_of_it_stays() {
        let mut dropped = Dropped::default();
        dropped.note(name(0), info(KeptDrop::Target, 10), 0);
        for index in 1..NAMES_MOST as u32 {
            dropped.note(name(index), info(KeptDrop::Target, u64::from(index) + 10), 0);
        }
        // Full: name 0's first drop goes for its second, then name 1's only one.
        dropped.note(name(0), info(KeptDrop::Ceiling, 42), 0);
        dropped.note(name(5_000), info(KeptDrop::Target, 50), 0);
        assert_eq!(dropped.order.len(), NAMES_MOST);
        assert_eq!(dropped.asked(name(0), 0), Some(info(KeptDrop::Ceiling, 42)));
        assert_eq!(dropped.asked(name(1), 0), None);
        assert_eq!(dropped.asked(name(2), 0), Some(info(KeptDrop::Target, 12)));
    }
}
