//! Which of the title's input contexts are on (build 1.0.2.1).
//!
//! What the native keyboard and mouse asks of them: where Esc goes, which
//! action a key with several meanings stands for, whether a menu reads the
//! mouse, and whether a minigame reads it as a stick.
//!
//! - The title asks for a context with `0x19cfa60(out, _, hash, _, _)`, which
//!   writes a 4-byte result `{user, slot, generation}`. The request is an
//!   entry of that slot's list until the title takes it out; its own test
//!   for that is `0x41cb0b0`, whose search [`in_title_list`] does.
//! - `0x41cb7a0(out, user, slot)` gives the context on top of a slot. A
//!   screen that asks again every frame is on top at the mapper's update,
//!   though its entry is gone before the end of it.
//!
//! [`tick`] reads both at the start of the mapper's update, under the
//! mapper's lock, and keeps one snapshot for every other reader.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use larp_loader::HookSet;

use crate::inputrules::EscCancel;
use crate::namehash::joaat;
use crate::nativekbm::{Image, Part, guarded, on};

/// Asks for a context: `(out, _, hash, _, _)`.
const REQUEST: usize = 0x019c_fa60;
/// `push r15; push r14; push r12`.
const REQUEST_PROLOGUE_LEN: usize = 6;
const REQUEST_CODE: [u8; 0x6c] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x4c, 0x8b, 0xa4,
    0x24, 0x90, 0x00, 0x00, 0x00, 0x4c, 0x8d, 0x3d, 0x1c, 0x81, 0x1a, 0x09, 0x49, 0x89, 0xce, 0x44,
    0x89, 0xce, 0x44, 0x89, 0xc7, 0x89, 0xd3, 0x4c, 0x89, 0xf9, 0xe8, 0xb1, 0x50, 0x63, 0xfe, 0x41,
    0x8a, 0x04, 0x24, 0x48, 0x8d, 0x4c, 0x24, 0x36, 0x89, 0xda, 0x41, 0x89, 0xf8, 0x41, 0x89, 0xf1,
    0x88, 0x01, 0x41, 0x8a, 0x44, 0x24, 0x01, 0x88, 0x41, 0x01, 0x48, 0x89, 0x4c, 0x24, 0x20, 0x4c,
    0x89, 0xf1, 0xe8, 0x69, 0xa5, 0x7f, 0x02, 0x4c, 0x89, 0xf9, 0x48, 0x83, 0xc4, 0x38, 0x5b, 0x5f,
    0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f, 0xe9, 0xe4, 0xdf, 0x3c, 0x03,
];
/// The slots' lists (that of slot 0).
const CONTEXT_LISTS: usize = 0x0ab7_8818;
const CONTEXT_LIST_SIZE: usize = 0x60;
/// Slots made so far, and the user byte of the results.
const CONTEXT_SLOTS: usize = 0x0ab7_8814;
const CONTEXT_USER: usize = 0x0ab7_a315;
/// The title's "is this request still on" and its search (compared, never
/// called): they say how a slot's list is laid out.
const STILL_ON: usize = 0x041c_b0b0;
const STILL_ON_CODE: [u8; 0x8e] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce, 0x48, 0x8d, 0x0d, 0xd7, 0xca, 0x9a,
    0x06, 0xe8, 0x7a, 0x9a, 0xe3, 0xfb, 0x8a, 0x1e, 0x40, 0x8a, 0x7e, 0x01, 0x8b, 0x0d, 0x42, 0xd7,
    0x9a, 0x06, 0x8a, 0x15, 0x3d, 0xf2, 0x9a, 0x06, 0x41, 0x89, 0xd8, 0x41, 0x89, 0xf9, 0xe8, 0xcd,
    0x1e, 0x50, 0xfc, 0x84, 0xc0, 0x74, 0x3f, 0x4c, 0x8d, 0x44, 0x24, 0x2c, 0x40, 0x0f, 0xb6, 0xc7,
    0x48, 0x8d, 0x15, 0xd9, 0xc7, 0x9a, 0x06, 0x41, 0x88, 0x18, 0x41, 0x88, 0x78, 0x01, 0x48, 0x8d,
    0x04, 0x40, 0x0f, 0xb7, 0x4e, 0x02, 0xc1, 0xe0, 0x05, 0x66, 0x41, 0x89, 0x48, 0x02, 0x8b, 0x8c,
    0x10, 0x6c, 0x0f, 0x00, 0x00, 0x48, 0x8b, 0x94, 0x10, 0x70, 0x0f, 0x00, 0x00, 0xe8, 0x1e, 0x00,
    0x00, 0x00, 0x89, 0xc6, 0xeb, 0x02, 0x31, 0xf6, 0x48, 0x8d, 0x0d, 0x69, 0xca, 0x9a, 0x06, 0xe8,
    0x7c, 0x29, 0xbd, 0x00, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x30, 0x5b, 0x5f, 0x5e, 0xc3,
];
const STILL_ON_SEARCH: usize = 0x041c_b140;
const STILL_ON_SEARCH_CODE: [u8; 0x3d] = [
    0x85, 0xc9, 0x74, 0x2e, 0x89, 0xc8, 0x41, 0x8a, 0x08, 0x45, 0x8a, 0x48, 0x01, 0x45, 0x0f, 0xb7,
    0x40, 0x02, 0x48, 0xc1, 0xe0, 0x04, 0x38, 0x4a, 0x02, 0x75, 0x0d, 0x44, 0x38, 0x4a, 0x03, 0x75,
    0x07, 0x66, 0x44, 0x39, 0x42, 0x04, 0x74, 0x0d, 0x48, 0x83, 0xc2, 0x10, 0x48, 0x83, 0xc0, 0xf0,
    0x75, 0xe4, 0x31, 0xc0, 0xc3, 0x83, 0x7a, 0x0c, 0x02, 0x0f, 0x94, 0xc0, 0xc3,
];
/// A slot's top context: `(out, user, slot)`.
const CONTEXT_TOP: usize = 0x041c_b7a0;
const CONTEXT_TOP_CODE: [u8; 0x20] = [
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x44, 0x89, 0xc3, 0x41, 0x89, 0xd0, 0x48, 0x89,
    0xce, 0x8b, 0x0d, 0x5d, 0xd0, 0x9a, 0x06, 0x8a, 0x15, 0x58, 0xeb, 0x9a, 0x06, 0x41, 0x89, 0xd9,
];
/// The most slots there can be: a slot is one byte of a request's result.
const MOST_SLOTS: u32 = 0x100;
/// The most entries a slot's list is believed to have.
const MOST_ENTRIES: u32 = 0x1000;
/// Bytes of one entry of a slot's list.
const ENTRY_SIZE: usize = 0x10;

