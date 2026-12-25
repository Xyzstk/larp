//! The title's side of the native mode's prompts.
//!
//! `larp_game::prompts::native` picks and draws the icons, where the title
//! turns a prompt's text into icon numbers. What is left is here:
//!
//! - an icon the title frames with its round hold ring gets a round cap
//!   ([`draw_hook`]);
//! - when the player goes from pad to keyboard or back, or binds a key, the
//!   prompts on screen are built again: the title's prompt list is told it
//!   changed, and each text that drew icons is laid out once more
//!   ([`device_hook`], [`update_entry`]);
//! - the title announces a change of device only for the pad, so the
//!   change to the keyboard is announced the way it does it;
//! - the stick panels of a few minigames set their picture by a fixed number
//!   ([`stick_panel_hook`]).
//!
//! While a pad is in use every icon number goes through as the title gave
//! it. Addresses are offsets in build 1.0.2.1.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
#[cfg(feature = "diagnostics")]
use std::sync::{Arc, OnceLock, Weak, atomic::AtomicU64};

use larp_game::prompts::native::{self, Direction, KeyRow, Sources, Stick};
use larp_loader::HookSet;

use crate::carryprobe;
use crate::firstbinding;
use crate::fishing_mouse;
use crate::inputrules::{self, AxisMode, MouseAxis};
use crate::keymap::{self, Dir};
use crate::memcheck;
use crate::nativekbm::{Image, Part, guarded, on, ui};
use crate::promptwatch::{self, Built, Watcher};

/// Draws a list of input icons.
const DRAW: usize = 0x02a5_2d80;
const DRAW_DISPLACED: usize = 6;
const DRAW_CODE: [u8; 0x13] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xe8,
    0x00, 0x00, 0x00,
];
/// Lays a text element out: (element, `&mut u32` of what to lay out).
const LAYOUT: usize = 0x0059_13a0;
const LAYOUT_DISPLACED: usize = 5;
const LAYOUT_CODE: [u8; 0x20] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x48, 0x48, 0x8d, 0xb9, 0xc8, 0x00, 0x00, 0x00,
    0x48, 0x8d, 0x05, 0x89, 0x56, 0xd8, 0x05, 0x4c, 0x8d, 0x74, 0x24, 0x28, 0x48, 0x89, 0xcb, 0x48,
];
/// Inside an element's update, which runs every frame: from the read of the
/// flags that ask for a layout (`mov edi, [rcx+0x14c]`, the element in `rcx`)
/// to the write of those left.
const ELEMENT_UPDATE: usize = 0x0530_d7c8;
const ELEMENT_UPDATE_DISPLACED: usize = 6;
const ELEMENT_FLAGS: usize = 0x14c;
const ELEMENT_UPDATE_CODE: [u8; 0x70] = [
    0x8b, 0xb9, 0x4c, 0x01, 0x00, 0x00, 0x85, 0xff, 0x75, 0x08, 0x48, 0x83, 0xc4, 0x30, 0x5b, 0x5f,
    0x5e, 0xc3, 0x48, 0x89, 0xcb, 0x8b, 0x89, 0x48, 0x01, 0x00, 0x00, 0xe8, 0x18, 0x0a, 0x00, 0x00,
    0x84, 0xc0, 0x75, 0x2c, 0x80, 0xbb, 0x55, 0x01, 0x00, 0x00, 0x00, 0x75, 0xdd, 0x48, 0x89, 0xd8,
    0x40, 0xf6, 0xc7, 0x01, 0x75, 0x3c, 0x40, 0xf6, 0xc7, 0x20, 0x74, 0xce, 0x48, 0x89, 0xc1, 0x48,
    0x89, 0xc6, 0xe8, 0x81, 0x43, 0x28, 0xfb, 0x80, 0xa6, 0x4c, 0x01, 0x00, 0x00, 0xdf, 0xeb, 0xba,
    0x48, 0x8d, 0x74, 0x24, 0x2c, 0x48, 0x89, 0xd9, 0x48, 0x89, 0xf2, 0xc7, 0x06, 0xff, 0xff, 0xff,
    0xff, 0xe8, 0x72, 0x3b, 0x28, 0xfb, 0x8b, 0x06, 0xf7, 0xd0, 0x89, 0x83, 0x4c, 0x01, 0x00, 0x00,
];
/// Announces a change of the device in use, once a frame.
const DEVICE_EVENT: usize = 0x0085_ea30;
const DEVICE_EVENT_DISPLACED: usize = 5;
/// Up to and including the send of the event and the write of
/// [`ANNOUNCED_DEVICE`].
const DEVICE_EVENT_CODE: [u8; 0x14e] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0xe8, 0x52, 0x9a, 0xb2, 0xff, 0x84, 0xc0,
    0x0f, 0x84, 0xef, 0x00, 0x00, 0x00, 0xe8, 0x35, 0xd0, 0x5e, 0x04, 0x69, 0x0d, 0xa3, 0x0a, 0xe7,
    0x06, 0xe8, 0x03, 0x00, 0x00, 0x89, 0xc6, 0x2b, 0x05, 0x6b, 0x02, 0x06, 0x06, 0x39, 0xc8, 0x0f,
    0x82, 0xd0, 0x00, 0x00, 0x00, 0x8b, 0x3d, 0xa9, 0xc6, 0x31, 0x0a, 0x89, 0xf8, 0xc1, 0xe8, 0x08,
    0xa9, 0x00, 0xe0, 0x00, 0x00, 0x0f, 0x84, 0xba, 0x00, 0x00, 0x00, 0x40, 0x80, 0xff, 0x1f, 0x0f,
    0x87, 0xfb, 0x00, 0x00, 0x00, 0x89, 0xf8, 0x48, 0x8d, 0x0d, 0x3a, 0x2a, 0x25, 0x09, 0x83, 0xe0,
    0x1f, 0x48, 0x83, 0x3c, 0xc1, 0x00, 0x0f, 0x84, 0xe4, 0x00, 0x00, 0x00, 0x89, 0xf9, 0xe8, 0x8d,
    0xbd, 0xee, 0xff, 0x48, 0x89, 0xc3, 0x4c, 0x8d, 0x74, 0x24, 0x34, 0x48, 0x89, 0xda, 0x4c, 0x89,
    0xf1, 0xe8, 0x2a, 0x02, 0x00, 0x00, 0x41, 0x8b, 0x06, 0x89, 0xf1, 0x2b, 0x0d, 0x0b, 0x02, 0x06,
    0x06, 0x48, 0x89, 0x44, 0x24, 0x28, 0x3b, 0x0d, 0x64, 0x0a, 0xe7, 0x06, 0x76, 0x0d, 0x80, 0x3d,
    0xf0, 0x01, 0x06, 0x06, 0x00, 0x0f, 0x84, 0xac, 0x00, 0x00, 0x00, 0x40, 0x80, 0xff, 0xff, 0x74,
    0x33, 0x48, 0x85, 0xdb, 0x74, 0x2e, 0x48, 0x89, 0xd9, 0xe8, 0x32, 0x01, 0x00, 0x00, 0x48, 0x85,
    0xc0, 0x74, 0x10, 0x48, 0x89, 0xc1, 0xe8, 0x55, 0x02, 0x00, 0x00, 0x84, 0xc0, 0x0f, 0x85, 0xe4,
    0x00, 0x00, 0x00, 0x48, 0x89, 0xd9, 0xe8, 0x85, 0x01, 0x00, 0x00, 0x48, 0x85, 0xc0, 0x0f, 0x85,
    0x98, 0x00, 0x00, 0x00, 0x8a, 0x05, 0xaa, 0x01, 0x06, 0x06, 0x40, 0x80, 0xff, 0xff, 0x0f, 0x94,
    0xc1, 0x40, 0x38, 0xf8, 0x0f, 0x94, 0xc2, 0x08, 0xca, 0x80, 0xfa, 0x01, 0x75, 0x11, 0x40, 0x88,
    0x3d, 0x8f, 0x01, 0x06, 0x06, 0x48, 0x83, 0xc4, 0x38, 0x5b, 0x5f, 0x5e, 0x41, 0x5e, 0xc3, 0x83,
    0x3d, 0x82, 0x01, 0x06, 0x06, 0x00, 0x75, 0x10, 0xb9, 0x03, 0x40, 0xaa, 0x84, 0xe8, 0xce, 0x02,
    0x00, 0x00, 0x8a, 0x05, 0x6c, 0x01, 0x06, 0x06, 0x40, 0x38, 0xf8, 0x74, 0x14, 0x4c, 0x8d, 0x44,
    0x24, 0x28, 0xb9, 0x68, 0xfd, 0xbc, 0xce, 0x31, 0xd2, 0x45, 0x31, 0xc9, 0xe8, 0x8f, 0x07, 0x53,
    0x00, 0x40, 0x88, 0x3d, 0x4c, 0x01, 0x06, 0x06, 0x89, 0x35, 0x4a, 0x01, 0x06, 0x06,
];
/// Whether a user is signed in to play.
const ENGAGED: usize = 0x0038_84a0;
const ENGAGED_CODE: [u8; 0x22] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0x67, 0x01, 0xee, 0x04, 0xa8, 0xfc, 0x75, 0x0e, 0x83, 0xe0, 0x03,
    0x89, 0xc1, 0x48, 0x83, 0xc4, 0x28, 0xe9, 0x55, 0x11, 0xea, 0x04, 0x31, 0xc0, 0x48, 0x83, 0xc4,
    0x28, 0xc3,
];
/// A device's object by its number.
const DEVICE_OBJECT: usize = 0x0074_a830;
const DEVICE_OBJECT_CODE: [u8; 0x41] = [
    0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x89, 0xcb, 0x48, 0x8d, 0x0d, 0x89, 0x6d, 0x36, 0x09, 0xe8,
    0xfc, 0xa2, 0x8b, 0xff, 0x80, 0xfb, 0x1f, 0x77, 0x10, 0x0f, 0xb6, 0xc3, 0x48, 0x8d, 0x0d, 0x75,
    0x6c, 0x36, 0x09, 0x48, 0x8b, 0x34, 0xc1, 0xeb, 0x02, 0x31, 0xf6, 0x48, 0x8d, 0x0d, 0x66, 0x6d,
    0x36, 0x09, 0xe8, 0x49, 0x32, 0x65, 0x04, 0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5e,
    0xc3,
];
/// The kind of a device: (out `u32`, object).
const DEVICE_KIND: usize = 0x0085_ece0;
const DEVICE_KIND_CODE: [u8; 0x6c] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x48, 0x85, 0xd2, 0x74, 0x3c, 0x48,
    0x89, 0xd1, 0x48, 0x89, 0xd3, 0xe8, 0x26, 0xff, 0xff, 0xff, 0x48, 0x89, 0xd9, 0x48, 0x89, 0xc7,
    0xe8, 0x8b, 0xff, 0xff, 0xff, 0x48, 0x85, 0xff, 0x74, 0x28, 0x48, 0x8b, 0x07, 0x48, 0x89, 0xf9,
    0xff, 0x50, 0x68, 0xb9, 0x3b, 0xbc, 0xa2, 0x49, 0x83, 0xf8, 0x06, 0x73, 0x25, 0x89, 0xc0, 0x48,
    0x8d, 0x0d, 0x5a, 0x64, 0x9a, 0x05, 0x8b, 0x0c, 0x81, 0xeb, 0x17, 0xb9, 0xeb, 0xfc, 0x8f, 0x2e,
    0xeb, 0x10, 0x48, 0x85, 0xc0, 0xb8, 0xeb, 0xfc, 0x8f, 0x2e, 0xb9, 0x69, 0xba, 0x73, 0x35, 0x0f,
    0x44, 0xc8, 0x89, 0x0e, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0x5f, 0x5e, 0xc3,
];
/// Sends an event: (event, 0, `&u64` argument, 0). [`DEVICE_EVENT_CODE`]
/// holds a call of it.
const SEND_EVENT: usize = 0x00d8_f300;
/// The event of a change of device.
const DEVICE_CHANGED: u32 = 0xcebc_fd68;
/// The number of the device announced last.
const ANNOUNCED_DEVICE: usize = 0x068b_ecc4;
/// 32 pointers to devices.
const DEVICES: usize = 0x09ab_14c8;
/// The last input: its source above the number of its device.
const LAST_INPUT: usize = 0x0ab7_b114;
const NO_DEVICE: u8 = 0xFF;

