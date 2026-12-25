//! The mouse as the camera's look, build 1.0.2.1 (addresses are offsets into
//! the image).
//!
//! The title's look node turns its input into `(heading, pitch)` with the
//! stick's path: damping, a curve, acceleration, the frame time. Nothing in
//! it asks where the input came from, so a mouse feels like a stick. Three
//! hooks put the mouse back:
//! - The node ([`NODE_UPDATE`]): when the source that won `INPUT_LOOK_LR` or
//!   `_UD` is the keyboard and mouse, its output is a fixed angle per mouse
//!   count ([`angles`]). Each node takes one mapper update's value once. The
//!   title's zoom and its switching off of the look stay, as does the length
//!   of the input, by which it knows that the player looked.
//! - The follow camera's "is the player looking" test ([`LOOK_TEST`]) and
//!   its auto-center ([`TIMER`]): the camera stays where the mouse put it
//!   until the mouse was still for [`HOLD_MS`]. By real motion, not by the
//!   source: a key held to walk is no look.
//!
//! In the pilot's seat with the flight mouse the mouse is the aircraft's
//! stick and turns nothing here; in a minigame whose look is a held stick the
//! title's own code runs.
//!
//! The sensitivity is the title's own setting (`crate::mousesens`).

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use larp_loader::HookSet;

use crate::input_state::ReadBindings;
use crate::nativekbm::{Image, Part, guarded, on};

/// The look node's update (`rcx` = node), detoured.
const NODE_UPDATE: usize = 0x00a0_50a0;
/// `push rsi; push rdi; sub rsp, 0x58`: whole instructions, no branch or
/// RIP-relative operand, the function's entry.
const NODE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x58];
/// `0xa050a0..0xa050c0` (no `gs:` access in it).
const NODE_CODE: [u8; 0x20] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x58, 0x8b, 0x79, 0x0c, 0x48, 0x89, 0xce, 0x89, 0xf9, 0xe8, 0xbd,
    0x10, 0x60, 0xff, 0x84, 0xc0, 0x74, 0x5d, 0x48, 0x8b, 0x46, 0x38, 0xc5, 0xf8, 0x28, 0x4e, 0x50,
];
/// The title's value reader (`rcx` = state, `edx` = entry, `r8d` = options).
const ACTION_VALUE: usize = 0x04db_8640;
const ACTION_VALUE_CODE: [u8; 0x20] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xcf, 0x44, 0x89, 0xc6, 0x41, 0x89, 0xd0, 0x8b,
    0x49, 0x04, 0x48, 0x8b, 0x57, 0x08, 0xe8, 0x25, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x48, 0x04,
];
/// A reader of two actions (`0x3000fc0`): `movzx r9d, [handle]; mov al,
/// [handle + 2]; mov rcx, [0xab77bd8]; mov dl, [0xab7a315]; ...; call
/// 0x501bda0; ...; mov esi, [0xa9b3f50]; call 0x501bc50; ...`: the actions,
/// the user and the read options of 1.0.2.1.
const READER_REF: usize = 0x0300_0fd4;
const READER_REF_CODE: [u8; 0x3f] = [
    0x44, 0x0f, 0xb7, 0x0d, 0x48, 0x94, 0xb7, 0x07, 0x8a, 0x05, 0x44, 0x94, 0xb7, 0x07, 0x48, 0x8b,
    0x0d, 0xef, 0x6b, 0xb7, 0x07, 0x8a, 0x15, 0x26, 0x93, 0xb7, 0x07, 0x48, 0x8d, 0x7c, 0x24, 0x30,
    0x49, 0x89, 0xf8, 0x88, 0x44, 0x24, 0x20, 0xe8, 0xa0, 0xad, 0x01, 0x02, 0x48, 0x8b, 0x0f, 0x8b,
    0x35, 0x47, 0x2f, 0x9b, 0x07, 0xe8, 0x42, 0xac, 0x01, 0x02, 0x48, 0x89, 0xc1, 0x89, 0xf2,
];
/// `0x36ac1b0` takes the two look handles (`movzx eax, [0xab7a338]; mov cl,
/// [0xab7a33a]` ... `[0xab7a33c]`) to switch the look actions off.
const LOOK_REF: usize = 0x036a_c1b0;
const LOOK_REF_CODE: [u8; 0x13] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x0f, 0xb7, 0x05, 0x7b, 0xe1, 0x4c, 0x07, 0x8a, 0x0d, 0x77,
    0xe1, 0x4c, 0x07,
];
const ACTIONS: usize = 0x0ab7_7bd8;
const USER: usize = 0x0ab7_a315;
const READ_OPTIONS: usize = 0x0a9b_3f50;
const LOOK_LR_HANDLE: usize = 0x0ab7_a338;
const LOOK_UD_HANDLE: usize = 0x0ab7_a33c;
const ACTION_SIZE: usize = 0x160;
const ACTION_STATE: usize = 0xd0;
const ACTION_BITS: usize = 0x158;

