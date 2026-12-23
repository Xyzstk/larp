/// Hard cap on tracked per-host-queue PIX `BeginEvent` depth so unbalanced
/// title markers cannot grow the tracking stack without bound.
pub(crate) const MAX_QUEUE_EVENT_DEPTH: usize = 1024;

/// Hard cap on distinct queue owners tracked simultaneously in a host queue's
/// rejected-`BeginEvent` overflow table.
pub(crate) const MAX_QUEUE_OVERFLOW_OWNERS: usize = MAX_QUEUE_EVENT_DEPTH;

const MAX_REUSABLE_QUEUE_EVENT_NAMES: usize = 32;
const MAX_REUSABLE_QUEUE_EVENT_NAME_CAPACITY: usize = 256;

/// Outcome of [`QueueEventStack::begin`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeginOutcome {
    /// Emitted onto the host queue and pushed onto the tracked scope stack.
    Pushed,
    /// Not emitted onto the host queue because [`MAX_QUEUE_EVENT_DEPTH`] was
    /// reached (or `owner` already has an open overflow scope); counted in
    /// per-owner overflow so the matching `EndEvent` is absorbed cleanly.
    Overflowed,
    /// Neither emitted nor counted because [`MAX_QUEUE_OVERFLOW_OWNERS`]
    /// distinct owners are already overflowing on this host queue.
    Dropped,
}

impl BeginOutcome {
    /// Whether [`QueueEventStack`] now holds tracked scope or overflow state
    /// for this owner that `EndEvent` / `drop_owner` must inspect.
    #[inline]
    pub(crate) fn is_tracked(self) -> bool {
        !matches!(self, Self::Dropped)
    }
}

/// Per-host-queue stack of open PIX `BeginEvent` scopes tagged with their
/// originating title queue owner ID.
///
/// Multiple title queues of the same kind share one host `ID3D12CommandQueue`,
/// so closing an outer owner's scope or dropping a queue unwinds inner scopes
/// on the host queue and re-opens the remaining owners in order.
#[derive(Default)]
pub(crate) struct QueueEventStack {
    entries: Vec<(u64, String)>,
    /// Per-owner count of `BeginEvent` calls rejected once
    /// [`MAX_QUEUE_EVENT_DEPTH`] was reached (or nested inside an already
    /// overflowed scope for that owner). Consumed before [`Self::entries`] on
    /// `EndEvent` and cleared on [`Self::drop_owner`].
    overflow: Vec<(u64, u32)>,
    /// Small bounded pool for reusing marker-name buffers after scopes close.
    free_names: Vec<String>,
    /// Reusable scratch space for temporarily closing/reopening interleaved scopes.
    /// Its maximum length is bounded by [`MAX_QUEUE_EVENT_DEPTH`].
    reopened: Vec<(u64, String)>,
}

fn recycle_event_name(free_names: &mut Vec<String>, mut name: String) {
    if name.capacity() <= MAX_REUSABLE_QUEUE_EVENT_NAME_CAPACITY
        && free_names.len() < MAX_REUSABLE_QUEUE_EVENT_NAMES
    {
        name.clear();
        free_names.push(name);
    }
}

impl QueueEventStack {
    /// Opens a scope on behalf of `owner` when depth is below
    /// [`MAX_QUEUE_EVENT_DEPTH`] and `owner` has no open overflow scopes;
    /// otherwise records a bounded per-owner overflow count without emitting to
    /// the host queue.
    pub(crate) fn begin(
        &mut self,
        owner: u64,
        name: &str,
        mut emit_begin: impl FnMut(&str),
    ) -> BeginOutcome {
        if let Some((_, count)) = self.overflow.iter_mut().find(|(id, _)| *id == owner) {
            *count = count.saturating_add(1);
            return BeginOutcome::Overflowed;
        }
        if self.entries.len() >= MAX_QUEUE_EVENT_DEPTH {
            if self.overflow.len() < MAX_QUEUE_OVERFLOW_OWNERS {
                self.overflow.push((owner, 1));
                return BeginOutcome::Overflowed;
            }
            return BeginOutcome::Dropped;
        }
        emit_begin(name);
        let mut owned_name = self.free_names.pop().unwrap_or_default();
        owned_name.clear();
        owned_name.push_str(name);
        self.entries.push((owner, owned_name));
        BeginOutcome::Pushed
    }

