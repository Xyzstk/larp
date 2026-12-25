//! The title's interface as the menu pointer reads and drives it: widgets,
//! navigations and behaviours of build 1.0.2.1 (offsets in the image).
//!
//! Reads go through `crate::memcheck`, so an address that is no longer there
//! reads as zero. The title's own functions are handed an object only after
//! its class was asked for: a widget or a behaviour is one whose vtable lies
//! in the image's read-only data and whose class test says so.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::marker::PhantomData;
use std::sync::OnceLock;

use larp_loader::HookSet;

use super::geometry::{Controls, NOWHERE, Point, Rect, controls_in, rect_ok};
use crate::memcheck::Plain;

/// A function or constant of the title the pointer relies on.
type Known = (&'static str, usize, &'static [u8]);

const FOCUS_NEAREST: usize = 0x0232_ed00;
const FOCUS_SYNC: usize = 0x057c_eda0;
const DROP_BRANCH: usize = 0x0232_e8a0;
const FOCUSED_WIDGET: usize = 0x0232_f110;
const FOCUS_SET: usize = 0x0230_b6e0;
const NAV_OWNER: usize = 0x0160_1b90;
const NAV_STEP: usize = 0x0232_fe90;
const ITEM_UNFOCUSED: usize = 0x0230_b540;
const ITEM_FOCUSED: usize = 0x0230_b790;
const ITEM_KEEPS_FOCUS: usize = 0x0230_b170;
const SET_HOVERED: usize = 0x02a2_fb80;
const WIDGET_RECT: usize = 0x0108_abf0;
const WIDGET_CHILDREN: usize = 0x02a2_95e0;
const ITEM_FOCUSABLE: usize = 0x00c8_0b90;
const NAV_FOCUSABLE: usize = 0x0232_f250;
const FUNCTOR_MANAGER: usize = 0x022e_66b0;
const EMPTY_FUNCTION: usize = 0x0000_4380;
const AS_WIDGET: usize = 0x0535_9d40;
const ACTIVATE: usize = 0x0232_cc00;
const RANGED_SET: usize = 0x0233_6600;
const ADJUST_TYPE: usize = 0x0233_3060;
const TAB_APPLY: usize = 0x0232_be50;
const TAB_PREV: usize = 0x0232_be00;
const TAB_NEXT: usize = 0x0232_bdb0;
const HEADER_SELECT: usize = 0x02a2_eb70;
const HEADER_NEXT: usize = 0x02a2_ea40;
const HEADER_PREV: usize = 0x02a2_ead0;

/// The handlers (vtable slot 21) that take a message of ours: selectable,
/// hotkey, tab, adjustable, scrolled panel, the tab bar's input object.
const SELECTABLE_HANDLER: usize = 0x0232_c680;
const HOTKEY_HANDLER: usize = 0x0233_1730;
const TAB_HANDLER: usize = 0x0232_9b40;
const ADJUSTABLE_HANDLER: usize = 0x0233_2a60;
const PANEL_HANDLER: usize = 0x0232_d0d0;
const BAR_HANDLER: usize = 0x02a2_6ce0;
const HANDLER_SLOT: usize = 21;

/// Its slots are noted by [`super::plan`].
pub(super) const NAV_CLASS: usize = 0x061b_9f10;
const MAP_CURSOR_VTABLE: usize = 0x061b_ae50;
const HOTKEY_VTABLE: usize = 0x061b_ea00;
const CONTROL_VTABLE: usize = 0x061b_a3e0;
const PANEL_VTABLE: usize = 0x061b_ebd0;
const BAR_INPUT_VTABLE: usize = 0x0631_4fe0;
const CONTEXT_VTABLE: usize = 0x0619_e180;
const RADIAL_VTABLE: usize = 0x0631_0820;
const SECTOR_VTABLE: usize = 0x0631_6b60;
const STEP_VTABLE: usize = 0x0631_79f0;
const ANALOG_VTABLE: usize = 0x0631_8b90;

/// Vtable slots that must hold these functions: (vtable, slot, function).
const SLOTS: &[(&str, usize, usize, usize)] = &[
    ("navigation", NAV_CLASS, 0, 0x0232_f510),
    ("navigation", NAV_CLASS, 1, 0x0232_f590),
    ("navigation", NAV_CLASS, 2, 0x0232_e340),
    ("hotkey", HOTKEY_VTABLE, 0, 0x0232_cec0),
    ("hotkey", HOTKEY_VTABLE, 1, 0x022f_9850),
    ("hotkey", HOTKEY_VTABLE, 2, 0x0067_f210),
    ("scrolled panel", PANEL_VTABLE, HANDLER_SLOT, PANEL_HANDLER),
    ("tab bar's input", BAR_INPUT_VTABLE, HANDLER_SLOT, BAR_HANDLER),
    ("input context", CONTEXT_VTABLE, 4, 0x0583_f9b0),
    ("wheel panel", RADIAL_VTABLE, 98, 0x02a4_2ca0),
    ("step message", STEP_VTABLE, 0, 0x02a5_43b0),
    ("step message", STEP_VTABLE, 1, 0x02a5_43f0),
    ("stick message", ANALOG_VTABLE, 0, 0x02a4_f3b0),
    ("stick message", ANALOG_VTABLE, 1, 0x02a4_f3f0),
];

/// Class ids read from the image: the getters that read them are compared,
/// their values are the title's.
const FOCUS_CLASS: usize = 0x0685_aaa0;
const SELECTABLE_CLASS: usize = 0x0686_8c70;
const TAB_CLASS: usize = 0x0686_9000;
const RANGED_CLASS: usize = 0x0686_7658;
const CONTROL_CLASS: usize = 0x0686_8fb8;
const ADJUSTABLE_CLASS: usize = 0x0686_7ff0;

/// Class ids with a known value.
const HEADER_CLASS: u32 = 0xc717_cd6e;
const HEADER_TAB_CLASS: u32 = 0x0966_3b0d;
/// Message ids with a known value: the pad's A, "reset this option", the
/// D-pad right on the map, back out of the map's index, the right stick over
/// a panel, a tab bar's step.
pub(super) const ACCEPT: u32 = 0x4557_a5df;
const RESET_ONE: u32 = 0x8e7c_f5a6;
pub(super) const MENU_OPTION: u32 = 0x7099_428d;
pub(super) const PRE_ACCEPT: u32 = 0x234c_3672;
const PANEL_STICK: u32 = 0xe68e_3e29;
const BAR_STEP: u32 = 0xcdf9_7b9d;

const VALUES: &[(&str, usize, u32)] = &[
    ("tab bar class", 0x0697_5dc8, HEADER_CLASS),
    ("tab class", 0x0697_5b80, HEADER_TAB_CLASS),
    ("accept message", 0x0696_97a0, ACCEPT),
    ("reset message", 0x0696_9860, RESET_ONE),
    ("option message", 0x0696_98a0, MENU_OPTION),
    ("panel message", 0x0696_9c58, PANEL_STICK),
    ("tab bar message", 0x0696_9bb8, BAR_STEP),
    ("step message", 0x0696_9c18, 0xc80b_7bdc),
    ("stick message", 0x0696_9c78, 0xbabe_4d6d),
];