/// The node's fields.
const NODE_DEPS: usize = 0x0c;
const NODE_INPUT: usize = 0x38;
const NODE_OUTPUT: usize = 0x40;
const NODE_LAST_INPUT: usize = 0x50;
const NODE_LENGTH: usize = 0x80;
/// The look node's class (`0x585cb70` writes this vtable).
const NODE_VTABLE: usize = 0x065b_6550;
/// The next node of the block starts this much later (`0x585c770`).
#[cfg(test)]
const NODE_SIZE: usize = 0x90;
/// Where the node sits in its look block (`0x585c770`: node `+0x340`,
/// output `+0x00`, input `+0x10`).
const NODE_IN_BLOCK: usize = 0x340;
const BLOCK_INPUT: usize = 0x10;

/// The follow camera's "is the player looking" test, `0xb69ce0(block,
/// cfg) -> al` (only caller the auto-center timer `0xb69a10`).
const LOOK_TEST: usize = 0x00b6_9ce0;
/// `push rsi; push rdi; sub rsp, 0x68`: whole instructions, no branch or
/// RIP-relative operand, the function's entry.
const LOOK_TEST_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x68];
/// `0xb69ce0..0xb69d08`: the prologue, `cmp byte [rdx+0x41], 1`, `cmp byte
/// [rdx+0x40], 0`, `mov al, [rcx+0x94]` (no `gs:` access in it).
const LOOK_TEST_CODE: [u8; 0x28] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x68, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x50, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x40, 0x80,
    0x7a, 0x41, 0x01, 0x74, 0x23, 0x80, 0x7a, 0x40, 0x00, 0x0f, 0x85, 0xe4, 0x00, 0x00, 0x00, 0x8a, 0x81, 0x94, 0x00,
    0x00, 0x00,
];
/// Its call in `0xb69a10`: `mov rcx, [rsi+0x38]` (the look block); `mov
/// rdx, rbx` (the camera's settings); `call 0xb69ce0`; `test bpl, 2; jne`;
/// `test al, al; jne` (looking: the "recenter after" time moves forward).
const LOOK_TEST_CALL: usize = 0x00b6_9ab0;
const LOOK_TEST_CALL_CODE: [u8; 0x1e] = [
    0x48, 0x8b, 0x4e, 0x38, 0x48, 0x89, 0xda, 0xe8, 0x24, 0x02, 0x00, 0x00, 0x40, 0xf6, 0xc5, 0x02, 0x0f, 0x85, 0x1e,
    0x01, 0x00, 0x00, 0x84, 0xc0, 0x0f, 0x85, 0x16, 0x01, 0x00, 0x00,
];
/// The auto-center timer `0xb69a10(follow)`, called by the follow
/// camera's auto-center update.
/// After its "looking" test it writes the follow weight `[follow + 0x17c]`
/// (1.0 = the camera stays where the player left it, 0 = full recenter;
/// `0xb69e10` scales both follow speeds by `1 - [+0x17c]` and `0xb6a4f0`
/// holds the heading when it is >= 0.999999) and the "recenter after" time
/// `[+0x180]`. Its own "auto-center off" branch (bit 2 of a component flag
/// at `+0x24`) writes 1.0.
const TIMER: usize = 0x00b6_9a10;
/// `push r15; push r14; push rsi; push rdi; push rbp; push rbx`: whole
/// instructions, no branch or RIP-relative operand, the function's entry.
const TIMER_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
/// `0xb69a10..0xb69a30` (the prologue, `sub rsp, 0x48`, the xmm saves,
/// `mov rsi, rcx; mov ecx, 1`).
const TIMER_CODE: [u8; 0x20] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x30, 0xc5,
    0xf8, 0x29, 0x74, 0x24, 0x20, 0x48, 0x89, 0xce, 0xb9, 0x01, 0x00, 0x00, 0x00,
];
/// The follow helper's class (`0x585d930` writes this vtable) and its weight.
const FOLLOW_VTABLE: usize = 0x065b_6630;
const FOLLOW_WEIGHT: usize = 0x17c;
/// The title's "stay" weight (the value of its own auto-center-off branch).
const FOLLOW_FREE: f32 = 1.0;

