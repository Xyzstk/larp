//! What the barriers know of the buffers placed on other element grids of a
//! fed heap ([`super::Shadow::on_element`]), without a lock: the threads that
//! record lists read it while another thread places one.
//!
//! - [`Mirror`]: the buffers of one heap, for a barrier that names them one by
//!   one ([`super::Shadow::for_each_grid_buffer`]).
//! - [`Counts`]: the placings of the whole process. A list notes them as its
//!   recording begins ([`Counts::mark`]) and is asked at its submission whether
//!   they moved ([`stale`]). One for which they did may lack a buffer in a
//!   barrier and shares its `ExecuteCommandLists` call with no other list
//!   (`crate::barriers` `grid_made_since`).
//!
//! What the two give together: of the lists that share a call, none reads
//! through a buffer that a barrier of one of them lacks. The tests below have
//! `loom` run these functions in every order of their atomics.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// An atomic word of the protocol, so that `loom` can stand in for it.
pub(super) trait Word {
    fn load_acquire(&self) -> u64;
    fn store_release(&self, value: u64);
    fn add_release(&self);
}

impl Word for AtomicU64 {
    #[inline]
    fn load_acquire(&self) -> u64 {
        // Acquire: pairs with the Release in `store_release` and `add_release`.
        self.load(Ordering::Acquire)
    }

    #[inline]
    fn store_release(&self, value: u64) {
        // Release: pairs with the Acquire load in `Mirror::visit`, which then
        // reads the places ahead of the count.
        self.store(value, Ordering::Release);
    }

    #[inline]
    fn add_release(&self) {
        // Release: pairs with the Acquire loads in `Counts::mark` and
        // `Counts::begun`. The adds of other threads keep the pairing: a load
        // of a later count pairs with every add up to it.
        self.fetch_add(1, Ordering::Release);
    }
}

/// A place of a [`Mirror`], filled once.
pub(super) trait Place {
    type Buffer;
    fn fill(&self, buffer: Self::Buffer);
    fn visit(&self, visit: &mut impl FnMut(&Self::Buffer));
}

impl<B> Place for OnceLock<B> {
    type Buffer = B;

    #[inline]
    fn fill(&self, buffer: B) {
        let _ = self.set(buffer);
    }

    #[inline]
    fn visit(&self, visit: &mut impl FnMut(&B)) {
        if let Some(buffer) = self.get() {
            visit(buffer);
        }
    }
}

/// The first `N` buffers of a list that is kept under a lock, readable
/// without it.
pub(super) struct Mirror<W, P, const N: usize> {
    places: [P; N],
    /// How many buffers the whole list has.
    count: W,
}

impl<B, const N: usize> Mirror<AtomicU64, OnceLock<B>, N> {
    pub(super) fn new() -> Self {
        Self { places: std::array::from_fn(|_| OnceLock::new()), count: AtomicU64::new(0) }
    }
}

impl<W: Word, P: Place, const N: usize> Mirror<W, P, N> {
    /// Makes `buffer`, number `at` of the list, visible. Under the list's
    /// lock, with the buffer in the list already.
    #[inline]
    pub(super) fn publish(&self, at: usize, buffer: P::Buffer) {
        if let Some(place) = self.places.get(at) {
            place.fill(buffer);
        }
        // Behind the place it counts.
        self.count.store_release(at as u64 + 1);
    }

    /// Visits every buffer of the list. False, with none visited, if there are
    /// more than `N`: the list has them, under its lock.
    #[inline]
    pub(super) fn visit(&self, visit: &mut impl FnMut(&P::Buffer)) -> bool {
        let count = self.count.load_acquire() as usize;
        let Some(places) = self.places.get(..count) else {
            return false;
        };
        for place in places {
            place.visit(visit);
        }
        true
    }
}

/// The buffers placed so far: those whose placing has begun, counted ahead of
/// the buffer's publication, and those placed, counted behind it. Between the
/// two counts a visit may or may not find the new one.
pub(super) struct Counts<W> {
    begun: W,
    made: W,
}

