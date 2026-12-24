//! Structural IR lifting under `LARP_SHADER_STRUCT_LIFT=1`:
//! - backward ROBDD guard-aware liveness analysis and dead `Phi` pruning over
//!   structured GFX10 SSA (`ir::Program` + `structure::Structured`), and
//! - barrier-free single-entry single-exit (SESE) `CondBr` recovery for
//!   regions stripped by `ir::without_skips`.

use std::collections::{HashMap, HashSet};

use super::wave;
use crate::gfx10::{Fields, Operand};
use crate::io::{Interp, Io};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::native::NativeProgram;
use crate::resource::{MEMORY, Resources, Site, Source};
use crate::structure::{Bool, Bools, LaneExit, Structured};

/// Output of [`prepare`]: a cloned [`Program`] with provably dead `Phi` nodes removed
/// (preserving block and instruction indices so `Structured`, `Io`, and `Resources` stay aligned)
/// and auxiliary liveness facts consumed by `Lower`.
pub(super) struct Lifted {
    pub program: Program,
    pub plan: LiftPlan,
}

#[derive(Default)]
pub(super) struct LiftPlan {
    /// `(phi.value, is_scc)` for every pruned dead `Phi`, pre-bound to zero in `Lower::run`
    /// so dead instructions referencing a pruned `Phi` lower cleanly before `opt::DEAD`.
    pub pruned_phis: Vec<(Value, bool)>,
    /// `(block, inst_idx, vgpr)` sites where a guarded VGPR write's `old` register value
    /// for inactive (`!g_eff`) lanes has zero downstream demand (`and(D_out, !g_eff) == FALSE`).
    pub dead_old_vgpr: HashSet<(usize, usize, u8)>,
    /// Set of SSA `Value`s with non-empty downstream demand (`demand[v] != Bool::FALSE`).
    pub live_values: HashSet<Value>,
}

/// An intra-block barrier-free single-entry single-exit (SESE) guarded sub-region `start..end`
/// inside block `b`, lowered as `CondBr(exec_bool, active_bb, join_bb)` instead of per-instruction
/// unconditional execution + `select` muxing.
pub(super) struct SeseRun {
    pub end: usize,
    /// Instruction index of the first guarded vector/memory op in `start..end` (provides the
    /// lowered DXIL guard boolean via `Lower::guard(b, first_vec)`).
    pub first_vec: usize,
    /// Interleaved pure scalar `Sop` / non-`MEMORY` `Smem` instruction indices in `start..end`,
    /// emitted in `pre_bb` before `CondBr` so scalar definitions dominate the rest of the shader.
    pub scalar_indices: Vec<usize>,
    /// Guarded `Reg::V(_)` vector/memory instruction indices in `start..end`, emitted inside
    /// `active_bb` with `sese_unguarded = true`.
    pub vec_indices: Vec<usize>,
    /// Live-out VGPRs `(vgpr, final_value, initial_old_value, old_is_dead)` requiring a `Phi`
    /// at `join_bb`.
    pub live_outs: Vec<(u8, Value, Option<Value>, bool)>,
    /// Vector SSA `Value`s written in `vec_indices` that have no live reader outside
    /// `(b, start..end)`: rebound to dominating constant `0` (and removed from `Lower::floats`)
    /// upon leaving `active_bb` so dead downstream instructions lower cleanly before `opt::DEAD`.
    pub internal_only: Vec<Value>,
}

/// Maximum extra ROBDD nodes backward demand analysis may allocate before widening newly combined
/// non-`FALSE` demands to `Bool::TRUE`.
const DEMAND_NODE_BUDGET: usize = 65_536;

