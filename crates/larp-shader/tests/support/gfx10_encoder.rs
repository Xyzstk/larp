//! Checked GFX10 instruction encoders for synthetic shader tests.
//!
//! Test-only: kept under `tests/support/` (as `dxc.rs` is) and compiled
//! only as `test_encoder` inside `src/emit/buffer_tests.rs`, a
//! `#[cfg(test)]` module in `aux_sources()`, so it is never in the
//! translator's cache key and editing it re-translates nothing. Do not
//! declare it from a translator source. This module exists because test code
//! hand-assembled the same VOP1/VOP2/VOP3/VOP3P words in many places, with
//! silently truncating shifts (e.g. an unmasked VOP2 opcode overflowing
//! into the encoding bit) and at least one incompatible `vop2` argument
//! order. Every builder here checks field widths instead of truncating,
//! and takes typed operands instead of raw operand codes.
//!
//! Field layouts are the RDNA2 ISA ones (ENC_VOP1/ENC_VOP2/ENC_VOP3/
//! ENC_VOP3P/ENC_SOPP in AMD's machine-readable RDNA2 ISA definition):
//! VOP1 encoding@25 op@9 src0@0 vdst@17; VOP2 op@25(6b) src0@0 vsrc1@9
//! vdst@17; VOP3 op@16(10b) vdst@0 abs@8 opsel@11 clamp@15, second word
//! src0@0 src1@9 src2@18 omod@27 neg@29; VOP3P op@16(7b) neg_hi@8
//! opsel@11 opsel_hi_2@14 clamp@15, second word opsel_hi@27 neg@29;
//! SOPP encoding@23 op@16 simm16@0. Operand codes: SGPR 0..=127, inline
//! constant 128..=254, literal escape 255 (unsupported here), VGPR
//! 256+n. Widths are checked; opcode *existence* is not - that stays
//! with the decoder and the reference-word tests below.
//!
//! Deliberately unsupported: literal-dword operands (code 255), SDWA/DPP
//! forms, VOPC, and every non-VALU format beyond SOPP shown here. Guest
//! wave width and synthetic shader containers stay in their existing
//! layers (`build_cs_with` and friends); this module only packs words.

/// A 9-bit source operand: SGPR, VGPR, or inline constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Src {
    /// Scalar register / special scalar code, 0..=127.
    Sgpr(u8),
    /// Vector register, encoded as 256+n.
    Vgpr(u8),
    /// Inline constant operand code, 128..=254 (255 is the literal escape).
    Const(u8),
}

impl Src {
    fn code(self) -> Result<u32> {
        match self {
            Src::Sgpr(n) if n <= 127 => Ok(u32::from(n)),
            Src::Vgpr(n) => Ok(256 + u32::from(n)),
            Src::Const(n) if (128..=254).contains(&n) => Ok(u32::from(n)),
            Src::Sgpr(n) => Err(EncodeError::BadOperand {
                operand: "sgpr",
                value: u32::from(n),
            }),
            Src::Const(n) => Err(EncodeError::BadOperand {
                operand: "const (128..=254; 255 is the literal escape)",
                value: u32::from(n),
            }),
        }
    }
}

/// A vector destination register (8-bit vdst field by construction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vgpr(pub u8);

/// A field value exceeded its architectural width, or a VOP2 opcode field
/// named a reserved format prefix. Nothing is truncated or mis-formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    TooWide {
        field: &'static str,
        value: u32,
        max: u32,
    },
    /// Within the field's width, but the value is another format's
    /// prefix (0x3E selects VOPC, 0x3F selects VOP1), so the packed word
    /// would not be a VOP2 instruction.
    Reserved {
        field: &'static str,
        value: u32,
    },
    BadOperand {
        operand: &'static str,
        value: u32,
    },
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncodeError::TooWide { field, value, max } => {
                write!(f, "{field}={value} exceeds its {max} maximum")
            }
            EncodeError::Reserved { field, value } => {
                write!(
                    f,
                    "{field}={value:#04x} is a reserved format prefix, not a VOP2 opcode"
                )
            }
            EncodeError::BadOperand { operand, value } => {
                write!(f, "invalid {operand} operand code {value}")
            }
        }
    }
}

