//! Carry/loot split for `0xF2BB78BB` (`ACTION_INTERACT`, build 1.0.2.1 RVAs).
//!
//! The title has one action for "loot" and "carry", which the key table puts on E.
//! The world prompt whose label is "扛起" or "Carry" goes to the key the player has for
//! `INPUT_PICKUP_CARRIABLE` (R by default) and shows that key; everything else of the
//! action stays where the key table has it.
//!
//! While such a prompt is on screen, a press of the carry key is the prompt's alone. A key
//! that went down before the prompt came up stays the title's until it is let go, and one
//! held on after its prompt is gone is no press for the next prompt. "On screen" is the
//! title's own word: it stamps a shown world prompt with its frame count
//! ([`Worlds::update`]). Without a stamp that moves, the key does what it always does, so
//! reload can be pressed whatever the prompt's text says.
//!
//! In every language but these two the label is not known, and with a pad in use the pad
//! decides: both leave the title as it is.
//!
//! Controlled by `LARP_CARRY_ON_R` (follows native KBM when unset; `0` disables).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use larp_loader::HookSet;

use crate::keymap;
use crate::namehash::joaat;
use crate::nativekbm::{Image, Part, guarded, on};
use crate::promptwatch::{self, Built, Watcher};
use crate::triggerpressure::{
    ACTION_RECORDS, ACTION_RECORDS_COUNT, ActionRecords, RECORD_HASH, RECORD_SIZE, RECORD_VALUES,
};

const TARGET_HASH: u32 = 0xf2bb_78bb;
/// The action of the key table whose keys pick somebody or something up.
const CARRY_ACTION: u32 = joaat("INPUT_PICKUP_CARRIABLE");
/// Display-only hash the carry prompt's text gets in place of [`TARGET_HASH`]
/// (`promptwatch::Watcher::shown_instead`). The prompts' key table has a row for it
/// ([`prompt_keys`]); the title's own resolver is asked for [`TARGET_HASH`] instead
/// ([`token_icons_hook`]).
pub(crate) const CARRY_TOKEN_HASH: u32 = 0xf2bb_78ba;

const CURRENT_USER: usize = 0x0ab7_a315;

/// `0x36d9460(a1, option, a3) -> u32`: per-frame interaction option check.
const INTERACT_OPT_TEST: usize = 0x036d_9460;
const INTERACT_OPT_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const INTERACT_OPT_CODE: [u8; 0x1c] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x78,
    0x02, 0x00, 0x00, 0x4c, 0x89, 0xc7, 0x48, 0x89, 0xd6, 0x48, 0x89, 0xcb,
];

/// `0x36da310(a1, option, a3) -> u32`: interaction option action executor.
const INTERACT_OPT_EXEC: usize = 0x036d_a310;
const INTERACT_OPT_EXEC_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const INTERACT_OPT_EXEC_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xa8, 0x01, 0x00, 0x00, 0xf6,
    0x82, 0xd8, 0x00, 0x00, 0x00, 0x02, 0x4c, 0x89, 0xc7, 0x48, 0x89, 0xd6, 0x48, 0x89, 0xcb, 0x0f,
];

/// `0x42d5d0(sub, active)`: prompt input sub-object updater.
const PROMPT_SUB_UPDATE: usize = 0x0042_d5d0;
const PROMPT_SUB_UPDATE_PROLOGUE: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];
const PROMPT_SUB_UPDATE_CODE: [u8; 0x10] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce, 0x84, 0xd2, 0x74, 0x4b,
];

/// `0x42d780(sub, ctx, mode) -> u32`: prompt tap/hold arbitration reader.
const PROMPT_HOLD_CHECK: usize = 0x0042_d780;
const PROMPT_HOLD_CHECK_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const PROMPT_HOLD_CHECK_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78,
    0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x60, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x50, 0x48, 0x8b, 0x41, 0x08,
];

/// `0x6ac680(world, flag)`: world prompt hold progress & completion updater.
const WORLD_HOLD_PROGRESS: usize = 0x006a_c680;
const WORLD_HOLD_PROGRESS_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const WORLD_HOLD_PROGRESS_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78,
    0xc5, 0x78, 0x29, 0x44, 0x24, 0x60, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x50, 0xc5, 0xf8, 0x29, 0x74,
];

/// `0x503a40(a1, a2, option, a4, stack_flag)`: interaction target tick.
const INTERACT_TARGET: usize = 0x0050_3a40;
const INTERACT_TARGET_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const INTERACT_TARGET_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xc8,
    0x00, 0x00, 0x00, 0x41, 0x8b, 0x80, 0x88, 0x00, 0x00, 0x00, 0x48, 0x89, 0xce, 0x4d, 0x89, 0xce,
];

/// `0x4db8640(values, entry, options) -> f32`: primary action float getter.
const VALUE_GET: usize = 0x04db_8640;
const VALUE_GET_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const VALUE_GET_CODE: [u8; 0x20] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xcf, 0x44, 0x89, 0xc6, 0x41, 0x89, 0xd0, 0x8b,
    0x49, 0x04, 0x48, 0x8b, 0x57, 0x08, 0xe8, 0x25, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x48, 0x04,
];

/// `0x501bd10(values, entry, options) -> f32`: secondary action float getter.
const OTHER_GET: usize = 0x0501_bd10;
const OTHER_GET_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const OTHER_GET_CODE: [u8; 0x20] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xcf, 0x44, 0x89, 0xc6, 0x41, 0x89, 0xd0, 0x8b,
    0x49, 0x04, 0x48, 0x8b, 0x57, 0x08, 0xe8, 0x55, 0xc9, 0xd9, 0xff, 0xc5, 0xfa, 0x10, 0x48, 0x0c,
];

/// `0x1d87150(this, name, len, list, a5..a9)`: prompt token icon lookup.
const TOKEN_ICONS: usize = 0x01d8_7150;
const TOKEN_ICONS_PROLOGUE: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];

pub(crate) const PART: Part = Part { name: "carry on R", plan, placed };

static REMAP_ON: LazyLock<bool> =
    LazyLock::new(|| larp_core::switch::asked("LARP_CARRY_ON_R").unwrap_or(true));