// For tests: how often `prepare` and `sese_runs_in_block` ran on this thread.
thread_local! {
    #[cfg(test)]
    pub(super) static HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Lets a read of a saved mask as a number into a run: in a console wave run as two host
    /// waves such a read makes a group barrier, which the lowering of a run has to refuse.
    #[cfg(test)]
    pub(super) static ADMIT_MASK_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a read of a saved mask as a number ends a run: always, but for the one test that lets
/// it in (`ADMIT_MASK_READS`).
fn mask_read_ends_run(st: &Structured, inst: &Inst) -> bool {
    #[cfg(test)]
    if ADMIT_MASK_READS.get() {
        return false;
    }
    super::lower::reads_mask_as_data(st, inst)
}

fn collect_source_values(p: &Program, src: &Source, out: &mut HashSet<Value>) {
    match src {
        Source::Loaded { load, .. } | Source::Fetched { load, .. } => {
            if let Some(inst) = p.blocks.get(load.0).and_then(|blk| blk.insts.get(load.1)) {
                out.extend(inst.reads.iter().map(|r| r.1));
                out.extend(inst.writes.iter().map(|w| w.1));
            }
        }
        Source::Built { address, .. } => {
            if let Some(d) = address.dynamic {
                out.insert(d);
            }
        }
        Source::Constant(_) => {}
        Source::Phi { args, .. } => {
            for a in args {
                collect_source_values(p, a, out);
            }
        }
        Source::Select { scc, args } => {
            out.insert(*scc);
            for a in args {
                collect_source_values(p, a, out);
            }
        }
        Source::Lanes { mask, args } => {
            out.insert(*mask);
            for a in args {
                collect_source_values(p, a, out);
            }
        }
        Source::LanePhi { args, .. } => {
            for a in args.iter().flatten() {
                collect_source_values(p, a, out);
            }
        }
    }
}

fn collect_bool_support(bools: &Bools, b: Bool, out: &mut HashSet<Value>) {
    for atom in bools.support(b) {
        out.extend(atom.values());
    }
}

/// Runs backward ROBDD guard-aware liveness analysis over `(p, st, io, res)` and prunes dead
/// `Phi` nodes while recording `dead_old_vgpr` sites.
pub(super) fn prepare(
    native: &NativeProgram,
    p: &Program,
    st: &Structured,
    io: &Io,
    res: &Resources,
) -> Lifted {
    #[cfg(test)]
    HITS.set(HITS.get() + 1);
    prepare_with_limits(native, p, st, io, res, true, DEMAND_NODE_BUDGET)
}

#[cfg(test)]
pub(super) fn prepare_for_test(
    native: &NativeProgram,
    p: &Program,
    st: &Structured,
    io: &Io,
    res: &Resources,
    use_bdd: bool,
    budget: usize,
) -> Lifted {
    prepare_with_limits(native, p, st, io, res, use_bdd, budget)
}

fn prepare_with_limits(
    _native: &NativeProgram,
    p: &Program,
    st: &Structured,
    io: &Io,
    res: &Resources,
    allow_bdd: bool,
    budget: usize,
) -> Lifted {
    let n = p.blocks.len();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut rpo = vec![usize::MAX; n];
    for (idx, &b) in order.iter().enumerate() {
        rpo[b] = idx;
    }

    // Upper bound on SSA Value IDs in `p`.
    let mut max_val = 0usize;
    let mut bump_max = |v: Value| {
        if v != crate::ir::NONE {
            max_val = max_val.max(v.0 as usize + 1);
        }
    };
    for &(_, v) in &p.inputs {
        bump_max(v);
    }
    for blk in &p.blocks {
        for phi in &blk.phis {
            bump_max(phi.value);
            for &a in &phi.args {
                bump_max(a);
            }
        }
        for inst in &blk.insts {
            for &(_, v) in &inst.reads {
                bump_max(v);
            }
            for &(_, v) in &inst.writes {
                bump_max(v);
            }
        }
    }

    // Collect metadata roots referenced directly by `st`, `res`, `io`, and whole-wave `sections`.
    let mut roots: HashSet<Value> = HashSet::new();
    for &b in &order {
        if let LaneExit::Branch { when, .. } = st.exits[b] {
            collect_bool_support(&st.bools, when, &mut roots);
        }
        for g in st.guards[b].iter().flatten() {
            collect_bool_support(&st.bools, *g, &mut roots);
        }
        for (start, sec) in wave::sections(p, b) {
            let end = sec.end.min(p.blocks[b].insts.len());
            for j in start..end {
                let inst = &p.blocks[b].insts[j];
                roots.extend(inst.reads.iter().map(|r| r.1));
                roots.extend(inst.writes.iter().map(|w| w.1));
            }
        }
    }
    for &b in st.left.values() {
        collect_bool_support(&st.bools, b, &mut roots);
    }
    for (&k, edges) in &st.phi_masks {
        roots.insert(k);
        for &e in edges {
            collect_bool_support(&st.bools, e, &mut roots);
        }
    }
    for (&k, &m) in &st.masks {
        roots.insert(k);
        collect_bool_support(&st.bools, m, &mut roots);
    }
    for (&hi, &lo) in &st.highs {
        roots.insert(hi);
        roots.insert(lo);
    }
    for (&scc, &m) in &st.scc_some {
        roots.insert(scc);
        collect_bool_support(&st.bools, m, &mut roots);
    }
    for &(v, _, _) in &res.params {
        roots.insert(v);
    }
    for &(site, addr) in &res.scalar {
        if let Some(d) = addr.dynamic {
            roots.insert(d);
        }
        if let Some(inst) = p.blocks.get(site.0).and_then(|blk| blk.insts.get(site.1)) {
            roots.extend(inst.reads.iter().map(|r| r.1));
        }
    }
    for d in &res.descriptors {
        collect_source_values(p, &d.source, &mut roots);
    }
    roots.extend(res.waterfall.reads.iter().copied());
    for &site in res
        .waterfall
        .compares
        .iter()
        .chain(&res.waterfall.loads)
        .chain(res.bvh.iter().map(|(s, _)| s))
    {
        if let Some(inst) = p.blocks.get(site.0).and_then(|blk| blk.insts.get(site.1)) {
            roots.extend(inst.reads.iter().map(|r| r.1));
            roots.extend(inst.writes.iter().map(|w| w.1));
        }
    }
    for &(v, _) in &io.inputs {
        roots.insert(v);
    }
    for e in &io.exports {
        roots.extend(e.values.into_iter().flatten());
        if let Some(inst) = p.blocks.get(e.site.0).and_then(|blk| blk.insts.get(e.site.1)) {
            roots.extend(inst.reads.iter().map(|r| r.1));
        }
    }
    for &(site, ref interp) in &io.interps {
        if let Some(inst) = p.blocks.get(site.0).and_then(|blk| blk.insts.get(site.1)) {
            roots.extend(inst.reads.iter().map(|r| r.1));
            roots.extend(inst.writes.iter().map(|w| w.1));
        }
        if let Interp::Interpolated { first, .. } = interp {
            for &s in first {
                if let Some(inst) = p.blocks.get(s.0).and_then(|blk| blk.insts.get(s.1)) {
                    roots.extend(inst.reads.iter().map(|r| r.1));
                    roots.extend(inst.writes.iter().map(|w| w.1));
                }
            }
        }
    }

    let left = if crate::ir::gone_on() {
        crate::ir::left(p)
    } else {
        Vec::new()
    };
    let ways = if left.is_empty() {
        Vec::new()
    } else {
        crate::ir::ways(p)
    };

    // First try full ROBDD guard-aware backward demand; if `st.bools` already overflowed or
    // overflows mid-pass (or `allow_bdd` is false), run pure `{Bool::FALSE, Bool::TRUE}`
    // syntactic liveness.
    let (demand, bools_opt) = if !allow_bdd || st.bools.overflowed() {
        (
            run_demand(p, st, &order, &rpo, &roots, &left, &ways, max_val, false, 0).0,
            None,
        )
    } else {
        let (d, b) = run_demand(
            p, st, &order, &rpo, &roots, &left, &ways, max_val, true, budget,
        );
        if b.as_ref().is_some_and(Bools::overflowed) {
            (
                run_demand(p, st, &order, &rpo, &roots, &left, &ways, max_val, false, 0).0,
                None,
            )
        } else {
            (d, b)
        }
    };

    let mut live_values: HashSet<Value> = roots.clone();
    for (idx, &d) in demand.iter().enumerate() {
        if d != Bool::FALSE {
            live_values.insert(Value(idx as u32));
        }
    }

    // Prune dead PHIs (`demand[phi.value] == Bool::FALSE` and not in protected `roots` or `EXEC`).
    let mut program = p.clone();
    let mut pruned_phis = Vec::new();
    for &b in &order {
        program.blocks[b].phis.retain(|phi| {
            let is_exec = matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1);
            let keep = is_exec
                || roots.contains(&phi.value)
                || demand
                    .get(phi.value.0 as usize)
                    .copied()
                    .unwrap_or(Bool::TRUE)
                    != Bool::FALSE;
            if !keep {
                pruned_phis.push((phi.value, phi.reg == Reg::Scc));
            }
            keep
        });
    }

    // Record `dead_old_vgpr`: guarded full-dword VGPR writes whose `old` register value on
    // `!g_eff` lanes has `and(demand[w], !g_eff) == Bool::FALSE`.
    let mut dead_old_vgpr = HashSet::new();
    if let Some(mut bools) = bools_opt
        && !bools.overflowed()
    {
        let dead_limit = bools.node_count().saturating_add(budget);
        let in_left: Vec<bool> = (0..n)
            .map(|b| {
                left.iter()
                    .any(|site| site.region[b] && rpo[site.block] != usize::MAX)
            })
            .collect();
        let stays = compute_stays_bools(p, st, &rpo, &left, &mut bools);
        if !bools.overflowed() {
            for &b in &order {
                for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                    if bools.overflowed() || bools.node_count() > dead_limit {
                        break;
                    }
                    let is_guarded = st.guards[b][i].is_some() || in_left[b];
                    if !is_guarded {
                        continue;
                    }
                    let g_eff = match (st.guards[b][i], stays[b], in_left[b]) {
                        (_, None, true) => None,
                        (None, None, false) => None,
                        (Some(g), None, false) => Some(g),
                        (None, Some(s), _) => Some(s),
                        (Some(g), Some(s), _) => Some(bools.and(g, s)),
                    };
                    let Some(g_eff) = g_eff else { continue };
                    if bools.overflowed()
                        || bools.node_count() > dead_limit
                        || is_partial_or_accum_vgpr_dst(inst)
                        || is_cross_lane_or_side_effect_inst(st, inst)
                    {
                        continue;
                    }
                    let op_regs = super::made::operands(p, inst);
                    for &(reg, w) in &inst.writes {
                        let Reg::V(r) = reg else { continue };
                        if op_regs.contains(&reg) || roots.contains(&w) {
                            continue;
                        }
                        if bools.overflowed() || bools.node_count() > dead_limit {
                            break;
                        }
                        let dw = demand.get(w.0 as usize).copied().unwrap_or(Bool::TRUE);
                        let not_g = bools.not(g_eff);
                        let needed_outside = bools.and(dw, not_g);
                        if !bools.overflowed()
                            && bools.node_count() <= dead_limit
                            && needed_outside == Bool::FALSE
                        {
                            dead_old_vgpr.insert((b, i, r));
                        }
                    }
                }
            }
        }
    }

    Lifted {
        program,
        plan: LiftPlan {
            pruned_phis,
            dead_old_vgpr,
            live_values,
        },
    }
}

