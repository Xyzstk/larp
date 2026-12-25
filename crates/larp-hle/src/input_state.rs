//! The state the parts of the native keyboard and mouse share: each writes
//! its own here and reads the others' here.
//!
//! - The device (`crate::nativekbm`): whether it is in the mapper, and the
//!   mapper's lock.
//! - The window's mouse, written on the window's thread by [`note_message`]:
//!   the cursor over the client area, the buttons, the wheel, the focus.
//! - The gain of the minigames' mouse (`LARP_MINIGAME_MOUSE_GAIN`).
//! - The player's state (`crate::playerstate`).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::nativekbm::ui::LeftPress;

// ---------------------------------------------------------------------------
// The device (`crate::nativekbm`).
// ---------------------------------------------------------------------------

/// The keyboard+mouse device is in one of the mapper's slots.
static ATTACHED: AtomicBool = AtomicBool::new(false);
/// The mapper's updates so far (the tick's count).
static MAPPER_UPDATES: AtomicU64 = AtomicU64::new(0);
/// The title's lock and unlock functions and the mapper's lock (0: unknown).
static LOCK_FN: AtomicUsize = AtomicUsize::new(0);
static UNLOCK_FN: AtomicUsize = AtomicUsize::new(0);
static MAPPER_LOCK: AtomicUsize = AtomicUsize::new(0);

/// The keyboard+mouse device is in one of the mapper's slots (its keys
/// reach the mapper: `crate::keymap`).
pub(crate) fn keyboard_attached() -> bool {
    ATTACHED.load(Ordering::Relaxed)
}

pub(crate) fn set_keyboard_attached(on: bool) {
    ATTACHED.store(on, Ordering::Release);
}

/// The title's mapper gets the mouse from the device.
pub(crate) fn delivers_mouse() -> bool {
    keyboard_attached()
}

/// One more mapper update (the tick).
pub(crate) fn note_mapper_update() {
    MAPPER_UPDATES.fetch_add(1, Ordering::Relaxed);
}

/// How many times the mapper's update ran (`crate::mouselook` takes one
/// update's mouse once per camera node).
pub(crate) fn mapper_updates() -> u64 {
    MAPPER_UPDATES.load(Ordering::Relaxed)
}

type LockFn = unsafe extern "C" fn(usize);

/// The title's lock functions and the mapper's lock, once their bytes were
/// compared (`crate::nativekbm::PART`).
pub(crate) fn set_mapper_lock(lock: usize, unlock: usize, mapper_lock: usize) {
    LOCK_FN.store(lock, Ordering::Relaxed);
    UNLOCK_FN.store(unlock, Ordering::Relaxed);
    MAPPER_LOCK.store(mapper_lock, Ordering::Release);
}

/// Gives the title's lock back, also when a panic goes past.
struct Unlock {
    unlock: LockFn,
    at: usize,
}

impl Drop for Unlock {
    fn drop(&mut self) {
        // SAFETY: the title's unlock function (its bytes were compared) with
        // the lock this thread took in `with_mapper_lock`.
        unsafe { (self.unlock)(self.at) };
    }
}

/// Runs `f` with the mapper's lock held (the title's own, recursive);
/// `None`: the lock is not known, as the mode is off.
pub(crate) fn with_mapper_lock<R>(f: impl FnOnce() -> R) -> Option<R> {
    let at = MAPPER_LOCK.load(Ordering::Acquire);
    if at == 0 {
        return None;
    }
    // SAFETY: the title's lock functions, whose bytes were compared before
    // `set_mapper_lock`.
    let (lock, unlock) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(LOCK_FN.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(UNLOCK_FN.load(Ordering::Relaxed)),
        )
    };
    // SAFETY: the title's lock object inside the image; `Unlock` gives it back.
    unsafe { lock(at) };
    let _held = Unlock { unlock, at };
    Some(f())
}

/// The title's action bindings: read by the camera (`crate::mouselook`), made
/// again by a compile of ours. The mapper's lock is not taken for that: what
/// the title holds or waits for on the camera's thread is not known, so
/// neither side ever waits for the other.
static BINDINGS: RwLock<()> = RwLock::new(());

