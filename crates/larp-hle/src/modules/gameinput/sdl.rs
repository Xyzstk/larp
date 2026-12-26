//! Host pads through SDL3's gamepad API: XInput's pads, and those XInput
//! does not see (Switch Pro, 8BitDo, generic pads). DualShock 4 and DualSense
//! remain on `super::playstation`'s direct HID reader unless `LARP_DUALSENSE=0`.
//! `SDL3.dll` is loaded at run time from the folder `LARP_SDL_PATH` names,
//! else from beside the executable; without it, or when SDL's gamepads do
//! not start, the pads come from XInput (`super::host`). The keyboard is
//! read as with XInput (`host::keys`).
//!
//! One thread owns SDL. It starts it, then every [`TICK`] updates open pad
//! states and writes snapshots. It refreshes the device list every
//! [`PLUG_SCAN`] (8 ms), or immediately on a gamepad add/remove/remap event.
//! Open-handle connection checks happen only during enumeration, not sampling.
//! It also applies the motor speeds the title asked for.
//! [`Sdl::pad`] reads the snapshot and never calls SDL. Pads take the lowest
//! free slot in the order SDL lists them (the order they connected); a slot
//! is free again when its pad goes. A pad beyond the slots gets one when
//! one is free.
//!
//! SDL has no packet number: the thread counts the changes of each pad's
//! state it sees, and that count stands in for XInput's in the counters and
//! the edge lines ([`super::Packets`]): it rises by more than one between
//! two polls when the pad changed more than once between them.
//!
//! SDL's video subsystem is not started, so SDL makes no window to show;
//! its joystick code makes message-only windows, which no enumeration of
//! windows lists.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use super::playstation::Sony;
use super::{
    A, B, DOWN, KeyState, LastInput, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, Motors, PADS, Packets, PadState, RIGHT,
    RIGHT_SHOULDER, RIGHT_STICK, Rumbler, Source, UP, VIEW, X, Y, host, lock,
};

/// The thread's period. XInput is read at each poll (`super::POLL`, 8 ms);
/// a snapshot is at most this much older than SDL's state when a poll
/// reads it.
const TICK: Duration = Duration::from_millis(1);
/// Refresh the SDL device list at 125 Hz, not on every 1 ms state sample.
const PLUG_SCAN: Duration = Duration::from_millis(8);

fn plug_scan_due(last: Option<Instant>, now: Instant, hotplug: bool) -> bool {
    hotplug || last.is_none_or(|last| now.saturating_duration_since(last) >= PLUG_SCAN)
}
/// How long the hub's start waits for SDL to start before it gives up on it.
const START_WAIT: Duration = Duration::from_secs(10);
/// SDL runs a rumble for a duration; the title, as XInput, sets a speed
/// that holds until the next. A speed is sent for this long and sent again
/// after [`RUMBLE_RESEND`] (SDL then only moves its end), so it holds until
/// the title changes it, and ends by itself should this thread stop.
const RUMBLE_HOLD_MS: u32 = 2000;
const RUMBLE_RESEND: Duration = Duration::from_secs(1);
/// A pad SDL listed but did not open is tried again after this, the wait
/// doubling with each failure up to [`REOPEN_MAX`]: an open can fail while
/// Windows is still setting a pad up, or while another program holds it.
const REOPEN_FIRST: Duration = Duration::from_millis(500);
const REOPEN_MAX: Duration = Duration::from_secs(8);
/// A trigger at least this far down (of 32767) counts as down in the edge
/// lines: half way, as XInput's 128 of 255.
const TRIGGER_DOWN: i16 = 16384;

const SDL_INIT_GAMEPAD: u32 = 0x2000;
/// `SDL_PROP_GAMEPAD_CAP_TRIGGER_RUMBLE_BOOLEAN` (`SDL_gamepad.h`).
const CAP_TRIGGER_RUMBLE: &CStr = c"SDL.joystick.cap.trigger_rumble";
// SDL_events.h: only notifications that change SDL_GetGamepads().
const SDL_EVENT_GAMEPAD_ADDED: u32 = 0x653;
const SDL_EVENT_GAMEPAD_REMOVED: u32 = 0x654;
const SDL_EVENT_GAMEPAD_REMAPPED: u32 = 0x655;

// Disable sample events, enable only device notifications, and verify SDL's event mask.
fn configure_device_events(
    mut set: impl FnMut(u32, bool),
    mut is_enabled: impl FnMut(u32) -> bool,
) -> bool {
    for event in 0x600..=0x608 {
        set(event, false);
    }
    for event in 0x650..=0x65b {
        set(event, false);
    }
    let device_events = [
        SDL_EVENT_GAMEPAD_ADDED,
        SDL_EVENT_GAMEPAD_REMOVED,
        SDL_EVENT_GAMEPAD_REMAPPED,
    ];
    for event in device_events {
        set(event, true);
    }
    device_events.into_iter().all(|event| is_enabled(event))
}

fn has_gamepad_events(mut has: impl FnMut(u32, u32) -> bool) -> bool {
    has(SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMAPPED)
}

fn flush_gamepad_events(mut flush: impl FnMut(u32, u32)) {
    flush(SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMAPPED);
}

/// `SDL_GamepadButton` by position (south: Xbox A, PlayStation cross), and
/// our bit for it. Touchpad click (20) maps to `VIEW` alongside Back (4),
/// matching native PlayStation HID (`super::playstation`). Not given to the
/// title: guide, paddles, misc.
const BUTTONS: [(c_int, u32); 15] = [
    (0, A), // south
    (1, B), // east
    (2, X), // west
    (3, Y), // north
    (4, VIEW),
    (6, MENU), // start
    (7, LEFT_STICK),
    (8, RIGHT_STICK),
    (9, LEFT_SHOULDER),
    (10, RIGHT_SHOULDER),
    (11, UP),
    (12, DOWN),
    (13, LEFT),
    (14, RIGHT),
    (20, VIEW), // touchpad click
];
/// `SDL_GamepadAxis`: left x and y, right x and y, left and right trigger.
const AXES: usize = 6;

/// SDL's hints for a process that is not SDL's app, set before it starts
/// (`SDL_hints.h`).
const HINTS: [(&CStr, &CStr); 3] = [
    // SDL would set the system timer to 1 ms for the process: the title's
    // timing would then differ with SDL3.dll there or not.
    (c"SDL_TIMER_RESOLUTION", c"0"),
    // SDL would turn SIGINT and SIGTERM into a quit event nobody here reads
    // (documented for POSIX; set wherever).
    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
    // The pads are read whatever window has focus, as XInput reads them;
    // focus is the layer's to judge (the keyboard's).
    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
];

/// Hints keeping SDL away from Sony PlayStation pads so `playstation.rs`'s
/// direct HID reader owns them and can send adaptive-trigger, light-bar, and
/// PS5 rumble output reports.
const PS_IGNORE_HINTS: [(&CStr, &CStr); 2] = [
    (c"SDL_JOYSTICK_HIDAPI_PS4", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_PS5", c"0"),
];

/// The pads `playstation::Sony::of` knows, as SDL's device lists write them
/// (`0xVVVV/0xPPPP`, between commas).
const PS_IGNORE_DEVICES: &str = "0x054C/0x05C4,0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x054C/0x0DF2";

/// `SDL_HintPriority`'s `SDL_HINT_OVERRIDE`: a hint set at it is used over an
/// environment variable of the same name. At `SDL_SetHint`'s priority the
/// variable wins: the call fails ("An environment variable is taking
/// priority") and `SDL_GetHint` gives the variable's value.
const SDL_HINT_OVERRIDE: c_int = 2;

/// `SDL_GAMECONTROLLER_IGNORE_DEVICES` with the PlayStation pads in it: the
/// pairs of [`PS_IGNORE_DEVICES`], then the list the variable already held
/// (`existing`), as written. SDL takes a value of `@` and a path for the file
/// there holding the list; `read` gives that file's text, `None` when it
/// cannot be read (SDL then has no list from it either).
///
/// Ours go first because SDL reads the list by looking for `0x` (a vendor),
/// then for the next `/` (a product): a pair left unfinished at the end of
/// the user's list would take the `/` of a pair after it. A pair of ours the
/// user's list has already is not added again when that list is only pairs
/// between commas and white space; other text is not looked into, and a pair
/// it repeats does no harm.
fn build_ignore_devices_hint(existing: Option<&str>, read: impl FnOnce(&str) -> Option<String>) -> CString {
    let theirs = match existing {
        Some(value) => match value.strip_prefix('@') {
            Some(path) => read(path).unwrap_or_default(),
            None => value.to_owned(),
        },
        None => String::new(),
    };
    // SDL reads a C string: nothing after a NUL, which a file can hold.
    let theirs = theirs.split('\0').next().unwrap_or_default().trim();
    let listed = plain_pairs(theirs).unwrap_or_default();
    let mut list: Vec<&str> = PS_IGNORE_DEVICES
        .split(',')
        .filter(|ours| !pair(ours).is_some_and(|ours| listed.contains(&ours)))
        .collect();
    if !theirs.is_empty() {
        list.push(theirs);
    }
    CString::new(list.join(",")).expect("no NUL is left")
}

/// A pair written `0xVVVV/0xPPPP`, with one to four hex digits each.
fn pair(text: &str) -> Option<(u16, u16)> {
    let hex = |part: &str| {
        let digits = part.strip_prefix("0x")?;
        if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(digits, 16).ok()
    };
    let (vendor, product) = text.split_once('/')?;
    Some((hex(vendor)?, hex(product)?))
}

/// The pairs of a list that is only pairs between commas and white space,
/// which SDL reads as they are written; `None` for any other text.
fn plain_pairs(list: &str) -> Option<Vec<(u16, u16)>> {
    list.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|item| !item.is_empty())
        .map(pair)
        .collect()
}

