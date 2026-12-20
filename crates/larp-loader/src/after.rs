//! Something of ours done right after one call in the title's code returns.
//! The thunk preserves the Windows x64 integer argument registers (rcx, rdx,
//! r8, r9), volatile r10, and XMM0..XMM5; it preserves returns in rax, rdx,
//! and XMM0..XMM3. 256-bit YMM arguments and returns are not supported.
//!
//! The call (`E8 rel32`) is aimed at a stub that names the site and jumps
//! to a thunk. The thunk keeps the return address aside, puts its own
//! second half in its place and jumps to the function the title called,
//! which so runs with the preserved argument registers and stack exactly
//! as the title set them. When it returns, the thunk calls what was asked
//! for, with the first argument (rcx) the function was called with, and
//! returns to the title with the function's rax, rdx, and xmm0..xmm3.
//! The original return slot is restored before the after callback runs.
//! While the callee runs, a stack walk cannot reach the title's caller: its
//! return address is at offset zero in larp_after_return, before its
//! prologue has run, so the unwinder reads the next address from title data.

use std::cell::RefCell;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(test)]
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
#[cfg(test)]
use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_EXECUTE_READ};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::detour::{call_site, DetourError};

/// A site: the function its call named, and what runs after it (with the
/// call's rcx and the site's cookie).
#[derive(Clone, Copy)]
struct Site {
    callee: usize,
    after: fn(usize, usize),
    cookie: usize,
}

thread_local! {
    /// The calls under way on this thread: site, return address, rcx, return slot.
    static UNDER_WAY: RefCell<Vec<(usize, usize, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

#[cold]
#[inline(never)]
fn abort_after_logging(text: &str) -> ! {
    crate::log_crash(text);
    std::process::abort()
}

extern "C" fn enter(site: *const Site, ret_slot: *mut usize, first: usize) -> usize {
    // The test build deliberately clobbers volatile inputs here, proving the
    // entry thunk restores them before the title's callee starts.
    #[cfg(test)]
    unsafe {
        std::arch::asm!(
            "xor rdx, rdx",
            "xor r9, r9",
            "xor r10, r10",
            "xorps xmm0, xmm0",
            "xorps xmm1, xmm1",
            "xorps xmm2, xmm2",
            "xorps xmm3, xmm3",
            "xorps xmm4, xmm4",
            "xorps xmm5, xmm5",
            out("rdx") _,
            out("r9") _,
            out("r10") _,
            out("xmm0") _,
            out("xmm1") _,
            out("xmm2") _,
            out("xmm3") _,
            out("xmm4") _,
            out("xmm5") _,
            options(nostack),
        );
    }
    if site.is_null() {
        abort_after_logging("call_after: enter received a null site");
    }
    if ret_slot.is_null() {
        abort_after_logging("call_after: enter received a null return slot");
    }
    // SAFETY: the stub embeds a leaked `Site` pointer and the thunk passes the
    // address of the call's live return slot.
    let callee = unsafe { (*site).callee };
    let back = unsafe { ret_slot.read() };
    UNDER_WAY.with_borrow_mut(|calls| calls.push((site as usize, back, first, ret_slot as usize)));
    // SAFETY: same stack slot; the return thunk restores `back` before calling
    // the after callback, so stack walking from the callback sees the caller.
    unsafe { ret_slot.write(larp_after_return as *const () as usize) };
    callee
}

extern "C" fn leave(ret_slot: *mut usize) -> usize {
    let Some((site, back, first, saved_slot)) = UNDER_WAY.with_borrow_mut(|calls| calls.pop())
    else {
        abort_after_logging("call_after: return thunk had no matching enter record");
    };
    if ret_slot.is_null() {
        abort_after_logging("call_after: return thunk received a null return slot");
    }
    if saved_slot != ret_slot as usize {
        abort_after_logging("call_after: return thunk received a different return slot than enter");
    }
    if site == 0 {
        abort_after_logging("call_after: return thunk received a null site");
    }
    // SAFETY: the return thunk passes the same live return slot saved by `enter`.
    unsafe { ret_slot.write(back) };
    // SAFETY: `call_after` keeps each published `Site` alive for process life.
    let site = unsafe { &*(site as *const Site) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (site.after)(first, site.cookie);
    }))
    .is_err()
    {
        let text = format!(
            "call_after: the hook after the call to {:#x} panicked; stopping",
            site.callee
        );
        abort_after_logging(&text);
    }
    back
}

unsafe extern "C" {
    fn larp_after_thunk();
    fn larp_after_return();
}