/// The data source of the menus' prompt list, and its function that says it
/// changed, which is also at `+0x20` of its table of functions.
const PROMPT_LIST: usize = 0x074d_bb28;
const PROMPT_LIST_VTABLE: usize = 0x0619_5cd0;
const PROMPT_LIST_BYTES: usize = 0xa4;
const PROMPT_LIST_CHANGED: usize = 0x0226_03d0;
const PROMPT_LIST_CHANGED_CODE: [u8; 15] =
    [0xf0, 0xff, 0x81, 0x9c, 0x00, 0x00, 0x00, 0xf0, 0xff, 0x81, 0xa0, 0x00, 0x00, 0x00, 0xc3];

/// Sets the stick picture of a minigame's panel: (panel, slot, icon).
const STICK_PANEL: usize = 0x0227_1c80;
const STICK_PANEL_DISPLACED: usize = 18;
const STICK_PANEL_CODE: [u8; 0x22] = [
    0x0f, 0xb6, 0xc2, 0x48, 0x8d, 0x04, 0x40, 0xc1, 0xe0, 0x04, 0x44, 0x89, 0x84, 0x01, 0xa8, 0x01,
    0x00, 0x00, 0xc7, 0x84, 0x01, 0xd4, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe9, 0xbe, 0x54,
    0x4b, 0x03,
];
const LEFT_STICK_ICON: u32 = 17;
const RIGHT_STICK_ICON: u32 = 26;

/// How long after its request a context counts as on: a prompt is built in
/// the frame that asks for its context.
const CONTEXT_FRESH_US: u64 = 250_000;