fn should_ignore_playstation(mode: super::playstation::Mode) -> bool {
    mode != super::playstation::Mode::Off
}

type Gamepad = *mut c_void;
type Export = unsafe extern "system" fn() -> isize;

/// The SDL functions used, with their signatures from SDL 3.4's headers.
/// One marked `#[optional]` is `None` in an `SDL3.dll` without it, which is
/// used all the same.
macro_rules! api {
    (
        $($field:ident: $name:literal => $ty:ty,)*
        $(#[optional] $optional:ident: $optional_name:literal => $optional_ty:ty,)*
    ) => {
        struct Api {
            $($field: $ty,)*
            $($optional: Option<$optional_ty>,)*
        }

        impl Api {
            fn bind(find: impl Fn(&CStr) -> Result<Export, String>) -> Result<Api, String> {
                Ok(Api {
                    $($field: {
                        let f = find($name)?;
                        // SAFETY: SDL's export of that name, of that signature.
                        unsafe { std::mem::transmute::<Export, $ty>(f) }
                    },)*
                    $($optional: find($optional_name).ok().map(|f| {
                        // SAFETY: as above.
                        unsafe { std::mem::transmute::<Export, $optional_ty>(f) }
                    }),)*
                })
            }
        }
    };
}

api! {
    get_version: c"SDL_GetVersion" => unsafe extern "C" fn() -> c_int,
    set_main_ready: c"SDL_SetMainReady" => unsafe extern "C" fn(),
    set_hint: c"SDL_SetHint" => unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    init: c"SDL_Init" => unsafe extern "C" fn(u32) -> bool,
    quit: c"SDL_Quit" => unsafe extern "C" fn(),
    get_error: c"SDL_GetError" => unsafe extern "C" fn() -> *const c_char,
    free: c"SDL_free" => unsafe extern "C" fn(*mut c_void),
    set_joystick_events_enabled: c"SDL_SetJoystickEventsEnabled" => unsafe extern "C" fn(bool),
    set_gamepad_events_enabled: c"SDL_SetGamepadEventsEnabled" => unsafe extern "C" fn(bool),
    set_event_enabled: c"SDL_SetEventEnabled" => unsafe extern "C" fn(u32, bool),
    event_enabled: c"SDL_EventEnabled" => unsafe extern "C" fn(u32) -> bool,
    has_events: c"SDL_HasEvents" => unsafe extern "C" fn(u32, u32) -> bool,
    flush_events: c"SDL_FlushEvents" => unsafe extern "C" fn(u32, u32),
    update_gamepads: c"SDL_UpdateGamepads" => unsafe extern "C" fn(),
    get_gamepads: c"SDL_GetGamepads" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_gamepad: c"SDL_OpenGamepad" => unsafe extern "C" fn(u32) -> Gamepad,
    close_gamepad: c"SDL_CloseGamepad" => unsafe extern "C" fn(Gamepad),
    gamepad_connected: c"SDL_GamepadConnected" => unsafe extern "C" fn(Gamepad) -> bool,
    get_gamepad_name: c"SDL_GetGamepadName" => unsafe extern "C" fn(Gamepad) -> *const c_char,
    steam_handle: c"SDL_GetGamepadSteamHandle" => unsafe extern "C" fn(Gamepad) -> u64,
    get_gamepad_type: c"SDL_GetGamepadType" => unsafe extern "C" fn(Gamepad) -> c_int,
    get_gamepad_button: c"SDL_GetGamepadButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    get_gamepad_axis: c"SDL_GetGamepadAxis" => unsafe extern "C" fn(Gamepad, c_int) -> i16,
    rumble_gamepad: c"SDL_RumbleGamepad" => unsafe extern "C" fn(Gamepad, u16, u16, u32) -> bool,
    // Every SDL3 has it; without it the PlayStation hints are set at
    // SDL_SetHint's priority (`leave_playstation_pads`).
    #[optional]
    set_hint_with_priority: c"SDL_SetHintWithPriority" => unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> bool,
    // Every SDL3 has these three; without them no pad has trigger motors
    // (`Api::has_trigger_motors`).
    #[optional]
    get_gamepad_properties: c"SDL_GetGamepadProperties" => unsafe extern "C" fn(Gamepad) -> u32,
    #[optional]
    get_boolean_property: c"SDL_GetBooleanProperty" => unsafe extern "C" fn(u32, *const c_char, bool) -> bool,
    #[optional]
    rumble_gamepad_triggers: c"SDL_RumbleGamepadTriggers" => unsafe extern "C" fn(Gamepad, u16, u16, u32) -> bool,
}

impl Api {
    /// `SDL3.dll` from `LARP_SDL_PATH`'s folder or the executable's, and its
    /// path.
    fn load() -> Result<(Api, PathBuf), String> {
        let folder = match larp_core::config::env_path("LARP_SDL_PATH") {
            Some(folder) => folder,
            None => std::env::current_exe()
                .map_err(|e| format!("no SDL3.dll: the executable's folder is not known ({e})"))?
                .parent()
                .map(PathBuf::from)
                .unwrap_or_default(),
        };
        let path = folder.join("SDL3.dll");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!(
                "SDL3.dll not loaded from {} ({}; LARP_SDL_PATH names its folder)",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let api = Api::bind(|name| {
            // SAFETY: a loaded module and a terminated name.
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                .ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
        })?;
        Ok((api, path))
    }

    /// Whether SDL drives motors in the triggers of the pad, as it does on an
    /// Xbox One or Series pad.
    ///
    /// # Safety
    /// `gamepad` is open, and the caller is the thread that owns SDL.
    unsafe fn has_trigger_motors(&self, gamepad: Gamepad) -> bool {
        let (Some(properties), Some(boolean)) = (self.get_gamepad_properties, self.get_boolean_property) else {
            return false;
        };
        // SAFETY: the caller's; a terminated name. SDL gives the default for
        // no properties (0).
        unsafe { boolean(properties(gamepad), CAP_TRIGGER_RUMBLE.as_ptr(), false) }
    }

    /// SDL's message for the last error on this thread.
    fn error(&self) -> String {
        // SAFETY: SDL's own string, valid until its next call on this thread.
        unsafe { text((self.get_error)()) }
    }

    /// Replaces `out` with SDL's current pad list; false when SDL cannot list devices.
    fn gamepads(&self, out: &mut Vec<u32>) -> bool {
        let mut count = 0;
        // SAFETY: room for the count.
        let list = unsafe { (self.get_gamepads)(&mut count) };
        if list.is_null() {
            return false;
        }
        // SAFETY: SDL's array of `count` ids, freed with SDL_free.
        let ids = unsafe { std::slice::from_raw_parts(list, count.max(0) as usize) };
        out.clear();
        out.extend_from_slice(ids);
        // SAFETY: as above.
        unsafe { (self.free)(list.cast()) };
        true
    }
}

/// A C string of SDL's, or "" for none.
///
/// # Safety
/// `s` is null or a terminated string.
unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's.
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

/// SDL_GamepadType from SDL 3.4 headers. Do not infer a family
/// from a device name, or classify unrelated/unknown types as Nintendo.
fn input_kind(gamepad_type: c_int) -> LastInput {
    const PS4: c_int = 5;
    const PS5: c_int = 6;
    const NINTENDO_SWITCH_PRO: c_int = 7;
    const NINTENDO_SWITCH_JOYCON_PAIR: c_int = 10;
    match gamepad_type {
        PS4 | PS5 => LastInput::PlayStationPad,
        NINTENDO_SWITCH_PRO | NINTENDO_SWITCH_JOYCON_PAIR => LastInput::NintendoPad,
        _ => LastInput::Pad,
    }
}

// SDL_GetGamepadType reports the original family for Steam virtual pads.
// A type alone cannot distinguish a virtual pad from an ordinary SDL pad.
fn steam_family(handle: u64, kind: c_int) -> Option<Sony> {
    const PS4: c_int = 5;
    const PS5: c_int = 6;
    match (handle, kind) {
        (0, _) => None,
        (_, PS4) => Some(Sony::DualShock4),
        (_, PS5) => Some(Sony::DualSense),
        _ => None,
    }
}

/// A slot's pad as the poll reads it.
#[derive(Clone, Copy)]
struct Snapshot {
    state: PadState,
    input: LastInput,
    steam: Option<Sony>,
    /// What is down, in [`Packets`]' layout.
    down: u32,
    /// The changes of the slot's state the thread has seen.
    changes: u32,
}

/// Between the thread and the source.
struct Shared {
    pads: Mutex<[Option<Snapshot>; PADS]>,
    /// The motor speeds the title asked for last per slot that the thread has
    /// not sent yet.
    rumble: Mutex<[Option<Motors>; PADS]>,
}

/// The source: SDL's pads, the keyboard as with XInput.
pub(super) struct Sdl {
    shared: Arc<Shared>,
    packets: Packets,
    steam: [Option<Sony>; PADS],
}

impl Source for Sdl {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let Some(pad) = lock(&self.shared.pads)[slot] else {
            self.steam[slot] = None;
            self.packets.gone(slot);
            return None;
        };
        self.steam[slot] = pad.steam;
        self.packets.read_as(slot, pad.changes, pad.down, &pad.state, pad.input);
        Some(pad.state)
    }

    fn input_kind(&self, slot: usize) -> Option<LastInput> {
        self.packets.input_kind(slot)
    }

    fn steam_pads(&self) -> [Option<Sony>; PADS] {
        self.steam
    }

    fn keys(&mut self) -> Vec<KeyState> {
        host::keys()
    }

    /// Leaves the speeds for the thread, which owns SDL.
    fn rumbler(&self) -> Rumbler {
        let shared = self.shared.clone();
        Box::new(move |slot, motors| lock(&shared.rumble)[slot] = Some(motors))
    }
}

/// Starts SDL on a thread of its own and, once its gamepads run and the pads
/// there are open, the source over them; why not, when it does not start.
pub(super) fn start() -> Result<Box<dyn Source>, String> {
    let shared = Arc::new(Shared {
        pads: Mutex::new([None; PADS]),
        rumble: Mutex::new([None; PADS]),
    });
    // Unbuffered: a thread that starts after the wait gave up finds no one
    // to tell, and stops SDL.
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    let theirs = shared.clone();
    std::thread::spawn(move || {
        larp_tracy::thread_name("gameinput: sdl");
        run(ready, &theirs);
    });
    match started.recv_timeout(START_WAIT) {
        Ok(Ok(what)) => {
            tracing::info!("host pads: from {what}");
            Ok(Box::new(Sdl {
                shared,
                packets: Packets::default(),
                steam: [None; PADS],
            }))
        }
        Ok(Err(why)) => Err(why),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "SDL's gamepads did not start within {} s",
            START_WAIT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("SDL's thread ended before SDL started".into()),
    }
}

/// SDL loaded, its hints set and its gamepads started.
fn sdl() -> Result<(Api, String, bool), String> {
    let (api, path) = Api::load()?;
    // SAFETY: SDL's functions, called on the one thread that calls SDL, with
    // terminated strings.
    let hotplug_events_enabled = unsafe {
        // SDL_Init refuses a process whose entry point is not SDL's without it.
        (api.set_main_ready)();
        for (name, value) in HINTS {
            (api.set_hint)(name.as_ptr(), value.as_ptr());
        }
        if should_ignore_playstation(super::playstation::mode()) {
            leave_playstation_pads(&api);
        }
        if !(api.init)(SDL_INIT_GAMEPAD) {
            let why = api.error();
            (api.quit)();
            return Err(format!("SDL's gamepads did not start: {why}"));
        }
        // Sample state directly; only gamepad device notifications are needed.
        (api.set_joystick_events_enabled)(false);
        (api.set_gamepad_events_enabled)(false);
        configure_device_events(
            |event, enabled| {
                // SAFETY: this SDL-owned thread configures a valid SDL event type.
                unsafe { (api.set_event_enabled)(event, enabled) }
            },
            |event| {
                // SAFETY: this SDL-owned thread queries a valid SDL event type.
                unsafe { (api.event_enabled)(event) }
            },
        )
    };
    if !hotplug_events_enabled {
        tracing::warn!("SDL gamepad notifications unavailable; using the 8 ms enumeration fallback");
    }
    // SAFETY: as above.
    let version = unsafe { (api.get_version)() };
    let what = format!(
        "SDL {}.{}.{} ({})",
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000,
        path.display()
    );
    Ok((api, what, hotplug_events_enabled))
}

/// Has SDL leave the PlayStation pads to `playstation.rs`'s HID reader, before
/// SDL_Init. The hints are set at [`SDL_HINT_OVERRIDE`], since a variable of
/// the same name in the environment (from `user.ps1` or a launcher) would
/// otherwise be used instead; the pads a `SDL_GAMECONTROLLER_IGNORE_DEVICES`
/// there lists stay ignored ([`build_ignore_devices_hint`]).
fn leave_playstation_pads(api: &Api) {
    let existing = std::env::var_os("SDL_GAMECONTROLLER_IGNORE_DEVICES")
        .map(|value| value.to_string_lossy().into_owned());
    let devices = build_ignore_devices_hint(existing.as_deref(), |path| {
        std::fs::read(path).ok().map(|text| String::from_utf8_lossy(&text).into_owned())
    });
    let set = |name: &CStr, value: &CStr| {
        // SAFETY: SDL's functions, on the one thread that calls SDL, with
        // terminated strings.
        let taken = unsafe {
            match api.set_hint_with_priority {
                Some(set_with_priority) => set_with_priority(name.as_ptr(), value.as_ptr(), SDL_HINT_OVERRIDE),
                None => (api.set_hint)(name.as_ptr(), value.as_ptr()),
            }
        };
        if !taken {
            tracing::warn!(
                "host pads: SDL refused {}, so it may read a PlayStation pad the HID reader reads too: {}",
                name.to_string_lossy(),
                api.error()
            );
        }
        taken
    };
    for (name, value) in PS_IGNORE_HINTS {
        set(name, value);
    }
    if set(c"SDL_GAMECONTROLLER_IGNORE_DEVICES", &devices) && existing.is_some() {
        // Not the merged value: an `@file` list can carry the user's own
        // comments and lines into a play.log that gets shared.
        tracing::info!("host pads: SDL_GAMECONTROLLER_IGNORE_DEVICES was set, the PlayStation pads are added to it");
    }
}

/// A pad SDL opened, in a slot.
struct Pad {
    id: u32,
    gamepad: Gamepad,
    name: String,
    input: LastInput,
    steam: Option<Sony>,
    raw: Raw,
    /// The speeds being held, and when they were last sent.
    rumble: Option<(Motors, Instant)>,
    triggers: TriggerMotors,
}

/// The motors in a pad's triggers. They are stopped apart from the body's: SDL
/// keeps an end for each pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerMotors {
    /// The pad has none that are ours to drive.
    None,
    Still,
    Running,
}

