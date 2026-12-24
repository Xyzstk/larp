//! The title's shadow maps made smaller by drawing (`LARP_SHADOW_BY_DRAWING`, opt-in).
//!
//! The title has two ways to write the smaller copies of its shadow maps: from a compute program, which
//! needs a depth texture with unordered access, and by drawing them. Direct3D on a PC allows no unordered
//! access to a depth texture, so the compute way costs a second colour texture for each one and copies
//! between the two. One byte in the title picks the way. Two edits of its code belong together:
//!
//! - the one store of that byte stores 0, the drawing way;
//! - the shadow map's view names the whole texture for every kind but one, which keeps the range it had.
//!
//! One without the other draws into the wrong part of a shadow map, so either both are placed or neither.

use iced_x86::{Decoder, DecoderOptions, FlowControl, OpKind};
use larp_loader::DetourError;

/// The one build both places are known for.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `mov [rip+x], bpl`: the store of the byte that picks the way.
const WAY: usize = 0x00cb_fe81;
const WAY_OLD: [u8; 7] = [0x40, 0x88, 0x2d, 0xf8, 0xfc, 0x7d, 0x07];
/// `mov byte [rip+x], 0`: as long, so the displacement reaches the same byte.
const WAY_NEW: [u8; 7] = [0xc6, 0x05, 0xf8, 0xfc, 0x7d, 0x07, 0x00];

/// The view's range: `mov eax, 0xC1; mov ecx, 0x21; cmovne ecx, eax`, then three stores of 16 bits.
const RANGE: usize = 0x0106_534f;
const CHOICE: [u8; 13] = [0xb8, 0xc1, 0, 0, 0, 0xb9, 0x21, 0, 0, 0, 0x0f, 0x45, 0xc8];
/// `mov word [r15+0x12], 0; mov word [r15+0x14], cx; mov word [r15+0x16], 0x1000`.
const STORES: usize = RANGE + CHOICE.len();
const STORES_OLD: [u8; 19] =
    [0x66, 0x41, 0xc7, 0x47, 0x12, 0, 0, 0x66, 0x41, 0x89, 0x4f, 0x14, 0x66, 0x41, 0xc7, 0x47, 0x16, 0x00, 0x10];

/// Known starts of instructions of the title before and well after the range: the code between them is
/// searched for a jump into the bytes that are replaced.
const SEARCH: std::ops::Range<usize> = 0x0106_4b45..0x0106_5707;

/// What runs in place of the three stores: the same three, then, where the choice's comparison found another
/// kind (its flags still stand, since no `mov` changes them), all six bytes to the whole texture. No register
/// and no flag differs from what the title's own code leaves.
fn range_stub() -> Vec<u8> {
    let mut code = STORES_OLD.to_vec();
    code.extend([0x74, 15]); // je over the next two
    code.extend([0x41, 0xc7, 0x47, 0x12, 0xff, 0xff, 0xff, 0xff]); // mov dword [r15+0x12], -1
    code.extend([0x66, 0x41, 0xc7, 0x47, 0x16, 0xff, 0xff]); // mov word [r15+0x16], -1
    code.push(0xc3);
    code
}

/// Whether `site` (offsets in `code`) may be replaced as one piece: an instruction starts at its first byte
/// and at its end, and no direct jump or call in `code` leads past its first byte into it. A jump through a
/// table is not seen.
fn stands_alone(code: &[u8], site: std::ops::Range<usize>) -> bool {
    let (mut starts, mut ends, mut entered) = (false, false, false);
    for ins in &mut Decoder::with_ip(64, code, 0, DecoderOptions::NONE) {
        let at = ins.ip() as usize;
        starts |= at == site.start;
        ends |= at == site.end;
        let direct = matches!(
            ins.flow_control(),
            FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch | FlowControl::Call
        ) && ins.op_count() > 0
            && ins.op0_kind() == OpKind::NearBranch64;
        entered |= direct && (site.start + 1..site.end).contains(&(ins.near_branch64() as usize));
    }
    starts && ends && !entered
}

#[derive(Debug, PartialEq)]
enum Placed<E> {
    Both,
    /// The first edit failed; nothing was changed.
    Neither(E),
    /// The second failed and the first is undone.
    Undone(E),
    /// The second failed and so did undoing the first.
    Half { second: E, undo: E },
}

/// Both edits or neither.
fn both<E>(
    first: impl FnOnce() -> Result<(), E>,
    second: impl FnOnce() -> Result<(), E>,
    undo_first: impl FnOnce() -> Result<(), E>,
) -> Placed<E> {
    if let Err(e) = first() {
        return Placed::Neither(e);
    }
    match second() {
        Ok(()) => Placed::Both,
        Err(second) => match undo_first() {
            Ok(()) => Placed::Undone(second),
            Err(undo) => Placed::Half { second, undo },
        },
    }
}

