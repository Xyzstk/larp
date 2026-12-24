//! The mouse's raw input on a thread of its own (`mouse_raw_thread = 1` in
//! `controls.ini`, or `LARP_MOUSE_RAW_THREAD=1`; off by default).
//!
//! Without it, `WM_INPUT` goes to the title's window, and the title takes
//! that window's messages once a frame. A mouse reports every 1 ms or so,
//! but its counts reach the direct camera (`crate::mousehook`) only when the
//! title next empties its queue, so how much motion a frame's look gets
//! depends on where that falls against the look: one frame can get none and
//! the next two frames' worth, which at 20-30 fps is a visible stall and
//! jump while turning steadily.
//!
//! Here a message-only window on its own thread is registered for the
//! mouse with `RIDEV_INPUTSINK`, so each report is read the moment it
//! arrives. Each `WM_INPUT` goes through the same handling as before
//! ([`super::handle_window_message`], for the window that holds the
//! capture), only while the mouse is captured; buttons, the wheel and the
//! pointer keep coming to the title's window as before. The process has one
//! raw mouse registration: while this thread holds it the title's window is
//! not registered ([`super::os_register_raw_mouse`]). Once a second the
//! thread checks it still holds it; if another part of the process (a mod)
//! took it, the thread stops and the title's window is registered again on
//! its next message, as without this switch. When the thread stops for any
//! other reason, it removes the registration only if it is still its own.
//!
//! Start-up is a handoff ([`Handoff`]): [`start`] waits up to half a second
//! for the thread, and the thread registers only while [`start`] still
//! waits. Once [`start`] has gone on without it, a thread that gets ready
//! late closes its window and never takes the mouse from the game window.
//!
//! The idea and the ownership check follow VODKA (`mouselook.rs`,
//! `start_raw_input_thread`), adapted to this module's capture handling.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::{
    GetRegisteredRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// The thread holds the mouse's raw input now.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The ownership check's timer on the thread's window, and its period.
const OWNER_TIMER: usize = 1;
const OWNER_CHECK_MS: u32 = 1000;
/// How long [`start`] waits for the thread to hold the mouse.
const START_WAIT: Duration = Duration::from_millis(500);

/// Where the start-up between [`start`] and the thread stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// The thread is getting its window ready; [`start`] waits.
    Starting,
    /// [`start`] stopped waiting: the thread must not register any more.
    Abandoned,
    /// The thread holds the mouse.
    Registered,
    /// The thread could not get ready or could not register; why.
    Failed(String),
}

/// What [`Handoff::wait`] found.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Registered,
    Failed(String),
    /// The thread was not done in time; it will not register later.
    TimedOut,
}

/// The start-up handoff between [`start`] and the thread. The thread
/// registers the mouse under this lock, and only while the phase is still
/// [`Phase::Starting`]; [`start`] gives up under the same lock. So either
/// the registration happens while [`start`] waits and [`start`] sees it, or
/// [`start`] has given up and the registration never happens.
struct Handoff {
    phase: Mutex<Phase>,
    changed: Condvar,
}