impl TriggerMotors {
    /// Has `send` (left, right, for how many ms) set the speeds, where there
    /// are motors to set or to stop. Whether SDL took them.
    ///
    /// A stop SDL refuses is sent once more, since no later request may come;
    /// refused again, the motors run to the end of the last [`RUMBLE_HOLD_MS`].
    fn set(&mut self, speeds: (u16, u16), mut send: impl FnMut(u16, u16, u32) -> bool) -> bool {
        let stop = speeds == (0, 0);
        match self {
            TriggerMotors::None => return true,
            TriggerMotors::Still if stop => return true,
            _ => {}
        }
        *self = if stop { TriggerMotors::Still } else { TriggerMotors::Running };
        if stop {
            send(0, 0, 0) || send(0, 0, 0)
        } else {
            send(speeds.0, speeds.1, RUMBLE_HOLD_MS)
        }
    }
}

/// A pad's state as SDL gives it: our button bits, the axes.
#[derive(Clone, Copy, Default, PartialEq)]
struct Raw {
    buttons: u32,
    axes: [i16; AXES],
}

fn buttons_from(mut pressed: impl FnMut(c_int) -> bool) -> u32 {
    BUTTONS
        .iter()
        .filter(|&&(button, _)| pressed(button))
        .fold(0, |all, (_, bit)| all | bit)
}

