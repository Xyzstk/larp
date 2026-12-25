//! Levels that did not arrive (the module comment of `crate::mips`): what a
//! change is asked to bring once a growth before it has failed, and what the
//! handle shows after it.
//!
//! The front end and the storage queue are played by [`Texture`]: it opens
//! the changes the title's growths and drops open, with the texture each
//! would get from the host described and never made, and says which pieces
//! each read brought where [`landed`] has the detiling say it. What the
//! title reads is what the front end reads: the levels above those the title
//! counts as held, or the levels [`set_levels`] asks for.

use std::sync::atomic::Ordering::Relaxed;

use super::*;

/// One slice of 128 by 128 texels, four bytes each, with 8 levels.
const KEY: [u32; 14] = [3, 0, 0, 0, 128, 0, 128, 1 | (8 << 16), 28, 1, 0, 0, 0, 0];
/// Two such slices.
const ARRAY: [u32; 14] = [3, 0, 0, 0, 128, 0, 128, 2 | (8 << 16), 28, 1, 0, 0, 0, 0];
/// A volume of 32 by 16 by 12 texels with 3 levels.
const VOLUME: [u32; 14] = [4, 0, 0, 0, 32, 0, 16, 12 | (3 << 16), 28, 1, 0, 0x109, 0, 0];
const LEVELS: u32 = 8;
const CONTENT: Content = Content { path: 9, index: 4 };

fn name(first: u32) -> Name {
    Name { path: CONTENT.path, index: CONTENT.index, first }
}

/// The pieces of the levels `levels` of the slices `slices`.
fn pieces(levels: std::ops::Range<u32>, slices: std::ops::Range<u32>) -> Vec<(u32, u32)> {
    levels.flat_map(|level| slices.clone().map(move |slice| (level, slice))).collect()
}

/// One in-place handle's record with the store it uses, and what the title,
/// the front end and the storage queue do with it.
struct Texture {
    store: Store,
    r: Record,
    counts: [AtomicU64; SHORT_COUNTS],
    /// Each texture shown since the hand-out: its first level, and the
    /// pieces copied into it from the texture shown before it.
    shown: Vec<(u32, usize)>,
    /// `LARP_MIP_GAP_REPAIR`.
    repair: bool,
    /// The host has no memory for the texture of the next change.
    refuse: bool,
    /// The handle, of the registry too where a test enters it there.
    handle: u64,
}

impl Texture {
    /// An in-place handle of description `key` handed out with the levels
    /// from `first` on: its change is number 0, with one read asked for.
    /// `refuse`: the host has no memory for its texture.
    fn handed_out(key: [u32; 14], first: u32, content: Option<Content>, refuse: bool) -> Self {
        let range = Range {
            kind: Kind::InPlace,
            texinfo: 0,
            class: 0,
            desc: key,
            first,
            size: 0,
            cpu_read: false,
            shifted: false,
            content,
        };
        let r = Record {
            range,
            key: crate::resource::placed_desc_key(&key),
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: first,
            changes: VecDeque::new(),
            next_change: 0,
            short: false,
            again_failed: 0,
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: None,
        };
        let mut t = Texture {
            // (Room to spare: the store drops nothing of its own accord.)
            store: Store { limit: u64::MAX, ..Store::default() },
            r,
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            shown: Vec::new(),
            repair: true,
            refuse: false,
            handle: HANDLE,
        };
        let levels = levels_of(&t.r);
        assert!(levels > first, "the layout library knows the description and its levels");
        open_change_with(&mut t.store, &mut t.r, first, (first, levels), |shape: &Shape| {
            Hosted::described_for_test(shape, refuse)
        });
        t.asked(1);
        t
    }

    /// The front end asked for `reads` reads of the change last opened and
    /// issued it.
    fn asked(&mut self, reads: u32) {
        let c = self.r.changes.back_mut().expect("a change was opened");
        c.open = reads;
        c.issued = true;
        self.advance();
    }

