//! Which binding of an action the title reads, with the keyboard in use.
//!
//! An action can have several bindings: the pad's and ours. The title's
//! readers of a held press, a double press or a fired action ask for an
//! action's first binding (`0x50c420`), which collects all of them
//! (`0x3d3f80`) and keeps entry 0, the pad's. Those readers would then never
//! see a key. While the keyboard and mouse are in use, the entry the key
//! drives changes places with entry 0 of the title's temporary list; every
//! other caller, and every caller while a pad is in use, gets the title's
//! order.
//!
//! One of the readers is the title's test of an interaction option, made
//! each frame while the option is up. It is noted, so that Esc can go to an
//! option that is on Esc ([`option_on_esc`]).
//!
//! Addresses are offsets in build 1.0.2.1.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use larp_loader::HookSet;

use crate::memcheck;
use crate::nativekbm::{Image, Part, guarded, on};
use crate::triggerpressure::{ACTION_RECORDS, ACTION_RECORDS_COUNT, ActionRecords, RECORD_HASH, RECORD_SIZE};

/// An action's first binding: (manager, out `{counter, binding}`, `{u16 id,
/// u8 user}`).
const FIRST_BINDING: usize = 0x0050_c420;
const FIRST_BINDING_DISPLACED: usize = 5;
/// Up to and including the take of entry 0.
const FIRST_BINDING_CODE: [u8; 0x83] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xc0, 0x00, 0x00, 0x00, 0x48, 0x8d,
    0xb1, 0x68, 0x02, 0x00, 0x00, 0x49, 0x89, 0xce, 0x4c, 0x89, 0xc3, 0x48, 0x89, 0xd7, 0x48, 0x89,
    0xf1, 0xe8, 0xfa, 0x86, 0xaf, 0xff, 0x4c, 0x8d, 0x7c, 0x24, 0x40, 0x48, 0x8d, 0x54, 0x24, 0x2c,
    0x49, 0x81, 0xc6, 0xc0, 0x02, 0x00, 0x00, 0x4d, 0x89, 0x7f, 0xf8, 0x49, 0xc7, 0x47, 0xf0, 0x08,
    0x00, 0x00, 0x00, 0x4c, 0x89, 0xf1, 0x0f, 0xb7, 0x03, 0x66, 0x89, 0x02, 0x8a, 0x43, 0x02, 0x48,
    0x8d, 0x5c, 0x24, 0x30, 0x49, 0x89, 0xd8, 0x88, 0x42, 0x02, 0xc6, 0x42, 0x03, 0x00, 0xe8, 0xfd,
    0x7a, 0xec, 0xff, 0x8b, 0x43, 0x04, 0x48, 0x85, 0xc0, 0x74, 0x78, 0x48, 0x8b, 0x4c, 0x24, 0x38,
    0x48, 0x8b, 0x11, 0x48, 0x89, 0x17, 0x4c, 0x8b, 0x41, 0x08, 0x4c, 0x89, 0x47, 0x08, 0x4d, 0x85,
    0xc0, 0x74, 0x11,
];
/// Every binding of an action: (mapper, `{u16 id, u8 user}`, [`List`]).
const BINDINGS: usize = 0x003d_3f80;
const BINDINGS_DISPLACED: usize = 8;
const BINDINGS_CODE: [u8; 0x42] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48,
    0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30, 0x48, 0x8d, 0x79, 0x08, 0x48, 0x89, 0xcb, 0x4c, 0x89, 0xc6,
    0x49, 0x89, 0xd6, 0x48, 0x89, 0xf9, 0xe8, 0x95, 0x0b, 0xc3, 0xff, 0x45, 0x0f, 0xb7, 0x06, 0x45,
    0x8a, 0x4e, 0x02, 0x48, 0x8b, 0x4b, 0x48, 0x8a, 0x93, 0x85, 0x27, 0x00, 0x00, 0xe8, 0x0e, 0x7e,
    0xc4, 0x04,
];
/// Where the title's readers of a press go on after their call of
/// [`FIRST_BINDING`]. The first belongs to the test of an interaction option.
const READERS: [usize; 7] =
    [OPTION_TEST, 0x0089_f812, 0x0173_6fb2, 0x018a_8018, 0x018a_8053, 0x018a_8088, 0x056c_5ccf];