type RequestFn = unsafe extern "C" fn(*mut u32, u32, u32, u32, *const u8) -> u64;
type ContextTopFn = unsafe extern "C" fn(*mut u32, u32, u32);

const _: () = assert!(joaat("FrontendMenu") == 0x4418_df2d);
const _: () = assert!(joaat("ShopCatalogue") == 0x7685_ccab);

/// The contexts that own `INPUT_CURSOR_X` or `INPUT_CURSOR_ACCEPT` (a test
/// checks them against the data).
const CURSOR_CONTEXTS: [u32; 14] = [
    joaat("FrontendMenu"),
    joaat("map"),
    joaat("GameMenuMouse"),
    0x4f59_79c8, // the online feed screen's options
    0xc09d_15be, // its filter
    joaat("PhotoFeed"),
    joaat("PhotoFeedFullscreen"),
    joaat("PhotoFeedOptions"),
    joaat("ATM"),
    0x5f85_c2da,
    0x0c80_cac7,
    0xd60d_9673,
    0x6603_ad5f,
    0x7685_4af7,
];
/// List menus without cursor actions where the mouse is let go too.
const LIST_MENUS: [u32; 5] = [
    joaat("ShopCatalogue"),
    joaat("Wardrobe"),
    joaat("GameMenu"),
    joaat("LobbyMenu"),
    0x5da5_a7eb, // the online feed screen
];

/// A screen where the mouse is let go and a left click is the menu's. A
/// context that plays as a minigame never is one, even where its data lists
/// the cursor actions: its mouse is the look or the stick.
pub(crate) fn is_menu_context(hash: u32) -> bool {
    !crate::inputrules::plays_as_minigame(hash) && (CURSOR_CONTEXTS.contains(&hash) || LIST_MENUS.contains(&hash))
}

