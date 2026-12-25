//! Command queues. Submitted lists run on the host GPU and are waited for,
//! so fence signals complete at once.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

static NEXT_PIX_OWNER: AtomicU64 = AtomicU64::new(1);

fn next_pix_owner() -> u64 {
    NEXT_PIX_OWNER.fetch_add(1, Ordering::Relaxed)
}

/// The title reads the list type right after the header.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    /// What the queue was given after a wait for a fence that had not been
    /// reached, in order; it runs when the fence gets there.
    held: std::sync::Mutex<VecDeque<Held>>,
    prefix_done: std::sync::Condvar,
    /// Unique ID of this title queue so shared host queues can unwind and
    /// re-open scopes safely across interleaved `BeginEvent` / `EndEvent`
    /// and queue drops.
    pix_owner: u64,
    /// Set once [`crate::pix::QueueEventStack`] holds tracked scope or
    /// rejected-overflow state for this queue on its host queue.
    pix_active: AtomicBool,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

impl Queue {
    fn record_pix_begin(&self, begin: impl FnOnce(u64) -> crate::pix::BeginOutcome) {
        if begin(self.pix_owner).is_tracked() {
            self.pix_active.store(true, Ordering::Release);
        }
    }

    fn record_pix_end(&self, end: impl FnOnce(u64)) {
        if self.pix_active.load(Ordering::Acquire) {
            end(self.pix_owner);
        }
    }

    fn drop_pix_owner(&mut self, drop_owner: impl FnOnce(u64, u32)) {
        if std::mem::replace(self.pix_active.get_mut(), false) {
            drop_owner(self.pix_owner, self.kind);
        }
    }

    fn drop_pix_with_cell(&mut self, cell: &std::sync::OnceLock<Option<crate::host::Host>>) {
        self.drop_pix_owner(|owner, kind| {
            if let Some(host) = crate::host::initialized(cell) {
                host.queue_pix_drop_owner(kind, owner);
            }
        });
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.drop_pix_with_cell(crate::host::host_cell());
    }
}

/// One queued PIX operation on a waiting title queue.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PixOp {
    SetMarker(String),
    BeginEvent(String),
    EndEvent,
}

/// One thing a waiting queue holds back.
enum Held {
    /// A DIRECT prefix is being submitted. Even a forced drain must wait
    /// for the tail before releasing subsequent signals or queue work.
    Prefix,
    /// The queue waits for the fence to reach the value.
    Wait(crate::fence::FenceWait),
    /// A list of the next submission waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission: the lists' host sides, taken from the title's lists
    /// (which it may reset meanwhile), and the order they run in; and per
    /// host queue (`crate::queues`) the fence value from which the card has
    /// run what came before the bottom-of-pipe write that met a wait before
    /// it ([`value_met`]; 0: none).
    Run(Vec<crate::list::Detached>, Vec<usize>, [u64; 2]),
    /// A signal of the queue's, due after what it holds before it.
    Signal(crate::fence::FenceRef, u64),
    /// A PIX marker/event operation ordered behind held waits/submissions.
    Pix(PixOp),
}

/// Serializes tests that share the global `WAITING` / `RELEASING` queue state.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The queues that hold something (their addresses). A queue is taken off
/// it and freed with this lock and [`RELEASING`] held ([`release`]): who
/// reads a queue through it holds one of the two.
static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// One pass of [`release_held`] at a time. A queue's own submissions keep
/// their order without it: a pass holds the queue's `held` lock from
/// taking a submission off its front until the submission is sent, so a
/// second pass cannot send the one behind it first. What it orders is the
/// pass's last word, [`STANDS_AT_VALUE`]: each pass says whether a queue
/// is left standing at an unmet memory value, and with two passes at once
/// an older pass's "no" could land after a newer pass's "yes", and the
/// watcher ([`watch_values`]) would sleep while a queue stands at the gate.
/// It is held for the whole pass, waits for the card included, and is not
/// narrowed: every wait for the card inside a pass is also under the host's
/// submission lock (a submission sent or waited for, a settle for a value
/// wait), which any caller that could send work needs as well, so a
/// narrower lock would free no one to send. It also keeps a queue from
/// being freed while a pass reads it from its copy of [`WAITING`]
/// ([`release`]).
static RELEASING: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Set when a speculative `release_held` sees `RELEASING` busy and
/// returns without blocking; the current holder re-checks after its pass.
static RECHECK: AtomicBool = AtomicBool::new(false);

/// Who waits to take [`RELEASING`] ([`RELEASE_WAITED`]'s places).
#[derive(Clone, Copy)]
pub(crate) enum Releaser {
    /// The title's queue calls: a submission, a wait, the release of a
    /// queue.
    Queue = 0,
    /// The title's present.
    Present = 1,
    /// A fence set at once by a signal (`crate::fence`): the title's
    /// signal on the fence, or a queue's that nothing holds back.
    Fence = 2,
    /// The thread that looks at the queues after a landing
    /// (`crate::host`).
    Helper = 3,
    /// The thread that watches the memory value a queue stands at
    /// ([`watch_values`]).
    Watcher = 4,
}

/// Since the last frame-rate line: microseconds spent waiting to take
/// [`RELEASING`], by [`Releaser`].
static RELEASE_WAITED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`RELEASING`], taken for `by`, its wait counted.
fn releasing(by: Releaser) -> std::sync::MutexGuard<'static, ()> {
    let _zone = larp_tracy::zone_fine!("release_held: another look at the queues waited for");
    let waiting = std::time::Instant::now();
    let one = lock(&RELEASING);
    RELEASE_WAITED[by as usize].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    one
}

/// For the frame-rate line: [`RELEASE_WAITED`] since the last one, and
/// zeroed.
pub(crate) fn release_waited() -> [u64; 5] {
    RELEASE_WAITED.each_ref().map(|w| w.swap(0, Ordering::Relaxed))
}

/// Whether a queue stands at a wait for a memory value that is not met
/// ([`release_held`] says so each time it has looked), and the word for the
/// thread that watches such memory ([`watch_values`]).
static STANDS_AT_VALUE: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// How often the memory of a value wait a queue stands at is read.
const VALUE_WATCH: std::time::Duration = std::time::Duration::from_micros(100);

/// The thread that reads the memory value a queue stands at, while one
/// does, and has the queues looked at once it is met.
///
/// A queue's wait for a memory value is the card's on the console: the
/// card goes on when the value is there, whoever stored it. The title
/// stores one such value with its CPU, with no call of ours behind the
/// store: its CPU gate word, by a job that nothing on its CPU waits for.
/// Everything else that
/// looks at the queues is a call of the title's or a landing of ours
/// ([`release_held`]'s callers), and the title need not make one: its
/// render thread, in a synchronous texture read-back, submits and then
/// spins on its fence's memory, the signal of which the queue holds behind
/// the gate's wait. With the store after the last look, no frame followed
/// (five runs, the first frame of the world at a cap of
/// 60).
fn watch_values() {
    crate::host::frame_thread();
    loop {
        {
            let mut stands = lock(&STANDS_AT_VALUE.0);
            while !*stands {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                stands = STANDS_AT_VALUE.1.wait(stands).unwrap_or_else(|e| e.into_inner());
            }
        }
        std::thread::sleep(VALUE_WATCH);
        // Without a wait for a lock a looker holds: it looks itself.
        let met = WAITING.try_lock().is_ok_and(|waiting| {
            waiting.iter().any(|&q| {
                // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
                let held = unsafe { &(*(q as *const Queue)).held };
                held.try_lock().is_ok_and(|held| matches!(held.front(), Some(Held::Value(wait)) if wait.met()))
            })
        });
        if met {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if seen <= 4 || seen.is_power_of_two() {
                tracing::debug!(
                    times = seen,
                    "queues: a memory value a queue stood at was stored with no call behind it; the queues are looked at"
                );
            }
            release_held(Releaser::Watcher);
        }
    }
}

/// Says whether a queue stands at an unmet wait for a memory value
/// ([`STANDS_AT_VALUE`]), and starts the thread that watches for it.
fn stands_at_value(stands: bool) {
    let mut now = lock(&STANDS_AT_VALUE.0);
    if *now == stands {
        return;
    }
    *now = stands;
    drop(now);
    if stands {
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("larp-value-wait".into()).spawn(watch_values) {
                tracing::warn!(error = %e, "queues: no thread to watch the memory values they wait for");
            }
        });
        STANDS_AT_VALUE.1.notify_one();
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Queues wait for fences, and a list is cut into host lists at its waits
// for memory values (`crate::list::cut`): a queue runs a submission part by
// part ([`submit_cut`]), standing at each wait until the value is in
// memory, with everything recorded before the wait run and its
// bottom-of-pipe writes done, as on the console.
//
// Holding a submission whole made the title's queues wait for each other:
// a graphics submission was held for a value a compute list writes, and
// that compute list for a value an earlier list of the same graphics
// submission writes. Nothing moved until the present forced it, and the
// title reached its present only after waiting about 2.5 s, every frame
// (four runs: 2.4-2.9 s from the last submission to the present call,
// 13-32 ms before waits were honoured; the frame's main graphics
// submissions, 88 lists, ran forced, the compute lists before them).
// Held list by list a wait still held its whole list: the title's lists
// are chains of jobs, each behind a wait for a value another queue's list
// writes in the middle of its own chain (one frame: a compute
// list of 433 commands with 13 waits; graphics lists of the form "341
// dispatches, wait, draws"), so two lists each waited for a write behind
// the other's wait and only the present moved them, in the wrong order.
//
// A present can run what the presenting queue still holds past an unmet wait.

/// A submission to a queue whose lists are cut at their waits.
/// The lists before the first one that waits run at once if the queue
/// holds nothing; the rest goes behind what the queue holds, part by part
/// (`crate::list::detach_parts`): the waits of a part, then its host
/// lists. [`release_held`] runs the queue's line as far as the values are
/// there, now and whenever a submission has run.
fn submit_cut(this: This, lists: &[This]) {
    let Some(host) = crate::host::host() else {
        return;
    };
    let first = if lock(&queue(this).held).is_empty() {
        lists
            .iter()
            .position(|&l| crate::list::cut_list(l))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {first} run at once, the rest part by part)",
            Some(queue(this).kind),
            first < lists.len()
        )
    });
    // `LARP_SUBMIT_AHEAD`: detach host lists on the title thread and prepare/submit on the layer thread.
    if crate::submitahead::on() {
        let began = std::time::Instant::now();
        crate::submitahead::push_lists(
            || {
                let ahead = Ahead::take(this, lists);
                crate::dlssfg::submitted(lists);
                ahead
            },
            began,
        );
        return;
    }
    if first > 0 && crate::host::late() {
        // Sent to the card and not waited for: their host sides are taken
        // from the title's lists (which it may reset before they have run)
        // and come back, with their tables' slots, when they are settled.
        // Large submissions are split into closed groups (`sendprep`) so the
        // GPU starts executing earlier groups while later groups prepare.
        crate::host::sendprep::execute(host, &lists[..first], crate::queues::for_kind(queue(this).kind));
    } else if first > 0 {
        let now: Vec<_> = lists[..first]
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&now);
        // They have run: their descriptor tables' slots are free again, as
        // on the path without cuts ([`execute`]). This path replaced that
        // one without the call, so the lists that run at once kept their
        // slots until the title's reset and the ring ran out as before
        // (one run: 3,143 of 15,942 tables refused in one frame).
        crate::list::tables_done(&lists[..first]);
    }
    // An upscaler dispatch among them is the one the next present's frame
    // generation goes by, whether its list runs now or is held at a wait:
    // a present on this queue releases its held lists before showing a frame.
    crate::dlssfg::submitted(lists);
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = first,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "queues: a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        {
            let mut held = lock(&queue(this).held);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, [0; 2]));
            }
        }
        let mut waiting = lock(&WAITING);
        if !waiting.contains(&(this as usize)) {
            waiting.push(this as usize);
        }
    }
    // What ran may be what another queue waits for, and what was just
    // given to the queue may be free to run already.
    release_held(Releaser::Queue);
}

