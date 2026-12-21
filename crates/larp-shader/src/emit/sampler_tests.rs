//! Immediate sampler decoding (`emit/sampler.rs`) from synthetic sampler
//! words. Expected values follow the public RDNA sampler layout: word 2
//! holds the LOD bias in bits 0-13 (signed, 8 fraction bits) and the
//! secondary LOD bias in bits 14-19 (signed, 4 fraction bits), and D3D12
//! takes one bias in [-16, 15.99] (`D3D12_MIP_LOD_BIAS_MIN` / `_MAX`).

use super::StaticSampler;

/// Word 2 with `primary` and `secondary` as raw two's-complement fields and
/// no filter bits.
fn word2(primary: u32, secondary: u32) -> u32 {
    (primary & 0x3fff) | (secondary & 0x3f) << 14
}

fn bias(primary: u32, secondary: u32) -> f32 {
    StaticSampler::from_words([0, 0, word2(primary, secondary), 0]).mip_lod_bias
}

/// The raw field for `value` with `fraction` fraction bits in `width` bits.
fn fixed(value: f32, fraction: u32, width: u32) -> u32 {
    ((value * (1 << fraction) as f32) as i32 as u32) & ((1 << width) - 1)
}

#[test]
fn the_secondary_bias_alone_biases_the_lod() {
    // s1.4: -32/16, 31/16, -16/16, 8/16.
    assert_eq!(bias(0, 0x20), -2.0);
    assert_eq!(bias(0, 0x1f), 1.9375);
    assert_eq!(bias(0, 0x30), -1.0);
    assert_eq!(bias(0, 0x08), 0.5);
    assert_eq!(bias(0, fixed(-0.0625, 4, 6)), -0.0625);
}

#[test]
fn both_biases_add() {
    // 0.75 (s5.8 192) + -1.0 (s1.4 -16).
    assert_eq!(bias(fixed(0.75, 8, 14), fixed(-1.0, 4, 6)), -0.25);
    // -1.5 + 0.5.
    assert_eq!(bias(fixed(-1.5, 8, 14), fixed(0.5, 4, 6)), -1.0);
    // The primary alone keeps its meaning.
    assert_eq!(bias(fixed(-1.5, 8, 14), 0), -1.5);
    assert_eq!(bias(fixed(-0.5, 8, 14), 0), -0.5);
    assert_eq!(bias(0, 0).to_bits(), 0, "no bias is +0.0");
}

#[test]
fn the_sum_clamps_to_the_host_range() {
    // -16 + -2 below D3D12's least bias.
    assert_eq!(bias(fixed(-16.0, 8, 14), 0x20), -16.0);
    // 15.5 + 1.9375 above its greatest.
    assert_eq!(bias(fixed(15.5, 8, 14), 0x1f), 15.99);
    // The primary field alone reaches [-32, 32): it clamps too.
    assert_eq!(bias(0x1fff, 0), 15.99);
    assert_eq!(bias(0x2000, 0), -16.0);
    // Inside the range nothing moves: 15.5 + 0.4375.
    assert_eq!(bias(fixed(15.5, 8, 14), 0x07), 15.9375);
}

#[test]
fn the_secondary_bits_leave_every_other_field() {
    // Address x clamp, y wrap (0), z border; anisotropy log2 3; comparison
    // function 3; LODs 1.0 to 8.0; bilinear magnification and
    // minification, linear mips; opaque white border.
    let w0 = 2 | 6 << 6 | 3 << 9 | 3 << 12;
    let w1 = 256 | 2048 << 12;
    let w2 = 1 << 20 | 1 << 22 | 2 << 26;
    let w3 = 2 << 30;
    let plain = StaticSampler::from_words([w0, w1, w2, w3]);
    assert_eq!(
        plain,
        StaticSampler {
            filter: 0x15,
            address: [3, 1, 4],
            mip_lod_bias: 0.0,
            max_anisotropy: 8,
            comparison: 4,
            border: 2,
            min_lod: 1.0,
            max_lod: 8.0,
        }
    );
    for secondary in [0x01, 0x1f, 0x20, 0x3f] {
        let biased = StaticSampler::from_words([w0, w1, w2 | secondary << 14, w3]);
        assert_ne!(biased.mip_lod_bias, 0.0, "secondary {secondary:#x} biases");
        assert_eq!(
            StaticSampler {
                mip_lod_bias: 0.0,
                ..biased
            },
            plain,
            "secondary {secondary:#x} moved another field"
        );
    }
    // All ones: -1/16.
    let all = StaticSampler::from_words([w0, w1, w2 | 0x3f << 14, w3]);
    assert_eq!(all.mip_lod_bias, -0.0625);
}
