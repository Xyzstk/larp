//! The title's `clzero` zeroing loops, done by stores of ours on processors
//! without `clzero` ([`SWITCH`], on unless an off word).
//!
//! The title zeroes memory with a loop of `clzero`: `clzero` (64-bit
//! address), `add rax, 40h`, `cmp rax, limit`, `jb` back to the `clzero`. On
//! a processor without the instruction (every Intel one) each loop raises
//! one illegal-instruction exception, which `crate::console_insn` does whole
//! ([`crate::console_insn`]'s `zero`). In the world that is tens of thousands
//! of exceptions a second on the title's threads.
//!
//! Here, before the title runs, each such loop in the title's executable
//! sections is found by `crate::console_insn`'s own decoder (so exactly the
//! four instructions the handler takes for the loop) and its first bytes
//! become a jump to a stub of ours that runs the same loop with eight 8-byte
//! stores a line, then jumps to the instruction after the title's `jb`:
//!
//! ```text
//! L: push rcx; mov rcx, rax; and rcx, -64
//!    mov qword [rcx + 8k], 0      ; k = 0..7: the line rax is in
//!    pop rcx
//!    add rax, 40h; cmp rax, limit; jb L
//!    jae <after the title's jb>   ; always taken: the jb was not
//! ```
//!
//! What the title sees is what the loop leaves (see [`stub`]): the same
//! lines zeroed, RAX past them, the flags of the last `cmp`, every other
//! register as it was. The stores are ordinary writes where `clzero`'s are
//! weakly ordered: stronger, never weaker. A store into a page the layer
//! holds read-only or has not committed faults as the title's own write
//! would, and the layer's access handlers key on the address written, not
//! on the instruction's.
//!
//! The jump takes the loop's first 5 bytes, inside its `clzero` and `add` (7
//! bytes at least); the rest of the `add` becomes `nop`s. The `jb` still
//! jumps to the loop's start, now the jump. Code that entered the loop at
//! the `add` would break, so a loop is left to the handler when a linear
//! sweep of its section finds a direct branch into those bytes, or finds no
//! instruction starting at the `clzero` (a prefix before it, or bytes that
//! are not code). The bytes are compared again right before they are
//! written (`crate::detour::patch`). This runs after every other patch of
//! the title's code, so a byte-checked hook that overlaps a loop is placed
//! (or refused) on the title's own bytes first.
//!
//! The stubs have unwind data ([`unwind_data`]), so a stack walk (a crash
//! report, a stack dump, the exception dispatcher) stopped inside one takes
//! off what its `push` put on the stack and goes on through the title
//! function the loop is in, to that function's caller.
//!
//! Where the processor has `clzero` nothing is changed, and a loop not
//! patched here is still done by the handler.

use std::ffi::OsStr;
use std::sync::OnceLock;

use anyhow::{Result, bail};
use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind};
use std::ptr::null_mut;
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0, RtlAddFunctionTable,
    RtlLookupFunctionEntry,
};
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The switch: on unless an off word (and only where the processor lacks
/// `clzero`).
pub const SWITCH: &str = "LARP_ZERO_LOOPS";
/// `clzero` with a 64-bit address (`0F 01 FC`).
const CLZERO: [u8; 3] = [0x0F, 0x01, 0xFC];
/// An address-size prefix: with it, `clzero` takes EAX, not the loop's.
const ADDR32: u8 = 0x67;
/// The bytes decoded from a `clzero`: the loop's four instructions at their
/// longest.
const WINDOW: usize = 64;
/// The room a stub takes in the block of stubs.
const STUB: usize = 96;
/// A stub's code: up to the end of its `pop rcx`, and all of it.
const POPPED: usize = 72;
const STUB_CODE: usize = 88;
/// The room a stub's two UNWIND_INFOs take (see [`unwind_data`]).
const INFO: usize = 36;
/// UNWIND_INFO version 1, its flag for chained unwind information, and the
/// unwind code that allocates 8 bytes on the stack.
const UNWIND_V1: u8 = 1;
const CHAININFO: u8 = 4 << 3;
const UWOP_ALLOC_SMALL: u8 = 2;
/// The most loops patched (a block of stubs and their unwind data of about
/// 2.4 MiB at most).
const MOST: usize = 16 << 10;
/// `IMAGE_SCN_MEM_EXECUTE`.
const EXECUTE: u32 = 0x2000_0000;
/// `jmp rel32`, and the bytes it takes.
const JMP: u8 = 0xE9;
const JMP_LEN: usize = 5;

/// The block of stubs and the loop each one stands for, for crash reports.
struct Stubs {
    block: usize,
    sites: Box<[usize]>,
}
static STUBS: OnceLock<Stubs> = OnceLock::new();

/// The title loop whose stub holds `address`, for a crash report's
/// location. Takes no lock.
pub(crate) fn stub_site(address: usize) -> Option<usize> {
    let stubs = STUBS.get()?;
    stubs.sites.get(address.checked_sub(stubs.block)? / STUB).copied()
}

/// Whether loops are patched, from the switch's value and whether the
/// processor has `clzero` (where it does, the loops never fault).
fn wanted_from(value: Option<&OsStr>, has_clzero: bool) -> bool {
    !has_clzero && larp_core::switch::asked_in(SWITCH, value).unwrap_or(true)
}

/// Whether the host processor has `clzero` (CPUID 8000_0008h EBX bit 0; the
/// extended leaf is read only when the processor says it has it).
fn has_clzero() -> bool {
    use std::arch::x86_64::__cpuid;
    __cpuid(0x8000_0000).eax >= 0x8000_0008 && __cpuid(0x8000_0008).ebx & 1 != 0
}

/// A loop found: where it starts, its limit register's number, the address
/// after its `jb`, the loop's bytes, and how many of them the jump replaces
/// (its `clzero` and `add`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    at: usize,
    limit: usize,
    end: usize,
    bytes: Vec<u8>,
    replaced: usize,
}

impl Found {
    /// The bytes the jump and its `nop`s are written over.
    fn replaced(&self) -> &[u8] {
        &self.bytes[..self.replaced]
    }
}

