//! The title's depth of field left out (`LARP_DEPTH_OF_FIELD=0`): the circle of confusion is 0
//! wherever a program works it out.
//!
//! The title has no switch for the effect. Twelve programs work out a pixel's circle of
//! confusion from its depth and the lens, each inline and each ending in a clamp to 23 pixels,
//! `v_med3_f32 coc, x, -23.0, 23.0`, or `v_med3_f32 coc, x, 0, 23.0` where near and far are kept
//! apart ([`PROGRAMS`]). The other passes read what these wrote. With the clamp's result 0,
//! every pixel is in focus: the value these programs already use where the lens blurs nothing
//! (the branch around the sum gives 0), so the tiles are classed as sharp and the composites
//! keep the scene's colour. No pass is dropped, so no target is left unwritten.
//!
//! All twelve go together: a composite works the circle out again for itself, and one that
//! still blurs over tiles classed as sharp would read a blur nobody drew.

use std::sync::OnceLock;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Program, Reg};
use crate::native::NativeProgram;

/// Build 1.0.2.1's programs that work out a circle of confusion, by hash
/// ([`super::by_hash::hash`]), and how many clamps each has.
const PROGRAMS: [(u64, usize); 12] = [
    (0x317f_9d22_d946_ff2e, 2), // CS_TileClassificationDownsample8x8
    (0x2918_22a2_79c0_7067, 2), // CS_DOF2TileClassificationDownsample8x8
    (0x8bdf_6815_6179_f2a0, 2), // CS_Composite
    (0x83d6_b673_93c1_aa6d, 1), // CS_SceneColorTemporalResolveDOFAware
    (0x8571_44d0_87e8_dbcb, 1), // CS_SceneColorTemporalResolveWithLumaDOFAware
    (0xc89f_7bd3_8af4_f529, 1), // CS_SceneColorTemporalResolveDualOutputDOFAware
    (0xb2b1_ea29_bc39_87db, 1), // CS_SceneColorTemporalResolveDualOutputWithLumaDOFAware
    (0xf987_c560_98b9_faff, 1), // PS_DownsampleColorAndCoC
    (0x4786_c642_3491_f17d, 1), // PS_CopyColorAndCoC
    (0x1dca_253e_4b0c_c674, 4), // PS_ClassificationTileDownsampleHorizontal
    (0xfc1d_3a0b_7127_5bae, 2), // PS_Composite_1c84c9be
    (0x456f_02b5_2910_aabc, 2), // PS_CompositeIndirectDrawBlend
];

/// The clamp's bound, 23.0 pixels, and its negative.
const FAR: u32 = 0x41b8_0000;
const NEAR: u32 = FAR | SIGN;
const SIGN: u32 = 1 << 31;

const S_NOP: u32 = 0xbf80_0000;

/// The clamps of the program `hash` when `off`; `None` for a program that has none.
fn clamps_if(off: bool, hash: u64) -> Option<usize> {
    PROGRAMS.iter().find(|p| off && p.0 == hash).map(|p| p.1)
}

/// The clamps to take out of the program `hash`: `None` unless `LARP_DEPTH_OF_FIELD` is an off
/// word and the program is one of [`PROGRAMS`]. The program's cache key says the same
/// ([`super::by_hash::static_rules_for`]).
pub(super) fn clamps_to_zero(hash: u64) -> Option<usize> {
    static OFF: OnceLock<bool> = OnceLock::new();
    clamps_if(
        *OFF.get_or_init(|| larp_core::switch::asked("LARP_DEPTH_OF_FIELD") == Some(false)),
        hash,
    )
}

/// The constant `op` of `inst` holds, as f32 bits: a literal, the inline 0, or a scalar
/// register `s_mov_b32` gave one of them.
fn constant(p: &Program, inst: &Inst, op: Operand) -> Option<u32> {
    let immediate = |op| match op {
        Operand::Literal(x) => Some(x),
        Operand::Const(128) => Some(0),
        _ => None,
    };
    let Operand::Scalar { code, dwords: 1 } = op else { return immediate(op) };
    let value = inst.read(Reg::S(code))?;
    let made = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .find(|i| i.writes.iter().any(|w| w.1 == value))?;
    match &made.fields {
        Fields::Sop { src, .. } if made.name() == "s_mov_b32" => immediate(*src.first()?),
        _ => None,
    }
}

/// Whether `inst` clamps one value to the circle of confusion's range.
fn is_clamp(p: &Program, inst: &Inst) -> bool {
    let Fields::Valu(valu) = &inst.fields else { return false };
    if inst.name() != "v_med3_f32" {
        return false;
    }
    let mut bounds: Vec<u32> = valu
        .src
        .iter()
        .enumerate()
        .filter_map(|(i, &op)| {
            let bits = constant(p, inst, op)?;
            let bits = if valu.abs >> i & 1 != 0 { bits & !SIGN } else { bits };
            Some(if valu.neg >> i & 1 != 0 { bits ^ SIGN } else { bits })
        })
        .collect();
    bounds.sort_unstable();
    bounds == [0, FAR] || bounds == [FAR, NEAR]
}