/// How long after the mouse's last motion the follow camera stays where it
/// is, as in the engine's PC version. `LARP_MOUSE_LOOK_HOLD_MS` (up to 60000)
/// overrides it.
const HOLD_MS: u64 = 1500;
const HOLD_MS_MAX: u64 = 60_000;
static HOLD_US: LazyLock<u64> = LazyLock::new(|| {
    larp_core::switch::number::<u64>("LARP_MOUSE_LOOK_HOLD_MS").map_or(HOLD_MS, |ms| ms.min(HOLD_MS_MAX)) * 1000
});

/// What one raw count is sent as in `MOUSE_X/Y`, as the engine's PC version does.
pub(crate) const UNIT: f32 = 1.0 / 127.0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_NODE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_LOOK_TEST: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_TIMER: AtomicUsize = AtomicUsize::new(0);

fn now_us() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    u64::try_from(START.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// The mouse turns the camera as `MOUSE_X/Y`, not as the virtual pad's stick.
pub fn active() -> bool {
    crate::nativekbm::on() && crate::input_state::keyboard_attached()
}

// ---------------------------------------------------------------------------
// Reading the look actions.
// ---------------------------------------------------------------------------

/// `{source, value}` of one look action this frame (value uncut).
#[derive(Clone, Copy, Debug, Default)]
struct Look {
    /// `number << 8 | device` of the source that won.
    source: u32,
    value: f32,
}

type ValueFn = unsafe extern "C" fn(usize, u32, u32) -> f32;

/// The invalid source: no input won.
const NO_SOURCE: u32 = 0xf000 << 8;

/// The action behind a handle and its state, found as the title's readers
/// do. `_held`: no compile of ours frees the entries meanwhile.
fn read_look(_held: &ReadBindings, base: usize, handle: usize) -> Option<Look> {
    // SAFETY: globals of the image (`plan`), read on the camera's thread as
    // the title's own readers read them there.
    let (index, user, current, actions, options) = unsafe {
        (
            ((base + handle) as *const u16).read_volatile(),
            ((base + handle + 2) as *const u8).read_volatile(),
            ((base + USER) as *const u8).read_volatile(),
            ((base + ACTIONS) as *const usize).read_volatile(),
            ((base + READ_OPTIONS) as *const u32).read_volatile(),
        )
    };
    if index == 0 || user == 0 || user != current || actions == 0 {
        return None;
    }
    let action = actions.checked_add(usize::from(index) * ACTION_SIZE)?;
    let state = action + ACTION_STATE;
    // SAFETY: an action of the title's table and its first entry, which the
    // guarded copies may find gone.
    let (bits, count, entries) = unsafe {
        (
            crate::memcheck::read::<u8>(action + ACTION_BITS)?,
            crate::memcheck::read::<u32>(state + 4)?,
            crate::memcheck::read::<usize>(state + 8)?,
        )
    };
    if bits & 2 == 0 {
        return None;
    }
    let source = if count > 0 && entries != 0 {
        // SAFETY: as above.
        unsafe { crate::memcheck::read::<u32>(entries)? }
    } else {
        NO_SOURCE
    };
    // SAFETY: the title's reader (its bytes were compared) with the state of
    // an action that is on, as its own readers call it.
    let value = unsafe { std::mem::transmute::<usize, ValueFn>(base + ACTION_VALUE)(state, 0, options) };
    Some(Look { source, value })
}

/// The source is of a keyboard, a mouse or the cursor, as the engine's PC
/// version asks it.
fn mouse_class(source: u32) -> bool {
    matches!(source & 0x0ff0_0000, 0 | 0x0010_0000 | 0x0020_0000)
}

// ---------------------------------------------------------------------------
// The formula.
// ---------------------------------------------------------------------------

/// Degrees a second for a source at 1, at the sensitivity's two ends: the
/// engine's PC version's defaults.
const HEADING_SPEED: [f32; 2] = [250.0, 1080.6];
const PITCH_SPEED: [f32; 2] = [190.0, 820.0];
/// The angle is per count, so the step is fixed at 1/60 s, not the frame's.
const PER_FRAME: f32 = 1.0 / 60.0;

/// `(heading, pitch)` in radians for one mapper update's look values, with
/// the sensitivity `t` (0 to 1) per axis. The title's invert setting is in
/// the values already.
fn angles(x: f32, y: f32, t: [f32; 2]) -> (f32, f32) {
    let turn = |v: f32, [min, max]: [f32; 2], t: f32| -v * (min + (max - min) * t).to_radians() * PER_FRAME;
    (turn(x, HEADING_SPEED, t[0]), turn(y, PITCH_SPEED, t[1]))
}

// ---------------------------------------------------------------------------
// The sensitivity: look or aim, third or first person.
// ---------------------------------------------------------------------------

/// `INPUT_AIM`'s handle (`0xab7a320 + 4 * 52`, the table of
/// `INPUT_LOOK_LR`/`UD`): read by `0x1b3dfc0` (`movzx eax, [0xab7a3f0]; mov
/// dl, [0xab7a3f2]`).
const AIM_HANDLE: usize = 0x0ab7_a3f0;
const AIM_REF: usize = 0x01b3_dfc0;
const AIM_REF_CODE: [u8; 0x11] = [
    0x48, 0x83, 0xec, 0x28, 0x0f, 0xb7, 0x05, 0x25, 0xc4, 0x03, 0x09, 0x8a, 0x15, 0x21, 0xc4, 0x03, 0x09,
];
/// Fallback only, while the title's camera step (`crate::mousesens`,
/// `0x9f10b0`) was not seen lately: the action held past half.
const AIM_HELD: f32 = 0.5;
/// The title's view state accessor : the
/// view mode at `+0x98`, 2 = first person (the title's own test).
const VIEW_STATE: usize = 0x0507_3c20;
const VIEW_STATE_CODE: [u8; 0x1d] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0xa7, 0x00, 0x00, 0x00, 0x84, 0xc0, 0x74, 0x09, 0x48, 0x83, 0xc4, 0x28, 0xe9, 0x0a,
    0x00, 0x00, 0x00, 0x31, 0xc0, 0x48, 0x83, 0xc4, 0x28, 0xc3,
];
const VIEW_MODE_AT: usize = 0x98;
const VIEW_FIRST_PERSON: u32 = 2;