const OPTION_TEST: usize = 0x0050_c3eb;

/// Entries of a list looked at: an action has one or two bindings of the
/// title's and at most three of ours.
const MOST_ENTRIES: usize = 16;
/// Sources of one binding looked at.
const MOST_SOURCES: usize = 8;
const NO_SOURCE: u32 = 0xF000;
/// Sources from here on are the pad's or none; below lie keys and the mouse.
const FIRST_OTHER_SOURCE: u32 = 0x2000;
const KEY_ESCAPE: u32 = 0x1B;
/// No object of the title lies below.
const LOWEST_ADDRESS: usize = 0x1_0000;

/// The list the title collects into, on its stack: `{u32 room, u32 count,
/// entries}`.
type List = [u64; 2];
/// `{counter, binding}`.
type Entry = [u64; 2];
const ENTRY_BYTES: usize = size_of::<Entry>();

pub(crate) const PART: Part = Part { name: "first binding", plan, placed };

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_FIRST_BINDING: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_BINDINGS: AtomicUsize = AtomicUsize::new(0);

fn plan(_: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the first binding of an action", FIRST_BINDING, &FIRST_BINDING_CODE);
    set.expect("the bindings of an action", BINDINGS, &BINDINGS_CODE);
    for reader in READERS {
        set.expect("a reader of an action's binding", reader - CALL_BYTES, &call_before(reader));
    }
    set.within("the action records", ACTION_RECORDS_COUNT, ACTION_RECORDS + 8 - ACTION_RECORDS_COUNT);
    set.detour(
        "the bindings of an action",
        BINDINGS,
        &BINDINGS_CODE[..BINDINGS_DISPLACED],
        &[],
        bindings_hook as *const () as usize,
        &ORIGINAL_BINDINGS,
    );
    set.detour(
        "the first binding of an action",
        FIRST_BINDING,
        &FIRST_BINDING_CODE[..FIRST_BINDING_DISPLACED],
        &[],
        first_binding_entry as *const () as usize,
        &ORIGINAL_FIRST_BINDING,
    );
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
}

const CALL_BYTES: usize = 5;

/// The `call` of [`FIRST_BINDING`] that returns to `reader`.
fn call_before(reader: usize) -> [u8; CALL_BYTES] {
    let [a, b, c, d] = (FIRST_BINDING as u32).wrapping_sub(reader as u32).to_le_bytes();
    [0xE8, a, b, c, d]
}

/// What [`bindings_hook`] is to do for the [`FIRST_BINDING`] call around it.
#[derive(Clone, Copy)]
struct Asked {
    option_test: bool,
}

thread_local! {
    static ASKED: Cell<Option<Asked>> = const { Cell::new(None) };
}

type FirstBinding = unsafe extern "system" fn(usize, usize, usize) -> usize;
type Bindings = unsafe extern "system" fn(usize, usize, usize) -> usize;

/// In place of [`FIRST_BINDING`]: takes the return address, which names the
/// caller, into the fourth argument register, which the function does not use.
#[unsafe(naked)]
unsafe extern "system" fn first_binding_entry() {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {from}", from = sym first_binding_from)
}

/// # Safety
/// The title's call of [`FIRST_BINDING`], which returns to `caller`.
unsafe extern "system" fn first_binding_from(manager: usize, out: usize, action: usize, caller: usize) -> usize {
    let reader = caller.wrapping_sub(BASE.load(Ordering::Acquire));
    let asked = (on() && READERS.contains(&reader) && crate::nativeprompts::keyboard_in_use())
        .then_some(Asked { option_test: reader == OPTION_TEST });
    let before = ASKED.replace(asked);
    // SAFETY: the detour stored the copy before the hook could run; the
    // title's own arguments.
    let given = unsafe {
        std::mem::transmute::<usize, FirstBinding>(ORIGINAL_FIRST_BINDING.load(Ordering::Acquire))(manager, out, action)
    };
    ASKED.set(before);
    given
}

