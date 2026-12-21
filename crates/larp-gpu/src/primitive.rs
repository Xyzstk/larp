//! Console primitive types the host lacks. A rectangle list gives three
//! corners per rectangle, the second the one between the other two, and
//! the hardware adds the fourth at `v0 + v2 - v1` (the title's
//! full-screen rectangles come as top left, bottom left, bottom right); on
//! the host each rectangle becomes two triangles, with the fourth vertex
//! made from the other three on the CPU.
//!
//! shortcut: the fourth vertex is computed from vertex inputs, not from
//! vertex shader outputs as the hardware does; that is the same for vertex
//! shaders linear in their inputs (blits, 2D quads). Inputs in formats
//! [`components`] does not know keep the first vertex's value, and so do
//! components past the end of the vertex (an element that reaches into the
//! next one, which the layout allows).
//!
//! A pipeline the title makes for rectangles completes them on the GPU
//! instead, in a geometry stage (`larp_shader::emit::rect_list_gs`):
//! from the vertex shader's outputs, whichever vertex the corner is, for
//! direct, indexed and indirect draws alike. This expansion is what is
//! left for a pipeline that could not get that stage.

/// Expands `rects` rectangles of `stride`-byte vertices from `src` into six
/// vertices each in `dst`: `(v0, v1, v2)` and `(v0, v2, v3)`, so both
/// triangles turn the same way. `elements` are (byte offset, format).
pub(crate) fn expand_rects(src: &[u8], dst: &mut [u8], stride: usize, elements: &[(u32, u32)]) {
    for (rect, out) in src
        .chunks_exact(3 * stride)
        .zip(dst.chunks_exact_mut(6 * stride))
    {
        let v = |i: usize| &rect[i * stride..(i + 1) * stride];
        // Keep the first triangle in one contiguous copy, then add the two
        // repeated corners. The last vertex starts as v0 so unsupported and
        // out-of-stride components retain the title's first value.
        out[..3 * stride].copy_from_slice(rect);
        out[3 * stride..4 * stride].copy_from_slice(v(0));
        out[4 * stride..5 * stride].copy_from_slice(v(2));
        let fourth = &mut out[5 * stride..6 * stride];
        fourth.copy_from_slice(v(0));
        for &(offset, format) in elements {
            let at = offset as usize;
            let Some((n, kind)) = components(format) else {
                continue;
            };
            // Only the components inside the vertex: the rest belong to the
            // next one. Dispatch once per element, not once per component.
            let count = n.min(stride.saturating_sub(at) / kind.bytes());
            if count == 0 {
                continue;
            }
            kind.expand(
                &v(0)[at..],
                &v(1)[at..],
                &v(2)[at..],
                &mut fourth[at..],
                count,
            );
        }
    }
}
#[derive(Clone, Copy)]
enum Kind {
    F32,
    F16,
    Unorm8,
    Unorm16,
}

