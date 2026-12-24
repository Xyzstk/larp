//! Multiplexes host pads (`0..PADS`) onto a single logical `Device` for the
//! single-player title, and lets a host pad that connects while the keyboard's
//! stand-in pad is connected take over the stand-in's device so the title does
//! not show its "controller disconnected" screen.
//!
//! When multiple host pads are connected at once (for example an Xbox pad and a
//! DualSense), pressing a button or moving a stick/trigger past the drift guard
//! (`DELIBERATE_AXIS`) on any connected pad switches the active host slot to
//! that pad without disconnecting the title's logical device. Unplugging one of
//! several pads hands control to a remaining connected pad; unplugging the last
//! pad disconnects the logical device so [`super::drop_pause`] still triggers.

use super::{LastInput, PADS, PadRests, PadState};

/// Axis/trigger threshold required to auto-switch the active host pad.
/// Higher than [`PadState::pressed`] (`0.25`) so mild resting stick drift on an
/// idle second controller never steals focus.
const DELIBERATE_AXIS: f32 = 0.5;

fn deliberate_axes(pad: &PadState) -> u16 {
    [
        pad.left_trigger,
        pad.right_trigger,
        pad.left_x,
        pad.left_y,
        pad.right_x,
        pad.right_y,
    ]
    .iter()
    .enumerate()
    .fold(0, |mask, (axis, value)| {
        let positive = 1u16 << (axis * 2);
        let negative = 1u16 << (axis * 2 + 1);
        if *value > DELIBERATE_AXIS {
            mask | positive
        } else if *value < -DELIBERATE_AXIS {
            mask | negative
        } else {
            mask
        }
    })
}

#[derive(Default)]
pub(super) struct Takeover {
    /// The logical device index (`0..PADS` or `FALLBACK`) exposed to the title.
    device: Option<usize>,
    /// The physical host slot (`0..PADS`) currently feeding `device`.
    slot: Option<usize>,
    /// Whether each host slot was already seen on a previous poll (the first
    /// reading of a newly connected slot seeds baseline history without
    /// counting as new input).
    seen: [bool; PADS],
    /// Last seen digital button mask per host slot (for rising-edge detection).
    prev_buttons: [u32; PADS],
    /// Per-axis/trigger direction bits above threshold on the previous poll.
    prev_axes: [u16; PADS],
    /// Where each host slot's sticks and triggers rest.
    rests: PadRests,
}

pub(super) struct PollResult {
    /// State to feed into `devices[FALLBACK]`, if `FALLBACK` is the logical device.
    pub(super) fallback: Option<PadState>,
    /// Previous host slot whose rumble motors should be stopped after an active-pad switch.
    pub(super) switched_from: Option<usize>,
    /// Input family of the selected pad, only while a hand is on that pad
    /// ([`PadRests::in_hand`]).
    pub(super) active_input: Option<LastInput>,
}

impl Takeover {
    /// The host slot whose pad currently backs the logical device `device_index`.
    pub(super) fn rumble_slot(&self, device_index: usize) -> Option<usize> {
        if self.device == Some(device_index) {
            self.slot
        } else {
            None
        }
    }

    /// One poll: routes the active host pad onto the single logical device and
    /// clears all other host slots in `pads`. `stand_in` is true when
    /// `devices[FALLBACK]` was already connected at the previous poll. When
    /// `blocked` is true (settings overlay or warmup owns input), `pads` holds
    /// neutralized resting states, so edge-detection history is preserved for
    /// still-connected pads instead of being reset to rest.
    #[cfg(test)]
    pub(super) fn poll(
        &mut self,
        pads: &mut [Option<PadState>; PADS],
        stand_in: bool,
        blocked: bool,
    ) -> PollResult {
        self.poll_with_inputs(pads, stand_in, blocked, [None; PADS])
    }

