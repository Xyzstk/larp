//! Reads through a null address that end the title (build 1.0.2.1), answered
//! where the title goes on from them soundly.
//!
//! Two kinds, both only at the addresses listed here, only for a read, and
//! only below [`NOTHING_IS_MAPPED_BELOW`], where no address is ever valid:
//!
//! - **A script's own read** ([`SCRIPT_READS`]). The title's script
//!   interpreter takes a value through an address its script holds, and puts
//!   it on the script's stack. A script that starts while a save or a mission
//!   loads can hold the address of something that is not there yet, or no
//!   longer. The read gives 0, as if the memory were there and empty. The
//!   engine's own state is not touched by any of them: the value goes to the
//!   script and nowhere else. For an element of a list the title reads the
//!   list's length first and has a way for "no such element", which a length
//!   of 0 takes.
//! - **A search with nothing to look at** ([`NOTHING_FOUND`]). Three functions
//!   go through the results of a query, or the model of an object, and read
//!   them without a look at whether there are any. Each has an end for
//!   "nothing found", and that end is taken.
//!
//! What is left to end the run as before: writes, a script's copy of a whole
//! block, its calls through a null address, and every read whose value the
//! engine itself goes on with. There a 0 would only move the crash, or hide
//! damage.
//!
//! Nothing of the title's code changes: `crash::handler` asks [`answer`] about
//! an access violation. A script that asks the same in a loop without end
//! holds the frame, and the title's own watchdog ends that as it ends any.
//!
//! The addresses of the script reads and of the searches were first worked out
//! by the Coroq contributors (GPL-3.0-or-later); the answers here are our own.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use iced_x86::{Decoder, DecoderOptions, Mnemonic};
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, GetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD};

use crate::crash::{CMP_FLAGS, gpr, read_usize_if_readable};
use crate::frame_batch_take::LastErrorOnExit;

const SWITCH: &str = "LARP_EMPTY_READS";
/// The BLAKE3 of the only build the addresses below are for.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Windows maps nothing in the first 64 KiB of a process.
const NOTHING_IS_MAPPED_BELOW: usize = 0x1_0000;

