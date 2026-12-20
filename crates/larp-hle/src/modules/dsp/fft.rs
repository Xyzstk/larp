//! Safe 2048-point real-to-complex and complex-to-real transforms built on a
//! 1024-point radix-2 decimation-in-time complex FFT over split SoA arrays.
#![forbid(unsafe_code)]

use std::sync::OnceLock;

pub(super) const FFT_SIZE: usize = 2048;
pub(super) const HALF_BINS: usize = FFT_SIZE / 2;
pub(super) const CFFT_SIZE: usize = FFT_SIZE / 2;
pub(super) const CFFT_HALF: usize = CFFT_SIZE / 2;
pub(super) const CFFT_LOG2: u32 = CFFT_SIZE.trailing_zeros();
pub(super) const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

const _: () = assert!(FFT_SIZE.is_power_of_two() && CFFT_SIZE >= 8);
const _: () = assert!(HALF_BINS == CFFT_SIZE);
const _: () = assert!(super::BLOCK_SIZE == CFFT_SIZE);

/// SoA spectrum of `HALF_BINS` complex frequency bins (`0..HALF_BINS`),
/// also used as the 1024-point complex FFT working buffer (`CFFT_SIZE == HALF_BINS`).
#[repr(C, align(32))]
#[derive(Clone)]
pub(super) struct Spectrum {
    pub(super) re: [f32; HALF_BINS],
    pub(super) im: [f32; HALF_BINS],
}

impl Spectrum {
    pub(super) const ZERO: Self = Self {
        re: [0.0; HALF_BINS],
        im: [0.0; HALF_BINS],
    };
}

pub(super) struct FftPlan {
    bit_rev_9: [u16; CFFT_HALF],
    /// Entries `half..2 * half` hold `W_{2 * half}^k` for `stage in 2..CFFT_LOG2`.
    fwd_twiddles: Spectrum,
    inv_twiddles: Spectrum,
    /// Unpack/pack twiddle `T_k = -i * W_{FFT_SIZE}^k` for `k in 0..CFFT_HALF`.
    r2c_re: [f32; CFFT_HALF],
    r2c_im: [f32; CFFT_HALF],
}

static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

pub(super) fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev_9 = [0u16; CFFT_HALF];
        let shift9 = u16::BITS - (CFFT_LOG2 - 1);
        for (q, slot) in bit_rev_9.iter_mut().enumerate() {
            *slot = (q as u16).reverse_bits() >> shift9;
        }

        let mut fwd_twiddles = Spectrum::ZERO;
        let mut inv_twiddles = Spectrum::ZERO;
        for stage in 2..CFFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in 0..half {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                fwd_twiddles.re[half + k] = c;
                fwd_twiddles.im[half + k] = -s;
                inv_twiddles.re[half + k] = c;
                inv_twiddles.im[half + k] = s;
            }
        }

        let mut r2c_re = [0.0f32; CFFT_HALF];
        let mut r2c_im = [0.0f32; CFFT_HALF];
        for k in 0..CFFT_HALF {
            let angle = std::f64::consts::PI * (k as f64) / (CFFT_SIZE as f64);
            let (sin, cos) = angle.sin_cos();
            r2c_re[k] = (-sin) as f32;
            r2c_im[k] = (-cos) as f32;
        }

        FftPlan {
            bit_rev_9,
            fwd_twiddles,
            inv_twiddles,
            r2c_re,
            r2c_im,
        }
    })
}