/// Compares every old byte, then places both edits.
///
/// # Safety
/// `way` and `stores` are mapped code, `stores` preceded by [`CHOICE`]'s length of it, that no thread executes.
unsafe fn place(way: usize, stores: usize) -> Placed<DetourError> {
    let olds: [(usize, &[u8]); 3] = [(way, &WAY_OLD), (stores - CHOICE.len(), &CHOICE), (stores, &STORES_OLD)];
    // SAFETY: mapped code, by contract.
    let other = olds.iter().find(|(at, old)| unsafe { std::slice::from_raw_parts(*at as *const u8, old.len()) } != *old);
    if let Some(&(at, _)) = other {
        return Placed::Neither(DetourError::OtherCode(at));
    }
    // SAFETY: as above; whole instructions replaced by whole instructions of the same length, or by a call
    // of a stub that does the same stores and keeps every register and flag.
    unsafe {
        both(
            || larp_loader::patch(way, &WAY_OLD, &WAY_NEW),
            || larp_loader::call_stub(stores, &STORES_OLD, &range_stub()),
            || larp_loader::patch(way, &WAY_NEW, &WAY_OLD),
        )
    }
}

/// Whether the title may start after `placed`: not with one edit of the two, which would draw into the
/// wrong part of its shadow maps.
fn startable<E: std::fmt::Display>(placed: Placed<E>) -> Result<(), String> {
    match placed {
        Placed::Both => tracing::info!("shadow maps by drawing: placed (LARP_SHADOW_BY_DRAWING)"),
        Placed::Neither(e) => tracing::warn!("shadow maps by drawing: not placed, nothing changed: {e}"),
        Placed::Undone(e) => tracing::warn!("shadow maps by drawing: not placed, the first edit is undone: {e}"),
        Placed::Half { second, undo } => {
            return Err(format!(
                "shadow maps by drawing: only half placed, so the game is not started; start again without \
                 LARP_SHADOW_BY_DRAWING: {second}; undoing the first edit: {undo}"
            ));
        }
    }
    Ok(())
}

