//! Tells the native mode which action's prompt the title is building.
//!
//! A key can do one action while its prompt is on screen and another
//! without it, and the key page names a command in the footer. Both need
//! the action of a prompt as the title builds it, with the prompt's text and
//! owner. A module that wants to know hands over a [`Watcher`].
//!
//! A prompt keeps the ids of its actions. Three functions of the title build
//! its text, and each asks one function for the hash of each action
//! ([`ACTION`]). The builders' hooks only note, per thread, what is being
//! built; that function's hook tells the watchers.
//!
//! Addresses are offsets in build 1.0.2.1.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_loader::HookSet;

use crate::memcheck;
use crate::nativekbm::{Image, Part, guarded, on};

/// Builds a prompt's text: (prompt, ...).
const TEXT: usize = 0x00bb_75b0;
const TEXT_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x88,
    0x00, 0x00, 0x00, 0x8a, 0x41, 0x30, 0x49, 0x89, 0xd6, 0x4c, 0x8d, 0x3d, 0xeb, 0x5b, 0xbd, 0x05,
];
/// Fills the prompt of something in the world: (owner, prompt, ...).
const WORLD: usize = 0x0047_e480;
const WORLD_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
    0x31, 0xc0, 0x80, 0xb9, 0x7c, 0x0c, 0x00, 0x00, 0x00, 0x48, 0x89, 0xce, 0x48, 0x89, 0xd7, 0x44,
];
/// Fills the prompt of a widget: (owner, prompt, ...).
const WIDGET: usize = 0x00b1_ea80;
const WIDGET_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78,
    0x48, 0x89, 0xd7, 0x48, 0x89, 0xce, 0x8b, 0x52, 0x68, 0x8b, 0x86, 0xdc, 0x02, 0x00, 0x00, 0x85,
];
/// `push r15; push r14; push r13`, the start of the three.
const BUILDER_DISPLACED: usize = 6;
/// The hash of an action: (records, user, out `u32`, id, user of the id).
const ACTION: usize = 0x00bb_77e0;
const ACTION_DISPLACED: usize = 5;
const ACTION_CODE: [u8; 0x2f] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x44, 0x89, 0xc8, 0x44, 0x8a, 0x4c, 0x24, 0x50, 0x4c, 0x89, 0xc6,
    0x41, 0x89, 0xc0, 0xe8, 0xd8, 0x45, 0x46, 0x04, 0x48, 0x85, 0xc0, 0x74, 0x08, 0x8b, 0x80, 0x28,
    0x01, 0x00, 0x00, 0xeb, 0x02, 0x31, 0xc0, 0x89, 0x06, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3,
];

/// In a prompt: its first text, its actions `{u16 id, u8 user, u8}` and how
/// many there are.
const PROMPT_TEXT: usize = 0x38;
const PROMPT_ACTIONS: usize = 0x6c;
const PROMPT_ACTION_COUNT: usize = 0x84;
/// The most of a text that is read.
const MOST_TEXT: usize = 256;
/// No object of the title lies below.
const LOWEST_ADDRESS: usize = 0x1_0000;

/// A prompt being built, at the moment the title asks for one of its actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Built {
    /// The hash of the action asked for.
    pub action: u32,
    /// The prompt's first text, in the player's language, with its tags.
    /// Empty with a `world`: the title asks for the action first.
    pub text: String,
    /// The widget the prompt belongs to, 0 for none.
    pub widget: usize,
    /// The world prompt it belongs to, 0 for none or not known. The title
    /// asks once for the first action of a world prompt while it fills it;
    /// each time it builds the prompt's text it asks again, without `world`.
    pub world: usize,
    /// The hashes of the prompt's actions in its order, when it has one or
    /// two and this action is one of them.
    pub actions: Vec<u32>,
}

/// A module that follows prompts. Its functions run on the title's threads
/// inside the build of a prompt: no lock they take may be held by a thread
/// that waits for the title.
#[derive(Clone, Copy)]
pub(crate) struct Watcher {
    /// Whether an action matters; asked for each action of each prompt.
    pub wants: fn(u32) -> bool,
    /// A prompt with a wanted action is being built.
    pub seen: fn(&Built),
    /// The action whose icon the prompt shows in place of its own.
    pub shown_instead: fn(&Built) -> Option<u32>,
}

/// The modules that follow prompts: the key routes, the key page, and carry-on-R.
static WATCHERS: [OnceLock<Watcher>; 3] = [const { OnceLock::new() }; 3];

/// Adds a watcher; `false` when there is no room for another.
pub(crate) fn watch(watcher: Watcher) -> bool {
    WATCHERS.iter().any(|slot| slot.set(watcher).is_ok())
}

fn watchers() -> impl Iterator<Item = &'static Watcher> {
    WATCHERS.iter().filter_map(OnceLock::get)
}

