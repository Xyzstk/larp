//! What every lane of a console wave holds alike, and where the whole wave stands together.
//!
//! A console wave64 compute program run as two host waves of 32 is exact only if the two
//! halves agree on everything the console has once per wave: its scalar registers, and the way
//! it goes at every branch it takes as one. The halves can only give each other values where
//! both stand (a group barrier must be reached by every thread), so the lowering has to know
//!
//! - which blocks every lane of the console wave runs together ([`Alike::all`]): no branch at
//!   which lanes may part lies between the entry and the block;
//! - which values are the same in every lane of the console wave ([`Alike::holds`]): a scalar
//!   made of such values, a VGPR written lane by lane from them, a load at such an address, a
//!   join of them where the lanes arrive together, a value the halves exchange. The compiler
//!   keeps wave-uniform data in VGPRs and fetches it with `v_readfirstlane`; of such a value
//!   each lane's own copy is the first lane's, and nothing needs exchanging.
//!
//! The two depend on each other (a branch on values alike in every lane is taken by the whole
//! wave; a join is alike only where the lanes arrive together), so they are found together as
//! the greatest fixed point: everything is taken to be alike and the wave to stay together,
//! and whatever a rule does not carry is struck until nothing changes. That is sound because
//! each rule only relies on what happened earlier in the wave's run: the first instruction to
//! make two lanes differ, or the first branch at which lanes part, would have to be one whose
//! rule holds, with everything before it alike.
//!
//! Scalars count too. Structurisation gives every lane its own copy of the scalar registers,
//! and trusts a branch on SCC to go one way for the whole wave. That is not so for a scalar
//! joined behind a branch lanes take differently, or carried out of a loop lanes leave at
//! different rounds, or taken from one host wave only (a wave OR that steers a loop over own
//! bits): a branch on such a scalar counts as one at which lanes may part, so no barrier is
//! put behind it.
//!
//! Only used for the programs `by_hash` names (`by_hash::ALIKE`), or generally when
//! `LARP_SHADER_STRUCT_LIFT=1` supplies an [`super::lower::AlikeLift`] context.

use std::collections::{HashMap, HashSet};

use super::wave::{self, Shape};
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// A natural loop: its blocks, and its blocks that end in a branch with a way out.
struct Loop {
    header: usize,
    blocks: Vec<bool>,
    exits: Vec<usize>,
}

pub(super) struct Alike {
    /// Values (scalars, SCC, VGPR dwords) alike in every lane of the console wave where they
    /// are written.
    same: HashSet<Value>,
    /// Block writing each value (none: a program input).
    def: HashMap<Value, usize>,
    loops: Vec<Loop>,
    /// Per block: the loops it lies in.
    inside: Vec<Vec<usize>>,
    /// Per loop: every branch out of it is taken by the whole wave.
    left_together: Vec<bool>,
    /// Per block closed by a branch: the whole wave goes one way.
    pub together: Vec<bool>,
    /// Per branch block: the blocks only reached one way from it (its region).
    regions: Vec<(usize, Vec<bool>)>,
    /// Per block: every lane of the console wave that has not ended runs it together.
    pub all: Vec<bool>,
    /// The `v_readfirstlane` results that are the lane's own value (`find`'s `own_reads`).
    own: Vec<Value>,
    /// Found with a [`super::lower::AlikeLift`] context (`LARP_SHADER_STRUCT_LIFT=1`). Without
    /// one every rule is the one the programs of `by_hash::ALIKE` were listed with.
    lifted: bool,
}

impl Alike {
    /// Whether `v` is the same in every lane of the console wave that reads it in block `at`.
    pub(super) fn holds(&self, v: Value, at: usize) -> bool {
        self.same.contains(&v) && self.one_round(v, at)
    }

    /// Whether the lanes in block `at` all hold `v` from the same round of every loop around
    /// its writer: `at` is in the loop, or the wave leaves the loop together.
    fn one_round(&self, v: Value, at: usize) -> bool {
        match self.def.get(&v) {
            None => true,
            Some(&d) => self.inside[d].iter().all(|&l| self.loops[l].blocks[at] || self.left_together[l]),
        }
    }

    /// The branches on lane masks (by block) to take by the whole wave next: those at which
    /// lanes may part whose regions hold a block of `needs`, and those whose regions hold a
    /// place where a scalar that such a region's branch goes by is made ([`Alike::makers`]).
    ///
    /// A branch on a scalar the lanes do not hold alike is not one the halves can vote on. It
    /// may only be so because the wave does not stand together where the scalar is made (a
    /// first-lane read behind a branch on a lane mask, a wave OR that steers the loop the
    /// branch closes): the branches on lane masks around those places are taken by the wave
    /// first, and the branch is looked at again.
    pub(super) fn branches_around(
        &self,
        p: &Program,
        st: &Structured,
        needs: &[usize],
    ) -> Option<Vec<usize>> {
        let wave_any = |d: usize| st.wave_any.get(d).copied().flatten().is_some();
        let mut out = Vec::new();
        let mut made = vec![false; p.blocks.len()];
        let mut seen = HashSet::new();
        for (d, region) in &self.regions {
            if self.together[*d]
                || !needs
                    .iter()
                    .any(|&b| region.get(b).copied().unwrap_or(false))
            {
                continue;
            }
            if wave_any(*d) {
                out.push(*d);
            } else if let LaneExit::Branch { when, .. } = st.exits[*d] {
                for atom in st.bools.support(when) {
                    if let Atom::Uniform(v) | Atom::Lane(v) = atom
                        && !self.holds(v, *d)
                    {
                        self.makers(p, st, v, &mut made, &mut seen);
                    }
                }
            }
        }
        for (d, region) in &self.regions {
            if !self.together[*d]
                && wave_any(*d)
                && !out.contains(d)
                && region.iter().zip(&made).any(|(&inside, &m)| inside && m)
            {
                out.push(*d);
            }
        }
        Some(out)
    }