fn compute_stays_bools(
    p: &Program,
    st: &Structured,
    rpo: &[usize],
    left: &[crate::ir::Left],
    bools: &mut Bools,
) -> Vec<Option<Bool>> {
    let n = p.blocks.len();
    if left.is_empty() {
        return vec![None; n];
    }
    let mut inner: Vec<Option<usize>> = vec![None; n];
    for (k, site) in left.iter().enumerate() {
        for b in (0..n).filter(|&b| site.region[b]) {
            let later = |o: usize| rpo[left[o].block] < rpo[site.block];
            if rpo[site.block] != usize::MAX && inner[b].is_none_or(later) {
                inner[b] = Some(k);
            }
        }
    }
    let mut site_leaves: Vec<Option<Bool>> = vec![None; left.len()];
    fn leaves_of(
        k: usize,
        left: &[crate::ir::Left],
        inner: &[Option<usize>],
        st: &Structured,
        bools: &mut Bools,
        memo: &mut [Option<Bool>],
    ) -> Bool {
        if let Some(b) = memo[k] {
            return b;
        }
        let site = left[k].block;
        let mut lv = st.left.get(&site).copied().unwrap_or(Bool::FALSE);
        if let Some(around) = inner[site] {
            let parent = leaves_of(around, left, inner, st, bools, memo);
            lv = bools.or(lv, parent);
        }
        memo[k] = Some(lv);
        lv
    }
    for k in 0..left.len() {
        let _ = leaves_of(k, left, &inner, st, bools, &mut site_leaves);
    }
    (0..n)
        .map(|b| {
            let k = inner[b]?;
            let lv = site_leaves[k]?;
            Some(bools.not(lv))
        })
        .collect()
}