impl Counts<AtomicU64> {
    pub(super) const fn new() -> Self {
        Self { begun: AtomicU64::new(0), made: AtomicU64::new(0) }
    }
}

impl<W: Word> Counts<W> {
    /// How many placings have begun.
    #[inline]
    pub(super) fn begun(&self) -> u64 {
        self.begun.load_acquire()
    }

    /// The count of placings begun, if every one of them is done (each visit
    /// from here on finds the same buffers until the count moves), else a
    /// value the count never has.
    #[inline]
    pub(super) fn mark(&self) -> u64 {
        let begun = self.begun.load_acquire();
        mark_of(begun, self.made.load_acquire())
    }

    /// Counts one placing around its publication, `publish`. Nobody may read
    /// through the buffer before this returns.
    #[inline]
    pub(super) fn place<R>(&self, publish: impl FnOnce() -> R) -> R {
        self.begun.add_release();
        let published = publish();
        self.made.add_release();
        published
    }
}

fn mark_of(begun: u64, made: u64) -> u64 {
    if made == begun { begun } else { u64::MAX }
}

/// Whether a list with `mark` ([`Counts::mark`]) may lack a buffer in a
/// barrier, `begun` ([`Counts::begun`]) read at its submission.
#[inline]
pub(crate) fn stale(mark: u64, begun: u64) -> bool {
    mark != begun
}

#[cfg(test)]
mod tests {
    use super::*;
    use loom::sync::{Arc, Mutex, atomic};
    use loom::thread;

    #[test]
    fn a_recording_begun_while_a_grid_buffer_is_placed_matches_no_count() {
        assert_eq!(mark_of(5, 5), 5);
        // One under way, published or not: no later count equals the mark.
        assert_eq!(mark_of(6, 5), u64::MAX);
        // One begun and done between the two reads.
        assert_eq!(mark_of(5, 6), u64::MAX);
        assert!(!stale(5, 5));
        assert!(stale(5, 6) && stale(u64::MAX, 6));
    }

    /// [`AtomicU64`]'s part in `loom`, its Release weakened where a negative
    /// control asks for it.
    struct LoomWord {
        word: atomic::AtomicU64,
        /// Written ahead of each access. `loom` (0.7.3) tries the other order
        /// of a write and the last access before it alone: a thread that reads
        /// the word and then adds to it would hide another thread's read, and
        /// the order with that read behind the add would never run. Writes do
        /// not hide each other that way. Relaxed, on a word of its own: it
        /// orders nothing else.
        turn: atomic::AtomicU64,
        release: atomic::Ordering,
    }

    impl LoomWord {
        fn new(release: atomic::Ordering) -> Self {
            Self { word: atomic::AtomicU64::new(0), turn: atomic::AtomicU64::new(0), release }
        }

        fn word(&self) -> &atomic::AtomicU64 {
            self.turn.fetch_add(1, atomic::Ordering::Relaxed);
            &self.word
        }
    }

    impl Word for LoomWord {
        fn load_acquire(&self) -> u64 {
            self.word().load(atomic::Ordering::Acquire)
        }

        fn store_release(&self, value: u64) {
            self.word().store(value, self.release);
        }

        fn add_release(&self) {
            self.word().fetch_add(1, self.release);
        }
    }

    /// A place with no synchronisation of its own, unlike [`OnceLock`]: a
    /// visit the count does not order behind the filling fails the model.
    struct LoomPlace(loom::cell::UnsafeCell<Option<u64>>);

    impl Place for LoomPlace {
        type Buffer = u64;

        fn fill(&self, buffer: u64) {
            // SAFETY: `loom` checks that no other access runs beside this.
            self.0.with_mut(|place| unsafe { *place = Some(buffer) });
        }

        fn visit(&self, visit: &mut impl FnMut(&u64)) {
            // SAFETY: as in `fill`.
            if let Some(buffer) = self.0.with(|place| unsafe { *place }) {
                visit(&buffer);
            }
        }
    }