static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_OPT_TEST: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_OPT_EXEC: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_SUB_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_HOLD_CHECK: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WORLD_HOLD: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_INTERACT_TARGET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_VALUE_GET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_OTHER_GET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_TOKEN_ICONS: AtomicUsize = AtomicUsize::new(0);

/// The keys the player has for [`CARRY_ACTION`].
static KEYS: CarryKeys = CarryKeys::new();
/// [`keymap::generation`] of [`KEYS`]; 0: never read.
static KEYS_FROM: AtomicU64 = AtomicU64::new(0);
/// The prompts labelled "carry".
static WORLDS: Worlds = Worlds(Mutex::new(Vec::new()));
/// One of [`WORLDS`] is on screen, as of the mapper's last update.
static ON_SCREEN: AtomicBool = AtomicBool::new(false);

static REMAP_LOG_LINES: AtomicU64 = AtomicU64::new(0);
const MAX_REMAP_LOG_LINES: u64 = 48;

thread_local! {
    static IN_CARRY_READ: Cell<u32> = const { Cell::new(0) };
    static CURRENT_WORLD: Cell<usize> = const { Cell::new(0) };
}

fn plan(_: &Image, set: &mut HookSet) -> Result<(), String> {
    if !*REMAP_ON {
        return Ok(());
    }
    set.expect("interaction option test", INTERACT_OPT_TEST, &INTERACT_OPT_CODE);
    set.expect("interaction option exec", INTERACT_OPT_EXEC, &INTERACT_OPT_EXEC_CODE);
    set.expect("prompt sub update", PROMPT_SUB_UPDATE, &PROMPT_SUB_UPDATE_CODE);
    set.expect("prompt hold check", PROMPT_HOLD_CHECK, &PROMPT_HOLD_CHECK_CODE);
    set.expect("world hold progress", WORLD_HOLD_PROGRESS, &WORLD_HOLD_PROGRESS_CODE);
    set.expect("interact target tick", INTERACT_TARGET, &INTERACT_TARGET_CODE);
    set.expect("value get +4", VALUE_GET, &VALUE_GET_CODE);
    set.expect("other get +0xc", OTHER_GET, &OTHER_GET_CODE);
    set.expect("prompt token icons", TOKEN_ICONS, &TOKEN_ICONS_PROLOGUE);
    set.within("action records", ACTION_RECORDS_COUNT, ACTION_RECORDS + 8 - ACTION_RECORDS_COUNT);
    set.within("current user", CURRENT_USER, 1);

    for (what, rva, prologue, hook, original) in [
        ("interaction option test", INTERACT_OPT_TEST, &INTERACT_OPT_PROLOGUE[..], opt_test_hook as *const () as usize, &ORIGINAL_OPT_TEST),
        ("interaction option exec", INTERACT_OPT_EXEC, &INTERACT_OPT_EXEC_PROLOGUE[..], opt_exec_hook as *const () as usize, &ORIGINAL_OPT_EXEC),
        ("prompt sub update", PROMPT_SUB_UPDATE, &PROMPT_SUB_UPDATE_PROLOGUE[..], sub_update_hook as *const () as usize, &ORIGINAL_SUB_UPDATE),
        ("prompt hold check", PROMPT_HOLD_CHECK, &PROMPT_HOLD_CHECK_PROLOGUE[..], hold_check_hook as *const () as usize, &ORIGINAL_HOLD_CHECK),
        ("world hold progress", WORLD_HOLD_PROGRESS, &WORLD_HOLD_PROGRESS_PROLOGUE[..], world_hold_hook as *const () as usize, &ORIGINAL_WORLD_HOLD),
        ("interact target tick", INTERACT_TARGET, &INTERACT_TARGET_PROLOGUE[..], interact_target_hook as *const () as usize, &ORIGINAL_INTERACT_TARGET),
        ("value get +4", VALUE_GET, &VALUE_GET_PROLOGUE[..], value_get_hook as *const () as usize, &ORIGINAL_VALUE_GET),
        ("other get +0xc", OTHER_GET, &OTHER_GET_PROLOGUE[..], other_get_hook as *const () as usize, &ORIGINAL_OTHER_GET),
        ("prompt token icons", TOKEN_ICONS, &TOKEN_ICONS_PROLOGUE[..], token_icons_hook as *const () as usize, &ORIGINAL_TOKEN_ICONS),
    ] {
        set.detour(what, rva, prologue, &[], hook, original);
    }
    Ok(())
}

fn placed(image: &Image) {
    if !*REMAP_ON {
        return;
    }
    BASE.store(image.base, Ordering::Release);
    let watcher = Watcher {
        wants: |action| action == TARGET_HASH,
        seen: on_prompt_seen,
        shown_instead: carry_shown_instead,
    };
    if !promptwatch::watch(watcher) {
        tracing::warn!("carry on R: no promptwatch slot left; icon swap inactive");
    }
    tracing::info!(
        target_hash = format_args!("{TARGET_HASH:#010x}"),
        "carry on R: installed (LARP_CARRY_ON_R=1)"
    );
}

fn on_prompt_seen(built: &Built) {
    if remap_active() && built.action == TARGET_HASH && built.world >= 0x1_0000 {
        // SAFETY: live world prompt from `promptwatch`.
        unsafe { update_carry_world(built.world) };
    }
}

fn carry_shown_instead(built: &Built) -> Option<u32> {
    if !remap_active() || built.action != TARGET_HASH {
        return None;
    }
    let is_carry = if built.text.trim().is_empty() {
        IN_CARRY_READ.with(Cell::get) > 0
    } else {
        is_carry_label(built.text.as_bytes())
    };
    is_carry.then_some(CARRY_TOKEN_HASH)
}

/// The mode and the switch are on, and carrying has a key of its own.
fn remap_active() -> bool {
    *REMAP_ON && on() && KEYS.any()
}

const NO_KEY: u32 = u32::MAX;
/// How far the bits of the keys whose prompt is gone are from their own, in one value so that
/// a release and an update never see half of it.
const OVER: u32 = 4;

/// The keys that carry, and which of them are down. Read on any thread.
struct CarryKeys {
    keys: [AtomicU32; 2],
    /// Went down as the prompt's and held since, a bit for each of `keys`: the mapper was not
    /// told, and is not told of the release. The same bits shifted by [`OVER`]: held on after
    /// that prompt was gone, so no longer a press for the next one.
    taken: AtomicU8,
    /// Any of them down for a prompt at the mapper's last update, and at the one before.
    now: AtomicBool,
    before: AtomicBool,
}