impl std::error::Error for EncodeError {}

type Result<T> = std::result::Result<T, EncodeError>;

fn check(field: &'static str, value: u32, max: u32) -> Result<u32> {
    if value > max {
        Err(EncodeError::TooWide { field, value, max })
    } else {
        Ok(value)
    }
}

/// VOP3 modifiers (first-word abs/opsel/clamp, second-word omod/neg).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Vop3Mods {
    pub abs: u32,
    pub opsel: u32,
    pub clamp: bool,
    pub omod: u32,
    pub neg: u32,
}

/// VOP3P modifiers (opsel/opsel_hi select packed halves per source).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Vop3pMods {
    pub opsel: u32,
    pub opsel_hi: u32,
    pub neg: u32,
    pub neg_hi: u32,
    pub clamp: bool,
}

/// VOP1: `0111111 op[16:9] vdst[24:17] src0[8:0]`.
pub fn vop1(op: u32, dst: Vgpr, src: Src) -> Result<u32> {
    Ok((0b011_1111 << 25)
        | (check("vop1.op", op, 0xFF)? << 9)
        | (u32::from(dst.0) << 17)
        | src.code()?)
}

/// VOP2: `0 op[30:25] vdst[24:17] vsrc1[16:9] src0[8:0]`.
///
/// The opcode field's top two codes are reserved for other formats —
/// 0x3E selects VOPC and 0x3F selects VOP1 (the decoder dispatches on
/// exactly these prefixes) — so the highest VOP2 opcode is 0x3D and
/// those two are rejected here. An opcode's *existence* within the
/// remaining codes is still not validated.
pub fn vop2(op: u32, dst: Vgpr, src0: Src, vsrc1: Vgpr) -> Result<u32> {
    if matches!(op, 0x3E | 0x3F) {
        return Err(EncodeError::Reserved {
            field: "vop2.op",
            value: op,
        });
    }
    Ok((check("vop2.op", op, 0x3F)? << 25)
        | (u32::from(dst.0) << 17)
        | (u32::from(vsrc1.0) << 9)
        | src0.code()?)
}

/// VOP3 (64-bit): encoding@26 op@16, abs@8 opsel@11 clamp@15 in word 0;
/// src0/src1/src2 at word-1 bits 0/9/18, omod@27, neg@29.
pub fn vop3(op: u32, dst: Vgpr, src0: Src, src1: Src, src2: Src, m: Vop3Mods) -> Result<[u32; 2]> {
    let w0 = (0b110_101 << 26)
        | (check("vop3.op", op, 0x3FF)? << 16)
        | (u32::from(dst.0))
        | (check("vop3.abs", m.abs, 0b111)? << 8)
        | (check("vop3.opsel", m.opsel, 0xF)? << 11)
        | ((m.clamp as u32) << 15);
    let w1 = src0.code()?
        | (src1.code()? << 9)
        | (src2.code()? << 18)
        | (check("vop3.omod", m.omod, 0b11)? << 27)
        | (check("vop3.neg", m.neg, 0b111)? << 29);
    Ok([w0, w1])
}

/// VOP3P (64-bit): encoding@26 op@16, neg_hi@8 opsel@11 opsel_hi[2]@14
/// clamp@15 in word 0; src0/src1/src2 at word-1 bits 0/9/18,
/// opsel_hi[1:0]@27, neg@29.
pub fn vop3p(
    op: u32,
    dst: Vgpr,
    src0: Src,
    src1: Src,
    src2: Src,
    m: Vop3pMods,
) -> Result<[u32; 2]> {
    let hi = check("vop3p.opsel_hi", m.opsel_hi, 0b111)?;
    let w0 = (0b110_011 << 26)
        | (check("vop3p.op", op, 0x7F)? << 16)
        | (u32::from(dst.0))
        | (check("vop3p.neg_hi", m.neg_hi, 0b111)? << 8)
        | (check("vop3p.opsel", m.opsel, 0b111)? << 11)
        | ((hi & 0b100) << 12)
        | ((m.clamp as u32) << 15);
    let w1 = src0.code()?
        | (src1.code()? << 9)
        | (src2.code()? << 18)
        | ((hi & 0b011) << 27)
        | (check("vop3p.neg", m.neg, 0b111)? << 29);
    Ok([w0, w1])
}