/// Adds `what()` to what the queue holds, if it holds anything (it waits
/// for a fence): whether it was added.
fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = lock(&queue(this).held);
    if held.is_empty() {
        return false;
    }
    held.push_back(what());
    true
}

/// A held submission ([`Held::Run`]) taken off a queue's line, with those
/// behind it that go to the card in the same one.
struct Batch<T> {
    lists: Vec<T>,
    /// The order they run in, by their place in `lists`.
    order: Vec<usize>,
    /// [`Held::Run`]'s fence values.
    after: [u64; 2],
}

impl<T> Batch<T> {
    /// Adds the submission behind this one: its lists run after these, and
    /// the whole goes behind what either goes behind.
    fn absorb(&mut self, behind: Batch<T>) {
        let base = self.lists.len();
        self.lists.extend(behind.lists);
        self.order.extend(behind.order.into_iter().map(|i| base + i));
        for (a, b) in self.after.iter_mut().zip(behind.after) {
            *a = (*a).max(b);
        }
    }
}

/// How many waits for memory values, all met, lie at the front of `held`
/// ahead of a submission that may join the one before them: none if
/// anything else (a signal, a PIX operation, a fence wait) comes first, if
/// `joins` refuses the submission's lists, or if a wait is not met. `met` is
/// asked only for a submission `joins` takes.
fn waits_before_joining(
    held: &VecDeque<Held>,
    joins: impl FnOnce(&[crate::list::Detached]) -> bool,
    mut met: impl FnMut(&crate::list::ValueWait) -> bool,
) -> Option<usize> {
    let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
    let Some(Held::Run(lists, ..)) = held.get(waits) else {
        return None;
    };
    let ready = joins(lists) && held.iter().take(waits).all(|h| matches!(h, Held::Value(wait) if met(wait)));
    ready.then_some(waits)
}

/// Whether the host lists `behind` may go to the card in one submission with
/// those `ahead` of them, where each would have had its own.
///
/// A submission is prepared on the CPU before any of it runs: what its
/// steps read of title memory is checked against the flights in the air
/// (`crate::host`'s `late_blocked`), not against its own lists. Sent apart,
/// the part behind waits for the part ahead to land where it reads what that
/// part's shaders write; sent together it would read the bytes from before.
/// The two also share an `ExecuteCommandLists` call then, whose end orders
/// the one behind the other. So they join only where one side records no
/// work at all, as a part between two waits of the title's often does.
fn may_join(ahead: &[crate::list::Detached], behind: &[crate::list::Detached]) -> bool {
    let idle = |lists: &[crate::list::Detached]| lists.iter().all(|l| l.host().untouched());
    idle(behind) || idle(ahead)
}

/// Takes the submissions that may join `batch` off the front of `held`, with
/// the met waits before each. A wait counts as met only when memory holds
/// its value now: one met by a flight in the air ([`value_met`]) would put
/// the lists ahead of it behind that flight too, and asking may wait for the
/// card.
fn join_ready(held: &mut VecDeque<Held>, batch: &mut Batch<crate::list::Detached>) {
    while let Some(waits) = waits_before_joining(held, |behind| may_join(&batch.lists, behind), |wait| wait.met()) {
        held.drain(..waits);
        if let Some(Held::Run(lists, order, after)) = held.pop_front() {
            batch.absorb(Batch { lists, order, after });
        }
    }
}

/// Drains ready work on every queue, allowing only the presenting queue to
/// pass unmet waits when a presenting queue address is supplied.
/// True if the presenting queue could not be forced past an active prefix.
fn drain_held(presenting: Option<usize>, evicted: &mut crate::host::RecycledBindBuffers) -> bool {
    drain_held_with(presenting, evicted, emit_pix_op)
}

fn drain_held_with(
    presenting: Option<usize>,
    evicted: &mut crate::host::RecycledBindBuffers,
    mut on_pix: impl FnMut(&Queue, PixOp),
) -> bool {
    let mut blocked = false;
    // Whether a queue is left standing at a memory value: the last pass
    // over the queues says (it moves nothing).
    let mut at_value;
    loop {
        at_value = false;
        let queues = lock(&WAITING).clone();
        let mut moved = false;
        for q in queues {
            let force = presenting == Some(q);
            // SAFETY: a live queue: one is freed and taken off the list
            // only with `RELEASING` held, which this pass holds
            // ([`release`]).
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = lock(held);
            loop {
                let met = {
                    let _zone = larp_tracy::zone_fine!("release_held: whether the next held thing may go");
                    match held.front() {
                        None => break,
                        Some(Held::Prefix) => {
                            blocked |= force;
                            break;
                        }
                        Some(Held::Wait(wait)) if !force && !wait.met() => break,
                        Some(Held::Value(wait)) => match value_met(wait) {
                            None if !force => {
                                at_value = true;
                                break;
                            }
                            met => met,
                        },
                        Some(_) => None,
                    }
                };
                match held.pop_front().expect("the front was checked under this queue lock") {
                    Held::Prefix => unreachable!("a prefix stops the drain under this queue lock"),
                    Held::Wait(..) => {}
                    Held::Value(wait) => {
                        // The part behind the wait goes behind the write
                        // that meets it, on whichever host queue.
                        if let Some(after) = met
                            && let Some(Held::Run(_, _, behind)) = held.iter_mut().find(|h| matches!(h, Held::Run(..)))
                        {
                            for (b, a) in behind.iter_mut().zip(after) {
                                *b = (*b).max(a);
                            }
                        }
                        // Passed at a present without being met: what the
                        // queue stood at.
                        if force && met.is_none() {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    memory = ?wait.now(),
                                    "queues: a wait for a memory value was not met at a present; the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(lists, order, after) => {
                        // Diagnostics: the fed heap's check names the
                        // lists a released part (`crate::heapfeed::Released`).
                        #[cfg(feature = "diagnostics")]
                        let _released = crate::heapfeed::Released::part();
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {force})",
                                order.len()
                            )
                        });
                        // Diagnostics: the part behind this one stands at
                        // waits that are met already, so the two could have
                        // been one host submission (one wait for the card,
                        // each range shaders write compared once).
                        #[cfg(feature = "diagnostics")]
                        {
                            let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
                            if waits > 0
                                && matches!(held.get(waits), Some(Held::Run(..)))
                                && held.iter().take(waits).all(|h| matches!(h, Held::Value(w) if w.met()))
                            {
                                crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                            }
                        }
                        if crate::host::late()
                            && let Some(host) = crate::host::host()
                        {
                            // Not waited for: the host keeps the lists
                            // until they are settled.
                            // SAFETY: a live queue, as above.
                            let kind = unsafe { (*(q as *const Queue)).kind };
                            let mut batch = Batch { lists, order, after };
                            join_ready(&mut held, &mut batch);
                            host.execute_late(
                                batch.lists,
                                batch.order,
                                crate::queues::for_kind(kind),
                                batch.after,
                                evicted,
                            );
                        } else {
                            let _ = after;
                            let ran = {
                                let runs: Vec<&crate::host::HostList> =
                                    order.iter().map(|&i| lists[i].host()).collect();
                                match crate::host::host() {
                                    Some(host) => {
                                        host.execute(&runs);
                                        true
                                    }
                                    None => false,
                                }
                            };
                            // They have run: their host lists are used again.
                            if ran {
                                crate::list::recycle_into(lists, &order, evicted);
                            }
                        }
                        if force {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "queues: a queue still held a submission at a present; its fence was not reached"
                                );
                            }
                        }
                    }
                    // Behind what was sent to the card and not waited
                    // for, if anything was.
                    Held::Signal(fence, value) => {
                        let _zone = larp_tracy::zone_fine!("release_held: a held signal");
                        if !crate::host::late_signal(fence.as_this(), value) {
                            crate::fence::set(fence.as_this(), value);
                        }
                    }
                    Held::Pix(op) => {
                        // SAFETY: `q` is a live `Queue` kept alive while `drain_held` runs.
                        let q_ref = unsafe { &*(q as *const Queue) };
                        on_pix(q_ref, op);
                    }
                }
                moved = true;
            }
            if held.is_empty() {
                lock(&WAITING).retain(|&w| w != q);
            }
        }
        if !moved {
            break;
        }
    }
    stands_at_value(at_value);
    blocked
}

/// Runs ready work in each waiting queue's submission order. Called
/// where a fence may have moved: after a signal and after a submission (a
/// list's bottom-of-pipe write may be into a fence), never from inside
/// one. `by` says who calls, for the count of waits to take
/// [`RELEASING`].
pub(crate) fn release_held(by: Releaser) {
    if lock(&WAITING).is_empty() {
        return;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    // Declared before `guard` so evicted bind buffers drop strictly after
    // `RELEASING` is released even on unwind.
    let mut evicted = crate::host::RecycledBindBuffers::default();
    let opt = crate::perf_flags::opt_release_held();
    // Only speculative queue/helper/watcher passes may return on contention;
    // fence signals and presents still drain synchronously.
    let mut guard = if opt && !matches!(by, Releaser::Fence | Releaser::Present) {
        RECHECK.store(true, Ordering::SeqCst);
        match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        }
    } else {
        releasing(by)
    };
    loop {
        RECHECK.store(false, Ordering::SeqCst);
        drain_held(None, &mut evicted);
        drop(guard);
        drop(std::mem::take(&mut evicted));
        // A speculative caller may have set RECHECK during this pass;
        // honor it even if the A/B flag flipped off in the meantime.
        if !RECHECK.load(Ordering::SeqCst) {
            break;
        }
        guard = match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => break,
        };
    }
}

/// At a present: runs the normal pass (when `late`) and then allows the
/// presenting queue past unmet waits. A single `RELEASING` guard keeps the
/// two passes together so late mode submits ready producers first.
fn release_held_at_present_inner(
    presenting: This,
    late: bool,
    before_drain: impl FnOnce(),
    after_drain: impl FnOnce(),
) {
    if lock(&WAITING).is_empty() {
        return;
    }
    let mut evicted = crate::host::RecycledBindBuffers::default();
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let mut guard = releasing(Releaser::Present);
    before_drain();
    loop {
        RECHECK.store(false, Ordering::SeqCst);
        if late {
            drain_held(None, &mut evicted);
        }
        let blocked = drain_held(Some(presenting as usize), &mut evicted);
        if !blocked {
            after_drain();
            drop(guard);
            break;
        }
        drop(guard);
        // Present owns the queue through this call. The tail may need
        // RELEASING itself. Sleep with neither lock, then retry both passes
        // even if the prefix disappeared before we acquired held.
        let q = queue(presenting);
        let mut held = lock(&q.held);
        while matches!(held.front(), Some(Held::Prefix)) {
            let (next, timeout) = q.prefix_done.wait_timeout(held, std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| e.into_inner());
            held = next;
            if timeout.timed_out() && matches!(held.front(), Some(Held::Prefix)) {
                drop(held);
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| tracing::warn!("queues: present still waiting for a DIRECT prefix after 5 s (said once)"));
                held = lock(&q.held);
            }
        }
        drop(held);
        guard = releasing(Releaser::Present);
    }
    drop(evicted);
    // The present may have held RELEASING while a speculative caller
    // set RECHECK; always drain it, even after an A/B flag flip.
    if RECHECK.load(Ordering::SeqCst) {
        release_held(Releaser::Present);
    }
}