/// In place of [`BINDINGS`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn bindings_hook(mapper: usize, action: usize, list: usize) -> usize {
    // Taken first: only the outermost collection is the one asked for.
    let asked = ASKED.take();
    // SAFETY: as in `first_binding_from`.
    let given = unsafe {
        std::mem::transmute::<usize, Bindings>(ORIGINAL_BINDINGS.load(Ordering::Acquire))(mapper, action, list)
    };
    let Some(asked) = asked else { return given };
    guarded(|| {
        // SAFETY: the list the title's `FIRST_BINDING` keeps on this
        // thread's stack until it returns, just filled; nobody else uses it.
        let on_esc = unsafe { key_binding_first(list) };
        if asked.option_test {
            // SAFETY: the caller's action, alive for its call.
            if let Some(hash) = unsafe { action_hash(BASE.load(Ordering::Acquire), action) } {
                OPTIONS.note(hash, on_esc, larp_gpu::frame::current());
            }
        }
    });
    given
}

/// The hash of the action `{u16 id, u8 user}` at `action`.
///
/// # Safety
/// `action` lies in memory of the running call, and `base` is the image's.
unsafe fn action_hash(base: usize, action: usize) -> Option<u32> {
    // SAFETY: the caller's memory and the title's table, which it keeps for
    // the whole run; both read through guarded copies.
    unsafe {
        let id = memcheck::read::<u16>(action).filter(|&id| id != 0)?;
        let records = ActionRecords::now(base).filter(|records| usize::from(id) < records.count)?;
        memcheck::read::<u32>(records.at + usize::from(id) * RECORD_SIZE + RECORD_HASH).filter(|&hash| hash != 0)
    }
}

/// A binding as far as the choice needs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Binding {
    live: bool,
    /// Where its press stands: 4 ready, 5 and 6 held, 7 done.
    state: u32,
    fired: bool,
    /// It reads a key or the mouse.
    by_key: bool,
    on_esc: bool,
}

impl Binding {
    fn pressed(&self) -> bool {
        self.fired || (5..=7).contains(&self.state)
    }

    fn active(&self) -> bool {
        self.fired || (4..=7).contains(&self.state)
    }

    /// The binding at `at`; `None` when it cannot be read.
    ///
    /// # Safety
    /// `at` is a binding of a list the title holds counters on.
    unsafe fn read(at: usize) -> Option<Self> {
        const WALKED: usize = 0x08;
        const SOURCES: usize = 0x10;
        const STATE: usize = 0x1C;
        const FIRED: usize = 0x40;
        const LIVE: usize = 0x41;
        const SOURCE_BYTES: usize = 12;
        const HIDDEN: u32 = 4;
        if at < LOWEST_ADDRESS {
            return None;
        }
        // SAFETY: the binding and what it owns, alive by contract, read
        // through guarded copies.
        unsafe {
            let sources = memcheck::read::<usize>(at + SOURCES)?;
            let mut binding = Self {
                live: memcheck::read::<u8>(at + LIVE)? == 1 && memcheck::read::<usize>(at + WALKED)? != 0,
                state: memcheck::read::<u32>(at + STATE)?,
                fired: memcheck::read::<u8>(at + FIRED)? != 0,
                ..Self::default()
            };
            if sources < LOWEST_ADDRESS {
                binding.live = false;
                return Some(binding);
            }
            let count = memcheck::read::<u32>(sources + 4)? as usize;
            let items = memcheck::read::<usize>(sources + 8)?;
            if count == 0 || items < LOWEST_ADDRESS {
                binding.live = false;
                return Some(binding);
            }
            for item in 0..count.min(MOST_SOURCES) {
                let [first, second, flags] = memcheck::read::<[u32; 3]>(items + item * SOURCE_BYTES)?;
                let both = if flags & HIDDEN == 0 { [first, second] } else { [NO_SOURCE; 2] };
                binding.by_key |= both.iter().any(|&source| source != 0 && source < FIRST_OTHER_SOURCE);
                binding.on_esc |= both.contains(&KEY_ESCAPE);
            }
            Some(binding)
        }
    }
}