const CODE: &[Known] = &[
    ("focus nearest", FOCUS_NEAREST, &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xe8, 0x00, 0x00, 0x00,
    ]),
    ("focus sync", FOCUS_SYNC, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38, 0x66, 0x83, 0x79, 0x68]),
    ("branch loses focus", DROP_BRANCH, &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xc8, 0x66, 0x83, 0x78, 0x68, 0x00]),
    ("focused widget", FOCUSED_WIDGET, &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xc8, 0x66, 0x83, 0x78, 0x68, 0x00]),
    ("focus set", FOCUS_SET, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcf, 0x49]),
    ("navigation's owner", NAV_OWNER, &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xd7, 0xc0, 0xd0, 0x03, 0x48, 0x89, 0xc1]),
    ("step", NAV_STEP, &[
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x02, 0x48, 0x8d, 0x5c, 0x24, 0x34, 0x48, 0x89, 0xcf, 0x48, 0x89,
        0xd6, 0x48,
    ]),
    // The step compares its message's id and reads the direction at +0x10 and +0x11.
    ("step's message id", 0x0232_feef, &[0x3d, 0xdc, 0x7b, 0x0b, 0xc8]),
    ("step's direction", 0x0232_ff3e, &[0x0f, 0xbe, 0x5e, 0x10, 0x44, 0x0f, 0xbe, 0x46, 0x11]),
    // The step with a stick message goes on only while the navigation is ready.
    ("step's stick gate", 0x0232_ffa0, &[0x83, 0xb9, 0xa8, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x85]),
    ("wheel's pick", 0x02a4_2ca0, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00]),
    ("item loses focus", ITEM_UNFOCUSED, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x8d, 0x7c, 0x24, 0x28]),
    ("item gets focus", ITEM_FOCUSED, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8d, 0x7c, 0x24, 0x28]),
    ("item keeps focus", ITEM_KEEPS_FOCUS, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d, 0x7c, 0x24, 0x24]),
    ("set hovered", SET_HOVERED, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0x38, 0x91, 0xc0, 0x01, 0x00, 0x00]),
    ("widget rect", WIDGET_RECT, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x89, 0xcf, 0x48, 0x8b, 0x49, 0x70]),
    ("widget children", WIDGET_CHILDREN, &[0x48, 0x8b, 0x01, 0x48, 0x8b, 0x80, 0x30, 0x03, 0x00, 0x00, 0x48, 0xff, 0xe0]),
    ("item focusable", ITEM_FOCUSABLE, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce, 0xe8, 0x41, 0x00, 0x00, 0x00]),
    ("navigation focusable", NAV_FOCUSABLE, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d, 0x7c, 0x24, 0x24, 0x48, 0x89, 0xce]),
    ("functor manager", FUNCTOR_MANAGER, &[0x48, 0x85, 0xc9, 0x74, 0x10, 0x48, 0x8b, 0x42, 0x20]),
    ("empty function", EMPTY_FUNCTION, &[0xc3]),
    ("as widget", AS_WIDGET, &[
        0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d, 0x7c, 0x24, 0x24, 0x48, 0x89, 0xce, 0x48, 0x89, 0xf9, 0xe8, 0x7a, 0x06, 0x31, 0xfb,
        0x48, 0x8b, 0x06,
    ]),
    ("behaviour lookup", 0x00c8_0c30, &[0x48, 0x83, 0xec, 0x28, 0x48, 0x85, 0xc9, 0x74, 0x11]),
    ("activate", ACTIVATE, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcf, 0x48, 0x8b]),
    ("range set", RANGED_SET, &[0x56, 0x48, 0x83, 0xec, 0x20, 0xc5, 0xfb, 0x10, 0x81, 0xc0, 0x00, 0x00]),
    ("adjust message", ADJUST_TYPE, &[0x89, 0xc8, 0x4c, 0x89, 0xc1, 0xf6, 0xc2, 0x01, 0x74, 0x07]),
    ("tab apply", TAB_APPLY, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x39, 0x91, 0x90, 0x02, 0x00]),
    ("tab before", TAB_PREV, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x8b, 0xb9, 0x90, 0x02, 0x00, 0x00]),
    ("tab after", TAB_NEXT, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x81, 0x88, 0x02, 0x00, 0x00]),
    ("tab bar select", HEADER_SELECT, &[
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x89, 0xce, 0x48, 0x8b, 0x89, 0x30, 0x03, 0x00, 0x00,
    ]),
    ("tab bar after", HEADER_NEXT, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcb, 0x48]),
    ("tab bar before", HEADER_PREV, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcf, 0x48]),
    ("selectable's handler", SELECTABLE_HANDLER, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]),
    ("hotkey's handler", HOTKEY_HANDLER, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57]),
    ("tab's handler", TAB_HANDLER, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57]),
    ("adjustable's handler", ADJUSTABLE_HANDLER, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48]),
    ("panel's handler", PANEL_HANDLER, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x02, 0x48, 0x8d, 0x5c, 0x24]),
    ("panel's speed", 0x0232_d1c0, &[0x56, 0x48, 0x83, 0xec, 0x50, 0xc5, 0x78, 0x29, 0x44, 0x24, 0x40, 0xc5, 0xf8, 0x29, 0x7c, 0x24]),
    ("tab bar's handler", BAR_HANDLER, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x8b, 0x81, 0x90, 0x00, 0x00, 0x00]),
    // `mov eax, [class id]; mov [rcx], eax; ret`
    ("focus class", 0x00c8_0c20, &[0x8b, 0x05, 0x7a, 0x9e, 0xbd, 0x05, 0x89, 0x01, 0xc3]),
    ("selectable class", 0x0232_ccd0, &[0x8b, 0x05, 0x9a, 0xbf, 0x53, 0x04, 0x89, 0x01, 0xc3]),
    ("tab class getter", 0x0232_a000, &[0x8b, 0x05, 0xfa, 0xef, 0x53, 0x04, 0x89, 0x01, 0xc3]),
    ("range class", 0x0233_67c0, &[0x8b, 0x05, 0x92, 0x0e, 0x53, 0x04, 0x89, 0x01, 0xc3]),
    ("tab control class", 0x0232_c380, &[0x8b, 0x05, 0x32, 0xcc, 0x53, 0x04, 0x89, 0x01, 0xc3]),
    ("adjustable class", 0x0233_30c0, &[0x8b, 0x05, 0x2a, 0x4f, 0x53, 0x04, 0x89, 0x01, 0xc3]),
    ("widget class", 0x0066_a3d0, &[0x8b, 0x05, 0x12, 0xa7, 0x30, 0x06, 0x89, 0x01, 0xc3]),
    ("tab bar class getter", 0x02a2_fd10, &[0x8b, 0x05, 0xb2, 0x60, 0xf4, 0x03, 0x89, 0x01, 0xc3]),
    ("tab bar's tab class getter", 0x02a2_c1c0, &[0x8b, 0x05, 0xba, 0x99, 0xf4, 0x03, 0x89, 0x01, 0xc3]),
    ("accept getter", 0x02a5_06f0, &[0x8b, 0x05, 0xaa, 0x90, 0xf1, 0x03, 0x89, 0x01, 0xc3]),
    ("panel message getter", 0x02a4_f500, &[0x8b, 0x05, 0x52, 0xa7, 0xf1, 0x03, 0x89, 0x01, 0xc3]),
];

/// The widget class' own class test (its shape is checked, not its bytes).
const WIDGET_ISA: usize = 0x02a2_c600;

/// Names every byte the pointer relies on.
pub(super) fn expect(base: usize, set: &mut HookSet) {
    for &(what, at, bytes) in CODE {
        set.expect(what, at, bytes);
    }
    for &(what, at, value) in VALUES {
        set.expect(what, at, &value.to_le_bytes());
    }
    for &(what, vtable, slot, function) in SLOTS {
        set.expect(what, vtable + slot * 8, &((base + function) as u64).to_le_bytes());
    }
    for class in [FOCUS_CLASS, SELECTABLE_CLASS, TAB_CLASS, RANGED_CLASS, CONTROL_CLASS, ADJUSTABLE_CLASS] {
        set.within("class id", class, 4);
    }
    set.within("widget class test", WIDGET_ISA, 0x40);
}

// Sizes read as one block before an object is used, and fields.
const WIDGET_BYTES: u64 = 0x1c0;
const WIDGET_PARENT: u64 = 0x70;
const WIDGET_BEHAVIOURS: u64 = 0x78;
const WIDGET_NAME: u64 = 0x134;
const WIDGET_CHILD_COUNT: u64 = 0x16c;
const WIDGET_CHILD_LIST: u64 = 0x170;
const WIDGET_HOVER: u64 = 0x1c0;
const WIDGET_FOCUS: u64 = 0x1c1;
const BEHAVIOUR_BYTES: u64 = 0x48;
const BEHAVIOUR_FOCUS: u64 = 0x40;
const HOLDER: u64 = 0x30;
/// What the title's own handlers ask before they step a value: bit 0 of the
/// first, and bit 1 of the second or the widget's byte.
const BEHAVIOUR_ON: u64 = 0x3c;
const BEHAVIOUR_ALWAYS: u64 = 0x50;
const WIDGET_TAKES_INPUT: u64 = 0x153;
const RANGE_BYTES: u64 = 0xd0;
const RANGE_STEP: u64 = 0xa8;
const RANGE_LOWEST: u64 = 0xb8;
const RANGE_END: u64 = 0xc0;
/// More steps than this between a range's ends: not a bar of an option.
const MAX_RANGE_STEPS: f64 = 100_000.0;
const NAV_BYTES: u64 = 0x1b8;
const NAV_ACTIVE: u64 = 0x3c;
const NAV_CHILDREN: u64 = 0x60;
const NAV_CHILD_COUNT: u64 = 0x68;
const NAV_PARENT: u64 = 0x70;
const NAV_FOCUS_STATE: u64 = 0x78;
const NAV_FLAGS: u64 = 0x159;
const NAV_GRID: u64 = 0x19c;
const NAV_READY: u64 = 0x1a8;
const NAV_HAS_FOCUS: u64 = 0x1b1;
const HOTKEY_BYTES: u64 = 0xa8;
const HOTKEY_NAME: u64 = 0x38;
const HOTKEY_ON: u64 = 0x3c;
/// The message a selectable or hotkey waits for.
const WANTS: u64 = 0x98;
const PANEL_BYTES: u64 = 0xa8;
const MAP_CURSOR_BYTES: u64 = 0x170;
const CONTROL_BYTES: u64 = 0x2d8;
const CONTROL_COUNT: u64 = 0x288;
const CONTROL_INDEX: u64 = 0x290;
const HEADER_BYTES: u64 = 0x350;
const HEADER_INPUT: u64 = 0x1d8;
const HEADER_INPUT_WANTS: u64 = 0x90;
const HEADER_ITEMS: u64 = 0x310;
const HEADER_INDEX: u64 = 0x33c;
const HEADER_CHANGING: u64 = 0x34d;
const CONTEXT_IN_SCREEN: u64 = 0x1f8;
const CONTEXT_DEPTH: u64 = 0x5c;
const CONTEXT_STACK: u64 = 0x60;
const SECTOR: u64 = 0xf8;
const SECTOR_BYTES: u64 = 0x28;

/// More behaviours than this on one widget: not a list of them.
const MAX_BEHAVIOURS: u64 = 64;
const MAX_ITEMS: usize = 256;
/// Parents followed at most.
const MAX_CLIMB: usize = 64;
/// Navigations nested at most.
const MAX_DEPTH: usize = 8;
/// Widgets looked at by one walk of a screen's tree.
const MAX_WALK: usize = 10_000;

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && at & 3 == 0
}

/// The image's ranges, as addresses: all of it, its code, its read-only data.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sections {
    image: (u64, u64),
    text: (u64, u64),
    rdata: (u64, u64),
}

fn inside(range: (u64, u64), at: u64, len: u64) -> bool {
    at >= range.0 && at.checked_add(len).is_some_and(|end| end <= range.1)
}

