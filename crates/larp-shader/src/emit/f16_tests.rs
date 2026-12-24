//! The f32 to f16 conversion (`lower.rs` `Lower::f16_bits`) on the CPU, in the forms every
//! host takes and by the card's own conversions ([`super::host_f16_conversion`]): synthetic
//! console programs are lowered, the DXIL they come out as is run by a small interpreter
//! ([`Code`]), and every result is compared with an exact conversion made apart from the
//! lowering ([`half`]). The same inputs run on the card in [`super::buffer_tests`].

use super::lower::int_image_load_tests::{dxil_records, image_load_2d, lower_image_load_cs_with};
use super::lower::{Lowered, TEST_HOST_F16_CONVERSION, host_f16_conversion_for};
use crate::native::RootType;

/// VOP1 `op vdst, src0`.
pub(super) const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | op << 9 | src0
}

/// VOP2 `op vdst, src0, vsrc1`.
pub(super) const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
    op << 25 | vdst << 17 | vsrc1 << 9 | src0
}

/// `v0` = the halves of `v1` (low) and `v2` (high) to nearest even: `v_cvt_f16_f32` of each.
pub(super) const NEAREST: [u32; 6] = [
    vop1(0x0A, 6, 256 + 1),
    vop1(0x0A, 0, 256 + 2),
    vop2(0x1A, 0, 128 + 16, 0), // v_lshlrev_b32 v0, 16, v0
    vop2(0x1B, 6, 0xFF, 6),     // v_and_b32 v6, 0xFFFF, v6
    0xFFFF,
    vop2(0x1C, 0, 256 + 6, 0), // v_or_b32 v0, v6, v0
];

/// `v0` = the halves of `v1` (low) and `v2` (high) toward zero: `v_cvt_pkrtz_f16_f32`.
pub(super) const TOWARD_ZERO: [u32; 1] = [vop2(0x2F, 0, 256 + 1, 2)];

/// `v0` = `v1 * v2 + v3` by halves, to nearest even: `v_pk_fma_f16 v0, v1, v2, v3`.
pub(super) const PACKED_FMA: [u32; 2] = [
    0x33 << 26 | 0x0E << 16 | 1 << 14,
    0b11 << 27 | (256 + 3) << 18 | (256 + 2) << 9 | (256 + 1),
];

/// [`PACKED_FMA`] toward zero: after `s_round_mode 12`.
pub(super) const PACKED_FMA_TOWARD_ZERO: [u32; 3] = [0xBFA4_000C, PACKED_FMA[0], PACKED_FMA[1]];

/// `v_mbcnt_lo_u32_b32 v7, -1, 0`, which nothing reads: a program that asks for its lane's
/// number declares waves of 32, where the host picks the size for one that does not.
pub(super) const LANE_NUMBER: [u32; 2] = [0xD765_0007, 193 | 128 << 9];

/// `v0` = the half of `v1` to nearest even in its low bits: one `v_cvt_f16_f32`.
const ONE_NEAREST: [u32; 1] = [vop1(0x0A, 0, 256 + 1)];

/// `v0` = the half of `v1` toward zero in both of its halves: `v_cvt_pkrtz_f16_f32 v0, v1, v1`.
const ONE_TOWARD_ZERO: [u32; 1] = [vop2(0x2F, 0, 256 + 1, 1)];

/// `body` made with the card's own conversions (`on`) or without them, whatever the host said.
pub(super) fn with_conversion<R>(on: bool, body: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_HOST_F16_CONVERSION.set(self.0);
        }
    }
    let _reset = Reset(TEST_HOST_F16_CONVERSION.replace(Some(on)));
    body()
}

/// The console program `body` ([`lower_image_load_cs_with`]: root constants in `v1..v4`, `v0`
/// stored), lowered.
fn lowered(body: &[u32]) -> Lowered {
    lower_image_load_cs_with(image_load_2d(5, 1, 16, 1), body)
}

/// `x` (no NaN) as a half, rounded once: the multiple of the half's step at `x`'s exponent
/// toward zero (`down`) or nearest, ties to even (a quotient by a power of two is exact).
pub(super) fn half_once(x: f64, down: bool) -> u32 {
    assert!(!x.is_nan(), "a NaN reaches the host's conversion");
    let sign = if x.is_sign_negative() { 0x8000 } else { 0 };
    let a = x.abs();
    let half = if a >= 65536.0 {
        if down && a.is_finite() { 0x7BFF } else { 0x7C00 }
    } else {
        let e = ((a.to_bits() >> 52) as i32 - 1023).max(-14);
        let steps = a / 2f64.powi(e - 10);
        let n = if down { steps.trunc() } else { steps.round_ties_even() };
        // (the hidden bit of `n` is one exponent more)
        (e + 14) as u32 * 0x400 + n as u32
    };
    sign | half
}

