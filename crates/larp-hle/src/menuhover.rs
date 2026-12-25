//! The mouse pointer on the title's menus (build 1.0.2.1; RVAs from the
//! preferred base `0x140000000`): the entry under the pointer is selected,
//! a left click is A, a right click B, the wheel the D-pad's up and down and
//! the side buttons the shoulders. Off unless `menu_hover = on` in
//! `controls.ini` (or `LARP_MENU_HOVER=1`); read once, at start.
//!
//! Ported from VODKA (`crates/larp-hle/src/mouselook.rs` and
//! `modules/gameinput/menumouse.rs`, GPL-3.0-or-later,
//! github.com/skuza-oss/vodka, v0.7.3: the screen hook, its tree walk and
//! the clicks from commit ce75e9b, the list-row filter and clip check from
//! 74d76f8 by skuza-oss). VODKA names Darner's fwui hooks as its own source
//! for them, as `crate::mapmouse` does for the map's half.
//!
//! While a menu of the title's is up (the pause and shop menus, the frontend,
//! a modal; not the world map, which is `crate::mapmouse`'s, and not F10) and
//! the mouse is used, `gameinput::mouse` lets the mouse go, as it does for
//! the map, and hands its window messages to [`on_message`]. The pointer's
//! place goes to the title's own focus code, on the title's UI thread: a hook
//! at the entry of the loop that updates every screen's focus
//! (`0x1422bf310`, `ecx` screens at `rdx`) walks the screens' focus trees
//! for the smallest focusable widget, or list row, under the pointer and
//! asks the title's focus controller (or manager) to target it, exactly as a
//! D-pad move would. Only a pointer that moved since the last frame selects,
//! so the keys still move the selection under a resting pointer.
//!
//! Nine functions of the title are called (the widget's bounds, the two
//! "is focusable" tests, the list's row lookup and item id, and the two
//! "set target" / "process focus" pairs). The hook is placed only when the
//! image is build 1.0.2.1 and the first bytes of the loop and of all nine
//! are that build's: a call into anything else would run unknown code.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::mousehook::HudMenuState;

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";
const PREFERRED: usize = 0x1_4000_0000;

/// The loop that updates each screen's focus: `(count, screens)`.
const UI_SCREENS_LOOP: usize = 0x022b_f310;
const UI_SCREENS_LOOP_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
/// A widget's rectangle, written to a 16-byte aligned `[f32; 4]` (x, y, w, h).
const FWUI_GET_BOUNDS: usize = 0x0108_abf0;
const FWUI_GET_BOUNDS_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48];
/// Whether a focus controller's node can take the focus.
const FWUI_IS_FOCUSABLE_1: usize = 0x0232_f250;
const FWUI_IS_FOCUSABLE_1_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
/// The same for a focus manager's node.
const FWUI_IS_FOCUSABLE_2: usize = 0x02a2_95f0;
const FWUI_IS_FOCUSABLE_2_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
/// A widget's dynamic list, null when it is no list.
const FWUI_DYN_LIST_WIDGET: usize = 0x008e_84e0;
const FWUI_DYN_LIST_WIDGET_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
/// The item id of a list's `n`th row, -1 for none.
const FWUI_LIST_ITEM_ID0: usize = 0x02a2_bc50;
const FWUI_LIST_ITEM_ID0_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6];
/// A focus controller takes the item asked for at `+0x180`: `(node, how, flag)`.
const FWUI_CTRL_PROCESS_FOCUS: usize = 0x0232_e580;
const FWUI_CTRL_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];
/// A focus controller targets a widget: `(root, target, how)`.
const FWUI_CTRL_SET_TARGET: usize = 0x0232_f300;
const FWUI_CTRL_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
/// The focus manager's pair of the two above (item asked for at `+0x178`).
const FWUI_MGR_PROCESS_FOCUS: usize = 0x02a2_8670;
const FWUI_MGR_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const FWUI_MGR_SET_TARGET: usize = 0x02a2_8820;
const FWUI_MGR_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];
/// The vtable of the highlight a selectable row of the pause and settings
/// lists has as a child (their headers and separators have none).
const ROW_HIGHLIGHT_VTABLE: usize = 0x061a_0f90;
/// Non-zero while the title holds an extra pause (a prompt over the world).
const EXTRA_PAUSE: usize = 0x0745_3ed0;
/// The modal manager; the count of modals shown at `+0x14`.
const UI_MODAL_MGR: usize = 0x09e2_4df8;

/// Every title function the hook calls, with the first bytes it must have.
const CALLED: [(&str, usize, &[u8]); 9] = [
    ("widget bounds", FWUI_GET_BOUNDS, &FWUI_GET_BOUNDS_PROLOGUE),
    ("controller focusable", FWUI_IS_FOCUSABLE_1, &FWUI_IS_FOCUSABLE_1_PROLOGUE),
    ("manager focusable", FWUI_IS_FOCUSABLE_2, &FWUI_IS_FOCUSABLE_2_PROLOGUE),
    ("list widget", FWUI_DYN_LIST_WIDGET, &FWUI_DYN_LIST_WIDGET_PROLOGUE),
    ("list item id", FWUI_LIST_ITEM_ID0, &FWUI_LIST_ITEM_ID0_PROLOGUE),
    ("controller process focus", FWUI_CTRL_PROCESS_FOCUS, &FWUI_CTRL_PROCESS_FOCUS_PROLOGUE),
    ("controller set target", FWUI_CTRL_SET_TARGET, &FWUI_CTRL_SET_TARGET_PROLOGUE),
    ("manager process focus", FWUI_MGR_PROCESS_FOCUS, &FWUI_MGR_PROCESS_FOCUS_PROLOGUE),
    ("manager set target", FWUI_MGR_SET_TARGET, &FWUI_MGR_SET_TARGET_PROLOGUE),
];

/// How long a click holds its button, at least.
const PULSE_US: u64 = 80_000;
/// A wheel notch: its D-pad press this long, then none this long.
const WHEEL_PULSE_US: u64 = 70_000;
const WHEEL_GAP_US: u64 = 40_000;
/// Notches that may wait for their press.
const WHEEL_BACKLOG: i32 = 16;