impl CarryKeys {
    const fn new() -> Self {
        Self {
            keys: [const { AtomicU32::new(NO_KEY) }; 2],
            taken: AtomicU8::new(0),
            now: AtomicBool::new(false),
            before: AtomicBool::new(false),
        }
    }

    fn set(&self, keys: [Option<u32>; 2]) {
        let mut changed = false;
        for (slot, key) in self.keys.iter().zip(keys) {
            let key = key.unwrap_or(NO_KEY);
            changed |= slot.swap(key, Ordering::AcqRel) != key;
        }
        if changed {
            self.release();
        }
    }

    fn any(&self) -> bool {
        self.keys.iter().any(|key| key.load(Ordering::Relaxed) != NO_KEY)
    }

    /// `key` goes down or up. `true`: the prompt's, so the mapper must not get it. A press is
    /// the prompt's while one is `on_screen`; its release then is too, whatever has become of
    /// the prompt, and no other release is.
    fn event(&self, key: u32, pressed: bool, on_screen: bool) -> bool {
        let slots = self.keys.iter().enumerate().filter(|(_, k)| key != NO_KEY && k.load(Ordering::Acquire) == key);
        let bits = slots.fold(0u8, |bits, (slot, _)| bits | 1 << slot);
        if bits == 0 {
            return false;
        }
        if !pressed {
            return self.taken.fetch_and(!(bits | bits << OVER), Ordering::AcqRel) & bits != 0;
        }
        if on_screen {
            self.taken.fetch_or(bits, Ordering::AcqRel);
        }
        self.taken.load(Ordering::Acquire) & bits != 0
    }

    /// Once per update of the mapper, as the title's own actions change. The prompt reads only
    /// what it took: a key the mapper has down is another action's. With no prompt `on_screen`
    /// a key still held is over for the prompts, until it is let go and pressed again.
    fn update(&self, on_screen: bool) {
        let down = if on_screen {
            let taken = self.taken.load(Ordering::Acquire);
            taken & 0xf & !(taken >> OVER) != 0
        } else {
            let over = |taken: u8| Some(taken | (taken & 0xf) << OVER);
            let _ = self.taken.fetch_update(Ordering::AcqRel, Ordering::Acquire, over);
            false
        };
        self.before.store(self.now.swap(down, Ordering::AcqRel), Ordering::Release);
    }

    fn release(&self) {
        self.taken.store(0, Ordering::Release);
        self.now.store(false, Ordering::Release);
        self.before.store(false, Ordering::Release);
    }
}

/// The keys that carry, for the key table's keys of [`CARRY_ACTION`] and of [`TARGET_HASH`].
/// None when they share one: that key already carries as the title has it, and to take it
/// from the mapper would take its other prompts away.
fn own_keys(carry: [Option<u32>; 2], interact: [Option<u32>; 2]) -> [Option<u32>; 2] {
    if carry.iter().flatten().any(|key| interact.contains(&Some(*key))) { [None; 2] } else { carry }
}

/// The keys the carry prompt shows with these bindings: those that carry.
pub(crate) fn prompt_keys(bindings: &[keymap::Binding]) -> Option<[Option<u32>; 2]> {
    let keys_of = |action| bindings.iter().find(|b| b.action_hash == action).map(|b| b.keys);
    let keys = own_keys(keys_of(CARRY_ACTION)?, keys_of(TARGET_HASH)?);
    (*REMAP_ON && keys != [None; 2]).then_some(keys)
}

/// Called from `nativekbm::before_update()` once per mapper update.
pub(crate) fn tick() {
    if !*REMAP_ON || !on() {
        return;
    }
    let generation = keymap::generation();
    if KEYS_FROM.swap(generation, Ordering::AcqRel) != generation {
        KEYS.set(prompt_keys(&keymap::in_mapper().bindings).unwrap_or_default());
    }
    let on_screen = WORLDS.update();
    KEYS.update(on_screen);
    ON_SCREEN.store(on_screen, Ordering::Release);
}

/// Called from `nativekbm::deliver()` for every key. `true`: the key's press or release is
/// the carry prompt's and must not reach the title's mapper.
pub(crate) fn takes_key(key: u32, pressed: bool) -> bool {
    let taken = KEYS.event(key, pressed, remap_active() && ON_SCREEN.load(Ordering::Acquire));
    if taken && pressed && REMAP_LOG_LINES.fetch_add(1, Ordering::Relaxed) < MAX_REMAP_LOG_LINES {
        tracing::info!(key, frame = larp_gpu::frame::current(), "carry on R: the press is the carry prompt's");
    }
    taken
}

/// Clears the tracked keys when focus is lost so a held key cannot stick.
pub(crate) fn on_focus_lost() {
    KEYS.release();
}

fn rewrite_carry_token_bytes(bytes: &[u8]) -> Option<[u8; 65]> {
    if bytes.len() > 64 {
        return None;
    }
    let after_prefix = bytes.get(..8).filter(|p| p.eq_ignore_ascii_case(b"INPUTHC_")).map(|_| &bytes[8..])?;
    let hex = if after_prefix.len() >= 2 && after_prefix[..2].eq_ignore_ascii_case(b"0x") {
        &after_prefix[2..]
    } else {
        after_prefix
    };
    if !hex.eq_ignore_ascii_case(b"f2bb78ba") {
        return None;
    }
    let mut buf = [0u8; 65];
    buf[..bytes.len()].copy_from_slice(bytes);
    let last = bytes.len() - 1;
    buf[last] = if buf[last].is_ascii_uppercase() { b'B' } else { b'b' };
    Some(buf)
}

type TokenIconsFn = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize, usize) -> u64;