    /// Closes the most recent open scope owned by `owner` — consuming a
    /// pending overflow count for `owner` first without emitting a host
    /// `EndEvent`, or otherwise unwinding and re-opening any interleaved scopes
    /// from other queues above `owner`'s newest tracked scope.
    pub(crate) fn end(
        &mut self,
        owner: u64,
        mut emit_begin: impl FnMut(&str),
        mut emit_end: impl FnMut(),
    ) -> bool {
        if let Some(pos) = self.overflow.iter().position(|(id, _)| *id == owner) {
            if self.overflow[pos].1 > 1 {
                self.overflow[pos].1 -= 1;
            } else {
                self.overflow.swap_remove(pos);
            }
            return true;
        }
        let Some(pos) = self.entries.iter().rposition(|(id, _)| *id == owner) else {
            return false;
        };
        if pos + 1 == self.entries.len() {
            emit_end();
            if let Some((_, name)) = self.entries.pop() {
                recycle_event_name(&mut self.free_names, name);
            }
            return true;
        }
        let tail_len = self.entries.len() - pos - 1;
        for _ in 0..=tail_len {
            emit_end();
        }
        self.reopened.clear();
        self.reopened.extend(self.entries.drain(pos + 1..));
        if let Some((_, name)) = self.entries.pop() {
            recycle_event_name(&mut self.free_names, name);
        }
        for (id, name) in self.reopened.drain(..) {
            emit_begin(&name);
            self.entries.push((id, name));
        }
        true
    }

    /// Clears any overflow count and closes every open tracked scope owned by
    /// `owner` (e.g. on queue drop), leaving other queues' scopes intact on the
    /// host queue.
    pub(crate) fn drop_owner(
        &mut self,
        owner: u64,
        mut emit_begin: impl FnMut(&str),
        mut emit_end: impl FnMut(),
    ) -> usize {
        if let Some(pos) = self.overflow.iter().position(|(id, _)| *id == owner) {
            self.overflow.swap_remove(pos);
        }
        let Some(first) = self.entries.iter().position(|(id, _)| *id == owner) else {
            return 0;
        };
        let unwind_len = self.entries.len() - first;
        for _ in 0..unwind_len {
            emit_end();
        }
        if self.entries[first..].iter().all(|(id, _)| *id == owner) {
            for (_, name) in self.entries.drain(first..) {
                recycle_event_name(&mut self.free_names, name);
            }
            return unwind_len;
        }
        let mut closed = 0usize;
        self.reopened.clear();
        self.reopened.extend(self.entries.drain(first..));
        for (id, name) in self.reopened.drain(..) {
            if id == owner {
                closed += 1;
                recycle_event_name(&mut self.free_names, name);
            } else {
                emit_begin(&name);
                self.entries.push((id, name));
            }
        }
        closed
    }