    /// The title grows or drops the handle to the levels from `first` on,
    /// and the front end asks for `reads` reads of the levels the change
    /// brings: the change's number, where the levels read end (the level
    /// the title held, or the one the layer asked for), and whether the
    /// layer asked.
    fn levels(&mut self, first: u32, reads: u32) -> (u64, u32, bool) {
        let title = self.r.target.max(first);
        let refuse = std::mem::take(&mut self.refuse);
        let asked = set_levels_in(&mut self.store, &mut self.r, first, self.repair, |shape: &Shape| {
            Hosted::described_for_test(shape, refuse)
        });
        let id = self.r.next_change - 1;
        self.asked(reads);
        (id, asked.unwrap_or(title), asked.is_some())
    }

    /// A read of change `id` landed and `pieces` were detiled from it.
    fn lands(&mut self, id: u64, pieces: Vec<(u32, u32)>) {
        let c = self.r.changes.iter_mut().find(|c| c.id == id).expect("the change is open");
        c.done.extend(pieces);
        c.open -= 1;
        self.advance();
    }

    /// A read of change `id` failed, or brought none of its levels.
    fn fails(&mut self, id: u64) {
        let c = self.r.changes.iter_mut().find(|c| c.id == id).expect("the change is open");
        c.lost = true;
        c.open -= 1;
        self.advance();
    }

    fn advance(&mut self) {
        let shown = &mut self.shown;
        advance_with(
            &mut self.store,
            self.handle,
            &mut self.r,
            &mut |_: u64, _: &Record, first: u32, _: Arc<Shape>, _: Arc<Hosted>, ops: Vec<Op>| {
                let copied: usize = ops
                    .iter()
                    .map(|op| match op {
                        Op::Copy { subresources, .. } => subresources.len(),
                        _ => 0,
                    })
                    .sum();
                shown.push((first, copied));
            },
            &self.counts,
        );
    }

    /// The first level of the texture the handle shows, and whether that
    /// texture holds every piece of its levels.
    fn shows(&self) -> Option<(u32, bool)> {
        self.r.shown.as_ref().map(|(first, ..)| (*first, self.r.shown_whole))
    }

    /// The host refused the texture after the MIPS change completed it.
    fn late_refuse(&mut self) {
        let hosted = self.r.shown.as_ref().expect("a texture is shown").2.clone();
        hosted.refuse();
        refused_in(&mut self.store, &mut self.r, &hosted);
    }

    /// [`SHORT`]'s counts of this handle: found short, filled, ended by a
    /// drop, asked again in vain, short now.
    fn counted(&self) -> [u64; SHORT_COUNTS] {
        [SHORT_FOUND, SHORT_FILLED, SHORT_DROPPED, SHORT_AGAIN_FAILED, SHORT_NOW].map(|i| self.counts[i].load(Relaxed))
    }

    /// A handle that shows the levels from 5 on whole, and whose growth to
    /// level 3 then lost its read: the title counts levels 3 and 4 as held.
    fn short_of_levels_3_and_4(key: [u32; 14], content: Option<Content>) -> Self {
        let mut t = Texture::handed_out(key, 5, content, false);
        let slices = if key == ARRAY { 2 } else { 1 };
        t.lands(0, pieces(5..LEVELS, 0..slices));
        assert_eq!(t.shows(), Some((5, true)));
        let (id, end, again) = t.levels(3, 1);
        assert_eq!((end, again), (5, false), "nothing is missing yet: the title's levels alone");
        t.fails(id);
        assert_eq!(t.shows(), Some((5, true)), "a growth that lost its read does not replace the whole texture");
        assert!(t.r.short);
        assert_eq!(t.counted(), [1, 0, 0, 0, 1]);
        t
    }
}

