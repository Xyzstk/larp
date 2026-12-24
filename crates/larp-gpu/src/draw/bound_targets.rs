//! What the host list has as render targets, for a title that sets the ones
//! it has once more (`LARP_SKIP_REPEATED_TARGETS=1`, [`super::State`]
//! `targets_repeat`).
//!
//! The views themselves are in the state's `target_views` and `depth_view`.
//! Here is what they do not say: the recording they were set in, and which
//! host copy of each texture was set. A title texture can lose its host copy
//! and get another at the same address, so a copy is known by its allocation,
//! held weakly: that keeps the allocation's address from being used again and
//! nothing else alive.

use std::sync::{Arc, Weak};

pub(super) enum Seen<T> {
    /// A typed null view of no resource.
    Null,
    Copy(Weak<T>),
}

impl<T> Seen<T> {
    pub(super) fn copy(copy: &Arc<T>) -> Self {
        Self::Copy(Arc::downgrade(copy))
    }

    /// Whether `now`, the resource's host copy if it has one, is what was set.
    fn stands(&self, now: Option<*const T>) -> bool {
        match self {
            Self::Null => now.is_none(),
            Self::Copy(set) => now == Some(set.as_ptr()),
        }
    }
}

pub(super) struct Bound<T> {
    /// The recording (`HostList::id`) that has them; none: not known, and the
    /// next bind is recorded.
    list: Option<u64>,
    /// The render targets, then the depth target if there is one.
    seen: Vec<Seen<T>>,
}

impl<T> Default for Bound<T> {
    fn default() -> Self {
        Self { list: None, seen: Vec::new() }
    }
}

impl<T> Bound<T> {
    pub(super) fn forget(&mut self) {
        self.list = None;
        self.seen.clear();
    }

    pub(super) fn push(&mut self, seen: Seen<T>) {
        self.seen.push(seen);
    }

    /// The host list of recording `list` was given `views` views. Known only
    /// if each of them was pushed.
    pub(super) fn set_on(&mut self, list: u64, views: usize) {
        self.list = (self.seen.len() == views).then_some(list);
    }

    /// Whether recording `list` has the host copies `now` set, in order.
    pub(super) fn stand(&self, list: u64, now: impl ExactSizeIterator<Item = Option<*const T>>) -> bool {
        self.list == Some(list)
            && self.seen.len() == now.len()
            && self.seen.iter().zip(now).all(|(seen, now)| seen.stands(now))
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.seen.capacity() * size_of::<Seen<T>>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_stand_in_their_recording_with_the_same_copies_only() {
        let (colour, depth) = (Arc::new(1), Arc::new(2));
        let mut bound = Bound::default();
        bound.push(Seen::copy(&colour));
        bound.push(Seen::Null);
        bound.push(Seen::copy(&depth));
        assert!(!bound.stand(7, [Some(Arc::as_ptr(&colour)), None, Some(Arc::as_ptr(&depth))].into_iter()), "not set yet");
        bound.set_on(7, 3);
        let (colour_at, depth_at) = (Some(Arc::as_ptr(&colour)), Some(Arc::as_ptr(&depth)));
        assert!(bound.stand(7, [colour_at, None, depth_at].into_iter()));
        assert!(!bound.stand(8, [colour_at, None, depth_at].into_iter()), "another recording");
        assert!(!bound.stand(7, [colour_at, None].into_iter()), "no depth target");
        assert!(!bound.stand(7, [colour_at, colour_at, depth_at].into_iter()), "a texture for a null view");
        assert!(!bound.stand(7, [None, None, depth_at].into_iter()), "the copy is gone");
        // The copy is freed and made again: the weak hold keeps its address.
        drop(colour);
        let again = Arc::new(1);
        assert!(!bound.stand(7, [Some(Arc::as_ptr(&again)), None, depth_at].into_iter()), "another copy");
        bound.forget();
        assert!(!bound.stand(7, [colour_at, None, depth_at].into_iter()));
    }

    #[test]
    fn a_bind_with_a_target_left_out_is_not_known() {
        let colour = Arc::new(1);
        let mut bound = Bound::default();
        bound.push(Seen::copy(&colour));
        bound.set_on(7, 2);
        assert!(!bound.stand(7, [Some(Arc::as_ptr(&colour))].into_iter()));
    }
}