/// The mouse is let go while this context is on top of a slot: a menu
/// context, or the context of one of the UI's menus.
pub(crate) fn lets_the_mouse_go(hash: u32) -> bool {
    is_menu_context(hash) || crate::inputrules::ui_menu_context(hash)
}

/// A request of the title that may still be on.
#[derive(Clone, Copy, Debug)]
struct Request {
    hash: u32,
    /// What the title gave back: the request's place in a slot's list.
    result: u32,
    at_us: u64,
    /// It was in its slot's list at the last update.
    listed: bool,
}

/// A request this recent counts as on: a screen that asks every frame is in
/// no list between two of its requests.
const ASKED_FRESH_US: u64 = 250_000;
/// A request in no list and older than this is forgotten.
const ASKED_FORGET_US: u64 = 2_000_000;
/// The most requests followed at once.
const REQUESTS_MAX: usize = 256;

/// The requests followed, oldest first.
static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

/// How a context was seen on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
    /// On top of a slot.
    top: bool,
    /// A request of it is in a slot's list.
    listed: bool,
}

/// A context on now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct On {
    hash: u32,
    seen: Seen,
    /// On without a break since then.
    since_us: u64,
}

/// What [`tick`] read last.
struct Snapshot {
    /// Every context on, the slots' tops first.
    on: Vec<On>,
    /// The hashes of [`Self::on`], made again only when they change; `None`
    /// before the first update of the mapper.
    active: Option<Arc<[u32]>>,
    /// The slots' tops, lowest slot first.
    tops: Vec<u32>,
    /// The key table's version [`Self::esc_actions`] is from.
    keymap_generation: Option<u64>,
    /// The actions Esc is bound to, the pauses aside.
    esc_actions: Vec<u32>,
    esc: Option<EscCancel>,
}

static SNAPSHOT: Mutex<Snapshot> = Mutex::new(Snapshot {
    on: Vec::new(),
    active: None,
    tops: Vec::new(),
    keymap_generation: None,
    esc_actions: Vec::new(),
    esc: None,
});

/// Scratch storage owned by the mapper thread. The context scan runs once per
/// update, so keep its buffers (including the title-list read buffer) between
/// ticks instead of allocating them again for every frame.
#[derive(Default)]
struct TickScratch {
    requests: Vec<Request>,
    entries: Vec<u8>,
    listed: Vec<(Request, bool)>,
    tops: Vec<u32>,
    on: Vec<On>,
    hashes: Vec<u32>,
}

thread_local! {
    static TICK_SCRATCH: RefCell<TickScratch> = RefCell::new(TickScratch::default());
}
static TICK_REENTRANT_SKIPS: AtomicU64 = AtomicU64::new(0);

impl TickScratch {
    fn begin(&mut self) {
        self.requests.clear();
        self.entries.clear();
        self.listed.clear();
        self.hashes.clear();
    }

    fn publish(snapshot: &mut Snapshot, on: &mut Vec<On>, tops: &mut Vec<u32>) {
        std::mem::swap(&mut snapshot.on, on);
        on.clear();
        on.reserve(snapshot.on.len());
        std::mem::swap(&mut snapshot.tops, tops);
        tops.clear();
        tops.reserve(snapshot.tops.len());
    }
}
/// [`tick`] ran at least once.
static READ: AtomicBool = AtomicBool::new(false);
/// The snapshot's answers the other threads ask for often.
static MENU: AtomicU32 = AtomicU32::new(0);
static AXIS: AtomicU32 = AtomicU32::new(0);
static POSITION: AtomicU32 = AtomicU32::new(0);

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_REQUEST: AtomicUsize = AtomicUsize::new(0);

fn now_us() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_micros() as u64
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `name(0x...)` for a known context, else its hash.
pub(crate) fn context_label(hash: u32) -> String {
    match crate::inputrules::context(hash).map(|c| c.name).filter(|n| !n.is_empty()) {
        Some(name) => format!("{name}({hash:#010x})"),
        None => format!("{hash:#010x}"),
    }
}

/// The contexts on now, the slots' tops first; `None` before the first
/// update of the mapper.
pub(crate) fn active_contexts() -> Option<Arc<[u32]>> {
    lock(&SNAPSHOT).active.clone()
}