fn first_person(base: usize) -> bool {
    // SAFETY: the title's accessor (its bytes were compared), which takes
    // nothing, on the camera's thread like the title's own calls.
    let state = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> usize>(base + VIEW_STATE)() };
    // SAFETY: the view state it returned, through a guarded copy.
    state != 0 && unsafe { crate::memcheck::read::<u32>(state + VIEW_MODE_AT) } == Some(VIEW_FIRST_PERSON)
}

/// The title's setting for this update, per axis, 0 to 1.
fn sensitivity(held: &ReadBindings, base: usize) -> [f32; 2] {
    // The title's camera picks the aim pair itself; the action only while no
    // camera step was seen lately.
    let aiming = crate::mousesens::camera_aiming()
        .unwrap_or_else(|| read_look(held, base, AIM_HANDLE).is_some_and(|a| a.value > AIM_HELD));
    crate::mousesens::sensitivity(aiming, first_person(base))
}

// ---------------------------------------------------------------------------
// The look node.
// ---------------------------------------------------------------------------

type NodeFn = unsafe extern "C" fn(usize);

/// The look actions hold a stick's position in this context
/// (`keymap_mouse_axes.tsv` `position-click`): as a mouse motion it would
/// turn the camera on and on, so the title's stick code runs.
fn look_takes_title_stick(position_context: u32) -> bool {
    crate::inputrules::look_is_position(position_context)
}