/// Packs `BLOCK_SIZE` real samples (followed by `BLOCK_SIZE` implicit zeros)
/// into the 1024-point complex FFT's bit-reversed order. Stage 0 is folded by
/// duplicating each nonzero sample; stage 1 is applied while writing each
/// four-element group, avoiding a separate read/write pass over the spectrum.
#[inline]
pub(super) fn pack_zero_padded_input(
    input: &[f32; super::BLOCK_SIZE],
    dst: &mut Spectrum,
    plan: &FftPlan,
) {
    for q in (0..CFFT_HALF).step_by(2) {
        let j0 = plan.bit_rev_9[q] as usize;
        let j1 = plan.bit_rev_9[q + 1] as usize;
        let (a_re, a_im) = (input[2 * j0], input[2 * j0 + 1]);
        let (b_re, b_im) = (input[2 * j1], input[2 * j1 + 1]);
        let base = 2 * q;

        let sum_re = a_re + b_re;
        let sum_im = a_im + b_im;
        let diff_re = a_re - b_re;
        let diff_im = a_im - b_im;

        // The second butterfly uses the forward -i twiddle.
        let cross_sum_re = a_re + b_im;
        let cross_sum_im = a_im - b_re;
        let cross_diff_re = a_re - b_im;
        let cross_diff_im = a_im + b_re;

        dst.re[base] = sum_re;
        dst.re[base + 1] = cross_sum_re;
        dst.re[base + 2] = diff_re;
        dst.re[base + 3] = cross_diff_re;
        dst.im[base] = sum_im;
        dst.im[base + 1] = cross_sum_im;
        dst.im[base + 2] = diff_im;
        dst.im[base + 3] = cross_diff_im;
    }
}

#[cfg(test)]
fn bit_reverse_swap(buf: &mut Spectrum) {
    for i in 0..CFFT_SIZE {
        let j = i.reverse_bits() >> (usize::BITS - CFFT_LOG2);
        if i < j {
            buf.re.swap(i, j);
            buf.im.swap(i, j);
        }
    }
}

#[inline(always)]
fn butterfly_block(
    ur: &mut [f32],
    ui: &mut [f32],
    vr: &mut [f32],
    vi: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    let len = ur
        .len()
        .min(ui.len())
        .min(vr.len())
        .min(vi.len())
        .min(wr.len())
        .min(wi.len());
    let ur = &mut ur[..len];
    let ui = &mut ui[..len];
    let vr = &mut vr[..len];
    let vi = &mut vi[..len];
    let wr = &wr[..len];
    let wi = &wi[..len];
    for k in 0..len {
        let (ar, ai) = (ur[k], ui[k]);
        let (br, bi) = (vr[k], vi[k]);
        let (cr, ci) = (wr[k], wi[k]);
        let tr = br * cr - bi * ci;
        let ti = br * ci + bi * cr;
        ur[k] = ar + tr;
        ui[k] = ai + ti;
        vr[k] = ar - tr;
        vi[k] = ai - ti;
    }
}

/// In-place 1024-point radix-2 DIT FFT on bit-reversed SoA buffers (unnormalized).
/// When `SKIP_PACKED_STAGES` is true, the zero-padded forward packer has
/// already folded stages 0 and 1 into its write pass.
pub(super) fn fft1024<const INVERSE: bool, const SKIP_PACKED_STAGES: bool>(
    buf: &mut Spectrum,
    plan: &FftPlan,
) {
    if !SKIP_PACKED_STAGES {
        for (rc, ic) in buf.re.chunks_exact_mut(2).zip(buf.im.chunks_exact_mut(2)) {
            let (ur, tr) = (rc[0], rc[1]);
            let (ui, ti) = (ic[0], ic[1]);
            rc[0] = ur + tr;
            ic[0] = ui + ti;
            rc[1] = ur - tr;
            ic[1] = ui - ti;
        }
    }

    if !SKIP_PACKED_STAGES {
        // Stage 1: half = 2, twiddles = [1, ∓i].
        for (rc, ic) in buf.re.chunks_exact_mut(4).zip(buf.im.chunks_exact_mut(4)) {
            let (u0r, u0i) = (rc[0], ic[0]);
            let (t0r, t0i) = (rc[2], ic[2]);
            rc[0] = u0r + t0r;
            ic[0] = u0i + t0i;
            rc[2] = u0r - t0r;
            ic[2] = u0i - t0i;

            let (u1r, u1i) = (rc[1], ic[1]);
            let (v1r, v1i) = (rc[3], ic[3]);
            let (t1r, t1i) = if INVERSE { (-v1i, v1r) } else { (v1i, -v1r) };
            rc[1] = u1r + t1r;
            ic[1] = u1i + t1i;
            rc[3] = u1r - t1r;
            ic[3] = u1i - t1i;
        }
    }

    fft1024_from_stage2::<INVERSE>(buf, plan);
}