    /// Marks in `made` the blocks not every lane runs where the wave would have to stand
    /// together for `v` to be alike, by the rules [`find`] judges values with: a value a
    /// whole-wave section leaves by its shape (a reduction over the wave: the section's
    /// block), any other by [`rule`]: a first-lane or lane read (the halves give it where both
    /// stand), a mask operation whose SCC or number is read as data, the writer of a lane mask
    /// a ballot reads, and the blocks a join is reached from. Through the values not alike that
    /// `v` is made of: operands, not EXEC (it only masks); for a lane mask as an operand, the
    /// lane bits it stands for. What `rule` takes as alike nowhere ([`alike_nowhere`], and a
    /// lane's own first-lane read: a waterfall loop's) marks nothing and is not followed.
    fn makers(
        &self,
        p: &Program,
        st: &Structured,
        v: Value,
        made: &mut [bool],
        seen: &mut HashSet<Value>,
    ) {
        let is_mask = |x: Value| st.masks.contains_key(&x) || st.highs.contains_key(&x);
        let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let mut mark = |b: usize| {
            if !self.all[b] {
                made[b] = true;
            }
        };
        let mut sections: HashMap<usize, HashMap<usize, wave::Section>> = HashMap::new();
        let mut work = vec![v];
        while let Some(v) = work.pop() {
            // (a value once: SSA values have one writer, and a loop's joins lead back to
            // values already followed)
            if !seen.insert(v) {
                continue;
            }
            let Some(&d) = self.def.get(&v) else { continue };
            let block = &p.blocks[d];
            if let Some(phi) = block.phis.iter().find(|ph| ph.value == v) {
                for (&q, &arg) in block.preds.iter().zip(&phi.args) {
                    mark(q);
                    if !self.holds(arg, q) {
                        work.push(arg);
                    }
                }
                continue;
            }
            let Some(i) = block
                .insts
                .iter()
                .position(|i| i.writes.iter().any(|w| w.1 == v))
            else {
                continue;
            };
            let inst = &block.insts[i];
            let mut from = Vec::new();
            // inside a whole-wave section: by what the simulation found the value to be, as
            // `find` judges it (before any rule)
            let in_block = sections.entry(d).or_insert_with(|| wave::sections(p, d));
            if let Some((_, sec)) = in_block.iter().find(|(s, sec)| i > **s && i < sec.end) {
                match sec.shapes.get(&v) {
                    Some(&Shape::Value(x)) => from.push(x),
                    // a reduction over the wave: the halves exchange it where both stand
                    Some(Shape::Active(..) | Shape::ActiveF64(..)) => mark(d),
                    // a constant is alike, any other shape alike nowhere
                    _ => {}
                }
                work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
                continue;
            }
            if alike_nowhere(inst, self.lifted) {
                continue;
            }
            match (&inst.fields, inst.name()) {
                (Fields::Valu(_), "v_readfirstlane_b32") => {
                    if !self.own.contains(&v) {
                        mark(d);
                    }
                    continue;
                }
                (Fields::Valu(_), "v_readlane_b32") => {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _)
                    if inst
                        .writes
                        .iter()
                        .any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r))) =>
                {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _) if super::lower::reads_mask_as_data(st, inst) => {
                    for &(r, x) in &inst.reads {
                        if exec(r) || is_mask(x) {
                            let lo = st.highs.get(&x).copied().unwrap_or(x);
                            if let Some(&w) = self.def.get(&lo) {
                                mark(w);
                            }
                        } else {
                            from.push(x);
                        }
                    }
                }
                _ => {
                    for &(r, x) in inst.reads.iter().filter(|r| !exec(r.0)) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        match st.masks.get(&lo) {
                            Some(&m) if matches!(r, Reg::S(_)) && is_mask(x) => {
                                from.extend(st.bools.support(m).into_iter().filter_map(
                                    |a| match a {
                                        Atom::Uniform(u) | Atom::Lane(u) => Some(u),
                                        _ => None,
                                    },
                                ));
                            }
                            _ => from.push(x),
                        }
                    }
                }
            }
            work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
        }
    }
}