pub(crate) const PART: Part = Part { name: "prompt watch", plan, placed };

static ORIGINAL_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WORLD: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WIDGET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_ACTION: AtomicUsize = AtomicUsize::new(0);

fn plan(_: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the text of a prompt", TEXT, &TEXT_CODE);
    set.expect("the prompt of the world", WORLD, &WORLD_CODE);
    set.expect("the prompt of a widget", WIDGET, &WIDGET_CODE);
    set.expect("the action of a prompt", ACTION, &ACTION_CODE);
    for (what, at, code, hook, original) in [
        ("the text of a prompt", TEXT, &TEXT_CODE, text_hook as *const () as usize, &ORIGINAL_TEXT),
        ("the prompt of the world", WORLD, &WORLD_CODE, world_hook as *const () as usize, &ORIGINAL_WORLD),
        ("the prompt of a widget", WIDGET, &WIDGET_CODE, widget_hook as *const () as usize, &ORIGINAL_WIDGET),
    ] {
        set.detour(what, at, &code[..BUILDER_DISPLACED], &[], hook, original);
    }
    set.detour(
        "the action of a prompt",
        ACTION,
        &ACTION_CODE[..ACTION_DISPLACED],
        &[],
        action_hook as *const () as usize,
        &ORIGINAL_ACTION,
    );
    Ok(())
}

fn placed(_: &Image) {}

/// What this thread builds, 0 for nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Building {
    prompt: usize,
    widget: usize,
    world: usize,
}

thread_local! {
    static BUILDING: Cell<Building> = const { Cell::new(Building { prompt: 0, widget: 0, world: 0 }) };
}

type Builder = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
type Action = unsafe extern "system" fn(usize, usize, *mut u32, u32, usize);

/// Runs a builder of the title with `building` noted for this thread.
///
/// # Safety
/// `original` holds the copy of a builder its hook was called in place of,
/// with these arguments.
unsafe fn build(original: &AtomicUsize, building: Building, [a, b, c, d]: [usize; 4]) -> usize {
    let outer = BUILDING.replace(building);
    // SAFETY: the detour stored the copy before the hook could run; the
    // title's own arguments, by contract.
    let given = unsafe { std::mem::transmute::<usize, Builder>(original.load(Ordering::Acquire))(a, b, c, d) };
    BUILDING.set(outer);
    given
}

/// In place of [`TEXT`], also called by the two others, whose owner stays.
///
/// # Safety
/// The title's call.
unsafe extern "system" fn text_hook(prompt: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the title's call of the function hooked.
    unsafe { build(&ORIGINAL_TEXT, Building { prompt, ..BUILDING.get() }, [prompt, b, c, d]) }
}

/// In place of [`WORLD`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn world_hook(world: usize, prompt: usize, c: usize, d: usize) -> usize {
    let _carry = crate::carryprobe::world_scope(world);
    // SAFETY: the title's call of the function hooked.
    unsafe { build(&ORIGINAL_WORLD, Building { prompt, widget: 0, world }, [world, prompt, c, d]) }
}

/// In place of [`WIDGET`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn widget_hook(widget: usize, prompt: usize, c: usize, d: usize) -> usize {
    // SAFETY: the title's call of the function hooked.
    unsafe { build(&ORIGINAL_WIDGET, Building { prompt, widget, world: 0 }, [widget, prompt, c, d]) }
}

/// In place of [`ACTION`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn action_hook(records: usize, user: usize, out: *mut u32, id: u32, id_user: usize) {
    // SAFETY: as in `build`.
    let original = unsafe { std::mem::transmute::<usize, Action>(ORIGINAL_ACTION.load(Ordering::Acquire)) };
    // SAFETY: the title's own arguments.
    unsafe { original(records, user, out, id, id_user) };
    let building = BUILDING.get();
    if !on() || out.is_null() || building.prompt < LOWEST_ADDRESS {
        return;
    }
    // SAFETY: the caller's word, just written.
    let action = unsafe { out.read_unaligned() };
    if action == 0 {
        return;
    }
    let hash_of = |[id, user_of_id]: [u16; 2]| {
        let mut hash = 0;
        // SAFETY: the title's function for another action of the same
        // prompt, with the records and user of its own call.
        unsafe { original(records, user, &raw mut hash, u32::from(id), usize::from(user_of_id)) };
        hash
    };
    guarded(|| {
        if !watchers().any(|w| (w.wants)(action)) {
            return;
        }
        // SAFETY: the prompt this thread's builder is filling.
        let built = unsafe { built(building, action, [id as u16, u16::from(id_user as u8)], hash_of) };
        if let Some(shown) = tell(watchers(), &built) {
            // SAFETY: the caller's word, as above.
            unsafe { out.write_unaligned(shown) };
        }
    });
}