impl Sections {
    /// From the image's section headers.
    ///
    /// # Safety
    /// `[base, base + size)` is a mapped PE image.
    pub(super) unsafe fn of(base: usize, size: usize) -> Option<Self> {
        let u32_at = |at: usize| -> Option<u32> {
            // SAFETY: inside the mapped image (checked), which nothing writes there.
            (at + 4 <= size).then(|| unsafe { ((base + at) as *const u32).read_unaligned() })
        };
        let pe = u32_at(0x3c)? as usize;
        let count = (u32_at(pe + 4)? >> 16) as usize;
        let first = pe + 0x18 + (u32_at(pe + 0x14)? & 0xffff) as usize;
        let find = |name: [u8; 8]| {
            (0..count.min(96)).map(|i| first + i * 40).find_map(|s| {
                let named = [u32_at(s)?.to_le_bytes(), u32_at(s + 4)?.to_le_bytes()].concat() == name;
                let (len, at) = (u32_at(s + 8)? as usize, u32_at(s + 12)? as usize);
                (named && at.checked_add(len)? <= size).then_some(((base + at) as u64, (base + at + len) as u64))
            })
        };
        Some(Self {
            image: (base as u64, (base + size) as u64),
            text: find(*b".text\0\0\0")?,
            rdata: find(*b".rdata\0\0")?,
        })
    }
}

/// The two shapes of the title's class test (vtable slot 3): it reads its
/// class' id with a getter, compares, and else asks the parent class. A
/// call has no other effect.
const ISA_SHAPES: [&[u8]; 2] = [
    &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d, 0x7c, 0x24, 0x24, 0x48, 0x89, 0xd6, 0x48, 0x89, 0xf9, 0xe8],
    &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x5c, 0x24, 0x2c, 0x48, 0x89, 0xce, 0x48, 0x89, 0xd7, 0x48, 0x89, 0xd9,
        0xe8,
    ],
];

/// The title's memory at `at`, or zero when it cannot be read.
fn rd<T: Plain + Default>(at: u64) -> T {
    if at >> 47 != 0 {
        return T::default();
    }
    // SAFETY: every address given here was read out of the title's interface
    // objects (or is one of its image), so no Rust value owns it; the copy is
    // checked and watched, and any bytes are a valid `T`.
    unsafe { crate::memcheck::read::<T>(at as usize) }.unwrap_or_default()
}

/// Advisory: the first and last byte of `[at, at + len)` can be read.
fn readable(at: u64, len: u64) -> bool {
    let probe = |at: u64| {
        // SAFETY: as in `rd`.
        unsafe { crate::memcheck::read::<u8>(at as usize) }.is_some()
    };
    at >> 47 == 0 && probe(at) && probe(at + len.max(1) - 1)
}

/// An object of the title's heap: aligned, readable, outside the image.
fn heap_object(s: &Sections, at: u64, len: u64) -> bool {
    ptr_ok(at) && at & 7 == 0 && !inside(s.image, at, 1) && readable(at, len)
}

fn code_is(s: &Sections, at: u64, expected: &[u8]) -> bool {
    let mut got = vec![0; expected.len()];
    // SAFETY: the image's code (checked first), which no Rust value owns.
    inside(s.text, at, expected.len() as u64) && unsafe { crate::memcheck::read_bytes(at as usize, &mut got) } && got == expected
}

/// `f` is a class test: one of the two shapes, whose first call goes to a
/// getter of a class id.
fn isa_shaped(s: &Sections, f: u64) -> bool {
    let Some(shape) = ISA_SHAPES.iter().find(|shape| code_is(s, f, shape)) else {
        return false;
    };
    let at = f + shape.len() as u64;
    if !inside(s.text, at, 4) {
        return false;
    }
    let getter = (at + 4).wrapping_add_signed(i64::from(rd::<i32>(at)));
    if !inside(s.text, getter, 9) {
        return false;
    }
    let g = rd::<[u8; 9]>(getter);
    (g[..2] == [0x8b, 0x05] && g[6..] == [0x89, 0x01, 0xc3]) || (g[..2] == [0xc7, 0x01] && g[6] == 0xc3)
}

/// What is known of a class by its vtable. Vtables are constants of the
/// image, so an answer holds for the whole run.
#[derive(Default)]
struct Classes {
    /// Slot 3 is a class test that may be called.
    testable: HashMap<u64, bool>,
    is_widget: HashMap<u64, bool>,
    is_a: HashMap<(u64, u32), bool>,
}

thread_local! {
    static CLASSES: RefCell<Classes> = RefCell::default();
}

fn testable(s: &Sections, vtable: u64) -> bool {
    if let Some(known) = CLASSES.with_borrow(|c| c.testable.get(&vtable).copied()) {
        return known;
    }
    if vtable & 7 != 0 || !inside(s.rdata, vtable, 0x20) {
        return false;
    }
    let yes = isa_shaped(s, rd::<u64>(vtable + 0x18));
    CLASSES.with_borrow_mut(|c| c.testable.insert(vtable, yes));
    yes
}

/// The behaviours a widget keeps: `None` when the list is not one (then the
/// title's functions that walk it must not be called).
fn behaviour_list(s: &Sections, widget: u64) -> Option<Vec<u64>> {
    let list = rd::<u64>(widget + WIDGET_BEHAVIOURS);
    if list == 0 {
        return Some(Vec::new());
    }
    if !heap_object(s, list, 0x10) {
        return None;
    }
    let (data, count) = (rd::<u64>(list), u64::from(rd::<u16>(list + 8)));
    if count == 0 {
        return Some(Vec::new());
    }
    if count > MAX_BEHAVIOURS || !heap_object(s, data, count * 8) {
        return None;
    }
    let mut found = Vec::with_capacity(count as usize);
    for i in 0..count {
        let b = rd::<u64>(data + i * 8);
        if b == 0 {
            continue;
        }
        if !heap_object(s, b, BEHAVIOUR_BYTES) || !testable(s, rd::<u64>(b)) {
            return None;
        }
        found.push(b);
    }
    Some(found)
}

/// The title's setter goes from the lowest value up to the wanted one step by
/// step: a step that does not lead there would keep it going for ever.
fn steps_end(step: f64, lowest: f64, end: f64) -> bool {
    let largest = lowest.abs().max(end.abs());
    step > 0.0 && end >= lowest && (end - lowest) / step <= MAX_RANGE_STEPS && largest + step > largest
}

/// A range on `widget` that may be handed to the title's setter, which itself
/// checks nothing: the pad could change it too, and its steps end.
fn range_settable(s: &Sections, range: u64, widget: u64) -> bool {
    heap_object(s, range, RANGE_BYTES)
        && rd::<u8>(range + BEHAVIOUR_ON) & 1 != 0
        && (rd::<u8>(range + BEHAVIOUR_ALWAYS) & 2 != 0 || rd::<u8>(widget + WIDGET_TAKES_INPUT) & 1 != 0)
        && steps_end(rd(range + RANGE_STEP), rd(range + RANGE_LOWEST), rd(range + RANGE_END))
}

/// One thing the mouse can focus.
#[derive(Clone, Copy, Debug)]
pub(super) struct Item {
    /// The navigation it belongs to.
    pub leaf: u64,
    pub widget: u64,
    pub rect: Rect,
}

/// A screen: a navigation without a parent, and everything under it.
pub(super) struct Screen {
    pub root: u64,
    pub widget: u64,
    pub canvas: Rect,
    pub focused: u64,
    pub items: Vec<Item>,
}

/// The input context a screen belongs to, and whether the screen is in the
/// layer of it that gets the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layer {
    pub context: u64,
    pub on_top: bool,
}

/// Where a click on a tab bar lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    At(i32),
    Before,
    After,
}

/// The tab bars and tabs of the screens shown now.
#[derive(Clone, Debug, Default)]
pub(super) struct Bars {
    /// A tab bar that is a widget of its own (0: none).
    pub header: u64,
    /// A tab control (0: none), its widget and its tabs by index.
    pub control: u64,
    pub control_widget: u64,
    pub control_tabs: Vec<u64>,
    /// Widgets that are tabs by themselves.
    pub tabs: Vec<u64>,
}

/// An input message of ours for a behaviour's own handler. It says it is of
/// one class, and carries a direction or a stick's position.
#[repr(C, align(16))]
struct Message {
    vtable: *const [usize; 8],
    direction: i8,
    pad: [u8; 3],
    class: u32,
    x: f32,
    y: f32,
    /// Room the handlers were not seen to read; zero.
    tail: [u8; 0x28],
}
const _: () = assert!(std::mem::offset_of!(Message, direction) == 8);
const _: () = assert!(std::mem::offset_of!(Message, x) == 0x10);
const _: () = assert!(std::mem::offset_of!(Message, y) == 0x14);
const _: () = assert!(size_of::<Message>() == 0x40);

/// A tab bar's step: its class for the class test, its kind for slot 2, the
/// step as a byte at +0x10.
#[repr(C, align(16))]
struct BarStep {
    vtable: *const [usize; 8],
    zero: u64,
    dx: i8,
    dy: i8,
    pad: [u8; 6],
    class: u32,
    kind: u32,
}
const _: () = assert!(std::mem::offset_of!(BarStep, dx) == 0x10);
const _: () = assert!(std::mem::offset_of!(BarStep, dy) == 0x11);

/// The title's own D-pad and stick messages, as its input code lays them out.
#[repr(C, align(16))]
struct TitleMessage {
    vtable: u64,
    zero: u64,
    /// Two direction bytes, or a stick's x and y as floats.
    value: [u8; 8],
    tail: [u8; 0x28],
}
const _: () = assert!(std::mem::offset_of!(TitleMessage, value) == 0x10);
const _: () = assert!(size_of::<TitleMessage>() == 0x40);

/// # Safety
/// The title calls it with the message it was handed and a class id.
unsafe extern "C" fn message_is(this: *const Message, class: *const u32) -> u8 {
    // SAFETY: by contract; the pointer to the id is checked.
    unsafe { u8::from(!class.is_null() && *class == (*this).class) }
}

/// # Safety
/// The title calls it with the message it was handed and room for an id.
unsafe extern "C" fn message_no_id(_this: *const Message, out: *mut u32) -> *mut u32 {
    if !out.is_null() {
        // SAFETY: by contract; checked.
        unsafe { *out = 0 };
    }
    out
}