/// Held while a thread other than the mapper's reads the action bindings.
pub(crate) struct ReadBindings(#[allow(dead_code)] RwLockReadGuard<'static, ()>);

/// `None`: they are being made again now, nobody may read them.
pub(crate) fn read_bindings() -> Option<ReadBindings> {
    match BINDINGS.try_read() {
        Ok(held) => Some(ReadBindings(held)),
        Err(TryLockError::Poisoned(e)) => Some(ReadBindings(e.into_inner())),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Held from a compile of ours to the end of the update that makes the
/// bindings again. `None`: somebody reads them now, the compile can wait.
pub(crate) fn change_bindings() -> Option<RwLockWriteGuard<'static, ()>> {
    match BINDINGS.try_write() {
        Ok(held) => Some(held),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

// ---------------------------------------------------------------------------
// The window's mouse (its thread writes it, [`note_message`]).
// ---------------------------------------------------------------------------

pub(crate) const BUTTON_LEFT: u8 = 1 << 0;
pub(crate) const BUTTON_RIGHT: u8 = 1 << 1;
pub(crate) const BUTTON_MIDDLE: u8 = 1 << 2;
pub(crate) const BUTTON_X1: u8 = 1 << 3;
pub(crate) const BUTTON_X2: u8 = 1 << 4;
/// One wheel notch (`WHEEL_DELTA`).
const WHEEL_NOTCH: i32 = 120;
/// Notches one message may count for.
const NOTCHES_MAX: u32 = 8;

/// The window's mouse is kept here (a module asked [`track_mouse`]).
static TRACKING: AtomicBool = AtomicBool::new(false);
/// The Windows cursor over the client area, as a share of it.
static CURSOR_NX: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_NY: AtomicU32 = AtomicU32::new(0x3f00_0000);
static HAVE_POSITION: AtomicBool = AtomicBool::new(false);
static FOCUSED: AtomicBool = AtomicBool::new(true);
/// Buttons down now.
static BUTTONS_DOWN: AtomicU8 = AtomicU8::new(0);
/// Buttons that went down since the last [`mouse_now`]: a click shorter than
/// an update still counts.
static BUTTONS_PRESSED: AtomicU8 = AtomicU8::new(0);
/// Wheel notches not handed out yet, and the rest of a partial notch.
static WHEEL_UP: AtomicU32 = AtomicU32::new(0);
static WHEEL_DOWN: AtomicU32 = AtomicU32::new(0);
static WHEEL_REST: AtomicI32 = AtomicI32::new(0);

/// Keeps the window's mouse (position, buttons, wheel) from now on.
pub(crate) fn track_mouse() {
    TRACKING.store(true, Ordering::Release);
}

/// The window's mouse is kept here: one of the native input switches is on.
/// Off, `gameinput::mouse` does exactly what it did before these modules.
pub(crate) fn tracking() -> bool {
    TRACKING.load(Ordering::Relaxed)
}

/// The window has the focus (as its messages said last).
pub(crate) fn focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}

/// The buttons down now.
pub(crate) fn buttons_down() -> u8 {
    BUTTONS_DOWN.load(Ordering::Relaxed)
}

/// Why the mouse is not the title's now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    NoFocus,
    MapOpen,
    F10Menu,
    /// Held for the camera: its buttons, wheel and motion are the title's,
    /// its position is not.
    Captured,
    /// No message with the cursor's place came yet.
    NoPosition,
}

/// What [`ours`] asks.
#[derive(Clone, Copy, Debug, Default)]
struct Window {
    focused: bool,
    captured: bool,
    map: bool,
    menu: bool,
    position: bool,
}

/// Whether the mouse goes to the title now, or why not. A captured mouse
/// without the focus is nobody's.
fn ours(w: Window) -> Result<(), Kept> {
    if !w.focused {
        Err(Kept::NoFocus)
    } else if w.map {
        Err(Kept::MapOpen)
    } else if w.menu {
        Err(Kept::F10Menu)
    } else if w.captured {
        Err(Kept::Captured)
    } else if !w.position {
        Err(Kept::NoPosition)
    } else {
        Ok(())
    }
}

/// [`ours`] for the window as it is.
pub(crate) fn ours_now() -> Result<(), Kept> {
    ours(Window {
        focused: focused(),
        captured: crate::modules::gameinput::mouse::mouse_captured(),
        map: crate::mapmouse::is_map_active(),
        menu: crate::settings::is_open(),
        position: HAVE_POSITION.load(Ordering::Relaxed),
    })
}

/// The Windows cursor over the client area, as a share of it.
pub(crate) fn cursor_norm() -> [f32; 2] {
    [
        f32::from_bits(CURSOR_NX.load(Ordering::Relaxed)),
        f32::from_bits(CURSOR_NY.load(Ordering::Relaxed)),
    ]
}

/// The mouse as the mapper gets it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MouseNow {
    /// The Windows cursor over the client area, as a share of it.
    pub position: [f32; 2],
    /// Buttons down now, and buttons that went down since the last look.
    pub down: u8,
    pub pressed: u8,
    /// `None`: the mouse is the title's now (let go, focus, no map, no `F10` menu).
    pub why_not: Option<Kept>,
}

/// The mouse now (takes the presses since the last look).
pub(crate) fn mouse_now() -> MouseNow {
    let (down, pressed) = (BUTTONS_DOWN.load(Ordering::Relaxed), BUTTONS_PRESSED.swap(0, Ordering::Relaxed));
    // Asked last: the menus' pointer hears of a press before it is kept here.
    let left = share_left(down, pressed, crate::nativekbm::ui::left_press(down & BUTTON_LEFT != 0));
    BUTTONS_PRESSED.fetch_or(left.later, Ordering::Relaxed);
    MouseNow {
        position: cursor_norm(),
        down: buttons_for_title(left.down),
        pressed: buttons_for_title(left.pressed),
        why_not: ours_now().err(),
    }
}

/// The buttons down and pressed that the title gets at one update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shared {
    down: u8,
    pressed: u8,
    /// Presses kept for a later update.
    later: u8,
}