std::arch::global_asm!(
    "
    .globl larp_after_thunk
    .def larp_after_thunk; .scl 2; .type 32; .endef
    .seh_proc larp_after_thunk
larp_after_thunk:
    sub rsp, 0xB8
    .seh_stackalloc 0xB8
    .seh_endprologue
    mov [rsp + 0x20], rcx
    mov [rsp + 0x28], rdx
    mov [rsp + 0x30], r8
    mov [rsp + 0x38], r9
    mov [rsp + 0x40], r10
    movups [rsp + 0x50], xmm0
    movups [rsp + 0x60], xmm1
    movups [rsp + 0x70], xmm2
    movups [rsp + 0x80], xmm3
    movups [rsp + 0x90], xmm4
    movups [rsp + 0xA0], xmm5
    mov r8, rcx
    lea rdx, [rsp + 0xB8]
    mov rcx, r11
    call {enter}
    mov rcx, [rsp + 0x20]
    mov rdx, [rsp + 0x28]
    mov r8, [rsp + 0x30]
    mov r9, [rsp + 0x38]
    mov r10, [rsp + 0x40]
    movups xmm0, [rsp + 0x50]
    movups xmm1, [rsp + 0x60]
    movups xmm2, [rsp + 0x70]
    movups xmm3, [rsp + 0x80]
    movups xmm4, [rsp + 0x90]
    movups xmm5, [rsp + 0xA0]
    add rsp, 0xB8
    jmp rax
    .seh_endproc

    .globl larp_after_return
    .def larp_after_return; .scl 2; .type 32; .endef
    .seh_proc larp_after_return
larp_after_return:
    # The callee's ret popped the hook address; RSP is 16-byte aligned.
    # Reserve 0x78 bytes plus the caller's return slot at [rsp + 0x78].
    sub rsp, 0x80
    .seh_stackalloc 0x78
    .seh_endprologue
    mov [rsp + 0x20], rax
    mov [rsp + 0x28], rdx
    movups [rsp + 0x30], xmm0
    movups [rsp + 0x40], xmm1
    movups [rsp + 0x50], xmm2
    movups [rsp + 0x60], xmm3
    lea rcx, [rsp + 0x78]
    call {leave}
    mov [rsp + 0x78], rax
    mov rax, [rsp + 0x20]
    mov rdx, [rsp + 0x28]
    movups xmm0, [rsp + 0x30]
    movups xmm1, [rsp + 0x40]
    movups xmm2, [rsp + 0x50]
    movups xmm3, [rsp + 0x60]
    add rsp, 0x78
    ret
    .seh_endproc
    ",
    enter = sym enter,
    leave = sym leave,
);

/// Makes the stub page executable, saying whether it could.
#[cfg(not(test))]
unsafe fn make_stub_executable(stub: usize, size: usize) -> bool {
    let mut was = 0u32;
    // SAFETY: a page of ours, just allocated.
    unsafe { VirtualProtect(stub as *const _, size, PAGE_EXECUTE_READ, &mut was) != 0 }
}

