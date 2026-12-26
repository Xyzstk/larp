//! `gameinput.dll`: input devices from the host. Gamepads (host slots 0-3)
//! come from SDL3 when its DLL is there and starts (`sdl`: XInput's pads,
//! Switch Pro, 8BitDo, generic pads), else from XInput (`host`), while
//! DualShock 4 and DualSense stay on `playstation`'s direct HID reader in
//! vacant slots unless `LARP_DUALSENSE=0`;
//! while none is connected, the keyboard drives one
//! stand-in gamepad (`FALLBACK_BUTTONS`), and a pad that connects then goes
//! on the stand-in's device (`takeover`). The keyboard is a device of its own
//! too. A poll thread turns host state into readings (a new one per change)
//! and runs device callbacks on connect and disconnect. `LARP_INPUT_SCRIPT`
//! plays a script of presses on host slot 0 (`script`).
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

pub mod mouse;
#[cfg(windows)]
mod keyboard_state;
mod pedals;
pub(crate) mod actions;
mod gamehints;
mod connection;
mod drop_pause;
mod haptics;
mod taps;
mod pool;
mod takeover;
mod playstation;
mod ps5_trigger;
mod script;
mod sdl;
mod stats;

/// # Safety
/// `base` must be the mapped image identified by `hash`, before its threads start.
pub unsafe fn install_actions(hash: &str, base: usize) -> Result<(), String> {
    // SAFETY: startup supplies the mapped title image and its original hash.
    unsafe { actions::install(hash, base)?; }
    if mouse::direct_actions_active() {
        // SAFETY: the direct-action installer accepted the identified image before title startup.
        unsafe { connection::install(base)?; }
    }
    Ok(())
}

pub fn action_prompt_bindings() -> Vec<(u32, Vec<u32>)> { actions::prompt_bindings() }

pub(crate) fn map_mouse_input(vk: Option<u8>, wheel: i32, norm: [f32; 2]) {
    actions::map_mouse_input(vk, wheel, norm);
}

pub(crate) fn relative_look_counts(dx: f32, dy: f32) -> [f32; 2] {
    if mouse::direct_actions_active() { actions::camera_motion(dx, dy) } else { [dx, dy] }
}

pub fn keyboard_prompts_active() -> bool {
    mouse::direct_actions_active() && mouse::mnk_enabled()
        && action_keyboard_prompt_device(last_input())
}

fn action_keyboard_prompt_device(last: Option<LastInput>) -> bool {
    matches!(last, None | Some(LastInput::KeyboardMouse))
}

#[test]
fn action_prompt_device_follows_last_input_without_timing_out() {
    assert!(action_keyboard_prompt_device(None));
    assert!(action_keyboard_prompt_device(Some(LastInput::KeyboardMouse)));
    assert!(!action_keyboard_prompt_device(Some(LastInput::Pad)));
    assert!(!action_keyboard_prompt_device(Some(LastInput::PlayStationPad)));
    assert!(action_keyboard_prompt_device(Some(LastInput::KeyboardMouse)));
}
#[cfg(any(windows, test))]
mod touchpad;

/// Whether a PlayStation pad (DualSense, DualSense Edge, or DualShock 4) is connected over HID.
pub fn playstation_pad_present() -> bool {
    playstation::present()
}

/// Whether PlayStation capacitive touchpad world-map navigation should keep
/// the `mapmouse` camera hooks installed even under `LARP_CONTROLS=pad`.
pub(crate) fn playstation_touchpad_map_enabled() -> bool {
    playstation::touchpad_map_enabled()
}

/// Stops rumble and releases DualSense adaptive trigger resistance on all open
/// PlayStation pads before process exit (#875).
pub fn stop_playstation_rumble() -> bool {
    #[cfg(windows)]
    {
        playstation::stop_rumble()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether an XInput pad (an Xbox pad, or one a remapper shows as one) is in
/// any of the four slots right now. Asked once at start for the prompt style:
/// an empty slot can take up to ~67 ms to answer.
#[cfg(windows)]
pub fn xinput_pad_present() -> bool {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    (0..4u32).any(|slot| {
        let mut state = XINPUT_STATE::default();
        // SAFETY: room for the state.
        unsafe { XInputGetState(slot, &mut state) == 0 }
    })
}

#[cfg(not(windows))]
pub fn xinput_pad_present() -> bool {
    false
}

/// Installs the DualSense adaptive-trigger, R2 vehicle notch, PS5 rumble curve,
/// dynamic lightbar, and USB PadHaptics audio hooks, and registers a console
/// control handler so Ctrl+C / console close runs the orderly-shutdown hooks
/// and releases active triggers cleanly.
pub fn install_dualsense_triggers() {
    #[cfg(windows)]
    {
        playstation::install_hook();
        haptics::install();
        install_console_ctrl_handler();
    }
}

/// Updates the DualSense LED light bar colour live from the F10 menu
/// (`None` or `"dynamic"` returns control to the title's live light bar).
pub fn set_dualsense_lightbar(spec: Option<&str>) {
    playstation::set_live_lightbar(spec);
}

/// Toggles USB PadHaptics live from the F10 menu when the mixer hook is active.
/// Returns `false` if haptics was disabled at startup and requires a restart.
pub fn set_dualsense_haptics(mode: &str) -> bool {
    #[cfg(windows)]
    {
        haptics::set_live_mode(mode)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        false
    }
}

/// Whether the PadHaptics mixer hook is installed for live toggling.
pub fn dualsense_haptics_live() -> bool {
    #[cfg(windows)]
    {
        haptics::is_hooked()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Updates the USB PadHaptics actuator gain live in dB from the F10 menu.
pub fn set_dualsense_haptics_gain_db(db: f32) {
    haptics::set_gain_db(db);
}

/// Updates the DualSense adaptive trigger effect intensity live from the F10 menu
/// (`"strong"`, `"medium"`, `"weak"`, or `"off"`).
pub fn set_dualsense_trigger_intensity(spec: &str) {
    playstation::set_live_trigger_intensity(spec);
}

/// Releases the pads and gives the overlay a bounded time to finish on
/// orderly exit. The run guard can also call this while unwinding.
pub fn shutdown() {
    if std::thread::panicking() {
        return shutdown_on_crash();
    }
    release_pads();
    #[cfg(windows)]
    larp_gpu::overlay::shutdown();
}

/// Signals the overlay without waiting for rasterization on fatal paths.
pub(super) fn shutdown_on_crash() {
    #[cfg(windows)]
    larp_gpu::overlay::request_stop();
    release_pads();
}

/// Releases DualSense adaptive triggers, stops PlayStation and XInput
/// rumble motors, and stops USB PadHaptics streaming.
fn release_pads() {
    #[cfg(windows)]
    {
        haptics::stop();
        playstation::stop_rumble();
        host::stop_xinput_rumble();
    }
}

/// What a console control event does before Windows' default handler ends
/// the process: for Ctrl+C (0), Ctrl+Break (1) and closing the console
/// window (2) it runs `orderly` (the orderly-shutdown hooks, so a run the
/// player ended is not taken for a crash at the next start), then `release`
/// (the pads). Other events (log-off, shut-down) do neither. Runs on the
/// thread Windows makes for the event: a panic in either step is caught
/// here, so the other step still runs and nothing unwinds into Windows.
#[cfg(any(windows, test))]
fn on_console_ctrl(ctrl_type: u32, orderly: impl FnOnce(), release: impl FnOnce()) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    if ctrl_type > 2 {
        return;
    }
    if catch_unwind(AssertUnwindSafe(orderly)).is_err() {
        tracing::warn!(
            "console control: an orderly-shutdown step panicked; the pads are still released"
        );
    }
    if catch_unwind(AssertUnwindSafe(release)).is_err() {
        tracing::warn!("console control: releasing the pads panicked");
    }
}

#[cfg(test)]
mod console_ctrl_tests {
    use super::on_console_ctrl;
    use std::cell::{Cell, RefCell};

    #[test]
    fn ctrl_c_break_and_close_run_the_orderly_shutdown_then_release_the_pads() {
        // Win32 CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT.
        for ctrl_type in [0, 1, 2] {
            let order = RefCell::new(Vec::new());
            on_console_ctrl(
                ctrl_type,
                || order.borrow_mut().push("orderly"),
                || order.borrow_mut().push("release"),
            );
            assert_eq!(*order.borrow(), ["orderly", "release"], "event {ctrl_type}");
        }
        // Decoys: CTRL_LOGOFF_EVENT (5) and CTRL_SHUTDOWN_EVENT (6) run neither.
        for ctrl_type in [5, 6] {
            let (orderly, release) = (Cell::new(0), Cell::new(0));
            on_console_ctrl(
                ctrl_type,
                || orderly.set(orderly.get() + 1),
                || release.set(release.get() + 1),
            );
            assert_eq!((orderly.get(), release.get()), (0, 0), "event {ctrl_type}");
        }
    }

    #[test]
    fn a_panicking_shutdown_hook_still_releases_the_pads_and_does_not_unwind() {
        let released = Cell::new(false);
        on_console_ctrl(
            0,
            || panic!("a shutdown hook failed"),
            || released.set(true),
        );
        assert!(
            released.get(),
            "the pads are released after a hook panicked"
        );
    }
}

#[cfg(windows)]
fn install_console_ctrl_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> i32 {
        on_console_ctrl(
            ctrl_type,
            super::lifecycle::run_orderly_shutdown_hooks,
            shutdown,
        );
        0 // FALSE: Windows' default handler then ends the process.
    }
    INSTALLED.call_once(|| {
        // SAFETY: valid process-lifetime console control handler.
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    });
}

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 32;
const POLL: Duration = Duration::from_millis(8);

/// The keyboard's stand-in gamepad (virtual key, button); README lists it.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

impl PadState {
    /// Whether anything on the pad is pressed or held off its rest.
    fn pressed(&self) -> bool {
        self.buttons != 0 || self.axes().iter().any(|v| v.abs() > AXIS_OFF_REST)
    }

    /// Triggers and stick axes in one [`PadState`].
    const AXES: usize = 6;

    fn axes(&self) -> [f32; Self::AXES] {
        [self.left_trigger, self.right_trigger, self.left_x, self.left_y, self.right_x, self.right_y]
    }
}

/// The kind of device the player used last, for prompts that follow it
/// (`LARP_PROMPTS=auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastInput {
    /// A key, a mouse button or a mouse movement.
    KeyboardMouse,
    /// A host pad read through XInput or an unclassified SDL pad.
    Pad,
    /// A DualSense or DualShock 4 read over native HID or SDL.
    PlayStationPad,
    /// A Switch Pro or paired Joy-Con identified by SDL.
    NintendoPad,
}

/// [`LastInput`] as a number; 0 until anything is used.
static LAST_INPUT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl LastInput {
    const fn code(self) -> u8 {
        match self {
            Self::KeyboardMouse => 1,
            Self::Pad => 2,
            Self::PlayStationPad => 3,
            Self::NintendoPad => 4,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::KeyboardMouse),
            2 => Some(Self::Pad),
            3 => Some(Self::PlayStationPad),
            4 => Some(Self::NintendoPad),
            _ => None,
        }
    }
}

/// The device that last moved the camera or pressed something, as a number.
/// Unlike [`LAST_INPUT`], which button prompts follow, any mouse motion
/// counts: the camera turns with the least of it.
static CAMERA_INPUT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn note_input(input: LastInput) {
    LAST_INPUT.store(input.code(), Ordering::Relaxed);
    CAMERA_INPUT.store(input.code(), Ordering::Relaxed);
}

/// The mouse moved the camera, by however little: the prompts stay as they are.
#[cfg(windows)]
fn note_camera_motion() {
    CAMERA_INPUT.store(LastInput::KeyboardMouse.code(), Ordering::Relaxed);
}

/// The kind of device that controls the camera; `None` until any is used.
pub(crate) fn camera_input() -> Option<LastInput> {
    LastInput::from_code(CAMERA_INPUT.load(Ordering::Relaxed))
}

/// The kind of device the player used last; `None` until any is used.
pub fn last_input() -> Option<LastInput> {
    LastInput::from_code(LAST_INPUT.load(Ordering::Relaxed))
}

#[cfg(test)]
#[test]
fn each_last_device_kind_reads_back_and_nothing_used_reads_as_none() {
    for input in [LastInput::Pad, LastInput::KeyboardMouse, LastInput::PlayStationPad, LastInput::NintendoPad] {
        assert_eq!(LastInput::from_code(input.code()), Some(input));
    }
    assert_eq!(LastInput::from_code(0), None);
}

/// A pad of the host's (not the script, not the keyboard) has pressed
/// something since the start.
static HOST_PAD_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A trigger or stick axis past this may be in use ([`PadState::pressed`]).
const AXIS_OFF_REST: f32 = 0.25;
/// An axis past this is held there by a hand. Worn sticks rest short of it.
const AXIS_HELD: f32 = 0.5;
/// An axis between the two is in use while it moves. Its rest has this much
/// play either way and is pulled along past it, which is movement: noise back
/// and forth in twice this stops counting, and a slow push counts at each step.
const AXIS_MOVE: f32 = 0.05;

/// Per slot, the rest of each axis ([`AXIS_MOVE`]); `None` before the pad's
/// first reading.
#[derive(Default)]
struct PadRests([Option<[f32; PadState::AXES]>; PADS]);

impl PadRests {
    /// Whether a hand is on the pad, to be asked once per reading. A button
    /// down counts, and an axis that is held or moves; one that rests off
    /// centre does not, or a worn stick would keep the keyboard and mouse out
    /// for good. The first reading of a pad is its rest.
    fn in_hand(&mut self, slot: usize, pad: &PadState) -> bool {
        let axes = pad.axes();
        let rest = self.0[slot].get_or_insert(axes);
        let mut used = pad.buttons != 0;
        for (rest, axis) in rest.iter_mut().zip(axes) {
            let pulled = rest.clamp(axis - AXIS_MOVE, axis + AXIS_MOVE);
            let moved = pulled != *rest;
            *rest = pulled;
            used |= axis.abs() > AXIS_HELD || (moved && axis.abs() > AXIS_OFF_REST);
        }
        used
    }

    fn gone(&mut self, slot: usize) {
        self.0[slot] = None;
    }
}

struct PadActivity {
    /// Per slot, until when (µs) its pad keeps its priority.
    until: [AtomicU64; PADS],
    rests: Mutex<PadRests>,
}

impl PadActivity {
    const fn new() -> Self {
        Self { until: [const { AtomicU64::new(0) }; PADS], rests: Mutex::new(PadRests([None; PADS])) }
    }

    /// [`PadRests::in_hand`].
    fn in_hand(&self, slot: usize, pad: &PadState) -> bool {
        lock(&self.rests).in_hand(slot, pad)
    }

    /// Renews the slot's priority. True at the start of a physical input
    /// burst, once per slot until its priority expires.
    fn observe(&self, slot: usize, now: u64) -> bool {
        // A late sample must not shorten the slot's active window.
        let previous = self.until[slot].fetch_max(now.saturating_add(300_000), Ordering::Relaxed);
        previous <= now
    }

    fn gone(&self, slot: usize) {
        self.until[slot].store(0, Ordering::Relaxed);
        lock(&self.rests).gone(slot);
    }

    fn maps_keys(&self, mode: mouse::ControlsMode, ever_used: bool, now: u64) -> bool {
        match mode {
            mouse::ControlsMode::Auto => !self.until.iter().any(|until| now < until.load(Ordering::Relaxed)),
            mouse::ControlsMode::Mnk | mouse::ControlsMode::Direct => true,
            // Preserve the legacy keyboard stand-in in pad mode.
            mouse::ControlsMode::Pad => !ever_used,
        }
    }
}

static ACTIVITY: PadActivity = PadActivity::new();

/// A pad of the host (not the keyboard's stand-in) was used in the last 0.3 s.
pub(crate) fn host_pad_recent() -> bool {
    let now = now();
    ACTIVITY.until.iter().any(|until| now < until.load(Ordering::Relaxed))
}