/// [`active_contexts`] without those only asked for in the last moments.
pub(crate) fn steady_contexts() -> Option<Vec<u32>> {
    READ.load(Ordering::Acquire).then(|| {
        lock(&SNAPSHOT).on.iter().filter(|o| o.seen != Seen::default()).map(|o| o.hash).collect()
    })
}

/// How long `hash` has been on without a break, in µs; `None` when it is not on.
pub(crate) fn context_on_for(hash: u32) -> Option<u64> {
    let since = lock(&SNAPSHOT).on.iter().find(|o| o.hash == hash)?.since_us;
    Some(now_us().saturating_sub(since))
}

/// The contexts on now, the most specific first: those asked for in the last
/// `within_us`, then the slots' tops from the highest slot down.
pub(crate) fn contexts_now(within_us: u64) -> Vec<u32> {
    let now = now_us();
    let mut out: Vec<u32> = Vec::new();
    for r in lock(&REQUESTS).iter().filter(|r| now.saturating_sub(r.at_us) <= within_us) {
        if !out.contains(&r.hash) {
            out.push(r.hash);
        }
    }
    for &h in lock(&SNAPSHOT).tops.iter().rev() {
        if !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// `hash` was asked for in the last `within_us`, or is on top of a slot.
pub(crate) fn context_recent(hash: u32, within_us: u64) -> bool {
    let now = now_us();
    lock(&REQUESTS).iter().any(|r| r.hash == hash && now.saturating_sub(r.at_us) <= within_us)
        || lock(&SNAPSHOT).tops.contains(&hash)
}

/// A menu that takes the mouse is on.
pub(crate) fn cursor_context_active() -> bool {
    MENU.load(Ordering::Relaxed) != 0
}

/// Whether a minigame whose right-stick axes take the mouse is on; `None`
/// before the first update of the mapper.
pub(crate) fn mouse_axis_context_listed() -> Option<bool> {
    READ.load(Ordering::Acquire).then(|| AXIS.load(Ordering::Relaxed) != 0)
}

/// The context on whose mouse axes the title reads as a stick's position
/// (0: none).
pub(crate) fn position_axis_context() -> u32 {
    POSITION.load(Ordering::Relaxed)
}

/// The screen's "back" Esc stands for now; `None`: Esc is the pause.
pub(crate) fn esc_route_now() -> Option<EscCancel> {
    lock(&SNAPSHOT).esc
}

/// One entry of a slot's list is the request `result`.
fn entry_is(entry: &[u8], result: u32) -> bool {
    entry.get(2..6) == Some(&result.to_le_bytes()[..])
}

/// What a slot's list says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListHead {
    id: u16,
    capacity: u32,
    count: u32,
    entries: usize,
}

impl ListHead {
    /// The bytes of the entries, when the head is one of the slot of
    /// `result`; `None` for a head that makes no sense.
    fn entry_bytes(&self, result: u32) -> Option<usize> {
        let plausible = self.id == result as u16
            && self.count <= self.capacity
            && self.capacity <= MOST_ENTRIES
            && (self.count == 0 || self.entries != 0);
        plausible.then_some(self.count as usize * ENTRY_SIZE)
    }
}

/// The request `result` is in its slot's list. A list that cannot be read
/// or makes no sense has nothing.
///
/// # Safety
/// `base` is the title image whose bytes [`plan`] compared, on a thread that
/// holds the mapper's lock (the title changes the lists only under it).
unsafe fn in_title_list(base: usize, result: u32, entries: &mut Vec<u8>) -> bool {
    let [user, slot, ..] = result.to_le_bytes();
    let list = base + CONTEXT_LISTS + usize::from(slot) * CONTEXT_LIST_SIZE;
    // SAFETY: inside the image (`plan` checked the range), written only under
    // the lock this thread holds.
    let head = unsafe {
        if u32::from(slot) >= ((base + CONTEXT_SLOTS) as *const u32).read()
            || user != ((base + CONTEXT_USER) as *const u8).read()
        {
            return false;
        }
        ListHead {
            id: ((list + 0x54) as *const u16).read_unaligned(),
            capacity: ((list + 0x20) as *const u32).read_unaligned(),
            count: ((list + 0x24) as *const u32).read_unaligned(),
            entries: ((list + 0x28) as *const usize).read_unaligned(),
        }
    };
    let Some(len) = head.entry_bytes(result) else {
        return false;
    };
    entries.clear();
    entries.resize(len, 0);
    // SAFETY: the array the title keeps in this list, which no Rust value
    // owns; a page that is gone fails the read.
    len != 0
        && unsafe { crate::memcheck::read_bytes(head.entries, entries) }
        && entries.chunks_exact(ENTRY_SIZE).any(|e| entry_is(e, result))
}

/// Every slot's top context, lowest slot first.
///
/// # Safety
/// As [`in_title_list`].
unsafe fn slot_tops_into(base: usize, tops: &mut Vec<u32>) {
    tops.clear();
    // SAFETY: inside the image; the function's bytes were compared, and its
    // lock is held.
    unsafe {
        let slots = ((base + CONTEXT_SLOTS) as *const u32).read().min(MOST_SLOTS);
        let user = u32::from(((base + CONTEXT_USER) as *const u8).read());
        let top = std::mem::transmute::<usize, ContextTopFn>(base + CONTEXT_TOP);
        for slot in 0..slots {
            let mut context = 0u32;
            top(&mut context, user, slot);
            if context != 0 {
                tops.push(context);
            }
        }
    }
}

/// The contexts on, from the slots' tops and the requests with whether each
/// is in its list. `before` gives the start of those that were on already.
fn contexts_on_into(on: &mut Vec<On>, tops: &[u32], requests: &[(Request, bool)], before: &[On], now: u64) {
    on.clear();
    let mut add = |hash: u32, seen: Seen| match on.iter_mut().find(|o| o.hash == hash) {
        Some(o) => {
            o.seen.top |= seen.top;
            o.seen.listed |= seen.listed;
        }
        None => {
            let since_us = before.iter().find(|o| o.hash == hash).map_or(now, |o| o.since_us);
            on.push(On { hash, seen, since_us });
        }
    };
    for &hash in tops {
        add(hash, Seen { top: true, listed: false });
    }
    for &(r, listed) in requests {
        if listed || now.saturating_sub(r.at_us) <= ASKED_FRESH_US {
            add(r.hash, Seen { top: false, listed });
        }
    }
}

#[cfg(test)]
fn contexts_on(tops: &[u32], requests: &[(Request, bool)], before: &[On], now: u64) -> Vec<On> {
    let mut on = Vec::new();
    contexts_on_into(&mut on, tops, requests, before, now);
    on
}

/// Reads the contexts at the start of the mapper's update; true when the
/// menu that takes the mouse came or went.
pub(crate) fn tick() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: `plan` compared the code and the ranges before `BASE` was set,
    // and the read runs with the mapper's lock held.
    unsafe { tick_at(base, |read| crate::input_state::with_mapper_lock(read)) }
}