#[test]
fn the_growth_after_a_failed_one_brings_the_missing_levels_too() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    // The title reads levels 1 and 2 for its growth to level 1; the front
    // end reads what the layer asks for.
    let (id, end, again) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)), "the texture has the levels the title grew it to");
    assert_eq!((end, again), (5, true), "levels 3 and 4 were asked again with levels 1 and 2");
    assert_eq!(t.shown.last(), Some(&(1, 3)), "levels 5, 6 and 7 come from the texture shown before");
    assert!(!t.r.short);
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
    // From here on the title's levels alone again.
    let (id, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (1, false));
    t.lands(id, pieces(0..1, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!(t.shown.last(), Some(&(0, 7)));
}

#[test]
fn the_same_levels_asked_again_bring_what_is_missing_and_nothing_when_nothing_is() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.shown.last(), Some(&(3, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
    // The whole texture is not replaced, read or copied again.
    let shown = t.shown.len();
    let (_, end, again) = t.levels(3, 0);
    assert_eq!((end, again), (3, false));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!(t.shown.len(), shown);
    assert!(t.r.changes.is_empty());
}

#[test]
fn a_first_texture_with_pieces_missing_is_read_whole_by_the_next_growth() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.fails(0);
    assert_eq!(t.shows(), Some((5, false)), "with no texture before it, the first one is shown as it is");
    assert!(t.r.short);
    assert_eq!(t.r.shown_name, None);
    assert!(t.store.by_name.is_empty(), "a texture with pieces missing has no name in the store");
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (LEVELS, true), "no level of the texture shown is counted on");
    assert_eq!(t.shown.last(), Some(&(3, 0)), "and none is copied from it");
    assert_eq!(t.r.shown_name, Some(name(3)));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn a_growth_opened_behind_one_that_fails_later_is_made_good_by_the_next() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    // Opened while the first growth's read is on its way: counted on.
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (3, false));
    t.fails(a);
    t.lands(b, pieces(1..3, 0..1));
    assert_eq!(t.shows(), Some((5, true)), "levels 1 and 2 alone, with 3 and 4 missing, are not shown");
    assert!(t.r.short);
    let (c, end, again) = t.levels(0, 1);
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.shown.last(), Some(&(0, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn a_growth_opened_behind_one_that_lost_a_read_already_does_not_count_on_it() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    // Two reads, one per level: that of level 4 fails, that of level 3 is
    // still on its way when the title grows again.
    let (a, ..) = t.levels(3, 2);
    t.fails(a);
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (5, true));
    t.lands(a, pieces(3..4, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    t.lands(b, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.shown.last(), Some(&(1, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn an_open_growth_with_a_known_failed_host_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    t.refuse = true;
    let (a, ..) = t.levels(3, 1);
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (5, true));
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    t.lands(b, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
}

#[test]
fn a_complete_partial_change_waiting_behind_an_earlier_one_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    let (b, ..) = t.levels(1, 1);
    // A valid read of one whole level did not bring the other requested
    // level. No read is marked lost, but its final coverage is incomplete.
    t.lands(b, pieces(1..2, 0..1));
    let (c, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (3, true));
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
}

/// A growth answered from the store waits behind one that still reads, and
/// the host refuses the store's texture meanwhile (another handle's upload
/// asked for it): it holds no level. The preceding whole chain stays,
/// and the next growth reads exactly what that chain lacks.
#[test]
fn a_texture_of_the_store_refused_while_it_waits_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    let shape = crate::texevents::handle_shape(&KEY, 1).expect("the layout library knows the description");
    let other = Hosted::described_for_test(&shape, false).expect("a texture's description");
    assert!(t.store.enter(name(1), KEY, &other, None));
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (3, false));
    other.refuse_for_test();
    let (c, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (3, true), "only the predicted whole chain is counted on");
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!(t.r.shown_name, Some(name(3)));
    assert_eq!(t.store.by_name[&name(3)].users, 1);
    assert_eq!(t.store.by_name[&name(1)].users, 1, "the failed change released its hold alone");
    assert!(t.r.short);
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!(t.shown.last(), Some(&(0, (LEVELS - 3) as usize)), "only the preserved levels are copied");
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn pending_failed_repairs_also_reserve_the_retry_budget() {
    let mut t = Texture::handed_out(KEY, 7, None, false);
    t.lands(0, pieces(7..LEVELS, 0..1));
    let (lost, ..) = t.levels(6, 1);
    t.fails(lost);
    let (a, end, again) = t.levels(5, 2);
    assert_eq!((end, again), (7, true));
    t.fails(a);
    let (b, end, again) = t.levels(4, 2);
    assert_eq!((end, again), (7, true));
    t.fails(b);
    assert_eq!(t.r.again_failed, 0, "both attempts still have a read on the way");
    let (c, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (4, false));
    t.lands(a, pieces(5..6, 0..1));
    t.lands(b, pieces(4..5, 0..1));
    t.lands(c, pieces(3..4, 0..1));
    assert_eq!(t.shows(), Some((7, true)));
    assert_eq!(t.r.again_failed, AGAIN_TRIES);
    assert_eq!(t.counted()[SHORT_AGAIN_FAILED], u64::from(AGAIN_TRIES));
}

#[test]
fn a_drop_between_the_missing_levels_changes_nothing_and_one_to_the_levels_shown_ends_it() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let shown = t.shown.len();
    // A drop reads nothing: level 4 is still missing.
    let (_, end, again) = t.levels(4, 0);
    assert_eq!((end, again), (4, false));
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.shown.len(), shown, "no texture with level 4 missing is shown");
    assert!(t.r.short);
    assert_eq!(t.counted(), [1, 0, 0, 0, 1]);
    // The title drops to what the texture shown holds.
    let (_, end, again) = t.levels(5, 0);
    assert_eq!((end, again), (5, false));
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.shown.len(), shown);
    assert!(!t.r.short);
    assert_eq!(t.counted(), [1, 0, 1, 0, 0]);
    // And its next growth is an ordinary one.
    let (id, end, again) = t.levels(4, 1);
    assert_eq!((end, again), (5, false));
    t.lands(id, pieces(4..5, 0..1));
    assert_eq!(t.shows(), Some((4, true)));
    assert_eq!(t.shown.last(), Some(&(4, 3)));
}