/// Both native HID and packet-based backends reach this before any keyboard
/// mapping, once per reading. True while a hand is on the pad.
fn observe_host_pad(slot: usize, pad: &PadState) -> bool {
    if !ACTIVITY.in_hand(slot, pad) {
        return false;
    }
    if ACTIVITY.observe(slot, now()) {
        #[cfg(windows)]
        mouse::on_controller_gesture();
    }
    true
}

fn maps_keys() -> bool {
    ACTIVITY.maps_keys(mouse::controls_mode(), HOST_PAD_USED.load(Ordering::Relaxed), now())
}

#[cfg(test)]
#[test]
fn a_late_pad_sample_cannot_shorten_an_active_burst() {
    use mouse::ControlsMode::Auto;
    let activity = PadActivity::new();

    assert!(activity.observe(0, 200_000));
    assert!(!activity.observe(0, 100_000));
    assert!(!activity.maps_keys(Auto, true, 499_999));
    assert!(activity.maps_keys(Auto, true, 500_000));
    assert!(activity.observe(0, 500_000));
}

/// What [`PadActivity::in_hand`] says to `pad` in slot 0.
#[cfg(test)]
fn in_hand(activity: &PadActivity, pad: PadState) -> bool {
    activity.in_hand(0, &pad)
}

/// The stick of a worn pad, and its noise, for ten seconds of polls.
#[cfg(test)]
#[test]
fn a_stick_that_rests_off_centre_is_not_in_use() {
    use mouse::ControlsMode::Auto;
    let activity = PadActivity::new();
    let worn = PadState { left_x: -0.28, right_y: 0.44, left_trigger: 0.3, ..Default::default() };
    assert!(worn.pressed(), "by its position alone it is pressed for good");
    for poll in 0..1250_u16 {
        let noise = f32::from(poll % 5) * 0.01 - 0.02;
        let pad = PadState { left_x: worn.left_x + noise, right_y: worn.right_y - noise, ..worn };
        assert!(!in_hand(&activity, pad), "poll {poll}");
    }
    // Another axis moving below the limit does not make the worn one count.
    assert!(!in_hand(&activity, PadState { left_y: 0.2, ..worn }));
    // A hand moves the same stick, and it falls back to where it rests.
    assert!(in_hand(&activity, PadState { right_y: 0.9, ..worn }));
    assert!(in_hand(&activity, worn), "the way back is movement");
    assert!(activity.observe(0, 1_000_000));
    assert!(!activity.maps_keys(Auto, true, 1_000_001));
    assert!(!in_hand(&activity, worn));
    assert!(activity.maps_keys(Auto, true, 1_300_000), "the keyboard and mouse are back");
}

/// Noise wider than the play one way is taken for a move once, not at every poll.
#[cfg(test)]
#[test]
fn a_worn_stick_that_jitters_between_two_values_is_not_in_use() {
    for (low, high) in [(0.41, 0.47), (0.36, 0.45), (-0.47, -0.41)] {
        let activity = PadActivity::new();
        let used = (0..1250_u16)
            .filter(|poll| {
                let left_x = if poll % 2 == 0 { low } else { high };
                in_hand(&activity, PadState { left_x, ..Default::default() })
            })
            .count();
        assert!(used <= 1, "{low} to {high}: in use at {used} polls");
        // A hand is still noticed from there.
        assert!(in_hand(&activity, PadState { left_x: 0.8, ..Default::default() }));
    }
}

#[cfg(test)]
#[test]
fn a_deliberate_push_is_in_use_until_the_release() {
    let activity = PadActivity::new();
    let stick = |left_y: f32| PadState { left_y, ..Default::default() };
    assert!(!in_hand(&activity, stick(0.0)));
    // One percent of the way a poll: each step is less than the noise limit.
    let first = (1..=100_u8).find(|&step| in_hand(&activity, stick(f32::from(step) / 100.0)));
    let first = f32::from(first.expect("a slow push counts")) / 100.0;
    assert!(first <= AXIS_OFF_REST + 2.0 * AXIS_MOVE, "{first}");
    // Held still past half way it stays in use, either way.
    for value in [0.6, 1.0, -0.6, -1.0] {
        for _ in 0..200 {
            assert!(in_hand(&activity, stick(value)), "{value}");
        }
    }
    assert!(!in_hand(&activity, stick(0.0)), "let go");
    assert!(!in_hand(&activity, stick(0.02)));
}

#[cfg(test)]
#[test]
fn triggers_and_buttons_are_in_use_while_down() {
    let activity = PadActivity::new();
    let idle = PadState::default();
    assert!(!in_hand(&activity, idle));
    for down in [
        PadState { left_trigger: 1.0, ..idle },
        PadState { right_trigger: 0.55, ..idle },
        PadState { buttons: A, ..idle },
        // Beside a stick that rests off centre too.
        PadState { buttons: B, right_x: 0.3, ..idle },
    ] {
        for _ in 0..200 {
            assert!(in_hand(&activity, down), "{down:?}");
        }
        assert!(!in_hand(&activity, idle), "let go of {down:?}");
    }
    // A light pull counts as it is made.
    assert!(in_hand(&activity, PadState { right_trigger: 0.35, ..idle }));
}

/// A pad already in use at its first reading counts; one that only rests off
/// centre does not, also after another pad was in its slot.
#[cfg(test)]
#[test]
fn the_first_reading_of_a_pad_is_its_rest() {
    let activity = PadActivity::new();
    let worn = PadState { right_x: 0.4, ..Default::default() };
    assert!(!in_hand(&activity, worn));
    activity.gone(0);
    assert!(!in_hand(&activity, PadState { right_x: -0.4, ..worn }));
    activity.gone(0);
    assert!(in_hand(&activity, PadState { left_y: 1.0, ..worn }));
    assert!(!activity.in_hand(1, &worn), "each slot has its own");
}

#[cfg(test)]
#[test]
fn idle_or_disconnected_pads_hand_mapped_input_back_without_stealing_it_from_another_pad() {
    use mouse::ControlsMode::{Auto, Direct, Mnk, Pad};
    let activity = PadActivity::new();
    assert!(!activity.in_hand(0, &PadState { left_x: 0.1, ..Default::default() }));
    assert!(activity.maps_keys(Auto, false, 10));
    assert!(activity.observe(0, 100));
    assert!(!activity.maps_keys(Auto, true, 101));
    assert!(activity.maps_keys(Mnk, true, 101));
    assert!(activity.maps_keys(Direct, true, 101));
    // Polling a held, unchanged packet renews its priority.
    assert!(!activity.observe(0, 290_100));
    activity.observe(1, 300_000);
    activity.gone(0);
    assert!(!activity.maps_keys(Auto, true, 599_999));
    assert!(activity.maps_keys(Auto, true, 600_000));
    activity.observe(1, 610_000);
    activity.gone(1);
    assert!(activity.maps_keys(Auto, true, 610_001));
    assert!(!activity.maps_keys(Pad, true, 610_001));
}
/// Per host slot: the times the host's state for it changed (its packet
/// number), since the last report.
static HOST_PACKETS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];
/// Per host slot: by how much its packet number rose, since the last
/// report (above [`HOST_PACKETS`]: the host's state changed more than once
/// between two polls).
static HOST_PACKET_STEPS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];

/// What a read of a host slot with a pad feeds besides its state, for
/// either host source: the counts of its packet number ([`HOST_PACKETS`],
/// [`HOST_PACKET_STEPS`]), a debug line per press and release, and
/// [`HOST_PAD_USED`].
#[derive(Default)]
struct Packets {
    /// The packet number last seen per slot.
    packet: [Option<u32>; PADS],
    /// Per slot, what was down when last read: XInput's button bits, and
    /// above them the two triggers past half way.
    down: [u32; PADS],
    /// The controller family belonging to each slot's latest state snapshot.
    input: [Option<LastInput>; PADS],
}

impl Packets {
    /// A read of `slot`: its packet number (a count of the host state's
    /// changes), what is down (in [`Packets::down`]'s layout), its state.
    fn read(&mut self, slot: usize, packet: u32, down: u32, pad: &PadState) {
        self.read_as(slot, packet, down, pad, LastInput::Pad);
    }

    /// Keep SDL's controller family with the input snapshot that caused it.
    fn read_as(&mut self, slot: usize, packet: u32, down: u32, pad: &PadState, input: LastInput) {
        let steps = self.packet[slot].map_or(0, |before| packet.wrapping_sub(before));
        if self.packet[slot] != Some(packet) {
            self.packet[slot] = Some(packet);
            stats::host_packet(slot, steps);
        }
        self.input[slot] = Some(input);
        // A line per press and release, with the log's own time: beside
        // the kernel's time for the same event (`evtest` on the pad) it
        // gives the delay below this read.
        if down != self.down[slot] {
            tracing::debug!(
                "input edge: host slot {slot} buttons {:#06x} -> {:#06x}, triggers down (left, right) {:?} -> {:?}, \
                 packet number up {steps}",
                self.down[slot] & 0xffff,
                down & 0xffff,
                (self.down[slot] >> 16 & 1, self.down[slot] >> 17 & 1),
                (down >> 16 & 1, down >> 17 & 1),
            );
            self.down[slot] = down;
        }
        if observe_host_pad(slot, pad) && !HOST_PAD_USED.swap(true, Ordering::Relaxed) {
            tracing::debug!(slot, "input: first activity on a host pad");
        }
    }

    /// Controller family for the latest sample in a host slot.
    fn input_kind(&self, slot: usize) -> Option<LastInput> {
        self.input[slot]
    }

    /// The slot was found empty: the next pad there starts a count of its own.
    fn gone(&mut self, slot: usize) {
        self.input[slot] = None;
        if self.packet[slot].take().is_some() { ACTIVITY.gone(slot); }
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The host's input.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Controller family for the last reading of a host slot, when known.
    fn input_kind(&self, _slot: usize) -> Option<LastInput> { None }
    /// Steam Input families in the slots just read. XInput has no such metadata.
    fn steam_pads(&self) -> [Option<playstation::Sony>; PADS] {
        [None; PADS]
    }
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// What sets a pad's motor speeds on the host, by slot. Apart from the
    /// source: the host's call can block, and must not hold up the readings.
    fn rumbler(&self) -> Rumbler;
}

/// The speeds of a pad's motors. All still is the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Motors {
    /// The body's low frequency motor, left.
    low: u16,
    /// The body's high frequency motor, right.
    high: u16,
    /// The motors in the left and the right trigger, which SDL alone drives,
    /// on the pads that have them.
    triggers: (u16, u16),
}

impl Motors {
    /// From the title's four levels, 0 to 1: low, high, left trigger, right
    /// trigger.
    fn from_levels(levels: [f32; 4]) -> Motors {
        let [low, high, left, right] =
            levels.map(|level| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16);
        Motors { low, high, triggers: (left, right) }
    }
}

type Rumbler = Box<dyn FnMut(usize, Motors) + Send>;

fn fallback(keys: &[KeyState]) -> PadState {
    if mouse::mnk_enabled() {
        return mouse::mnk_pad(keys);
    }
    let on = |vk: u8| {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    PadState {
        buttons: FALLBACK_BUTTONS
            .iter()
            .filter(|(vk, _)| on(*vk) != 0.0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(b'Z'),
        right_trigger: on(b'C'),
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: on(b'L') - on(b'J'),
        right_y: on(b'I') - on(b'K'),
    }
}

/// A pad with the keyboard's stand-in state on top: its buttons added, and
/// a trigger or stick the keys drive taking the keys' value while held.
fn with_keys(pad: PadState, keys: &PadState) -> PadState {
    let or = |pad: f32, key: f32| if key != 0.0 { key } else { pad };
    PadState {
        buttons: pad.buttons | keys.buttons,
        left_trigger: or(pad.left_trigger, keys.left_trigger),
        right_trigger: or(pad.right_trigger, keys.right_trigger),
        left_x: or(pad.left_x, keys.left_x),
        left_y: or(pad.left_y, keys.left_y),
        right_x: or(pad.right_x, keys.right_x),
        right_y: or(pad.right_y, keys.right_y),
    }
}

fn with_puzzle_keys(pad: PadState, keys: &PadState, puzzle: bool) -> PadState {
    let mut result = with_keys(pad, keys);
    if puzzle {
        if pad.left_x.hypot(pad.left_y) > 0.25 { (result.left_x, result.left_y) = (pad.left_x, pad.left_y); }
        if pad.right_x.hypot(pad.right_y) > 0.25 { (result.right_x, result.right_y) = (pad.right_x, pad.right_y); }
    }
    result
}

fn apply_puzzle_sticks(pad: &mut PadState, stick: PadState, mode: mouse::PuzzleMode) {
    if mode != mouse::PuzzleMode::None {
        pad.left_x = stick.left_x;
        pad.left_y = stick.left_y;
        pad.right_x = stick.right_x;
        pad.right_y = stick.right_y;
    }
}

#[test]
fn puzzle_mouse_sticks_do_not_discard_physical_buttons_or_triggers() {
    let physical = PadState { buttons: A, right_trigger: 0.7, ..PadState::default() };
    let mut keys = PadState { left_x: 1.0, right_y: 1.0, ..PadState::default() };
    let stick = PadState { left_x: -0.5, left_y: 0.25, right_x: 0.5, right_y: 0.25, ..PadState::default() };
    apply_puzzle_sticks(&mut keys, stick, mouse::PuzzleMode::Both);
    let output = with_keys(physical, &keys);
    assert_eq!(output, PadState { buttons: A, right_trigger: 0.7, ..stick });
    apply_puzzle_sticks(&mut keys, PadState::default(), mouse::PuzzleMode::None);
    assert_eq!(keys, stick);
    assert_eq!(with_keys(physical, &PadState::default()), physical);
    let physical = PadState { right_x: -0.8, right_y: 0.4, ..physical };
    let output = with_puzzle_keys(physical, &keys, true);
    assert_eq!((output.right_x, output.right_y), (physical.right_x, physical.right_y));
    assert_eq!((output.left_x, output.left_y), (stick.left_x, stick.left_y));
    assert_eq!(with_puzzle_keys(physical, &keys, false), with_keys(physical, &keys));
}

#[test]
fn mapped_right_trigger_preserves_other_controller_inputs() {
    let physical = PadState {
        buttons: A | LEFT_SHOULDER,
        left_trigger: 0.7,
        right_trigger: 0.3,
        left_x: -0.4,
        left_y: 0.5,
        right_x: 0.6,
        right_y: -0.2,
    };
    let mapped = PadState { right_trigger: 1.0, ..PadState::default() };
    let combined = with_keys(physical, &mapped);
    assert_eq!(combined, PadState { right_trigger: 1.0, ..physical });
    assert_eq!(with_keys(physical, &PadState::default()), physical);
}

#[test]
fn mapped_controls_leave_unrelated_pad_inputs_and_release_back_to_physical_values() {
    let physical = PadState {
        buttons: A | B,
        left_trigger: 0.4,
        right_trigger: 0.6,
        left_x: -0.5,
        left_y: 0.7,
        right_x: 0.2,
        right_y: -0.3,
    };
    let mapped = PadState {
        buttons: X,
        right_trigger: 1.0,
        left_x: 1.0,
        ..PadState::default()
    };
    assert_eq!(with_keys(physical, &mapped), PadState {
        buttons: A | B | X,
        right_trigger: 1.0,
        left_x: 1.0,
        ..physical
    });
    assert_eq!(with_keys(physical, &PadState::default()), physical);
}

/// The performance panel's key, F9 (`larp_gpu::overlay::perf`): each
/// press shows the next size or hides the panel.
/// The title is not given the key.
fn perf_key(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const F9: u8 = 0x78;
    // (The panel also reads the key itself now and then, for when the title does not poll.)
    larp_gpu::overlay::perf::key(keys.iter().any(|k| k.virtual_key == F9));
    keys.retain(|k| k.virtual_key != F9);
    keys
}

/// The diagnostics keys: F7 (frame capture), F8 (pass recorder).
#[cfg(any(test, feature = "diagnostics"))]
const RECORD_KEYS: [u8; 2] = [0x76, 0x77];

/// The keys left once the diagnostics keys in use (`taken`, in the order
/// of [`RECORD_KEYS`]) are taken out.
#[cfg(any(test, feature = "diagnostics"))]
fn without_record_keys(mut keys: Vec<KeyState>, taken: [bool; 2]) -> Vec<KeyState> {
    keys.retain(|k| !RECORD_KEYS.iter().zip(taken).any(|(&key, taken)| taken && k.virtual_key == key));
    keys
}

/// Which diagnostics keys are in use, in the order of [`RECORD_KEYS`]:
/// F7 while frames are captured, F8 while the pass recorder is on.
#[cfg(any(test, feature = "diagnostics"))]
fn record_keys_taken() -> [bool; 2] {
    #[cfg(feature = "diagnostics")]
    let recorder = larp_gpu::passrec::on();
    #[cfg(not(feature = "diagnostics"))]
    let recorder = false;
    [larp_gpu::capture::on(), recorder]
}

/// Diagnostics: F7, while frames are captured (`LARP_CAPTURE`,
/// `larp_gpu::capture::on`), captures the next frame with its targets
/// (`larp_gpu::capture::key`); F8, while the pass recorder is on
/// (`larp_gpu::passrec`), starts or stops its continuous recording. The
/// title and the settings menu are not given a key taken here; a key not
/// in use stays theirs (F7 also switches the first-person view).
#[cfg(feature = "diagnostics")]
fn record_keys(keys: Vec<KeyState>) -> Vec<KeyState> {
    static HELD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let taken = record_keys_taken();
    for (i, key) in RECORD_KEYS.into_iter().enumerate() {
        if !taken[i] {
            continue;
        }
        let held = keys.iter().any(|k| k.virtual_key == key);
        if HELD[i].swap(held, Ordering::Relaxed) != held && held {
            if i == 0 {
                larp_gpu::capture::key();
            } else {
                larp_gpu::passrec::key();
            }
        }
    }
    without_record_keys(keys, taken)
}

/// Extracts the settings-menu action bitmask, digital gamepad button bitmask
/// (excluding analog stick/trigger axes), and raw keyboard virtual keys for
/// a single poll.
fn menu_poll_state(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> (u32, u32, Vec<u8>) {
    use crate::settings as menu;
    // Virtual keys: F10, F7, the arrows, Enter, Escape, Tab, Page Up, Page Down,
    // Q and E (the tabs of the new look), Space and F (back to the default:
    // the row, the tab).
    const KEYS: [(u8, u32); 15] = [
        (0x79, menu::TOGGLE),
        (0x76, menu::FIRST_PERSON),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x09, menu::NEXT_PAGE),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
        (0x51, menu::PREV_PAGE),
        (0x45, menu::NEXT_PAGE),
        (0x20, menu::RESET),
        (0x46, menu::RESET_ALL),
    ];
    const BUTTONS: [(u32, u32); 10] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (B, menu::BACK),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
        (X, menu::RESET),
        (Y, menu::RESET_ALL),
    ];
    let mut held = KEYS
        .iter()
        .filter(|(vk, _)| keys.iter().any(|k| k.virtual_key == *vk))
        .fold(0, |all, (_, action)| all | action);
    for pad in pads.iter().flatten() {
        // Controller toggle for the F10 settings menu (Issue #32):
        // View + Menu (Back+Start / Create+Options) or LB + RB + View.
        const CHORD_VIEW_MENU: u32 = VIEW | MENU;
        const CHORD_BUMPERS_VIEW: u32 = LEFT_SHOULDER | RIGHT_SHOULDER | VIEW;
        if (pad.buttons & CHORD_VIEW_MENU) == CHORD_VIEW_MENU
            || (pad.buttons & CHORD_BUMPERS_VIEW) == CHORD_BUMPERS_VIEW
        {
            held |= menu::TOGGLE;
        }
        held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
        // The left stick as a d-pad.
        for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
            if on {
                held |= action;
            }
        }
    }
    let raw_vks: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
    let pad_buttons = pads.iter().flatten().fold(0u32, |all, p| all | p.buttons);
    (held, pad_buttons, raw_vks)
}