/// The f32 of bits `x` as a half as the console converts it: [`half_once`]; a NaN keeps its
/// sign and the top ten bits of its payload, quieted.
pub(super) fn half(x: u32, down: bool) -> u32 {
    if x & 0x7FFF_FFFF > 0x7F80_0000 {
        return x >> 16 & 0x8000 | 0x7E00 | x >> 13 & 0x3FF;
    }
    half_once(f64::from(f32::from_bits(x)), down)
}

/// What a conversion is tried on: every half, the tie above it and the f32 on either side of
/// both (zero and the half denormals among them, the largest half, the overflow edge); every
/// f32 exponent with the mantissas around a half's last bit and the ends (f32 denormals,
/// values past every half, infinity, quiet and signalling NaNs); a spread of NaN payloads. Of
/// both signs.
pub(super) fn inputs() -> Vec<u32> {
    let mut magnitudes = Vec::new();
    for h in 0u32..0x7C00 {
        let (e, m) = (h >> 10, h & 0x3FF);
        let step = 2f64.powi(e.max(1) as i32 - 25);
        let value = f64::from(if e == 0 { m } else { m | 0x400 }) * step;
        for v in [value, value + step / 2.0] {
            let b = (v as f32).to_bits();
            magnitudes.extend([b.saturating_sub(1), b, b + 1]);
        }
    }
    for e in 0u32..=0xFF {
        for m in [
            0, 1, 0x0FFF, 0x1000, 0x1001, 0x1FFF, 0x2000, 0x2001, 0x2FFF, 0x3000, 0x3001,
            0x3F_FFFF, 0x40_0000, 0x40_0001, 0x55_5555, 0x7F_DFFF, 0x7F_E000, 0x7F_EFFF, 0x7F_F000,
            0x7F_FFFF,
        ] {
            magnitudes.push(e << 23 | m);
        }
    }
    magnitudes.extend((1u32..0x80_0000).step_by(0x1FFD).map(|payload| 0x7F80_0000 | payload));
    magnitudes.iter().flat_map(|&x| [x, x | 0x8000_0000]).collect()
}

/// Pairs of f32s whose sum rounds to a half, or to a tie between two, that the exact sum lies
/// just beside: converted from the exact sum, many come out as another half.
pub(super) fn sums() -> Vec<[u32; 4]> {
    let mut pairs = Vec::new();
    for h in (0x400u32..0x7BFF).step_by(7) {
        let e = (h >> 10) as i32 - 15;
        let value = (f64::from(h & 0x3FF | 0x400) * 2f64.powi(e - 10)) as f32;
        // A quarter of the value's last bit.
        let beside = 2f32.powi(e - 25);
        for x in [value, value + 2f32.powi(e - 11)] {
            for (x, y) in [(x, beside), (x, -beside), (-x, beside), (-x, -beside)] {
                pairs.push([x.to_bits(), y.to_bits(), 0, 0]);
            }
        }
    }
    pairs
}

/// `case`'s sum ([`sums`]) as a half: from the f32 it rounds to, and from the exact sum.
pub(super) fn half_of_sum(case: &[u32; 4], down: bool) -> (u32, u32) {
    let sum = f64::from(f32::from_bits(case[0])) + f64::from(f32::from_bits(case[1]));
    (half_once(f64::from(sum as f32), down), half_once(sum, down))
}

/// How the interpreter's host does what D3D leaves to it.
#[derive(Clone, Copy)]
struct Machine {
    /// `legacyF32ToF16` rounds toward zero, else to nearest even.
    down: bool,
    /// Float additions take and give f32 denormals as zero.
    flush: bool,
}

/// What an instruction's result is: the operand's type of an f32 sum tells it from an integer
/// one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Void,
    Int(u32),
    F32,
    F16,
    Other,
}

