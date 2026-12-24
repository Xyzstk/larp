//! The zero test of a legacy product in one compare (`LARP_LEGACY_MUL_ONE_COMPARE`,
//! [`crate::emit::legacy_mul_one_compare`]).
//!
//! `v_mul_legacy_f32` gives +0 where a factor is zero, made as
//! `select(a == 0 || b == 0, 0, a * b)`: two compares, an Or and a select. The smaller of
//! `|a|` and `|b|` is zero just where one of them is, and AMD's cards take both absolute
//! values as modifiers of one minimum, so this is one instruction and one compare there.
//!
//! The same for every pair of zeros, normal numbers, infinities and NaN: a minimum with one
//! NaN is the other operand, and one of two NaN is NaN, which equals nothing. Not for a
//! denormal: a host may take it for zero in the minimum and not in the compare, and the
//! smallest one times the largest number, or times infinity, is far from zero. So a test is
//! joined only where neither factor can be a denormal ([`Module::never_denormal`]); every
//! other keeps its two compares.
//!
//! After every other pass, since the folds of a legacy product look for the two compares
//! ([`Module::simplify`]).

use super::*;
use crate::emit::shader::Shader;

/// `dx.op.unary.f32` FAbs and `dx.op.binary.f32` FMin.
const FABS: u32 = 6;
const FMIN: u32 = 36;
/// The other operations [`Module::never_denormal`] knows: Saturate, Sqrt, Rsqrt, the four
/// roundings to an integer (first and last), and FMax.
const SATURATE: u32 = 7;
const SQRT: u32 = 24;
const RSQRT: u32 = 25;
const ROUND_NE: u32 = 26;
const ROUND_Z: u32 = 29;
const FMAX: u32 = 35;

/// A zero test to join: the block, the Or, its two compares and what they compare.
struct Joined {
    block: usize,
    or: u32,
    compares: [u32; 2],
    of: [V; 2],
}

impl Module {
    /// How many operands name each instruction.
    fn use_counts(&self) -> Vec<u32> {
        let mut uses = vec![0u32; self.insts.len()];
        for block in &self.blocks {
            for &i in block.phis.iter().chain(&block.body) {
                map_operands(&mut self.insts[i as usize].op.clone(), |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                    v
                });
            }
            if let Some(Term::CondBr(V::Inst(u), ..)) = block.term {
                uses[u as usize] += 1;
            }
        }
        uses
    }

    /// Whether the `f32` value `v` is no denormal for any input, on a host that keeps denormals
    /// and on one that does not. False where that is not known: of bits read from memory or a
    /// register, a texture's texel, a sum or most products.
    fn never_denormal(&self, v: V) -> bool {
        self.never_denormal_in(v, &mut ProofMemo::new())
    }

    fn never_denormal_in(&self, v: V, memo: &mut ProofMemo<bool, 32>) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_subnormal();
        }
        let V::Inst(i) = v else { return false };
        if self.types[self.insts[i as usize].ty.0 as usize] != TypeDef::Float {
            return false;
        }
        memo.prove(i, |memo| {
            let mut never = |x| self.never_denormal_in(x, memo);
            match &self.insts[i as usize].op {
                // Zero, or at least 1.
                Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => true,
                // Zero, or at least the smallest half, 2^-24.
                Op::Cast(Cast::FpExt, _) => true,
                Op::Select(_, x, y) => never(*x) && never(*y),
                Op::Phi(incoming) => !incoming.is_empty() && incoming.iter().all(|&(x, _)| never(x)),
                Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), args.as_slice()) {
                    ("dx.op.legacyF16ToF32", _) => true,
                    ("dx.op.unary.f32", &[op, x]) => match self.int_value(op).and_then(|op| u32::try_from(op).ok()) {
                        Some(FABS | SATURATE) => never(x),
                        // Of the smallest denormal 2^-74.5, of the largest number 2^-64.
                        Some(SQRT | RSQRT) => true,
                        Some(ROUND_NE..=ROUND_Z) => true,
                        _ => false,
                    },
                    ("dx.op.binary.f32", &[op, x, y]) => {
                        matches!(self.int_value(op).and_then(|op| u32::try_from(op).ok()), Some(FMAX | FMIN))
                            && never(x)
                            && never(y)
                    }
                    _ => false,
                },
                _ => false,
            }
        })
    }

    /// The zero tests of legacy products whose parts nothing else uses, of factors that are
    /// never denormals.
    fn two_compare_products(&self) -> Vec<Joined> {
        let uses = self.use_counts();
        let once = |v: V| match v {
            V::Inst(i) if uses[i as usize] == 1 => Some(i),
            _ => None,
        };
        let of_zero = |i: u32| match self.insts[i as usize].op {
            Op::Cmp(pred::OEQ, x, y) if self.float_k(y) == Some(0.0) => Some(x),
            Op::Cmp(pred::OEQ, x, y) if self.float_k(x) == Some(0.0) => Some(y),
            _ => None,
        };
        let mut home = vec![usize::MAX; self.insts.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            block.body.iter().for_each(|&i| home[i as usize] = b);
        }
        let mut found = Vec::new();
        for block in &self.blocks {
            for &i in &block.body {
                let Op::Select(c, zero, V::Inst(product)) = self.insts[i as usize].op else { continue };
                let Op::Bin(Bin::Mul, a, b) = self.insts[product as usize].op else { continue };
                if self.types[self.insts[i as usize].ty.0 as usize] != TypeDef::Float
                    || self.float_k(zero).is_none_or(|k| k.to_bits() != 0)
                {
                    continue;
                }
                let Some(or) = once(c) else { continue };
                let Op::Bin(Bin::Or, c1, c2) = self.insts[or as usize].op else { continue };
                let (Some(c1), Some(c2)) = (once(c1), once(c2)) else { continue };
                let (Some(x), Some(y)) = (of_zero(c1), of_zero(c2)) else { continue };
                if ((x, y) == (a, b) || (x, y) == (b, a)) && self.never_denormal(x) && self.never_denormal(y) {
                    found.push(Joined { block: home[or as usize], or, compares: [c1, c2], of: [x, y] });
                }
            }
        }
        found
    }
}

