//! Group barriers of a compute program that order nothing, left out (`LARP_W32_BARRIER_OPT`,
//! [`crate::emit::w32_barrier_opt`]).
//!
//! A console wave of 64 lanes run as two host waves of 32 meets at a barrier wherever its
//! halves share group memory, beside the title's own barriers. The pass looks at one block at
//! a time, so every thread that runs one of its barriers runs all of them in the same order,
//! and it takes a barrier out in three cases:
//!
//! - covered: nothing it could order stands between it and the barrier before or after it in
//!   the block, and that one waits and fences for at least as much;
//! - between reads: from the barrier before it to the one after it (or to the program's end)
//!   there is no other access than reads of group memory, so joining the two stretches puts no
//!   write beside a read. The barrier before it must fence for at least as much, since what
//!   lies above that one is not looked at;
//! - at the end: after it the program reads and writes nothing more. Only for a barrier that
//!   fences group memory alone: one that fences written views may be there for other groups.
//!
//! An atomic, a write, a read of memory a view may write, and every call with an effect not
//! known here keep the barriers on both sides. Reads of the host's own tables do not count
//! ([`Module::mesh_access`]).

use super::*;

/// The mode bits of `dx.op.barrier`: the group waits, and group memory is fenced.
const WAIT: u32 = 1;
const GROUP_FENCE: u32 = 8;

/// What a stretch between two barriers does to memory, as bits.
const GROUP_READ: u32 = 1;
const OTHER: u32 = 2;

#[derive(Clone, Copy)]
struct Meeting {
    /// Its place in the block's body, and its mode.
    at: usize,
    mode: u32,
    /// What the block does between it and the next barrier kept (or the block's end).
    after: u32,
}

impl Module {
    /// Takes the barriers described above out; whether there was one.
    pub(in crate::emit) fn drop_idle_meetings(&mut self) -> bool {
        let Some(&barrier) = self.func_ids.get("dx.op.barrier") else {
            return false;
        };
        let effects = self.effects();
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let ends = matches!(self.blocks[b].term, Some(Term::Ret));
            let mut found = Vec::new();
            // what stands before the block's first barrier: unknown, it goes on above the block
            let mut stretch = OTHER;
            for (at, &id) in self.blocks[b].body.iter().enumerate() {
                match self.barrier_mode(id, barrier) {
                    Some(mode) => {
                        found.push(Meeting { at, mode, after: 0 });
                        stretch = 0;
                    }
                    None => stretch |= self.meeting_access(id, &effects),
                }
                if let Some(last) = found.last_mut() {
                    last.after = stretch;
                }
            }
            let kept = kept_meetings(&found, ends);
            if kept.len() == found.len() {
                continue;
            }
            let mut gone = found.iter().map(|m| m.at).filter(|at| !kept.contains(at)).peekable();
            let mut at = 0;
            self.blocks[b].body.retain(|_| {
                let drop = gone.next_if_eq(&at).is_some();
                at += 1;
                !drop
            });
            changed = true;
        }
        if changed {
            self.drop_unused_functions();
        }
        changed
    }

    /// The mode of a `dx.op.barrier` call; a mode that is no constant counts as every bit.
    fn barrier_mode(&self, id: u32, barrier: u32) -> Option<u32> {
        match &self.insts[id as usize].op {
            Op::Call(f, args) if *f == barrier => {
                Some(args.get(1).and_then(|&mode| self.int_k(mode)).map_or(u32::MAX, |(_, mode)| mode as u32))
            }
            _ => None,
        }
    }

    fn meeting_access(&self, id: u32, effects: &[Effect]) -> u32 {
        if self.mesh_access(id, effects) == 0 {
            return 0;
        }
        match &self.insts[id as usize].op {
            Op::Load(p) if self.is_tgsm(*p) => GROUP_READ,
            _ => OTHER,
        }
    }
}