// Tests ask this to fail the stub's protect, to check the error path.
#[cfg(test)]
thread_local! {
    static FAIL_STUB_PROTECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// As above; on a thread that asked for it, fails without touching the page.
#[cfg(test)]
fn make_stub_executable(stub: usize, size: usize) -> bool {
    if FAIL_STUB_PROTECT.with(|fail| fail.get()) {
        return false;
    }
    let mut was = 0u32;
    // SAFETY: a page of ours, just allocated.
    unsafe { VirtualProtect(stub as *const _, size, PAGE_EXECUTE_READ, &mut was) != 0 }
}

/// Makes the call at `target` (the bytes `old`, `E8 rel32`) run `after`
/// when the function it names has returned, with the rcx that function
/// was called with and `cookie`.
///
/// # Safety
/// `target` is a call instruction of mapped title code with the bytes
/// `old`; the function it names returns to its caller (no jump out past
/// it, no exception through it); no title code runs yet. The callee must
/// use at most 128-bit vector arguments/returns: upper YMM halves are not
/// preserved. A panic in after is logged and terminates the process; it never unwinds through the thunk.
pub unsafe fn call_after(
    target: usize,
    old: &[u8; 5],
    after: fn(usize, usize),
    cookie: usize,
) -> Result<(), DetourError> {
    const STUB: usize = 24;
    let callee = (target + 5)
        .wrapping_add_signed(i32::from_le_bytes([old[1], old[2], old[3], old[4]]) as isize);
    // The stub embeds this stable pointer, so the hot entry/return path needs
    // no global site-table mutex.
    let site = Box::into_raw(Box::new(Site {
        callee,
        after,
        cookie,
    }));
    let mut code = [0xCCu8; STUB];
    code[..2].copy_from_slice(&[0x49, 0xBB]);
    code[2..10].copy_from_slice(&(site as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xB8]);
    code[12..20].copy_from_slice(&(larp_after_thunk as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xFF, 0xE0]);
    let stub = match crate::tls::near(target, STUB) {
        Ok(stub) => stub as usize,
        Err(_) => {
            // SAFETY: no stub or call site refers to this not-yet-published site.
            unsafe { drop(Box::from_raw(site)) };
            return Err(DetourError::NoRoom(target));
        }
    };
    // SAFETY: `near` returned a writable page of ours within rel32 reach;
    // it is made executable before `call_site` publishes it.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, STUB);
        if !make_stub_executable(stub, STUB) {
            drop(Box::from_raw(site));
            return Err(DetourError::Protect(stub));
        }
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, STUB);
        let result = call_site(target, old, stub);
        if result.is_err() {
            // SAFETY: `call_site` leaves the original bytes intact on error.
            drop(Box::from_raw(site));
        }
        result
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};

    /// The stub the call site is patched to reach: `mov r11, site; mov rax,
    /// thunk; jmp rax`, 24 bytes.
    fn read_stub(stub: usize) -> [u8; 24] {
        // SAFETY: our own allocation, still mapped.
        unsafe { std::slice::from_raw_parts(stub as *const u8, 24) }
            .try_into()
            .expect("24 bytes")
    }

    fn after(_first: usize, _cookie: usize) {}

    #[test]
    fn call_after_patches_call_site_to_stub() {
        // SAFETY: a page of ours, written and made executable, holding a call
        // and a ret; `call_after` patches it as its contract requires.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            ) as usize;
            assert_ne!(page, 0);
            let rel = 0x10i32;
            let mut old = [0xE8u8; 5];
            old[1..].copy_from_slice(&rel.to_le_bytes());
            std::ptr::copy_nonoverlapping(old.as_ptr(), page as *mut u8, 5);
            *(page as *mut u8).add(5) = 0xC3;
            let mut was = 0u32;
            assert_ne!(
                VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut was),
                0
            );

            call_after(page, &old, after, 0).expect("a healthy page must protect");
            let bytes = std::slice::from_raw_parts(page as *const u8, 5);
            assert_eq!(bytes[0], 0xE8, "the call site is still a call");
            let stub = (page + 5).wrapping_add_signed(i32::from_le_bytes([
                bytes[1], bytes[2], bytes[3], bytes[4],
            ]) as isize);
            let code = read_stub(stub);
            assert_eq!(&code[..2], &[0x49, 0xBB]);
            assert_eq!(&code[10..12], &[0x48, 0xB8]);
            assert_eq!(&code[20..22], &[0xFF, 0xE0]);
            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn call_after_returns_protect_and_leaves_call_site_unchanged() {
        // SAFETY: as above; the stub's protect is made to fail on this thread.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            ) as usize;
            assert_ne!(page, 0);
            let rel = 0x10i32;
            let mut old = [0xE8u8; 5];
            old[1..].copy_from_slice(&rel.to_le_bytes());
            std::ptr::copy_nonoverlapping(old.as_ptr(), page as *mut u8, 5);
            *(page as *mut u8).add(5) = 0xC3;
            let mut was = 0u32;
            assert_ne!(
                VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut was),
                0
            );

            FAIL_STUB_PROTECT.with(|fail| fail.set(true));
            let result = std::panic::catch_unwind(|| call_after(page, &old, after, 0));
            FAIL_STUB_PROTECT.with(|fail| fail.set(false));
            let err: DetourError = result
                .expect("the failed protect must be returned, not panicked on")
                .expect_err("a failed stub protect is an error");
            assert!(
                matches!(err, DetourError::Protect(_)),
                "unexpected error: {err:?}"
            );
            assert_eq!(
                std::slice::from_raw_parts(page as *const u8, 5),
                &old,
                "the call site must be as it was"
            );
            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn call_after_preserves_vector_and_return_registers_and_unwinds_to_caller() {
        use std::arch::x86_64::__m128;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static SEEN_FIRST: AtomicUsize = AtomicUsize::new(0);
        static SEEN_COOKIE: AtomicUsize = AtomicUsize::new(0);
        static UNWIND_FOUND: AtomicBool = AtomicBool::new(false);

        fn clobber_and_record(first: usize, cookie: usize) {
            SEEN_FIRST.store(first, Ordering::Relaxed);
            SEEN_COOKIE.store(cookie, Ordering::Relaxed);
            let mut frames: [*mut std::ffi::c_void; 32] = [std::ptr::null_mut(); 32];
            // SAFETY: captures the current thread stack while the return thunk unwind metadata
            // should lead back to the original title call site.
            let count = unsafe {
                RtlCaptureStackBackTrace(
                    0,
                    frames.len() as u32,
                    frames.as_mut_ptr(),
                    std::ptr::null_mut(),
                ) as usize
            };
            UNWIND_FOUND.store(
                frames[..count]
                    .iter()
                    .any(|frame| *frame as usize == cookie),
                Ordering::Relaxed,
            );
            // Clobber volatile return registers inside after to prove the return stub restores them.
            // SAFETY: zeroes volatile rdx and xmm0..xmm5 inside our own function.
            unsafe {
                std::arch::asm!(
                    "xor rdx, rdx",
                    "xorps xmm0, xmm0",
                    "xorps xmm1, xmm1",
                    "xorps xmm2, xmm2",
                    "xorps xmm3, xmm3",
                    "xorps xmm4, xmm4",
                    "xorps xmm5, xmm5",
                    out("rdx") _,
                    out("xmm0") _,
                    out("xmm1") _,
                    out("xmm2") _,
                    out("xmm3") _,
                    out("xmm4") _,
                    out("xmm5") _,
                );
            }
        }

        const PAGE: usize = 0x1000;
        // SAFETY: allocates a private near executable page holding a caller + callee
        // that reads xmm4/xmm5 and returns values in rax, rdx, and xmm0..xmm3.
        unsafe {
            let anchor = clobber_and_record as *const () as usize;
            let page = crate::tls::near(anchor, 0).expect("near test page") as usize;

            // Layout on page: caller at 0, callee at 0x24.
            let caller_code: [u8; 14] = [
                0x48, 0x83, 0xEC, 0x28, 0xE8, 0x1B, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28, 0xC3,
            ];
            let callee_code: [u8; 14] = [
                0x48, 0x8D, 0x81, 0x00, 0x01, 0x00, 0x00, // lea rax, [rcx + 0x100]
                0x0F, 0x58, 0xC4, // addps xmm0, xmm4
                0x0F, 0x58, 0xCD, // addps xmm1, xmm5
                0xC3,
            ];
            std::ptr::copy_nonoverlapping(caller_code.as_ptr(), page as *mut u8, caller_code.len());
            std::ptr::copy_nonoverlapping(
                callee_code.as_ptr(),
                (page + 0x24) as *mut u8,
                callee_code.len(),
            );

            let mut was = 0u32;
            assert_ne!(
                VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut was),
                0
            );
            FlushInstructionCache(GetCurrentProcess(), page as *const _, 0x40);

            call_after(
                page + 4,
                &[0xE8, 0x1B, 0x00, 0x00, 0x00],
                clobber_and_record,
                page + 9,
            )
            .expect("call_after install");

            let v = |f: f32| -> __m128 { std::mem::transmute([f, f + 1.0, f + 2.0, f + 3.0]) };
            let back = |m: __m128| -> [f32; 4] { std::mem::transmute(m) };
            let (mut x0, mut x1, mut x2, mut x3) = (v(1.0), v(10.0), v(20.0), v(30.0));
            let (x4, x5) = (v(100.0), v(200.0));
            let (out_rax, out_rdx): (usize, usize);
            std::arch::asm!(
                "sub rsp, 0x20",
                "call {entry}",
                "add rsp, 0x20",
                entry = in(reg) page,
                in("rcx") 0x42usize,
                lateout("rax") out_rax,
                inout("rdx") 0x55AA_55AAusize => out_rdx,
                inout("xmm0") x0,
                inout("xmm1") x1,
                inout("xmm2") x2,
                inout("xmm3") x3,
                in("xmm4") x4,
                in("xmm5") x5,
                clobber_abi("win64"),
            );
            assert_eq!(SEEN_FIRST.load(Ordering::Relaxed), 0x42);
            assert_eq!(SEEN_COOKIE.load(Ordering::Relaxed), page + 9);
            assert_eq!(out_rax, 0x142);
            assert_eq!(out_rdx, 0x55AA_55AA);
            assert!(
                UNWIND_FOUND.load(Ordering::Relaxed),
                "stack walk from the after callback must reach the original caller return address"
            );
            assert_eq!(
                back(x0),
                [101.0, 103.0, 105.0, 107.0],
                "xmm4 reached callee and xmm0 survived"
            );
            assert_eq!(
                back(x1),
                [210.0, 212.0, 214.0, 216.0],
                "xmm5 reached callee and xmm1 survived"
            );
            assert_eq!(
                back(x2),
                [20.0, 21.0, 22.0, 23.0],
                "HVA return xmm2 survived"
            );
            assert_eq!(
                back(x3),
                [30.0, 31.0, 32.0, 33.0],
                "HVA return xmm3 survived"
            );

            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }
}