/// The nodes that took the mouse, each with the mapper update it took last.
struct Taken([(usize, u64); 32]);

impl Taken {
    /// `node` takes this `update`'s motion; false when it had it already.
    fn take(&mut self, node: usize, update: u64) -> bool {
        if let Some((_, at)) = self.0.iter_mut().find(|(n, _)| *n == node) {
            return std::mem::replace(at, update) != update;
        }
        // The node that took nothing for the longest time goes.
        if let Some(oldest) = self.0.iter_mut().min_by_key(|(_, at)| *at) {
            *oldest = (node, update);
        }
        true
    }
}

static TAKEN: Mutex<Taken> = Mutex::new(Taken([(0, 0); 32]));

/// In place of [`NODE_UPDATE`].
unsafe extern "C" fn node_hook(node: usize) {
    let mut done = false;
    if on() {
        guarded(|| done = mouse_turns(node).is_some());
    }
    if done {
        return;
    }
    let original = ORIGINAL_NODE.load(Ordering::Acquire);
    // SAFETY: the loader stored the moved entry of `NODE_UPDATE` before the
    // hook could be reached; its own argument.
    unsafe { std::mem::transmute::<usize, NodeFn>(original)(node) };
}

/// Writes the node's output for the mouse; `None`: nothing written, the
/// title's code is to run.
fn mouse_turns(node: usize) -> Option<()> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || node == 0 || !active() {
        return None;
    }
    // SAFETY: the node the title passes to the hooked function, through
    // guarded copies.
    let (vtable, deps, input, output) = unsafe {
        (
            crate::memcheck::read::<usize>(node)?,
            crate::memcheck::read::<u32>(node + NODE_DEPS)?,
            crate::memcheck::read::<usize>(node + NODE_INPUT)?,
            crate::memcheck::read::<usize>(node + NODE_OUTPUT)?,
        )
    };
    // Its class and its place in its look block, before any write.
    if vtable != base + NODE_VTABLE
        || deps == 0
        || output != node.wrapping_sub(NODE_IN_BLOCK)
        || input != output.wrapping_add(BLOCK_INPUT)
    {
        return None;
    }
    let Some(held) = crate::input_state::read_bindings() else {
        // The player set a key just now: the camera rests for this update.
        return write_turn(node, output, (0.0, 0.0), 0.0);
    };
    let (lr, ud) = (read_look(&held, base, LOOK_LR_HANDLE)?, read_look(&held, base, LOOK_UD_HANDLE)?);
    if !mouse_class(lr.source) && !mouse_class(ud.source) {
        return None;
    }
    if look_takes_title_stick(crate::inputcontexts::position_axis_context()) {
        return None;
    }
    let (mut turn, mut length) = ((0.0, 0.0), 0.0);
    // The flight mouse gives no turn and no look: the camera follows the
    // aircraft.
    if !crate::vehicle::flight_mouse_active() {
        length = lr.value.hypot(ud.value);
        if !length.is_finite() {
            return None;
        }
        let mine = TAKEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(node, crate::input_state::mapper_updates());
        if mine {
            turn = angles(lr.value, ud.value, sensitivity(&held, base));
        }
    }
    write_turn(node, output, turn, length)
}