fn is_side_effect_root_inst(inst: &Inst) -> bool {
    if super::sites::Synthetic::of(&inst.machine).is_some() {
        return true;
    }
    let name = inst.name();
    match &inst.fields {
        Fields::Exp { .. } => true,
        Fields::Sopp { .. } => !matches!(
            name,
            "s_nop"
                | "s_waitcnt"
                | "s_waitcnt_vscnt"
                | "s_waitcnt_vmcnt"
                | "s_waitcnt_expcnt"
                | "s_waitcnt_lgkmcnt"
                | "s_branch"
                | "s_cbranch_execz"
                | "s_cbranch_execnz"
                | "s_cbranch_scc0"
                | "s_cbranch_scc1"
                | "s_cbranch_vccz"
                | "s_cbranch_vccnz"
        ),
        Fields::Sop { .. } => {
            name.starts_with("s_setreg")
                || name.starts_with("s_setpc")
                || name.starts_with("s_swappc")
                || name.starts_with("s_call")
                || name.starts_with("s_rfe")
                || name.starts_with("s_subvector")
                || name.contains("store")
                || name.contains("atomic")
        }
        Fields::Smem { .. } => name.contains("store") || name.contains("atomic"),
        Fields::Buffer { lds, .. } => *lds || name.contains("store") || name.contains("atomic"),
        Fields::Image { .. } => name.contains("store") || name.contains("atomic"),
        Fields::Flat { .. } => !name.starts_with("global_load_"),
        Fields::Ds { .. } => {
            !(name.starts_with("ds_read")
                || name.starts_with("ds_swizzle")
                || name.contains("permute"))
        }
        Fields::Valu(_) => name.starts_with("v_cmpx") || name == "v_writelane_b32",
        Fields::Vintrp { .. } => false,
    }
}

fn is_cross_lane_or_side_effect_inst(st: &Structured, inst: &Inst) -> bool {
    if is_side_effect_root_inst(inst) || super::lower::reads_mask_as_data(st, inst) {
        return true;
    }
    let name = inst.name();
    match &inst.fields {
        Fields::Vintrp { .. } => true,
        Fields::Ds { .. } => name.starts_with("ds_swizzle") || name.contains("permute"),
        Fields::Image { .. } => !crate::ir::is_explicit_lod_or_load_image_op(name),
        Fields::Valu(v) => {
            v.dpp.is_some()
                || name.contains("lane")
                || name.starts_with("v_mbcnt")
                || name.starts_with("v_permlane")
                || name.starts_with("v_interp")
                || name.starts_with("v_movrel")
                || name.starts_with("v_swaprel")
                || v.src.iter().any(|o| {
                    matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1)
                        || matches!(*o, Operand::Const(251 | 252 | 254) | Operand::Attr { .. })
                })
        }
        _ => false,
    }
}