#[test]
fn a_drop_past_the_levels_shown_copies_them_and_ends_the_shortfall() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let (_, end, again) = t.levels(6, 0);
    assert_eq!((end, again), (6, false));
    assert_eq!(t.shows(), Some((6, true)));
    assert_eq!(t.shown.last(), Some(&(6, 2)));
    assert!(!t.r.short);
    assert_eq!(t.counted(), [1, 0, 1, 0, 0]);
}

#[test]
fn the_store_names_whole_textures_only_and_one_of_its_fills_a_shortfall() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert!(!t.store.by_name.contains_key(&name(3)), "the growth that failed left no texture under its name");
    // Another handle of the same content shows the levels from 1 on.
    let shape = crate::texevents::handle_shape(&KEY, 1).expect("the layout library knows the description");
    let other = Hosted::described_for_test(&shape, false).expect("a texture's description");
    assert!(t.store.enter(name(1), KEY, &other, None));
    // The title's growth to level 1 is answered from the store: no read,
    // and nothing asked again.
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (3, false));
    assert_eq!(t.shows(), Some((1, true)));
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().expect("a texture is shown").2, &other));
    assert_eq!(t.r.shown_name, Some(name(1)));
    assert_eq!(t.store.by_name[&name(1)].users, 2);
    assert!(!t.r.short);
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn the_texture_that_fills_a_shortfall_is_named_and_the_coarse_one_let_go() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    let (id, end, _) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.r.shown_name, Some(name(1)));
    assert_eq!(t.store.by_name[&name(1)].users, 1);
    assert!(!t.store.by_name.contains_key(&name(3)));
    // (Never made: not kept once no handle shows it.)
    assert!(!t.store.by_name.contains_key(&name(5)));
}

