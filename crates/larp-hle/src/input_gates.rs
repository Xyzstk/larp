//! Whether the native keyboard and mouse is asked for, resolved once.
//!
//! - `LARP_NATIVE_KBM=1` (the menu's row `native_kbm`): the title's own
//!   keyboard and mouse input instead of the virtual pad's
//!   (`crate::nativekbm`). Off by default.
//! - `LARP_NATIVE_FLIGHT_MOUSE=1`, with it: in the pilot's seat of an
//!   aircraft the mouse is the flight stick and the camera follows the
//!   aircraft. Off by default: the mouse turns the camera there too.
//!
//! With the input mode Gamepad (`LARP_CONTROLS=pad`) the layer takes no
//! keyboard or mouse, so both are off. The rest of the mode has no switch of
//! its own: its parts need each other. Whether it really runs is
//! `crate::nativekbm::on`.

use std::sync::LazyLock;

/// What was asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    native: bool,
    flight_mouse: bool,
    /// The input mode is Gamepad.
    pad_only: bool,
}

/// What is wanted, every need met.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gates {
    /// The native keyboard and mouse.
    pub native: bool,
    /// The mouse flies the aircraft from the pilot's seat.
    pub flight_mouse: bool,
}

/// The gates for `asked`, and why each switch asked for is left off.
fn resolve(asked: Asked) -> (Gates, Vec<&'static str>) {
    let mut why = Vec::new();
    if asked.native && asked.pad_only {
        why.push("LARP_NATIVE_KBM: off, the input mode is Gamepad");
    }
    let native = asked.native && !asked.pad_only;
    if asked.flight_mouse && !native {
        why.push("LARP_NATIVE_FLIGHT_MOUSE: off, it needs LARP_NATIVE_KBM=1");
    }
    (Gates { native, flight_mouse: asked.flight_mouse && native }, why)
}

/// The input mode is Gamepad: the layer takes no keyboard or mouse.
pub fn pad_only() -> bool {
    use crate::modules::gameinput::mouse::{ControlsMode, controls_mode};
    controls_mode() == ControlsMode::Pad
}

/// The gates of this run.
pub fn gates() -> &'static Gates {
    static GATES: LazyLock<Gates> = LazyLock::new(|| {
        let native = larp_core::switch::on("LARP_NATIVE_KBM");
        let flight_mouse = larp_core::switch::on("LARP_NATIVE_FLIGHT_MOUSE");
        // The input mode is only read for a mode that was asked for.
        let (gates, why) = resolve(Asked { native, flight_mouse, pad_only: native && pad_only() });
        for line in why {
            tracing::warn!("{line}");
        }
        gates
    });
    &GATES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_on_unless_asked_for() {
        assert_eq!(resolve(Asked::default()), (Gates::default(), Vec::new()));
        assert_eq!(resolve(Asked { pad_only: true, ..Asked::default() }), (Gates::default(), Vec::new()));
        let (gates, why) = resolve(Asked { native: true, ..Asked::default() });
        assert_eq!(gates, Gates { native: true, flight_mouse: false });
        assert!(why.is_empty());
    }

    #[test]
    fn a_switch_left_off_says_why() {
        for (native, pad_only) in [(false, false), (false, true), (true, true), (true, false)] {
            let (gates, why) = resolve(Asked { native, flight_mouse: true, pad_only });
            let runs = native && !pad_only;
            assert_eq!(gates, Gates { native: runs, flight_mouse: runs });
            assert_eq!(why.is_empty(), runs, "{why:?}");
        }
    }
}