/// The left button goes to the title only when its press is the title's. One
/// that the menus' pointer has not decided on is kept: it goes out later,
/// also when the button is up by then.
fn share_left(down: u8, pressed: u8, whose: LeftPress) -> Shared {
    let others = !BUTTON_LEFT;
    match whose {
        LeftPress::Titles => Shared { down, pressed, later: 0 },
        LeftPress::Undecided => {
            Shared { down: down & others, pressed: pressed & others, later: pressed & BUTTON_LEFT }
        }
        LeftPress::Pointers => Shared { down: down & others, pressed: pressed & others, later: 0 },
    }
}

/// The buttons the title's mapper may get: none while the open weapon
/// wheel's pointer owns them (no attack or aim under it); the wheel's notches are not buttons.
pub(crate) fn buttons_for_title(bits: u8) -> u8 {
    if crate::nativekbm::ui::wheel_owns_buttons() { 0 } else { bits }
}

/// Takes one wheel notch up (or down), if any is waiting.
pub(crate) fn take_notch(up: bool) -> bool {
    let counter = if up { &WHEEL_UP } else { &WHEEL_DOWN };
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .is_ok()
}

/// Drops the waiting wheel notches (the mouse is not the title's now).
pub(crate) fn clear_notches() {
    WHEEL_UP.store(0, Ordering::Relaxed);
    WHEEL_DOWN.store(0, Ordering::Relaxed);
    WHEEL_REST.store(0, Ordering::Relaxed);
}

/// When raw input last carried the wheel (us of [`CLICK_CLOCK`], 0: never).
static RAW_WHEEL_US: AtomicU64 = AtomicU64::new(0);
/// A legacy `WM_MOUSEWHEEL` while the mouse is captured is left to raw
/// input when raw input carried the wheel this recently.
const RAW_WHEEL_FRESH_US: u64 = 2_000_000;

/// A wheel turn (`delta`: 120 a notch, + = forward/up) into notches.
fn add_wheel(delta: i32) {
    let total = WHEEL_REST.fetch_add(delta, Ordering::Relaxed) + delta;
    let notches = total / WHEEL_NOTCH;
    if notches != 0 {
        WHEEL_REST.fetch_sub(notches * WHEEL_NOTCH, Ordering::Relaxed);
        add_notches(notches);
    }
}

