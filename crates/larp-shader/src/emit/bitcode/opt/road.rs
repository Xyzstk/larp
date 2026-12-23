//! Four independently skipped layers use two pairs of parallax coordinates.
//! Adjacent pixels may skip different layers. Take fine differences of both
//! pairs at their common join, before any layer can lose a neighbour.

use super::*;
use crate::emit::{self, shader::Shader};

const ROAD_MATERIAL: u64 = 0xd4f7_cbbb_f181_e452;

struct Layer {
    block: usize,
    at: usize,
    condition: V,
    coords: [V; 4],
    guard: usize,
    next: usize,
}

impl Module {
    fn road_op(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    fn road_layers(&self) -> Option<(usize, [Layer; 4])> {
        let sample = *self.func_ids.get("dx.op.sample.f32")?;
        let tree = self.dominator_tree();
        let mut home = vec![usize::MAX; self.insts.len()];
        let mut channels = vec![0u32; self.insts.len()];
        for &b in &tree.order {
            let block = &self.blocks[b];
            for &i in block.phis.iter().chain(&block.body) {
                home[i as usize] = b;
                if let Op::Extract(V::Inst(read), channel) = self.insts[i as usize].op {
                    channels[read as usize] |= 1u32.checked_shl(channel)?;
                }
            }
        }
        let owner = |v| match v {
            V::Inst(i) if home[i as usize] != usize::MAX => Some(home[i as usize]),
            _ => None,
        };
        // The console registers are still integer bits at both the phis
        // and the selects. Only the final sample operands are floats.
        let coordinate = |v| {
            let &Op::Cast(Cast::Bitcast, bits) = self.road_op(v)? else {
                return None;
            };
            let &Op::Select(cond, a, b) = self.road_op(bits)? else {
                return None;
            };
            Some((owner(bits)?, cond, [a, b]))
        };
        let mut layers = Vec::new();
        for &block in &tree.order {
            for (at, &i) in self.blocks[block].body.iter().enumerate() {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    continue;
                };
                if *f != sample || channels[i as usize] != 3 {
                    continue;
                }
                let [op, _, _, x, y, z, w, _, _, oz, _] = args[..] else {
                    return None;
                };
                let (Some((arm, cond, [u, s])), Some((other, c, [v, t]))) =
                    (coordinate(x), coordinate(y))
                else {
                    continue;
                };
                if self.int_value(op) != Some(60)
                    || ![z, w, oz].into_iter().all(|v| self.is_undef(v))
                    || arm != other
                    || cond != c
                    || !dominates(&tree.idom, arm, block)
                {
                    return None;
                }
                // The other edge skips the entire layer. Even with nested
                // branches, the read must run on every path out of this arm.
                let &[guard] = tree.preds[arm].as_slice() else {
                    return None;
                };
                let Term::CondBr(_, a, b) = self.term(guard)? else {
                    return None;
                };
                let next = if a == arm {
                    b
                } else if b == arm {
                    a
                } else {
                    return None;
                };
                let &[p, q] = tree.preds[next].as_slice() else {
                    return None;
                };
                let exit = if p == guard {
                    q
                } else if q == guard {
                    p
                } else {
                    return None;
                };
                if !dominates(&tree.idom, block, exit) {
                    return None;
                }
                layers.push(Layer {
                    block,
                    at,
                    condition: cond,
                    coords: [u, v, s, t],
                    guard,
                    next,
                });
            }
        }
        let layers: [Layer; 4] = layers.try_into().ok()?;
        let uv = layers[0].coords;
        let join = owner(uv[0])?;
        for (i, &v) in uv.iter().enumerate() {
            if uv[..i].contains(&v)
                || owner(v)? != join
                || !matches!(self.types[self.type_of(v).0 as usize], TypeDef::Int(32))
                || !matches!(self.road_op(v), Some(Op::Phi(inputs)) if inputs.len() == 2)
            {
                return None;
            }
        }
        if !dominates(&tree.idom, join, layers[0].guard)
            || layers.iter().enumerate().any(|(i, l)| {
                l.coords != uv
                    || (i > 0 && layers[i - 1].next != l.guard)
                    || layers[..i].iter().any(|p| p.condition == l.condition)
            })
        {
            return None;
        }
        Some((join, layers))
    }
}

