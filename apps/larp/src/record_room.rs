//! Grow the final allocation behind the frame heaps before the title constructs
//! its free list and GPU view. Even the larger pool can run out. The allocator
//! publishes its result after unlocking, so only its actual null result can
//! decide which worker needs scratch space.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use larp_game::hooks::RecordPool;
use larp_loader::PreparedImage;

/// The original instructions from index publication through the faulting store.
pub(crate) struct Plan {
    pool: RecordPool,
    tail: Vec<u8>,
}

/// Keep the store and intervening bytes from the hash-identified file. Image
/// preparation changes headers and TLS metadata, leaving these instructions intact.
pub(crate) fn plan(image: &PreparedImage) -> Option<Plan> {
    let pool = larp_game::hooks::hooks(&image.original_hash.to_hex())?
        .heap_events?
        .record_pool;
    let pool = configured(pool, std::env::var_os(SWITCH).as_deref())?;
    let start = image
        .info
        .rva_to_file_offset(u32::try_from(pool.taken.rva).ok()?)? as usize;
    Plan::from_allocator(pool, image.bytes.get(start..)?)
}

const SWITCH: &str = "LARP_RECORD_POOL";

// Zero skips both patches. Positive targets keep the guard even at stock size.
// Only narrow the plan's private copy of the return-list limit.
fn configured(mut pool: RecordPool, value: Option<&std::ffi::OsStr>) -> Option<RecordPool> {
    let count = larp_core::switch::number_in::<usize>(SWITCH, value).unwrap_or(pool.most);
    if count == 0 {
        return None;
    }
    pool.most = count.clamp(pool.stock, pool.most);
    Some(pool)
}

static POOL: OnceLock<RecordPool> = OnceLock::new();

impl Plan {
    fn from_allocator(pool: RecordPool, code: &[u8]) -> Option<Self> {
        // Include even the longest x86 instruction at the store.
        let len = pool.store.checked_sub(pool.taken.rva)?.checked_add(15)?;
        let tail = code.get(..len)?.to_vec();
        Some(Self { pool, tail })
    }

    fn checks(&self) -> [(usize, &[u8], &str); 3] {
        let r = &self.pool;
        [
            (r.laid_out.rva, &r.laid_out.bytes, "frame layout"),
            (r.taken.rva, r.taken.entry, "record publication"),
            (r.taken.rva, &self.tail, "allocator through store"),
        ]
    }

    /// Install the guard first so a failed layout hook still leaves a safe stock pool.
    ///
    /// # Safety
    /// `image` maps the exact file used to create this plan. No title thread
    /// may run until installation finishes.
    pub(crate) unsafe fn install(self, image: &larp_loader::LoadedImage) {
        let base = image.base();
        // SAFETY: both ranges are in this build's mapped code. Check both
        // before either patch, including the unmodified store at +0x4F3FC13.
        let mismatches = unsafe {
            crate::hooks::verify_image_bytes(
                base,
                image.info().size_of_image as usize,
                &self.checks(),
            )
        };
        if !mismatches.is_empty() {
            tracing::warn!(?mismatches, "record pool: unexpected code, hooks skipped");
            return;
        }
        let r = self.pool;
        let layout = base + r.laid_out.rva;
        let taken = base + r.taken.rva;
        let stub = taken_stub(base + r.none, r.taken.entry, full as *const () as usize);
        // SAFETY: two complete instructions with no interior branch target.
        // RSI and RDI are live here, the volatile registers are dead except
        // EAX (replaced on failure). pushfq/popfq preserve flags on both paths.
        // In the retail continuation through ret at +0x4F3FC30, no instruction
        // reads flags before add rsp,28h overwrites them. The tail check ends
        // at +0x4F3FC21 and the whole-image hash covers the rest.
        // RSP is 16-aligned here. The stub call, pushfq and shadow space use
        // 8 + 8 + 32 = 48 bytes, so RSP stays aligned before call rax and
        // full enters with RSP % 16 == 8. Using 28h here would misalign it.
        if let Err(e) = unsafe { larp_loader::call_stub(taken, r.taken.entry, &stub) } {
            tracing::warn!("record pool: guard unavailable ({e}), keeping original size");
            return;
        }
        if r.most == r.stock || POOL.set(r).is_err() {
            return;
        }
        // SAFETY: verified direct call to the returning frame layout function,
        // before title execution. The cookie identifies its mapped globals.
        if let Err(e) =
            unsafe { larp_loader::call_after(layout, &r.laid_out.bytes, laid_out, base) }
        {
            tracing::warn!("record pool: keeping original size ({e})");
        }
    }
}