#[test]
fn every_slice_of_the_missing_levels_has_to_arrive() {
    let mut t = Texture::handed_out(ARRAY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..2));
    // A read per slice: the second slice's fails.
    let (id, ..) = t.levels(3, 2);
    t.lands(id, pieces(3..5, 0..1));
    t.fails(id);
    assert_eq!(t.shows(), Some((5, true)));
    assert!(t.r.short);
    let (id, end, again) = t.levels(1, 2);
    assert_eq!((end, again), (5, true));
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((5, true)), "the change waits for the other slice's read");
    t.lands(id, pieces(1..end, 1..2));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.shown.last(), Some(&(1, 6)), "levels 5, 6 and 7 of both slices are copied");
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn a_volume_is_asked_again_only_by_a_growth_to_level_0() {
    let mut t = Texture::handed_out(VOLUME, 2, None, false);
    t.lands(0, pieces(2..3, 0..1));
    assert_eq!(t.shows(), Some((2, true)));
    let (id, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (2, false));
    t.fails(id);
    assert!(t.r.short);
    // A read of levels 1 and 2 is no read of the whole image: not asked.
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (1, false));
    assert_eq!(t.shows(), Some((2, true)));
    assert_eq!(t.r.again_failed, 0);
    // The growth to level 0 from no level reads the whole image.
    let (id, end, again) = t.levels(0, 1);
    t.lands(id, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!((end, again), (3, true));
    assert_eq!(t.shown.last(), Some(&(0, 0)));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn levels_asked_again_in_vain_are_not_asked_for_ever() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    for failed in 1..=AGAIN_TRIES {
        let (id, end, again) = t.levels(3, 1);
        assert_eq!((end, again), (5, true));
        t.fails(id);
        assert_eq!(t.r.again_failed, failed);
    }
    let (_, end, again) = t.levels(3, 0);
    assert_eq!((end, again), (3, false), "the reads are the title's again");
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.counted(), [1, 0, 0, u64::from(AGAIN_TRIES), 1]);
    // Once the handle shows what the title counts, the count starts anew.
    t.levels(5, 0);
    assert!(!t.r.short);
    assert_eq!(t.r.again_failed, 0);
    let (id, ..) = t.levels(3, 1);
    t.fails(id);
    let (_, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (5, true));
}

#[test]
fn a_texture_the_host_refused_holds_no_level_to_count_on() {
    // The first texture of a handle, refused: all its pieces arrived, and
    // the handle shows nothing of them.
    let mut t = Texture::handed_out(KEY, 5, None, true);
    t.lands(0, pieces(5..LEVELS, 0..1));
    assert!(t.r.short);
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (LEVELS, true));
    assert_eq!(t.shown.last(), Some(&(3, 0)), "no level is copied from a texture that was never made");
    assert!(!t.r.short);
    // A growth's texture, refused before the growth is complete: the whole
    // texture shown stays, and the next growth brings the levels again.
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    t.refuse = true;
    let (id, ..) = t.levels(3, 1);
    t.lands(id, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    assert!(t.r.short);
    let (id, end, again) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.counted(), [1, 1, 0, 0, 0]);
}

#[test]
fn a_drop_whose_new_texture_is_refused_keeps_the_whole_old_chain() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let old = t.r.shown.as_ref().unwrap().2.clone();
    let shown = t.shown.len();
    t.refuse = true;
    t.levels(6, 0);
    assert_eq!(t.shows(), Some((5, true)), "the old superset is still valid");
    assert_eq!(t.r.target, 6);
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().unwrap().2, &old));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert_eq!(t.store.by_name[&name(5)].users, 1);
    assert!(!t.store.by_name.contains_key(&name(6)));
    assert_eq!(t.shown.len(), shown);
    assert!(!t.r.short);
}

#[test]
fn a_pending_store_hit_that_fails_before_issued_releases_only_its_hold() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    let old = t.r.shown.as_ref().unwrap().2.clone();
    let shape = crate::texevents::handle_shape(&KEY, 1).unwrap();
    let pending = Hosted::described_for_test(&shape, false).unwrap();
    assert!(t.store.enter(name(1), KEY, &pending, None));
    assert_eq!(set_levels_in(&mut t.store, &mut t.r, 1, true, |_| panic!("store hit")), None);
    assert_eq!(t.store.by_name[&name(1)].users, 2);
    pending.refuse_for_test();
    let shown = t.shown.len();
    t.asked(0);
    assert_eq!(t.shows(), Some((5, true)));
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().unwrap().2, &old));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert_eq!(t.store.by_name[&name(5)].users, 1);
    assert_eq!(t.store.by_name[&name(1)].users, 1, "other user's hold remains");
    assert!(t.store.find(name(1), &KEY, 0).is_none());
    assert_eq!(t.shown.len(), shown);
    assert!(t.r.short);
    t.store.release(name(1), &pending);
    assert!(!t.store.by_name.contains_key(&name(1)));
    assert_eq!(t.store.kept_bytes, 0);
}