/// [`tick`] with the image at `base`; `locked` runs the read of the title's
/// lists with the mapper's lock held, or gives `None`.
///
/// # Safety
/// As [`in_title_list`], for what `locked` runs.
unsafe fn tick_at(base: usize, locked: impl FnOnce(&mut dyn FnMut()) -> Option<()>) -> bool {
    TICK_SCRATCH.with(|scratch| {
        let Ok(mut scratch) = scratch.try_borrow_mut() else {
            let skips = TICK_REENTRANT_SKIPS.fetch_add(1, Ordering::Relaxed) + 1;
            if skips.is_power_of_two() {
                tracing::debug!(skips, "input-context tick skipped a re-entrant scratch borrow");
            }
            // A re-entrant mapper update can skip one snapshot; do not panic
            // or allocate a second set of buffers on the same thread.
            return false;
        };
        scratch.begin();
        let TickScratch {
            requests,
            entries,
            listed,
            tops,
            on,
            hashes,
        } = &mut *scratch;
        requests.extend_from_slice(&lock(&REQUESTS));

        let Some(()) = locked(&mut || {
            // SAFETY: the caller's guarantee, passed on.
            unsafe {
                for &request in requests.iter() {
                    let is_listed = in_title_list(base, request.result, entries);
                    listed.push((request, is_listed));
                }
                slot_tops_into(base, tops);
            }
        }) else {
            return false;
        };
        let now = now_us();
        lock(&REQUESTS).retain_mut(|r| {
            if let Some((_, is_listed)) = listed.iter().find(|(q, _)| q.result == r.result && q.hash == r.hash) {
                r.listed = *is_listed;
                return *is_listed || now.saturating_sub(r.at_us) <= ASKED_FORGET_US;
            }
            true
        });
        let generation = crate::keymap::generation();
        // Asked before the snapshot's lock: the key table has a lock of its own.
        let same_keys = lock(&SNAPSHOT).keymap_generation == Some(generation);
        let esc_actions = (!same_keys).then(crate::keymap::esc_cancel_actions);
        let mut snapshot = lock(&SNAPSHOT);
        contexts_on_into(on, tops, listed, &snapshot.on, now);
        let same_contexts = on.iter().map(|o| o.hash).eq(snapshot.on.iter().map(|o| o.hash));
        if let Some(actions) = esc_actions {
            snapshot.keymap_generation = Some(generation);
            snapshot.esc_actions = actions;
        }
        if !(same_contexts && same_keys) {
            hashes.extend(on.iter().map(|o| o.hash));
            snapshot.esc = crate::inputrules::esc_route(hashes, |a| snapshot.esc_actions.contains(&a));
            snapshot.active = Some(hashes.as_slice().into());
        }
        let first = |is: &dyn Fn(u32) -> bool| on.iter().map(|o| o.hash).find(|&h| is(h)).unwrap_or(0);
        let menu = first(&|h| is_menu_context(h) || (tops.contains(&h) && lets_the_mouse_go(h)));
        AXIS.store(first(&crate::inputrules::is_mouse_axis_context), Ordering::Relaxed);
        POSITION.store(
            first(&|h| crate::inputrules::mouse_axis_position_contexts().contains(&h)),
            Ordering::Relaxed,
        );
        TickScratch::publish(&mut snapshot, on, tops);
        drop(snapshot);
        let was = MENU.swap(menu, Ordering::Relaxed);
        READ.store(true, Ordering::Release);
        if was != menu {
            tracing::debug!(
                context = %context_label(if menu != 0 { menu } else { was }),
                on = menu != 0,
                "native keyboard and mouse: a menu that takes the mouse came or went"
            );
        }
        (was != 0) != (menu != 0)
    })
}