/// The interpreter's reads through an address of its script: the instruction,
/// and where it stands. Each is followed by the store of what was read to the
/// script's stack, the two compares by the branch to "no such element".
const SCRIPT_READS: &[(&[u8], &[usize])] = &[
    // mov edx, dword ptr [rdx]
    (&[0x8b, 0x12], &[0x3de_5030]),
    // movzx edx, byte ptr [rdx]
    (&[0x0f, 0xb6, 0x12], &[0x3de_45d8]),
    // movzx edx, word ptr [rdx]
    (&[0x0f, 0xb7, 0x12], &[0x3de_4ae7]),
    // movsx edx, byte ptr [rdx]
    (&[0x0f, 0xbe, 0x12], &[0x3de_4412]),
    // movsx edx, word ptr [rdx]
    (&[0x0f, 0xbf, 0x12], &[0x3de_475c]),
    // mov rdx, qword ptr [rdx]
    (&[0x48, 0x8b, 0x12], &[0x3de_5553]),
    // cmp ecx, dword ptr [rdx + 8]
    (&[0x3b, 0x4a, 0x08], &[0x3de_52cb]),
    // cmp edx, dword ptr [rax + 8]
    (&[0x3b, 0x50, 0x08], &[0x3de_27ee, 0x3de_29d2, 0x3de_2c30, 0x3de_2f54, 0x3de_39f1, 0x3de_9530]),
    // mov edx, dword ptr [rdx + 8]
    (&[0x8b, 0x52, 0x08], &[0x3de_915c, 0x3de_916c]),
    // mov eax, dword ptr [rax + rdx]
    (&[0x8b, 0x04, 0x10], &[0x3de_683b]),
    // mov ecx, dword ptr [rcx + rdx]
    (&[0x8b, 0x0c, 0x11], &[0x3de_3655, 0x3de_4797]),
    // movzx ecx, byte ptr [rcx + rdx]
    (&[0x0f, 0xb6, 0x0c, 0x11], &[0x3de_2b48, 0x3de_39b5]),
    // movzx ecx, word ptr [rcx + rdx]
    (&[0x0f, 0xb7, 0x0c, 0x11], &[0x3de_312e, 0x3de_6dc8]),
    // movsx ecx, byte ptr [rcx + rdx]
    (&[0x0f, 0xbe, 0x0c, 0x11], &[0x3de_2963, 0x3de_61cd]),
    // movsx ecx, word ptr [rcx + rdx]
    (&[0x0f, 0xbf, 0x0c, 0x11], &[0x3de_2dd7, 0x3de_508d]),
    // mov rax, qword ptr [rax + rdx]
    (&[0x48, 0x8b, 0x04, 0x10], &[0x3de_6899]),
    // mov rcx, qword ptr [rcx + rdx]
    (&[0x48, 0x8b, 0x0c, 0x11], &[0x3de_460a, 0x3de_5401]),
    // mov eax, dword ptr [rax + rdx + 8]
    (&[0x8b, 0x44, 0x10, 0x08], &[0x3de_62ca]),
    // mov ecx, dword ptr [rcx + rdx + 8]
    (&[0x8b, 0x4c, 0x11, 0x08], &[0x3de_298c, 0x3de_6d94]),
    // mov ecx, dword ptr [rcx + rdx + 0x18]
    (&[0x8b, 0x4c, 0x11, 0x18], &[0x3de_53eb]),
    // movzx ecx, byte ptr [rcx + rdx + 8]
    (&[0x0f, 0xb6, 0x4c, 0x11, 0x08], &[0x3de_527d, 0x3de_8e27]),
    // movzx ecx, byte ptr [rcx + rdx + 0x18]
    (&[0x0f, 0xb6, 0x4c, 0x11, 0x18], &[0x3de_49a5]),
    // movzx ecx, word ptr [rcx + rdx + 8]
    (&[0x0f, 0xb7, 0x4c, 0x11, 0x08], &[0x3de_792b, 0x3de_9724]),
    // movzx ecx, word ptr [rcx + rdx + 0x18]
    (&[0x0f, 0xb7, 0x4c, 0x11, 0x18], &[0x3de_4f10]),
    // movsx ecx, byte ptr [rcx + rdx + 8]
    (&[0x0f, 0xbe, 0x4c, 0x11, 0x08], &[0x3de_64b2, 0x3de_8a50]),
    // movsx ecx, byte ptr [rcx + rdx + 0x18]
    (&[0x0f, 0xbe, 0x4c, 0x11, 0x18], &[0x3de_498e]),
    // movsx ecx, word ptr [rcx + rdx + 8]
    (&[0x0f, 0xbf, 0x4c, 0x11, 0x08], &[0x3de_45c6, 0x3de_922e]),
    // movsx ecx, word ptr [rcx + rdx + 0x18]
    (&[0x0f, 0xbf, 0x4c, 0x11, 0x18], &[0x3de_4ad5]),
    // mov rax, qword ptr [rax + rdx + 8]
    (&[0x48, 0x8b, 0x44, 0x10, 0x08], &[0x3de_531d]),
    // mov rcx, qword ptr [rcx + rdx + 8]
    (&[0x48, 0x8b, 0x4c, 0x11, 0x08], &[0x3de_2b7b, 0x3de_5770]),
    // mov rcx, qword ptr [rcx + rdx + 0x18]
    (&[0x48, 0x8b, 0x4c, 0x11, 0x18], &[0x3de_591f]),
];

