//! Convert the completed PCM frame without changing its sample values or order.

use super::to_i16;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

/// Append one channel or interleave two equal-length channels.
pub(super) fn append(left: &[f32], right: Option<&[f32]>, out: &mut Vec<i16>) {
    debug_assert!(right.is_none_or(|r| r.len() == left.len()));
    let channels = 1 + usize::from(right.is_some());
    #[cfg(target_arch = "x86_64")]
    if left.len() >= 8 {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU check established AVX2 support and append_blocks
            // provides a complete interleaved destination.
            append_blocks(left, right, out, |dst| unsafe {
                pcm_avx2(left, right, dst)
            });
        } else {
            append_blocks(left, right, out, |dst| {
                pcm_blocks(left, right, dst, pack_sse2)
            });
        }
        return;
    }
    out.reserve(left.len() * channels);
    if let Some(right) = right {
        for (&l, &r) in left.iter().zip(right) {
            out.push(to_i16(l));
            out.push(to_i16(r));
        }
    } else {
        out.extend(left.iter().copied().map(to_i16));
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn append_blocks(
    left: &[f32],
    right: Option<&[f32]>,
    out: &mut Vec<i16>,
    pack: impl FnOnce(&mut [i16]) -> usize,
) {
    let channels = 1 + usize::from(right.is_some());
    let start = out.len();
    // The decoder supplies 256 or 512 samples for each of at most two channels.
    out.resize(start + left.len() * channels, 0);
    let dst = &mut out[start..];
    let done = pack(dst);
    for (i, dst) in dst.chunks_exact_mut(channels).enumerate().skip(done) {
        dst[0] = to_i16(left[i]);
        if let Some(r) = right {
            dst[1] = to_i16(r[i]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn pcm_blocks(
    left: &[f32],
    right: Option<&[f32]>,
    out: &mut [i16],
    pack: impl Fn(&[f32; 8]) -> __m128i,
) -> usize {
    let (left, _) = left.as_chunks::<8>();
    if let Some(right) = right {
        for ((l, r), dst) in left
            .iter()
            .zip(right.as_chunks::<8>().0)
            .zip(out.as_chunks_mut::<16>().0)
        {
            let (l, r) = (pack(l), pack(r));
            // SAFETY: the two unaligned stores cover exactly 16 samples.
            unsafe {
                _mm_storeu_si128(dst.as_mut_ptr().cast(), _mm_unpacklo_epi16(l, r));
                _mm_storeu_si128(dst.as_mut_ptr().add(8).cast(), _mm_unpackhi_epi16(l, r));
            }
        }
    } else {
        for (src, dst) in left.iter().zip(out.as_chunks_mut::<8>().0) {
            // SAFETY: dst contains eight samples, no alignment required.
            unsafe { _mm_storeu_si128(dst.as_mut_ptr().cast(), pack(src)) };
        }
    }
    left.len() * 8
}
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn pack_sse2(src: &[f32; 8]) -> __m128i {
    // SAFETY: SSE2 is baseline and both loads fit in the eight floats.
    unsafe {
        let round = |x| {
            let abs = _mm_andnot_ps(_mm_set1_ps(-0.0), x);
            let scaled = _mm_mul_ps(abs, _mm_set1_ps(32768.0));
            let v = _mm_min_ps(_mm_max_ps(scaled, _mm_setzero_ps()), _mm_set1_ps(32768.0));
            let whole = _mm_cvttps_epi32(v);
            let frac = _mm_sub_ps(v, _mm_cvtepi32_ps(whole));
            let up = _mm_castps_si128(_mm_cmpge_ps(frac, _mm_set1_ps(0.5)));
            let rounded = _mm_sub_epi32(whole, up);
            let sign = _mm_srai_epi32::<31>(_mm_castps_si128(x));
            _mm_sub_epi32(_mm_xor_si128(rounded, sign), sign)
        };
        _mm_packs_epi32(
            round(_mm_loadu_ps(src.as_ptr())),
            round(_mm_loadu_ps(src.as_ptr().add(4))),
        )
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// The CPU must support AVX2.
unsafe fn pcm_avx2(left: &[f32], right: Option<&[f32]>, out: &mut [i16]) -> usize {
    pcm_blocks(left, right, out, |src| {
        // SAFETY: src contains eight floats, no alignment required.
        let x = unsafe { _mm256_loadu_ps(src.as_ptr()) };
        let abs = _mm256_andnot_ps(_mm256_set1_ps(-0.0), x);
        let scaled = _mm256_mul_ps(abs, _mm256_set1_ps(32768.0));
        // MAXPS chooses its second operand on NaN, matching scalar NaN-to-zero.
        let v = _mm256_min_ps(
            _mm256_max_ps(scaled, _mm256_setzero_ps()),
            _mm256_set1_ps(32768.0),
        );
        let whole = _mm256_cvttps_epi32(v);
        let frac = _mm256_sub_ps(v, _mm256_cvtepi32_ps(whole));
        let up = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GE_OQ>(frac, _mm256_set1_ps(0.5)));
        let rounded = _mm256_sub_epi32(whole, up);
        let sign = _mm256_srai_epi32::<31>(_mm256_castps_si256(x));
        let signed = _mm256_sub_epi32(_mm256_xor_si256(rounded, sign), sign);
        _mm_packs_epi32(
            _mm256_castsi256_si128(signed),
            _mm256_extracti128_si256::<1>(signed),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_pcm_matches_scalar_for_ties_nonfinite_and_each_tail() {
        let mut left = vec![
            0.0,
            -0.0,
            f32::NAN,
            -f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MIN_POSITIVE,
        ];
        let mut state = 0x9e37_79b9u32;
        for i in -32770..=32769 {
            let tie = (i as f32 + 0.5) / 32768.0;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            left.extend([tie.next_down(), tie, tie.next_up(), f32::from_bits(state)]);
        }
        let right = left.iter().copied().rev().collect::<Vec<_>>();
        for n in (0..35).chain([256, 512, left.len()]) {
            for stereo in [false, true] {
                let mut expected = vec![73, -13];
                for i in 0..n {
                    expected.push(to_i16(left[i]));
                    if stereo {
                        expected.push(to_i16(right[i]));
                    }
                }
                let mut actual = vec![73, -13];
                append(&left[..n], stereo.then_some(&right[..n]), &mut actual);
                assert_eq!(actual, expected, "frames={n}, stereo={stereo}");
                #[cfg(target_arch = "x86_64")]
                {
                    let l = &left[..n];
                    let r = stereo.then_some(&right[..n]);
                    let mut forced_sse2 = vec![73, -13];
                    append_blocks(l, r, &mut forced_sse2, |dst| {
                        pcm_blocks(l, r, dst, pack_sse2)
                    });
                    assert_eq!(forced_sse2, expected, "SSE2 frames={n}, stereo={stereo}");
                }
            }
        }
    }
}