pub(crate) fn release_held_at_present(presenting: This, late: bool) {
    release_held_at_present_inner(presenting, late, || {}, || {});
}

#[cfg(test)]
pub(crate) fn release_held_at_present_with(
    presenting: This,
    late: bool,
    before_drain: impl FnOnce(),
) {
    release_held_at_present_inner(presenting, late, before_drain, || {});
}

/// What each waiting queue holds, for the stall report (`crate::stall`):
/// its kind, what it stands at with the value there now, and what is
/// behind that. A title thread that waits for a fence a queue holds a
/// signal of, before the present that would run the queue on, waits for
/// good (the title's synchronous texture read-back does, in three runs).
/// Looks without waiting: a lock found held is said.
pub(crate) fn held_report() -> Vec<String> {
    let Ok(waiting) = WAITING.try_lock() else {
        return vec!["queues: the list of waiting queues is locked".into()];
    };
    let mut lines = Vec::new();
    for &q in waiting.iter() {
        // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            lines.push(format!("queue {q:#x} kind {}: what it holds is locked", queue.kind));
            continue;
        };
        let stands = match held.front() {
            None => "nothing".to_string(),
            Some(Held::Prefix) => "the tail of a graphics submission".to_string(),
            Some(Held::Wait(wait)) => {
                format!(
                    "a wait for the fence {:#x} to reach {} (now {})",
                    wait.fence.addr(),
                    wait.target,
                    crate::fence::value(wait.fence.as_this())
                )
            }
            Some(Held::Value(wait)) => format!("{wait:?} (in memory now: {:?})", wait.now()),
            Some(Held::Run(_, order, _)) => format!("a submission of {} lists", order.len()),
            Some(Held::Signal(fence, value)) => format!("a signal of the fence {:#x} to {value}", fence.addr()),
            Some(Held::Pix(op)) => match op {
                PixOp::SetMarker(name) => format!("a PIX marker ({name})"),
                PixOp::BeginEvent(name) => format!("a PIX event ({name})"),
                PixOp::EndEvent => "a PIX event end".to_string(),
            },
        };
        let count = |f: fn(&Held) -> bool| held.iter().filter(|h| f(h)).count();
        let signals: Vec<String> = held
            .iter()
            .filter_map(|h| match h {
                Held::Signal(fence, value) => {
                    Some(format!("{:#x} to {value} (now {})", fence.addr(), crate::fence::value(fence.as_this())))
                }
                _ => None,
            })
            .take(4)
            .collect();
        lines.push(format!(
            "queue {q:#x} kind {} stands at {stands}; behind it {} fence waits, {} value waits, {} submissions, {} signals {signals:?}",
            queue.kind,
            count(|h| matches!(h, Held::Wait(..))),
            count(|h| matches!(h, Held::Value(_))),
            count(|h| matches!(h, Held::Run(..))),
            count(|h| matches!(h, Held::Signal(..))),
        ));
    }
    lines
}

/// Whether a queue may pass `wait`: memory holds the value, or, with
/// submissions sent to the card without a wait (`crate::host::late`), it
/// will once those in the air have run. If it may, per host queue the
/// fence value from which the card has run what came before the
/// bottom-of-pipe write that meets it (0: none), which the part behind the
/// wait goes behind.
fn value_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    if wait.met() {
        return Some([0; 2]);
    }
    if crate::host::late() { crate::host::late_met(wait) } else { None }
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only.
    unsafe { &*this.cast::<Queue>() }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "queues: command queue made");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        held: Default::default(),
        prefix_done: Default::default(),
        pix_owner: next_pix_owner(),
        pix_active: AtomicBool::new(false),
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

/// The console's queue description: an engine or pipe and a queue on it
/// in place of PC's priority and node mask.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

/// Device method `CreateCommandQueueX`. The host picks engines itself, so
/// the queue is created as on PC.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "queues: console command queue made");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
/// The title's release of a queue reference. The last one frees the queue,
/// which may still be in [`WAITING`]; whoever reads a queue through that
/// list holds [`RELEASING`] (a pass of [`release_held`], from its copy of
/// the list to its end) or the list's own lock (the memory value watcher,
/// the stall report). So the last release takes both, in a pass's order,
/// takes the queue off the list and frees it before either is let go: no
/// one finds it there freed. A release that leaves a reference takes
/// neither.
extern "system" fn release(this: This) -> u32 {
    let mut held_releasing = false;
    let count = object::release_boxed_held::<Queue, _>(this, || {
        crate::submitahead::drain(crate::submitahead::Drain::Release);
        let one = releasing(Releaser::Queue);
        held_releasing = true;
        let mut waiting = lock(&WAITING);
        waiting.retain(|&q| q != this as usize);
        (one, waiting)
    });
    // Hand off any speculative rescan that saw `RELEASING` busy while this
    // queue was being destroyed.
    if held_releasing && RECHECK.load(Ordering::SeqCst) {
        release_held(Releaser::Queue);
    }
    count
}

/// Enables render-order scheduling and early submission of independent DIRECT
/// prefixes. Submit-ahead takes precedence: an inline prefix must not overtake
/// an earlier operation still queued on the FIFO worker. Remove the experiment
/// after pacing and correctness runs on Windows NVIDIA, Windows AMD and Proton.
pub fn early_prefix_submit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = larp_core::switch::asked("LARP_EARLY_PREFIX_SUBMIT").unwrap_or(false);
        if asked && crate::submitahead::on() {
            tracing::warn!(
                "queues: LARP_EARLY_PREFIX_SUBMIT ignored while LARP_SUBMIT_AHEAD is active; set LARP_SUBMIT_AHEAD=0 to use inline prefixes (said once)"
            );
            false
        } else {
            asked
        }
    })
}

/// Read-only probe implemented by the private thin recording module.
pub(crate) trait EarlyPrefix {
    /// Length of a ready, independent prefix followed by an unfinished tail.
    fn ready_prefix(&self) -> Option<usize>;
}

fn with_prefix(this: This, send: impl FnOnce()) -> bool {
    let q = queue(this);
    {
        let mut held = lock(&q.held);
        if !held.is_empty() {
            return false;
        }
        // Register even a bare prefix so Present cannot take its empty
        // fast path. Same order as drain_held: queue first, then WAITING.
        let mut waiting = lock(&WAITING);
        held.push_back(Held::Prefix);
        if !waiting.contains(&(this as usize)) {
            waiting.push(this as usize);
        }
    }
    send();
    {
        let mut held = lock(&q.held);
        held.pop_front();
        q.prefix_done.notify_all();
    }
    release_held(Releaser::Queue);
    true
}

/// Whether `execute` should speculatively flush the copy queue before waiting
/// for deferred translation. When `coalesce` is false (`LARP_COALESCE_COPY_SUBMIT=0`),
/// preserves `origin/main` behavior (no pre-translation flush). When `coalesce` is
/// true, flushes only when queued bytes have reached `threshold` (`2 MiB`) and
/// deferred workers actually need to be waited on; otherwise `Host::submit`
/// drains all copies in one Copy Queue submission + one `signal_copies()`.
#[inline]
const fn should_flush_copy_before_submit(
    coalesce: bool,
    queued_bytes: u64,
    threshold: u64,
    needs_worker_wait: bool,
) -> bool {
    coalesce && queued_bytes >= threshold && needs_worker_wait
}

/// Runs the lists' host lists and waits for them (decision 0007). A queue
/// that waits for a fence keeps them until the fence is reached.
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _timed = crate::framewaits::call(crate::framewaits::Call::Execute);
    if let Some(host) = crate::host::host() {
        let coalesce = crate::heapfeed::coalesce_copy_submit();
        // SAFETY: the title passes `count` lists.
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        if early_prefix_submit() && lists.len() > 1 && !this.is_null()
            && queue(this).kind == 0 && crate::list::thin_on() && crate::host::late()
            && let Some(cut) = lists.ready_prefix()
            && with_prefix(this, || {
                larp_tracy::title_thread_name("title: submits");
                let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
                crate::host::sendprep::execute_early(host, lists, cut, this);
            })
        {
            return;
        }
        // Lists whose calls are written down: the lists of ours made from them.
        let made;
        let lists = if crate::list::thin_on()
            || (crate::queues::compute_type() == crate::queues::COMPUTE_TYPE
                && lists.iter().any(|&l| crate::list::kind_of(l) == Some(2)))
        {
            if coalesce {
                let queued = crate::heapfeed::queued_bytes();
                let threshold = crate::heapfeed::early_bytes();
                let needs_wait = queued >= threshold && crate::list::thin_has_pending_work(lists);
                if should_flush_copy_before_submit(true, queued, threshold, needs_wait) {
                    host.flush_copy_queue();
                }
            }
            made = crate::list::thin_submitted(lists);
            &made[..]
        } else {
            lists
        };
        larp_tracy::title_thread_name("title: submits");
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        #[cfg(feature = "diagnostics")]
        crate::passes::submitted(
            this as usize,
            if this.is_null() { u32::MAX } else { queue(this).kind },
            lists.iter().flat_map(|&l| crate::list::host_parts(l)),
        );
        if !this.is_null() {
            submit_cut(this, lists);
            return;
        }
        crate::submitahead::drain(crate::submitahead::Drain::Other);
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(taken, order, [0; 2])
        });
        // Diagnostics: the order submissions are made in, next to the
        // commands of the frame's `ops` file (which are in recording order).
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            // The lists as the frame's other lines name them (their host sides).
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!("SUBMIT queue kind {kind:?} held {kept} lists {named:?}")
        });
        if kept {
            return;
        }
        let host_lists: Vec<_> = lists
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        // What the lists wrote at the bottom of the pipe may be a fence
        // another queue waits for.
        release_held(Releaser::Queue);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "queues: command lists submitted with no host device to run them");
    }
}

/// A present's plane as the title fills it (`frame_submit_thread_main`,
/// 72 bytes each): frame token, the plane's resources, then the part of
/// each that is shown and where on the screen (the title gives the whole
/// of one resource over the whole screen, `crate::planes`) and its colour
/// space.
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    _source: *const u8,
    _placement: *const u8,
    colour_space: u32,
    _rest: [u32; 7],
}
const _: () = assert!(std::mem::size_of::<Plane>() == 72);
/// The colour space a plane in HDR10 has: PQ over BT.2020
/// (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const HDR10_COLOUR_SPACE: u32 = 12;
/// Submission tagged with the frame it belongs to `(count, lists, frame
/// token, flags)`; frames are paced elsewhere, so it runs as a plain one.
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
/// Signal with sync settings for the top and bottom of the pipe; our
/// submissions are complete when they return, so it signals at once.
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
fn pix_op_from(marker: crate::pix::DecodedMarker) -> PixOp {
    match marker.kind {
        crate::pix::EventKind::SetMarker => PixOp::SetMarker(marker.name),
        crate::pix::EventKind::BeginEvent => PixOp::BeginEvent(marker.name),
        crate::pix::EventKind::EndEvent => PixOp::EndEvent,
    }
}

