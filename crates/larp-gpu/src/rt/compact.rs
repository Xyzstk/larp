//! Compaction of the prebuilt structures (`LARP_RT_COMPACT_PREBUILT`: on by default on a Radeon
//! RX 6000 or 7000, never under Wine; [`wanted`]). The title compacts what it builds itself; what
//! it rehydrates came compact out of its file and is built in full here, so it stands at its full
//! size for as long as it lives.
//!
//! A prebuilt bottom level that takes no updates is built with `ALLOW_COMPACTION`. Once the list
//! that built it has run, the title's next build call, at most once a frame, copies some of them
//! compacted into ranges of their own ([`Lease`]); once that list has run as well, the map names the
//! copy and the full one goes with its last holder.
//!
//! What a list did is told by two things. A token the list holds is dropped when the list is reset
//! after it has run, or without running: from then on it neither runs nor runs again. A qword the
//! list's last command on it writes is not 0 only if it ran. So a list that was never submitted, or
//! was submitted twice, leaves nothing half done.
//!
//! While this is on, a range is written once, by one build or one copy: a rehydrate where a
//! structure stands takes a new range ([`in_place`]), and so no build writes what a copy has yet to
//! read. A structure whose memory is taken back, or that is rehydrated again, while its copy is
//! under way is another one by its range, and the copy is dropped.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::*;

/// Structures looked at, and copied, in one step, and the bytes copied (their full sizes): one
/// alone may be larger, up to [`TWICE_BYTES`].
const LOOKS: usize = 256;
const COPIES_MOST: usize = 64;
const COPY_BYTES: u64 = 8 << 20;
/// The most that may stand twice, in bytes of the full sizes: the full range and the copy's, from
/// the copy's recording until the last holder of the full one is gone (a top level built before
/// holds it past the copy, [`Holds`]). A larger structure stays as it is. The ranges' buffers are
/// made in steps of [`SLAB`].
const TWICE_BYTES: u64 = 32 << 20;

/// Whether prebuilt structures are compacted where `LARP_RT_COMPACT_PREBUILT` says `asked`, on a
/// card of the RX 6000 or 7000 family (`radeon`) or another.
///
/// By family and not by how much memory the card has: cards of the RTX 50 and RX 9000 families
/// were lost with an earlier form of these copies, for a cause nobody found, and a rule by memory
/// would turn them on for the small cards of just these. A card with memory to spare loses nothing
/// by them: a step is bounded, and so is what stands twice. The other families follow, and the
/// switch goes, once it is known that they are not lost. Never under Wine: vkd3d-proton on NVIDIA
/// faulted on compacted structures of another kind ([`kept_whole`]).
fn wanted(asked: Option<bool>, wine: bool, radeon: bool) -> bool {
    !wine && asked.unwrap_or(radeon)
}

/// [`wanted`] on this host; said once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = larp_core::switch::asked("LARP_RT_COMPACT_PREBUILT");
        let radeon = crate::host::is_windows_rx_6000_or_7000();
        let on = wanted(asked, crate::host::on_wine(), radeon);
        if on || asked.is_some() {
            tracing::info!(
                on,
                "host ray tracing: compaction of prebuilt structures (LARP_RT_COMPACT_PREBUILT; by default on a Radeon RX 6000 or 7000, not under Wine)"
            );
        }
        on
    })
}

/// Whether a rehydrate with these build flags is built to be compacted by the layer.
pub(super) fn takes(top: bool, count: u32, flags: u32) -> bool {
    !top && count > 0 && flags & (ALLOW_UPDATE | ALLOW_COMPACTION) == 0
}

/// Whether a build may go into the range of the prebuilt structure that stands at its address
/// (`updatable`: built with `ALLOW_UPDATE`). A structure that takes updates is never compacted here,
/// so no copy reads its range.
pub(super) fn in_place(on: bool, updatable: bool) -> bool {
    !on || updatable
}

/// Whether a prebuilt structure of the size and level `now` may be cloned into the room taken for
/// the one that stood at its address, `then`: the compacted copy of it, or a smaller one.
pub(super) fn stands_in(on: bool, now: (u64, bool), then: (u64, bool)) -> bool {
    on && now.0 <= then.0 && now.1 == then.1
}

/// A qword the card writes: 0 until then.
trait Word {
    fn get(&self) -> u64;
}

#[derive(Clone)]
struct Slot(Arc<PostBuild>, u32);

impl Word for Slot {
    fn get(&self) -> u64 {
        let Slot(post, at) = self;
        // SAFETY: the mapping of a buffer of more than `at` qwords, alive while `post` is; the
        // card writes it whole.
        unsafe { std::ptr::read_volatile(post.data.cast::<u64>().add(*at as usize)) }
    }
}

/// A full build that may be compacted.
struct Built<L, W> {
    name: u64,
    range: Weak<L>,
    /// Dropped with the list that builds it.
    list: Weak<()>,
    /// Its compacted size.
    size: W,
}

/// A copy recorded and not yet known to have run.
struct Copying<L, W> {
    of: Built<L, W>,
    /// The full size, as counted in [`TWICE_BYTES`].
    bytes: u64,
    to: Arc<L>,
    list: Weak<()>,
    /// The copy's size, written behind it.
    ran: W,
}