/// The settings menu's share of a poll (`crate::settings`): the actions
/// held on the host's pads and keyboard. While the menu takes the input
/// the title gets pads at rest and no keys.
fn menu_input(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> bool {
    use crate::settings as menu;
    let (held, pad_buttons, raw_vks) = menu_poll_state(pads, keys);
    let pad_pressed = pads.iter().flatten().any(PadState::pressed);
    if pad_pressed || !keys.is_empty() {
        menu::from_pad(pad_pressed && keys.is_empty());
    }
    menu::input_with_state(held, pad_buttons, &raw_vks)
}

#[cfg(test)]
#[test]
fn menu_poll_state_boundary_between_analog_drift_and_digital_close_button() {
    use crate::settings as menu;
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(20);

    // Analog drift above the old 0.25 PadState::pressed() threshold (and up to
    // the 0.5 stick-to-direction boundary) must not hold title input after the
    // digital close button releases, while the held digital close button itself
    // remains swallowed until release (#1254).
    let drifting_close = PadState {
        buttons: B,
        left_x: 0.35,
        right_y: -0.35,
        left_trigger: 0.35,
        ..Default::default()
    };
    assert!(drifting_close.pressed());
    let pads_closing = [Some(drifting_close), None, None, None];
    let (held_close, btns_close, vks_close) = menu_poll_state(&pads_closing, &[]);
    assert_eq!(held_close, menu::BACK);
    assert_eq!(btns_close, B);
    let sw = menu::Swallow::start(held_close, btns_close, &vks_close, t0);
    // Digital close button still held: stays swallowed.
    assert!(sw.active(held_close, btns_close, &vks_close, t1));

    // Release B while keeping analog drift above 0.25: PadState::pressed() is
    // still true, but menu_poll_state emits no action or digital button, so
    // swallow ends immediately.
    let drifting_idle = PadState {
        buttons: 0,
        ..drifting_close
    };
    assert!(drifting_idle.pressed());
    let (held_drift, btns_drift, vks_drift) = menu_poll_state(&[Some(drifting_idle), None, None, None], &[]);
    assert_eq!((held_drift, btns_drift), (0, 0));
    assert!(!sw.active(held_drift, btns_drift, &vks_drift, t1));

    // Exact 0.5 boundary still emits no direction; above 0.5 maps to RIGHT
    // without setting pad_buttons, and does not keep a B-close swallow active.
    let at_half = PadState { left_x: 0.5, ..Default::default() };
    assert!(at_half.pressed());
    assert_eq!(menu_poll_state(&[Some(at_half), None, None, None], &[]).0, 0);

    let past_half = PadState { left_x: 0.55, ..Default::default() };
    let (held_past, btns_past, vks_past) = menu_poll_state(&[Some(past_half), None, None, None], &[]);
    assert_eq!((held_past, btns_past), (menu::RIGHT, 0));
    assert!(!sw.active(held_past, btns_past, &vks_past, t1));

    // The same stick direction on both sides of closing F10 must not extend
    // the block once the digital closer releases (#3646).
    let held_left = PadState { left_x: -0.55, ..Default::default() };
    let pads_left = [Some(held_left), None, None, None];
    let (left, buttons, keys) = menu_poll_state(&pads_left, &[]);
    assert_eq!((left, buttons), (menu::LEFT, 0));
    let closing = PadState { buttons: B, ..held_left };
    let (h, b, v) = menu_poll_state(&[Some(closing), None, None, None], &[]);
    let sw_deflected = menu::Swallow::start(h, b, &v, t0);
    assert!(sw_deflected.active(h, b, &v, t1));
    assert!(!sw_deflected.active(left, buttons, &keys, t1));

    // A real D-pad or keyboard Left still blocks until it releases, even
    // when the stick keeps producing that same menu action.
    let dpad = menu::Swallow::start(menu::LEFT, LEFT, &[], t0);
    assert!(dpad.active(left, LEFT, &[], t1));
    assert!(!dpad.active(left, 0, &[], t1));
    let arrow = menu::Swallow::start(menu::LEFT, 0, &[0x25], t0);
    assert!(arrow.active(left, 0, &[0x25], t1));
    assert!(!arrow.active(left, 0, &[], t1));

    // Controller close chord (View+Menu) with analog drift stays swallowed
    // across a slow (~1 s) hold while either chord button is held, then
    // releases despite ongoing drift (or at SWALLOW_MAX if held past the cap).
    let chord_close = PadState { buttons: VIEW | MENU, left_x: 0.35, ..Default::default() };
    let (ch, cb, cv) = menu_poll_state(&[Some(chord_close), None, None, None], &[]);
    assert_eq!((ch, cb), (menu::TOGGLE, VIEW | MENU));
    let sw_chord = menu::Swallow::start(ch, cb, &cv, t0);
    let at_1s = t0 + Duration::from_secs(1);
    assert!(sw_chord.active(ch, cb, &cv, at_1s));
    let view_only = PadState { buttons: VIEW, left_x: 0.35, ..Default::default() };
    let (vh, vb, vv) = menu_poll_state(&[Some(view_only), None, None, None], &[]);
    assert!(sw_chord.active(vh, vb, &vv, at_1s));
    let menu_only = PadState { buttons: MENU, left_x: 0.35, ..Default::default() };
    let (mh, mb, mv) = menu_poll_state(&[Some(menu_only), None, None, None], &[]);
    assert!(sw_chord.active(mh, mb, &mv, at_1s));
    assert!(!sw_chord.active(held_drift, btns_drift, &vks_drift, at_1s + Duration::from_millis(50)));
    assert!(!sw_chord.active(ch, cb, &cv, t0 + menu::SWALLOW_MAX));
}

#[cfg(test)]
#[test]
fn f7_switches_first_person_unless_frame_capture_is_on() {
    use crate::settings as menu;
    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let first_person = |keys: Vec<KeyState>| menu_poll_state(&[None; PADS], &keys).0 & menu::FIRST_PERSON;
    // No capture folder, recorder off: F7 and F8 are left alone, and F7
    // reaches the first-person switch.
    let kept = without_record_keys(vec![key(0x76), key(0x77), key(b'W')], [false, false]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x76, 0x77, b'W']);
    assert_eq!(first_person(kept), menu::FIRST_PERSON);
    // Capturing: F7 is the capture key's alone.
    let kept = without_record_keys(vec![key(0x76), key(0x77), key(b'W')], [true, false]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x77, b'W']);
    assert_eq!(first_person(kept), 0);
    // Recorder on: only F8 is taken.
    let kept = without_record_keys(vec![key(0x76), key(0x77)], [false, true]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x76]);
    // What record_keys takes: F7 only with a capture folder, so with
    // LARP_CAPTURE unset (as in CI) F7 reaches the first-person switch.
    let capturing = std::env::var_os("LARP_CAPTURE").is_some();
    assert_eq!(record_keys_taken()[0], capturing);
    if !capturing {
        assert_eq!(first_person(without_record_keys(vec![key(0x76)], record_keys_taken())), menu::FIRST_PERSON);
    }
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..4].copy_from_slice(b"larp");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency, plus trigger motors when DualSense
            // adaptive triggers are not explicitly disabled (allows late-connected
            // PlayStation pads to receive trigger rumble fallback too, and the
            // pads SDL knows trigger motors of). The stand-in's device has them
            // for the pad that takes it over.
            rumble_motors: if index <= FALLBACK {
                if playstation::hooks_enabled() { 0xF } else { 0x3 }
            } else {
                0
            },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct FishingReel {
    started: u64,
    until: u64,
    direction: f32,
    center: f32,
    last_wheel: Option<u64>,
    streak: u8,
    rapid_started: Option<u64>,
    rapid_angle: f32,
    rapid_direction: f32,
}

impl Default for FishingReel {
    fn default() -> Self {
        Self { started: 0, until: 0, direction: 1.0, center: -3.0 * std::f32::consts::FRAC_PI_4, last_wheel: None, streak: 0, rapid_started: None, rapid_angle: 0.0, rapid_direction: 1.0 }
    }
}

impl FishingReel {
    fn sway_angle(&self, now: u64) -> f32 {
        let phase = (now.saturating_sub(self.started) % 470_000) as f32 / 470_000.0;
        self.center + self.direction * 0.35 * (phase * std::f32::consts::TAU).sin()
    }

    fn update(&mut self, active: bool, wheel: i32, now: u64) -> Option<(f32, f32)> {
        if !active { *self = Self::default(); return None; }
        if self.rapid_started.is_some_and(|start| now.saturating_sub(start) >= 300_000) {
            self.center = self.rapid_angle + self.rapid_direction * std::f32::consts::TAU;
            self.started = now;
            self.rapid_started = None;
        }
        if wheel != 0 {
            if now >= self.until { *self = Self::default(); self.started = now; }
            let direction = if wheel < 0 { 1.0 } else { -1.0 };
            if self.direction != direction || self.last_wheel.is_none_or(|last| now.saturating_sub(last) > 600_000) { self.streak = 0; }
            self.direction = direction;
            self.last_wheel = Some(now);
            self.until = now.saturating_add(2_000_000);
            if self.rapid_started.is_none() {
                let notches = ((wheel.unsigned_abs().saturating_add(119) / 120).max(1)).min(3) as u8;
                self.streak = self.streak.saturating_add(notches);
                if self.streak >= 3 {
                    self.rapid_angle = self.sway_angle(now);
                    self.rapid_direction = direction;
                    self.rapid_started = Some(now);
                    self.streak = 0;
                }
            }
        }
        if now >= self.until { return None; }
        let angle = if let Some(start) = self.rapid_started {
            self.rapid_angle + self.rapid_direction * std::f32::consts::TAU * (now.saturating_sub(start) as f32 / 300_000.0)
        } else { self.sway_angle(now) };
        let (y, x) = angle.sin_cos();
        Some((x, y))
    }
}

#[cfg(test)]
mod fishing_reel_tests {
    use super::FishingReel;

    #[test]
    fn streak_resets_only_after_six_hundred_milliseconds() {
        let mut reel = FishingReel::default();
        reel.update(true, -120, 1_000_000);
        reel.update(true, -120, 1_600_000);
        assert_eq!(reel.streak, 2);
        assert!(reel.rapid_started.is_none());
        reel.update(true, -120, 2_200_001);
        assert_eq!(reel.streak, 1);
        assert!(reel.rapid_started.is_none());
        reel.update(true, -120, 2_300_000);
        reel.update(true, -120, 2_400_000);
        assert_eq!(reel.rapid_started, Some(2_400_000));
    }

    #[test]
    fn third_notch_completes_one_rotation_in_three_hundred_milliseconds() {
        let mut reel = FishingReel::default();
        reel.update(true, -120, 1_000_000);
        reel.update(true, -120, 1_100_000);
        let start = reel.update(true, -120, 1_200_000).unwrap();
        assert_eq!(reel.rapid_started, Some(1_200_000));
        let midpoint = reel.update(true, 0, 1_350_000).unwrap();
        assert!((start.0 + midpoint.0).abs() < 0.0001 && (start.1 + midpoint.1).abs() < 0.0001);
        let almost = reel.update(true, 0, 1_499_999).unwrap();
        assert!(reel.rapid_started.is_some());
        let end = reel.update(true, 0, 1_500_000).unwrap();
        assert!(reel.rapid_started.is_none());
        assert!((start.0 - end.0).abs() < 0.0001 && (start.1 - end.1).abs() < 0.0001);
        assert!((almost.0 - end.0).abs() < 0.0001 && (almost.1 - end.1).abs() < 0.0001);
    }

    #[test]
    fn scroll_refreshes_the_two_second_expiry_without_extending_it() {
        let mut reel = FishingReel::default();
        reel.update(true, -120, 1_000_000);
        assert_eq!(reel.until, 3_000_000);
        reel.update(true, -120, 2_000_000);
        assert_eq!(reel.until, 4_000_000);
        assert!(reel.update(true, 0, 3_999_999).is_some());
        assert_eq!(reel.update(true, 0, 4_000_000), None);
    }