thread_local! {
    #[cfg(test)]
    pub(super) static FIND_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The analysis of `p` as `st` structures it. `own_reads`: `v_readfirstlane` results that are
/// the lane's own value by another rule (a waterfall loop's descriptor dwords), which differ
/// from lane to lane. `lift`: strict stage- and resource-aware uniformity context when enabled
/// generally under `LARP_SHADER_STRUCT_LIFT=1` (`None` preserves legacy `by_hash::ALIKE` rules).
/// `None` with an indirect exit.
pub(super) fn find(
    p: &Program,
    st: &Structured,
    own_reads: &[Value],
    lift: Option<&super::lower::AlikeLift<'_>>,
) -> Option<Alike> {
    #[cfg(test)]
    FIND_HITS.set(FIND_HITS.get() + 1);
    let n = p.blocks.len();
    let regions = super::lower::branch_regions(st, true)?;
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            break true;
        }
        let d = idom.get(b).copied().unwrap_or(usize::MAX);
        if d == b || d == usize::MAX {
            break false;
        }
        b = d;
    };
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let reached = |b: usize| index[b] != usize::MAX;
    // ---- loops ----
    let mut loops: Vec<Loop> = Vec::new();
    for &h in &order {
        let mut work: Vec<usize> = p.blocks[h].preds.iter().copied().filter(|&q| reached(q) && dominates(h, q)).collect();
        if work.is_empty() {
            continue;
        }
        let mut blocks = vec![false; n];
        blocks[h] = true;
        while let Some(b) = work.pop() {
            if !blocks[b] {
                blocks[b] = true;
                work.extend(p.blocks[b].preds.iter().copied().filter(|&q| reached(q)));
            }
        }
        let exits = (0..n)
            .filter(|&b| blocks[b] && matches!(st.exits[b], LaneExit::Branch { .. }) && succ(b).iter().any(|&t| !blocks[t]))
            .collect();
        loops.push(Loop { header: h, blocks, exits });
    }
    let inside: Vec<Vec<usize>> = (0..n).map(|b| (0..loops.len()).filter(|&l| loops[l].blocks[b]).collect()).collect();
    // ---- the blocks between a join and its dominator ----
    // (from the dominator on without passing the join, and from which the join is reached
    // without passing the dominator: where the lanes arriving at the join may have parted)
    let between = |b: usize| -> Vec<usize> {
        let d = idom[b];
        if d == usize::MAX || d == b {
            return Vec::new();
        }
        let mut fwd = vec![false; n];
        let mut work = vec![d];
        while let Some(x) = work.pop() {
            if fwd[x] || x == b {
                continue;
            }
            fwd[x] = true;
            work.extend(succ(x));
        }
        let mut back = vec![false; n];
        let mut work: Vec<usize> = p.blocks[b].preds.clone();
        while let Some(x) = work.pop() {
            if back[x] || !reached(x) {
                continue;
            }
            back[x] = true;
            if x != d {
                work.extend(p.blocks[x].preds.iter().copied());
            }
        }
        (0..n).filter(|&x| fwd[x] && back[x]).collect()
    };
    let joins: HashMap<usize, Vec<usize>> =
        (0..n).filter(|&b| reached(b) && !p.blocks[b].phis.is_empty()).map(|b| (b, between(b))).collect();
    // ---- everything alike until a rule says otherwise ----
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut def: HashMap<Value, usize> = HashMap::new();
    let mut same: HashSet<Value> = HashSet::new();
    for &(reg, v) in &p.inputs {
        if let Some(l) = lift {
            match reg {
                Reg::S(c)
                    if c != EXEC
                        && c != EXEC + 1
                        && !matches!(c, 106 | 107 | 124)
                        && !is_mask(v)
                        && !st.scc_some.contains_key(&v)
                        && !l.non_uniform_inputs.contains(&v) =>
                {
                    same.insert(v);
                }
                Reg::V(_) if l.uniform_vgpr_inputs.contains(&v) => {
                    same.insert(v);
                }
                _ => {}
            }
        } else {
            // (the wave's scalars on entry; not the lanes' thread ids)
            if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
                same.insert(v);
            }
        }
    }
    let sections: Vec<HashMap<usize, wave::Section>> = (0..n).map(|b| wave::sections(p, b)).collect();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis {
            def.insert(phi.value, b);
            if reached(b) && !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) && !is_mask(phi.value) {
                same.insert(phi.value);
            }
        }
        for inst in &block.insts {
            for &(reg, w) in &inst.writes {
                def.insert(w, b);
                // A lane mask is no number. One a compare wrote stands for the lanes' own bits
                // of the compare (`Atom::Lane`), alike when what it compares is.
                let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                if reached(b) && (compare || !is_mask(w)) && !matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    same.insert(w);
                }
            }
        }
    }
    // (only with `lift`: without it `rule` takes no account of the branches a stripped form
    // left out, as before the switch existed)
    let left_slice: &[crate::ir::Left] = match lift {
        Some(l) if !st.left.is_empty() => l.left(),
        _ => &[],
    };
    let mut left_sites: Vec<Vec<usize>> = vec![Vec::new(); n];
    if !left_slice.is_empty() {
        let mut inner: Vec<Option<usize>> = vec![None; n];
        for (k, site) in left_slice.iter().enumerate() {
            if index[site.block] == usize::MAX {
                continue;
            }
            for b in (0..n).filter(|&b| site.region[b]) {
                let later = |o: usize| index[left_slice[o].block] < index[site.block];
                if inner[b].is_none_or(later) {
                    inner[b] = Some(k);
                }
            }
        }
        for b in 0..n {
            let mut cur = inner[b];
            while let Some(k) = cur {
                let site = left_slice[k].block;
                left_sites[b].push(site);
                cur = inner[site];
            }
        }
    }
    let mut a = Alike {
        same,
        def,
        left_together: vec![true; loops.len()],
        loops,
        inside,
        together: vec![true; n],
        regions,
        all: vec![true; n],
        own: own_reads.to_vec(),
        lifted: lift.is_some(),
    };
    loop {
        // the branches the whole wave takes one way, and where it stands together
        let bool_alike = |a: &Alike, b: Bool, at: usize| {
            st.bools.support(b).iter().all(|atom| match *atom {
                Atom::Uniform(v) | Atom::Lane(v) => a.holds(v, at),
                _ => false,
            })
        };
        let wave_ops_at = |b: usize, all: &[bool]| match lift {
            Some(l) => l.wave_ops_at(b, all),
            None => all.get(b).copied().unwrap_or(false),
        };
        let wave_ops_wide_at = |b: usize| match lift {
            Some(l) => l.wave_ops_wide_at(b),
            None => true,
        };
        let together: Vec<bool> = (0..n)
            .map(|b| match st.exits[b] {
                LaneExit::Branch { when, .. } => {
                    (wave_ops_wide_at(b) && st.wide.contains(&b)) || bool_alike(&a, when, b)
                }
                _ => true,
            })
            .collect();
        a.together = together;
        a.left_together = a.loops.iter().map(|l| l.exits.iter().all(|&e| a.together[e])).collect();
        let mut all = vec![true; n];
        for (d, region) in &a.regions {
            if !a.together[*d] {
                for b in (0..n).filter(|&b| region[b]) {
                    all[b] = false;
                }
            }
        }
        a.all = all;
        let mut struck: Vec<Value> = Vec::new();
        for &b in &order {
            let block = &p.blocks[b];
            // joins: every lane arrives by the same edge, with a value alike on it
            if !block.phis.is_empty() {
                let lp = a.loops.iter().position(|l| l.header == b);
                let latches = block.preds.iter().filter(|&&q| reached(q) && dominates(b, q)).count();
                let arrive = match lp {
                    Some(l) => {
                        let lo = &a.loops[l];
                        let entries = block.preds.iter().filter(|&&q| reached(q)).count() - latches;
                        let inner = latches <= 1
                            || (0..n).all(|x| !lo.blocks[x] || a.together[x]);
                        let outer = entries <= 1 || joins[&b].iter().all(|&x| lo.blocks[x] || a.together[x]);
                        inner && outer
                    }
                    None => joins[&b].iter().all(|&x| a.together[x]),
                };
                for phi in &block.phis {
                    if !a.same.contains(&phi.value) {
                        continue;
                    }
                    let ok = arrive
                        && block.preds.iter().zip(&phi.args).all(|(&q, &arg)| !reached(q) || a.holds(arg, q));
                    if !ok {
                        struck.push(phi.value);
                    }
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if !inst.writes.iter().any(|w| a.same.contains(&w.1)) {
                    continue;
                }
                // inside a whole-wave section: by what the simulation found the value to be
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let ok = match sec.shapes.get(&w) {
                            Some(&Shape::K(_)) => true,
                            Some(&Shape::Value(v)) => a.holds(v, b),
                            // a reduction over the wave: the halves exchange it where both stand
                            Some(&Shape::Active(..) | &Shape::ActiveF64(..)) => {
                                wave_ops_at(b, &a.all)
                            }
                            _ => false,
                        };
                        if !ok && a.same.contains(&w) {
                            struck.push(w);
                        }
                    }
                    continue;
                }
                let (numbers, bits) =
                    rule(p, st, &a, b, i, inst, own_reads, &left_sites, lift, &bool_alike);
                for &(reg, w) in &inst.writes {
                    let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                    let ok = if compare { bits } else { numbers };
                    if !ok && a.same.contains(&w) {
                        struck.push(w);
                    }
                }
            }
        }
        if struck.is_empty() {
            return Some(a);
        }
        for v in struck {
            a.same.remove(&v);
        }
    }
}

