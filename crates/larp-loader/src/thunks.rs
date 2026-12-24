//! Stubs for imports nobody implements yet.
//!
//! Each unresolved import gets 32 bytes of generated code:
//!
//! ```text
//! mov rcx, <&'static ImportSite>   ; 48 B9 imm64
//! mov rax, <unimplemented_import>  ; 48 B8 imm64
//! jmp rax                          ; FF E0
//! ```
//!
//! The jump keeps the title's return address on the stack, so the handler
//! returns straight to the caller. Bring-up then shows exactly which API to
//! implement next, rather than failing at load time.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::{
    DebugBreak, FlushInstructionCache, IsDebuggerPresent,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// What an unimplemented import does when called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnimplementedPolicy {
    /// Log, break into an attached debugger, then abort. The default:
    /// silently continuing usually crashes later and further from the cause.
    #[default]
    Trap,
    /// Log once per import and return 0. Useful to push through bring-up.
    ReturnZero,
}

/// Identifies one unresolved import. Leaked: lives as long as the process.
#[derive(Debug)]
pub struct ImportSite {
    pub dll: String,
    pub symbol: String,
    pub policy: UnimplementedPolicy,
    pub warned: AtomicBool,
}

impl ImportSite {
    /// Returns true only for the caller that owns the one-time warning.
    fn should_warn(&self) -> bool {
        if self.warned.load(Ordering::Relaxed) {
            return false;
        }
        self.warned
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }
}

extern "system" fn unimplemented_import(site: &'static ImportSite) -> u64 {
    match site.policy {
        UnimplementedPolicy::ReturnZero => {
            if site.should_warn() {
                tracing::warn!(dll = %site.dll, symbol = %site.symbol, "unimplemented import: called, returning 0 (said once)");
            }
            0
        }
        UnimplementedPolicy::Trap => {
            tracing::error!(dll = %site.dll, symbol = %site.symbol, "unimplemented import: called");
            // Into the crash log too: `abort` ends the process without
            // running the handlers that write it.
            let (dll, symbol) = (&site.dll, &site.symbol);
            let text = format!("larp: unimplemented import {dll}!{symbol} called");
            crate::log_crash(&text);
            // SAFETY: plain Win32 calls without preconditions.
            unsafe {
                if IsDebuggerPresent() != 0 {
                    DebugBreak();
                }
            }
            std::process::abort();
        }
    }
}

const THUNK_SIZE: usize = 32;

