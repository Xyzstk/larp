//! The host's command allocators, shared by the lists a thread records one
//! after another in a frame.
//!
//! D3D12's rules: an allocator backs any number of lists, but only one of
//! them may be recording at a time; it may be reset only once the card
//! runs no list recorded from it; a list may be reset onto any allocator of
//! its type once it is closed, its earlier submission still running or
//! not. Its memory grows with what is recorded and is reused, not given
//! back, at its reset.
//!
//! So an allocator is taken by a thread for the frame (`crate::queue`'s
//! presents) it is taken in, and every list that thread opens in that frame
//! records from it while no other list is recording from it (a second list
//! the thread has open at the same time takes a second allocator). Each
//! list opened on it holds a [`Lease`] until its recording is done with:
//! the list is opened again (its submission has finished by then), given
//! back once its flight has landed, or dropped. When the frame has moved on
//! and every lease is back, the allocator is reset and returned to the
//! thread that created it (or dropped if that thread has ended, or if that
//! thread already keeps [`HOME_MOST`] reset allocators of its kind). Keeping
//! reset allocators affine to their thread prevents a thread that records
//! dozens of lists a frame from rotating its allocators into lighter
//! threads' pools and inflating every pool's command-buffer high-water
//! mark. The lists the card may still run hold their
//! leases, and only those: that is what keeps an allocator from being reset
//! under them, whichever thread recorded, submitted or landed them.
//!
//! On an AMD card under Wine an allocator is also let go after [`RETIRE_AFTER_RADV`] resets
//! (`LARP_ALLOCATOR_RESETS`), at most one a frame, and made again at the next
//! need. vkd3d-proton keeps an allocator's Vulkan command buffers over its
//! reset, and Mesa's RADV keeps each one's largest size, in card memory where
//! all of it is CPU-visible: every buffer meets a heavy list sooner or later
//! and stays that size, so the card fills up over a session with memory no
//! pool of ours counts. Only releasing the allocator gives it back.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether each opened host list takes its own dedicated allocator instead of
/// sharing one per thread/frame (`LARP_ALLOCATOR_PER_LIST`; on by default on an Intel
/// card under Windows, `crate::host::is_intel`, off on every other host, whose lists
/// take their allocators as before). From MaxiMaster3557's cnf-larp-arc-b580
/// (`ed0a635e`, #2246).
///
/// On Intel Arc Battlemage (`32.0.101.9175`), sharing one allocator across many
/// lists grows its command memory past the first 64 KiB piece (`0x8000_xxxx_f000`),
/// triggering `DXGI_ERROR_DEVICE_HUNG` GPU page faults; paired with
/// `LARP_LIST_CUT`, one allocator per list keeps every allocator within its
/// first piece and [`shared`] keeps all allocators alive for reuse.
/// [`per_list`] from `LARP_ALLOCATOR_PER_LIST` and the host: a set value wins; else on on a
/// native-Windows Intel card that is not Alchemist. On an A750 one allocator a list made the
/// driver make and free memory in each list's `Reset`, half the title's render and recording
/// threads' time: shared, 96 -> 83 ms a frame with ray tracing, 80 -> 55 ms without (Arc VI's
/// larp-on-arc `34bdc9b`, no device loss).
fn per_list_for(env: Option<&str>, intel: bool, xe_hpg: bool) -> bool {
    match env.map(str::trim) {
        Some("0" | "off" | "false") => false,
        Some("1" | "on" | "true") => true,
        _ => intel && !xe_hpg,
    }
}

#[cfg(test)]
#[test]
fn alchemist_shares_allocators_battlemage_does_not_and_the_switch_wins() {
    assert!(!per_list_for(None, true, true), "Alchemist: shared");
    assert!(per_list_for(None, true, false), "other Intel (Battlemage): one a list");
    assert!(!per_list_for(None, false, false), "not Intel: shared");
    assert!(per_list_for(Some("1"), true, true));
    assert!(!per_list_for(Some(" 0 "), true, false));
}

fn per_list() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = per_list_for(
            std::env::var("LARP_ALLOCATOR_PER_LIST").ok().as_deref(),
            crate::host::is_intel(),
            crate::host::is_intel_xe_hpg(),
        );
        if on {
            tracing::info!(
                "command allocators: one allocator per host list (LARP_ALLOCATOR_PER_LIST=0: share per thread/frame)"
            );
        } else if per_list_for(None, crate::host::is_intel(), crate::host::is_intel_xe_hpg()) {
            // Only a set value leads here: often one kept from an older version's advice.
            tracing::warn!(
                "command allocators: LARP_ALLOCATOR_PER_LIST turns off the guard against a lost device on this Intel \
                 card; take it out of user.env"
            );
        }
        on
    })
}