/// Whole notches (+ = up) for the title: those the wheel turned, and those
/// the menus' pointer had no use for.
pub(crate) fn add_notches(notches: i32) {
    if notches != 0 {
        let counter = if notches > 0 { &WHEEL_UP } else { &WHEEL_DOWN };
        counter.fetch_add(notches.unsigned_abs().min(NOTCHES_MAX), Ordering::Relaxed);
    }
}

/// The wheel of a raw input packet of the captured mouse
/// (`gameinput::mouse`, `WM_INPUT`, `RI_MOUSE_WHEEL`): while the mouse is
/// captured the wheel is counted from raw input, which comes to the window
/// that holds the capture whatever window has the keyboard focus (the legacy
/// `WM_MOUSEWHEEL` goes to the focus window only).
pub(crate) fn note_raw_wheel(delta: i32) {
    if !TRACKING.load(Ordering::Relaxed) || delta == 0 {
        return;
    }
    RAW_WHEEL_US.store(CLICK_CLOCK.elapsed().as_micros() as u64 + 1, Ordering::Relaxed);
    add_wheel(delta);
}

/// A legacy `WM_MOUSEWHEEL` is counted: always with the mouse let go (no
/// raw input then); with it captured only while raw input does not carry
/// the wheel (one notch is not counted twice).
fn legacy_wheel_counts(captured: bool, raw_wheel_at: u64, now: u64) -> bool {
    !captured || raw_wheel_at == 0 || now.saturating_sub(raw_wheel_at) > RAW_WHEEL_FRESH_US
}

fn client_norm(hwnd: HWND, x: i32, y: i32) -> Option<[f32; 2]> {
    let mut rect = RECT::default();
    // SAFETY: a plain query on a live window.
    if unsafe { wm::GetClientRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    (w > 0 && h > 0).then(|| {
        [
            (x as f32 / w as f32).clamp(0.0, 1.0),
            (y as f32 / h as f32).clamp(0.0, 1.0),
        ]
    })
}

/// The window's messages (its thread), before `gameinput::mouse` sees them:
/// the position, the buttons, the wheel and the focus, once a module keeps
/// the mouse ([`track_mouse`]).
pub(crate) fn note_message(hwnd: HWND, message: u32, wparam: usize, lparam: isize) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    let (x, y) = (
        (lparam & 0xffff) as i16 as i32,
        ((lparam >> 16) & 0xffff) as i16 as i32,
    );
    let press = |button: u8| {
        BUTTONS_DOWN.fetch_or(button, Ordering::Relaxed);
        BUTTONS_PRESSED.fetch_or(button, Ordering::Relaxed);
    };
    let release = |button: u8| {
        BUTTONS_DOWN.fetch_and(!button, Ordering::Relaxed);
    };
    match message {
        wm::WM_MOUSEMOVE
        | wm::WM_LBUTTONDOWN
        | wm::WM_LBUTTONUP
        | wm::WM_RBUTTONDOWN
        | wm::WM_RBUTTONUP
        | wm::WM_MBUTTONDOWN
        | wm::WM_MBUTTONUP
        | wm::WM_XBUTTONDOWN
        | wm::WM_XBUTTONUP => {
            if let Some([nx, ny]) = client_norm(hwnd, x, y) {
                CURSOR_NX.store(nx.to_bits(), Ordering::Relaxed);
                CURSOR_NY.store(ny.to_bits(), Ordering::Relaxed);
                HAVE_POSITION.store(true, Ordering::Relaxed);
            }
            // Windows sends the mouse's messages to the window under the
            // cursor without the focus too: only the foreground window's
            // count as the focus.
            // SAFETY: plain query.
            if unsafe { wm::GetForegroundWindow() } == hwnd {
                FOCUSED.store(true, Ordering::Relaxed);
            }
            match message {
                wm::WM_LBUTTONDOWN => press(BUTTON_LEFT),
                wm::WM_LBUTTONUP => release(BUTTON_LEFT),
                wm::WM_RBUTTONDOWN => press(BUTTON_RIGHT),
                wm::WM_RBUTTONUP => release(BUTTON_RIGHT),
                wm::WM_MBUTTONDOWN => press(BUTTON_MIDDLE),
                wm::WM_MBUTTONUP => release(BUTTON_MIDDLE),
                wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
                    let button = match (wparam >> 16) & 0xffff {
                        1 => BUTTON_X1,
                        2 => BUTTON_X2,
                        _ => 0,
                    };
                    if button != 0 {
                        if message == wm::WM_XBUTTONDOWN {
                            press(button);
                        } else {
                            release(button);
                        }
                    }
                }
                _ => {}
            }
        }
        wm::WM_MOUSEWHEEL => {
            // `lparam` is in screen coordinates here: the position is not taken.
            let delta = i32::from(((wparam >> 16) & 0xffff) as u16 as i16);
            let captured = crate::modules::gameinput::mouse::mouse_captured();
            let now = CLICK_CLOCK.elapsed().as_micros() as u64 + 1;
            if legacy_wheel_counts(captured, RAW_WHEEL_US.load(Ordering::Relaxed), now)
                && !crate::nativekbm::ui::takes_wheel(delta)
            {
                add_wheel(delta);
            }
        }
        wm::WM_SETFOCUS => FOCUSED.store(true, Ordering::Relaxed),
        wm::WM_KILLFOCUS => lost_focus(),
        wm::WM_ACTIVATE => {
            if wparam & 0xffff == 0 {
                lost_focus();
            } else {
                FOCUSED.store(true, Ordering::Relaxed);
            }
        }
        wm::WM_ACTIVATEAPP if wparam == 0 => lost_focus(),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// The click that brings the window back.
// ---------------------------------------------------------------------------

/// A click on the inactive window activates it (`WM_MOUSEACTIVATE`) and Windows hands the same click on
/// as a button-down: a click to come back, not a press for the title.
/// That message arms [`activation_click`] for this long; the next
/// button-down then, and its button-up, go nowhere.
const ACTIVATION_CLICK_US: u64 = 1_000_000;
/// When the activation by a click was seen, + 1 (0: not armed).
static ACTIVATION_ARMED_US: AtomicU64 = AtomicU64::new(0);
/// The buttons whose down was eaten: their up is eaten too.
static EATEN_BUTTONS: AtomicU8 = AtomicU8::new(0);
static CLICK_CLOCK: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);

