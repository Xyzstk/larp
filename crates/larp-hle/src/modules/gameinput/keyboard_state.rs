// The message-fed key cache is adapted from vsf16's keyboard state work
// (upstream pr/5382).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW,
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

const FIRST_VK: u8 = 0x08;
const LAST_VK: u8 = 0xFE;
const WORD_COUNT: usize = 4;

/// Every this many polls the cache is checked against a full physical scan,
/// so a key-down whose message is late or never reaches one of our window
/// procedures (a failed subclass, a title procedure in front of ours that
/// keeps the key, another window of ours with focus) is reported within
/// this many polls instead of at the next focus change.
const FULL_SCAN_EVERY: u32 = 4;

// Windows/system and multimedia keys may be intercepted by the shell
// or delivered through WM_APPCOMMAND rather than ordinary key messages.
// Ordinary key presses are tracked by window messages. Recheck only cached
// held ordinary keys when polling, so a swallowed key-up cannot leave a
// key stuck indefinitely. A swallowed key-down is found by the full scan
// every FULL_SCAN_EVERY polls.
const POLLED_SYSTEM_KEYS: [u8; 25] = [
    0x13, // VK_PAUSE
    0x2C, // VK_SNAPSHOT: Print Screen, often taken by the shell
    0x5B, 0x5C, 0x5D, // VK_LWIN, VK_RWIN, VK_APPS
    0x5F, // VK_SLEEP
    0x7B, // VK_F12: the debugger break key, kept from the window while one is attached
    // VK_BROWSER_BACK..=VK_LAUNCH_APP2: browser, volume, media and launch keys
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF, 0xB0, 0xB1, 0xB2, 0xB3, 0xB4,
    0xB5, 0xB6, 0xB7,
];

/// `LARP_KEY_CACHE`: report keys from the window-message cache instead of
/// polling all 244 keys each time. Off by default: with it on, a key-down
/// can be reported up to FULL_SCAN_EVERY polls late while the title's
/// window thread is busy, where full polling reports it at the next poll.
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::playstation::env_flag("LARP_KEY_CACHE"))
}

/// What the cache asks the system, so its transitions can be driven in tests.
trait Probe {
    fn physical_down(&self, vk: u8) -> bool;
    fn foreground(&self) -> bool;
    fn owns_window(&self, hwnd: HWND) -> bool;
}

struct System;

impl Probe for System {
    fn physical_down(&self, vk: u8) -> bool {
        // SAFETY: GetAsyncKeyState takes any key code and only reads the
        // system's key state; it has no pointer arguments.
        unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
    }

    fn foreground(&self) -> bool {
        super::host::focused()
    }

    fn owns_window(&self, hwnd: HWND) -> bool {
        window_belongs_to_process(hwnd)
    }
}

struct Cache {
    words: [AtomicU64; WORD_COUNT],
    // Release: stored true only after `words` holds a complete scan; pairs
    // with the Acquire loads in ensure_synced, update_key and add_missed_downs.
    active: AtomicBool,
    lock: Mutex<()>,
    polls: AtomicU32,
}

static CACHE: Cache = Cache::new();

fn key_bit(vk: u8) -> Option<(usize, u64)> {
    if !(FIRST_VK..=LAST_VK).contains(&vk) || (0x10..=0x12).contains(&vk) {
        return None;
    }

    Some((usize::from(vk) / 64, 1u64 << (vk % 64)))
}

fn load_words(words: &[AtomicU64; WORD_COUNT]) -> [u64; WORD_COUNT] {
    std::array::from_fn(|index| words[index].load(Ordering::Relaxed))
}

// The OS query stays in update_key; this transition is deliberately free of
// Win32 calls so the exact atomic state mutation can be tested without a key
// physically held on the test machine. Callers sharing the cache hold its lock.
fn apply(words: &[AtomicU64; WORD_COUNT], vk: u8, down: bool, physical_down: bool) -> bool {
    if physical_down != down {
        return false;
    }

    let Some((index, mask)) = key_bit(vk) else {
        return false;
    };

    if down {
        words[index].fetch_or(mask, Ordering::Relaxed);
    } else {
        words[index].fetch_and(!mask, Ordering::Relaxed);
    }

    true
}