/// `menu_hover` in `controls.ini`, else `LARP_MENU_HOVER`; off by default.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    use crate::modules::gameinput::mouse;
    mouse::mnk_enabled()
        && match mouse::controls_entry("menu_hover").or_else(|| mouse::controls_entry("menuhover")) {
            Some(v) => larp_core::switch::value_on("controls.ini (menu_hover)", Some(std::ffi::OsStr::new(&v))),
            None => larp_core::switch::on("LARP_MENU_HOVER"),
        }
});

/// The image, once the hook is in (0: off, and every entry point here does nothing).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// A menu of the title's is up, as the last keyboard-and-mouse poll saw
/// it, and when that was. The poll pauses while a pad is in use, under
/// `F10` and while the title is held: its word is then soon too old to act on.
static MENU: AtomicBool = AtomicBool::new(false);
static MENU_AT_US: AtomicU64 = AtomicU64::new(0);
/// How old the poll's word may be (it comes every 8 ms).
const MENU_MAX_AGE_US: u64 = 250_000;
/// The pointer, as a share of the title's interface (0..1 each way): x in
/// the low half, y in the high half, in one word so that the hook's thread
/// never reads one half of a move with the other half of the one before.
static CURSOR: AtomicU64 = AtomicU64::new(0x3f00_0000_3f00_0000);
/// Counts the pointer's moves; [`HOVER_TAKEN`] is the count the hook last saw.
static HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static HOVER_TAKEN: AtomicU64 = AtomicU64::new(0);
/// The kinds of selection `play.log` has a line for ([`Hover::kind`]'s bits).
static LOGGED_KINDS: AtomicU8 = AtomicU8::new(0);
static CLICKS: Mutex<Clicks> = Mutex::new(Clicks::NEW);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// Whether the mouse is the menus' now: the hook is in, a menu of the
/// title's is up (said by a poll not long ago) and F10 is closed. One load
/// while the option is off.
pub fn active() -> bool {
    BASE.load(Ordering::Relaxed) != 0
        && MENU.load(Ordering::Relaxed)
        && fresh(now_us().saturating_sub(MENU_AT_US.load(Ordering::Relaxed)))
        && !crate::settings::is_open()
}

fn fresh(age_us: u64) -> bool {
    age_us <= MENU_MAX_AGE_US
}

/// Whether the title shows a menu the pointer is for: its pause / shop menu
/// or frontend (`hud`), or one the HUD probe does not see (`extra`: a modal,
/// an extra pause, no player yet); never while the world map is open, which
/// has a pointer of its own.
fn menu_mode(hud: HudMenuState, extra: bool, map_open: bool) -> bool {
    !map_open && (extra || matches!(hud, HudMenuState::Open | HudMenuState::Unknown))
}

/// The two menu signs the HUD probe leaves out.
fn extra_menu(base: usize) -> bool {
    // SAFETY: `BASE` is set only for build 1.0.2.1, whose `.data` holds both;
    // the modal manager is checked before it is read through.
    unsafe {
        if ((base + EXTRA_PAUSE) as *const u32).read_unaligned() != 0 {
            return true;
        }
        let modal = ((base + UI_MODAL_MGR) as *const u64).read_unaligned();
        ptr_ok(modal) && ((modal + 0x14) as *const u32).read_unaligned() != 0
    }
}

fn discard_pending_hover() {
    HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Acquire), Ordering::Release);
}

fn update_menu_state(on: bool, now: u64) {
    let last = MENU_AT_US.swap(now, Ordering::Relaxed);
    let stale = last == 0 || now.saturating_sub(last) > MENU_MAX_AGE_US;
    let changed = MENU.swap(on, Ordering::Relaxed) != on;
    if stale || changed {
        // A click or move from the previous menu/context must not affect the next one.
        discard_pending_hover();
        *lock(&CLICKS) = Clicks::NEW;
    }
}

/// From each input poll: what the title shows now.
pub(crate) fn note_poll(hud: HudMenuState, map_open: bool) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let on = menu_mode(hud, extra_menu(base), map_open) && !crate::settings::is_open();
    update_menu_state(on, now_us());
}

/// The settings overlay opened over the title (F10). The input poll that
/// would see the transition does not run while it is open, so a move, click
/// or wheel notch queued for the title's menu is dropped here, and the next
/// poll after the overlay closes starts a new menu.
pub(crate) fn on_settings_opened() {
    if BASE.load(Ordering::Relaxed) != 0 {
        MENU.store(false, Ordering::Relaxed);
        discard_pending_hover();
        *lock(&CLICKS) = Clicks::NEW;
    }
}

/// For the settings tests: a pointer move queued on a menu that is showing.
#[cfg(test)]
pub(crate) fn queue_move_on_menu_for_test() -> impl Drop {
    struct Restore([u64; 4], bool, usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOVER_SEQ.store(self.0[0], Ordering::Relaxed);
            HOVER_TAKEN.store(self.0[1], Ordering::Relaxed);
            CURSOR.store(self.0[2], Ordering::Relaxed);
            MENU_AT_US.store(self.0[3], Ordering::Relaxed);
            MENU.store(self.1, Ordering::Relaxed);
            BASE.store(self.2, Ordering::Relaxed);
            *lock(&CLICKS) = Clicks::NEW;
        }
    }
    let restore = Restore(
        [
            HOVER_SEQ.load(Ordering::Relaxed),
            HOVER_TAKEN.load(Ordering::Relaxed),
            CURSOR.load(Ordering::Relaxed),
            MENU_AT_US.load(Ordering::Relaxed),
        ],
        MENU.load(Ordering::Relaxed),
        BASE.load(Ordering::Relaxed),
    );
    BASE.store(1, Ordering::Relaxed);
    HOVER_TAKEN.store(HOVER_SEQ.load(Ordering::Relaxed), Ordering::Relaxed);
    MENU.store(true, Ordering::Relaxed);
    MENU_AT_US.store(now_us(), Ordering::Relaxed);
    let at = cursor();
    place([if at[0] < 0.5 { 0.75 } else { 0.25 }, if at[1] < 0.5 { 0.75 } else { 0.25 }]);
    lock(&CLICKS).wheel_steps = 1;
    restore
}