/// What one mouse button message does: `eat` it, and the state after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClickStep {
    eat: bool,
    armed_at: u64,
    eaten: u8,
}

/// A button message (`down`, `button` bit) at `now` (µs), with the
/// activation seen at `armed_at` (time + 1, 0 = not armed) and the `eaten`
/// buttons: the first down within [`ACTIVATION_CLICK_US`] of the activation
/// is eaten (and the activation used up), so is the up of an eaten button;
/// anything else goes on.
fn activation_click_step(armed_at: u64, now: u64, down: bool, button: u8, eaten: u8) -> ClickStep {
    if down {
        let armed = armed_at != 0 && now.saturating_sub(armed_at - 1) <= ACTIVATION_CLICK_US;
        if armed {
            return ClickStep { eat: true, armed_at: 0, eaten: eaten | button };
        }
        // A down without the activation (or too late): the button is the
        // user's again, the activation is over.
        return ClickStep { eat: false, armed_at: 0, eaten: eaten & !button };
    }
    if eaten & button != 0 {
        return ClickStep { eat: true, armed_at, eaten: eaten & !button };
    }
    ClickStep { eat: false, armed_at, eaten }
}

/// The button of a mouse button message: `(down, button bit)`.
fn button_of(message: u32, wparam: usize) -> Option<(bool, u8)> {
    let x = || match (wparam >> 16) & 0xffff {
        1 => BUTTON_X1,
        2 => BUTTON_X2,
        _ => 0,
    };
    let (down, button) = match message {
        wm::WM_LBUTTONDOWN => (true, BUTTON_LEFT),
        wm::WM_LBUTTONUP => (false, BUTTON_LEFT),
        wm::WM_RBUTTONDOWN => (true, BUTTON_RIGHT),
        wm::WM_RBUTTONUP => (false, BUTTON_RIGHT),
        wm::WM_MBUTTONDOWN => (true, BUTTON_MIDDLE),
        wm::WM_MBUTTONUP => (false, BUTTON_MIDDLE),
        wm::WM_XBUTTONDOWN => (true, x()),
        wm::WM_XBUTTONUP => (false, x()),
        _ => return None,
    };
    (button != 0).then_some((down, button))
}