/// `native` with its `expected` clamps made `v_mov_b32 coc, 0`. `None`, and the program stays
/// the title's, unless it has exactly that many.
pub(super) fn in_focus(native: &NativeProgram, expected: usize) -> Option<NativeProgram> {
    let p = crate::spill::build(native).ok()?;
    let mut found: Vec<(usize, u32, usize)> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| is_clamp(&p, i))
        .filter_map(|i| {
            let Fields::Valu(valu) = &i.fields else { return None };
            let Some(Operand::Vector { reg, .. }) = valu.dst else { return None };
            Some((i.machine.offset, 0x7e00_0280 | u32::from(reg) << 17, i.machine.words.len()))
        })
        .collect();
    // A block copied to give a loop one entry has its instructions twice.
    found.sort_unstable();
    found.dedup();
    if found.len() != expected {
        return None;
    }
    let mut out = native.clone();
    // A rule for the program's code is found by the code as stored, so it comes first.
    super::by_hash::replace_code(&mut out.code);
    for (at, mov, words) in found {
        let with = std::iter::once(mov).chain(std::iter::repeat(S_NOP)).take(words);
        for (word, new) in out.code[at..].chunks_exact_mut(4).zip(with) {
            word.copy_from_slice(&new.to_le_bytes());
        }
    }
    Some(out)
}

/// `native` as `LARP_DEPTH_OF_FIELD` asks for it: with its circle of confusion made 0, or `None`
/// when it stays the title's.
pub fn without_depth_of_field(hash: u64, native: &NativeProgram) -> Option<NativeProgram> {
    in_focus(native, clamps_to_zero(hash)?)
}

/// What `LARP_DEPTH_OF_FIELD` does to the program `hash`: `None` when it leaves it alone,
/// `Some(true)` when its circle of confusion is made 0, and `Some(false)` when that was asked
/// for and the program has not the clamps it should, so it stays the title's.
pub fn depth_of_field_left_out(hash: u64, native: &NativeProgram) -> Option<bool> {
    clamps_to_zero(hash).map(|clamps| in_focus(native, clamps).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, HwStage, StageIo};

    const ENDPGM: u32 = 0xbf81_0000;
    const LITERAL: u32 = 0xff;
    const ZERO: u32 = 0x80;

    fn program(words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [8, 8, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    fn words(p: &NativeProgram) -> Vec<u32> {
        p.code.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect()
    }

    /// `s_mov_b32 s<sdst>, literal`.
    fn s_mov(sdst: u32, literal: u32) -> [u32; 2] {
        [0xbe80_03ff | sdst << 16, literal]
    }

    /// `v_med3_f32 v<vdst>, src...` with the literal `literal`; `neg` a bit for each source.
    fn med3(vdst: u32, src: [u32; 3], neg: u32, literal: u32) -> [u32; 3] {
        [0xd557_0000 | vdst, neg << 29 | src[2] << 18 | src[1] << 9 | src[0], literal]
    }

    const fn v(n: u32) -> u32 {
        256 + n
    }

    /// Every form the bounds come in is a clamp; the same instruction with another bound, or
    /// with a register that no longer holds one, is not.
    #[test]
    fn only_the_circle_of_confusions_clamps_become_zero() {
        let decoys = [
            med3(4, [v(1), 8, LITERAL], 0, 24.0f32.to_bits()), // -23..24
            med3(5, [v(1), 9, LITERAL], 0, FAR),               // s9 is overwritten below
            med3(6, [v(1), v(2), LITERAL], 0, FAR),            // no lower bound
        ];
        let mut code = Vec::new();
        code.extend(s_mov(8, NEAR));
        code.extend(s_mov(9, NEAR));
        code.extend(s_mov(9, 5.0f32.to_bits()));
        let start = code.len();
        code.extend(med3(10, [v(1), 8, LITERAL], 0, FAR));
        code.extend(med3(11, [v(2), ZERO, LITERAL], 0, FAR));
        code.extend(med3(12, [v(3), LITERAL, LITERAL], 0b010, FAR));
        let end = code.len();
        code.extend(decoys.concat());
        code.push(ENDPGM);

        let native = program(&code);
        let out = words(&in_focus(&native, 3).expect("three clamps"));
        // `v_mov_b32 v<n>, 0`: VOP1 opcode 1, the inline constant 0.
        let zeroed = [10u32, 11, 12].map(|n| [0x7e00_0000 | n << 17 | 1 << 9 | 0x80, S_NOP, S_NOP]);
        assert_eq!(out[start..end], zeroed.concat());
        assert_eq!(out[..start], code[..start]);
        assert_eq!(out[end..], code[end..]);

        // Any other count is not the program the list means.
        for expected in [0, 2, 4] {
            assert!(in_focus(&native, expected).is_none(), "{expected}");
        }
    }

    /// Unset, no program is touched; off, the listed ones are and their neighbours are not.
    #[test]
    fn the_switch_reaches_the_listed_programs_only() {
        for (n, &(hash, clamps)) in PROGRAMS.iter().enumerate() {
            assert_eq!(clamps_if(false, hash), None, "{hash:016x}");
            assert_eq!(clamps_if(true, hash), Some(clamps), "{hash:016x}");
            assert_eq!(clamps_if(true, hash ^ 1), None, "{hash:016x}");
            assert!(clamps > 0 && PROGRAMS[..n].iter().all(|p| p.0 != hash), "{hash:016x}");
        }
    }
}