/// SOPP: encoding@23 op@16 simm16@0.
pub fn sopp(op: u32, imm16: u16) -> Result<u32> {
    Ok((0b1_0111_1111 << 23) | (check("sopp.op", op, 0x7F)? << 16) | u32::from(imm16))
}

/// `s_round_mode` (SOPP op 36): imm16 carries FP_ROUND at bits [3:2].
pub fn s_round_mode(mode: u32) -> Result<u32> {
    sopp(36, (check("fp_round.mode", mode, 0b11)? << 2) as u16)
}

/// `s_endpgm` (SOPP op 1, imm 0).
pub fn s_endpgm() -> u32 {
    sopp(1, 0).expect("op 1 fits the 7-bit SOPP opcode field")
}

/// `v_fmac_f16` (VOP2 op 54): dst = src0 * vsrc1 + dst (low half).
pub fn v_fmac_f16(dst: Vgpr, src0: Src, vsrc1: Vgpr) -> Result<u32> {
    vop2(54, dst, src0, vsrc1)
}

/// `v_fma_f16` (VOP3 op 843): dst half selected by `opsel` bit 3.
pub fn v_fma_f16(dst: Vgpr, src0: Src, src1: Src, src2: Src, opsel: u32) -> Result<[u32; 2]> {
    vop3(
        843,
        dst,
        src0,
        src1,
        src2,
        Vop3Mods {
            opsel,
            ..Default::default()
        },
    )
}