/// Whether a message is the activation by a click into the client area. A
/// click on the title bar or an edge brings the window back too, but its
/// button-down is no client message: it must not cost the next real click.
fn activates_by_click(message: u32, lparam: isize) -> bool {
    message == wm::WM_MOUSEACTIVATE && (lparam & 0xffff) as u32 == wm::HTCLIENT
}

/// The window's messages, first of all (its thread): arms on an activation
/// by a click; true when this button message is that click (or its
/// release), which then goes nowhere: not to [`note_message`], the mapper,
/// the virtual pad or the menus.
pub(crate) fn activation_click(message: u32, wparam: usize, lparam: isize) -> bool {
    if !tracking() {
        return false;
    }
    let now = CLICK_CLOCK.elapsed().as_micros() as u64;
    if activates_by_click(message, lparam) {
        ACTIVATION_ARMED_US.store(now + 1, Ordering::Relaxed);
        return false;
    }
    let Some((down, button)) = button_of(message, wparam) else {
        return false;
    };
    let step = activation_click_step(
        ACTIVATION_ARMED_US.load(Ordering::Relaxed),
        now,
        down,
        button,
        EATEN_BUTTONS.load(Ordering::Relaxed),
    );
    ACTIVATION_ARMED_US.store(step.armed_at, Ordering::Relaxed);
    EATEN_BUTTONS.store(step.eaten, Ordering::Relaxed);
    step.eat
}

/// No button-up messages are coming.
fn lost_focus() {
    EATEN_BUTTONS.store(0, Ordering::Relaxed);
    FOCUSED.store(false, Ordering::Relaxed);
    BUTTONS_DOWN.store(0, Ordering::Relaxed);
    BUTTONS_PRESSED.store(0, Ordering::Relaxed);
    clear_notches();
}

// ---------------------------------------------------------------------------
// The mouse axes (`keymap_mouse_axes.tsv`).
// ---------------------------------------------------------------------------

/// `LARP_MINIGAME_MOUSE_GAIN` (default 1, 0.1 to 50): the factor on the
/// mouse's motion while a minigame that takes it as a stick is on. The camera
/// is off there and never sees the factor.
pub(crate) fn minigame_mouse_gain() -> f32 {
    static GAIN: LazyLock<f32> = LazyLock::new(|| {
        larp_core::switch::number::<f32>("LARP_MINIGAME_MOUSE_GAIN")
            .filter(|g| g.is_finite())
            .map_or(1.0, |g| g.clamp(0.1, 50.0))
    });
    *GAIN
}

// ---------------------------------------------------------------------------
// The player's state (`crate::playerstate`).
// ---------------------------------------------------------------------------

/// The last state's bits (0: off or not read yet).
static PLAYER_BITS: AtomicU32 = AtomicU32::new(0);

/// The weapon chosen for the main hand is one, and the player is in play.
pub(crate) const ARMED: u32 = 1 << 0;

/// The player's state bits as `crate::playerstate` read them last (0: not
/// read).
pub(crate) fn player_bits() -> u32 {
    PLAYER_BITS.load(Ordering::Relaxed)
}