    #[test]
    fn leaving_fishing_clears_the_reel_state() {
        let mut reel = FishingReel::default();
        reel.update(true, -120, 1_000_000);
        reel.update(true, -120, 1_100_000);
        reel.update(true, -120, 1_200_000);
        assert!(reel.rapid_started.is_some());
        assert_eq!(reel.update(false, 0, 1_250_000), None);
        assert!(reel.rapid_started.is_none());
        assert_eq!(reel.streak, 0);
        assert_eq!(reel.until, 0);
        assert_eq!(reel.update(true, 0, 1_300_000), None);
    }
}

struct State {
    mapped: bool,
    drop_pause: drop_pause::DropPause,
    takeover: takeover::Takeover,
    taps: [taps::Taps; FALLBACK + 1],
    puzzle: mouse::PuzzleStick,
    fishing_reel: FishingReel,
    game_hints: gamehints::GameHints,
    slots: [Slot; DEVICES],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// Sets motor speeds on the host; taken by the rumble thread alone.
    rumbler: Mutex<Rumbler>,
    /// The motor speeds the title asked for last on each pad and the rumble
    /// thread has not set yet. A lock is held for the copy alone, and may be
    /// taken under `state`'s.
    rumble: [Mutex<Option<Motors>>; PADS],
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            rumbler: Mutex::new(source.rumbler()),
            rumble: [const { Mutex::new(None) }; PADS],
            source: Mutex::new(source),
            state: Mutex::new(State {
                mapped: true,
                drop_pause: Default::default(),
                takeover: Default::default(),
                taps: Default::default(),
                puzzle: Default::default(),
                fishing_reel: Default::default(),
                game_hints: Default::default(),
                slots: Default::default(),
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source);
        larp_gpu::on_every_report(stats::report);
        larp_gpu::queue::on_present(stats::presented);
        hub.poll();
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: poll");
            super::placement::title_thread();
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: rumble");
            loop {
                std::thread::sleep(POLL);
                hub.rumble();
            }
        });
        hub
    }

    /// Sets on the host the motor speeds the title asked for since the last
    /// time, the newest per pad.
    fn rumble(&self) {
        for (slot, wanted) in self.rumble.iter().enumerate() {
            let wanted = lock(wanted).take();
            if let Some(motors) = wanted {
                (lock(&self.rumbler))(slot, motors);
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        stats::poll_begins();
        let (pads, pad_inputs, keys) = {
            let asked = Instant::now();
            let mut source = lock(&self.source);
            let wait = asked.elapsed();
            let mut pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let pad_inputs = std::array::from_fn(|slot| source.input_kind(slot));
            // `LARP_TRAINER=1`: publish host pad buttons to Z-ROX's shared page and hold menu buttons while open.
            let all_buttons = pads.iter().flatten().fold(0u32, |b, p| b | p.buttons);
            let held_by_trainer = menu_share::exchange(all_buttons);
            if held_by_trainer != 0 {
                for pad in pads.iter_mut().flatten() {
                    pad.buttons &= !held_by_trainer;
                }
            }
            let typed = Instant::now();
            let keys = source.keys();
            stats::poll_host(wait, typed.elapsed());
            (pads, pad_inputs, keys)
        };
        #[cfg(feature = "diagnostics")]
        let keys = record_keys(keys);
        let keys = perf_key(keys);
        // Neutralise mapped mouse buttons as well as host keys/pads while
        // the settings overlay or pipeline prewarm owns input.
        let blocked = menu_input(&pads, &keys) || larp_gpu::pipeline::holding_input();
        let events = {
            let mut state = self.state();
            let (events, switched_from) =
                state.poll_with_inputs(&self.devices, pads, pad_inputs, keys, blocked);
            // Write the stop-rumble while still holding `state` so a concurrent
            // `set_rumble` cannot race and overwrite it on `old_slot`.
            if let Some(old_slot) = switched_from {
                *lock(&self.rumble[old_slot]) = Some(Motors::default());
            }
            events
        };
        stats::polled();
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    #[cfg(test)]
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        blocked: bool,
    ) -> (Vec<Event>, Option<usize>) {
        self.poll_with_inputs(devices, pads, [Some(LastInput::Pad); PADS], keys, blocked)
    }

    fn poll_with_inputs(
        &mut self,
        devices: &[Device; DEVICES],
        mut pads: [Option<PadState>; PADS],
        pad_inputs: [Option<LastInput>; PADS],
        mut keys: Vec<KeyState>,
        blocked: bool,
    ) -> (Vec<Event>, Option<usize>) {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        #[cfg(windows)]
        mouse::retake_after_release();
        if blocked {
            pads = pads.map(|p| p.map(|_| PadState::default()));
            keys.clear();
        }
        let any_pad = pads.iter().any(Option::is_some);
        // Publish the selected pad before drop-pause and maps_keys consult last_input.
        // Keyboard is applied afterward so it wins if both sources report input.
        let takeover = self.takeover.poll_with_inputs(
            &mut pads,
            self.slots[FALLBACK].connected,
            blocked,
            pad_inputs,
        );
        if let Some(input) = takeover.active_input {
            note_input(input);
            mouse::note_pad_activity();
        }
        if !keys.is_empty() {
            mouse::note_kbm_activity();
            note_input(LastInput::KeyboardMouse);
        }
        // While the pad in use is gone, no stand-in: the title shows its own
        // "controller disconnected" screen.
        let held_back = self.drop_pause.poll(drop_pause::Seen {
            any_pad,
            last: last_input(),
            blocked,
        });
        let mapped = !blocked && maps_keys();
        if std::mem::replace(&mut self.mapped, mapped) != mapped {
            // Relative mouse packets received during the other device's turn
            // must not all become one turn of the camera on hand-off.
            mouse::discard_motion();
        }
        let direct = mouse::direct_actions_active();
        if direct { actions::publish(&keys, mapped && mouse::mnk_enabled()); }
        let typed = if mapped && direct {
            let buttons = mouse::action_buttons();
            let enabled = mouse::mnk_enabled();
            let seat = if enabled { crate::vehicle::seat() } else { crate::vehicle::Seat::None };
            let audio = enabled && actions::vehicle_audio_active();
            let puzzle = if enabled && mouse::mouse_captured() { actions::puzzle_mode() } else { mouse::PuzzleMode::None };
            let wheel_active = enabled && puzzle == mouse::PuzzleMode::None && !audio && (crate::mousehook::refresh_hud_state_cache().0 || actions::wheel_opening(&keys, buttons, enabled));
            let radar = enabled && actions::radar_active() && mouse::mouse_captured();
            let fishing = enabled && actions::fishing_active() && mouse::mouse_captured() && !wheel_active && !radar;
            let motion = mouse::wheel_pad_motion(wheel_active || radar || fishing || audio);
            let mut pad = actions::direct_pad(&keys, buttons, seat, enabled, wheel_active, motion);
            if let Some((x, y)) = self.fishing_reel.update(fishing, motion.2, now) {
                pad.right_x = x;
                pad.right_y = -y;
            }
            let stick = mouse::puzzle_pad(&mut self.puzzle, puzzle);
            apply_puzzle_sticks(&mut pad, stick, puzzle);
            let twin_shooter = enabled && mouse::mouse_captured() && actions::twin_shooter_active();
            let new_game_drag = enabled && mouse::mouse_captured() && actions::new_video_game_active()
                && buttons & (if twin_shooter { mouse::MB_RIGHT } else { mouse::MB_LEFT }) != 0;
            if !audio && !wheel_active && !radar && !new_game_drag && seat != crate::vehicle::Seat::AircraftPilot && mouse::mouse_captured() && !crate::mapmouse::is_map_active()
                && actions::fire(&keys, buttons, enabled) { pad.right_trigger = 1.0; }
            if new_game_drag {
                if !twin_shooter { pad.right_trigger = 0.0; }
                (pad.right_x, pad.right_y) = actions::new_video_game_stick();
            }
            if twin_shooter {
                pad.left_trigger = 0.0;
                pad.right_trigger = f32::from(buttons & mouse::MB_LEFT != 0);
            }
            if enabled && mouse::mouse_captured() && actions::mosquito_active() { actions::mosquito_pad(&mut pad, &keys, now); }
            if enabled && mouse::mouse_captured() && actions::drone_active() { actions::drone_pad(&mut pad, &keys); }
            if enabled && (actions::video_game_active() || actions::new_video_game_active()) && !actions::video_game_menu_active() && mouse::bound_vk_held(&keys, buttons, b'B') { pad.buttons |= VIEW; }
            if enabled && (actions::third_video_game_active() || actions::video_game_active()) {
                pad.left_x = f32::from(mouse::bound_vk_held(&keys, buttons, b'D')) - f32::from(mouse::bound_vk_held(&keys, buttons, b'A'));
                pad.left_y = f32::from(mouse::bound_vk_held(&keys, buttons, b'W')) - f32::from(mouse::bound_vk_held(&keys, buttons, b'S'));
            }
            if enabled && actions::video_game_menu_active() && mouse::bound_vk_held(&keys, buttons, b'B') { pad.buttons |= B; }
            if enabled && actions::video_game_menu_active() && mouse::bound_vk_held(&keys, buttons, b'F') { pad.buttons |= A; }
            if enabled && actions::video_game_menu_active() {
                if mouse::bound_vk_held(&keys, buttons, b'A') { pad.buttons |= LEFT; }
                if mouse::bound_vk_held(&keys, buttons, b'D') { pad.buttons |= RIGHT; }
            }
            if enabled && actions::third_video_game_active() && mouse::bound_vk_held(&keys, buttons, b'B') { pad.buttons |= if actions::third_video_game_menu_active() { B } else { VIEW }; }
            if enabled && actions::third_video_game_active() && actions::third_video_game_menu_active() && mouse::bound_vk_held(&keys, buttons, b'F') { pad.buttons |= A; }
            if enabled && actions::trunk_cancel_blocked() && mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons &= !B; }
            if enabled && actions::shop_unload_active() {
                if mouse::bound_vk_held(&keys, buttons, b'F') { pad.buttons &= !Y; }
                if mouse::bound_vk_held(&keys, buttons, b'E') { pad.buttons = (pad.buttons & !RIGHT_SHOULDER) | Y; }
            }
            if enabled && actions::serve_active() && mouse::bound_vk_held(&keys, buttons, b'E') { pad.buttons |= B; }
            if enabled && actions::context_r_active() {
                if mouse::bound_vk_held(&keys, buttons, 0x1b) { pad.buttons &= !B; }
                if mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= B; }
            }
            if enabled && actions::menu_qef_active() {
                if mouse::bound_vk_held(&keys, buttons, b'Q') { pad.buttons = (pad.buttons & !LEFT_SHOULDER) | LEFT; }
                if mouse::bound_vk_held(&keys, buttons, b'E') { pad.buttons = (pad.buttons & !RIGHT_SHOULDER) | RIGHT; }
                if mouse::bound_vk_held(&keys, buttons, b'F') { pad.buttons |= A; }
            }
            if enabled && actions::phone_qe_active() {
                if mouse::bound_vk_held(&keys, buttons, b'Q') { pad.buttons = (pad.buttons & !LEFT_SHOULDER) | LEFT; }
                if mouse::bound_vk_held(&keys, buttons, b'E') { pad.buttons = (pad.buttons & !RIGHT_SHOULDER) | RIGHT; }
            }
            if enabled && actions::phone_amount_active() {
                if mouse::bound_vk_held(&keys, buttons, 0x25) { pad.buttons |= LEFT; }
                if mouse::bound_vk_held(&keys, buttons, 0x27) { pad.buttons |= RIGHT; }
            }
            if enabled && actions::ai_scan_active() && mouse::bound_vk_held(&keys, buttons, 0x09) {
                pad.buttons = (pad.buttons & !LEFT_SHOULDER) | RIGHT_STICK;
            }
            if enabled && actions::fourth_video_game_active() && mouse::bound_vk_held(&keys, buttons, b'B') { pad.buttons |= B; }
            if enabled && actions::fourth_video_game_active() && mouse::bound_vk_held(&keys, buttons, 0x20) { pad.buttons |= A; }
            if enabled && actions::arcade_selection_active() {
                if mouse::bound_vk_held(&keys, buttons, 0x0d) { pad.buttons &= !A; }
                if mouse::bound_vk_held(&keys, buttons, 0x1b) { pad.buttons &= !B; }
                if mouse::bound_vk_held(&keys, buttons, 0x20) { pad.buttons |= A; }
                if mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons = (pad.buttons & !X) | B; }
            }
            if enabled && actions::menu_scroll_active() && mouse::bound_vk_held(&keys, buttons, 0x1b) { pad.buttons &= !B; }
            if enabled && mouse::mouse_captured() && actions::focus_held() { pad.left_trigger = 1.0; }
            if enabled && mouse::mouse_captured() && actions::wardrobe_active() && !actions::shop_return_context_active() && mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= B; }
            if enabled && mouse::mouse_captured() && actions::television_active() && mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= X; }
            if enabled && mouse::mouse_captured() && actions::gym_workout_active() && mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= B; }
            if enabled && mouse::mouse_captured() && actions::bomb_placement_active() && mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= B; }
            if enabled && mouse::mouse_captured() && actions::nightclub_active() && buttons & mouse::MB_RIGHT != 0 {
                if mouse::bound_vk_held(&keys, buttons, b'R') { pad.buttons |= B; }
                if buttons & mouse::MB_LEFT != 0 { pad.buttons |= A; }
            }
            if enabled && crate::mapmouse::is_map_active() {
                let held = |key| mouse::bound_vk_held(&keys, buttons, key);
                if held(b'W') || held(b'S') { pad.left_y = 0.0; }
                if held(b'A') || held(b'D') { pad.left_x = 0.0; }
                if held(b'W') { pad.buttons |= UP; }
                if held(b'S') { pad.buttons |= DOWN; }
                if held(b'A') { pad.buttons |= LEFT; }
                if held(b'D') { pad.buttons |= RIGHT; }
            }
            if enabled && actions::list_confirm_blocked() && mouse::bound_vk_held(&keys, buttons, 0x20) { pad.buttons &= !A; }
            pad
        } else {
            mouse::puzzle_pad(&mut self.puzzle, mouse::PuzzleMode::None);
            self.fishing_reel.update(false, 0, now);
            if mapped { fallback(&keys) } else { PadState::default() }
        };
        let (hint, aim) = if !(mapped && direct && mouse::mnk_enabled()) {
            (None, None)
        } else if actions::safe_entry_active() {
            (Some(gamehints::Keys::Dial), None)
        } else if actions::fourth_video_game_active() {
            (Some(gamehints::Keys::ArcadeExit), None)
        } else if actions::new_video_game_active() {
            let aim = (!actions::new_video_game_menu_active()).then(actions::new_video_game_aim);
            (Some(gamehints::Keys::Arcade), aim)
        } else if actions::third_video_game_active() || actions::video_game_active() {
            (Some(gamehints::Keys::Arcade), None)
        } else {
            (None, None)
        };
        self.game_hints.update(hint, aim);
        let capture = mapped && mouse::mouse_captured();
        let puzzle_active = capture && direct && (actions::puzzle_mode() != mouse::PuzzleMode::None || actions::pool_placing() || actions::fishing_active());
        let gym_active = capture && direct && actions::gym_active(now);
        // Route all connected host pads through one stable logical device so
        // the single-player title responds to whichever pad the player uses
        // without disconnecting when another pad comes or goes.
        let fallback = takeover.fallback.or_else(|| (!any_pad && !held_back).then(PadState::default));
        for (slot, pad) in pads.into_iter().chain([fallback]).enumerate() {
            // The keyboard also presses every connected pad: hosts list
            // pads that press nothing (a keyboard's analog-joystick
            // interface, a virtual copy of a pad), and with one listed the
            // stand-in is gone, so a title waiting on "its" pad (at its
            // start screen) never heard the keyboard.
            let mut keys = self.taps[slot].poll(typed, capture && pad.is_some(), now);
            if gym_active && pad.is_some() { self.taps[slot].preserve_analog_triggers(typed, &mut keys); }
            let pad = pad.map(|p| {
                let mut result = with_puzzle_keys(p, &keys, puzzle_active);
                if gym_active {
                    result.left_trigger = result.left_trigger.max(p.left_trigger);
                    result.right_trigger = result.right_trigger.max(p.right_trigger);
                }
                result
            });
            self.update(devices, slot, pad.map(Value::Pad), now, &mut events);
        }
        self.update(devices, KEYBOARD, Some(Value::Keys(if direct { Vec::new() } else { keys })), now, &mut events);
        (events, takeover.switched_from)
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if let Value::Pad(pad) = &value {
                stats::changed(index, slot.sequence, now, pad);
            }
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::debug!(device = index, connected = !was, "input device: connection changed");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    extern "system" fn ignore(_: u64, _: *mut c_void, _: *const Device, _: u64, _: u32, _: u32) {}

    /// A hub's state with the title registered for gamepad connections.
    fn state() -> State {
        State {
            mapped: true,
            drop_pause: Default::default(),
            takeover: Default::default(),
            taps: Default::default(),
            puzzle: Default::default(),
            fishing_reel: Default::default(),
            game_hints: Default::default(),
            slots: Default::default(),
            callbacks: vec![Registration {
                token: 1,
                device: 0,
                kind: GAMEPAD_KIND,
                status: STATUS_CONNECTED,
                context: 0,
                callback: ignore,
            }],
            pending: Vec::new(),
            running: Vec::new(),
        }
    }

    /// What the title is told in one poll: (device, connected) per callback.
    fn told(
        state: &mut State,
        devices: &[Device; DEVICES],
        pads: [Option<PadState>; PADS],
    ) -> Vec<(usize, bool)> {
        let (events, _) = state.poll(devices, pads, Vec::new(), false);
        events
            .iter()
            .map(|e| (e.device, e.current & STATUS_CONNECTED != 0))
            .collect()
    }

    #[test]
    fn a_pad_connecting_beside_the_stand_in_leaves_the_titles_gamepad_connected() {
        let _guard = mouse::test_lock();
        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        let pad = Some(PadState::default());
        let mut s = state();
        assert_eq!(told(&mut s, &devices, [None; PADS]), [(FALLBACK, true)]);
        // The title is told of no change: the device it took as its gamepad
        // stays, and no "controller disconnected" screen comes up.
        assert_eq!(told(&mut s, &devices, [None, pad, None, None]), []);
        assert_eq!(told(&mut s, &devices, [None, pad, None, None]), []);
        // A second pad shares the same logical device so the single-player
        // title responds to whichever pad the player presses.
        assert_eq!(told(&mut s, &devices, [None, pad, pad, None]), []);
        // A pad there from the start is a device of its own, and the stand-in
        // never connects.
        let mut s = state();
        assert_eq!(told(&mut s, &devices, [pad, None, None, None]), [(0, true)]);
    }
}