/// A function's read of something that is not there, and its end for that.
struct Search {
    at: usize,
    code: &'static [u8],
    /// The field it reads, so the address of the read when there is nothing.
    field: usize,
    /// Its own end for "nothing found", in the same frame, which gives back 0
    /// or takes the 0 that `rax` gets here.
    end: usize,
    end_code: &'static [u8],
    /// Where the return address lies above `rsp` at the read, and the callers
    /// (behind their call) that take "nothing found". `None`: all callers do.
    callers: Option<(usize, &'static [usize])>,
}

const NOTHING_FOUND: [Search; 5] = [
    // Whether an object fits a query, asked for each hit of an explosion or a
    // shot: the object's model is not in, so its parts cannot be gone through.
    // The end answers "does not fit"; its four callers go on with the next hit.
    // mov rcx, [r14+8] | xor ebp, ebp; mov eax, ebp; add rsp, 78h
    Search {
        at: 0x4aa_d563,
        code: &[0x49, 0x8b, 0x4e, 0x08],
        field: 8,
        end: 0x4aa_d5e9,
        end_code: &[0x31, 0xed, 0x89, 0xe8, 0x48, 0x83, 0xc4, 0x78],
        callers: None,
    },
    // The same question for a part of an object, whose archetype is gone. Both
    // of its callers go on with the next.
    // mov rax, [rax+650h] | xor edi, edi; mov eax, edi; add rsp, 28h
    Search {
        at: 0x4be_bb60,
        code: &[0x48, 0x8b, 0x80, 0x50, 0x06, 0x00, 0x00],
        field: 0x650,
        end: 0x4be_bbb1,
        end_code: &[0x31, 0xff, 0x89, 0xf8, 0x48, 0x83, 0xc4, 0x28],
        callers: None,
    },
    // The best of the ground hits under a point, where their array was given
    // back. The end answers "the first", which only the two callers below read
    // next, each at one of the two reads that follow here.
    // vmulps xmm0, xmm0, [rax+rdi+10h], entered with rdi = 20h | xor ebp, ebp
    Search {
        at: 0x33a_db05,
        code: &[0xc5, 0xf8, 0x59, 0x44, 0x38, 0x10],
        field: 0x30,
        end: 0x33a_dee9,
        end_code: &[0x31, 0xed, 0xc5, 0xf8, 0x28, 0xb4, 0x24, 0x90, 0x00, 0x00, 0x00],
        callers: Some((0x178, &[0x33a_e34d, 0x33a_e997])),
    },
    // The ground under a point from those hits: "no ground", the outputs left
    // as they are when the count of hits is 0.
    // vmovss xmm0, [rcx+rax+8] | add rsp, 70h; pop rbx; pop rdi
    Search {
        at: 0x33a_e9a0,
        code: &[0xc5, 0xfa, 0x10, 0x44, 0x01, 0x08],
        field: 8,
        end: 0x33a_e9d9,
        end_code: &[0x48, 0x83, 0xc4, 0x70, 0x5b, 0x5f],
        callers: None,
    },
    // The same in the function around it, which then empties the query.
    // vmovss xmm0, [rcx+rax+8] | mov edi, eax; jmp +7fh
    Search {
        at: 0x33a_e356,
        code: &[0xc5, 0xfa, 0x10, 0x44, 0x01, 0x08],
        field: 8,
        end: 0x33a_e309,
        end_code: &[0x89, 0xc7, 0xeb, 0x7f],
        callers: None,
    },
];

/// What the thread goes on with behind a script's read.
#[derive(Clone, Copy)]
enum Gives {
    /// 0 in this register.
    Zero(u8),
    /// The flags of comparing this register's low half with 0.
    ComparedWithZero(u8),
}

struct ScriptRead {
    at: usize,
    len: usize,
    gives: Gives,
}

/// The mapped image, and its script reads by their place.
struct Image {
    base: usize,
    script: Vec<ScriptRead>,
}

/// None: another build, other code, or switched off.
static IMAGE: OnceLock<Image> = OnceLock::new();
static ANSWERED: AtomicU64 = AtomicU64::new(0);

/// Answers the reads from now on in the image of `size` bytes mapped at
/// `base`, whose original BLAKE3 is `hash`, unless `LARP_EMPTY_READS=0`. Call
/// before the title runs.
pub fn install(hash: &str, base: usize, size: usize) {
    const WITHOUT: &str = "a script's read through a null address ends the title";
    if larp_core::switch::asked(SWITCH) == Some(false) {
        tracing::info!("empty reads: {WITHOUT} ({SWITCH}=0)");
        return;
    }
    if hash != BUILD {
        tracing::debug!("empty reads: another build; {WITHOUT}");
        return;
    }
    let found = Image::with(base, |rva, code| {
        rva.checked_add(code.len()).is_some_and(|end| end <= size)
            // SAFETY: inside the mapped image; only read.
            && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } == code
    });
    match found {
        Ok(image) => {
            let _ = IMAGE.set(image);
        }
        Err(rva) => tracing::warn!("empty reads: the code at title+{rva:#x} is not the code expected; {WITHOUT}"),
    }
}