/// Component count and kind of the vertex formats rectangles use.
fn components(format: u32) -> Option<(usize, Kind)> {
    Some(match format {
        2 => (4, Kind::F32),
        6 => (3, Kind::F32),
        16 => (2, Kind::F32),
        41 => (1, Kind::F32),
        10 => (4, Kind::F16),
        34 => (2, Kind::F16),
        54 => (1, Kind::F16),
        11 => (4, Kind::Unorm16),
        35 => (2, Kind::Unorm16),
        28 | 29 | 87 | 91 => (4, Kind::Unorm8),
        _ => return None,
    })
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::F32 => 4,
            Kind::F16 | Kind::Unorm16 => 2,
            Kind::Unorm8 => 1,
        }
    }

    #[inline]
    fn expand(self, first: &[u8], second: &[u8], third: &[u8], fourth: &mut [u8], count: usize) {
        match self {
            Kind::F32 => {
                for c in 0..count {
                    let at = c * 4;
                    let read = |vertex: &[u8]| {
                        f32::from_le_bytes([
                            vertex[at],
                            vertex[at + 1],
                            vertex[at + 2],
                            vertex[at + 3],
                        ])
                    };
                    let value = read(first) + read(third) - read(second);
                    fourth[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            Kind::F16 => {
                for c in 0..count {
                    let at = c * 2;
                    let read = |vertex: &[u8]| {
                        half_to_f32(u16::from_le_bytes([vertex[at], vertex[at + 1]]))
                    };
                    let value = read(first) + read(third) - read(second);
                    fourth[at..at + 2].copy_from_slice(&f32_to_half(value).to_le_bytes());
                }
            }
            Kind::Unorm16 => {
                for c in 0..count {
                    let at = c * 2;
                    let read = |vertex: &[u8]| {
                        f32::from(u16::from_le_bytes([vertex[at], vertex[at + 1]])) / 65535.0
                    };
                    let value = read(first) + read(third) - read(second);
                    let value = (value.clamp(0.0, 1.0) * 65535.0).round() as u16;
                    fourth[at..at + 2].copy_from_slice(&value.to_le_bytes());
                }
            }
            Kind::Unorm8 => {
                for c in 0..count {
                    let read = |vertex: &[u8]| f32::from(vertex[c]) / 255.0;
                    let value = read(first) + read(third) - read(second);
                    fourth[c] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x3ff);
    let bits = match (exp, man) {
        (0, 0) => sign,
        // Subnormal: scale the mantissa.
        (0, m) => {
            let v = m as f32 * 2f32.powi(-24);
            return if sign != 0 { -v } else { v };
        }
        (31, m) => sign | 0x7f80_0000 | m << 13,
        (e, m) => sign | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bits)
}

fn f32_to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let man = bits & 0x7f_ffff;
    if (bits >> 23) & 0xff == 0xff && man != 0 {
        return sign | 0x7e00; // NaN stays NaN (quiet)
    }
    if exp >= 31 {
        return sign | 0x7c00; // too large: infinity
    }
    if exp <= 0 {
        if exp < -10 {
            return sign; // below half the smallest subnormal: zero
        }
        // Half subnormals are `m * 2^-24`. An f32 in this range is still
        // normal (exponent field >= 1), so its significand has the implicit
        // leading 1; shift it into the half mantissa, rounding to even.
        let sig = (1u32 << 23) | man;
        let shift = (14 - exp) as u32;
        let halfway = 1u32 << (shift - 1);
        let q = sig >> shift;
        let r = sig & ((1u32 << shift) - 1);
        let m = q + u32::from(r > halfway || (r == halfway && (q & 1) != 0));
        return sign | m as u16;
    }
    // Rounded to nearest, ties to even, as the GPU converts: a carry out of
    // the mantissa is added into the exponent (`2 - 2^-12` is 2.0); at most
    // it reaches infinity, 0x7c00.
    let half = (exp as u32) << 10;
    let (q, r) = (man >> 13, man & 0x1fff);
    let up = u32::from(r > 0x1000 || (r == 0x1000 && q & 1 != 0));
    sign | (half + q + up) as u16
}

#[cfg(test)]
mod tests {
    use super::{f32_to_half, half_to_f32};

    #[test]
    fn halves_round_to_nearest_even() {
        // Exactly between two halves: to the even one.
        assert_eq!(f32_to_half(1.0 + 2f32.powi(-11)), 0x3c00);
        assert_eq!(f32_to_half(1.0 + 3.0 * 2f32.powi(-11)), 0x3c02);
        // Past halfway: up.
        assert_eq!(f32_to_half(1.0 + 2f32.powi(-11) + 2f32.powi(-20)), 0x3c01);
        // Up into the next exponent, and to infinity.
        assert_eq!(f32_to_half(2.0 - 2f32.powi(-12)), 0x4000);
        assert_eq!(f32_to_half(65520.0), 0x7c00);
        assert_eq!(f32_to_half(65504.0), 0x7bff);
        assert_eq!(f32_to_half(-1.5), 0xbe00);
    }

    #[test]
    fn a_nan_stays_a_nan() {
        assert!(half_to_f32(f32_to_half(f32::NAN)).is_nan());
        assert_eq!(f32_to_half(f32::INFINITY), 0x7c00);
        assert_eq!(f32_to_half(f32::NEG_INFINITY), 0xfc00);
    }

    #[test]
    fn rectangle_expansion_preserves_vertices_and_converts_supported_formats() {
        const STRIDE: usize = 56;

        fn put_f32s(dst: &mut [u8], at: usize, values: &[f32]) {
            for (i, value) in values.iter().enumerate() {
                dst[at + i * 4..at + (i + 1) * 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        fn put_f16s(dst: &mut [u8], at: usize, values: &[f32]) {
            for (i, value) in values.iter().enumerate() {
                dst[at + i * 2..at + (i + 1) * 2]
                    .copy_from_slice(&super::f32_to_half(*value).to_le_bytes());
            }
        }
        fn put_u16s(dst: &mut [u8], at: usize, values: &[u16]) {
            for (i, value) in values.iter().enumerate() {
                dst[at + i * 2..at + (i + 1) * 2].copy_from_slice(&value.to_le_bytes());
            }
        }
        fn put_u8s(dst: &mut [u8], at: usize, values: &[u8]) {
            dst[at..at + values.len()].copy_from_slice(values);
        }

        let mut src = vec![0xa5; 3 * STRIDE];
        // Non-arithmetic values ensure the test detects a missing interpolation.
        let f32s = [
            [1.0_f32, 2.0, 3.0, 4.0],
            [5.0_f32, 6.0, 7.0, 8.0],
            [13.0_f32, 10.0, 19.0, 12.0],
        ];
        let f16s = f32s;
        let unorm16s = [
            [10_000_u16, 20_000, 30_000, 40_000],
            [20_000_u16, 30_000, 40_000, 50_000],
            [50_000_u16, 25_000, 60_000, 55_000],
        ];
        let unorm8s = [
            [10_u8, 20, 30, 40],
            [20_u8, 30, 40, 50],
            [50_u8, 25, 60, 55],
        ];
        let f32x2 = [[1.0_f32, 2.0], [5.0_f32, 6.0], [13.0_f32, 10.0]];
        let partial = [1.0_f32, 5.0, 13.0];
        let unknown = [
            [0x11_u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88],
            [0x99_u8, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x10],
            [0x21_u8, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98],
        ];

        for vertex in 0..3 {
            let at = vertex * STRIDE;
            put_f32s(&mut src[at..], 0, &f32s[vertex]);
            put_f16s(&mut src[at..], 16, &f16s[vertex]);
            put_u16s(&mut src[at..], 24, &unorm16s[vertex]);
            put_u8s(&mut src[at..], 32, &unorm8s[vertex]);
            put_f32s(&mut src[at..], 36, &f32x2[vertex]);
            put_f32s(&mut src[at..], 52, &[partial[vertex]]);
            put_u8s(&mut src[at..], 44, &unknown[vertex]);
        }

        let elements = [
            (0, 2),         // F32x4.
            (16, 10),       // F16x4.
            (24, 11),       // UNORM16x4.
            (32, 28),       // UNORM8x4.
            (36, 16),       // F32x2.
            (52, 2),        // Only one F32 component fits at this offset.
            (44, u32::MAX), // Unknown format preserves v0's sentinel bytes.
            (60, 2),        // A wholly out-of-stride element is ignored.
        ];
        let mut dst = vec![0; 6 * STRIDE];
        super::expand_rects(&src, &mut dst, STRIDE, &elements);

        assert_eq!(&dst[..3 * STRIDE], &src[..3 * STRIDE]);
        assert_eq!(&dst[3 * STRIDE..4 * STRIDE], &src[..STRIDE]);
        assert_eq!(&dst[4 * STRIDE..5 * STRIDE], &src[2 * STRIDE..3 * STRIDE]);

        let fourth = &dst[5 * STRIDE..];
        let read_f32 = |at: usize| {
            f32::from_le_bytes([fourth[at], fourth[at + 1], fourth[at + 2], fourth[at + 3]])
        };
        assert_eq!(
            [read_f32(0), read_f32(4), read_f32(8), read_f32(12)],
            [9.0, 6.0, 15.0, 8.0]
        );
        let halfs = std::array::from_fn::<_, 4, _>(|c| {
            super::half_to_f32(u16::from_le_bytes([fourth[16 + c * 2], fourth[17 + c * 2]]))
        });
        assert_eq!(halfs, [9.0, 6.0, 15.0, 8.0]);
        let unorm16 = std::array::from_fn::<_, 4, _>(|c| {
            u16::from_le_bytes([fourth[24 + c * 2], fourth[25 + c * 2]])
        });
        assert_eq!(unorm16, [40_000, 15_000, 50_000, 45_000]);
        assert_eq!(&fourth[32..36], &[40, 15, 50, 45]);
        assert_eq!([read_f32(36), read_f32(40), read_f32(52)], [9.0, 6.0, 9.0]);
        assert_eq!(&fourth[44..52], &src[44..52]);
    }
}