/// An instruction, its operands places in [`Code`]'s values.
enum Step {
    Bin(u64, Ty, usize, usize),
    Cast(u64, usize),
    Cmp(u64, usize, usize),
    /// Condition, then, else.
    Select(usize, usize, usize),
    /// Root constant dword `.1` of the row the user-data load at `.0` read.
    User(usize, usize),
    /// `dx.op.binary.i32` of this opcode.
    Binary(u32, usize, usize),
    Row(usize),
    Narrow(usize),
    Widen(usize),
    Store(usize),
    /// A handle, or a load of the program's image: nothing here reads its value.
    Unread,
}

impl Step {
    /// What the instruction computes, by its LLVM or `dx.op` name; `None` for a bitcast and
    /// for what only moves the program's data in and out.
    fn operation(&self) -> Option<&'static str> {
        Some(match *self {
            Step::Bin(op, Ty::F32, ..) => match op {
                0 => "fadd",
                1 => "fsub",
                2 => "fmul",
                _ => "float operation",
            },
            Step::Bin(op, ..) => match op {
                0 => "add",
                1 => "sub",
                2 => "mul",
                7 => "shl",
                8 => "lshr",
                10 => "and",
                11 => "or",
                12 => "xor",
                _ => "integer operation",
            },
            Step::Cast(11, _) => return None,
            Step::Cast(1, _) => "zext",
            Step::Cast(7, _) => "fptrunc",
            Step::Cast(..) => "cast",
            Step::Cmp(op, ..) => match op {
                32 => "icmp eq",
                33 => "icmp ne",
                34 => "icmp ugt",
                35 => "icmp uge",
                36 => "icmp ult",
                37 => "icmp ule",
                38 => "icmp sgt",
                39 => "icmp sge",
                40 => "icmp slt",
                41 => "icmp sle",
                _ => "comparison",
            },
            Step::Select(..) => "select",
            Step::Binary(39, ..) => "umax",
            Step::Binary(40, ..) => "umin",
            Step::Binary(..) => "binary.i32",
            Step::Narrow(_) => "legacyF32ToF16",
            Step::Widen(_) => "legacyF16ToF32",
            Step::User(..) | Step::Row(_) | Step::Store(_) | Step::Unread => return None,
        })
    }
}

/// A one-block compute program as its DXIL has it.
struct Code {
    /// Constants by value id (zero for globals and functions).
    constants: Vec<u32>,
    /// Each with whether it gives a value.
    steps: Vec<(Step, bool)>,
    /// `(index in the user data, dword of the root constants)`.
    user: Vec<(usize, usize)>,
    /// The shader flags, the module's one 64-bit constant.
    flags: u64,
    dxil: Vec<u8>,
}