/// Follows a request of the title.
fn note_request(hash: u32, result: u32) {
    if result == 0 {
        return;
    }
    let at_us = now_us();
    let mut requests = lock(&REQUESTS);
    requests.retain(|r| r.hash != hash || r.result != result);
    if requests.len() >= REQUESTS_MAX {
        // One still in the title's list stays, however old: the title asked
        // for it once and does not ask again.
        let oldest_over = requests.iter().position(|r| !r.listed).unwrap_or(0);
        requests.remove(oldest_over);
    }
    requests.push(Request { hash, result, at_us, listed: false });
}

/// In place of `REQUEST`.
unsafe extern "C" fn request_hook(out: *mut u32, a: u32, hash: u32, b: u32, c: *const u8) -> u64 {
    // SAFETY: the detour stored the original before the hook could be
    // reached; the arguments are the title's own.
    let ret = unsafe {
        let original = std::mem::transmute::<usize, RequestFn>(ORIGINAL_REQUEST.load(Ordering::Acquire));
        original(out, a, hash, b, c)
    };
    if !on() {
        return ret;
    }
    guarded(|| {
        if !out.is_null() {
            // SAFETY: the caller's 4-byte result, which the original just wrote.
            note_request(hash, unsafe { out.read_unaligned() });
        }
    });
    ret
}

pub(crate) const PART: Part = Part { name: "input contexts", plan, placed };