/// For the settings tests: whether a move or wheel notch is still waiting,
/// and whether the menu still counts as showing.
#[cfg(test)]
pub(crate) fn pending_for_test() -> (bool, bool, bool) {
    (
        HOVER_SEQ.load(Ordering::Acquire) != HOVER_TAKEN.load(Ordering::Acquire),
        lock(&CLICKS).wheel_steps != 0,
        MENU.load(Ordering::Relaxed),
    )
}

/// The window lost the focus: nothing stays pressed.
pub(crate) fn on_focus_lost() {
    if BASE.load(Ordering::Relaxed) != 0 {
        discard_pending_hover();
        *lock(&CLICKS) = Clicks::NEW;
    }
}

fn cursor() -> [f32; 2] {
    let both = CURSOR.load(Ordering::Relaxed);
    [f32::from_bits(both as u32), f32::from_bits((both >> 32) as u32)]
}

fn place(norm: [f32; 2]) {
    let both = u64::from(norm[0].to_bits()) | (u64::from(norm[1].to_bits()) << 32);
    if CURSOR.swap(both, Ordering::Relaxed) != both {
        HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
    }
}

/// The pointer, if it moved since the hook last took it.
fn take_hover_if_moved() -> Option<[f32; 2]> {
    let seq = HOVER_SEQ.load(Ordering::Acquire);
    (HOVER_TAKEN.swap(seq, Ordering::AcqRel) != seq).then(cursor)
}

/// What the menus' clicks press on the pad in one poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuPad {
    pub a: bool,
    pub b: bool,
    pub up: bool,
    pub down: bool,
    pub left_shoulder: bool,
    pub right_shoulder: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    A,
    B,
    LeftShoulder,
    RightShoulder,
}

/// The mouse buttons held now, as the system has them (a release the
/// window never heard of still lets go).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Held {
    left: bool,
    right: bool,
    x1: bool,
    x2: bool,
}

/// The clicks and wheel turns on a menu, and the pad presses they make.
#[derive(Debug)]
struct Clicks {
    held: Held,
    /// Presses under way: the button, and when it went down.
    pulses: Vec<(Button, u64)>,
    /// Wheel notches waiting (up positive) and the part of a notch turned.
    wheel_steps: i32,
    wheel_rest: i32,
    /// The notch pressed now (up?, since), and when the next may start.
    wheel_now: Option<(bool, u64)>,
    wheel_free_at: u64,
}

impl Clicks {
    const NEW: Self = Self {
        held: Held { left: false, right: false, x1: false, x2: false },
        pulses: Vec::new(),
        wheel_steps: 0,
        wheel_rest: 0,
        wheel_now: None,
        wheel_free_at: 0,
    };

    /// A press of at least [`PULSE_US`]; pressed again, it starts again.
    fn pulse(&mut self, button: Button, now: u64) {
        self.pulses.retain(|&(b, _)| b != button);
        self.pulses.push((button, now));
    }

    /// A wheel turn of `delta` (120 a notch, up positive).
    fn wheel(&mut self, delta: i32) {
        self.wheel_rest += delta;
        let notches = self.wheel_rest / 120;
        self.wheel_rest %= 120;
        self.wheel_steps = (self.wheel_steps + notches).clamp(-WHEEL_BACKLOG, WHEEL_BACKLOG);
    }

    /// The pad at `now`, with `physical` the buttons the system has down.
    fn poll(&mut self, now: u64, physical: Held) -> MenuPad {
        self.held.left &= physical.left;
        self.held.right &= physical.right;
        self.held.x1 &= physical.x1;
        self.held.x2 &= physical.x2;
        self.pulses.retain(|&(_, since)| now.saturating_sub(since) < PULSE_US);
        let pulsed = |b: Button| self.pulses.iter().any(|&(p, _)| p == b);
        let mut pad = MenuPad {
            a: self.held.left || pulsed(Button::A),
            b: self.held.right || pulsed(Button::B),
            left_shoulder: self.held.x1 || pulsed(Button::LeftShoulder),
            right_shoulder: self.held.x2 || pulsed(Button::RightShoulder),
            ..MenuPad::default()
        };
        // One D-pad press a notch, with a gap between two, so the title
        // sees each as a press of its own.
        if let Some((_, since)) = self.wheel_now
            && now.saturating_sub(since) >= WHEEL_PULSE_US
        {
            self.wheel_now = None;
            self.wheel_free_at = now + WHEEL_GAP_US;
        }
        if self.wheel_now.is_none() && self.wheel_steps != 0 && now >= self.wheel_free_at {
            let up = self.wheel_steps > 0;
            self.wheel_steps -= if up { 1 } else { -1 };
            self.wheel_now = Some((up, now));
        }
        if let Some((up, _)) = self.wheel_now {
            pad.up = up;
            pad.down = !up;
        }
        pad
    }
}

/// The messages left alone while the title is held for its pipelines: a
/// press or wheel turn then would press the title's buttons once the hold
/// ends. A release is still taken.
fn ignored_while_held(message: u32) -> bool {
    matches!(
        message,
        wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN | wm::WM_MOUSEWHEEL
    )
}

/// A mouse message of the window's while the mouse is the menus'
/// ([`active`]). Returns whether it was one of the menus' messages.
pub(crate) fn on_message(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> bool {
    if !active() {
        return false;
    }
    if larp_gpu::pipeline::holding_input() && ignored_while_held(message) {
        return true;
    }
    let (x, y) = ((lparam & 0xffff) as i16 as i32, ((lparam >> 16) & 0xffff) as i16 as i32);
    let now = now_us();
    let mut clicks = lock(&CLICKS);
    match message {
        wm::WM_MOUSEMOVE => {
            if let Some(norm) = crate::mapmouse::interface_norm(hwnd, x, y) {
                place(norm);
            }
        }
        wm::WM_LBUTTONDOWN => {
            if let Some(norm) = crate::mapmouse::interface_norm(hwnd, x, y) {
                place(norm);
            }
            clicks.held.left = true;
            clicks.pulse(Button::A, now);
        }
        wm::WM_LBUTTONUP => clicks.held.left = false,
        wm::WM_RBUTTONDOWN => {
            clicks.held.right = true;
            clicks.pulse(Button::B, now);
        }
        wm::WM_RBUTTONUP => clicks.held.right = false,
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let down = message == wm::WM_XBUTTONDOWN;
            let second = (wparam >> 16) & 0xffff == 2;
            if second {
                clicks.held.x2 = down;
            } else {
                clicks.held.x1 = down;
            }
            if down {
                clicks.pulse(if second { Button::RightShoulder } else { Button::LeftShoulder }, now);
            }
        }
        // The wheel's position is the screen's, not the client's: no place.
        wm::WM_MOUSEWHEEL => clicks.wheel(i32::from((wparam >> 16) as u16 as i16)),
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP => {}
        _ => return false,
    }
    true
}