/// The kinds of allocator: for direct lists (both host queues run them,
/// `crate::queues::COMPUTE_TYPE`) and for the copy queue's.
pub(crate) const DIRECT: usize = 0;
pub(crate) const COPY: usize = 1;
/// Allocators and lists for the asynchronous compute engine.
pub(crate) const COMPUTE: usize = 2;
/// Native types indexed by allocator pool.
pub(crate) const KINDS: [D3D12_COMMAND_LIST_TYPE; 3] = [
    D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_COMPUTE,
];

/// The most reset allocators of one kind a thread's [`Home`] keeps for its
/// later lists; one given back past that is dropped ([`home_keeps`]). Above
/// what a thread opens at once in a frame times the frames whose lists are
/// still on the card, so steady recording takes them all back from its pool
/// (the report line counts the drops); a burst (a title making hundreds of
/// lists, open, at its start) is not kept for the run. A dropped allocator
/// is made again at the next need, with its command memory.
const HOME_MOST: usize = 16;

/// The most reset allocators of one kind [`shared`] keeps: as many as there may
/// be idle host lists (`crate::list`), well above the hundreds a frame uses one by
/// one, so that only a burst is let go.
const SHARED_MOST: usize = 1024;

/// Whether a pool with room for `most` that already keeps `kept` reset allocators
/// of a kind keeps one more: below its most, or always where command memory is
/// never released (`keep_all`, `crate::list::keep_command_memory`).
fn home_keeps(kept: usize, most: usize, keep_all: bool) -> bool {
    keep_all || kept < most
}

/// One thread's reset-and-free allocators, by kind (LIFO for hot reuse).
struct Home<T> {
    /// None once the recording thread retires. A return may already hold a strong reference.
    by_kind: Mutex<Option<[Vec<T>; KINDS.len()]>>,
    /// The most it keeps of a kind ([`home_keeps`]).
    most: usize,
}

impl<T> Home<T> {
    fn new() -> Self {
        Self::with_most(HOME_MOST)
    }

    fn with_most(most: usize) -> Self {
        Self { by_kind: Mutex::new(Some([const { Vec::new() }; KINDS.len()])), most }
    }

    /// Keeps `item` for a later [`Home::pop`] if [`home_keeps`] lets it, else
    /// gives it back: the caller forwards a late return or drops it after unlocking.
    fn keep(&self, kind: usize, item: T, keep_all: bool, free_count: &AtomicUsize) -> Option<T> {
        let mut pool = self.by_kind.lock().unwrap_or_else(|e| e.into_inner());
        let Some(by_kind) = pool.as_mut() else { return Some(item) };
        if !home_keeps(by_kind[kind].len(), self.most, keep_all) {
            return Some(item);
        }
        by_kind[kind].push(item);
        free_count.fetch_add(1, Relaxed);
        None
    }

    fn pop(&self, kind: usize, free_count: &AtomicUsize) -> Option<T> {
        let item = self.by_kind.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?[kind].pop();
        if item.is_some() {
            free_count.fetch_sub(1, Relaxed);
        }
        item
    }

    /// Closes the pool against racing returns and takes its contents in the same critical section.
    fn drain_all(&self, free_count: &AtomicUsize) -> Vec<T> {
        let Some(mut by_kind) = self.by_kind.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return Vec::new();
        };
        let mut drained = Vec::with_capacity(by_kind.iter().map(Vec::len).sum());
        for q in &mut by_kind {
            free_count.fetch_sub(q.len(), Relaxed);
            drained.append(q);
        }
        drained
    }
}

/// Reset allocators currently held across all threads' [`Home`] pools and in [`shared`].
static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The process's pool of reset allocators that belong to no thread: those a single list was
/// opened on ([`per_list`]). A list is given back on the thread that lands its submission, so
/// the pool of the thread that recorded it cannot be the one it is taken from. Without a pool
/// each of the hundreds of lists of a frame made an allocator and released it with its command
/// memory. It keeps [`SHARED_MOST`] of a kind, or where command memory is never released every
/// allocator given back: as many as lists were ever in use at once.
/// Where command memory is never released (`crate::list::keep_command_memory`), the allocators
/// of a thread that has ended come here too, for whichever thread needs one next.
fn shared() -> &'static Arc<Home<Arc<Pooled>>> {
    static SHARED: OnceLock<Arc<Home<Arc<Pooled>>>> = OnceLock::new();
    SHARED.get_or_init(|| Arc::new(Home::with_most(SHARED_MOST)))
}