/// The entry a reader of a press is to get, `None` for the title's. A press
/// under way goes before a binding that is only ready: a key at rest would
/// otherwise hide the other key of the action.
fn choose(bindings: &[Option<Binding>]) -> Option<usize> {
    let rules: [fn(&Binding) -> bool; 5] = [
        |b| b.pressed() && b.by_key,
        Binding::pressed,
        |b| b.active() && b.by_key,
        Binding::active,
        |b| b.live && b.by_key,
    ];
    rules.iter().find_map(|rule| bindings.iter().position(|b| b.as_ref().is_some_and(rule)))
}

/// Puts the binding [`choose`] picks in entry 0 of the list and says whether
/// a live binding of the list is on Esc.
///
/// # Safety
/// `list` is a [`List`] of the title's that no other thread uses, filled.
unsafe fn key_binding_first(list: usize) -> bool {
    // SAFETY: the list and its entries by contract, through guarded copies.
    unsafe {
        let Some([sizes, entries]) = memcheck::read::<List>(list) else { return false };
        let (room, count) = (sizes as u32, (sizes >> 32) as u32);
        let entries = entries as usize;
        if count == 0 || count > room || entries < LOWEST_ADDRESS {
            return false;
        }
        let mut bindings = [None; MOST_ENTRIES];
        for (at, binding) in bindings.iter_mut().enumerate().take(count as usize) {
            *binding = memcheck::read::<Entry>(entries + at * ENTRY_BYTES)
                .and_then(|[_, binding]| Binding::read(binding as usize));
        }
        if let Some(at) = choose(&bindings).filter(|&at| at > 0) {
            swap_with_first(entries, entries + at * ENTRY_BYTES);
        }
        bindings.iter().flatten().any(|b| b.live && b.on_esc)
    }
}

/// Swaps two entries. Each entry holds a counter the title gives back later,
/// so the list has every entry exactly once afterwards, whatever fails.
///
/// # Safety
/// Two entries of a list only this thread uses.
unsafe fn swap_with_first(first: usize, other: usize) {
    // SAFETY: the two entries; each value written is one the title wrote.
    unsafe {
        let (Some(a), Some(b)) = (memcheck::read::<Entry>(first), memcheck::read::<Entry>(other)) else { return };
        if memcheck::write(other, a) && !memcheck::write(first, b) {
            memcheck::write(other, b);
        }
    }
}

/// An option tested this many frames ago is still up.
const OPTION_FRAMES: u32 = 3;
/// Options remembered; a screen shows a handful.
const MOST_OPTIONS: usize = 32;

/// The interaction options the title tested: the action's hash above the
/// number of the frame, 0 for none. The title tests them on one thread, any
/// thread asks.
struct Options {
    tested: [AtomicU64; MOST_OPTIONS],
    on_esc: AtomicU64,
}

static OPTIONS: Options = Options { tested: [const { AtomicU64::new(0) }; MOST_OPTIONS], on_esc: AtomicU64::new(0) };

fn noted(action: u32, frame: u64) -> u64 {
    u64::from(action) << 32 | u64::from(frame as u32)
}

/// Frames since `entry` was noted, over the counter's wrap.
fn age(entry: u64, frame: u64) -> u32 {
    (frame as u32).wrapping_sub(entry as u32)
}

impl Options {
    fn note(&self, action: u32, on_esc: bool, frame: u64) {
        let entry = noted(action, frame);
        if on_esc {
            self.on_esc.store(entry, Ordering::Relaxed);
        }
        let seen = self.tested.each_ref().map(|slot| slot.load(Ordering::Relaxed));
        let slot = seen
            .iter()
            .position(|&old| (old >> 32) as u32 == action)
            .or_else(|| seen.iter().position(|&old| old == 0))
            .or_else(|| (0..MOST_OPTIONS).max_by_key(|&at| age(seen[at], frame)));
        if let Some(slot) = slot {
            self.tested[slot].store(entry, Ordering::Relaxed);
        }
    }