/// The loops in `code`, which starts at address `start`, by their
/// instructions alone (see [`kept`] for the checks of the code around them).
fn find(code: &[u8], start: usize) -> Vec<Found> {
    let mut found = Vec::new();
    let mut i = 0;
    while let Some(k) = code.get(i..).and_then(|rest| rest.windows(CLZERO.len()).position(|w| w == CLZERO)) {
        let at = i + k;
        i = at + 1;
        if at > 0 && code[at - 1] == ADDR32 {
            continue;
        }
        let window = &code[at..(at + WINDOW).min(code.len())];
        let Some((limit, end)) = crate::console_insn::zero_loop_at(window, (start + at) as u64) else {
            continue;
        };
        // The `add`'s length, from the decoder (the loop is whole in
        // `window`).
        let add = Decoder::with_ip(64, &window[CLZERO.len()..], (start + at + CLZERO.len()) as u64, DecoderOptions::NONE)
            .decode();
        let replaced = CLZERO.len() + add.len();
        let len = end as usize - (start + at);
        if replaced < JMP_LEN || len > window.len() {
            continue;
        }
        found.push(Found { at: start + at, limit, end: end as usize, bytes: window[..len].to_vec(), replaced });
        i = at + len;
    }
    found
}

/// The loops `found` in `code` (starting at address `start`) that may be
/// patched, and how many were refused. A linear sweep of `code` must find an
/// instruction starting at each loop's `clzero`, and no direct branch, call
/// or jump into the bytes after it that the jump replaces (the `add`, which
/// would run from the middle of the jump). A branch to the `clzero` itself or
/// to the `cmp` after the replaced bytes is fine: the first runs the whole
/// loop in the stub, the second the title's own `cmp` and `jb`. Branches
/// through registers or tables are not seen by the sweep.
fn kept(code: &[u8], start: usize, found: Vec<Found>) -> (Vec<Found>, usize) {
    if found.is_empty() {
        return (found, 0);
    }
    // `found` is in address order, as `find` gives it.
    let mut met = vec![false; found.len()];
    let mut entered = vec![false; found.len()];
    let inside = |to: usize| {
        let after = found.partition_point(|f| f.at < to);
        after.checked_sub(1).filter(|&n| to < found[n].at + found[n].replaced)
    };
    let mut decoder = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE);
    let mut ins = Instruction::default();
    while decoder.can_decode() {
        decoder.decode_out(&mut ins);
        if let Ok(n) = found.binary_search_by_key(&(ins.ip() as usize), |f| f.at) {
            met[n] = true;
        }
        if ins.op0_kind() == OpKind::NearBranch64
            && let Some(n) = inside(ins.near_branch_target() as usize)
        {
            entered[n] = true;
        }
    }
    let total = found.len();
    let kept: Vec<Found> = found
        .into_iter()
        .zip(met.into_iter().zip(entered))
        .filter_map(|(f, (met, entered))| {
            if !met {
                tracing::debug!("zero loop at {:#x} left to the handler: no instruction starts there in a sweep", f.at);
            } else if entered {
                tracing::debug!("zero loop at {:#x} left to the handler: a branch enters its first bytes", f.at);
            }
            (met && !entered).then_some(f)
        })
        .collect();
    let refused = total - kept.len();
    (kept, refused)
}

/// The stub for a loop whose limit is the general register `limit`, placed
/// at `at`, which goes on at `end` (see the module); None when `end` is out
/// of a 32-bit jump's reach.
///
/// It does the loop's work exactly. Each pass zeroes the 64 bytes of the
/// line RAX is in (RAX rounded down to 64, as `clzero` takes it), adds 40h
/// to RAX and compares it with the limit, going on while below (`jb`), the
/// first pass before any test as in the title's loop. So the same lines are
/// zeroed and RAX ends where it would. The flags are those of the last
/// `cmp rax, limit` (the `and` and the `add` set some, the `cmp` after them
/// sets every one the loop's `cmp` did). RCX, used for the line's address,
/// is pushed and popped before the `add`, so it and a limit kept in it are
/// as they were at each `cmp`; RSP is back where it was before the `cmp`
/// too. No other register is written.
///
/// The way out is `jae end`, taken every time: it runs only when the `jb`
/// before it was not taken, so with CF clear. It is a conditional branch
/// so that no unwinder reads the stub's last instruction as an epilogue's
/// tail jump (see [`unwind_data`]).
fn stub(limit: usize, at: usize, end: usize) -> Option<Vec<u8>> {
    let mut c = vec![0x51, 0x48, 0x89, 0xC1, 0x48, 0x83, 0xE1, 0xC0]; // push rcx; mov rcx, rax; and rcx, -64
    c.extend([0x48, 0xC7, 0x01, 0, 0, 0, 0]); // mov qword [rcx], 0
    for k in 1..8u8 {
        c.extend([0x48, 0xC7, 0x41, 8 * k, 0, 0, 0, 0]); // mov qword [rcx + 8k], 0
    }
    c.push(0x59); // pop rcx
    debug_assert_eq!(c.len(), POPPED);
    c.extend([0x48, 0x83, 0xC0, 0x40]); // add rax, 40h
    // cmp rax, limit (39 /r: RAX - limit; REX.R for R8-R15)
    let rex = 0x48 | if limit >= 8 { 0x04 } else { 0 };
    c.extend([rex, 0x39, 0xC0 | ((limit as u8 & 7) << 3)]);
    let back = -(c.len() as i64 + 2);
    c.extend([0x72, back as i8 as u8]); // jb L
    let rel = i32::try_from(end as i64 - (at + c.len() + 6) as i64).ok()?;
    c.extend([0x0F, 0x83]); // jae end
    c.extend(rel.to_le_bytes());
    c.push(0xCC);
    debug_assert_eq!(c.len(), STUB_CODE);
    Some(c)
}

/// The title function a loop lies in, from its unwind data: the address
/// its RUNTIME_FUNCTION's offsets count from, the entry, and its frame
/// register byte (the fourth of its UNWIND_INFO).
#[derive(Clone, Copy)]
struct Owner {
    image: usize,
    entry: IMAGE_RUNTIME_FUNCTION_ENTRY,
    frame: u8,
}