/// Whether the exception was one of the reads. `context` then goes on as the
/// module's text says.
///
/// `record` and `context` are those of an exception being dispatched on this
/// thread.
pub(crate) fn answer(record: &EXCEPTION_RECORD, context: &mut CONTEXT) -> bool {
    let Some(image) = IMAGE.get() else { return false };
    let Some(rva) = image.answer(record, context) else { return false };
    let times = ANSWERED.fetch_add(1, Ordering::Relaxed) + 1;
    // Each doubling: a script may ask once a frame.
    if times.is_power_of_two() {
        say(rva, times);
    }
    true
}

/// A line for a crash report, if anything was answered before it: what ends
/// the run may come from there.
pub(crate) fn note() -> Option<String> {
    note_of(ANSWERED.load(Ordering::Relaxed))
}

fn note_of(times: u64) -> Option<String> {
    (times != 0).then(|| {
        format!("  before this, {times} read(s) through a null address were answered ({SWITCH}, \"empty reads:\" in play.log)")
    })
}

/// The title goes on behind this, so its thread's last error stays what it was.
#[cold]
fn say(rva: usize, times: u64) {
    // SAFETY: reads the calling thread's own value.
    let _last_error = unsafe { LastErrorOnExit(GetLastError()) };
    let what = if NOTHING_FOUND.iter().any(|s| s.at == rva) {
        "a search of the title had nothing to look at and goes on as if it found nothing"
    } else {
        "a script read through a null address and goes on with 0"
    };
    tracing::warn!(
        "empty reads: {what}, where the title would end at title+{rva:#x} ({times} so far, said at each doubling). If something in the mission does not go on, load the last save"
    );
}

impl Image {
    /// The image at `base`, if `holds` says of every place that it has the
    /// code expected; else the first that does not.
    fn with(base: usize, holds: impl Fn(usize, &[u8]) -> bool) -> Result<Self, usize> {
        for search in &NOTHING_FOUND {
            for (rva, code) in [(search.at, search.code), (search.end, search.end_code)] {
                if !holds(rva, code) {
                    return Err(rva);
                }
            }
        }
        let mut script = Vec::new();
        for (code, places) in SCRIPT_READS {
            let i = Decoder::new(64, code, DecoderOptions::NONE).decode();
            let register = i.op0_register().full_register().number() as u8;
            let gives = match i.mnemonic() {
                Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx => Gives::Zero(register),
                Mnemonic::Cmp => Gives::ComparedWithZero(register),
                _ => return Err(places[0]),
            };
            for &at in *places {
                if !holds(at, code) {
                    return Err(at);
                }
                script.push(ScriptRead { at, len: code.len(), gives });
            }
        }
        script.sort_unstable_by_key(|r| r.at);
        Ok(Self { base, script })
    }

    /// The place of the read that was answered.
    fn answer(&self, record: &EXCEPTION_RECORD, context: &mut CONTEXT) -> Option<usize> {
        let [kind, address] = [record.ExceptionInformation[0], record.ExceptionInformation[1]];
        let at_nothing = record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
            && record.NumberParameters >= 2
            && kind == 0
            && address < NOTHING_IS_MAPPED_BELOW
            && record.ExceptionAddress as u64 == context.Rip;
        if !at_nothing {
            return None;
        }
        let rva = (context.Rip as usize).checked_sub(self.base)?;
        if let Ok(i) = self.script.binary_search_by_key(&rva, |r| r.at) {
            let read = &self.script[i];
            match read.gives {
                Gives::Zero(n) => *gpr(context, n) = 0,
                Gives::ComparedWithZero(n) => {
                    let flags = flags_of_comparing_with_zero(*gpr(context, n) as u32);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flags;
                }
            }
            context.Rip += read.len as u64;
            return Some(rva);
        }
        let search = NOTHING_FOUND.iter().find(|s| s.at == rva && s.field == address)?;
        if let Some((above, callers)) = search.callers {
            let returns_to = read_usize_if_readable((context.Rsp as usize).checked_add(above)?)?;
            if !callers.contains(&returns_to.checked_sub(self.base)?) {
                return None;
            }
        }
        context.Rax = 0;
        context.Rip = (self.base + search.end) as u64;
        Some(rva)
    }
}