/// In place of `0x1d87150`: asks the title for `f2bb78bb` where a text has
/// `INPUTHC_[0x]f2bb78ba`, so that a pad's prompt keeps its button. The keyboard's key is put
/// in after it, by `larp_game::prompts`.
unsafe extern "C" fn token_icons_hook(
    this: usize,
    name: usize,
    len: usize,
    list: usize,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
    a9: usize,
) -> u64 {
    let original = ORIGINAL_TOKEN_ICONS.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; all nine args forwarded.
    let call = |n, l| unsafe {
        std::mem::transmute::<usize, TokenIconsFn>(original)(this, n, l, list, a5, a6, a7, a8, a9)
    };
    // Also with the key gone: a text built before that has the hash still.
    if on() && name >= 0x1_0000 && (16..=64).contains(&len) {
        let mut raw = [0u8; 64];
        // SAFETY: guarded copy of at most 64 token bytes.
        if unsafe { crate::memcheck::read_bytes(name, &mut raw[..len]) }
            && let Some(buf) = rewrite_carry_token_bytes(&raw[..len])
        {
            return call(buf.as_ptr() as usize, len);
        }
    }
    call(name, len)
}

/// `values` is what the title keeps of [`TARGET_HASH`]'s state.
fn is_target_values(values: usize) -> bool {
    let Some(records) = ActionRecords::now(BASE.load(Ordering::Acquire)) else { return false };
    let Some(offset) = values.checked_sub(records.at + RECORD_VALUES) else { return false };
    let id = offset / RECORD_SIZE;
    // SAFETY: a record of the title's array, through a guarded copy.
    (1..records.count).contains(&id)
        && offset % RECORD_SIZE == 0
        && unsafe { crate::memcheck::read::<u32>(values - RECORD_VALUES + RECORD_HASH) } == Some(TARGET_HASH)
}

fn record_hash(id: u16, user: u8) -> Option<u32> {
    let base = BASE.load(Ordering::Acquire);
    if id == 0 || user == 0 || base == 0 {
        return None;
    }
    // SAFETY: a byte of the image, checked in `plan`.
    if user != unsafe { ((base + CURRENT_USER) as *const u8).read_volatile() } {
        return None;
    }
    let records = ActionRecords::now(base).filter(|records| usize::from(id) < records.count)?;
    // SAFETY: a record of the title's array, through a guarded copy.
    unsafe { crate::memcheck::read(records.at + usize::from(id) * RECORD_SIZE + RECORD_HASH) }
}

/// What a world prompt's label says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    Carry,
    Other,
    /// Empty or unreadable.
    Nothing,
}

/// The label of a world prompt: a string of 16 bytes, which hold the text itself when the top
/// bit of the last one is set and else begin with a pointer to it.
///
/// # Safety
/// `world` is or was a world prompt of the title.
unsafe fn label_of(world: usize) -> Label {
    const PIECE: usize = 16;
    // SAFETY: guarded copies here and below; a piece at a time, as the text can end just
    // before a page that is not there.
    let Some(raw) = (unsafe { crate::memcheck::read::<[u8; PIECE]>(world + WORLD_LABEL) }) else {
        return Label::Nothing;
    };
    let mut text = [0u8; 6 * PIECE];
    if raw[PIECE - 1] & 0x80 != 0 {
        text[..PIECE - 1].copy_from_slice(&raw[..PIECE - 1]);
    } else {
        let at = usize::from_le_bytes(raw[..8].try_into().unwrap_or_default());
        if at < 0x1_0000 {
            return Label::Nothing;
        }
        for (n, piece) in text.chunks_exact_mut(PIECE).enumerate() {
            if !unsafe { crate::memcheck::read_bytes(at + n * PIECE, piece) } || piece.contains(&0) {
                break;
            }
        }
    }
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    match text[..end].trim_ascii() {
        [] => Label::Nothing,
        text if is_carry_label(text) => Label::Carry,
        _ => Label::Other,
    }
}

fn is_carry_label(text: &[u8]) -> bool {
    const CHINESE: &[u8] = "扛起".as_bytes();
    let text = text.trim_ascii();
    text.windows(CHINESE.len()).any(|part| part == CHINESE) || text.eq_ignore_ascii_case(b"carry")
}

/// In a world prompt: its label, and the title's frame count at its last frame on screen.
const WORLD_LABEL: usize = 0xb50;
const WORLD_STAMP: usize = 0xc78;
/// Updates in a row the stamp may stand still before the prompt is off the screen.
const STILL_GONE: u32 = 3;
/// Updates off the screen after which a prompt is forgotten: its address may be another's.
const STILL_FORGOTTEN: u32 = 64;
/// More carry prompts than the title offers at once.
const MOST_WORLDS: usize = 16;

/// A world prompt labelled "carry".
#[derive(Clone, Copy, Debug)]
struct World {
    at: usize,
    /// Its input part.
    sub: usize,
    stamp: Option<u32>,
    /// Updates since the stamp moved.
    still: u32,
}

impl World {
    /// Not on screen before its stamp has moved: a prompt keeps its label when it is hidden.
    const fn new(at: usize, sub: usize) -> Self {
        Self { at, sub, stamp: None, still: STILL_GONE }
    }

    fn observe(&mut self, stamp: u32) {
        let moved = self.stamp.replace(stamp).is_some_and(|last| last != stamp);
        self.still = if moved { 0 } else { self.still.saturating_add(1) };
    }

    fn on_screen(&self) -> bool {
        self.still < STILL_GONE
    }
}

/// The carry prompts the title worked on lately. The lock is never held in a call of the
/// title's.
struct Worlds(Mutex<Vec<World>>);

impl Worlds {
    fn lock(&self) -> MutexGuard<'_, Vec<World>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The prompt at `at` has this label now; whether it is a carry prompt. One without a
    /// label is what it was.
    fn note(&self, at: usize, sub: usize, label: Label) -> bool {
        let mut worlds = self.lock();
        let known = worlds.iter().position(|w| w.at == at);
        match (label, known) {
            (Label::Carry, Some(i)) => worlds[i].sub = sub,
            (Label::Carry, None) => {
                if worlds.len() >= MOST_WORLDS
                    && let Some(oldest) = (0..worlds.len()).max_by_key(|&i| worlds[i].still)
                {
                    worlds.swap_remove(oldest);
                }
                worlds.push(World::new(at, sub));
            }
            (Label::Other, Some(i)) => {
                worlds.swap_remove(i);
                return false;
            }
            (Label::Other, None) => return false,
            (Label::Nothing, known) => return known.is_some(),
        }
        true
    }

    /// The prompt whose input part is `sub`.
    fn of_sub(&self, sub: usize) -> Option<usize> {
        self.lock().iter().find(|w| w.sub == sub).map(|w| w.at)
    }