/// One allocator and what it is used for.
struct Pooled {
    allocator: ID3D12CommandAllocator,
    kind: usize,
    home: Weak<Home<Arc<Pooled>>>,
    /// Its resets since it was made ([`due`]).
    resets: AtomicU32,
    state: Mutex<State>,
}

// SAFETY: D3D12 allocators may be used from any thread; every use of this
// one (a list opened on it, its reset) is claimed under `state` first, so
// two threads never use it at once.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

#[derive(Default)]
struct State {
    /// Leases out: lists recorded from it since its reset whose recording
    /// is not done with.
    leases: u32,
    /// One of those lists is recording.
    recording: bool,
    /// In a thread's allocators for the frame ([`Taken`]): lists may still
    /// be opened on it.
    taken: bool,
    /// The last frame a list was opened on it, for the counts.
    frame: u64,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
    }
}

/// What a list holds of the allocator it was opened on, until its recording
/// is done with: dropped, it gives the allocator back.
pub(crate) struct Lease {
    pooled: Arc<Pooled>,
    /// The list is recording (opened and not closed yet).
    recording: AtomicBool,
}

impl Lease {
    /// Whether the list is still open on it.
    pub(crate) fn recording(&self) -> bool {
        self.recording.load(Relaxed)
    }

    /// The list was closed: the allocator may take another list.
    pub(crate) fn closed(&self) {
        if self.recording.swap(false, Relaxed) {
            lock(&self.pooled).recording = false;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = lock(&self.pooled);
        if *self.recording.get_mut() {
            state.recording = false;
        }
        state.leases -= 1;
        if state.leases == 0 && !state.taken {
            drop(state);
            free(self.pooled.clone());
        }
    }
}

fn lock(pooled: &Pooled) -> std::sync::MutexGuard<'_, State> {
    pooled.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// The resets after which an allocator is let go on an AMD card under Wine: about
/// fifteen seconds for one reset in every frame at 40 fps. Other cards keep theirs
/// unless asked: the growth was measured with RADV only.
const RETIRE_AFTER_RADV: u32 = 600;

/// [`retire_after`] from `LARP_ALLOCATOR_RESETS` (`asked`), whether the host is an AMD
/// card under Wine (`radv`) and whether command memory is never released (`keep_all`,
/// `crate::list::keep_command_memory`, which wins: a release is what it is there to
/// prevent). 0: never.
fn retire_after_for(asked: Option<u32>, radv: bool, keep_all: bool) -> u32 {
    if keep_all {
        return 0;
    }
    asked.unwrap_or(if radv { RETIRE_AFTER_RADV } else { 0 })
}

/// After how many resets an allocator is let go; 0: never. Not kept before the host is
/// made, as the card is not known until then.
fn retire_after() -> u32 {
    static AFTER: OnceLock<u32> = OnceLock::new();
    let Some(host) = crate::host::host_if_initialized() else {
        return AFTER.get().copied().unwrap_or(0);
    };
    *AFTER.get_or_init(|| {
        let after = retire_after_for(
            larp_core::switch::number("LARP_ALLOCATOR_RESETS"),
            // (By name too: DXVK gives a card it hides AMD's vendor id.)
            crate::host::on_wine() && host.is_amd(),
            crate::list::keep_command_memory(),
        );
        if after != 0 {
            tracing::info!(
                "command allocators: each is let go after {after} resets, one a frame at most, so that the driver gives \
                 back the command memory it keeps for it (LARP_ALLOCATOR_RESETS=0: kept)"
            );
        }
        after
    })
}

/// The frame an allocator was last let go in for its age, plus one (0: none
/// yet): one a frame at most, as each release frees its command buffers.
static RETIRED_IN: AtomicU64 = AtomicU64::new(0);

/// Whether an allocator reset `resets` times before is let go now, in `frame`,
/// instead of being reset once more: it is due after `after` resets (0:
/// never), and the first one due in a frame goes. One that is due and misses
/// the frame's place stays due.
fn due(resets: &AtomicU32, after: u32, last: &AtomicU64, frame: u64) -> bool {
    if after == 0 {
        return false;
    }
    // (Only [`free`] counts, and it has the allocator to itself.)
    let before = resets.load(Relaxed);
    if before < after {
        resets.store(before + 1, Relaxed);
        return false;
    }
    // A thread late with an older frame takes no second place in this one.
    last.fetch_update(Relaxed, Relaxed, |last| (last <= frame).then_some(frame + 1)).is_ok()
}

/// Resets an allocator no lease and no thread holds and returns it to its
/// owning thread's [`Home`] pool (or to [`shared`]), or drops it if that thread
/// has ended or the pool keeps its most of the kind already; where command
/// memory is never released it is always kept. (Nothing else can reach
/// it: no thread takes it, no list is on it; so the card runs nothing
/// recorded from it, which is what both its reset and its release need.)
fn free(pooled: Arc<Pooled>) {
    give_back(pooled, crate::list::keep_command_memory());
}

/// [`free`], where command memory is never released with `keep`.
fn give_back(pooled: Arc<Pooled>, keep: bool) {
    let home = match pooled.home.upgrade() {
        Some(home) => home,
        None if keep => shared().clone(),
        None => return,
    };
    if due(&pooled.resets, retire_after(), &RETIRED_IN, crate::queue::presented()) {
        // Released with `pooled` here, or with the lease that is being dropped.
        COUNTS[RETIRED].fetch_add(1, Relaxed);
        return;
    }
    // SAFETY: every list recorded from it since its reset gave its lease
    // back: none is recording, and none the card may still run.
    if let Err(e) = unsafe { pooled.allocator.Reset() } {
        crate::host::fail(format_args!("a command allocator did not reset ({e})"));
    }
    COUNTS[RESET].fetch_add(1, Relaxed);
    let kind = pooled.kind;
    if let Some(over) = home.keep(kind, pooled, keep, &FREE_COUNT) {
        // In keep mode the only refusal is a retired thread pool. The shared pool never
        // retires, and no lock from the old pool is held while taking the new one.
        if keep {
            shared().keep(kind, over, true, &FREE_COUNT);
            return;
        }
        // Let go with the pool unlocked: the last reference to go (this one,
        // or the lease's being dropped) releases the allocator, a host call.
        COUNTS[DROPPED].fetch_add(1, Relaxed);
        drop(over);
    }
}

/// A thread's allocators for the frame, by kind, and its affine free pool.
struct Taken {
    frame: u64,
    by_kind: [Vec<Arc<Pooled>>; KINDS.len()],
    home: Option<Arc<Home<Arc<Pooled>>>>,
}

fn drain_preserving_capacity<T>(items: &mut Vec<T>, mut consume: impl FnMut(T)) {
    for item in items.drain(..) {
        consume(item);
    }
}

#[cfg(test)]
mod age_tests {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    use super::{RETIRE_AFTER_RADV, due, retire_after_for};