    #[cfg(test)]
    pub(crate) fn depth(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn top(&self) -> Option<(u64, &str)> {
        self.entries.last().map(|(id, name)| (*id, name.as_str()))
    }

    #[cfg(test)]
    pub(crate) fn overflow_count(&self, owner: u64) -> u32 {
        self.overflow
            .iter()
            .find(|(id, _)| *id == owner)
            .map_or(0, |(_, count)| *count)
    }

    #[cfg(test)]
    pub(crate) fn overflow_owners(&self) -> usize {
        self.overflow.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_queue_stack_handles_interleaved_begin_end_and_drop_across_title_queues() {
        let mut stack = QueueEventStack::default();
        let ops: std::cell::RefCell<Vec<(char, String)>> = std::cell::RefCell::new(Vec::new());
        let begin_fn = |n: &str| ops.borrow_mut().push(('B', n.to_owned()));
        let end_fn = || ops.borrow_mut().push(('E', String::new()));

        assert_eq!(stack.begin(1, "A", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.begin(2, "B", begin_fn), BeginOutcome::Pushed);
        assert!(stack.end(1, begin_fn, end_fn));

        assert_eq!(
            *ops.borrow(),
            vec![
                ('B', "A".to_owned()),
                ('B', "B".to_owned()),
                ('E', String::new()),
                ('E', String::new()),
                ('B', "B".to_owned()),
            ]
        );
        assert_eq!(stack.depth(), 1);

        ops.borrow_mut().clear();
        assert_eq!(stack.begin(2, "C", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.begin(1, "D", begin_fn), BeginOutcome::Pushed);
        let closed = stack.drop_owner(2, begin_fn, end_fn);
        assert_eq!(closed, 2);
        assert_eq!(
            *ops.borrow(),
            vec![
                ('B', "C".to_owned()),
                ('B', "D".to_owned()),
                ('E', String::new()),
                ('E', String::new()),
                ('E', String::new()),
                ('B', "D".to_owned()),
            ]
        );
        assert_eq!(stack.depth(), 1);

        ops.borrow_mut().clear();
        assert!(!stack.end(99, begin_fn, end_fn));
        assert!(ops.borrow().is_empty());

        assert_eq!(stack.drop_owner(1, begin_fn, end_fn), 1);
        assert_eq!(stack.depth(), 0);
        assert_eq!(*ops.borrow(), vec![('E', String::new())]);
    }

    #[test]
    fn host_queue_stack_absorbs_single_owner_overflow_without_popping_tracked_scopes() {
        let mut stack = QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let begin_fn = |_: &str| host_begins.set(host_begins.get() + 1);
        let end_fn = || host_ends.set(host_ends.get() + 1);

        for i in 0..MAX_QUEUE_EVENT_DEPTH {
            let name = format!("scope-{i}");
            assert_eq!(stack.begin(1, &name, begin_fn), BeginOutcome::Pushed);
        }
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 0);
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);

        // 1025th and 1026th begins are rejected at the cap without emitting to host.
        assert_eq!(
            stack.begin(1, "overflow-1024", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(
            stack.begin(1, "overflow-1025", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 2);
        assert_eq!(stack.overflow_owners(), 1);

        // Matching EndEvents consume the overflow counts and leave all 1024 scopes intact.
        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 1);
        assert_eq!(stack.overflow_owners(), 1);

        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 0);
        assert_eq!(stack.overflow_owners(), 0);

        // The next EndEvent closes the 1024th tracked scope.
        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH - 1);
        assert_eq!(stack.top(), Some((1, "scope-1022")));
        assert_eq!(host_ends.get(), 1);

        // Drain the remaining 1023 tracked scopes cleanly.
        for _ in 0..(MAX_QUEUE_EVENT_DEPTH - 1) {
            assert!(stack.end(1, begin_fn, end_fn));
        }
        assert_eq!(stack.depth(), 0);
        assert_eq!(stack.top(), None);
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), MAX_QUEUE_EVENT_DEPTH);
        assert!(!stack.end(1, begin_fn, end_fn));
        assert_eq!(host_ends.get(), MAX_QUEUE_EVENT_DEPTH);
    }

    #[test]
    fn host_queue_stack_bounds_distinct_overflow_owners_and_nested_overflow_lifetimes() {
        let mut stack = QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let begin_fn = |_: &str| host_begins.set(host_begins.get() + 1);
        let end_fn = || host_ends.set(host_ends.get() + 1);

        for i in 0..(MAX_QUEUE_EVENT_DEPTH - 1) {
            assert_eq!(
                stack.begin(1, &format!("a-{i}"), begin_fn),
                BeginOutcome::Pushed
            );
        }
        assert_eq!(stack.begin(2, "b-outer", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);

        // Owner 2 overflows while at cap; Owner 1 then frees a slot on the stack,
        // and Owner 2 opens a child scope while still inside its unclosed overflow.
        assert_eq!(
            stack.begin(2, "b-overflow-parent", begin_fn),
            BeginOutcome::Overflowed
        );
        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH - 1);
        assert_eq!(
            stack.begin(2, "b-overflow-child", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(stack.overflow_count(2), 2);
        assert_eq!(stack.top(), Some((2, "b-outer")));

        assert!(stack.end(2, begin_fn, end_fn));
        assert!(stack.end(2, begin_fn, end_fn));
        assert_eq!(stack.overflow_count(2), 0);
        assert_eq!(stack.top(), Some((2, "b-outer")));

        // Re-fill to cap so we can verify the distinct overflow-owner bound.
        assert_eq!(stack.begin(1, "a-refill", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);

        for owner in 10_000..(10_000 + MAX_QUEUE_OVERFLOW_OWNERS as u64) {
            assert_eq!(
                stack.begin(owner, "over", begin_fn),
                BeginOutcome::Overflowed
            );
        }
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);

        // One past MAX_QUEUE_OVERFLOW_OWNERS refuses cleanly without growing.
        let extra_owner = 99_999;
        let outcome = stack.begin(extra_owner, "over-cap", begin_fn);
        assert_eq!(outcome, BeginOutcome::Dropped);
        assert!(!outcome.is_tracked());
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);
        assert!(!stack.end(extra_owner, begin_fn, end_fn));

        // Dropping one overflowing owner reclaims its slot.
        assert_eq!(stack.drop_owner(10_000, begin_fn, end_fn), 0);
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS - 1);
        assert_eq!(
            stack.begin(extra_owner, "reclaimed", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);

        // Drain everything and check host begin/end balance.
        assert_eq!(stack.drop_owner(extra_owner, begin_fn, end_fn), 0);
        for owner in 10_001..(10_000 + MAX_QUEUE_OVERFLOW_OWNERS as u64) {
            assert_eq!(stack.drop_owner(owner, begin_fn, end_fn), 0);
        }
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.drop_owner(2, begin_fn, end_fn), 1);
        assert_eq!(
            stack.drop_owner(1, begin_fn, end_fn),
            MAX_QUEUE_EVENT_DEPTH - 1
        );
        assert_eq!(stack.depth(), 0);
        assert_eq!(host_begins.get(), host_ends.get());
    }