/// The function `at` lies in, as a stack walk finds it; None for code no
/// unwind data covers (a leaf function: its return address is at RSP).
fn owner_of(at: usize) -> Option<Owner> {
    let mut image = 0u64;
    // SAFETY: looks up the function table entry covering `at`, if any.
    let entry = unsafe { RtlLookupFunctionEntry(at as u64, &mut image, null_mut()) };
    if entry.is_null() {
        return None;
    }
    // SAFETY: the entry the lookup gave, in `image`, whose unwind
    // information lies in that image with the frame register in its fourth
    // byte (as `crate::crash::unwind_into` reads it).
    unsafe {
        let entry = *entry;
        let frame = ((image as usize + entry.Anonymous.UnwindInfoAddress as usize) as *const u8).add(3).read();
        Some(Owner { image: image as usize, entry, frame })
    }
}

/// The unwind data of the stubs at `block` (`STUB` bytes apart, the `n`th
/// for `owners[n]`; false in `placed` for a slot left empty), with their
/// UNWIND_INFOs at `infos` (`INFO` bytes a stub), for a table whose offsets
/// count from `image`, the title image's base, which every owner must have:
/// the UNWIND_INFOs' bytes and the table's entries in address order. None
/// when an offset does not fit in 32 bits (the block lies above the image).
///
/// A stub is entered by a jump from inside a title function, never called,
/// so a walk that meets it must go on as if in that function at the loop.
/// Each stub has two entries:
///
/// - From its `push rcx` to the end of its `pop rcx`: a one-byte prolog
///   that allocates 8 bytes (`UWOP_ALLOC_SMALL`), so a walk stopped after
///   the push (in the stores, or at the pop) takes the saved RCX off first.
///   Stopped at the push itself, the prolog has not run and nothing is
///   taken off. Each pass enters at the push again, after the last pass's
///   pop: the same state as the first.
/// - From the `add` to its end: no codes of its own.
///
/// Both chain to the owner's RUNTIME_FUNCTION (`UNW_FLAG_CHAININFO`), whose
/// codes the unwinder then applies as in the function's body, where the
/// loop is, and copy its frame register. The owner's entry is copied as it
/// is: its offsets, and those of any entry its own unwind information
/// chains to in turn (a function shrink-wrapped more than once), count from
/// the title image's base, which is the table's. For a loop in a leaf
/// function (no owner) the first entry has no chain and the tail none at
/// all: the return address is at RSP there, which is what a walk without
/// an entry reads.
fn unwind_data(
    image: usize,
    block: usize,
    infos: usize,
    owners: &[Option<Owner>],
    placed: &[bool],
) -> Option<(Vec<u8>, Vec<IMAGE_RUNTIME_FUNCTION_ENTRY>)> {
    let rva = |at: usize| u32::try_from(at.checked_sub(image)?).ok();
    let chained = |o: &Owner| -> [u8; 12] {
        let mut e = [0; 12];
        e[0..4].copy_from_slice(&o.entry.BeginAddress.to_le_bytes());
        e[4..8].copy_from_slice(&o.entry.EndAddress.to_le_bytes());
        // SAFETY: plain data; the field is the UNWIND_INFO's offset.
        e[8..12].copy_from_slice(&unsafe { o.entry.Anonymous.UnwindInfoAddress }.to_le_bytes());
        e
    };
    let entry = |begin: usize, end: usize, info: usize| -> Option<IMAGE_RUNTIME_FUNCTION_ENTRY> {
        Some(IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: rva(begin)?,
            EndAddress: rva(end)?,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 { UnwindInfoAddress: rva(info)? },
        })
    };
    let mut bytes = vec![0u8; owners.len() * INFO];
    let mut table = Vec::with_capacity(owners.len() * 2);
    for (n, (owner, &placed)) in owners.iter().zip(placed).enumerate() {
        if !placed {
            continue;
        }
        let stub = block + n * STUB;
        let info = &mut bytes[n * INFO..(n + 1) * INFO];
        let flags = if owner.is_some() { UNWIND_V1 | CHAININFO } else { UNWIND_V1 };
        let frame = owner.map_or(0, |o| o.frame);
        // The push's: version and flags, prolog of 1 byte, one code (padded
        // to two), the frame register; the code: at offset 1,
        // UWOP_ALLOC_SMALL of (0 + 1) * 8 bytes.
        info[..8].copy_from_slice(&[flags, 1, 1, frame, 1, UWOP_ALLOC_SMALL, 0, 0]);
        table.push(entry(stub, stub + POPPED, infos + n * INFO)?);
        if let Some(owner) = owner {
            debug_assert_eq!(owner.image, image);
            let chain = chained(owner);
            info[8..20].copy_from_slice(&chain);
            // The tail's: no prolog, no codes, the chain.
            info[20..24].copy_from_slice(&[flags, 0, 0, frame]);
            info[24..36].copy_from_slice(&chain);
            table.push(entry(stub + POPPED, stub + STUB_CODE, infos + n * INFO + 20)?);
        }
    }
    Some((bytes, table))
}

/// Loops patched, and loops found but left to the handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    patched: usize,
    refused: usize,
}

/// Patches the zeroing loops in `ranges` (address, bytes) of the image at
/// `base` of `size` bytes: each a jump to a stub of ours, in a block above
/// the image.
///
/// # Safety
/// The ranges are mapped title code that no thread runs yet.
unsafe fn patch(base: usize, size: usize, ranges: &[(usize, usize)]) -> Result<Outcome> {
    let above = |len: usize| -> Result<usize> {
        Ok(crate::tls::near_block_above(base, size, len)? as usize)
    };
    // SAFETY: the caller's promise; the block is fresh and ours.
    unsafe { patch_into(base, ranges, above) }
}

