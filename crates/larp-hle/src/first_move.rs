//! How far the title says a thing moved in its first frame, build 1.0.2.1 only: off with
//! `LARP_FIRST_MOVE=0`.
//!
//! **What goes wrong.** When the title hands an object's state to its drawable (`0x8EEE0`) it
//! stores the way the drawable came since the last time, packed into 32 bits, at `+0xF4` of the
//! drawable (the store at [`STORE`]). The ray-traced passes read that word in the instance record
//! of whatever a ray hits: the sun's shadows keep the smoothing over time only where the caster
//! stands still. A drawable that was just made, as at every change of level of detail, has no old
//! position: its zeroes are subtracted, and the way is its whole position on the map, thousands
//! of metres in one frame. What stands still is not handed over again, so the word stays: the
//! shadow of a fence or a palm goes without its smoothing, as dots, for as long as the camera
//! moves.
//!
//! **What this does.** The store writes 0, a thing at rest, where the old position is 0, 0, 0 or
//! where the way is 64 m or more in one frame, faster than anything the title moves. Every other
//! way is stored as it was, and so is everything the title keeps in registers and flags.
//!
//! The idea and the place in the title's code are manupa14's (larp-more-better).

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "LARP_FIRST_MOVE";

/// The store of the packed way: `eax` holds it, `rdi` the drawable, `rsi` the drawable's old
/// matrix, whose position in whole metres is three signed numbers from `+0x30`.
const STORE: usize = 0x8_FBD8;
/// `mov [rdi+0xF4], eax`
const STORE_CODE: [u8; 6] = [0x89, 0x87, 0xF4, 0x00, 0x00, 0x00];

/// The packed way's exponent is its top five bits, over 24: the largest of the three parts is
/// `m * 2^(e - 24)` with `m` in 256..512, so 64 m or more from the exponent 22 on.
#[cfg(test)]
const TOO_FAR: u32 = 22 << 27;

/// What stands in for [`STORE_CODE`]. It changes no register and no flag.
#[rustfmt::skip]
const STORE_STUB: [u8; 46] = [
    0x9C,                                     // 00 pushfq
    0x3D, 0x00, 0x00, 0x00, 0xB0,             // 01 cmp eax, TOO_FAR
    0x73, 0x12,                               // 06 jae rest
    0x83, 0x7E, 0x30, 0x00,                   // 08 cmp dword [rsi+0x30], 0
    0x75, 0x18,                               // 0c jne moved
    0x83, 0x7E, 0x34, 0x00,                   // 0e cmp dword [rsi+0x34], 0
    0x75, 0x12,                               // 12 jne moved
    0x83, 0x7E, 0x38, 0x00,                   // 14 cmp dword [rsi+0x38], 0
    0x75, 0x0C,                               // 18 jne moved
    // rest:
    0xC7, 0x87, 0xF4, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 1a mov dword [rdi+0xF4], 0
    0x9D,                                     // 24 popfq
    0xC3,                                     // 25 ret
    // moved:
    0x89, 0x87, 0xF4, 0x00, 0x00, 0x00,       // 26 mov [rdi+0xF4], eax
    0x9D,                                     // 2c popfq
    0xC3,                                     // 2d ret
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

/// Puts [`STORE_STUB`] in the place of the title's store when the image (BLAKE3 `blake3_hex`
/// at `base`) is the retail build and the store is the one expected; one line in the log either
/// way.
///
/// # Safety
/// `base` is the mapped title image; no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    match start(larp_core::switch::asked(SWITCH), blake3_hex) {
        Start::Off => tracing::info!("first move: off ({SWITCH}=0), the title's own"),
        Start::OtherBuild => {
            tracing::info!("first move: not for this build (1.0.2.1 only), nothing changed");
        }
        // SAFETY: the retail image, by its hash; no title thread runs yet.
        Start::Patch => match unsafe { patch(base + STORE) } {
            Ok(()) => tracing::info!("first move: things just made count as standing still"),
            Err(e) => tracing::warn!("first move: left as the title has it: {e}"),
        },
    }
}