pub(crate) const PART: Part = Part { name: "prompts", plan, placed };

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_DRAW: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_LAYOUT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_ELEMENT_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_DEVICE_EVENT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_STICK_PANEL: AtomicUsize = AtomicUsize::new(0);

fn plan(image: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the drawing of icons", DRAW, &DRAW_CODE);
    set.expect("the layout of a text", LAYOUT, &LAYOUT_CODE);
    set.expect("the update of a text", ELEMENT_UPDATE, &ELEMENT_UPDATE_CODE);
    set.expect("the announcement of a device", DEVICE_EVENT, &DEVICE_EVENT_CODE);
    set.expect("the test for a signed-in user", ENGAGED, &ENGAGED_CODE);
    set.expect("the object of a device", DEVICE_OBJECT, &DEVICE_OBJECT_CODE);
    set.expect("the kind of a device", DEVICE_KIND, &DEVICE_KIND_CODE);
    set.expect("the change of the prompt list", PROMPT_LIST_CHANGED, &PROMPT_LIST_CHANGED_CODE);
    set.expect(
        "the functions of the prompt list",
        PROMPT_LIST_VTABLE + 0x20,
        &(image.base + PROMPT_LIST_CHANGED).to_le_bytes(),
    );
    set.expect("the picture of a stick panel", STICK_PANEL, &STICK_PANEL_CODE);
    set.within("the device announced last", ANNOUNCED_DEVICE, 1);
    set.within("the devices", DEVICES, 32 * size_of::<usize>());
    set.within("the last input", LAST_INPUT, size_of::<u32>());
    set.within("the prompt list", PROMPT_LIST, PROMPT_LIST_BYTES);
    for (what, at, displaced, hook, original) in [
        ("the drawing of icons", DRAW, &DRAW_CODE[..DRAW_DISPLACED], draw_hook as *const () as usize, &ORIGINAL_DRAW),
        ("the layout of a text", LAYOUT, &LAYOUT_CODE[..LAYOUT_DISPLACED], layout_hook as *const () as usize, &ORIGINAL_LAYOUT),
        (
            "the update of a text",
            ELEMENT_UPDATE,
            &ELEMENT_UPDATE_CODE[..ELEMENT_UPDATE_DISPLACED],
            update_entry as *const () as usize,
            &ORIGINAL_ELEMENT_UPDATE,
        ),
        (
            "the announcement of a device",
            DEVICE_EVENT,
            &DEVICE_EVENT_CODE[..DEVICE_EVENT_DISPLACED],
            device_hook as *const () as usize,
            &ORIGINAL_DEVICE_EVENT,
        ),
        (
            "the picture of a stick panel",
            STICK_PANEL,
            &STICK_PANEL_CODE[..STICK_PANEL_DISPLACED],
            stick_panel_hook as *const () as usize,
            &ORIGINAL_STICK_PANEL,
        ),
    ] {
        set.detour(what, at, displaced, &[], hook, original);
    }
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
    let answers = ui::Prompts {
        esc_option_now: firstbinding::option_on_esc,
        option_tested_within: firstbinding::option_tested_within,
        reel_icon_ready: native::turn_icon_ready,
        keyboard_shown: keyboard_in_use,
        keys_changed: || KEYS_CHANGED.store(true, Ordering::Release),
    };
    let watcher = Watcher {
        wants: |action| keymap::prompt_watched(action) || [fishing_mouse::X, fishing_mouse::Y].contains(&action),
        seen: prompt_built,
        shown_instead: |_| None,
    };
    if ui::PROMPTS.set(answers).is_err() || !promptwatch::watch(watcher) {
        tracing::warn!("prompts: another part answers for them, so keys do not follow the prompt on screen");
    }
}

/// Tells the key routes which prompt the title is building.
fn prompt_built(built: &Built) {
    if keymap::prompt_watched(built.action) {
        keymap::note_prompt_from(built.action, &built.text, (built.widget, built.world));
    }
    if let [first, second] = built.actions[..]
        && (built.widget != 0 || built.world != 0)
        && fishing_mouse::pair([first, second])
        && fishing_mouse::context_now()
    {
        keymap::note_fishing_prompt(built.widget, built.world);
    }
}

fn base() -> usize {
    BASE.load(Ordering::Acquire)
}

/// The keyboard or the mouse was used last, and the native mode's prompts
/// and key bindings are the ones to show and read.
pub(crate) fn keyboard_in_use() -> bool {
    crate::nativekbm::keyboard_mouse_in_use()
}

/// Has the prompts show the native mode's keys. Called once the mode is on
/// and before `larp_game::prompts::hook::install`.
pub fn show_keys() {
    larp_game::prompts::use_printed_signs(printed_signs());
    let rows = key_rows(&keymap::bindings_in_mapper());
    let count = rows.len();
    let sources = Sources {
        keyboard_in_use,
        contexts_on: || crate::inputcontexts::contexts_now(CONTEXT_FRESH_US),
        routed_key: |action| keymap::prompt_alias_on_screen(action).and_then(keymap::alias_key),
        with_click: |action, key| crate::menupointer::click_alternative_for(action, &[key]),
    };
    if native::use_native_keys(rows, sources) {
        tracing::info!(rows = count, "prompts: they follow the native key table");
    }
}

/// What the player's keyboard prints on the keys that hold signs.
fn printed_signs() -> Vec<(u8, char)> {
    larp_game::prompts::SIGN_KEYS
        .into_iter()
        .filter_map(|key| Some((key, crate::modules::gameinput::mouse::layout_char(key)?)))
        .collect()
}

const MOUSE_X: u32 = 0x100A;
const MOUSE_Y: u32 = 0x100B;

/// The key table as the prompts read it, with the mouse where it does what
/// the pad's right stick does. An axis that never had a key is left out: its
/// prompt keeps the title's stick, and `--` would say that nothing moves it.
fn key_rows(bindings: &[keymap::Binding]) -> Vec<KeyRow> {
    let moved_by_mouse = inputrules::mouse_axis_rows().iter().filter(|row| row.mode != AxisMode::Flight);
    let mouse_rows = moved_by_mouse.map(|row| KeyRow {
        keys: [Some(if row.axis == MouseAxis::X { MOUSE_X } else { MOUSE_Y }), None],
        ..mouse_row(crate::namehash::joaat(row.action), row.contexts.clone())
    });
    bindings.iter().filter_map(key_row).chain(mouse_rows).chain(carry_row(bindings)).collect()
}

/// The carry prompt, which `crate::carryprobe` gives a key of its own.
fn carry_row(bindings: &[keymap::Binding]) -> Option<KeyRow> {
    Some(KeyRow {
        action: carryprobe::CARRY_TOKEN_HASH,
        direction: None,
        keys: carryprobe::prompt_keys(bindings)?,
        contexts: Vec::new(),
        stick: None,
        buttons: Vec::new(),
        pad_sources: Vec::new(),
        menu: false,
    })
}