/// `v_pk_fma_f16` (VOP3P op 14): both packed lanes.
pub fn v_pk_fma_f16(
    dst: Vgpr,
    src0: Src,
    src1: Src,
    src2: Src,
    opsel: u32,
    opsel_hi: u32,
) -> Result<[u32; 2]> {
    vop3p(
        14,
        dst,
        src0,
        src1,
        src2,
        Vop3pMods {
            opsel,
            opsel_hi,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10::{Encoding, Fields, Operand};

    fn vgpr(n: u8) -> Src {
        Src::Vgpr(n)
    }

    /// Known-good words, computed directly from the ISA field layouts
    /// (independent of the pre-existing hand-written test helpers, whose
    /// formulas they were then cross-checked against).
    #[test]
    fn known_good_words_match_isa_layouts() {
        assert_eq!(vop1(1, Vgpr(0), vgpr(3)).unwrap(), 0x7E00_0303);
        // Nonzero destination: a dst-shift error is invisible at dst 0.
        assert_eq!(vop1(1, Vgpr(7), vgpr(3)).unwrap(), 0x7E0E_0303);
        assert_eq!(vop1(1, Vgpr(0), Src::Sgpr(5)).unwrap(), 0x7E00_0205);
        assert_eq!(vop1(1, Vgpr(0), Src::Const(128)).unwrap(), 0x7E00_0280);
        assert_eq!(vop2(16, Vgpr(0), vgpr(1), Vgpr(2)).unwrap(), 0x2000_0501);
        // Nonzero destination: a dst-shift error is invisible at dst 0.
        assert_eq!(vop2(16, Vgpr(5), vgpr(1), Vgpr(2)).unwrap(), 0x200A_0501);
        assert_eq!(v_fmac_f16(Vgpr(0), vgpr(1), Vgpr(2)).unwrap(), 0x6C00_0501);
        assert_eq!(
            v_fma_f16(Vgpr(0), vgpr(1), vgpr(2), vgpr(3), 0).unwrap(),
            [0xD74B_0000, 0x040E_0501]
        );
        assert_eq!(
            v_pk_fma_f16(Vgpr(0), vgpr(1), vgpr(2), vgpr(3), 0, 7).unwrap(),
            [0xCC0E_4000, 0x1C0E_0501]
        );
        assert_eq!(s_round_mode(0).unwrap(), 0xBFA4_0000);
        assert_eq!(s_round_mode(3).unwrap(), 0xBFA4_000C);
        assert_eq!(s_endpgm(), 0xBF81_0000);
    }

    #[test]
    fn field_boundaries_are_accepted_at_max_and_rejected_above() {
        // Maximum legal field values encode. VOP2's opcode field tops out
        // at 0x3D: 0x3E/0x3F are the reserved VOPC/VOP1 prefixes (rejected
        // below and in vop2_rejects_reserved_format_prefixes).
        assert!(vop1(0xFF, Vgpr(255), Src::Const(254)).is_ok());
        assert!(vop2(0x3D, Vgpr(255), Src::Sgpr(127), Vgpr(255)).is_ok());
        assert!(
            vop3(
                0x3FF,
                Vgpr(255),
                vgpr(255),
                vgpr(0),
                Src::Sgpr(0),
                Vop3Mods {
                    abs: 7,
                    opsel: 15,
                    clamp: true,
                    omod: 3,
                    neg: 7
                }
            )
            .is_ok()
        );
        assert!(
            vop3p(
                0x7F,
                Vgpr(255),
                vgpr(255),
                vgpr(0),
                Src::Const(254),
                Vop3pMods {
                    opsel: 7,
                    opsel_hi: 7,
                    neg: 7,
                    neg_hi: 7,
                    clamp: true
                }
            )
            .is_ok()
        );
        assert!(s_round_mode(3).is_ok());
        // One past each maximum is rejected, never truncated.
        assert_eq!(
            vop1(0x100, Vgpr(0), vgpr(0)),
            Err(EncodeError::TooWide {
                field: "vop1.op",
                value: 0x100,
                max: 0xFF
            })
        );
        assert!(vop2(0x40, Vgpr(0), vgpr(0), Vgpr(0)).is_err());
        assert!(
            vop3(
                0x400,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3Mods::default()
            )
            .is_err()
        );
        assert!(
            vop3(
                843,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3Mods {
                    abs: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3(
                843,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3Mods {
                    opsel: 16,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3(
                843,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3Mods {
                    omod: 4,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3(
                843,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3Mods {
                    neg: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3p(
                0x80,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3pMods::default()
            )
            .is_err()
        );
        assert!(
            vop3p(
                14,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3pMods {
                    opsel: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3p(
                14,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3pMods {
                    opsel_hi: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3p(
                14,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3pMods {
                    neg_hi: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            vop3p(
                14,
                Vgpr(0),
                vgpr(0),
                vgpr(0),
                vgpr(0),
                Vop3pMods {
                    neg: 8,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(sopp(0x80, 0).is_err());
        assert!(s_round_mode(4).is_err());
    }

    #[test]
    fn vop2_rejects_reserved_format_prefixes() {
        // 0x3D is the highest non-reserved VOP2 opcode field. Its exact
        // word is (0x3D << 25) | (255 << 17) | (255 << 9) | 127.
        let w = vop2(0x3D, Vgpr(255), Src::Sgpr(127), Vgpr(255)).unwrap();
        assert_eq!(w, 0x7BFF_FE7F);
        // 0x3E/0x3F are within the 6-bit width but are the VOPC/VOP1
        // format prefixes: the builder must refuse them, not encode a
        // word the decoder reads as another format.
        assert_eq!(
            vop2(0x3E, Vgpr(255), Src::Sgpr(127), Vgpr(255)),
            Err(EncodeError::Reserved {
                field: "vop2.op",
                value: 0x3E
            })
        );
        assert_eq!(
            vop2(0x3F, Vgpr(255), Src::Sgpr(127), Vgpr(255)),
            Err(EncodeError::Reserved {
                field: "vop2.op",
                value: 0x3F
            })
        );
        // Round-trip the boundary opcode through the actual decoder and
        // assert it comes back as a VOP2 instruction with the same bits.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&s_endpgm().to_le_bytes());
        let i = crate::gfx10::decode(&bytes)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!((i.encoding, i.opcode), (Encoding::Vop2, 0x3D));
        assert!(matches!(i.fields(false), Fields::Valu(_)));
    }

    #[test]
    fn invalid_operand_codes_are_rejected() {
        assert!(vop1(1, Vgpr(0), Src::Sgpr(128)).is_err());
        assert!(vop1(1, Vgpr(0), Src::Sgpr(255)).is_err());
        assert!(vop1(1, Vgpr(0), Src::Const(127)).is_err());
        // 255 is the literal escape, not an inline constant here.
        assert!(vop1(1, Vgpr(0), Src::Const(255)).is_err());
        assert!(vop2(16, Vgpr(0), Src::Const(0), Vgpr(1)).is_err());
        assert!(v_fma_f16(Vgpr(0), vgpr(1), vgpr(2), Src::Sgpr(200), 0).is_err());
    }

    #[test]
    fn modifier_fields_land_in_their_isa_positions() {
        let [w0, w1] = vop3(
            843,
            Vgpr(9),
            vgpr(1),
            vgpr(2),
            vgpr(3),
            Vop3Mods {
                abs: 5,
                opsel: 0b1011,
                clamp: true,
                omod: 2,
                neg: 0b101,
            },
        )
        .unwrap();
        assert_eq!(w0 & 0xFF, 9);
        assert_eq!((w0 >> 8) & 7, 5);
        assert_eq!((w0 >> 11) & 0xF, 0b1011);
        assert_eq!((w0 >> 15) & 1, 1);
        assert_eq!((w1 >> 27) & 3, 2);
        assert_eq!((w1 >> 29) & 7, 0b101);
        let [p0, p1] = vop3p(
            14,
            Vgpr(9),
            vgpr(1),
            vgpr(2),
            vgpr(3),
            Vop3pMods {
                opsel: 0b101,
                opsel_hi: 0b110,
                neg: 0b011,
                neg_hi: 0b010,
                clamp: true,
            },
        )
        .unwrap();
        assert_eq!(p0 & 0xFF, 9);
        assert_eq!((p0 >> 11) & 7, 0b101);
        assert_eq!((p0 >> 12) & 4, 0b100);
        assert_eq!((p1 >> 27) & 3, 0b010);
        assert_eq!((p0 >> 8) & 7, 0b010);
        assert_eq!((p1 >> 29) & 7, 0b011);
        assert_eq!((p0 >> 15) & 1, 1);
    }

    /// Supplemental only: the production decoder reads these words back
    /// with the expected encoding/opcode/operands. (Encoder/decoder
    /// agreement alone is not the architectural evidence; see the
    /// known-good words above.)
    #[test]
    fn decoder_round_trip_supplemental() {
        fn decode_words(words: &[u32]) -> crate::gfx10::Instruction {
            let mut bytes = Vec::new();
            for w in words {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
            // s_endpgm terminates the walk.
            bytes.extend_from_slice(&s_endpgm().to_le_bytes());
            crate::gfx10::decode(&bytes)
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
        }
        let i = decode_words(&[v_fmac_f16(Vgpr(0), vgpr(1), Vgpr(2)).unwrap()]);
        assert_eq!((i.encoding, i.opcode), (Encoding::Vop2, 54));
        let [w0, w1] = v_pk_fma_f16(Vgpr(0), vgpr(1), vgpr(2), vgpr(3), 0, 7).unwrap();
        let i = decode_words(&[w0, w1]);
        assert_eq!((i.encoding, i.opcode), (Encoding::Vop3p, 14));
        assert!(matches!(i.fields(false), Fields::Valu(_)));
        let i = decode_words(&[vop1(1, Vgpr(0), vgpr(3)).unwrap()]);
        assert_eq!((i.encoding, i.opcode), (Encoding::Vop1, 1));
        if let Fields::Valu(v) = i.fields(false) {
            assert_eq!(v.dst, Some(Operand::Vector { reg: 0, dwords: 1 }));
            assert_eq!(v.src.as_slice(), &[Operand::Vector { reg: 3, dwords: 1 }]);
        } else {
            panic!("expected Valu");
        }
    }
}