/// The host's input: pads from SDL when it starts, else from XInput, wrapped
/// with PlayStation HID fallback unless `LARP_DUALSENSE=0`; the keyboard
/// either way.
fn host() -> Box<dyn Source> {
    let inner: Box<dyn Source> = match sdl::start() {
        Ok(sdl) => sdl,
        Err(why) => {
            let hid = playstation::mode() != playstation::Mode::Off;
            tracing::warn!("{}", no_sdl_note(hid, &why));
            Box::new(host::Host::default())
        }
    };
    Box::new(PlayStationSource::new(inner))
}

/// Native PlayStation HID pad IDs currently assigned to each slot.
static PS_SLOT_IDS: [AtomicU64; PADS] = [const { AtomicU64::new(u64::MAX) }; PADS];

/// [`ps_route`], and a slot that changed hands starts with no activity.
fn ps_slot(slot: usize, id: u64, ps_rumble: fn(u64, u16, u16)) {
    if ps_route(slot, id, ps_rumble) {
        ACTIVITY.gone(slot);
    }
}

/// Routes `slot` to HID pad `id` (`u64::MAX`: to none) and stops the motors
/// of the HID pad that leaves it, which the title's rumble for the slot no
/// longer reaches. Whether the slot changed hands.
fn ps_route(slot: usize, id: u64, ps_rumble: fn(u64, u16, u16)) -> bool {
    let old = PS_SLOT_IDS[slot].swap(id, Ordering::Relaxed);
    if old != id && old != u64::MAX {
        ps_rumble(old, 0, 0);
    }
    old != id
}

struct PlayStationSource {
    inner: Box<dyn Source>,
    inner_pads: [Option<PadState>; PADS],
    ps_cache: Vec<(u64, PadState)>,
    /// Sets a HID pad's motor speeds ([`playstation::rumble`]): here, to stop
    /// the pad that leaves a slot.
    ps_rumble: fn(u64, u16, u16),
}

impl PlayStationSource {
    fn new(inner: Box<dyn Source>) -> Self {
        Self {
            inner,
            inner_pads: [None; PADS],
            ps_cache: Vec::new(),
            ps_rumble: playstation::rumble,
        }
    }

    #[cfg(test)]
    fn pad_with(
        &mut self,
        slot: usize,
        mode: playstation::Mode,
        read_ps: impl FnOnce(&mut Vec<(u64, PadState)>),
        on_ps: impl FnMut(usize, &PadState),
    ) -> Option<PadState> {
        self.poll_with(slot, mode, |out, _| read_ps(out), on_ps)
    }

    fn poll_with(
        &mut self,
        slot: usize,
        mode: playstation::Mode,
        read_ps: impl FnOnce(&mut Vec<(u64, PadState)>, [Option<playstation::Sony>; PADS]),
        mut on_ps: impl FnMut(usize, &PadState),
    ) -> Option<PadState> {
        let ps_rumble = self.ps_rumble;
        if slot == 0 {
            let inner = &mut self.inner;
            self.inner_pads = playstation::read_xinput_slots(
                |i| inner.pad(i),
                // Called for every slot an inner pad reads, every poll. Only a
                // takeover (the slot leaving a HID pad) releases anything: the
                // HID pad's routing and motors go, and so does its activity
                // window unless the inner pad's own sample is pressed. An inner
                // pad that already held the slot keeps its window.
                |i, inner_pad| {
                    if ps_route(i, u64::MAX, ps_rumble) && !inner_pad.pressed() {
                        ACTIVITY.gone(i);
                    }
                },
            );
            if mode == playstation::Mode::Off {
                self.ps_cache.clear();
            } else {
                let steam = if mode == playstation::Mode::Auto {
                    inner.steam_pads()
                } else {
                    [None; PADS]
                };
                read_ps(&mut self.ps_cache, steam);
            }
        }
        // Inner pads (XInput or SDL) claim their slots first; any vacant slot
        // is filled by PlayStation HID in slot order 0..PADS.
        if let Some(pad) = self.inner_pads[slot] {
            return Some(pad);
        }
        if let Some((ps_id, ps_pad)) = playstation::hid_for_slot(slot, &self.ps_cache, |i| {
            PS_SLOT_IDS[i].load(Ordering::Relaxed)
        }) {
            ps_slot(slot, ps_id, ps_rumble);
            on_ps(slot, &ps_pad);
            return Some(ps_pad);
        }
        ps_slot(slot, u64::MAX, ps_rumble);
        None
    }

    fn rumbler_with(
        &self,
        mut on_ps_rumble: impl FnMut(u64, u16, u16) + Send + 'static,
    ) -> Rumbler {
        let mut inner_rumble = self.inner.rumbler();
        Box::new(move |slot, motors| {
            let ps_id = PS_SLOT_IDS[slot].load(Ordering::Relaxed);
            if ps_id != u64::MAX {
                // Its triggers have the title's levels already
                // ([`playstation::set_levels`]).
                on_ps_rumble(ps_id, motors.low, motors.high);
                // A title rumble update can race a slot takeover after the first load.
                // Re-stop the old owner if that update landed after the takeover stop.
                if PS_SLOT_IDS[slot].load(Ordering::Relaxed) != ps_id {
                    on_ps_rumble(ps_id, 0, 0);
                }
                return;
            }
            inner_rumble(slot, motors);
        })
    }
}

impl Source for PlayStationSource {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        self.poll_with(
            slot,
            playstation::mode(),
            playstation::pads_into,
            |slot, ps_pad| {
                observe_host_pad(slot, ps_pad);
            },
        )
    }

    fn input_kind(&self, slot: usize) -> Option<LastInput> {
        if PS_SLOT_IDS[slot].load(Ordering::Relaxed) != u64::MAX {
            Some(LastInput::PlayStationPad)
        } else {
            self.inner.input_kind(slot)
        }
    }

    fn keys(&mut self) -> Vec<KeyState> {
        self.inner.keys()
    }

    fn rumbler(&self) -> Rumbler {
        self.rumbler_with(playstation::rumble)
    }
}

/// The log line when SDL does not start, saying which pads larp's own backend
/// reads: XInput's, and DualShock 4 / DualSense over HID when `hid`.
fn no_sdl_note(hid: bool, why: &str) -> String {
    if hid {
        format!("host pads: from XInput, and DualShock 4 / DualSense over HID: {why}")
    } else {
        format!(
            "host pads: from XInput only (LARP_DUALSENSE=0 turns off DualShock 4 / DualSense over HID): {why}"
        )
    }
}

#[cfg(test)]
#[test]
fn no_sdl_note_names_the_hid_pads_only_when_they_are_read() {
    let on = no_sdl_note(true, "SDL3.dll not loaded from X");
    assert_eq!(
        on,
        "host pads: from XInput, and DualShock 4 / DualSense over HID: SDL3.dll not loaded from X"
    );
    let off = no_sdl_note(false, "SDL3.dll not loaded from X");
    assert!(off.starts_with("host pads: from XInput only"));
    assert!(off.contains("LARP_DUALSENSE=0"));
    assert!(off.ends_with(": SDL3.dll not loaded from X"));
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(script::wrap(host())));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::debug!("GameInputCreate: called");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input: QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    stats::timestamp();
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Current, hub.index(device));
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "input: current reading"
    );
    counted(&state, hub.index(device), found, true);
    let seen = found.and_then(|r| match r.value {
        Value::Pad(p) => Some((hub.index(r.device)?, p)),
        _ => None,
    });
    let result = hand(out, found);
    if result == S_OK && let Some((slot, pad)) = seen { state.taps[slot].read(pad); }
    result
}

/// Counts what a reading call on `device` answers (`stats`).
fn counted(state: &State, device: Option<usize>, found: Option<&Ref>, current: bool) {
    match found {
        Some(r) if matches!(r.value, Value::Pad(_)) => {
            // SAFETY: our readings name one of the hub's devices.
            let index = unsafe { (*r.device).index };
            let newest = state.slots[index].sequence;
            stats::pad_reading(index, r.sequence, r.timestamp, newest, current);
        }
        Some(_) => {}
        None => stats::failed(device, false),
    }
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let call = if forward {
        stats::Call::Next
    } else {
        stats::Call::Previous
    };
    stats::call(call, hub.index(reference.device));
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        stats::failed(Some(index), true);
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    counted(&state, Some(index), found, false);
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Temporal, hub.index(device));
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    let found = history.iter().rev().find(|r| r.timestamp <= time);
    counted(&state, Some(index), found, false);
    hand(out, found)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input: reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::debug!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input: device callback registered"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input: dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("input: aggregate device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
/// The host slot that rumble set on device `index` goes to: the active host
/// slot backing the logical gamepad device (`mapped`), if any. The keyboard
/// has none.
fn rumble_slot(index: usize, mapped: impl FnOnce(usize) -> Option<usize>) -> Option<usize> {
    if index <= FALLBACK {
        mapped(index)
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn rumble_on_the_stand_in_device_reaches_the_pad_on_it() {
    assert_eq!(rumble_slot(FALLBACK, |i| (i == FALLBACK).then_some(2)), Some(2));
    assert_eq!(rumble_slot(FALLBACK, |_| None), None);
    assert_eq!(rumble_slot(0, |i| (i == 0).then_some(1)), Some(1));
    assert_eq!(rumble_slot(KEYBOARD, |_| Some(2)), None);
}

#[cfg(test)]
#[test]
fn all_four_motor_levels_go_to_the_pad_in_use() {
    use std::sync::Arc;
    struct Pads(Arc<Mutex<Vec<(usize, Motors)>>>);
    impl Source for Pads {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumbler(&self) -> Rumbler {
            let set = self.0.clone();
            Box::new(move |slot, motors| lock(&set).push((slot, motors)))
        }
    }
    let _guard = mouse::test_lock();
    let set = Arc::new(Mutex::new(Vec::new()));
    let hub = Hub::new(Box::new(Pads(set.clone())));
    // The one pad is in host slot 1, and so the title's device 1.
    let pads = [None, Some(PadState::default()), None, None];
    drop(hub.state().poll(&hub.devices, pads, Vec::new(), false));
    set_rumble(&hub.devices[1], &[1.0, 0.0, 0.5, 2.0]);
    hub.rumble();
    hub.rumble();
    let motors = Motors { low: 0xFFFF, high: 0, triggers: (0x7FFF, 0xFFFF) };
    assert_eq!(*lock(&set), [(1, motors)], "set once");
    set_rumble(&hub.devices[1], std::ptr::null());
    hub.rumble();
    assert_eq!(lock(&set)[1..], [(1, Motors::default())]);
}

// The trigger motors' levels go to a PlayStation pad's adaptive triggers and
// to the pads SDL knows trigger motors of; XInput drives none.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    let levels @ [_, _, left_trigger, right_trigger] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    if playstation::enabled() {
        playstation::set_levels(left_trigger, right_trigger);
    }
    // The call returns at once, as the API's does: the levels are left for
    // the rumble thread, which sets the newest on the host. Hold `state`
    // across the store so an active-pad switch in `Hub::poll` cannot
    // race its stop against a stale slot lookup.
    let asked = Instant::now();
    let wanted = Motors::from_levels(levels);
    let hub = device.hub();
    {
        let state = hub.state();
        let Some(slot) = rumble_slot(device.index, |i| state.takeover.rumble_slot(i)) else {
            return;
        };
        *lock(&hub.rumble[slot]) = Some(wanted);
    }
    stats::rumble(asked.elapsed());
}

extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device: method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_DELETE, VK_DOWN, VK_INSERT,
        VK_PRIOR, VK_RETURN,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow (up to 67 ms),
    /// so a thread of its own does it, this often
    /// ([`empty_slots`]); the poll thread asks only about slots with a pad.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);
    /// Per host slot: a pad was there when it was last asked about.
    static CONNECTED: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];
    /// A trigger pressed past this counts as down in the edge lines.
    const TRIGGER_DOWN: u8 = 128;

    /// Asks XInput about every slot that had no pad when last asked.
    fn empty_slots() {
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.load(Ordering::Relaxed) {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let found = unsafe { XInputGetState(slot as u32, &mut state) } == 0;
            stats::get_state(asked.elapsed(), false);
            connected.store(found, Ordering::Relaxed);
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// Our button bits as XInput's.
    pub(super) fn xinput_buttons(buttons: u32) -> u16 {
        BUTTONS.iter().filter(|(_, bit)| buttons & bit != 0).fold(0, |all, (host, _)| all | host)
    }

    fn xinput_state(slot: usize, packets: &mut Packets) -> Option<XINPUT_STATE> {
        if CONNECTED[slot].load(Ordering::Relaxed) {
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let failed = unsafe { XInputGetState(slot as u32, &mut state) } != 0;
            stats::get_state(asked.elapsed(), !failed);
            if !failed {
                return Some(state);
            }
            CONNECTED[slot].store(false, Ordering::Relaxed);
            packets.gone(slot);
        }
        None
    }

    #[derive(Default)]
    pub(super) struct Host {
        packets: Packets,
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            // The slots are asked about once here, so that the first poll
            // sees the pads there are, then by a thread of their own.
            static EMPTY: std::sync::Once = std::sync::Once::new();
            EMPTY.call_once(|| {
                empty_slots();
                std::thread::spawn(|| {
                    larp_tracy::thread_name("gameinput: empty slots");
                    loop {
                        std::thread::sleep(EMPTY_SLOT_RECHECK);
                        empty_slots();
                    }
                });
            });
            let state = xinput_state(slot, &mut self.packets)?;
            let down = u32::from(state.Gamepad.wButtons)
                | (u32::from(state.Gamepad.bLeftTrigger >= TRIGGER_DOWN) << 16)
                | (u32::from(state.Gamepad.bRightTrigger >= TRIGGER_DOWN) << 17);
            let pad = convert(&state.Gamepad);
            self.packets.read(slot, state.dwPacketNumber, down, &pad);
            Some(pad)
        }

        fn input_kind(&self, slot: usize) -> Option<LastInput> {
            self.packets.input_kind(slot)
        }

        fn keys(&mut self) -> Vec<KeyState> {
            keys()
        }

        fn rumbler(&self) -> Rumbler {
            Box::new(|slot, Motors { low, high, .. }| {
                let speeds = XINPUT_VIBRATION {
                    wLeftMotorSpeed: low,
                    wRightMotorSpeed: high,
                };
                let asked = Instant::now();
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &speeds) };
                stats::set_state(asked.elapsed());
            })
        }
    }

    /// Stops motors on any connected XInput pad on exit (idempotent; no-op when
    /// no XInput slot was marked connected).
    pub(super) fn stop_xinput_rumble() {
        let zero = XINPUT_VIBRATION {
            wLeftMotorSpeed: 0,
            wRightMotorSpeed: 0,
        };
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.swap(false, Ordering::AcqRel) {
                // SAFETY: plain struct; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &zero) };
            }
        }
    }

    /// Keys held down while our process has focus, none without it.
    pub(super) fn keys() -> Vec<KeyState> {
        static AT_FOCUS: Mutex<HeldAtFocus> = Mutex::new(HeldAtFocus::new());
        SHARED_KEYS.key_states(held_keys(&AT_FOCUS, &System).into_iter())
    }

    /// What [`held_keys`] asks, so that a test can stand in for it.
    trait KeySource {
        fn focused(&self) -> bool;
        /// Whether the title gets its own keys (`LARP_NATIVE_KBM`).
        fn native(&self) -> bool;
        /// Whether the key cache is on (`LARP_KEY_CACHE`).
        fn cached(&self) -> bool;
        fn forget_cache(&self);
        fn cache(&self) -> Vec<u8>;
        fn poll(&self) -> Vec<u8>;
    }

    struct System;

    impl KeySource for System {
        fn focused(&self) -> bool {
            focused()
        }

        fn native(&self) -> bool {
            crate::nativekbm::on()
        }

        fn cached(&self) -> bool {
            super::keyboard_state::enabled()
        }

        fn forget_cache(&self) {
            super::keyboard_state::focus_lost_if_active();
        }

        fn cache(&self) -> Vec<u8> {
            super::keyboard_state::held_vks(super::keyboard_state::snapshot()).collect()
        }

        fn poll(&self) -> Vec<u8> {
            // Left/right modifier keys only, as devices report them; no mouse buttons (below 0x08).
            (0x08..=0xFE_u8)
                .filter(|vk| !(0x10..=0x12).contains(vk))
                // SAFETY: plain queries.
                .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                .collect()
        }
    }

    /// The keys that are held for the title. Without the focus both states are forgotten,
    /// whichever of them is in use. The title's own keys are polled even with the key cache
    /// on: what counts for them is every key that is down when the window comes to the front.
    fn held_keys(at_focus: &Mutex<HeldAtFocus>, source: &impl KeySource) -> Vec<u8> {
        if !source.focused() {
            source.forget_cache();
            lock(at_focus).unfocused();
            return Vec::new();
        }
        if source.native() {
            return lock(at_focus).keep(source.poll());
        }
        if source.cached() { source.cache() } else { source.poll() }
    }

    /// The keys that are not the title's until they were released: those that
    /// were down when the window came to the front (Alt and Tab of an
    /// Alt+Tab, pressed for another window), and Enter, Tab or F4 pressed
    /// while Alt was down. Those three are the window's, as for the stand-in
    /// pad (`mouse::is_alt_system_chord`); in the title's own keys Enter is
    /// "accept" and Tab the weapon wheel.
    struct HeldAtFocus {
        focused: bool,
        ignored: Vec<u8>,
        /// What was held at the last look.
        before: Vec<u8>,
    }

    impl HeldAtFocus {
        const fn new() -> Self {
            Self { focused: false, ignored: Vec::new(), before: Vec::new() }
        }

        fn unfocused(&mut self) {
            self.focused = false;
        }

        /// The keys of `held` that are the title's.
        fn keep(&mut self, held: Vec<u8>) -> Vec<u8> {
            if !std::mem::replace(&mut self.focused, true) {
                self.ignored.clone_from(&held);
            }
            self.ignored.retain(|vk| held.contains(vk));
            if held.iter().any(|vk| matches!(vk, 0xA4 | 0xA5)) {
                // Not until Alt is up: it may be let go before the other key.
                // One that was down before Alt is the title's still.
                let chord = held.iter().filter(|vk| matches!(vk, 0x0D | 0x09 | 0x73) && !self.before.contains(vk));
                self.ignored.extend(chord);
            }
            self.before.clone_from(&held);
            held.into_iter().filter(|vk| !self.ignored.contains(vk)).collect()
        }
    }

    // Set 1 scan codes of the numeric keypad, which sits in the same place
    // on every layout. Wine's MapVirtualKeyW answers 0 for these VKs, so
    // the title would read a keypad key with no scan code.
    const fn keypad_scan(vk: u8) -> u32 {
        match vk {
            0x60 => 0x52, // VK_NUMPAD0
            0x61 => 0x4F,
            0x62 => 0x50,
            0x63 => 0x51,
            0x64 => 0x4B,
            0x65 => 0x4C,
            0x66 => 0x4D,
            0x67 => 0x47,
            0x68 => 0x48,
            0x69 => 0x49, // VK_NUMPAD9
            0x6A => 0x37, // VK_MULTIPLY
            0x6B => 0x4E, // VK_ADD
            0x6D => 0x4A, // VK_SUBTRACT
            0x6E => 0x53, // VK_DECIMAL
            0x6F => 0xE035, // VK_DIVIDE
            _ => 0,
        }
    }

    /// The keypad's fixed scan code, or the layout mapping for other keys.
    const fn scan_for(vk: u8, mapped: u32) -> u32 {
        let fixed = keypad_scan(vk);
        if fixed != 0 { fixed } else { mapped }
    }

    // Both Enter keys share VK_RETURN. With Num Lock off, the keypad also
    // shares VKs with the navigation cluster. Only the window message tells
    // us which physical key was pressed. GetAsyncKeyState still gates the VK.
    fn shared_key(vk: u16) -> bool {
        matches!(vk, VK_RETURN | VK_PRIOR..=VK_DOWN | VK_INSERT | VK_DELETE)
    }

    #[derive(Clone, Copy)]
    struct KeySides {
        plain: bool,
        extended: bool,
    }

    type KeyTable = [KeySides; 256];
    const NO_KEYS: KeyTable = [KeySides { plain: false, extended: false }; 256];
    struct SharedKeys(Mutex<Option<KeyTable>>);

    static SHARED_KEYS: SharedKeys = SharedKeys::new();

    /// Remember the extended bit before the window routes keys to the menu.
    pub(super) fn keyboard_message(message: u32, wparam: usize, lparam: isize) {
        SHARED_KEYS.message(message, wparam, lparam);
    }

    impl SharedKeys {
        const fn new() -> Self {
            Self(Mutex::new(None))
        }

        fn message(&self, message: u32, wparam: usize, lparam: isize) {
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            let down = match message {
                wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => true,
                wm::WM_KEYUP | wm::WM_SYSKEYUP => false,
                wm::WM_SETFOCUS => {
                    *lock(&self.0) = Some(NO_KEYS);
                    return;
                }
                wm::WM_KILLFOCUS => {
                    *lock(&self.0) = None;
                    return;
                }
                _ => return,
            };
            let Ok(vk) = u8::try_from(wparam) else { return };
            // Alt+Enter is the layer's window switch, not a held Enter
            // key to report to the title. The separate key cache still
            // receives the forwarded message.
            if down && u16::from(vk) == VK_RETURN && lparam & (1 << 29) != 0 {
                return;
            }
            if shared_key(u16::from(vk)) {
                let mut keys = lock(&self.0);
                let keys = keys.get_or_insert(NO_KEYS);
                let sides = &mut keys[usize::from(vk)];
                let side = if lparam & (1 << 24) != 0 { &mut sides.extended } else { &mut sides.plain };
                // Alt+Enter is the window's and its press never comes here. With Alt let go
                // first, the Enter still held goes on repeating without Alt: no press of the
                // title's either, until it is up again.
                let repeat = down && lparam & (1 << 30) != 0;
                if !(repeat && u16::from(vk) == VK_RETURN && !*side) {
                    *side = down;
                }
            }
        }

        fn sides(&self, vk: u8) -> KeySides {
            // Polling can beat WM_KEYDOWN. Once the window reports focus
            // or keys, wait for the extended bit to avoid reporting main
            // Enter just before keypad Enter.
            if let Some(keys) = lock(&self.0).as_ref() {
                return keys[usize::from(vk)];
            }
            // Without window messages, assume the main keyboard.
            let enter = u16::from(vk) == VK_RETURN;
            KeySides { plain: enter, extended: !enter }
        }

        fn key_states(&self, held: impl Iterator<Item = u8>) -> Vec<KeyState> {
            let mut keys = Vec::new();
            for vk in held {
                // SAFETY: plain layout query.
                let scan = scan_for(vk, unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) });
                let key = |scan_code| KeyState {
                    scan_code,
                    virtual_key: vk,
                    // The title reads only scan codes and virtual keys.
                    ..Default::default()
                };
                if !shared_key(u16::from(vk)) || scan == 0 {
                    keys.push(key(scan));
                    continue;
                }
                // MapVirtualKeyW can return the keypad scan for either key.
                let sides = self.sides(vk);
                let base = scan & 0xFF;
                if sides.plain {
                    keys.push(key(base));
                }
                if sides.extended {
                    keys.push(key(base | 0xE000));
                }
            }
            keys
        }
    }

    #[cfg(test)]
    mod tests {
        use std::cell::Cell;

        use super::*;

        #[test]
        fn keys_down_at_the_focus_wait_for_their_release() {
            const ALT: u8 = 0xA4;
            const TAB: u8 = 0x09;
            let mut at = HeldAtFocus::new();
            assert!(at.keep(vec![ALT, TAB]).is_empty());
            assert_eq!(at.keep(vec![ALT, TAB, b'W']), [b'W']);
            assert!(at.keep(vec![ALT]).is_empty());
            assert!(at.keep(Vec::new()).is_empty());
            assert_eq!(at.keep(vec![TAB]), [TAB], "pressed again");
            assert!(at.keep(Vec::new()).is_empty());
            assert_eq!(at.keep(vec![ALT]), [ALT]);
            at.unfocused();
            assert!(at.keep(vec![ALT]).is_empty(), "the next focus counts anew");
        }

        /// The keys that are down, and what was asked of the key cache.
        struct Keys {
            focused: Cell<bool>,
            native: bool,
            cached: bool,
            down: Cell<&'static [u8]>,
            cache_read: Cell<u32>,
            cache_forgotten: Cell<u32>,
        }

        impl KeySource for Keys {
            fn focused(&self) -> bool {
                self.focused.get()
            }

            fn native(&self) -> bool {
                self.native
            }

            fn cached(&self) -> bool {
                self.cached
            }

            fn forget_cache(&self) {
                self.cache_forgotten.set(self.cache_forgotten.get() + 1);
            }

            fn cache(&self) -> Vec<u8> {
                self.cache_read.set(self.cache_read.get() + 1);
                self.poll()
            }

            fn poll(&self) -> Vec<u8> {
                self.down.get().to_vec()
            }
        }

        #[test]
        fn both_key_states_are_forgotten_without_the_focus() {
            for (native, cached) in [(false, false), (false, true), (true, false), (true, true)] {
                let at = Mutex::new(HeldAtFocus::new());
                let keys = Keys {
                    focused: Cell::new(true),
                    native,
                    cached,
                    down: Cell::new(b""),
                    cache_read: Cell::new(0),
                    cache_forgotten: Cell::new(0),
                };
                let held = || held_keys(&at, &keys);
                assert!(held().is_empty());
                keys.down.set(b"W");
                assert_eq!(held(), b"W", "native {native}, cached {cached}");
                assert_eq!(keys.cache_read.get(), if cached && !native { 2 } else { 0 }, "native keys are polled");
                assert_eq!(keys.cache_forgotten.get(), 0);

                keys.focused.set(false);
                assert!(held().is_empty(), "no key without the focus");
                assert_eq!(keys.cache_forgotten.get(), 1);
                assert!(!lock(&at).focused, "native {native}, cached {cached}");

                // Back with W still down and D pressed for another window.
                keys.focused.set(true);
                keys.down.set(b"DW");
                assert_eq!(held(), if native { &b""[..] } else { b"DW" });
                keys.down.set(b"");
                assert!(held().is_empty());
                keys.down.set(b"W");
                assert_eq!(held(), b"W", "pressed again");
            }
        }

        #[test]
        fn alt_with_enter_tab_or_f4_is_the_windows() {
            for alt in [0xA4u8, 0xA5] {
                for key in [0x0Du8, 0x09, 0x73] {
                    let mut at = HeldAtFocus::new();
                    assert!(at.keep(Vec::new()).is_empty());
                    assert_eq!(at.keep(vec![b'W', alt]), [b'W', alt]);
                    assert_eq!(at.keep(vec![key, b'W', alt]), [b'W', alt]);
                    assert_eq!(at.keep(vec![key, b'W']), [b'W'], "Alt was let go first");
                    assert_eq!(at.keep(vec![b'W']), [b'W']);
                    assert_eq!(at.keep(vec![key, b'W']), [key, b'W'], "pressed without Alt");
                    assert_eq!(at.keep(vec![key, b'W', alt]), [key, b'W', alt], "down before Alt");
                    assert!(at.keep(Vec::new()).is_empty());
                    assert_eq!(at.keep(vec![key, alt]), [alt], "both since the last look");
                }
            }
        }

        #[test]
        fn key_states_preserve_order_and_virtual_keys() {
            let keys = SharedKeys::new().key_states([b'A', b'B', b'Z'].into_iter());

            assert_eq!(
                keys.iter().map(|key| key.virtual_key).collect::<Vec<_>>(),
                [b'A', b'B', b'Z']
            );
            assert!(keys.iter().all(|key| key.code_point == 0 && !key.dead_key));
        }

        fn read_pair(keys: Vec<KeyState>) -> [(u8, u32); 2] {
            let reading = Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: std::ptr::null(),
                sequence: 1,
                timestamp: 0,
                value: Value::Keys(keys),
            };
            let mut out = [KeyState::default(); 2];
            assert_eq!(key_count(&reading), 2);
            assert_eq!(key_state(&reading, 2, out.as_mut_ptr()), 2);
            out.map(|key| (key.virtual_key, key.scan_code))
        }

        #[test]
        fn keypad_keys_keep_a_scan_code_when_the_layout_gives_none() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

            // Set 1 make codes from the Win32 keyboard input table.
            for (vk, scan) in [
                (VK_NUMPAD0, 0x52),
                (VK_NUMPAD1, 0x4F),
                (VK_NUMPAD2, 0x50),
                (VK_NUMPAD3, 0x51),
                (VK_NUMPAD4, 0x4B),
                (VK_NUMPAD5, 0x4C),
                (VK_NUMPAD6, 0x4D),
                (VK_NUMPAD7, 0x47),
                (VK_NUMPAD8, 0x48),
                (VK_NUMPAD9, 0x49),
                (VK_MULTIPLY, 0x37),
                (VK_ADD, 0x4E),
                (VK_SUBTRACT, 0x4A),
                (VK_DECIMAL, 0x53),
                (VK_DIVIDE, 0xE035),
            ] {
                // Wine's MapVirtualKeyW answers 0 for keypad VKs.
                assert_eq!(scan_for(vk as u8, 0), scan, "VK {vk:#x}");
            }
            // Keypad positions stay fixed even if the host returns a wrong mapping.
            assert_eq!(scan_for(VK_NUMPAD8 as u8, 0x48), 0x48);
            assert_eq!(scan_for(VK_DECIMAL as u8, 0x79), 0x53);
            assert_eq!(scan_for(VK_NUMPAD1 as u8, 0x79), 0x4F);
            assert_eq!(scan_for(b'A', 0x1E), 0x1E);
            assert_eq!(scan_for(b'A', 0), 0);
            assert_eq!(scan_for(VK_SEPARATOR as u8, 0), 0);
        }

        /// Wine answers the reverse lookup of E0 1D, E0 38 and E0 35 with
        /// the key without E0 (left Ctrl, left Alt, the main `/`); the exact
        /// extended scan codes are checked before it, so only these three
        /// folds are let through.
        fn host_folds_to_plain_key(extended: u16, plain: u16, vk: u32) -> bool {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
            matches!(extended, VK_RCONTROL | VK_RMENU | VK_DIVIDE) && vk == u32::from(plain)
        }

        #[test]
        fn only_three_folds_to_the_plain_key_pass_the_reverse_lookup() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

            for (extended, plain) in [
                (VK_RCONTROL, VK_LCONTROL),
                (VK_RMENU, VK_LMENU),
                (VK_DIVIDE, VK_OEM_2),
            ] {
                assert!(host_folds_to_plain_key(extended, plain, u32::from(plain)));
            }
            for (extended, plain, vk) in [
                (VK_RMENU, VK_LMENU, VK_LCONTROL),
                (VK_RCONTROL, VK_LCONTROL, VK_LMENU),
                (VK_DIVIDE, VK_OEM_2, VK_OEM_MINUS),
                (VK_RMENU, VK_LMENU, VK_RMENU),
                (VK_UP, VK_NUMPAD8, VK_NUMPAD8),
                (VK_DELETE, VK_DECIMAL, VK_DECIMAL),
                (VK_RMENU, VK_LMENU, 0),
            ] {
                assert!(
                    !host_folds_to_plain_key(extended, plain, u32::from(vk)),
                    "{extended:#x} to {vk:#x}"
                );
            }
        }

        #[test]
        fn extended_scan_codes_survive_keyboard_readings() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            // Set 1 make codes from the Win32 keyboard input table. The key
            // at 0x35 prints different characters on different layouts.
            // SAFETY: plain layout query.
            let slash = unsafe { MapVirtualKeyW(0x35, MAPVK_VSC_TO_VK_EX) } as u16;
            let mut wrong = Vec::new();
            for (extended, plain, scan) in [
                (VK_UP, VK_NUMPAD8, 0x48),
                (VK_DOWN, VK_NUMPAD2, 0x50),
                (VK_LEFT, VK_NUMPAD4, 0x4B),
                (VK_RIGHT, VK_NUMPAD6, 0x4D),
                (VK_INSERT, VK_NUMPAD0, 0x52),
                (VK_DELETE, VK_DECIMAL, 0x53),
                (VK_HOME, VK_NUMPAD7, 0x47),
                (VK_END, VK_NUMPAD1, 0x4F),
                (VK_PRIOR, VK_NUMPAD9, 0x49),
                (VK_NEXT, VK_NUMPAD3, 0x51),
                (VK_RCONTROL, VK_LCONTROL, 0x1D),
                (VK_RMENU, VK_LMENU, 0x38),
                (VK_DIVIDE, slash, 0x35),
            ] {
                let pair = [extended as u8, plain as u8];
                let keyboard = SharedKeys::new();
                let out = read_pair(keyboard.key_states(pair.into_iter()));
                let want = [(pair[0], 0xE000 | scan), (pair[1], scan)];
                if out != want {
                    wrong.push(format!(
                        "{extended:#x}/{plain:#x}: read {out:x?}, want {want:x?}"
                    ));
                    continue;
                }
                keyboard.message(wm::WM_SETFOCUS, 0, 0);
                keyboard.message(wm::WM_KEYDOWN, usize::from(extended), 1 << 24);
                keyboard.message(wm::WM_KEYDOWN, usize::from(plain), 0);
                let held = read_pair(keyboard.key_states(pair.into_iter()));
                if held != out {
                    wrong.push(format!(
                        "{extended:#x}/{plain:#x}: held {held:x?}, want {out:x?}"
                    ));
                }
                // SAFETY: plain layout query. The non-extended keypad scan
                // alone cannot recover Num Lock, so check its VK above.
                let vk = unsafe { MapVirtualKeyW(out[0].1, MAPVK_VSC_TO_VK_EX) };
                if vk != u32::from(extended) && !host_folds_to_plain_key(extended, plain, vk) {
                    wrong.push(format!(
                        "{extended:#x}: {:#x} maps back to {vk:#x}",
                        out[0].1
                    ));
                }
            }
            assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        }

        #[test]
        fn shared_virtual_keys_do_not_report_consumed_alt_enter() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            const ALT: isize = 1 << 29;
            const EXTENDED: isize = 1 << 24;
            const REPEAT: isize = 1 << 30;
            let keyboard = SharedKeys::new();
            let held = || keyboard.key_states(std::iter::once(VK_RETURN as u8));
            for side in [0, EXTENDED] {
                keyboard.message(wm::WM_SETFOCUS, 0, 0);
                assert!(held().is_empty());

                keyboard.message(wm::WM_SYSKEYDOWN, usize::from(VK_RETURN), ALT | side);
                keyboard.message(wm::WM_SYSKEYDOWN, usize::from(VK_RETURN), ALT | side | REPEAT);
                assert!(held().is_empty(), "the layer consumes Alt+Enter");
                // The physical Enter may outlive Alt. Even when polling
                // still sees that Enter, it must not confirm title input.
                keyboard.message(wm::WM_SYSKEYUP, usize::from(VK_MENU), 0);
                assert!(held().is_empty(), "releasing Alt must not expose the consumed Enter");
                keyboard.message(wm::WM_KEYUP, usize::from(VK_RETURN), side);

                keyboard.message(wm::WM_KEYDOWN, usize::from(VK_RETURN), side);
                let scan = if side == 0 { 0x1C } else { 0xE01C };
                assert_eq!(
                    held(),
                    [KeyState { virtual_key: VK_RETURN as u8, scan_code: scan, ..Default::default() }]
                );
                keyboard.message(wm::WM_KEYUP, usize::from(VK_RETURN), side);
                assert!(held().is_empty());
            }
        }

        #[test]
        fn shared_virtual_keys_keep_both_physical_keys_until_release() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_UP;
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            const EXTENDED: isize = 1 << 24;
            for (vk, scan, fallback) in [(VK_RETURN, 0x1C, 0x1C), (VK_UP, 0x48, 0xE048)] {
                let keyboard = SharedKeys::new();
                let held = || keyboard.key_states(std::iter::once(vk as u8));
                let message = |msg, flags| keyboard.message(msg, usize::from(vk), flags);
                let single = |scan_code| {
                    assert_eq!(
                        held(),
                        [KeyState { virtual_key: vk as u8, scan_code, ..Default::default() }]
                    );
                };
                single(fallback);
                message(wm::WM_SETFOCUS, 0);
                assert!(held().is_empty());
                message(wm::WM_KEYDOWN, EXTENDED);
                single(0xE000 | scan);
                message(wm::WM_KEYDOWN, 0);
                message(wm::WM_KEYDOWN, 1 << 30);
                assert_eq!(
                    read_pair(held()),
                    [(vk as u8, scan), (vk as u8, 0xE000 | scan)]
                );
                message(wm::WM_KEYUP, EXTENDED);
                single(scan);
                message(wm::WM_SYSKEYDOWN, EXTENDED);
                message(wm::WM_SYSKEYUP, 0);
                single(0xE000 | scan);
                message(wm::WM_KEYUP, EXTENDED);
                assert!(held().is_empty());
                message(wm::WM_KEYDOWN, EXTENDED);
                assert!(keyboard.key_states(std::iter::empty()).is_empty());
                message(wm::WM_KEYDOWN, 0);
                message(wm::WM_KILLFOCUS, 0);
                single(fallback);
            }
        }

        #[test]
        fn enter_held_on_after_alt_enter_is_no_press() {
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            const REPEAT: isize = 1 << 30;
            for (side, scan) in [(0, 0x1C), (1 << 24, 0xE01C)] {
                let keyboard = SharedKeys::new();
                let message = |msg, flags| keyboard.message(msg, usize::from(VK_RETURN), side | flags);
                let held = || {
                    let keys = keyboard.key_states(std::iter::once(VK_RETURN as u8));
                    keys.iter().map(|key| key.scan_code).collect::<Vec<_>>()
                };
                message(wm::WM_SETFOCUS, 0);
                // The window took Alt+Enter; then Alt goes up and Enter stays down.
                for _ in 0..3 {
                    message(wm::WM_KEYDOWN, REPEAT);
                    assert!(held().is_empty(), "{scan:#x}");
                }
                message(wm::WM_KEYUP, REPEAT);
                assert!(held().is_empty(), "{scan:#x}");
                // Pressed anew it is the title's, however long it is held.
                message(wm::WM_KEYDOWN, 0);
                assert_eq!(held(), [scan]);
                message(wm::WM_KEYDOWN, REPEAT);
                assert_eq!(held(), [scan]);
                message(wm::WM_KEYUP, REPEAT);
                assert!(held().is_empty(), "{scan:#x}");
            }
        }
    }

    /// The foreground window is one of ours (the title's or our fallback).
    pub(super) fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

}