/// An action the mouse's movement does.
fn mouse_row(action: u32, contexts: Vec<u32>) -> KeyRow {
    KeyRow {
        action,
        direction: None,
        keys: [None; 2],
        contexts,
        stick: Some(Stick::Right),
        buttons: Vec::new(),
        pad_sources: Vec::new(),
        menu: false,
    }
}

fn key_row(binding: &keymap::Binding) -> Option<KeyRow> {
    let axis = binding.pad.split('/').next().unwrap_or_default();
    let stick = stick_of(axis);
    if stick.is_some() && binding.keys == [None; 2] {
        if binding.origin == "mouse" {
            let source = if axis == "PAD_RX" { MOUSE_X } else { MOUSE_Y };
            let row = mouse_row(binding.action_hash, binding.own_contexts.clone());
            return Some(KeyRow { keys: [Some(source), None], ..row });
        }
        if binding.defaults == [None; 2] {
            return None;
        }
    }
    let mut buttons: Vec<u32> = binding.buttons.iter().map(|name| crate::namehash::joaat(name)).collect();
    buttons.sort_unstable();
    buttons.dedup();
    Some(KeyRow {
        action: binding.action_hash,
        direction: match binding.dir {
            Dir::Up => Some(Direction::Up),
            Dir::Left => Some(Direction::Left),
            Dir::Down => Some(Direction::Down),
            Dir::Right => Some(Direction::Right),
            Dir::Button => None,
        },
        keys: binding.keys,
        contexts: binding.own_contexts.clone(),
        stick,
        buttons,
        pad_sources: binding.sources.clone(),
        menu: binding.group == "FrontendMenu",
    })
}

/// The stick of a pad axis.
fn stick_of(axis: &str) -> Option<Stick> {
    match axis {
        "PAD_LX" | "PAD_LY" => Some(Stick::Left),
        "PAD_RX" | "PAD_RY" => Some(Stick::Right),
        _ => None,
    }
}

/// The title has another key table than the prompts.
static KEYS_CHANGED: AtomicBool = AtomicBool::new(false);

/// Gives the prompts the title's key table when it got another one; `true`
/// when that changed what they show.
fn follow_key_table() -> bool {
    KEYS_CHANGED.swap(false, Ordering::AcqRel) && native::set_keys(key_rows(&keymap::bindings_in_mapper()))
}

// The hold ring.

/// The title's list of icons: six numbers, then counts, a pointer and flags.
type IconList = [u32; 12];
const ICONS: usize = 6;
const ICON_COUNT: usize = 6;
/// In the fifth argument of [`DRAW`]: the title puts its hold ring round the
/// icon.
const RINGED: u8 = 1;

type Draw =
    unsafe extern "system" fn(usize, usize, usize, usize, u8, u8, u8, u8, u8, usize, usize) -> usize;

/// The list with the round caps for its icons; `None` when none has one.
fn with_round_caps(list: &IconList, round: impl Fn(u32) -> Option<u32>) -> Option<IconList> {
    let count = usize::try_from(list[ICON_COUNT]).ok().filter(|count| (1..=ICONS).contains(count))?;
    let mut rounded = *list;
    for icon in &mut rounded[..count] {
        *icon = round(*icon).unwrap_or(*icon);
    }
    (rounded != *list).then_some(rounded)
}

/// In place of [`DRAW`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn draw_hook(
    this: usize,
    list: usize,
    a3: usize,
    a4: usize,
    ring: u8,
    a6: u8,
    a7: u8,
    a8: u8,
    a9: u8,
    a10: usize,
    a11: usize,
) -> usize {
    DREW.set(true);
    let mut rounded = None;
    if on() && ring & RINGED != 0 {
        guarded(|| {
            if keyboard_in_use() {
                // SAFETY: the caller's list, alive for this call.
                rounded = unsafe { memcheck::read::<IconList>(list) }
                    .and_then(|list| with_round_caps(&list, native::round_icon));
            }
        });
    }
    // The function reads the list and keeps no pointer to it.
    let list = rounded.as_ref().map_or(list, |list| list.as_ptr() as usize);
    // SAFETY: the detour stored the copy before the hook could run; the
    // title's own arguments, the list or our copy of it.
    unsafe {
        std::mem::transmute::<usize, Draw>(ORIGINAL_DRAW.load(Ordering::Acquire))(
            this, list, a3, a4, ring, a6, a7, a8, a9, a10, a11,
        )
    }
}

// Texts laid out again.

thread_local! {
    /// Icons were drawn in the layout this thread is in.
    static DREW: Cell<bool> = const { Cell::new(false) };
}

/// Texts remembered: more than a screen shows with icons in them.
const MOST_TEXTS: usize = 32;
/// The menus fill their lists after the frame of a change, so a text is laid
/// out at once and again this many frames later.
const SECOND_LAYOUT_FRAMES: u64 = 4;

const AT_ONCE: u32 = 1;
const LATER: u32 = 2;

/// A text element that drew icons. Its address is only compared with that of
/// an element the title is updating, never followed: the title may have
/// freed it. Another element at the same address is laid out once for
/// nothing.
#[derive(Clone, Copy)]
struct Text {
    element: usize,
    /// What the title asked for at its last layout with icons.
    flags: u32,
    /// Which of its two layouts it still has to get. It waits for them however
    /// long it is hidden: the title does not update it then.
    due: u32,
}

/// Behind a lock, as a text and what is due for it belong together whichever
/// threads the title lays out and updates its texts on.
struct Texts {
    texts: [Text; MOST_TEXTS],
    /// Where the next one goes: the oldest gives way.
    next: usize,
    /// The frame from which the later layout is due.
    later_from: u64,
}

static TEXTS: Mutex<Texts> = Mutex::new(Texts::new());

fn texts() -> MutexGuard<'static, Texts> {
    TEXTS.lock().unwrap_or_else(|e| e.into_inner())
}

impl Texts {
    const fn new() -> Self {
        Self { texts: [Text { element: 0, flags: 0, due: 0 }; MOST_TEXTS], next: 0, later_from: 0 }
    }

    fn find(&mut self, element: usize) -> Option<&mut Text> {
        self.texts.iter_mut().find(|text| text.element == element)
    }

    fn drew_icons(&mut self, element: usize, flags: u32) {
        if element == 0 || flags == 0 {
            return;
        }
        if let Some(text) = self.find(element) {
            text.flags = flags;
            return;
        }
        self.texts[self.next] = Text { element, flags, due: 0 };
        self.next = (self.next + 1) % MOST_TEXTS;
    }

    fn lay_out_again(&mut self, frame: u64) {
        self.later_from = frame.saturating_add(SECOND_LAYOUT_FRAMES);
        for text in self.texts.iter_mut().filter(|text| text.element != 0) {
            text.due = AT_ONCE | LATER;
        }
    }

    /// The flags to add to those of `element`, which is being updated.
    fn take_due(&mut self, element: usize, frame: u64) -> Option<u32> {
        let now = if frame >= self.later_from { AT_ONCE | LATER } else { AT_ONCE };
        let text = self.find(element).filter(|text| text.due & now != 0)?;
        text.due &= !now;
        Some(text.flags)
    }
}