/// # Safety
/// As [`message_no_id`].
unsafe extern "C" fn message_class(this: *const Message, out: *mut u32) -> *mut u32 {
    if !out.is_null() {
        // SAFETY: by contract; checked.
        unsafe { *out = (*this).class };
    }
    out
}

/// # Safety
/// As [`message_is`], for a [`BarStep`].
unsafe extern "C" fn bar_is(this: *const BarStep, class: *const u32) -> u8 {
    // SAFETY: by contract; the pointer to the id is checked.
    unsafe { u8::from(!class.is_null() && *class == (*this).class) }
}

/// # Safety
/// As [`message_no_id`], for a [`BarStep`].
unsafe extern "C" fn bar_class(this: *const BarStep, out: *mut u32) -> *mut u32 {
    if !out.is_null() {
        // SAFETY: by contract; checked.
        unsafe { *out = (*this).class };
    }
    out
}

/// # Safety
/// As [`message_no_id`], for a [`BarStep`].
unsafe extern "C" fn bar_kind(this: *const BarStep, out: *mut u32) -> *mut u32 {
    if !out.is_null() {
        // SAFETY: by contract; checked.
        unsafe { *out = (*this).kind };
    }
    out
}

extern "C" fn nothing() -> u64 {
    0
}

/// The vtables of our messages. They are never freed.
struct MessageTables {
    /// For handlers that log the message's id.
    plain: [usize; 8],
    /// For handlers that ask the message for its class.
    typed: [usize; 8],
    bar: [usize; 8],
}

fn message_tables() -> &'static MessageTables {
    static TABLES: OnceLock<MessageTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let none = nothing as *const () as usize;
        let is = message_is as *const () as usize;
        MessageTables {
            plain: [is, message_no_id as *const () as usize, none, none, none, none, none, none],
            typed: [is, message_class as *const () as usize, none, none, none, none, none, none],
            bar: [
                bar_is as *const () as usize,
                bar_class as *const () as usize,
                bar_kind as *const () as usize,
                none,
                none,
                none,
                none,
                none,
            ],
        }
    })
}

/// The functor the title's child walk calls: context, function, copy
/// function, destroy function.
#[repr(C, align(16))]
struct Functor {
    context: *mut Vec<u64>,
    call: usize,
    manager: usize,
    empty: usize,
    rest: [usize; 4],
}

/// # Safety
/// `found` is the `Vec` of [`Ui::children`], alive for the walk that calls this.
unsafe extern "C" fn collect_child(found: *mut Vec<u64>, child: u64) -> u32 {
    // SAFETY: by contract; the walk calls it on this thread only.
    let found = unsafe { &mut *found };
    // Within the capacity: nothing here may allocate and panic.
    if found.len() < found.capacity() {
        found.push(child);
    }
    0
}

/// The widget and state fields are aligned as the title's vector loads want.
#[repr(C, align(16))]
struct Vec4([f32; 4]);

/// The interface during one of its updates. It exists only inside
/// [`Ui::enter`]'s contract, so its methods may call the title.
pub(super) struct Ui {
    base: usize,
    s: Sections,
    /// Stays on the thread it was made on.
    _here: PhantomData<*const ()>,
}

impl Ui {
    /// # Safety
    /// This thread runs the title's own interface update, after its message
    /// queue was drained, until the value is dropped: the objects read are
    /// not freed meanwhile and the title's functions may be called. `base` is
    /// the image that held every byte of [`expect`]; `s` are its sections.
    pub(super) unsafe fn enter(base: usize, s: Sections) -> Self {
        Self { base, s, _here: PhantomData }
    }

    /// The widget class' own test has the shape every class question relies on.
    pub(super) fn class_test_known(base: usize, s: &Sections) -> bool {
        isa_shaped(s, (base + WIDGET_ISA) as u64)
    }

    /// The title's function at `at`, as `F`.
    ///
    /// # Safety
    /// `F` is the function's signature.
    unsafe fn function<F: Copy>(&self, at: usize) -> F {
        const { assert!(size_of::<F>() == size_of::<usize>()) };
        let address = self.base + at;
        // SAFETY: a function pointer of the size just checked; the signature by contract.
        unsafe { std::mem::transmute_copy(&address) }
    }

    fn class_id(&self, at: usize) -> u32 {
        rd::<u32>((self.base + at) as u64)
    }

    // -- Classes ---------------------------------------------------------

    fn is_widget(&self, w: u64) -> bool {
        if !heap_object(&self.s, w, WIDGET_BYTES) {
            return false;
        }
        let vtable = rd::<u64>(w);
        if !testable(&self.s, vtable) {
            return false;
        }
        if let Some(known) = CLASSES.with_borrow(|c| c.is_widget.get(&vtable).copied()) {
            return known;
        }
        // SAFETY: `fn(object) -> object or 0`: it calls the object's class
        // test, which `testable` just recognised.
        let yes = unsafe { self.function::<unsafe extern "C" fn(u64) -> u64>(AS_WIDGET)(w) } == w;
        CLASSES.with_borrow_mut(|c| c.is_widget.insert(vtable, yes));
        yes
    }