/// Tells the watchers that want the action; the first answer to
/// [`Watcher::shown_instead`] counts.
fn tell<'a>(watchers: impl Iterator<Item = &'a Watcher>, built: &Built) -> Option<u32> {
    let mut shown = None;
    for watcher in watchers.filter(|w| (w.wants)(built.action)) {
        (watcher.seen)(built);
        shown = shown.or_else(|| (watcher.shown_instead)(built));
    }
    shown
}

/// What the watchers get to know of the prompt.
///
/// # Safety
/// `building.prompt` is a live prompt this thread builds.
unsafe fn built(building: Building, action: u32, asked: [u16; 2], hash_of: impl Fn([u16; 2]) -> u32) -> Built {
    // SAFETY: the prompt's own fields, read through guarded copies.
    let ids = unsafe { action_ids(building.prompt) };
    let actions = if ids.contains(&asked) { ids.into_iter().map(hash_of).collect() } else { Vec::new() };
    Built {
        action,
        // SAFETY: as above.
        text: unsafe { text(building.prompt + PROMPT_TEXT) },
        widget: building.widget,
        world: building.world,
        actions,
    }
}

/// The id and user of the prompt's actions, when it has one or two.
///
/// # Safety
/// As [`built`].
unsafe fn action_ids(prompt: usize) -> Vec<[u16; 2]> {
    // SAFETY: the prompt's own fields, by contract.
    let count = unsafe { memcheck::read::<u32>(prompt + PROMPT_ACTION_COUNT) }.unwrap_or(0) as usize;
    if !(1..=2).contains(&count) {
        return Vec::new();
    }
    (0..count)
        .filter_map(|at| {
            // SAFETY: as above.
            let [a, b, user, _] = unsafe { memcheck::read::<[u8; 4]>(prompt + PROMPT_ACTIONS + at * 4) }?;
            Some([u16::from_le_bytes([a, b]), u16::from(user)])
        })
        .collect()
}