/// The menus' share of one poll of the pad.
pub(crate) fn pad() -> MenuPad {
    if !active() {
        return MenuPad::default();
    }
    // SAFETY: plain key state queries.
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
    let physical = Held { left: down(0x01), right: down(0x02), x1: down(0x05), x2: down(0x06) };
    lock(&CLICKS).poll(now_us(), physical)
}

// ---------------------------------------------------------------------------
// The title's focus trees.
// ---------------------------------------------------------------------------

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Vec4([f32; 4]);

/// What a "set target" call is given: the widget, and four indices it
/// reads at `+8..+0x18` (none: -1).
#[repr(C)]
struct HitTarget {
    widget: u64,
    slot_idx: i32,
    sub_idx: i32,
    item_id0: i32,
    item_id1: i32,
}

const _: () = assert!(std::mem::size_of::<HitTarget>() == 24 && std::mem::align_of::<HitTarget>() == 8);
const _: () = assert!(std::mem::size_of::<Vec4>() == 16 && std::mem::align_of::<Vec4>() == 16);

impl HitTarget {
    fn widget(widget: u64) -> Self {
        Self { widget, slot_idx: -1, sub_idx: -1, item_id0: -1, item_id1: -1 }
    }
}

/// The area of `rect` (x, y, w, h) if it holds the point.
fn rect_area_at(rect: [f32; 4], px: f32, py: f32) -> Option<f32> {
    let [x, y, w, h] = rect;
    const EPS: f32 = 0.001;
    (w > 0.0 && h > 0.0 && px >= x - EPS && px <= x + w + EPS && py >= y - EPS && py <= y + h + EPS)
        .then_some(w * h)
}

/// Whether `r` lies wholly inside `clip` (2 px of slack); no clip: yes. A
/// row half scrolled out at a list's edge is not hovered: selecting it
/// scrolls the list, which puts the next row under a still pointer, and the
/// list would run away.
fn rect_inside(r: [f32; 4], clip: Option<[f32; 4]>) -> bool {
    let Some([cx, cy, cw, ch]) = clip else { return true };
    let [x, y, w, h] = r;
    const SLACK: f32 = 2.0;
    x >= cx - SLACK && y >= cy - SLACK && x + w <= cx + cw + SLACK && y + h <= cy + ch + SLACK
}