    fn class_is(&self, object: u64, class: u32, bytes: u64) -> bool {
        if class == 0 || !heap_object(&self.s, object, bytes) {
            return false;
        }
        let vtable = rd::<u64>(object);
        if !testable(&self.s, vtable) {
            return false;
        }
        if let Some(known) = CLASSES.with_borrow(|c| c.is_a.get(&(vtable, class)).copied()) {
            return known;
        }
        let test = rd::<u64>(vtable + 0x18) as usize;
        // SAFETY: slot 3 is a class test `fn(object, &class) -> bool` by its
        // shape (`testable`).
        let yes = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u64, *const u32) -> u8>(test)(object, &class) } & 1 != 0;
        CLASSES.with_borrow_mut(|c| c.is_a.insert((vtable, class), yes));
        yes
    }

    /// `b` is a heap object whose vtable is the one at `vtable`.
    fn has_vtable(&self, b: u64, vtable: usize, bytes: u64) -> bool {
        heap_object(&self.s, b, bytes) && rd::<u64>(b) == (self.base + vtable) as u64
    }

    pub(super) fn is_nav(&self, nav: u64) -> bool {
        self.has_vtable(nav, NAV_CLASS, NAV_BYTES)
    }

    pub(super) fn is_hotkey(&self, b: u64) -> bool {
        self.has_vtable(b, HOTKEY_VTABLE, HOTKEY_BYTES)
    }

    pub(super) fn is_header(&self, w: u64) -> bool {
        self.is_widget(w) && self.class_is(w, HEADER_CLASS, HEADER_BYTES)
    }

    fn is_control(&self, b: u64) -> bool {
        self.has_vtable(b, CONTROL_VTABLE, CONTROL_BYTES)
    }

    /// A widget whose behaviour list is one: the title's functions that walk
    /// the list may have it.
    fn walkable(&self, w: u64) -> bool {
        self.is_widget(w) && behaviour_list(&self.s, w).is_some()
    }

    fn behaviours(&self, w: u64) -> Vec<u64> {
        if !self.is_widget(w) {
            return Vec::new();
        }
        behaviour_list(&self.s, w).unwrap_or_default()
    }

    /// The widget's behaviours of a class (and its subclasses), in order.
    fn behaviours_of(&self, w: u64, class: usize) -> Vec<u64> {
        let class = self.class_id(class);
        self.behaviours(w).into_iter().filter(|&b| self.class_is(b, class, BEHAVIOUR_BYTES)).collect()
    }

    fn behaviour_of(&self, w: u64, class: usize) -> Option<u64> {
        self.behaviours_of(w, class).first().copied()
    }

    // -- The tree --------------------------------------------------------

    /// The widget a behaviour sits on.
    pub(super) fn widget_of(&self, behaviour: u64) -> Option<u64> {
        let holder = rd::<u64>(behaviour + HOLDER);
        if !ptr_ok(holder) {
            return None;
        }
        Some(rd::<u64>(holder + 0x10)).filter(|&w| self.is_widget(w))
    }

    fn parent(&self, w: u64) -> Option<u64> {
        Some(rd::<u64>(w + WIDGET_PARENT)).filter(|&p| self.is_widget(p))
    }

    /// `w` and the widgets above it, the nearest first.
    pub(super) fn ancestors(&self, w: u64) -> Vec<u64> {
        let mut chain = Vec::new();
        let mut at = Some(w).filter(|&w| self.is_widget(w));
        while let Some(w) = at {
            if chain.len() == MAX_CLIMB {
                break;
            }
            chain.push(w);
            at = self.parent(w);
        }
        chain
    }

    pub(super) fn top(&self, w: u64) -> u64 {
        self.ancestors(w).last().copied().unwrap_or(w)
    }

    fn child_array(&self, w: u64) -> Vec<u64> {
        let count = u64::from(rd::<u32>(w + WIDGET_CHILD_COUNT).min(1024));
        let list = rd::<u64>(w + WIDGET_CHILD_LIST);
        if count == 0 || !heap_object(&self.s, list, count * 8) {
            return Vec::new();
        }
        (0..count).map(|i| rd::<u64>(list + i * 8)).collect()
    }

    /// The child widgets, hidden ones too.
    fn child_widgets(&self, w: u64) -> Vec<u64> {
        if !self.is_widget(w) {
            return Vec::new();
        }
        self.child_array(w).into_iter().filter(|&c| self.is_widget(c)).collect()
    }

    /// `w`, kept from an earlier update, is still part of a screen: every
    /// parent up to one of `tops` lists it. A freed widget whose memory was
    /// not used again is no longer in its parent's list.
    pub(super) fn attached(&self, w: u64, tops: &[u64]) -> bool {
        let chain = self.ancestors(w);
        chain.last().is_some_and(|top| tops.contains(top))
            && chain.windows(2).all(|pair| self.child_array(pair[1]).contains(&pair[0]))
    }

    /// The same for a behaviour: its widget is attached and still has it.
    pub(super) fn still_there(&self, behaviour: u64, tops: &[u64]) -> bool {
        heap_object(&self.s, behaviour, BEHAVIOUR_BYTES)
            && self.widget_of(behaviour).is_some_and(|w| self.attached(w, tops) && self.behaviours(w).contains(&behaviour))
    }

    pub(super) fn visible(&self, w: u64) -> bool {
        self.is_widget(w) && rd::<u32>(w + 0x148) & 0x400 == 0 && rd::<u8>(w + 0x153) == 1 && rd::<u8>(w + 0x155) == 1
    }

    /// Where the widget is, in the canvas' units.
    pub(super) fn rect(&self, w: u64) -> Rect {
        if !self.is_widget(w) {
            return NOWHERE;
        }
        let mut r = Vec4([0.0; 4]);
        // SAFETY: `fn(widget, &mut rect)`; a widget of the title.
        unsafe { self.function::<unsafe extern "C" fn(u64, *mut Vec4)>(WIDGET_RECT)(w, &mut r) };
        r.0
    }

    /// The children as the title walks them for the focus.
    fn children(&self, w: u64) -> Vec<u64> {
        if !self.is_widget(w) {
            return Vec::new();
        }
        let mut found: Vec<u64> = Vec::with_capacity(MAX_ITEMS);
        let functor = Functor {
            context: &raw mut found,
            call: collect_child as *const () as usize,
            manager: self.base + FUNCTOR_MANAGER,
            empty: self.base + EMPTY_FUNCTION,
            rest: [0; 4],
        };
        // SAFETY: `fn(widget, &functor)`; the functor and its context live
        // across the call, which keeps neither.
        unsafe { self.function::<unsafe extern "C" fn(u64, *const Functor)>(WIDGET_CHILDREN)(w, &functor) };
        found.retain(|&c| self.is_widget(c));
        found
    }

    // -- Navigations -----------------------------------------------------

    pub(super) fn active(&self, nav: u64) -> bool {
        rd::<u8>(nav + NAV_ACTIVE) == 1
    }

    pub(super) fn has_focus(&self, nav: u64) -> bool {
        rd::<u8>(nav + NAV_HAS_FOCUS) != 0
    }

    /// The navigation takes a focus or a stick now.
    pub(super) fn ready(&self, nav: u64) -> bool {
        rd::<u32>(nav + NAV_READY) != 0
    }

    /// The navigation and the ones above it.
    fn nav_ancestors(&self, nav: u64) -> Vec<u64> {
        let mut chain = Vec::new();
        let mut at = nav;
        while chain.len() < MAX_DEPTH * 2 && self.is_nav(at) {
            chain.push(at);
            at = rd::<u64>(at + NAV_PARENT);
        }
        chain
    }

    pub(super) fn root_of(&self, nav: u64) -> Option<u64> {
        self.nav_ancestors(nav).last().copied().filter(|&root| rd::<u64>(root + NAV_PARENT) == 0)
    }

    pub(super) fn focused(&self, nav: u64) -> u64 {
        if !self.is_nav(nav) {
            return 0;
        }
        // SAFETY: `fn(navigation) -> widget or 0`; a navigation.
        unsafe { self.function::<unsafe extern "C" fn(u64) -> u64>(FOCUSED_WIDGET)(nav) }
    }

    fn focusable(&self, w: u64, test: usize) -> bool {
        // SAFETY: `fn(widget) -> bool`; it walks the behaviour list, which
        // `walkable` read.
        self.walkable(w) && unsafe { self.function::<unsafe extern "C" fn(u64) -> u8>(test)(w) } & 1 != 0
    }

    /// The things under `nav` the title would focus.
    pub(super) fn items(&self, nav: u64) -> Vec<Item> {
        let mut found = Vec::new();
        self.items_into(nav, 0, &mut found);
        found
    }

    fn items_into(&self, nav: u64, depth: usize, found: &mut Vec<Item>) {
        if depth > MAX_DEPTH || found.len() >= MAX_ITEMS || !self.is_nav(nav) {
            return;
        }
        let Some(widget) = self.widget_of(nav) else { return };
        let count = rd::<u16>(nav + NAV_CHILD_COUNT);
        // With this flag the child navigations sit on the list's own items.
        let on_items = rd::<u8>(nav + NAV_FLAGS) & 4 != 0;
        if count != 0 && !on_items {
            let list = rd::<u64>(nav + NAV_CHILDREN);
            let count = u64::from(count.min(64));
            if !heap_object(&self.s, list, count * 8) {
                return;
            }
            for i in 0..count {
                let child = rd::<u64>(list + i * 8);
                if self.is_nav(child) && self.widget_of(child).is_some_and(|w| self.focusable(w, NAV_FOCUSABLE)) {
                    self.items_into(child, depth + 1, found);
                }
            }
            return;
        }
        let test = if count == 0 { ITEM_FOCUSABLE } else { NAV_FOCUSABLE };
        for child in self.children(widget) {
            if found.len() >= MAX_ITEMS {
                return;
            }
            if self.focusable(child, test) {
                found.push(Item { leaf: nav, widget: child, rect: self.rect(child) });
            }
        }
    }

    /// The screen of a root navigation, if it is on and shown.
    pub(super) fn screen(&self, root: u64) -> Option<Screen> {
        if !self.is_nav(root) || !self.active(root) || rd::<u64>(root + NAV_PARENT) != 0 {
            return None;
        }
        let widget = self.widget_of(root).filter(|&w| self.visible(w))?;
        Some(Screen {
            root,
            widget,
            canvas: self.rect(self.top(widget)),
            focused: self.focused(root),
            items: self.items(root),
        })
    }

    /// Every row of the screen's lists, also the ones scrolled out of them.
    pub(super) fn rows(&self, screen: &Screen) -> Vec<u64> {
        let mut rows: Vec<u64> = screen.items.iter().map(|i| i.widget).collect();
        for list in self.lists(&screen.items) {
            for child in self.children(list) {
                if !rows.contains(&child) {
                    rows.push(child);
                }
            }
        }
        rows
    }

    /// The widgets of the lists the items are in.
    pub(super) fn lists(&self, items: &[Item]) -> Vec<u64> {
        let mut leaves: Vec<u64> = items.iter().map(|i| i.leaf).collect();
        leaves.sort_unstable();
        leaves.dedup();
        leaves.into_iter().filter_map(|leaf| self.widget_of(leaf)).collect()
    }

    /// The input context above a screen's widget. `None`: not known.
    pub(super) fn layer(&self, root: u64) -> Option<Layer> {
        let mut names = Vec::new();
        for w in self.ancestors(self.widget_of(root)?) {
            names.push(rd::<u32>(w + WIDGET_NAME));
            let context = w + CONTEXT_IN_SCREEN;
            if rd::<u64>(context) != (self.base + CONTEXT_VTABLE) as u64 {
                continue;
            }
            let (depth, stack) = (rd::<u32>(context + CONTEXT_DEPTH), rd::<u64>(context + CONTEXT_STACK));
            if depth == 0 || depth > 64 || !ptr_ok(stack) {
                return None;
            }
            let entry = rd::<u64>(stack + u64::from(depth - 1) * 8);
            if !ptr_ok(entry) {
                return None;
            }
            // The layer's name is kept just before the entry.
            let top = rd::<u32>(entry - 8);
            return Some(Layer { context, on_top: top != 0 && names.contains(&top) });
        }
        None
    }

    // -- Focus and hover -------------------------------------------------

    /// Gives the focus to the item of `leaf` nearest to `at`, and updates the
    /// list's own index as a step of the D-pad does.
    pub(super) fn focus_nearest(&self, leaf: u64, at: Point) {
        if !self.is_nav(leaf) {
            return;
        }
        let at = Vec4([at[0], at[1], 0.0, 0.0]);
        // SAFETY: `fn(navigation, &point) -> bool`; a navigation, the point
        // lives across the call.
        let took = unsafe { self.function::<unsafe extern "C" fn(u64, *const Vec4) -> u8>(FOCUS_NEAREST)(leaf, &at) } & 1 != 0;
        if took {
            // SAFETY: `fn(navigation)`; the same navigation.
            unsafe { self.function::<unsafe extern "C" fn(u64)>(FOCUS_SYNC)(leaf) };
        }
    }

    /// The branch under `nav` loses the focus, as when the D-pad leaves it.
    pub(super) fn drop_focus(&self, nav: u64) {
        if self.is_nav(nav) {
            // SAFETY: `fn(navigation)`; a navigation.
            unsafe { self.function::<unsafe extern "C" fn(u64)>(DROP_BRANCH)(nav) };
        }
    }

    /// Moves the focus of `screen` to `target`. The panel that had it loses
    /// it first when the target is in another one. True: the target has it.
    pub(super) fn focus(&self, screen: &Screen, target: &Item) -> bool {
        let from = screen.items.iter().find(|i| i.widget == screen.focused);
        if let Some(from) = from.filter(|f| f.leaf != target.leaf) {
            let above_target = self.nav_ancestors(target.leaf);
            // The highest navigation above the old item that is not above the target.
            let branch = self.nav_ancestors(from.leaf).into_iter().take_while(|n| !above_target.contains(n)).last();
            if let Some(branch) = branch {
                self.drop_focus(branch);
            }
        }
        self.focus_nearest(target.leaf, super::geometry::centre(&target.rect));
        self.focused(screen.root) == target.widget
    }

    /// Takes the focus off every item of `nav` without giving it to another.
    pub(super) fn clear_focus(&self, nav: u64) {
        let holder = rd::<u64>(nav + HOLDER);
        if !self.is_nav(nav) || self.widget_of(nav).is_none() {
            return;
        }
        // SAFETY: `fn(holder) -> owner` and `fn(focus state, owner, new item
        // or 0, column, row)`, with the state of a navigation whose holder
        // and widget were just read, as the title's own stick step calls them.
        unsafe {
            let owner = self.function::<unsafe extern "C" fn(u64) -> u64>(NAV_OWNER)(holder);
            self.function::<unsafe extern "C" fn(u64, u64, u64, i32, i32)>(FOCUS_SET)(nav + NAV_FOCUS_STATE, owner, 0, -1, -1);
        }
    }

    /// The widget is of the class that keeps hover and focus bytes itself.
    /// Other widgets end before them.
    fn keeps_state(&self, w: u64) -> bool {
        // SAFETY: `fn(widget) -> bool`: the widget's own class test.
        self.is_widget(w) && unsafe { self.function::<unsafe extern "C" fn(u64) -> u8>(ITEM_KEEPS_FOCUS)(w) } & 1 != 0
    }

    /// Whether the item shows the focus. `None`: it cannot.
    pub(super) fn lit(&self, w: u64) -> Option<bool> {
        if self.keeps_state(w) {
            return Some(rd::<u8>(w + WIDGET_FOCUS) == 1);
        }
        self.behaviour_of(w, FOCUS_CLASS).map(|b| rd::<u8>(b + BEHAVIOUR_FOCUS) == 1)
    }

    /// Tells the item that it got or lost the focus, which lights it or not.
    /// The navigation's own focus does not move.
    pub(super) fn light(&self, w: u64, on: bool) {
        if !self.walkable(w) || self.lit(w).is_none() {
            return;
        }
        // SAFETY: `fn(widget)` and `fn(widget, 0)`; both walk the behaviour
        // list, which `walkable` read.
        unsafe {
            if on {
                self.function::<unsafe extern "C" fn(u64)>(ITEM_FOCUSED)(w);
            } else {
                self.function::<unsafe extern "C" fn(u64, u32)>(ITEM_UNFOCUSED)(w, 0);
            }
        }
    }

    pub(super) fn hovered(&self, w: u64) -> Option<bool> {
        self.keeps_state(w).then(|| rd::<u8>(w + WIDGET_HOVER) != 0)
    }

    pub(super) fn set_hovered(&self, w: u64, on: bool) {
        if self.walkable(w) && self.keeps_state(w) {
            // SAFETY: `fn(widget, on)`; a widget of the class with the hover
            // byte, whose behaviour list was read.
            unsafe { self.function::<unsafe extern "C" fn(u64, u8)>(SET_HOVERED)(w, u8::from(on)) };
        }
    }

    // -- Messages --------------------------------------------------------

    /// Hands `behaviour` a message of `class` through its own handler, if
    /// that is one of `known`. The handler's answer: 2 when it took it.
    fn hand(&self, behaviour: u64, class: u32, direction: i8, stick: Option<Point>, known: &[usize]) -> Option<u32> {
        if !heap_object(&self.s, behaviour, BEHAVIOUR_BYTES) {
            return None;
        }
        let vtable = rd::<u64>(behaviour);
        if !inside(self.s.rdata, vtable, (HANDLER_SLOT as u64 + 1) * 8) {
            return None;
        }
        let handler = rd::<u64>(vtable + HANDLER_SLOT as u64 * 8) as usize;
        if !known.iter().any(|&h| self.base + h == handler) {
            return None;
        }
        let tables = message_tables();
        let [x, y] = stick.unwrap_or_default();
        let message = Message {
            vtable: if stick.is_some() { &tables.typed } else { &tables.plain },
            direction,
            pad: [0; 3],
            class,
            x,
            y,
            tail: [0; 0x28],
        };
        // SAFETY: a handler `fn(behaviour, &message) -> u32` whose bytes were
        // compared; the message lives across the call.
        Some(unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u64, *const Message) -> u32>(handler)(behaviour, &message) })
    }

    /// Hands a hotkey the message it waits for. True: it took it.
    pub(super) fn press_hotkey(&self, hotkey: u64) -> bool {
        self.is_hotkey(hotkey) && self.hand(hotkey, rd::<u32>(hotkey + WANTS), 0, None, &[HOTKEY_HANDLER]) == Some(2)
    }

    pub(super) fn hotkey_on(&self, hotkey: u64) -> bool {
        self.is_hotkey(hotkey) && rd::<u8>(hotkey + HOTKEY_ON) == 1
    }

    pub(super) fn hotkey_name(&self, hotkey: u64) -> u32 {
        rd::<u32>(hotkey + HOTKEY_NAME)
    }

    pub(super) fn hotkeys_of(&self, w: u64) -> Vec<u64> {
        self.behaviours(w).into_iter().filter(|&b| self.is_hotkey(b)).collect()
    }

    pub(super) fn waits_for(&self, behaviour: u64) -> u32 {
        rd::<u32>(behaviour + WANTS)
    }

    /// The nearest hotkey on `w` or above it that waits for `class`.
    pub(super) fn hotkey_above(&self, w: u64, class: u32, only_on: bool) -> Option<u64> {
        self.ancestors(w)
            .into_iter()
            .flat_map(|w| self.hotkeys_of(w))
            .find(|&h| self.waits_for(h) == class && (!only_on || self.hotkey_on(h)))
    }

    /// What the pad's A drives on an item: its tab, else the selectable that
    /// waits for accept, else the first that is not "reset this option".
    fn selectable(&self, w: u64) -> Option<u64> {
        if let Some(tab) = self.behaviour_of(w, TAB_CLASS) {
            return Some(tab);
        }
        let all = self.behaviours_of(w, SELECTABLE_CLASS);
        let waiting = |class: u32| all.iter().copied().find(|&b| self.waits_for(b) == class);
        waiting(ACCEPT).or_else(|| all.iter().copied().find(|&b| self.waits_for(b) != RESET_ONE))
    }

    /// Hands the item's selectable that waits for `class` that message.
    pub(super) fn select_with(&self, w: u64, class: u32) -> bool {
        self.behaviours_of(w, SELECTABLE_CLASS)
            .into_iter()
            .find(|&b| self.waits_for(b) == class)
            .is_some_and(|b| self.hand(b, class, 0, None, &[SELECTABLE_HANDLER]) == Some(2))
    }

    /// The pad's A on the item, through its own handler. True: it took it.
    pub(super) fn accept_by_item(&self, w: u64) -> bool {
        self.selectable(w)
            .is_some_and(|b| self.hand(b, self.waits_for(b), 0, None, &[SELECTABLE_HANDLER, TAB_HANDLER]) == Some(2))
    }

    /// The pad's A on a focused item: its own selectable, or without one the
    /// screen's hotkey for accept.
    pub(super) fn accept(&self, w: u64) -> bool {
        let Some(selectable) = self.selectable(w) else {
            return self.hotkey_above(w, ACCEPT, true).is_some_and(|h| self.press_hotkey(h));
        };
        match self.hand(selectable, self.waits_for(selectable), 0, None, &[SELECTABLE_HANDLER, TAB_HANDLER]) {
            Some(answer) if answer != 0 => true,
            // Its handler did not want it: the activation the handler ends in.
            // SAFETY: `fn(selectable, flags) -> u32`; a selectable by its
            // class, with the flag the pad's accept has.
            _ => unsafe { self.function::<unsafe extern "C" fn(u64, u32) -> u32>(ACTIVATE)(selectable, 8) != 0 },
        }
    }

    // -- Values ----------------------------------------------------------

    /// The item's value as a range, if it has one.
    pub(super) fn range_of(&self, w: u64) -> Option<u64> {
        self.behaviour_of(w, RANGED_CLASS)
    }

    /// Sets the item's range to a place on its bar (0..1). False: it has none
    /// that can be changed now.
    pub(super) fn set_range(&self, w: u64, to: f32) -> bool {
        let Some(range) = self.range_of(w).filter(|&range| range_settable(&self.s, range, w)) else { return false };
        // SAFETY: `fn(range, place)`; the item's range by its class, with
        // steps the setter comes to the end of.
        unsafe { self.function::<unsafe extern "C" fn(u64, f32)>(RANGED_SET)(range, to) };
        true
    }

    /// One step of the item's value, as the D-pad's left or right. False: the
    /// item has no value to step.
    pub(super) fn adjust(&self, w: u64, direction: i8) -> bool {
        let Some(adjustable) = self.behaviour_of(w, ADJUSTABLE_CLASS) else { return false };
        let mut class = 0u32;
        // SAFETY: `fn(kind, flag, &mut class)`: gives the class of the
        // message the adjustable waits for, from its own two fields.
        unsafe {
            self.function::<unsafe extern "C" fn(u32, u8, *mut u32)>(ADJUST_TYPE)(
                rd::<u32>(adjustable + 0x90),
                rd::<u8>(adjustable + 0x94),
                &mut class,
            );
        }
        self.hand(adjustable, class, direction, None, &[ADJUSTABLE_HANDLER]).is_some()
    }

    /// The arrows and bar drawn in a row.
    pub(super) fn controls(&self, item: &Item) -> Controls {
        let mut parts = Vec::new();
        let mut level = vec![item.widget];
        for _ in 0..4 {
            level = level.iter().flat_map(|&w| self.child_widgets(w)).take(MAX_ITEMS).collect();
            parts.extend(level.iter().filter(|&&w| self.visible(w)).map(|&w| self.rect(w)));
        }
        controls_in(&item.rect, &parts)
    }

    // -- Steps -----------------------------------------------------------

    fn step(&self, nav: u64, vtable: usize, value: [u8; 8]) -> u32 {
        if !self.is_nav(nav) {
            return 0;
        }
        let message = TitleMessage { vtable: (self.base + vtable) as u64, zero: 0, value, tail: [0; 0x28] };
        // SAFETY: `fn(navigation, &message) -> u32` with a message of the
        // title's own class, laid out as the title does; it lives across the call.
        unsafe { self.function::<unsafe extern "C" fn(u64, *const TitleMessage) -> u32>(NAV_STEP)(nav, &message) }
    }

    /// One step of the D-pad in the list. False: it was at its end.
    pub(super) fn step_by(&self, nav: u64, dx: i8, dy: i8) -> bool {
        self.step(nav, STEP_VTABLE, [dx as u8, dy as u8, 0, 0, 0, 0, 0, 0]) == 2
    }

    /// The right stick held towards `[x, y]` in a wheel.
    pub(super) fn point_stick(&self, nav: u64, [x, y]: Point) {
        let mut value = [0; 8];
        value[..4].copy_from_slice(&x.to_le_bytes());
        value[4..].copy_from_slice(&y.to_le_bytes());
        self.step(nav, ANALOG_VTABLE, value);
    }

    /// The column and row the list's focus is at (-1: it has none).
    pub(super) fn grid(&self, nav: u64) -> (i32, i32) {
        (rd::<i32>(nav + NAV_GRID), rd::<i32>(nav + NAV_GRID + 4))
    }

    /// Scrolls the smallest panel at `p` that the right stick scrolls.
    /// False: there is none.
    pub(super) fn scroll_panel(&self, top: u64, p: Point, by: f32) -> bool {
        let mut best: Option<(f32, u64)> = None;
        let mut queue = VecDeque::from([top]);
        for _ in 0..MAX_WALK {
            let Some(w) = queue.pop_front() else { break };
            if w != top && !self.visible(w) {
                continue;
            }
            if let Some(panel) = self.behaviours(w).into_iter().find(|&b| self.has_vtable(b, PANEL_VTABLE, PANEL_BYTES)) {
                let r = self.rect(w);
                let area = r[2] * r[3];
                if super::geometry::contains(&r, p) && best.is_none_or(|(smallest, _)| area < smallest) {
                    best = Some((area, panel));
                }
            }
            queue.extend(self.child_widgets(w));
        }
        let Some((_, panel)) = best else { return false };
        self.hand(panel, PANEL_STICK, 0, Some([0.0, by]), &[PANEL_HANDLER]);
        true
    }

    // -- Tabs ------------------------------------------------------------

    /// Walks the trees under `tops` for tab bars and tabs.
    pub(super) fn find_bars(&self, tops: &[u64]) -> Bars {
        let mut bars = Bars::default();
        let mut queue: VecDeque<u64> = tops.iter().copied().collect();
        for _ in 0..MAX_WALK {
            let Some(w) = queue.pop_front() else { break };
            if !self.is_widget(w) {
                continue;
            }
            let shown = self.visible(w);
            if bars.header == 0 && shown && self.is_header(w) {
                bars.header = w;
            }
            if self.behaviour_of(w, TAB_CLASS).is_some() {
                bars.tabs.push(w);
            }
            if bars.control == 0
                && shown
                && let Some(control) = self.behaviour_of(w, CONTROL_CLASS).filter(|&c| self.is_control(c))
            {
                bars.control = control;
                bars.control_widget = w;
                bars.control_tabs = self.control_tabs(control, w);
            }
            queue.extend(self.child_widgets(w));
        }
        bars
    }

    /// The control's tabs by index: the first level under it with as many
    /// visible widgets as it has tabs, from left to right.
    fn control_tabs(&self, control: u64, widget: u64) -> Vec<u64> {
        let count = rd::<u32>(control + CONTROL_COUNT) as usize;
        if !(2..=32).contains(&count) {
            return Vec::new();
        }
        let mut level = vec![widget];
        for _ in 0..6 {
            level = level.iter().flat_map(|&w| self.child_widgets(w)).take(MAX_ITEMS).collect();
            let mut shown: Vec<(f32, u64)> = level
                .iter()
                .filter(|&&w| self.visible(w))
                .map(|&w| (self.rect(w), w))
                .filter(|(r, _)| rect_ok(r))
                .map(|(r, w)| (r[0], w))
                .collect();
            if shown.len() == count {
                shown.sort_by(|a, b| a.0.total_cmp(&b.0));
                return shown.into_iter().map(|(_, w)| w).collect();
            }
        }
        Vec::new()
    }

    /// The control still sits on its widget.
    fn control_of(&self, bars: &Bars) -> Option<u64> {
        Some(bars.control).filter(|&c| c != 0 && self.is_control(c) && self.behaviours(bars.control_widget).contains(&c))
    }

    /// Goes to a tab of the control, as its own previous and next do.
    pub(super) fn select_control_tab(&self, bars: &Bars, tab: Tab) {
        let Some(control) = self.control_of(bars) else { return };
        let to = match tab {
            Tab::At(to) => to,
            Tab::Before | Tab::After => {
                let step = if tab == Tab::Before { TAB_PREV } else { TAB_NEXT };
                // SAFETY: `fn(control) -> bool`; a tab control by its class.
                unsafe { self.function::<unsafe extern "C" fn(u64) -> u8>(step)(control) };
                return;
            }
        };
        let from = rd::<i32>(control + CONTROL_INDEX);
        if from == to || to < 0 || to >= rd::<i32>(control + CONTROL_COUNT) {
            return;
        }
        // SAFETY: the index field of a control that is on the screen, written
        // on the title's interface thread, where the title itself writes it
        // before the same call; the value is one of its tabs. Then
        // `fn(control, old index, forward)`.
        unsafe {
            if crate::memcheck::write::<i32>((control + CONTROL_INDEX) as usize, to) {
                self.function::<unsafe extern "C" fn(u64, i32, u8)>(TAB_APPLY)(control, from, u8::from(to > from));
            }
        }
    }

    /// The widget that holds the tab bar's tabs.
    fn header_tabs(&self, header: u64) -> Option<u64> {
        let holder = rd::<u64>(header + HEADER_ITEMS);
        if !heap_object(&self.s, holder, 0x10) {
            return None;
        }
        Some(rd::<u64>(holder + 8)).filter(|&w| self.is_widget(w))
    }

    /// What of the tab bar is at `p`: a tab, or the arrow on either side.
    pub(super) fn header_at(&self, header: u64, p: Point) -> Option<Tab> {
        use super::geometry::contains;
        if !self.is_header(header) {
            return None;
        }
        let holder = self.header_tabs(header);
        if let Some(holder) = holder {
            let tabs = self.child_array(holder);
            let hit = tabs.iter().position(|&t| {
                self.visible(t) && self.class_is(t, HEADER_TAB_CLASS, WIDGET_BYTES) && contains(&self.rect(t), p)
            });
            if let Some(i) = hit {
                return Some(Tab::At(i as i32));
            }
        }
        // The arrows are beside the bar, or beside its tabs inside it.
        for of in [Some(header), holder].into_iter().flatten() {
            let bar = self.rect(of);
            let Some(parent) = self.parent(of).filter(|_| rect_ok(&bar)) else { continue };
            for beside in self.child_widgets(parent) {
                if beside == of || !self.visible(beside) {
                    continue;
                }
                let r = self.rect(beside);
                if !contains(&r, p) || r[1] >= bar[1] + bar[3] || r[1] + r[3] <= bar[1] {
                    continue;
                }
                if r[0] + r[2] <= bar[0] + 1.0 {
                    return Some(Tab::Before);
                }
                if r[0] >= bar[0] + bar[2] - 1.0 {
                    return Some(Tab::After);
                }
            }
        }
        None
    }

    pub(super) fn header_index(&self, header: u64) -> i32 {
        rd::<i32>(header + HEADER_INDEX)
    }

    /// The tab bar is still changing its tab.
    pub(super) fn header_changing(&self, header: u64) -> bool {
        rd::<u8>(header + HEADER_CHANGING) == 2
    }

    /// The index the bar's own previous or next would go to.
    pub(super) fn header_target(&self, header: u64, tab: Tab) -> i32 {
        let next = match tab {
            Tab::At(i) => return i,
            Tab::Before => HEADER_PREV,
            Tab::After => HEADER_NEXT,
        };
        if !self.is_header(header) {
            return -1;
        }
        // SAFETY: `fn(tab bar) -> index`; a tab bar by its class.
        unsafe { self.function::<unsafe extern "C" fn(u64) -> i32>(next)(header) }
    }

    /// One step of the bar through its own input object, as the shoulder
    /// buttons give it. `None`: the bar has no such object.
    pub(super) fn header_step(&self, header: u64, forward: bool) -> Option<bool> {
        let input = header + HEADER_INPUT;
        if !self.is_header(header) || rd::<u64>(input) != (self.base + BAR_INPUT_VTABLE) as u64 {
            return None;
        }
        let step = BarStep {
            vtable: &message_tables().bar,
            zero: 0,
            dx: if forward { 1 } else { -1 },
            dy: 0,
            pad: [0; 6],
            class: rd::<u32>(input + HEADER_INPUT_WANTS),
            kind: BAR_STEP,
        };
        // SAFETY: the object's own handler `fn(object, &message) -> u32`; the
        // object is the one inside a tab bar, by its vtable.
        Some(unsafe { self.function::<unsafe extern "C" fn(u64, *const BarStep) -> u32>(BAR_HANDLER)(input, &step) } == 2)
    }

    /// Goes straight to a tab of the bar.
    pub(super) fn header_select(&self, header: u64, to: i32, forward: bool) {
        if self.is_header(header) {
            // SAFETY: `fn(tab bar, index, forward)`; a tab bar by its class
            // and the index of one of its tabs.
            unsafe { self.function::<unsafe extern "C" fn(u64, i32, u8)>(HEADER_SELECT)(header, to, u8::from(forward)) };
        }
    }

    // -- The world map and the weapon wheel ------------------------------

    /// The map's own widget, by the map's input handler.
    pub(super) fn map_widget(&self, handler: u64) -> Option<u64> {
        if !self.has_vtable(handler, MAP_CURSOR_VTABLE, MAP_CURSOR_BYTES) {
            return None;
        }
        self.widget_of(handler)
    }

    /// The navigations' roots and the hotkeys under `top`.
    pub(super) fn walk(&self, top: u64) -> (Vec<u64>, Vec<u64>) {
        let (mut roots, mut hotkeys) = (Vec::new(), Vec::new());
        let mut queue = VecDeque::from([top]);
        for _ in 0..MAX_WALK {
            let Some(w) = queue.pop_front() else { break };
            for b in self.behaviours(w) {
                if self.is_nav(b) {
                    if let Some(root) = self.root_of(b).filter(|r| !roots.contains(r)) {
                        roots.push(root);
                    }
                } else if self.is_hotkey(b) {
                    hotkeys.push(b);
                }
            }
            queue.extend(self.child_widgets(w));
        }
        (roots, hotkeys)
    }

    /// The navigation's widget is a wheel, and shown.
    pub(super) fn is_wheel(&self, nav: u64) -> bool {
        self.is_nav(nav)
            && self.widget_of(nav).is_some_and(|w| rd::<u64>(w) == (self.base + RADIAL_VTABLE) as u64 && self.visible(w))
    }

    /// The angles (degrees) of a wheel's item.
    pub(super) fn sector(&self, item: u64) -> Option<(f32, f32)> {
        let p = rd::<u64>(item + SECTOR);
        if !self.has_vtable(p, SECTOR_VTABLE, SECTOR_BYTES) {
            return None;
        }
        let (start, end) = (rd::<f32>(p + 0x18), rd::<f32>(p + 0x1c));
        (start.is_finite() && end.is_finite()).then_some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: usize = 0x1000;
    const RDATA: usize = 0x2000;
    const SIZE: usize = 0x3000;
    /// Where the fake image keeps a class test, its getter and a vtable.
    const TEST: usize = TEXT + 0x100;
    const GETTER: usize = TEXT + 0x200;
    const VTABLE: usize = RDATA + 0x40;

    /// A mapped image of two sections with one class in it.
    struct Fake(Vec<u64>);

    impl Fake {
        fn new() -> Self {
            let mut fake = Self(vec![0; SIZE / 8]);
            fake.put(0x3c, &0x80u32.to_le_bytes());
            // Two sections; no optional header.
            fake.put(0x86, &2u16.to_le_bytes());
            for (i, (name, at)) in [(*b".text\0\0\0", TEXT), (*b".rdata\0\0", RDATA)].into_iter().enumerate() {
                let section = 0x98 + i * 40;
                fake.put(section, &name);
                fake.put(section + 8, &0x1000u32.to_le_bytes());
                fake.put(section + 12, &(at as u32).to_le_bytes());
            }
            fake.put(TEST, ISA_SHAPES[0]);
            let call_end = TEST + ISA_SHAPES[0].len() + 4;
            fake.put(call_end - 4, &((GETTER - call_end) as i32).to_le_bytes());
            fake.put(GETTER, &[0x8b, 0x05, 0, 0, 0, 0, 0x89, 0x01, 0xc3]);
            let test = fake.at(TEST);
            fake.put(VTABLE + 0x18, &test.to_le_bytes());
            fake
        }

        fn at(&self, offset: usize) -> u64 {
            self.0.as_ptr() as u64 + offset as u64
        }

        fn put(&mut self, at: usize, bytes: &[u8]) {
            assert!(at + bytes.len() <= SIZE);
            // SAFETY: inside our own allocation (checked).
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.0.as_mut_ptr().cast::<u8>().add(at), bytes.len()) };
        }

        fn sections(&self) -> Sections {
            // SAFETY: a readable image of this size.
            unsafe { Sections::of(self.at(0) as usize, SIZE) }.expect("two sections")
        }
    }

    #[test]
    fn the_sections_come_from_the_headers() {
        let mut fake = Fake::new();
        let s = fake.sections();
        assert_eq!(s.text, (fake.at(TEXT), fake.at(TEXT + 0x1000)));
        assert_eq!(s.rdata, (fake.at(RDATA), fake.at(SIZE)));
        // A section that reaches out of the image is none.
        fake.put(0x98 + 40 + 8, &0x1001u32.to_le_bytes());
        // SAFETY: as in `sections`.
        assert!(unsafe { Sections::of(fake.at(0) as usize, SIZE) }.is_none());
    }

    #[test]
    fn only_a_class_test_of_the_known_shape_is_called() {
        let mut fake = Fake::new();
        let s = fake.sections();
        assert!(isa_shaped(&s, fake.at(TEST)));
        assert!(!isa_shaped(&s, fake.at(TEST + 1)));
        assert!(!isa_shaped(&s, fake.at(RDATA)), "not code");
        // Its first call goes to something else than a getter.
        fake.put(GETTER, &[0x90]);
        assert!(!isa_shaped(&s, fake.at(TEST)));
    }

    #[test]
    fn a_vtable_lies_in_the_read_only_data() {
        let fake = Fake::new();
        let s = fake.sections();
        assert!(testable(&s, fake.at(VTABLE)));
        assert!(!testable(&s, fake.at(VTABLE + 8)), "its fourth function is no class test");
        assert!(!testable(&s, fake.at(TEXT)));
        assert!(!testable(&s, 0));
    }

    #[test]
    fn an_object_is_readable_and_outside_the_image() {
        let fake = Fake::new();
        let s = fake.sections();
        let object = Box::new([0u64; 4]);
        let at = object.as_ptr() as u64;
        assert!(heap_object(&s, at, 32));
        assert!(!heap_object(&s, at + 1, 8));
        assert!(!heap_object(&s, fake.at(RDATA), 8));
        assert!(!heap_object(&s, 0x1_0000_0000_0000, 8));
        assert!(!heap_object(&s, 8, 8));
    }

    #[test]
    fn a_widgets_behaviours_are_all_behaviours_or_the_list_is_none() {
        let fake = Fake::new();
        let s = fake.sections();
        let mut behaviour = Box::new([0u64; BEHAVIOUR_BYTES as usize / 8]);
        behaviour[0] = fake.at(VTABLE);
        let stranger = Box::new([0u64; BEHAVIOUR_BYTES as usize / 8]);
        let mut entries = Box::new([behaviour.as_ptr() as u64, 0]);
        let mut list = Box::new([entries.as_ptr() as u64, 2]);
        let mut widget = Box::new([0u64; WIDGET_BYTES as usize / 8]);
        let at = widget.as_ptr() as u64;
        assert_eq!(behaviour_list(&s, at), Some(Vec::new()), "no list yet");
        widget[WIDGET_BEHAVIOURS as usize / 8] = list.as_ptr() as u64;
        assert_eq!(behaviour_list(&s, at), Some(vec![behaviour.as_ptr() as u64]), "an empty entry is passed over");
        std::hint::black_box(&mut entries)[1] = stranger.as_ptr() as u64;
        assert_eq!(behaviour_list(&s, at), None, "one entry is something else");
        std::hint::black_box(&mut list)[1] = MAX_BEHAVIOURS + 1;
        assert_eq!(behaviour_list(&s, at), None, "too long to be one");
    }

    #[test]
    fn a_range_is_set_only_when_the_pad_could_and_its_steps_end() {
        assert!(steps_end(0.01, 0.0, 1.0) && steps_end(1.0, -5.0, 5.0) && steps_end(1.0, 3.0, 3.0));
        for step in [0.0, -0.1, f64::NAN, 1e-9] {
            assert!(!steps_end(step, 0.0, 1.0), "{step}");
        }
        assert!(!steps_end(1.0, 1e17, 1e17 + 64.0), "too small to change the value");
        assert!(!steps_end(0.1, 1.0, 0.0) && !steps_end(0.1, 0.0, f64::INFINITY) && !steps_end(0.1, f64::NAN, 1.0));

        let fake = Fake::new();
        let s = fake.sections();
        // Built anew for each case, so that no pointer outlives a change.
        let settable = |on: u8, always: u8, takes_input: u8, step: f64| {
            let mut range = Box::new([0u64; RANGE_BYTES as usize / 8]);
            range[BEHAVIOUR_ON as usize / 8] = u64::from(on) << 32;
            range[BEHAVIOUR_ALWAYS as usize / 8] = u64::from(always);
            range[RANGE_STEP as usize / 8] = step.to_bits();
            range[RANGE_END as usize / 8] = 1f64.to_bits();
            let mut widget = Box::new([0u64; WIDGET_BYTES as usize / 8]);
            widget[WIDGET_TAKES_INPUT as usize / 8] = u64::from(takes_input) << 24;
            range_settable(&s, range.as_ptr() as u64, widget.as_ptr() as u64)
        };
        assert!(settable(1, 0, 1, 0.01));
        assert!(settable(1, 2, 0, 0.01), "takes input whatever the widget says");
        assert!(!settable(0, 2, 1, 0.01), "off");
        assert!(!settable(1, 0, 0, 0.01), "the option is greyed out");
        assert!(!settable(1, 0, 1, 0.0), "no step");
        assert!(!range_settable(&s, 0, 0));
    }

    #[test]
    fn our_messages_answer_as_the_titles_do() {
        let tables = message_tables();
        let message =
            Message { vtable: &tables.typed, direction: 0, pad: [0; 3], class: PANEL_STICK, x: 0.0, y: 1.0, tail: [0; 0x28] };
        let mut id = 0u32;
        // SAFETY: our own messages, handed to their own functions.
        unsafe {
            assert_eq!(message_is(&message, &PANEL_STICK), 1);
            assert_eq!(message_is(&message, &ACCEPT), 0);
            assert_eq!(message_is(&message, std::ptr::null()), 0);
            message_class(&message, &mut id);
            assert_eq!(id, PANEL_STICK);
            message_no_id(&message, &mut id);
            assert_eq!(id, 0);
            let step = BarStep { vtable: &tables.bar, zero: 0, dx: 1, dy: 0, pad: [0; 6], class: 7, kind: BAR_STEP };
            assert_eq!((bar_is(&step, &7), bar_is(&step, &BAR_STEP)), (1, 0));
            bar_class(&step, &mut id);
            assert_eq!(id, 7);
            bar_kind(&step, &mut id);
            assert_eq!(id, BAR_STEP);
        }
    }
}