fn expanded_bytes(
    r: &RecordPool,
    records: usize,
    bytes: u32,
    region: usize,
    size: usize,
) -> Option<u32> {
    if !r.seen.contains(&size)
        || region == 0
        || records < region
        || bytes as usize != r.stock.checked_mul(r.record)?
    {
        return None;
    }
    let wanted = r.most.checked_mul(r.record)?;
    if wanted <= bytes as usize || records.checked_add(wanted)? > region.checked_add(size)? {
        return None;
    }
    u32::try_from(wanted).ok()
}

fn laid_out(_: usize, base: usize) {
    let Some(r) = POOL.get() else { return };
    // SAFETY: install supplied this image's base. The layout thread has just
    // written these aligned globals and will construct the pool from them next.
    unsafe {
        let read = |rva| ((base + rva) as *const usize).read_volatile();
        let size = (base + r.bytes) as *mut u32;
        let old = size.read_volatile();
        if let Some(new) =
            expanded_bytes(r, read(r.records), old, read(r.region), read(r.region_size))
        {
            size.write_volatile(new);
            tracing::info!(
                "record pool: expanded from {} to {} records",
                r.stock,
                r.most
            );
        } else {
            tracing::warn!("record pool: unexpected extent, keeping {old} bytes");
        }
    }
}

// Wine can place PE TLS at only 16-byte alignment. Align inside the buffer
// so even the reference to Scratch has no extra alignment requirement.
struct Scratch(UnsafeCell<[u8; 128]>);

impl Scratch {
    fn aligned(&self) -> *mut u8 {
        let base = self.0.get().cast::<u8>();
        let offset = base.addr().wrapping_neg() & 63;
        // SAFETY: offset <= 63, so offset + 64 <= 127 < 128. The entire
        // cache line is private to this buffer and add preserves provenance.
        unsafe { base.add(offset) }
    }
}

thread_local! {
    static SCRATCH: Scratch = const { Scratch(UnsafeCell::new([0; 128])) };
}

static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Total writes redirected to scratch, for the periodic heap report.
pub(crate) fn refused() -> u64 {
    REFUSED.load(Ordering::Relaxed)
}

extern "system" fn full() -> *mut u8 {
    if REFUSED.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            "record pool: full, affected draws may lack textures until rebuilt (said once)"
        );
    }
    SCRATCH.with(Scratch::aligned)
}

