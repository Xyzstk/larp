//! A ring of `N` slots of a descriptor heap of the layer's own, for passes
//! recorded into lists that may be in flight at once: a slot is taken only
//! while no list holds its token, and with every slot held the pass goes
//! without one; the ring never grows. Users: the guides of ray
//! reconstruction (`crate::rr` `convert`) and the stabiliser
//! (`crate::stabilise`).

use std::sync::Arc;

/// The ring's slots, each free while no list holds its token: the state
/// [`RingState::acquire`] takes a slot from, testable without a device.
pub(crate) struct RingState<const N: usize> {
    tokens: [Arc<()>; N],
    cursor: usize,
}

impl<const N: usize> RingState<N> {
    pub(crate) fn new() -> Self {
        RingState { tokens: std::array::from_fn(|_| Arc::new(())), cursor: 0 }
    }

    /// The first free slot from the cursor on, and its token, which keeps
    /// it taken until dropped; None when every slot is taken.
    pub(crate) fn acquire(&mut self) -> Option<(usize, Arc<()>)> {
        // Only this method clones a token, under the ring's lock: a count
        // of one cannot rise behind the check.
        let idx = (0..N).map(|k| (self.cursor + k) % N).find(|&i| Arc::strong_count(&self.tokens[i]) == 1)?;
        // Acquire: pairs with Arc::drop's Release decrement on the thread that
        // reset the last list using this slot.
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        self.cursor = (idx + 1) % N;
        Some((idx, Arc::clone(&self.tokens[idx])))
    }
}

#[cfg(test)]
mod tests {
    use super::RingState;

    const RING: usize = 8;

    #[test]
    fn ring_slot_is_reused_only_after_its_list_releases_it() {
        let mut ring = RingState::<RING>::new();
        let mut held: Vec<_> = (0..RING).map(|_| ring.acquire().expect("a free slot")).collect();
        assert_eq!(held.iter().map(|(i, _)| *i).collect::<Vec<_>>(), (0..RING).collect::<Vec<_>>());
        assert!(ring.acquire().is_none(), "every slot held");
        let (freed, token) = held.remove(3);
        drop(token); // its list was reset
        let (reused, _reused_token) = ring.acquire().expect("the freed slot");
        assert_eq!(reused, freed);
        assert!(ring.acquire().is_none(), "the freed slot is held again");
    }

    #[test]
    fn ring_exhaustion_is_reported_not_grown() {
        let mut ring = RingState::<RING>::new();
        let held: Vec<_> = (0..RING).map(|_| ring.acquire().expect("a free slot")).collect();
        for _ in 0..3 {
            assert!(ring.acquire().is_none());
        }
        assert_eq!(ring.tokens.len(), RING);
        drop(held);
        assert!(ring.acquire().is_some(), "free again once the lists let go");
    }
}