fn fft1024_from_stage2<const INVERSE: bool>(buf: &mut Spectrum, plan: &FftPlan) {
    let tw = if INVERSE {
        &plan.inv_twiddles
    } else {
        &plan.fwd_twiddles
    };
    for stage in 2..CFFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let wr = &tw.re[half..step];
        let wi = &tw.im[half..step];
        for (rc, ic) in buf
            .re
            .chunks_exact_mut(step)
            .zip(buf.im.chunks_exact_mut(step))
        {
            let (ur, vr) = rc.split_at_mut(half);
            let (ui, vi) = ic.split_at_mut(half);
            butterfly_block(ur, ui, vr, vi, wr, wi);
        }
    }
}

/// Unpacks a 1024-point complex DFT of `z[n] = x[2n] + i * x[2n + 1]` into bins
/// `0..HALF_BINS` of the 2048-point real DFT (Nyquist is omitted, matching the
/// title's IR partition format).
pub(super) fn r2c_unpack(src: &Spectrum, dst: &mut Spectrum, plan: &FftPlan) {
    dst.re[0] = src.re[0] + src.im[0];
    dst.im[0] = 0.0;
    dst.re[CFFT_HALF] = src.re[CFFT_HALF];
    dst.im[CFFT_HALF] = -src.im[CFFT_HALF];
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (src.re[k], src.im[k]);
        let (br, bi) = (src.re[nk], src.im[nk]);
        let er = 0.5 * (ar + br);
        let ei = 0.5 * (ai - bi);
        let dr = 0.5 * (ar - br);
        let di = 0.5 * (ai + bi);
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let pr = tr * dr - ti * di;
        let pi = tr * di + ti * dr;
        dst.re[k] = er + pr;
        dst.im[k] = ei + pi;
        dst.re[nk] = er - pr;
        dst.im[nk] = pi - ei;
    }
}

/// Packs `2 * Z[k]` with Nyquist zeroed, in the bit-reversed order consumed
/// by the unnormalized inverse FFT. Stage 0 still runs, unlike the forward pack.
pub(super) fn c2r_pack(src: &Spectrum, dst: &mut Spectrum, plan: &FftPlan) {
    dst.re[0] = src.re[0];
    dst.im[0] = src.re[0];
    dst.re[1] = src.re[CFFT_HALF] * 2.0;
    dst.im[1] = src.im[CFFT_HALF] * -2.0;
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (src.re[k], src.im[k]);
        let (br, bi) = (src.re[nk], src.im[nk]);
        let er = ar + br;
        let ei = ai - bi;
        let dr = ar - br;
        let di = ai + bi;
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let pr = tr * dr + ti * di;
        let pi = tr * di - ti * dr;
        // The high bit becomes the low bit. nk = CFFT_HALF + (CFFT_HALF - k).
        let even = 2 * plan.bit_rev_9[k] as usize;
        let odd = 2 * plan.bit_rev_9[CFFT_HALF - k] as usize + 1;
        dst.re[even] = er + pr;
        dst.im[even] = ei + pi;
        dst.re[odd] = er - pr;
        dst.im[odd] = pi - ei;
    }
}