// Once the title releases its lock, the free list can already have changed.
// Keep the winner's RDI/EAX and condition flags intact across both paths.
// Only the loser writes to a private sink and publishes the title's reserved
// index, never a scratch address.
fn taken_stub(none: usize, publish: &[u8], overflow: usize) -> Vec<u8> {
    // The title's return-site continuation uses RDI/EAX before its epilogue;
    // RCX is dead here. MOV/JRCXZ preserve flags on success,
    // avoiding a flags save and stack adjustment on every successful allocation.
    let mut code = vec![0x48, 0x89, 0xF9, 0xE3, 0]; // mov rcx,rdi; jrcxz overflow
    let publish_at = code.len();
    code.extend(publish); // mov [rsi],eax; mov rax,rdi
    code.push(0xC3); // ret

    let overflow_at = code.len();
    code.extend([0x9C, 0x48, 0x83, 0xEC, 0x20, 0x48, 0xB8]); // pushfq; shadow space; mov rax,overflow
    code.extend(overflow.to_le_bytes());
    code.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x20, 0x48, 0x89, 0xC7]); // call rax; add rsp,20h; mov rdi,rax
    code.push(0xA1); // mov eax,[absolute none] (moffs64)
    code.extend(none.to_le_bytes());
    code.push(0x9D); // popfq

    let back = code.len();
    code.push(0xEB); // jmp short to the shared publish sequence
    code.push(
        i8::try_from(publish_at as isize - (back as isize + 2)).expect("publish is within rel8")
            as u8,
    );
    code[4] = i8::try_from(overflow_at - 5).expect("fixed null path fits rel8") as u8;
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        PAGE_EXECUTE_READ, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    fn pool() -> RecordPool {
        larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3)
            .unwrap()
            .heap_events
            .unwrap()
            .record_pool
    }

    #[test]
    fn record_pool_switch_controls_both_hooks() {
        let read = |value: Option<&str>| configured(pool(), value.map(std::ffi::OsStr::new));
        for value in [None, Some(""), Some("  "), Some("invalid"), Some("50000")] {
            assert_eq!(read(value).unwrap().most, 40_000, "{value:?}");
        }
        assert!(read(Some("0")).is_none());
        for value in ["1", "20000"] {
            assert_eq!(read(Some(value)).unwrap().most, 20_000);
        }
        let r = read(Some("30000")).unwrap();
        assert_eq!(
            expanded_bytes(&r, 0x50FD_0000, 960_000, 0x4EBD_0000, 49_283_072),
            Some(1_440_000)
        );
    }

    #[test]
    fn unseen_region_with_enough_space_stays_stock() {
        let grow = |size| expanded_bytes(&pool(), 0x50FD_0000, 960_000, 0x4EBD_0000, size);
        assert_eq!(grow(49_283_072), Some(1_920_000));
        assert_eq!(grow(49_283_073), None);
    }

    #[test]
    fn only_a_complete_pool_inside_committed_slack_grows() {
        let r = pool();
        let region = 0x4EBD_0000;
        let exact = 49_283_072;
        let records = region + exact - 1_920_000;
        let grow = |bytes, size| expanded_bytes(&r, records, bytes, region, size);
        assert_eq!(grow(960_000, exact), Some(1_920_000));
        assert_eq!(
            expanded_bytes(&r, records + 1, 960_000, region, exact),
            None
        );
        for bytes in [0, 959_999, 960_048, 1_920_000] {
            assert_eq!(grow(bytes, exact), None);
        }
        assert_eq!(
            expanded_bytes(
                &r,
                usize::MAX - exact + 1,
                960_000,
                usize::MAX - exact + 1,
                exact
            ),
            None
        );
        assert_eq!(expanded_bytes(&r, region - 1, 960_000, region, exact), None);
        assert_eq!(
            expanded_bytes(&r, usize::MAX - 8, 960_000, region, exact),
            None
        );
        assert_eq!(expanded_bytes(&r, records, 960_000, 0, exact), None);
    }

    #[test]
    fn both_sites_and_the_unpatched_store_must_match_before_install() {
        let mut pool = pool();
        pool.store = 5 + (pool.store - pool.taken.rva);
        pool.laid_out.rva = 0;
        pool.taken.rva = 5;
        let mut image = [0x90; 33];
        image[..10].copy_from_slice(&[0xE8, 0x4B, 0xDA, 0, 0, 0x89, 0x06, 0x48, 0x89, 0xF8]);
        assert!(Plan::from_allocator(pool, &image[5..32]).is_none());
        let plan = Plan::from_allocator(pool, &image[5..]).unwrap();
        let matches = |bytes: &[u8]| {
            // SAFETY: all checks are relative to the live test slice.
            unsafe {
                crate::hooks::verify_image_bytes(
                    bytes.as_ptr() as usize,
                    bytes.len(),
                    &plan.checks(),
                )
                .is_empty()
            }
        };
        assert!(matches(&image));
        for i in 0..image.len() {
            let mut changed = image;
            changed[i] ^= 1;
            assert!(!matches(&changed), "byte {i}");
        }
        assert!(!matches(&image[..18]));
    }

    #[test]
    fn scratch_contains_a_full_cache_line_at_every_base_alignment() {
        assert_eq!(align_of::<Scratch>(), 1);
        assert_eq!(size_of::<Scratch>(), 128);
        let mut bytes = [0u8; 128 + 63];
        for offset in 0..64 {
            let base = bytes[offset..].as_mut_ptr();
            // SAFETY: the layout checks above permit a Scratch at every byte.
            // All 128 bytes are initialized and exclusively borrowed this iteration.
            let scratch = unsafe { &*base.cast::<Scratch>() };
            let ptr = scratch.aligned().addr();
            assert_eq!(ptr % 64, 0);
            assert!(base.addr() <= ptr && ptr + 64 <= base.addr() + 128);
        }
    }

    static NONE: u32 = 77;
    type Allocate = unsafe extern "system" fn(&mut u32, *mut u8, u32) -> *mut u8;

    // Model the allocator after its lock release. Save the nonvolatiles,
    // put the caller's index pointer, allocation and index in RSI/RDI/EAX,
    // then install the supplied stub over the two original instructions.
    fn with_stub(stub: &[u8], test: impl FnOnce(Allocate)) {
        let r = pool();
        let mut code = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x44, 0x89,
            0xC0,
        ];
        let site = code.len();
        code.extend(r.taken.entry);
        // Both RDI and RAX must name the same destination after the call.
        code.extend([0x48, 0x39, 0xF8, 0x74, 0x02, 0x31, 0xC0]); // cmp rax,rdi; je +2; xor eax,eax
        code.extend([0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3]);
        // SAFETY: this test owns the fresh page, calls only the Win64 code
        // above, and joins every worker before freeing it.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                code.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
            let mut old = 0;
            assert_ne!(
                VirtualProtect(page, code.len(), PAGE_EXECUTE_READ, &mut old),
                0
            );
            assert_ne!(
                FlushInstructionCache(GetCurrentProcess(), page, code.len()),
                0
            );
            larp_loader::call_stub(page as usize + site, r.taken.entry, stub).unwrap();
            test(std::mem::transmute::<*mut std::ffi::c_void, Allocate>(page));
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }

    fn with_allocator(test: impl FnOnce(Allocate)) {
        let r = pool();
        let stub = taken_stub(
            &raw const NONE as usize,
            r.taken.entry,
            full as *const () as usize,
        );
        with_stub(&stub, test);
    }

    // The pre-optimization implementation, retained only for the ignored A/B benchmark.
    fn baseline_taken_stub(none: usize, publish: &[u8], overflow: usize) -> Vec<u8> {
        let mut code = vec![0x9C, 0x48, 0x85, 0xFF, 0x75, 0]; // pushfq; test rdi,rdi; jnz popfq
        code.extend([0x48, 0x83, 0xEC, 0x20, 0x48, 0xB8]);
        code.extend(overflow.to_le_bytes());
        code.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x20]);
        code.extend([0x48, 0x89, 0xC7, 0x48, 0xB9]);
        code.extend(none.to_le_bytes());
        code.extend([0x8B, 0x01]);
        code[5] = i8::try_from(code.len() - 6).expect("fixed null path fits rel8") as u8;
        code.push(0x9D);
        code.extend(publish);
        code.push(0xC3);
        code
    }

    fn measure_stub(stub: &[u8], iterations: usize) -> f64 {
        use std::hint::black_box;
        use std::time::Instant;

        let mut nanos = 0.0;
        with_stub(stub, |run| {
            let mut index = 0u32;
            let mut record = [0u8; 48];
            let record = record.as_mut_ptr();
            let start = Instant::now();
            for _ in 0..iterations {
                let returned = unsafe { run(black_box(&mut index), black_box(record), 42) };
                black_box(returned);
            }
            nanos = start.elapsed().as_nanos() as f64 / iterations as f64;
            assert_eq!(index, 42);
        });
        nanos
    }

    #[test]
    #[ignore = "manual A/B benchmark for the record-pool allocation success path"]
    fn taken_stub_fast_path_benchmark() {
        const ITERATIONS: usize = 5_000_000;
        const SAMPLES: usize = 9;

        let r = pool();
        let none = &raw const NONE as usize;
        let overflow = full as *const () as usize;
        let baseline = baseline_taken_stub(none, r.taken.entry, overflow);
        let optimized = taken_stub(none, r.taken.entry, overflow);
        assert_eq!(baseline.len(), 48);
        assert_eq!(optimized.len(), 47);

        let _ = measure_stub(&baseline, 500_000);
        let _ = measure_stub(&optimized, 500_000);

        let mut baseline_samples = Vec::with_capacity(SAMPLES);
        let mut optimized_samples = Vec::with_capacity(SAMPLES);
        for sample in 0..SAMPLES {
            if sample % 2 == 0 {
                baseline_samples.push(measure_stub(&baseline, ITERATIONS));
                optimized_samples.push(measure_stub(&optimized, ITERATIONS));
            } else {
                optimized_samples.push(measure_stub(&optimized, ITERATIONS));
                baseline_samples.push(measure_stub(&baseline, ITERATIONS));
            }
        }
        baseline_samples.sort_by(f64::total_cmp);
        optimized_samples.sort_by(f64::total_cmp);
        let baseline_ns = baseline_samples[SAMPLES / 2];
        let optimized_ns = optimized_samples[SAMPLES / 2];
        let latency_reduction = (1.0 - optimized_ns / baseline_ns) * 100.0;
        let throughput_gain = (baseline_ns / optimized_ns - 1.0) * 100.0;
        eprintln!(
            "record-pool success path: {ITERATIONS} calls x {SAMPLES} samples; baseline={baseline_ns:.2} ns/call, optimized={optimized_ns:.2} ns/call, latency_reduction={latency_reduction:.1}%, throughput_gain={throughput_gain:.1}%"
        );
    }

    #[test]
    fn taken_stub_preserves_condition_flags_on_both_paths() {
        const STATUS_MASK: u64 = 0x8D5; // CF | PF | AF | ZF | SF | OF
        type Probe = unsafe extern "system" fn(*mut u32, *mut u8, u32, u64) -> u64;
        let r = pool();

        let mut code = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, // save rsi, rdi; shadow space
            0x48, 0x89, 0xCE, // mov rsi, rcx
            0x48, 0x89, 0xD7, // mov rdi, rdx
            0x44, 0x89, 0xC0, // mov eax, r8d
            0x9C, 0x41, 0x5A, // pushfq; pop r10
            0x49, 0x81, 0xE2, 0x2A, 0xF7, 0xFF, 0xFF, // and r10, ~0x8D5
            0x49, 0x81, 0xE1, 0xD5, 0x08, 0x00, 0x00, // and r9, 0x8D5
            0x4D, 0x09, 0xCA, // or r10, r9
            0x41, 0x52, 0x9D, // push r10; popfq
        ];
        let site = code.len();
        code.extend(r.taken.entry);
        code.extend([
            0x9C, 0x41, 0x5A, // pushfq; pop r10 (immediately after stub)
            0x48, 0x39, 0xF8, // cmp rax, rdi
            0x74, 0x09, // je ok (skip mov and jmp)
            0x48, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF, // mov rax, -1
            0xEB, 0x03, // jmp done
            0x4C, 0x89, 0xD0, // ok: mov rax, r10
            0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3, // done: restore and ret
        ]);

        let overflow = code.len();
        // mov rax, rsp; and eax, 0xF; mov [rsi+4], eax; ret
        code.extend([0x48, 0x89, 0xE0, 0x83, 0xE0, 0x0F, 0x89, 0x46, 0x04, 0xC3]);

        // SAFETY: the test owns the page through both calls. RSI still points
        // to the two-word array when the probe writes its second word. The
        // wrapper compares the returned RAX to RDI without dereferencing it.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                code.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
            let mut old = 0;
            assert_ne!(
                VirtualProtect(page, code.len(), PAGE_EXECUTE_READ, &mut old),
                0
            );
            assert_ne!(
                FlushInstructionCache(GetCurrentProcess(), page, code.len()),
                0
            );
            let none = &raw const NONE as usize;
            let stub = taken_stub(none, r.taken.entry, page.add(overflow).addr());
            assert_eq!(stub.len(), 47); // fits the detour's 48-byte slot
            assert_eq!(&stub[0..4], &[0x48, 0x89, 0xF9, 0xE3]); // mov rcx,rdi; jrcxz overflow
            assert_eq!(stub[4], 6);
            assert_eq!(&stub[5..10], r.taken.entry); // fast path publishes without touching flags/stack
            assert_eq!(stub[10], 0xC3);
            assert_eq!(stub[11], 0x9C); // flags are saved only on overflow
            assert_eq!(&stub[12..16], &[0x48, 0x83, 0xEC, 0x20]);
            assert_eq!(&stub[28..32], &[0x48, 0x83, 0xC4, 0x20]);
            assert_eq!(stub[35], 0xA1); // mov eax,[absolute none] (moffs64)
            assert_eq!(&stub[36..44], &none.to_le_bytes());
            assert_eq!(stub[44], 0x9D);
            assert_eq!(stub[45], 0xEB); // jump back to shared publish
            assert_eq!(stub[46], (-42i8) as u8);
            larp_loader::call_stub(page as usize + site, r.taken.entry, &stub).unwrap();
            let run: Probe = std::mem::transmute(page);

            let mut record = [0u8; 48];
            for pattern in [0x000u64, STATUS_MASK, 0x001 | 0x080, 0x040 | 0x800] {
                let mut index = [0u32; 2];
                let got_ok = run(index.as_mut_ptr(), record.as_mut_ptr(), 42, pattern);
                assert_ne!(got_ok, u64::MAX, "non-null rax != rdi");
                assert_eq!(got_ok & STATUS_MASK, pattern, "non-null flags");
                assert_eq!(index[0], 42);
                assert_eq!(index[1], 0);

                let mut overflow_index = [0u32; 2];
                let got_null = run(
                    overflow_index.as_mut_ptr(),
                    std::ptr::null_mut(),
                    42,
                    pattern,
                );
                assert_ne!(got_null, u64::MAX, "null rax != rdi");
                assert_eq!(got_null & STATUS_MASK, pattern, "null flags");
                assert_eq!(overflow_index[0], NONE);
                assert_eq!(overflow_index[1], 8, "Win64 callee entry RSP mod 16");
            }
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn one_worker_gets_the_last_record_and_losers_write_only_to_private_scratch() {
        const WORKERS: usize = 6;
        const WAIT: Duration = Duration::from_secs(5);
        let last = Mutex::new(Some([0u8; 48]));
        let (send, results) = mpsc::channel();
        with_allocator(|run| {
            std::thread::scope(|scope| {
                let mut gates = Vec::new();
                for pattern in 1..=WORKERS as u8 {
                    let (gate, wait) = mpsc::channel();
                    gates.push(gate);
                    let send = send.clone();
                    let last = &last;
                    scope.spawn(move || {
                        wait.recv_timeout(WAIT).unwrap();
                        let mut record = last.lock().unwrap().take();
                        let ptr = record
                            .as_mut()
                            .map_or(std::ptr::null_mut(), |r| r.as_mut_ptr());
                        let mut index = 0;
                        // SAFETY: the allocator page remains live through this scope.
                        let dst = unsafe { run(&mut index, ptr, 39_999) };
                        if ptr.is_null() {
                            assert_eq!(index, NONE);
                            assert_eq!(dst, SCRATCH.with(Scratch::aligned));
                            assert_eq!(dst.addr() % 64, 0);
                        } else {
                            assert_eq!((dst, index), (ptr, 39_999));
                        }
                        // SAFETY: checked against this worker's own record or TLS above.
                        unsafe {
                            dst.write_bytes(pattern, 48);
                            assert_eq!(dst.add(0x10).read(), pattern);
                        }
                        send.send((index, dst.addr())).unwrap();
                        drop(send);
                        wait.recv_timeout(WAIT).unwrap(); // keep all TLS addresses live
                    });
                }
                drop(send);
                for gate in &gates {
                    gate.send(()).unwrap();
                }
                let mut winners = 0;
                let mut addresses = std::collections::HashSet::new();
                for _ in 0..WORKERS {
                    let (index, address) = results.recv_timeout(WAIT).unwrap();
                    winners += usize::from(index == 39_999);
                    assert!(addresses.insert(address));
                }
                assert_eq!(winners, 1);
                for gate in gates {
                    gate.send(()).unwrap();
                }
            })
        });
    }
}