impl Code {
    /// The console program `body` ([`lowered`]), lowered and read back.
    fn new(body: &[u32]) -> Self {
        let lowered = lowered(body);
        let user = lowered
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Constants)
            .map(|u| (u.index as usize, u.dword as usize))
            .collect();
        let mut names = std::collections::HashMap::new();
        dxil_records(&lowered.dxil, |block, code, ops| {
            if (block, code) == (Some(14), 1) {
                names.insert(ops[0], ops[1..].iter().map(|&c| c as u8 as char).collect::<String>());
            }
        });
        let mut types: Vec<(Ty, Vec<u64>)> = Vec::new();
        let mut value_types: Vec<Ty> = Vec::new();
        let mut rows = std::collections::HashSet::new();
        let (mut constant_type, mut flags) = (Ty::Other, None);
        let (mut constants, mut steps) = (Vec::new(), Vec::new());
        dxil_records(&lowered.dxil, |block, code, ops| match (block, code) {
            (Some(17), 1 | 19) => {} // the number of types, a struct's name
            (Some(17), _) => types.push((
                match code {
                    2 => Ty::Void,
                    3 => Ty::F32,
                    7 => Ty::Int(ops[0] as u32),
                    10 => Ty::F16,
                    _ => Ty::Other,
                },
                ops.to_vec(),
            )),
            (Some(8), 7 | 8) => {
                constants.push(0);
                value_types.push(Ty::Other);
            }
            (Some(11), 1) => constant_type = types[ops[0] as usize].0,
            (Some(11), _) => {
                if constant_type == Ty::Int(64) {
                    assert_eq!(flags.replace(ops[0] >> 1), None, "one 64-bit constant");
                }
                constants.push(match code {
                    4 if ops[0] & 1 != 0 => ((ops[0] >> 1) as u32).wrapping_neg(),
                    4 => (ops[0] >> 1) as u32,
                    6 => ops[0] as u32,
                    _ => 0,
                });
                value_types.push(constant_type);
            }
            (Some(12), 1) => assert_eq!(ops, [1], "a program of one block"),
            (Some(12), 10) => {}
            (Some(12), _) => {
                let next = value_types.len();
                let at = |rel: u64| next - rel as usize;
                let (step, ty) = match code {
                    2 => (
                        Step::Bin(ops[2], value_types[at(ops[0])], at(ops[0]), at(ops[1])),
                        value_types[at(ops[0])],
                    ),
                    3 => (Step::Cast(ops[2], at(ops[0])), types[ops[1] as usize].0),
                    28 => (Step::Cmp(ops[2], at(ops[0]), at(ops[1])), Ty::Int(1)),
                    29 => (
                        Step::Select(at(ops[2]), at(ops[0]), at(ops[1])),
                        value_types[at(ops[0])],
                    ),
                    26 if rows.contains(&at(ops[0])) => {
                        (Step::User(at(ops[0]), ops[1] as usize), Ty::Int(32))
                    }
                    26 => (Step::Unread, Ty::Int(32)),
                    34 => {
                        let returns = types[ops[2] as usize].1[1];
                        let name = names[&(at(ops[3]) as u64)].as_str();
                        let arg = |k: usize| at(ops[4 + k]);
                        let step = if name.starts_with("dx.op.cbufferLoadLegacy.") {
                            rows.insert(next);
                            Step::Row(arg(2))
                        } else if name == "dx.op.binary.i32" {
                            Step::Binary(constants[arg(0)], arg(1), arg(2))
                        } else if name == "dx.op.legacyF32ToF16" {
                            assert_eq!(constants[arg(0)], 130);
                            Step::Narrow(arg(1))
                        } else if name == "dx.op.legacyF16ToF32" {
                            assert_eq!(constants[arg(0)], 131);
                            Step::Widen(arg(1))
                        } else if name.starts_with("dx.op.rawBufferStore.") {
                            Step::Store(arg(4))
                        } else {
                            Step::Unread
                        };
                        (step, types[returns as usize].0)
                    }
                    other => panic!("an instruction the interpreter lacks: {other}"),
                };
                if ty != Ty::Void {
                    value_types.push(ty);
                }
                steps.push((step, ty != Ty::Void));
            }
            _ => {}
        });
        Self { constants, steps, user, flags: flags.expect("shader flags"), dxil: lowered.dxil }
    }

    /// The dword the program stores with `case` in its root constants.
    fn run(&self, machine: Machine, case: [u32; 4], values: &mut Vec<u32>) -> u32 {
        let flush = |x: u32| {
            if machine.flush && x & 0x7F80_0000 == 0 { x & 0x8000_0000 } else { x }
        };
        values.clear();
        values.extend_from_slice(&self.constants);
        let mut stored = None;
        for (step, has_value) in &self.steps {
            let v = |i: usize| values[i];
            let value = match *step {
                Step::Bin(op, Ty::F32, a, b) => {
                    let (a, b) = (f32::from_bits(flush(v(a))), f32::from_bits(flush(v(b))));
                    flush(
                        match op {
                            0 => a + b,
                            1 => a - b,
                            2 => a * b,
                            _ => panic!("float operation {op}"),
                        }
                        .to_bits(),
                    )
                }
                Step::Bin(op, ty, a, b) => {
                    assert!(matches!(ty, Ty::Int(_)), "{ty:?}");
                    let (a, b) = (v(a), v(b));
                    match op {
                        0 => a.wrapping_add(b),
                        1 => a.wrapping_sub(b),
                        2 => a.wrapping_mul(b),
                        7 => a.wrapping_shl(b),
                        8 => a.wrapping_shr(b),
                        10 => a & b,
                        11 => a | b,
                        12 => a ^ b,
                        _ => panic!("integer operation {op}"),
                    }
                }
                // (an i1 and an i16 are kept zero-extended)
                Step::Cast(1 | 11, a) => v(a),
                Step::Cast(7, a) => half_once(f64::from(f32::from_bits(v(a))), false),
                Step::Cast(op, _) => panic!("cast {op}"),
                Step::Cmp(op, a, b) => {
                    let (a, b) = (v(a), v(b));
                    u32::from(match op {
                        32 => a == b,
                        33 => a != b,
                        34 => a > b,
                        35 => a >= b,
                        36 => a < b,
                        37 => a <= b,
                        38 => a.cast_signed() > b.cast_signed(),
                        39 => a.cast_signed() >= b.cast_signed(),
                        40 => a.cast_signed() < b.cast_signed(),
                        41 => a.cast_signed() <= b.cast_signed(),
                        _ => panic!("comparison {op}"),
                    })
                }
                Step::Select(c, t, f) => {
                    if v(c) & 1 != 0 { v(t) } else { v(f) }
                }
                Step::User(row, dword) => {
                    let index = v(row) as usize * 4 + dword;
                    self.user.iter().find(|u| u.0 == index).map_or(0, |u| case[u.1])
                }
                Step::Binary(39, a, b) => v(a).max(v(b)),
                Step::Binary(40, a, b) => v(a).min(v(b)),
                Step::Binary(op, ..) => panic!("binary.i32 {op}"),
                Step::Row(row) => v(row),
                Step::Narrow(a) => half_once(f64::from(f32::from_bits(v(a))), machine.down),
                Step::Widen(a) => widened(v(a)),
                Step::Store(a) => {
                    stored = Some(v(a));
                    0
                }
                Step::Unread => 0,
            };
            if *has_value {
                values.push(value);
            }
        }
        stored.expect("a store")
    }

    /// What the instructions compute ([`Step::operation`]), sorted.
    fn operations(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.steps.iter().filter_map(|(s, _)| s.operation()).collect();
        names.sort_unstable();
        names
    }

    /// Whether the module declares native 16-bit operations: in its shader flags (bits 5 and
    /// 23) and in the container's `SFI0` (0x40000).
    fn native_16bit(&self) -> [bool; 2] {
        let at = self.dxil.windows(4).position(|w| w == b"SFI0").expect("SFI0");
        // The part: its name, its size, the feature bits.
        let features = u32::from_le_bytes(self.dxil[at + 8..at + 12].try_into().expect("4 bytes"));
        assert!(matches!(self.flags & 0x80_0020, 0 | 0x80_0020), "half of the flag: {:#x}", self.flags);
        [self.flags & 0x80_0020 != 0, features & 0x4_0000 != 0]
    }
}