    #[test]
    fn allocators_are_let_go_for_their_age_on_amd_under_wine_or_where_asked() {
        assert_eq!(retire_after_for(None, true, false), RETIRE_AFTER_RADV);
        assert_eq!(retire_after_for(None, false, false), 0, "Windows and other cards keep them");
        assert_eq!(retire_after_for(Some(0), true, false), 0);
        assert_eq!(retire_after_for(Some(12), false, false), 12);
        assert_eq!(retire_after_for(Some(12), true, true), 0, "command memory is never released");
        // As a shell or a file hands it over: quoted, with spaces, or not a number.
        let read = |text: &str| larp_core::switch::number_in("LARP_ALLOCATOR_RESETS", Some(text.as_ref()));
        assert_eq!(retire_after_for(read("\" 0 \""), true, false), 0);
        assert_eq!(retire_after_for(read("many"), true, false), RETIRE_AFTER_RADV);
    }

    #[test]
    fn an_allocator_is_due_after_its_resets_and_one_goes_a_frame() {
        let last = AtomicU64::new(0);
        let (a, b) = (AtomicU32::new(0), AtomicU32::new(0));
        for frame in 0..3 {
            assert!(!due(&a, 3, &last, frame) && !due(&b, 3, &last, frame), "too young in frame {frame}");
        }
        assert!(due(&a, 3, &last, 3));
        assert!(!due(&b, 3, &last, 3), "one a frame");
        assert!(!due(&b, 3, &last, 2), "a late thread's older frame");
        assert!(due(&b, 3, &last, 4), "still due in the next frame");
        assert_eq!(b.load(Relaxed), 3, "waiting for its place adds no resets");
        // The very first frame has a place too, and a limit of 0 lets none go.
        assert!(due(&a, 3, &AtomicU64::new(0), 0));
        assert!(!due(&a, 0, &AtomicU64::new(0), 9));
    }