/// Whether instruction `i` of block `b` writes numbers alike in every lane of the console
/// wave, and (a compare, a carry) lane bits alike in every lane, given what is alike so far.
#[allow(clippy::too_many_arguments)]
fn rule(
    p: &Program,
    st: &Structured,
    a: &Alike,
    b: usize,
    i: usize,
    inst: &Inst,
    own_reads: &[Value],
    left_sites: &[Vec<usize>],
    lift: Option<&super::lower::AlikeLift<'_>>,
    bool_alike: &dyn Fn(&Alike, Bool, usize) -> bool,
) -> (bool, bool) {
    let name = inst.name();
    let wave_ops_at = |blk: usize| match lift {
        Some(l) => l.wave_ops_at(blk, &a.all),
        None => a.all.get(blk).copied().unwrap_or(false),
    };
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    // a lane mask as an operand: every lane's bit of it alike
    let mask_alike = |v: Value| {
        let lo = st.highs.get(&v).copied().unwrap_or(v);
        st.masks.get(&lo).is_some_and(|&m| bool_alike(a, m, b))
    };
    // every register the instruction reads as an operand (not EXEC, which masks it, nor the
    // old value of a VGPR it writes, which only lanes outside EXEC keep)
    let operands = || {
        let regs = crate::ir::operand_reads(p, inst);
        inst.reads.iter().filter(|r| regs.contains(&r.0) && !exec(r.0)).all(|&(reg, x)| match reg {
            Reg::S(_) if is_mask(x) => mask_alike(x),
            _ => a.holds(x, b),
        })
    };
    // lanes outside EXEC (or gone at an enclosing stripped branch) keep the old value: alike
    // only if every lane is outside or none is, and the old value is alike too
    let old_vgprs_alike = || {
        inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).all(|w| {
            if lift.is_some() {
                inst.read(w.0).is_some_and(|old| a.holds(old, b))
            } else {
                inst.read(w.0).is_none_or(|old| a.holds(old, b))
            }
        })
    };
    let guard = || {
        // (`left_sites` is empty without `lift`: the guard is then the one of `st.guards` alone)
        let in_left = lift.is_some() && !left_sites[b].is_empty();
        if in_left {
            let stays_ok = left_sites[b].iter().all(|&site| {
                st.left
                    .get(&site)
                    .is_some_and(|&lv| bool_alike(a, lv, site) && bool_alike(a, lv, b))
            });
            if !stays_ok {
                return false;
            }
        }
        match st.guards[b][i] {
            None => !in_left || old_vgprs_alike(),
            Some(g) => bool_alike(a, g, b) && old_vgprs_alike(),
        }
    };
    match &inst.fields {
        Fields::Sop { src, .. } => {
            if lift.is_some() && !super::lower::is_uniform_scalar_op_for_alike(inst, src) {
                return (false, false);
            }
            let masky = inst.writes.iter().any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r)));
            if masky {
                // SCC of a mask operation as data is "some lane of the wave has it": the halves
                // exchange it where both stand
                (wave_ops_at(b), false)
            } else if super::lower::reads_mask_as_data(st, inst) {
                if !lift.is_none_or(|l| l.wave_ops_at_all()) {
                    return (false, false);
                }
                // a ballot: the halves exchange it where the mask is written, if both stand
                // there (EXEC counts as a mask like any other: where its writer stands). With
                // `lift` a ballot of EXEC also needs the wave together where it is read.
                let ok = inst.reads.iter().all(|&(reg, x)| {
                    if exec(reg) || is_mask(x) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        a.def.get(&lo).is_none_or(|&d| wave_ops_at(d))
                            && (lift.is_none() || !exec(reg) || wave_ops_at(b))
                    } else {
                        a.holds(x, b)
                    }
                });
                (ok, false)
            } else {
                (
                    inst.reads.iter().all(|&(reg, x)| {
                        (lift.is_none() || (!exec(reg) && !is_mask(x))) && a.holds(x, b)
                    }),
                    false,
                )
            }
        }
        Fields::Smem { cache, .. } => {
            if let Some(l) = lift
                && !l.smem_is_uniform((b, i), inst, cache, &|v, at| a.holds(v, at), &a.all)
            {
                return (false, false);
            }
            (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false)
        }
        Fields::Valu(v) => {
            match name {
                "v_readfirstlane_b32" => {
                    if inst.writes.iter().any(|w| own_reads.contains(&w.1)) {
                        return (false, false);
                    }
                    if lift.is_some() {
                        if v.dpp.is_some() || v.sdwa.is_some() {
                            return (false, false);
                        }
                        let src_ok = match v.src.first() {
                            Some(&Operand::Vector { reg, .. }) => {
                                inst.read(Reg::V(reg)).is_some_and(|x| a.holds(x, b))
                            }
                            Some(&Operand::Scalar { code, .. }) if code != NULL => {
                                code != EXEC
                                    && code != EXEC + 1
                                    && !matches!(code, 106 | 107 | 124)
                                    && inst
                                        .read(Reg::S(code))
                                        .is_some_and(|x| !is_mask(x) && a.holds(x, b))
                            }
                            Some(&Operand::Const(253)) => {
                                inst.read(Reg::Scc).is_some_and(|x| a.holds(x, b))
                            }
                            Some(&Operand::Const(251 | 252 | 254) | &Operand::Attr { .. })
                            | None => false,
                            Some(&Operand::Literal(_) | &Operand::Const(_) | &Operand::Scalar { .. }) => true,
                        };
                        return (src_ok || wave_ops_at(b), false);
                    }
                    // of a value alike in every lane, the lane's own; else the halves
                    // exchange the first lane's where both stand
                    let src = match v.src.first() {
                        Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    };
                    return (src.is_some_and(|x| a.holds(x, b)) || a.all[b], false);
                }
                // the lane that holds it gives it to both halves where both stand
                "v_readlane_b32" => {
                    if lift.is_some() {
                        if v.dpp.is_some() || v.sdwa.is_some() {
                            return (false, false);
                        }
                        let lane_sel_ok = match v.src.get(1) {
                            Some(&Operand::Scalar { code, .. }) if code != NULL => {
                                code != EXEC
                                    && code != EXEC + 1
                                    && !matches!(code, 106 | 107 | 124)
                                    && inst
                                        .read(Reg::S(code))
                                        .is_some_and(|x| !is_mask(x) && a.holds(x, b))
                            }
                            Some(&Operand::Const(253)) => {
                                inst.read(Reg::Scc).is_some_and(|x| a.holds(x, b))
                            }
                            Some(&Operand::Literal(_)) => true,
                            Some(&Operand::Const(k)) => crate::resource::inline(k).is_some(),
                            Some(&Operand::Scalar { .. }) => true,
                            _ => false,
                        };
                        let src0_ok = match v.src.first() {
                            Some(&Operand::Vector { reg, .. }) => {
                                inst.read(Reg::V(reg)).is_some_and(|x| a.holds(x, b))
                            }
                            _ => false,
                        };
                        return (lane_sel_ok && (src0_ok || wave_ops_at(b)), false);
                    }
                    return (a.all[b], false);
                }
                _ => {}
            }
            if alike_nowhere(inst, lift.is_some()) {
                return (false, false);
            }
            if let Some(l) = lift {
                let Some((allows_num, allows_bits)) =
                    l.valu_uniform_kind(inst, v, &|val| a.holds(val, b))
                else {
                    return (false, false);
                };
                let ops = operands();
                return (allows_num && ops && guard(), allows_bits && ops);
            }
            let ops = operands();
            (ops && guard(), ops)
        }
        // a load at an address alike in every lane reads one value
        Fields::Buffer { .. } | Fields::Image { .. } if !alike_nowhere(inst, lift.is_some()) => {
            if let Some(l) = lift
                && !l.vmem_load_is_uniform((b, i), inst, &|v, at| a.holds(v, at), &a.all)
            {
                return (false, false);
            }
            (operands() && guard(), false)
        }
        _ => (false, false),
    }
}