    #[test]
    fn host_queue_stack_reuses_marker_name_storage_after_lifo_end() {
        let mut stack = QueueEventStack::default();
        let begin = |_: &str| {};
        let end = || {};

        assert_eq!(stack.begin(1, "Frame", begin), BeginOutcome::Pushed);
        let name_ptr = stack.entries[0].1.as_ptr();
        let name_capacity = stack.entries[0].1.capacity();
        assert!(stack.end(1, begin, end));
        assert_eq!(stack.free_names.len(), 1);
        assert_eq!(stack.free_names[0].capacity(), name_capacity);

        assert_eq!(stack.begin(2, "Frame", begin), BeginOutcome::Pushed);
        assert_eq!(stack.entries[0].1.as_ptr(), name_ptr);
        assert!(stack.end(2, begin, end));
    }

    #[test]
    fn host_queue_stack_reuses_reopen_scratch_after_out_of_order_end() {
        let mut stack = QueueEventStack::default();
        let begin = |_: &str| {};
        let end = || {};

        assert_eq!(stack.begin(1, "outer", begin), BeginOutcome::Pushed);
        assert_eq!(stack.begin(2, "inner", begin), BeginOutcome::Pushed);
        assert!(stack.end(1, begin, end));
        let capacity = stack.reopened.capacity();
        assert!(capacity >= 1);
        assert_eq!(stack.top(), Some((2, "inner")));

        assert!(stack.end(2, begin, end));
        assert_eq!(stack.begin(1, "outer", begin), BeginOutcome::Pushed);
        assert_eq!(stack.begin(2, "inner", begin), BeginOutcome::Pushed);
        assert!(stack.end(1, begin, end));
        assert_eq!(stack.reopened.capacity(), capacity);
        assert_eq!(stack.top(), Some((2, "inner")));
    }

    #[test]
    fn host_queue_stack_bounds_recycled_marker_names() {
        let begin = |_: &str| {};
        let end = || {};
        let mut stack = QueueEventStack::default();
        let owners = 0..(MAX_REUSABLE_QUEUE_EVENT_NAMES as u64 + 1);

        for owner in owners.clone() {
            assert_eq!(stack.begin(owner, "x", begin), BeginOutcome::Pushed);
        }
        for owner in owners.rev() {
            assert!(stack.end(owner, begin, end));
        }
        assert_eq!(stack.free_names.len(), MAX_REUSABLE_QUEUE_EVENT_NAMES);

        let mut oversized = QueueEventStack::default();
        let long_name = "x".repeat(MAX_REUSABLE_QUEUE_EVENT_NAME_CAPACITY + 1);
        assert_eq!(oversized.begin(1, &long_name, begin), BeginOutcome::Pushed);
        assert!(oversized.end(1, begin, end));
        assert!(oversized.free_names.is_empty());
    }
}

