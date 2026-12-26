//! A guard in the title's `tex_mip_job_add_entry_q`. For a class whose
//! entries are laid out one behind another it takes from an entry's end the
//! end of the entry before it, and does so for entry 0 too: the index before
//! it is 0xFFFF_FFFF, and the read is 8 GB past the class (0xC0000005 at
//! +0xFD193).
//!
//! Entry 0 now goes the way the title has for a class laid out otherwise:
//! nothing is taken off. The registers and the flags are then those of that
//! way, so what follows meets nothing it does not know.

use iced_x86::{Decoder, DecoderOptions, FlowControl};
use larp_game::mips::FirstRange;

/// What stands in for the title's instructions
/// ([`larp_game::mips::FirstRange::code`]), called there: its return address
/// lies between RSP and the title's local, now at +0x36.
const GUARDED: [u8; 23] = [
    0x80, 0x7C, 0x24, 0x36, 0x00, // cmp byte [rsp+36h], 0
    0x74, 0x0F, // je out
    0x45, 0x85, 0xF6, // test r14d, r14d: entry 0, and the flags of the test above when equal
    0x74, 0x0A, // jz out
    0x45, 0x8D, 0x46, 0xFF, // lea r8d, [r14-1]
    0x66, 0x47, 0x2B, 0x4C, 0x47, 0x18, // sub r9w, [r15+r8*2+18h]
    0xC3, // out: ret
];

/// How far past the instructions the function is read for jumps into them.
const PAST: usize = 0x400;

/// Whether `code`, the function's bytes from its entry, can have
/// `site..site + len` replaced by a call: an instruction starts at `site`
/// and at its end, and no direct jump goes between the two.
fn whole(code: &[u8], site: usize, len: usize) -> bool {
    let (mut starts, mut ends) = (false, false);
    for i in Decoder::with_ip(64, code, 0, DecoderOptions::NONE).iter() {
        starts |= i.ip() == site as u64;
        ends |= i.ip() == (site + len) as u64;
        let jumps = matches!(i.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch);
        if jumps && (site as u64 + 1..(site + len) as u64).contains(&i.near_branch_target()) {
            return false;
        }
    }
    starts && ends
}

/// Places the guard in the image at `base`, whose function starts at `entry`.
/// Without it the title is as it was.
///
/// # Safety
/// The image is mapped at `base` with `entry` and `site` in one stretch of
/// its code, and no title thread runs yet.
pub(super) unsafe fn install(base: usize, entry: usize, site: &FirstRange) {
    const WITHOUT: &str = "a texture asked for whole may end the title at its first level";
    let from_entry = site.rva - entry;
    // SAFETY: by contract; the code of the image goes on for far more than `PAST`.
    let code = unsafe { std::slice::from_raw_parts((base + entry) as *const u8, from_entry + site.code.len() + PAST) };
    if !whole(code, from_entry, site.code.len()) {
        tracing::warn!("mips: the code around title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
        return;
    }
    // SAFETY: whole instructions no jump enters but at the first, compared by
    // the call; the stub does what they did.
    match unsafe { larp_loader::call_stub(base + site.rva, &site.code, &GUARDED) } {
        Ok(()) => tracing::debug!("hook: the first level's range at title+{:#x} (mips)", site.rva),
        Err(e) => tracing::warn!("mips: the first level's range at title+{:#x}: {e}: {WITHOUT}", site.rva),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::whole;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    fn code() -> [u8; 17] {
        larp_game::mips::mips(larp_game::KNOWN_BUILDS[0].blake3).unwrap().first_range.code
    }

    /// `fn(entry index, class, end, laid out one behind another) -> range`
    /// around the title's instructions: r14, r15 and r9 as it has them and
    /// its flag at [rsp+2Eh].
    const BEFORE: [u8; 25] = [
        0x41, 0x56, 0x41, 0x57, // push r14; push r15
        0x48, 0x83, 0xEC, 0x38, // sub rsp, 38h
        0x49, 0x89, 0xCE, // mov r14, rcx
        0x49, 0x89, 0xD7, // mov r15, rdx
        0x44, 0x88, 0x4C, 0x24, 0x2E, // mov [rsp+2Eh], r9b
        0x4D, 0x89, 0xC1, // mov r9, r8
        0x0F, 0x1F, 0x00, // nop
    ];
    const AFTER: [u8; 13] = [
        0x41, 0x0F, 0xB7, 0xC1, // movzx eax, r9w
        0x48, 0x83, 0xC4, 0x38, // add rsp, 38h
        0x41, 0x5F, 0x41, 0x5E, 0xC3, // pop r15; pop r14; ret
    ];

    type Range = unsafe extern "system" fn(u64, *const u16, u64, u64) -> u32;

    /// The code in a page of its own, never freed.
    fn function() -> usize {
        // SAFETY: a fresh page of the test's own, longer than the code.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            let all: Vec<u8> = [&BEFORE[..], &code(), &AFTER].concat();
            std::ptr::copy_nonoverlapping(all.as_ptr(), page.cast(), all.len());
            page as usize
        }
    }

    #[test]
    fn the_first_level_has_nothing_before_it_and_the_others_are_as_they_were() {
        // The entries' ends from +0x18 of the class.
        let mut class = [0u16; 16];
        class[12..15].copy_from_slice(&[5, 9, 14]);
        let at = function();
        // SAFETY: the function above, with a class it reads inside of.
        let range = |(entry, end, laid): (u64, u64, u64)| unsafe {
            std::mem::transmute::<usize, Range>(at)(entry, class.as_ptr(), end, laid)
        };
        let known = [(1, 9, 1), (2, 14, 1), (1, 9, 0), (0, 5, 0)];
        assert_eq!(known.map(range), [4, 5, 9, 5]);
        // SAFETY: whole instructions of a function no thread runs.
        unsafe { larp_loader::call_stub(at + BEFORE.len(), &code(), &super::GUARDED) }.unwrap();
        assert_eq!(known.map(range), [4, 5, 9, 5]);
        // The one that read past the class.
        assert_eq!(range((0, 5, 1)), 5);
    }

    #[test]
    fn code_with_a_jump_into_the_instructions_is_left_alone() {
        let site = BEFORE.len();
        let all: Vec<u8> = [&BEFORE[..], &code(), &AFTER].concat();
        assert!(whole(&all, site, code().len()));
        // mov rax, rcx; mov rcx, rdx; ret: no jump, so only where the
        // instructions start and end decides.
        let straight = [0x48, 0x89, 0xC8, 0x48, 0x89, 0xD1, 0xC3];
        assert!(whole(&straight, 0, 6));
        assert!(!whole(&straight, 1, 5), "from inside one");
        assert!(!whole(&straight, 0, 5), "to inside one");
        // jmp to the lea, seven bytes into them; to their first, which stays one.
        for (to, fine) in [(site + 7, false), (site, true)] {
            let mut jumps = all.clone();
            let from = jumps.len();
            jumps.extend([0xEB, (to as isize - (from as isize + 2)) as u8]);
            assert_eq!(whole(&jumps, site, code().len()), fine, "{to}");
        }
    }
}