/// Two-pass reference for the inverse FFT input, independent of the packing order.
#[cfg(test)]
pub(super) fn c2r_pack_then_swap(buf: &mut Spectrum, plan: &FftPlan) {
    buf.im[0] = buf.re[0];
    buf.re[CFFT_HALF] *= 2.0;
    buf.im[CFFT_HALF] *= -2.0;
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (buf.re[k], buf.im[k]);
        let (br, bi) = (buf.re[nk], buf.im[nk]);
        let er = ar + br;
        let ei = ai - bi;
        let dr = ar - br;
        let di = ai + bi;
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let pr = tr * dr + ti * di;
        let pi = tr * di - ti * dr;
        buf.re[k] = er + pr;
        buf.im[k] = ei + pi;
        buf.re[nk] = er - pr;
        buf.im[nk] = pi - ei;
    }
    bit_reverse_swap(buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c2r_pack_matches_two_pass_for_every_bin() {
        let plan = fft_plan();
        let mut src = Spectrum::ZERO;
        let mut packed = Spectrum::ZERO;
        for bin in 0..HALF_BINS {
            src.re[bin] = -0.75;
            src.im[bin] = 0.125;
            let mut expected = src.clone();
            c2r_pack_then_swap(&mut expected, plan);

            // The ring slot can contain arbitrary data, including at the
            // fixed points of the permutation.
            packed.re.fill(f32::NAN);
            packed.im.fill(f32::NAN);
            c2r_pack(&src, &mut packed, plan);
            for i in 0..CFFT_SIZE {
                assert_eq!(
                    (packed.re[i].to_bits(), packed.im[i].to_bits()),
                    (expected.re[i].to_bits(), expected.im[i].to_bits()),
                    "bin {bin}, destination {i}"
                );
            }
            src.re[bin] = 0.0;
            src.im[bin] = 0.0;
        }
    }

    #[test]
    fn fft1024_roundtrip_and_fused_pack_match_full_path() {
        let plan = fft_plan();
        let orig_re: [f32; CFFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; CFFT_SIZE] =
            std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        let inv_cfft = 1.0 / (CFFT_SIZE as f32);

        let mut buf = Box::new(Spectrum {
            re: orig_re,
            im: orig_im,
        });
        bit_reverse_swap(&mut buf);
        fft1024::<false, false>(&mut buf, plan);
        bit_reverse_swap(&mut buf);
        fft1024::<true, false>(&mut buf, plan);
        for i in 0..CFFT_SIZE {
            let err_re = (buf.re[i] * inv_cfft - orig_re[i]).abs();
            let err_im = (buf.im[i] * inv_cfft - orig_im[i]).abs();
            assert!(
                err_re < 1e-4 && err_im < 1e-4,
                "fft1024 roundtrip mismatch at {i}: {err_re}, {err_im}"
            );
        }

        // Verify the fused zero-padded pack + stages 0 and 1 against the full path.
        let samples: [f32; super::super::BLOCK_SIZE] =
            std::array::from_fn(|i| ((i * 23) as f32 * 0.013).sin());
        let mut fast = Box::new(Spectrum::ZERO);
        pack_zero_padded_input(&samples, &mut fast, plan);
        fft1024::<false, true>(&mut fast, plan);

        let mut full = Box::new(Spectrum::ZERO);
        for j in 0..CFFT_HALF {
            full.re[j] = samples[2 * j];
            full.im[j] = samples[2 * j + 1];
        }
        bit_reverse_swap(&mut full);
        fft1024::<false, false>(&mut full, plan);

        let mut legacy = Box::new(Spectrum::ZERO);
        legacy_forward_fft(&samples, &mut legacy, plan);
        assert_eq!(fast.re, legacy.re);
        assert_eq!(fast.im, legacy.im);
        assert_eq!(fast.re, full.re);
        assert_eq!(fast.im, full.im);
    }

    #[inline(always)]
    fn pack_zero_padded_input_legacy(
        input: &[f32; super::super::BLOCK_SIZE],
        dst: &mut Spectrum,
        plan: &FftPlan,
    ) {
        for q in 0..CFFT_HALF {
            let j = plan.bit_rev_9[q] as usize;
            let even = input[2 * j];
            let odd = input[2 * j + 1];
            dst.re[2 * q] = even;
            dst.re[2 * q + 1] = even;
            dst.im[2 * q] = odd;
            dst.im[2 * q + 1] = odd;
        }
    }

    #[inline(always)]
    fn apply_forward_stage1_legacy(buf: &mut Spectrum) {
        for (rc, ic) in buf.re.chunks_exact_mut(4).zip(buf.im.chunks_exact_mut(4)) {
            let (u0r, u0i) = (rc[0], ic[0]);
            let (t0r, t0i) = (rc[2], ic[2]);
            rc[0] = u0r + t0r;
            ic[0] = u0i + t0i;
            rc[2] = u0r - t0r;
            ic[2] = u0i - t0i;

            let (u1r, u1i) = (rc[1], ic[1]);
            let (v1r, v1i) = (rc[3], ic[3]);
            let (t1r, t1i) = (v1i, -v1r);
            rc[1] = u1r + t1r;
            ic[1] = u1i + t1i;
            rc[3] = u1r - t1r;
            ic[3] = u1i - t1i;
        }
    }

    #[inline(always)]
    fn legacy_forward_fft(
        input: &[f32; super::super::BLOCK_SIZE],
        dst: &mut Spectrum,
        plan: &FftPlan,
    ) {
        pack_zero_padded_input_legacy(input, dst, plan);
        apply_forward_stage1_legacy(dst);
        fft1024_from_stage2::<false>(dst, plan);
    }

    #[inline(always)]
    fn fused_forward_fft(
        input: &[f32; super::super::BLOCK_SIZE],
        dst: &mut Spectrum,
        plan: &FftPlan,
    ) {
        pack_zero_padded_input(input, dst, plan);
        fft1024::<false, true>(dst, plan);
    }

    fn measure_legacy_forward_fft(
        input: &[f32; super::super::BLOCK_SIZE],
        dst: &mut Spectrum,
        plan: &FftPlan,
        iterations: usize,
    ) -> u128 {
        use std::hint::black_box;
        use std::time::Instant;

        let input = black_box(input);
        let start = Instant::now();
        for _ in 0..iterations {
            legacy_forward_fft(input, dst, plan);
            black_box(&*dst);
        }
        start.elapsed().as_nanos() / iterations as u128
    }

    fn measure_fused_forward_fft(
        input: &[f32; super::super::BLOCK_SIZE],
        dst: &mut Spectrum,
        plan: &FftPlan,
        iterations: usize,
    ) -> u128 {
        use std::hint::black_box;
        use std::time::Instant;

        let input = black_box(input);
        let start = Instant::now();
        for _ in 0..iterations {
            fused_forward_fft(input, dst, plan);
            black_box(&*dst);
        }
        start.elapsed().as_nanos() / iterations as u128
    }

    /// Manual A/B microbenchmark for the forward pack + FFT path.
    ///
    /// Run with:
    /// cargo test --release --locked --offline -p larp-hle --lib modules::dsp::fft::tests::bench_forward_pack_fft_ns_per_transform -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "manual release microbenchmark"]
    fn bench_forward_pack_fft_ns_per_transform() {
        const ITERATIONS: usize = 5_000;
        const ROUNDS: usize = 5;

        let plan = fft_plan();
        let samples: [f32; super::super::BLOCK_SIZE] =
            std::array::from_fn(|i| ((i * 23) as f32 * 0.013).sin());
        let mut legacy = Box::new(Spectrum::ZERO);
        let mut fused = Box::new(Spectrum::ZERO);
        let mut legacy_ns = [0u128; ROUNDS];
        let mut fused_ns = [0u128; ROUNDS];

        legacy_forward_fft(&samples, &mut legacy, plan);
        fused_forward_fft(&samples, &mut fused, plan);
        assert_eq!(legacy.re, fused.re);
        assert_eq!(legacy.im, fused.im);

        for round in 0..ROUNDS {
            if round % 2 == 0 {
                legacy_ns[round] =
                    measure_legacy_forward_fft(&samples, &mut legacy, plan, ITERATIONS);
                fused_ns[round] = measure_fused_forward_fft(&samples, &mut fused, plan, ITERATIONS);
            } else {
                fused_ns[round] = measure_fused_forward_fft(&samples, &mut fused, plan, ITERATIONS);
                legacy_ns[round] =
                    measure_legacy_forward_fft(&samples, &mut legacy, plan, ITERATIONS);
            }
            println!(
                "round {round}: legacy={} ns/transform, fused={} ns/transform",
                legacy_ns[round], fused_ns[round]
            );
        }

        legacy_ns.sort_unstable();
        fused_ns.sort_unstable();
        let legacy_median = legacy_ns[ROUNDS / 2];
        let fused_median = fused_ns[ROUNDS / 2];
        println!(
            "median: legacy={legacy_median} ns/transform, fused={fused_median} ns/transform, speedup={:.3}x",
            legacy_median as f64 / fused_median as f64
        );
    }
}