/// Compare the previous per-marker String/temporary-Vec allocations with the
/// bounded name pool and reusable out-of-order scratch buffer.
///
/// Run with:
/// `cargo test --release --locked -p larp-gpu --lib queue_event_stack_reuse_throughput -- --ignored --nocapture`.
#[cfg(test)]
#[test]
#[ignore = "benchmark"]
fn queue_event_stack_reuse_throughput() {
    const ROUNDS: usize = 50_000;
    let emit_begin = |_: &str| {};
    let emit_end = || {};

    fn baseline_begin(
        entries: &mut Vec<(u64, String)>,
        owner: u64,
        name: &str,
        mut emit_begin: impl FnMut(&str),
    ) {
        emit_begin(name);
        entries.push((owner, name.to_owned()));
    }

    fn baseline_end(
        entries: &mut Vec<(u64, String)>,
        owner: u64,
        mut emit_begin: impl FnMut(&str),
        mut emit_end: impl FnMut(),
    ) {
        let Some(pos) = entries.iter().rposition(|(id, _)| *id == owner) else {
            return;
        };
        if pos + 1 == entries.len() {
            emit_end();
            entries.pop();
            return;
        }

        let tail_len = entries.len() - pos - 1;
        for _ in 0..=tail_len {
            emit_end();
        }
        let reopened: Vec<(u64, String)> = entries.drain(pos + 1..).collect();
        entries.pop();
        for (id, name) in reopened {
            emit_begin(&name);
            entries.push((id, name));
        }
    }

    let mut baseline_lifo = Vec::with_capacity(1);
    let mut pooled_lifo = QueueEventStack::default();
    pooled_lifo.begin(1, "Draw", emit_begin);
    pooled_lifo.end(1, emit_begin, emit_end);

    let mut baseline_lifo_best = f64::MAX;
    let mut pooled_lifo_best = f64::MAX;
    for _ in 0..3 {
        let started = std::time::Instant::now();
        for _ in 0..ROUNDS {
            baseline_begin(&mut baseline_lifo, 1, "Draw", emit_begin);
            std::hint::black_box(baseline_lifo.last().unwrap().1.as_str());
            baseline_end(&mut baseline_lifo, 1, emit_begin, emit_end);
            std::hint::black_box(baseline_lifo.len());
        }
        baseline_lifo_best =
            baseline_lifo_best.min(started.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64);

        let started = std::time::Instant::now();
        for _ in 0..ROUNDS {
            std::hint::black_box(pooled_lifo.begin(1, "Draw", emit_begin));
            std::hint::black_box(pooled_lifo.end(1, emit_begin, emit_end));
            std::hint::black_box(pooled_lifo.depth());
        }
        pooled_lifo_best =
            pooled_lifo_best.min(started.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64);
    }

    let mut baseline_interleaved = Vec::with_capacity(2);
    let mut pooled_interleaved = QueueEventStack::default();
    pooled_interleaved.begin(1, "outer", emit_begin);
    pooled_interleaved.begin(2, "inner", emit_begin);
    pooled_interleaved.end(1, emit_begin, emit_end);
    pooled_interleaved.end(2, emit_begin, emit_end);

    let mut baseline_interleaved_best = f64::MAX;
    let mut pooled_interleaved_best = f64::MAX;
    for _ in 0..3 {
        let started = std::time::Instant::now();
        for _ in 0..ROUNDS {
            baseline_begin(&mut baseline_interleaved, 1, "outer", emit_begin);
            baseline_begin(&mut baseline_interleaved, 2, "inner", emit_begin);
            baseline_end(&mut baseline_interleaved, 1, emit_begin, emit_end);
            baseline_end(&mut baseline_interleaved, 2, emit_begin, emit_end);
            std::hint::black_box(baseline_interleaved.len());
        }
        baseline_interleaved_best =
            baseline_interleaved_best.min(started.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64);

        let started = std::time::Instant::now();
        for _ in 0..ROUNDS {
            pooled_interleaved.begin(1, "outer", emit_begin);
            pooled_interleaved.begin(2, "inner", emit_begin);
            pooled_interleaved.end(1, emit_begin, emit_end);
            pooled_interleaved.end(2, emit_begin, emit_end);
            std::hint::black_box(pooled_interleaved.depth());
        }
        pooled_interleaved_best =
            pooled_interleaved_best.min(started.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64);
    }

    println!(
        "PIX stack: LIFO baseline {baseline_lifo_best:.0} ns/pair, pooled          {pooled_lifo_best:.0} ns/pair ({:.2}x); interleaved baseline          {baseline_interleaved_best:.0} ns/cycle, reusable          {pooled_interleaved_best:.0} ns/cycle ({:.2}x)",
        baseline_lifo_best / pooled_lifo_best,
        baseline_interleaved_best / pooled_interleaved_best,
    );
}