/// The control of the tests above: nothing is asked again of a handle whose
/// growths and drops all arrive, whatever their order.
#[test]
fn a_handle_with_nothing_missing_is_asked_for_the_titles_levels_alone() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (5, false));
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (3, false));
    t.lands(a, pieces(3..5, 0..1));
    t.lands(b, pieces(1..3, 0..1));
    let (_, end, again) = t.levels(4, 0);
    assert_eq!((end, again), (4, false));
    let (c, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (4, false));
    t.lands(c, pieces(0..4, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!(t.shown, [(5, 0), (3, 3), (1, 5), (4, 4), (0, 4)]);
    assert!(!t.r.short);
    assert_eq!(t.counted(), [0; SHORT_COUNTS]);
}

/// `LARP_MIP_GAP_REPAIR=0`: the reads are the title's, and the handle stays
/// as coarse as its last whole texture. Counted all the same.
#[test]
fn switched_off_the_reads_stay_the_titles_and_the_texture_stays_coarse() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    t.repair = false;
    let (id, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (3, false));
    t.lands(id, pieces(1..3, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    assert!(t.r.short);
    assert_eq!(t.counted(), [1, 0, 0, 0, 1]);
}

/// The periodic line is written again when a short handle is released, which
/// moves the count of handles short now and no other.
#[test]
fn the_line_is_said_when_any_count_moved_and_not_twice_for_the_same() {
    let said: [AtomicU64; SHORT_COUNTS] = std::array::from_fn(|_| AtomicU64::new(0));
    assert!(!short_moved(&said, [0; SHORT_COUNTS]), "nothing to say at the start");
    assert!(short_moved(&said, [2, 1, 0, 0, 1]));
    assert!(!short_moved(&said, [2, 1, 0, 0, 1]));
    assert!(short_moved(&said, [2, 1, 0, 0, 0]), "the short handle was released");
    assert!(!short_moved(&said, [2, 1, 0, 0, 0]));
}

/// The reads and the detiling themselves, on a card: a growth whose read
/// fails, and the next growth's read, cut as the front end cuts it from the
/// level [`set_levels`] says.
#[test]
#[ignore = "requires a D3D12 host"]
fn on_a_card_the_read_of_the_next_growth_fills_a_failed_one() {
    let Some(host) = crate::host::host() else {
        eprintln!("skipped: no D3D12 host");
        return;
    };
    eprintln!("D3D12 adapter: {}", crate::host::wait_test_support::adapter_name(host));
    let shape = crate::texevents::handle_shape(&KEY, 0).expect("the layout library knows the description");
    let layout = shape.layout();
    let handle = hand_out(&Range {
        kind: Kind::InPlace,
        texinfo: 0x7000,
        class: 0,
        desc: KEY,
        first: 5,
        size: layout.size,
        cpu_read: false,
        shifted: false,
        content: None,
    });
    // One read of the levels `from..to` where the layout puts them (the
    // coarsest first), issued and landed.
    let read = |from: u32, to: u32, ok: bool| {
        let (start, end) = (place(layout, to - 1, 0).0, place(layout, from, 0).1);
        let len = end - start;
        let at = read_into(handle, start, len);
        let into = destination(at as usize, len as usize);
        assert!(matches!(into, Destination::Buffer(_)), "the read's destination is its buffer");
        issued(handle);
        landed(into, ok);
    };
    let state = || {
        with_mips(|m| {
            let r = mip_record(m, handle).expect("the handle lives");
            (r.shown.as_ref().map(|(first, ..)| *first), r.shown_whole, r.short)
        })
    };
    read(5, LEVELS, true);
    assert_eq!(state(), (Some(5), true, false));
    assert_eq!(set_levels(handle, 3), None);
    read(3, 5, false);
    assert_eq!(state(), (Some(5), true, true));
    assert_eq!(set_levels(handle, 1), Some(5));
    read(1, 5, true);
    assert_eq!(state(), (Some(1), true, false));
    release(handle);
}

#[test]
fn a_drop_after_a_late_host_refusal_keeps_the_last_texture_until_a_full_growth() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    assert_eq!(t.shows(), Some((5, true)));

    let (_, end, again) = t.levels(6, 0);
    assert_eq!((end, again), (6, false));
    assert_eq!(t.shows(), Some((6, true)));
    let shown = t.shown.len();
    t.late_refuse();
    assert_eq!(t.r.shown_name, None);
    assert!(!t.r.shown_whole);

    let (_, end, again) = t.levels(7, 0);
    assert_eq!((end, again), (7, false));
    assert_eq!(
        t.shown.len(),
        shown,
        "a later drop must not publish a blank replacement"
    );
    assert_eq!(t.r.shown.as_ref().map(|(first, ..)| *first), Some(6));

    let (id, end, again) = t.levels(4, 1);
    assert_eq!(
        (end, again),
        (LEVELS, true),
        "a growth after refusal must bring the whole chain"
    );
    t.lands(id, pieces(4..end, 0..1));
    assert_eq!(t.shows(), Some((4, true)));
    assert_eq!(
        t.shown.last(),
        Some(&(4, 0)),
        "no level is copied from the refused texture"
    );
}

#[test]
fn a_growth_not_asked_again_takes_no_copy_from_a_refused_texture() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    t.late_refuse();
    // The levels it lacks are not asked for again: switched off, or tried enough.
    t.repair = false;
    let (id, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (5, false));
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, false)), "it shows the levels it brought, and is not taken for whole");
    assert_eq!(t.shown.last(), Some(&(3, 0)), "a copy from the refused texture would have this one refused too");
}