fn is_partial_or_accum_vgpr_dst(inst: &Inst) -> bool {
    let name = inst.name();
    if name.contains("_d16_") || name.ends_with("_d16") || name.contains("_d16_hi") {
        return true;
    }
    match &inst.fields {
        Fields::Valu(v) => {
            super::made::partial(name)
                || (v.opsel & 8) != 0
                || v.sdwa.is_some_and(|s| s.dst_sel < 6 && s.dst_unused == 2)
                || name.contains("mac_")
                || (name.starts_with("v_dot") && name.contains("c_"))
                || name.starts_with("v_swap")
                || name.starts_with("v_movrel")
        }
        Fields::Image { d16: true, .. } => true,
        Fields::Buffer { .. } | Fields::Image { .. } | Fields::Flat { .. } | Fields::Ds { .. } => {
            name.contains("atomic")
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_demand(
    p: &Program,
    st: &Structured,
    order: &[usize],
    rpo: &[usize],
    roots: &HashSet<Value>,
    left: &[crate::ir::Left],
    ways: &[Option<crate::ir::Way>],
    max_val: usize,
    use_bdd: bool,
    budget: usize,
) -> (Vec<Bool>, Option<Bools>) {
    let mut demand = vec![Bool::FALSE; max_val];
    for &v in roots {
        if (v.0 as usize) < max_val {
            demand[v.0 as usize] = Bool::TRUE;
        }
    }

    // Track whether block `b` lies inside any enclosing `ir::left` (`gone`) region independently of
    // `bools_opt`, so `use_bdd == false` or `node_limit` exhaustion never mistakes a `gone`-guarded
    // instruction for an unguarded full-dword kill.
    let in_left: Vec<bool> = (0..p.blocks.len())
        .map(|b| {
            left.iter()
                .any(|site| site.region[b] && rpo[site.block] != usize::MAX)
        })
        .collect();

    let mut bools_opt = use_bdd.then(|| st.bools.same_nodes());
    let node_limit = bools_opt
        .as_ref()
        .map_or(0, |b| b.node_count().saturating_add(budget));

    let stays = match &mut bools_opt {
        Some(bools) => compute_stays_bools(p, st, rpo, left, bools),
        None => vec![None; p.blocks.len()],
    };

    // Under `LARP_LOOP_EXIT`, a forward branch whose one target is an empty latch jumping back to a
    // loop header also takes the exit side when the iteration counter saturates.
    let loop_exit_on = super::loop_exit();
    let is_backedge_latch = |x: usize| -> bool {
        loop_exit_on
            && matches!(st.exits.get(x), Some(&LaneExit::Jump(t)) if rpo.get(t).copied().unwrap_or(usize::MAX) <= rpo.get(x).copied().unwrap_or(0))
    };

    let join_or = |bools: &mut Option<Bools>, cur: Bool, add: Bool| -> Bool {
        if add == Bool::FALSE || cur == Bool::TRUE || cur == add {
            return cur;
        }
        if cur == Bool::FALSE || add == Bool::TRUE {
            return add;
        }
        let Some(b) = bools.as_mut() else {
            return Bool::TRUE;
        };
        if b.node_count() > node_limit {
            return Bool::TRUE;
        }
        let r = b.or(cur, add);
        if b.node_count() > node_limit {
            Bool::TRUE
        } else {
            r
        }
    };

    // Seed all side-effecting instructions once before iterating.
    for &b in order {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if !is_side_effect_root_inst(inst) {
                continue;
            }
            let g_eff = match &mut bools_opt {
                Some(bools) => match (st.guards[b][i], stays[b]) {
                    (None, None) => None,
                    (Some(g), None) => Some(g),
                    (None, Some(s)) => Some(s),
                    (Some(g), Some(s)) => Some(bools.and(g, s)),
                },
                None => None,
            };
            let cross = is_cross_lane_or_side_effect_inst(st, inst)
                && !matches!(
                    inst.fields,
                    Fields::Buffer { .. } | Fields::Image { .. } | Fields::Flat { .. }
                );
            let op_regs = super::made::operands(p, inst);
            let partial = is_partial_or_accum_vgpr_dst(inst);
            for &(reg, rv) in &inst.reads {
                if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    continue;
                }
                if (rv.0 as usize) >= max_val {
                    continue;
                }
                let add = match reg {
                    Reg::V(_) if !cross && (op_regs.contains(&reg) || partial) => {
                        g_eff.unwrap_or(Bool::TRUE)
                    }
                    Reg::V(_) if !cross => {
                        // Non-operand old value of written VGPR on a store/atomic returning data:
                        // stores without return don't write VGPRs; returning atomics have `partial == true`.
                        Bool::TRUE
                    }
                    _ => Bool::TRUE,
                };
                let cur = demand[rv.0 as usize];
                demand[rv.0 as usize] = join_or(&mut bools_opt, cur, add);
            }
        }
    }

    loop {
        let mut changed = false;
        for &b in order.iter().rev() {
            let block = &p.blocks[b];
            for (i, inst) in block.insts.iter().enumerate().rev() {
                if inst.writes.is_empty() {
                    continue;
                }
                let mut d_out = Bool::FALSE;
                for &(_, w) in &inst.writes {
                    if let Some(&dw) = demand.get(w.0 as usize) {
                        d_out = join_or(&mut bools_opt, d_out, dw);
                    }
                }
                if d_out == Bool::FALSE {
                    continue;
                }
                let cross = is_cross_lane_or_side_effect_inst(st, inst);
                if cross || matches!(inst.fields, Fields::Sop { .. } | Fields::Smem { .. }) {
                    for &(reg, rv) in &inst.reads {
                        if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                            continue;
                        }
                        if let Some(slot) = demand.get_mut(rv.0 as usize)
                            && *slot != Bool::TRUE
                        {
                            *slot = Bool::TRUE;
                            changed = true;
                        }
                    }
                    continue;
                }

                // Pure per-lane vector or VMEM/DS/Global load instruction.
                let is_guarded = st.guards[b][i].is_some() || in_left[b];
                let g_eff = match &mut bools_opt {
                    Some(bools) if !bools.overflowed() && bools.node_count() <= node_limit => {
                        match (st.guards[b][i], stays[b], in_left[b]) {
                            (_, None, true) => None,
                            (None, None, false) => None,
                            (Some(g), None, false) => Some(g),
                            (None, Some(s), _) => Some(s),
                            (Some(g), Some(s), _) => {
                                let both = bools.and(g, s);
                                (!bools.overflowed() && bools.node_count() <= node_limit)
                                    .then_some(both)
                            }
                        }
                    }
                    _ => None,
                };
                let d_active = match (&mut bools_opt, g_eff) {
                    (Some(bools), Some(g))
                        if !bools.overflowed() && bools.node_count() <= node_limit =>
                    {
                        let act = bools.and(d_out, g);
                        if bools.overflowed() || bools.node_count() > node_limit {
                            d_out
                        } else {
                            act
                        }
                    }
                    _ => d_out,
                };
                let op_regs = super::made::operands(p, inst);
                let partial = is_partial_or_accum_vgpr_dst(inst);

                for &(reg, rv) in &inst.reads {
                    if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                        continue;
                    }
                    if (rv.0 as usize) >= max_val {
                        continue;
                    }
                    let add = match reg {
                        Reg::S(_) | Reg::Scc | Reg::ModeIeee => Bool::TRUE,
                        Reg::V(_) => {
                            let is_op = op_regs.contains(&reg) || partial;
                            let written_v = inst.write(reg);
                            let mut req = Bool::FALSE;
                            if is_op {
                                req = join_or(&mut bools_opt, req, d_active);
                            }
                            if let Some(w) = written_v {
                                let dw = demand.get(w.0 as usize).copied().unwrap_or(Bool::TRUE);
                                if !is_guarded {
                                    // True unguarded full-dword overwrite kills old register value
                                    // (unless `is_op` already demanded `d_active`).
                                } else if let (Some(bools), Some(g)) = (&mut bools_opt, g_eff)
                                    && !bools.overflowed()
                                    && bools.node_count() <= node_limit
                                {
                                    let not_g = bools.not(g);
                                    let outside = bools.and(dw, not_g);
                                    let take =
                                        if bools.overflowed() || bools.node_count() > node_limit {
                                            dw
                                        } else {
                                            outside
                                        };
                                    req = join_or(&mut bools_opt, req, take);
                                } else {
                                    // Guarded instruction without an available ROBDD guard
                                    // (`use_bdd == false` or `node_limit` reached): conservatively
                                    // preserve `dw` for inactive lanes.
                                    req = join_or(&mut bools_opt, req, dw);
                                }
                            } else if !is_op {
                                // Conservative fallback if a read VGPR was neither in `op_regs` nor written.
                                req = join_or(&mut bools_opt, req, d_active);
                            }
                            req
                        }
                    };
                    if add != Bool::FALSE {
                        let old = demand[rv.0 as usize];
                        let next = join_or(&mut bools_opt, old, add);
                        if next != old {
                            demand[rv.0 as usize] = next;
                            changed = true;
                        }
                    }
                }
            }

            // Propagate across PHIs in block `b`.
            for phi in &block.phis {
                let d_phi = demand.get(phi.value.0 as usize).copied().unwrap_or(Bool::FALSE);
                if d_phi == Bool::FALSE {
                    continue;
                }
                let is_vgpr = matches!(phi.reg, Reg::V(_));
                for (k, &q) in block.preds.iter().enumerate() {
                    if rpo.get(q).copied().unwrap_or(usize::MAX) == usize::MAX {
                        continue;
                    }
                    let Some(&arg) = phi.args.get(k) else {
                        continue;
                    };
                    if (arg.0 as usize) >= max_val {
                        continue;
                    }
                    let add = if !is_vgpr {
                        Bool::TRUE
                    } else if let Some(bools) = bools_opt.as_mut()
                        && bools.node_count() <= node_limit
                    {
                        let way = ways
                            .get(q)
                            .copied()
                            .flatten()
                            .is_some_and(|w| w.to == b);
                        let mut d_edge = if let LaneExit::Branch {
                            when,
                            taken,
                            not_taken,
                        } = st.exits[q]
                            && taken != not_taken
                            && rpo[taken] > rpo[q]
                            && rpo[not_taken] > rpo[q]
                            && !st.wide.contains(&q)
                            && !way
                            && !is_backedge_latch(taken)
                            && !is_backedge_latch(not_taken)
                        {
                            let cond = if taken == b { when } else { bools.not(when) };
                            bools.and(d_phi, cond)
                        } else {
                            d_phi
                        };
                        // Existentially quantify all atoms born inside the loop (`rpo >= rpo[b]`)
                        // whenever crossing a loop backedge `q -> b`.
                        if rpo[b] <= rpo[q] && d_edge != Bool::FALSE && d_edge != Bool::TRUE {
                            d_edge = bools.forget_from(d_edge, rpo[b]);
                        }
                        if bools.overflowed() {
                            Bool::TRUE
                        } else if bools.node_count() > node_limit {
                            if d_edge == Bool::FALSE {
                                Bool::FALSE
                            } else {
                                Bool::TRUE
                            }
                        } else {
                            d_edge
                        }
                    } else {
                        Bool::TRUE
                    };
                    if add != Bool::FALSE {
                        let old = demand[arg.0 as usize];
                        let next = join_or(&mut bools_opt, old, add);
                        if next != old {
                            demand[arg.0 as usize] = next;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed || bools_opt.as_ref().is_some_and(Bools::overflowed) {
            break;
        }
    }

    (demand, bools_opt)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeseClass {
    /// Guarded per-lane vector/memory instruction writing only `Reg::V(_)`.
    Vec { is_mem: bool },
    /// Pure unguarded scalar `Sop` or non-`MEMORY` `Smem` load that can be pre-emitted in `pre_bb`.
    Scalar,
    /// Barrier, wave op, LDS op, derivative op, store/atomic, unguarded vector op, or mask writer.
    Boundary,
}

#[allow(clippy::too_many_arguments)]
fn classify_sese_inst(
    p: &Program,
    st: &Structured,
    res: &Resources,
    scalar_addrs: &HashMap<Site, crate::resource::Address>,
    interps: &HashSet<Site>,
    exports: &HashSet<Site>,
    sections: Option<&HashMap<usize, wave::Section>>,
    mesh_alloc_idx: Option<usize>,
    excluded_values: &HashSet<Value>,
    excluded_sites: &HashSet<Site>,
    b: usize,
    i: usize,
) -> SeseClass {
    if mesh_alloc_idx == Some(i)
        || excluded_sites.contains(&(b, i))
        || interps.contains(&(b, i))
        || exports.contains(&(b, i))
    {
        return SeseClass::Boundary;
    }
    if let Some(secs) = sections
        && secs.iter().any(|(&start, sec)| i >= start && i < sec.end)
    {
        return SeseClass::Boundary;
    }
    let inst = &p.blocks[b].insts[i];
    if super::sites::Synthetic::of(&inst.machine).is_some() {
        return SeseClass::Boundary;
    }
    if inst
        .writes
        .iter()
        .chain(&inst.reads)
        .any(|&(_, v)| excluded_values.contains(&v))
    {
        return SeseClass::Boundary;
    }
    let name = inst.name();
    match &inst.fields {
        Fields::Sop { .. } => {
            if st.guards[b][i].is_some()
                || super::lower::reads_mask_as_data(st, inst)
                || name.starts_with("s_bcnt")
                || name.starts_with("s_ff")
                || name.starts_with("s_flbit")
                || name.starts_with("s_setpc")
                || name.starts_with("s_swappc")
                || name.starts_with("s_call")
                || name.starts_with("s_rfe")
                || name.starts_with("s_movrel")
                || name.starts_with("s_subvector")
                || name.starts_with("s_setreg")
                || name.starts_with("s_getreg")
                || name.contains("saveexec")
                || name.contains("atomic")
                || name.contains("store")
                || inst.writes.iter().any(|&(r, w)| {
                    matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1)
                        || r == Reg::ModeIeee
                        || st.masks.contains_key(&w)
                        || st.highs.contains_key(&w)
                        || st.scc_some.contains_key(&w)
                })
            {
                SeseClass::Boundary
            } else {
                SeseClass::Scalar
            }
        }
        Fields::Smem { cache, .. } => {
            if st.guards[b][i].is_some()
                || cache.glc
                || cache.dlc
                || res.waterfall.loads.contains(&(b, i))
                || !(name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword"))
                || (!name.starts_with("s_buffer_load_")
                    && scalar_addrs
                        .get(&(b, i))
                        .is_none_or(|a| a.param == MEMORY))
                || inst.writes.iter().any(|&(r, _)| !matches!(r, Reg::S(_)))
            {
                SeseClass::Boundary
            } else {
                SeseClass::Scalar
            }
        }
        Fields::Valu(v) => {
            let Some(g) = st.guards[b][i] else {
                return SeseClass::Boundary;
            };
            if g == Bool::TRUE
                || g == Bool::FALSE
                // A saved-mask SGPR read materializes a ballot, possibly exchanging halves.
                || mask_read_ends_run(st, inst)
                || v.dpp.is_some()
                || name.contains("lane")
                || name.starts_with("v_mbcnt")
                || name.starts_with("v_permlane")
                || name.starts_with("v_interp")
                || name.starts_with("v_movrel")
                || name.starts_with("v_swaprel")
                || name.starts_with("v_cmp")
                || v.src.iter().any(|o| {
                    matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1)
                        || matches!(*o, Operand::Const(251 | 252 | 254) | Operand::Attr { .. })
                })
                || inst.writes.is_empty()
                || !inst.writes.iter().all(|&(r, w)| {
                    matches!(r, Reg::V(_))
                        && !st.masks.contains_key(&w)
                        && !st.highs.contains_key(&w)
                })
            {
                SeseClass::Boundary
            } else {
                SeseClass::Vec { is_mem: false }
            }
        }
        Fields::Buffer { lds, .. } => {
            let Some(g) = st.guards[b][i] else {
                return SeseClass::Boundary;
            };
            if g == Bool::TRUE
                || g == Bool::FALSE
                || *lds
                || !(name.starts_with("buffer_load_") || name.starts_with("tbuffer_load_format_"))
                || inst.writes.is_empty()
                || !inst.writes.iter().all(|&(r, _)| matches!(r, Reg::V(_)))
            {
                SeseClass::Boundary
            } else {
                SeseClass::Vec { is_mem: true }
            }
        }
        Fields::Image { .. } => {
            let Some(g) = st.guards[b][i] else {
                return SeseClass::Boundary;
            };
            if g == Bool::TRUE
                || g == Bool::FALSE
                || !crate::ir::is_explicit_lod_or_load_image_op(name)
                || inst.writes.is_empty()
                || !inst.writes.iter().all(|&(r, _)| matches!(r, Reg::V(_)))
            {
                SeseClass::Boundary
            } else {
                SeseClass::Vec { is_mem: true }
            }
        }
        Fields::Sopp { .. }
        | Fields::Ds { .. }
        | Fields::Flat { .. }
        | Fields::Exp { .. }
        | Fields::Vintrp { .. } => SeseClass::Boundary,
    }
}

/// Partitions block `b` into profitable intra-block barrier-free SESE sub-regions sharing a single
/// non-trivial per-lane guard boolean `Bool`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sese_runs_in_block(
    p: &Program,
    st: &Structured,
    res: &Resources,
    scalar_addrs: &HashMap<Site, crate::resource::Address>,
    interps: &HashSet<Site>,
    exports: &HashSet<Site>,
    sections: Option<&HashMap<usize, wave::Section>>,
    mesh_alloc_idx: Option<usize>,
    excluded_values: &HashSet<Value>,
    excluded_sites: &HashSet<Site>,
    readers: &super::lower::Readers,
    plan: Option<&LiftPlan>,
    b: usize,
) -> HashMap<usize, SeseRun> {
    #[cfg(test)]
    HITS.set(HITS.get() + 1);
    let insts = &p.blocks[b].insts;
    let len = insts.len();
    let mut out = HashMap::new();
    if len == 0 {
        return out;
    }

    let classes: Vec<SeseClass> = (0..len)
        .map(|i| {
            classify_sese_inst(
                p,
                st,
                res,
                scalar_addrs,
                interps,
                exports,
                sections,
                mesh_alloc_idx,
                excluded_values,
                excluded_sites,
                b,
                i,
            )
        })
        .collect();

    // Helper: whether `v` written at `(b, k)` has any live reader outside `(b, start..end)`.
    let read_outside = |v: Value, start: usize, end: usize| -> bool {
        if let Some(pl) = plan
            && !pl.live_values.contains(&v)
        {
            return false;
        }
        if let Some(phi_users) = readers.phis.get(&v) {
            let any_live_phi = phi_users.iter().any(|pv| {
                plan.is_none_or(|pl| pl.live_values.contains(pv))
            });
            if any_live_phi {
                return true;
            }
        }
        if let Some(inst_users) = readers.insts.get(&v) {
            return inst_users
                .iter()
                .any(|&(ub, ui)| ub != b || ui < start || ui >= end);
        }
        false
    };

    let mut i = 0;
    while i < len {
        let SeseClass::Vec { is_mem: first_mem } = classes[i] else {
            i += 1;
            continue;
        };
        let g = st.guards[b][i].expect("Vec class requires guard");
        let start = i;
        let mut last_vec = i;
        let mut vec_count = 1usize;
        let mut mem_count = usize::from(first_mem);
        let mut vec_written: HashSet<Value> =
            insts[i].writes.iter().map(|w| w.1).collect();

        let mut j = i + 1;
        while j < len {
            match classes[j] {
                SeseClass::Boundary => break,
                SeseClass::Scalar => {
                    // Must not depend on any VGPR SSA value written earlier in this candidate run.
                    if insts[j].reads.iter().any(|&(_, rv)| vec_written.contains(&rv)) {
                        break;
                    }
                    j += 1;
                }
                SeseClass::Vec { is_mem } => {
                    if st.guards[b][j] != Some(g) {
                        break;
                    }
                    last_vec = j;
                    vec_count += 1;
                    mem_count += usize::from(is_mem);
                    vec_written.extend(insts[j].writes.iter().map(|w| w.1));
                    j += 1;
                }
            }
        }

        // Trim any trailing scalar instructions after `last_vec` so they execute in their normal
        // position after `join_bb`.
        let mut end = last_vec + 1;

        // Ensure no overwritten intermediate VGPR value inside `start..end` is read outside
        // `start..end` (truncate `end` before such an overwrite if ever encountered).
        loop {
            let mut latest_for_reg: HashMap<u8, Value> = HashMap::new();
            for (k, class) in classes.iter().enumerate().take(end).skip(start) {
                if matches!(class, SeseClass::Vec { .. }) {
                    for &(reg, w) in &insts[k].writes {
                        if let Reg::V(r) = reg {
                            latest_for_reg.insert(r, w);
                        }
                    }
                }
            }
            let mut bad_cut = None;
            let mut seen_reg: HashMap<u8, Value> = HashMap::new();
            for (k, class) in classes.iter().enumerate().take(end).skip(start) {
                if !matches!(class, SeseClass::Vec { .. }) {
                    continue;
                }
                for &(reg, w) in &insts[k].writes {
                    if let Reg::V(r) = reg {
                        if let Some(prev_w) = seen_reg.get(&r).copied()
                            && latest_for_reg.get(&r) != Some(&prev_w)
                            && read_outside(prev_w, start, end)
                        {
                            bad_cut = Some(k);
                            break;
                        }
                        seen_reg.insert(r, w);
                    }
                }
                if bad_cut.is_some() {
                    break;
                }
            }
            let Some(cut) = bad_cut else { break };
            // Shrink `end` to the last `Vec` before `cut`.
            let prev_vec = (start..cut)
                .rev()
                .find(|&k| matches!(classes[k], SeseClass::Vec { .. }));
            let Some(pv) = prev_vec else {
                end = start;
                break;
            };
            end = pv + 1;
            vec_count = (start..end)
                .filter(|&k| matches!(classes[k], SeseClass::Vec { .. }))
                .count();
            mem_count = (start..end)
                .filter(|&k| matches!(classes[k], SeseClass::Vec { is_mem: true }))
                .count();
        }

        if end > start && (mem_count >= 1 || vec_count >= 4) {
            let mut scalar_indices = Vec::new();
            let mut vec_indices = Vec::new();
            let mut first_writer: HashMap<u8, (usize, Option<Value>)> = HashMap::new();
            let mut final_writer: HashMap<u8, Value> = HashMap::new();
            let mut all_vec_writes: Vec<Value> = Vec::new();

            for (k, class) in classes.iter().enumerate().take(end).skip(start) {
                match class {
                    SeseClass::Scalar => scalar_indices.push(k),
                    SeseClass::Vec { .. } => {
                        vec_indices.push(k);
                        for &(reg, w) in &insts[k].writes {
                            let Reg::V(r) = reg else { continue };
                            first_writer
                                .entry(r)
                                .or_insert_with(|| (k, insts[k].read(Reg::V(r))));
                            final_writer.insert(r, w);
                            all_vec_writes.push(w);
                        }
                    }
                    SeseClass::Boundary => unreachable!(),
                }
            }

            let mut modified_regs: Vec<u8> = final_writer.keys().copied().collect();
            modified_regs.sort_unstable();
            let mut live_outs = Vec::new();
            let mut live_out_vals = HashSet::new();
            for r in modified_regs {
                let last_v = final_writer[&r];
                if read_outside(last_v, start, end) {
                    let (first_k, init_old) = first_writer[&r];
                    let old_is_dead = init_old.is_none()
                        || plan.is_some_and(|pl| pl.dead_old_vgpr.contains(&(b, first_k, r)));
                    live_outs.push((r, last_v, init_old, old_is_dead));
                    live_out_vals.insert(last_v);
                }
            }
            let internal_only: Vec<Value> = all_vec_writes
                .into_iter()
                .filter(|v| !live_out_vals.contains(v))
                .collect();

            out.insert(
                start,
                SeseRun {
                    end,
                    first_vec: vec_indices[0],
                    scalar_indices,
                    vec_indices,
                    live_outs,
                    internal_only,
                },
            );
            i = end;
        } else {
            i = end.max(start + 1);
        }
    }

    out
}