#[cfg(feature = "diagnostics")]
static SLOW_PATH_COUNTERS: OnceLock<Mutex<Vec<Weak<AtomicU64>>>> = OnceLock::new();

#[cfg(feature = "diagnostics")]
thread_local! {
    static SLOW_PATH_COUNTER: Arc<AtomicU64> = {
        let counter = Arc::new(AtomicU64::new(0));
        SLOW_PATH_COUNTERS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&counter));
        counter
    };
}

#[cfg(feature = "diagnostics")]
fn count_slow_path() {
    SLOW_PATH_COUNTER.with(|counter| {
        counter.fetch_add(1, Ordering::Relaxed);
    });
}

/// Summed by the existing five-second GPU report; each drawing thread owns its counter.
#[cfg(feature = "diagnostics")]
pub(crate) fn report_slow_path() {
    let Some(counters) = SLOW_PATH_COUNTERS.get() else { return };
    let mut counters = counters.lock().unwrap_or_else(|e| e.into_inner());
    let mut calls = 0u64;
    counters.retain(|counter| {
        if let Some(counter) = counter.upgrade() {
            calls = calls.saturating_add(counter.swap(0, Ordering::Relaxed));
            true
        } else {
            false
        }
    });
    tracing::debug!(slow_path_calls = calls, "native prompts: element-update slow-path calls since last report");
}

/// The places of [`Gate`], one for each value of the hash's top byte.
const GATE_PLACES: usize = 256;
const GATE_HASH: u32 = 0x9E37_79B1;

/// The place of an element in [`Gate`]; [`update_entry`] works it out the same way.
fn gate_place(element: usize) -> usize {
    ((element as u32).wrapping_mul(GATE_HASH) >> 24) as usize
}

/// Which of the title's elements [`update_entry`] stops at: the texts that are
/// due and the few others with the same place. So a text shown again after a
/// long time gets its icons at its first update, and one that was freed, which
/// stays due, does not slow the rest of the interface down.
#[repr(C)]
struct Gate {
    /// A text is due.
    open: AtomicBool,
    /// 1: a text of this place is due.
    places: [AtomicU8; GATE_PLACES],
}
const _: () = assert!(std::mem::offset_of!(Gate, open) == 0);

/// Only the device hook writes it, once a frame.
static GATE: Gate = Gate::new();

impl Gate {
    const fn new() -> Self {
        Self { open: AtomicBool::new(false), places: [const { AtomicU8::new(0) }; GATE_PLACES] }
    }

    /// A place that stays due is never taken back in between.
    fn follow(&self, texts: &Texts) {
        let mut due = [0u8; GATE_PLACES];
        let mut open = false;
        for text in texts.texts.iter().filter(|text| text.due != 0) {
            due[gate_place(text.element)] = 1;
            open = true;
        }
        if !open && !self.open.load(Ordering::Relaxed) {
            return;
        }
        for (place, due) in self.places.iter().zip(due) {
            if place.load(Ordering::Relaxed) != due {
                place.store(due, Ordering::Relaxed);
            }
        }
        self.open.store(open, Ordering::Release);
    }
}

type Layout = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;

/// In place of [`LAYOUT`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn layout_hook(element: usize, mask: usize, a3: usize, a4: usize) -> usize {
    // SAFETY: the element being laid out, alive for this call.
    let flags = if on() { unsafe { memcheck::read::<u32>(element.wrapping_add(ELEMENT_FLAGS)) } } else { None };
    let outer = DREW.replace(false);
    // SAFETY: as in `draw_hook`.
    let given = unsafe {
        std::mem::transmute::<usize, Layout>(ORIGINAL_LAYOUT.load(Ordering::Acquire))(element, mask, a3, a4)
    };
    let drew = DREW.replace(outer);
    if drew && let Some(flags) = flags {
        guarded(|| texts().drew_icons(element, flags));
    }
    given
}

/// In place of the instruction at [`ELEMENT_UPDATE`], in the middle of the
/// title's function: every register the code after it may read is as it was.
/// The flags are not: the next instruction but one sets them. Runs for every
/// element of the interface, so nothing but a load and a jump is added while
/// no text is due, and a look at [`Gate`] while one is.
#[unsafe(naked)]
unsafe extern "system" fn update_entry() {
    core::arch::naked_asm!(
        "cmp byte ptr [rip + {gate}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {original}]",
        "2:",
        "push rax",
        "push rdx",
        "imul eax, ecx, {hash}",
        "shr eax, 24",
        "lea rdx, [rip + {gate}]",
        "cmp byte ptr [rdx + rax + {places}], 0",
        "pop rdx",
        "pop rax",
        "jne 3f",
        "jmp qword ptr [rip + {original}]",
        "3:",
        "push rbp",
        "mov rbp, rsp",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 136",
        "and rsp, -16",
        "movups [rsp + 32], xmm0",
        "movups [rsp + 48], xmm1",
        "movups [rsp + 64], xmm2",
        "movups [rsp + 80], xmm3",
        "movups [rsp + 96], xmm4",
        "movups [rsp + 112], xmm5",
        "call {updated}",
        "movups xmm0, [rsp + 32]",
        "movups xmm1, [rsp + 48]",
        "movups xmm2, [rsp + 64]",
        "movups xmm3, [rsp + 80]",
        "movups xmm4, [rsp + 96]",
        "movups xmm5, [rsp + 112]",
        "lea rsp, [rbp - 56]",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "pop rbp",
        "jmp qword ptr [rip + {original}]",
        gate = sym GATE,
        places = const std::mem::offset_of!(Gate, places),
        hash = const GATE_HASH as i32,
        original = sym ORIGINAL_ELEMENT_UPDATE,
        updated = sym element_updated,
    )
}

/// The title is about to read the flags of `element`.
///
/// # Safety
/// `element` is the element the title is updating on this thread.
unsafe extern "system" fn element_updated(element: usize) {
    let mut due = None;
    guarded(|| {
        #[cfg(feature = "diagnostics")]
        count_slow_path();
        due = texts().take_due(element, larp_gpu::frame::current());
    });
    let Some(flags) = due else { return };
    let at = element.wrapping_add(ELEMENT_FLAGS);
    // SAFETY: the flags of a live element, which this thread is updating.
    unsafe {
        if let Some(now) = memcheck::read::<u32>(at) {
            memcheck::write(at, now | flags);
        }
    }
}

// A change of device.

type DeviceEvent = unsafe extern "system" fn();
type Engaged = unsafe extern "system" fn() -> u8;
type DeviceObject = unsafe extern "system" fn(u32) -> usize;
type DeviceKind = unsafe extern "system" fn(*mut u32, usize);
type SendEvent = unsafe extern "system" fn(u32, usize, *const u64, usize) -> usize;
type ListChanged = unsafe extern "system" fn(usize);

/// The device of the frame before; above a byte: none yet.
static DEVICE_BEFORE: AtomicU32 = AtomicU32::new(u32::MAX);