    pub(super) fn poll_with_inputs(
        &mut self,
        pads: &mut [Option<PadState>; PADS],
        stand_in: bool,
        blocked: bool,
        input_kinds: [Option<LastInput>; PADS],
    ) -> PollResult {
        let mut new_input = [false; PADS];
        let mut in_hand = [false; PADS];
        let active = self.slot.and_then(|slot| {
            pads[slot]
                .as_ref()
                .map(|p| (slot, p.buttons, deliberate_axes(p)))
        });
        for (i, pad) in pads.iter().enumerate() {
            if let Some(p) = pad {
                if !blocked {
                    in_hand[i] = self.rests.in_hand(i, p);
                    let axes = deliberate_axes(p);
                    if self.seen[i] {
                        // What the active pad holds as well may be a late copy
                        // of its press (one pad seen through two backends).
                        // Suppress only the matching axis direction, not every axis.
                        let (held, held_axes) = active
                            .filter(|&(slot, ..)| slot != i)
                            .map_or((0, 0), |(_, b, a)| (b, a));
                        let button_edge = (p.buttons & !self.prev_buttons[i] & !held) != 0;
                        let axis_edge = axes & !self.prev_axes[i] & !held_axes != 0;
                        new_input[i] = button_edge || axis_edge;
                    } else {
                        self.seen[i] = true;
                    }
                    self.prev_buttons[i] = p.buttons;
                    self.prev_axes[i] = axes;
                }
            } else {
                self.seen[i] = false;
                self.prev_buttons[i] = 0;
                self.prev_axes[i] = 0;
                self.rests.gone(i);
            }
        }

        let pick_any =
            |pads: &[Option<PadState>; PADS], new_input: &[bool; PADS]| -> Option<usize> {
                (0..PADS)
                    .find(|&i| pads[i].is_some() && new_input[i])
                    .or_else(|| (0..PADS).find(|&i| pads[i].is_some()))
            };

        let mut switched_from = None;
        let mut disconnected = false;

        if let Some(cur) = self.slot
            && pads[cur].is_none()
        {
            disconnected = true;
            if let Some(next) = pick_any(pads, &new_input) {
                tracing::info!(
                    from = cur,
                    to = next,
                    "input: active pad disconnected; handing control to another connected pad"
                );
                self.slot = Some(next);
            } else {
                tracing::info!(slot = cur, "input: active pad disconnected");
                self.slot = None;
                self.device = None;
            }
        }

        if self.slot.is_none() {
            if let Some(next) = pick_any(pads, &new_input) {
                self.slot = Some(next);
                self.device = Some(if stand_in {
                    tracing::info!(
                        slot = next,
                        "input: a pad connected while the keyboard's stand-in pad was: it takes over the stand-in's device"
                    );
                    super::FALLBACK
                } else {
                    next
                });
            }
        } else if !disconnected
            && let Some(cur) = self.slot
            && !new_input[cur]
            && let Some(other) = (0..PADS).find(|&i| i != cur && pads[i].is_some() && new_input[i])
        {
            tracing::info!(
                from = cur,
                to = other,
                "input: switching active pad on new controller input"
            );
            self.slot = Some(other);
            switched_from = Some(cur);
        }

        let active_input = self.slot.filter(|&slot| in_hand[slot]).and_then(|slot| input_kinds[slot]);

        let fallback = if let (Some(dev), Some(active)) = (self.device, self.slot) {
            let active_state = pads[active];
            *pads = [None; PADS];
            if dev == super::FALLBACK {
                active_state
            } else {
                pads[dev] = active_state;
                None
            }
        } else {
            None
        };

        PollResult {
            fallback,
            switched_from,
            active_input,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::FALLBACK;

    const NONE: [Option<PadState>; PADS] = [None; PADS];

    fn pad(buttons: u32) -> Option<PadState> {
        Some(PadState {
            buttons,
            ..Default::default()
        })
    }

    fn stick(left_x: f32) -> Option<PadState> {
        Some(PadState {
            left_x,
            ..Default::default()
        })
    }

    fn axes(left_x: f32, right_x: f32, left_trigger: f32, right_trigger: f32) -> Option<PadState> {
        Some(PadState {
            left_x,
            right_x,
            left_trigger,
            right_trigger,
            ..Default::default()
        })
    }

    #[test]
    fn a_pad_connecting_beside_the_stand_in_goes_on_its_device_until_it_leaves() {
        let mut t = Takeover::default();
        let mut pads = NONE;
        assert_eq!(t.poll(&mut pads, true, false).fallback, None);
        assert_eq!(t.rumble_slot(FALLBACK), None);
        // Slot 1 connects: its state moves to the stand-in's device and its
        // own slot is left empty, on this poll and on every later one.
        for buttons in [0x4, 0x8, 0] {
            let mut pads = [None, pad(buttons), None, None];
            let res = t.poll(&mut pads, true, false);
            assert_eq!(res.fallback, pad(buttons));
            assert_eq!(res.switched_from, None);
            assert_eq!(pads, NONE);
            assert_eq!(t.rumble_slot(FALLBACK), Some(1));
        }
        let mut pads = NONE;
        assert_eq!(t.poll(&mut pads, true, false).fallback, None);
        assert_eq!(t.rumble_slot(FALLBACK), None);
    }

    #[test]
    fn active_pad_switches_on_button_or_deliberate_axis_and_stops_old_rumble() {
        let mut t = Takeover::default();
        // Both slot 0 (Xbox) and slot 1 (DualSense) connected from the start.
        let mut pads = [pad(0), pad(0), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.fallback, None);
        assert_eq!(res.switched_from, None);
        assert_eq!(pads, [pad(0), None, None, None]);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Pressing a button on slot 1 switches active slot to 1 on the same logical device 0.
        let mut pads = [pad(0), pad(0x4), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, Some(0));
        assert_eq!(pads, [pad(0x4), None, None, None]);
        assert_eq!(t.rumble_slot(0), Some(1));

        // Moving stick > 0.5 on slot 0 switches active slot back to 0.
        let mut pads = [stick(0.75), pad(0), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, Some(1));
        assert_eq!(pads, [stick(0.75), None, None, None]);
        assert_eq!(t.rumble_slot(0), Some(0));
    }

    #[test]
    fn mild_stick_drift_or_stuck_axis_does_not_steal_focus() {
        let mut t = Takeover::default();
        let mut pads = [pad(0), stick(0.35), None, None];
        t.poll(&mut pads, false, false);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Repeated mild drift (<= 0.5) on slot 1 never steals focus.
        let mut pads = [pad(0x4), stick(0.45), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Even if slot 1's axis is stuck above 0.5, it only has one rising edge:
        // once slot 0 is pressed again, the continuously stuck axis on slot 1
        // does not steal focus back.
        let mut pads = [pad(0), stick(0.8), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, Some(0));
        assert_eq!(t.rumble_slot(0), Some(1));

        let mut pads = [pad(0x4), stick(0.8), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, Some(1));
        assert_eq!(t.rumble_slot(0), Some(0));

        let mut pads = [pad(0), stick(0.8), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Opening and closing F10 (blocked == true) must not reset prev_axis
        // and create a synthetic rising edge for the stuck axis on slot 1.
        let mut pads = [pad(0), pad(0), None, None];
        assert_eq!(t.poll(&mut pads, false, true).switched_from, None);
        let mut pads = [pad(0), stick(0.8), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));
    }

    #[test]
    fn active_pad_wins_tie_when_two_slots_report_input_on_the_same_poll() {
        let mut t = Takeover::default();
        let mut pads = [pad(0), pad(0), None, None];
        t.poll(&mut pads, false, false);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Both slot 0 and slot 1 press on the same poll (e.g. a pad seen
        // through both XInput and HID): the active slot keeps ownership and
        // no rumble stop is emitted.
        let mut pads = [pad(0x4), pad(0x4), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));
    }

    #[test]
    fn a_late_copy_of_the_active_pads_press_does_not_switch() {
        let mut t = Takeover::default();
        t.poll(&mut [pad(0), pad(0), None, None], false, false);
        // The copy in slot 1 (a remapper's virtual pad) is one poll behind.
        for (own, copy) in [(0x4, 0), (0x4, 0x4), (0, 0x4), (0, 0)] {
            let res = t.poll(&mut [pad(own), pad(copy), None, None], false, false);
            assert_eq!(res.switched_from, None, "button {own:#x} {copy:#x}");
        }
        for (own, copy) in [(0.9, 0.0), (0.9, 0.9), (0.0, 0.9), (0.0, 0.0)] {
            let res = t.poll(&mut [stick(own), stick(copy), None, None], false, false);
            assert_eq!(res.switched_from, None, "stick {own} {copy}");
        }
        // Another button on the second pad is a press of its own.
        let res = t.poll(&mut [pad(0x4), pad(0x8), None, None], false, false);
        assert_eq!(res.switched_from, None, "both new: the active pad keeps it");
        t.poll(&mut [pad(0x4), pad(0), None, None], false, false);
        let res = t.poll(&mut [pad(0x4), pad(0x8), None, None], false, false);
        assert_eq!(res.switched_from, Some(0));
    }

    #[test]
    fn newly_connected_pad_with_off_center_stick_does_not_steal_focus() {
        let mut t = Takeover::default();
        let mut pads = [pad(0), None, None, None];
        t.poll(&mut pads, false, false);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Slot 1 connects with a stuck or off-center stick (> 0.5): its first
        // reading seeds baseline history without stealing focus from slot 0.
        let mut pads = [pad(0), stick(0.8), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));

        // A later deliberate button press on slot 1 still switches focus.
        let mut pads = [pad(0), pad(0x4), None, None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, Some(0));
        assert_eq!(t.rumble_slot(0), Some(1));
    }

    #[test]
    fn different_axis_can_switch_while_active_pad_holds_an_axis() {
        let mut t = Takeover::default();
        t.poll(&mut [pad(0), pad(0), None, None], false, false);

        let mut pads = [axes(0.8, 0.0, 0.0, 0.0), pad(0), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));

        let mut pads = [
            axes(0.8, 0.0, 0.0, 0.0),
            axes(0.0, 0.0, 0.0, 0.9),
            None,
            None,
        ];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.switched_from, Some(0));
        assert_eq!(t.rumble_slot(0), Some(1));
    }