fn emit_pix_op(q: &Queue, op: PixOp) {
    let Some(host) = crate::host::host() else {
        return;
    };
    match op {
        PixOp::SetMarker(name) => host.queue_pix_set_marker(q.kind, &name),
        PixOp::BeginEvent(name) => {
            q.record_pix_begin(|owner| host.queue_pix_begin_event(q.kind, owner, &name));
        }
        PixOp::EndEvent => {
            q.record_pix_end(|owner| host.queue_pix_end_event(q.kind, owner));
        }
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    apply_pix_marker_ordered(this, marker, crate::pix::forward_enabled(), crate::submitahead::on(), emit_pix_op);
}

fn apply_pix_marker_ordered(
    this: This,
    marker: crate::pix::DecodedMarker,
    forward: bool,
    ahead: bool,
    emit_now: impl FnOnce(&Queue, PixOp) + Send + 'static,
) {
    if forward && !this.is_null() && ahead {
        let queue_addr = this as usize;
        // SAFETY: `Queue::release` drains `submitahead` before dropping the queue.
        crate::submitahead::push_call(move || {
            apply_pix_marker_with(queue_addr as This, marker, true, emit_now);
        });
        return;
    }
    apply_pix_marker_with(this, marker, forward, emit_now);
}

fn apply_pix_marker_with(
    this: This,
    marker: crate::pix::DecodedMarker,
    forward: bool,
    emit_now: impl FnOnce(&Queue, PixOp),
) {
    crate::pix::log_marker("queue", &marker);
    if !forward || this.is_null() {
        return;
    }
    let q = queue(this);
    let op = pix_op_from(marker);
    let mut held = lock(&q.held);
    if !held.is_empty() {
        held.push_back(Held::Pix(op));
        return;
    }
    drop(held);
    emit_now(q, op);
}

extern "system" fn set_marker(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::SetMarker, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn begin_event(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::BeginEvent, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn end_event(this: This) {
    if crate::pix::enabled() {
        apply_pix_marker(this, crate::pix::DecodedMarker::end_event());
    }
}

extern "system" fn insert_gpu_marker(
    this: This,
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
    if let Some(decoded) = unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn insert_timing_marker(_this: This, opcode: u8) {
    if crate::pix::enabled() {
        crate::pix::log_timing_marker("queue", opcode);
    }
}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Signal);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Signal);
    crate::framewaits::signalled(fence as usize, value);
    signal_ordered(this, fence, value, crate::submitahead::on())
}

fn signal_ordered(this: This, fence: This, value: u64, ahead: bool) -> HRESULT {
    if !this.is_null() && ahead {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || {
            let _ = signal_now(queue as This, fence.as_this(), value);
        });
        return S_OK;
    }
    signal_now(this, fence, value)
}

fn signal_now(this: This, fence: This, value: u64) -> HRESULT {
    // A queue that waits signals after what it holds.
    if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
        return S_OK;
    }
    // Behind the submissions sent to the card and not waited for: the
    // fence is set when they are settled.
    if crate::host::late_signal(fence, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}
/// From here on the queue runs nothing it is given until `fence` reaches
/// `value`: how the console orders work between queues (the title's
/// compute queue waits for the depth the graphics queue draws). Our
/// submissions run when they are made, so a wait for a value already
/// reached is nothing; otherwise what the queue is given next is held
/// ([`Held`]) until a signal or a list's bottom-of-pipe write gets the
/// fence there.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Wait);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Wait);
    wait_ordered(this, fence, value, crate::submitahead::on())
}

fn wait_ordered(this: This, fence: This, value: u64, ahead: bool) -> HRESULT {
    if !this.is_null() && ahead {
        // The fence is asked at the title's call, as without the line: a
        // title may set it back once a wait it has met is made, and the queue
        // would stand at that wait for good.
        let (queue, asked) = (this as usize, crate::fence::FenceWait::ahead(fence, value));
        crate::submitahead::push_call(move || {
            let fence = crate::fence::FenceRef::retain(asked.1.fence.as_this());
            wait_now(queue as This, fence.as_this(), value, Some(asked));
        });
        return S_OK;
    }
    wait_now(this, fence, value, None);
    S_OK
}

/// [`wait`], with the fence as it was at the title's call if that was earlier
/// ([`crate::fence::FenceWait::ahead`]).
fn wait_now(this: This, fence: This, value: u64, asked: Option<(bool, crate::fence::FenceWait)>) {
    if !this.is_null() {
        let (now, behind) = {
            // Lock order: queue held, then fence waiters, also on cancellation.
            // set drops the waiters lock before any queue drain.
            let mut held = lock(&queue(this).held);
            let now = crate::fence::value(fence);
            let behind = !held.is_empty();
            let wait = match asked {
                Some((reached, wait)) => (behind || !(reached || wait.met())).then_some(wait),
                None if behind || now < value => crate::fence::FenceWait::register(fence, value, behind),
                None => None,
            };
            if let Some(wait) = wait {
                held.push_back(Held::Wait(wait));
            }
            (now, !held.is_empty())
        };
        // Whether the title uses this at all (the first calls).
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(kind = queue(this).kind, now, value, "queues: a queue is told to wait for a fence");
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
        if behind {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(
                    kind = queue(this).kind,
                    now,
                    value,
                    "queues: a queue waits for a fence not reached yet"
                );
            }
        }
        if behind {
            {
                let mut waiting = lock(&WAITING);
                if !waiting.contains(&(this as usize)) {
                    waiting.push(this as usize);
                }
            }
            // The fence may have got there meanwhile.
            release_held(Releaser::Queue);
        }
    }
    let _ = (this, value);
}
/// Ticks per second of GPU timestamps (see [`Written::GpuTimestamp`]).
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

/// What a list's bottom-of-pipe write stores when the list has run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    /// The GPU clock: [`TIMESTAMP_FREQUENCY`] ticks per second since the
    /// process started (our GPU work is done on the CPU's timeline).
    GpuTimestamp,
    /// The CPU's performance counter.
    SystemTimestamp,
    /// The qword at this address of a mapped host buffer the list keeps,
    /// as the list's work left it (a host structure's compacted size).
    Mapped(usize),
    /// The answer of a title query at this address (`crate::query`), as
    /// the lists that counted it left it.
    Answer(usize),
    /// Into the layer's own memory, not the title's (`crate::query`'s
    /// answers): this value.
    Own(u64),
    /// Into the layer's own memory: the qword there plus the one at this
    /// address of a mapped host buffer the list keeps (a host query's
    /// count).
    Add(usize),
}