    /// Where the age is asked for: before the reset, so that an allocator that
    /// is due never goes back to a pool.
    #[test]
    fn the_age_is_asked_for_before_the_reset() {
        let source = include_str!("allocators.rs");
        let asked = source.find("due(&pooled.resets, retire_after()").expect("the age is asked for");
        assert!(asked < source.find("pooled.allocator.Reset()").expect("an allocator is reset"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device to make allocators on: the default adapter's, or WARP's.
    fn device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: no adapter picks the default one, the out-pointers live through the calls.
        unsafe {
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                let warp: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>().ok()?.EnumWarpAdapter().ok()?;
                D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            }
        }
        device
    }

    #[test]
    fn an_allocator_for_one_list_is_used_again_and_not_made_each_time() {
        let Some(device) = device() else {
            eprintln!("SKIPPED: no D3D12 device");
            return;
        };
        let made = AtomicUsize::new(0);
        let make = |kind: usize| {
            made.fetch_add(1, Relaxed);
            // SAFETY: plain object creation.
            unsafe { device.CreateCommandAllocator(KINDS[kind]) }
        };
        // More lists at once than a thread's own pool keeps, given back on another thread, as
        // the one that lands submissions does.
        let lists = HOME_MOST * 3;
        for _frame in 0..5 {
            let open: Vec<Lease> =
                (0..lists).map(|_| open_from(true, false, DIRECT, make, |_| Ok(())).expect("opened").0).collect();
            let mut own: Vec<_> = open.iter().map(|lease| Arc::as_ptr(&lease.pooled)).collect();
            own.sort_unstable();
            own.dedup();
            assert_eq!(own.len(), lists, "each list on an allocator of its own");
            open.iter().for_each(Lease::closed);
            std::thread::spawn(move || drop(open)).join().expect("given back");
        }
        assert_eq!(made.load(Relaxed), lists, "allocators made: as many as lists at once, once");
    }

    /// Compute allocators, so that it shares no pool with the other tests.
    #[test]
    fn allocators_for_one_list_past_the_most_are_released_unless_command_memory_is_kept() {
        let Some(device) = device() else {
            eprintln!("SKIPPED: no D3D12 device");
            return;
        };
        // SAFETY: plain object creation.
        let make = |kind: usize| unsafe { device.CreateCommandAllocator(KINDS[kind]) };
        for (keep, kept) in [(false, SHARED_MOST), (true, SHARED_MOST + 3)] {
            let given: Vec<_> = (0..SHARED_MOST + 3)
                .map(|_| take(COMPUTE, false, Some(shared()), keep, make).expect("allocator"))
                .collect();
            given.into_iter().for_each(|pooled| give_back(pooled, keep));
            let left = std::iter::from_fn(|| shared().pop(COMPUTE, &FREE_COUNT)).count();
            assert_eq!(left, kept, "keep: {keep}");
        }
    }

    /// Copy allocators, so that it shares no pool with the test above.
    #[test]
    fn a_thread_that_ends_leaves_its_allocators_where_command_memory_is_kept() {
        let Some(device) = device() else {
            eprintln!("SKIPPED: no D3D12 device");
            return;
        };
        let made = AtomicUsize::new(0);
        let make = |kind: usize| {
            made.fetch_add(1, Relaxed);
            // SAFETY: plain object creation.
            unsafe { device.CreateCommandAllocator(KINDS[kind]) }
        };
        // `gone`: the last list lands once nothing holds the thread's pool any more.
        let thread = |keep: bool, gone: bool| {
            let home = Arc::new(Home::new());
            let [reset, in_flight] =
                [(); 2].map(|()| take(COPY, false, Some(&home), keep, make).expect("allocator"));
            give_back(reset, keep);
            let mut taken = Taken { frame: 0, by_kind: [const { Vec::new() }; KINDS.len()], home: Some(home) };
            // A landing thread has already upgraded the home while Reset is in progress.
            let returning = taken.home.clone().filter(|_| !gone);
            taken.end(keep);
            drop(taken);
            // (One taken over from an earlier thread belongs to that thread's pool, which is gone in any case.)
            assert!(!gone || in_flight.home.upgrade().is_none());
            give_back(in_flight, keep);
            drop(returning);
        };
        thread(true, false);
        assert_eq!(made.load(Relaxed), 2);
        thread(true, true);
        assert_eq!(made.load(Relaxed), 2, "the next thread takes what the last one left");
        thread(true, false);
        assert_eq!(made.load(Relaxed), 2, "also what landed after the thread's pool was gone");
        while shared().pop(COPY, &FREE_COUNT).is_some() {}
        thread(false, false);
        thread(false, true);
        assert_eq!(made.load(Relaxed), 6, "elsewhere they are released with their thread");
        assert!(shared().pop(COPY, &FREE_COUNT).is_none());
    }

    #[test]
    fn a_home_kept_alive_by_a_return_does_not_accept_items_after_its_owner_ends() {
        for keep in [false, true] {
            let count = AtomicUsize::new(0);
            let owner = Arc::new(Home::new());
            let weak = Arc::downgrade(&owner);
            // The thread returning the allocator obtained this reference before its Reset.
            let returning = weak.upgrade().expect("home alive when the return began");
            assert!(owner.keep(DIRECT, 11, keep, &count).is_none());
            assert_eq!(owner.drain_all(&count), [11]);
            drop(owner);
            // Reset has finished. The returned item must go back to the caller, not into
            // this already drained pool. Otherwise it dies with this last reference.
            assert_eq!(returning.keep(DIRECT, 12, keep, &count), Some(12));
            assert_eq!(returning.pop(DIRECT, &count), None);
            assert_eq!(count.load(Relaxed), 0);
        }
    }

    #[test]
    fn compute_allocators_have_their_own_pool() {
        assert_eq!(super::KINDS[super::COMPUTE], super::D3D12_COMMAND_LIST_TYPE_COMPUTE);
        let count = AtomicUsize::new(0);
        let home = Home::new();
        assert_eq!(home.keep(super::COMPUTE, 42, false, &count), None);
        assert_eq!(home.pop(DIRECT, &count), None);
        assert_eq!(home.pop(COPY, &count), None);
        assert_eq!(home.drain_all(&count), [42]);
        assert_eq!(count.load(Relaxed), 0);
    }

    #[test]
    fn draining_allocators_keeps_the_per_kind_vector_allocation() {
        let mut allocators = Vec::with_capacity(8);
        allocators.extend([1, 2, 3]);
        let allocation = allocators.as_ptr();
        let capacity = allocators.capacity();
        let mut released = Vec::new();

        drain_preserving_capacity(&mut allocators, |allocator| released.push(allocator));

        assert_eq!(released, [1, 2, 3]);
        assert!(allocators.is_empty());
        assert_eq!(allocators.as_ptr(), allocation);
        assert_eq!(allocators.capacity(), capacity);
    }

    #[test]
    fn home_keeps_allocators_affine_per_thread_and_tracks_free_count() {
        let free_count = AtomicUsize::new(0);
        let heavy = Arc::new(Home::new());
        let light = Arc::new(Home::new());

        assert!(heavy.keep(DIRECT, "heavy-1", false, &free_count).is_none());
        assert!(heavy.keep(DIRECT, "heavy-2", false, &free_count).is_none());
        assert!(light.keep(DIRECT, "light-1", false, &free_count).is_none());
        assert!(light.keep(COPY, "light-copy", false, &free_count).is_none());
        assert_eq!(free_count.load(Relaxed), 4);

        assert_eq!(light.pop(DIRECT, &free_count), Some("light-1"));
        assert_eq!(light.pop(DIRECT, &free_count), None);
        assert_eq!(heavy.pop(DIRECT, &free_count), Some("heavy-2"));
        assert_eq!(heavy.pop(DIRECT, &free_count), Some("heavy-1"));
        assert_eq!(light.pop(COPY, &free_count), Some("light-copy"));
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn dropping_home_drains_buffered_items_and_invalidates_weak_return() {
        let free_count = AtomicUsize::new(0);
        let home = Arc::new(Home::new());
        let weak = Arc::downgrade(&home);

        assert!(home.keep(DIRECT, 10u32, false, &free_count).is_none());
        assert!(home.keep(COPY, 20u32, false, &free_count).is_none());
        assert_eq!(free_count.load(Relaxed), 2);

        let drained = home.drain_all(&free_count);
        assert_eq!(drained, [10, 20]);
        assert_eq!(free_count.load(Relaxed), 0);

        drop(home);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn home_keeps_below_its_most_and_always_where_command_memory_is_kept() {
        assert!(home_keeps(0, HOME_MOST, false));
        assert!(home_keeps(HOME_MOST - 1, HOME_MOST, false), "the last place below the most");
        assert!(!home_keeps(HOME_MOST, HOME_MOST, false), "full");
        assert!(!home_keeps(HOME_MOST + 600, HOME_MOST, false), "a startup burst");
        assert!(home_keeps(HOME_MOST, HOME_MOST, true), "command memory kept: no most");
        assert!(home_keeps(HOME_MOST + 600, HOME_MOST, true));
    }

    #[test]
    fn home_gives_back_what_it_does_not_keep_per_kind() {
        let free_count = AtomicUsize::new(0);
        let home = Home::new();
        for i in 0..HOME_MOST {
            assert!(home.keep(DIRECT, i, false, &free_count).is_none(), "kept below the most: {i}");
        }
        // Past the most, the very allocator given back comes back out to be
        // dropped, and the count of free ones stays at the most.
        assert_eq!(home.keep(DIRECT, 1000, false, &free_count), Some(1000));
        assert_eq!(home.keep(DIRECT, 1001, false, &free_count), Some(1001));
        assert_eq!(free_count.load(Relaxed), HOME_MOST);
        // The other kind has a most of its own.
        assert!(home.keep(COPY, 2000, false, &free_count).is_none(), "copy allocators: their own most");
        assert_eq!(free_count.load(Relaxed), HOME_MOST + 1);
        // What was kept comes out last first; nothing given back is in it.
        assert_eq!(home.pop(DIRECT, &free_count), Some(HOME_MOST - 1));
        let mut rest = Vec::new();
        while let Some(item) = home.pop(DIRECT, &free_count) {
            rest.push(item);
        }
        assert_eq!(rest.len(), HOME_MOST - 1);
        assert!(rest.iter().all(|&item| item < HOME_MOST), "a dropped allocator came back: {rest:?}");
        // A place freed by a pop is taken again.
        assert!(home.keep(DIRECT, 3000, false, &free_count).is_none());
        assert_eq!(home.pop(COPY, &free_count), Some(2000));
        assert_eq!(home.pop(DIRECT, &free_count), Some(3000));
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn home_keeps_every_allocator_where_command_memory_is_never_released() {
        let free_count = AtomicUsize::new(0);
        let home = Home::new();
        let burst = HOME_MOST * 4;
        for i in 0..burst {
            assert!(home.keep(DIRECT, i, true, &free_count).is_none(), "dropped with command memory kept: {i}");
        }
        assert_eq!(free_count.load(Relaxed), burst);
        assert_eq!(home.drain_all(&free_count).len(), burst);
        assert_eq!(free_count.load(Relaxed), 0);
    }
}

impl Taken {
    /// The frame moved on (or the thread ends): its allocators take no
    /// more lists, and those with no lease out are reset.
    fn let_go(&mut self) {
        for kind in &mut self.by_kind {
            drain_preserving_capacity(kind, |pooled| {
                let mut state = lock(&pooled);
                state.taken = false;
                if state.leases == 0 {
                    drop(state);
                    free(pooled);
                }
            });
        }
    }

    /// The thread ends: its reset allocators go, or with `keep` to [`shared`].
    fn end(&mut self, keep: bool) {
        self.let_go();
        if let Some(home) = self.home.take() {
            for pooled in home.drain_all(&FREE_COUNT) {
                if keep {
                    shared().keep(pooled.kind, pooled, true, &FREE_COUNT);
                }
            }
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.end(self.home.is_some() && crate::list::keep_command_memory());
    }
}

thread_local! {
    static TAKEN: RefCell<Taken> = const {
        RefCell::new(Taken { frame: 0, by_kind: [const { Vec::new() }; KINDS.len()], home: None })
    };
}

/// Opens a list on an allocator of `kind` of this thread's (`with` resets a
/// list onto it, or makes one on it): the lease it holds, and what `with`
/// gave.
fn open_with<T>(
    kind: usize,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    open_from(per_list(), crate::list::keep_command_memory(), kind, make, with)
}

/// [`open_with`], on an allocator for this list alone where `alone`, and with `make` for the
/// allocators no pool has. `keep`: command memory is never released.
fn open_from<T>(
    alone: bool,
    keep: bool,
    kind: usize,
    make: impl Fn(usize) -> windows::core::Result<ID3D12CommandAllocator>,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let frame = crate::queue::presented();
    let pooled = if alone {
        let p = take(kind, false, Some(shared()), keep, &make)?;
        claim(&p, frame);
        p
    } else {
        TAKEN
            .try_with(|taken| -> windows::core::Result<Arc<Pooled>> {
                let mut taken = taken.borrow_mut();
                if taken.frame != frame {
                    taken.let_go();
                    taken.frame = frame;
                }
                let found = taken.by_kind[kind].iter().find(|p| claim(p, frame)).cloned();
                match found {
                    Some(p) => Ok(p),
                    None => {
                        let home = taken.home.get_or_insert_with(|| Arc::new(Home::new())).clone();
                        let p = take(kind, true, Some(&home), keep, &make)?;
                        claim(&p, frame);
                        taken.by_kind[kind].push(p.clone());
                        Ok(p)
                    }
                }
            })
            .unwrap_or_else(|_| {
                // The thread is ending: one allocator for this list alone.
                let p = take(kind, false, None, keep, &make)?;
                claim(&p, frame);
                Ok(p)
            })?
    };
    let lease = Lease { pooled, recording: AtomicBool::new(true) };
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let made = with(&lease.pooled.allocator)?;
    Ok((lease, made))
}

/// Claims `pooled` for a list to record on, if none is recording on it.
fn claim(pooled: &Pooled, frame: u64) -> bool {
    let mut state = lock(pooled);
    if state.recording {
        return false;
    }
    state.recording = true;
    state.leases += 1;
    if state.frame != frame {
        state.frame = frame;
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    true
}

/// A new allocator of `kind` on the host device.
fn make(kind: usize) -> windows::core::Result<ID3D12CommandAllocator> {
    let Some(host) = crate::host::host() else {
        return Err(windows::core::Error::empty());
    };
    crate::made::at(if kind == COPY { "copy command allocator" } else { "command allocator" }, 0);
    // SAFETY: plain object creation.
    unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }
}

/// A reset allocator of `kind`, kept in `home` (this thread's [`Home`] pool, or
/// [`shared`]) or, with `keep`, left in [`shared`] by a thread that has ended, or
/// made; taken by a thread (`taken`) or by one list alone.
fn take(
    kind: usize,
    taken: bool,
    home: Option<&Arc<Home<Arc<Pooled>>>>,
    keep: bool,
    make: impl Fn(usize) -> windows::core::Result<ID3D12CommandAllocator>,
) -> windows::core::Result<Arc<Pooled>> {
    let kept = home
        .and_then(|h| h.pop(kind, &FREE_COUNT))
        .or_else(|| keep.then(|| shared().pop(kind, &FREE_COUNT)).flatten());
    let pooled = match kept {
        Some(p) => p,
        None => {
            let allocator = make(kind)?;
            COUNTS[ALIVE].fetch_add(1, Relaxed);
            Arc::new(Pooled {
                allocator,
                kind,
                home: home.map(Arc::downgrade).unwrap_or_default(),
                resets: AtomicU32::new(0),
                state: Mutex::default(),
            })
        }
    };
    lock(&pooled).taken = taken;
    Ok(pooled)
}

/// Opens the closed list `list`, of `kind`, for recording on one of this
/// thread's allocators: the lease it holds until its recording is done
/// with. The list's earlier submission need not have finished.
pub(crate) fn open(kind: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<Lease> {
    // SAFETY: a closed list of ours, onto an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { list.Reset(allocator, None) }).map(|(lease, ())| lease)
}

/// A new list of `kind`, open for recording on one of this thread's
/// allocators, and its lease.
pub(crate) fn create(kind: usize, device: &ID3D12Device) -> windows::core::Result<(Lease, ID3D12GraphicsCommandList)> {
    // SAFETY: plain object creation, on an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { device.CreateCommandList(0, KINDS[kind], allocator, None) })
}

/// A new list of `kind`, closed, on no allocator ([`open`] opens it).
pub(crate) fn closed_list(kind: usize, device: &ID3D12Device) -> windows::core::Result<ID3D12GraphicsCommandList> {
    use windows::core::Interface;
    // SAFETY: plain object creation.
    unsafe { device.cast::<ID3D12Device4>()?.CreateCommandList1(0, KINDS[kind], D3D12_COMMAND_LIST_FLAG_NONE) }
}

const USED: usize = 0;
const RESET: usize = 1;
const LISTS: usize = 2;
const SKIPPED: usize = 3;
const ALIVE: usize = 4;
const DROPPED: usize = 5;
const RETIRED: usize = 6;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]), reset allocators dropped as their thread's pool kept
/// [`HOME_MOST`] of their kind ([`free`]), allocators let go for their age
/// ([`due`]); and allocators alive.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// A submission did not send a host list: it was given back with nothing
/// recorded since (a title list submitted again with no reset).
pub(crate) fn skipped() {
    COUNTS[SKIPPED].fetch_add(1, Relaxed);
}

/// Since the last report (diagnostics): untouched host lists skipped without
/// submission (`crate::host::HostList::untouched`: no draw, dispatch, copy,
/// clear, texture state, barrier, or bottom-of-pipe write).
#[cfg(feature = "diagnostics")]
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);

/// An untouched host list with no work was skipped without submission (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn skipped_untouched() {
    UNTOUCHED.fetch_add(1, Relaxed);
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped, dropped, retired] =
        [USED, RESET, LISTS, SKIPPED, DROPPED, RETIRED].map(|i| COUNTS[i].swap(0, Relaxed));
    let free = FREE_COUNT.load(Relaxed);
    #[cfg(feature = "diagnostics")]
    let untouched = format!(
        "; host lists skipped as untouched (no work or barriers) {:.1}",
        UNTOUCHED.swap(0, Relaxed) as f64 / frames
    );
    #[cfg(not(feature = "diagnostics"))]
    let untouched = "";
    tracing::debug!(
        "command allocators a frame: {:.1} recorded into, {:.1} lists opened on them ({:.1} an allocator), {:.1} reset; \
         {} alive, {free} of them reset and free, {:.1} reset and dropped as their thread kept {HOME_MOST} of their \
         kind, {:.2} let go for their age; host lists not sent as they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        dropped as f64 / frames,
        retired as f64 / frames,
        skipped as f64 / frames,
    );
}
