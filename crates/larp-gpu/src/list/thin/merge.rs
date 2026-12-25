//! Group bounded DIRECT streams before their first worker handoff.
//! The list that owns a group also owns its native work and all guest holds.
use super::*;

const CAP: usize = 32;
pub(super) const MERGE_BACKLOG: usize = 16384;
pub(super) const HOLD_LIMIT: usize = 2048;
#[cfg(test)]
const GPU_TIMESTAMP: u32 = 1;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        larp_core::switch::exact_on("LARP_MERGE_TITLE_LISTS", "1")
            && requested_mode() == Some(startup::Mode::Workers)
            && crate::host::late()
            && list_cut() == 0
            && !crate::host::scratch_twin()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Split {
    Started,
    WriteCut,
    RepeatSync,
    Prelude,
    ScopeCut,
    Compute,
    External,
    ChunkCap,
    EmptyOrSkipped,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Merge([bool; 2]),
    Empty,
}

/// Tracks exact half-open `[start, end)` byte intervals waited on by
/// `WAIT_VALUE`, `WAIT_VALUE64`, and `SYNC_WAIT`. Intervals are kept sorted and
/// coalesced in a `BTreeMap` (`start -> end`) for O(log N) exact overlap checks
/// and deduplication, allocating nothing while empty.
#[derive(Default)]
pub(super) struct WaitTracker {
    ranges: std::collections::BTreeMap<u64, u64>,
}

impl WaitTracker {
    pub(super) fn clear(&mut self) {
        self.ranges.clear();
    }

    fn insert(&mut self, address: u64, bytes: u64) {
        if address == 0 || bytes == 0 {
            return;
        }
        let mut start = address;
        let mut end = address.saturating_add(bytes);
        if let Some((&ps, &pe)) = self.ranges.range(..=start).next_back()
            && pe >= start
        {
            if pe >= end {
                return;
            }
            start = ps;
            end = end.max(pe);
        }
        let mut to_remove = smallvec::SmallVec::<[u64; 4]>::new();
        for (&s, &e) in self.ranges.range(start..=end) {
            end = end.max(e);
            to_remove.push(s);
        }
        for s in to_remove {
            self.ranges.remove(&s);
        }
        self.ranges.insert(start, end);
    }

    fn extend_from(&mut self, other: &Self) {
        for (&s, &e) in &other.ranges {
            self.insert(s, e - s);
        }
    }

    fn overlaps(&self, address: u64, bytes: u64) -> bool {
        if self.ranges.is_empty() || address == 0 || bytes == 0 {
            return false;
        }
        let start = address;
        let end = address.saturating_add(bytes);
        self.ranges
            .range(..end)
            .next_back()
            .is_some_and(|(_, &e)| e > start)
    }
}

/// Record wait-targeted addresses on [`Front`] at record time so they remain
/// visible to [`collect_batch_waits`] even after `close()` hands the stream off
/// to a worker thread.
pub(super) fn note_wait_op(out: &mut WaitTracker, op: u64, args: &[u64]) {
    match op {
        x if x == Plain::WAIT_VALUE as u64 => {
            if let Some(&addr) = args.first() {
                out.insert(addr, 4);
            }
        }
        x if x == Plain::WAIT_VALUE64 as u64 => {
            if let Some(&addr) = args.first() {
                out.insert(addr, 8);
            }
        }
        x if x == Plain::SYNC_WAIT as u64 => {
            if let &[_, _, addr, size] = args {
                out.insert(addr, size);
            }
        }
        _ => {}
    }
}

/// Collect wait-targeted addresses and ranges recorded on each [`Front`] in
/// this submission (including lists whose `close()` already handed off `words`
/// to a worker before `waited_at` ran).
fn collect_batch_waits(lists: &[This]) -> WaitTracker {
    let mut waited = WaitTracker::default();
    for &p in lists {
        if !is_front(p) {
            continue;
        }
        waited.extend_from(&front(p).wait_addrs);
    }
    waited
}

fn is_waited_write(address: u64, bytes: usize, batch_waits: &WaitTracker) -> bool {
    if address == 0 {
        return false;
    }
    super::waited(address, bytes) || batch_waits.overlaps(address, bytes as u64)
}

fn classify(f: &Front, batch_waits: &WaitTracker) -> Result<Kind, Split> {
    let r = f.recording.as_ref().ok_or(Split::EmptyOrSkipped)?;
    if r.kind != 0 {
        return Err(Split::Compute);
    }
    if f.submitted {
        return Err(Split::RepeatSync);
    }
    if !f.closed {
        return Err(Split::External);
    }
    if r.handed.load(Relaxed) != 0 || f.words.len() > HOLD_LIMIT {
        return Err(Split::Started);
    }
    let [reset, _, commands @ .., CLOSE] = f.words.as_slice() else {
        return Err(Split::Other);
    };
    if *reset != RESET | (1 << 16) {
        return Err(Split::Other);
    }
    if commands.is_empty() {
        return Ok(Kind::Empty);
    }
    let mut edges = [false; 2];
    let mut work = false;
    let mut body = commands;
    while let Some((&header, rest)) = body.split_first() {
        let (args, tail) = rest
            .split_at_checked((header >> 16) as usize)
            .ok_or(Split::Other)?;
        body = tail;
        match header & 0xffff {
            BARRIER_GROUPS => {
                if !packed_groups(args, |kind, record| {
                    let needs_bridge = |p: usize| {
                        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
                        // Only inspect objects retained by record_barrier_groups.
                        !f.retained.seen.contains(&p)
                            || !crate::resource::is_resource(p as This)
                            || crate::resource::texture_memory(p as This).is_none_or(|(_, desc)| {
                                desc.flags() & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32 != 0
                            })
                    };
                    let Some([before, after]) =
                        crate::barriers::guest_edges(kind, record, needs_bridge)
                    else {
                        return false;
                    };
                    edges[0] |= before;
                    edges[1] |= after;
                    true
                }) {
                    return Err(Split::ScopeCut);
                }
                // Even a 0-record barrier group translates to a FULL barrier
                // in barriers::title_groups, so never drop it as empty.
                work = true;
            }
            BARRIER => {
                work = true;
                let entries = Barrier::decode(args).ok_or(Split::Other)?;
                if entries.is_empty()
                    || entries
                        .iter()
                        .any(|b| b.kind != UAV_BARRIER.kind || b.flags != 0 || !b.first.is_null())
                {
                    return Err(Split::ScopeCut);
                }
            }
            op if op == Plain::WRITE32 as u64 => {
                let &[address, _, _, _] = args else {
                    return Err(Split::WriteCut);
                };
                if is_waited_write(address, 4, batch_waits) {
                    return Err(Split::WriteCut);
                }
                work = true;
            }
            op if op == Plain::WRITE64 as u64 => {
                let &[address, _, _, _] = args else {
                    return Err(Split::WriteCut);
                };
                if is_waited_write(address, 8, batch_waits) {
                    return Err(Split::WriteCut);
                }
                work = true;
            }
            op if op == Plain::SYNC_WAIT as u64
                || op == Plain::WAIT_VALUE as u64
                || op == Plain::WAIT_VALUE64 as u64 =>
            {
                return Err(Split::RepeatSync);
            }
            CLEAR_RTV | CLEAR_DSV | COPY_TEXTURE => {
                work = true;
            }
            UPLOAD | TARGETS | TABLE | ROOT_VIEW | HEAPS | INDEX_BUFFER | VERTEX_BUFFERS
            | VIEWPORTS | SCISSORS | BLEND_FACTOR | COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS => {}
            op if op == Plain::COPY_RESOURCE as u64 || op == Plain::COPY_RESOURCE_X as u64 => {
                work = true;
            }
            op if op == Plain::RESOLVE as u64 => {
                work = true;
            }
            op if [
                Plain::DRAW,
                Plain::DRAW_INDEXED,
                Plain::DISPATCH,
                Plain::DISPATCH_X,
                Plain::DISPATCH_MESH,
                Plain::DISPATCH_MESH_X,
                Plain::EXECUTE_INDIRECT,
            ]
            .into_iter()
            .any(|p| p as u64 == op) =>
            {
                work = true;
            }
            op if [
                Plain::COPY_BUFFER,
                Plain::COPY_MEMORY,
                Plain::BEGIN_QUERY,
                Plain::END_QUERY,
                Plain::RESOLVE_QUERIES,
            ]
            .into_iter()
            .any(|p| p as u64 == op) =>
            {
                work = true
            }
            op if [
                Plain::SET_PIPELINE,
                Plain::TOPOLOGY,
                Plain::STENCIL_REF,
                Plain::DEPTH_BOUNDS,
                Plain::QUAD_MASK,
                Plain::COMPUTE_CONSTANT,
                Plain::GRAPHICS_CONSTANT,
                Plain::COMPUTE_VIEW,
                Plain::GRAPHICS_VIEW,
                Plain::SYNC_CACHE,
            ]
            .into_iter()
            .any(|p| p as u64 == op) => {}
            _ => return Err(Split::Other),
        }
    }
    if !work {
        return Ok(Kind::Empty);
    }
    Ok(Kind::Merge(edges))
}

