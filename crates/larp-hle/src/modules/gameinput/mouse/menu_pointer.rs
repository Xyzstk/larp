//! The mouse on the title's menus (`menu_hover = on`, `crate::menuhover`):
//! which window messages let the captured mouse go, so the Windows pointer
//! shows, and which go to the menus instead of the play handling. Reached
//! only while that option's hook is in and a menu of the title's is up.
//!
//! The let-go is recorded as the map's is (`MAP_RELEASED`), so the mouse is
//! taken back the same way once the menu shuts.
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// What a menu of the title's does with a window message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MenuRoute {
    /// The captured mouse is let go.
    let_go: bool,
    /// The message is the menus' (`crate::menuhover::on_message`).
    to_menu: bool,
    /// The play handling does not see the message.
    done: bool,
}

/// [`MenuRoute`] of `message`. `captured`: this window holds the mouse (the
/// pointer hidden at its centre). `raw_counts`: the motion of a `WM_INPUT`.
///
/// Captured, real motion shows the pointer: any for a mouse player, a
/// deliberate move (4 counts, as on the map) with a pad in use. A press
/// while captured only shows the pointer, since it was hidden at the centre
/// and what lies under it there is not what the player meant; the wheel has
/// no place and counts at once. Let go, every mouse message is the menus'.
fn route(message: u32, captured: bool, pad_active: bool, raw_counts: u32) -> MenuRoute {
    if message == wm::WM_INPUT {
        // Motion on a menu is never the camera's.
        let let_go = captured && raw_counts >= if pad_active { 4 } else { 1 };
        return MenuRoute { let_go, to_menu: false, done: captured };
    }
    let press = matches!(
        message,
        wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN
    );
    let wheel = message == wm::WM_MOUSEWHEEL;
    let other = matches!(
        message,
        wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP | wm::WM_RBUTTONUP | wm::WM_MBUTTONUP | wm::WM_XBUTTONUP
    );
    if captured {
        // Moves and releases stay with the play handling until real motion
        // or a press lets go (a release still clears its held button there).
        MenuRoute { let_go: press || wheel, to_menu: wheel, done: press || wheel }
    } else {
        let mouse = press || wheel || other;
        MenuRoute { let_go: false, to_menu: mouse, done: mouse }
    }
}

/// One window message while the mouse is the menus'. `None`: the play
/// handling goes on with it; `Some(answer)`: it is done, with that answer.
pub(super) fn handle(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> Option<bool> {
    let target = hwnd as usize;
    if message == wm::WM_KILLFOCUS || (message == wm::WM_ACTIVATE && (wparam & 0xFFFF) == 0) {
        crate::menuhover::on_focus_lost();
        return None;
    }
    let captured = super::owns_capture(target);
    let raw_counts = if captured && message == wm::WM_INPUT {
        super::os_raw_mouse_delta(lparam)
            .map_or(0, |(dx, dy)| dx.unsigned_abs().saturating_add(dy.unsigned_abs()))
    } else {
        0
    };
    let route = route(message, captured, super::pad_last_active(), raw_counts);
    if route.let_go {
        super::note_kbm_activity();
        super::set_capture(hwnd, false);
        super::MAP_RELEASED.store(true, Ordering::Relaxed);
    }
    if route.to_menu
        && super::owns_window_focus(super::capture_hwnd(), super::raw_input_hwnd(), target)
        && crate::menuhover::on_message(hwnd, message, wparam, lparam)
    {
        super::note_kbm_activity();
    }
    route.done.then_some(false)
}

/// The menus' clicks and wheel notches, added to one poll's pad buttons.
pub(super) fn press(buttons: &mut u32) {
    let pad = crate::menuhover::pad();
    for (pressed, bit) in [
        (pad.a, super::A),
        (pad.b, super::B),
        (pad.up, super::UP),
        (pad.down, super::DOWN),
        (pad.left_shoulder, super::LEFT_SHOULDER),
        (pad.right_shoulder, super::RIGHT_SHOULDER),
    ] {
        if pressed {
            *buttons |= bit;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESSES: [u32; 4] = [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN];
    const OTHERS: [u32; 5] =
        [wm::WM_MOUSEMOVE, wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_MBUTTONUP, wm::WM_XBUTTONUP];

    #[test]
    fn real_motion_shows_the_pointer_and_is_never_the_cameras() {
        let let_go = MenuRoute { let_go: true, to_menu: false, done: true };
        let held = MenuRoute { let_go: false, to_menu: false, done: true };
        assert_eq!(route(wm::WM_INPUT, true, false, 1), let_go);
        // A raw packet of a button alone has no motion.
        assert_eq!(route(wm::WM_INPUT, true, false, 0), held);
        // With a pad in use a nudge of the desk does not pop the pointer.
        assert_eq!(route(wm::WM_INPUT, true, true, 3), held);
        assert_eq!(route(wm::WM_INPUT, true, true, 4), let_go);
        // Let go already: the play handling ignores it as before.
        assert_eq!(route(wm::WM_INPUT, false, false, 50), MenuRoute::default());
    }

    #[test]
    fn a_press_on_the_hidden_pointer_only_shows_it() {
        for pad_active in [false, true] {
            for press in PRESSES {
                assert_eq!(
                    route(press, true, pad_active, 0),
                    MenuRoute { let_go: true, to_menu: false, done: true }
                );
            }
            assert_eq!(
                route(wm::WM_MOUSEWHEEL, true, pad_active, 0),
                MenuRoute { let_go: true, to_menu: true, done: true },
                "the wheel has no place: it counts at once"
            );
            for other in OTHERS {
                assert_eq!(route(other, true, pad_active, 0), MenuRoute::default());
            }
        }
    }

    #[test]
    fn let_go_every_mouse_message_is_the_menus() {
        let menus = MenuRoute { let_go: false, to_menu: true, done: true };
        for message in PRESSES.into_iter().chain(OTHERS).chain([wm::WM_MOUSEWHEEL]) {
            assert_eq!(route(message, false, false, 0), menus);
        }
        // Keys, focus and the take-back nudge are not the menus'.
        for message in [wm::WM_KEYDOWN, wm::WM_SYSKEYDOWN, wm::WM_NULL, wm::WM_SETFOCUS, wm::WM_SETCURSOR] {
            assert_eq!(route(message, false, false, 0), MenuRoute::default());
            assert_eq!(route(message, true, false, 0), MenuRoute::default());
        }
    }
}