    /// Once per update of the mapper: whether one of them is on screen.
    fn update(&self) -> bool {
        let mut worlds = self.lock();
        worlds.retain_mut(|world| {
            // SAFETY: guarded copy; a prompt whose memory is gone is forgotten.
            let Some(stamp) = (unsafe { crate::memcheck::read(world.at + WORLD_STAMP) }) else { return false };
            world.observe(stamp);
            world.still < STILL_FORGOTTEN
        });
        worlds.iter().any(World::on_screen)
    }
}

unsafe fn resolve_world_sub(world: usize) -> usize {
    if world < 0x1_0000 {
        return 0;
    }
    // SAFETY: guarded read of `world + 0xc40`, else embedded `world + 0xc08`.
    let heap = unsafe { crate::memcheck::read::<usize>(world + 0xc40) }.unwrap_or(0);
    if heap >= 0x1_0000 { heap } else { world + 0xc08 }
}

unsafe fn pair_array_has_target(arr_addr: usize, count: usize) -> Option<(u16, u8)> {
    for i in 0..count.min(8) {
        // SAFETY: guarded read of `{u16 id, u8 user, u8}`.
        let Some(b) = (unsafe { crate::memcheck::read::<[u8; 3]>(arr_addr + i * 4) }) else {
            continue;
        };
        let id = u16::from_le_bytes([b[0], b[1]]);
        let user = b[2];
        if record_hash(id, user) == Some(TARGET_HASH) {
            return Some((id, user));
        }
    }
    None
}

/// Whether the world prompt at `world` is a carry prompt, by its label now.
///
/// # Safety
/// `world` is or was a world prompt of the title.
unsafe fn update_carry_world(world: usize) -> bool {
    if world < 0x1_0000 {
        return false;
    }
    // SAFETY: the caller's word, through guarded copies.
    let (label, sub) = unsafe { (label_of(world), resolve_world_sub(world)) };
    WORLDS.note(world, sub, label)
}

pub(crate) struct CarryGuard {
    entered_carry: bool,
    prev_world: usize,
}

impl Drop for CarryGuard {
    fn drop(&mut self) {
        if self.entered_carry {
            IN_CARRY_READ.with(|c| c.set(c.get().saturating_sub(1)));
        }
        CURRENT_WORLD.with(|w| w.set(self.prev_world));
    }
}

fn enter_scope(carry: bool, world: usize) -> CarryGuard {
    let prev_world = if world != 0 {
        CURRENT_WORLD.with(|w| w.replace(world))
    } else {
        CURRENT_WORLD.with(Cell::get)
    };
    if carry {
        IN_CARRY_READ.with(|c| c.set(c.get().saturating_add(1)));
    }
    CarryGuard { entered_carry: carry, prev_world }
}

type OptTestFn = unsafe extern "C" fn(usize, usize, usize) -> u32;
type OptExecFn = unsafe extern "C" fn(usize, usize, usize) -> u32;
type SubUpdateFn = unsafe extern "C" fn(usize, u8);
type HoldCheckFn = unsafe extern "C" fn(usize, usize, u32) -> u32;
type WorldHoldFn = unsafe extern "C" fn(usize, u8);
type InteractTargetFn = unsafe extern "C" fn(usize, usize, usize, usize, u8);
type ValueGetFn = unsafe extern "C" fn(usize, u32, u32) -> f32;

unsafe fn inspect_option(option: usize) -> (usize, bool) {
    if !remap_active() || option < 0x1_0000 {
        return (0, false);
    }
    // SAFETY: guarded reads of `option + 0x2e8` and `option + 0x1f0`.
    let Some(b) = (unsafe { crate::memcheck::read::<[u8; 3]>(option + 0x2e8) }) else {
        return (0, false);
    };
    let id = u16::from_le_bytes([b[0], b[1]]);
    let user = b[2];
    if record_hash(id, user) != Some(TARGET_HASH) {
        return (0, false);
    }
    let world = unsafe { crate::memcheck::read::<usize>(option + 0x1f0) }.unwrap_or(0);
    (world, unsafe { update_carry_world(world) })
}

unsafe extern "C" fn opt_test_hook(a1: usize, option: usize, a3: usize) -> u32 {
    let mut scope = (0, false);
    guarded(|| scope = unsafe { inspect_option(option) });
    let _guard = enter_scope(scope.1, scope.0);
    let original = ORIGINAL_OPT_TEST.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, OptTestFn>(original)(a1, option, a3) }
}

unsafe extern "C" fn opt_exec_hook(a1: usize, option: usize, a3: usize) -> u32 {
    let mut scope = (0, false);
    guarded(|| scope = unsafe { inspect_option(option) });
    let _guard = enter_scope(scope.1, scope.0);
    let original = ORIGINAL_OPT_EXEC.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, OptExecFn>(original)(a1, option, a3) }
}

unsafe fn inspect_sub(sub: usize) -> (bool, bool, usize) {
    if sub < 0x1_0000 {
        return (false, false, 0);
    }
    // SAFETY: guarded read of `sub + 8`.
    let r15 = unsafe { crate::memcheck::read::<usize>(sub + 0x08) }.unwrap_or(0);
    let target_pair = if r15 >= 0x1_0000 {
        let cnt = unsafe { crate::memcheck::read::<i32>(r15 + 0x10) }.unwrap_or(0);
        if cnt > 0 { unsafe { pair_array_has_target(r15, cnt as usize) } } else { None }
    } else {
        None
    };
    let cur_world = CURRENT_WORLD.with(Cell::get);
    let mapped_world = WORLDS.of_sub(sub);
    // By its label now, not by what it was: the title gives a prompt another text.
    let mut is_carry = mapped_world.is_some_and(|world| unsafe { update_carry_world(world) });
    let resolved_world = if cur_world >= 0x1_0000 { cur_world } else { mapped_world.unwrap_or(0) };
    if resolved_world >= 0x1_0000 {
        if mapped_world != Some(resolved_world) {
            is_carry |= unsafe { update_carry_world(resolved_world) };
        }
    } else if target_pair.is_some() {
        let candidate = sub.saturating_sub(0xc08);
        if candidate >= 0x1_0000 {
            let heap = unsafe { crate::memcheck::read::<usize>(candidate + 0xc40) }.unwrap_or(1);
            if heap == 0 {
                is_carry |= unsafe { update_carry_world(candidate) };
            }
        }
    }
    (target_pair.is_some(), is_carry, resolved_world)
}