/// Places both edits if `LARP_SHADOW_BY_DRAWING` asks for them. An error if only one is in: the title must
/// not run then.
///
/// # Safety
/// `base` is the mapped image whose hash is `blake3_hex`, and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) -> Result<(), String> {
    if !larp_core::switch::on("LARP_SHADOW_BY_DRAWING") {
        return Ok(());
    }
    if blake3_hex != BUILD {
        tracing::warn!("shadow maps by drawing: not known for this build, the title keeps its own way");
        return Ok(());
    }
    // SAFETY: inside the code of this exact image.
    let code = unsafe { std::slice::from_raw_parts((base + SEARCH.start) as *const u8, SEARCH.len()) };
    let site = STORES - SEARCH.start;
    if !stands_alone(code, site..site + STORES_OLD.len()) {
        tracing::warn!("shadow maps by drawing: the title jumps into the code to replace, it keeps its own way");
        return Ok(());
    }
    // SAFETY: both places are of this exact image, and no title code runs yet.
    startable(unsafe { place(base + WAY, base + STORES) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };

    /// Where the way's store, and a function around the range, lie in the test's page.
    const WAY_AT: usize = 0x100;
    const HEAD: [u8; 8] = [0x41, 0x57, 0x49, 0x89, 0xcf, 0x83, 0xfa, 0x03]; // push r15; mov r15, rcx; cmp edx, 3
    // sete [r15+0x20]; mov [r15+0x24], eax; mov [r15+0x28], ecx; pop r15; ret
    const TAIL: [u8; 16] =
        [0x41, 0x0f, 0x94, 0x47, 0x20, 0x41, 0x89, 0x47, 0x24, 0x41, 0x89, 0x4f, 0x28, 0x41, 0x5f, 0xc3];
    const STORES_AT: usize = HEAD.len() + CHOICE.len();

    fn function() -> Vec<u8> {
        [&HEAD[..], &CHOICE, &STORES_OLD, &TAIL].concat()
    }

    /// Runs `test` on an executable page with the title's bytes at both places.
    fn with_page(test: impl FnOnce(usize)) {
        // SAFETY: a page of the test's own, freed once nothing runs in it.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            let bytes = std::slice::from_raw_parts_mut(page.cast::<u8>(), 0x1000);
            let code = function();
            bytes[..code.len()].copy_from_slice(&code);
            bytes[WAY_AT..WAY_AT + 7].copy_from_slice(&WAY_OLD);
            let mut old = 0;
            assert_ne!(VirtualProtect(page, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
            test(page as usize);
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }

    fn bytes(page: usize) -> Vec<u8> {
        // SAFETY: the test's page.
        unsafe { std::slice::from_raw_parts(page as *const u8, 0x1000) }.to_vec()
    }

    /// The view the function writes for `kind`: its three words, then the zero flag, eax and ecx after it.
    fn run(page: usize, kind: u32) -> ([u16; 3], [u32; 3]) {
        #[repr(C, align(8))]
        struct View([u8; 0x30]);
        let mut view = View([0x55; 0x30]);
        // SAFETY: the page holds the function above, which writes inside `view` only.
        unsafe {
            let f: unsafe extern "system" fn(*mut View, u32) = std::mem::transmute(page);
            f(&mut view, kind);
        }
        let b = view.0;
        assert!(b[..0x12].iter().chain(&b[0x18..0x20]).all(|&x| x == 0x55), "only the range is written");
        let word = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let long = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        ([word(0x12), word(0x14), word(0x16)], [b[0x20].into(), long(0x24), long(0x28)])
    }

    #[test]
    fn every_kind_but_one_names_the_whole_texture_and_registers_stay() {
        with_page(|page| {
            let before = [run(page, 3), run(page, 1)];
            assert_eq!(before[0], ([0, 0x21, 0x1000], [1, 0xc1, 0x21]));
            assert_eq!(before[1], ([0, 0xc1, 0x1000], [0, 0xc1, 0xc1]));
            // SAFETY: the test's page, in which nothing runs now.
            assert!(matches!(unsafe { place(page + WAY_AT, page + STORES_AT) }, Placed::Both));
            assert_eq!(run(page, 3), before[0], "the one kind keeps its range");
            assert_eq!(run(page, 1), ([0xffff; 3], before[1].1), "the others: whole texture, same registers and flag");
            assert_eq!(bytes(page)[WAY_AT..WAY_AT + 7], WAY_NEW);
        });
    }

    #[test]
    fn one_other_byte_in_either_place_leaves_both() {
        let range = STORES_AT - CHOICE.len()..STORES_AT + STORES_OLD.len();
        for at in range.chain(WAY_AT..WAY_AT + 7) {
            with_page(|page| {
                let mut old = 0;
                // SAFETY: the test's page.
                unsafe {
                    assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READWRITE, &mut old), 0);
                    *((page + at) as *mut u8) ^= 1;
                }
                let before = bytes(page);
                // SAFETY: as above.
                let placed = unsafe { place(page + WAY_AT, page + STORES_AT) };
                assert!(matches!(placed, Placed::Neither(DetourError::OtherCode(_))), "byte {at}: {placed:?}");
                assert!(bytes(page) == before, "byte {at}");
            });
        }
    }

    #[test]
    fn a_failing_second_edit_undoes_the_first() {
        let state = std::cell::Cell::new(0);
        let set = |to, result: Result<(), &'static str>| {
            let state = &state;
            move || {
                if result.is_ok() {
                    state.set(to);
                }
                result
            }
        };
        assert_eq!(both(set(1, Ok(())), set(2, Err("no room")), set(0, Ok(()))), Placed::Undone("no room"));
        assert_eq!(state.get(), 0);
        assert_eq!(both(set(1, Err("other code")), set(2, Ok(())), set(9, Ok(()))), Placed::Neither("other code"));
        assert_eq!(state.get(), 0, "neither the second nor the undoing ran");
        let half = both(set(1, Ok(())), set(2, Err("no room")), set(0, Err("protected")));
        assert_eq!(half, Placed::Half { second: "no room", undo: "protected" });
        let why = startable(half).expect_err("one edit alone does not start the title");
        assert!(why.contains("no room") && why.contains("protected"), "{why}");
        for whole in [Placed::Both, Placed::Neither("other code"), Placed::Undone("no room")] {
            assert_eq!(startable(whole), Ok(()));
        }
        assert_eq!(both(set(1, Ok(())), set(2, Ok(())), set(0, Ok(()))), Placed::Both);
        assert_eq!(state.get(), 2);
    }

    #[test]
    fn a_jump_into_the_replaced_bytes_is_found() {
        let site = STORES_AT..STORES_AT + STORES_OLD.len();
        assert!(stands_alone(&function(), site.clone()));
        for (into, alone) in [(0, true), (7, false), (12, false), (19, true)] {
            let mut code = function();
            let next = code.len() + 2;
            code.extend([0x75, (site.start as i64 + into - next as i64) as i8 as u8]);
            assert_eq!(stands_alone(&code, site.clone()), alone, "a jump to byte {into}");
        }
        assert!(!stands_alone(&function(), site.start + 1..site.end), "not where an instruction starts");
    }

    #[test]
    fn the_new_store_reaches_the_same_byte() {
        let target = |code: &[u8]| {
            let ins = Decoder::with_ip(64, code, 0x10_0000, DecoderOptions::NONE).decode();
            (ins.len(), ins.memory_displacement64())
        };
        assert_eq!(target(&WAY_OLD), target(&WAY_NEW));
        assert_eq!(target(&WAY_NEW).0, WAY_NEW.len());
        assert_eq!(WAY_NEW[6], 0);
    }
}