/// The node's output for this update, in place of the title's own code.
fn write_turn(node: usize, output: usize, turn: (f32, f32), length: f32) -> Option<()> {
    // SAFETY: the node and its look block, whose class and layout
    // [`mouse_turns`] just compared, on the camera's thread, where the title
    // writes these fields itself; each write is refused when its page is gone.
    unsafe {
        (crate::memcheck::write(output, [turn.0, turn.1, 0.0, 0.0])
            && crate::memcheck::write(node + NODE_LAST_INPUT, [0.0f32; 4])
            && crate::memcheck::write(node + NODE_LENGTH, [length, 0.0, 0.0, 0.0]))
        .then_some(())
    }
}

// ---------------------------------------------------------------------------
// The follow camera's auto-center.
// ---------------------------------------------------------------------------

type LookTestFn = unsafe extern "C" fn(usize, usize) -> u8;
type TimerFn = unsafe extern "C" fn(usize);

/// When the mouse last moved, in [`now_us`] (0: never).
static LAST_MOTION_US: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Set by the look test inside one call of [`TIMER`]: the mouse holds
    /// the camera this update.
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// The mouse moved in this mapper update (`crate::nativekbm`).
pub(crate) fn note_motion() {
    LAST_MOTION_US.store(now_us().max(1), Ordering::Relaxed);
}

/// The last motion is less than `hold_us` old (0: there was none).
fn within_hold(now_us: u64, last_us: u64, hold_us: u64) -> bool {
    last_us != 0 && now_us.checked_sub(last_us).is_some_and(|ago| ago < hold_us)
}

/// In place of [`LOOK_TEST`] (`rcx` = look block, `rdx` = camera settings).
unsafe extern "C" fn look_test_hook(block: usize, cfg: usize) -> u8 {
    let original = ORIGINAL_LOOK_TEST.load(Ordering::Acquire);
    // SAFETY: the loader stored the moved entry of `LOOK_TEST` before the
    // hook could be reached; its own arguments.
    let looked = unsafe { std::mem::transmute::<usize, LookTestFn>(original)(block, cfg) };
    let mut answer = looked;
    if on() {
        guarded(|| answer = u8::from(player_looks(looked & 1 != 0)));
    }
    answer
}

/// Whether the player looks around, the title having said `looked`.
fn player_looks(looked: bool) -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !active() {
        return looked;
    }
    if crate::vehicle::flight_mouse_active() {
        // The look actions carry the aircraft's stick then: only a pad looks.
        let Some(held) = crate::input_state::read_bindings() else { return false };
        let mouse = [LOOK_LR_HANDLE, LOOK_UD_HANDLE]
            .into_iter()
            .any(|h| read_look(&held, base, h).is_some_and(|l| mouse_class(l.source)));
        return looked && !mouse;
    }
    let held = within_hold(now_us(), LAST_MOTION_US.load(Ordering::Relaxed), *HOLD_US);
    HELD.with(|h| h.set(held));
    looked || held
}

/// In place of [`TIMER`] (`rcx` = the follow helper).
unsafe extern "C" fn timer_hook(follow: usize) {
    HELD.with(|h| h.set(false));
    let original = ORIGINAL_TIMER.load(Ordering::Acquire);
    // SAFETY: the loader stored the moved entry of `TIMER` before the hook
    // could be reached; its own argument.
    unsafe { std::mem::transmute::<usize, TimerFn>(original)(follow) };
    if HELD.with(|h| h.replace(false)) {
        guarded(|| keep_heading(follow));
    }
}

