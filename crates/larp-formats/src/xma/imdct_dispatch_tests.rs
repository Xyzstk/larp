use super::Rotations;
use std::hint::black_box;

fn inputs(n: usize, kind: usize, round: usize, state: &mut u64) -> Vec<f64> {
    (0..n)
        .map(|k| {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            match kind {
                0 => *state as i64 as f64 / i64::MAX as f64,
                1 => match k % 4 {
                    0 => f64::from_bits(1 + *state % 511),
                    1 => -0.0,
                    _ => 0.0,
                },
                2 if k % (7 + round % 13) == 0 => f64::from((*state % 3300) as i32 - 1650),
                2 => 0.0,
                _ => ((*state % 256) as f64).exp2() * if *state & 1 == 1 { -1.0 } else { 1.0 },
            }
        })
        .collect()
}

#[test]
fn runtime_avx2_matches_every_portable_fft_output_bit() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let mut state = 0x456789abcdef_u64;
    for n in [128usize, 256, 512] {
        let rot = Rotations::new(n);
        for kind in 0..4 {
            for round in 0..256 {
                let mut re = inputs(n / 2, kind, round, &mut state);
                let mut im = inputs(n / 2, kind, round, &mut state);
                let (mut va, mut vb) = (re.clone(), im.clone());
                rot.butterflies_portable(&mut re, &mut im);
                // SAFETY: this test executed the same detection as production.
                unsafe { rot.butterflies_avx2(&mut va, &mut vb) };
                assert!(re.iter().zip(&va).all(|(a, b)| a.to_bits() == b.to_bits()));
                assert!(im.iter().zip(&vb).all(|(a, b)| a.to_bits() == b.to_bits()));
            }
        }
    }
}

#[test]
fn dispatch_leaves_unpaired_and_offset_buffer_tails_unchanged() {
    let poison = f64::from_bits(0x7ff8_1111_1234_5678);
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    for n in [128, 256, 512] {
        let r = Rotations::new(n);
        let mut re = vec![3.25; n / 2 + 6];
        let mut im = vec![1.75; n / 2 + 7];
        re[0] = poison;
        im[n / 2 + 2..].fill(poison);
        let (mut a, mut b) = (re.clone(), im.clone());
        r.butterflies_portable(&mut re[1..1 + n / 2], &mut im[2..]);
        r.butterflies(&mut a[1..1 + n / 2], &mut b[2..]);
        assert_eq!(bits(&re), bits(&a));
        assert_eq!(bits(&im), bits(&b));
    }
}

/// Same binary, same tweaked input each round. The existing xma_throughput
/// test separately measures a complete stereo frame. No device or title data.
#[test]
#[ignore = "benchmark"]
fn paired_portable_and_runtime_fft_cost() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let mut state = 0xa018ddbeeff00dd;
    for n in [128, 256, 512] {
        let r = Rotations::new(n);
        let inputs: Vec<_> = (0..32)
            .map(|k| {
                (
                    inputs(n / 2, 0, k, &mut state),
                    inputs(n / 2, 0, k, &mut state),
                )
            })
            .collect();
        let (mut real, mut imag) = inputs[0].clone();
        for pair in 0..7 {
            for arm in 0..2 {
                let native = (pair + arm) % 2 == 1;
                let start = std::time::Instant::now();
                let rounds = 20_000;
                for i in 0..rounds {
                    let (a, b) = black_box(&inputs[i % inputs.len()]);
                    real.copy_from_slice(a);
                    imag.copy_from_slice(b);
                    if native {
                        r.butterflies(&mut real, &mut imag);
                    } else {
                        r.butterflies_portable(&mut real, &mut imag);
                    }
                    black_box((&real, &imag));
                }
                let ns = start.elapsed().as_nanos() as f64 / rounds as f64;
                println!("XMA FFT n={n} pair={pair} runtime={native}: {ns:.2} ns");
            }
        }
    }
}