    #[test]
    fn another_axis_on_a_stuck_pad_can_still_trigger_takeover() {
        let mut t = Takeover::default();
        let mut pads = [pad(0), axes(0.8, 0.0, 0.0, 0.0), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);
        assert_eq!(t.rumble_slot(0), Some(0));

        let mut pads = [pad(0), axes(0.8, 0.0, 0.0, 0.0), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);

        let mut pads = [pad(0), axes(0.8, 0.9, 0.0, 0.0), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, Some(0));
        assert_eq!(t.rumble_slot(0), Some(1));
    }

    #[test]
    fn opposite_direction_on_the_same_axis_can_switch() {
        let mut t = Takeover::default();
        t.poll(&mut [pad(0), pad(0), None, None], false, false);

        let mut pads = [axes(0.8, 0.0, 0.0, 0.0), pad(0), None, None];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, None);

        // A different physical pad moving the same stick in the opposite
        // direction is not a mirrored sample of the active pad.
        let mut pads = [
            axes(0.8, 0.0, 0.0, 0.0),
            axes(-0.9, 0.0, 0.0, 0.0),
            None,
            None,
        ];
        assert_eq!(t.poll(&mut pads, false, false).switched_from, Some(0));
        assert_eq!(t.rumble_slot(0), Some(1));
    }

    #[test]
    fn prompt_family_follows_only_the_active_pad() {
        let mut t = Takeover::default();
        let kinds = [
            Some(LastInput::Pad),
            Some(LastInput::PlayStationPad),
            None,
            None,
        ];

        let mut pads = [pad(0x4), axes(0.0, 0.0, 0.35, 0.0), None, None];
        let res = t.poll_with_inputs(&mut pads, false, false, kinds);
        assert_eq!(res.switched_from, None);
        assert_eq!(res.active_input, Some(LastInput::Pad));

        let mut pads = [pad(0x4), axes(0.0, 0.0, 0.35, 0.0), None, None];
        let res = t.poll_with_inputs(&mut pads, false, false, kinds);
        assert_eq!(res.switched_from, None);
        assert_eq!(res.active_input, Some(LastInput::Pad));

        let mut pads = [pad(0x4), axes(0.0, 0.0, 0.9, 0.0), None, None];
        let res = t.poll_with_inputs(&mut pads, false, false, kinds);
        assert_eq!(res.switched_from, Some(0));
        assert_eq!(res.active_input, Some(LastInput::PlayStationPad));
    }

    /// A worn stick of the pad in use must not take the prompts, and with
    /// them the mouse, from the player's keyboard at every poll.
    #[test]
    fn a_worn_stick_of_the_active_pad_is_no_input() {
        let mut t = Takeover::default();
        let kinds = [Some(LastInput::Pad), None, None, None];
        let mut input = |state, blocked| {
            t.poll_with_inputs(&mut [state, None, None, None], false, blocked, kinds).active_input
        };
        for poll in 0..100_u8 {
            let noise = f32::from(poll % 5) * 0.01 - 0.02;
            assert_eq!(input(axes(0.4 + noise, 0.0, 0.0, 0.0), false), None, "poll {poll}");
        }
        assert_eq!(input(axes(0.9, 0.0, 0.0, 0.0), false), Some(LastInput::Pad));
        assert_eq!(input(axes(0.4, 0.0, 0.0, 0.0), false), Some(LastInput::Pad), "the way back");
        assert_eq!(input(axes(0.4, 0.0, 0.0, 0.0), false), None);
        // The settings overlay hands over neutral states: they move no rest.
        assert_eq!(input(pad(0), true), None);
        assert_eq!(input(axes(0.4, 0.0, 0.0, 0.0), false), None, "after the overlay");
    }

    #[test]
    fn unplugging_active_pad_hands_off_once_without_disconnecting_device() {
        let mut t = Takeover::default();
        let mut pads = [pad(0), pad(0), pad(0), None];
        t.poll(&mut pads, false, false);
        // Active slot starts at 0; pressing on slot 1 switches active slot to 1 on logical device 0.
        let mut pads = [pad(0), pad(0x4), pad(0), None];
        t.poll(&mut pads, false, false);
        assert_eq!(t.rumble_slot(0), Some(1));

        // Slot 1 unplugs while slots 0 and 2 both press buttons on the same poll:
        // picks slot 0 once without double-switching to slot 2 or emitting switched_from.
        let mut pads = [pad(0x8), None, pad(0x10), None];
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.fallback, None);
        assert_eq!(res.switched_from, None);
        assert_eq!(pads, [pad(0x8), None, None, None]);
        assert_eq!(t.rumble_slot(0), Some(0));

        // Last pad unplugs: logical device disconnects.
        let mut pads = NONE;
        let res = t.poll(&mut pads, false, false);
        assert_eq!(res.fallback, None);
        assert_eq!(res.switched_from, None);
        assert_eq!(pads, NONE);
        assert_eq!(t.rumble_slot(0), None);
    }
}