impl Shader {
    /// Run after all movement and folding, while the coordinate join is intact.
    pub(in crate::emit) fn fix_road_normals(&mut self) {
        if emit::by_hash::current_hash() == ROAD_MATERIAL && emit::lower::host_max_wave_is_32() {
            self.rewrite_road_normals();
        }
    }

    fn rewrite_road_normals(&mut self) -> bool {
        let Some((join, layers)) = self.m.road_layers() else {
            return false;
        };
        let float = self.t.f32;
        let uv = layers[0]
            .coords
            .map(|v| self.m.cast(join, Cast::Bitcast, v, float));
        let gradients = [85, 86]
            .map(|op| uv.map(|x| self.op(join, "unary.f32", Attr::ReadNone, float, op, &[x])));
        let undef = self.m.undef(float);
        for Layer {
            block,
            at,
            condition,
            ..
        } in layers
        {
            let tail = self.m.blocks[block].body.split_off(at);
            let id = tail[0] as usize;
            let axes = gradients.map(|[u, v, s, t]| {
                [
                    self.m.select(block, condition, u, s),
                    self.m.select(block, condition, v, t),
                    undef,
                ]
            });
            let Op::Call(_, args) = &self.m.insts[id].op else {
                unreachable!("matched sample")
            };
            let mut args = args[1..].to_vec();
            args.splice(9..9, axes.into_iter().flatten());
            self.op(
                block,
                "sampleGrad.f32",
                Attr::ReadOnly,
                self.t.res_ret,
                63,
                &args,
            );
            // Keep the original result id and all its extracts.
            self.m.blocks[block].body.pop();
            self.m.insts[id] = self.m.insts.pop().expect("just emitted sampleGrad");
            self.m.blocks[block].body.extend(tail);
        }
        self.m.drop_unused_functions();
        true
    }
}
#[cfg(test)]
mod road_tests {
    use super::*;
    use crate::emit::{self, by_hash, container::SigElement, shader::Shader, validator::Validator};

    const SAMPLE: &str = "dx.op.sample.f32";
    const GRAD: &str = "dx.op.sampleGrad.f32";

