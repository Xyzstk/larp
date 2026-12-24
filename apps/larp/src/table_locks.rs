//! A lock per global shader block for the first bind of its shared table
//! (`LARP_TABLE_LOCKS=block`, `crate::hooks` `global_table_bound`).
//!
//! Threads that rewrite the tables of different blocks do not wait for each
//! other. A block's setter may bind another block, though, and the title gives
//! no order in which blocks nest: two threads could each be inside the block
//! that the other binds next, and neither bind can be taken back. So a bind
//! inside another does not wait for its block. It waits until every other
//! thread inside a bind has left or stands at such an inner bind as well; then
//! one of those that stand goes on, alone, until its outermost bind ends.
//!
//! - One block's table is never written by two threads at a time: a thread that
//!   stands writes nothing, and one that binds a block another is inside waits
//!   ahead of its outermost bind, or runs alone.
//! - Nobody waits in a ring: a thread at its outermost bind has nothing that
//!   another waits for, and of those that stand one always goes on.
//!
//! A thread that runs alone may bind a block that another one stands in, half
//! way through its rewrite. It rewrites the whole table, as a setter that comes
//! back to its own block on one thread does, but the other one writes the rest
//! of it later. Until that one is through, the block is unfinished
//! ([`BlockLocks::unfinished`]): its byte says nothing, and every thread that
//! bound it waits for the end before it records from it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Locks: one for each of the title's 62 blocks, and the last for any block
/// number past them.
pub(crate) const SLOTS: usize = 63;

/// The lock of block `block`, of `blocks` in the title's array.
pub(crate) fn slot_of(block: usize, blocks: usize) -> usize {
    if block < blocks { block.min(SLOTS - 1) } else { SLOTS - 1 }
}

/// A thread, numbered from 1.
type Thread = u32;

/// Slots, as bits.
type Slots = u64;
const _: () = assert!(SLOTS <= Slots::BITS as usize);

/// What an ask to bind a block got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// The bind may run; [`Table::leave`] ends it.
    Go,
    /// The bind may run: this thread is inside the block already, and stays
    /// there when this one ends.
    Held,
    /// Not yet: ask again once another thread has left.
    Wait,
}

/// A thread inside a bind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Inside {
    thread: Thread,
    /// The blocks it is inside of.
    open: Slots,
    /// It waits at an inner bind and writes nothing meanwhile.
    stands: bool,
    /// The blocks it bound while another thread was half way through them.
    owes: Slots,
}

/// Who is inside which binds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Table {
    inside: Vec<Inside>,
    /// The thread that runs alone, 0 for none.
    alone: Thread,
    /// The blocks bound anew while another thread stands in them.
    unfinished: Slots,
}

impl Table {
    const fn new() -> Self {
        Table { inside: Vec::new(), alone: 0, unfinished: 0 }
    }

    /// `me` asks to bind `slot`, inside the binds it has open.
    fn ask(&mut self, me: Thread, slot: usize) -> Ask {
        let bit = 1 << slot;
        let Some(at) = self.inside.iter().position(|i| i.thread == me) else {
            if self.alone != 0 || self.inside.iter().any(|i| i.stands || i.open & bit != 0) {
                return Ask::Wait;
            }
            self.inside.push(Inside { thread: me, open: bit, stands: false, owes: 0 });
            return Ask::Go;
        };
        if self.inside[at].open & bit != 0 {
            return Ask::Held;
        }
        if self.alone != me {
            self.inside[at].stands = true;
            if self.alone != 0 || !self.inside.iter().all(|i| i.stands) {
                return Ask::Wait;
            }
            self.inside[at].stands = false;
            self.alone = me;
        }
        if self.inside.iter().any(|i| i.open & bit != 0) {
            self.unfinished |= bit;
            self.inside[at].owes |= bit;
        }
        self.inside[at].open |= bit;
        Ask::Go
    }

    /// The bind of `slot` by `me` has ended. If it was the thread's outermost
    /// one: the blocks that must be finished before `me` records from them.
    fn leave(&mut self, me: Thread, slot: usize) -> Option<Slots> {
        let bit = 1 << slot;
        let at = self.inside.iter().position(|i| i.thread == me)?;
        self.inside[at].open &= !bit;
        if !self.inside.iter().any(|i| i.open & bit != 0) {
            self.unfinished &= !bit;
        }
        if self.inside[at].open != 0 {
            return None;
        }
        if self.alone == me {
            self.alone = 0;
        }
        Some(self.inside.swap_remove(at).owes)
    }