/// One frame's look at the device in use.
#[derive(Clone, Copy, Debug)]
struct DeviceStep {
    /// The device of the frame before.
    before: Option<u8>,
    now: u8,
    /// The title announced a device in this frame.
    title_did: bool,
    /// The title's list has the device.
    listed: bool,
    engaged: bool,
    /// The last input is a key or a mouse button, which the title never
    /// announces a device for.
    by_key: bool,
}

impl DeviceStep {
    fn changed(&self) -> bool {
        self.now != NO_DEVICE && self.before.is_some_and(|before| before != self.now)
    }

    /// The title leaves this change without an announcement.
    fn announce(&self) -> bool {
        self.changed() && !self.title_did && self.listed && (self.by_key || !self.engaged)
    }
}

/// In place of [`DEVICE_EVENT`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn device_hook() {
    // SAFETY: as in `draw_hook`.
    let title_event =
        || unsafe { std::mem::transmute::<usize, DeviceEvent>(ORIGINAL_DEVICE_EVENT.load(Ordering::Acquire))() };
    if !on() {
        return title_event();
    }
    let base = base();
    // SAFETY: a byte of the image, checked to lie in it.
    let announced = || unsafe { memcheck::read::<u8>(base + ANNOUNCED_DEVICE) };
    let before = announced();
    title_event();
    let after = announced();
    // SAFETY: the title's thread for this work, right after its own.
    guarded(|| unsafe { follow_device(base, before, after) });
}

/// Has what is on screen follow a change of device or of the key table.
/// `before` and `after`: the device announced last, around the title's own
/// work.
///
/// # Safety
/// Called from [`DEVICE_EVENT`]'s hook, with the image at `base`.
unsafe fn follow_device(base: usize, before: Option<u8>, after: Option<u8>) {
    // SAFETY: a value of the image, checked to lie in it.
    let Some(last) = (unsafe { memcheck::read::<u32>(base + LAST_INPUT) }) else { return };
    let now = (last & 0xFF) as u8;
    let mut step = DeviceStep {
        before: u8::try_from(DEVICE_BEFORE.swap(u32::from(now), Ordering::Relaxed)).ok(),
        now,
        title_did: before != after && after != Some(NO_DEVICE),
        listed: false,
        engaged: false,
        by_key: (last >> 8) & 0xE000 == 0,
    };
    let rebound = follow_key_table();
    if step.changed() || rebound {
        // SAFETY: the title's thread for this work, after its own.
        unsafe { prompt_list_changed(base) };
        texts().lay_out_again(larp_gpu::frame::current());
    }
    GATE.follow(&texts());
    if !step.changed() {
        return;
    }
    // SAFETY: the title's functions, whose code was compared before the hook
    // went in, called where the title calls them.
    unsafe {
        step.listed = now < 32
            && memcheck::read::<usize>(base + DEVICES + usize::from(now) * size_of::<usize>()).is_some_and(|at| at != 0);
        step.engaged = std::mem::transmute::<usize, Engaged>(base + ENGAGED)() != 0;
        if step.announce() {
            announce_device(base, now);
        }
    }
}

/// Announces `device` as [`DEVICE_EVENT`] does.
///
/// # Safety
/// Called from its hook, with the image at `base`.
unsafe fn announce_device(base: usize, device: u8) {
    // SAFETY: the calls of the title's function, in its order; the last is
    // the byte it writes itself after them, on this thread.
    unsafe {
        let object = std::mem::transmute::<usize, DeviceObject>(base + DEVICE_OBJECT)(u32::from(device));
        let mut kind = 0u32;
        std::mem::transmute::<usize, DeviceKind>(base + DEVICE_KIND)(&raw mut kind, object);
        let argument = u64::from(kind);
        std::mem::transmute::<usize, SendEvent>(base + SEND_EVENT)(DEVICE_CHANGED, 0, &raw const argument, 0);
        memcheck::write(base + ANNOUNCED_DEVICE, device);
    }
    tracing::debug!(device, "prompts: a change of device announced to the title");
}

/// Tells the menus' prompt list that it changed, once the title made it.
///
/// # Safety
/// Called on the title's thread, with the image at `base`.
unsafe fn prompt_list_changed(base: usize) {
    let list = base + PROMPT_LIST;
    // SAFETY: the list lies in the image; its function was compared and is
    // given the object it is for.
    unsafe {
        if memcheck::read::<usize>(list) == Some(base + PROMPT_LIST_VTABLE) {
            std::mem::transmute::<usize, ListChanged>(base + PROMPT_LIST_CHANGED)(list);
        }
    }
}

// The minigames' stick panels.

type StickPanel = unsafe extern "system" fn(usize, u32, u32, usize) -> usize;