impl Handoff {
    fn new() -> Self {
        Self { phase: Mutex::new(Phase::Starting), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`start`]'s side: waits up to `timeout` for the thread's outcome. A
    /// thread that is not done by then is told to give up. A registration
    /// under way when the time runs out holds the lock, so it finishes and
    /// its outcome is the one taken.
    fn wait(&self, timeout: Duration) -> Outcome {
        let guard = self.lock();
        let (mut phase, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |p| *p == Phase::Starting)
            .unwrap_or_else(|e| e.into_inner());
        let outcome = match &*phase {
            Phase::Registered => Outcome::Registered,
            Phase::Failed(why) => Outcome::Failed(why.clone()),
            Phase::Starting | Phase::Abandoned => Outcome::TimedOut,
        };
        if outcome == Outcome::TimedOut {
            *phase = Phase::Abandoned;
        }
        outcome
    }

    /// The thread's side: runs `register` only if [`start`] still waits,
    /// with the lock held, and records its outcome. `None`: [`start`] had
    /// already gone on, and nothing ran.
    fn register(&self, register: impl FnOnce() -> Result<(), String>) -> Option<bool> {
        let mut phase = self.lock();
        if *phase != Phase::Starting {
            return None;
        }
        let ok = match register() {
            Ok(()) => {
                *phase = Phase::Registered;
                true
            }
            Err(why) => {
                *phase = Phase::Failed(why);
                false
            }
        };
        drop(phase);
        self.changed.notify_all();
        Some(ok)
    }

    /// The thread's side, when it cannot get as far as registering.
    fn fail(&self, why: String) {
        let mut phase = self.lock();
        if *phase == Phase::Starting {
            *phase = Phase::Failed(why);
        }
        drop(phase);
        self.changed.notify_all();
    }
}

/// Whether the raw-input thread holds the mouse's raw input now.
pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Where the process's mouse raw input goes, against the thread's window.
#[derive(Debug, PartialEq, Eq)]
enum MouseOwner {
    Ours,
    /// Another window (0: no window, the input follows the focus).
    Other(usize),
    Unregistered,
}

/// The owner of the generic-desktop mouse (page 1, usage 2) among
/// `(page, usage, target window)` registrations.
fn mouse_owner(devices: &[(u16, u16, usize)], ours: usize) -> MouseOwner {
    match devices.iter().find(|&&(page, usage, _)| page == 0x01 && usage == 0x02) {
        Some(&(_, _, target)) if target == ours => MouseOwner::Ours,
        Some(&(_, _, target)) => MouseOwner::Other(target),
        None => MouseOwner::Unregistered,
    }
}

/// The process's raw-input registrations (`None`: they could not be read).
fn registered() -> Option<Vec<(u16, u16, usize)>> {
    let mut list = vec![RAWINPUTDEVICE { usUsagePage: 0, usUsage: 0, dwFlags: 0, hwndTarget: std::ptr::null_mut() }; 8];
    for _ in 0..3 {
        let mut count = list.len() as u32;
        // SAFETY: `list` has room for `count` entries of the size given.
        let got = unsafe {
            GetRegisteredRawInputDevices(list.as_mut_ptr(), &mut count, size_of::<RAWINPUTDEVICE>() as u32)
        };
        if got != u32::MAX {
            list.truncate(got as usize);
            return Some(list.iter().map(|d| (d.usUsagePage, d.usUsage, d.hwndTarget as usize)).collect());
        }
        if count as usize <= list.len() {
            return None;
        }
        list.resize(count as usize, list[0]);
    }
    None
}

/// Whether the thread still holds the mouse; logs who took it otherwise.
/// An unreadable list keeps the thread (no registration fight on a guess).
fn still_ours(ours: usize) -> bool {
    let Some(devices) = registered() else { return true };
    match mouse_owner(&devices, ours) {
        MouseOwner::Ours => true,
        owner => {
            tracing::warn!(
                ?owner,
                "mouse: another part of the process took the raw mouse input; the raw-input thread stops and the game window reads the mouse again"
            );
            false
        }
    }
}

/// Whether a stopping thread removes the mouse registration: only when the
/// list says it is still its own. One another part of the process took is
/// that part's; with an unreadable list nothing is removed on a guess (the
/// game window's next registration replaces ours anyway).
fn release_on_stop(devices: Option<&[(u16, u16, usize)]>, ours: usize) -> bool {
    devices.is_some_and(|d| mouse_owner(d, ours) == MouseOwner::Ours)
}

/// The window a `WM_INPUT` of the thread is handled for: the one holding
/// the capture, and none while the mouse is not captured (focus lost, F10,
/// the map), so the thread's input then turns nothing.
fn forward_target(captured: bool, capture_hwnd: usize) -> Option<usize> {
    (captured && capture_hwnd != 0).then_some(capture_hwnd)
}

/// A `WM_INPUT` of the thread, handled as if it had come to the window that
/// holds the capture ([`forward_target`]). `false`: the mouse is not
/// captured, and the packet turns nothing.
pub(super) fn forward_input(wparam: usize, lparam: isize) -> bool {
    let Some(target) = forward_target(super::is_captured(), super::capture_hwnd()) else {
        return false;
    };
    let _ = std::panic::catch_unwind(|| super::handle_window_message(target as HWND, wm::WM_INPUT, wparam, lparam));
    true
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    if msg == wm::WM_INPUT {
        forward_input(wparam, lparam);
    }
    // SAFETY: `WM_INPUT` must reach `DefWindowProcW` so the system frees its data.
    unsafe { wm::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Registers the mouse to the thread's window. The game window's
/// registration lock is held for the flag and the call, so the game window
/// can neither register between them nor count itself registered on a flag
/// that is then taken back. A failed call changes no registration: a game
/// window that was registered stays registered.
fn take_mouse(hwnd: HWND) -> Result<(), String> {
    take_with(|| {
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
        // SAFETY: one device entry for this thread's window.
        if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
            return Err(format!("RegisterRawInputDevices: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    })
}

/// [`take_mouse`] around the system's call (`register`): the lock, and the
/// flag set before the call and taken back when it fails.
pub(super) fn take_with(register: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let _windows = super::RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
    ACTIVE.store(true, Ordering::Release);
    let taken = register();
    if taken.is_err() {
        ACTIVE.store(false, Ordering::Release);
    }
    taken
}

/// Gives the mouse back when the thread stops: removes the registration
/// if it is still the thread's own ([`release_on_stop`]), clears the flag,
/// and lets the game window register again on its next message. Under the
/// game window's registration lock, as [`take_mouse`].
fn hand_back(hwnd: HWND) {
    hand_back_with(hwnd as usize, registered, || {
        let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_REMOVE, hwndTarget: std::ptr::null_mut() };
        // SAFETY: one device entry; removing takes no target window.
        unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) };
    });
}

/// [`hand_back`] around the system's calls: `registered` reads the
/// process's registrations and `remove` takes the mouse's away, both with
/// the lock held. `ours` is the thread's window.
pub(super) fn hand_back_with(
    ours: usize,
    registered: impl FnOnce() -> Option<Vec<(u16, u16, usize)>>,
    remove: impl FnOnce(),
) {
    let mut windows = super::RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
    if release_on_stop(registered().as_deref(), ours) {
        remove();
    }
    ACTIVE.store(false, Ordering::Release);
    // While the thread held the mouse a window only counted itself
    // registered; now it registers for real.
    *windows = 0;
}

/// Closes the thread's window (and its timer, once set).
fn close(hwnd: HWND, timer: bool) {
    // SAFETY: this thread's timer and window.
    unsafe {
        if timer {
            wm::KillTimer(hwnd, OWNER_TIMER);
        }
        wm::DestroyWindow(hwnd);
    }
}

/// Makes the window, registers the mouse to it if [`start`] still waits
/// ([`Handoff::register`]) and runs its messages until the mouse is taken
/// from it.
fn run(handoff: &Handoff) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: this thread only; it reads a few bytes a millisecond, so a
    // busy CPU should not delay it behind the title's workers.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let class: Vec<u16> = "LarpRawMouse\0".encode_utf16().collect();
    // SAFETY: null asks for this executable's module.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = wm::WNDCLASSEXW {
        cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    // SAFETY: a filled class with a static procedure and a NUL-ended name.
    // An existing class (a second start) is fine.
    unsafe { wm::RegisterClassExW(&wc) };
    // SAFETY: a message-only window of this thread.
    let hwnd = unsafe {
        wm::CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            wm::HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        handoff.fail(format!("CreateWindowExW: {}", std::io::Error::last_os_error()));
        return;
    }
    // SAFETY: a timer on this thread's own window.
    if unsafe { wm::SetTimer(hwnd, OWNER_TIMER, OWNER_CHECK_MS, None) } == 0 {
        handoff.fail(format!("SetTimer: {}", std::io::Error::last_os_error()));
        close(hwnd, false);
        return;
    }
    match handoff.register(|| take_mouse(hwnd)) {
        Some(true) => {}
        Some(false) => {
            close(hwnd, true);
            return;
        }
        None => {
            tracing::info!(
                "mouse: the raw-input thread was ready only after the game window took the mouse; it stops without registering"
            );
            close(hwnd, true);
            return;
        }
    }
    // SAFETY: a zeroed MSG is a valid out value.
    let mut msg: wm::MSG = unsafe { std::mem::zeroed() };
    // SAFETY: the message loop of this thread's window.
    while unsafe { wm::GetMessageW(&mut msg, hwnd, 0, 0) } > 0 {
        if msg.message == wm::WM_TIMER && msg.wParam == OWNER_TIMER {
            if !still_ours(hwnd as usize) {
                break;
            }
            continue;
        }
        // SAFETY: a message this loop just took.
        unsafe { wm::DispatchMessageW(&msg) };
    }
    hand_back(hwnd);
    close(hwnd, true);
}

/// Starts the thread once and waits up to half a second for it to hold
/// the mouse; logs the outcome. Without it the game window reads the mouse,
/// and a thread that gets ready later does not take it.
pub(super) fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let handoff = Arc::new(Handoff::new());
        let theirs = Arc::clone(&handoff);
        match std::thread::Builder::new().name("larp-raw-mouse".into()).spawn(move || run(&theirs)) {
            Ok(_) => match handoff.wait(START_WAIT) {
                Outcome::Registered => tracing::info!(
                    "mouse: raw input read on its own thread (mouse_raw_thread / LARP_MOUSE_RAW_THREAD)"
                ),
                Outcome::Failed(why) => {
                    tracing::warn!(why, "mouse: no raw-input thread; the game window reads the mouse")
                }
                Outcome::TimedOut => tracing::warn!(
                    "mouse: the raw-input thread did not start in time; the game window reads the mouse, and the thread will not take it later"
                ),
            },
            Err(e) => tracing::warn!(error = %e, "mouse: no raw-input thread; the game window reads the mouse"),
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::{Handoff, MouseOwner, Outcome, forward_target, mouse_owner, release_on_stop};

    #[test]
    fn the_mouse_owner_is_read_from_the_mouse_entry_only() {
        let ours = 0x1234;
        assert_eq!(mouse_owner(&[], ours), MouseOwner::Unregistered);
        assert_eq!(mouse_owner(&[(0x01, 0x06, ours)], ours), MouseOwner::Unregistered, "a keyboard is not the mouse");
        assert_eq!(mouse_owner(&[(0x01, 0x06, 0x99), (0x01, 0x02, ours)], ours), MouseOwner::Ours);
        assert_eq!(mouse_owner(&[(0x01, 0x02, 0x99)], ours), MouseOwner::Other(0x99));
        assert_eq!(mouse_owner(&[(0x01, 0x02, 0)], ours), MouseOwner::Other(0));
        assert_eq!(mouse_owner(&[(0x0d, 0x02, ours)], ours), MouseOwner::Unregistered, "another usage page");
    }

    /// A thread that gets ready after a delay, but within the wait, holds
    /// the mouse and the caller sees it.
    #[test]
    fn a_thread_ready_within_the_wait_registers() {
        let handoff = Arc::new(Handoff::new());
        let theirs = Arc::clone(&handoff);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            theirs.register(|| Ok(()))
        });
        assert_eq!(handoff.wait(Duration::from_secs(10)), Outcome::Registered);
        assert_eq!(thread.join().unwrap(), Some(true));
    }

    /// Delayed start-up past the wait: the caller goes on with the game
    /// window, and the late thread never registers.
    #[test]
    fn a_thread_ready_after_the_wait_never_registers() {
        let handoff = Handoff::new();
        assert_eq!(handoff.wait(Duration::from_millis(10)), Outcome::TimedOut);
        let ran = AtomicBool::new(false);
        let taken = handoff.register(|| {
            ran.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(taken, None);
        assert!(!ran.load(Ordering::SeqCst), "a late thread must not register");
        handoff.fail("late".into());
        assert_eq!(handoff.wait(Duration::from_millis(1)), Outcome::TimedOut, "giving up stays given up");
    }

    /// A registration under way when the wait runs out is not cut off: the
    /// caller waits for it and takes its outcome.
    #[test]
    fn a_registration_under_way_at_the_deadline_is_waited_for() {
        let handoff = Arc::new(Handoff::new());
        let theirs = Arc::clone(&handoff);
        let (inside_tx, inside_rx) = channel();
        let thread = std::thread::spawn(move || {
            theirs.register(|| {
                inside_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
                Ok(())
            })
        });
        inside_rx.recv().unwrap();
        assert_eq!(handoff.wait(Duration::from_millis(1)), Outcome::Registered);
        assert_eq!(thread.join().unwrap(), Some(true));
    }

    #[test]
    fn a_failure_reaches_the_caller() {
        let handoff = Handoff::new();
        assert_eq!(handoff.register(|| Err("RegisterRawInputDevices: denied".into())), Some(false));
        assert_eq!(handoff.wait(Duration::from_millis(1)), Outcome::Failed("RegisterRawInputDevices: denied".into()));
        let handoff = Handoff::new();
        handoff.fail("CreateWindowExW: no".into());
        assert_eq!(handoff.wait(Duration::from_millis(1)), Outcome::Failed("CreateWindowExW: no".into()));
    }

    /// Ownership transfer: a stopping thread removes the registration only
    /// while it is its own; one another part took is left to that part.
    #[test]
    fn a_stopping_thread_releases_only_its_own_registration() {
        let ours = 0x1234;
        assert!(release_on_stop(Some(&[(0x01, 0x02, ours)][..]), ours));
        assert!(!release_on_stop(Some(&[(0x01, 0x02, 0x99)][..]), ours), "taken by another window");
        assert!(!release_on_stop(Some(&[(0x01, 0x02, 0)][..]), ours), "taken with no window");
        assert!(!release_on_stop(Some(&[][..]), ours), "already gone");
        assert!(!release_on_stop(None, ours), "unreadable: no removal on a guess");
    }

    /// Focus loss and recapture: the thread's input turns the camera only
    /// while the mouse is captured, and for the window holding the capture.
    #[test]
    fn input_follows_the_capture() {
        assert_eq!(forward_target(true, 0x10), Some(0x10));
        assert_eq!(forward_target(false, 0x10), None, "focus lost: released");
        assert_eq!(forward_target(true, 0), None, "no window holds the capture");
        assert_eq!(forward_target(true, 0x20), Some(0x20), "captured again on another window");
    }
}