impl Raw {
    fn read(api: &Api, gamepad: Gamepad) -> Raw {
        // SAFETY: an open gamepad and SDL's button and axis numbers.
        unsafe {
            Raw {
                buttons: buttons_from(|button| (api.get_gamepad_button)(gamepad, button)),
                axes: std::array::from_fn(|axis| (api.get_gamepad_axis)(gamepad, axis as c_int)),
            }
        }
    }

    /// Raw values, no dead zone, as XInput's (`host::convert`): sticks -1
    /// to 1 with up positive (SDL's y is positive down), triggers 0 to 1.
    fn state(&self) -> PadState {
        let [
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
        ] = self.axes.map(f32::from);
        let stick = |v: f32| (v / 32767.0).clamp(-1.0, 1.0);
        let trigger = |v: f32| (v / 32767.0).clamp(0.0, 1.0);
        PadState {
            buttons: self.buttons,
            left_trigger: trigger(left_trigger),
            right_trigger: trigger(right_trigger),
            left_x: stick(left_x),
            left_y: stick(-left_y),
            right_x: stick(right_x),
            right_y: stick(-right_y),
        }
    }

    /// What is down, in [`Packets`]' layout: XInput's button bits, the
    /// triggers past half way above them.
    fn down(&self) -> u32 {
        u32::from(host::xinput_buttons(self.buttons))
            | u32::from(self.axes[4] >= TRIGGER_DOWN) << 16
            | u32::from(self.axes[5] >= TRIGGER_DOWN) << 17
    }
}

// The reopen backoff is adapted from larp-more-better (`e605cbd`, after
// larp-frontier), licensed under GPL-3.0-or-later.

/// When a pad SDL did not open is tried again.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Retry {
    failures: u32,
    at: Instant,
}

/// Pads SDL listed but did not open, each with its next try.
#[derive(Default)]
struct Refused(Vec<(u32, Retry)>);

impl Refused {
    /// Forgets the pads SDL no longer lists: one plugged in again starts afresh.
    fn forget_unlisted(&mut self, listed: &[u32]) {
        self.0.retain(|(id, _)| listed.contains(id));
    }

    /// Whether `id` failed to open and is not due another try at `now`.
    fn waiting(&self, id: u32, now: Instant) -> bool {
        self.0.iter().any(|&(refused, retry)| refused == id && now < retry.at)
    }

    /// Notes another failed open of `id`; returns how many in a row.
    fn failed(&mut self, id: u32, now: Instant) -> u32 {
        let failures = self
            .0
            .iter()
            .find(|(refused, _)| *refused == id)
            .map_or(1, |(_, retry)| retry.failures.saturating_add(1));
        self.opened(id);
        self.0.push((id, Retry { failures, at: now + reopen_wait(failures) }));
        failures
    }

    fn opened(&mut self, id: u32) {
        self.0.retain(|(refused, _)| *refused != id);
    }
}

fn reopen_wait(failures: u32) -> Duration {
    REOPEN_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(REOPEN_MAX)
}

/// What the thread keeps across ticks.
struct Thread<'a> {
    api: Api,
    /// SDL confirmed the required gamepad device notifications are enabled.
    hotplug_events_enabled: bool,
    shared: &'a Shared,
    pads: [Option<Pad>; PADS],
    /// IDs from the last successful enumeration; retain capacity across scans.
    listed: Vec<u32>,
    /// Per slot, the changes of its state seen, a pad coming counting as
    /// one: it only rises, whichever pad is in the slot.
    changes: [u32; PADS],
    /// Last successful enumeration of SDL's device list.
    last_plug_scan: Option<Instant>,
    /// Pads SDL did not open, tried again with a growing wait while it lists them.
    refused: Refused,
    /// SDL refused a rumble (said once).
    rumble_refused: bool,
    /// SDL refused one of the trigger motors (said once).
    trigger_rumble_refused: bool,
}

/// The thread that owns SDL: starts it, tells `ready` how it went, then
/// ticks for as long as the process runs.
fn run(ready: SyncSender<Result<String, String>>, shared: &Shared) {
    let (api, what, hotplug_events_enabled) = match sdl() {
        Ok(started) => started,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let mut thread = Thread {
        api,
        hotplug_events_enabled,
        shared,
        pads: [const { None }; PADS],
        listed: Vec::with_capacity(PADS),
        changes: [0; PADS],
        last_plug_scan: None,
        refused: Refused::default(),
        rumble_refused: false,
        trigger_rumble_refused: false,
    };
    // The first poll sees the pads there are.
    thread.tick();
    if ready.send(Ok(what)).is_err() {
        thread.stop();
        return;
    }
    loop {
        std::thread::sleep(TICK);
        thread.tick();
    }
}

impl Thread<'_> {
    fn tick(&mut self) {
        self.tick_with_clock(Instant::now);
    }

    fn tick_with_clock(&mut self, now: impl Fn() -> Instant) {
        pump();
        // SDL_UpdateGamepads updates joysticks and queues enabled gamepad notifications.
        // SAFETY: SDL's call, on its owning thread.
        unsafe { (self.api.update_gamepads)() };
        let tick_now = now();
        let periodic_due = plug_scan_due(self.last_plug_scan, tick_now, false);
        // The 8 ms fallback handles empty slots. With open pads, one queue query
        // replaces a per-pad SDL_GamepadConnected check on every 1 ms sample.
        let has_open_pads = self.pads.iter().any(Option::is_some);
        let hotplug = self.hotplug_events_enabled
            && (has_open_pads || periodic_due)
            && has_gamepad_events(|first, last| {
                // SAFETY: this SDL thread owns the API and the range is valid.
                unsafe { (self.api.has_events)(first, last) }
            });
        if periodic_due || hotplug {
            if hotplug || !self.hotplug_events_enabled {
                // Enumeration below observes the current device set; discard queued notifications.
                flush_gamepad_events(|first, last| {
                    // SAFETY: this SDL thread owns the API and only gamepad device events are flushed.
                    unsafe { (self.api.flush_events)(first, last) }
                });
            }
            // Retry on the next tick if enumeration failed; timestamp successful scans afterward.
            self.last_plug_scan = self.plug().then(now);
        }
        self.read();
        self.rumble();
    }

    /// Closes the pads that went, opens those that came.
    fn plug(&mut self) -> bool {
        if !self.api.gamepads(&mut self.listed) {
            return false;
        }
        for slot in 0..PADS {
            let Some(pad) = &self.pads[slot] else {
                continue;
            };
            // SAFETY: an open gamepad.
            if self.listed.contains(&pad.id) && unsafe { (self.api.gamepad_connected)(pad.gamepad) }
            {
                continue;
            }
            tracing::info!(slot, "host pads: disconnected: {}", pad.name);
            // SAFETY: an open gamepad, closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
            self.pads[slot] = None;
            lock(&self.shared.pads)[slot] = None;
        }
        self.refused.forget_unlisted(&self.listed);
        let now = Instant::now();
        for &id in &self.listed {
            if self.refused.waiting(id, now) || self.pads.iter().flatten().any(|p| p.id == id) {
                continue;
            }
            let Some(slot) = self.pads.iter().position(Option::is_none) else {
                return true;
            };
            // SAFETY: an id SDL listed.
            let gamepad = unsafe { (self.api.open_gamepad)(id) };
            if gamepad.is_null() {
                let failures = self.refused.failed(id, now);
                if failures == 1 {
                    tracing::warn!(
                        id,
                        "host pads: SDL did not open a pad, trying again: {}",
                        self.api.error()
                    );
                } else {
                    tracing::debug!(
                        id,
                        failures,
                        "host pads: SDL still does not open a pad: {}",
                        self.api.error()
                    );
                }
                continue;
            }
            self.refused.opened(id);
            // SAFETY: an open gamepad; its name or null.
            let name = unsafe { text((self.api.get_gamepad_name)(gamepad)) };
            // SAFETY: this thread owns the opened SDL gamepad.
            let gamepad_type = unsafe { (self.api.get_gamepad_type)(gamepad) };
            // SAFETY: the SDL thread owns this open gamepad.
            let steam = steam_family(unsafe { (self.api.steam_handle)(gamepad) }, gamepad_type);
            let input = input_kind(gamepad_type);
            // A PlayStation pad's triggers are the HID reader's (`super::playstation`),
            // whatever SDL says of one it reads instead.
            // SAFETY: the SDL thread owns this open gamepad.
            let trigger_motors =
                input != LastInput::PlayStationPad && unsafe { self.api.has_trigger_motors(gamepad) };
            tracing::info!(slot, gamepad_type, ?input, trigger_motors, "host pads: connected: {name}");
            let raw = Raw::read(&self.api, gamepad);
            // What was asked of the slot until now was meant for the pad before.
            lock(&self.shared.rumble)[slot] = None;
            self.pads[slot] = Some(Pad {
                id,
                gamepad,
                name,
                input,
                steam,
                raw,
                rumble: None,
                triggers: if trigger_motors { TriggerMotors::Still } else { TriggerMotors::None },
            });
            self.changes[slot] = self.changes[slot].wrapping_add(1);
            lock(&self.shared.pads)[slot] = Some(Snapshot {
                state: raw.state(),
                input,
                steam,
                down: raw.down(),
                changes: self.changes[slot],
            });
        }
        true
    }

    /// The open pads' states into the snapshot.
    fn read(&mut self) {
        let mut changed = [None; PADS];
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let raw = Raw::read(&self.api, pad.gamepad);
            // Steam can attach or detach without a button change or a reconnect.
            // SAFETY: this thread owns the open pad until plug or stop closes it.
            let steam = unsafe {
                let handle = (self.api.steam_handle)(pad.gamepad);
                if handle == 0 {
                    None
                } else {
                    steam_family(handle, (self.api.get_gamepad_type)(pad.gamepad))
                }
            };
            if raw != pad.raw || steam != pad.steam {
                pad.steam = steam;
                pad.raw = raw;
                self.changes[slot] = self.changes[slot].wrapping_add(1);
                changed[slot] = Some(Snapshot {
                    state: raw.state(),
                    input: pad.input,
                    steam,
                    down: raw.down(),
                    changes: self.changes[slot],
                });
            }
        }
        if changed.iter().any(Option::is_some) {
            let mut snapshot = lock(&self.shared.pads);
            for (slot, pad) in changed.into_iter().enumerate() {
                if pad.is_some() {
                    snapshot[slot] = pad;
                }
            }
        }
    }

    /// Sends the speeds the title asked for, and again those held (a request
    /// for an empty slot is dropped, as XInput's fails); 0, 0 stops the body's
    /// motors or the triggers'.
    fn rumble(&mut self) {
        let asked = std::mem::take(&mut *lock(&self.shared.rumble));
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let held = pad
                .rumble
                .filter(|(_, sent)| sent.elapsed() >= RUMBLE_RESEND)
                .map(|(motors, _)| motors);
            let Some(motors @ Motors { low, high, triggers }) = asked[slot].or(held) else {
                continue;
            };
            let stop = (low, high) == (0, 0);
            // SAFETY: an open gamepad.
            let sent = unsafe {
                (self.api.rumble_gamepad)(
                    pad.gamepad,
                    low,
                    high,
                    if stop { 0 } else { RUMBLE_HOLD_MS },
                )
            };
            if !sent && !self.rumble_refused {
                self.rumble_refused = true;
                tracing::warn!(
                    slot,
                    "host pads: SDL refused a rumble, the pad stays still: {}",
                    self.api.error()
                );
            }
            let sent = pad.triggers.set(triggers, |left, right, ms| {
                self.api.rumble_gamepad_triggers.is_some_and(|rumble| {
                    // SAFETY: an open gamepad.
                    unsafe { rumble(pad.gamepad, left, right, ms) }
                })
            });
            if !sent && !self.trigger_rumble_refused {
                self.trigger_rumble_refused = true;
                tracing::warn!(
                    slot,
                    "host pads: SDL refused a rumble of the triggers: {}",
                    self.api.error()
                );
            }
            pad.rumble = (motors != Motors::default()).then(|| (motors, Instant::now()));
        }
    }

    /// Closes the pads and stops SDL.
    fn stop(&mut self) {
        for pad in self.pads.iter_mut().filter_map(Option::take) {
            // SAFETY: an open gamepad, closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
        }
        // SAFETY: SDL's call, on the thread that started it.
        unsafe { (self.api.quit)() };
    }
}

