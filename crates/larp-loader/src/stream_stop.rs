//! The title's stop over a streaming that stands still, passed.
//!
//! While the title holds the game until the streaming around a point is in,
//! it looks each frame whether that still moves. With its pool refused at the
//! highest pressure and the requests as they were at its last look it takes
//! the wait for deadlocked and runs an `int3`, for the console's debugger:
//! without one the process ends (0x80000003). Behind the `int3` its function
//! only returns, so with a debugger the title goes on waiting.
//!
//! The handler here does what that debugger's user would do: it goes on
//! behind the `int3`. It acts at that one address, and only counts
//! ([`passed`]): the pool then gives the wait more room and says what the title
//! waits for (`larp_gpu::pager`, **The loan**).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use iced_x86::{Decoder, DecoderOptions, FlowControl};
use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};

const INT3: u8 = 0xCC;

/// The `int3`'s address; 0 while none is passed.
static STOP: AtomicUsize = AtomicUsize::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);

/// How often the title was sent on behind its stop.
pub fn passed() -> u64 {
    // Relaxed: a count that orders nothing.
    PASSED.load(Ordering::Relaxed)
}

/// Whether the code of `image` from `at` on returns and does nothing else to
/// speak of: no call, no test, no other stop, at most a jump to the end of its
/// function, within the length of an epilogue.
fn only_returns(image: &[u8], mut at: usize) -> bool {
    for _ in 0..24 {
        let Some(code) = image.get(at..image.len().min(at.saturating_add(15))) else { return false };
        let i = Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE).decode();
        at = match i.flow_control() {
            FlowControl::Return => return true,
            FlowControl::Next => i.next_ip() as usize,
            FlowControl::UnconditionalBranch => i.near_branch_target() as usize,
            _ => return false,
        };
    }
    false
}

/// Where a breakpoint raised at `address` goes on, `stop` being the `int3`
/// passed: it is reported at the instruction or just behind it.
fn goes_on_at(stop: usize, address: usize) -> Option<usize> {
    (stop != 0 && (address == stop || address == stop + 1)).then_some(stop + 1)
}

unsafe extern "system" fn on_break(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_BREAKPOINT as NTSTATUS {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // Acquire: pairs with `install`'s store, for the code it looked at.
    let stop = STOP.load(Ordering::Acquire);
    let Some(on) = goes_on_at(stop, record.ExceptionAddress as usize) else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    // SAFETY: the context of the thread that raised it, which is this one.
    unsafe { (*(*info).ContextRecord).Rip = on as u64 };
    PASSED.fetch_add(1, Ordering::Relaxed);
    EXCEPTION_CONTINUE_EXECUTION
}

/// Has the title pass its stop at `rva` of the image from here on, if the
/// code there is an `int3` behind which its function only returns.
///
/// # Safety
/// `image` is the mapped title, which stays mapped, and `rva` an `int3` for a
/// debugger alone: passed, the title is in a state it goes on from.
pub unsafe fn install(image: &'static [u8], rva: usize) -> Result<(), &'static str> {
    if image.get(rva) != Some(&INT3) {
        return Err("no stop at the address");
    }
    if !only_returns(image, rva + 1) {
        return Err("the code behind the stop does more than return");
    }
    // Release: with `on_break`.
    STOP.store(image.as_ptr() as usize + rva, Ordering::Release);
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    let mut registered = true;
    REGISTERED.call_once(|| {
        // First, ahead of the crash report's handler, which would report it.
        // SAFETY: the handler changes the context of that one breakpoint only.
        registered = !unsafe { AddVectoredExceptionHandler(1, Some(on_break)) }.is_null();
    });
    if registered { Ok(()) } else { Err("the system did not register the handler") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    /// `sub rsp, 28h; int3; jmp +2; (two breaks); add rsp, 28h; ret`.
    const CODE: [u8; 16] =
        [0x48, 0x83, 0xEC, 0x28, 0xCC, 0xEB, 0x02, 0x0F, 0x0B, 0x48, 0x83, 0xC4, 0x28, 0xC3, 0xCC, 0xCC];

    #[test]
    fn a_stop_with_more_than_a_return_behind_it_is_not_passed() {
        assert!(only_returns(&CODE, 5));
        // From the ud2, from another stop, and past the image.
        assert!(!only_returns(&CODE, 7));
        assert!(!only_returns(&CODE, 14));
        assert!(!only_returns(&CODE, 16));
        // A call before the return, a test, a jump to itself.
        assert!(!only_returns(&[0xE8, 0, 0, 0, 0, 0xC3], 0));
        assert!(!only_returns(&[0x74, 0x00, 0xC3], 0));
        assert!(!only_returns(&[0xEB, 0xFE], 0));
        // SAFETY: nothing is passed of either: no stop, and a stop with a stop behind it.
        assert!(unsafe { install(&[0x90, 0xC3], 0) }.is_err());
        assert!(unsafe { install(&[0xCC, 0xCC, 0xC3], 0) }.is_err());
    }

    #[test]
    fn only_the_stops_own_breakpoint_goes_on() {
        assert_eq!(goes_on_at(0x1000, 0x1000), Some(0x1001));
        assert_eq!(goes_on_at(0x1000, 0x1001), Some(0x1001), "reported behind it");
        assert_eq!(goes_on_at(0x1000, 0xFFF), None);
        assert_eq!(goes_on_at(0x1000, 0x1002), None);
        assert_eq!(goes_on_at(0, 0), None, "nothing installed");
        assert_eq!(goes_on_at(0, 1), None);
    }

    /// The whole way: the function runs its `int3` and returns.
    #[test]
    fn the_function_returns_past_its_stop_and_is_counted() {
        // SAFETY: a page of the test's own, never freed.
        let image: &'static [u8] = unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(CODE.as_ptr(), page.cast(), CODE.len());
            std::slice::from_raw_parts(page.cast(), CODE.len())
        };
        // SAFETY: the function above.
        let stops = unsafe { std::mem::transmute::<*const u8, extern "system" fn()>(image.as_ptr()) };
        // SAFETY: its `int3` is for nobody.
        assert_eq!(unsafe { install(image, 4) }, Ok(()));
        let before = passed();
        stops();
        stops();
        assert_eq!(passed() - before, 2);
    }
}