/// A copy to record: of what, its range (held) and the size it takes.
struct Pick<L, W> {
    of: Built<L, W>,
    from: Arc<L>,
    size: u64,
}

struct Work<L, W> {
    built: VecDeque<Built<L, W>>,
    copying: Vec<Copying<L, W>>,
    /// Full ranges whose copies have run, with their sizes: gone with their last holders.
    replaced: Vec<(Weak<L>, u64)>,
    /// The most that stood twice so far.
    most: u64,
}

fn over(list: &Weak<()>) -> bool {
    list.strong_count() == 0
}

impl<L, W: Word> Work<L, W> {
    const fn new() -> Self {
        Self { built: VecDeque::new(), copying: Vec::new(), replaced: Vec::new(), most: 0 }
    }

    /// The copies that have run. One whose list ended without running is to be made again. A range
    /// no longer needed goes to `let_go`, to be dropped without this lock: a range's end takes a
    /// lock that is held while the driver makes a buffer.
    fn ran(&mut self, let_go: &mut Vec<Arc<L>>) -> Vec<Copying<L, W>> {
        let mut ran = Vec::new();
        for i in (0..self.copying.len()).rev() {
            if !over(&self.copying[i].list) {
                continue;
            }
            let c = self.copying.swap_remove(i);
            if c.ran.get() != 0 {
                self.replaced.push((c.of.range.clone(), c.bytes));
                ran.push(c);
            } else {
                let_go.push(c.to);
                self.built.push_back(c.of);
            }
        }
        ran
    }

    /// The bytes of the full ranges that stand beside a copy.
    fn twice(&mut self) -> u64 {
        self.replaced.retain(|(range, _)| range.strong_count() > 0);
        let replaced: u64 = self.replaced.iter().map(|r| r.1).sum();
        replaced + self.copying.iter().map(|c| c.bytes).sum::<u64>()
    }

    /// The structures to copy now, `most` at most, given the length of a range and whether the map
    /// still names it.
    /// `let_go` as for [`Self::ran`].
    fn pick(
        &mut self,
        most: usize,
        len: impl Fn(&L) -> u64,
        stands: impl Fn(u64, &Arc<L>) -> bool,
        let_go: &mut Vec<Arc<L>>,
    ) -> Vec<Pick<L, W>> {
        let mut picks = Vec::new();
        let mut bytes = 0;
        let twice = self.twice();
        let room = TWICE_BYTES.saturating_sub(twice);
        for _ in 0..self.built.len().min(LOOKS) {
            let Some(b) = self.built.pop_front() else { break };
            let Some(from) = b.range.upgrade() else { continue };
            if !stands(b.name, &from) {
                let_go.push(from);
                continue;
            }
            if !over(&b.list) {
                let_go.push(from);
                self.built.push_back(b);
                continue;
            }
            // (0: the build never ran, or a card that gives no size)
            let (size, full) = (b.size.get(), len(&from));
            if size == 0 || size.saturating_add(full / 8) > full || full > TWICE_BYTES {
                let_go.push(from);
                continue;
            }
            if picks.len() == most || (bytes > 0 && bytes + full > COPY_BYTES) || bytes + full > room {
                let_go.push(from);
                self.built.push_front(b);
                break;
            }
            bytes += full;
            picks.push(Pick { of: b, from, size });
        }
        self.most = self.most.max(twice + bytes);
        picks
    }
}

/// Not held while the driver makes a buffer: every thread that rehydrates structures takes it
/// ([`built`]).
static WORK: Mutex<Work<Lease, Slot>> = Mutex::new(Work::new());

fn work() -> std::sync::MutexGuard<'static, Work<Lease, Slot>> {
    WORK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Prebuilt structures built on `l` to be compacted: name, range and compacted size's qword.
pub(super) fn built(l: &HostList, structures: Vec<(u64, Arc<Lease>, (Arc<PostBuild>, u32))>) {
    if structures.is_empty() {
        return;
    }
    let token = Arc::new(());
    let list = Arc::downgrade(&token);
    l.hold(Box::new(token));
    work().built.extend(structures.into_iter().map(|(name, range, (post, at))| Built {
        name,
        range: Arc::downgrade(&range),
        list: list.clone(),
        size: Slot(post, at),
    }));
}

/// The ranges of `picks` from `take`, given each its size, and the structures left for a later
/// step: the first that gets none ends the step. Memory is short then, and to ask for each of the
/// others would have the driver make, and refuse, a buffer for every one of them in every frame.
fn places<L, W, T>(picks: Vec<Pick<L, W>>, mut take: impl FnMut(u64) -> Option<T>) -> (Vec<(Pick<L, W>, T)>, Vec<Built<L, W>>) {
    let mut picks = picks.into_iter();
    let mut placed = Vec::with_capacity(picks.len());
    while let Some(pick) = picks.next() {
        let Some(to) = take(pick.size) else {
            return (placed, std::iter::once(pick).chain(picks).map(|p| p.of).collect());
        };
        placed.push((pick, to));
    }
    (placed, Vec::new())
}

/// Whether [`step`] is to be made now: once a frame.
pub(super) fn due() -> bool {
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    if !on() {
        return false;
    }
    let frame = crate::queue::presented();
    FRAME.swap(frame, Ordering::Relaxed) != frame
}

