//! Hair in the sun with ray-traced local shadows at Low, build 1.0.2.1 only: off with
//! `LARP_HAIR_SUN_SHADOWS=0`.
//!
//! **What goes wrong.** The sun's shadows are drawn by tiles of the screen, and a tile goes to the
//! programs made for hair only where it lies in a box of the hair's own kind (the classifier
//! `9991e29feaa26e3e`, bit 0x8000 of a tile). The title adds that box around a character's hair
//! (`0x3B14B9`) when bit 28 of the hair's draw flags is set, and it sets the bit ([`BLOCK`]) from
//! three bytes that it fills once, when it starts, and only with ray-traced local shadows above Low.
//! At Low, the title's own setting, there is no such box: the hair's tiles go to the programs for
//! see-through things, and hair the sun lights from behind or from the side glows through and
//! through.
//!
//! **What this does.** The bit is set whatever those bytes say. The bytes stay as they are, and the
//! ray-traced shadows of the lamps, which hang on them too, with them. The list of boxes drops what
//! it has no room for.
//!
//! The cause and the place in the title's code were found by Pipodi and VGLALALA.

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "LARP_HAIR_SUN_SHADOWS";

/// Where the title makes bit 28 of a hair draw's flags. It enters the block at its first byte
/// alone.
const BLOCK: usize = 0x3B_10A5;
/// The block, up to the path for the bit left out (`mov eax, [rbp-10h]; xor ecx, ecx`). Both go on
/// at `0x3B10CD` with the flags in `eax` and the bit in `ecx`.
#[rustfmt::skip]
const BLOCK_CODE: [u8; 35] = [
    0x80, 0x3D, 0x34, 0x9A, 0x9C, 0x08, 0x00, // cmp byte [the first of the bytes], 0
    0x74, 0x1A,                               // je to the path for the bit left out
    0x8A, 0x0D, 0x75, 0x8B, 0x9A, 0x08,       // mov cl, [the second]
    0x0A, 0x0D, 0x6E, 0x8B, 0x9A, 0x08,       // or cl, [the third]
    0x8B, 0x45, 0xF0,                         // mov eax, [rbp-10h]
    0x0F, 0xB6, 0xC9,                         // movzx ecx, cl
    0x83, 0xE1, 0x01,                         // and ecx, 1
    0xC1, 0xE1, 0x1C,                         // shl ecx, 28
    0xEB, 0x05,                               // jmp 0x3B10CD
];
/// What stands in for the block's first three instructions. The rest is never reached.
#[rustfmt::skip]
const BIT_SET: [u8; 15] = [
    0x8B, 0x45, 0xF0,                         // mov eax, [rbp-10h]
    0xB9, 0x00, 0x00, 0x00, 0x10,             // mov ecx, 1 << 28
    0xEB, 0x1E,                               // jmp 0x3B10CD
    0x0F, 0x1F, 0x44, 0x00, 0x00,             // nop
];

/// What [`install`] does, from the switch and the build alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Off,
    OtherBuild,
    Patch,
}

fn start(asked: Option<bool>, blake3_hex: &str) -> Start {
    if asked == Some(false) {
        Start::Off
    } else if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        Start::OtherBuild
    } else {
        Start::Patch
    }
}

/// Sets bit 28 of every hair draw's flags when the image (BLAKE3 `blake3_hex` at `base`) is the
/// retail build and the block is the one expected; one line in the log either way.
///
/// # Safety
/// `base` is the mapped title image; no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    match start(larp_core::switch::asked(SWITCH), blake3_hex) {
        Start::Off => tracing::info!("hair in the sun: off ({SWITCH}=0), the title's own"),
        Start::OtherBuild => {
            tracing::info!("hair in the sun: not for this build (1.0.2.1 only), nothing changed");
        }
        // SAFETY: the retail image, by its hash; no title thread runs yet.
        Start::Patch => match unsafe { patch(base + BLOCK) } {
            Ok(()) => tracing::info!("hair in the sun: always shadowed as hair"),
            Err(e) => tracing::warn!("hair in the sun: left as the title has it: {e}"),
        },
    }
}

/// # Safety
/// `at` is mapped code, [`BLOCK_CODE`]'s length of it, that no thread executes; if it is that block,
/// it is entered at its first byte alone.
unsafe fn patch(at: usize) -> Result<(), larp_loader::DetourError> {
    // SAFETY: mapped, by contract. The whole block is compared, not only what is written over,
    // because the jump counts on where it ends.
    if unsafe { std::slice::from_raw_parts(at as *const u8, BLOCK_CODE.len()) } != BLOCK_CODE {
        return Err(larp_loader::DetourError::OtherCode(at));
    }
    // SAFETY: as this function's contract: whole instructions for whole instructions, which leave
    // `eax` and `ecx` as the block does.
    unsafe { larp_loader::patch(at, &BLOCK_CODE[..BIT_SET.len()], &BIT_SET) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_for_the_retail_build_unless_an_off_word() {
        assert_eq!(start(None, RETAIL_BUILD), Start::Patch);
        assert_eq!(start(Some(true), &RETAIL_BUILD.to_ascii_uppercase()), Start::Patch);
        assert_eq!(start(Some(false), RETAIL_BUILD), Start::Off);
        assert_eq!(start(None, "00"), Start::OtherBuild);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod code {
        use super::*;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        };

        /// `push rbp; mov rbp, rsp; sub rsp, 20h; mov [rbp-10h], ecx`: a draw's flags where the
        /// title has them.
        const BEFORE: [u8; 11] =
            [0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x20, 0x89, 0x4D, 0xF0];
        /// The path for the bit left out, then what both paths go on with: `and eax, ~(1 << 28);
        /// or eax, ecx`, and a return.
        const AFTER: [u8; 14] =
            [0x8B, 0x45, 0xF0, 0x33, 0xC9, 0x25, 0xFF, 0xFF, 0xFF, 0xEF, 0x09, 0xC8, 0xC9, 0xC3];

        /// A function around `block` that returns the flags it is given as the title would have
        /// them. Never freed.
        fn title_code(block: &[u8]) -> usize {
            let code = [&BEFORE[..], block, &AFTER[..]].concat();
            // SAFETY: a page of the test's own.
            unsafe {
                let page = VirtualAlloc(
                    std::ptr::null(),
                    0x1000,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                ) as usize;
                assert_ne!(page, 0);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut old = 0;
                assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
                page
            }
        }

        #[test]
        fn every_hair_draw_gets_the_bit_and_keeps_its_other_flags() {
            let page = title_code(&BLOCK_CODE);
            // SAFETY: the page's code, which no other thread executes; the function takes and
            // returns a u32 in the registers of the host's calls.
            unsafe {
                patch(page + BEFORE.len()).unwrap();
                let flags: unsafe extern "system" fn(u32) -> u32 = std::mem::transmute(page);
                for given in [0, 1, 0x0123_4567, 0xEFFF_FFFF, 1 << 28, u32::MAX] {
                    assert_eq!(flags(given), given | 1 << 28, "{given:#x}");
                }
            }
        }

        #[test]
        fn other_code_is_left_alone() {
            // (another end of the block, which the jump would miss)
            let mut other = BLOCK_CODE;
            other[34] = 0x06;
            let page = title_code(&other);
            // SAFETY: as above.
            assert!(unsafe { patch(page + BEFORE.len()) }.is_err());
            // SAFETY: the page is mapped and readable.
            let now = unsafe { std::slice::from_raw_parts((page + BEFORE.len()) as *const u8, 35) };
            assert_eq!(now, other);
        }
    }
}
