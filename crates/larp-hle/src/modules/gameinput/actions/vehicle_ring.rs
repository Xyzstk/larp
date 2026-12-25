//! Observes the timed vehicle interaction outside the input callback's cleared contexts.
use std::sync::{Mutex, Once};
use std::time::Duration;
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, SystemInformation::GetTickCount64, Threading::GetCurrentProcess,
};

const FRAME_TIMEOUT_MS: u64 = 180;
const PHASE_TIMEOUT_MS: u64 = 220;
/// The key pulls the trigger through for this long, and then holds it at [`HOLD_PRESSURE`].
const FULL_PULL_MS: u64 = 65;
const HOLD_PRESSURE: f32 = 0.074;

#[derive(Default)]
struct Observation {
    frame: u64,
    phase: u64,
    worker: bool,
}

static OBSERVATION: Mutex<Observation> = Mutex::new(Observation {
    frame: 0, phase: 0, worker: false,
});

fn now() -> u64 {
    #[cfg(test)]
    if let Some(time) = tests::CLOCK.get() { return time; }
    // SAFETY: the monotonic system clock has no preconditions.
    unsafe { GetTickCount64() }
}

fn read<T: Copy>(address: usize) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut count = 0;
    // SAFETY: Windows checks the source and writes into the correctly sized local value.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as _, value.as_mut_ptr().cast(), size_of::<T>(), &mut count) };
    if ok == 0 || count != size_of::<T>() { return None; }
    // SAFETY: the successful read populated the complete value.
    Some(unsafe { value.assume_init() })
}

fn top(base: usize, slot: usize) -> Option<u32> {
    let address = base.checked_add(0x0ab7_883c)?.checked_add(slot.checked_mul(96)?)?;
    let count = usize::try_from(read::<u32>(address)?).ok()?;
    if count == 0 { return Some(0); }
    let stack = read::<usize>(address.checked_add(4)?)?;
    let table = read::<usize>(base.checked_add(0x0ab7_a0a8)?)?;
    if count > 128 || stack == 0 || table == 0 { return None; }
    let index = read::<u16>(stack.checked_add((count - 1).checked_mul(16)?)?)?;
    read(table.checked_add(usize::from(index).checked_mul(152)?.checked_add(132)?)?)
}

pub(super) fn active() -> bool {
    let time = now();
    let observation = OBSERVATION.lock().unwrap_or_else(|e| e.into_inner());
    time < observation.phase && time.saturating_sub(observation.frame) < FRAME_TIMEOUT_MS
}

pub(super) fn frame() {
    let start = {
        let mut observation = OBSERVATION.lock().unwrap_or_else(|e| e.into_inner());
        observation.frame = now();
        let start = !observation.worker;
        observation.worker = true;
        start
    };
    if start && std::thread::Builder::new().name("vehicle-ring".into()).spawn(track).is_err() {
        OBSERVATION.lock().unwrap_or_else(|e| e.into_inner()).worker = false;
        static WARNED: Once = Once::new();
        WARNED.call_once(|| tracing::warn!("vehicle ring: observer thread could not start; timed input remains unchanged (said once)"));
    }
}

fn track() {
    let base = super::BASE.load(super::Ordering::Acquire);
    loop {
        let time = now();
        {
            let mut observation = OBSERVATION.lock().unwrap_or_else(|e| e.into_inner());
            if base == 0 || time.saturating_sub(observation.frame) > 350 {
                observation.phase = 0;
                observation.worker = false;
                return;
            }
        }
        let vehicle = top(base, 0) == Some(0x579f_fac8)
            && top(base, 36) == Some(0) && top(base, 40) == Some(0);
        let phase = if vehicle { top(base, 18) } else { None };
        match phase {
            Some(0xaaae_b6b5) => OBSERVATION.lock().unwrap_or_else(|e| e.into_inner()).phase = time + PHASE_TIMEOUT_MS,
            Some(0) => (),
            _ => OBSERVATION.lock().unwrap_or_else(|e| e.into_inner()).phase = 0,
        }
        std::thread::sleep(Duration::from_millis(7));
    }
}

/// When the key went down and when it was last seen down.
struct Hold { start: u64, last: u64 }

impl Hold {
    fn pressure(&mut self, held: bool, time: u64) -> Option<f32> {
        if !held {
            self.start = 0;
            return None;
        }
        if self.start == 0 || time.saturating_sub(self.last) > FRAME_TIMEOUT_MS { self.start = time; }
        self.last = time;
        Some(if time - self.start < FULL_PULL_MS { 1.0 } else { HOLD_PRESSURE })
    }
}

/// How far the held key pulls the trigger during the interaction.
pub(super) fn pressure(pressed: bool) -> Option<f32> {
    static HOLD: Mutex<Hold> = Mutex::new(Hold { start: 0, last: 0 });
    HOLD.lock().unwrap_or_else(|e| e.into_inner()).pressure(pressed && active(), now())
}

/// Sets this thread's clock to `time`, with the interaction seen at that time if `active`. The
/// interaction is the whole process's, so only for a test with a process of its own.
#[cfg(test)]
pub(super) fn set_time(time: u64, active: bool) {
    tests::CLOCK.set(Some(time));
    if active {
        let mut observation = OBSERVATION.lock().unwrap_or_else(|e| e.into_inner());
        observation.frame = time;
        observation.phase = time + PHASE_TIMEOUT_MS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static CLOCK: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn a_held_key_pulls_the_trigger_through_and_then_holds_it() {
        let mut hold = Hold { start: 0, last: 0 };
        assert_eq!(hold.pressure(false, 1000), None);
        assert_eq!(hold.pressure(true, 1000), Some(1.0));
        assert_eq!(hold.pressure(true, 1000 + FULL_PULL_MS - 1), Some(1.0));
        assert_eq!(hold.pressure(true, 1000 + FULL_PULL_MS), Some(HOLD_PRESSURE));
        assert_eq!(hold.pressure(true, 1200), Some(HOLD_PRESSURE));
        // Released and pressed again, or not asked for a while: the next press pulls it through again.
        assert_eq!(hold.pressure(false, 1210), None);
        assert_eq!(hold.pressure(true, 1220), Some(1.0));
        assert_eq!(hold.pressure(true, 1220 + FRAME_TIMEOUT_MS), Some(HOLD_PRESSURE));
        assert_eq!(hold.pressure(true, 1221 + 2 * FRAME_TIMEOUT_MS), Some(1.0));
    }

    #[test]
    fn nothing_is_pulled_outside_the_interaction() {
        assert!(!active());
        assert_eq!(pressure(true), None);
    }
}