    fn finished(&self, slots: Slots) -> bool {
        self.unfinished & slots == 0
    }
}

/// The locks.
pub(crate) struct BlockLocks {
    /// The table, and how many threads sleep on `left`.
    table: Mutex<(Table, u32)>,
    left: Condvar,
    /// The table's `unfinished`, for a look without the lock.
    unfinished: AtomicU64,
}

/// An open bind of this thread, ended when dropped.
struct Open<'a> {
    locks: &'a BlockLocks,
    me: Thread,
    slot: usize,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let locks = self.locks;
        let mut table = locks.table();
        let ended = table.0.leave(self.me, self.slot);
        locks.unfinished.store(table.0.unfinished, Ordering::Release);
        let Some(owes) = ended else {
            return;
        };
        if table.1 != 0 {
            locks.left.notify_all();
        }
        while !table.0.finished(owes) {
            table = locks.sleep(table);
        }
    }
}

/// How a bind came to run, for the counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Way {
    /// Time spent waiting for other threads, if it had to.
    pub(crate) waited: Option<std::time::Duration>,
    /// Another thread stands in the same block, half way through it.
    pub(crate) crossed: bool,
}

fn this_thread() -> Thread {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    thread_local! {
        static ME: Thread = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    ME.with(|me| *me)
}

impl BlockLocks {
    pub(crate) const fn new() -> Self {
        BlockLocks { table: Mutex::new((Table::new(), 0)), left: Condvar::new(), unfinished: AtomicU64::new(0) }
    }

    fn table(&self) -> MutexGuard<'_, (Table, u32)> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sleep<'a>(&self, mut table: MutexGuard<'a, (Table, u32)>) -> MutexGuard<'a, (Table, u32)> {
        table.1 += 1;
        let mut table = self.left.wait(table).unwrap_or_else(PoisonError::into_inner);
        table.1 -= 1;
        table
    }

    /// Whether a thread is still to write the rest of `slot`'s table although
    /// the block's byte is set. Ask after reading the byte, with Acquire.
    pub(crate) fn unfinished(&self, slot: usize) -> bool {
        self.unfinished.load(Ordering::Acquire) & 1 << slot != 0
    }

    /// Runs `bind`, the bind of `slot`'s block, once no other thread writes
    /// that block's table, after `told` was called with how it came to run. When
    /// this returns from a thread's outermost bind, every table the thread
    /// bound is whole and nobody writes it.
    pub(crate) fn hold<R>(&self, slot: usize, told: impl FnOnce(Way), bind: impl FnOnce() -> R) -> R {
        let me = this_thread();
        let mut table = self.table();
        let mut began = None;
        let ask = loop {
            match table.0.ask(me, slot) {
                Ask::Wait => {
                    began.get_or_insert_with(std::time::Instant::now);
                    table = self.sleep(table);
                }
                go => break go,
            }
        };
        let crossed = !table.0.finished(1 << slot);
        // Release, ahead of the bind, which sets the block's byte.
        self.unfinished.store(table.0.unfinished, Ordering::Release);
        drop(table);
        let _open = (ask == Ask::Go).then(|| Open { locks: self, me, slot });
        told(Way { waited: began.map(|b| b.elapsed()), crossed });
        bind()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::mpsc::channel;

    /// A bind of a block whose setter makes the binds behind it.
    #[derive(Clone, Debug)]
    struct Bind(usize, Vec<Bind>);

    #[derive(Clone, Copy, Debug)]
    enum Step {
        /// Binds the block; the step named ends the bind.
        Enter(usize, usize),
        Leave(usize),
    }

    fn steps(binds: &[Bind], out: &mut Vec<Step>) {
        for Bind(block, inner) in binds {
            let at = out.len();
            out.push(Step::Enter(*block, 0));
            steps(inner, out);
            out[at] = Step::Enter(*block, out.len());
            out.push(Step::Leave(*block));
        }
    }

    /// One open bind of a thread.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct Setter {
        block: usize,
        /// It found the byte clear: it writes the table until it ends.
        writes: bool,
        /// It is in the table of locks.
        taken: bool,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
    struct Runner {
        at: usize,
        setters: Vec<Setter>,
        /// It was told to wait, and does not look at the byte again.
        waits: bool,
        /// What it bound since its outermost bind began.
        bound: Slots,
        /// The outermost bind's end is held up for these.
        owes: Slots,
    }

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct World {
        table: Table,
        runners: Vec<Runner>,
        written: Slots,
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Seen {
        /// Two threads were free to write one block's table at a time.
        met: bool,
        /// A thread went on to record from a table that another was still to
        /// write to.
        torn: bool,
        /// No thread could go on, and not all were done.
        stuck: bool,
        /// A block was bound while another thread stood in it.
        crossed: bool,
        nested_waits: bool,
    }

    /// The rules the threads follow, to take one out at a time.
    #[derive(Clone, Copy)]
    struct Rules {
        /// A bind inside another asks.
        inner_asks: bool,
        ask: fn(&mut Table, Thread, usize) -> Ask,
        /// A block's byte is not trusted while the block is unfinished.
        looks: bool,
        /// The outermost bind ends only once what it bound is finished.
        settles: bool,
    }
    const RULES: Rules = Rules { inner_asks: true, ask: Table::ask, looks: true, settles: true };

    /// Every order in which the threads' steps can run.
    fn explore(threads: &[Vec<Bind>], rules: Rules) -> Seen {
        let threads: Vec<Vec<Step>> = threads
            .iter()
            .map(|binds| {
                let mut out = Vec::new();
                steps(binds, &mut out);
                out
            })
            .collect();
        let first = World { table: Table::new(), runners: vec![Runner::default(); threads.len()], written: 0 };
        let mut seen = Seen::default();
        let mut known = HashSet::from([first.clone()]);
        let mut left = vec![first];
        while let Some(world) = left.pop() {
            // Of the threads half way through a block, one may be free to go on.
            for block in 0..SLOTS {
                let free = |r: &&Runner| !r.waits && r.setters.iter().any(|s| s.writes && s.block == block);
                seen.met |= world.runners.iter().filter(free).count() > 1;
            }
            seen.crossed |= world.table.unfinished != 0;
            let mut moved = false;
            for (t, steps) in threads.iter().enumerate() {
                let mut w = world.clone();
                run(&mut w, t, steps, rules, &mut seen);
                // A step that changes nothing is a thread that sleeps on.
                if w != world {
                    moved = true;
                    if known.insert(w.clone()) {
                        left.push(w);
                    }
                }
            }
            let done = world.runners.iter().zip(&threads).all(|(r, steps)| r.at == steps.len() && r.owes == 0);
            if done {
                assert_eq!(world.table, Table::new(), "a thread was left inside");
            }
            seen.stuck |= !moved && !done;
        }
        seen
    }

    /// The next step of thread `t`, if it can make one.
    fn run(w: &mut World, t: usize, steps: &[Step], rules: Rules, seen: &mut Seen) {
        let me = t as Thread + 1;
        // Whether another thread is still to write to one of `blocks`.
        let half_done = |w: &World, blocks: Slots| {
            w.runners.iter().enumerate().any(|(other, r)| {
                other != t && r.setters.iter().any(|s| s.writes && blocks & 1 << s.block != 0)
            })
        };
        if w.runners[t].owes != 0 {
            if w.table.finished(w.runners[t].owes) {
                w.runners[t].owes = 0;
                seen.torn |= half_done(w, w.runners[t].bound);
            }
            return;
        }
        let Some(&step) = steps.get(w.runners[t].at) else { return };
        let outermost = w.runners[t].setters.is_empty();
        match step {
            Step::Enter(block, end) => {
                let bit: Slots = 1 << block;
                if outermost {
                    w.runners[t].bound = 0;
                }
                w.runners[t].bound |= bit;
                let trusted = w.written & bit != 0 && !(rules.looks && !w.table.finished(bit));
                if trusted && !w.runners[t].waits {
                    // The address alone, no lock.
                    seen.torn |= half_done(w, bit);
                    w.runners[t].at = end + 1;
                    return;
                }
                let ask = if outermost || rules.inner_asks { (rules.ask)(&mut w.table, me, block) } else { Ask::Held };
                w.runners[t].waits = ask == Ask::Wait;
                if ask == Ask::Wait {
                    seen.nested_waits |= !outermost;
                    return;
                }
                let writes = w.written & bit == 0;
                w.runners[t].setters.push(Setter { block, writes, taken: ask == Ask::Go });
                w.runners[t].at = if writes { w.runners[t].at + 1 } else { end };
            }
            Step::Leave(block) => {
                let setter = w.runners[t].setters.pop().unwrap();
                assert_eq!(setter.block, block);
                if setter.writes {
                    w.written |= 1 << block;
                }
                w.runners[t].at += 1;
                let owes = if setter.taken { w.table.leave(me, block).unwrap_or(0) } else { 0 };
                if w.runners[t].setters.is_empty() {
                    if rules.settles && owes != 0 {
                        w.runners[t].owes = owes;
                    } else {
                        seen.torn |= half_done(w, w.runners[t].bound);
                    }
                }
            }
        }
    }

    fn bind(block: usize, inner: &[Bind]) -> Bind {
        Bind(block, inner.to_vec())
    }

    /// Two and three threads, each inside the block that the next one binds.
    fn rings() -> [Vec<Vec<Bind>>; 4] {
        [
            vec![vec![bind(1, &[bind(2, &[])])], vec![bind(2, &[bind(1, &[])])]],
            vec![
                vec![bind(1, &[bind(2, &[])])],
                vec![bind(2, &[bind(3, &[])])],
                vec![bind(3, &[bind(1, &[])])],
            ],
            // With a thread that binds both one after the other.
            vec![
                vec![bind(1, &[bind(2, &[])])],
                vec![bind(2, &[bind(1, &[])])],
                vec![bind(1, &[]), bind(2, &[])],
            ],
            // A block whose setter comes back to it through the other.
            vec![vec![bind(1, &[bind(2, &[bind(1, &[])])])], vec![bind(2, &[bind(1, &[]), bind(3, &[])])]],
        ]
    }

    #[test]
    fn a_nested_bind_keeps_a_direct_bind_of_the_inner_block_out() {
        let threads = [vec![bind(1, &[bind(2, &[])])], vec![bind(2, &[])]];
        assert_eq!(explore(&threads, RULES), Seen { nested_waits: true, ..Seen::default() });
        // The search does find the fault where nested binds take no lock.
        assert!(explore(&threads, Rules { inner_asks: false, ..RULES }).met);
    }

    #[test]
    fn no_order_of_nested_binds_meets_or_stands_still() {
        let nested = |a, b, c| bind(a, &[bind(b, &[bind(c, &[])])]);
        for (threads, nested_waits) in [
            (vec![vec![bind(1, &[]), bind(2, &[])], vec![bind(2, &[]), bind(1, &[])], vec![bind(1, &[])]], false),
            (vec![vec![nested(1, 2, 3)], vec![bind(2, &[bind(3, &[])])], vec![bind(3, &[]), bind(1, &[])]], true),
            // One block's setter binds two others.
            (vec![vec![bind(1, &[bind(2, &[]), bind(3, &[])])], vec![bind(3, &[]), bind(2, &[])]], true),
        ] {
            let seen = explore(&threads, RULES);
            assert!(!seen.met && !seen.torn && !seen.stuck, "{seen:?}");
            assert_eq!(seen.nested_waits, nested_waits);
        }
    }

    #[test]
    fn threads_inside_each_others_blocks_neither_meet_nor_stand_still() {
        for threads in rings() {
            let seen = explore(&threads, RULES);
            assert_eq!(seen, Seen { crossed: true, nested_waits: true, ..Seen::default() }, "{threads:?}");
        }
    }

    /// The search does find each fault that a rule is there for.
    #[test]
    fn every_rule_for_threads_inside_each_others_blocks_is_needed() {
        let any = |rules: Rules, fault: fn(&Seen) -> bool| rings().iter().any(|threads| fault(&explore(threads, rules)));
        assert!(any(Rules { inner_asks: false, ..RULES }, |s| s.met));
        assert!(any(Rules { looks: false, ..RULES }, |s| s.torn));
        assert!(any(Rules { settles: false, ..RULES }, |s| s.torn));
        // An inner bind that waits for its block alone.
        let for_the_block: fn(&mut Table, Thread, usize) -> Ask = |table, me, slot| {
            let bit = 1 << slot;
            if table.inside.iter().any(|i| i.thread != me && i.open & bit != 0) {
                return Ask::Wait;
            }
            match table.inside.iter_mut().find(|i| i.thread == me) {
                Some(i) if i.open & bit != 0 => return Ask::Held,
                Some(i) => i.open |= bit,
                None => table.inside.push(Inside { thread: me, open: bit, stands: false, owes: 0 }),
            }
            Ask::Go
        };
        assert!(any(Rules { ask: for_the_block, ..RULES }, |s| s.stuck));
    }

    #[test]
    fn a_block_held_already_is_not_asked_for_again() {
        let mut table = Table::new();
        assert_eq!(table.ask(1, 5), Ask::Go);
        assert_eq!(table.ask(1, 5), Ask::Held);
        assert_eq!(table.ask(2, 5), Ask::Wait);
        assert_eq!(table.ask(2, 6), Ask::Go);
        assert_eq!((table.leave(1, 5), table.leave(2, 6)), (Some(0), Some(0)));
        assert_eq!(table, Table::new());
        assert_eq!(slot_of(61, 62), 61);
        assert_eq!((slot_of(62, 62), slot_of(usize::MAX, 62)), (62, 62));
    }

    /// Only so that a broken lock fails a test instead of hanging it.
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(60);

    /// Until `n` threads sleep on `locks`.
    fn asleep(locks: &BlockLocks, n: u32) {
        let until = std::time::Instant::now() + LONGEST;
        while locks.table().1 < n {
            assert!(std::time::Instant::now() < until, "{n} threads never slept");
            std::thread::yield_now();
        }
    }

    /// The locks with real threads: another block is free while one is
    /// held, the same block is not.
    #[test]
    fn a_block_is_held_from_other_threads_and_other_blocks_are_not() {
        static LOCKS: BlockLocks = BlockLocks::new();
        let (inside, in_it) = channel();
        let (go, gone) = channel::<()>();
        let holder = std::thread::spawn(move || {
            LOCKS.hold(1, |_| {}, || {
                // Block 1 again, inside itself: no wait for itself.
                LOCKS.hold(1, |way| assert_eq!(way, Way::default()), || {});
                inside.send(()).unwrap();
                let _ = gone.recv();
            })
        });
        in_it.recv_timeout(LONGEST).unwrap();
        // Another block: at once, with the first still held.
        LOCKS.hold(3, |way| assert_eq!(way, Way::default()), || {});
        let (done, finished) = channel();
        let waiter = std::thread::spawn(move || {
            LOCKS.hold(1, |way| assert!(way.waited.is_some() && !way.crossed), || done.send(()).unwrap());
        });
        asleep(&LOCKS, 1);
        assert!(finished.try_recv().is_err(), "a held block was bound by another thread");
        drop(go);
        finished.recv_timeout(LONGEST).unwrap();
        holder.join().unwrap();
        waiter.join().unwrap();
        assert_eq!(*LOCKS.table(), (Table::new(), 0));
    }

    /// Two real threads, each inside the block the other binds next.
    #[test]
    fn two_threads_inside_each_others_blocks_go_on_one_after_the_other() {
        static LOCKS: BlockLocks = BlockLocks::new();
        let (done, finished) = channel();
        let both = std::sync::Arc::new(std::sync::Barrier::new(2));
        let threads = [(1, 2), (2, 1)].map(|(outer, inner)| {
            let (done, both) = (done.clone(), both.clone());
            std::thread::spawn(move || {
                let crossed = std::cell::Cell::new(false);
                LOCKS.hold(outer, |_| {}, || {
                    both.wait();
                    LOCKS.hold(inner, |way| crossed.set(way.crossed), || {
                        // The other one stands in this block.
                        assert_eq!(LOCKS.unfinished(inner), crossed.get());
                    });
                });
                assert!(!LOCKS.unfinished(outer) && !LOCKS.unfinished(inner), "a table was still to be written to");
                done.send(crossed.get()).unwrap();
            })
        });
        let crossed = [(); 2].map(|()| finished.recv_timeout(LONGEST).expect("the two stand still"));
        // The first to go on found the other's block half done; the second did not.
        assert_eq!(crossed.iter().filter(|c| **c).count(), 1);
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(*LOCKS.table(), (Table::new(), 0));
    }
}
