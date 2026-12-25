//! The fishing reel on the mouse: turning the mouse in a circle turns the
//! stick the title's fishing task reads ([`consumer`]).
//!
//! `LARP_NATIVE_REEL_MOUSE=0` leaves the mouse to the camera while fishing:
//! the reel then goes by its keys alone (A, D, S and W, or the title's own
//! key for reeling in by hand).

pub(crate) mod consumer;

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::nativekbm::ui;

pub(crate) const CONTEXT: u32 = 0xe12b_dd1b;
pub(crate) const X: u32 = 0x4fd4_e558;
pub(crate) const Y: u32 = 0x95f2_f193;
pub(crate) const DOWN: u32 = 0x64d0_4418;
pub(crate) const LEFT_X: u32 = 0x69b1_0623;
pub(crate) const LEFT_Y: u32 = 0x09bf_4645;
pub(crate) const PAD_X: u32 = 0x3012;
pub(crate) const PAD_Y: u32 = 0x3013;
pub(crate) const KEYS: [u32; 4] = [b'A' as u32, b'D' as u32, b'S' as u32, b'W' as u32];

/// The aliases of the reel's prompt routes on A, D, S and W, as one word (0:
/// none). Only the table's right-stick halves are mapped on them; every
/// other action keeps its own key.
static ALIASES: AtomicU32 = AtomicU32::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static NATIVE_READBACK_FAILED: AtomicBool = AtomicBool::new(false);

/// Other keys are in the mapper: the reel's aliases there, and whether the
/// title's own data was found to carry them.
pub(crate) fn set_layout(aliases: Option<[u8; 4]>, verified: bool) {
    consumer::clear();
    // The mouse lets go before the aliases change.
    READY.store(false, Ordering::Release);
    let word = aliases.map_or(0, u32::from_le_bytes);
    ALIASES.store(word, Ordering::Release);
    READY.store(aliases.is_some() && verified, Ordering::Release);
}

pub(crate) fn aliases() -> Option<[u8; 4]> {
    let word = ALIASES.load(Ordering::Acquire);
    (word != 0).then(|| word.to_le_bytes())
}

pub(crate) fn pad_for(action: u32) -> Option<u32> {
    match action {
        X => Some(PAD_X),
        Y | DOWN => Some(PAD_Y),
        _ => None,
    }
}

/// The only action/alias links that may carry synthetic reel values. The
/// signed direction comes from each verified native binding, including
/// the separate down-only action on the S alias.
pub(crate) fn alias_links([a, d, s, w]: [u8; 4]) -> [(u32, u8); 5] {
    [(X, a), (X, d), (Y, s), (Y, w), (DOWN, s)]
}

pub(crate) fn reject_native_delivery() {
    NATIVE_READBACK_FAILED.store(true, Ordering::Release);
}

pub(crate) fn reset_native_delivery() {
    NATIVE_READBACK_FAILED.store(false, Ordering::Release);
}

/// The two actions of the reel's own prompt.
pub(crate) fn pair(actions: [u32; 2]) -> bool {
    actions == [X, Y] || actions == [Y, X]
}

pub(crate) fn context_now() -> bool {
    // The title asks for this context every update, also while its slots do
    // not keep it.
    crate::inputcontexts::context_on_for(CONTEXT).is_some()
        || crate::inputcontexts::context_recent(CONTEXT, 125_000)
}

/// The mouse may turn the reel (`LARP_NATIVE_REEL_MOUSE`, on unless switched off).
static WANTED: LazyLock<bool> = LazyLock::new(|| larp_core::switch::asked("LARP_NATIVE_REEL_MOUSE").unwrap_or(true));

/// Why the mouse does not turn the reel now; `wanted`: it may at all.
fn blocker(wanted: bool) -> Option<&'static str> {
    if !wanted {
        Some("switched off")
    } else if !READY.load(Ordering::Acquire) {
        Some("native reel routes absent")
    } else if consumer::side().is_none() {
        Some("native fishing task or active stick unknown")
    } else if NATIVE_READBACK_FAILED.load(Ordering::Acquire) {
        Some("native reel action did not accept mouse values")
    } else if !crate::input_state::delivers_mouse() || !crate::mouselook::active() {
        Some("mouse delivery inactive")
    } else if !ui::reel_icon_ready() {
        Some("circular icon unavailable")
    } else if !crate::input_state::focused() {
        Some("no focus")
    } else if !crate::keymap::fishing_prompt_live() {
        Some("reel prompt not live")
    } else if crate::vehicle::flight_mouse_active() || crate::inputcontexts::position_axis_context() != 0 {
        Some("another mode owns mouse motion")
    } else if crate::inputcontexts::cursor_context_active() || ui::free_reason().is_some() {
        Some("menu uses the mouse")
    } else if crate::modules::gameinput::host_pad_recent() {
        Some("gamepad recently used")
    } else if !ui::keyboard_shown() {
        Some("gamepad in use")
    } else if !context_now() {
        Some("outside fishing")
    } else {
        None
    }
}

/// The mouse turns the reel now.
pub(crate) fn active() -> bool {
    blocker(*WANTED).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reel_leaves_the_mouse_to_the_camera_when_switched_off() {
        assert_eq!(blocker(false), Some("switched off"));
        assert_ne!(blocker(true), Some("switched off"));
        assert!(*WANTED, "on without the variable");
    }

    #[test]
    fn only_the_fishing_reel_pair_matches_either_order() {
        assert!(pair([X, Y]) && pair([Y, X]));
        for other in [[X, X], [Y, Y], [X, 0x64d0_4418], [0xa987_235f, Y], [0, 0]] {
            assert!(!pair(other));
        }
    }
}