/// Half `h` (no NaN) as f32 bits.
fn widened(h: u32) -> u32 {
    let (e, m) = (h >> 10 & 0x1F, h & 0x3FF);
    assert!(h >> 16 == 0 && (e != 0x1F || m == 0), "{h:#x}");
    let magnitude = match e {
        0 => f64::from(m) * 2f64.powi(-24),
        0x1F => f64::INFINITY,
        _ => f64::from(m | 0x400) * 2f64.powi(e as i32 - 25),
    };
    (magnitude as f32).to_bits() | h >> 15 << 31
}

/// The first 20 inputs `body`, made with the card's conversions or without (`on`), does not
/// give [`half`] of on `machine`.
fn wrong(body: &[u32], on: bool, down: bool, machine: Machine) -> Vec<String> {
    let code = with_conversion(on, || Code::new(body));
    let (mut values, mut wrong, mut seen) = (Vec::new(), Vec::new(), 0);
    for pair in inputs().chunks(2) {
        let got = code.run(machine, [pair[0], pair[1], 0, 0], &mut values);
        for (x, got) in [(pair[0], got & 0xFFFF), (pair[1], got >> 16)] {
            let want = half(x, down);
            if got != want && wrong.len() < 20 {
                wrong.push(format!("{x:#010x} -> {got:#06x}, want {want:#06x}"));
            }
            seen += 1;
        }
    }
    assert_eq!(seen, 393_218, "every half, its tie, each beside, the exponents, the NaNs");
    wrong
}