/// `cmp <a>, 0`: no carry, no overflow, no borrow into the upper half of a
/// byte; zero, sign and the parity of the low byte are `a`'s own.
fn flags_of_comparing_with_zero(a: u32) -> u32 {
    u32::from((a as u8).count_ones().is_multiple_of(2)) << 2 | u32::from(a == 0) << 6 | (a >> 31) << 7
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const BASE: usize = 0x1_4000_0000;

    fn image() -> Image {
        Image::with(BASE, |_, _| true).ok().expect("every place holds its code")
    }

    fn read_of(address: usize, at: usize) -> EXCEPTION_RECORD {
        // SAFETY: integers, a pointer and an array of integers.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        record.ExceptionAddress = (BASE + at) as *mut _;
        record.NumberParameters = 2;
        record.ExceptionInformation[1] = address;
        record
    }

    /// All general registers `!0`, at `at`, over `stack`.
    fn context(at: usize, stack: &[usize]) -> CONTEXT {
        // SAFETY: integers and arrays of integers.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        for n in 0..16 {
            *gpr(&mut context, n) = !0;
        }
        context.Rsp = stack.as_ptr() as u64;
        context.Rip = (BASE + at) as u64;
        context
    }

    /// The three places of players' crash reports, by hand: what the register
    /// holds and where the next instruction is.
    #[test]
    fn a_scripts_read_of_nothing_gives_zero() {
        type Register = fn(&CONTEXT) -> u64;
        let seen: [(usize, usize, usize, Register); 3] = [
            (0x3de_5030, 0x2c, 0x3de_5032, |c| c.Rdx),
            (0x3de_527d, 0x8, 0x3de_5282, |c| c.Rcx),
            (0x3de_915c, 0x8, 0x3de_915f, |c| c.Rdx),
        ];
        for (at, address, next, register) in seen {
            let mut c = context(at, &[]);
            assert_eq!(image().answer(&read_of(address, at), &mut c), Some(at), "{at:#x}");
            assert_eq!((c.Rip, register(&c)), ((BASE + next) as u64, 0), "{at:#x}");
            assert_eq!(c.Rbx, !0, "{at:#x}: another register");
        }
    }

    #[test]
    fn only_reads_below_64_kib_at_the_listed_places_count() {
        type Change = fn(&mut EXCEPTION_RECORD, &mut CONTEXT);
        let changes: [(&str, bool, Change); 8] = [
            ("the read itself", true, |_, _| {}),
            ("the last address nothing is mapped at", true, |r, _| r.ExceptionInformation[1] = 0xffff),
            ("a stale address", false, |r, _| r.ExceptionInformation[1] = 0x1_0000),
            ("a write", false, |r, _| r.ExceptionInformation[0] = 1),
            ("another exception", false, |r, _| r.ExceptionCode += 1),
            ("no details", false, |r, _| r.NumberParameters = 0),
            ("reported elsewhere", false, |r, _| r.ExceptionAddress = (BASE + 0x3de_5032) as *mut _),
            // The interpreter's read of a program it is to call: not listed.
            ("the read of a call", false, |r, c| {
                r.ExceptionAddress = (BASE + 0x3de_5cea) as *mut _;
                c.Rip = (BASE + 0x3de_5cea) as u64;
            }),
        ];
        for (what, expected, change) in changes {
            let (mut record, mut c) = (read_of(0x2c, 0x3de_5030), context(0x3de_5030, &[]));
            change(&mut record, &mut c);
            let before = c.Rip;
            assert_eq!(image().answer(&record, &mut c).is_some(), expected, "{what}");
            assert_eq!(c.Rip == before, !expected, "{what}: where it goes on");
        }
    }

    #[test]
    fn a_search_with_nothing_to_look_at_ends_as_if_it_found_nothing() {
        // The place, the field and the end, read from the title's code.
        let ends = [
            (0x4aa_d563, 0x8, 0x4aa_d5e9),
            (0x4be_bb60, 0x650, 0x4be_bbb1),
            (0x33a_db05, 0x30, 0x33a_dee9),
            (0x33a_e9a0, 0x8, 0x33a_e9d9),
            (0x33a_e356, 0x8, 0x33a_e309),
        ];
        let mut stack = [0x5555; 64];
        stack[0x178 / 8] = BASE + 0x33a_e34d;
        for (at, field, end) in ends {
            let mut c = context(at, &stack);
            assert_eq!(image().answer(&read_of(field, at), &mut c), Some(at), "{at:#x}");
            assert_eq!((c.Rip, c.Rax, c.Rbx), ((BASE + end) as u64, 0, !0), "{at:#x}");
            // The address is that of another field: something was there.
            let mut c = context(at, &stack);
            assert_eq!(image().answer(&read_of(field + 8, at), &mut c), None, "{at:#x}: another field");
        }
        // The best of no hits, for a caller that reads on elsewhere.
        for returns_to in [BASE + 0x1bd_59a9, 0x33a_e34d, 0] {
            stack[0x178 / 8] = returns_to;
            let mut c = context(0x33a_db05, &stack);
            assert_eq!(image().answer(&read_of(0x30, 0x33a_db05), &mut c), None, "{returns_to:#x}");
        }
    }

    #[test]
    fn other_code_at_any_place_leaves_the_title_alone() {
        let mut places: Vec<usize> = SCRIPT_READS.iter().flat_map(|(_, at)| at.iter().copied()).collect();
        places.extend(NOTHING_FOUND.iter().flat_map(|s| [s.at, s.end]));
        assert_eq!(places.len(), 49 + 10);
        for other in places {
            assert_eq!(Image::with(BASE, |rva, _| rva != other).err(), Some(other), "{other:#x}");
        }
    }

    #[test]
    fn a_crash_report_says_what_was_answered_before() {
        assert_eq!(note_of(0), None);
        assert!(note_of(3).is_some_and(|n| n.contains(" 3 read(s)")));
    }

    /// Every one of the interpreter's reads run by the processor at its place:
    /// once over memory that is there and holds zeros, once through a null
    /// address. Both must leave the same behind, but for the address itself.
    #[test]
    fn a_read_of_nothing_is_a_read_of_zeros() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, FlushInstructionCache, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        static PLACED: OnceLock<Image> = OnceLock::new();
        static ANSWERS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system's record and context for this exception.
            let done = unsafe {
                PLACED.get().and_then(|i| i.answer(&*(*info).ExceptionRecord, &mut *(*info).ContextRecord))
            };
            ANSWERS.fetch_add(usize::from(done.is_some()), Ordering::Relaxed);
            if done.is_some() { -1 } else { 0 }
        }

        const SIZE: usize = 0x3df_0000;
        const CODE: usize = 0x3de_2000;
        // push rbx; mov rbx, rcx; push 0ad7h; popfq (every flag of a compare);
        // mov rax, [rbx]; mov rcx, [rbx+8]; mov rdx, [rbx+10h]
        const BEFORE: &[u8] = &[
            0x53, 0x48, 0x89, 0xcb, 0x68, 0xd7, 0x0a, 0x00, 0x00, 0x9d, 0x48, 0x8b, 0x03, 0x48, 0x8b, 0x4b, 0x08, 0x48,
            0x8b, 0x53, 0x10,
        ];
        // mov [rbx], rax; mov [rbx+8], rcx; mov [rbx+10h], rdx; pushfq;
        // pop rax; mov [rbx+18h], rax; pop rbx; ret
        const AFTER: &[u8] = &[
            0x48, 0x89, 0x03, 0x48, 0x89, 0x4b, 0x08, 0x48, 0x89, 0x53, 0x10, 0x9c, 0x58, 0x48, 0x89, 0x43, 0x18, 0x5b,
            0xc3,
        ];
        // SAFETY: address space of ours, released below; the pages of the
        // interpreter's part are ours to write and run.
        let base = unsafe {
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS) as usize;
            assert_ne!(base, 0, "no address space");
            let code = VirtualAlloc((base + CODE) as *const _, SIZE - CODE, MEM_COMMIT, PAGE_EXECUTE_READWRITE);
            assert!(!code.is_null());
            base
        };
        assert!(PLACED.set(Image::with(base, |_, _| true).ok().unwrap()).is_ok());
        // SAFETY: the handler answers this image's reads and passes the rest on.
        let added = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!added.is_null());

        let run = |at: usize, code: &[u8], registers: [u64; 3]| -> [u64; 4] {
            let start = base + at - BEFORE.len();
            let whole = [BEFORE, code, AFTER].concat();
            // SAFETY: inside the committed pages, which nothing else runs in;
            // the code is a function of one pointer to four words that keeps
            // what it must.
            unsafe {
                std::ptr::copy_nonoverlapping(whole.as_ptr(), start as *mut u8, whole.len());
                FlushInstructionCache(GetCurrentProcess(), start as *const _, whole.len());
                let placed: extern "system" fn(*mut [u64; 4]) = std::mem::transmute(start);
                let mut words = [registers[0], registers[1], registers[2], 0];
                placed(&mut words);
                words
            }
        };

        // Which of rax, rcx, rdx holds the address; the other one of the pair
        // is an offset or an index.
        let holder = |code: &[u8]| {
            let i = Decoder::new(64, code, DecoderOptions::NONE).decode();
            i.memory_base().number()
        };
        let zeros = [0u64; 32];
        let mut reads = 0;
        for (code, places) in SCRIPT_READS {
            let held = holder(code);
            assert!(held < 3);
            for &at in *places {
                for other in [0u64, 3, 0x40] {
                    let registers = |address: u64| {
                        let mut r = [other; 3];
                        r[held] = address;
                        r
                    };
                    let there = registers(zeros.as_ptr() as u64);
                    let real = run(at, code, there);
                    let nothing = run(at, code, registers(0));
                    reads += 1;
                    for n in 0..4 {
                        // The register with the address, where the read leaves it.
                        if n == held && real[n] == there[n] {
                            assert_eq!(nothing[n], 0, "{at:#x} {other:#x}: the address");
                        } else {
                            assert_eq!(nothing[n], real[n], "{at:#x} {other:#x}: word {n}");
                        }
                    }
                }
            }
        }
        // A compare takes its register, whatever is in it: also a negative.
        for index in [0x8000_0001u64, 0xffff_ffff_0000_0000] {
            let code = SCRIPT_READS.iter().find(|(c, _)| *c == [0x3b, 0x50, 0x08]).unwrap();
            let there = run(code.1[0], code.0, [zeros.as_ptr() as u64, 0, index]);
            let nothing = run(code.1[0], code.0, [0, 0, index]);
            reads += 1;
            assert_eq!(nothing[1..], there[1..], "{index:#x}");
        }
        // SAFETY: the handler added above; the code no longer runs.
        unsafe {
            RemoveVectoredExceptionHandler(added);
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
        assert_eq!(reads, 49 * 3 + 2);
        assert_eq!(ANSWERS.load(Ordering::Relaxed), reads);
    }

    #[test]
    fn another_build_or_other_code_is_not_installed() {
        // Another build: its image is not even looked at.
        install("0000", 0x10, usize::MAX);
        assert!(IMAGE.get().is_none());
        // The build's name, but an image that ends before the code.
        install(BUILD, 0x10, 0x1000);
        assert!(IMAGE.get().is_none());
    }
}