pub(super) fn hold(f: &mut Front) -> bool {
    let result = classify(f, &WaitTracker::default());
    match result {
        Ok(Kind::Merge(_)) => {
            // Prefix selection precedes submit. A held barrier has not yet
            // passed publish's state_only_chunk check and cannot be a scalar tail.
            f.state_only = false;
        }
        Ok(Kind::Empty) => {
            // Only proven scalar streams may enter EarlyPrefix::ready_prefix;
            // descriptor/upload-bearing empty lists stay on the ordinary submit path.
            f.state_only = f.state_only && state_only_chunk(&f.words);
        }
        Err(_) => {}
    }
    #[cfg(feature = "diagnostics")]
    if f.split.is_none() {
        f.split = result.as_ref().err().copied();
    }
    result.is_ok()
}

fn drop_empty(f: &mut Front) {
    // Preserve any allocate_upload blocks until Reset, matching unmerged lists.
    keep_uploads(&f.words, &mut f.unrecorded);
    f.words.clear();
    f.retained = Retained::default();
    f.recording = None;
}

// A reset would return dynamic descriptor slots and upload storage while
// earlier draws still name them. Recycle the outgoing state at retirement.
struct GuestState(Option<crate::draw::State>);

impl Drop for GuestState {
    fn drop(&mut self) {
        if let Some(mut state) = self.0.take() {
            state.clear_for_recycle();
            keep_spare_state(state);
        }
    }
}

pub(super) fn boundary(list: This, pipeline: This) {
    boundary_with(list, pipeline, || fresh_list(false));
}

fn boundary_with(list: This, pipeline: This, open: impl FnOnce() -> Option<crate::host::HostList>) {
    // SAFETY: this is the worker's private DIRECT back during translation.
    let back = unsafe { &mut *list.cast_mut().cast::<List>() };
    let Some(host) = back.host.as_ref() else {
        return;
    };
    crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
    let state = back.state.get_mut();
    state.flush_scratch(host);
    let previous = std::mem::replace(state, spare_state());
    host.hold_guests(Box::new(GuestState(Some(previous))));
    // A native list stores only one hudless capture and one indirect clamp budget.
    // Close that part before replaying another guest so each keeps an independent
    // 2^27 indirect clamp budget.
    if host.hudless() != 0 || host.budget_charged() {
        let Some(fresh) = open() else {
            crate::host::fail(format_args!(
                "could not open a list at guest boundary"
            ));
        };
        host.close();
        fresh.records_in_frame_of(host);
        fresh.rr.records_for(0);
        crate::cardzones::own(&fresh, crate::cardzones::START);
        let done = back.host.replace(fresh).expect("open host checked above");
        back.earlier.push(Part {
            waits: Vec::new(),
            host: done,
        });
        #[cfg(feature = "diagnostics")]
        back.merge_splits.fetch_add(1, Relaxed);
    } else {
        host.guest_boundary();
    }
    state.reset(pipeline);
}

pub(super) fn retain_until_done(back: This, recording: &Recording) {
    let refs = std::mem::take(&mut *held(&recording.retained));
    if !refs.is_empty()
        && let Some(host) = host_for_barriers(back)
    {
        host.hold_guests(Box::new(refs));
    }
}

/// The combined stream must keep the earliest recording's place, even
/// when submit order differs from record order. That place protects every
/// later stamp too. Drop the redundant token outside both recording locks.
fn keep_guest_live(owner: &Recording, guest: &Recording) {
    let mut guest = std::mem::take(&mut *held(&guest.live));
    {
        let mut own = held(&owner.live);
        if own.serial() == 0 || (guest.serial() != 0 && guest.serial() < own.serial()) {
            std::mem::swap(&mut *own, &mut guest);
        }
    }
    drop(guest);
}

fn has_repeated(lists: &[This]) -> bool {
    if lists.len() < 192 {
        return crate::host::sendprep::repeated(lists);
    }
    let mut seen = std::collections::HashSet::with_capacity(lists.len());
    for &p in lists {
        if !p.is_null() && !seen.insert(p as usize) {
            return true;
        }
    }
    false
}

// Detached lists repeat only their syncs. Those and duplicate runs never
// pack, so an absorbed guest has nothing to execute again before Reset.
fn pack(lists: &[This], mut emit: impl FnMut(&mut Front), mut split: impl FnMut(Split)) -> usize {
    let unavailable = crate::rr::active() || crate::host::scratch_twin();
    let repeated = !unavailable && lists.len() >= 2 && has_repeated(lists);
    let batch_waits = if !repeated && !unavailable {
        collect_batch_waits(lists)
    } else {
        WaitTracker::default()
    };
    let mut head = None;
    let mut size = 0;
    let mut merged = 0;
    let mut after = false;
    for &p in lists {
        let result = if !is_front(p) {
            Err(Split::External)
        } else if unavailable {
            Err(Split::Prelude)
        } else if repeated {
            Err(Split::RepeatSync)
        } else {
            classify(front(p), &batch_waits)
        };
        match result {
            Ok(Kind::Empty) => {
                // Skip empty/state-only lists without splitting the active merge run.
                drop_empty(front(p));
                split(Split::EmptyOrSkipped);
                continue;
            }
            Err(Split::EmptyOrSkipped) => {
                // Untouched front with no recording: skip without splitting the merge run.
                split(Split::EmptyOrSkipped);
                continue;
            }
            Err(reason) => {
                if let Some(first) = head.take() {
                    emit(front(first));
                    after = false;
                }
                #[cfg(feature = "diagnostics")]
                let reason = if is_front(p) {
                    front(p).split.unwrap_or(reason)
                } else {
                    reason
                };
                split(reason);
                if is_front(p) {
                    let f = front(p);
                    if f.closed && !f.words.is_empty() {
                        emit(f);
                    }
                }
                continue;
            }
            Ok(Kind::Merge([before_cut, after_cut])) => {
                if let Some(first) = head {
                    let scope_conflict = after || before_cut;
                    let cap_or_budget = size == CAP
                        || front(first)
                            .words
                            .len()
                            .saturating_add(front(p).words.len())
                            > MERGE_BACKLOG;
                    if scope_conflict || cap_or_budget {
                        head = None;
                        emit(front(first));
                        split(if scope_conflict {
                            Split::ScopeCut
                        } else {
                            Split::ChunkCap
                        });
                    }
                }
                if let Some(first) = head {
                    // repeated() ruled out aliasing. Both unstarted streams have
                    // exactly one Reset and one Close. Keep the next initial PSO.
                    let owner = front(first);
                    let dst = &mut owner.words;
                    let src = front(p);
                    dst.pop();
                    dst.push(GUEST_BOUNDARY | 1 << 16);
                    dst.push(src.words[1]);
                    owner.retained.refs.append(&mut src.retained.refs);
                    src.retained.seen.clear();
                    owner.packed = true;
                    dst.extend_from_slice(&src.words[2..]);
                    src.words.clear();
                    if crate::perf_flags::hold_freed() {
                        keep_guest_live(
                            owner.recording.as_ref().expect("classified owner"),
                            src.recording.as_ref().expect("classified guest"),
                        );
                    }
                    src.recording = None;
                    size += 1;
                    merged += 1;
                } else {
                    head = Some(p);
                    size = 1;
                }
                after = after_cut;
            }
        }
    }
    if let Some(first) = head {
        emit(front(first));
    }
    merged
}

pub(super) fn publish(lists: &[This]) -> Counts {
    let counts = Counts::default();
    #[cfg(feature = "diagnostics")]
    let mut counts = counts;
    let _merged = pack(
        lists,
        |f| f.give(false),
        |_reason| {
            #[cfg(feature = "diagnostics")]
            {
                counts.splits[_reason as usize] += 1;
            }
        },
    );
    #[cfg(feature = "diagnostics")]
    {
        counts.guests = lists.len();
        counts.merged = _merged;
    }
    counts
}

#[derive(Default)]
pub(super) struct Counts {
    #[cfg(feature = "diagnostics")]
    guests: usize,
    #[cfg(feature = "diagnostics")]
    hosts: usize,
    #[cfg(feature = "diagnostics")]
    merged: usize,
    #[cfg(feature = "diagnostics")]
    splits: [usize; Split::Other as usize + 1],
}

#[cfg(feature = "diagnostics")]
impl Counts {
    pub(super) fn finish(self, out: &[This]) {
        let hosts = out
            .iter()
            .flat_map(|&p| host_lists_of(p))
            .filter(|h| !h.is_skippable())
            .count();
        let runtime_splits: usize = out
            .iter()
            .filter(|&&p| !p.is_null())
            .map(|&p| {
                // SAFETY: `out` holds our closed translated back lists.
                unsafe { &*p.cast::<List>() }.merge_splits.swap(0, Relaxed)
            })
            .sum();
        let mut total = held(COUNTS.get_or_init(Default::default));
        total.guests += self.guests;
        total.hosts += hosts;
        total.merged += self.merged.saturating_sub(runtime_splits);
        for (dst, n) in total.splits.iter_mut().zip(self.splits) {
            *dst += n;
        }
    }
}

#[cfg(feature = "diagnostics")]
static COUNTS: OnceLock<Mutex<Counts>> = OnceLock::new();

