//! When the mouse is let go for a menu, and the Windows arrow over it.
//!
//! In the native keyboard and mouse mode the mouse belongs to the camera
//! until a screen that reads a cursor is up (`crate::inputcontexts` knows from
//! the title's own list of input contexts), the weapon wheel's pointer is on
//! or the F10 menu is open. The window's thread lets the mouse go and takes
//! it back; the other threads only ask it to.
//!
//! This reads and writes nothing of the title. The mouse handling it belongs
//! to is ported from Darner (GPL-3.0, TrustNo1, git.gtahub.st/trustno1/Darner,
//! release v2026.12.04.01); this module is under the same licence.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use larp_loader::HookSet;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::modules::gameinput::mouse;
use crate::nativekbm::{Image, Part, ui};
use crate::{inputcontexts, menupointer};

/// The cursor's context goes away for a few frames when a menu changes its
/// page; the mouse stays let go for this long after it.
const KEEP_FREE_MS: u64 = 300;

/// The mouse in the title's menus: this module, and the pointer's hooks.
pub(crate) const PART: Part = Part { name: "mouse in the menus", plan, placed };

fn plan(image: &Image, set: &mut HookSet) -> Result<(), String> {
    menupointer::plan(image, set)
}

fn placed(image: &Image) {
    menupointer::placed(image);
    let _ = ui::CURSOR.set(ui::Cursor {
        wheel_owns_buttons: menupointer::wheel_owns_buttons,
        left_press: menupointer::left_press,
        takes_wheel: menupointer::takes_wheel,
        free_reason,
        watch_state,
        refresh_arrow: |hwnd| refresh_arrow(hwnd as HWND),
        apply_pad_cursor,
        wants_clicks,
        on_message,
    });
    // The key page is one of the F10 menu's, and every key works that menu
    // while it is open: the title gets none, waiting for one or not.
    let _ = ui::KEY_PAGE.set(ui::KeyPage { capturing: crate::settings::is_open });
}

/// What [`watch_state`] saw last: the mouse is to be let go.
static WANT_FREE: AtomicBool = AtomicBool::new(false);
/// The pad is the device in use: no cursor over the title's menus.
static PAD_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether the mouse is still let go `now` for a context last seen at `last`
/// (both in ms, 0: never seen).
fn still_free(last: u64, now: u64) -> bool {
    last != 0 && now.saturating_sub(last) < KEEP_FREE_MS
}

/// Milliseconds since the first call, never 0.
fn now_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

/// A menu that reads the mouse is on, or was a moment ago: changing its page
/// takes the context away for a few frames. Takes no lock.
pub(crate) fn in_a_menu() -> bool {
    static LAST_SEEN_MS: AtomicU64 = AtomicU64::new(0);
    if inputcontexts::cursor_context_active() {
        LAST_SEEN_MS.store(now_ms(), Ordering::Relaxed);
        return true;
    }
    still_free(LAST_SEEN_MS.load(Ordering::Relaxed), now_ms())
}

/// Why the mouse is to be let go now, if it is. Takes no lock.
fn free_reason() -> Option<&'static str> {
    if crate::settings::is_open() {
        return Some("the F10 menu");
    }
    if menupointer::wheel_cursor_on() {
        return Some("the weapon wheel");
    }
    in_a_menu().then_some("a menu")
}

/// Asks the window's thread to let the mouse go or take it back when the
/// answer of [`free_reason`] or the device in use changed. Any thread.
fn watch_state() {
    let free = free_reason().is_some();
    let hidden = crate::nativekbm::pad_in_use();
    let changed = WANT_FREE.swap(free, Ordering::Relaxed) != free;
    if PAD_HIDDEN.swap(hidden, Ordering::Relaxed) != hidden || changed {
        mouse::request_sync();
    }
}

/// A left click on the let-go mouse is a menu's, not one that captures it.
fn wants_clicks() -> bool {
    menupointer::wants_clicks() || inputcontexts::cursor_context_active()
}

/// Shows the Windows arrow; the title's window class has no cursor. Only on
/// the window's thread: `ShowCursor` counts per thread.
fn show_arrow() {
    // SAFETY: plain cursor calls; `CURSORINFO` is plain data for which zero
    // is valid, with its size set.
    unsafe {
        let mut info = wm::CURSORINFO { cbSize: size_of::<wm::CURSORINFO>() as u32, ..std::mem::zeroed() };
        if wm::GetCursorInfo(&mut info) != 0 && info.flags & wm::CURSOR_SHOWING == 0 {
            let mut count = wm::ShowCursor(1);
            while count < 0 {
                count = wm::ShowCursor(1);
            }
            // The cursor can be off with the count at 0 (touch input); the
            // count must not grow with every message then.
            if count > 0 {
                wm::ShowCursor(0);
            }
        }
        wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
    }
}

fn hide_arrow() {
    // SAFETY: a plain cursor call on the window's thread.
    unsafe { wm::SetCursor(std::ptr::null_mut()) };
}

/// Whether the Windows cursor is over `hwnd`'s client area.
fn over_client(hwnd: HWND) -> bool {
    let mut at = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    let mut rect = RECT::default();
    // SAFETY: plain queries of a window, into our own values.
    let known = unsafe {
        wm::GetCursorPos(&mut at) != 0
            && windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut at) != 0
            && wm::GetClientRect(hwnd, &mut rect) != 0
    };
    known && (rect.left..rect.right).contains(&at.x) && (rect.top..rect.bottom).contains(&at.y)
}

/// The arrow or no cursor, by the device in use. The window's thread.
fn apply() {
    if PAD_HIDDEN.load(Ordering::Relaxed) { hide_arrow() } else { show_arrow() }
}

/// After the mouse was let go or taken back: no `WM_SETCURSOR` comes until it
/// moves. The window's thread.
fn refresh_arrow(hwnd: HWND) {
    if !mouse::mouse_captured() && over_client(hwnd) {
        apply();
    }
}

/// The device in use changed. The window's thread.
fn apply_pad_cursor() {
    if !mouse::mouse_captured() {
        apply();
    }
}

/// A message of the window, on its thread. True: done, not passed on.
fn on_message(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> bool {
    menupointer::on_message(hwnd, message, wparam, lparam);
    let ours = message == wm::WM_SETCURSOR
        && (lparam & 0xffff) as u32 == wm::HTCLIENT
        && !mouse::mouse_captured()
        && !crate::settings::is_open();
    if ours {
        apply();
    }
    ours
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mouse_stays_free_while_a_menu_changes_its_page() {
        assert!(!still_free(0, 10), "no menu seen yet");
        assert!(still_free(1000, 1000));
        assert!(still_free(1000, 1299));
        assert!(!still_free(1000, 1300));
        assert!(still_free(1000, 999), "another thread's newer time");
    }

    #[test]
    fn without_a_menu_the_mouse_is_the_games() {
        assert_eq!(free_reason(), None);
        assert!(!wants_clicks());
    }
}