/// The places of the barriers of `found` (one block's, in order) that stay. `ends`: the program
/// ends with the block.
fn kept_meetings(found: &[Meeting], ends: bool) -> Vec<usize> {
    const BOTH: u32 = WAIT | GROUP_FENCE;
    let within = |inner: u32, outer: u32| inner & !outer == 0;
    let mut kept: Vec<Meeting> = Vec::with_capacity(found.len());
    for (n, &m) in found.iter().enumerate() {
        let next = found.get(n + 1);
        if let Some(before) = kept.last_mut() {
            let covered = before.after == 0 && within(m.mode, before.mode);
            let bounded = next.map_or(ends, |next| within(BOTH, next.mode));
            let between_reads = bounded
                && (before.after | m.after) & OTHER == 0
                && within(BOTH, before.mode)
                && within(m.mode, before.mode);
            if covered || between_reads {
                before.after |= m.after;
                continue;
            }
        }
        let covered = m.after == 0 && next.is_some_and(|next| within(m.mode, next.mode));
        let at_the_end = m.after == 0 && next.is_none() && ends && within(m.mode, BOTH);
        if covered || at_the_end {
            // (what lies before it stands before the next one now)
            continue;
        }
        kept.push(m);
    }
    kept.iter().map(|m| m.at).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    /// What a block of a test program holds, in order.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Do {
        Meet(u32),
        Read,
        Write,
        Atomic,
        ViewWrite,
        Sum,
    }
    use Do::*;

    /// The barriers' modes left of `blocks`, the program's blocks one after another (each
    /// ends in a jump to the next, the last one ends the program), per block.
    fn left(blocks: &[&[Do]]) -> Vec<Vec<u32>> {
        let mut s = Shader::new(false);
        s.lds_dwords = 16;
        let lds = s.lds();
        let mut b = s.entry;
        for (n, does) in blocks.iter().enumerate() {
            for (k, what) in does.iter().enumerate() {
                let index = s.m.i32(k as u32 % 16);
                match *what {
                    Meet(mode) => {
                        let mode = s.m.i32(mode);
                        s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
                    }
                    Read => {
                        let ptr = s.m.element(b, lds, index);
                        s.m.load(b, ptr);
                    }
                    Write => {
                        let ptr = s.m.element(b, lds, index);
                        s.m.store(b, ptr, index);
                    }
                    Atomic => {
                        let ptr = s.m.element(b, lds, index);
                        s.m.atomic(b, crate::emit::bitcode::Rmw::Add, ptr, index);
                    }
                    ViewWrite => {
                        let h = s.root_uav_handle(0);
                        let (undef, mask, align) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
                        let args = [h, index, undef, index, undef, undef, undef, mask, align];
                        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &args);
                    }
                    Sum => {
                        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadOnly, s.t.i32, 111, &[]);
                        s.m.bin(b, Bin::Add, lane, index);
                    }
                }
            }
            if n + 1 < blocks.len() {
                let next = s.m.new_block();
                s.m.terminate(b, Term::Br(next));
                b = next;
            }
        }
        s.m.terminate(b, Term::Ret);
        let barrier = s.m.func_ids.get("dx.op.barrier").copied();
        let before: Vec<Vec<u32>> = s.m.blocks.iter().map(|b| b.body.clone()).collect();
        let modes = |m: &Module| -> Vec<Vec<u32>> {
            let of = |b: &crate::emit::bitcode::Block| {
                b.body.iter().filter_map(|&i| barrier.and_then(|f| m.barrier_mode(i, f))).collect()
            };
            m.blocks.iter().map(of).collect()
        };
        let had = modes(&s.m);
        let changed = s.m.drop_idle_meetings();
        // Nothing but barriers goes, and what stays keeps its order.
        for (was, now) in before.iter().zip(&s.m.blocks) {
            let mut now = now.body.iter().peekable();
            for i in was {
                if now.next_if_eq(&i).is_none() {
                    assert!(matches!(s.m.insts[*i as usize].op, Op::Call(..)), "{blocks:?}");
                }
            }
            assert!(now.next().is_none(), "{blocks:?}: nothing new");
        }
        let has = !had.iter().all(Vec::is_empty);
        // (the function's number moves once the declarations no call names are gone)
        let now = match s.m.func_ids.get("dx.op.barrier").copied() {
            Some(f) if has => s
                .m
                .blocks
                .iter()
                .map(|b| b.body.iter().filter_map(|&i| s.m.barrier_mode(i, f)).collect())
                .collect(),
            _ => vec![Vec::new(); s.m.blocks.len()],
        };
        assert_eq!(changed, now != had, "{blocks:?}");
        now
    }

    fn one(does: &[Do]) -> Vec<u32> {
        left(&[does]).remove(0)
    }

    #[test]
    fn a_barrier_its_neighbour_covers_goes() {
        assert_eq!(one(&[Write, Meet(9), Meet(9), Read]), [9]);
        assert_eq!(one(&[Write, Meet(9), Sum, Meet(9), Read]), [9]);
        // The one that fences more stays, on either side.
        assert_eq!(one(&[Write, Meet(9), Meet(11), Read]), [11]);
        assert_eq!(one(&[Write, Meet(11), Meet(9), Read]), [11]);
        assert_eq!(one(&[Write, Meet(9), Meet(9), Meet(9), Read]), [9]);
        // Neither covers the other, or an access stands between them.
        assert_eq!(one(&[Write, Meet(9), Meet(2), Read]), [9, 2]);
        for between in [Write, Atomic, ViewWrite] {
            assert_eq!(one(&[Write, Meet(9), between, Meet(9), Read]), [9, 9], "{between:?}");
        }
    }

    #[test]
    fn a_barrier_between_reads_goes_only_where_no_write_can_reach_them() {
        assert_eq!(one(&[Write, Meet(9), Read, Meet(9), Read, Meet(9), Write]), [9, 9]);
        assert_eq!(one(&[Write, Meet(9), Read, Meet(9), Read]), [9]);
        assert_eq!(one(&[Write, Meet(9), Read, Meet(9), Read, Meet(9), Read, Meet(9), Atomic]), [9, 9]);
        for other in [Write, Atomic, ViewWrite] {
            assert_eq!(one(&[Write, Meet(9), Read, Meet(9), other, Meet(9), Read]), [9, 9, 9], "{other:?}");
            assert_eq!(one(&[Write, Meet(9), other, Meet(9), Read, Meet(9), Write]), [9, 9, 9], "{other:?}");
            assert_eq!(one(&[Write, Meet(9), Read, Meet(9), Read, other]), [9, 9], "{other:?}");
        }
        // The first of the block has reads or writes above it that are not looked at.
        assert_eq!(one(&[Read, Meet(9), Read, Meet(9), Write]), [9, 9]);
        // It fences written views and the one before it does not.
        assert_eq!(one(&[Write, Meet(9), Read, Meet(11), Read, Meet(9), Write]), [9, 11, 9]);
        // One that does not wait bounds nothing.
        assert_eq!(one(&[Write, Meet(8), Read, Meet(8), Read, Meet(9), Write]), [8, 8, 9]);
        assert_eq!(one(&[Write, Meet(9), Read, Meet(9), Read, Meet(8), Write]), [9, 9, 8]);
    }

    #[test]
    fn a_barrier_after_the_last_access_goes_unless_it_fences_views() {
        assert_eq!(one(&[Write, Meet(9), Sum]), []);
        assert_eq!(one(&[Write, Meet(11)]), [11]);
        assert_eq!(one(&[Write, Meet(2)]), [2]);
        assert_eq!(one(&[Write, Meet(9), ViewWrite]), [9]);
        assert_eq!(one(&[Write, Meet(9), Read]), [9]);
    }

    #[test]
    fn no_barrier_goes_on_account_of_another_block() {
        assert_eq!(left(&[&[Write, Meet(9)], &[Meet(9), Read]]), [[9], [9]]);
        assert_eq!(left(&[&[Write, Meet(9), Read, Meet(9), Read], &[Write]]), [vec![9, 9], vec![]]);
        assert_eq!(left(&[&[Write, Meet(9)], &[Sum]]), [vec![9], vec![]]);
    }
}