/// `body`, made with the card's conversions or without (`on`), gives [`half`] of every input
/// on `machine`.
fn check(body: &[u32], on: bool, down: bool, machine: Machine) {
    let wrong = wrong(body, on, down, machine);
    assert!(
        wrong.is_empty(),
        "the card's conversions {on}, toward zero {down}:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_program_that_rounds_the_other_way_is_told() {
    let host = Machine { down: true, flush: true };
    assert_eq!(wrong(&NEAREST, false, true, host).len(), 20);
    assert_eq!(wrong(&TOWARD_ZERO, false, false, host).len(), 20);
}

#[test]
fn the_exact_conversion_gives_known_halves() {
    // Worked by hand: 1, its neighbours' tie (even below), the tie above the next (even above),
    // the largest half, the last f32 below the overflow tie and the tie, the smallest normal,
    // the smallest denormal, its half (a tie with zero) and just above, f32 denormals, pi.
    for (x, nearest, down) in [
        (0x0000_0000, 0x0000, 0x0000),
        (0x8000_0000, 0x8000, 0x8000),
        (0x3F80_0000, 0x3C00, 0x3C00),
        (0x3F80_1000, 0x3C00, 0x3C00),
        (0x3F80_1001, 0x3C01, 0x3C00),
        (0x3F80_3000, 0x3C02, 0x3C01),
        (0xBF80_3000, 0xBC02, 0xBC01),
        (0x477F_E000, 0x7BFF, 0x7BFF),
        (0x477F_EFFF, 0x7BFF, 0x7BFF),
        (0x477F_F000, 0x7C00, 0x7BFF),
        (0xFF7F_FFFF, 0xFC00, 0xFBFF),
        (0x7F80_0000, 0x7C00, 0x7C00),
        (0x3880_0000, 0x0400, 0x0400),
        (0x387F_FFFF, 0x0400, 0x03FF),
        (0x3380_0000, 0x0001, 0x0001),
        (0x3300_0000, 0x0000, 0x0000),
        (0x3300_0001, 0x0001, 0x0000),
        (0x807F_FFFF, 0x8000, 0x8000),
        (0x4049_0FDB, 0x4248, 0x4248),
        (0x7F80_0001, 0x7E00, 0x7E00),
        (0x7F80_2000, 0x7E01, 0x7E01),
        (0xFFBF_FFFF, 0xFFFF, 0xFFFF),
    ] {
        assert_eq!(half(x, false), nearest, "{x:#010x} to nearest even");
        assert_eq!(half(x, true), down, "{x:#010x} toward zero");
    }
}

/// A host that does not take the card's own conversions makes, of every narrowing, the module
/// the translator makes when no host was told of (`larp translate` without a device); the host
/// that takes them makes another. Hosts enter through [`host_f16_conversion_for`]; the
/// translator's other host settings (vendor forms, wave width) stay at their defaults here.
#[test]
fn hosts_without_the_cards_conversion_make_the_modules_of_a_host_never_told() {
    const RADV: Option<(u32, &str)> = Some((0x1002, "AMD Radeon RX 7900 XTX (RADV NAVI31)"));
    let programs = [
        ("NEAREST", &NEAREST[..]),
        ("TOWARD_ZERO", &TOWARD_ZERO[..]),
        ("PACKED_FMA", &PACKED_FMA[..]),
        ("PACKED_FMA_TOWARD_ZERO", &PACKED_FMA_TOWARD_ZERO[..]),
        ("ONE_NEAREST", &ONE_NEAREST[..]),
        ("ONE_TOWARD_ZERO", &ONE_TOWARD_ZERO[..]),
    ];
    // No test tells the translator of a host (`set_host_f16_conversion`) in this process.
    let untold: Vec<Vec<u8>> = programs.iter().map(|(_, body)| lowered(body).dxil).collect();
    let made = |on, body: &[u32]| with_conversion(on, || lowered(body).dxil);
    // (host, the adapter's vendor id and name, under Wine, native 16-bit operations)
    for (host, adapter, wine, native) in [
        ("NVIDIA", Some((0x10DE, "NVIDIA GeForce RTX 4070")), true, Some(true)),
        ("NVIDIA with AMD's id (DXVK)", Some((0x1002, "NVIDIA GeForce RTX 4070")), true, Some(true)),
        ("Intel", Some((0x8086, "Intel(R) Arc(TM) A770 Graphics")), true, Some(true)),
        ("AMD under another driver", Some((0x1002, "AMD Radeon RX 7900 XTX")), true, Some(true)),
        ("AMD not under Wine", Some((0x1002, "AMD Radeon RX 7900 XTX")), false, Some(true)),
        ("RADV's name, not under Wine", RADV, false, Some(true)),
        ("RADV without native 16-bit operations", RADV, true, Some(false)),
        ("RADV, native 16-bit operations unknown", RADV, true, None),
        (
            "RADV in an NVIDIA name with AMD's id",
            Some((0x1002, "NVIDIA GeForce RTX 4070 (RADV NAVI31)")),
            true,
            Some(true),
        ),
        (
            "RADV in an Intel name with AMD's id",
            Some((0x1002, "Intel(R) Arc(TM) A770 Graphics (RADV NAVI31)")),
            true,
            Some(true),
        ),
        ("no adapter", None, true, Some(true)),
    ] {
        let on = host_f16_conversion_for(adapter, wine, native);
        for ((name, body), want) in programs.iter().zip(&untold) {
            assert!(made(on, body) == *want, "{host}: {name}");
        }
    }
    // The host that takes them makes other modules, so the comparison can fail.
    let on = host_f16_conversion_for(RADV, true, Some(true));
    for ((name, body), want) in programs.iter().zip(&untold) {
        assert!(made(on, body) != *want, "RADV under Wine: {name}");
    }
}

/// RADV is read from the name of an AMD adapter (`amd_adapter`: AMD's vendor id, under a name
/// that is not another vendor's), case ignored as for the vendor's own name.
#[test]
fn only_an_amd_adapter_named_radv_takes_the_cards_conversion() {
    let takes = |adapter| host_f16_conversion_for(adapter, true, Some(true));
    assert!(takes(Some((0x1002, "AMD Radeon RX 7900 XTX (RADV NAVI31)"))));
    assert!(takes(Some((0x1002, "amd radeon rx 7900 xtx (radv navi31)"))));
    for adapter in [
        Some((0x1002, "AMD Radeon RX 7900 XTX")),
        Some((0x10DE, "NVIDIA GeForce RTX 4070")),
        Some((0x1002, "NVIDIA GeForce RTX 4070")),
        Some((0x8086, "Intel(R) Arc(TM) A770 Graphics")),
        // AMD's id under a name that also says another vendor's, and RADV under another's id.
        Some((0x1002, "NVIDIA GeForce RTX 4070 (RADV NAVI31)")),
        Some((0x1002, "Intel(R) Arc(TM) A770 Graphics (RADV NAVI31)")),
        Some((0x10DE, "AMD Radeon RX 7900 XTX (RADV NAVI31)")),
        Some((0x1002, "")),
        None,
    ] {
        assert!(!takes(adapter), "{adapter:?}");
    }
}

#[test]
fn a_program_that_asks_for_its_lane_declares_waves_of_32() {
    let waves = |body: &[u32]| lowered(body).wave_size;
    assert_eq!(waves(&NEAREST), None);
    assert_eq!(waves(&[&LANE_NUMBER[..], &NEAREST].concat()), Some(32));
}

#[test]
fn the_programs_are_the_instructions_they_are_named_for() {
    for (body, want) in [
        (&NEAREST[..], &["v_cvt_f16_f32", "v_cvt_f16_f32", "v_lshlrev_b32", "v_and_b32", "v_or_b32"][..]),
        (&TOWARD_ZERO, &["v_cvt_pkrtz_f16_f32"]),
        (&PACKED_FMA_TOWARD_ZERO, &["s_round_mode", "v_pk_fma_f16"]),
        (&LANE_NUMBER, &["v_mbcnt_lo_u32_b32"]),
    ] {
        let code: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&code).expect("decode");
        let names: Vec<_> = insts.iter().filter_map(|i| i.name()).collect();
        assert_eq!(names, [want, &["s_endpgm"]].concat());
    }
    // Its halves go through the conversion, rounded as MODE says.
    for (body, conversion, other) in
        [(&PACKED_FMA[..], "fptrunc", "legacyF32ToF16"), (&PACKED_FMA_TOWARD_ZERO, "legacyF32ToF16", "fptrunc")]
    {
        let count = |on, name| with_conversion(on, || Code::new(body)).operations().iter().filter(|&&o| o == name).count();
        assert_eq!(
            [count(true, conversion), count(true, other), count(false, conversion), count(false, other)],
            [2, 0, 0, 0],
            "{conversion}"
        );
    }
}