fn set_word(words: &mut [u64; WORD_COUNT], vk: u8, down: bool) {
    if let Some((index, mask)) = key_bit(vk) {
        if down {
            words[index] |= mask;
        } else {
            words[index] &= !mask;
        }
    }
}

fn is_set(words: &[u64; WORD_COUNT], vk: u8) -> bool {
    key_bit(vk).is_some_and(|(index, mask)| words[index] & mask != 0)
}

pub(super) fn held_vks(words: [u64; WORD_COUNT]) -> impl Iterator<Item = u8> {
    (FIRST_VK..=LAST_VK).filter(move |vk| is_set(&words, *vk))
}

fn window_belongs_to_process(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }

    let mut process = 0u32;

    // SAFETY: GetWindowThreadProcessId accepts any window handle (a stale one
    // gives process 0) and writes only to `process`, a live local.
    unsafe {
        wm::GetWindowThreadProcessId(hwnd, &mut process);
        process == GetCurrentProcessId()
    }
}

// Reconcile only the cached held ordinary keys. The system keys already
// have their own physical-state polling path.
fn reconcile_released(words: &mut [u64; WORD_COUNT], mut released: impl FnMut(u8) -> bool) {
    for vk in held_vks(*words) {
        if !POLLED_SYSTEM_KEYS.contains(&vk) && released(vk) {
            set_word(words, vk, false);
        }
    }
}

impl Cache {
    const fn new() -> Self {
        Self {
            words: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            active: AtomicBool::new(false),
            lock: Mutex::new(()),
            polls: AtomicU32::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_locked(&self) {
        self.active.store(false, Ordering::Release);

        for word in &self.words {
            word.store(0, Ordering::Relaxed);
        }
    }

    fn focus_lost_if_active(&self) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }

        let _guard = self.lock();

        self.clear_locked();
    }

    fn focus_lost(&self) {
        let _guard = self.lock();

        self.clear_locked();
    }

    fn ensure_synced(&self, probe: &impl Probe) {
        if self.active.load(Ordering::Acquire) {
            return;
        }

        let _guard = self.lock();

        if self.active.load(Ordering::Acquire) {
            return;
        }

        // Asked again on purpose: this also runs from window messages, where
        // nothing has checked the foreground window yet.
        if !probe.foreground() {
            self.clear_locked();
            return;
        }

        // One complete snapshot on startup/focus regain.
        let mut words = [0u64; WORD_COUNT];

        for vk in FIRST_VK..=LAST_VK {
            if key_bit(vk).is_some() && probe.physical_down(vk) {
                set_word(&mut words, vk, true);
            }
        }

        for (state, value) in self.words.iter().zip(words) {
            state.store(value, Ordering::Relaxed);
        }

        self.active.store(true, Ordering::Release);
    }

    /// Adds every ordinary key that is physically down but not cached. Under
    /// the lock, so a key-up message cannot be overwritten by this older scan.
    fn add_missed_downs(&self, probe: &impl Probe) {
        let _guard = self.lock();

        if !self.active.load(Ordering::Acquire) {
            return;
        }

        let cached = load_words(&self.words);

        for vk in FIRST_VK..=LAST_VK {
            if key_bit(vk).is_some()
                && !is_set(&cached, vk)
                && !POLLED_SYSTEM_KEYS.contains(&vk)
                && probe.physical_down(vk)
            {
                apply(&self.words, vk, true, true);
            }
        }
    }

    fn snapshot(&self, probe: &impl Probe) -> [u64; WORD_COUNT] {
        self.ensure_synced(probe);

        if self.polls.fetch_add(1, Ordering::Relaxed) % FULL_SCAN_EVERY == FULL_SCAN_EVERY - 1 {
            self.add_missed_downs(probe);
        }

        let mut words = load_words(&self.words);

        reconcile_released(&mut words, |vk| {
            if probe.physical_down(vk) {
                return false;
            }
            // Only a possible stale release needs the writer lock. Recheck
            // physical state under that lock so a concurrent keydown is not
            // overwritten by an older observation.
            let _guard = self.lock();
            if probe.physical_down(vk) {
                return false;
            }
            apply(&self.words, vk, false, false);
            true
        });

        // Preserve current state for keys that Windows may consume itself.
        for vk in POLLED_SYSTEM_KEYS {
            set_word(&mut words, vk, probe.physical_down(vk));
        }

        words
    }