impl Shader {
    /// Makes the zero test of each legacy product one compare where that is exact; whether there
    /// was one.
    pub(in crate::emit) fn join_zero_tests(&mut self) -> bool {
        let found = self.m.two_compare_products();
        if found.is_empty() {
            return false;
        }
        let float = self.t.f32;
        for &Joined { block, or, of, .. } in &found {
            // At the Or, which both factors' code stands before.
            let at = self.m.blocks[block].body.iter().position(|&i| i == or).expect("the block it is in");
            let tail = self.m.blocks[block].body.split_off(at);
            let [a, b] = of.map(|v| self.op(block, "unary.f32", Attr::ReadNone, float, FABS, &[v]));
            let least = self.op(block, "binary.f32", Attr::ReadNone, float, FMIN, &[a, b]);
            let zero = self.m.f32(0);
            self.m.insts[or as usize].op = Op::Cmp(pred::OEQ, least, zero);
            self.m.blocks[block].body.extend(tail);
        }
        let gone: std::collections::HashSet<u32> = found.iter().flat_map(|j| j.compares).collect();
        for block in &mut self.m.blocks {
            block.body.retain(|i| !gone.contains(i));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program of one block that stores what `make` gives of two values it loads.
    fn program(make: impl FnOnce(&mut Shader, usize, V, V) -> V) -> (Shader, usize) {
        let mut s = Shader::new(false);
        let b = s.entry;
        let (i32t, f32t) = (s.t.i32, s.t.f32);
        let zero = s.m.i32(0);
        let undef = s.m.undef(i32t);
        let (mask, four) = (s.m.i8(3), s.m.i32(4));
        let from = s.root_srv_handle(0);
        let ret = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let load = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[from, zero, undef, mask, four]);
        let [x, y] = [0, 1].map(|lane| {
            let v = s.m.extract(b, load, lane);
            s.m.cast(b, Cast::Bitcast, v, f32t)
        });
        let out = make(&mut s, b, x, y);
        let bits = s.m.cast(b, Cast::Bitcast, out, i32t);
        let mask = s.m.i8(1);
        let to = s.root_uav_handle(1);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[to, zero, undef, bits, undef, undef, undef, mask, four],
        );
        s.m.terminate(b, Term::Ret);
        (s, b)
    }

    fn product(s: &mut Shader, b: usize, x: V, y: V) -> (V, V) {
        let zero = s.m.f32(0);
        let m = s.m.bin(b, Bin::Mul, x, y);
        let xz = s.m.cmp(b, pred::OEQ, x, zero);
        let yz = s.m.cmp(b, pred::OEQ, zero, y);
        let z = s.m.bin(b, Bin::Or, xz, yz);
        (s.m.select(b, z, zero, m), xz)
    }

    /// `x`'s bits as an integer's value: a number, never a denormal.
    fn number(s: &mut Shader, b: usize, x: V) -> V {
        let (i32t, f32t) = (s.t.i32, s.t.f32);
        let bits = s.m.cast(b, Cast::Bitcast, x, i32t);
        s.m.cast(b, Cast::SiToFp, bits, f32t)
    }