/// The pointer (a share of the interface) in a screen's own units: inside
/// its root widget's rectangle, or as it is when the root has none.
fn pointer_in_root(norm: [f32; 2], root: Option<[f32; 4]>) -> (f32, f32) {
    match root {
        Some([rx, ry, rw, rh]) => (rx + norm[0] * rw, ry + norm[1] * rh),
        None => (norm[0], norm[1]),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hover {
    /// A focus controller's (`mgr == false`) or a focus manager's widget.
    Widget { mgr: bool, root: u64, widget: u64 },
    /// An item of a list.
    ListItem { mgr: bool, root: u64, list: u64, list_widget: u64, id0: i32 },
}

impl Hover {
    /// Which of the four ways of selecting this is, as a bit and a name. Each
    /// goes through calls and offsets of the title's of its own, so each has
    /// to be seen working in the title by itself.
    fn kind(self) -> (u8, &'static str) {
        match self {
            Hover::Widget { mgr: false, .. } => (1, "controller widget"),
            Hover::Widget { mgr: true, .. } => (2, "manager widget"),
            Hover::ListItem { mgr: false, .. } => (4, "controller list item"),
            Hover::ListItem { mgr: true, .. } => (8, "manager list item"),
        }
    }
}

/// Whether `hover` is the first of its kind `logged` has seen.
fn first_of_kind(logged: &AtomicU8, hover: Hover) -> bool {
    let (bit, _) = hover.kind();
    logged.fetch_or(bit, Ordering::Relaxed) & bit == 0
}

/// Where a list's focus node keeps the id of the item it has now: a focus
/// manager's and a focus controller's differ.
const fn list_item_now_at(mgr: bool) -> u64 {
    if mgr { 0x190 } else { 0x19c }
}

/// The smallest thing under the pointer wins: a button inside a panel, not
/// the panel.
fn consider(best: &mut Option<(f32, Hover)>, area: f32, hover: Hover) {
    if area > 0.0 && best.is_none_or(|(a, _)| area < a) {
        *best = Some((area, hover));
    }
}

unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    // SAFETY: a checked widget holder; the widget at `+0x10`.
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

unsafe fn widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
    // SAFETY: a checked widget: its vtable and the visibility bits the
    // title's own check reads.
    unsafe {
        ptr_ok((w as *const u64).read_unaligned())
            && ((w + 0x148) as *const u32).read_unaligned() & 0x400 == 0
            && ((w + 0x153) as *const u8).read() == 1
            && ((w + 0x155) as *const u8).read() == 1
    }
}

/// Whether a focus node takes input (the byte `0x14232f2f0` returns).
unsafe fn focus_input_active(node: u64) -> bool {
    // SAFETY: each pointer is checked before it is read through.
    unsafe {
        ptr_ok(node) && {
            let p = ((node + 0x48) as *const u64).read_unaligned();
            ptr_ok(p) && ((p + 0x20) as *const u8).read() != 0
        }
    }
}

unsafe fn top_root_widget(mut w: u64) -> u64 {
    for _ in 0..16 {
        // SAFETY: a checked widget; its parent at `+0x70`.
        let parent = unsafe { ((w + 0x70) as *const u64).read_unaligned() };
        if !ptr_ok(parent) || parent == w {
            break;
        }
        w = parent;
    }
    w
}

unsafe fn widget_bounds(base: usize, w: u64) -> Option<[f32; 4]> {
    let mut rect = Vec4::default();
    // SAFETY: a live widget on the title's UI thread; the function's first
    // bytes were checked when the hook was placed.
    unsafe {
        let get: unsafe extern "C" fn(u64, *mut [f32; 4]) = std::mem::transmute(base + FWUI_GET_BOUNDS);
        get(w, &mut rect.0);
    }
    (rect.0.iter().all(|v| v.is_finite()) && rect.0[2] > 1e-4 && rect.0[3] > 1e-4).then_some(rect.0)
}

unsafe fn row_has_highlight(base: usize, row: u64) -> bool {
    if !ptr_ok(row) {
        return false;
    }
    let target = (base + ROW_HIGHLIGHT_VTABLE) as u64;
    // SAFETY: a checked widget; its children's count and array at `+0x16c` / `+0x170`.
    unsafe {
        let count = ((row + 0x16c) as *const i32).read_unaligned();
        let children = ((row + 0x170) as *const u64).read_unaligned();
        if !(1..=64).contains(&count) || !ptr_ok(children) {
            return false;
        }
        (0..count as usize).any(|i| {
            let child = ((children + (i * 8) as u64) as *const u64).read_unaligned();
            ptr_ok(child) && (child as *const u64).read_unaligned() == target
        })
    }
}

/// The item id and area of the list row under the point, in `root` or a
/// list below it.
unsafe fn hovered_list_item(
    base: usize,
    root: u64,
    px: f32,
    py: f32,
    depth: usize,
    clip: Option<[f32; 4]>,
) -> Option<(i32, f32)> {
    // SAFETY: live widgets, each checked as it is reached; the two list
    // functions' first bytes were checked when the hook was placed.
    unsafe {
        if depth > 5 || !widget_visible(root) {
            return None;
        }
        let count = ((root + 0x16c) as *const i32).read_unaligned();
        let children = ((root + 0x170) as *const u64).read_unaligned();
        if !(1..=512).contains(&count) || !ptr_ok(children) {
            return None;
        }
        let child_at = |i: usize| ((children + (i * 8) as u64) as *const u64).read_unaligned();
        let dyn_list: unsafe extern "C" fn(u64) -> u64 = std::mem::transmute(base + FWUI_DYN_LIST_WIDGET);
        let item_id0: unsafe extern "C" fn(u64, i32) -> i32 = std::mem::transmute(base + FWUI_LIST_ITEM_ID0);
        let is_list = dyn_list(root) != 0;
        // Where the list marks its selectable rows with a highlight child,
        // only those are rows (a header selected snaps the list to its top).
        let filter_highlight = is_list
            && (0..count as usize).any(|i| {
                let c = child_at(i);
                widget_visible(c) && row_has_highlight(base, c)
            });
        let mut best: Option<(i32, f32)> = None;
        for i in 0..count as usize {
            let child = child_at(i);
            if !widget_visible(child) {
                continue;
            }
            if let Some((id, area)) = hovered_list_item(base, child, px, py, depth + 1, clip)
                && best.is_none_or(|(_, a)| area < a)
            {
                best = Some((id, area));
            }
            if is_list
                && (!filter_highlight || row_has_highlight(base, child))
                && let Some(bounds) = widget_bounds(base, child)
                && rect_inside(bounds, clip)
                && let Some(area) = rect_area_at(bounds, px, py)
                && best.is_none_or(|(_, a)| area < a)
            {
                let id = item_id0(root, i as i32);
                if id != -1 {
                    best = Some((id, area));
                }
            }
        }
        best
    }
}

/// Walks a focus controller's (`mgr == false`) or a focus manager's tree
/// for what is under the point; the two differ by a few offsets.
#[allow(clippy::too_many_arguments)]
unsafe fn walk_focus(
    base: usize,
    mgr: bool,
    root: u64,
    node: u64,
    px: f32,
    py: f32,
    depth: usize,
    best: &mut Option<(f32, Hover)>,
) {
    let (children_at, count_at, list_at, focusable) = if mgr {
        (0x58, 0x60, 0x198, base + FWUI_IS_FOCUSABLE_2)
    } else {
        (0x60, 0x68, 0x1a8, base + FWUI_IS_FOCUSABLE_1)
    };
    // SAFETY: live focus nodes, each checked as it is reached; the
    // functions' first bytes were checked when the hook was placed.
    unsafe {
        if depth > 6 || !focus_input_active(node) {
            return;
        }
        let focusable: unsafe extern "C" fn(u64) -> u8 = std::mem::transmute(focusable);
        let count = ((node + count_at) as *const u16).read_unaligned() as usize;
        let children = ((node + children_at) as *const u64).read_unaligned();
        if (1..=256).contains(&count) && ptr_ok(children) {
            for i in 0..count {
                let child = ((children + (i * 8) as u64) as *const u64).read_unaligned();
                if !focus_input_active(child) {
                    continue;
                }
                let Some(w) = widget_from_holder(((child + 0x30) as *const u64).read_unaligned()) else { continue };
                if !widget_visible(w) {
                    continue;
                }
                let sub = ((child + count_at) as *const u16).read_unaligned();
                if sub > 0 {
                    walk_focus(base, mgr, root, child, px, py, depth + 1, best);
                }
                if focusable(child) == 0 {
                    continue;
                }
                if ((child + list_at) as *const u32).read_unaligned() != 0 {
                    let clip = widget_bounds(base, w);
                    if let Some((id0, area)) = hovered_list_item(base, w, px, py, 0, clip) {
                        consider(best, area, Hover::ListItem { mgr, root, list: child, list_widget: w, id0 });
                    }
                } else if sub == 0
                    && let Some(bounds) = widget_bounds(base, w)
                    && let Some(area) = rect_area_at(bounds, px, py)
                {
                    consider(best, area, Hover::Widget { mgr, root, widget: w });
                }
            }
        } else if ((node + list_at) as *const u32).read_unaligned() != 0
            && focusable(node) != 0
            && let Some(w) = widget_from_holder(((node + 0x30) as *const u64).read_unaligned())
            && let Some((id0, area)) = hovered_list_item(base, w, px, py, 0, widget_bounds(base, w))
        {
            consider(best, area, Hover::ListItem { mgr, root, list: node, list_widget: w, id0 });
        }
    }
}

/// Gives the title's focus to what was found, with the title's own calls.
unsafe fn select(base: usize, hover: Hover) {
    // SAFETY: the nodes and widgets were found live in this same call of
    // the hook, on the title's UI thread; every function's first bytes were
    // checked when the hook was placed.
    unsafe {
        let set_target = |mgr: bool, root: u64, widget: u64| {
            // `how`: what the title's own focus code passes each (3 / 2).
            let (at, how) = if mgr { (FWUI_MGR_SET_TARGET, 2) } else { (FWUI_CTRL_SET_TARGET, 3) };
            let f: unsafe extern "C" fn(u64, *const HitTarget, u32) = std::mem::transmute(base + at);
            let target = HitTarget::widget(widget);
            f(root, &target, how);
        };
        match hover {
            Hover::Widget { mgr, root, widget } => set_target(mgr, root, widget),
            Hover::ListItem { mgr, root, list, list_widget, id0 } => {
                if list != root {
                    set_target(mgr, root, list_widget);
                }
                // The list's item now, the item asked for (id, then -1),
                // and the call that takes the one asked for.
                let (wanted, how, process) =
                    if mgr { (0x178, 2, FWUI_MGR_PROCESS_FOCUS) } else { (0x180, 3, FWUI_CTRL_PROCESS_FOCUS) };
                if ((list + list_item_now_at(mgr)) as *const i32).read_unaligned() != id0 {
                    ((list + wanted) as *mut u32).write_unaligned(id0 as u32);
                    ((list + wanted + 4) as *mut u32).write_unaligned(u32::MAX);
                    let f: unsafe extern "C" fn(u64, u32, u8) = std::mem::transmute(base + process);
                    f(list, how, 1);
                }
            }
        }
    }
}

/// Before the title updates its screens' focus (`ecx` screens at `rdx`):
/// what the pointer moved onto is selected first.
unsafe extern "C" fn ui_screens_before(regs: *mut Regs) {
    if !active() {
        return;
    }
    let Some(norm) = take_hover_if_moved() else { return };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: `callhook`'s saved registers.
    let regs = unsafe { &*regs };
    let count = regs.rcx as u32 as usize;
    let screens = regs.rdx;
    if base == 0 || !(1..=64).contains(&count) || !ptr_ok(screens) {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the screens' live focus objects on the title's UI thread,
        // each checked as it is read.
        unsafe {
            let mut best = None;
            for i in 0..count {
                let wrapper = ((screens + (i * 8) as u64) as *const u64).read_unaligned();
                if !ptr_ok(wrapper) {
                    continue;
                }
                // 0: a focus controller, 1: a focus manager; else not ours.
                let kind = ((wrapper + 8) as *const u8).read();
                let obj = (wrapper as *const u64).read_unaligned();
                if kind > 1 || !focus_input_active(obj) {
                    continue;
                }
                let Some(root_w) = widget_from_holder(((obj + 0x30) as *const u64).read_unaligned()) else {
                    continue;
                };
                if !widget_visible(root_w) {
                    continue;
                }
                let (px, py) = pointer_in_root(norm, widget_bounds(base, top_root_widget(root_w)));
                walk_focus(base, kind == 1, obj, obj, px, py, 0, &mut best);
            }
            let Some((_, hover)) = best else { return };
            if first_of_kind(&LOGGED_KINDS, hover) {
                // For a list row, the item its list had: the read `select`
                // makes next, at that kind's own offset.
                let list_had = match hover {
                    Hover::ListItem { mgr, list, .. } => {
                        Some(((list + list_item_now_at(mgr)) as *const i32).read_unaligned())
                    }
                    Hover::Widget { .. } => None,
                };
                tracing::info!(
                    kind = hover.kind().1,
                    ?hover,
                    ?list_had,
                    "menu hover: the pointer selected its first menu entry of this kind"
                );
            }
            select(base, hover);
        }
    });
}

fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes_match(base: usize, rva: usize, expected: &[u8]) -> bool {
    if rva.saturating_add(expected.len()) > image_size(base) {
        return false;
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
}

/// Places the hover hook when `menu_hover` is on and the image is build
/// 1.0.2.1 with the menus' code as expected.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !*WANTED {
        return;
    }
    if crate::nativekbm::on() {
        // The title's own mouse is on, with its own pointer for the menus.
        tracing::info!("menu hover: not with LARP_NATIVE_KBM; not installed");
        return;
    }
    if crate::modules::gameinput::mouse::direct_actions_active() {
        // Under `direct` the keyboard-and-mouse poll that reports an open
        // menu (`note_poll`) does not run, so the hook could never act.
        tracing::info!("menu hover: not with LARP_CONTROLS=direct; not installed");
        return;
    }
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("menu hover: not for this build; the menus stay on the keys");
        return;
    }
    if let Some(&(name, rva, _)) = CALLED.iter().find(|&&(_, rva, bytes)| !bytes_match(base, rva, bytes)) {
        tracing::warn!(
            function = name,
            at = format_args!("{:#x}", PREFERRED + rva),
            "menu hover: a menu function differs from build 1.0.2.1's; not installed"
        );
        return;
    }
    if !bytes_match(base, UI_SCREENS_LOOP, &UI_SCREENS_LOOP_PROLOGUE) {
        tracing::warn!(
            at = format_args!("{:#x}", PREFERRED + UI_SCREENS_LOOP),
            "menu hover: the screens' focus loop differs from build 1.0.2.1's; not installed"
        );
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` compares the prologue again.
    match unsafe { callhook::hook_entry(base + UI_SCREENS_LOOP, &UI_SCREENS_LOOP_PROLOGUE, ui_screens_before) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + UI_SCREENS_LOOP),
            "menu hover: hover-to-select hook installed (click = A, right click = B, wheel = up / down)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "menu hover: hook not placed; the menus stay on the keys");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_is_the_pointers_unless_the_map_is_open() {
        use HudMenuState::*;
        assert!(menu_mode(Open, false, false), "pause / shop menu or the frontend");
        assert!(menu_mode(Unknown, false, false), "no player yet: the title's first screens");
        assert!(menu_mode(Closed, true, false), "a modal over the world");
        assert!(!menu_mode(Closed, false, false), "the world");
        assert!(!menu_mode(Unavailable, false, false), "another build");
        for hud in [Open, Unknown, Closed] {
            assert!(!menu_mode(hud, true, true), "the map has its own pointer");
        }
    }

    #[test]
    fn a_polls_word_is_acted_on_only_while_it_is_recent() {
        assert!(fresh(0) && fresh(8_000) && fresh(MENU_MAX_AGE_US));
        assert!(!fresh(MENU_MAX_AGE_US + 1), "a pad took over, or F10: the poll stopped");
    }

    #[test]
    fn the_smallest_rectangle_under_the_pointer_wins() {
        assert_eq!(rect_area_at([10.0, 10.0, 100.0, 20.0], 50.0, 15.0), Some(2000.0));
        assert_eq!(rect_area_at([10.0, 10.0, 100.0, 20.0], 10.0, 30.0), Some(2000.0), "the edge counts");
        assert_eq!(rect_area_at([10.0, 10.0, 100.0, 20.0], 9.0, 15.0), None);
        assert_eq!(rect_area_at([10.0, 10.0, 100.0, 20.0], 50.0, 31.0), None);
        assert_eq!(rect_area_at([10.0, 10.0, 0.0, 20.0], 10.0, 15.0), None, "no width, no hit");

        let panel = Hover::Widget { mgr: false, root: 1, widget: 2 };
        let button = Hover::Widget { mgr: false, root: 1, widget: 3 };
        let mut best = None;
        consider(&mut best, 5000.0, panel);
        consider(&mut best, 400.0, button);
        consider(&mut best, 900.0, panel);
        consider(&mut best, 0.0, panel);
        assert_eq!(best, Some((400.0, button)));
    }

    /// `play.log` gets one line for each of the four ways of selecting, so a
    /// run in the title shows which of them it went through.
    #[test]
    fn each_kind_of_selection_is_logged_once() {
        let widget = |mgr| Hover::Widget { mgr, root: 1, widget: 2 };
        let row = |mgr, id0| Hover::ListItem { mgr, root: 1, list: 3, list_widget: 4, id0 };
        let kinds = [widget(false), widget(true), row(false, 0), row(true, 0)].map(Hover::kind);
        assert_eq!(
            kinds.map(|(_, name)| name),
            ["controller widget", "manager widget", "controller list item", "manager list item"]
        );
        assert_eq!(kinds.map(|(bit, _)| bit), [1, 2, 4, 8], "a bit of its own each");

        let logged = AtomicU8::new(0);
        assert!(first_of_kind(&logged, row(false, 7)));
        assert!(!first_of_kind(&logged, row(false, 8)), "another row of the same kind is not new");
        assert!(first_of_kind(&logged, row(true, 7)), "a manager's list is a kind of its own");
        assert!(first_of_kind(&logged, widget(false)));
        assert!(!first_of_kind(&logged, widget(false)));
        assert!(first_of_kind(&logged, widget(true)));
        assert!(!first_of_kind(&logged, row(true, 1)));
        assert_eq!(logged.load(Ordering::Relaxed), 0b1111);

        // The item a list has now is read where its kind keeps it.
        assert_eq!((list_item_now_at(false), list_item_now_at(true)), (0x19c, 0x190));
    }

    #[test]
    fn a_row_cut_by_the_lists_edge_is_not_hovered() {
        let list = Some([0.0, 100.0, 400.0, 300.0]);
        assert!(rect_inside([0.0, 100.0, 400.0, 50.0], list));
        assert!(rect_inside([0.0, 351.0, 400.0, 50.0], list), "within the slack");
        assert!(!rect_inside([0.0, 370.0, 400.0, 50.0], list), "half below the list");
        assert!(!rect_inside([0.0, 80.0, 400.0, 50.0], list), "half above it");
        assert!(rect_inside([0.0, 9000.0, 1.0, 1.0], None), "no clip, no limit");
    }

    #[test]
    fn the_pointer_is_placed_in_the_screens_own_units() {
        assert_eq!(pointer_in_root([0.5, 0.25], Some([0.0, 0.0, 3840.0, 2160.0])), (1920.0, 540.0));
        assert_eq!(pointer_in_root([0.0, 1.0], Some([100.0, 50.0, 200.0, 100.0])), (100.0, 150.0));
        assert_eq!(pointer_in_root([0.5, 0.25], None), (0.5, 0.25));
    }

    const ALL: Held = Held { left: true, right: true, x1: true, x2: true };
    const NONE: Held = Held { left: false, right: false, x1: false, x2: false };

    #[test]
    fn a_click_is_a_press_of_at_least_the_pulse_and_a_hold_lasts_while_held() {
        let mut c = Clicks::NEW;
        // A quick click: down and up before the first poll.
        c.held.left = true;
        c.pulse(Button::A, 1_000);
        c.held.left = false;
        assert!(c.poll(2_000, NONE).a);
        assert!(c.poll(1_000 + PULSE_US - 1, NONE).a);
        assert!(!c.poll(1_000 + PULSE_US, NONE).a);
        // Held: A stays down past the pulse, until the up message.
        c.held.left = true;
        c.pulse(Button::A, 500_000);
        assert!(c.poll(500_000 + 3 * PULSE_US, ALL).a);
        c.held.left = false;
        assert!(!c.poll(500_000 + 3 * PULSE_US + 1, ALL).a);
        // Right click is B, the side buttons the shoulders.
        c.held.right = true;
        c.pulse(Button::B, 900_000);
        c.pulse(Button::RightShoulder, 900_000);
        let pad = c.poll(900_001, ALL);
        assert_eq!((pad.a, pad.b, pad.left_shoulder, pad.right_shoulder), (false, true, false, true));
    }

    #[test]
    fn a_release_the_window_missed_lets_go() {
        let mut c = Clicks::NEW;
        c.held = ALL;
        let pad = c.poll(PULSE_US * 10, NONE);
        assert_eq!(pad, MenuPad::default());
        assert_eq!(c.held, NONE);
    }

    #[test]
    fn each_wheel_notch_is_one_dpad_press_with_a_gap() {
        let mut c = Clicks::NEW;
        c.wheel(-240); // two notches down
        let t = 1_000_000;
        assert!(c.poll(t, NONE).down);
        assert!(c.poll(t + WHEEL_PULSE_US - 1, NONE).down);
        let gap = c.poll(t + WHEEL_PULSE_US, NONE);
        assert!(!gap.down && !gap.up, "let go between two notches");
        assert!(!c.poll(t + WHEEL_PULSE_US + WHEEL_GAP_US - 1, NONE).down);
        assert!(c.poll(t + WHEEL_PULSE_US + WHEEL_GAP_US, NONE).down, "the second notch");
        let end = t + 2 * WHEEL_PULSE_US + WHEEL_GAP_US;
        assert_eq!(c.poll(end, NONE), MenuPad::default());
        assert_eq!(c.poll(end + WHEEL_GAP_US, NONE), MenuPad::default(), "nothing waits");
        // Up is the D-pad's up; part of a notch waits for the rest of it.
        c.wheel(60);
        assert_eq!(c.poll(end + 1_000_000, NONE), MenuPad::default());
        c.wheel(60);
        assert!(c.poll(end + 1_000_001, NONE).up);
        // A long spin is cut to the backlog.
        c.wheel(120 * 100);
        assert_eq!(c.wheel_steps, WHEEL_BACKLOG);
    }

    #[test]
    fn presses_wait_out_the_pipeline_hold_but_releases_do_not() {
        for down in [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN, wm::WM_MOUSEWHEEL] {
            assert!(ignored_while_held(down));
        }
        for other in [wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_XBUTTONUP, wm::WM_MOUSEMOVE] {
            assert!(!ignored_while_held(other));
        }
    }

    #[test]
    fn pending_hover_is_discarded_on_menu_transition_stale_poll_and_focus_loss() {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        let old_seq = HOVER_SEQ.load(Ordering::Relaxed);
        let old_taken = HOVER_TAKEN.load(Ordering::Relaxed);
        let old_cursor = CURSOR.load(Ordering::Relaxed);
        let old_menu = MENU.load(Ordering::Relaxed);
        let old_at = MENU_AT_US.load(Ordering::Relaxed);
        let old_base = BASE.load(Ordering::Relaxed);

        let moved = |at: [f32; 2]| {
            [
                if at[0] < 0.5 { 0.75 } else { 0.25 },
                if at[1] < 0.5 { 0.75 } else { 0.25 },
            ]
        };

        HOVER_TAKEN.store(old_seq, Ordering::Relaxed);
        MENU.store(true, Ordering::Relaxed);
        MENU_AT_US.store(9, Ordering::Relaxed);
        place(moved(cursor()));
        update_menu_state(false, 10);
        update_menu_state(true, 11);
        assert_eq!(
            take_hover_if_moved(),
            None,
            "a previous menu's move must not select in the next menu"
        );

        place(moved(cursor()));
        MENU.store(true, Ordering::Relaxed);
        MENU_AT_US.store(100, Ordering::Relaxed);
        update_menu_state(false, 100 + MENU_MAX_AGE_US + 1);
        assert!(
            !MENU.load(Ordering::Relaxed),
            "the stale poll still applies the current menu state"
        );
        assert_eq!(
            take_hover_if_moved(),
            None,
            "a move from before a stale input-poll gap must be discarded"
        );

        place(moved(cursor()));
        BASE.store(1, Ordering::Relaxed);
        on_focus_lost();
        assert_eq!(
            take_hover_if_moved(),
            None,
            "focus loss must discard a pending move"
        );

        HOVER_SEQ.store(old_seq, Ordering::Relaxed);
        HOVER_TAKEN.store(old_taken, Ordering::Relaxed);
        CURSOR.store(old_cursor, Ordering::Relaxed);
        MENU.store(old_menu, Ordering::Relaxed);
        MENU_AT_US.store(old_at, Ordering::Relaxed);
        BASE.store(old_base, Ordering::Relaxed);
        *lock(&CLICKS) = Clicks::NEW;
    }

    #[test]
    fn only_a_pointer_that_moved_is_handed_to_the_menus() {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        let seq = HOVER_SEQ.load(Ordering::Relaxed);
        HOVER_TAKEN.store(seq, Ordering::Relaxed);
        assert_eq!(take_hover_if_moved(), None, "a resting pointer selects nothing");
        let at = cursor();
        place(at);
        assert_eq!(take_hover_if_moved(), None, "the same place is no move");
        place([at[0] * 0.5 + 0.125, 0.75]);
        assert_eq!(take_hover_if_moved(), Some([at[0] * 0.5 + 0.125, 0.75]));
        assert_eq!(take_hover_if_moved(), None, "taken once");
        place(at);
        let _ = take_hover_if_moved();
    }

    #[test]
    fn the_target_struct_is_the_24_bytes_the_title_reads() {
        assert_eq!(std::mem::size_of::<HitTarget>(), 24);
        let t = HitTarget::widget(0x1234);
        assert_eq!((t.widget, t.slot_idx, t.sub_idx, t.item_id0, t.item_id1), (0x1234, -1, -1, -1, -1));
        assert_eq!(std::mem::align_of::<Vec4>(), 16);
    }

    /// Off (the default), every entry point is a no-op.
    #[test]
    fn nothing_happens_while_the_hook_is_not_in() {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        if BASE.load(Ordering::Relaxed) == 0 {
            note_poll(HudMenuState::Open, false);
            assert!(!active());
            assert_eq!(pad(), MenuPad::default());
            assert!(!on_message(std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 0, 0));
        }
    }
}