/// The copies one step records at most where `most` units are recorded at once
/// (`crate::list::builds_most`), and the units they are charged as: each as a build whose size is
/// asked for, and the barriers around them as a run's.
pub(super) fn share(most: u32) -> (usize, u32) {
    let each = crate::list::build_units(0, 1);
    let copies = (most.saturating_sub(crate::list::BUILD_RUN_UNITS) / each).clamp(1, COPIES_MOST as u32);
    (copies as usize, crate::list::BUILD_RUN_UNITS + copies * each)
}

/// Names the copies that have run in the map, and records some more, `most` at most, on `l`, a list
/// the title's builds were just recorded on. When it is [`due`].
pub(super) fn step(l: &HostList, most: usize) {
    /// One step at a time: what one has picked and not yet recorded counts for no other. Only
    /// tried, so no thread waits for it.
    static STEP: Mutex<()> = Mutex::new(());
    let _step = match STEP.try_lock() {
        Ok(step) => step,
        Err(std::sync::TryLockError::Poisoned(step)) => step.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    let mut let_go = Vec::new();
    let (ran, stood) = {
        let mut work = work();
        (work.ran(&mut let_go), work.most)
    };
    if !ran.is_empty() {
        name_copies(ran, stood);
    }
    let picks = {
        let m = map_read();
        let stands = |name, range: &Arc<Lease>| {
            m.as_ref()
                .and_then(|m| m.get(&name))
                .and_then(|s| s.lease.as_ref())
                .is_some_and(|l| Arc::ptr_eq(l, range))
        };
        // (the map's lock is taken before this one, never after it)
        work().pick(most, |l| l.len, stands, &mut let_go)
    };
    drop(let_go);
    if picks.is_empty() {
        return;
    }
    let made = l.list.cast::<ID3D12GraphicsCommandList4>().ok().zip(post_build(picks.len() as u64));
    let Some((l4, post)) = made else {
        let again: Vec<_> = picks.into_iter().map(|p| p.of).collect();
        work().built.extend(again);
        return;
    };
    let token = Arc::new(());
    let (placed, again) = places(picks, Lease::take);
    let mut copies = Vec::with_capacity(placed.len());
    let mut copying = Vec::with_capacity(placed.len());
    for (at, (Pick { of, from, .. }, (to, resource))) in placed.into_iter().enumerate() {
        let to = Arc::new(to);
        copies.push((from.gpu, to.gpu));
        l.keep(&resource);
        l.hold(Box::new([from.clone(), to.clone()]));
        copying.push(Copying {
            of,
            bytes: from.len,
            to,
            list: Arc::downgrade(&token),
            ran: Slot(post.clone(), at as u32),
        });
    }
    let slots: Vec<u64> = copying.iter().map(|c| 8 * u64::from(c.ran.1)).collect();
    {
        let mut work = work();
        work.copying.append(&mut copying);
        work.built.extend(again);
    }
    if copies.is_empty() {
        return;
    }
    l.hold(Box::new(token));
    l.hold(Box::new(post.clone()));
    l.keep(&post.resource);
    l.note_rt_write();
    crate::barriers::flush(l);
    // SAFETY: an open list; the ranges, their buffers and the qwords' buffer live while it holds
    // them. The sources were built by a list that has run and are written by no other; the
    // qwords' buffer is new, in the common state.
    unsafe {
        let post_gpu = post.resource.GetGPUVirtualAddress();
        let slots: Vec<u64> = slots.iter().map(|at| post_gpu + at).collect();
        record_copies(&l4, &post.resource, &copies, &slots);
    }
    #[cfg(feature = "diagnostics")]
    for _ in 0..2 {
        crate::barriers::other_barrier(l);
    }
}

/// Compacts each (source, destination) of `copies` and has each destination's size written at its
/// address of `slots`, in `post`.
///
/// # Safety
/// `list` is open; every address and `post`, in the common state, live until it has run; each source
/// was built with `ALLOW_COMPACTION` by a list that has run, and each destination has room for its
/// compacted size and is used by nothing else.
unsafe fn record_copies(list: &ID3D12GraphicsCommandList4, post: &ID3D12Resource, copies: &[(u64, u64)], slots: &[u64]) {
    // SAFETY: the caller's promise.
    unsafe {
        list.ResourceBarrier(&[
            uav_barrier(),
            transition(post, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        for &(from, to) in copies {
            list.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
        }
        list.ResourceBarrier(&[uav_barrier()]);
        for (&(_, to), &slot) in copies.iter().zip(slots) {
            let info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: slot,
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_CURRENT_SIZE,
            };
            list.EmitRaytracingAccelerationStructurePostbuildInfo(&info, &[to]);
        }
    }
}

/// The map names the copies instead of the structures they were made of, where those still stand. A
/// top level built before keeps the full ones it names ([`Holds`]). `most`: [`Work::most`], for the
/// log.
fn name_copies(ran: Vec<Copying<Lease, Slot>>, most: u64) {
    static TOTAL: Mutex<(u64, u64, u64, Option<Instant>)> = Mutex::new((0, 0, 0, None));
    let (mut n, mut from, mut to) = (0, 0, 0);
    // Dropped with no lock of the map held.
    let mut old = Vec::with_capacity(ran.len());
    {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        let slabs = slabs();
        for c in &ran {
            let Some(s) = m.get_mut(&c.of.name) else { continue };
            let same = s.lease.as_ref().is_some_and(|l| Weak::ptr_eq(&Arc::downgrade(l), &c.of.range));
            let Some(resource) = slabs.by_id.get(&c.to.slab).map(|b| b.resource.clone()).filter(|_| same) else {
                continue;
            };
            (n, from, to) = (n + 1, from + s.size, to + c.to.len);
            (s.gpu, s.size) = (c.to.gpu, c.to.len);
            old.push((std::mem::replace(&mut s.resource, resource), s.lease.replace(c.to.clone())));
            // Its page of the table is made again, or it keeps the full one's address and range.
            bottom_changed(c.of.name);
        }
    }
    drop(old);
    let mut total = TOTAL.lock().unwrap_or_else(|e| e.into_inner());
    total.0 += n;
    total.1 += from;
    total.2 += to;
    let due = total.3.is_none_or(|at| at.elapsed() >= Duration::from_secs(60));
    if n > 0 && due {
        total.3 = Some(Instant::now());
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::info!(
            "host ray tracing: {} prebuilt structures compacted so far, {:.1} MB to {:.1} MB; at most {:.1} MB of them stood beside their copies",
            total.0,
            mb(total.1),
            mb(total.2),
            mb(most)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Word for Arc<AtomicU64> {
        fn get(&self) -> u64 {
            self.load(Ordering::Relaxed)
        }
    }

    type W = Arc<AtomicU64>;

    fn word(v: u64) -> W {
        Arc::new(AtomicU64::new(v))
    }

    /// A range is its length here.
    fn full(work: &mut Work<u64, W>, name: u64, range: &Arc<u64>, list: &Arc<()>, size: u64) {
        work.built.push_back(Built { name, range: Arc::downgrade(range), list: Arc::downgrade(list), size: word(size) });
    }

    fn pick(work: &mut Work<u64, W>) -> Vec<Pick<u64, W>> {
        work.pick(COPIES_MOST, |l| *l, |_, _| true, &mut Vec::new())
    }

    /// Records `p` on `list`: the qword its run will write.
    fn copy(work: &mut Work<u64, W>, p: Pick<u64, W>, list: &Arc<()>) -> W {
        let ran = word(0);
        let to = Arc::new(p.size);
        work.copying.push(Copying { bytes: *p.from, of: p.of, to, list: Arc::downgrade(list), ran: ran.clone() });
        ran
    }

    #[test]
    fn a_structure_is_copied_once_its_build_has_run_and_named_once_its_copy_has() {
        let mut work = Work::new();
        let (range, build, copying) = (Arc::new(1000), Arc::new(()), Arc::new(()));
        full(&mut work, 7, &range, &build, 400);
        assert!(pick(&mut work).is_empty(), "the building list may still run, or run again");
        drop(build);
        let p = pick(&mut work).pop().expect("ready");
        assert_eq!((p.of.name, p.size), (7, 400));
        let ran = copy(&mut work, p, &copying);
        assert!(work.ran(&mut Vec::new()).is_empty(), "not submitted yet");
        // It ran once, and is submitted a second time: its destination is written again.
        ran.store(400, Ordering::Relaxed);
        assert!(work.ran(&mut Vec::new()).is_empty());
        assert!(pick(&mut work).is_empty(), "under way: not copied twice");
        drop(copying);
        let done = work.ran(&mut Vec::new());
        assert_eq!((done.len(), done[0].of.name, *done[0].to), (1, 7, 400));
        assert!(work.copying.is_empty() && work.built.is_empty());
    }

    #[test]
    fn a_list_never_submitted_leaves_nothing_under_way() {
        let mut work = Work::new();
        let range = Arc::new(1000);
        full(&mut work, 7, &range, &Arc::new(()), 400);
        let copying = Arc::new(());
        let p = pick(&mut work).pop().expect("ready");
        copy(&mut work, p, &copying);
        drop(copying);
        assert!(work.ran(&mut Vec::new()).is_empty());
        assert!(work.copying.is_empty());
        assert_eq!(pick(&mut work).len(), 1, "copied again");
        // The build itself never ran: there is nothing to copy.
        full(&mut work, 8, &range, &Arc::new(()), 0);
        assert!(pick(&mut work).is_empty() && work.built.is_empty());
    }

    #[test]
    fn a_structure_freed_or_built_again_is_not_copied() {
        let mut work = Work::new();
        let range = Arc::new(1000);
        full(&mut work, 7, &range, &Arc::new(()), 400);
        assert!(work.pick(COPIES_MOST, |l| *l, |_, _| false, &mut Vec::new()).is_empty(), "the map names another range");
        assert!(work.built.is_empty());
        full(&mut work, 7, &range, &Arc::new(()), 400);
        drop(range);
        assert!(pick(&mut work).is_empty() && work.built.is_empty(), "its range is gone");
        // Built again or freed while its copy is under way: the copy names its source's range, which
        // is no longer the one that stands, and keeps it from being handed out.
        let range = Arc::new(1000);
        full(&mut work, 7, &range, &Arc::new(()), 400);
        let copying = Arc::new(());
        let p = pick(&mut work).pop().expect("ready");
        copy(&mut work, p, &copying).store(1, Ordering::Relaxed);
        drop(copying);
        let again = Arc::new(1000);
        let done = work.ran(&mut Vec::new());
        assert!(Weak::ptr_eq(&Arc::downgrade(&range), &done[0].of.range));
        assert!(!Weak::ptr_eq(&Arc::downgrade(&again), &done[0].of.range));
    }

    #[test]
    fn a_step_copies_a_bounded_amount() {
        let mut work = Work::new();
        let small = Arc::new(1000);
        let done = Arc::new(());
        for name in 0..200 {
            full(&mut work, name, &small, &done, 400);
        }
        drop(done);
        assert_eq!(pick(&mut work).len(), COPIES_MOST);
        work.built.clear();
        let large = Arc::new(3 << 20);
        for name in 0..100 {
            full(&mut work, name, &large, &Arc::new(()), 1 << 20);
        }
        let list = Arc::new(());
        let mut copied = 0;
        loop {
            let picks = pick(&mut work);
            assert!(picks.len() <= 2, "8 MB a step");
            if picks.is_empty() {
                break;
            }
            copied += picks.len();
            for p in picks {
                copy(&mut work, p, &list);
            }
        }
        assert_eq!(copied, 10, "32 MB under way at the most");
        assert_eq!(work.most, 30 << 20);
        // One over what a step copies goes alone; one over what may stand twice never, and what
        // waits behind it goes at once.
        let mut work = Work::new();
        let (huge, big) = (Arc::new(TWICE_BYTES + 1), Arc::new(TWICE_BYTES));
        full(&mut work, 1, &huge, &Arc::new(()), 1 << 20);
        full(&mut work, 2, &big, &Arc::new(()), 1 << 20);
        full(&mut work, 3, &small, &Arc::new(()), 400);
        let names = |picks: Vec<Pick<u64, W>>| picks.iter().map(|p| p.of.name).collect::<Vec<_>>();
        assert_eq!(names(pick(&mut work)), [2]);
        assert_eq!(names(pick(&mut work)), [3]);
        assert!(work.built.is_empty());
        // Too little to gain.
        full(&mut work, 2, &small, &Arc::new(()), 900);
        assert!(pick(&mut work).is_empty() && work.built.is_empty());
    }

    /// Where the title's lists are cut (`LARP_LIST_CUT`), a step is charged like the builds and
    /// copies no more than a list has room for after a cut; elsewhere [`COPIES_MOST`].
    #[test]
    fn a_step_copies_no_more_than_a_cut_list_takes() {
        assert_eq!(share(u32::MAX).0, COPIES_MOST, "not cut");
        let (limit, _, most) = crate::list::TEST_LIMITS;
        let (copies, units) = share(most);
        assert!(copies > 1 && units <= most, "{copies} copies, {units} units");
        assert_eq!(units, crate::list::BUILD_RUN_UNITS + 5 * copies as u32, "each copy, and the ask for its size");
        // Behind a list with no room left, it goes on a fresh one and fits there.
        assert!(crate::list::lists_of(limit - 1, [units]).iter().all(|&held| held < limit));
        assert_eq!(share(1).0, 1, "never none");
        let mut work = Work::new();
        let small = Arc::new(1000);
        for name in 0..200 {
            full(&mut work, name, &small, &Arc::new(()), 400);
        }
        assert_eq!(work.pick(copies, |l| *l, |_, _| true, &mut Vec::new()).len(), copies);
        assert_eq!(work.built.len(), 200 - copies, "the others wait for the next step");
    }

    #[test]
    fn a_step_ends_at_the_first_range_it_cannot_have() {
        let mut work = Work::new();
        let range = Arc::new(1000);
        for name in 0..6 {
            full(&mut work, name, &range, &Arc::new(()), 400 + name);
        }
        let picks = pick(&mut work);
        assert_eq!(picks.len(), 6);
        // Memory for two: the third is asked for, and nothing behind it.
        let mut asked = Vec::new();
        let (placed, again) = places(picks, |size| {
            asked.push(size);
            (asked.len() <= 2).then_some(size)
        });
        assert_eq!(asked, [400, 401, 402]);
        assert_eq!(placed.iter().map(|(p, to)| (p.of.name, *to)).collect::<Vec<_>>(), [(0, 400), (1, 401)]);
        assert_eq!(again.iter().map(|b| b.name).collect::<Vec<_>>(), [2, 3, 4, 5], "none is lost");
        work.built.extend(again);
        let (placed, again) = places(pick(&mut work), Some);
        assert_eq!((placed.len(), again.len()), (4, 0), "a later step has them");
    }

    #[test]
    fn two_radeon_families_have_it_by_default_and_the_switch_wins() {
        assert!(wanted(None, false, true));
        assert!(!wanted(None, false, false), "RTX 50 and RX 9000 cards were lost with it");
        assert!(!wanted(Some(false), false, true));
        assert!(wanted(Some(true), false, false));
        for asked in [None, Some(false), Some(true)] {
            assert!(!wanted(asked, true, true), "never under Wine");
        }
    }

    #[test]
    fn a_full_range_counts_until_its_last_holder_is_gone() {
        let mut work = Work::new();
        let (first, second) = (Arc::new(TWICE_BYTES), Arc::new(1000));
        full(&mut work, 1, &first, &Arc::new(()), 1 << 20);
        full(&mut work, 2, &second, &Arc::new(()), 400);
        let list = Arc::new(());
        let p = pick(&mut work).pop().expect("ready");
        copy(&mut work, p, &list).store(1, Ordering::Relaxed);
        assert!(pick(&mut work).is_empty(), "the copy is under way");
        drop(list);
        assert_eq!(work.ran(&mut Vec::new()).len(), 1);
        // The map names the copy now; a top level built before still holds the full one.
        assert!(pick(&mut work).is_empty(), "both still stand");
        drop(first);
        assert_eq!(pick(&mut work).len(), 1);
        assert_eq!(work.most, TWICE_BYTES);
    }

    #[test]
    fn no_range_ends_under_the_lock() {
        let mut work = Work::new();
        let mut let_go = Vec::new();
        // One the map no longer names, as its last holder goes.
        full(&mut work, 1, &Arc::new(1000), &Arc::new(()), 400);
        let gone = Arc::new(1000);
        full(&mut work, 2, &gone, &Arc::new(()), 400);
        assert!(work.pick(COPIES_MOST, |l| *l, |_, _| false, &mut let_go).is_empty());
        assert!(let_go.iter().any(|r| Arc::ptr_eq(r, &gone)) && let_go.len() == 1);
        // The place taken for a copy that never ran.
        let range = Arc::new(1000);
        full(&mut work, 3, &range, &Arc::new(()), 400);
        let p = pick(&mut work).pop().expect("ready");
        copy(&mut work, p, &Arc::new(()));
        let_go.clear();
        assert!(work.ran(&mut let_go).is_empty());
        assert_eq!(let_go, [Arc::new(400)]);
    }

    /// The table made after the map names a copy has the copy's address and holds its range, and the
    /// full one's range goes with the table made before. In a process of its own: the map, the slabs
    /// and the table are the process's.
    #[test]
    fn the_next_table_names_and_holds_the_copy() {
        use crate::host::pix_test_support::mock_resource;

        crate::host::alone_in_process::alone(module_path!(), "the_next_table_names_and_holds_the_copy", &[], || {
            const SLAB_GPU: u64 = 1 << 40;
            const NAME: u64 = 5 * LIVE_PAGE + 256;
            const OTHER: u64 = 9 * LIVE_PAGE;
            // `used` counts one range more than is taken, so the slab is never let go.
            slabs().by_id.insert(
                0,
                Slab { resource: mock_resource(), sparse: None, gpu: SLAB_GPU, len: SLAB, free: Runs::new(SLAB), used: 256 },
            );
            let range = |len| {
                let (lease, resource) = Lease::take(len).expect("the slab has room");
                (Arc::new(lease), resource)
            };
            let structure = |(lease, resource): &(Arc<Lease>, ID3D12Resource)| Structure {
                resource: resource.clone(),
                gpu: lease.gpu,
                size: lease.len,
                lease: Some(lease.clone()),
                span: None,
                top: false,
                updatable: false,
                build_flags: 0,
                geom_sig: 0,
                holds: None,
                range: None,
                ranges: None,
                compactable: false,
                compacted: None,
                updated: None,
                indices: None,
            };
            let (full, other) = (range(4096), range(4096));
            {
                let mut m = map();
                let m = m.get_or_insert_with(BTreeMap::new);
                put(m, NAME, structure(&full));
                put(m, OTHER, structure(&other));
            }
            let before = live();
            assert_eq!(before.table, [NAME, full.0.gpu, OTHER, other.0.gpu]);

            let words = Box::leak(Box::new([1024u64; 2]));
            let post = Arc::new(PostBuild { resource: mock_resource(), data: words.as_mut_ptr().cast() });
            let (to, _) = range(1024);
            let copy = Copying {
                of: Built {
                    name: NAME,
                    range: Arc::downgrade(&full.0),
                    list: Weak::new(),
                    size: Slot(post.clone(), 0),
                },
                bytes: 4096,
                to: to.clone(),
                list: Weak::new(),
                ran: Slot(post, 1),
            };
            name_copies(vec![copy], 0);

            let after = live();
            assert_eq!(after.table, [NAME, to.gpu, OTHER, other.0.gpu]);
            let full_one = Arc::downgrade(&full.0);
            drop(full);
            assert!(full_one.strong_count() > 0, "the table made before holds it");
            drop(before);
            assert_eq!(full_one.strong_count(), 0, "nothing names the full one any more");
        });
    }

    #[test]
    fn only_a_prebuilt_bottom_level_without_updates_is_taken() {
        assert!(takes(false, 1, 0));
        assert!(!takes(true, 1, 0));
        assert!(!takes(false, 0, 0));
        assert!(!takes(false, 1, ALLOW_UPDATE));
        assert!(!takes(false, 1, ALLOW_COMPACTION), "the title's own to compact");
        assert!(stands_in(true, (400, false), (1000, false)));
        assert!(!stands_in(true, (1001, false), (1000, false)), "it would not fit");
        assert!(!stands_in(true, (400, true), (1000, false)));
        assert!(!stands_in(false, (400, false), (1000, false)));
        assert!(in_place(false, false) && in_place(true, true) && !in_place(true, false));
    }

    /// On a card that builds structures: the copy takes no more than the compacted size, and the
    /// qword that says it ran is written.
    #[test]
    fn a_compaction_copy_says_its_size_on_the_card() {
        compaction_copy_on_card(false);
    }

    /// The reserved-slab path must preserve a neighboring structure and a compacted copy
    /// through changes in the mappings of other tiles.
    #[test]
    #[ignore = "physical tiled-resource ray tracing device"]
    fn a_sparse_prebuilt_compaction_preserves_neighbors_on_the_card() {
        // Do not invoke raw sparse mapping around the layer's Wine driver guards.
        if crate::host::on_wine() {
            eprintln!("skipped: use the layer's sparse policy under Wine");
            return;
        }
        compaction_copy_on_card(true);
    }

    fn compaction_copy_on_card(sparse: bool) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let mut device: Option<ID3D12Device5> = None;
        // SAFETY: the default adapter's device.
        let made = unsafe { D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device) };
        let Some(device) = made.ok().and(device) else {
            eprintln!("skipped: no such device");
            return;
        };
        if crate::host::raytracing_tier(&device.cast().unwrap()).unwrap_or(0) < D3D12_RAYTRACING_TIER_1_0.0 {
            eprintln!("skipped: no ray tracing");
            return;
        }
        if sparse {
            use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
            // SAFETY: plain DXGI queries on the device and its adapter.
            let desc = unsafe {
                CreateDXGIFactory1::<IDXGIFactory4>()
                    .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
                    .and_then(|adapter| adapter.GetDesc1())
            };
            let Ok(desc) = desc else {
                eprintln!("skipped: adapter identity is unavailable");
                return;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                eprintln!("skipped: software adapter");
                return;
            }
            eprintln!("physical adapter: {}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
            // SAFETY: a plain feature query of the declared struct size.
            let queried = unsafe { device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            ) };
            if queried.is_err() || options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_1.0 {
                eprintln!("skipped: no tiled resources");
                return;
            }
        }
        // The heap outlives every resource in the buffers collection.
        let mut heap: Option<ID3D12Heap> = None;
        let buffers = std::cell::RefCell::new(Vec::new());
        let buffer = |kind, size: u64, state, flags| {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: a plain buffer.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out).unwrap() };
            let made: ID3D12Resource = out.unwrap();
            buffers.borrow_mut().push(made.clone());
            made
        };
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let structure = |size| buffer(D3D12_HEAP_TYPE_DEFAULT, size, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, uav);
        // SAFETY: objects of this test alone, alive until the queue is idle.
        unsafe {
            let triangles: u32 = if sparse { 1 } else { 256 };
            let vertices = buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                u64::from(triangles) * 36,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE,
            );
            let mut data = std::ptr::null_mut();
            vertices.Map(0, None, Some(&mut data)).unwrap();
            let floats = std::slice::from_raw_parts_mut(data.cast::<f32>(), triangles as usize * 9);
            for (i, t) in floats.chunks_exact_mut(9).enumerate() {
                let x = i as f32;
                t.copy_from_slice(&[x, 0.0, 0.0, x + 0.5, 0.0, 0.0, x, 0.5, 1.0]);
            }
            vertices.Unmap(0, None);
            let geometry = [D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        VertexCount: triangles * 3,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: vertices.GetGPUVirtualAddress(),
                            StrideInBytes: 12,
                        },
                        ..Default::default()
                    },
                },
            }];
            let inputs = host_inputs(false, ALLOW_COMPACTION, 1, &geometry, 0);
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info);
            let scratch =
                buffer(D3D12_HEAP_TYPE_DEFAULT, info.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_COMMON, uav);
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;
            let neighbor_at = info.ResultDataMaxSizeInBytes.next_multiple_of(256);
            let from = if sparse {
                if neighbor_at == 0 || neighbor_at > TILE / 2 {
                    eprintln!("skipped: the device's minimal BLAS does not fit twice in one tile");
                    return;
                }
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 3 * TILE,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: uav,
                    ..Default::default()
                };
                let mut out: Option<ID3D12Resource> = None;
                device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, None, &mut out)
                    .expect("reserved AS buffer on a tiled-resource ray tracing device");
                let out = out.expect("reserved resource returned");
                let desc = D3D12_HEAP_DESC {
                    SizeInBytes: 3 * TILE,
                    Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    Alignment: 0,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                };
                device.CreateHeap(&desc, &mut heap).expect("three physical AS tiles");
                assert!(heap.is_some(), "heap returned");
                buffers.borrow_mut().push(out.clone());
                out
            } else {
                structure(info.ResultDataMaxSizeInBytes)
            };
            // Fence mapping on the same queue, before allocating the next list. If the
            // mapping is not known to be complete, do not release its resource or heap.
            let mapping_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mapping_runs = std::cell::Cell::new(0u64);
            let map_tile = |tile: u32, mapped: bool| {
                let event = CreateEventW(None, false, false, None).unwrap();
                let coord = D3D12_TILED_RESOURCE_COORDINATE { X: tile, Y: 0, Z: 0, Subresource: 0 };
                let size = D3D12_TILE_REGION_SIZE { NumTiles: 1, UseBox: false.into(), ..Default::default() };
                let flag = if mapped { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL };
                queue.UpdateTileMappings(
                    &from, 1, Some(&coord), Some(&size), if mapped { heap.as_ref() } else { None },
                    1, Some(&flag), Some(&tile), Some(&1), D3D12_TILE_MAPPING_FLAG_NONE,
                );
                let run = mapping_runs.get() + 1;
                mapping_runs.set(run);
                let asked = queue.Signal(&mapping_fence, run).and_then(|()| mapping_fence.SetEventOnCompletion(run, event));
                let ended = (0..30).any(|_| {
                    WaitForSingleObject(event, 1_000);
                    mapping_fence.GetCompletedValue() >= run || device.GetDeviceRemovedReason().is_err()
                });
                if !ended {
                    std::mem::forget((buffers.take(), heap.clone(), queue.clone(), mapping_fence.clone(), device.clone()));
                    panic!("the card is not known to have finished tile mapping after 30 s ({asked:?})");
                }
                CloseHandle(event).unwrap();
                asked.unwrap();
                device.GetDeviceRemovedReason().unwrap();
            };
            if sparse {
                map_tile(0, true);
            }
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut runs = 0;
            // Records into a list of its own, runs it, and gives the qword it wrote.
            let mut run = |record: &dyn Fn(&ID3D12GraphicsCommandList4, &ID3D12Resource)| -> u64 {
                let post = buffer(D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_COMMON, uav);
                let back =
                    buffer(D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList4 =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                record(&list, &post);
                list.ResourceBarrier(&[transition(
                    &post,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 0, &post, 0, 8);
                list.Close().unwrap();
                let event = CreateEventW(None, false, false, None).unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                runs += 1;
                // From here the card may use all of it, so a failure is told only once the list has run, the
                // device is gone, or everything is kept.
                let asked = queue.Signal(&fence, runs).and_then(|()| fence.SetEventOnCompletion(runs, event));
                let ended = (0..30).any(|_| {
                    WaitForSingleObject(event, 1_000);
                    fence.GetCompletedValue() >= runs || device.GetDeviceRemovedReason().is_err()
                });
                if !ended {
                    // Never released, nor is the event closed.
                    std::mem::forget((buffers.take(), heap.clone(), allocator, list, queue.clone(), fence.clone(), device.clone()));
                    panic!("the card is not known to have finished the list after 30 s ({asked:?})");
                }
                CloseHandle(event).unwrap();
                asked.unwrap();
                device.GetDeviceRemovedReason().unwrap();
                let mut data = std::ptr::null_mut();
                back.Map(0, None, Some(&mut data)).unwrap();
                data.cast::<u64>().read_unaligned()
            };
            let from_gpu = from.GetGPUVirtualAddress();
            let build_at = |list: &ID3D12GraphicsCommandList4, post: &ID3D12Resource, gpu: u64| {
                // A prior build may have written the shared scratch.
                list.ResourceBarrier(&[uav_barrier(), transition(
                    post,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                };
                let size = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: post.GetGPUVirtualAddress(),
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                };
                list.BuildRaytracingAccelerationStructure(&desc, Some(&[size]));
            };
            let compacted = run(&|list, post| build_at(list, post, from_gpu));
            assert!(compacted > 0 && compacted <= info.ResultDataMaxSizeInBytes, "{compacted}");
            let read_size = |list: &ID3D12GraphicsCommandList4, post: &ID3D12Resource, gpu: u64| {
                list.ResourceBarrier(&[uav_barrier(), transition(
                    post, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                let info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: post.GetGPUVirtualAddress(),
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_CURRENT_SIZE,
                };
                list.EmitRaytracingAccelerationStructurePostbuildInfo(&info, &[gpu]);
            };
            let (to, to_gpu) = if sparse {
                let neighbor = from_gpu + neighbor_at;
                let neighbor_compacted = run(&|list, post| build_at(list, post, neighbor));
                assert!(neighbor_compacted > 0 && neighbor_compacted <= info.ResultDataMaxSizeInBytes);
                let before = run(&|list, post| read_size(list, post, neighbor));
                assert!(before > 0 && before <= info.ResultDataMaxSizeInBytes);
                map_tile(1, true);
                assert_eq!(run(&|list, post| read_size(list, post, neighbor)), before, "mapping another tile preserves the neighbor");
                (None, from_gpu + TILE)
            } else {
                let to = structure(compacted.next_multiple_of(256));
                let gpu = to.GetGPUVirtualAddress();
                (Some(to), gpu)
            };
            let written = run(&|list, post| {
                record_copies(list, post, &[(from_gpu, to_gpu)], &[post.GetGPUVirtualAddress()]);
            });
            assert!(written > 0 && written <= compacted, "{written} of {compacted}");
            if sparse {
                // Both original structures are now unused; the compacted one is on tile 1.
                map_tile(0, false);
                map_tile(2, true);
                let other = run(&|list, post| build_at(list, post, from_gpu + 2 * TILE));
                assert!(other > 0 && other <= info.ResultDataMaxSizeInBytes);
                assert_eq!(run(&|list, post| read_size(list, post, to_gpu)), written, "unmap/map of adjacent tiles preserves compacted AS");
                map_tile(1, false);
                map_tile(2, false);
            }
            drop(to);
        }
    }
}