/// The weight of the title's own "do not recenter" for this update.
fn keep_heading(follow: usize) {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the helper the title passed to the hooked function, whose class
    // is compared before its weight is read and written, on the camera's
    // thread right after the title's own update of it.
    unsafe {
        if crate::memcheck::read::<usize>(follow) == Some(base + FOLLOW_VTABLE)
            && crate::memcheck::read::<f32>(follow + FOLLOW_WEIGHT).is_some_and(|w| w < FOLLOW_FREE)
        {
            crate::memcheck::write(follow + FOLLOW_WEIGHT, FOLLOW_FREE);
        }
    }
}

// ---------------------------------------------------------------------------
// The plan.
// ---------------------------------------------------------------------------

/// The camera's look by the mouse.
pub(crate) const PART: Part = Part { name: "mouse look", plan, placed };

fn plan(_image: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the look node's update", NODE_UPDATE, &NODE_CODE);
    set.expect("an action's value", ACTION_VALUE, &ACTION_VALUE_CODE);
    set.expect("the actions' reader", READER_REF, &READER_REF_CODE);
    set.expect("the look actions", LOOK_REF, &LOOK_REF_CODE);
    set.expect("the aim action", AIM_REF, &AIM_REF_CODE);
    set.expect("the view state", VIEW_STATE, &VIEW_STATE_CODE);
    set.expect("the follow camera's look test", LOOK_TEST, &LOOK_TEST_CODE);
    set.expect("the look test's call", LOOK_TEST_CALL, &LOOK_TEST_CALL_CODE);
    set.expect("the auto-center", TIMER, &TIMER_CODE);
    for (what, at, len) in [
        ("the actions", ACTIONS, 8),
        ("the input user", USER, 1),
        ("the read options", READ_OPTIONS, 4),
        ("the look handles", LOOK_LR_HANDLE, LOOK_UD_HANDLE + 4 - LOOK_LR_HANDLE),
        ("the aim handle", AIM_HANDLE, 4),
        ("the look node's class", NODE_VTABLE, 8),
        ("the follow helper's class", FOLLOW_VTABLE, 8),
    ] {
        set.within(what, at, len);
    }
    let node = node_hook as *const () as usize;
    let look_test = look_test_hook as *const () as usize;
    let timer = timer_hook as *const () as usize;
    set.detour("the look node's update", NODE_UPDATE, &NODE_PROLOGUE, &[], node, &ORIGINAL_NODE);
    set.detour("the follow camera's look test", LOOK_TEST, &LOOK_TEST_PROLOGUE, &[], look_test, &ORIGINAL_LOOK_TEST);
    set.detour("the auto-center", TIMER, &TIMER_PROLOGUE, &[], timer, &ORIGINAL_TIMER);
    Ok(())
}