/// `LARP_TRAINER=1` (off by default): a page shared with a mod menu running inside the title
/// (the Z-ROX trainer). We publish the host pads' buttons there, and while the menu says it is
/// open, the buttons that drive it (D-pad, A, B, LB, RB) are held back from the title, so they
/// move the menu and not the game. The menu writes a heartbeat; one that stops (the menu gone)
/// ends the hold within a second. Without the switch no page is mapped and nothing changes.
///
/// Ported from Darner / Zettrox's `cgbj-controller-hold.patch` (Z-ROX), GPL-3.0.
mod menu_share {
    use super::{A, B, DOWN, LEFT, LEFT_SHOULDER, RIGHT, RIGHT_SHOULDER, UP};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    /// "ZROX" in the address, 64 KiB aligned; the menu looks for the page here.
    pub const ADDRESS: usize = 0x5A52_4F58_0000;
    const MAGIC: u32 = 0x5A52_4F58;
    const MENU_BUTTONS: u32 = UP | DOWN | LEFT | RIGHT | A | B | LEFT_SHOULDER | RIGHT_SHOULDER;

    #[repr(C)]
    struct Page {
        magic: AtomicU32,
        version: AtomicU32,
        buttons: AtomicU32,
        menu_open: AtomicU32,
        heartbeat: AtomicU32,
    }

    static PAGE: LazyLock<Option<&'static Page>> =
        LazyLock::new(|| if super::super::trainer() { map() } else { None });
    static BEAT: Mutex<(u32, Option<Instant>)> = Mutex::new((0, None));

    #[cfg(windows)]
    fn map() -> Option<&'static Page> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: a fresh committed page at a fixed address, or null if it is taken.
        let at = unsafe { VirtualAlloc(ADDRESS as *const _, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        if at as usize != ADDRESS {
            tracing::info!("trainer menu page not mapped (address taken)");
            return None;
        }
        // SAFETY: committed, zeroed, ours for the process' life; only atomics live there.
        let page = unsafe { &*(at as *const Page) };
        page.version.store(1, Ordering::Relaxed);
        page.magic.store(MAGIC, Ordering::Release);
        tracing::info!("trainer menu page mapped (LARP_TRAINER=1)");
        Some(page)
    }

    #[cfg(not(windows))]
    fn map() -> Option<&'static Page> {
        None
    }

    /// Publishes the host pads' `buttons`; returns the buttons to hold back from the title.
    pub fn exchange(buttons: u32) -> u32 {
        let Some(page) = *PAGE else { return 0 };
        page.buttons.store(buttons, Ordering::Release);
        if page.menu_open.load(Ordering::Acquire) != 1 {
            return 0;
        }
        let beat = page.heartbeat.load(Ordering::Acquire);
        let mut last = BEAT.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if last.0 != beat || last.1.is_none() {
            *last = (beat, Some(now));
        }
        if last.1.is_some_and(|t| now.duration_since(t) > Duration::from_secs(1)) {
            return 0;
        }
        MENU_BUTTONS
    }
}