/// [`patch`], with the block of `len` bytes for the stubs from `allocate`:
/// writable, zeroed, ours alone, and above the image within reach of its
/// code.
///
/// # Safety
/// As [`patch`]'s, and the block is as said.
unsafe fn patch_into(
    base: usize,
    ranges: &[(usize, usize)],
    allocate: impl FnOnce(usize) -> Result<usize>,
) -> Result<Outcome> {
    let mut found = Vec::new();
    let mut refused = 0;
    for &(at, len) in ranges {
        // SAFETY: the caller's mapped code.
        let code = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        let (kept, left) = kept(code, at, find(code, at));
        found.extend(kept);
        refused += left;
    }
    if found.is_empty() {
        return Ok(Outcome { patched: 0, refused });
    }
    refused += found.len().saturating_sub(MOST);
    found.truncate(MOST);
    let owners: Vec<Option<Owner>> = found.iter().map(|f| owner_of(f.at)).collect();
    // Above the image, so that the table's offsets count from the image's
    // base, as the owners' own (and those they chain to) do.
    // The stubs, then their UNWIND_INFOs, then the table of their entries
    // (two a stub at most), all in one block that is never freed.
    let infos = found.len() * STUB;
    let table_at = infos + found.len() * INFO;
    let block_len = (table_at + found.len() * 2 * size_of::<IMAGE_RUNTIME_FUNCTION_ENTRY>()).next_multiple_of(4096);
    let block = allocate(block_len)?;
    let mut placed = vec![false; found.len()];
    for (n, f) in found.iter().enumerate() {
        // A loop whose unwind data is another image's is left to the
        // handler: the table counts from this one's base.
        if owners[n].is_some_and(|o| o.image != base) {
            tracing::debug!("zero loop at {:#x} left to the handler: its unwind data is another image's", f.at);
            continue;
        }
        let Some(code) = stub(f.limit, block + n * STUB, f.end) else {
            continue;
        };
        placed[n] = true;
        // SAFETY: our fresh writable block, `STUB` bytes a loop.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (block + n * STUB) as *mut u8, code.len()) };
    }
    let Some((info_bytes, table)) = unwind_data(base, block, block + infos, &owners, &placed) else {
        bail!("the stubs' unwind data is out of 32-bit reach of the title's");
    };
    let functions = (block + table_at) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY;
    // SAFETY: our fresh writable block, with room for both (4-aligned).
    unsafe {
        std::ptr::copy_nonoverlapping(info_bytes.as_ptr(), (block + infos) as *mut u8, info_bytes.len());
        std::ptr::copy_nonoverlapping(table.as_ptr(), functions, table.len());
    }
    let mut old = 0;
    // SAFETY: our block.
    if unsafe { VirtualProtect(block as _, block_len, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!("VirtualProtect(zero loop stubs) failed: {}", std::io::Error::last_os_error());
    }
    // SAFETY: our block, now code.
    unsafe { FlushInstructionCache(GetCurrentProcess(), block as _, block_len) };
    // Before any jump to a stub is written; the table stays in the block,
    // registered for the life of the process, as the stubs are. Wine bounds
    // a table from `base` to its last entry, not from its first, and looks
    // a pc up in the first table so bounded: there this one also spans the
    // image (whose code is found by its module first) and anything between
    // the image and the block.
    // SAFETY: `table.len()` entries at `functions`, in address order, whose
    // offsets count from the image's base.
    if !table.is_empty() && !unsafe { RtlAddFunctionTable(functions, table.len() as u32, base as u64) } {
        bail!("the stubs' unwind data was refused");
    }
    let _ = STUBS.set(Stubs { block, sites: found.iter().map(|f| f.at).collect() });
    let mut patched = 0;
    for (n, f) in found.iter().enumerate() {
        let rel = i32::try_from((block + n * STUB) as i64 - (f.at + JMP_LEN) as i64);
        let (true, Ok(rel)) = (placed[n], rel) else {
            refused += 1;
            continue;
        };
        let mut new = vec![0x90; f.replaced];
        new[0] = JMP;
        new[1..JMP_LEN].copy_from_slice(&rel.to_le_bytes());
        // The whole loop is still what was decoded: `patch` compares only
        // the bytes it writes over.
        // SAFETY: the caller's mapped code; `bytes` is the loop's length.
        let now = unsafe { std::slice::from_raw_parts(f.at as *const u8, f.bytes.len()) };
        if now != f.bytes {
            tracing::debug!("zero loop at {:#x} not patched: its bytes changed", f.at);
            refused += 1;
            continue;
        }
        // SAFETY: the caller's code, whose bytes `patch` compares again.
        match unsafe { crate::detour::patch(f.at, f.replaced(), &new) } {
            Ok(()) => patched += 1,
            Err(e) => {
                tracing::debug!("zero loop at {:#x} not patched: {e}", f.at);
                refused += 1;
            }
        }
    }
    Ok(Outcome { patched, refused })
}

/// Patches the title's zeroing loops where [`SWITCH`] and the processor ask
/// for it, and says so in one line.
///
/// # Safety
/// `base` is the mapped title image `info` describes; no title thread runs
/// yet, and every other patch of its code is in place.
pub unsafe fn install(base: usize, info: &larp_pe::ImageInfo) {
    if has_clzero() {
        tracing::info!("zero loops: not used, the processor has clzero");
        return;
    }
    if !wanted_from(std::env::var_os(SWITCH).as_deref(), false) {
        tracing::info!("zero loops: off ({SWITCH}), clzero loops are emulated each time");
        return;
    }
    let ranges: Vec<(usize, usize)> = info
        .sections
        .iter()
        .filter(|s| s.characteristics & EXECUTE != 0)
        .map(|s| {
            let len = if s.virtual_size == 0 { s.file_size } else { s.virtual_size };
            (base + s.rva as usize, len as usize)
        })
        .collect();
    let started = std::time::Instant::now();
    // SAFETY: the image's executable sections, mapped at `base`; the
    // caller's promise.
    match unsafe { patch(base, info.size_of_image as usize, &ranges) } {
        Ok(Outcome { patched, refused }) => tracing::info!(
            "zero loops: patched {patched} clzero loops to stores of ours, refused {refused} (left to the handler), in {} ms ({SWITCH}=0 turns this off)",
            started.elapsed().as_millis()
        ),
        Err(e) => tracing::warn!("zero loops: none patched: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `mov rax, rcx; L: clzero; add rax, 40h; cmp rax, <limit>; jb L;
    /// ret`, the limit's `cmp` given; and where its `clzero` is.
    fn looped(cmp: [u8; 3]) -> (Vec<u8>, usize) {
        let mut c = vec![0x48, 0x89, 0xC8];
        let at = c.len();
        c.extend(CLZERO);
        c.extend([0x48, 0x83, 0xC0, 0x40]);
        c.extend(cmp);
        let back = at as i64 - (c.len() as i64 + 2);
        c.extend([0x72, back as i8 as u8, 0xC3]);
        (c, at)
    }

    /// `find`, then `kept`.
    fn loops(code: &[u8], start: usize) -> (Vec<Found>, usize) {
        kept(code, start, find(code, start))
    }

    #[test]
    fn the_loop_is_found_with_its_limit_and_end() {
        let (code, at) = looped([0x48, 0x39, 0xD0]); // cmp rax, rdx
        let (found, refused) = loops(&code, 0x1000);
        assert_eq!((found.len(), refused), (1, 0));
        assert_eq!(found[0].at, 0x1000 + at);
        assert_eq!(found[0].limit, 2);
        assert_eq!(found[0].end, 0x1000 + code.len() - 1);
        assert_eq!(found[0].replaced(), [0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40]);
        assert_eq!(found[0].bytes, code[at..code.len() - 1]);
    }

    #[test]
    fn other_code_after_a_clzero_is_no_loop() {
        let (code, at) = looped([0x48, 0x39, 0xD0]);
        // The 32-bit form.
        let mut prefixed = code.clone();
        prefixed.insert(at, ADDR32);
        assert!(find(&prefixed, 0x1000).is_empty());
        // Another register added to.
        let mut other = code.clone();
        other[at + 5] = 0xC1;
        assert!(find(&other, 0x1000).is_empty());
        // Another amount added.
        let mut other = code.clone();
        other[at + 6] = 0x20;
        assert!(find(&other, 0x1000).is_empty());
        // RAX compared with itself.
        let mut other = code.clone();
        other[at + 9] = 0xC0;
        assert!(find(&other, 0x1000).is_empty());
        // `jae` in place of `jb`.
        let mut other = code.clone();
        other[at + 10] = 0x73;
        assert!(find(&other, 0x1000).is_empty());
        // A `jb` to somewhere else.
        let mut other = code.clone();
        other[at + 11] = other[at + 11].wrapping_sub(1);
        assert!(find(&other, 0x1000).is_empty());
        // The loop cut short by the end of the code.
        assert!(find(&code[..at + 10], 0x1000).is_empty());
    }

    #[test]
    fn a_branch_into_the_replaced_bytes_refuses_the_loop() {
        // `jmp short` over a byte to the code, then the loop: the jump's
        // target is `at + d` for the `d` given.
        let with_jump = |d: i64| {
            let (body, at) = looped([0x48, 0x39, 0xD0]);
            let mut code = vec![0xEB, 0, 0xCC];
            let at = code.len() + at;
            code.extend(body);
            code[1] = (at as i64 + d - 2) as i8 as u8;
            (code, at)
        };
        for d in 1..7 {
            let (code, _) = with_jump(d);
            assert_eq!(find(&code, 0x1000).len(), 1);
            let (found, refused) = loops(&code, 0x1000);
            assert!(found.is_empty() && refused == 1, "a jump to the clzero + {d}");
        }
        // To the `clzero` itself, or to the `cmp` after the replaced bytes.
        for d in [0, 7] {
            let (code, _) = with_jump(d);
            assert_eq!(loops(&code, 0x1000).0.len(), 1, "a jump to the clzero + {d}");
        }
        // A `call rel32` and a `jne rel32` after the loop, into its `add`.
        for op in [&[0xE8][..], &[0x0F, 0x85]] {
            let (mut code, at) = looped([0x48, 0x39, 0xD0]);
            let from = code.len() + op.len() + 4;
            code.extend(op);
            code.extend(((at + 4) as i32 - from as i32).to_le_bytes());
            code.push(0xC3);
            let (found, refused) = loops(&code, 0x1000);
            assert!(found.is_empty() && refused == 1, "{op:02x?}");
        }
    }

    #[test]
    fn a_loop_inside_another_instruction_is_refused() {
        // A prefix the `clzero` would take with it: the jump would land
        // after it.
        for prefix in [0x48, 0x2E, 0x3E] {
            let (mut code, at) = looped([0x48, 0x39, 0xD0]);
            code.insert(at, prefix);
            assert_eq!(find(&code, 0x1000).len(), 1);
            let (found, refused) = loops(&code, 0x1000);
            assert!(found.is_empty() && refused == 1, "{prefix:#x}");
        }
        // A `clzero` in the last bytes of a `mov rax, imm64` that the rest
        // of the loop follows.
        let mut code = vec![0x48, 0xB8, 0x90, 0x90, 0x90, 0x90, 0x90];
        let at = code.len();
        code.extend(CLZERO);
        code.extend([0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0]);
        let back = at as i64 - (code.len() as i64 + 2);
        code.extend([0x72, back as i8 as u8, 0xC3]);
        assert_eq!(find(&code, 0x1000).len(), 1);
        let (found, refused) = loops(&code, 0x1000);
        assert!(found.is_empty() && refused == 1);
    }

    #[test]
    fn the_switch_and_the_processor_decide() {
        let v = |s: &'static str| Some(OsStr::new(s));
        assert!(wanted_from(None, false));
        assert!(wanted_from(v("1"), false));
        assert!(wanted_from(v("on"), false));
        assert!(wanted_from(v(""), false));
        assert!(!wanted_from(v("0"), false));
        assert!(!wanted_from(v("off"), false));
        assert!(!wanted_from(v(" no "), false));
        for value in [None, v("1"), v("0")] {
            assert!(!wanted_from(value, true), "{value:?} with clzero");
        }
    }

    #[test]
    fn the_stub_jumps_back_within_a_byte_and_out_to_the_loops_end() {
        let at = 0x7FF0_0000_0000usize;
        for limit in 0..16 {
            let s = stub(limit, at, at + 0x1234_5678).unwrap();
            assert_eq!(s.len(), STUB_CODE);
            assert!(STUB_CODE <= STUB && STUB % 4 == 0 && INFO % 4 == 0);
            assert_eq!(s[POPPED - 1], 0x59, "pop rcx ends at POPPED");
            let jb = STUB_CODE - 1 - 6 - 2;
            assert_eq!(s[jb], 0x72);
            assert_eq!(jb as i64 + 2 + i64::from(s[jb + 1] as i8), 0);
            assert_eq!(s[jb + 2..jb + 4], [0x0F, 0x83]);
            let rel = i32::from_le_bytes(s[jb + 4..jb + 8].try_into().unwrap());
            assert_eq!((at + jb + 8) as i64 + i64::from(rel), (at + 0x1234_5678) as i64);
        }
        assert!(stub(0, at, at + (3 << 30)).is_none(), "out of reach");
    }

    #[test]
    fn a_stub_is_found_by_its_address() {
        // Only the first block set in the process is kept: the lookup's
        // arithmetic, on whichever block that is.
        let (code, _) = looped([0x48, 0x39, 0xD0]);
        let page = image_page(&code);
        // SAFETY: our page, not running.
        unsafe { patch_page(page, &[(page, code.len())]) };
        let stubs = STUBS.get().unwrap();
        assert_eq!(stub_site(stubs.block), Some(stubs.sites[0]));
        assert_eq!(stub_site(stubs.block + STUB - 1), Some(stubs.sites[0]));
        assert_eq!(stub_site(stubs.block + STUB * stubs.sites.len()), None);
        assert_eq!(stub_site(stubs.block - 1), None);
    }

    // Stack walks stopped inside a stub.

    /// The return address the walks must find: no module's.
    const CALLER: u64 = 0x0000_7FFE_DEAD_0000;
    /// What the stub's push saved, and the title function's own stack words.
    const SAVED_RCX: u64 = 0x5A5A_5A5A_5A5A_5A5A;
    const LOCAL: u64 = 0x1111_1111_1111_1111;

    /// `looped`'s loop patched in a page of its own, in a function with
    /// unwind data that allocates `frame` bytes in a 4-byte prolog (`sub
    /// rsp, frame`, undone before its `ret`), or with none for a leaf
    /// (`frame` 0); the stub's address.
    fn patched_in(frame: u8) -> usize {
        let (body, at) = looped([0x48, 0x39, 0xD0]);
        let (mut code, at) = if frame == 0 {
            (body, at)
        } else {
            let mut code = vec![0x48, 0x83, 0xEC, frame];
            code.extend(&body[..body.len() - 1]);
            code.extend([0x48, 0x83, 0xC4, frame, 0xC3]);
            (code, at + 4)
        };
        let len = code.len();
        if frame != 0 {
            // UNWIND_INFO at 100h: prolog of 4, one code at offset 4,
            // UWOP_ALLOC_SMALL of (frame - 8) / 8 + 1 words; its
            // RUNTIME_FUNCTION at 200h.
            code.resize(0x20C, 0xCC);
            code[0x100..0x108].copy_from_slice(&[1, 4, 1, 0, 4, UWOP_ALLOC_SMALL | ((frame - 8) / 8) << 4, 0, 0]);
            code[0x200..0x204].copy_from_slice(&0u32.to_le_bytes());
            code[0x204..0x208].copy_from_slice(&(len as u32).to_le_bytes());
            code[0x208..0x20C].copy_from_slice(&0x100u32.to_le_bytes());
        }
        let page = image_page(&code);
        if frame != 0 {
            // SAFETY: one entry at 200h of our page, never freed.
            assert!(unsafe { RtlAddFunctionTable((page + 0x200) as *mut _, 1, page as u64) });
        }
        // SAFETY: our page, not running.
        let outcome = unsafe { patch_page(page, &[(page, len)]) };
        assert_eq!(outcome, Outcome { patched: 1, refused: 0 });
        // SAFETY: our page: the jump written over the loop.
        let rel = unsafe { ((page + at + 1) as *const i32).read_unaligned() };
        (page + at + JMP_LEN).wrapping_add_signed(rel as isize)
    }

    /// `looped`'s loop in a fragment of a function shrink-wrapped twice,
    /// patched: the fragment (at 40h of its page) has its own entry, whose
    /// UNWIND_INFO allocates 8 bytes and chains to the function's (at 0),
    /// which allocates 28h in its prolog. The stub's address.
    fn patched_in_a_fragment() -> usize {
        let (body, at) = looped([0x48, 0x39, 0xD0]);
        let (fragment, at) = (0x40usize, 0x40 + at);
        let mut code = vec![0xCC; 0x218];
        code[..5].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28, 0xC3]);
        code[fragment..fragment + body.len()].copy_from_slice(&body);
        let entry = |begin: usize, end: usize, info: usize| {
            [begin as u32, end as u32, info as u32].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()
        };
        let function = entry(0, 0x10, 0x100);
        // The function's: prolog of 4, UWOP_ALLOC_SMALL of 5 words at 4.
        code[0x100..0x108].copy_from_slice(&[UNWIND_V1, 4, 1, 0, 4, UWOP_ALLOC_SMALL | 4 << 4, 0, 0]);
        // The fragment's: no prolog, UWOP_ALLOC_SMALL of 1 word, chained to
        // the function's entry (offsets from the page, as an image's).
        code[0x110..0x118].copy_from_slice(&[UNWIND_V1 | CHAININFO, 0, 1, 0, 0, UWOP_ALLOC_SMALL, 0, 0]);
        code[0x118..0x124].copy_from_slice(&function);
        code[0x200..0x20C].copy_from_slice(&function);
        code[0x20C..0x218].copy_from_slice(&entry(fragment, fragment + body.len(), 0x110));
        let page = image_page(&code);
        // SAFETY: two entries at 200h of our page, never freed.
        assert!(unsafe { RtlAddFunctionTable((page + 0x200) as *mut _, 2, page as u64) });
        // SAFETY: our page, not running.
        let outcome = unsafe { patch_page(page, &[(page + fragment, body.len())]) };
        assert_eq!(outcome, Outcome { patched: 1, refused: 0 });
        // SAFETY: our page: the jump written over the loop.
        let rel = unsafe { ((page + at + 1) as *const i32).read_unaligned() };
        let stub = (page + at + JMP_LEN).wrapping_add_signed(rel as isize);
        assert!(stub > page, "the stubs lie above the image their table counts from");
        stub
    }

    /// The frames `crate::crash::unwind_into` finds from `rip`, on a stack
    /// of `words` (from RSP up, then zeros).
    fn walk(rip: usize, words: &[u64]) -> Vec<u64> {
        let mut stack = vec![0u64; 64];
        stack[8..8 + words.len()].copy_from_slice(words);
        let (low, high) = (stack.as_ptr() as usize, stack.as_ptr() as usize + stack.len() * 8);
        // SAFETY: CONTEXT is plain data; zero is a valid empty value.
        let mut context: windows_sys::Win32::System::Diagnostics::Debug::CONTEXT = unsafe { std::mem::zeroed() };
        context.Rip = rip as u64;
        context.Rsp = (low + 8 * 8) as u64;
        let mut frames = Vec::with_capacity(crate::crash::MAX_FRAMES);
        crate::crash::unwind_into(context, low, high, &mut frames);
        frames
    }

    /// Offsets in a stub: its push; after it, in the stores, at the pop
    /// (the push's 8 bytes still on the stack); the tail's `add`, `jb`
    /// and `jae` (the stack as the title's).
    const AT_PUSH: usize = 0;
    const PUSHED: [usize; 3] = [1, 20, POPPED - 1];
    const TAIL: [usize; 3] = [POPPED, STUB_CODE - 9, STUB_CODE - 7];

    #[test]
    fn a_walk_inside_a_stub_goes_on_to_the_title_functions_caller() {
        let stub = patched_in(0x28);
        let frame = [LOCAL; 5];
        let pushed: Vec<u64> = [SAVED_RCX].iter().chain(&frame).chain(&[CALLER]).copied().collect();
        let title: Vec<u64> = frame.iter().chain(&[CALLER]).copied().collect();
        for offset in PUSHED {
            assert_eq!(walk(stub + offset, &pushed)[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
        for offset in TAIL.into_iter().chain([AT_PUSH]) {
            assert_eq!(walk(stub + offset, &title)[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
    }

    #[test]
    fn a_walk_inside_a_stub_follows_the_owners_own_chain() {
        let stub = patched_in_a_fragment();
        // The fragment's word, then the function's five, then the caller.
        let title: Vec<u64> = [0x2222_2222_2222_2222].iter().chain(&[LOCAL; 5]).chain(&[CALLER]).copied().collect();
        let pushed: Vec<u64> = [SAVED_RCX].iter().chain(&title).copied().collect();
        for offset in PUSHED {
            assert_eq!(walk(stub + offset, &pushed)[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
        for offset in TAIL.into_iter().chain([AT_PUSH]) {
            assert_eq!(walk(stub + offset, &title)[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
    }

    #[test]
    fn a_walk_inside_a_leaf_loops_stub_finds_its_return_address() {
        let stub = patched_in(0);
        for offset in PUSHED {
            assert_eq!(walk(stub + offset, &[SAVED_RCX, CALLER])[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
        for offset in TAIL.into_iter().chain([AT_PUSH]) {
            assert_eq!(walk(stub + offset, &[CALLER])[..2], [(stub + offset) as u64, CALLER], "+{offset}");
        }
        // The tail has no entry: the walk reads the return address at RSP.
        let mut image = 0;
        // SAFETY: lookups only.
        unsafe {
            assert!(RtlLookupFunctionEntry((stub + POPPED) as u64, &mut image, null_mut()).is_null());
            assert!(!RtlLookupFunctionEntry((stub + 1) as u64, &mut image, null_mut()).is_null());
        }
    }

    // The original loop and the patched one, run side by side.

    /// The `add rax, 40h` forms the decoder takes.
    const ADDS: [&[u8]; 3] = [
        &[0x48, 0x83, 0xC0, 0x40],
        &[0x48, 0x05, 0x40, 0, 0, 0],
        &[0x48, 0x81, 0xC0, 0x40, 0, 0, 0],
    ];
    /// The limit registers tried: RCX, RDX, R9, R11 (volatile, and not R8,
    /// which holds the results' address).
    const LIMITS: [u8; 4] = [1, 2, 9, 11];
    /// The arithmetic flags.
    const ARITHMETIC: u64 = 0x8D5;
    /// What fills the memory before a loop.
    const FILL: u8 = 0xAB;

    /// A function of (start, limit, results): `mov rax, rcx; mov <limit>,
    /// rdx; L: clzero; <add>; cmp rax, <limit> (39 /r, or 3B /r if
    /// `reversed`); jb L (rel8, or rel32 if `near`)`, then RAX, the flags,
    /// the limit register and RCX stored at results[0..4]; and where its
    /// `clzero` is.
    fn title_loop(add: &[u8], limit: u8, reversed: bool, near: bool) -> (Vec<u8>, usize) {
        let mut c = vec![0x48, 0x89, 0xC8]; // mov rax, rcx
        if limit != 2 {
            // mov <limit>, rdx (89 /r; REX.B for R8-R15)
            c.extend([0x48 | u8::from(limit >= 8), 0x89, 0xD0 | (limit & 7)]);
        }
        let at = c.len();
        c.extend(CLZERO);
        c.extend(add);
        if reversed {
            c.extend([0x48 | u8::from(limit >= 8), 0x3B, 0xC0 | (limit & 7)]);
        } else {
            c.extend([0x48 | if limit >= 8 { 4 } else { 0 }, 0x39, 0xC0 | ((limit & 7) << 3)]);
        }
        if near {
            let back = at as i64 - (c.len() as i64 + 6);
            c.extend([0x0F, 0x82]);
            c.extend((back as i32).to_le_bytes());
        } else {
            let back = at as i64 - (c.len() as i64 + 2);
            c.extend([0x72, back as i8 as u8]);
        }
        c.extend([0x9C, 0x41, 0x5A]); // pushfq; pop r10
        c.extend([0x49, 0x89, 0x00]); // mov [r8], rax
        c.extend([0x4D, 0x89, 0x50, 0x08]); // mov [r8 + 8], r10
        // mov [r8 + 16], <limit>
        c.extend([0x49 | if limit >= 8 { 4 } else { 0 }, 0x89, 0x40 | ((limit & 7) << 3), 0x10]);
        c.extend([0x49, 0x89, 0x48, 0x18]); // mov [r8 + 24], rcx
        c.push(0xC3);
        (c, at)
    }

    /// `code` in a fresh executable page of ours.
    fn code_page(code: &[u8]) -> usize {
        code_in(crate::tls::near(code_page as *const () as usize, 0).unwrap() as usize, code)
    }

    /// The room an image page of ours takes: the page, then its stubs'
    /// block from `ROOM / 2` on.
    const ROOM: usize = 0x2_0000;

    /// `code` in a fresh executable page of ours at the start of `ROOM`
    /// bytes of ours, the rest left writable for its stubs: an image for
    /// [`patch_page`].
    fn image_page(code: &[u8]) -> usize {
        let room = crate::tls::near_block(image_page as *const () as usize, 0, ROOM).unwrap();
        code_in(room as usize, code)
    }

    /// Patches `ranges` of the image at `page` (from [`image_page`]), its
    /// stubs in the upper half of the page's room.
    ///
    /// A table of stubs counts from its image's base, and Wine bounds a
    /// table from its base to its last entry and looks a pc up in the first
    /// table so bounded, in the order they were added. With the block
    /// wherever `patch` finds one above the page, a table could span other
    /// tests' blocks between the two, run in parallel, and a walk in one of
    /// those found no entry: it took the saved RCX for the return address.
    /// In the page's own room, each table spans memory of its own only.
    ///
    /// # Safety
    /// The ranges are code in the page, not running.
    unsafe fn patch_page(page: usize, ranges: &[(usize, usize)]) -> Outcome {
        let half = |len: usize| -> Result<usize> {
            assert!(len <= ROOM / 2, "the stubs fit the upper half");
            Ok(page + ROOM / 2)
        };
        // SAFETY: the caller's; the upper half is ours, zeroed and writable.
        unsafe { patch_into(page, ranges, half) }.unwrap()
    }

    /// `code` at `page`, a fresh writable page of ours, made executable.
    fn code_in(page: usize, code: &[u8]) -> usize {
        // SAFETY: our fresh writable page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len()) };
        let mut old = 0;
        // SAFETY: our page, now code.
        unsafe {
            assert_ne!(VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), page as _, code.len());
        }
        page
    }

    /// The crate's handler, which runs the original loop on a processor
    /// without `clzero` (`crate::console_insn`); with it the loop runs
    /// natively.
    fn handler_installed() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: registers the crate's vectored handler, as `crash` does.
        ONCE.call_once(|| unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(0, Some(crate::crash::handler));
        });
    }

    /// What a run leaves: the memory, RAX, the arithmetic flags, the limit
    /// register and RCX.
    #[derive(Debug, PartialEq, Eq)]
    struct Left {
        memory: Vec<u8>,
        rax: u64,
        flags: u64,
        limit: u64,
        rcx: u64,
    }

    /// Runs the function at `code` from `from` to `to` bytes past the
    /// second 64-byte line of fresh memory, which RAX and the limit are
    /// given relative to in what it returns.
    fn run(code: usize, from: u64, to: u64) -> Left {
        const LINES: usize = 10;
        let mut memory = vec![FILL; 64 * (LINES + 1)];
        let first = (memory.as_mut_ptr() as usize).next_multiple_of(64);
        let skip = first - memory.as_mut_ptr() as usize;
        let line = (first + 64) as u64;
        let mut out = [0u64; 4];
        // SAFETY: our page, a Win64 routine of three arguments that writes
        // the lines from `from`'s to `to`'s (within the memory) and 32
        // bytes at the third.
        let f: extern "C" fn(u64, u64, *mut [u64; 4]) = unsafe { std::mem::transmute(code) };
        f(line + from, line + to, &mut out);
        Left {
            memory: memory[skip..skip + 64 * LINES].to_vec(),
            rax: out[0].wrapping_sub(line),
            flags: out[1] & ARITHMETIC,
            limit: out[2].wrapping_sub(line),
            rcx: out[3].wrapping_sub(line),
        }
    }

    /// The starts and limits tried, past the second line: several passes
    /// from inside a line, whole lines, one pass when the start is at or
    /// past the limit, a limit just past a line's start.
    const RANGES: [(u64, u64); 8] =
        [(72, 256), (0, 128), (128, 128), (63, 64), (64, 65), (192, 64), (0, 1), (8, 64 * 7 + 1)];

    #[test]
    fn a_patched_loop_leaves_what_the_title_loop_leaves() {
        handler_installed();
        for add in ADDS {
            for limit in LIMITS {
                for reversed in [false, true] {
                    for near in [false, true] {
                        let (code, at) = title_loop(add, limit, reversed, near);
                        let what = format!("add {add:02x?}, limit {limit}, reversed {reversed}, near {near}");
                        let original = code_page(&code);
                        let patched = image_page(&code);
                        // SAFETY: our page, not running.
                        let outcome = unsafe { patch_page(patched, &[(patched, code.len())]) };
                        assert_eq!(outcome, Outcome { patched: 1, refused: 0 }, "{what}");
                        // SAFETY: our page.
                        assert_eq!(unsafe { *((patched + at) as *const u8) }, JMP, "{what}");
                        for (from, to) in RANGES {
                            assert_eq!(run(patched, from, to), run(original, from, to), "{what}, {from}..{to}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_patched_loop_zeroes_whole_lines_and_leaves_rax_past_them() {
        handler_installed();
        let (code, _) = title_loop(ADDS[0], 2, false, false);
        let patched = image_page(&code);
        // SAFETY: our page, not running.
        unsafe { patch_page(patched, &[(patched, code.len())]) };
        // Three passes from 8 bytes into the first line: lines 1..4 of the
        // memory zeroed, nothing else.
        let left = run(patched, 8, 64 * 3);
        for (n, line) in left.memory.chunks(64).enumerate() {
            let zero = (1..4).contains(&n);
            assert!(line.iter().all(|&b| b == if zero { 0 } else { FILL }), "line {n}");
        }
        assert_eq!(left.rax, 64 * 3 + 8);
        // Once when started at its limit.
        let left = run(patched, 128, 128);
        assert_eq!(left.memory.iter().filter(|&&b| b == 0).count(), 64);
        assert!(left.memory[64 * 3..64 * 4].iter().all(|&b| b == 0));
        assert_eq!(left.rax, 192);
    }
}