    fn update_key(&self, vk: u8, down: bool, probe: &impl Probe) {
        let _guard = self.lock();

        if !self.active.load(Ordering::Acquire) {
            return;
        }

        // Ignore synthetic PostMessage key events that do not reflect
        // the actual asynchronous keyboard state. The state transition itself
        // is in apply(), which is covered independently of physical hardware.
        apply(&self.words, vk, down, probe.physical_down(vk));
    }

    fn handle_message(&self, message: u32, wparam: usize, lparam: isize, probe: &impl Probe) {
        match message {
            wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => {
                if let Some(vk) = message_vk(wparam, lparam) {
                    self.update_key(vk, true, probe);
                }
            }
            wm::WM_KEYUP | wm::WM_SYSKEYUP => {
                if let Some(vk) = message_vk(wparam, lparam) {
                    self.update_key(vk, false, probe);
                }
            }
            wm::WM_KILLFOCUS => {
                if !probe.owns_window(wparam as HWND) {
                    self.focus_lost();
                }
            }
            wm::WM_ACTIVATE => {
                if (wparam & 0xFFFF) == 0 {
                    if !probe.owns_window(lparam as HWND) {
                        self.focus_lost();
                    }
                } else {
                    self.ensure_synced(probe);
                }
            }
            wm::WM_ACTIVATEAPP => {
                if wparam == 0 {
                    self.focus_lost();
                } else {
                    self.ensure_synced(probe);
                }
            }
            wm::WM_SETFOCUS => self.ensure_synced(probe),
            _ => {}
        }
    }
}

pub(super) fn focus_lost_if_active() {
    CACHE.focus_lost_if_active();
}

pub(super) fn snapshot() -> [u64; WORD_COUNT] {
    CACHE.snapshot(&System)
}

fn normalize_vk(vk: u8, scan: u8, extended: bool, mapped: u8) -> Option<u8> {
    let normalized = match vk {
        0x10 => {
            if (0xA0..=0xA1).contains(&mapped) {
                mapped
            } else {
                match scan {
                    0x2A => 0xA0,
                    0x36 => 0xA1,
                    _ => return None,
                }
            }
        }
        // Win32's extended-key bit distinguishes right Ctrl/Alt from left.
        // Wine may return a left modifier for an extended scan code.
        0x11 => {
            if extended {
                0xA3
            } else {
                0xA2
            }
        }
        0x12 => {
            if extended {
                0xA5
            } else {
                0xA4
            }
        }
        _ => vk,
    };

    key_bit(normalized).map(|_| normalized)
}

fn message_vk(wparam: usize, lparam: isize) -> Option<u8> {
    let vk = u8::try_from(wparam).ok()?;
    let raw = lparam as u64;

    let scan = ((raw >> 16) & 0xFF) as u8;
    let extended = ((raw >> 24) & 1) != 0;

    let mapped = if vk == 0x10 {
        let scan_code = u32::from(scan) | (if extended { 0xE000 } else { 0 });

        // SAFETY: MapVirtualKeyW only translates the code it is given; it has
        // no pointer arguments.
        (unsafe { MapVirtualKeyW(scan_code, MAPVK_VSC_TO_VK_EX) }) as u8
    } else {
        0
    };

    normalize_vk(vk, scan, extended, mapped)
}