#[cfg(feature = "diagnostics")]
pub(super) fn report(frames: f64) {
    let Some(counts) = COUNTS.get() else { return };
    let Counts {
        guests,
        hosts,
        merged,
        splits,
    } = std::mem::take(&mut *held(counts));
    let rate = |n: usize| n as f64 / frames;
    let [
        started,
        write_cut,
        repeat_sync,
        prelude,
        scope_cut,
        compute,
        external,
        chunk_cap,
        empty_or_skipped,
        other,
    ] = splits.map(rate);
    tracing::debug!(
        "title lists per frame: guest_lists_in={:.2} host_lists_out={:.2} merged_boundaries={:.2} split_reasons started={started:.2} write_cut={write_cut:.2} repeat_sync={repeat_sync:.2} prelude={prelude:.2} scope_cut={scope_cut:.2} compute={compute:.2} external={external:.2} chunk_cap={chunk_cap:.2} empty_or_skipped={empty_or_skipped:.2} other={other:.2}",
        rate(guests),
        rate(hosts),
        rate(merged)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

    fn guest() -> Box<List> {
        let mut l = recorded(std::ptr::null());
        l.thin.state_only = true;
        assert!(hold(&mut l.thin));
        assert!(!l.thin.state_only);
        l
    }

    fn recorded(retain: This) -> Box<List> {
        let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        let f = &mut l.thin;
        f.begin(0, std::ptr::null());
        f.retain(retain);
        let global = crate::barriers::FULL;
        record_barrier_groups(
            f,
            &[Group {
                kind: 0,
                count: 1,
                records: std::ptr::from_ref(&global).cast(),
            }],
        );
        f.put(CLOSE, &[]);
        f.closed = true;
        l
    }

    fn ptr(l: &mut List) -> This {
        std::ptr::from_mut(l).cast()
    }

    #[test]
    fn merged_guests_keep_the_earliest_live_recording() {
        const NAME: &str = "merged_guests_keep_the_earliest_live_recording";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[("LARP_HOLD_FREED", "1")], || {
            let mut first_recorded = guest();
            let first_serial = held(&first_recorded.thin.recording.as_ref().unwrap().live).serial();
            let freed = Arc::new(AtomicBool::new(false));
            let told = freed.clone();
            crate::descriptor::stage::after_live_lists(Box::new(move || told.store(true, Release)));
            let mut owner = guest();
            let mut third = guest();
            // The later-recorded owner is submitted first. Absorbing the earlier
            // guest must not run a release stamped before this owner existed.
            assert_eq!(pack(&[ptr(&mut owner), ptr(&mut first_recorded), ptr(&mut third)], |_| {}, |_| {}), 2);
            assert!(!freed.load(Acquire));
            assert!(first_recorded.thin.recording.is_none());
            assert!(third.thin.recording.is_none());
            let recording = owner.thin.recording.as_ref().unwrap();
            assert_eq!(held(&recording.live).serial(), first_serial);
            let (host, _) = mock_host_list();
            let mut back = list_for_test(Object::new(&NEWER_LIST_FUNCTIONS), Some(host));
            hand_live(recording, ptr(&mut back));
            hand_live(recording, ptr(&mut back));
            drop(owner);
            assert!(!freed.load(Acquire));
            drop(back.host.as_ref().unwrap().take_live());
            assert!(freed.load(Acquire));
        });
    }

    #[test]
    fn incoming_depth_read_starts_a_group_but_color_can_follow() {
        use crate::barriers::{LAYOUT_GENERIC_READ, SYNC_ALL};
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        use windows::core::Interface;
        let mut guests = vec![guest()];
        for flags in [D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32, 0] {
            let texture = crate::resource::copyback_tests::flagged_interface(flags);
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            l.thin.begin(0, std::ptr::null());
            let record = [
                u64::from(SYNC_ALL) | u64::from(SYNC_ALL) << 32,
                0,
                u64::from(LAYOUT_GENERIC_READ),
                texture.as_raw() as u64,
                u64::from(u32::MAX),
                0,
                0,
                0,
            ];
            record_barrier_groups(
                &mut l.thin,
                &[Group {
                    kind: 1,
                    count: 1,
                    records: record.as_ptr().cast(),
                }],
            );
            l.thin.put(CLOSE, &[]);
            l.thin.closed = true;
            guests.push(l);
        }
        let lists: Vec<_> = guests.iter_mut().map(|l| ptr(l)).collect();
        let mut refs = vec![];
        let mut cuts = vec![];
        assert_eq!(
            pack(
                &lists,
                |f| refs.push(f.retained.refs.len()),
                |why| cuts.push(why)
            ),
            1
        );
        assert_eq!(refs, [0, 2]);
        assert_eq!(cuts, [Split::ScopeCut]);
    }

    #[test]
    fn distinct_texture_pointers_with_sync_none_and_undefined_split() {
        use crate::barriers::{LAYOUT_UNDEFINED, SYNC_ALL, SYNC_NONE};
        use windows::core::Interface;
        let tex_a = crate::resource::copyback_tests::hosted_interface();
        let tex_b = crate::resource::copyback_tests::hosted_interface();
        assert_ne!(
            tex_a.as_raw(),
            tex_b.as_raw(),
            "regression requires distinct texture pointers (A != B)"
        );
        let sync = |a: u32, b: u32| u64::from(a) | (u64::from(b) << 32);
        let make_tex_guest = |tex: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
                              before: u32,
                              after: u32,
                              layout: u32,
                              copy_from: Option<
            &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        >| {
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            l.thin.begin(0, std::ptr::null());
            if let Some(src) = copy_from {
                l.thin.put(
                    Plain::COPY_RESOURCE as u64,
                    &[tex.as_raw() as u64, src.as_raw() as u64],
                );
            }
            let record = [
                sync(before, after),
                0,
                u64::from(layout),
                tex.as_raw() as u64,
                u64::from(u32::MAX),
                0,
                0,
                0,
            ];
            record_barrier_groups(
                &mut l.thin,
                &[Group {
                    kind: 1,
                    count: 1,
                    records: record.as_ptr().cast(),
                }],
            );
            l.thin.put(CLOSE, &[]);
            l.thin.closed = true;
            l
        };

        // 1. Distinct textures (A != B): tex_a has SYNC_NONE after, tex_b has
        // SYNC_NONE + LAYOUT_UNDEFINED before. Because distinct pointers may
        // alias pooled/placed physical memory, both boundaries split.
        let mut a_after_none = make_tex_guest(&tex_a, SYNC_ALL, SYNC_NONE, 0, Some(&tex_b));
        let mut b_undef_before = make_tex_guest(&tex_b, SYNC_NONE, SYNC_ALL, LAYOUT_UNDEFINED, None);
        let mut c_plain = guest();
        assert_eq!(
            classify(&a_after_none.thin, &WaitTracker::default()),
            Ok(Kind::Merge([false, true]))
        );
        assert_eq!(
            classify(&b_undef_before.thin, &WaitTracker::default()),
            Ok(Kind::Merge([true, false]))
        );
        let distinct_ptrs = [
            ptr(&mut a_after_none),
            ptr(&mut b_undef_before),
            ptr(&mut c_plain),
        ];
        let mut emitted = 0usize;
        let mut cuts = Vec::new();
        let merged = pack(&distinct_ptrs, |_| emitted += 1, |why| cuts.push(why));
        assert_eq!(emitted, 2);
        assert_eq!(merged, 1);
        assert_eq!(cuts, [Split::ScopeCut]);

        // 2. COPY_RESOURCE writing tex_a with SYNC_NONE after, followed by
        // LAYOUT_UNDEFINED before on distinct tex_b -> ScopeCut (no false merge).
        let mut a_copy_none = make_tex_guest(&tex_a, SYNC_ALL, SYNC_NONE, 0, Some(&tex_b));
        let mut b_undef = make_tex_guest(&tex_b, SYNC_ALL, SYNC_ALL, LAYOUT_UNDEFINED, None);
        let mut emitted = 0usize;
        let mut cuts = Vec::new();
        let merged = pack(
            &[ptr(&mut a_copy_none), ptr(&mut b_undef)],
            |_| emitted += 1,
            |why| cuts.push(why),
        );
        assert_eq!(emitted, 2);
        assert_eq!(merged, 0);
        assert_eq!(cuts, [Split::ScopeCut]);

        // 3. Same texture: tex_a used in guest 0, then LAYOUT_UNDEFINED on tex_a in guest 1 -> ScopeCut.
        let mut a_first = make_tex_guest(&tex_a, SYNC_ALL, SYNC_ALL, 0, None);
        let mut a_undef = make_tex_guest(&tex_a, SYNC_ALL, SYNC_ALL, LAYOUT_UNDEFINED, None);
        let mut third = guest();
        let same_undef_ptrs = [ptr(&mut a_first), ptr(&mut a_undef), ptr(&mut third)];
        let mut emitted = 0usize;
        let mut cuts = Vec::new();
        let merged = pack(&same_undef_ptrs, |_| emitted += 1, |why| cuts.push(why));
        assert_eq!(emitted, 2);
        assert_eq!(merged, 1);
        assert_eq!(cuts, [Split::ScopeCut]);

        // 4. Same texture: tex_a has SYNC_NONE after in guest 0, then guest 1 touches tex_a -> ScopeCut.
        let mut a_none_after = make_tex_guest(&tex_a, SYNC_ALL, SYNC_NONE, 0, None);
        let mut a_followup = make_tex_guest(&tex_a, SYNC_ALL, SYNC_ALL, 0, None);
        let same_after_ptrs = [ptr(&mut a_none_after), ptr(&mut a_followup)];
        let mut emitted = 0usize;
        let mut cuts = Vec::new();
        let merged = pack(&same_after_ptrs, |_| emitted += 1, |why| cuts.push(why));
        assert_eq!(emitted, 2);
        assert_eq!(merged, 0);
        assert_eq!(cuts, [Split::ScopeCut]);
    }

    #[test]
    fn opaque_ops_split_against_sync_none_and_layout_undefined_edges() {
        use crate::barriers::{LAYOUT_UNDEFINED, SYNC_ALL, SYNC_NONE};
        use windows::core::Interface;
        let tex = crate::resource::copyback_tests::hosted_interface();
        let sync = |a: u32, b: u32| u64::from(a) | (u64::from(b) << 32);
        let make_tex_guest = |before: u32, after: u32, layout: u32| {
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            l.thin.begin(0, std::ptr::null());
            let record = [
                sync(before, after),
                0,
                u64::from(layout),
                tex.as_raw() as u64,
                u64::from(u32::MAX),
                0,
                0,
                0,
            ];
            record_barrier_groups(
                &mut l.thin,
                &[Group {
                    kind: 1,
                    count: 1,
                    records: record.as_ptr().cast(),
                }],
            );
            l.thin.put(CLOSE, &[]);
            l.thin.closed = true;
            l
        };
        let make_opaque_guest = |op: u64| {
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            l.thin.begin(0, std::ptr::null());
            l.thin.put(op, &[]);
            l.thin.put(CLOSE, &[]);
            l.thin.closed = true;
            l
        };

        // 1. Opaque op (CLEAR_RTV / DRAW) followed by LAYOUT_UNDEFINED before-edge -> ScopeCut.
        for op in [CLEAR_RTV, Plain::DRAW as u64] {
            let mut g_opaque = make_opaque_guest(op);
            let mut g_undef = make_tex_guest(SYNC_ALL, SYNC_ALL, LAYOUT_UNDEFINED);
            let mut emitted = 0usize;
            let mut cuts = Vec::new();
            let merged = pack(&[ptr(&mut g_opaque), ptr(&mut g_undef)], |_| emitted += 1, |w| cuts.push(w));
            assert_eq!(emitted, 2);
            assert_eq!(merged, 0);
            assert_eq!(cuts, [Split::ScopeCut]);
        }

        // 2. SYNC_NONE after-edge followed by opaque op (COPY_TEXTURE / DISPATCH) -> ScopeCut.
        for op in [COPY_TEXTURE, Plain::DISPATCH as u64] {
            let mut g_none = make_tex_guest(SYNC_ALL, SYNC_NONE, 0);
            let mut g_opaque = make_opaque_guest(op);
            let mut emitted = 0usize;
            let mut cuts = Vec::new();
            let merged = pack(&[ptr(&mut g_none), ptr(&mut g_opaque)], |_| emitted += 1, |w| cuts.push(w));
            assert_eq!(emitted, 2);
            assert_eq!(merged, 0);
            assert_eq!(cuts, [Split::ScopeCut]);
        }
    }

    #[test]
    fn is_skippable_with_matches_submission_filtering() {
        let (mut host, _log) = mock_host_list();
        host.mark_title();
        // Untouched title list is skippable only when skip_untouched && !pix.
        assert!(host.is_skippable_with(false, true, false));
        assert!(!host.is_skippable_with(false, false, false));
        assert!(!host.is_skippable_with(false, true, true));
        // Recorded work (barrier) prevents skipping.
        host.noted_barrier();
        assert!(!host.is_skippable_with(false, true, false));
        // Released host list is always skipped regardless of skip_untouched/pix.
        assert!(host.is_skippable_with(true, false, true));
    }

    #[test]
    fn hudless_part_keeps_its_capture_and_state_when_next_guest_opens() {
        let (first, old_log) = mock_host_list();
        let (next, new_log) = mock_host_list();
        first.mark_hudless(42);
        first.set_frame_for_test(1007);
        let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(first));
        boundary_with(ptr(&mut back), std::ptr::null(), || Some(next));
        assert_eq!(back.earlier.len(), 1);
        assert_eq!(back.earlier[0].host.hudless(), 42);
        assert_eq!(back.host.as_ref().unwrap().hudless(), 0);
        assert_eq!(back.host.as_ref().unwrap().frame(), 1007);
        let stream = guest();
        assert!(
            translate(
                ptr(&mut back),
                &stream.thin.words[2..],
                &AtomicBool::new(false)
            )
            .1
        );
        old_log.assert_no_failures();
        new_log.assert_no_failures();
        assert_eq!(*old_log.ops.lock().unwrap(), [MockListPixOp::Close]);
        assert_eq!(
            *new_log.ops.lock().unwrap(),
            [
                MockListPixOp::Global(crate::barriers::FULL),
                MockListPixOp::Close,
            ]
        );
        let mut evicted = crate::host::RecycledBindBuffers::default();
        back.host.as_ref().unwrap().release_collecting(&mut evicted);
        assert!(evicted.guest_refs.is_empty());
        back.earlier[0].host.release_collecting(&mut evicted);
        assert_eq!(evicted.guest_refs.len(), 1);
        assert!(evicted.guest_refs[0].is::<GuestState>());
    }

    #[test]
    fn charged_indirect_budget_splits_before_next_guest() {
        let (first, old_log) = mock_host_list();
        let (next, new_log) = mock_host_list();
        first.mark_budget_charged_for_test();
        let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(first));
        boundary_with(ptr(&mut back), std::ptr::null(), || Some(next));
        assert_eq!(back.earlier.len(), 1);
        assert!(back.earlier[0].host.budget_charged());
        assert!(!back.host.as_ref().unwrap().budget_charged());
        let stream = guest();
        assert!(
            translate(
                ptr(&mut back),
                &stream.thin.words[2..],
                &AtomicBool::new(false)
            )
            .1
        );
        old_log.assert_no_failures();
        new_log.assert_no_failures();
        assert_eq!(*old_log.ops.lock().unwrap(), [MockListPixOp::Close]);
        assert_eq!(
            *new_log.ops.lock().unwrap(),
            [
                MockListPixOp::Global(crate::barriers::FULL),
                MockListPixOp::Close,
            ]
        );
    }

    #[test]
    fn mixed_direct_streams_keep_order_and_scope_edges() {
        use crate::barriers::{SYNC_ALL, SYNC_NONE};
        use crate::pipeline::test_ready_pipeline;
        use windows::core::Interface;
        let graphics = test_ready_pipeline(false, "00000000000003d0", 1);
        let compute = test_ready_pipeline(true, "0000000000000c5a", 1);
        let buffer = guest_resource(false, 0);
        let texture = crate::resource::copyback_tests::hosted_interface();
        let mut lists = Vec::new();
        for i in 0..17u32 {
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            let initial = if i % 2 == 0 { &*graphics } else { &*compute };
            l.thin.begin(0, std::ptr::from_ref(initial).cast());
            l.thin.buffer_direct = true;
            let p = ptr(&mut l);
            let sync = |a: u32, b: u32| u64::from(a) | u64::from(b) << 32;
            let buffer_record = [sync(SYNC_ALL, SYNC_ALL), 0, buffer.as_raw() as u64, 0, 64];
            let before = if i == 10 { SYNC_NONE } else { SYNC_ALL };
            let after = if i == 4 { SYNC_NONE } else { SYNC_ALL };
            let texture_record = [
                sync(before, after),
                0,
                0,
                texture.as_raw() as u64,
                u64::from(u32::MAX),
                0,
                0,
                0,
            ];
            record_barrier_groups(
                &mut l.thin,
                &[
                    Group {
                        kind: 2,
                        count: 1,
                        records: buffer_record.as_ptr().cast(),
                    },
                    Group {
                        kind: 1,
                        count: 1,
                        records: texture_record.as_ptr().cast(),
                    },
                ],
            );
            targets(p, 0, std::ptr::null(), 0, std::ptr::null());
            bind_table(p, i % 2 != 0, 3, 0);
            root_view(p, i % 2 != 0, false, 2, 0);
            // Cross the normal eager handoff threshold without calling a worker.
            for j in 0..110 {
                compute_constant(p, 0, j, 0);
            }
            if i % 2 == 0 {
                draw(p, 3 + i, 1, 0, 0);
            } else {
                dispatch(p, i, 1, 1);
            }
            l.thin.close();
            assert!(l.thin.words.len() > CHUNK);
            assert_eq!(
                classify(&l.thin, &WaitTracker::default()),
                Ok(Kind::Merge([i == 10, i == 4]))
            );
            lists.push(l);
        }
        let pointers: Vec<_> = lists.iter_mut().map(|l| ptr(l)).collect();
        let mut batches = Vec::new();
        let mut work = Vec::new();
        let mut texture_calls = 0;
        let mut cuts = Vec::new();
        let merged = pack(
            &pointers,
            |f| {
                let (host, log) = mock_host_list();
                let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
                back.state.with(|s| s.reset(f.words[1] as This));
                let start = work.len();
                assert!(translate(ptr(&mut back), &f.words[2..], &AtomicBool::new(false)).1);
                log.assert_no_failures();
                for op in log.ops.lock().unwrap().iter() {
                    match op {
                        MockListPixOp::Draw(_) | MockListPixOp::Dispatch(_) => {
                            work.push(op.clone())
                        }
                        MockListPixOp::Barrier(n) => texture_calls += n,
                        _ => {}
                    }
                }
                batches.push(work.len() - start);
                assert_eq!(f.retained.refs.len(), 3 * (work.len() - start));
            },
            |why| cuts.push(why),
        );
        assert_eq!(batches, [5, 5, 7]);
        assert_eq!(cuts, [Split::ScopeCut; 2]);
        assert_eq!(merged, 14);
        assert_eq!(texture_calls, 17);
        for (i, op) in work.into_iter().enumerate() {
            let i = i as u32;
            let expected = if i % 2 == 0 {
                MockListPixOp::Draw([3 + i, 1, 0, 0])
            } else {
                MockListPixOp::Dispatch([i, 1, 1])
            };
            assert_eq!(op, expected);
        }
    }

    #[test]
    fn twenty_four_mixed_direct_lists_merge_across_copies_indirect_writes_and_empty_lists() {
        use crate::barriers::{SYNC_ALL, SYNC_NONE};
        use crate::pipeline::test_ready_pipeline;
        use windows::core::Interface;

        let graphics = test_ready_pipeline(false, "00000000000003d1", 1);
        let compute = test_ready_pipeline(true, "0000000000000c5b", 1);
        let src_buf = guest_resource(false, 0);
        let dst_buf = guest_resource(false, 0);
        // Install in-memory mock shadows so ExecuteIndirect runs without a
        // hardware D3D12 device, including guest 4 consuming guest 3's copy into dst_buf.
        let (src_base, _) = crate::resource::buffer_bytes(src_buf.as_raw().cast()).unwrap();
        let (dst_base, _) = crate::resource::buffer_bytes(dst_buf.as_raw().cast()).unwrap();
        crate::shadow::install_test_mirror(src_base as u64, src_buf.as_raw() as usize);
        crate::shadow::install_test_mirror(dst_base as u64, dst_buf.as_raw() as usize);
        let texture = crate::resource::copyback_tests::hosted_interface();
        let copy_dst_tex = crate::resource::copyback_tests::hosted_interface();
        let sig = crate::signature::test_signature(12, vec![[2, 0, 0, 0]]);
        let sig_ptr: This = std::ptr::from_ref(sig.as_ref()).cast();
        // Keep the test-owned Box<Signature> above refcount 0 across ComHold release.
        crate::object::add_ref(sig_ptr);

        // Use permanent disjoint static slots so global WAITED never aliases
        // recycled heap addresses in other parallel tests.
        static WAITED_SLOT_24: AtomicU64 = AtomicU64::new(0);
        static STAMP32_SLOT_24: AtomicU64 = AtomicU64::new(0);
        static STAMP64_SLOT_24: AtomicU64 = AtomicU64::new(0);
        let waited_addr = std::ptr::from_ref(&WAITED_SLOT_24) as u64;
        super::waited_at(&super::ValueWait::for_test(waited_addr, 0, 0, None));
        let stamp32_addr = std::ptr::from_ref(&STAMP32_SLOT_24) as u64;
        let stamp64_addr = std::ptr::from_ref(&STAMP64_SLOT_24) as u64;

        let mut lists = Vec::with_capacity(24);
        for i in 0..24u32 {
            let mut l = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
            let pso: This = match i {
                // Keep index 11 pipeline-free so end_at_write's replay never binds a
                // mock PSO onto a real D3D12 list if a hardware device is initialized.
                11 => std::ptr::null(),
                4 | 8 | 15 | 19 | 22 => std::ptr::from_ref(&*compute).cast(),
                5 | 16 | 18 => std::ptr::from_ref(&*graphics).cast(),
                _ if i % 2 == 0 => std::ptr::from_ref(&*graphics).cast(),
                _ => std::ptr::from_ref(&*compute).cast(),
            };
            l.thin.begin(0, pso);
            l.thin.buffer_direct = true;
            let p = ptr(&mut l);
            match i {
                // Empty and state-only lists interspersed across the batch.
                2 | 13 => {}
                6 | 20 => {
                    topology(p, 4);
                    let _ = allocate_upload(p, 32, 16);
                }
                // Mid-batch wait-targeted WRITE64 cut.
                11 => {
                    let global = crate::barriers::FULL;
                    record_barrier_groups(
                        &mut l.thin,
                        &[Group {
                            kind: 0,
                            count: 1,
                            records: std::ptr::from_ref(&global).cast(),
                        }],
                    );
                    write64(p, waited_addr, 99, 0, 0);
                }
                // SyncBefore=NONE texture scope cut.
                16 => {
                    let sync = u64::from(SYNC_NONE) | u64::from(SYNC_ALL) << 32;
                    let record = [
                        sync,
                        0,
                        0,
                        texture.as_raw() as u64,
                        u64::from(u32::MAX),
                        0,
                        0,
                        0,
                    ];
                    record_barrier_groups(
                        &mut l.thin,
                        &[Group {
                            kind: 1,
                            count: 1,
                            records: record.as_ptr().cast(),
                        }],
                    );
                    draw(p, 160, 1, 0, 0);
                }
                // COPY_BUFFER guests with distinct offsets and lengths.
                3 => {
                    copy_buffer_region(
                        p,
                        dst_buf.as_raw().cast(),
                        0,
                        src_buf.as_raw().cast(),
                        0,
                        16,
                    );
                }
                14 => {
                    copy_buffer_region(
                        p,
                        dst_buf.as_raw().cast(),
                        32,
                        src_buf.as_raw().cast(),
                        16,
                        24,
                    );
                }
                // COPY_TEXTURE guest (texture-to-texture).
                21 => {
                    // SAFETY: PlacedFootprint is repr(C) plain integers; zero selects subresource 0.
                    let footprint = unsafe { std::mem::zeroed() };
                    let dst_loc = CopyLocation {
                        resource: copy_dst_tex.as_raw().cast(),
                        kind: 0,
                        footprint,
                    };
                    let src_loc = CopyLocation {
                        resource: texture.as_raw().cast(),
                        kind: 0,
                        footprint,
                    };
                    copy_texture_region(p, &dst_loc, 0, 0, 0, &src_loc, std::ptr::null());
                }
                // EXECUTE_INDIRECT guests: guest 4 consumes dst_buf populated by guest 3's copy.
                4 => {
                    execute_indirect(p, sig_ptr, 1, dst_buf.as_raw().cast(), 0, std::ptr::null(), 0);
                }
                15 | 22 => {
                    execute_indirect(p, sig_ptr, 1, src_buf.as_raw().cast(), 0, std::ptr::null(), 0);
                }
                // Non-wait WRITE32 / WRITE64 (plain telemetry and timestamp writes).
                5 | 18 => {
                    let _ = allocate_upload(p, 64, 16);
                    write32(p, stamp32_addr, i, 0, 0);
                    draw(p, 50 + i, 1, 0, 0);
                }
                8 | 19 => {
                    write64(p, stamp64_addr, u64::from(i), 0, 0);
                    write64(p, stamp64_addr, 0, 0, GPU_TIMESTAMP);
                    dispatch(p, i, 1, 1);
                }
                // Regular draws and dispatches.
                _ => {
                    if i % 2 == 0 {
                        draw(p, 3 + i, 1, 0, 0);
                    } else {
                        dispatch(p, i, 1, 1);
                    }
                }
            }
            if i == 11 {
                // Keep index 11 buffered in Front so pack() observes its WriteCut directly
                // without waking a background worker.
                l.thin.put(CLOSE, &[]);
                l.thin.closed = true;
            } else {
                l.thin.close();
            }
            lists.push(l);
        }

        let _mock_sig = crate::draw::with_mock_indirect_signature();
        let guest_lists_in = lists.len();
        let pointers: Vec<_> = lists.iter_mut().map(|l| ptr(l)).collect();
        let mut packed_jobs = 0usize;
        let mut host_lists_out = 0usize;
        let mut draw_count = 0usize;
        let mut dispatch_count = 0usize;
        let mut indirect_count = 0usize;
        let mut copy_texture_count = 0usize;
        let mut copy_records = Vec::new();
        let mut write_records = Vec::new();
        let mut texture_barriers = 0u32;
        let mut op_order = Vec::new();
        let mut cuts = Vec::new();
        let merged = pack(
            &pointers,
            |f| {
                packed_jobs += 1;
                let words = std::mem::take(&mut f.words);
                let (host, log) = mock_host_list();
                let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
                back.state.with(|s| s.reset(words[1] as This));
                assert!(translate(ptr(&mut back), &words[2..], &AtomicBool::new(false)).1);
                log.assert_no_failures();
                for op in log.ops.lock().unwrap().iter() {
                    match op {
                        MockListPixOp::Draw(_) => {
                            draw_count += 1;
                            op_order.push('D');
                        }
                        MockListPixOp::Dispatch(_) => {
                            dispatch_count += 1;
                            op_order.push('C');
                        }
                        MockListPixOp::ExecuteIndirect(..) => {
                            indirect_count += 1;
                            op_order.push('I');
                        }
                        MockListPixOp::CopyTexture => {
                            copy_texture_count += 1;
                            op_order.push('T');
                        }
                        MockListPixOp::Barrier(n) => {
                            texture_barriers += n;
                            op_order.push('B');
                        }
                        _ => {}
                    }
                }
                for h in host_lists_of(ptr(&mut back)) {
                    if h.has_recorded_work() {
                        host_lists_out += 1;
                    }
                    let (copies, writes) = h.deferred_copy_and_write_records();
                    copy_records.extend(copies);
                    write_records.extend(writes);
                }
            },
            |why| cuts.push(why),
        );

        assert_eq!(guest_lists_in, 24);
        assert_eq!(packed_jobs, 4);
        assert!(
            host_lists_out <= 6,
            "expected <= 6 native lists for 24-list mixed batch, got {host_lists_out}"
        );
        assert!(
            host_lists_out < guest_lists_in,
            "host_lists_out ({host_lists_out}) must be < guest_lists_in ({guest_lists_in})"
        );
        assert_eq!(host_lists_out, 4);
        assert_eq!(merged, 16);
        assert_eq!(draw_count, 6);
        assert_eq!(dispatch_count, 7);
        assert_eq!(indirect_count, 3);
        assert_eq!(copy_texture_count, 1);
        assert_eq!(
            copy_records,
            vec![
                (dst_base as usize, src_base as usize, 16),
                (dst_base as usize + 32, src_base as usize + 16, 24),
            ]
        );
        // Cross-guest copy->indirect check: guest 3's deferred copy into dst_buf
        // is recorded before guest 4's ExecuteIndirect runs on the packed list
        // (and Deferred::copies drains ahead of GPU execution in FIFO order).
        assert_eq!(copy_records[0].0, dst_base as usize);
        assert_eq!(copy_records[0].1, src_base as usize);
        assert_eq!(copy_records[0].2, 16);
        assert_eq!(
            write_records,
            vec![
                (stamp32_addr as usize, 0, 5, 4),
                (stamp64_addr as usize, 0, 8, 8),
                (stamp64_addr as usize, 1, 0, 8),
                (waited_addr as usize, 0, 99, 8),
                (stamp32_addr as usize, 0, 18, 4),
                (stamp64_addr as usize, 0, 19, 8),
                (stamp64_addr as usize, 1, 0, 8),
            ]
        );
        assert_eq!(texture_barriers, 1);
        // Verify exact execution ordering across guest boundaries:
        // 0:D, 1:C, 4:I, 5:D, 7:C, 8:C, 9:C, 10:D, 12:D, 15:I, 16:B+D, 17:C, 18:D, 19:C, 21:T, 22:I, 23:C.
        assert_eq!(
            op_order.iter().collect::<String>(),
            "DCIDCCCDDIBDCDCTIC"
        );
        assert!(cuts.contains(&Split::WriteCut));
        assert!(cuts.contains(&Split::ScopeCut));
        assert_eq!(
            cuts.iter().filter(|&&c| c == Split::EmptyOrSkipped).count(),
            4
        );
        // Empty lists with allocate_upload kept their upload blocks in unrecorded.
        assert_eq!(lists[6].thin.unrecorded.len(), 1);
        assert_eq!(lists[20].thin.unrecorded.len(), 1);
    }

    #[test]
    fn has_repeated_handles_small_and_large_batches_with_nulls() {
        let small: Vec<This> = [1usize, 0, 2, 0, 3].into_iter().map(|v| v as This).collect();
        assert!(!has_repeated(&small));
        let mut small_dup = small.clone();
        small_dup.push(2usize as This);
        assert!(has_repeated(&small_dup));

        let mut large: Vec<This> = (1usize..=220).map(|v| v as This).collect();
        large.push(std::ptr::null());
        large.push(std::ptr::null());
        assert!(!has_repeated(&large));
        large.push(42usize as This);
        assert!(has_repeated(&large));
    }

    #[test]
    fn ordinary_and_oversized_fronts_publish_eagerly() {
        for (buffered, limit) in [(false, CHUNK), (true, HOLD_LIMIT)] {
            let mut f = Front::default();
            f.begin(0, std::ptr::null());
            f.buffer_direct = buffered;
            let r = f.recording.clone().unwrap();
            held(&r.inner).scheduled = true;
            // No worker drains this fixture. Suppress the post-publish
            // wait when the test-only queue budget is smaller than the chunk.
            r.abandoned.store(true, Relaxed);
            let stop = if buffered { limit } else { limit - 2 };
            while f.words.len() < stop {
                f.put(Plain::TOPOLOGY as u64, &[4]);
            }
            assert_eq!(r.handed.load(Relaxed), 0);
            f.put(Plain::TOPOLOGY as u64, &[4]);
            assert_eq!(r.handed.load(Relaxed), 1);
            assert!(!f.buffer_direct);
            if !buffered {
                assert!(f.words.is_empty());
            }
        }
        // A large put_with crossing HOLD_LIMIT flushes the prefix first.
        let mut f = Front::default();
        f.begin(0, std::ptr::null());
        f.buffer_direct = true;
        let r = f.recording.clone().unwrap();
        held(&r.inner).scheduled = true;
        r.abandoned.store(true, Relaxed);
        while f.words.len() + 64 < HOLD_LIMIT {
            f.put(Plain::TOPOLOGY as u64, &[4]);
        }
        assert_eq!(r.handed.load(Relaxed), 0);
        let blob = [0u8; 1024];
        f.put_with(VIEWPORTS, &[1], &[&blob]);
        assert!(r.handed.load(Relaxed) >= 1);
        assert!(!f.buffer_direct);

        // A small mergeable list (<= HOLD_LIMIT) stays buffered at close(),
        // whereas a non-mergeable list (e.g. WAIT_VALUE) or > HOLD_LIMIT list
        // hands off immediately to a worker at close().
        let mut small = guest();
        small.thin.buffer_direct = true;
        assert!(small.thin.words.len() <= HOLD_LIMIT);
        assert!(hold(&mut small.thin));

        let mut non_mergeable = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        non_mergeable.thin.begin(0, std::ptr::null());
        non_mergeable.thin.buffer_direct = true;
        let nm_rec = non_mergeable.thin.recording.clone().unwrap();
        held(&nm_rec.inner).scheduled = true;
        nm_rec.abandoned.store(true, Relaxed);
        wait_value64(ptr(&mut non_mergeable), 0x1000, 0, 1, 0);
        non_mergeable.thin.close();
        assert_eq!(nm_rec.handed.load(Relaxed), 1);
        assert!(non_mergeable.thin.words.is_empty());

        // An oversized list (> HOLD_LIMIT) hands off immediately before/at close(),
        // and pack() preserves submission order across [small1, oversized, small2, small3].
        let mut oversized = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        oversized.thin.begin(0, std::ptr::null());
        oversized.thin.buffer_direct = true;
        let ov_rec = oversized.thin.recording.clone().unwrap();
        held(&ov_rec.inner).scheduled = true;
        ov_rec.abandoned.store(true, Relaxed);
        while oversized.thin.buffer_direct {
            oversized.thin.put(Plain::TOPOLOGY as u64, &[4]);
        }
        assert!(ov_rec.handed.load(Relaxed) >= 1);
        assert!(!oversized.thin.buffer_direct);
        oversized.thin.close();
        assert!(oversized.thin.words.is_empty());

        let mut s1 = guest();
        let mut s2 = guest();
        let mut s3 = guest();
        let order_ptrs = [ptr(&mut s1), ptr(&mut oversized), ptr(&mut s2), ptr(&mut s3)];
        let mut emitted = Vec::new();
        let mut cuts = Vec::new();
        let merged = pack(
            &order_ptrs,
            |f| emitted.push(f.words.len()),
            |why| cuts.push(why),
        );
        assert_eq!(emitted.len(), 2);
        assert_eq!(merged, 1);
        assert_eq!(cuts, [Split::Started]);
        assert!(s1.thin.recording.is_some());
        assert!(oversized.thin.recording.is_some());
        assert!(s2.thin.recording.is_some());
        assert!(s3.thin.recording.is_none());

        // Even while holding table rewrite locks, crossing HOLD_LIMIT
        // publishes via give(false) without waiting or growing unboundedly.
        let _rewriting = Rewriting::begin();
        table_writing(0);
        assert!(holding());
        for large in [false, true] {
            let mut f = Front::default();
            f.begin(0, std::ptr::null());
            f.buffer_direct = true;
            let r = f.recording.clone().unwrap();
            held(&r.inner).scheduled = true;
            r.abandoned.store(true, Relaxed);
            while f.words.len() + 64 < HOLD_LIMIT {
                f.put(Plain::TOPOLOGY as u64, &[4]);
            }
            if large {
                f.put_with(VIEWPORTS, &[1], &[&blob]);
            } else {
                while f.buffer_direct {
                    f.put(Plain::TOPOLOGY as u64, &[4]);
                }
            }
            assert!(r.handed.load(Relaxed) >= 1);
            assert!(!f.buffer_direct);
        }
    }

    #[test]
    fn sixty_five_direct_streams_replay_on_three_native_lists_with_soft_boundaries() {
        let mut guests: Vec<_> = (0..65).map(|_| guest()).collect();
        let pointers: Vec<_> = guests.iter_mut().map(|l| ptr(l)).collect();
        let mut sizes = Vec::new();
        let mut reasons = Vec::new();
        let mut total_clear_states = 0u32;
        let mut total_shading_rates = 0u32;
        let merged = pack(
            &pointers,
            |f| {
                let (host, log) = mock_host_list();
                let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
                // Mock already open. Translate everything after Reset, including Close.
                assert_eq!(f.words[..2], [RESET | 1 << 16, 0]);
                assert!(translate(ptr(&mut back), &f.words[2..], &AtomicBool::new(false)).1);
                log.assert_no_failures();
                total_clear_states += log.clear_states.load(Relaxed);
                total_shading_rates += log.shading_rates.load(Relaxed);
                let ops = log.ops.lock().unwrap();
                assert_eq!(ops.last(), Some(&MockListPixOp::Close));
                let globals = ops
                    .iter()
                    .filter(|op| **op == MockListPixOp::Global(crate::barriers::FULL))
                    .count();
                sizes.push(globals);
            },
            |why| reasons.push(why),
        );
        assert_eq!(sizes, [32, 32, 1]);
        assert_eq!(merged, 62);
        assert_eq!(reasons, [Split::ChunkCap; 2]);
        assert_eq!(total_clear_states, 0);
        assert_eq!(total_shading_rates, 62);
    }

    #[test]
    fn wait_targeted_writes_queries_syncs_and_external_are_isolated() {
        static WAITED_SLOT_ISO: AtomicU64 = AtomicU64::new(0);
        static UNWAITED_SLOT_ISO: AtomicU64 = AtomicU64::new(0);
        static BATCH_SLOT_ISO: AtomicU64 = AtomicU64::new(0);
        let waited_addr = std::ptr::from_ref(&WAITED_SLOT_ISO) as u64;
        super::waited_at(&super::ValueWait::for_test(waited_addr, 0, 0, None));
        let unwaited_addr = std::ptr::from_ref(&UNWAITED_SLOT_ISO) as u64;

        // Positive controls: unwaited WRITE32/WRITE64, unwaited timestamp WRITE64,
        // COPY_BUFFER, COPY_TEXTURE, COPY_RESOURCE, COPY_RESOURCE_X, COPY_MEMORY,
        // RESOLVE, DISPATCH_MESH, DISPATCH_MESH_X, BEGIN/END/RESOLVE_QUERIES,
        // UPLOAD and EXECUTE_INDIRECT are merge-eligible.
        for words in [
            vec![Plain::WRITE32 as u64 | (4 << 16), unwaited_addr, 7, 0, 0],
            vec![Plain::WRITE64 as u64 | (4 << 16), unwaited_addr, 7, 0, 0],
            vec![
                Plain::WRITE64 as u64 | (4 << 16),
                unwaited_addr,
                0,
                0,
                u64::from(GPU_TIMESTAMP),
            ],
            vec![Plain::COPY_BUFFER as u64],
            vec![COPY_TEXTURE],
            vec![Plain::COPY_RESOURCE as u64 | (2 << 16), 0, 0],
            vec![Plain::COPY_RESOURCE_X as u64 | (3 << 16), 0, 0, 0],
            vec![Plain::COPY_MEMORY as u64 | (4 << 16), 0, 0, 0, 0],
            vec![Plain::RESOLVE as u64 | (5 << 16), 0, 0, 0, 0, 0],
            vec![Plain::DISPATCH_MESH as u64 | (3 << 16), 1, 1, 1],
            vec![Plain::DISPATCH_MESH_X as u64 | (4 << 16), 1, 0, 0, 0],
            vec![Plain::BEGIN_QUERY as u64 | (3 << 16), 0, 0, 0],
            vec![Plain::END_QUERY as u64 | (3 << 16), 0, 0, 0],
            vec![Plain::RESOLVE_QUERIES as u64 | (6 << 16), 0, 0, 0, 1, 0, 0],
            vec![Plain::EXECUTE_INDIRECT as u64],
        ] {
            let mut l = guest();
            let tail = l.thin.words.split_off(2);
            l.thin.words.extend(words);
            l.thin.words.extend(tail);
            assert!(matches!(
                classify(&l.thin, &WaitTracker::default()),
                Ok(Kind::Merge(_))
            ));
        }

        // Negative controls: waited WRITE32/WRITE64 (including timestamps), WAIT_VALUE/SYNC_WAIT, unknown op.
        for (words, reason) in [
            (
                vec![Plain::WRITE32 as u64 | (4 << 16), waited_addr, 1, 0, 0],
                Split::WriteCut,
            ),
            (
                vec![Plain::WRITE64 as u64 | (4 << 16), waited_addr, 1, 0, 0],
                Split::WriteCut,
            ),
            (
                vec![
                    Plain::WRITE64 as u64 | (4 << 16),
                    waited_addr,
                    0,
                    0,
                    u64::from(GPU_TIMESTAMP),
                ],
                Split::WriteCut,
            ),
            (vec![Plain::SYNC_WAIT as u64], Split::RepeatSync),
            (vec![Plain::WAIT_VALUE as u64], Split::RepeatSync),
            (vec![Plain::WAIT_VALUE64 as u64], Split::RepeatSync),
            (vec![0xfff0u64], Split::Other),
        ] {
            let mut l = guest();
            let tail = l.thin.words.split_off(2);
            l.thin.words.extend(words);
            l.thin.words.extend(tail);
            assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(reason));
        }

        // Same-batch WAIT_VALUE64 cuts a preceding WRITE64 to that address even
        // when close() already eagerly handed the waiter off to a worker before
        // waited_at() ran (waiter.thin.words is empty, WAITED does not have batch_addr).
        let batch_addr = std::ptr::from_ref(&BATCH_SLOT_ISO) as u64;
        let mut writer = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        writer.thin.begin(0, std::ptr::null());
        writer.thin.buffer_direct = true;
        write64(ptr(&mut writer), batch_addr, 1, 0, 0);
        writer.thin.close();
        let mut waiter = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        waiter.thin.begin(0, std::ptr::null());
        waiter.thin.buffer_direct = true;
        // Mark waiter's recording scheduled so close() hands off without needing a live worker.
        let waiter_rec = waiter.thin.recording.clone().unwrap();
        held(&waiter_rec.inner).scheduled = true;
        wait_value64(ptr(&mut waiter), batch_addr, 0, 1, 0);
        waiter.thin.close();
        assert!(waiter.thin.words.is_empty(), "eager close() must have cleared waiter words");
        assert!(!super::waited(batch_addr, 8), "worker has not run waited_at yet");
        let mut before = guest();
        let ptrs = [ptr(&mut before), ptr(&mut writer), ptr(&mut waiter)];
        let mut reasons = Vec::new();
        let mut emitted = 0;
        assert_eq!(
            pack(&ptrs, |_| emitted += 1, |why| reasons.push(why)),
            0
        );
        assert_eq!(emitted, 2);
        #[cfg(feature = "diagnostics")]
        assert_eq!(reasons, [Split::WriteCut, Split::RepeatSync]);
        #[cfg(not(feature = "diagnostics"))]
        assert_eq!(reasons, [Split::WriteCut, Split::Started]);
        // Abandon waiter_rec cleanly so Drop doesn't wait on a worker.
        waiter_rec.abandoned.store(true, Relaxed);

        // Wide (>64B) same-batch SYNC_WAIT cuts a WRITE64 beyond the first 64 bytes.
        let wide_base = 0x0000_7ffe_1000_0000u64;
        let mut wide_writer = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        wide_writer.thin.begin(0, std::ptr::null());
        wide_writer.thin.buffer_direct = true;
        write64(ptr(&mut wide_writer), wide_base + 64, 1, 0, 0);
        wide_writer.thin.close();
        let mut wide_waiter = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        wide_waiter.thin.begin(0, std::ptr::null());
        wide_waiter.thin.buffer_direct = true;
        let wide_rec = wide_waiter.thin.recording.clone().unwrap();
        held(&wide_rec.inner).scheduled = true;
        sync_wait(ptr(&mut wide_waiter), 0, 0, wide_base, 128);
        wide_waiter.thin.close();
        let mut before_wide = guest();
        let wide_ptrs = [
            ptr(&mut before_wide),
            ptr(&mut wide_writer),
            ptr(&mut wide_waiter),
        ];
        let mut wide_reasons = Vec::new();
        assert_eq!(
            pack(&wide_ptrs, |_| {}, |why| wide_reasons.push(why)),
            0
        );
        assert_eq!(wide_reasons[0], Split::WriteCut);
        wide_rec.abandoned.store(true, Relaxed);

        // Mixed-kind batch: an eagerly handed-off compute waiter (kind == 2)
        // with track_waits enabled still cuts a preceding DIRECT WRITE64.
        static COMPUTE_WAIT_SLOT: AtomicU64 = AtomicU64::new(0);
        let compute_wait_addr = std::ptr::from_ref(&COMPUTE_WAIT_SLOT) as u64;
        let mut direct_writer = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        direct_writer.thin.begin(0, std::ptr::null());
        direct_writer.thin.buffer_direct = true;
        write64(ptr(&mut direct_writer), compute_wait_addr, 7, 0, 0);
        direct_writer.thin.close();
        let mut compute_waiter = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        compute_waiter.thin.begin(2, std::ptr::null());
        compute_waiter.thin.track_waits = true;
        let compute_rec = compute_waiter.thin.recording.clone().unwrap();
        held(&compute_rec.inner).scheduled = true;
        wait_value64(ptr(&mut compute_waiter), compute_wait_addr, 0, 7, 0);
        compute_waiter.thin.close();
        assert!(compute_waiter.thin.words.is_empty());
        let mut before_compute = guest();
        let mixed_ptrs = [
            ptr(&mut before_compute),
            ptr(&mut direct_writer),
            ptr(&mut compute_waiter),
        ];
        let mut mixed_reasons = Vec::new();
        assert_eq!(
            pack(&mixed_ptrs, |_| {}, |why| mixed_reasons.push(why)),
            0
        );
        assert_eq!(mixed_reasons, [Split::WriteCut, Split::Compute]);
        compute_rec.abandoned.store(true, Relaxed);

        // Exact byte-interval checks: adjacent non-overlapping 32-bit writes
        // and writes immediately past a 68-byte SYNC_WAIT do not false-overlap.
        let mut tracker = WaitTracker::default();
        tracker.insert(0x2000, 4);
        assert!(tracker.overlaps(0x2000, 4));
        assert!(!tracker.overlaps(0x2004, 4));
        tracker.insert(0x4000, 68);
        assert!(tracker.overlaps(0x4040, 4));
        assert!(!tracker.overlaps(0x4044, 4));
        // Duplicate intervals coalesce without growing, and many disjoint
        // intervals remain exact (waited cuts, independent unwaited merges).
        for _ in 0..16 {
            tracker.insert(0x4000, 68);
        }
        assert_eq!(tracker.ranges.len(), 2);
        for k in 0..70u64 {
            tracker.insert(0x10_0000 + k * 64, 8);
        }
        assert_eq!(tracker.ranges.len(), 72);
        assert!(tracker.overlaps(0x10_0000 + 69 * 64, 4));
        assert!(!tracker.overlaps(0x9000, 4));

        let mut l = guest();
        l.thin.words[5] |= 1;
        assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(Split::ScopeCut));
        l.thin.words[5] &= !1;
        l.thin.closed = false;
        assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(Split::External));
        l.thin.closed = true;
        l.thin.submitted = true;
        assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(Split::RepeatSync));
        l.thin.submitted = false;
        l.thin.recording.as_ref().unwrap().handed.store(1, Relaxed);
        assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(Split::Started));
        l.thin.recording = Some(Arc::new(Recording::new(2)));
        assert_eq!(classify(&l.thin, &WaitTracker::default()), Err(Split::Compute));
    }

    #[test]
    fn empty_and_untouched_lists_do_not_split_merge_runs() {
        let mut a = guest();
        let mut empty = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        empty.thin.begin(0, std::ptr::null());
        empty.thin.put(CLOSE, &[]);
        empty.thin.closed = true;
        assert!(hold(&mut empty.thin));

        let mut state_only = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        state_only.thin.begin(0, std::ptr::null());
        topology(ptr(&mut state_only), 4);
        state_only.thin.put(CLOSE, &[]);
        state_only.thin.closed = true;
        assert!(hold(&mut state_only.thin));

        let mut untouched = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        let mut b = guest();

        let ptrs = [
            ptr(&mut a),
            ptr(&mut empty),
            ptr(&mut state_only),
            ptr(&mut untouched),
            ptr(&mut b),
        ];
        let mut emitted = 0usize;
        let mut reasons = Vec::new();
        let merged = pack(&ptrs, |_| emitted += 1, |why| reasons.push(why));
        assert_eq!(emitted, 1);
        assert_eq!(merged, 1);
        assert_eq!(reasons, [Split::EmptyOrSkipped; 3]);
        assert!(empty.thin.recording.is_none());
        assert!(state_only.thin.recording.is_none());

        // Held Kind::Empty lists with descriptor/upload ops must clear state_only
        // so EarlyPrefix::ready_prefix rejects them, while scalar-only keeps it.
        let mut scalar_tail = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        scalar_tail.thin.begin(0, std::ptr::null());
        scalar_tail.thin.state_only = true;
        topology(ptr(&mut scalar_tail), 4);
        scalar_tail.thin.put(CLOSE, &[]);
        scalar_tail.thin.closed = true;
        assert!(hold(&mut scalar_tail.thin));
        assert!(scalar_tail.thin.state_only);

        let mut upload_tail = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        upload_tail.thin.begin(0, std::ptr::null());
        upload_tail.thin.state_only = true;
        let _ = allocate_upload(ptr(&mut upload_tail), 32, 16);
        upload_tail.thin.put(CLOSE, &[]);
        upload_tail.thin.closed = true;
        assert!(hold(&mut upload_tail.thin));
        assert!(!upload_tail.thin.state_only);
    }

    #[test]
    fn zero_record_barrier_group_is_not_dropped_as_empty() {
        let mut a = guest();
        let mut zero_group = list_for_test(Object::new(&NEWER_THIN_FUNCTIONS), None);
        zero_group.thin.begin(0, std::ptr::null());
        record_barrier_groups(
            &mut zero_group.thin,
            &[Group {
                kind: 0,
                count: 0,
                records: std::ptr::null(),
            }],
        );
        zero_group.thin.put(CLOSE, &[]);
        zero_group.thin.closed = true;
        assert_eq!(
            classify(&zero_group.thin, &WaitTracker::default()),
            Ok(Kind::Merge([false, false]))
        );
        let mut b = guest();
        let ptrs = [ptr(&mut a), ptr(&mut zero_group), ptr(&mut b)];
        let mut globals = 0usize;
        let merged = pack(
            &ptrs,
            |f| {
                let words = std::mem::take(&mut f.words);
                let (host, log) = mock_host_list();
                let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
                assert!(translate(ptr(&mut back), &words[2..], &AtomicBool::new(false)).1);
                log.assert_no_failures();
                globals += log
                    .ops
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|op| **op == MockListPixOp::Global(crate::barriers::FULL))
                    .count();
            },
            |why| panic!("unexpected split {why:?}"),
        );
        assert_eq!(merged, 2);
        assert_eq!(globals, 3);
    }

    #[test]
    fn soft_boundary_preserves_full_barrier_and_falls_back_on_rt_or_foreign_state() {
        let (host, log) = mock_host_list();
        let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
        let heap = crate::descriptor::test_view_heap();
        let handle: This = std::ptr::from_ref(&*heap).cast();
        back.state.with(|s| {
            s.set_heaps(&[handle]);
            assert!(s.has_heaps());
        });
        back.host
            .as_ref()
            .unwrap()
            .after_full_barrier
            .store(true, Relaxed);
        boundary(ptr(&mut back), std::ptr::null());
        back.state.with(|s| assert!(!s.has_heaps()));
        // Soft boundary avoids ClearState and preserves after_full_barrier.
        assert!(back.host.as_ref().unwrap().after_full_barrier.load(Relaxed));
        assert_eq!(log.clear_states.load(Relaxed), 0);
        assert_eq!(log.shading_rates.load(Relaxed), 1);

        // Foreign internal pass state falls back to ClearState and clears after_full_barrier.
        let host = back.host.as_ref().unwrap();
        host.internal_pass_bound();
        host.guest_boundary();
        assert!(!host.after_full_barrier.load(Relaxed));
        assert_eq!(log.clear_states.load(Relaxed), 1);
        assert_eq!(log.shading_rates.load(Relaxed), 1);

        // RT state also falls back to ClearState and clears after_full_barrier.
        host.after_full_barrier.store(true, Relaxed);
        host.note_rt_read();
        host.guest_boundary();
        assert!(!host.after_full_barrier.load(Relaxed));
        assert_eq!(log.clear_states.load(Relaxed), 2);
        assert_eq!(log.shading_rates.load(Relaxed), 1);

        // Directory tracking resets across guest boundaries so a later guest
        // re-refreshes after an intervening deferred buffer copy even with the
        // same hand-out count.
        let first_pass = host.directory_pass(10, false);
        assert!(first_pass.reads(1));
        assert!(!host.directory_pass(10, false).reads(1));
        let mut buf = [0u8; 16];
        host.defer_copy(buf.as_mut_ptr(), buf.as_ptr(), 16, crate::host::StepFrom::CopyRegion);
        host.guest_boundary();
        assert!(host.directory_pass(10, false).reads(1));
        host.close();
        let mut evicted = crate::host::RecycledBindBuffers::default();
        host.release_collecting(&mut evicted);
        assert_eq!(evicted.guest_refs.len(), 1);
        assert!(evicted.guest_refs[0].is::<GuestState>());
        drop(evicted);
        log.assert_no_failures();
    }

    #[test]
    fn retained_object_moves_to_group_owner() {
        use super::super::retained_com_tests::{Fake, add_ref, release};
        let vtable = [
            std::ptr::null(),
            add_ref as *const () as *const std::ffi::c_void,
            release as *const () as *const std::ffi::c_void,
        ];
        let mut object = Fake {
            vtable: vtable.as_ptr(),
            refs: 1.into(),
        };
        let mut owner = recorded(std::ptr::from_mut(&mut object).cast());
        assert_eq!(object.refs.load(Relaxed), 2);
        assert!(hold(&mut owner.thin));
        let mut first = guest();
        assert_eq!(pack(&[ptr(&mut first), ptr(&mut owner)], |_| {}, |_| {}), 1);
        drop(owner);
        assert_eq!(object.refs.load(Relaxed), 2);
        let recording = first.thin.recording.clone().unwrap();
        held(&recording.inner).scheduled = true;
        first.thin.give(false);
        let (host, _) = mock_host_list();
        let mut back = list_for_test(Object::new(&LIST_FUNCTIONS), Some(host));
        retain_until_done(ptr(&mut back), &recording);
        drop(recording);
        drop(first);
        assert_eq!(object.refs.load(Relaxed), 2);
        let mut evicted = crate::host::RecycledBindBuffers::default();
        let host = back.host.as_ref().unwrap();
        host.close();
        host.release_collecting(&mut evicted);
        assert_eq!(object.refs.load(Relaxed), 2);
        drop(evicted);
        assert_eq!(object.refs.load(Relaxed), 1);
    }

    #[test]
    fn duplicate_submission_preserves_both_recordings() {
        let (mut a, mut b) = (guest(), guest());
        let (a, b) = (ptr(&mut a), ptr(&mut b));
        assert_eq!(
            pack(&[a, b, a], |_| {}, |s| assert_eq!(s, Split::RepeatSync)),
            0
        );
        assert!(
            classify(front(a), &WaitTracker::default()).is_ok()
                && classify(front(b), &WaitTracker::default()).is_ok()
        );
    }
}