/// Whether [`rule`] takes what `inst` writes as alike nowhere, whatever else is alike and
/// wherever the wave stands: the DPP and SDWA forms, `v_mbcnt`, `v_cmpx`, the lane operations
/// but the first-lane and lane reads, a VALU that names EXEC as a source (a lane mask read lane
/// by lane), and the memory instructions but buffer and image loads (LDS loads, stores and
/// atomics). [`Alike::makers`] neither marks nor follows such a value. `lifted`: with an
/// [`super::lower::AlikeLift`] context, which also takes `tbuffer_load_format_*` (and then
/// checks the view it reads); without one those stay alike nowhere, as they were.
fn alike_nowhere(inst: &Inst, lifted: bool) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Sop { .. } | Fields::Smem { .. } => false,
        Fields::Valu(v) => {
            let reads_exec = v.src.iter().any(
                |o| matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1),
            );
            !matches!(name, "v_readfirstlane_b32" | "v_readlane_b32")
                && (v.dpp.is_some()
                    || v.sdwa.is_some()
                    || name.starts_with("v_mbcnt")
                    || name.starts_with("v_cmpx")
                    || name.contains("lane")
                    || reads_exec)
        }
        Fields::Buffer { .. } => {
            !(name.starts_with("buffer_load_")
                || (lifted && name.starts_with("tbuffer_load_format_")))
        }
        Fields::Image { .. } => !["image_load", "image_sample", "image_gather"]
            .iter()
            .any(|k| name.starts_with(k)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure;

    // Synthetic GFX10 words (SOP1, SOP2, SOPC, SOPP, VOP1, VOPC). Scalar operand codes: s0-s105,
    // vcc 106, exec 126, the integers 0-64 from 128; a VGPR as a VALU source from 256.
    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | op << 16 | ssrc1 << 8 | ssrc0
    }
    /// A branch from `at` to `to` (byte offsets).
    const fn sopp_branch(op: u32, at: u32, to: u32) -> u32 {
        0xBF80_0000 | op << 16 | ((to - at - 4) / 4)
    }
    const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | op << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
    }
    const VCC: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// src0 of a VOP1 word followed by a DPP word.
    const DPP: u32 = 0xFA;
    const fn int(n: u32) -> u32 {
        128 + n
    }
    const fn v(n: u32) -> u32 {
        256 + n
    }
    const S_MOV_B32: u32 = 0x03;
    const S_BCNT1_I32_B64: u32 = 0x10;
    const S_AND_SAVEEXEC_B64: u32 = 0x24;
    const S_AND_B64: u32 = 0x0f;
    const S_OR_B64: u32 = 0x11;
    const S_CMP_EQ_U32: u32 = 0x06;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_CBRANCH_SCC1: u32 = 0x05;
    const S_CBRANCH_EXECZ: u32 = 0x08;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const V_CMP_GT_U32: u32 = 0xc4;

    /// `words` (checked to decode as `listing`) as a wave64 program, structured and analysed.
    fn analysed(
        words: &[u32],
        listing: &[&str],
        own: impl Fn(&Program) -> Vec<Value>,
    ) -> (Program, Structured, Alike) {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let text: Vec<String> = crate::gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|i| i.text(true))
            .collect();
        assert_eq!(text, listing);
        let p = crate::ir::build(&code, true, 8).unwrap();
        let st = structure::structure(&p).unwrap();
        let a = find(&p, &st, &own(&p), None).unwrap();
        (p, st, a)
    }

    fn block_at(p: &Program, offset: usize) -> usize {
        p.blocks.iter().position(|b| b.offset == offset).unwrap()
    }

    /// The value the instruction at `offset` writes to `reg`.
    fn written(p: &Program, offset: usize, reg: Reg) -> Value {
        p.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.machine.offset == offset)
            .and_then(|i| i.write(reg))
            .unwrap()
    }

    /// A first-lane read behind a branch on a lane mask makes the scalar that a later branch
    /// (around a block where the halves must meet) goes by: the halves cannot vote on that
    /// scalar branch, so the lane-mask branch around the read is the one to take by the whole
    /// wave. Where every lane runs the read, the scalar branch is the wave's already.
    #[test]
    fn branches_around_widen_the_lane_branch_around_a_scalar_branch_maker() {
        let behind = [
            sop1(S_MOV_B32, 4, int(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &behind,
            &[
                "s_mov_b32 s4, 0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_readfirstlane_b32 s4, v0",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        let (lanes, read, scalar, need) = (
            block_at(&p, 0),
            block_at(&p, 0x10),
            block_at(&p, 0x14),
            block_at(&p, 0x20),
        );
        // (the shape the test is about: a lane-mask branch around the read, and a branch on a
        // scalar the lanes do not hold alike around the block of `needs`)
        assert!(st.wave_any[lanes].is_some() && !a.together[lanes] && !a.all[read]);
        assert!(st.wave_any[scalar].is_none() && !a.together[scalar]);
        assert!(!a.holds(written(&p, 0x10, Reg::S(4)), read));
        assert_eq!(a.branches_around(&p, &st, &[need]), Some(vec![lanes]));

        let together = [
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_MOV_B32, 2, int(1)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &together,
            &[
                "v_readfirstlane_b32 s4, v0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_mov_b32 v2, 1",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        assert!(a.together[block_at(&p, 0x14)]);
        assert_eq!(
            a.branches_around(&p, &st, &[block_at(&p, 0x20)]),
            Some(vec![])
        );
    }

    /// The other values [`rule`] takes as alike only where every lane stands: a ballot (at the
    /// writer of the mask it counts) and the SCC of a mask operation; a first-lane read
    /// followed through a plain VALU operation of it, but not through a DPP one, which (as a
    /// lane's own first-lane read) is alike nowhere and marks nothing.
    #[test]
    fn makers_are_where_rule_needs_the_wave_together() {
        let words = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x28),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_BCNT1_I32_B64, 4, VCC),
            sop2(S_AND_B64, 6, VCC, EXEC_LO),
            vop1(V_READFIRSTLANE_B32, 5, v(0)),
            vop1(V_MOV_B32, 3, 5),
            // (DPP: row_shr:1 of v3, every row and bank)
            vop1(V_MOV_B32, 2, DPP),
            0xFF01_1103,
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_cmp_gt_u32 vcc, 4, v0",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_0028",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_bcnt1_i32_b64 s4, vcc",
            "s_and_b64 s[6:7], vcc, exec",
            "v_readfirstlane_b32 s5, v0",
            "v_mov_b32 v3, s5",
            "v_mov_b32 v2, v3 row_shr:1",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let makers = |p: &Program, st: &Structured, a: &Alike, v: Value| -> Vec<usize> {
            let mut made = vec![false; p.blocks.len()];
            a.makers(p, st, v, &mut made, &mut HashSet::new());
            (0..made.len()).filter(|&b| made[b]).collect()
        };
        let (p, st, a) = analysed(&words, &listing, |_| Vec::new());
        let inside = block_at(&p, 0x0c);
        assert!(!a.all[inside]);
        let count = written(&p, 0x10, Reg::S(4));
        let scc = written(&p, 0x14, Reg::Scc);
        let first = written(&p, 0x18, Reg::S(5));
        let copy = written(&p, 0x1c, Reg::V(3));
        for v in [count, scc, first, copy] {
            assert!(!a.holds(v, inside));
            assert_eq!(makers(&p, &st, &a, v), vec![inside]);
        }
        let shifted = written(&p, 0x20, Reg::V(2));
        assert!(!a.holds(shifted, inside));
        assert_eq!(makers(&p, &st, &a, shifted), Vec::<usize>::new());
        let (p, st, a) = analysed(&words, &listing, |p| vec![written(p, 0x18, Reg::S(5))]);
        assert_eq!(
            makers(&p, &st, &a, written(&p, 0x18, Reg::S(5))),
            Vec::<usize>::new()
        );
    }

    /// When `group > 64` in split wave64-on-wave32 compute lowering, `exchange.all` uses
    /// `whole_blocks` (not `alike.all`). On a block where `a.all[b]` is true (uniform lane-mask
    /// branch) but `whole_blocks[b]` is false, `AlikeLift` must NOT treat `v_readfirstlane_b32`
    /// of a per-lane VGPR (`v0`) as wave-uniform, or downstream lowering would elide
    /// `exchange_halves`.
    #[test]
    fn group_over_64_restricts_wave_ops_to_whole_blocks() {
        let words = [
            // entry (whole_blocks[entry] == true): readfirstlane of per-lane v0 exchanges halves
            vop1(V_READFIRSTLANE_B32, 5, v(0)),
            // uniform VGPR compare -> lane-mask branch (`whole_blocks[inside] == false`, `a.all[inside] == true`)
            vop1(V_MOV_B32, 1, int(0)),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x10, 0x18),
            // inside: `v_readfirstlane_b32 s4, v0` where `v0` is per-lane thread ID
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_readfirstlane_b32 s5, v0",
            "v_mov_b32 v1, 0",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_0018",
            "v_readfirstlane_b32 s4, v0",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let text: Vec<String> = crate::gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|i| i.text(true))
            .collect();
        assert_eq!(text, listing);
        let p = crate::ir::build(&code, true, 8).unwrap();
        let st = structure::structure(&p).unwrap();
        let entry = block_at(&p, 0x00);
        let inside = block_at(&p, 0x14);
        let entry_read = written(&p, 0x00, Reg::S(5));
        let inside_read = written(&p, 0x14, Reg::S(4));

        let (whole_128, a_128) = super::super::lower::with_test_alike_lift_for_cs(
            &code,
            &p,
            &st,
            128,
            |whole, lift| (whole.map(<[bool]>::to_vec), find(&p, &st, &[], Some(lift)).unwrap()),
        );
        let whole_128 = whole_128.expect("whole_blocks must exist");
        assert!(whole_128[entry] && !whole_128[inside]);
        assert!(a_128.all[entry] && a_128.all[inside]);
        // At `entry`, `whole_blocks[entry]` is true so cross-half exchange runs.
        assert!(a_128.holds(entry_read, entry));
        // At `inside`, `a.all[inside] && !whole_blocks[inside]`: must NOT be treated as uniform.
        assert!(
            !a_128.holds(inside_read, inside),
            "group > 64 must not mark v_readfirstlane uniform where whole_blocks is false"
        );

        // Positive control: when `group <= 64`, `exchange.all` includes `a.all`, so `inside` is uniform.
        let a_64 = super::super::lower::with_test_alike_lift_for_cs(
            &code,
            &p,
            &st,
            64,
            |_, lift| find(&p, &st, &[], Some(lift)).unwrap(),
        );
        assert!(a_64.all[inside]);
        assert!(a_64.holds(inside_read, inside));
    }

    /// Inside an `ir::left` (`gone`) region (a branch stripped by `ir::without_skips`), `lower`
    /// guards VGPR writes with `stays` even when `st.guards[b][i]` is `None`. With an
    /// [`super::super::lower::AlikeLift`] context `alike::rule` must fail closed unless `stays`
    /// is proven `bool_alike` AND old VGPRs hold `same`. Without one (the programs of
    /// `by_hash::ALIKE`, whatever the switch says) the rule is the one those programs were
    /// listed with: the guard of `st.guards` alone.
    #[test]
    fn guard_fails_closed_inside_ir_left_region() {
        const S_BARRIER: u32 = 0xBF8A_0000;
        // Case 1: non-uniform stripped skip (`v_cmp_gt_u32 vcc, 4, v0`) around a multi-block
        // region (so `ir::without_skips` leaves `s_cbranch_execz` as `Exit::Jump` and populates
        // `st.left`) with `s_or_b64 exec` before `v_mov_b32 v1, 7` so `st.guards == None`, while
        // `stays` is lane-varying.
        let non_uniform_left = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x24),
            S_BARRIER,
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x14, 0x20),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            vop1(V_MOV_B32, 1, int(7)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let code: Vec<u8> = non_uniform_left.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = crate::ir::build(&code, true, 8).unwrap();
        let stripped = crate::ir::with_gone(true, || crate::ir::without_skips(&p, true))
            .expect("barrier skip must strip");
        let st = structure::structure(&stripped).unwrap();
        assert!(!st.left.is_empty(), "stripped skip must populate st.left");
        let lifted = |code: &[u8], p: &Program, st: &Structured| {
            crate::ir::with_gone(true, || {
                super::super::lower::with_test_alike_lift_for_cs(code, p, st, 64, |_, lift| {
                    assert!(!lift.left().is_empty(), "the context must see the branch left out");
                    find(p, st, &[], Some(lift)).unwrap()
                })
            })
        };
        let a = lifted(&code, &stripped, &st);
        let (body, idx) = stripped
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, blk)| {
                blk.insts
                    .iter()
                    .position(|inst| inst.machine.offset == 0x1c)
                    .map(|i| (b, i))
            })
            .unwrap();
        assert!(
            st.guards[body][idx].is_none(),
            "v_mov_b32 after exec restore must have st.guards == None to exercise ir::left guard"
        );
        let v1_written = written(&stripped, 0x1c, Reg::V(1));
        assert!(
            !a.holds(v1_written, body),
            "VGPR write inside non-uniform ir::left region must not be treated as wave-uniform"
        );
        // Without a context: as on main, where the unguarded constant move is alike.
        let legacy = find(&stripped, &st, &[], None).unwrap();
        assert!(
            legacy.holds(v1_written, body),
            "without LARP_SHADER_STRUCT_LIFT the by_hash::ALIKE rules must stay as they were"
        );

        // Case 2: uniform stripped skip (`v_mov_b32 v2, 0; v_cmp_eq_u32 vcc, 0, v2`) where
        // `stays` IS `bool_alike`:
        // - `v0` has a non-uniform old value (the thread id; an input no stage maps, like `v1`,
        //   is zero in every lane and counts as alike with a context) -> must NOT be uniform.
        // - `v3` has a uniform old value (`v_mov_b32 v3, 1`) -> IS uniform (positive control).
        let uniform_left = [
            vop1(V_MOV_B32, 2, int(0)),
            vop1(V_MOV_B32, 3, int(1)),
            vopc(V_CMP_EQ_U32, int(0), 2),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x10, 0x30),
            S_BARRIER,
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x2c),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            vop1(V_MOV_B32, 0, int(7)),
            vop1(V_MOV_B32, 3, int(9)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let code2: Vec<u8> = uniform_left.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p2 = crate::ir::build(&code2, true, 8).unwrap();
        let stripped2 = crate::ir::with_gone(true, || crate::ir::without_skips(&p2, true))
            .expect("barrier skip must strip");
        let st2 = structure::structure(&stripped2).unwrap();
        assert!(!st2.left.is_empty());
        let a2 = lifted(&code2, &stripped2, &st2);
        let body2 = stripped2
            .blocks
            .iter()
            .position(|blk| blk.insts.iter().any(|inst| inst.machine.offset == 0x24))
            .unwrap();
        let v0_nonuniform_old = written(&stripped2, 0x24, Reg::V(0));
        let v3_uniform_old = written(&stripped2, 0x28, Reg::V(3));
        assert!(
            !a2.holds(v0_nonuniform_old, body2),
            "VGPR write in uniform ir::left region with non-uniform old value must fail closed"
        );
        assert!(
            a2.holds(v3_uniform_old, body2),
            "VGPR write in uniform ir::left region with uniform old value must remain uniform"
        );
    }

    /// Without a context (the programs of `by_hash::ALIKE`, with the switch on or off) a count
    /// of EXEC is a ballot like that of any other mask: the halves exchange it where EXEC was
    /// written, so it is alike only if the wave stands together there.
    #[test]
    fn ballot_of_exec_without_context_needs_the_wave_together_at_its_writer() {
        let words = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x1c),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_AND_SAVEEXEC_B64, 2, VCC),
            sop1(S_BCNT1_I32_B64, 4, EXEC_LO),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 2),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_cmp_gt_u32 vcc, 4, v0",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_001C",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_and_saveexec_b64 s[2:3], vcc",
            "s_bcnt1_i32_b64 s4, exec",
            "s_or_b64 exec, exec, s[2:3]",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let (p, st, a) = analysed(&words, &listing, |_| Vec::new());
        let inside = block_at(&p, 0x0c);
        assert!(!a.all[inside], "the lanes part at the branch around the count");
        let count_inst = p.blocks[inside]
            .insts
            .iter()
            .find(|i| i.machine.offset == 0x14)
            .unwrap();
        assert!(
            super::super::lower::reads_mask_as_data(&st, count_inst),
            "the count must be a ballot of EXEC"
        );
        // (EXEC is written in `inside`, by the second `s_and_saveexec_b64`)
        assert!(
            !a.holds(written(&p, 0x14, Reg::S(4)), inside),
            "a ballot of EXEC written where the lanes have parted is not alike"
        );
    }

    /// Without a context `tbuffer_load_format_*` stays alike nowhere, as before the switch
    /// existed; with one it is a load like `buffer_load_*`, judged by the view it reads.
    #[test]
    fn tbuffer_loads_are_alike_nowhere_without_context() {
        // tbuffer_load_format_x v1, s[8:11] (format 8_UNORM), no index or offset register
        let words = [0x3A << 26 | 1 << 19, 0x80 << 24 | (8 >> 2) << 16 | 1 << 8, S_ENDPGM];
        let code: Vec<u8> = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
        let p = crate::ir::build(&code, true, 8).unwrap();
        let load = &p.blocks[0].insts[0];
        assert_eq!(load.name(), "tbuffer_load_format_x");
        assert!(matches!(load.fields, Fields::Buffer { .. }));
        assert!(alike_nowhere(load, false));
        assert!(!alike_nowhere(load, true));
        let st = structure::structure(&p).unwrap();
        let a = find(&p, &st, &[], None).unwrap();
        assert!(
            !a.holds(written(&p, 0, Reg::V(1)), 0),
            "without LARP_SHADER_STRUCT_LIFT a tbuffer load is alike nowhere"
        );
    }
}