/// A string of the title: 16 bytes, which hold the text itself when the top
/// bit of the last one is set and else begin with a pointer to it.
///
/// # Safety
/// `at` is a string of a live object of the title's.
unsafe fn text(at: usize) -> String {
    const PIECE: usize = 16;
    // SAFETY: the string and the text it owns, by contract, through guarded
    // copies: a piece at a time, for the text can end just before a page
    // that is not there.
    let bytes = unsafe {
        let Some(string) = memcheck::read::<[u8; PIECE]>(at) else { return String::new() };
        if string[PIECE - 1] & 0x80 != 0 {
            string[..PIECE - 1].to_vec()
        } else {
            let [a, b, c, d, e, f, g, h, ..] = string;
            let start = usize::from_le_bytes([a, b, c, d, e, f, g, h]);
            let mut bytes = Vec::new();
            while start >= LOWEST_ADDRESS && bytes.len() < MOST_TEXT && !bytes.contains(&0) {
                let next = start.saturating_add(bytes.len());
                // Up to the next multiple of the piece, so none crosses a page.
                let len = PIECE - next % PIECE;
                let mut piece = [0; PIECE];
                if !memcheck::read_bytes(next, &mut piece[..len]) {
                    break;
                }
                bytes.extend_from_slice(&piece[..len]);
            }
            bytes
        }
    };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(inline: &[u8]) -> [u8; 16] {
        let mut string = [0; 16];
        string[..inline.len()].copy_from_slice(inline);
        string[15] = 0x80;
        string
    }

    fn read(string: &[u8; 16]) -> String {
        // SAFETY: a string of this test, whose text lives as long.
        unsafe { text(string.as_ptr() as usize) }
    }

    #[test]
    fn a_text_is_read_in_place_or_where_it_points() {
        assert_eq!(read(&string(b"IB_DELETE")), "IB_DELETE");
        assert_eq!(read(&string("Öffnen\n".as_bytes())), "Öffnen");
        let long = b"~INPUTHC_0x12345678~ a text longer than the string itself\0after";
        let mut pointer = [0; 16];
        pointer[..8].copy_from_slice(&(long.as_ptr() as u64).to_le_bytes());
        assert_eq!(read(&pointer), "~INPUTHC_0x12345678~ a text longer than the string itself");
        assert_eq!(read(&[0; 16]), "", "no text yet");
    }

    fn prompt(actions: &[(u16, u8)]) -> Vec<u8> {
        let mut prompt = vec![0; 0x90];
        prompt[PROMPT_TEXT..PROMPT_TEXT + 16].copy_from_slice(&string(b"Open"));
        for (at, &(id, user)) in actions.iter().enumerate() {
            let at = PROMPT_ACTIONS + at * 4;
            prompt[at..at + 2].copy_from_slice(&id.to_le_bytes());
            prompt[at + 2] = user;
        }
        prompt[PROMPT_ACTION_COUNT] = actions.len() as u8;
        prompt
    }

    fn built_of(prompt: &[u8], asked: [u16; 2]) -> Built {
        let building = Building { prompt: prompt.as_ptr() as usize, widget: 7, world: 0 };
        // SAFETY: a prompt of this test.
        unsafe { built(building, 0x99, asked, |[id, user]| u32::from(id) * 10 + u32::from(user)) }
    }

    #[test]
    fn a_prompt_is_told_with_its_actions_and_owner() {
        let two = prompt(&[(300, 3), (301, 3)]);
        let built = built_of(&two, [301, 3]);
        assert_eq!(
            built,
            Built { action: 0x99, text: "Open".into(), widget: 7, world: 0, actions: vec![3003, 3013] }
        );
        assert_eq!(built_of(&prompt(&[(300, 3)]), [300, 3]).actions, [3003]);
    }

    #[test]
    fn a_world_prompt_is_told_before_it_has_a_text() {
        let mut filling = prompt(&[(300, 3)]);
        filling[PROMPT_TEXT..PROMPT_TEXT + 16].fill(0);
        let building = Building { prompt: filling.as_ptr() as usize, widget: 0, world: 9 };
        // SAFETY: a prompt of this test.
        let built = unsafe { built(building, 0x99, [300, 3], |[id, _]| u32::from(id)) };
        assert_eq!(built, Built { action: 0x99, text: String::new(), widget: 0, world: 9, actions: vec![300] });
    }

    #[test]
    fn an_action_asked_for_inside_a_build_but_not_of_the_prompt_says_so() {
        let one = prompt(&[(300, 3)]);
        assert!(built_of(&one, [299, 3]).actions.is_empty());
        assert!(built_of(&one, [300, 2]).actions.is_empty(), "another user's");
        assert!(built_of(&prompt(&[(1, 3), (2, 3), (3, 3)]), [1, 3]).actions.is_empty(), "a longer prompt");
    }

    /// Hooks that could not be taken out again run with the mode off: they do
    /// nothing but the title's part.
    #[test]
    fn with_the_mode_off_the_title_builds_its_prompts() {
        unsafe extern "system" fn title_build(a: usize, b: usize, c: usize, d: usize) -> usize {
            a + 2 * b + 3 * c + 4 * d
        }
        unsafe extern "system" fn title_action(records: usize, user: usize, out: *mut u32, id: u32, id_user: usize) {
            // SAFETY: the word of the test below.
            unsafe { out.write(records as u32 + user as u32 + id + id_user as u32) };
        }
        assert!(!on(), "no test turns the mode on");
        for original in [&ORIGINAL_TEXT, &ORIGINAL_WORLD, &ORIGINAL_WIDGET] {
            original.store(title_build as *const () as usize, Ordering::Release);
        }
        ORIGINAL_ACTION.store(title_action as *const () as usize, Ordering::Release);
        for hook in [text_hook as Builder, world_hook, widget_hook] {
            // SAFETY: the original is `title_build`, which takes any numbers.
            assert_eq!(unsafe { hook(1, 10, 100, 1000) }, 4321);
            assert_eq!(BUILDING.get(), Building::default());
        }
        let shows_another = Watcher { wants: |action| action == 4321, seen: |_| {}, shown_instead: |_| Some(1) };
        assert!(watch(shows_another), "room for a watcher");
        let mut hash = 0;
        let open = prompt(&[(300, 160)]);
        BUILDING.set(Building { prompt: open.as_ptr() as usize, widget: 0, world: 0 });
        // SAFETY: the original is `title_action`, which writes the word.
        unsafe { action_hook(1, 20, &raw mut hash, 300, 4000) };
        BUILDING.set(Building::default());
        assert_eq!(hash, 4321);
    }

    #[test]
    fn only_a_watcher_that_wants_the_action_is_told() {
        thread_local! {
            static SEEN: Cell<u32> = const { Cell::new(0) };
        }
        let wants_1 = Watcher {
            wants: |action| action == 1,
            seen: |_| SEEN.set(SEEN.get() + 1),
            shown_instead: |_| Some(11),
        };
        let wants_all = Watcher { wants: |_| true, seen: |_| SEEN.set(SEEN.get() + 10), shown_instead: |_| None };
        let built = |action| Built { action, text: String::new(), widget: 0, world: 0, actions: vec![] };
        assert_eq!(tell([&wants_all, &wants_1].into_iter(), &built(1)), Some(11));
        assert_eq!(SEEN.get(), 11);
        assert_eq!(tell([&wants_all, &wants_1].into_iter(), &built(2)), None);
        assert_eq!(SEEN.get(), 21);
    }
}