fn plan(_: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the request of an input context", REQUEST, &REQUEST_CODE);
    set.expect("the test of a request", STILL_ON, &STILL_ON_CODE);
    set.expect("the search of a request", STILL_ON_SEARCH, &STILL_ON_SEARCH_CODE);
    set.expect("the top context of a slot", CONTEXT_TOP, &CONTEXT_TOP_CODE);
    set.within("the lists of input contexts", CONTEXT_SLOTS, 4);
    set.within("the lists of input contexts", CONTEXT_LISTS, MOST_SLOTS as usize * CONTEXT_LIST_SIZE);
    set.within("the user of the input contexts", CONTEXT_USER, 1);
    set.detour(
        "the request of an input context",
        REQUEST,
        &REQUEST_CODE[..REQUEST_PROLOGUE_LEN],
        &[],
        request_hook as *const () as usize,
        &ORIGINAL_REQUEST,
    );
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list of cursor contexts is the data's.
    #[test]
    fn cursor_contexts_are_the_datas() {
        assert!(CURSOR_CONTEXTS.iter().all(|&h| crate::inputrules::reads_cursor(h)));
        assert_eq!(crate::inputrules::tests::cursor_context_count(), CURSOR_CONTEXTS.len());
        assert!(LIST_MENUS.iter().all(|&h| crate::inputrules::menu_cursor_data(h).is_some()));
    }

    #[test]
    fn a_minigame_context_with_the_cursor_actions_is_not_a_menu() {
        let drill = 0x6603_ad5f;
        assert!(crate::inputrules::reads_cursor(drill) && !is_menu_context(drill));
        assert!(!is_menu_context(0xdb31_0406), "a list menu by its actions that plays as a minigame");
        for h in CURSOR_CONTEXTS.into_iter().chain(LIST_MENUS).filter(|&h| h != drill) {
            assert!(is_menu_context(h), "{h:#010x}");
        }
    }

    fn request(hash: u32, at_us: u64) -> Request {
        Request { hash, result: hash, at_us, listed: false }
    }

    #[test]
    fn a_context_is_on_by_its_slot_its_list_or_a_fresh_request() {
        let now = 10_000_000;
        let old = now - ASKED_FRESH_US - 1;
        let requests =
            [(request(1, old), false), (request(2, old), true), (request(3, now), false), (request(4, now), true)];
        let on = contexts_on(&[5, 4], &requests, &[On { hash: 2, seen: Seen::default(), since_us: 7 }], now);
        let hashes: Vec<u32> = on.iter().map(|o| o.hash).collect();
        assert_eq!(hashes, [5, 4, 2, 3], "1 is over: old and in no list");
        assert_eq!(on[1].seen, Seen { top: true, listed: true });
        assert_eq!(on[2].since_us, 7, "a context still on keeps its start");
        assert_eq!(on[3].since_us, now);
    }

    /// A list head that is not the request's slot's, or has more entries than
    /// room, is not read.
    #[test]
    fn a_list_that_makes_no_sense_is_not_read() {
        let head = ListHead { id: 0x0301, capacity: 8, count: 2, entries: 0x1000 };
        let result = 0x0005_0301;
        assert_eq!(head.entry_bytes(result), Some(2 * ENTRY_SIZE));
        assert_eq!(head.entry_bytes(0x0005_0401), None);
        assert_eq!(ListHead { count: 9, ..head }.entry_bytes(result), None);
        assert_eq!(ListHead { capacity: u32::MAX, count: u32::MAX, ..head }.entry_bytes(result), None);
        assert_eq!(ListHead { entries: 0, ..head }.entry_bytes(result), None);
        assert_eq!(ListHead { entries: 0, count: 0, ..head }.entry_bytes(result), Some(0));
    }

    #[test]
    fn an_entry_is_matched_by_its_result_bytes() {
        let mut entry = [0u8; ENTRY_SIZE];
        entry[2..6].copy_from_slice(&0x0005_0301u32.to_le_bytes());
        assert!(entry_is(&entry, 0x0005_0301));
        assert!(!entry_is(&entry, 0x0006_0301));
        assert!(!entry_is(&entry[..4], 0x0005_0301));
    }

    #[test]
    fn tick_scratch_reuses_snapshot_buffers_after_warmup() {
        let request = Request { hash: 1, result: 2, at_us: 3, listed: false };
        let on = On {
            hash: 1,
            seen: Seen { top: true, listed: false },
            since_us: 3,
        };
        let mut scratch = TickScratch::default();
        let mut snapshot = Snapshot {
            on: Vec::new(),
            active: None,
            tops: Vec::new(),
            keymap_generation: None,
            esc_actions: Vec::new(),
            esc: None,
        };
        let fill = |scratch: &mut TickScratch| {
            scratch.requests.resize(4, request);
            scratch.entries.resize(256, 0);
            scratch.listed.resize(4, (request, true));
            scratch.tops.resize(8, 1);
            scratch.on.resize(8, on);
            scratch.hashes.resize(8, 1);
        };

        fill(&mut scratch);
        TickScratch::publish(&mut snapshot, &mut scratch.on, &mut scratch.tops);
        let capacity = (
            scratch.requests.capacity(),
            scratch.entries.capacity(),
            scratch.listed.capacity(),
            scratch.tops.capacity(),
            scratch.on.capacity(),
            scratch.hashes.capacity(),
        );

        scratch.begin();
        fill(&mut scratch);
        TickScratch::publish(&mut snapshot, &mut scratch.on, &mut scratch.tops);
        assert_eq!(
            capacity,
            (
                scratch.requests.capacity(),
                scratch.entries.capacity(),
                scratch.listed.capacity(),
                scratch.tops.capacity(),
                scratch.on.capacity(),
                scratch.hashes.capacity(),
            )
        );
    }

    const ON_TOP: u32 = 0xdb31_0406;
    const LISTED: u32 = 0x7e57_0001;
    const ASKED: u32 = 0x7e57_0002;
    const USER: u8 = 1;
    /// What the title gave back for `LISTED`.
    const LISTED_RESULT: u32 = u32::from_le_bytes([USER, 0, 7, 0]);

    /// An image with `ON_TOP` on top of slot 1 and the one request `LISTED`
    /// in slot 0's list, which points to `entry`.
    fn title_with(entry: &mut [u8; ENTRY_SIZE]) -> crate::testtitle::Title {
        unsafe extern "C" fn top(out: *mut u32, user: u32, slot: u32) {
            // SAFETY: the caller's own value.
            unsafe { out.write(if (user, slot) == (u32::from(USER), 1) { ON_TOP } else { 0 }) };
        }
        let title = crate::testtitle::Title::new();
        title.put(CONTEXT_SLOTS, 2u32);
        title.put(CONTEXT_USER, USER);
        title.put_function(CONTEXT_TOP, top as *const () as usize);
        entry[2..6].copy_from_slice(&LISTED_RESULT.to_le_bytes());
        title.put(CONTEXT_LISTS + 0x20, [1u32, 1]);
        title.put(CONTEXT_LISTS + 0x28, entry.as_ptr() as usize);
        title.put(CONTEXT_LISTS + 0x54, LISTED_RESULT as u16);
        title
    }

    /// A context the title asked for once stays on while it is in the
    /// title's list, whatever number of other requests came after it.
    #[test]
    fn a_listed_request_outlives_any_number_of_others() {
        let _lock = crate::testtitle::test_lock();
        let mut entry = [0u8; ENTRY_SIZE];
        let title = title_with(&mut entry);
        lock(&REQUESTS).clear();
        let tick = || {
            // SAFETY: the image above has everything that is read, and nobody
            // else has it.
            unsafe { tick_at(title.base, |read| Some(read())) };
        };
        note_request(LISTED, LISTED_RESULT);
        tick();
        for n in 0..2 * REQUESTS_MAX as u32 {
            note_request(ASKED + n, u32::from_le_bytes([USER, 1, n as u8, (n >> 8) as u8]));
        }
        tick();
        let on = active_contexts().is_some_and(|on| on.contains(&LISTED));
        let kept = lock(&REQUESTS).len();
        lock(&REQUESTS).clear();
        assert!(on);
        assert_eq!(kept, REQUESTS_MAX);
    }

    /// Frames with the same contexts on, one of them asked for again every
    /// frame, allocate nothing, for the update and for who asks what is on.
    #[test]
    fn an_unchanged_context_stack_allocates_nothing() {
        use crate::testtitle::{allocations, test_lock};
        let _lock = test_lock();
        let mut entry = [0u8; ENTRY_SIZE];
        let title = title_with(&mut entry);
        note_request(LISTED, LISTED_RESULT);
        let frame = || {
            note_request(ASKED, u32::from_le_bytes([USER, 1, 9, 0]));
            // SAFETY: the image above has everything that is read, and nobody
            // else has it.
            assert!(!unsafe { tick_at(title.base, |read| Some(read())) });
            assert_eq!(active_contexts().as_deref(), Some(&[ON_TOP, LISTED, ASKED][..]));
        };
        // Two frames: the buffers of the last frame and of this one.
        frame();
        frame();
        assert_eq!(allocations(|| (0..100).for_each(|_| frame())), 0);
        assert_eq!(
            lock(&SNAPSHOT).on.iter().map(|o| o.seen).collect::<Vec<_>>(),
            [Seen { top: true, listed: false }, Seen { top: false, listed: true }, Seen::default()]
        );
        lock(&REQUESTS).clear();
    }
}