#[test]
fn the_sums_tell_one_rounding_from_two() {
    for down in [false, true] {
        let told_apart = sums().iter().map(|c| half_of_sum(c, down)).filter(|(twice, once)| twice != once).count();
        assert!(told_apart > sums().len() / 8, "toward zero {down}: {told_apart} of {}", sums().len());
    }
}

#[test]
fn without_the_cards_conversion_both_roundings_convert_exactly() {
    for flush in [false, true] {
        let host = Machine { down: true, flush };
        check(&NEAREST, false, false, host);
        check(&TOWARD_ZERO, false, true, host);
    }
}

#[test]
fn the_cards_conversion_toward_zero_is_exact_however_the_card_rounds() {
    // Toward zero as the card does, to nearest even as Mesa folds a constant.
    for down in [true, false] {
        check(&TOWARD_ZERO, true, true, Machine { down, flush: true });
    }
}

#[test]
fn the_cards_conversion_to_nearest_even_is_exact() {
    check(&NEAREST, true, false, Machine { down: true, flush: true });
}

/// One narrowing by the card's own conversions computes what its design lists: the magnitude
/// capped at infinity as an integer (`umin`), the conversion of that, and the NaN's payload
/// and the sign taken from the bits; toward zero, the half widened back and stepped down by
/// one where it lies above the magnitude. Beside it, the program's own: the masks and the or
/// that put a half in the low bits of `v0`, the shift and the or that put it in both halves.
#[test]
fn one_narrowing_computes_the_operations_of_its_design() {
    let none = with_conversion(true, || Code::new(&[vop1(0x01, 0, 256 + 1)])).operations(); // v_mov_b32 v0, v1
    let narrowing = |on, body: &[u32]| {
        let mut names = with_conversion(on, || Code::new(body)).operations();
        for name in &none {
            let at = names.iter().position(|n| n == name).unwrap_or_else(|| panic!("{name} of v_mov_b32"));
            names.remove(at);
        }
        names
    };
    let sorted = |names: &[&'static str]| {
        let mut names = names.to_vec();
        names.sort_unstable();
        names
    };
    let nan_and_sign = ["icmp ugt", "lshr", "and", "or", "select", "lshr", "and", "or"];
    let nearest = [&["and", "umin", "fptrunc", "zext"][..], &nan_and_sign, &["and", "and", "or"]].concat();
    let down = [
        &["and", "umin", "legacyF32ToF16", "legacyF16ToF32", "icmp ugt", "zext", "sub"][..],
        &nan_and_sign,
        &["shl", "or"],
    ]
    .concat();
    assert_eq!(narrowing(true, &ONE_NEAREST), sorted(&nearest), "to nearest even");
    assert_eq!(narrowing(true, &ONE_TOWARD_ZERO), sorted(&down), "toward zero");
    // Without them: the float add of the form on every host (18) and the integer operations (26).
    let count = |on, body: &[u32], program: usize| narrowing(on, body).len() - program;
    assert_eq!(
        [count(true, &ONE_NEAREST, 3), count(true, &ONE_TOWARD_ZERO, 2)],
        [12, 15],
        "the card's conversions"
    );
    assert_eq!(
        [count(false, &ONE_NEAREST, 3), count(false, &ONE_TOWARD_ZERO, 2)],
        [18, 26],
        "the forms every host takes"
    );
}