    /// A fed heap as `Shadow` has it, its mirror with one place, so that a
    /// second buffer goes the way of the lock.
    struct Heap {
        made: Mutex<Vec<u64>>,
        mirror: Mirror<LoomWord, LoomPlace, 1>,
    }

    impl Heap {
        fn new(count: atomic::Ordering) -> Self {
            Self {
                made: Mutex::new(Vec::new()),
                mirror: Mirror {
                    places: [LoomPlace(loom::cell::UnsafeCell::new(None))],
                    count: LoomWord::new(count),
                },
            }
        }

        /// `Shadow::on_element`: the buffer `from`, found or placed.
        fn on_element(&self, counts: &Counts<LoomWord>, from: u64) -> u64 {
            let mut made = self.made.lock().unwrap();
            if !made.contains(&from) {
                counts.place(|| {
                    let at = made.len();
                    made.push(from);
                    self.mirror.publish(at, from);
                });
            }
            from
        }

        /// `Shadow::for_each_grid_buffer`, collected as a copy pair does.
        fn named(&self) -> Vec<u64> {
            let mut named = Vec::new();
            if !self.mirror.visit(&mut |buffer| named.push(*buffer)) {
                named.clone_from(&self.made.lock().unwrap());
            }
            named
        }
    }

    /// How a model differs from the protocol, for the negative controls.
    #[derive(Clone, Copy)]
    struct Rules {
        mark: fn(&Counts<LoomWord>) -> u64,
        made: atomic::Ordering,
        count: atomic::Ordering,
        /// The submission compares with a count read before it had the lists.
        early: bool,
    }

    const PROTOCOL: Rules = Rules {
        mark: Counts::mark,
        made: atomic::Ordering::Release,
        count: atomic::Ordering::Release,
        early: false,
    };

    struct World {
        rules: Rules,
        counts: Counts<LoomWord>,
        /// The heap whose buffers the lists name and read through.
        heap: Heap,
        /// Another fed heap: its placings move the same counts.
        other: Heap,
    }

    impl World {
        fn new(rules: Rules) -> Arc<Self> {
            Arc::new(Self {
                rules,
                counts: Counts {
                    begun: LoomWord::new(atomic::Ordering::Release),
                    made: LoomWord::new(rules.made),
                },
                heap: Heap::new(rules.count),
                other: Heap::new(rules.count),
            })
        }

        /// Records a list: it notes the counts, captures its copy pair, and
        /// then makes a view on each grid of `reads` and reads through it.
        fn record(&self, reads: &[u64]) -> List {
            let mark = (self.rules.mark)(&self.counts);
            let named = self.heap.named();
            let reads = reads.iter().map(|&from| self.heap.on_element(&self.counts, from)).collect();
            List { mark, named, reads }
        }

        /// Submits closed lists together, each asked as `Host::submit` asks it,
        /// `begun` the count it asks with: those it finds stale run alone
        /// (`crate::host` `Scopes::alone`), the others share a call.
        fn submit(&self, lists: &[List], begun: impl Fn() -> u64) {
            let shared: Vec<&List> = lists.iter().filter(|list| !stale(list.mark, begun())).collect();
            for list in &shared {
                for buffer in shared.iter().flat_map(|other| &other.reads) {
                    assert!(
                        list.named.contains(buffer),
                        "a barrier lacks a buffer that a list of the same call reads through"
                    );
                }
            }
        }
    }

    struct List {
        mark: u64,
        named: Vec<u64>,
        reads: Vec<u64>,
    }

    /// Runs `model` in every order, or in those with that many preemptions.
    fn explore(preemptions: Option<usize>, model: impl Fn() + Send + Sync + 'static) {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = preemptions;
        builder.check(model);
    }