unsafe extern "C" fn sub_update_hook(sub: usize, active_flag: u8) {
    let mut scope = (false, false, 0);
    if remap_active() {
        guarded(|| scope = unsafe { inspect_sub(sub) });
    }
    let _guard = enter_scope(scope.1 && scope.0, scope.2);
    let original = ORIGINAL_SUB_UPDATE.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, SubUpdateFn>(original)(sub, active_flag) };
}

unsafe extern "C" fn hold_check_hook(sub: usize, ctx: usize, mode: u32) -> u32 {
    let mut scope = (false, false, 0);
    if remap_active() {
        guarded(|| scope = unsafe { inspect_sub(sub) });
    }
    let _guard = enter_scope(scope.1 && scope.0, scope.2);
    let original = ORIGINAL_HOLD_CHECK.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, HoldCheckFn>(original)(sub, ctx, mode) }
}

unsafe extern "C" fn world_hold_hook(world: usize, flag: u8) {
    let mut is_carry = false;
    if remap_active() && world >= 0x1_0000 {
        guarded(|| {
            // SAFETY: guarded reads of `world + 0x40` and `world + 0x30`.
            let pair_count = unsafe { crate::memcheck::read::<i32>(world + 0x40) }.unwrap_or(0);
            if pair_count > 0
                && unsafe { pair_array_has_target(world + 0x30, pair_count as usize) }.is_some()
            {
                is_carry = unsafe { update_carry_world(world) };
            }
        });
    }
    let _guard = enter_scope(is_carry, world);
    let original = ORIGINAL_WORLD_HOLD.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, WorldHoldFn>(original)(world, flag) };
}

unsafe extern "C" fn interact_target_hook(a1: usize, a2: usize, option: usize, a4: usize, stack_flag: u8) {
    let mut scope = (0, false);
    guarded(|| scope = unsafe { inspect_option(option) });
    let _guard = enter_scope(scope.1, scope.0);
    let original = ORIGINAL_INTERACT_TARGET.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    unsafe { std::mem::transmute::<usize, InteractTargetFn>(original)(a1, a2, option, a4, stack_flag) };
}

/// What the carry prompt reads in place of the title's value; `None`: the title's. The title
/// reads every action through here, so what is no carry prompt's is told by one thread-local.
fn carry_value(values: usize, down: &AtomicBool) -> Option<f32> {
    if IN_CARRY_READ.with(Cell::get) == 0 || !remap_active() || !crate::nativekbm::keyboard_mouse_in_use() {
        return None;
    }
    let mut ours = false;
    guarded(|| ours = is_target_values(values));
    ours.then(|| f32::from(u8::from(down.load(Ordering::Acquire))))
}

unsafe extern "C" fn value_get_hook(values: usize, entry: u32, options: u32) -> f32 {
    let original = ORIGINAL_VALUE_GET.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    let val = unsafe { std::mem::transmute::<usize, ValueGetFn>(original)(values, entry, options) };
    carry_value(values, &KEYS.now).unwrap_or(val)
}

unsafe extern "C" fn other_get_hook(values: usize, entry: u32, options: u32) -> f32 {
    let original = ORIGINAL_OTHER_GET.load(Ordering::Acquire);
    // SAFETY: original prologue saved before activation; args forwarded unchanged.
    let val = unsafe { std::mem::transmute::<usize, ValueGetFn>(original)(values, entry, options) };
    carry_value(values, &KEYS.before).unwrap_or(val)
}