#[test]
fn only_a_module_with_a_native_half_declares_16_bit_operations() {
    let declares = |on, body: &[u32]| with_conversion(on, || Code::new(body).native_16bit());
    assert_eq!(declares(true, &NEAREST), [true; 2]);
    for on in [false, true] {
        assert_eq!(declares(on, &TOWARD_ZERO), [false; 2], "the card's conversions {on}");
    }
    assert_eq!(declares(false, &NEAREST), [false; 2]);
    // v_cvt_f16_f32 v6, v1, which nothing reads; v_mov_b32 v0, v1.
    let unread = [vop1(0x0A, 6, 256 + 1), vop1(0x01, 0, 256 + 1)];
    assert_eq!(declares(true, &unread), [false; 2], "the clean-up took the conversion out");
}

#[test]
fn the_cards_conversion_reads_an_integer_not_the_sum_before_it() {
    // v_add_f32 v1, v1, v2, then the conversion: merged with the sum it would round once.
    let sum = vop2(0x03, 1, 256 + 1, 2);
    for (conversion, want) in [(TOWARD_ZERO[0], 2), (vop1(0x0A, 0, 256 + 1), 1)] {
        let code = with_conversion(true, || Code::new(&[sum, conversion]));
        let values: Vec<&Step> = code.steps.iter().filter(|s| s.1).map(|s| &s.0).collect();
        let made = |value: usize| values[value - code.constants.len()];
        let mut conversions = 0;
        for step in &values {
            if let Step::Narrow(a) | Step::Cast(7, a) = step {
                let Step::Cast(11, bits) = made(*a) else {
                    panic!("{conversion:#010x}: no bitcast of an integer")
                };
                assert!(matches!(made(*bits), Step::Binary(40, ..)), "{conversion:#010x}: not the capped magnitude");
                conversions += 1;
            }
        }
        assert_eq!(conversions, want, "{conversion:#010x}");
    }
}