    /// One thread records a list that places the buffers of `grids` and reads
    /// through them, and then a second one that finds them placed. Another
    /// records a list meanwhile: its mark and its pair are from before, amid
    /// or behind the placings.
    fn one_thread_places(preemptions: Option<usize>, rules: Rules, grids: &'static [u64]) {
        explore(preemptions, move || {
            let world = World::new(rules);
            let placer = {
                let world = world.clone();
                thread::spawn(move || [world.record(grids), world.record(grids)])
            };
            let list = world.record(&[]);
            let early = rules.early.then(|| world.counts.begun());
            let [placed, behind] = placer.join().unwrap();
            assert!(stale(placed.mark, world.counts.begun()), "the list that placed one runs alone");
            assert!(!stale(behind.mark, world.counts.begun()), "one begun behind the placings shares its call");
            world.submit(&[list, placed, behind], || early.unwrap_or_else(|| world.counts.begun()));
        });
    }

    #[test]
    fn loom_no_list_shares_a_call_with_a_reader_of_a_buffer_it_lacks() {
        one_thread_places(None, PROTOCOL, &[1]);
    }

    /// The second buffer has no place in the mirror. (With `None` in place of
    /// `Some(3)`, every order, it takes some 20 seconds.)
    #[test]
    fn loom_the_same_holds_for_buffers_past_the_mirror() {
        one_thread_places(Some(3), PROTOCOL, &[1, 2]);
    }

    /// Two threads want a view on the same grid: one places the buffer, the
    /// other finds it, and a third records a list beside them.
    #[test]
    fn loom_a_view_of_a_buffer_another_thread_places() {
        explore(Some(3), || {
            let world = World::new(PROTOCOL);
            let readers = [(); 2].map(|()| {
                let world = world.clone();
                thread::spawn(move || world.record(&[1]))
            });
            let list = world.record(&[]);
            let [one, two] = readers.map(|reader| reader.join().unwrap());
            assert_eq!(world.counts.begun(), 1, "placed once");
            world.submit(&[list, one, two], || world.counts.begun());
        });
    }

    /// Another heap gets a buffer at the same time, and may still get it while
    /// the lists are submitted. In a mark the end of one placing can stand in
    /// for the end of the other: the submission then sees the count moved.
    #[test]
    fn loom_placings_of_two_heaps_do_not_pass_for_each_other() {
        explore(Some(3), || {
            let world = World::new(PROTOCOL);
            let reader = {
                let world = world.clone();
                thread::spawn(move || {
                    world.heap.on_element(&world.counts, 1);
                    world.record(&[1])
                })
            };
            let elsewhere = {
                let world = world.clone();
                thread::spawn(move || {
                    world.other.on_element(&world.counts, 7);
                })
            };
            let list = world.record(&[]);
            let reads = reader.join().unwrap();
            world.submit(&[list, reads], || world.counts.begun());
            elsewhere.join().unwrap();
        });
    }

    /// Negative control: the count of finished placings must publish them.
    #[test]
    #[should_panic(expected = "a barrier lacks a buffer")]
    fn loom_a_relaxed_count_of_finished_placings_fails() {
        one_thread_places(None, Rules { made: atomic::Ordering::Relaxed, ..PROTOCOL }, &[1]);
    }

    /// Negative control: the count ahead of the publication is not enough as
    /// a mark, the buffer may not be there yet.
    #[test]
    #[should_panic(expected = "a barrier lacks a buffer")]
    fn loom_a_mark_of_begun_placings_alone_fails() {
        one_thread_places(None, Rules { mark: Counts::begun, ..PROTOCOL }, &[1]);
    }

    /// Negative control: a submission must read the count behind the end of its
    /// lists' recordings, and not keep one from before.
    #[test]
    #[should_panic(expected = "a barrier lacks a buffer")]
    fn loom_a_count_read_ahead_of_the_lists_fails() {
        one_thread_places(None, Rules { early: true, ..PROTOCOL }, &[1]);
    }

    /// Negative control: the mirror's count must publish its places.
    #[test]
    #[should_panic(expected = "Causality violation")]
    fn loom_a_relaxed_count_of_the_mirror_fails() {
        one_thread_places(None, Rules { count: atomic::Ordering::Relaxed, ..PROTOCOL }, &[1]);
    }
}