/// The host refuses a growth's texture while the next growth, which keeps its
/// levels, is on its way: that one comes with holes.
#[test]
fn a_growth_behind_a_refused_one_does_not_replace_an_older_texture_with_holes() {
    for older_shown in [true, false] {
        let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
        t.handle = HANDLE | 0xfff2 << 24 | 1;
        t.lands(0, pieces(5..LEVELS, 0..1));
        if older_shown {
            let (first, shape, hosted) = t.r.shown.clone().expect("a texture is shown");
            crate::texevents::handle_shows(t.handle, t.r.key, first, shape, hosted);
        }
        let (a, ..) = t.levels(3, 1);
        let (b, end, again) = t.levels(1, 1);
        assert_eq!((end, again), (3, false), "it counts on the levels of the growth before it");
        t.lands(a, pieces(3..5, 0..1));
        t.late_refuse();
        let shown = t.shown.len();
        t.lands(b, pieces(1..3, 0..1));
        let kept = t.shown.len() == shown;
        let (c, end, again) = t.levels(0, 1);
        t.lands(c, pieces(0..end, 0..1));
        crate::texevents::handle_released(t.handle);
        assert_eq!(kept, older_shown, "with no older texture it is shown as it is");
        assert_eq!((end, again), (LEVELS, true), "the next growth brings every level");
        assert_eq!(t.shows(), Some((0, true)));
        assert_eq!(t.shown.last(), Some(&(0, 0)));
    }
}

#[test]
fn a_made_texture_the_host_refused_is_not_kept() {
    let _state = crate::host::test_retirement_state(0, 0);
    let (hosted, _) = Hosted::counted_mip();
    let mut store = Store { limit: u64::MAX, ..Store::default() };
    let name = name(3);
    assert!(store.enter(name, KEY, &hosted, None));
    hosted.refuse();
    store.release(name, &hosted);
    assert!(store.by_name.is_empty() && store.kept.is_empty());
    assert_eq!(store.kept_bytes, 0);
}