    fn compares(s: &Shader, b: usize) -> usize {
        s.m.blocks[b].body.iter().filter(|&&i| matches!(s.m.insts[i as usize].op, Op::Cmp(..))).count()
    }

    #[test]
    fn a_legacy_products_two_compares_become_one() {
        let (mut s, b) = program(|s, b, x, y| {
            let [x, y] = [x, y].map(|v| number(s, b, v));
            product(s, b, x, y).0
        });
        assert_eq!(compares(&s, b), 2);
        assert!(s.join_zero_tests());
        assert_eq!(compares(&s, b), 1);
        assert!(!s.m.blocks[b].body.iter().any(|&i| matches!(s.m.insts[i as usize].op, Op::Bin(Bin::Or, ..))));
        // Every operand stands before its use.
        let body = s.m.blocks[b].body.clone();
        for (at, &i) in body.iter().enumerate() {
            map_operands(&mut s.m.insts[i as usize].op.clone(), |v| {
                if let V::Inst(u) = v {
                    assert!(body[..at].contains(&u), "{u} before {i}");
                }
                v
            });
        }
        assert!(!s.join_zero_tests(), "once");
    }

    /// Factors that may be denormals keep both compares, whichever of the two it is.
    #[test]
    fn a_factor_that_may_be_a_denormal_keeps_both_compares() {
        let kept = |make: &dyn Fn(&mut Shader, usize, V, V) -> [V; 2]| {
            let (mut s, b) = program(|s, b, x, y| {
                let [x, y] = make(s, b, x, y);
                product(s, b, x, y).0
            });
            let joined = s.join_zero_tests();
            assert_eq!(compares(&s, b), if joined { 1 } else { 2 });
            !joined
        };
        assert!(kept(&|_, _, x, y| [x, y]), "bits from memory");
        assert!(kept(&|s, b, x, y| [number(s, b, x), y]));
        assert!(kept(&|s, b, x, y| [x, number(s, b, y)]));
        for other in [f32::MAX, f32::INFINITY] {
            let pair = |s: &mut Shader| [f32::from_bits(1), other].map(|k| s.m.f32(k.to_bits()));
            assert!(kept(&|s, _, _, _| pair(s)), "the smallest denormal times {other}");
            assert!(kept(&|s, _, _, _| {
                let [x, y] = pair(s);
                [y, x]
            }));
        }
        // A product can be one, and so can a minimum with such a value.
        assert!(kept(&|s, b, x, y| [s.m.bin(b, Bin::Mul, x, y), number(s, b, y)]));
        let f32t = |s: &Shader| s.t.f32;
        assert!(kept(&|s, b, x, y| {
            let t = f32t(s);
            let n = number(s, b, y);
            [s.op(b, "binary.f32", Attr::ReadNone, t, FMIN, &[x, n]), n]
        }));
        // Positive controls: the same operations of numbers, and those that make no denormal.
        assert!(!kept(&|s, b, x, y| {
            let t = f32t(s);
            let [x, y] = [x, y].map(|v| number(s, b, v));
            let least = s.op(b, "binary.f32", Attr::ReadNone, t, FMIN, &[x, y]);
            [s.op(b, "unary.f32", Attr::ReadNone, t, FABS, &[least]), y]
        }));
        assert!(!kept(&|s, b, x, y| {
            let t = f32t(s);
            [SQRT, ROUND_Z].map(|op| s.op(b, "unary.f32", Attr::ReadNone, t, op, &[if op == SQRT { x } else { y }]))
        }));
    }

    #[test]
    fn a_compare_something_else_uses_stays() {
        let (mut s, b) = program(|s, b, x, y| {
            let [x, y] = [x, y].map(|v| number(s, b, v));
            let (out, xz) = product(s, b, x, y);
            s.m.select(b, xz, y, out)
        });
        assert!(!s.join_zero_tests());
        assert_eq!(compares(&s, b), 2);
    }

    #[test]
    fn a_zero_test_of_other_values_than_the_products_stays() {
        let (mut s, _) = program(|s, b, x, y| {
            let [x, y] = [x, y].map(|v| number(s, b, v));
            let zero = s.m.f32(0);
            let sum = s.m.bin(b, Bin::Add, x, y);
            let m = s.m.bin(b, Bin::Mul, x, y);
            let xz = s.m.cmp(b, pred::OEQ, x, zero);
            let sz = s.m.cmp(b, pred::OEQ, sum, zero);
            let z = s.m.bin(b, Bin::Or, xz, sz);
            s.m.select(b, z, zero, m)
        });
        assert!(!s.join_zero_tests());
    }
}