#[cfg(test)]
mod playstation_source_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    #[cfg(windows)]
    use std::sync::Barrier;

    struct FakeSource {
        pads: Arc<Mutex<[Option<PadState>; PADS]>>,
        rumbles: Arc<Mutex<Vec<(usize, Motors)>>>,
        steam: Arc<Mutex<[Option<playstation::Sony>; PADS]>>,
    }

    impl Source for FakeSource {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            let pad = self.pads.lock().unwrap()[slot]?;
            // As SDL's and XInput's reads (`Packets::read_as`), without the
            // mouse: a pad with something down marks its slot active.
            if pad.pressed() { ACTIVITY.observe(slot, now()); }
            Some(pad)
        }

        fn steam_pads(&self) -> [Option<playstation::Sony>; PADS] {
            *self.steam.lock().unwrap()
        }

        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }

        fn rumbler(&self) -> Rumbler {
            let rumbles = self.rumbles.clone();
            Box::new(move |slot, motors| rumbles.lock().unwrap().push((slot, motors)))
        }
    }

    fn body(low: u16, high: u16) -> Motors {
        Motors { low, high, ..Motors::default() }
    }

    /// Tests that mutate global PlayStation slot assignments (`PS_SLOT_IDS`),
    /// routing state, or `ACTIVITY` must hold this lock: the mouse tests' own, since a
    /// click is not taken for the camera while a pad is active.
    use super::mouse::INPUT_TEST_LOCK as PS_TEST_LOCK;

    #[test]
    fn playstation_source_routes_hid_beside_inner_and_releases_on_takeover() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..PADS {
            PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
        }
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let inner_rumbles = Arc::new(Mutex::new(Vec::new()));
        let inner_steam = Arc::new(Mutex::new([None; PADS]));
        let ps_rumbles = Arc::new(Mutex::new(Vec::new()));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: inner_rumbles.clone(),
            steam: inner_steam.clone(),
        }));
        let mut rumbler = {
            let ps_rumbles = ps_rumbles.clone();
            src.rumbler_with(move |id, low, high| {
                ps_rumbles.lock().unwrap().push((id, low, high));
            })
        };

        let ds = PadState { buttons: A, ..Default::default() };
        let xb = PadState { buttons: B, ..Default::default() };

        // Slot 0 vacant in inner (SDL/XInput) -> DualSense HID (id 42) claims slot 0.
        assert_eq!(
            src.pad_with(0, playstation::Mode::Auto, |out| {
                out.clear();
                out.push((42, ds));
            }, |_, _| {}),
            Some(ds)
        );
        assert_eq!(PS_SLOT_IDS[0].load(Ordering::Relaxed), 42);
        rumbler(0, body(0x1111, 0x2222));
        assert_eq!(*ps_rumbles.lock().unwrap(), vec![(42, 0x1111, 0x2222)]);
        assert!(inner_rumbles.lock().unwrap().is_empty());

        // Hot-plug an inner pad (e.g. Xbox or Switch Pro via SDL) into slot 0 ->
        // HID owner on slot 0 is released and its rumble returns to inner, while
        // DualSense HID keeps running in vacant slot 1 even in Mode::Auto.
        inner_pads.lock().unwrap()[0] = Some(xb);
        assert_eq!(
            src.pad_with(0, playstation::Mode::Auto, |out| {
                out.clear();
                out.push((42, ds));
            }, |_, _| {}),
            Some(xb)
        );
        assert_eq!(PS_SLOT_IDS[0].load(Ordering::Relaxed), u64::MAX);
        assert_eq!(
            src.pad_with(1, playstation::Mode::Auto, |_| panic!("not polled on slot 1"), |_, _| {}),
            Some(ds)
        );
        assert_eq!(PS_SLOT_IDS[1].load(Ordering::Relaxed), 42);
        // The inner pad gets the triggers' levels too.
        let all_four = Motors { triggers: (0xAAAA, 0xBBBB), ..body(0x3333, 0x4444) };
        rumbler(0, all_four);
        assert_eq!(*inner_rumbles.lock().unwrap(), vec![(0, all_four)]);
        rumbler(1, body(0x5555, 0x6666));
        assert_eq!(
            *ps_rumbles.lock().unwrap(),
            vec![(42, 0x1111, 0x2222), (42, 0x5555, 0x6666)]
        );

        // Mode::Both also keeps DualSense HID active in vacant slot 1 beside inner slot 0.
        assert_eq!(
            src.pad_with(0, playstation::Mode::Both, |out| {
                out.clear();
                out.push((42, ds));
            }, |_, _| {}),
            Some(xb)
        );
        assert_eq!(
            src.pad_with(1, playstation::Mode::Both, |_| panic!("not polled on slot 1"), |_, _| {}),
            Some(ds)
        );
        assert_eq!(PS_SLOT_IDS[1].load(Ordering::Relaxed), 42);
        rumbler(1, body(0x6666, 0x7777));
        assert_eq!(
            *ps_rumbles.lock().unwrap(),
            vec![(42, 0x1111, 0x2222), (42, 0x5555, 0x6666), (42, 0x6666, 0x7777)]
        );

        // Mode::Off disables HID polling and routes all rumble to inner.
        assert_eq!(
            src.pad_with(0, playstation::Mode::Off, |_| panic!("Mode::Off must not poll HID"), |_, _| {}),
            Some(xb)
        );
        assert_eq!(
            src.pad_with(1, playstation::Mode::Off, |_| panic!("Mode::Off must not poll HID"), |_, _| {}),
            None
        );
        assert_eq!(PS_SLOT_IDS[1].load(Ordering::Relaxed), u64::MAX);
        rumbler(1, body(0x7777, 0x8888));
        assert_eq!(
            *inner_rumbles.lock().unwrap(),
            vec![(0, all_four), (1, body(0x7777, 0x8888))]
        );
    }

    #[test]
    fn playstation_source_gates_steam_families_to_auto_only() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..PADS {
            PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
        }
        let expected = [
            Some(playstation::Sony::DualSense),
            Some(playstation::Sony::DualShock4),
            None,
            None,
        ];
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: Arc::new(Mutex::new([None; PADS])),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new(expected)),
        }));
        let mut seen_auto = None;
        src.poll_with(
            0,
            playstation::Mode::Auto,
            |out, steam| {
                seen_auto = Some(steam);
                out.clear();
            },
            |_, _| {},
        );
        assert_eq!(seen_auto, Some(expected));

        let mut seen_both = None;
        src.poll_with(
            0,
            playstation::Mode::Both,
            |out, steam| {
                seen_both = Some(steam);
                out.clear();
            },
            |_, _| {},
        );
        assert_eq!(seen_both, Some([None; PADS]));
    }

    #[test]
    fn a_takeover_keeps_the_inner_pads_activity_and_moves_the_hid_pad_along() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reset = || {
            for slot in 0..PADS {
                PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
                ACTIVITY.gone(slot);
            }
        };
        reset();
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new([None; PADS])),
        }));
        let ds = PadState { buttons: A, ..Default::default() };
        let ds4 = PadState { buttons: X, ..Default::default() };
        let xb = PadState { buttons: B, ..Default::default() };
        // Two PlayStation pads over HID.
        let hid = |out: &mut Vec<(u64, PadState)>| {
            out.clear();
            out.extend([(42, ds), (43, ds4)]);
        };
        let mut poll = || -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| src.pad_with(slot, playstation::Mode::Auto, hid, |_, _| {}))
        };
        let owners = || PS_SLOT_IDS.each_ref().map(|id| id.load(Ordering::Relaxed));

        assert_eq!(poll()[..3], [Some(ds), Some(ds4), None]);
        assert_eq!(owners()[..3], [42, 43, u64::MAX]);

        // A pad of the inner source comes to slot 0 with a button down. Its
        // read marks slot 0 active, and handing the slot back from HID keeps
        // that; the DualShock 4 keeps slot 1, and the DualSense moves to the
        // lowest vacant slot.
        inner_pads.lock().unwrap()[0] = Some(xb);
        assert_eq!(poll()[..3], [Some(xb), Some(ds4), Some(ds)]);
        assert_ne!(ACTIVITY.until[0].load(Ordering::Relaxed), 0, "the takeover cleared the inner pad's activity");
        assert_eq!(owners()[..3], [u64::MAX, 43, 42]);
        reset();
    }

    #[test]
    fn an_idle_inner_pad_takeover_clears_the_previous_hid_activity() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reset = || {
            for slot in 0..PADS {
                PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
                ACTIVITY.gone(slot);
            }
        };
        reset();
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new([None; PADS])),
        }));
        let ds = PadState { buttons: A, ..Default::default() };
        let idle = PadState::default();
        let mut poll = || -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| {
                src.pad_with(
                    slot,
                    playstation::Mode::Auto,
                    |out| {
                        out.clear();
                        out.push((42, ds));
                    },
                    |slot, pad| { if pad.pressed() { ACTIVITY.observe(slot, 1); } },
                )
            })
        };

        // HID owns the slot and has recently been active.
        assert_eq!(poll()[..1], [Some(ds)]);
        assert_ne!(ACTIVITY.until[0].load(Ordering::Relaxed), 0);

        // An idle inner pad takes the slot. Its read must not leave the old
        // HID pad's activity window alive for another 300 ms.
        inner_pads.lock().unwrap()[0] = Some(idle);
        assert_eq!(poll()[..1], [Some(idle)]);
        assert_eq!(ACTIVITY.until[0].load(Ordering::Relaxed), 0);

        reset();
    }

    #[test]
    fn an_inner_pad_that_already_holds_its_slot_keeps_its_activity_window() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reset = || {
            for slot in 0..PADS {
                PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
                ACTIVITY.gone(slot);
            }
        };
        reset();
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new([None; PADS])),
        }));
        let pressed = PadState { buttons: A, ..Default::default() };
        let idle = PadState::default();
        let mut poll = || -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| {
                src.pad_with(slot, playstation::Mode::Auto, |out| out.clear(), |_, _| {})
            })
        };

        // An inner pad with no HID pad anywhere: pressed, then let go.
        inner_pads.lock().unwrap()[0] = Some(pressed);
        assert_eq!(poll()[..1], [Some(pressed)]);
        ACTIVITY.observe(0, 1);
        inner_pads.lock().unwrap()[0] = Some(idle);
        assert_eq!(poll()[..1], [Some(idle)]);
        // Its idle sample is not a takeover, so the window it opened stays.
        assert_ne!(ACTIVITY.until[0].load(Ordering::Relaxed), 0);

        reset();
    }

    #[test]
    fn a_hid_pad_that_loses_its_slot_to_a_takeover_stops_rumbling() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reset = || {
            for slot in 0..PADS {
                PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
                ACTIVITY.gone(slot);
            }
        };
        reset();
        thread_local! {
            // What the source asked of HID pads' motors: (id, low, high).
            static SENT: std::cell::RefCell<Vec<(u64, u16, u16)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new([None; PADS])),
        }));
        src.ps_rumble = |id, low, high| SENT.with_borrow_mut(|sent| sent.push((id, low, high)));
        let ds = PadState { buttons: A, ..Default::default() };
        let xb = PadState { buttons: B, ..Default::default() };
        let mut poll = |hid: &[(u64, PadState)]| -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| {
                src.pad_with(slot, playstation::Mode::Auto, |out| {
                    out.clear();
                    out.extend_from_slice(hid);
                }, |_, _| {})
            })
        };

        // A DualSense over HID in slot 0, where the title's rumble reaches it.
        assert_eq!(poll(&[(42, ds)])[..2], [Some(ds), None]);
        assert!(SENT.take().is_empty());

        // Steam's pad for that DualSense takes slot 0, and HID gives the
        // DualSense up to it. Nothing routes the title's rumble to the HID pad
        // any more, so it is told to stop now; slot 0 keeps the inner pad's
        // activity.
        inner_pads.lock().unwrap()[0] = Some(xb);
        assert_eq!(poll(&[])[..2], [Some(xb), None]);
        assert_eq!(SENT.take(), [(42, 0, 0)], "the takeover left the HID pad rumbling");
        assert_ne!(ACTIVITY.until[0].load(Ordering::Relaxed), 0, "the takeover cleared the inner pad's activity");
        assert_eq!(poll(&[])[..2], [Some(xb), None]);
        assert!(SENT.take().is_empty(), "the stop went out more than once");

        // Steam lets go and HID has the DualSense again; when it then leaves
        // its slot the other way, by going away, it gets the same stop.
        inner_pads.lock().unwrap()[0] = None;
        assert_eq!(poll(&[(42, ds)])[..2], [Some(ds), None]);
        assert_eq!(poll(&[])[..2], [None, None]);
        assert_eq!(SENT.take(), [(42, 0, 0)]);
        reset();
    }

    #[test]
    #[cfg(windows)]
    fn rumble_update_in_flight_cannot_restart_a_released_hid_pad() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..PADS {
            PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
        }

        const ID: u64 = 42;

        PS_SLOT_IDS[0].store(ID, Ordering::Relaxed);

        let entered = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        let src = PlayStationSource::new(Box::new(FakeSource {
            pads: Arc::new(Mutex::new([None; PADS])),
            rumbles: Arc::new(Mutex::new(Vec::new())),
            steam: Arc::new(Mutex::new([None; PADS])),
        }));
        let callback_entered = entered.clone();
        let callback_resume = resume.clone();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let callback_updates = updates.clone();
        let mut rumbler = src.rumbler_with(move |id, low, high| {
            if low != 0 || high != 0 {
                callback_entered.wait();
                callback_resume.wait();
            }
            callback_updates.lock().unwrap().push((id, low, high));
        });

        let update = std::thread::spawn(move || rumbler(0, body(0x1111, 0x2222)));
        entered.wait();
        // This test isolates the in-flight rumble update; route-stop behavior is covered separately.
        ps_slot(0, u64::MAX, |_, _, _| {});

        resume.wait();
        update.join().expect("the in-flight rumble update");

        let updates = updates.lock().unwrap().clone();

        for slot in 0..PADS {
            PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
        }
        assert_eq!(updates, vec![(ID, 0x1111, 0x2222), (ID, 0, 0)]);
    }

    /// The whole Auto route for one DualSense that Steam Input maps and lets go in the
    /// middle of a session, with the families going through the HID filter itself
    /// (`playstation::test_states`): the HID pad alone; Steam's virtual pad of its family
    /// in an inner slot with the same buttons (the HID twin leaves, one logical pad, the
    /// rumble goes to the inner pad); the mapping gone again (the HID pad and its rumble
    /// are back); and an Xbox pad as the control, beside the HID pad and beside the
    /// mapped one (it keeps its slot either way, and the HID pad its native rumble).
    #[test]
    #[cfg(windows)]
    fn a_steam_mapped_pad_replaces_its_hid_twin_and_gives_it_back_on_detach() {
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reset = || {
            for slot in 0..PADS {
                PS_SLOT_IDS[slot].store(u64::MAX, Ordering::Relaxed);
                ACTIVITY.gone(slot);
            }
        };
        reset();
        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let inner_steam = Arc::new(Mutex::new([None; PADS]));
        let inner_rumbles = Arc::new(Mutex::new(Vec::new()));
        let ps_rumbles = Arc::new(Mutex::new(Vec::new()));
        let mut src = PlayStationSource::new(Box::new(FakeSource {
            pads: inner_pads.clone(),
            rumbles: inner_rumbles.clone(),
            steam: inner_steam.clone(),
        }));
        let mut rumbler = {
            let ps_rumbles = ps_rumbles.clone();
            src.rumbler_with(move |id, low, high| ps_rumbles.lock().unwrap().push((id, low, high)))
        };
        // The DualSense and Steam's virtual pad for it report the same buttons.
        let ds = PadState { buttons: A, ..Default::default() };
        let xb = PadState { buttons: B, ..Default::default() };
        let hid = |out: &mut Vec<(u64, PadState)>, steam: [Option<playstation::Sony>; PADS]| {
            *out = playstation::test_states(&[(42, playstation::Sony::DualSense, ds)], &steam);
        };
        let mut poll = || -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| src.poll_with(slot, playstation::Mode::Auto, hid, |_, _| {}))
        };
        let owners = || PS_SLOT_IDS.each_ref().map(|id| id.load(Ordering::Relaxed));
        const NONE: u64 = u64::MAX;

        // Not mapped: the HID pad has slot 0 and the title's rumble.
        assert_eq!(poll(), [Some(ds), None, None, None]);
        assert_eq!(owners(), [42, NONE, NONE, NONE]);
        rumbler(0, body(0x1111, 0x2222));
        assert_eq!(*ps_rumbles.lock().unwrap(), [(42, 0x1111, 0x2222)]);
        assert!(inner_rumbles.lock().unwrap().is_empty());

        // Steam maps it: one logical pad, the virtual one, and no HID twin in any slot.
        inner_pads.lock().unwrap()[0] = Some(ds);
        inner_steam.lock().unwrap()[0] = Some(playstation::Sony::DualSense);
        assert_eq!(poll(), [Some(ds), None, None, None]);
        assert_eq!(owners(), [NONE; PADS]);
        rumbler(0, body(0x3333, 0x4444));
        assert_eq!(*inner_rumbles.lock().unwrap(), [(0, body(0x3333, 0x4444))]);
        assert_eq!(ps_rumbles.lock().unwrap().len(), 1, "the HID twin got the mapped pad's rumble");

        // Steam lets go, with no button change: the HID pad is back with its rumble.
        inner_pads.lock().unwrap()[0] = None;
        inner_steam.lock().unwrap()[0] = None;
        assert_eq!(poll(), [Some(ds), None, None, None]);
        assert_eq!(owners(), [42, NONE, NONE, NONE]);
        rumbler(0, body(0x5555, 0x6666));
        assert_eq!(ps_rumbles.lock().unwrap().last(), Some(&(42, 0x5555, 0x6666)));
        assert_eq!(inner_rumbles.lock().unwrap().len(), 1);

        // The control: an Xbox pad (no Steam family) takes slot 0 and keeps it; the
        // DualSense stays on HID in the next slot, with its own rumble.
        inner_pads.lock().unwrap()[0] = Some(xb);
        assert_eq!(poll(), [Some(xb), Some(ds), None, None]);
        assert_eq!(owners(), [NONE, 42, NONE, NONE]);
        rumbler(1, body(0x7777, 0x8888));
        assert_eq!(ps_rumbles.lock().unwrap().last(), Some(&(42, 0x7777, 0x8888)));

        // Steam maps the DualSense beside the Xbox pad: the Xbox pad keeps slot 0, the
        // virtual pad has slot 1, and the HID twin is in no slot.
        inner_pads.lock().unwrap()[1] = Some(ds);
        inner_steam.lock().unwrap()[1] = Some(playstation::Sony::DualSense);
        assert_eq!(poll(), [Some(xb), Some(ds), None, None]);
        assert_eq!(owners(), [NONE; PADS]);
        rumbler(1, body(0x9999, 0xAAAA));
        assert_eq!(inner_rumbles.lock().unwrap().last(), Some(&(1, body(0x9999, 0xAAAA))));
        reset();
    }
}