pub(super) fn handle_window_message(message: u32, wparam: usize, lparam: isize) {
    if enabled() {
        CACHE.handle_message(message, wparam, lparam, &System);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn key_domain_matches_legacy_poll() {
        assert!(key_bit(0x08).is_some());
        assert!(key_bit(0xFE).is_some());
        assert!(key_bit(0x07).is_none());
        assert!(key_bit(0xFF).is_none());

        for vk in 0x10..=0x12 {
            assert!(key_bit(vk).is_none());
        }

        for vk in 0xA0..=0xA5 {
            assert!(key_bit(vk).is_some());
        }
    }

    #[test]
    fn bitset_updates_are_idempotent_and_ordered() {
        let mut words = [0u64; WORD_COUNT];

        set_word(&mut words, 0x5A, true);
        set_word(&mut words, 0x41, true);
        set_word(&mut words, 0xA2, true);
        set_word(&mut words, 0x5A, true);

        assert_eq!(held_vks(words).collect::<Vec<_>>(), vec![0x41, 0x5A, 0xA2]);

        set_word(&mut words, 0x5A, false);

        assert_eq!(held_vks(words).collect::<Vec<_>>(), vec![0x41, 0xA2]);
    }

    #[test]
    fn generic_modifiers_resolve_to_left_and_right_keys() {
        assert_eq!(normalize_vk(0x10, 0x2A, false, 0), Some(0xA0));
        assert_eq!(normalize_vk(0x10, 0x36, false, 0), Some(0xA1));
        assert_eq!(normalize_vk(0x11, 0x1D, false, 0), Some(0xA2));
        assert_eq!(normalize_vk(0x11, 0x1D, true, 0), Some(0xA3));
        assert_eq!(normalize_vk(0x12, 0x38, false, 0), Some(0xA4));
        assert_eq!(normalize_vk(0x12, 0x38, true, 0), Some(0xA5));
    }

    #[test]
    fn shift_takes_only_a_shift_key_from_the_mapping() {
        assert_eq!(normalize_vk(0x10, 0x2A, false, 0xA1), Some(0xA1));
        for mapped in [0xA2, 0xA3, 0xA4, 0xA5] {
            assert_eq!(normalize_vk(0x10, 0x2A, false, mapped), Some(0xA0));
            assert_eq!(normalize_vk(0x10, 0x36, false, mapped), Some(0xA1));
        }
    }

    #[test]
    fn extended_flag_overrides_inconsistent_ctrl_alt_mapping() {
        for (vk, scan, left, right) in [(0x11, 0x1D, 0xA2, 0xA3), (0x12, 0x38, 0xA4, 0xA5)] {
            for mapped in [0, left, right, 0xA0, 0xA5, 0xFF] {
                assert_eq!(normalize_vk(vk, scan, false, mapped), Some(left));
                assert_eq!(normalize_vk(vk, scan, true, mapped), Some(right));
            }
        }
    }

    #[test]
    fn message_vk_resolves_extended_right_control_and_alt() {
        let right_control = ((0x1Du64 << 16) | (1 << 24)) as isize;
        let right_alt = ((0x38u64 << 16) | (1 << 24)) as isize;

        assert_eq!(message_vk(0x11, right_control), Some(0xA3));
        assert_eq!(message_vk(0x12, right_alt), Some(0xA5));
    }

    #[test]
    fn apply_tracks_keydown_then_keyup_in_the_atomic_bitset() {
        let words: [AtomicU64; WORD_COUNT] = std::array::from_fn(|_| AtomicU64::new(0));

        assert!(apply(&words, 0x41, true, true));
        assert_eq!(held_vks(load_words(&words)).collect::<Vec<_>>(), vec![0x41]);

        assert!(apply(&words, 0x41, false, false));
        assert_eq!(held_vks(load_words(&words)).count(), 0);
    }

    #[test]
    fn apply_rejects_events_that_disagree_with_physical_key_state() {
        let words: [AtomicU64; WORD_COUNT] = std::array::from_fn(|_| AtomicU64::new(0));

        assert!(!apply(&words, 0x41, true, false));
        assert!(!apply(&words, 0x41, false, true));
        assert_eq!(held_vks(load_words(&words)).count(), 0);
    }

    #[test]
    fn all_virtual_key_transitions_preserve_other_keys() {
        let words: [AtomicU64; WORD_COUNT] = std::array::from_fn(|_| AtomicU64::new(0));
        let expected: Vec<u8> = (0x08..=0xFE)
            .filter(|vk| !(0x10..=0x12).contains(vk))
            .collect();
        assert_eq!(expected.len(), 244);
        for vk in 0..=u8::MAX {
            assert_eq!(apply(&words, vk, true, true), expected.contains(&vk));
        }
        assert_eq!(held_vks(load_words(&words)).collect::<Vec<_>>(), expected);
        for &vk in &expected {
            assert!(!apply(&words, vk, false, true));
        }
        assert_eq!(held_vks(load_words(&words)).collect::<Vec<_>>(), expected);
        for (index, &vk) in expected.iter().enumerate() {
            assert!(apply(&words, vk, false, false));
            assert_eq!(
                held_vks(load_words(&words)).collect::<Vec<_>>(),
                expected[index + 1..]
            );
        }
    }

    #[test]
    fn mismatched_events_do_not_change_a_held_key_or_its_neighbors() {
        let words: [AtomicU64; WORD_COUNT] = std::array::from_fn(|_| AtomicU64::new(0));
        for vk in [0x3F, 0x40, 0x7F, 0x80, 0xBF, 0xC0, 0xFE] {
            assert!(apply(&words, vk, true, true));
        }
        let before = load_words(&words);
        for vk in [0x3F, 0x40, 0x7F, 0x80, 0xBF, 0xC0, 0xFE] {
            assert!(!apply(&words, vk, false, true));
            assert_eq!(load_words(&words), before);
        }
        for vk in [0x3E, 0x41, 0x7E, 0x81, 0xBE, 0xC1, 0xFD] {
            assert!(!apply(&words, vk, true, false));
            assert_eq!(load_words(&words), before);
        }
    }

    #[test]
    fn reconcile_only_queries_cached_ordinary_keys_and_removes_released_ones() {
        let mut words = [0; WORD_COUNT];
        for vk in [0x41, 0x42, 0x5B, 0x87] {
            set_word(&mut words, vk, true);
        }
        let mut queried = Vec::new();
        reconcile_released(&mut words, |vk| {
            queried.push(vk);
            vk == 0x42 || vk == 0x87
        });
        assert_eq!(queried, [0x41, 0x42, 0x87]);
        assert_eq!(held_vks(words).collect::<Vec<_>>(), [0x41, 0x5B]);
        reconcile_released(&mut [0; WORD_COUNT], |_| {
            panic!("empty cache must not query")
        });
    }

    #[test]
    fn system_fallback_keys_are_supported() {
        assert!(POLLED_SYSTEM_KEYS.iter().all(|vk| key_bit(*vk).is_some()));
    }

    const A: u8 = 0x41;
    const B: u8 = 0x42;
    const OURS: usize = 0x1000;
    const THEIRS: usize = 0x2000;

    /// The keyboard, the foreground window and window ownership, as set by
    /// the test.
    struct Fake {
        down: Cell<[bool; 256]>,
        foreground: Cell<bool>,
    }

    impl Fake {
        fn new() -> Self {
            Self { down: Cell::new([false; 256]), foreground: Cell::new(true) }
        }

        fn press(&self, vk: u8, down: bool) {
            let mut keys = self.down.get();
            keys[usize::from(vk)] = down;
            self.down.set(keys);
        }
    }

    impl Probe for Fake {
        fn physical_down(&self, vk: u8) -> bool {
            self.down.get()[usize::from(vk)]
        }

        fn foreground(&self) -> bool {
            self.foreground.get()
        }

        fn owns_window(&self, hwnd: HWND) -> bool {
            hwnd as usize == OURS
        }
    }

    fn held(cache: &Cache, probe: &Fake) -> Vec<u8> {
        held_vks(cache.snapshot(probe)).collect()
    }

    fn key_message(cache: &Cache, probe: &Fake, vk: u8, down: bool) {
        let message = if down { wm::WM_KEYDOWN } else { wm::WM_KEYUP };
        cache.handle_message(message, usize::from(vk), 0, probe);
    }

    /// Polls until the full scan has run, returning what each poll reported.
    fn poll_through_a_full_scan(cache: &Cache, probe: &Fake) -> Vec<Vec<u8>> {
        (0..FULL_SCAN_EVERY).map(|_| held(cache, probe)).collect()
    }

    #[test]
    fn a_press_whose_message_is_not_dispatched_is_found_by_the_full_scan() {
        let (cache, keys) = (Cache::new(), Fake::new());
        assert!(held(&cache, &keys).is_empty());

        keys.press(A, true);
        let polls = poll_through_a_full_scan(&cache, &keys);

        assert_eq!(polls.last().unwrap(), &vec![A], "{polls:?}");
        assert_eq!(held(&cache, &keys), [A]);
    }

    #[test]
    fn a_press_and_release_before_dispatch_is_reported_and_then_released() {
        let (cache, keys) = (Cache::new(), Fake::new());
        assert!(held(&cache, &keys).is_empty());

        keys.press(A, true);
        let polls = poll_through_a_full_scan(&cache, &keys);
        keys.press(A, false);
        // The window thread catches up only now.
        key_message(&cache, &keys, A, true);
        key_message(&cache, &keys, A, false);

        assert!(polls.iter().any(|poll| poll == &[A]), "{polls:?}");
        assert!(held(&cache, &keys).is_empty());
        assert!(poll_through_a_full_scan(&cache, &keys).iter().all(Vec::is_empty));
    }

    #[test]
    fn a_dispatched_press_is_reported_at_once() {
        let (cache, keys) = (Cache::new(), Fake::new());
        assert!(held(&cache, &keys).is_empty());

        keys.press(A, true);
        key_message(&cache, &keys, A, true);

        assert_eq!(held(&cache, &keys), [A]);
    }

    #[test]
    fn a_missing_key_up_costs_one_poll() {
        let (cache, keys) = (Cache::new(), Fake::new());
        assert!(held(&cache, &keys).is_empty());
        keys.press(A, true);
        key_message(&cache, &keys, A, true);
        assert_eq!(held(&cache, &keys), [A]);

        keys.press(A, false);

        assert!(held(&cache, &keys).is_empty());
    }

    #[test]
    fn a_synthetic_key_down_is_ignored() {
        let (cache, keys) = (Cache::new(), Fake::new());
        assert!(held(&cache, &keys).is_empty());

        key_message(&cache, &keys, A, true);

        assert!(held(&cache, &keys).is_empty());
    }

    #[test]
    fn alt_tab_with_a_key_held_clears_it_and_regaining_focus_rescans() {
        let (cache, keys) = (Cache::new(), Fake::new());
        keys.press(A, true);
        assert_eq!(held(&cache, &keys), [A]);

        // Away: the poll sees another process in front.
        cache.handle_message(wm::WM_ACTIVATEAPP, 0, 0, &keys);
        keys.foreground.set(false);
        cache.focus_lost_if_active();
        assert!(!cache.active.load(Ordering::Acquire));
        assert!(load_words(&cache.words).iter().all(|word| *word == 0));

        // A released and B pressed while away, with no messages for us.
        keys.press(A, false);
        keys.press(B, true);
        keys.foreground.set(true);

        assert_eq!(held(&cache, &keys), [B]);
    }

    #[test]
    fn focus_moving_between_our_own_windows_keeps_the_cache() {
        let (cache, keys) = (Cache::new(), Fake::new());
        keys.press(A, true);
        assert_eq!(held(&cache, &keys), [A]);

        cache.handle_message(wm::WM_KILLFOCUS, OURS, 0, &keys);
        cache.handle_message(wm::WM_ACTIVATE, 0, OURS as isize, &keys);
        assert!(cache.active.load(Ordering::Acquire));
        assert_eq!(load_words(&cache.words), {
            let mut words = [0; WORD_COUNT];
            set_word(&mut words, A, true);
            words
        });

        cache.handle_message(wm::WM_KILLFOCUS, THEIRS, 0, &keys);
        assert!(!cache.active.load(Ordering::Acquire));
        assert!(load_words(&cache.words).iter().all(|word| *word == 0));
    }

    #[test]
    fn activation_naming_another_process_clears_the_cache() {
        let (cache, keys) = (Cache::new(), Fake::new());
        keys.press(A, true);
        assert_eq!(held(&cache, &keys), [A]);

        cache.handle_message(wm::WM_ACTIVATE, 0, THEIRS as isize, &keys);

        assert!(!cache.active.load(Ordering::Acquire));
        assert!(load_words(&cache.words).iter().all(|word| *word == 0));
    }

    #[test]
    fn nothing_is_cached_while_another_process_is_in_front() {
        let (cache, keys) = (Cache::new(), Fake::new());
        keys.press(A, true);
        keys.foreground.set(false);

        cache.handle_message(wm::WM_SETFOCUS, 0, 0, &keys);
        key_message(&cache, &keys, A, true);

        assert!(!cache.active.load(Ordering::Acquire));
        assert!(load_words(&cache.words).iter().all(|word| *word == 0));
    }
}