/// While the title fills the world prompt `world`, until the guard drops.
pub(crate) fn world_scope(world: usize) -> CarryGuard {
    let mut carry = false;
    if remap_active() {
        // SAFETY: live world prompt from `promptwatch::world_hook`.
        guarded(|| carry = unsafe { update_carry_world(world) });
    }
    enter_scope(carry, world)
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = 0x52;
    const E: u32 = 0x45;
    const G: u32 = 0x47;

    fn keys(of: [Option<u32>; 2]) -> CarryKeys {
        let keys = CarryKeys::new();
        keys.set(of);
        keys
    }

    /// The parts of a world prompt that are read, in memory of ours.
    struct Prompt(Box<[u8; 0xc80]>);

    impl Prompt {
        fn new(label: &str) -> Self {
            let mut prompt = Self(Box::new([0; 0xc80]));
            prompt.label(label);
            prompt
        }

        fn label(&mut self, label: &str) {
            assert!(label.len() < 16);
            let text = &mut self.0[WORLD_LABEL..WORLD_LABEL + 16];
            text.fill(0);
            text[..label.len()].copy_from_slice(label.as_bytes());
            text[15] = 0x80;
            std::hint::black_box(&self.0);
        }

        fn drawn_in(&mut self, frame: u32) {
            self.0[WORLD_STAMP..WORLD_STAMP + 4].copy_from_slice(&frame.to_le_bytes());
            std::hint::black_box(&self.0);
        }

        fn at(&self) -> usize {
            self.0.as_ptr() as usize
        }

        /// The title looks at the prompt, as it does each frame near a carriable.
        fn looked_at(&self, worlds: &Worlds) -> bool {
            // SAFETY: memory of ours, alive.
            worlds.note(self.at(), 0, unsafe { label_of(self.at()) })
        }
    }

    /// A prompt with its input part inside it, and that part's address. The part has one action.
    fn with_an_input_part(label: &str, actions: &[u32; 5]) -> (Prompt, usize) {
        let mut prompt = Prompt::new(label);
        prompt.0[0xc10..0xc18].copy_from_slice(&(actions.as_ptr() as usize).to_le_bytes());
        std::hint::black_box((&prompt.0, actions));
        let sub = prompt.at() + 0xc08;
        (prompt, sub)
    }

    #[test]
    fn a_look_at_a_prompt_allocates_nothing() {
        let actions = [0, 0, 0, 0, 1];
        let (mut prompt, sub) = with_an_input_part("Carry", &actions);
        let _scope = enter_scope(false, prompt.at());
        // (The last label also takes it out of the list the tests share.)
        for (label, carry) in [("Carry", true), ("Loot", false), ("Carry", true), ("Loot", false)] {
            prompt.label(label);
            let at = prompt.at();
            // SAFETY: memory of ours, alive.
            let look = || assert_eq!(unsafe { inspect_sub(sub) }, (false, carry, at), "{label}");
            look();
            assert_eq!(crate::testtitle::allocations(|| (0..100).for_each(|_| look())), 0, "{label}");
        }
    }

    #[test]
    fn the_first_look_after_another_label_is_no_carry_prompts() {
        let actions = [0, 0, 0, 0, 1];
        let (mut prompt, sub) = with_an_input_part("Carry", &actions);
        let at = prompt.at();
        // SAFETY: memory of ours, alive.
        let look = || unsafe { inspect_sub(sub) };
        assert!(prompt.looked_at(&WORLDS));
        WORLDS.lock().iter_mut().filter(|w| w.at == at).for_each(|w| w.sub = sub);
        assert_eq!(look(), (false, true, at), "known by its input part alone");
        prompt.label("");
        assert_eq!(look(), (false, true, at), "it is what it was while the title fills it");
        prompt.label("Loot");
        assert_eq!(look(), (false, false, at));
        assert_eq!(look(), (false, false, 0), "and it is forgotten");
    }

    /// `cargo test -p larp-hle --lib -- --ignored --nocapture what_a_look_at_a_prompt_costs`
    #[test]
    #[ignore = "benchmark"]
    fn what_a_look_at_a_prompt_costs() {
        const TIMES: u32 = 1_000_000;
        let actions = [0, 0, 0, 0, 1];
        for label in ["Carry", "Loot"] {
            let (prompt, sub) = with_an_input_part(label, &actions);
            let _scope = enter_scope(false, prompt.at());
            let start = std::time::Instant::now();
            for _ in 0..TIMES {
                // SAFETY: memory of ours, alive.
                std::hint::black_box(unsafe { inspect_sub(std::hint::black_box(sub)) });
            }
            println!("{label}: {} ns a look", start.elapsed().as_nanos() / u128::from(TIMES));
        }
    }

    #[test]
    fn carry_label_matches_only_carry_prompts() {
        for label in ["扛起", "扛起 ", "Carry", " carry "] {
            assert!(is_carry_label(label.as_bytes()), "{label}");
        }
        for label in ["搜刮", "丢下", "打开", "Carry on", ""] {
            assert!(!is_carry_label(label.as_bytes()), "{label}");
        }
    }

    #[test]
    fn a_label_is_read_from_the_prompt_or_from_where_it_points() {
        // SAFETY: memory of ours, alive.
        let read = |prompt: &Prompt| unsafe { label_of(prompt.at()) };
        assert_eq!(read(&Prompt::new("Carry")), Label::Carry);
        assert_eq!(read(&Prompt::new("Loot")), Label::Other);
        assert_eq!(read(&Prompt::new("")), Label::Nothing);
        let mut text = [0u8; 64];
        let words = "  扛起 and a longer text";
        text[..words.len()].copy_from_slice(words.as_bytes());
        let mut prompt = Prompt::new("");
        prompt.0[WORLD_LABEL..WORLD_LABEL + 8].copy_from_slice(&(text.as_ptr() as usize).to_le_bytes());
        prompt.0[WORLD_LABEL + 15] = 0;
        std::hint::black_box((&prompt.0, &text));
        assert_eq!(read(&prompt), Label::Carry);
        prompt.0[WORLD_LABEL..WORLD_LABEL + 8].fill(0);
        std::hint::black_box(&prompt.0);
        assert_eq!(read(&prompt), Label::Nothing);
    }

    #[test]
    fn carry_token_bytes_rewrite_preserves_prefix_and_case() {
        let lower = rewrite_carry_token_bytes(b"INPUTHC_0xf2bb78ba").expect("0x lower");
        assert_eq!(&lower[..18], b"INPUTHC_0xf2bb78bb");
        assert_eq!(lower[18], 0);

        let upper = rewrite_carry_token_bytes(b"INPUTHC_F2BB78BA").expect("upper no 0x");
        assert_eq!(&upper[..16], b"INPUTHC_F2BB78BB");
        assert_eq!(upper[16], 0);

        assert!(rewrite_carry_token_bytes(b"INPUTHC_0xf2bb78bb").is_none());
        assert!(rewrite_carry_token_bytes(b"INPUT_LOOT3").is_none());
        assert!(rewrite_carry_token_bytes(b"INPUTHC_f2bb78ba_extra").is_none());
    }

    #[test]
    fn a_carry_prompt_is_on_screen_while_the_title_stamps_it() {
        let worlds = Worlds(Mutex::new(Vec::new()));
        let mut prompt = Prompt::new("Carry");
        let mut step = |frame: Option<u32>| {
            if let Some(frame) = frame {
                prompt.drawn_in(frame);
            }
            assert!(prompt.looked_at(&worlds), "it stays a carry prompt");
            worlds.update()
        };
        assert!(!step(None), "a label alone is no prompt on screen");
        assert!(!step(None));
        assert!(step(Some(100)));
        assert!(step(Some(101)));
        assert!(step(None), "a frame the title left out");
        assert!(step(Some(103)));
        // Hidden: the label stays, and the title goes on looking at the prompt.
        let after: Vec<bool> = (0..200).map(|_| step(None)).collect();
        assert_eq!(after[..3], [true, true, false]);
        assert!(after[2..].iter().all(|on| !on), "nor when it was forgotten and found again");
        assert!(step(Some(400)) || step(Some(401)), "shown again");
    }

    #[test]
    fn a_prompt_with_another_label_is_no_carry_prompt_any_more() {
        let worlds = Worlds(Mutex::new(Vec::new()));
        let mut prompt = Prompt::new("Carry");
        assert!(prompt.looked_at(&worlds));
        prompt.label("");
        assert!(prompt.looked_at(&worlds), "the title fills the label after the action");
        prompt.label("Loot");
        assert!(!prompt.looked_at(&worlds));
        prompt.label("");
        assert!(!prompt.looked_at(&worlds));
        assert!(!worlds.update());
    }

    #[test]
    fn the_prompts_kept_are_few() {
        let worlds = Worlds(Mutex::new(Vec::new()));
        for at in 1..=100 {
            assert!(worlds.note(at * 0x1_0000, at, Label::Carry));
        }
        assert_eq!(worlds.lock().len(), MOST_WORLDS);
        assert_eq!(worlds.of_sub(100), Some(100 * 0x1_0000));
    }

    #[test]
    fn r_reloads_unless_a_carry_prompt_is_on_screen() {
        let keys = keys([Some(R), None]);
        for _ in 0..2 {
            assert!(!keys.event(R, true, false), "reload gets the press");
            assert!(!keys.event(R, false, false), "and the release");
            assert!(keys.event(R, true, true), "the prompt's");
            assert!(keys.event(R, false, true));
        }
        for pressed in [true, false] {
            assert!(!keys.event(E, pressed, true), "loot stays on its key");
        }
    }

    #[test]
    fn a_release_goes_where_its_press_went() {
        let keys = keys([Some(R), None]);
        assert!(keys.event(R, true, true));
        assert!(keys.event(R, true, false), "sent again after the prompt went: no reload");
        assert!(keys.event(R, false, false));
        assert!(!keys.event(R, true, false), "the next press reloads");
        assert!(!keys.event(R, false, true), "its release is not lost to a prompt that came up");
    }

    #[test]
    fn a_key_held_since_before_the_prompt_is_not_the_prompts() {
        let keys = keys([Some(R), None]);
        let read = |keys: &CarryKeys| {
            keys.update(true);
            keys.now.load(Ordering::Relaxed)
        };
        assert!(!keys.event(R, true, false), "reload gets the press");
        assert!(!read(&keys));
        // The prompt comes up with R still down, for as long as it likes.
        for _ in 0..3 {
            assert!(!read(&keys), "one press, one action");
        }
        assert!(!keys.event(R, false, true), "reload gets the release");
        assert!(!read(&keys));
        assert!(keys.event(R, true, true), "pressed anew it carries");
        assert!(read(&keys));
        assert!(keys.event(R, false, true));
        assert!(!read(&keys));
    }

    #[test]
    fn r_reloads_as_soon_as_a_carry_prompt_turns_into_another() {
        let worlds = Worlds(Mutex::new(Vec::new()));
        let keys = keys([Some(R), None]);
        let mut prompt = Prompt::new("Carry");
        for frame in 100..103 {
            prompt.drawn_in(frame);
            assert!(prompt.looked_at(&worlds));
            worlds.update();
        }
        assert!(worlds.update(), "on screen");
        prompt.label("Loot");
        prompt.drawn_in(103);
        assert!(!prompt.looked_at(&worlds));
        assert!(!keys.event(R, true, worlds.update()), "at the next update, with no time to wait out");
    }

    #[test]
    fn the_prompt_reads_the_key_an_update_at_a_time() {
        let keys = keys([Some(R), Some(G)]);
        let read = |keys: &CarryKeys| [keys.now.load(Ordering::Relaxed), keys.before.load(Ordering::Relaxed)];
        let step = |event: Option<(u32, bool)>| {
            if let Some((key, pressed)) = event {
                keys.event(key, pressed, true);
            }
            keys.update(true);
            read(&keys)
        };
        assert_eq!(step(Some((R, true))), [true, false]);
        assert_eq!(step(None), [true, true]);
        step(Some((G, true)));
        assert_eq!(step(Some((R, false))), [true, true], "the second key holds on");
        assert_eq!(step(Some((G, false))), [false, true]);
        assert_eq!(step(None), [false, false]);
    }

    #[test]
    fn a_key_held_for_a_prompt_that_is_gone_is_not_the_next_ones() {
        let keys = keys([Some(R), Some(G)]);
        let step = |on_screen| {
            keys.update(on_screen);
            [keys.now.load(Ordering::Relaxed), keys.before.load(Ordering::Relaxed)]
        };
        assert!(keys.event(R, true, true));
        assert_eq!(step(true), [true, false]);
        assert_eq!(step(false), [false, true], "the first prompt is gone");
        assert_eq!(step(false), [false, false]);
        for _ in 0..3 {
            assert!(keys.event(R, true, true), "a repeat of the held key is not reload's");
            assert_eq!(step(true), [false, false], "nor a press for the next prompt");
        }
        assert!(keys.event(G, true, true));
        assert_eq!(step(true), [true, false], "the other key is a new press");
        assert!(keys.event(G, false, true));
        assert_eq!(step(true), [false, true]);
        assert!(keys.event(R, false, true), "reload does not get the release");
        assert_eq!(step(true), [false, false]);
        assert!(keys.event(R, true, true));
        assert_eq!(step(true), [true, false], "pressed anew it carries");
    }

    #[test]
    fn a_lost_focus_and_other_keys_let_go() {
        let keys = keys([Some(R), None]);
        for let_go in [|k: &CarryKeys| k.release(), |k: &CarryKeys| k.set([Some(G), None])] {
            keys.set([Some(R), None]);
            assert!(keys.event(R, true, true));
            keys.update(true);
            let_go(&keys);
            assert!(!keys.now.load(Ordering::Relaxed));
            assert!(!keys.event(R, false, true));
        }
        assert!(!keys.event(R, true, true), "R is reload's alone once G carries");
        assert!(keys.event(G, true, true));
        keys.set([None; 2]);
        assert!(!keys.any());
        assert!(!keys.event(NO_KEY, true, true));
    }

    #[test]
    fn carrying_follows_the_players_key() {
        let mut table: Vec<keymap::Binding> =
            keymap::bindings().into_iter().map(|b| keymap::Binding { keys: b.defaults, ..b }).collect();
        assert_eq!(prompt_keys(&table), Some([Some(R), None]));
        let mut bind = |keys| {
            for b in table.iter_mut().filter(|b| b.action_hash == CARRY_ACTION) {
                b.keys = keys;
            }
            prompt_keys(&table)
        };
        assert_eq!(bind([Some(G), Some(R)]), Some([Some(G), Some(R)]));
        assert_eq!(bind([None; 2]), None);
        assert_eq!(bind([Some(R), Some(E)]), None, "E carries as the title has it");
    }

    #[test]
    fn the_title_is_left_alone_outside_a_carry_prompt() {
        let down = AtomicBool::new(true);
        assert_eq!(carry_value(0x1234_5678, &down), None);
        let _scope = enter_scope(true, 0);
        assert_eq!(carry_value(0x1234_5678, &down), None, "the mode is off");
    }
}