pub(crate) fn set_player_bits(bits: u32) {
    PLAYER_BITS.store(bits, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wheel's two paths: the legacy
    /// message counts with the mouse let go; captured, only while raw input
    /// does not carry the wheel (no notch twice).
    #[test]
    fn the_wheel_counts_once_from_one_path() {
        assert!(legacy_wheel_counts(false, 5, 6), "let go: the message");
        assert!(legacy_wheel_counts(true, 0, 1_000_000), "captured, raw never had the wheel");
        assert!(!legacy_wheel_counts(true, 1_000_000, 1_500_000), "captured, raw carries it");
        assert!(legacy_wheel_counts(true, 1_000_000, 1_000_000 + RAW_WHEEL_FRESH_US + 1), "raw stopped carrying it");
    }

    #[test]
    fn a_press_waits_for_the_menus_pointer_and_is_not_lost() {
        const BOTH: u8 = BUTTON_LEFT | BUTTON_RIGHT;
        // Undecided: the right button goes out, the left one's press is kept.
        let waits = share_left(BOTH, BOTH, LeftPress::Undecided);
        assert_eq!(waits, Shared { down: BUTTON_RIGHT, pressed: BUTTON_RIGHT, later: BUTTON_LEFT });
        // Nothing was under the mouse, and the button is up again by now.
        assert_eq!(share_left(0, waits.later, LeftPress::Titles).pressed, BUTTON_LEFT);
        // The pointer clicked: neither the press nor the hold is the title's.
        assert_eq!(share_left(BUTTON_LEFT, waits.later, LeftPress::Pointers), Shared { down: 0, pressed: 0, later: 0 });
    }

    /// The click that activates the window is eaten, down and up; the next
    /// click goes on; a late click (past the window) or one without an
    /// activation goes on; an up of a button not eaten goes on.
    #[test]
    fn the_activation_click_is_eaten_down_and_up() {
        let t = 10_000_000;
        let armed = t + 1;
        let down = activation_click_step(armed, t + 20_000, true, BUTTON_LEFT, 0);
        assert_eq!(down, ClickStep { eat: true, armed_at: 0, eaten: BUTTON_LEFT });
        let up = activation_click_step(down.armed_at, t + 90_000, false, BUTTON_LEFT, down.eaten);
        assert_eq!(up, ClickStep { eat: true, armed_at: 0, eaten: 0 });
        let next = activation_click_step(up.armed_at, t + 400_000, true, BUTTON_LEFT, up.eaten);
        assert!(!next.eat);
        // Too late after the activation: the user's press.
        assert!(!activation_click_step(armed, t + ACTIVATION_CLICK_US + 1, true, BUTTON_LEFT, 0).eat);
        // No activation at all.
        assert!(!activation_click_step(0, t, true, BUTTON_RIGHT, 0).eat);
        // The up of another button than the one eaten goes on.
        assert!(!activation_click_step(0, t, false, BUTTON_RIGHT, BUTTON_LEFT).eat);
    }

    #[test]
    fn button_messages_name_their_button() {
        assert_eq!(button_of(wm::WM_LBUTTONDOWN, 0), Some((true, BUTTON_LEFT)));
        assert_eq!(button_of(wm::WM_RBUTTONUP, 0), Some((false, BUTTON_RIGHT)));
        assert_eq!(button_of(wm::WM_XBUTTONDOWN, 2 << 16), Some((true, BUTTON_X2)));
        assert_eq!(button_of(wm::WM_XBUTTONDOWN, 0), None);
        assert_eq!(button_of(wm::WM_MOUSEMOVE, 0), None);
    }

    /// With no native input switch on (none is set in the tests, nor on
    /// main) no module keeps the window's mouse: its messages leave nothing
    /// here and `gameinput::mouse` sees them as before.
    #[test]
    fn nothing_is_kept_without_a_native_switch() {
        assert!(!TRACKING.load(Ordering::Relaxed));
        note_message(std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 0, 0);
        note_message(std::ptr::null_mut(), wm::WM_MOUSEWHEEL, 120 << 16, 0);
        assert_eq!(BUTTONS_DOWN.load(Ordering::Relaxed), 0);
        assert!(!take_notch(true));
        assert!(!activation_click(wm::WM_MOUSEACTIVATE, 0, wm::HTCLIENT as isize));
        assert!(!activation_click(wm::WM_LBUTTONDOWN, 0, 0));
    }

    #[test]
    fn only_a_click_into_the_client_area_is_the_one_that_comes_back() {
        assert!(activates_by_click(wm::WM_MOUSEACTIVATE, wm::HTCLIENT as isize));
        assert!(!activates_by_click(wm::WM_MOUSEACTIVATE, wm::HTCAPTION as isize));
        assert!(!activates_by_click(wm::WM_LBUTTONDOWN, wm::HTCLIENT as isize));
    }

    #[test]
    fn a_captured_mouse_without_the_focus_is_nobodys() {
        let ok = Window { focused: true, position: true, ..Window::default() };
        assert_eq!(ours(ok), Ok(()));
        assert_eq!(ours(Window { captured: true, ..ok }), Err(Kept::Captured));
        assert_eq!(ours(Window { captured: true, focused: false, ..ok }), Err(Kept::NoFocus));
        assert_eq!(ours(Window { captured: true, menu: true, ..ok }), Err(Kept::F10Menu));
        assert_eq!(ours(Window { position: false, ..ok }), Err(Kept::NoPosition));
    }
}