fn check_instruction_cache_flush(result: i32) -> Result<()> {
    if result == 0 {
        bail!(
            "FlushInstructionCache for import stubs failed: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

/// Executable memory holding one stub per unresolved import.
pub(crate) struct ThunkBlock {
    base: *mut u8,
    len: usize,
    used: usize,
}

impl ThunkBlock {
    /// Reserves room for `count` stubs (writable until [`Self::seal`]).
    pub(crate) fn new(count: usize) -> Result<Self> {
        let len = (count.max(1) * THUNK_SIZE).next_multiple_of(4096);
        // SAFETY: fresh anonymous allocation; no existing memory is touched.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        } as *mut u8;
        if base.is_null() {
            bail!(
                "VirtualAlloc for import stubs failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(ThunkBlock { base, len, used: 0 })
    }

    /// Emits a stub for `site` and returns its address.
    pub(crate) fn emit(&mut self, site: &'static ImportSite) -> Result<usize> {
        if self.used + THUNK_SIZE > self.len {
            bail!("import stub block is full");
        }
        let mut code = [0xCC_u8; THUNK_SIZE]; // int3 padding
        code[0..2].copy_from_slice(&[0x48, 0xB9]);
        code[2..10].copy_from_slice(&(site as *const ImportSite as u64).to_le_bytes());
        code[10..12].copy_from_slice(&[0x48, 0xB8]);
        let handler = unimplemented_import as extern "system" fn(&'static ImportSite) -> u64;
        code[12..20].copy_from_slice(&(handler as *const () as u64).to_le_bytes());
        code[20..22].copy_from_slice(&[0xFF, 0xE0]);
        // SAFETY: `used + THUNK_SIZE <= len`, and the block is still writable.
        let at = unsafe {
            let at = self.base.add(self.used);
            std::ptr::copy_nonoverlapping(code.as_ptr(), at, THUNK_SIZE);
            at
        };
        self.used += THUNK_SIZE;
        Ok(at as usize)
    }

    /// Makes the block read+execute. The block is intentionally leaked:
    /// title code may hold these addresses for the life of the process.
    pub(crate) fn seal(self) -> Result<()> {
        let mut old = 0;
        // SAFETY: `base..base+len` is the allocation made in `new`.
        let ok = unsafe { VirtualProtect(self.base as _, self.len, PAGE_EXECUTE_READ, &mut old) };
        if ok == 0 {
            bail!(
                "VirtualProtect for import stubs failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: flushing our own process's instruction cache for our own block.
        let flushed =
            unsafe { FlushInstructionCache(GetCurrentProcess(), self.base as _, self.len) };
        check_instruction_cache_flush(flushed)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ImportSite, UnimplementedPolicy, check_instruction_cache_flush};
    use std::hint::black_box;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;

    fn measure_parallel_old(counter: &AtomicU64, calls_per_thread: usize) -> f64 {
        let start = Instant::now();
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        for _ in 0..calls_per_thread {
                            black_box(counter.fetch_add(1, Ordering::Relaxed));
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().expect("benchmark worker panicked");
            }
        });
        start.elapsed().as_secs_f64() * 1e9 / (calls_per_thread * 4) as f64
    }

    fn measure_parallel_new(site: &ImportSite, calls_per_thread: usize) -> f64 {
        let start = Instant::now();
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        for _ in 0..calls_per_thread {
                            black_box(site.should_warn());
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().expect("benchmark worker panicked");
            }
        });
        start.elapsed().as_secs_f64() * 1e9 / (calls_per_thread * 4) as f64
    }

    #[test]
    fn import_stub_seal_reports_instruction_cache_flush_failure() {
        assert!(check_instruction_cache_flush(0).is_err());
        assert!(check_instruction_cache_flush(1).is_ok());
    }

    #[test]
    fn return_zero_warning_is_claimed_once_under_contention() {
        let site = ImportSite {
            dll: "missing.dll".to_owned(),
            symbol: "missing".to_owned(),
            policy: UnimplementedPolicy::ReturnZero,
            warned: AtomicBool::new(false),
        };
        let winners = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| (0..256).filter(|_| site.should_warn()).count()))
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("warning worker panicked"))
                .sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert!(!site.should_warn());
    }

    /// Run with cargo test -p larp-loader --release --lib return_zero_warning_cost -- --ignored --nocapture.
    #[test]
    #[ignore = "CPU microbenchmark; run on an idle machine"]
    fn return_zero_warning_cost() {
        const CALLS: usize = 1_000_000;
        const THREADS: usize = 4;
        const ROUNDS: usize = 7;
        let counter = AtomicU64::new(0);
        let site = ImportSite {
            dll: "bench.dll".to_owned(),
            symbol: "missing".to_owned(),
            policy: UnimplementedPolicy::ReturnZero,
            warned: AtomicBool::new(true),
        };
        let site = black_box(&site);
        let mut old_single = Vec::with_capacity(ROUNDS);
        let mut new_single = Vec::with_capacity(ROUNDS);
        let mut old_parallel = Vec::with_capacity(ROUNDS);
        let mut new_parallel = Vec::with_capacity(ROUNDS);
        for round in 0..ROUNDS {
            if round % 2 == 0 {
                let start = Instant::now();
                for _ in 0..CALLS {
                    black_box(counter.fetch_add(1, Ordering::Relaxed));
                }
                old_single.push(start.elapsed().as_secs_f64() * 1e9 / CALLS as f64);

                let start = Instant::now();
                for _ in 0..CALLS {
                    black_box(site.should_warn());
                }
                new_single.push(start.elapsed().as_secs_f64() * 1e9 / CALLS as f64);

                old_parallel.push(measure_parallel_old(&counter, CALLS / THREADS));
                new_parallel.push(measure_parallel_new(site, CALLS / THREADS));
            } else {
                let start = Instant::now();
                for _ in 0..CALLS {
                    black_box(site.should_warn());
                }
                new_single.push(start.elapsed().as_secs_f64() * 1e9 / CALLS as f64);

                let start = Instant::now();
                for _ in 0..CALLS {
                    black_box(counter.fetch_add(1, Ordering::Relaxed));
                }
                old_single.push(start.elapsed().as_secs_f64() * 1e9 / CALLS as f64);

                new_parallel.push(measure_parallel_new(site, CALLS / THREADS));
                old_parallel.push(measure_parallel_old(&counter, CALLS / THREADS));
            }
        }
        old_single.sort_by(f64::total_cmp);
        new_single.sort_by(f64::total_cmp);
        old_parallel.sort_by(f64::total_cmp);
        new_parallel.sort_by(f64::total_cmp);
        let old_single = old_single[ROUNDS / 2];
        let new_single = new_single[ROUNDS / 2];
        let old_parallel = old_parallel[ROUNDS / 2];
        let new_parallel = new_parallel[ROUNDS / 2];
        println!(
            "single-thread: fetch_add {old_single:.2} ns/call, load {new_single:.2} ns/call ({:.2}x); 4-thread: fetch_add {old_parallel:.2} ns/call, load {new_parallel:.2} ns/call ({:.2}x)",
            old_single / new_single,
            old_parallel / new_parallel,
        );
    }
}