/// The messages of this thread's windows: any window SDL made on it gets
/// them here, as an app's event loop would give them.
fn pump() {
    // SAFETY: room for a message; a message taken is handed on as is.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn no_steam(_: Gamepad) -> u64 { 0 }

    #[test]
    fn steam_routing_requires_both_a_handle_and_a_playstation_family() {
        assert_eq!(steam_family(0, 6), None);
        assert_eq!(steam_family(91, 3), None);
        assert_eq!(steam_family(91, 0), None);
        assert_eq!(steam_family(91, 5), Some(Sony::DualShock4));
        assert_eq!(steam_family(91, 6), Some(Sony::DualSense));
    }

    #[test]
    fn plug_scan_starts_immediately_then_waits_eight_ms() {
        let start = Instant::now();
        assert!(plug_scan_due(None, start, false));
        assert!(!plug_scan_due(
            Some(start),
            start + Duration::from_millis(7),
            false
        ));
        assert!(plug_scan_due(Some(start), start + PLUG_SCAN, false));
    }

    #[test]
    fn gamepad_event_forces_scan_before_interval() {
        let start = Instant::now();
        assert!(plug_scan_due(Some(start), start + TICK, true));
        assert!(!plug_scan_due(Some(start), start + TICK, false));
    }

    #[test]
    fn plug_scan_rate_is_bounded_to_125_per_second() {
        let start = Instant::now();
        let mut last = None;
        let mut scans = 0;
        for ms in 0..1000 {
            let now = start + Duration::from_millis(ms);
            if plug_scan_due(last, now, false) {
                last = Some(now);
                scans += 1;
            }
        }
        assert_eq!(scans, 125);
    }

    #[test]
    fn gamepad_event_ranges_are_configured_checked_and_flushed() {
        let enabled = std::cell::RefCell::new(std::collections::BTreeMap::new());
        assert!(configure_device_events(
            |event, state| {
                enabled.borrow_mut().insert(event, state);
            },
            |event| enabled.borrow().get(&event).copied().unwrap_or(false),
        ));
        assert_eq!(enabled.borrow().len(), 21);
        for event in (0x600..=0x608).chain(0x650..=0x65b) {
            assert_eq!(
                enabled.borrow().get(&event),
                Some(&matches!(event, 0x653..=0x655)),
                "event {event:#x}"
            );
        }

        let incomplete = std::cell::RefCell::new(std::collections::BTreeMap::new());
        assert!(!configure_device_events(
            |event, state| {
                if event != SDL_EVENT_GAMEPAD_REMAPPED {
                    incomplete.borrow_mut().insert(event, state);
                }
            },
            |event| incomplete.borrow().get(&event).copied().unwrap_or(false),
        ));

        assert!(!has_gamepad_events(|_, _| false));

        let mut checked = Vec::new();
        assert!(has_gamepad_events(|first, last| {
            checked.push((first, last));
            true
        }));
        assert_eq!(
            checked,
            [(SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMAPPED)]
        );

        let mut flushed = Vec::new();
        flush_gamepad_events(|first, last| flushed.push((first, last)));
        assert_eq!(
            flushed,
            [(SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMAPPED)]
        );
    }

    /// Compare the old per-scan `to_vec` copy with a retained buffer.
    /// This isolates the caller-side Vec; SDL's own device-list allocation is unchanged.
    /// Run three times: `cargo test --release --locked -p larp-hle --lib gamepad_list_copy_allocation_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual gamepad-list allocation microbenchmark"]
    fn gamepad_list_copy_allocation_benchmark() {
        const SAMPLES: usize = 200_000;
        let ids = [1_u32, 2, 3, 4];
        let started = Instant::now();
        for _ in 0..SAMPLES {
            let copied = ids.to_vec();
            std::hint::black_box(&copied);
        }
        let allocating = started.elapsed();
        let mut reused = Vec::with_capacity(ids.len());
        let started = Instant::now();
        for _ in 0..SAMPLES {
            reused.clear();
            reused.extend_from_slice(&ids);
            std::hint::black_box(&reused);
        }
        let reuse = started.elapsed();
        assert!(reused.capacity() >= ids.len());
        println!(
            "four IDs x {SAMPLES}: to_vec={allocating:?} ({SAMPLES} allocations), retained buffer={reuse:?} (0 loop allocations; capacity reserved before timing)"
        );
    }

    /// Run with `cargo test -p larp-hle --lib hotplug_query_call_count -- --ignored --nocapture`.
    ///
    /// The baseline models the previous per-pad connection-probe loop; the new
    /// path models one gamepad-event-range query. Counts are exact; printed
    /// timings cover mock control flow only, not SDL's native calls.
    #[test]
    #[ignore = "manual hotplug call-count microbenchmark"]
    fn hotplug_query_call_count() {
        const SAMPLES: usize = 200_000;
        for pads in [1, 2, 4] {
            let start = Instant::now();
            let mut old_calls = 0usize;
            let mut is_connected = || {
                old_calls += 1;
                true
            };
            for _ in 0..SAMPLES {
                for _ in 0..pads {
                    let _ = is_connected();
                }
            }
            let old_elapsed = start.elapsed();

            let start = Instant::now();
            let mut new_calls = 0usize;
            for _ in 0..SAMPLES {
                let _ = has_gamepad_events(|_, _| {
                    new_calls += 1;
                    false
                });
            }
            let new_elapsed = start.elapsed();

            println!(
                "pads={pads} samples={SAMPLES} old_gamepad_connected_calls={old_calls} new_event_queries={new_calls} old_mock={old_elapsed:?} new_mock={new_elapsed:?}"
            );
            assert_eq!(old_calls, SAMPLES * pads);
            assert_eq!(new_calls, SAMPLES);
        }
    }

    #[test]
    fn touchpad_click_and_back_both_map_to_view() {
        const SDL_GAMEPAD_BUTTON_BACK: c_int = 4;
        const SDL_GAMEPAD_BUTTON_TOUCHPAD: c_int = 20;

        assert_eq!(buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD), VIEW);
        assert_eq!(buttons_from(|b| b == SDL_GAMEPAD_BUTTON_BACK), VIEW);
        assert_eq!(
            buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD || b == SDL_GAMEPAD_BUTTON_BACK),
            VIEW
        );

        let raw = Raw {
            buttons: buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD),
            axes: [0; AXES],
        };
        assert_eq!(raw.state().buttons, VIEW);
        // XINPUT_GAMEPAD_BACK (0x0020) is reflected in edge-line `down()`.
        assert_eq!(raw.down(), 0x0020);
    }

    #[test]
    fn unmapped_sdl_buttons_do_not_leak_bits() {
        // Guide (5), Misc1 (15), Paddles (16..=19), Misc2+ (21..=25).
        assert_eq!(buttons_from(|b| matches!(b, 5 | 15..=19 | 21..=25)), 0);
        assert_eq!(buttons_from(|b| b == 0 || b == 6 || b == 20), A | MENU | VIEW);
    }

    #[test]
    fn playstation_ignore_hints_follow_dualsense_mode() {
        use super::super::playstation::{Mode, Sony};

        assert!(!should_ignore_playstation(Mode::Off));
        assert!(should_ignore_playstation(Mode::Auto));
        assert!(should_ignore_playstation(Mode::Both));
        assert_eq!(PS_IGNORE_HINTS.len(), 2);

        for entry in PS_IGNORE_DEVICES.split(',') {
            let (vid, pid) = entry.split_once('/').expect("VID/PID pair");
            let vid = u16::from_str_radix(vid.trim_start_matches("0x"), 16).unwrap();
            let pid = u16::from_str_radix(pid.trim_start_matches("0x"), 16).unwrap();
            assert_eq!(vid, 0x054C);
            assert!(Sony::of(vid, pid).is_some(), "unexpected Sony PID in ignore list: {entry}");
            assert_eq!(pair(entry), Some((vid, pid)));
        }
        assert_eq!(plain_pairs(PS_IGNORE_DEVICES).map(|pairs| pairs.len()), Some(5));
    }

    #[test]
    fn the_playstation_pads_join_the_ignore_list_the_user_set() {
        let merged = |existing| {
            build_ignore_devices_hint(existing, |_| panic!("no file is named")).into_string().unwrap()
        };
        // Unset, empty (a variable set empty still outweighs SDL_SetHint) or
        // blank: ours alone.
        assert_eq!(merged(None), PS_IGNORE_DEVICES);
        assert_eq!(merged(Some("")), PS_IGNORE_DEVICES);
        assert_eq!(merged(Some(" \t ")), PS_IGNORE_DEVICES);
        // The user's list is kept as written, after ours.
        assert_eq!(merged(Some("0x1234/0x5678")), format!("{PS_IGNORE_DEVICES},0x1234/0x5678"));
        assert_eq!(
            merged(Some(" 0x057E/0x2009, 0x2DC8/0x6001\n")),
            format!("{PS_IGNORE_DEVICES},0x057E/0x2009, 0x2DC8/0x6001")
        );
        // A pad of ours it lists already, in either case of hex digit, is not
        // added again.
        assert_eq!(
            merged(Some("0x054c/0x0ce6,0x1234/0x5678")),
            "0x054C/0x05C4,0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0DF2,0x054c/0x0ce6,0x1234/0x5678"
        );
        assert_eq!(
            merged(Some("0x54C/0x5C4 0x054C/0x0DF2")),
            "0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x54C/0x5C4 0x054C/0x0DF2"
        );
        assert_eq!(merged(Some(PS_IGNORE_DEVICES)), PS_IGNORE_DEVICES);
        // SDL looks for a lower-case `0x`: to it `0X054C/0X0CE6` names no pad,
        // so all of ours are added.
        assert_eq!(merged(Some("0X054C/0X0CE6")), format!("{PS_IGNORE_DEVICES},0X054C/0X0CE6"));
        // Text that is not only pairs is kept after all of ours, so a pair it
        // leaves unfinished cannot take the `/` of one of ours.
        assert_eq!(merged(Some("0x1234")), format!("{PS_IGNORE_DEVICES},0x1234"));
        assert_eq!(merged(Some("pads: 0x054C/0x0CE6")), format!("{PS_IGNORE_DEVICES},pads: 0x054C/0x0CE6"));
        assert_eq!(merged(Some("0x054C/0x0CE6/0x1234")), format!("{PS_IGNORE_DEVICES},0x054C/0x0CE6/0x1234"));
    }

    #[test]
    fn an_ignore_list_in_a_file_is_merged_in_place_of_its_name() {
        // `@` and a path: SDL reads the list from that file.
        let file = |path: &str| {
            assert_eq!(path, r"C:\pads.txt");
            Some("0x054C/0x05C4\r\n0x1234/0x5678\r\n".to_owned())
        };
        assert_eq!(
            build_ignore_devices_hint(Some(r"@C:\pads.txt"), file).to_str().unwrap(),
            "0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x054C/0x0DF2,0x054C/0x05C4\r\n0x1234/0x5678"
        );
        // A file that cannot be read gives SDL no list: ours alone.
        assert_eq!(build_ignore_devices_hint(Some("@missing.txt"), |_| None).to_str().unwrap(), PS_IGNORE_DEVICES);
        // SDL reads a file's text up to a NUL.
        assert_eq!(
            build_ignore_devices_hint(Some("@pads.txt"), |_| Some("0x1234/0x5678\0 0x2DC8/0x6001".to_owned()))
                .to_str()
                .unwrap(),
            format!("{PS_IGNORE_DEVICES},0x1234/0x5678")
        );
        // Only a value that starts with `@` names a file.
        assert_eq!(
            build_ignore_devices_hint(Some(" @pads.txt"), |_| panic!("not a file")).to_str().unwrap(),
            format!("{PS_IGNORE_DEVICES},@pads.txt")
        );
    }

    #[test]
    fn an_sdl3_dll_without_set_hint_with_priority_is_still_used() {
        unsafe extern "system" fn export() -> isize { 0 }
        fn without(missing: &'static CStr) -> impl Fn(&CStr) -> Result<Export, String> {
            move |name: &CStr| if name == missing { Err("not exported".into()) } else { Ok(export as Export) }
        }
        let api = Api::bind(without(c"SDL_SetHintWithPriority")).expect("not needed");
        assert!(api.set_hint_with_priority.is_none());
        assert!(Api::bind(without(c"SDL_SetHint")).is_err(), "needed");
        assert!(Api::bind(|_| Ok(export as Export)).unwrap().set_hint_with_priority.is_some());
    }

    #[test]
    fn refused_pads_are_tried_again_with_a_growing_wait() {
        let start = Instant::now();
        let mut refused = Refused::default();
        assert!(!refused.waiting(7, start));
        assert_eq!(refused.failed(7, start), 1);
        assert!(refused.waiting(7, start));
        assert!(refused.waiting(7, start + REOPEN_FIRST - Duration::from_millis(1)));
        assert!(!refused.waiting(7, start + REOPEN_FIRST));
        assert!(!refused.waiting(8, start), "another pad is not held back");
        let later = start + REOPEN_FIRST;
        assert_eq!(refused.failed(7, later), 2);
        assert!(refused.waiting(7, later + REOPEN_FIRST));
        assert!(!refused.waiting(7, later + REOPEN_FIRST * 2));
        refused.opened(7);
        assert!(!refused.waiting(7, later));
        // Unplugged and plugged in again, a pad starts afresh.
        refused.failed(7, later);
        refused.failed(7, later);
        refused.forget_unlisted(&[8]);
        assert!(!refused.waiting(7, later));
        assert_eq!(refused.failed(7, later), 1);
    }

    #[test]
    fn reopen_wait_doubles_up_to_its_cap() {
        assert_eq!(reopen_wait(1), REOPEN_FIRST);
        assert_eq!(reopen_wait(2), REOPEN_FIRST * 2);
        assert_eq!(reopen_wait(3), REOPEN_FIRST * 4);
        assert_eq!(reopen_wait(5), REOPEN_MAX);
        assert_eq!(reopen_wait(u32::MAX), REOPEN_MAX);
    }

    #[test]
    fn a_pad_sdl_did_not_open_is_opened_on_a_later_try() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static OPENS: Cell<u32> = const { Cell::new(0) };
            static CONNECTION_CHECKS: Cell<usize> = const { Cell::new(0) };
            static EVENT_CHECKS: Cell<usize> = const { Cell::new(0) };
            static HOTPLUG: Cell<bool> = const { Cell::new(false) };
        }
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: the wrapper passes valid space for the count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        // The first open fails, as one does while Windows still sets a pad up.
        unsafe extern "C" fn open(id: u32) -> Gamepad {
            OPENS.set(OPENS.get() + 1);
            if OPENS.get() == 1 {
                std::ptr::null_mut()
            } else {
                std::ptr::without_provenance_mut(id as usize)
            }
        }
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTION_CHECKS.set(CONNECTION_CHECKS.get() + 1);
            CONNECTED.with_borrow(|ids| ids.contains(&(pad.addr() as u32)))
        }
        unsafe extern "C" fn gamepad_type(_: Gamepad) -> c_int { 3 }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        // The test owns CONNECTED's storage; SDL's free must leave it intact.
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn set_event_enabled(_: u32, _: bool) {}
        unsafe extern "C" fn event_enabled(event: u32) -> bool {
            matches!(event, SDL_EVENT_GAMEPAD_ADDED..=SDL_EVENT_GAMEPAD_REMAPPED)
        }
        unsafe extern "C" fn has_events(_: u32, _: u32) -> bool {
            EVENT_CHECKS.set(EVENT_CHECKS.get() + 1);
            HOTPLUG.get()
        }
        unsafe extern "C" fn flush_events(_: u32, _: u32) {
            HOTPLUG.set(false);
        }
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn button(_: Gamepad, _: c_int) -> bool { false }
        unsafe extern "C" fn axis(_: Gamepad, _: c_int) -> i16 { 0 }
        unsafe extern "C" fn rumble(_: Gamepad, _: u16, _: u16, _: u32) -> bool { true }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            set_event_enabled, event_enabled, has_events, flush_events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            steam_handle: no_steam,
            get_gamepad_type: gamepad_type, get_gamepad_button: button,
            get_gamepad_axis: axis, rumble_gamepad: rumble, set_hint_with_priority: None,
            get_gamepad_properties: None, get_boolean_property: None, rumble_gamepad_triggers: None,
        };
        let shared = Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) };
        let mut thread = Thread {
            api,
            hotplug_events_enabled: false,
            shared: &shared,
            pads: [const { None }; PADS],
            listed: Vec::with_capacity(PADS),
            changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(),
            rumble_refused: false,
            trigger_rumble_refused: false,
        };
        CONNECTED.with_borrow_mut(|v| *v = vec![21]);
        thread.tick();
        assert_eq!(EVENT_CHECKS.get(), 0, "disabled event notifications use periodic scans");
        assert!(lock(&shared.pads)[0].is_none(), "the first open failed");
        // Keep this deterministic if a slow runner delays the next tick past 500ms.
        thread.refused.0[0].1.at = Instant::now() + Duration::from_secs(60);
        thread.last_plug_scan = None;
        thread.tick();
        assert_eq!(OPENS.get(), 1, "not tried again before its wait is over");
        // The wait is over.
        thread.refused.0[0].1.at = Instant::now();
        thread.last_plug_scan = None;
        thread.tick();
        assert_eq!(OPENS.get(), 2);
        assert!(lock(&shared.pads)[0].is_some(), "the pad is opened on the later try");
        assert!(thread.refused.0.is_empty());
    }

    #[test]
    fn nintendo_prompts_accept_switch_pro_and_paired_joycons_only() {
        for kind in [5, 6] {
            assert_eq!(input_kind(kind), LastInput::PlayStationPad, "SDL type {kind}");
        }
        for kind in [7, 10] {
            assert_eq!(input_kind(kind), LastInput::NintendoPad);
        }
        // Individual Joy-Cons (8/9) and GameCube (11) have different layouts.
        for kind in [-1, 0, 1, 2, 3, 4, 8, 9, 11, 12, 255, c_int::MAX] {
            assert_eq!(input_kind(kind), LastInput::Pad, "SDL type {kind}");
        }
    }


    #[test]
    fn nintendo_identity_follows_hotplug_state_changes_and_slot_reuse() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static STEAM: Cell<u64> = const { Cell::new(0) };
            static LEFT_X: Cell<i16> = const { Cell::new(0) };
            static SCANS: Cell<usize> = const { Cell::new(0) };
            static CONNECTION_CHECKS: Cell<usize> = const { Cell::new(0) };
            static EVENT_CHECKS: Cell<usize> = const { Cell::new(0) };
            static HOTPLUG: Cell<bool> = const { Cell::new(false) };
        }
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            SCANS.set(SCANS.get() + 1);
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: the wrapper passes valid space for the count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        unsafe extern "C" fn open(id: u32) -> Gamepad {
            // Fake handles are IDs; no stub dereferences them.
            std::ptr::without_provenance_mut(id as usize)
        }
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTION_CHECKS.set(CONNECTION_CHECKS.get() + 1);
            CONNECTED.with_borrow(|ids| ids.contains(&(pad.addr() as u32)))
        }
        unsafe extern "C" fn steam_handle(_: Gamepad) -> u64 { STEAM.get() }
        unsafe extern "C" fn gamepad_type(pad: Gamepad) -> c_int {
            match pad.addr() { 20 => 7, 23 => 10, 21 => 3, 24 => 6, _ => 0 }
        }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        // The test owns CONNECTED's storage; SDL's free must leave it intact.
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn set_event_enabled(_: u32, _: bool) {}
        unsafe extern "C" fn event_enabled(event: u32) -> bool {
            matches!(event, SDL_EVENT_GAMEPAD_ADDED..=SDL_EVENT_GAMEPAD_REMAPPED)
        }
        unsafe extern "C" fn has_events(_: u32, _: u32) -> bool {
            EVENT_CHECKS.set(EVENT_CHECKS.get() + 1);
            HOTPLUG.get()
        }
        unsafe extern "C" fn flush_events(_: u32, _: u32) {
            HOTPLUG.set(false);
        }
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn button(_: Gamepad, button: c_int) -> bool { button == 0 }
        unsafe extern "C" fn axis(_: Gamepad, axis: c_int) -> i16 {
            if axis == 0 { LEFT_X.get() } else { 0 }
        }
        unsafe extern "C" fn rumble(_: Gamepad, _: u16, _: u16, _: u32) -> bool { true }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            set_event_enabled, event_enabled, has_events, flush_events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            steam_handle,
            get_gamepad_type: gamepad_type, get_gamepad_button: button,
            get_gamepad_axis: axis, rumble_gamepad: rumble, set_hint_with_priority: None,
            get_gamepad_properties: None, get_boolean_property: None, rumble_gamepad_triggers: None,
        };
        let shared = Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) };
        let mut thread = Thread {
            api,
            hotplug_events_enabled: true,
            shared: &shared,
            pads: [const { None }; PADS],
            listed: Vec::with_capacity(PADS),
            changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(),
            rumble_refused: false,
            trigger_rumble_refused: false,
        };
        let connect = |ids: &[u32]| {
            CONNECTED.with_borrow_mut(|v| *v = ids.to_vec());
            HOTPLUG.set(true);
        };
        let start = Instant::now();
        let listed_capacity = thread.listed.capacity();
        assert!(
            listed_capacity >= PADS,
            "the SDL thread reserves the common pad count before its first scan"
        );
        connect(&[20, 21]); // Switch Pro alongside Xbox
        thread.tick_with_clock(|| start);
        assert_eq!(SCANS.get(), 1);
        assert_eq!(
            thread.listed,
            [20, 21],
            "the first scan copies the current SDL IDs"
        );
        assert_eq!(
            thread.listed.capacity(),
            listed_capacity,
            "the first scan uses the preallocated ID buffer"
        );
        assert_eq!(EVENT_CHECKS.get(), 1, "the initial scan checks queued device events");
        let connection_checks = CONNECTION_CHECKS.get();
        let event_checks = EVENT_CHECKS.get();
        thread.tick_with_clock(|| start + TICK);
        assert_eq!(SCANS.get(), 1, "connected pads don't force enumeration");
        assert_eq!(
            CONNECTION_CHECKS.get(),
            connection_checks,
            "1 ms sampling does not probe each open pad"
        );
        assert_eq!(
            EVENT_CHECKS.get(),
            event_checks + 1,
            "one gamepad event-range query replaces per-pad connection probes"
        );
        let first = *lock(&shared.pads);
        assert_eq!(first[0].unwrap().input, LastInput::NintendoPad);
        assert_eq!(first[1].unwrap().input, LastInput::Pad);
        assert_eq!(first[0].unwrap().state.buttons, A, "south keeps its positional binding");
        let checks_before_disconnect = CONNECTION_CHECKS.get();
        connect(&[21]);
        thread.tick_with_clock(|| start + TICK * 2);
        assert_eq!(SCANS.get(), 2, "device removal notification forces a scan");
        assert_eq!(
            thread.listed,
            [21],
            "the next scan replaces removed IDs in the reused buffer"
        );
        assert_eq!(
            thread.listed.capacity(),
            listed_capacity,
            "repeated enumeration reuses the thread-owned ID buffer"
        );
        assert_eq!(
            CONNECTION_CHECKS.get(),
            checks_before_disconnect + 1,
            "only the still-listed handle needs a connection check"
        );
        assert!(lock(&shared.pads)[0].is_none());
        connect(&[23, 21]); // combined Joy-Con pair reuses the vacant slot
        thread.tick();
        let paired = *lock(&shared.pads);
        assert_eq!(paired[0].unwrap().input, LastInput::NintendoPad);
        assert_eq!(paired[0].unwrap().state.buttons, A);
        assert_eq!(paired[1].unwrap().input, LastInput::Pad);
        LEFT_X.set(16_000);
        thread.tick(); // a changed state keeps the identity in the next snapshot
        let moved = lock(&shared.pads)[0].unwrap();
        assert!(moved.state.left_x > 0.4);
        assert_eq!(moved.input, LastInput::NintendoPad);
        assert!(moved.changes > paired[0].unwrap().changes);
        connect(&[21]);
        thread.tick();
        assert!(lock(&shared.pads)[0].is_none());
        connect(&[22]); // unknown replacement must not inherit Nintendo prompts
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().input, LastInput::Pad);
        assert!(lock(&shared.pads)[1].is_none());
        connect(&[24]);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, None);
        STEAM.set(91);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, Some(Sony::DualSense));
        STEAM.set(0);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, None);
        thread.stop();
    }

    /// The title's trigger levels reach the triggers of the pads SDL knows
    /// motors of, and no other pad's: they are held, stopped apart from the
    /// body's, and gone with the pad.
    #[test]
    fn trigger_motors_run_on_pads_that_have_them_and_stop_apart_from_the_body() {
        use std::cell::{Cell, RefCell};
        /// An Xbox Series pad, an Xbox 360 pad, a DualSense that SDL reads, and
        /// the Series pad that comes in the first one's place.
        const SERIES: u32 = 31;
        const X360: u32 = 32;
        const DUALSENSE: u32 = 33;
        const NEXT_SERIES: u32 = 34;
        type Sent = (u32, u16, u16, u32);
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static BODY: RefCell<Vec<Sent>> = const { RefCell::new(Vec::new()) };
            static TRIGGERS: RefCell<Vec<Sent>> = const { RefCell::new(Vec::new()) };
            static REFUSALS: Cell<u32> = const { Cell::new(0) };
        }
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn set_event_enabled(_: u32, _: bool) {}
        unsafe extern "C" fn event_enabled(_: u32) -> bool { false }
        unsafe extern "C" fn has_events(_: u32, _: u32) -> bool { false }
        unsafe extern "C" fn flush_events(_: u32, _: u32) {}
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: the wrapper passes valid space for the count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        // Fake handles are IDs; no stub dereferences them.
        fn id(pad: Gamepad) -> u32 { pad.addr() as u32 }
        unsafe extern "C" fn open(id: u32) -> Gamepad { std::ptr::without_provenance_mut(id as usize) }
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTED.with_borrow(|ids| ids.contains(&id(pad)))
        }
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        // SDL_GAMEPAD_TYPE_XBOX360 (2), _XBOXONE (3) and _PS5 (6).
        unsafe extern "C" fn gamepad_type(pad: Gamepad) -> c_int {
            match id(pad) { X360 => 2, DUALSENSE => 6, _ => 3 }
        }
        unsafe extern "C" fn button(_: Gamepad, _: c_int) -> bool { false }
        unsafe extern "C" fn axis(_: Gamepad, _: c_int) -> i16 { 0 }
        unsafe extern "C" fn body(pad: Gamepad, low: u16, high: u16, ms: u32) -> bool {
            BODY.with_borrow_mut(|sent| sent.push((id(pad), low, high, ms)));
            true
        }
        // The pad's ID stands for its properties. The DualSense claims motors too.
        unsafe extern "C" fn properties(pad: Gamepad) -> u32 { id(pad) }
        unsafe extern "C" fn property(of: u32, name: *const c_char, default: bool) -> bool {
            // SAFETY: the caller's terminated name.
            if unsafe { CStr::from_ptr(name) } != c"SDL.joystick.cap.trigger_rumble" { return default; }
            of != X360
        }
        unsafe extern "C" fn triggers(pad: Gamepad, left: u16, right: u16, ms: u32) -> bool {
            TRIGGERS.with_borrow_mut(|sent| sent.push((id(pad), left, right, ms)));
            REFUSALS.replace(REFUSALS.get().saturating_sub(1)) == 0
        }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            set_event_enabled, event_enabled, has_events, flush_events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            steam_handle: no_steam,
            get_gamepad_type: gamepad_type, get_gamepad_button: button,
            get_gamepad_axis: axis, rumble_gamepad: body, set_hint_with_priority: None,
            get_gamepad_properties: Some(properties), get_boolean_property: Some(property),
            rumble_gamepad_triggers: Some(triggers),
        };
        let shared = Arc::new(Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) });
        let mut thread = Thread {
            api,
            hotplug_events_enabled: false,
            shared: &shared,
            pads: [const { None }; PADS],
            listed: Vec::with_capacity(PADS),
            changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(),
            rumble_refused: false,
            trigger_rumble_refused: false,
        };
        // The levels as the hub hands them on.
        let mut ask = Sdl { shared: shared.clone(), packets: Packets::default(), steam: [None; PADS] }.rumbler();
        let both = |low, high, left, right| Motors { low, high, triggers: (left, right) };
        let sent = || (BODY.take(), TRIGGERS.take());

        CONNECTED.set(vec![SERIES, X360, DUALSENSE]);
        thread.tick();
        assert_eq!(sent(), (vec![], vec![]), "nothing was asked");

        // All four levels, on the pad that has four motors.
        for slot in 0..3 {
            ask(slot, both(1, 2, 3, 4));
        }
        thread.tick();
        let on_every_body = [SERIES, X360, DUALSENSE].map(|pad| (pad, 1, 2, RUMBLE_HOLD_MS)).to_vec();
        assert_eq!(sent(), (on_every_body, vec![(SERIES, 3, 4, RUMBLE_HOLD_MS)]));

        // The body stops, the triggers go on, and are sent again before SDL ends them.
        for slot in 1..3 {
            ask(slot, Motors::default());
        }
        ask(0, both(0, 0, 3, 4));
        thread.tick();
        sent();
        let last_sent = |thread: &mut Thread, at| {
            thread.pads[0].as_mut().unwrap().rumble.as_mut().expect("held").1 = at;
        };
        last_sent(&mut thread, Instant::now() + Duration::from_secs(60));
        thread.tick();
        assert_eq!(sent(), (vec![], vec![]), "not due yet");
        last_sent(&mut thread, Instant::now().checked_sub(RUMBLE_RESEND).expect("a second of uptime"));
        thread.tick();
        assert_eq!(sent().1, [(SERIES, 3, 4, RUMBLE_HOLD_MS)]);

        // A refused stop is sent once more, and a pad that is still is left alone.
        ask(0, Motors::default());
        REFUSALS.set(1);
        thread.tick();
        assert_eq!(sent().1, [(SERIES, 0, 0, 0); 2]);
        assert!(thread.pads[0].as_ref().unwrap().rumble.is_none(), "nothing is held");
        ask(0, both(5, 0, 0, 0));
        thread.tick();
        assert_eq!(sent(), (vec![(SERIES, 5, 0, RUMBLE_HOLD_MS)], vec![]));

        // What was asked of a pad does not go to the one that comes in its place.
        ask(0, both(1, 2, 3, 4));
        CONNECTED.set(vec![NEXT_SERIES]);
        thread.last_plug_scan = None;
        thread.tick();
        assert_eq!(thread.pads[0].as_ref().unwrap().id, NEXT_SERIES);
        assert_eq!(sent(), (vec![], vec![]));
        ask(0, both(0, 0, 0, 9));
        thread.tick();
        assert_eq!(sent().1, [(NEXT_SERIES, 0, 9, RUMBLE_HOLD_MS)]);
    }
}