/// # Safety
/// `at` is mapped code no thread executes: if it holds [`STORE_CODE`], the registers there are
/// as [`STORE`] says, and nothing branches into the instruction.
unsafe fn patch(at: usize) -> Result<(), larp_loader::DetourError> {
    // SAFETY: as this function's contract; `call_stub` compares the bytes before it writes, and
    // the stub does what the store did but for the cases above.
    unsafe { larp_loader::call_stub(at, &STORE_CODE, &STORE_STUB) }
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

    /// The title's packing: a sign and eight bits for each part, one exponent for the three
    /// (`shaders/replace/002e93a6cc2aa355.compute.hlsl` unpacks it).
    fn pack(way: [f32; 3]) -> u32 {
        let most = way.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let exponent = if most == 0.0 { 0 } else { (most.log2().floor() as i32 + 16).clamp(0, 31) };
        way.iter().enumerate().fold((exponent as u32) << 27, |word, (i, v)| {
            let part = (v.abs() / 2f32.powi(exponent - 24)) as u32 & 0x1FE;
            word | (part | u32::from(*v < 0.0)) << (9 * i)
        })
    }

    #[test]
    fn the_limit_is_64_metres() {
        assert!(pack([0.0, -63.9, 1.0]) < TOO_FAR);
        assert!(pack([0.0, -64.0, 1.0]) >= TOO_FAR);
        assert_eq!(STORE_STUB[2..6], TOO_FAR.to_le_bytes());
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod code {
        use super::*;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        };

        /// A page of code that is the title's store and a return. Never freed: a patch of it
        /// stays.
        fn title_code() -> usize {
            // SAFETY: a page of the test's own.
            unsafe {
                let page = VirtualAlloc(
                    std::ptr::null(),
                    0x1000,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                ) as usize;
                assert_ne!(page, 0);
                std::ptr::copy_nonoverlapping(STORE_CODE.as_ptr(), page as *mut u8, STORE_CODE.len());
                *((page + STORE_CODE.len()) as *mut u8) = 0xC3;
                let mut old = 0;
                assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
                page
            }
        }

        /// The word `code` stores for a drawable whose old position was `old`, with the way
        /// `way`. Every register the stub touches, the flags and the rest of the drawable stay.
        fn stored(code: usize, old: [i32; 3], way: u32) -> u32 {
            let mut matrix = [0i32; 16];
            matrix[12..15].copy_from_slice(&old);
            matrix[15] = 0x1234; // (no part of the position)
            let mut drawable = [0xAAAA_AAAAu32; 0x100 / 4];
            for flags in [0x202u64, 0x202 | 0x8D5] {
                let (mut eax, mut after) = (u64::from(way) | (0x55 << 32), flags);
                let (mut rsi, mut rdi) = (matrix.as_ptr() as u64, drawable.as_mut_ptr() as u64);
                // SAFETY: the page's code reads the matrix, writes the drawable and returns.
                unsafe {
                    std::arch::asm!(
                        "push {flags}",
                        "popfq",
                        "call {code}",
                        "pushfq",
                        "pop {flags}",
                        code = in(reg) code,
                        flags = inout(reg) after,
                        inout("rax") eax,
                        inout("rsi") rsi,
                        inout("rdi") rdi,
                    );
                }
                assert_eq!(eax, u64::from(way) | (0x55 << 32));
                assert_eq!((rsi, rdi), (matrix.as_ptr() as u64, drawable.as_ptr() as u64));
                assert_eq!(after & 0x8D5, flags & 0x8D5, "the flags of a comparison");
            }
            for (i, word) in drawable.iter().enumerate() {
                assert!(i == 0xF4 / 4 || *word == 0xAAAA_AAAA, "dword {i} was written");
            }
            drawable[0xF4 / 4]
        }

        #[test]
        fn a_first_position_is_no_move_and_real_moves_stay() {
            let code = title_code();
            // The title's own store keeps what it is given: a fence's position on the map.
            let fence = pack([-5332.0, 3505.0, 66.0]);
            assert_eq!(stored(code, [0, 0, 0], fence), fence);
            // SAFETY: the page's code, which no other thread executes.
            unsafe { patch(code) }.unwrap();
            assert_eq!(stored(code, [0, 0, 0], fence), 0);
            // Near the middle of the map a position is a short way: the old one tells.
            assert_eq!(stored(code, [0, 0, 0], pack([12.0, -30.0, 5.0])), 0);
            // An object put somewhere else on the map.
            assert_eq!(stored(code, [-5332, 3505, 66], pack([64.0, 0.0, 0.0])), 0);
            assert_eq!(stored(code, [-5332, 3505, 66], fence), 0);
            // At rest, on foot, in a car, in a jet at 30 pictures a second, just under the limit.
            for way in [
                [0.0f32, 0.0, 0.0],
                [0.024, -0.05, 0.0],
                [1.5, 0.2, -0.01],
                [-10.0, 12.0, 3.0],
                [0.0, 63.0, -63.0],
            ] {
                // (one part of the old position is enough)
                for old in [[-5332, 3505, 66], [7, 0, 0], [0, -7, 0], [0, 0, 7]] {
                    assert_eq!(stored(code, old, pack(way)), pack(way), "{way:?} from {old:?}");
                }
            }
        }

        #[test]
        fn other_code_is_left_alone() {
            let code = title_code();
            // SAFETY: as above; the byte after the store's first is no such store.
            assert!(unsafe { patch(code + 1) }.is_err());
            let way = pack([-5332.0, 3505.0, 66.0]);
            assert_eq!(stored(code, [0, 0, 0], way), way);
        }
    }
}