/// In place of [`STICK_PANEL`].
///
/// # Safety
/// The title's call.
unsafe extern "system" fn stick_panel_hook(panel: usize, slot: u32, icon: u32, a4: usize) -> usize {
    let stick = match icon {
        LEFT_STICK_ICON => Some(Stick::Left),
        RIGHT_STICK_ICON => Some(Stick::Right),
        _ => None,
    };
    let mut shown = None;
    if on() {
        guarded(|| shown = stick.and_then(native::stick_icon));
    }
    let icon = shown.unwrap_or(icon);
    // SAFETY: as in `draw_hook`; only the icon's number can differ.
    unsafe {
        std::mem::transmute::<usize, StickPanel>(ORIGINAL_STICK_PANEL.load(Ordering::Acquire))(panel, slot, icon, a4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ringed_list_gets_the_round_caps_there_are() {
        let list: IconList = [1024, 7, 1025, 99, 0, 0, 3, 0, 0xAB, 0xCD, 0, 0x0102_0304];
        let round = |icon| (icon >= 1024).then_some(icon + 1000);
        assert_eq!(
            with_round_caps(&list, round),
            Some([2024, 7, 2025, 99, 0, 0, 3, 0, 0xAB, 0xCD, 0, 0x0102_0304]),
            "only the icons counted, and nothing else of the list"
        );
        assert_eq!(with_round_caps(&list, |_| None), None);
    }

    #[test]
    fn a_list_with_an_impossible_count_goes_through() {
        for count in [0, 7, u32::MAX] {
            let mut list: IconList = [1024; 12];
            list[ICON_COUNT] = count;
            assert_eq!(with_round_caps(&list, |icon| Some(icon + 1)), None, "{count}");
        }
    }

    /// [`update_entry`] stops at `element`.
    fn stops_at(gate: &Gate, element: usize) -> bool {
        gate.open.load(Ordering::Relaxed) && gate.places[gate_place(element)].load(Ordering::Relaxed) != 0
    }

    /// One frame of the game: the device hook, then the text's update.
    fn frame(texts: &mut Texts, gate: &Gate, frame: u64, element: usize) -> Option<u32> {
        gate.follow(texts);
        stops_at(gate, element).then(|| texts.take_due(element, frame)).flatten()
    }

    #[test]
    fn a_text_with_icons_is_laid_out_at_once_and_once_more() {
        let (mut texts, gate) = (Texts::new(), Gate::new());
        texts.drew_icons(0x1000, 0x21);
        assert_eq!(texts.take_due(0x1000, 5), None, "nothing changed yet");
        texts.lay_out_again(10);
        assert_eq!(frame(&mut texts, &gate, 10, 0x2000), None, "a text without icons");
        let laid_out: Vec<_> = (10..100).filter(|&n| frame(&mut texts, &gate, n, 0x1000) == Some(0x21)).collect();
        assert_eq!(laid_out, [10, 14]);
        assert!(!gate.open.load(Ordering::Relaxed), "nothing is left to look for");
        assert!(gate.places.iter().all(|place| place.load(Ordering::Relaxed) == 0));
    }

    #[test]
    fn a_frame_number_left_out_costs_no_layout() {
        let (mut texts, gate) = (Texts::new(), Gate::new());
        texts.drew_icons(0x1000, 0x21);
        texts.lay_out_again(10);
        let laid_out = |frames: &[u64], texts: &mut Texts| -> Vec<u64> {
            frames.iter().copied().filter(|&n| frame(texts, &gate, n, 0x1000).is_some()).collect()
        };
        assert_eq!(laid_out(&[10, 13, 15, 16, 40], &mut texts), [10, 15]);
        // Also with the whole time around the change left out.
        texts.lay_out_again(50);
        assert_eq!(laid_out(&[90, 91, 120], &mut texts), [90]);
    }

    /// Whichever frame it comes back in, its first update there has the icons of the device in use.
    #[test]
    fn a_text_shown_again_much_later_is_laid_out_at_its_first_update() {
        for back in 300..320 {
            let (mut texts, gate) = (Texts::new(), Gate::new());
            texts.drew_icons(0x1000, 0x21);
            texts.lay_out_again(10);
            // Hidden, and so not updated, until then; the rest of the interface is.
            for n in 10..back {
                assert_eq!(frame(&mut texts, &gate, n, 0x2000), None);
            }
            let laid_out: Vec<_> =
                (back..back + 100).filter(|&n| frame(&mut texts, &gate, n, 0x1000) == Some(0x21)).collect();
            assert_eq!(laid_out, [back]);
            assert!(!gate.open.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn a_freed_text_stops_few_of_the_other_updates() {
        let (mut texts, gate) = (Texts::new(), Gate::new());
        texts.drew_icons(0x1000, 0x21);
        texts.lay_out_again(10);
        gate.follow(&texts);
        assert!(stops_at(&gate, 0x1000));
        let stopped = (1..=4096).filter(|n| stops_at(&gate, 0x1000 + n * 0x160)).count();
        assert!(stopped <= 4096 / 100, "{stopped}");
    }

    /// What was due for the text before does not pass to the one that takes its place.
    #[test]
    fn a_text_that_gives_way_takes_what_was_due_with_it() {
        let mut texts = Texts::new();
        texts.drew_icons(0x1000, 0x21);
        texts.lay_out_again(10);
        for n in 1..=MOST_TEXTS {
            texts.drew_icons(0x1000 + n * 0x100, 1);
        }
        assert_eq!(texts.take_due(0x1000, 20), None);
        assert_eq!(texts.take_due(0x1000 + MOST_TEXTS * 0x100, 20), None);
    }

    #[test]
    fn the_oldest_text_gives_way_and_the_last_flags_count() {
        let mut texts = Texts::new();
        for n in 1..=MOST_TEXTS + 1 {
            texts.drew_icons(n * 0x100, 1);
        }
        texts.drew_icons(0x300, 0x80);
        texts.drew_icons(0x400, 0);
        texts.lay_out_again(0);
        assert_eq!(texts.take_due(0x100, 0), None);
        assert_eq!(texts.take_due(0x200, 0), Some(1));
        assert_eq!(texts.take_due(0x300, 0), Some(0x80));
        assert_eq!(texts.take_due(0x400, 0), Some(1), "a layout that asked for nothing changes nothing");
    }

    const STEP: DeviceStep =
        DeviceStep { before: Some(0), now: 1, title_did: false, listed: true, engaged: true, by_key: true };

    #[test]
    fn a_change_the_title_leaves_out_is_announced_once() {
        assert!(STEP.announce());
        assert!(DeviceStep { by_key: false, engaged: false, ..STEP }.announce(), "nobody signed in");
        for (why, step) in [
            ("the title did", DeviceStep { title_did: true, ..STEP }),
            ("no change", DeviceStep { before: Some(1), ..STEP }),
            ("the first look", DeviceStep { before: None, ..STEP }),
            ("no device", DeviceStep { now: NO_DEVICE, ..STEP }),
            ("not in the list", DeviceStep { listed: false, ..STEP }),
            ("a pad's, which the title announces", DeviceStep { by_key: false, ..STEP }),
        ] {
            assert!(!step.announce(), "{why}");
        }
    }

    fn default_table() -> Vec<keymap::Binding> {
        keymap::bindings().into_iter().map(|b| keymap::Binding { keys: b.defaults, ..b }).collect()
    }

    fn rows_of(rows: &[KeyRow], action: &str) -> Vec<KeyRow> {
        let hash = crate::namehash::joaat(action);
        rows.iter().filter(|row| row.action == hash).cloned().collect()
    }

    #[test]
    fn the_default_table_moves_with_wasd() {
        let rows = key_rows(&default_table());
        let mut ahead: Vec<_> = rows_of(&rows, "INPUT_MOVE_UD")
            .into_iter()
            .map(|row| (row.direction.unwrap() as usize, row.keys[0], row.stick))
            .collect();
        ahead.sort_by_key(|&(direction, ..)| direction);
        let (w, s) = (Some(u32::from(b'W')), Some(u32::from(b'S')));
        assert_eq!(ahead, [(0, w, Some(Stick::Left)), (2, s, Some(Stick::Left))]);
    }

    #[test]
    fn what_the_mouse_moves_shows_the_mouse() {
        let rows = key_rows(&default_table());
        for (action, source) in [
            ("INPUT_LOOK_LR", MOUSE_X),
            ("INPUT_LOOK_UD", MOUSE_Y),
            ("INPUT_LOCKPICK_SINGLE_STICK_LR", MOUSE_X),
            ("INPUT_LOCKPICK_RIGHT_UD", MOUSE_Y),
            // Moved by the mouse by its row of the key table alone.
            ("INPUT_MINIGAME_POOL_ADJUST_AIM_LR", MOUSE_X),
        ] {
            let rows = rows_of(&rows, action);
            assert!(!rows.is_empty(), "{action}");
            for row in rows {
                assert_eq!((row.direction, row.keys[0], row.stick), (None, Some(source), Some(Stick::Right)), "{action}");
            }
        }
    }

    /// The text of a carry prompt names a hash the title has no action for: without a row the
    /// prompts would show the pad's button.
    #[test]
    fn the_carry_prompt_shows_the_players_key_for_it() {
        let mut table = default_table();
        let keys = |table: &[keymap::Binding]| {
            let rows = key_rows(table);
            rows.iter().find(|row| row.action == carryprobe::CARRY_TOKEN_HASH).map(|row| row.keys[0])
        };
        assert_eq!(keys(&table), Some(Some(u32::from(b'R'))));
        for binding in table.iter_mut().filter(|b| b.action == "INPUT_PICKUP_CARRIABLE") {
            binding.keys = [Some(u32::from(b'G')), None];
        }
        assert_eq!(keys(&table), Some(Some(u32::from(b'G'))));
    }

    #[test]
    fn an_axis_that_never_had_a_key_stays_the_titles_and_one_that_lost_it_does_not() {
        let mut table = default_table();
        assert!(rows_of(&key_rows(&table), "INPUT_CINEMATIC_CAM_LR").is_empty());
        for binding in table.iter_mut().filter(|b| b.action == "INPUT_MOVE_UD") {
            binding.keys = [None; 2];
        }
        let lost = rows_of(&key_rows(&table), "INPUT_MOVE_UD");
        assert_eq!(lost.len(), 2);
        assert!(lost.iter().all(|row| row.keys == [None; 2]));
    }

    #[test]
    fn a_menus_rows_are_marked_and_know_their_pad_button() {
        let rows = key_rows(&default_table());
        let accept = rows_of(&rows, "INPUT_FRONTEND_ACCEPT");
        assert!(!accept.is_empty() && accept.iter().all(|row| row.menu && !row.buttons.is_empty()), "{accept:?}");
        assert!(rows_of(&rows, "INPUT_JUMP").iter().all(|row| !row.menu && !row.buttons.is_empty()));
    }

    /// Hooks that could not be taken out again run with the mode off and
    /// without the image's address: they do nothing but the title's part.
    #[test]
    fn with_the_mode_off_the_title_draws_and_announces() {
        static EVENTS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn title_draw(
            this: usize,
            list: usize,
            a3: usize,
            a4: usize,
            a5: u8,
            a6: u8,
            a7: u8,
            a8: u8,
            a9: u8,
            a10: usize,
            a11: usize,
        ) -> usize {
            assert_eq!([a5, a6, a7, a8, a9], [RINGED, 6, 7, 8, 9]);
            this + list + a3 + a4 + a10 + a11
        }
        unsafe extern "system" fn title_layout(element: usize, mask: usize, a3: usize, a4: usize) -> usize {
            DREW.set(true);
            element + mask + a3 + a4
        }
        unsafe extern "system" fn title_event() {
            EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "system" fn title_panel(panel: usize, slot: u32, icon: u32, a4: usize) -> usize {
            panel + slot as usize + icon as usize + a4
        }
        assert!(!on(), "no test turns the mode on");
        ORIGINAL_DRAW.store(title_draw as *const () as usize, Ordering::Release);
        ORIGINAL_LAYOUT.store(title_layout as *const () as usize, Ordering::Release);
        ORIGINAL_DEVICE_EVENT.store(title_event as *const () as usize, Ordering::Release);
        ORIGINAL_STICK_PANEL.store(title_panel as *const () as usize, Ordering::Release);
        let element = vec![0x21u32; ELEMENT_FLAGS / 4 + 1];
        let at = element.as_ptr() as usize;
        // SAFETY: the originals are the four above, which take any numbers.
        unsafe {
            assert_eq!(draw_hook(1, 20, 300, 4000, RINGED, 6, 7, 8, 9, 50_000, 600_000), 654_321);
            assert_eq!(layout_hook(at, 1, 20, 300), at + 321);
            device_hook();
            assert_eq!(stick_panel_hook(1000, 0, LEFT_STICK_ICON, 0), 1000 + LEFT_STICK_ICON as usize);
        }
        assert!(texts().find(at).is_none(), "nothing is remembered");
        assert_eq!(EVENTS.load(Ordering::Relaxed), 1);
        assert_eq!(DEVICE_BEFORE.load(Ordering::Relaxed), u32::MAX, "no device looked at");
    }

    /// Runs [`update_entry`] as the title would, with a stand-in for the code
    /// after it, and looks at the registers there.
    #[test]
    fn the_entry_in_the_middle_of_a_function_keeps_its_registers() {
        #[unsafe(naked)]
        unsafe extern "system" fn run(element: usize, entry: usize, saw: *mut [u64; 10]) {
            core::arch::naked_asm!(
                "push rbx",
                "push rbp",
                "sub rsp, 24",
                "mov rbx, r8",
                "mov rax, rdx",
                "mov rdx, 0x22",
                "mov r8, 0x88",
                "mov r9, 0x99",
                "mov r10, 0x1010",
                "mov r11, 0x1111",
                "mov rbp, 0x5555",
                "movq xmm0, r10",
                "movq xmm5, r11",
                "call rax",
                "mov [rbx], rcx",
                "mov [rbx + 8], rdx",
                "mov [rbx + 16], r8",
                "mov [rbx + 24], r9",
                "mov [rbx + 32], r10",
                "mov [rbx + 40], r11",
                "mov [rbx + 48], rbp",
                "movq [rbx + 56], xmm0",
                "movq [rbx + 64], xmm5",
                "mov [rbx + 72], rax",
                "add rsp, 24",
                "pop rbp",
                "pop rbx",
                "ret",
            )
        }
        #[unsafe(naked)]
        unsafe extern "system" fn after() {
            core::arch::naked_asm!("ret")
        }
        // Many of them, so that the entry's hash is compared with `gate_place` for many addresses.
        const ELEMENTS: usize = 64;
        const WORDS: usize = ELEMENT_FLAGS / 4 + 1;
        let mut elements = vec![0u32; ELEMENTS * WORDS];
        let first = elements.as_mut_ptr() as usize;
        ORIGINAL_ELEMENT_UPDATE.store(after as *const () as usize, Ordering::Release);
        let entry = update_entry as *const () as usize;
        for n in 0..ELEMENTS {
            let at = first + n * WORDS * 4;
            texts().drew_icons(at, 0x21);
            // Closed; open for another element's sake; open for this one.
            for (step, flags) in [(0, 0), (1, 0), (2, 0x21)] {
                if step == 1 {
                    let elsewhere = &GATE.places[(gate_place(at) + 1) % GATE_PLACES];
                    elsewhere.store(1, Ordering::Relaxed);
                    GATE.open.store(true, Ordering::Release);
                } else if step == 2 {
                    texts().lay_out_again(larp_gpu::frame::current());
                    GATE.follow(&texts());
                }
                let mut saw = [0; 10];
                // SAFETY: a stand-in caller and an element as large as the part that is touched.
                unsafe { run(at, entry, &raw mut saw) };
                let want = [at as u64, 0x22, 0x88, 0x99, 0x1010, 0x1111, 0x5555, 0x1010, 0x1111, entry as u64];
                assert_eq!(saw, want, "{n} {step}");
                // SAFETY: the last word of the element, read through a pointer.
                assert_eq!(unsafe { ((at + ELEMENT_FLAGS) as *const u32).read_volatile() }, flags, "{n} {step}");
            }
            // Another test's vector may get the same address.
            *texts() = Texts::new();
            GATE.follow(&texts());
        }
        assert!(!GATE.open.load(Ordering::Relaxed));
        drop(elements);
    }
}