    fn tested_within(&self, action: u32, frames: u64, frame: u64) -> bool {
        self.tested.iter().any(|slot| {
            let entry = slot.load(Ordering::Relaxed);
            entry != 0 && (entry >> 32) as u32 == action && u64::from(age(entry, frame)) <= frames
        })
    }

    fn on_esc(&self, frame: u64) -> Option<u32> {
        let entry = self.on_esc.load(Ordering::Relaxed);
        (entry != 0 && age(entry, frame) <= OPTION_FRAMES).then_some((entry >> 32) as u32)
    }
}

/// The action of an interaction option that is up and on Esc.
pub(crate) fn option_on_esc() -> Option<u32> {
    OPTIONS.on_esc(larp_gpu::frame::current())
}

/// The title tested an interaction option of `action` in the last `frames`
/// frames. Only known while the keyboard is in use.
pub(crate) fn option_tested_within(action: u32, frames: u64) -> bool {
    OPTIONS.tested_within(action, frames, larp_gpu::frame::current())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: u32 = 0x3002;
    const KEY_E: u32 = 0x45;

    const READY: u32 = 4;
    const HELD: u32 = 5;

    fn binding(state: u32, by_key: bool) -> Option<Binding> {
        Some(Binding { live: true, state, by_key, ..Binding::default() })
    }

    #[test]
    fn a_reader_gets_the_binding_being_pressed_then_the_keys() {
        assert_eq!(choose(&[binding(0, false), binding(0, true)]), Some(1), "at rest the key's");
        assert_eq!(choose(&[binding(0, false), binding(READY, true), binding(HELD, true)]), Some(2));
        assert_eq!(choose(&[binding(HELD, false), binding(READY, true)]), Some(0), "the pad's own press");
        assert_eq!(choose(&[binding(HELD, false), binding(HELD, true)]), Some(1));
        let fired = Some(Binding { fired: true, ..binding(0, true).unwrap() });
        assert_eq!(choose(&[binding(READY, false), fired]), Some(1));
    }

    #[test]
    fn the_titles_order_stays_without_a_binding_a_key_drives() {
        let dead = Some(Binding { live: false, ..binding(0, true).unwrap() });
        assert_eq!(choose(&[binding(0, false), dead, None]), None);
        assert_eq!(choose(&[]), None);
    }

    /// A list as the title builds it, with the bindings it points to.
    struct Fake {
        list: Box<List>,
        entries: Vec<Entry>,
        _bindings: Vec<Box<[u64; 9]>>,
        _heads: Vec<Box<[u64; 2]>>,
        _items: Vec<Box<[u32; 3]>>,
    }

    impl Fake {
        fn new(sources: &[(u32, u32)]) -> Self {
            let mut fake =
                Self { list: Box::new([0; 2]), entries: vec![], _bindings: vec![], _heads: vec![], _items: vec![] };
            for (at, &(source, state)) in (1..).zip(sources) {
                let item = Box::new([source, NO_SOURCE, 0]);
                let head = Box::new([1 << 32, item.as_ptr() as u64]);
                let mut binding = Box::new([0; 9]);
                binding[1] = 1;
                binding[2] = head.as_ptr() as u64;
                binding[3] = u64::from(state) << 32;
                binding[8] = 1 << 8;
                fake.entries.push([at, binding.as_ptr() as u64]);
                fake._items.push(item);
                fake._heads.push(head);
                fake._bindings.push(binding);
            }
            let count = sources.len() as u64;
            *fake.list = [count << 32 | count, fake.entries.as_ptr() as u64];
            fake
        }

        fn run(&mut self) -> (Vec<u64>, bool) {
            self.list[1] = self.entries.as_mut_ptr() as u64;
            // SAFETY: a list of this test, whose entries it owns.
            let on_esc = unsafe { key_binding_first(self.list.as_ptr() as usize) };
            // SAFETY: the entries were written through a raw pointer; read
            // them back the same way.
            let counters = (0..self.entries.len())
                .map(|at| unsafe { self.entries.as_ptr().add(at).read_volatile() }[0])
                .collect();
            (counters, on_esc)
        }
    }

    #[test]
    fn the_keys_entry_changes_places_with_the_first() {
        assert_eq!(Fake::new(&[(PAD, 0), (PAD, 0), (KEY_E, 0)]).run(), (vec![3, 2, 1], false));
        assert_eq!(Fake::new(&[(PAD, 0), (PAD, 0)]).run(), (vec![1, 2], false));
        assert_eq!(Fake::new(&[(KEY_E, 0), (PAD, 0)]).run(), (vec![1, 2], false));
        assert_eq!(Fake::new(&[(PAD, 0), (KEY_ESCAPE, 0)]).run(), (vec![2, 1], true));
    }

    /// Hooks that could not be taken out again run with the mode off: the
    /// title's order stays.
    #[test]
    fn with_the_mode_off_the_title_picks_the_binding() {
        unsafe extern "system" fn title(a: usize, b: usize, c: usize) -> usize {
            // Seen by the collection inside the call: nothing is asked for.
            assert!(ASKED.get().is_none());
            a + 2 * b + 3 * c
        }
        assert!(!on(), "no test turns the mode on");
        ORIGINAL_FIRST_BINDING.store(title as *const () as usize, Ordering::Release);
        ORIGINAL_BINDINGS.store(title as *const () as usize, Ordering::Release);
        // SAFETY: the originals are `title`, which takes any numbers; the
        // last argument is the return address of a reader, the image at 0.
        unsafe {
            assert_eq!(first_binding_from(1, 10, 100, OPTION_TEST), 321);
            assert_eq!(bindings_hook(1, 10, 100), 321);
        }
    }

    #[test]
    fn a_list_that_cannot_be_one_is_left_alone() {
        let mut fake = Fake::new(&[(PAD, 0), (KEY_E, 0)]);
        fake.list[0] = 2 << 32 | 1;
        assert_eq!(fake.run(), (vec![1, 2], false), "more entries than room");
        // SAFETY: addresses nothing is mapped at, which the guarded copy refuses.
        assert!(!unsafe { key_binding_first(8) });
        let mut broken = Fake::new(&[(PAD, 0), (KEY_E, 0)]);
        broken.entries[1][1] = 0x10;
        assert_eq!(broken.run(), (vec![1, 2], false), "a binding that is no address");
    }

    #[test]
    fn an_option_is_up_for_a_few_frames_after_its_test() {
        let options = Options { tested: [const { AtomicU64::new(0) }; MOST_OPTIONS], on_esc: AtomicU64::new(0) };
        assert_eq!(options.on_esc(0), None);
        options.note(0xAAAA_0001, true, 100);
        options.note(0xAAAA_0002, false, 101);
        assert_eq!(options.on_esc(103), Some(0xAAAA_0001));
        assert_eq!(options.on_esc(104), None);
        assert!(options.tested_within(0xAAAA_0002, 2, 103));
        assert!(!options.tested_within(0xAAAA_0002, 2, 104));
        assert!(!options.tested_within(0xAAAA_0003, 2, 101));
    }

    #[test]
    fn a_new_option_takes_the_place_of_the_oldest() {
        let options = Options { tested: [const { AtomicU64::new(0) }; MOST_OPTIONS], on_esc: AtomicU64::new(0) };
        for n in 0..=MOST_OPTIONS as u32 {
            options.note(n + 1, false, 10 + u64::from(n));
        }
        let now = 10 + MOST_OPTIONS as u64;
        assert!(!options.tested_within(1, 1000, now));
        assert!((2..=MOST_OPTIONS as u32 + 1).all(|n| options.tested_within(n, 1000, now)));
    }

    #[test]
    fn each_reader_is_named_by_the_call_before_it() {
        // 0x50c3e6: call 0x50c420.
        assert_eq!(call_before(OPTION_TEST), [0xE8, 0x35, 0, 0, 0]);
        // 0x89f80d: call back to 0x50c420.
        assert_eq!(call_before(0x0089_f812), [0xE8, 0x0E, 0xCC, 0xC6, 0xFF]);
    }
}