    /// How a program differs from the road material.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Shape {
        Road,
        /// One layer reads three channels, so it is no normal.
        ThreeChannels,
        /// One layer selects its two coordinates by different conditions.
        MixedSelect,
        /// One layer swaps the two coordinates.
        SwappedPair,
        /// One layer reads at a pair that does not join with the others.
        OtherJoin,
        /// One layer is read in the join itself, not below it.
        InJoin,
        Layers(usize),
    }

    struct Road {
        s: Shader,
        join: usize,
        uv: [V; 4],
        /// Block, read and the condition of its coordinates.
        sites: Vec<(usize, V, V)>,
    }

    fn element(name: &str, kind: u8, interp: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }
    }

    /// Two coordinate pairs that join below a branch, then layers that are
    /// each read in a branch of their own, as the road material does.
    fn road(shape: Shape) -> Road {
        let mut s = Shader::new(true);
        let f32t = s.t.f32;
        s.inputs.push(element("TEXCOORD", 0, 2));
        s.outputs.push(element("SV_Target", 16, 0));
        s.samplers = 1;
        let entry = s.entry;
        let (zero, undef_i, undef) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.undef(f32t));
        let input = [0, 1, 2, 3].map(|c| {
            let col = s.m.i8(c);
            let id = s.m.i32(0);
            s.op(
                entry,
                "loadInput.f32",
                Attr::ReadNone,
                f32t,
                4,
                &[id, zero, col, undef_i],
            )
        });
        let image = s.heap_handle(entry, zero, false, false, (2, 0x409));
        let sampler = s.sampler_handle(entry, 0);
        let level = s.m.f32(0);
        let k = |s: &mut Shader, x: f32| s.m.f32(x.to_bits());

        // The parallax: a read in each arm keeps it a branch.
        let (left, right, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let half = k(&mut s, 0.5);
        let steep = s.m.cmp(entry, pred::OGT, input[2], half);
        s.m.terminate(entry, Term::CondBr(steep, left, right));
        let arms = [left, right].map(|b| {
            let r = s.op(
                b,
                "sampleLevel.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                62,
                &[
                    image, sampler, input[0], input[1], undef, undef, zero, zero, undef_i, level,
                ],
            );
            let height = s.m.extract(b, r, u32::from(b == right));
            let uv = [0, 1, 2, 3].map(|n| {
                let by = k(&mut s, 0.25 * (n + 1) as f32);
                let by = s.m.bin(b, Bin::Mul, height, by);
                let value = s.m.bin(b, Bin::Add, input[n % 2], by);
                s.m.cast(b, Cast::Bitcast, value, s.t.i32)
            });
            s.m.terminate(b, Term::Br(join));
            uv
        });
        let uv = [0, 1, 2, 3].map(|n| {
            let phi = s.m.phi(join, s.t.i32);
            s.m.set_phi(phi, vec![(arms[0][n], left), (arms[1][n], right)]);
            phi
        });
        // A value after the phis, so that the gradients are seen to follow.
        let mut sum = [s.m.bin(join, Bin::Mul, input[0], input[3]); 2];

        let layers = if let Shape::Layers(n) = shape { n } else { 4 };
        let (mut at, mut pair, mut sites) = (join, uv, Vec::new());
        if shape != Shape::InJoin {
            at = s.m.new_block();
            s.m.terminate(join, Term::Br(at));
        }
        for n in 0..layers {
            let odd = n + 1 == layers;
            if odd && shape == Shape::OtherJoin {
                let (arm, next) = (s.m.new_block(), s.m.new_block());
                let one = k(&mut s, 0.125);
                let c = s.m.cmp(at, pred::OGT, sum[0], one);
                s.m.terminate(at, Term::CondBr(c, arm, next));
                let r = s.op(
                    arm,
                    "sampleLevel.f32",
                    Attr::ReadOnly,
                    s.t.res_ret,
                    62,
                    &[
                        image, sampler, input[0], input[1], undef, undef, zero, zero, undef_i,
                        level,
                    ],
                );
                let moved = s.m.extract(arm, r, 2);
                let moved = s.m.cast(arm, Cast::Bitcast, moved, s.t.i32);
                s.m.terminate(arm, Term::Br(next));
                pair = uv.map(|x| {
                    let phi = s.m.phi(next, s.t.i32);
                    s.m.set_phi(phi, vec![(x, at), (moved, arm)]);
                    phi
                });
                at = next;
            }
            let in_join = n == 0 && shape == Shape::InJoin;
            let (layer, next) = if in_join {
                (at, at)
            } else {
                (s.m.new_block(), s.m.new_block())
            };
            let edge = k(&mut s, 0.1 * (n + 1) as f32);
            if !in_join {
                let weight = s.m.cmp(at, pred::OGT, input[3], edge);
                s.m.terminate(at, Term::CondBr(weight, layer, next));
            }
            let cond = s.m.cmp(layer, pred::OLT, input[2], edge);
            let other = if odd && shape == Shape::MixedSelect {
                s.m.cmp(layer, pred::OLT, input[3], edge)
            } else {
                cond
            };
            let [u, v, s1, t] = pair;
            let mut xy = [
                s.m.select(layer, cond, u, s1),
                s.m.select(layer, other, v, t),
            ]
            .map(|x| s.m.cast(layer, Cast::Bitcast, x, f32t));
            if odd && shape == Shape::SwappedPair {
                xy.swap(0, 1);
            }
            let clamp = k(&mut s, n as f32);
            let shift = s.m.i32(n as u32);
            let image = s.heap_handle(layer, shift, false, false, (2, 0x409));
            let read = s.op(
                layer,
                "sample.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                60,
                &[
                    image, sampler, xy[0], xy[1], undef, undef, shift, zero, undef_i, clamp,
                ],
            );
            let mut xy = [0, 1].map(|c| s.m.extract(layer, read, c));
            if odd && shape == Shape::ThreeChannels {
                let z = s.m.extract(layer, read, 2);
                xy[1] = s.m.bin(layer, Bin::Mul, xy[1], z);
            }
            sites.push((layer, read, cond));
            let added = [0, 1].map(|c| s.m.bin(layer, Bin::Add, sum[c], xy[c]));
            if in_join {
                sum = added;
                continue;
            }
            s.m.terminate(layer, Term::Br(next));
            sum = [0, 1].map(|c| {
                let phi = s.m.phi(next, f32t);
                s.m.set_phi(phi, vec![(sum[c], at), (added[c], layer)]);
                phi
            });
            at = next;
        }
        for c in 0..4u8 {
            let (id, col) = (s.m.i32(0), s.m.i8(c));
            let x = sum[usize::from(c % 2)];
            s.op(
                at,
                "storeOutput.f32",
                Attr::NoUnwind,
                s.t.void,
                5,
                &[id, zero, col, x],
            );
        }
        s.m.terminate(at, Term::Ret);
        Road { s, join, uv, sites }
    }

    impl Module {
        fn call_args(&self, v: V, name: &str) -> Option<&[V]> {
            match self.road_op(v)? {
                Op::Call(f, args) if self.funcs[*f as usize].name == name => Some(args),
                _ => None,
            }
        }
    }

    fn count(m: &Module, name: &str) -> usize {
        let calls = |b: &crate::emit::bitcode::Block| {
            b.body
                .iter()
                .filter(|&&i| m.call_args(V::Inst(i), name).is_some())
                .count()
        };
        m.blocks.iter().map(calls).sum()
    }

    fn validate(mut dxil: Vec<u8>, what: &str) {
        if let Some(path) = Validator::default_path() {
            let mut v = Validator::load(Some(&path)).unwrap();
            v.validate(&mut dxil)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
        }
    }

    /// The gradient values of `x`: x and y, made at the end of `join`.
    fn gradients_of(m: &Module, join: usize, x: V) -> [V; 2] {
        [85, 86].map(|fine| {
            let of_x = |&v: &V| {
                m.call_args(v, "dx.op.unary.f32").is_some_and(|a| {
                    a.len() == 2
                        && m.int_value(a[0]) == Some(fine)
                        && matches!(m.road_op(a[1]), Some(Op::Cast(Cast::Bitcast, y)) if *y == x)
                })
            };
            let made: Vec<V> = m.blocks[join]
                .body
                .iter()
                .map(|&i| V::Inst(i))
                .filter(of_x)
                .collect();
            assert_eq!(made.len(), 1, "opcode {fine}");
            made[0]
        })
    }

    #[test]
    fn road_reads_take_the_gradients_of_the_pair_they_select() {
        let Road {
            mut s,
            join,
            uv,
            sites,
        } = road(Shape::Road);
        let before: Vec<Vec<V>> = sites
            .iter()
            .map(|&(_, read, _)| s.m.call_args(read, SAMPLE).unwrap().to_vec())
            .collect();
        let phis = s.m.blocks[join].phis.clone();
        let body = s.m.blocks[join].body.clone();
        let reads_below = count(&s.m, "dx.op.sampleLevel.f32");
        assert!(s.rewrite_road_normals());

        let m = &s.m;
        // Eight derivatives at the end of the join, and nothing else moved.
        assert_eq!(m.blocks[join].phis, phis);
        assert_eq!(m.blocks[join].body[..body.len()], body);
        assert_eq!(m.blocks[join].body.len(), body.len() + 12);
        assert!(matches!(m.term(join), Some(Term::Br(_))));
        assert_eq!(count(m, "dx.op.unary.f32"), 8);
        let [du, dv, ds, dt] = uv.map(|x| gradients_of(m, join, x));

        assert_eq!((count(m, SAMPLE), count(m, GRAD)), (0, 4));
        assert_eq!(count(m, "dx.op.sampleLevel.f32"), reads_below);
        for (&(block, read, cond), old) in sites.iter().zip(&before) {
            let V::Inst(id) = read else { unreachable!() };
            let at = m.blocks[block]
                .body
                .iter()
                .position(|&i| i == id)
                .expect("read in its branch");
            let args = m.call_args(read, GRAD).unwrap();
            assert_eq!((old.len(), args.len()), (11, 17));
            assert_eq!(m.int_value(args[0]), Some(63));
            // Views, coordinates, offsets and the level clamp are as they were.
            assert_eq!(args[1..10], old[1..10]);
            assert_eq!(args[16], old[10]);
            for axis in 0..2 {
                let g = &args[10 + 3 * axis..13 + 3 * axis];
                for (x, yes, no) in [(g[0], du, ds), (g[1], dv, dt)] {
                    let V::Inst(i) = x else { panic!("a select") };
                    assert!(m.blocks[block].body[..at].contains(&i));
                    let Op::Select(c, a, b) = m.insts[i as usize].op else {
                        panic!("a select")
                    };
                    assert_eq!((c, a, b), (cond, yes[axis], no[axis]));
                }
                assert!(m.is_undef(g[2]));
            }
        }
        for (name, attr, params) in [
            ("dx.op.unary.f32", Attr::ReadNone, 2),
            (GRAD, Attr::ReadOnly, 17),
        ] {
            let f = &m.funcs[m.func_ids[name] as usize];
            assert_eq!(f.attr, Some(attr));
            let TypeDef::Func(_, p) = &m.types[f.ty.0 as usize] else {
                panic!()
            };
            assert_eq!(p.len(), params);
        }
        // Nothing calls it any more, and the validator refuses that.
        assert!(!m.func_ids.contains_key(SAMPLE));
        // A second look finds nothing left to do.
        assert!(!s.rewrite_road_normals());
        validate(s.finish(), "rewritten");
    }

    #[test]
    fn other_shapes_keep_every_read_and_byte() {
        for shape in [
            Shape::ThreeChannels,
            Shape::MixedSelect,
            Shape::SwappedPair,
            Shape::OtherJoin,
            Shape::InJoin,
            Shape::Layers(3),
            Shape::Layers(5),
        ] {
            let Road { mut s, sites, .. } = road(shape);
            let before = s.m.write();
            assert!(!s.rewrite_road_normals(), "{shape:?}");
            assert_eq!(s.m.write(), before, "{shape:?}");
            assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), (sites.len(), 0));
            // The fixture itself is a valid program.
            validate(s.finish(), &format!("{shape:?}"));
        }
    }

    #[test]
    fn a_read_the_join_does_not_dominate_is_refused() {
        let Road {
            mut s, join, sites, ..
        } = road(Shape::Road);
        let Some(Term::Br(guard)) = s.m.term(join) else {
            panic!("expected a separate first layer guard")
        };
        assert!(s.m.road_layers().is_some());
        // Bypass the coordinate join, keeping the guard and all four
        // diamonds intact. The phi values now fail to dominate their uses.
        let entry = s.entry;
        let Some(Term::CondBr(steep, left, right)) = s.m.term(entry) else {
            panic!("expected the parallax branch")
        };
        let bypass = s.m.new_block();
        s.m.terminate(entry, Term::CondBr(steep, left, bypass));
        s.m.terminate(bypass, Term::CondBr(steep, right, guard));
        let tree = s.m.dominator_tree();
        assert_eq!(tree.preds[sites[0].0], [guard]);
        assert!(!dominates(&tree.idom, join, guard));
        let before = s.m.write();
        assert!(!s.rewrite_road_normals());
        assert_eq!(s.m.write(), before);
        assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), (4, 0));
    }

    #[test]
    fn only_the_road_on_wave32_changes() {
        let finish = |hash, wave32| {
            let _hash = by_hash::enter_hash(hash);
            let wave = &emit::lower::TEST_HOST_WAVE32;
            let old = wave.replace(Some(wave32));
            let bytes = road(Shape::Road).s.finish();
            wave.set(old);
            bytes
        };
        let plain = finish(0, true);
        assert_eq!(finish(ROAD_MATERIAL ^ 1, true), plain);
        assert_eq!(finish(ROAD_MATERIAL, false), finish(0, false));
        assert!(finish(ROAD_MATERIAL, true) != plain);
    }

    #[test]
    #[ignore = "requires LARP_ROAD_CONTAINER and a DXIL validator"]
    fn road_container_translates_and_validates() {
        let path =
            std::env::var_os("LARP_ROAD_CONTAINER").expect("path to the road pixel container");
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(
            by_hash::hash(&crate::Container::parse(&bytes).unwrap()),
            ROAD_MATERIAL
        );
        // Only the container checksum differs. Translation ignores it, but
        // the program hash changes, giving a control with identical code.
        let mut other = bytes.clone();
        other[4] ^= 1;
        let mut validator = Validator::load(Validator::default_path().as_deref()).unwrap();
        for wave32 in [true, false] {
            let wave = &emit::lower::TEST_HOST_WAVE32;
            let old = wave.replace(Some(wave32));
            for translate in [emit::translate, emit::translate_quad_masked] {
                let [road, control] = [&bytes, &other].map(|input| {
                    let mut dxil = translate(input).unwrap().dxil;
                    validator.validate(&mut dxil).unwrap();
                    dxil
                });
                assert_eq!(road != control, wave32);
            }
            wave.set(old);
        }
    }
}
