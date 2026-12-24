//! Mesh memory fences and same-block widening of read-only raw SRV loads.
//! Neither pass edits edges, terminators or the set of blocks.

use super::*;

const BARRIER_SYNC: u32 = 1;
const UAV: u32 = 2 | 4;
const TGSM: u32 = 8;

#[derive(Clone, Copy)]
struct Load {
    id: u32,
    pos: usize,
    func: u32,
    handle: V,
    base: [Option<V>; 2],
    table_index: bool,
    offset: u32,
    width: u32,
    limit: u32,
    // Fixed tables may cross shared-memory atomics. Dynamic views may not.
    atomic_region: Option<usize>,
}

impl Load {
    fn key(self) -> (u32, V, bool, [Option<V>; 2], u32) {
        (self.func, self.handle, self.table_index, self.base, self.offset)
    }
}

impl Module {
    pub(super) fn is_tgsm(&self, ptr: V) -> bool {
        matches!(self.types[self.type_of(ptr).0 as usize], TypeDef::Ptr(_, 3))
    }

    // Include reads too: a write following a sync must not race an earlier
    // read. Unknown effects conservatively keep both classes of fence.
    pub(super) fn mesh_access(&self, id: u32, effects: &[Effect]) -> u32 {
        match &self.insts[id as usize].op {
            Op::Load(p) | Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                if self.is_tgsm(*p) {
                    TGSM
                } else if self.class(effects, id) == Effect::Pure {
                    0
                } else {
                    UAV | TGSM
                }
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                match name {
                    "dx.op.barrier"
                    | "dx.op.setMeshOutputCounts"
                    | "dx.op.emitIndices"
                    | "dx.op.storeVertexOutput.f32"
                    | "dx.op.storeVertexOutput.i32"
                    | "dx.op.storePrimitiveOutput.f32"
                    | "dx.op.storePrimitiveOutput.i32" => 0,
                    _ if name.starts_with("dx.op.atomic")
                        || name.starts_with("dx.op.rawBufferStore.")
                        || name.starts_with("dx.op.bufferStore.")
                        || name.starts_with("dx.op.textureStore.") =>
                    {
                        UAV
                    }
                    _ => match effects[*f as usize] {
                        Effect::Pure | Effect::Lanes => 0,
                        Effect::Reads if args.get(1).is_some_and(|&h| self.read_only_handle(h)) => {
                            0
                        }
                        Effect::Reads => UAV,
                        Effect::Writes => UAV | TGSM,
                    },
                }
            }
            _ => 0,
        }
    }

    /// Keep mesh rendezvous (including those around setMeshOutputCounts).
    /// A fence is redundant only when no path to it accesses that memory.
    pub(super) fn pass_barrier(&mut self) -> bool {
        let Some(&barrier) = self.func_ids.get("dx.op.barrier") else {
            return false;
        };
        let effects = self.effects();
        let reached = self.reached();
        let mut incoming = vec![0; self.blocks.len()];
        let mut outgoing = vec![0; self.blocks.len()];
        let mut work = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if reached[b] {
                for &id in &block.body {
                    outgoing[b] |= self.mesh_access(id, &effects);
                }
                if outgoing[b] != 0 {
                    work.push(b);
                }
            }
        }
        // A back edge can bring a later access to the first barrier in
        // a loop. Each outgoing bit can enter the worklist only once.
        while let Some(b) = work.pop() {
            for &next in successors(self.blocks[b].term).iter() {
                incoming[next] |= outgoing[b];
                if incoming[next] & !outgoing[next] != 0 {
                    outgoing[next] |= incoming[next];
                    work.push(next);
                }
            }
        }
        let mut changed = false;
        for (b, mut seen) in incoming.into_iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let mut remove = Vec::new();
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let op = &self.insts[id as usize].op;
                if let Op::Call(f, args) = op
                    && *f == barrier
                    && args.len() == 2
                    && self.int_k(args[0]) == Some((32, 80))
                    && let Some((32, mode @ 1..=15)) = self.int_k(args[1])
                {
                    let mode = mode as u32;
                    let keep = mode & (BARRIER_SYNC | seen);
                    // DXIL requires a memory fence with execution sync.
                    if keep == mode || keep == BARRIER_SYNC {
                        continue;
                    }
                    if keep == 0 {
                        remove.push(id);
                    } else {
                        let flags = self.i32(keep);
                        if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                            args[1] = flags;
                        }
                    }
                    changed = true;
                } else {
                    seen |= self.mesh_access(id, &effects);
                }
            }
            if !remove.is_empty() {
                // Collected in body order above; consume it in one linear pass.
                let mut next_remove = 0;
                self.blocks[b].body.retain(|id| {
                    if remove.get(next_remove) == Some(id) {
                        next_remove += 1;
                        false
                    } else {
                        true
                    }
                });
                debug_assert_eq!(next_remove, remove.len());
            }
        }
        changed
    }

    /// A read may pass an LDS write, but never a barrier, discard, UAV
    /// write, unknown effect, or a store to an unrecognized address space.
    fn cuts_segment(&self, id: u32, effects: &[Effect]) -> bool {
        match self.insts[id as usize].op {
            Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => !self.is_tgsm(p),
            Op::Call(f, _) => effects[f as usize] == Effect::Writes,
            _ => false,
        }
    }

    // Split a dynamic view shift from the constant displacement. Only
    // remove a clamp or overflow guard when it cannot change the sum.
    fn srv_address(&self, mut v: V) -> ([Option<V>; 2], u32) {
        if let V::Inst(i) = v
            && let Op::Call(f, args) = &self.insts[i as usize].op
            && let Some((x, cap)) = self.umin_args(*f, args)
            && let Some((32, limit)) = self.int_k(cap)
            && u64::from(self.known_u32_max(x, 12)) <= limit
        {
            v = x;
        }
        if let V::Inst(i) = v
            && let Op::Select(V::Inst(c), x, sum @ V::Inst(j)) = self.insts[i as usize].op
            && let Op::Cmp(pred::IULT, lhs, shift) = self.insts[c as usize].op
            && lhs == sum
            && let Op::Bin(Bin::Add, a, b) = self.insts[j as usize].op
            && ((a == x && b == shift) || (a == shift && b == x))
            && self.known_u32_max(x, 12).checked_add(self.known_u32_max(shift, 12)).is_some()
        {
            v = sum;
        }
        let (base, offset) = self.decompose_raw_offset(v);
        if let Some(V::Inst(i)) = base
            && let Op::Bin(Bin::Add, x, y) = self.insts[i as usize].op
        {
            let (a, dx) = self.decompose_raw_offset(x);
            let (b, dy) = self.decompose_raw_offset(y);
            let mut terms = [a, b];
            terms.sort_unstable();
            return (terms, offset.wrapping_add(dx).wrapping_add(dy));
        }
        ([None, base], offset)
    }

    // Match the two arms emitted by view_shift_bounded. The live shift
    // table contains dword biases (or the aligned structure marker). Only
    // a signed-negative list word encodes a byte position in the heap view.
    fn listed_bias(&self, v: V, ff: &FixedFuncs) -> bool {
        let inst = |v| match v {
            V::Inst(i) => Some(&self.insts[i as usize].op),
            _ => None,
        };
        let table = |v, slot| {
            matches!(inst(v), Some(Op::Extract(V::Inst(i), 0))
                if self.raw_table_slot(*i, ff) == Some(u64::from(slot))
                    && matches!(&self.insts[*i as usize].op, Op::Call(_, a)
                        if self.is_undef(a[3]) && self.known_align(a[2], 12) >= 4
                            && self.raw_load_mask(a).is_some_and(|mask| mask & 1 != 0)))
        };
        if table(v, SLOT_SHIFTS) {
            return true;
        }
        let Some(&Op::Select(cond, bytes, bias)) = inst(v) else { return false };
        let Some(&Op::Cmp(pred::SLT, entry, zero)) = inst(cond) else { return false };
        let Some(&Op::Bin(Bin::Or, units, place)) = inst(bytes) else { return false };
        let Some(&Op::Bin(Bin::Shl, word, four)) = inst(units) else { return false };
        let Some(&Op::Bin(Bin::And, high, mask)) = inst(place) else { return false };
        let Some(&Op::Bin(Bin::LShr, source, count)) = inst(high) else { return false };
        let bits = crate::emit::shader::BYTES_PLACE;
        let shift = bits.trailing_zeros() - 2;
        entry == word && entry == source && table(entry, SLOT_TABLES) && table(bias, SLOT_SHIFTS)
            && self.int_k(zero) == Some((32, 0))
            && self.int_k(four) == Some((32, 4))
            && self.int_k(count) == Some((32, u64::from(shift)))
            && self.int_k(mask) == Some((32, u64::from(bits >> shift)))
    }

    fn user_data_word(&self, x: V, ff: &FixedFuncs) -> bool {
        let V::Inst(i) = x else { return false };
        let Op::Extract(V::Inst(load), lane @ 0..=3) = self.insts[i as usize].op else { return false };
        let Op::Call(f, a) = &self.insts[load as usize].op else { return false };
        if self.funcs[*f as usize].name != "dx.op.cbufferLoadLegacy.i32" {
            return false;
        }
        let Some((32, row)) = a.get(2).and_then(|&v| self.int_k(v)) else { return false };
        if !self.table_offsets.iter().any(|&i| u64::from(i) == row * 4 + u64::from(lane)) {
            return false;
        }
        let Some(&V::Inst(ann)) = a.get(1) else { return false };
        let Op::Call(g, args) = &self.insts[ann as usize].op else { return false };
        let Some(&V::Inst(binding)) = args.get(1) else { return false };
        let Op::Call(h, made) = &self.insts[binding as usize].op else { return false };
        Some(*g) == ff.annotate && Some(*h) == ff.binding
            && self.binding_slot(made, crate::emit::shader::USER_DATA_SPACE, 2) == Some(0)
    }

    // ((x + 32*k) >> 5) << 2 = ((x >> 5) << 2) + 4*k only
    // when the inner addition cannot wrap. Keep this key distinct from an unscaled byte base.
    fn table_index(&self, off: V, id: u32, ff: &FixedFuncs) -> Option<(V, u32)> {
        let V::Inst(i) = off else { return None };
        let Op::Bin(Bin::Shl, V::Inst(j), two) = self.insts[i as usize].op else { return None };
        let Op::Bin(Bin::LShr, addr, five) = self.insts[j as usize].op else { return None };
        if self.int_k(two) != Some((32, 2)) || self.int_k(five) != Some((32, 5)) {
            return None;
        }
        let (base, delta) = self.decompose_raw_offset(addr);
        let x = base?;
        if delta % 32 != 0 {
            return None;
        }
        // For t252 the host writes scratch list offsets times eight to
        // table dwords in b0. A normal scratch chunk is 4 MiB, so adding
        // a nearby entry cannot wrap. Arbitrary constants have no such bound.
        const MAX_LIST_DELTA: u32 = 4096;
        if self.known_u32_max(x, 12).checked_add(delta).is_none()
            && (delta > MAX_LIST_DELTA
                || self.raw_table_slot(id, ff) != Some(u64::from(SLOT_TABLES))
                || !self.user_data_word(x, ff))
        {
            return None;
        }
        Some((x, delta / 8))
    }

    fn srv_load(&self, id: u32, pos: usize, used: u32, ff: &FixedFuncs, region: usize, extended: bool) -> Option<Load> {
        let Op::Call(func, args) = &self.insts[id as usize].op else {
            return None;
        };
        let f = &self.funcs[*func as usize];
        if f.attr != Some(Attr::ReadOnly)
            || !matches!(
                f.name.as_str(),
                "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
            )
        {
            return None;
        }
        let width = match self.raw_load_mask(args)? {
            1 => 1,
            3 => 2,
            7 => 3,
            _ => return None,
        };
        if used == 0 || used > width || !self.is_undef(args[3]) {
            return None;
        }
        let (32, align @ (4 | 8 | 16)) = self.int_k(args[5])? else {
            return None;
        };
        let handle = args[1];
        let heap = self.func_ids.get("dx.op.createHandleFromHeap").copied();
        let kind = self.coalesce_handle_kind(handle, ff, heap, true)?;
        // Use the effective address. Two separate clamps (or guarded
        // view shifts) can turn consecutive addresses into equal ones.
        let off = args[2];
        let (base, offset) = if extended {
            self.srv_address(off)
        } else {
            // Keep the original single-base, signed-offset proof on
            // hosts without the extended widening pass.
            if kind == CoalesceHandle::DynamicView
                || self.known_u32_max(off, 12) > 0x7fff_ffc0
                || u64::from(self.known_align(off, 12)) < align
            {
                return None;
            }
            let (base, offset) = self.decompose_raw_offset(off);
            ([None, base], offset)
        };
        // Equal modular bases prove adjacency only modulo 2^32. Bound the
        // last lane from the first address or stay inside an aligned group.
        let max = if u64::from(self.known_align(off, 12)) >= align {
            self.known_u32_max(off, 12)
        } else {
            if align != 4 || offset % 4 != 0 {
                return None;
            }
            let mut bound = offset;
            for term in base.into_iter().flatten() {
                let cap = if self.listed_bias(term, ff) {
                    crate::emit::shader::CONSTANTS_REACH as u32
                } else if self.known_align(term, 12) >= 4 {
                    self.known_u32_max(term, 12)
                } else {
                    return None;
                };
                bound = bound.checked_add(cap)?;
            }
            bound
        };
        let room = 1 + (u32::MAX - max) / 4;
        let limit = match kind {
            CoalesceHandle::HostTable | CoalesceHandle::DynamicView => {
                let group = base.into_iter().flatten()
                    .map(|v| self.known_align(v, 12)).fold(16, u32::min);
                room.max((group - offset % group) / 4).min(4)
            }
            CoalesceHandle::AlignedGranule16 => {
                if base.into_iter().flatten().any(|v| self.known_align(v, 12) < 16) {
                    return None;
                }
                4 - (offset % 16) / 4
            }
        };
        let index = if extended && kind == CoalesceHandle::HostTable {
            self.table_index(off, id, ff)
        } else {
            None
        };
        let (base, offset) = index.map_or((base, offset), |(x, k)| ([None, Some(x)], k));
        Some(Load {
            table_index: index.is_some(),
            id,
            pos,
            func: *func,
            handle,
            base,
            offset,
            width,
            limit,
            atomic_region: (kind == CoalesceHandle::DynamicView).then_some(region),
        })
    }

    /// Widen contiguous x1/x2/x3 reads without speculating across edges.
    pub(super) fn deschoist_merge_srv_loads(&mut self) -> bool {
        self.merge_srv_segments(crate::emit::host_nvidia())
    }

    fn merge_srv_segments(&mut self, extended: bool) -> bool {
        if self.blocks.is_empty()
            || !self
                .funcs
                .iter()
                .any(|f| f.name.starts_with("dx.op.rawBufferLoad."))
        {
            return false;
        }
        let effects = self.effects();
        let ff = self.fixed_funcs();
        let tree = self.dominator_tree();
        // One past the highest extracted lane. The status field and
        // aggregate uses (including phis) disqualify the entire load.
        let mut used = vec![0u32; self.insts.len()];
        let mut defs = vec![None; self.insts.len()];
        for &b in &tree.order {
            let block = &self.blocks[b];
            for &id in &block.phis {
                defs[id as usize] = Some((b, 0));
            }
            for (pos, &id) in block.body.iter().enumerate() {
                defs[id as usize] = Some((b, pos + 1));
            }
            for &id in block.phis.iter().chain(&block.body) {
                match &self.insts[id as usize].op {
                    Op::Extract(V::Inst(src), lane) if *lane < 4 => {
                        let n = &mut used[*src as usize];
                        *n = (*n).max(lane + 1);
                    }
                    op => for_each_operand(op, |v| {
                        if let V::Inst(src) = v {
                            used[src as usize] = u32::MAX;
                        }
                    }),
                }
            }
            if let Some(Term::CondBr(V::Inst(src), ..)) = block.term {
                used[src as usize] = u32::MAX;
            }
        }

        let mut rewrite = vec![None; self.insts.len()];
        let mut changed = false;
        let mut segment = Vec::new();
        for &b in &tree.order {
            let mut start = 0;
            while start < self.blocks[b].body.len() {
                segment.clear();
                let body = &self.blocks[b].body;
                let mut region = 0;
                while start < body.len() {
                    let pos = start;
                    start += 1;
                    let id = body[pos];
                    if self.cuts_segment(id, &effects) {
                        break;
                    }
                    if matches!(self.insts[id as usize].op, Op::AtomicRmw(..) | Op::CmpXchg(..)) {
                        region = start;
                    }
                    if let Some(load) = self.srv_load(id, pos, used[id as usize], &ff, region, extended) {
                        segment.push(load);
                    }
                }
                if segment.len() < 2 {
                    continue;
                }
                segment.sort_unstable_by_key(|load| (load.key(), load.pos));
                for (i, &first) in segment.iter().enumerate() {
                    if rewrite[first.id as usize].is_some() || first.width >= first.limit {
                        continue;
                    }
                    // Earliest legal insertion point. A phi is available at
                    // entry; other blocks must dominate this one.
                    let mut earliest = 0;
                    for_each_operand(&self.insts[first.id as usize].op, |v| {
                        if let V::Inst(src) = v {
                            match defs[src as usize] {
                                Some((block, after)) if block == b => {
                                    earliest = earliest.max(after)
                                }
                                Some((block, _)) if dominates(&tree.idom, block, b) => {}
                                _ => earliest = usize::MAX,
                            }
                        }
                    });
                    if earliest > first.pos {
                        continue;
                    }
                    let mut anchor = first.pos;
                    let mut width = first.width;
                    let mut merged = false;
                    for next in &segment[i + 1..] {
                        if width == first.limit {
                            break;
                        }
                        let Some(want) = first.offset.checked_add(4 * width) else {
                            break;
                        };
                        let key = (first.func, first.handle, first.table_index, first.base, want);
                        if next.key() > key {
                            break;
                        }
                        // Overlapping reads also form a contiguous interval.
                        // Require a common byte residue and a proven end lane.
                        if next.key() != key && (!extended
                            || next.offset >= want
                            || (want - next.offset) % 4 != 0)
                        {
                            continue;
                        }
                        let lane = (next.offset - first.offset) / 4;
                        // Avoid keeping a widened list vector live across long stretches of ALU.
                        const MAX_TABLE_SPAN: usize = 64;
                        if first.table_index && first.pos.abs_diff(next.pos) > MAX_TABLE_SPAN {
                            continue;
                        }
                        if next.atomic_region != first.atomic_region
                            || next.pos < earliest
                            || rewrite[next.id as usize].is_some()
                            || lane + next.width > first.limit
                        {
                            continue;
                        }
                        rewrite[next.id as usize] = Some((first.id, lane));
                        width = width.max(lane + next.width);
                        anchor = anchor.min(next.pos);
                        merged = true;
                    }
                    if !merged {
                        continue;
                    }
                    // The old anchor is one of the removed calls. Swapping
                    // leaves all other positions valid for the next group.
                    self.blocks[b].body.swap(first.pos, anchor);
                    let mask = self.i8((1 << width) - 1);
                    if let Op::Call(_, args) = &mut self.insts[first.id as usize].op {
                        args[4] = mask;
                    }
                    changed = true;
                }
            }
        }
        if changed {
            for block in &mut self.blocks {
                block.body.retain(|&id| rewrite[id as usize].is_none());
                for &id in &block.body {
                    let op = &mut self.insts[id as usize].op;
                    if let Op::Extract(V::Inst(src), lane) = op
                        && let Some((wide, base)) = rewrite[*src as usize]
                    {
                        *src = wide;
                        *lane += base;
                    }
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Rmw;
    use crate::emit::shader::Shader;

    fn shared(s: &mut Shader) -> V {
        s.lds_dwords = 16;
        let lds = s.lds();
        let zero = s.m.i32(0);
        s.m.element(s.entry, lds, zero)
    }

    fn barrier(s: &mut Shader, mode: u32) -> V {
        let flags = s.m.i32(mode);
        s.op(
            s.entry,
            "barrier",
            Attr::NoDuplicate,
            s.t.void,
            80,
            &[flags],
        )
    }

    fn store_uav(s: &mut Shader, b: usize, v: V) {
        let h = s.root_uav_handle(0);
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[h, zero, undef, v, undef, undef, undef, mask, align],
        );
    }

    fn args(m: &Module, v: V) -> &[V] {
        let V::Inst(i) = v else {
            panic!("expected instruction, got {v:?}")
        };
        let Op::Call(_, args) = &m.insts[i as usize].op else {
            panic!("expected call {i}")
        };
        args
    }

    #[test]
    fn mesh_keeps_sync_and_fences_only_the_memory_in_use() {
        for (lds, uav, expected) in [(true, false, 9), (false, true, 3), (true, true, 11)] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let one = s.m.i32(1);
            if lds {
                let ptr = shared(&mut s);
                s.m.store(b, ptr, one);
            }
            if uav {
                store_uav(&mut s, b, one);
            }
            let bar = barrier(&mut s, 11);
            store_uav(&mut s, b, one);
            s.m.terminate(b, Term::Ret);
            s.m.pass_barrier();
            assert_eq!(s.m.int_k(args(&s.m, bar)[1]), Some((32, expected)));
            assert_eq!(s.m.blocks.len(), 1);
        }
    }

    #[test]
    fn mesh_retains_loop_carried_writes_and_never_emits_sync_alone() {
        for back_edge in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let ptr = shared(&mut s);
            let one = s.m.i32(1);
            s.m.store(b, ptr, one);
            let bar = barrier(&mut s, 11);
            let tail = s.m.new_block();
            s.m.terminate(b, Term::Br(tail));
            store_uav(&mut s, tail, one);
            s.m.terminate(tail, if back_edge { Term::Br(b) } else { Term::Ret });
            s.m.pass_barrier();
            assert_eq!(
                s.m.int_k(args(&s.m, bar)[1]),
                Some((32, if back_edge { 11 } else { 9 }))
            );
            assert_eq!(s.m.blocks.len(), 2);
        }
        let mut s = Shader::new(false);
        let bar = barrier(&mut s, 9);
        let redundant = barrier(&mut s, 2);
        s.m.terminate(s.entry, Term::Ret);
        s.m.pass_barrier();
        assert_eq!(s.m.int_k(args(&s.m, bar)[1]), Some((32, 9)));
        assert!(
            s.m.blocks[s.entry]
                .body
                .iter()
                .all(|&id| V::Inst(id) != redundant)
        );
    }

    #[test]
    fn mesh_prunes_many_redundant_barriers_in_body_order() {
        let mut s = Shader::new(false);
        let b = s.entry;
        for _ in 0..128 {
            barrier(&mut s, 2);
        }
        s.m.terminate(b, Term::Ret);

        assert!(s.m.pass_barrier());
        assert!(s.m.blocks[b].body.is_empty());
    }

    /// Run with `cargo test -p larp-shader --lib bench_redundant_mesh_barrier_pruning -- --ignored --nocapture`.
    #[test]
    #[ignore = "focused shader-optimizer scaling benchmark"]
    fn bench_redundant_mesh_barrier_pruning() {
        use std::time::Instant;

        for count in [128usize, 512, 2048, 4096] {
            let start = Instant::now();
            let rounds = 8;
            for _ in 0..rounds {
                let mut s = Shader::new(false);
                let b = s.entry;
                for _ in 0..count {
                    barrier(&mut s, 2);
                }
                s.m.terminate(b, Term::Ret);
                assert!(s.m.pass_barrier());
                assert!(s.m.blocks[b].body.is_empty());
            }
            eprintln!(
                "{count} redundant barriers: {:?}/run",
                start.elapsed() / rounds
            );
        }
    }

    #[test]
    fn scalar_coalescing_keeps_declared_alignment_without_d2() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(SLOT_TABLES);
        // The shifted offset is 16-byte aligned, but LOADS alone does not
        // fold the shift. The scalar pass can use the load's alignment.
        let n = s.m.i32(32);
        let one = s.m.i32(1);
        let four = s.m.i32(4);
        let base = s.m.bin(b, Bin::LShr, n, one);
        let next = s.m.bin(b, Bin::Add, base, four);
        let low = s.raw_buffer_load_i32(b, h, base, 1, 16, true);
        let high = s.raw_buffer_load_i32(b, h, next, 1, 4, true);
        s.m.extract(b, low, 0);
        let lane = s.m.extract(b, high, 0);
        s.m.terminate(b, Term::Ret);

        assert!(!s.m.deschoist_merge_srv_loads());
        s.m.optimise_shader(LOADS, false, false);
        assert_eq!(s.m.int_k(args(&s.m, low)[4]), Some((8, 3)));
        assert_eq!(s.m.int_k(args(&s.m, low)[5]), Some((32, 16)));
        assert!(
            matches!(lane, V::Inst(i) if matches!(s.m.insts[i as usize].op, Op::Extract(v, 1) if v == low))
        );
    }

    #[test]
    fn contiguous_vectors_remap_every_lane_and_preserve_alignment() {
        for (lo, hi, offset, align) in [(3, 3, 8, 8), (7, 1, 12, 16), (1, 7, 4, 4)] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_TABLES);
            let zero = s.m.i32(0);
            let off = s.m.i32(offset);
            let a = s.raw_buffer_load_i32(b, h, zero, lo, align, true);
            s.m.extract(b, a, 0);
            let z = s.raw_buffer_load_i32(b, h, off, hi, 4, true);
            for lane in 0..hi.count_ones() {
                s.m.extract(b, z, lane);
            }
            s.m.terminate(b, Term::Ret);
            assert!(s.m.deschoist_merge_srv_loads());
            assert_eq!(s.m.int_k(args(&s.m, a)[4]), Some((8, 15)));
            assert_eq!(s.m.int_k(args(&s.m, a)[5]), Some((32, u64::from(align))));
            let lanes: Vec<_> = s.m.blocks[b]
                .body
                .iter()
                .filter_map(|&id| {
                    assert_ne!(V::Inst(id), z);
                    match s.m.insts[id as usize].op {
                        Op::Extract(v, lane) => {
                            assert_eq!(v, a);
                            Some(lane)
                        }
                        _ => None,
                    }
                })
                .collect();
            assert_eq!(
                lanes,
                [0].into_iter().chain(offset / 4..4).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn descending_load_dominates_early_extract_across_lds_writes() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let ptr = shared(&mut s);
        let h = s.root_srv_handle(SLOT_TABLES);
        let zero = s.m.i32(0);
        let four = s.m.i32(4);
        let high = s.raw_buffer_load_i32(b, h, four, 1, 4, true);
        let early = s.m.extract(b, high, 0);
        s.m.store(b, ptr, early);
        s.m.atomic(b, Rmw::Add, ptr, early);
        s.m.cmpxchg(b, ptr, zero, early);
        let low = s.raw_buffer_load_i32(b, h, zero, 1, 4, true);
        s.m.extract(b, low, 0);
        s.m.terminate(b, Term::Ret);
        assert!(s.m.deschoist_merge_srv_loads());
        let pos = |v| s.m.blocks[b].body.iter().position(|&id| V::Inst(id) == v);
        assert!(pos(low).expect("wide load") < pos(early).expect("extract"));
        assert!(pos(high).is_none());
        assert_eq!(s.m.int_k(args(&s.m, low)[4]), Some((8, 3)));
        assert!(
            matches!(s.m.insts[s.m.blocks[b].body[pos(early).unwrap()] as usize].op, Op::Extract(v, 1) if v == low)
        );
        assert_eq!(s.m.blocks.len(), 1);
    }

    #[test]
    fn finished_dxil_respects_d2_switch_on_both_hosts() {
        use crate::emit::container::SigElement;
        use crate::emit::lower::TEST_HOST_WAVE32;
        use crate::emit::shader::{LISTING, Mesh};
        use crate::emit::validator::Validator;
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _reset = Reset(TEST_HOST_WAVE32.get());
        let mut validator = Validator::load(Validator::default_path().as_deref());
        if std::env::var_os("LARP_DXIL").is_some() {
            assert!(validator.is_ok(), "explicit validator did not load");
        }
        let enabled = crate::emit::shader_d2();
        if std::env::var_os("LARP_SHADER_D2").is_none() {
            assert!(!enabled, "D2 must remain opt-in by default");
        }
        for wave in [32, 64] {
            TEST_HOST_WAVE32.set(Some(wave == 32));
            for mesh in [false, true] {
                let mut s = Shader::new(false);
                let b = s.entry;
                s.threads = Some([wave, 1, 1]);
                let n = s.m.i32(wave);
                if mesh {
                    s.mesh = Some(Mesh {
                        max_vertices: wave,
                        max_primitives: wave,
                        topology: 2,
                    });
                    s.outputs.push(SigElement {
                        name: "SV_Position".into(),
                        index: 0,
                        kind: 3,
                        comp: 9,
                        interp: 0,
                        row: Some(0),
                        col: 0,
                        cols: 4,
                        usage: 15,
                        half: false,
                    });
                    s.op(
                        b,
                        "setMeshOutputCounts",
                        Attr::NoUnwind,
                        s.t.void,
                        168,
                        &[n, n],
                    );
                } else {
                    s.wave_size = Some(wave);
                }
                let tid = s.op(
                    b,
                    "flattenedThreadIdInGroup.i32",
                    Attr::ReadNone,
                    s.t.i32,
                    96,
                    &[],
                );
                s.lds_dwords = wave;
                let lds = s.lds();
                let ptr = s.m.element(b, lds, tid);
                let h = s.root_srv_handle(SLOT_TABLES);
                let zero = s.m.i32(0);
                let (at, mask, align) = if wave == 32 {
                    (8, 3u8, 8)
                } else {
                    (12, 1u8, 4)
                };
                let offset = s.m.i32(at);
                let high = s.raw_buffer_load_i32(b, h, offset, mask, align, true);
                let early = s.m.extract(b, high, mask.count_ones() - 1);
                s.m.store(b, ptr, early);
                s.m.atomic(b, Rmw::Add, ptr, early);
                s.m.cmpxchg(b, ptr, zero, early);
                let low = s.raw_buffer_load_i32(b, h, zero, (1 << (at / 4)) - 1, 16, true);
                let late = s.m.extract(b, low, 0);
                barrier(&mut s, 11);
                s.m.store(b, ptr, late);
                if mesh {
                    let z = s.m.f32(0);
                    for col in 0..4 {
                        let c = s.m.i8(col);
                        s.op(
                            b,
                            "storeVertexOutput.f32",
                            Attr::NoUnwind,
                            s.t.void,
                            171,
                            &[zero, zero, c, z, tid],
                        );
                    }
                    s.op(
                        b,
                        "emitIndices",
                        Attr::NoUnwind,
                        s.t.void,
                        169,
                        &[tid, zero, zero, zero],
                    );
                }
                s.m.terminate(b, Term::Ret);
                let mut dxil = s.finish();
                let listing = LISTING.with_borrow(Clone::clone);
                assert_eq!(listing.matches("block ").count(), 1, "{listing}");
                assert_eq!(
                    listing.matches("Int(139)").count(),
                    if enabled { 1 } else { 2 },
                    "{listing}"
                );
                let mode = if enabled && mesh { 9 } else { 11 };
                assert!(
                    listing.contains(&format!("Int(80), Int({mode})")),
                    "{listing}"
                );
                if enabled {
                    assert!(listing.contains("Int(15), Int(16)"), "{listing}");
                }
                if let Ok(v) = &mut validator {
                    v.validate(&mut dxil)
                        .unwrap_or_else(|e| panic!("wave {wave}, mesh {mesh}: {e:?}"));
                }
            }
        }
    }

    #[test]
    fn float_loads_rewrite_successor_uses_but_never_look_through_independent_clamps() {
        for clamped in [false, true] {
            let mut s = Shader::new(false);
            let h = s.root_srv_handle(SLOT_TABLES);
            let entry = s.entry;
            let body = s.m.new_block();
            let exit = s.m.new_block();
            let four = s.m.i32(4);
            let mask = s.m.i8(1);
            let undef = s.m.undef(s.t.i32);
            let op = s.m.i32(139);
            let i8t = s.m.int(8);
            let ty = s.m.func_ty(
                s.t.res_ret,
                vec![s.t.i32, s.t.handle, s.t.i32, s.t.i32, i8t, s.t.i32],
            );
            let func =
                s.m.function("dx.op.rawBufferLoad.f32", ty, Some(Attr::ReadOnly), false);
            let cap = s.m.i32(0x7fff_ffc0);
            let mut off = |at| {
                let v = s.m.i32(at);
                if clamped {
                    s.op(body, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v, cap])
                } else {
                    v
                }
            };
            let lo = off(if clamped { 0x7fff_ffc0 } else { 0 });
            let hi = off(if clamped { 0x7fff_ffc4 } else { 4 });
            let high = s.m.call(body, func, vec![op, h, hi, undef, mask, four]);
            let low = s.m.call(body, func, vec![op, h, lo, undef, mask, four]);
            s.m.terminate(entry, Term::Br(body));
            s.m.terminate(body, Term::Br(exit));
            s.m.extract(exit, high, 0);
            s.m.extract(exit, low, 0);
            s.m.terminate(exit, Term::Ret);
            assert_eq!(s.m.deschoist_merge_srv_loads(), !clamped);
            let first = &s.m.insts[s.m.blocks[exit].body[0] as usize].op;
            if clamped {
                assert!(matches!(first, Op::Extract(v, 0) if *v == high));
            } else {
                assert!(matches!(first, Op::Extract(v, 1) if *v == low));
            }
            assert_eq!(s.m.blocks.len(), 3);
            assert!(matches!(s.m.term(body), Some(Term::Br(b)) if b == exit));
        }
    }

    #[test]
    fn only_identified_user_data_lists_widen_four_entries() {
        for (slot, user, extended, listed, start, widen) in [
            (SLOT_TABLES, true, true, true, 4000, true),
            (SLOT_TABLES, true, true, false, 0, false),
            (SLOT_TABLES, true, false, true, 0, false),
            (SLOT_TABLES, false, true, true, 0, false),
            (SLOT_SHIFTS, true, true, true, 0, false),
            (SLOT_TABLES, true, true, true, 4096, false),
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(slot);
            if listed { s.m.table_offsets.push(1); }
            let cb = if user { s.user_data_handle() } else { s.root_cbv_handle(1) };
            let zero = s.m.i32(0);
            let row = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[cb, zero]);
            let x = s.m.extract(b, row, 1);
            let five = s.m.i32(5);
            let two = s.m.i32(2);
            let reads = [0, 32, 64, 96].map(|delta| {
                let k = s.m.i32(start + delta);
                let addr = s.m.bin(b, Bin::Add, x, k);
                let index = s.m.bin(b, Bin::LShr, addr, five);
                let off = s.m.bin(b, Bin::Shl, index, two);
                let value = s.raw_buffer_load_i32(b, h, off, 1, 4, true);
                s.m.extract(b, value, 0);
                value
            });
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.merge_srv_segments(extended), widen);
            assert_eq!(s.m.int_k(args(&s.m, reads[0])[4]), Some((8, if widen { 15 } else { 1 })));
        }
    }

    #[test]
    fn scaled_table_reads_require_no_inner_wrap_and_preserve_overlapping_lanes() {
        for (bounded, enabled) in [(false, true), (true, false), (true, true)] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_TABLES);
            let zero = s.m.i32(0);
            let input = s.raw_buffer_load_i32(b, h, zero, 1, 4, true);
            let x = s.m.extract(b, input, 0);
            let mask = s.m.i32(if bounded { 0xffff } else { u32::MAX });
            let base = s.m.bin(b, Bin::And, x, mask);
            let five = s.m.i32(5);
            let two = s.m.i32(2);
            let mut reads = Vec::new();
            for delta in [32, 64] {
                let k = s.m.i32(delta);
                let addr = s.m.bin(b, Bin::Add, base, k);
                let index = s.m.bin(b, Bin::LShr, addr, five);
                let off = s.m.bin(b, Bin::Shl, index, two);
                let value = s.raw_buffer_load_i32(b, h, off, 3, 4, true);
                reads.push((value, s.m.extract(b, value, 1)));
            }
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.merge_srv_segments(enabled), bounded && enabled);
            if bounded && enabled {
                assert_eq!(s.m.int_k(args(&s.m, reads[0].0)[4]), Some((8, 7)));
                let V::Inst(i) = reads[1].1 else { panic!("expected extract") };
                assert!(matches!(s.m.insts[i as usize].op, Op::Extract(v, 2) if v == reads[0].0));
            }
        }
    }

    #[test]
    fn shifted_pairs_require_a_nonwrapping_sum() {
        for bounded in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_TABLES);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            let mask = s.m.i32(if bounded { 0xfffc } else { 0xffff_fffc });
            let input = s.raw_buffer_load_i32(b, h, zero, 3, 4, true);
            let x = s.m.extract(b, input, 0);
            let y = s.m.extract(b, input, 1);
            let base = s.m.bin(b, Bin::And, x, mask);
            let shift = s.m.bin(b, Bin::And, y, mask);
            for delta in [zero, four] {
                let at = s.m.bin(b, Bin::Add, base, delta);
                let sum = s.m.bin(b, Bin::Add, at, shift);
                let carry = s.m.cmp(b, pred::IULT, sum, shift);
                let off = s.m.select(b, carry, at, sum);
                let value = s.raw_buffer_load_i32(b, h, off, 1, 4, true);
                s.m.extract(b, value, 0);
            }
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.merge_srv_segments(true), bounded);
        }
    }

    #[test]
    fn dynamic_heap_pairs_require_a_safe_span_and_no_intervening_effect() {
        for case in ["scalar", "vector", "store", "atomic", "barrier", "wrap", "sampler", "uav", "stride"] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let zero = s.m.i32(0);
            let table = s.root_srv_handle(if matches!(case, "stride" | "wrap") { SLOT_STRIDES } else { SLOT_SHIFTS });
            let word = s.raw_buffer_load_i32(b, table, zero, 1, 4, true);
            let bias = s.m.extract(b, word, 0);
            let props = if case == "uav" { 0x100b } else { 11 };
            let h = s.heap_handle(b, bias, case == "sampler", true, (props, 0));
            let base = if case == "wrap" {
                let mask = s.m.i32(0xffff_fffc);
                s.m.bin(b, Bin::And, bias, mask)
            } else {
                bias
            };
            let vector = case == "vector";
            let lo = s.raw_buffer_load_i32(b, h, base, if vector { 3 } else { 1 }, 4, true);
            let x = s.m.extract(b, lo, 0);
            match case {
                "store" => store_uav(&mut s, b, x),
                "atomic" => {
                    let ptr = shared(&mut s);
                    s.m.atomic(b, Rmw::Add, ptr, x);
                }
                "barrier" => {
                    barrier(&mut s, 9);
                }
                _ => {}
            }
            let delta = s.m.i32(if vector { 8 } else { 4 });
            let at = s.m.bin(b, Bin::Add, base, delta);
            let hi = s.raw_buffer_load_i32(b, h, at, 1, 4, true);
            s.m.extract(b, hi, 0);
            s.m.terminate(b, Term::Ret);
            let merge = matches!(case, "scalar" | "vector");
            assert_eq!(s.m.merge_srv_segments(true), merge, "{case}");
            let expected = match case {
                "vector" => 7,
                "scalar" => 3,
                _ => 1,
            };
            assert_eq!(s.m.raw_load_mask(args(&s.m, lo)), Some(expected), "{case}");
        }
    }

    #[test]
    fn unsafe_pairs_stay_apart() {
        for case in [
            "control",
            "uav",
            "structured",
            "barrier",
            "store",
            "late",
            "align",
            "unaligned",
            "overstated",
            "status",
            "unused_lane",
            "page",
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = match case {
                "uav" => s.root_uav_handle(0),
                "structured" => {
                    let raw = s.root_srv_handle(SLOT_TABLES);
                    let binding = args(&s.m, raw)[1];
                    s.annotate(b, binding, 12, 4)
                }
                "page" => s.root_srv_handle(SLOT_MEMORY),
                _ => s.root_srv_handle(SLOT_TABLES),
            };
            let start = match case {
                "unaligned" => 2,
                "page" => 12,
                _ => 0,
            };
            let zero = s.m.i32(0);
            let off = s.m.i32(start + 4);
            let high =
                s.raw_buffer_load_i32(b, h, off, 1, if case == "overstated" { 8 } else { 4 }, true);
            let early = s.m.extract(b, high, 0);
            match case {
                "barrier" => {
                    barrier(&mut s, 9);
                }
                "store" => store_uav(&mut s, b, early),
                "status" => {
                    s.m.extract(b, high, 4);
                }
                "unused_lane" => {
                    s.m.extract(b, high, 1);
                }
                _ => {}
            }
            let off = if case == "late" {
                s.m.bin(b, Bin::Add, zero, zero)
            } else {
                s.m.i32(start)
            };
            let low =
                s.raw_buffer_load_i32(b, h, off, 1, if case == "align" { 2 } else { 4 }, true);
            s.m.extract(b, low, 0);
            s.m.terminate(b, Term::Ret);
            let before = s.m.listing();
            assert_eq!(s.m.deschoist_merge_srv_loads(), case == "control", "{case}");
            if case != "control" {
                assert_eq!(s.m.listing(), before, "{case}");
            }
        }
    }
}