impl Written {
    /// Stores the low `bytes` (4 or 8) of the value at `at`.
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        // The layer's own words: an aligned qword held while the list that
        // writes it is.
        let own = || {
            // SAFETY: as above.
            unsafe { &*at.cast::<std::sync::atomic::AtomicU64>() }
        };
        match self {
            Written::Own(v) => {
                own().store(v, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            Written::Add(from) => {
                // SAFETY: a qword of a mapping the list keeps.
                let n = unsafe { std::ptr::read_volatile(from as *const u64) };
                own().fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        let value = match self {
            Written::Value(v) => v,
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
                (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
            }
            Written::SystemTimestamp => system_timestamp(),
            // SAFETY: a mapped buffer the list keeps until its reset.
            Written::Mapped(from) => unsafe { std::ptr::read_volatile(from as *const u64) },
            Written::Answer(from) => crate::query::landed(from),
            Written::Own(_) | Written::Add(_) => return,
        };
        // SAFETY: the title names writable GPU memory (unified with ours).
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
        // Into a live piece's system copy: the piece does not see it
        // (counted).
        #[cfg(feature = "diagnostics")]
        crate::pieces::ours(at as usize, bytes, crate::pieces::Ours::BottomOfPipe);
        // Into the heap fed in the card's memory: likewise.
        crate::heapfeed::layer_wrote(at as usize, bytes);
    }
}

fn system_timestamp() -> u64 {
    let mut count = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
    count as u64
}

/// Frames presented so far.
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// What runs after each present, on the presenting thread, once the host's
/// Present has returned (`larp-hle` gameinput: the time from a change of
/// pad state to the presents after it).
static ON_PRESENT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what runs after each present.
pub fn on_present(hook: fn()) {
    let _ = ON_PRESENT.set(hook);
}

/// Frames presented so far ([`FRAMES`]).
pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// The plane the others are laid over: the first in the HDR10 colour space
/// that has a resource, else the first plane.
///
/// Under its HDR output mode with an interface plane of its own (the legacy
/// 4K interface flag, which `larp_hle::settings` puts in), the title gives
/// the interface first (sRGB, 8 bits) and its scene second (HDR10, 10
/// bits), and the console's display lays the interface over the scene. Taken
/// as the base, the interface would set the swap chain's format (8 bits, so
/// HDR10 never on) and the opaque scene would cover it. Otherwise (SDR,
/// where the scene comes first, or a first plane in the HDR10 colour space)
/// the first plane stays the base.
fn base_plane(planes: &[Plane]) -> usize {
    planes
        .iter()
        .position(|plane| {
            plane.colour_space == HDR10_COLOUR_SPACE
                && plane.count > 0
                && !plane.resources.is_null()
        })
        .unwrap_or(0)
}

/// Shows the planes' first resources in our window, the others laid over
/// the base plane ([`base_plane`], `crate::planes`).
///
/// shortcut: every plane whole over the whole window, whatever part and
/// placement its parameters give; the sources expected in the common
/// state.
extern "system" fn present(
    this: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    larp_tracy::title_thread_name("title: presents");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Present);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Present);
    crate::submitahead::drain(crate::submitahead::Drain::Present);
    #[cfg(feature = "diagnostics")]
    crate::copystat::present_begins();
    #[cfg(feature = "diagnostics")]
    crate::passrec::present_begins();
    // The present is sent ahead too: what waits for a value a flight will
    // write runs behind that flight, and nothing is settled here; what a
    // queue holds runs in its own order before anything is forced. Both the
    // normal pass and the forced pass execute under one `RELEASING` guard.
    //
    // shortcut: what the presenting queue still holds runs now, whatever
    // its fence or memory value. Other queues keep their waits.
    //
    // On the console the queue that stands at a wait stays there, and the
    // present, posted behind it on the same queue, waits with it. The one
    // wait the title leaves to time is its CPU gate:
    // the frame's
    // graphics lists wait on the GPU for the gate word, which a write-back
    // job stores, and nothing on the title's CPU waits for that job before
    // the present of the same frame is posted. So only time orders the
    // gate's store before the present; on the console the present simply
    // runs once the queue has passed the gate. Serving that faithfully
    // means a present held in the queue behind the wait and made by another
    // thread once the queue reaches it. The layer instead runs, at the
    // present, the work still held by the presenting queue, passing unmet
    // waits. The log shows "a wait for a memory value was not met at a
    // present" (the first 16) and "a queue still held a submission at a
    // present" (once).
    release_held_at_present(this, crate::host::late());
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if cfg!(feature = "diagnostics") && frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        tracing::debug!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "present: draws and dispatches since the last line, and those run on the host"
        );
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::debug!(hits, misses, "shaders: from the cache and translated so far");
        }
    }
    crate::capture::frame_drew(frame, crate::draw::drawn());
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        crate::capture::dump_targets(frame);
    }
    let all: &[Plane] = if planes > 0 && !plane_parameters.is_null() {
        // SAFETY: the title passes `planes` plane descriptions.
        unsafe { std::slice::from_raw_parts(plane_parameters, planes as usize) }
    } else {
        &[]
    };
    let base = base_plane(all);
    if base != 0 {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Ordering::Relaxed) {
            tracing::info!(
                base,
                planes,
                "present: the plane in the HDR10 colour space is the base, the others are laid over it (said once)"
            );
        }
    }
    if let Some(plane) = all.get(base)
        && plane.count > 0
        && !plane.resources.is_null()
        // SAFETY: the plane lists `count` resources.
        && let resource = unsafe { *plane.resources }
        && let Some((texture, _)) = crate::resource::host_side(resource)
        && let Some(host) = crate::host::host()
    {
        #[cfg(feature = "diagnostics")]
        if crate::capture::listed(frame) {
            tracing::debug!(frame, resource = ?resource, layouts = ?texture.layouts(), "present: a captured frame's picture");
        }
        // The planes other than the base, in their order, each by its first
        // resource.
        let over: Vec<_> = all
            .iter()
            .enumerate()
            .filter(|&(i, plane)| i != base && plane.count > 0 && !plane.resources.is_null())
            // SAFETY: each plane lists `count` resources.
            .filter_map(|(_, plane)| crate::resource::host_copy(unsafe { *plane.resources }))
            .collect();
        let shown = host.present(&texture, &over, frame);
        #[cfg(feature = "diagnostics")]
        blinks(frame, resource, shown);
        #[cfg(not(feature = "diagnostics"))]
        let _ = shown;
    }
    // Diagnostics: the pass recorder's frame, triggers and saves.
    #[cfg(feature = "diagnostics")]
    crate::passrec::presented(frame);
    crate::ab::presented();
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    // The profiler's frame: from present to present.
    larp_tracy::present_frame_mark(frame);
    S_OK
}
/// Diagnostics: logs a presented frame that is black after one that was
/// not, with what was presented and how many draws ran since.
#[cfg(feature = "diagnostics")]
fn blinks(frame: u64, resource: This, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::debug!(
            frame,
            resource = ?resource,
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "present: a black frame after a frame that was not"
        );
        for d in draws {
            tracing::trace!("present: black frame {frame}, draw: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    // Six frames on: the levels around it (a fade or a single drop).
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::debug!(frame, levels = ?crate::capture::recent_levels(), "present: levels six frames after the black frame");
    }
    *last = (black, drawn, last.2);
}

/// Suspend (0xb8 in newer queues): the title calls it on its way to being
/// suspended (window closed, `larp_hle::modules::lifecycle`), at
/// title+0x24900a5. It got `E_NOTIMPL` from the missing slot, logged as a
/// warning on every exit. The submissions sent to the card are settled so
/// the queue is idle, as a suspended one is; arguments are not read.
extern "system" fn suspend(_: This) -> HRESULT {
    crate::submitahead::drain(crate::submitahead::Drain::Other);
    crate::host::settle_for_suspend();
    S_OK
}

/// `LARP_SUBMIT_AHEAD` (`crate::submitahead`): detached title submission sent on the layer thread.
pub(crate) struct Ahead {
    queue: usize,
    to: usize,
    // Zero or one head segment; keep it inline to avoid a per-submit Vec allocation.
    head: Option<(Vec<crate::list::Detached>, Vec<usize>)>,
    tail: crate::list::Parts,
    lists: usize,
}

// SAFETY: detached host command lists are Send, and the queue stays live until `release`,
// which drains `submitahead` first.
unsafe impl Send for Ahead {}

impl Ahead {
    fn take(this: This, lists: &[This]) -> Ahead {
        let cut = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
        let head = (cut > 0).then(|| crate::list::detach(&lists[..cut]));
        let tail = if cut < lists.len() { crate::list::detach_parts(&lists[cut..]) } else { Vec::new() };
        Ahead {
            queue: this as usize,
            to: crate::queues::for_kind(queue(this).kind),
            head,
            tail,
            lists: lists.len(),
        }
    }

    pub(crate) fn lists(&self) -> usize {
        self.lists
    }

    pub(crate) fn run(self) {
        let this = self.queue as This;
        let Some(host) = crate::host::host() else {
            return;
        };
        let (now, behind) = if lock(&queue(this).held).is_empty() {
            (self.head, None)
        } else {
            (None, self.head)
        };
        let mut evicted = crate::host::RecycledBindBuffers::default();
        if let Some((taken, order)) = now {
            crate::host::sendprep::execute_detached(host, taken, order, self.to, &mut evicted);
        }
        drop(evicted);
        let mut pushed = false;
        {
            let mut held = lock(&queue(this).held);
            if let Some((taken, order)) = behind {
                held.push_back(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
            for (waits, taken, order) in self.tail {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
        }
        if pushed {
            let mut waiting = lock(&WAITING);
            if !waiting.contains(&(this as usize)) {
                waiting.push(this as usize);
            }
        }
        release_held(Releaser::Queue);
    }
}

/// Resume (0xc0 in newer queues): nothing was stopped by [`suspend`], so
/// the queue takes work again at once.
extern "system" fn resume(_: This) -> HRESULT {
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(queue(this).desc) };
    }
}

/// The queue methods by their slot in older titles' queues (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, queue 26 (12 as on PC,
/// then console ones).
const METHODS: [(usize, *const ()); 16] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()), // 0x38
    (10, execute as *const ()),              // 0x50
    (11, set_marker as *const ()),           // 0x58 set marker
    (12, begin_event as *const ()),          // 0x60 begin event
    (13, end_event as *const ()),            // 0x68 end event
    (14, signal as *const ()),               // 0x70
    (15, wait as *const ()),                 // 0x78
    (16, timestamp_frequency as *const ()),  // 0x80
    (21, suspend as *const ()),              // 0xa8 (newer 0xb8)
    (22, resume as *const ()),               // 0xb0 (newer 0xc0)
    (26, desc as *const ()),                 // 0xd0
    // 29 (0xe8) `CopyPageMappingsBatchX`: the title's streaming pager calls
    // it, and it does not run (`crate::pager`); a call is said by the
    // slot's report.
    (30, present as *const ()),              // 0xf0
    (33, execute_x as *const ()),            // 0x108
    (32, signal2_x as *const ()),            // 0x100
];

/// Newer titles' queues (`ID3D12CommandQueue`) have two more methods after
/// `SetMarker` (11 / 0x58), `BeginEvent` (12 / 0x60), and `EndEvent`
/// (13 / 0x68) and before `Signal`: slot 14 (0x70) = `InsertGpuMarker` and
/// slot 15 (0x78) = `InsertTimingMarker`, so every slot from 0x70 (`>= 14`)
/// on is two later (the methods before it kept in place). Inferred from the
/// title's calls: `Signal` 0x80 `(fence, value)`, timestamp frequency 0x90
/// (title+0x24841a6), suspend and resume 0xb8/0xc0, `PresentX` 0x100, the
/// frame-token submission 0x118 `(count, lists, token, flags)`
/// (title+0x24821dd).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

/// Methods only present in newer title command queue vtables (`0x70`/`0x78`).
const NEWER_METHODS: [(usize, *const ()); 2] = [
    (14, insert_gpu_marker as *const ()),
    (15, insert_timing_marker as *const ()),
];

/// The table has the newer queues' length, 38 methods (to 0x128): a call of
/// one we do not have is answered and said, not a jump past the table.
const fn queue_table(newer: bool) -> [*const (); 38] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 38>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

static FUNCTIONS: Table<38> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<38> = Table(queue_table(true));

#[cfg(test)]
mod tests {
    use super::*;

    const SRGB: u32 = 0; // DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709

    fn plane(colour_space: u32, resource: &This) -> Plane {
        Plane {
            token: 0,
            count: 1,
            resources: resource,
            _source: std::ptr::null(),
            _placement: std::ptr::null(),
            colour_space,
            _rest: [0; 7],
        }
    }

    #[test]
    fn the_first_plane_is_the_base_in_sdr() {
        let resource: This = std::ptr::null();
        // The scene, then the interface: both sRGB.
        assert_eq!(
            base_plane(&[plane(SRGB, &resource), plane(SRGB, &resource)]),
            0
        );
        assert_eq!(base_plane(&[plane(SRGB, &resource)]), 0);
    }

    #[test]
    fn the_hdr10_scene_is_the_base_when_the_interface_comes_first() {
        let resource: This = std::ptr::null();
        let planes = [plane(SRGB, &resource), plane(HDR10_COLOUR_SPACE, &resource)];
        assert_eq!(base_plane(&planes), 1);
    }

    #[test]
    fn an_hdr10_scene_given_first_stays_the_base() {
        let resource: This = std::ptr::null();
        let planes = [plane(HDR10_COLOUR_SPACE, &resource), plane(SRGB, &resource)];
        assert_eq!(base_plane(&planes), 0);
        assert_eq!(base_plane(&[plane(HDR10_COLOUR_SPACE, &resource)]), 0);
    }

    #[test]
    fn an_hdr10_plane_without_a_resource_is_not_the_base() {
        let resource: This = std::ptr::null();
        let mut empty = plane(HDR10_COLOUR_SPACE, &resource);
        empty.count = 0;
        assert_eq!(base_plane(&[plane(SRGB, &resource), empty]), 0);
        let mut unlisted = plane(HDR10_COLOUR_SPACE, &resource);
        unlisted.resources = std::ptr::null();
        assert_eq!(base_plane(&[plane(SRGB, &resource), unlisted]), 0);
    }

    #[test]
    fn no_plane_gives_the_first() {
        assert_eq!(base_plane(&[]), 0);
    }