fn placed(image: &Image) {
    LazyLock::force(&HOLD_US);
    BASE.store(image.base, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only where the look actions carry the centred stick does the node run
    /// the title's stick code.
    #[test]
    fn the_title_stick_runs_only_where_the_look_is_a_position() {
        assert!(look_takes_title_stick(0xc8a2_cac4));
        assert!(look_takes_title_stick(0xa21d_5243));
        for other in [0, 0xf4fd_c93b, 0xd8f9_e406, 0xf5a6_38b9] {
            assert!(!look_takes_title_stick(other), "{other:08X}");
        }
    }

    #[test]
    fn the_hold_ends_after_its_time() {
        let hold = HOLD_MS * 1000;
        assert!(!within_hold(10_000_000, 0, hold), "the mouse never moved");
        assert!(within_hold(10_000_000, 10_000_000, hold));
        assert!(within_hold(10_000_000 + hold - 1, 10_000_000, hold));
        assert!(!within_hold(10_000_000 + hold, 10_000_000, hold));
        // A stamp another thread wrote after `now` was read.
        assert!(!within_hold(5, 10, hold));
    }

    #[test]
    fn keys_mouse_and_cursor_are_the_mouse_class() {
        for param in [0x0d, 0x1000, 0x100a, 0x2001] {
            assert!(mouse_class((param << 8) | 1), "{param:#x}");
        }
        for param in [0x3000, 0x3013] {
            assert!(!mouse_class(param << 8), "{param:#x}");
        }
        assert!(!mouse_class(NO_SOURCE));
    }

    /// One count is the same angle whatever else came with it, against the
    /// mouse's way, and more with a higher setting.
    #[test]
    fn a_count_is_a_fixed_angle() {
        let (h, p) = angles(UNIT, UNIT, [0.0, 0.0]);
        assert!((h + (250.0f32 / 127.0 / 60.0).to_radians()).abs() < 1e-9, "{h}");
        assert!((p + (190.0f32 / 127.0 / 60.0).to_radians()).abs() < 1e-9, "{p}");
        let (h10, _) = angles(10.0 * UNIT, 0.0, [0.0, 0.0]);
        assert!((h10 - 10.0 * h).abs() < 1e-8, "no curve");
        let (fast, _) = angles(UNIT, 0.0, [1.0, 0.0]);
        assert!((fast / h - 1080.6 / 250.0).abs() < 1e-4);
        assert_eq!(angles(0.0, 0.0, [0.5, 0.5]), (0.0, 0.0));
    }

    #[test]
    fn a_node_takes_an_update_once() {
        let mut t = Taken([(0, 0); 32]);
        assert!(t.take(1, 7));
        assert!(!t.take(1, 7), "called twice in one update");
        assert!(t.take(2, 7), "another node");
        assert!(t.take(1, 8));
        for node in 3..40 {
            assert!(t.take(node, 9));
        }
        assert!(!t.take(39, 9), "the newest is kept");
    }

    /// A new key frees what the title's bindings point into until they are
    /// made again: the camera reads nothing then, and no key goes in while it
    /// reads.
    #[test]
    fn the_camera_rests_while_a_new_key_goes_in() {
        use crate::input_state::{change_bindings, read_bindings, set_keyboard_attached};
        const BLOCK: usize = 0x1_0000;
        const NODE: usize = BLOCK + NODE_IN_BLOCK;
        let _lock = crate::testtitle::test_lock();
        let title = crate::testtitle::Title::new();
        title.put(BLOCK, [9.0f32; 4]);
        title.put(NODE, title.base + NODE_VTABLE);
        title.put(NODE + NODE_DEPS, 1u32);
        title.put(NODE + NODE_INPUT, title.base + BLOCK + BLOCK_INPUT);
        title.put(NODE + NODE_OUTPUT, title.base + BLOCK);
        // No look action has a handle yet: its reader stops there.
        for (at, size) in [(LOOK_LR_HANDLE, 4), (LOOK_UD_HANDLE, 4), (USER, 1), (ACTIONS, 8), (READ_OPTIONS, 4)] {
            (0..size).for_each(|i| title.put(at + i, 0u8));
        }
        let _on = crate::nativekbm::on_in_this_test();
        set_keyboard_attached(true);
        BASE.store(title.base, Ordering::Release);
        let node = title.base + NODE;
        let changing = change_bindings().expect("nobody reads them");
        let rested = mouse_turns(node);
        // SAFETY: the test's own page.
        let turn = unsafe { ((title.base + BLOCK) as *const [f32; 4]).read() };
        drop(changing);
        let after = mouse_turns(node);
        let reading = read_bindings();
        let key_waits = change_bindings().is_none();
        drop(reading);
        BASE.store(0, Ordering::Release);
        set_keyboard_attached(false);
        assert_eq!((rested, turn), (Some(()), [0.0; 4]));
        assert_eq!(after, None, "read again: the title's own code runs, as no mouse moved it");
        assert!(key_waits);
    }

    #[test]
    fn the_node_sits_in_its_block() {
        // The block reads the node's length at `+0x3c0`.
        assert_eq!(NODE_IN_BLOCK + NODE_LENGTH, 0x3c0);
        assert!(NODE_LENGTH + 0x10 <= NODE_SIZE);
    }
}