    /// Suspend and resume answer where the title calls them in newer
    /// queues (0xb8, 0xc0), and are a success.
    #[test]
    fn suspend_and_resume_are_in_the_newer_table() {
        let newer = queue_table(true);
        assert_eq!(newer[0xb8 / 8], suspend as *const ());
        assert_eq!(newer[0xc0 / 8], resume as *const ());
        assert_eq!(resume(std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn old_and_newer_queue_marker_slots_match_title_layout() {
        let older = queue_table(false);
        assert_eq!(older[11], set_marker as *const ());
        assert_eq!(older[12], begin_event as *const ());
        assert_eq!(older[13], end_event as *const ());
        assert_eq!(older[14], signal as *const ());
        assert_eq!(older[15], wait as *const ());

        let newer = queue_table(true);
        assert_eq!(newer[11], set_marker as *const ());
        assert_eq!(newer[12], begin_event as *const ());
        assert_eq!(newer[13], end_event as *const ());
        assert_eq!(newer[14], insert_gpu_marker as *const ());
        assert_eq!(newer[15], insert_timing_marker as *const ());
        assert_eq!(newer[16], signal as *const ());
        assert_eq!(newer[17], wait as *const ());
    }

    #[test]
    fn two_same_kind_queues_interleave_pix_begin_end_and_drop_safely() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            prefix_done: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            prefix_done: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let emitted: std::cell::RefCell<Vec<&'static str>> = std::cell::RefCell::new(Vec::new());
        let on_begin = |n: &str| {
            emitted.borrow_mut().push(match n {
                "Frame" => "B:Frame",
                "Compute" => "B:Compute",
                "Shadows" => "B:Shadows",
                _ => unreachable!(),
            });
        };
        let on_end = || emitted.borrow_mut().push("E");

        q1.record_pix_begin(|owner| stack.begin(owner, "Frame", on_begin));
        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        q1.record_pix_begin(|owner| stack.begin(owner, "Shadows", on_begin));
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(q2.pix_active.load(Ordering::Acquire));

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(
            *emitted.borrow(),
            vec!["B:Frame", "B:Compute", "B:Shadows", "E", "E", "B:Shadows"]
        );
        assert_eq!(stack.depth(), 2);

        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        assert_eq!(stack.depth(), 3);
        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, 2);
        assert_eq!(stack.depth(), 1);

        let mut closed_q2 = 0;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(
                owner,
                |_| unreachable!("no remaining scopes after q2 drops"),
                on_end,
            );
        });
        assert_eq!(closed_q2, 1);
        assert_eq!(stack.depth(), 0);

        let log = emitted.borrow();
        let begins = log.iter().filter(|op| op.starts_with("B:")).count();
        let ends = log.iter().filter(|op| **op == "E").count();
        assert_eq!(begins, ends);
    }

    #[test]
    fn same_kind_queues_track_overflow_begin_end_and_drop_without_corrupting_peer_scopes() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            prefix_done: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            prefix_done: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let on_begin = |_: &str| host_begins.set(host_begins.get() + 1);
        let on_end = || host_ends.set(host_ends.get() + 1);

        // q1 fills the shared host queue stack to MAX_QUEUE_EVENT_DEPTH (1024).
        for i in 0..crate::pix::MAX_QUEUE_EVENT_DEPTH {
            let name = format!("q1-{i}");
            q1.record_pix_begin(|owner| {
                let out = stack.begin(owner, &name, on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Pushed);
                out
            });
        }
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);

        // Single-owner overflow through q1's queue forwarding path: 1025th begin
        // is absorbed and its matching end leaves all 1024 q1 scopes intact.
        q1.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q1-overflow", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        q1.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // Cross-owner overflow: q2 (with 0 tracked scopes!) calls BeginEvent while
        // q1 holds all 1024 slots. q2 becomes pix_active so its EndEvent / Drop
        // consumes q2's overflow without touching q1 or emitting host EndEvent.
        q2.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q2-overflow-1", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert!(q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // q2 overflows again and drops before calling EndEvent: drop_owner clears
        // q2's overflow count cleanly while leaving q1's 1024 scopes untouched.
        for _ in 0..2 {
            q2.record_pix_begin(|owner| {
                let out = stack.begin(owner, "q2-overflow-leaked", on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
                out
            });
        }
        assert_eq!(stack.overflow_count(q2.pix_owner), 2);
        let mut closed_q2 = usize::MAX;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q2, 0);
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // Dropping q1 closes all 1024 tracked scopes and balances host begins/ends.
        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.depth(), 0);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
    }

    #[test]
    fn dropping_pix_active_queue_without_host_never_initializes_d3d12() {
        let empty: std::sync::OnceLock<Option<crate::host::Host>> = std::sync::OnceLock::new();
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            prefix_done: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(true),
        };
        q.drop_pix_with_cell(&empty);
        assert!(empty.get().is_none());
        assert!(!q.pix_active.load(std::sync::atomic::Ordering::Relaxed));
        drop(q);
    }

    #[test]
    fn a_joined_submission_runs_behind_the_first_and_behind_both_waits() {
        // Two lists run 1, 0; then three of which the first runs twice.
        let mut batch = Batch { lists: vec!['a', 'b'], order: vec![1, 0], after: [7, 2] };
        batch.absorb(Batch { lists: vec!['c', 'd', 'e'], order: vec![0, 2, 1, 0], after: [3, 9] });
        assert_eq!(batch.lists, ['a', 'b', 'c', 'd', 'e']);
        assert_eq!(batch.order, [1, 0, 2, 4, 3, 2]);
        assert_eq!(batch.after, [7, 9]);
        let ran: String = batch.order.iter().map(|&i| batch.lists[i]).collect();
        assert_eq!(ran, "bacedc");
        // Places are counted from the lists, also where not all of them run.
        batch.absorb(Batch { lists: vec!['f'], order: vec![0], after: [0, 0] });
        assert_eq!(batch.order.last(), Some(&5));
        assert_eq!(batch.after, [7, 9]);
    }

    /// A submission of no lists (none needs a host device).
    fn run(order: Vec<usize>, after: [u64; 2]) -> Held {
        Held::Run(Vec::new(), order, after)
    }

    /// A wait for `word` to be 1.
    fn value(word: &AtomicU64) -> Held {
        Held::Value(crate::list::ValueWait::for_test(word.as_ptr() as u64, 3, 1, None))
    }

    #[test]
    fn ready_submissions_join_across_met_waits_for_values() {
        let met = AtomicU64::new(1);
        let mut held = VecDeque::from([value(&met), value(&met), run(vec![], [0, 8]), run(vec![], [5, 0]), value(&met)]);
        let mut batch = Batch { lists: Vec::new(), order: Vec::new(), after: [3, 4] };
        join_ready(&mut held, &mut batch);
        assert_eq!(batch.after, [5, 8], "behind what each of the three goes behind");
        // A wait with no submission behind it stays the queue's.
        assert!(matches!(held.make_contiguous(), [Held::Value(_)]));
    }

    #[test]
    fn ready_prefix_wraps_in_storage_without_crossing_an_unmet_wait() {
        let (met, unmet) = (AtomicU64::new(1), AtomicU64::new(0));
        let mut held = VecDeque::with_capacity(4);
        let capacity = held.capacity();
        held.resize_with(capacity, || value(&met));
        held.drain(..capacity - 1);
        held.extend([value(&met), run(vec![], [0, 8]), value(&unmet)]);
        assert!(!held.as_slices().1.is_empty(), "fixture crosses the ring wrap");
        let mut batch = Batch { lists: Vec::new(), order: Vec::new(), after: [3, 4] };
        join_ready(&mut held, &mut batch);
        assert_eq!(batch.after, [3, 8]);
        assert_eq!(held.len(), 1);
        assert!(matches!(held.front(), Some(Held::Value(wait)) if !wait.met()));
    }

    #[test]
    fn nothing_joins_past_a_wait_that_is_not_met() {
        let (met, unmet) = (AtomicU64::new(1), AtomicU64::new(0));
        let mut held = VecDeque::from([value(&met), value(&unmet), run(vec![], [0, 8])]);
        let mut batch = Batch { lists: Vec::new(), order: Vec::new(), after: [3, 4] };
        join_ready(&mut held, &mut batch);
        assert_eq!((held.len(), batch.after), (3, [3, 4]), "the line is left as it was, its met wait too");
        unmet.store(1, Ordering::Relaxed);
        join_ready(&mut held, &mut batch);
        assert_eq!((held.len(), batch.after), (0, [3, 8]));
    }

    #[test]
    fn nothing_joins_past_a_signal_a_pix_operation_or_a_fence_wait() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let met = AtomicU64::new(1);
        let fence = make_fence(0);
        let between: [fn(This) -> Held; 3] = [
            |fence| Held::Signal(crate::fence::FenceRef::retain(fence), 1),
            |_| Held::Pix(PixOp::EndEvent),
            // (For 0: met.)
            |fence| Held::Wait(crate::fence::FenceWait::register(fence, 0, true).expect("behind work, always in line")),
        ];
        for make in between {
            for waits in 0..2 {
                let mut held: VecDeque<Held> = (0..waits).map(|_| value(&met)).collect();
                held.extend([make(fence), run(vec![], [0, 8])]);
                let mut batch = Batch { lists: Vec::new(), order: Vec::new(), after: [3, 4] };
                join_ready(&mut held, &mut batch);
                assert_eq!((held.len(), batch.after), (waits + 2, [3, 4]));
            }
        }
        assert_eq!(release_com(fence), 0);
    }

    #[test]
    fn two_submissions_that_both_record_work_stay_apart() {
        use crate::list::Detached;
        let part = |works: bool| {
            let (host, _) = crate::host::pix_test_support::mock_host_list();
            if works {
                host.defer(|| ());
            }
            Detached::for_test(host)
        };
        for (ahead, behind, joins) in
            [(false, false, true), (false, true, true), (true, false, true), (true, true, false)]
        {
            assert_eq!(may_join(&[part(false), part(ahead)], &[part(behind)]), joins, "work ahead {ahead}, behind {behind}");
        }
        // A part with work joins the empty one ahead; the next with work does not.
        let met = AtomicU64::new(1);
        let mut held: VecDeque<Held> = VecDeque::new();
        for after in [[0, 8], [5, 0]] {
            held.push_back(value(&met));
            held.push_back(Held::Run(vec![part(true)], vec![0], after));
        }
        let mut batch = Batch { lists: vec![part(false)], order: vec![0], after: [0; 2] };
        join_ready(&mut held, &mut batch);
        assert_eq!((batch.lists.len(), batch.order, batch.after), (2, vec![0, 1], [0, 8]));
        assert!(matches!(held.make_contiguous(), [Held::Value(_), Held::Run(_, _, [5, 0])]));
    }

    #[test]
    fn a_submission_that_may_not_join_has_no_wait_asked() {
        let met = AtomicU64::new(1);
        let held = VecDeque::from([value(&met), run(vec![], [0; 2])]);
        let asked = std::cell::Cell::new(0);
        let ask = |_: &crate::list::ValueWait| {
            asked.set(asked.get() + 1);
            true
        };
        assert_eq!(waits_before_joining(&held, |_| false, ask), None);
        assert_eq!(asked.get(), 0);
        assert_eq!(waits_before_joining(&held, |_| true, ask), Some(1));
        assert_eq!(asked.get(), 1);
    }

    // TEST_LOCK protects the queue state, but host tests can still add
    // flights to LINE. Tests that require synchronous queue signals need
    // their own idle host line.
    fn with_idle_host_line(name: &str, body: impl FnOnce()) {
        crate::host::alone_in_process::alone(module_path!(), name, &[], body);
    }

    #[test]
    fn early_prefix_respects_opt_in() {
        crate::host::alone_in_process::alone(module_path!(), "early_prefix_respects_opt_in",
            &[("LARP_EARLY_PREFIX_SUBMIT", "1"), ("LARP_SUBMIT_AHEAD", "0")], || assert!(early_prefix_submit()));
    }

    #[test]
    fn queued_submission_precedes_later_prefix_when_both_are_requested() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "queued_submission_precedes_later_prefix_when_both_are_requested",
            &[("LARP_EARLY_PREFIX_SUBMIT", "1"), ("LARP_SUBMIT_AHEAD", "1"), ("LARP_GPU_TIMING", "0")],
            || {
                let _serial = crate::submitahead::test_guard();
                assert!(crate::submitahead::on());
                // Earlier queue work is in flight, not yet in queue.held.
                let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                let (entered_tx, entered_rx) = std::sync::mpsc::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let older = seen.clone();
                crate::submitahead::push_to_worker(move || {
                    let _ = entered_tx.send(());
                    if release_rx.recv_timeout(std::time::Duration::from_secs(30)).is_ok() {
                        lock(&older).push("older");
                    }
                });
                entered_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("older queue work began");
                // Model the two production paths after the ready-prefix
                // predicate: the old path would execute directly on this
                // thread, bypassing FIFO admission while the worker is held.
                let inline = early_prefix_submit();
                if inline {
                    lock(&seen).push("later");
                } else {
                    let later = seen.clone();
                    crate::submitahead::push_call(move || lock(&later).push("later"));
                }
                release_tx.send(()).expect("worker is held");
                crate::submitahead::drain(crate::submitahead::Drain::Other);
                assert!(!inline, "inline prefix bypassed FIFO admission");
                assert_eq!(*lock(&seen), ["older", "later"]);
            },
        );
    }

    #[test]
    fn early_prefix_respects_opt_out() {
        crate::host::alone_in_process::alone(module_path!(), "early_prefix_respects_opt_out",
            &[("LARP_EARLY_PREFIX_SUBMIT", "0")], || assert!(!early_prefix_submit()));
    }

    #[test]
    fn coalesce_copy_submit_gates_pre_translation_flush() {
        let threshold = crate::heapfeed::COALESCE_EARLY_BYTES;
        // Off (coalesce = false): preserves origin/main behavior (no pre-translation flush).
        assert!(!should_flush_copy_before_submit(false, 0, crate::heapfeed::EARLY_BYTES, false));
        assert!(!should_flush_copy_before_submit(false, 0, crate::heapfeed::EARLY_BYTES, true));
        assert!(!should_flush_copy_before_submit(false, threshold, threshold, true));
        // Coalesced (coalesce = true): requires both queued >= 2 MiB and a pending worker wait.
        assert!(!should_flush_copy_before_submit(true, 0, threshold, false));
        assert!(!should_flush_copy_before_submit(true, 0, threshold, true));
        assert!(!should_flush_copy_before_submit(true, threshold - 1, threshold, true));
        assert!(!should_flush_copy_before_submit(true, threshold, threshold, false));
        assert!(should_flush_copy_before_submit(true, threshold, threshold, true));
        assert!(should_flush_copy_before_submit(true, threshold + 4096, threshold, true));
    }

    #[test]
    fn present_retries_a_forced_run_after_the_prefix_tail() {
        with_idle_host_line("present_retries_a_forced_run_after_the_prefix_tail", || {
            let (q, gate, done) = (make_queue(), make_fence(0), make_fence(0));
            let (entered, draining) = std::sync::mpsc::channel();
            let addr = q as usize;
            let mut presenter = None;
            assert!(with_prefix(q, || {
                assert_eq!(wait(q, gate, 1), S_OK);
                assert!(hold(q, || run(Vec::new(), [0; 2])));
                assert_eq!(signal(q, done, 7), S_OK);
                presenter = Some(std::thread::spawn(move || {
                    release_held_at_present_inner(addr as This, true, || entered.send(()).unwrap(), || {});
                    assert!(lock(&queue(addr as This).held).is_empty());
                }));
                draining.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                // Present has entered its first pass and must yield RELEASING
                // to let the prefix finish before it retries the forced run.
                let _guard = releasing(Releaser::Helper);
                assert_eq!(crate::fence::value(done), 0);
            }));
            presenter.unwrap().join().unwrap();
            assert_eq!(crate::fence::value(gate), 0);
            assert_eq!(crate::fence::value(done), 7);
            assert!(!lock(&WAITING).contains(&addr));
            for obj in [q, gate, done] {
                assert_eq!(release_com(obj), 0);
            }
        });
    }

    #[test]
    fn early_prefix_holds_signals_until_the_tail_even_at_a_forced_drain() {
        with_idle_host_line("early_prefix_holds_signals_until_the_tail_even_at_a_forced_drain", || {
            let (q, f) = (make_queue(), make_fence(0));
            assert!(with_prefix(q, || {
                assert_eq!(signal(q, f, 7), S_OK);
                assert!(!with_prefix(q, || panic!("a second prefix passed the first")));
                // A concurrent queue wait registers the queue for draining.
                assert_eq!(wait(q, f, 7), S_OK);
                {
                    let _guard = releasing(Releaser::Helper);
                    drain_held(Some(q as usize), &mut Default::default());
                }
                assert_eq!(crate::fence::value(f), 0);
            }));
            assert_eq!(crate::fence::value(f), 7);
            assert!(lock(&queue(q).held).is_empty());
            assert_eq!(release_com(q), 0);
            assert_eq!(release_com(f), 0);
        });
    }

    #[test]
    fn held_pix_drains_in_strict_order_behind_fence_waits_and_signals() {
        with_idle_host_line(
            "held_pix_drains_in_strict_order_behind_fence_waits_and_signals",
            check_held_pix_order,
        );
    }

    fn check_held_pix_order() {
        use crate::pix::{DecodedMarker, EventKind, MarkerColor};

        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| {
            // SAFETY: obj is a live COM object created by this test; slot 2
            // is IUnknown::Release and has this function signature.
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        };

        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
            S_OK
        );
        let gate1 = make_fence(0);
        let gate2 = make_fence(0);
        let progress = make_fence(0);

        let mk = |kind: EventKind, name: &str| DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        };

        // Queue stands at `gate1 == 1`; subsequent PIX ops and signals queue in `held`.
        assert_eq!(wait(q, gate1, 1), S_OK);
        apply_pix_marker_with(q, mk(EventKind::BeginEvent, "Frame"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(signal(q, progress, 10), S_OK);
        apply_pix_marker_with(q, mk(EventKind::SetMarker, "AfterTen"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(wait(q, gate2, 2), S_OK);
        apply_pix_marker_with(q, DecodedMarker::end_event(), true, |_, _| {
            panic!("must be held behind gate2");
        });
        assert_eq!(signal(q, progress, 20), S_OK);

        let mut drained: Vec<(PixOp, u64)> = Vec::new();
        let mut evicted = crate::host::RecycledBindBuffers::default();
        {
            let _guard = releasing(Releaser::Fence);

            // While gate1 is still 0, nothing drains.
            drain_held_with(None, &mut evicted, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert!(drained.is_empty());
            assert_eq!(crate::fence::value(progress), 0);

            // Satisfy gate1 -> drains BeginEvent("Frame") (progress==0), Signal(10),
            // SetMarker("AfterTen") (progress==10), then stops at gate2 == 2.
            crate::fence::set(gate1, 1);
            drain_held_with(None, &mut evicted, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert_eq!(
                drained,
                vec![
                    (PixOp::BeginEvent("Frame".to_owned()), 0),
                    (PixOp::SetMarker("AfterTen".to_owned()), 10),
                ]
            );
            assert_eq!(crate::fence::value(progress), 10);

            // Satisfy gate2 -> drains EndEvent (progress==10), then Signal(20),
            // leaving the queue empty and off WAITING.
            crate::fence::set(gate2, 2);
            drain_held_with(None, &mut evicted, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
        }
        drop(evicted);

        assert_eq!(
            drained,
            vec![
                (PixOp::BeginEvent("Frame".to_owned()), 0),
                (PixOp::SetMarker("AfterTen".to_owned()), 10),
                (PixOp::EndEvent, 10),
            ]
        );
        assert_eq!(crate::fence::value(progress), 20);
        assert!(!lock(&WAITING).contains(&(q as usize)));

        release_com(q);
        release_com(gate1);
        release_com(gate2);
        release_com(progress);
    }

    fn make_fence(initial: u64) -> This {
        let mut out: This = std::ptr::null();
        assert_eq!(
            crate::fence::create(
                std::ptr::null(),
                initial,
                0,
                &crate::fence::FENCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        out
    }

    fn make_queue() -> This {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
            S_OK
        );
        q
    }

    fn release_com(obj: This) -> u32 {
        // SAFETY: obj is a live COM object created by this test; slot 2
        // is IUnknown::Release and has this function signature.
        let rel: extern "system" fn(This) -> u32 =
            unsafe { std::mem::transmute(*(*obj).table().add(2)) };
        rel(obj)
    }

    // Observe progress in the drain itself. A queued signal can be deferred
    // behind unrelated flights on the process-wide host line.
    fn hold_pix_end(q: This) {
        apply_pix_marker_with(q, crate::pix::DecodedMarker::end_event(), true, |_, _| {
            panic!("PIX event must be held behind the wait");
        });
    }

    // Caller holds RELEASING from the first signal through this drain.
    fn drain_pix(q: This) -> Vec<PixOp> {
        let mut drained = Vec::new();
        let mut evicted = crate::host::RecycledBindBuffers::default();
        drain_held_with(None, &mut evicted, |owner, op| {
            if std::ptr::eq(owner, queue(q)) {
                drained.push(op);
            }
        });
        drop(evicted);
        drained
    }

    #[test]
    fn queued_wait_remembers_a_threshold_reached_before_rewind() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (q, gate) = (make_queue(), make_fence(0));
        assert_eq!(wait(q, gate, 10), S_OK);
        hold_pix_end(q);
        {
            let _guard = releasing(Releaser::Helper);
            // Like the relay, apply both signals before the helper drains.
            crate::fence::set(gate, 10);
            crate::fence::set(gate, 5);
            assert_eq!(drain_pix(q), [PixOp::EndEvent]);
        }
        assert_eq!(crate::fence::value(gate), 5);
        assert_eq!(wait(q, gate, 10), S_OK);
        hold_pix_end(q);
        {
            let _guard = releasing(Releaser::Helper);
            assert!(drain_pix(q).is_empty());
            crate::fence::set(gate, 10);
            assert_eq!(drain_pix(q), [PixOp::EndEvent]);
        }
        assert_eq!(release_com(q), 0);
        assert_eq!(release_com(gate), 0);
    }

    #[test]
    fn wait_behind_blocked_work_does_not_latch_a_pre_registration_signal() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (q, first, gate) = (make_queue(), make_fence(0), make_fence(0));
        assert_eq!(wait(q, first, 1), S_OK);
        hold_pix_end(q);
        // The queue cannot reach this wait yet. The earlier 10 no longer
        // counts if the fence is back at 5 when the first wait clears.
        crate::fence::set(gate, 10);
        assert_eq!(wait(q, gate, 10), S_OK);
        hold_pix_end(q);
        {
            let _guard = releasing(Releaser::Helper);
            crate::fence::set(gate, 5);
            crate::fence::set(first, 1);
            assert_eq!(drain_pix(q), [PixOp::EndEvent]);
            crate::fence::set(gate, 10);
            assert_eq!(drain_pix(q), [PixOp::EndEvent]);
        }
        assert_eq!(release_com(q), 0);
        assert_eq!(release_com(first), 0);
        assert_eq!(release_com(gate), 0);
    }

    #[test]
    fn queued_wait_and_signal_retain_fence_until_drained_or_queue_released() {
        with_idle_host_line(
            "queued_wait_and_signal_retain_fence_until_drained_or_queue_released",
            check_held_fence_refs,
        );
    }

    fn check_held_fence_refs() {
        let refs = |obj: This| -> u32 {
            object::add_ref(obj);
            release_com(obj)
        };

        let (q, gate, signalled) = (make_queue(), make_fence(0), make_fence(0));
        assert_eq!(refs(gate), 1);
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2, "held wait must retain its fence");
        assert_eq!(signal(q, signalled, 3), S_OK);
        assert_eq!(refs(signalled), 2, "held signal must retain its fence");

        // Title releases its own reference while the wait is still queued:
        // the fence stays alive until the wait is drained.
        assert_eq!(release_com(gate), 1);
        assert_eq!(crate::fence::value(gate), 0);

        crate::fence::set(gate, 1);
        let mut evicted = crate::host::RecycledBindBuffers::default();
        {
            let _guard = releasing(Releaser::Fence);
            drain_held_with(None, &mut evicted, |_, _| {});
        }
        drop(evicted);
        assert_eq!(crate::fence::value(signalled), 3);
        assert_eq!(refs(signalled), 1, "drained signal must drop its fence reference");
        assert!(lock(&queue(q).held).is_empty());
        assert_eq!(release_com(signalled), 0);
        assert_eq!(release_com(q), 0);

        // Releasing a queue that still holds a pending wait drops its fence reference.
        let (q, gate) = (make_queue(), make_fence(0));
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2);
        assert_eq!(release_com(q), 0);
        assert_eq!(refs(gate), 1, "releasing the queue must drop held fence references");
        assert_eq!(release_com(gate), 0);
    }

    #[test]
    fn present_x_value_wait_override_is_scoped_to_presenting_queue() {
        with_idle_host_line(
            "present_x_value_wait_override_is_scoped_to_presenting_queue",
            check_present_value_wait,
        );
    }

    fn check_present_value_wait() {
        static PRESENTING_WORD: AtomicU64 = AtomicU64::new(0);
        static OTHER_WORD: AtomicU64 = AtomicU64::new(0);
        const EQUAL: u32 = 3;

        let make_fence = || -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut out),
                S_OK
            );
            out
        };
        let make_queue = |kind: u32| -> This {
            let desc = QueueDesc { kind, priority: 0, flags: 0, nodes: 0 };
            let mut q: This = std::ptr::null();
            assert_eq!(create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q), S_OK);
            q
        };
        let release_com = |obj: This| -> u32 {
            // SAFETY: obj is a live COM object created by this test; slot 2
            // is IUnknown::Release and has this function signature.
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };
        let queue_value_wait = |q: This, word: &'static AtomicU64| {
            let wait = crate::list::ValueWait::for_test(word.as_ptr() as u64, EQUAL, 1, Some(u32::MAX));
            lock(&queue(q).held).push_back(Held::Value(wait));
            let mut waiting = lock(&WAITING);
            if !waiting.contains(&(q as usize)) {
                waiting.push(q as usize);
            }
        };

        for (other_kind, case) in [(2u32, "cross-kind COMPUTE"), (0u32, "same-kind DIRECT")] {
            PRESENTING_WORD.store(0, Ordering::Release);
            OTHER_WORD.store(0, Ordering::Release);

            let presenting = make_queue(0);
            let other = make_queue(other_kind);
            let presenting_done = make_fence();
            let other_done = make_fence();

            queue_value_wait(presenting, &PRESENTING_WORD);
            assert_eq!(signal(presenting, presenting_done, 5), S_OK);
            queue_value_wait(other, &OTHER_WORD);
            assert_eq!(signal(other, other_done, 7), S_OK);

            // Exercise the actual PresentX release path beyond the old
            // 120-present threshold. The presenter may pass its own value
            // wait, but the other queue must remain held.
            for _ in 0..256 {
                release_held_at_present(presenting, false);
            }
            let after_presents = (
                crate::fence::value(presenting_done),
                crate::fence::value(other_done),
            );
            assert_eq!(after_presents, (5, 0), "{case}");
            assert!(!lock(&WAITING).contains(&(presenting as usize)));
            assert!(lock(&WAITING).contains(&(other as usize)));
            assert!(*lock(&STANDS_AT_VALUE.0));

            // Publish the other queue's value only after the present's
            // initial drains. A speculative caller's RECHECK must still
            // trigger a full drain after the A/B flag flips off.
            crate::perf_flags::with_opt_release_held_override(false, || {
                release_held_at_present_inner(presenting, true, || {}, || {
                    OTHER_WORD.store(1, Ordering::Release);
                    RECHECK.store(true, Ordering::SeqCst);
                });
            });
            // The watcher's pass may still be finishing with `RELEASING`
            // held; taking the guard here waits for it so the global word is
            // stable before it is read.
            let _sync = releasing(Releaser::Fence);
            let after_publication = crate::fence::value(other_done);
            assert_eq!(after_publication, 7, "{case}");
            assert!(!lock(&WAITING).contains(&(other as usize)));
            assert!(!*lock(&STANDS_AT_VALUE.0));
            // The final Release of either queue takes RELEASING again.
            drop(_sync);

            println!("{case}: {after_presents:?} after 256 PresentX calls, {after_publication} after value publication");
            assert_eq!(release_com(presenting), 0);
            assert_eq!(release_com(other), 0);
            assert_eq!(release_com(presenting_done), 0);
            assert_eq!(release_com(other_done), 0);
        }
    }

    /// Suspend returns only once what was sent to the card has landed: with
    /// a flight being landed, it waits for the landing to end.
    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn suspend_returns_once_the_flights_in_the_air_have_landed() {
        use std::time::{Duration, Instant};
        const LANDING: Duration = Duration::from_millis(150);
        let Some(_host) = crate::host::host() else {
            println!("skipping: no D3D12 device");
            return;
        };
        assert!(crate::host::late(), "flights are settled only with late submission (LARP_GPU_TIMING unset)");
        crate::host::set_line_landing(true);
        let landed = std::thread::spawn(|| {
            std::thread::sleep(LANDING);
            crate::host::set_line_landing(false);
        });
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() >= LANDING, "suspend returned while a flight was still landing");
        landed.join().unwrap();
        // Nothing in the air: it does not wait (a wait with nothing to land
        // would never end, so a loose bound tells; a tight one could fail
        // on a busy machine).
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn submitahead_orders_pix_signal_and_wait_behind_pending_work() {
        let _serial = crate::submitahead::test_guard();
        use std::sync::{Arc, Mutex, mpsc};

        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(std::ptr::null(), initial, 0, &crate::fence::FENCE_IIDS[0], &mut out),
                S_OK
            );
            out
        };
        let make_queue = || -> This {
            let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 0 };
            let mut q: This = std::ptr::null();
            assert_eq!(create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q), S_OK);
            q
        };
        let release_com = |obj: This| -> u32 {
            let rel: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };

        let (q, gate, progress) = (make_queue(), make_fence(0), make_fence(0));
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        // Block the submit-ahead worker on a synthetic submission.
        {
            let events = Arc::clone(&events);
            crate::submitahead::push_to_worker(move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                events.lock().unwrap().push("submit");
            });
        }
        entered_rx.recv().unwrap();
        assert!(crate::submitahead::has_pending());

        // Forwarded PIX marker, Signal, and Wait all queue behind the blocked submission.
        {
            let events = Arc::clone(&events);
            let marker = crate::pix::DecodedMarker {
                kind: crate::pix::EventKind::SetMarker,
                name: "AfterSubmit".to_owned(),
                color: crate::pix::MarkerColor::None,
                timestamp: 0,
            };
            apply_pix_marker_ordered(q, marker, true, crate::submitahead::has_pending(), move |_, _| {
                events.lock().unwrap().push("pix");
            });
        }
        assert_eq!(signal_ordered(q, progress, 7, crate::submitahead::has_pending()), S_OK);
        assert_eq!(wait_ordered(q, gate, 1, crate::submitahead::has_pending()), S_OK);
        assert_eq!(signal_ordered(q, progress, 9, crate::submitahead::has_pending()), S_OK);

        // None of the queued calls ran ahead of the pending submission.
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(crate::fence::value(progress), 0);

        // Unblock the worker and drain (as Present/Release/Suspend/Fence wait do).
        drop(release_tx);
        crate::submitahead::drain_pending(crate::submitahead::Drain::Present);

        // Submission ran first, then PIX marker, then Signal(7); Wait(gate==1) held Signal(9).
        assert_eq!(*events.lock().unwrap(), vec!["submit", "pix"]);
        assert_eq!(crate::fence::value(progress), 7);
        assert!(!lock(&queue(q).held).is_empty());

        // Satisfying `gate` drains the held Signal(9).
        crate::fence::set(gate, 1);
        let mut evicted = crate::host::RecycledBindBuffers::default();
        {
            let _guard = releasing(Releaser::Fence);
            drain_held_with(None, &mut evicted, |_, _| {});
        }
        drop(evicted);
        assert_eq!(crate::fence::value(progress), 9);

        release_com(q);
        release_com(gate);
        release_com(progress);
    }

    /// A wait given to the line counts a value the fence had at the title's
    /// call, and one it had since, though it was set back before the worker
    /// came to the wait: without the line the wait is met then. A wait never
    /// met still stands.
    #[test]
    fn submitahead_wait_counts_a_value_reached_before_a_rewind() {
        let _serial = crate::submitahead::test_guard();
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (q, at_call, since, never) = (make_queue(), make_fence(10), make_fence(0), make_fence(0));
        let behind_a_call = |waits: &[(This, u64)], meanwhile: &dyn Fn()| {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            crate::submitahead::push_to_worker(move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            });
            entered_rx.recv().unwrap();
            for &(fence, value) in waits {
                assert_eq!(wait_ordered(q, fence, value, true), S_OK);
            }
            meanwhile();
            drop(release_tx);
            crate::submitahead::drain_pending(crate::submitahead::Drain::Other);
        };
        behind_a_call(&[(at_call, 10), (since, 3)], &|| {
            crate::fence::set(at_call, 5);
            crate::fence::set(since, 3);
            crate::fence::set(since, 0);
        });
        assert!(lock(&queue(q).held).is_empty(), "the queue stands at a wait met before the rewind");

        behind_a_call(&[(never, 7)], &|| crate::fence::set(never, 6));
        assert_eq!(lock(&queue(q).held).len(), 1);
        crate::fence::set(never, 7);
        {
            let _guard = releasing(Releaser::Helper);
            assert!(drain_pix(q).is_empty());
        }
        assert!(lock(&queue(q).held).is_empty());

        assert_eq!(release_com(q), 0);
        for fence in [at_call, since, never] {
            assert_eq!(release_com(fence), 0);
        }
    }

    #[test]
    fn submitahead_drain_waits_for_queued_signal_before_returning() {
        let _serial = crate::submitahead::test_guard();
        use std::sync::mpsc;

        let mut fence: This = std::ptr::null();
        assert_eq!(
            crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence),
            S_OK
        );
        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 0 };
        let mut q: This = std::ptr::null();
        assert_eq!(create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q), S_OK);

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        crate::submitahead::push_to_worker(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();
        assert_eq!(signal_ordered(q, fence, 42, crate::submitahead::has_pending()), S_OK);
        assert_eq!(crate::fence::value(fence), 0);

        drop(release_tx);
        crate::submitahead::drain_pending(crate::submitahead::Drain::Release);
        assert_eq!(crate::fence::value(fence), 42);

        let rel_q: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*q).table().add(2)) };
        let rel_f: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*fence).table().add(2)) };
        rel_q(q);
        rel_f(fence);
    }
}
