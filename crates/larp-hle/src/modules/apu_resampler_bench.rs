use super::*;

#[inline(never)]
fn run_current(converter: &mut Converter, target: f32) -> usize {
    converter.run(target, 0.0)
}

#[inline(never)]
fn run_constant_pitch(converter: &mut Converter, target: f32) -> usize {
    let channels = converter.channels;
    let active = &converter.input[converter.input_head..];
    let frames = active.len() / channels;
    let target = if target.is_finite() {
        target.clamp(*PITCHES.start(), *PITCHES.end())
    } else {
        converter.pitch
    };

    while (converter.pos as usize) + 1 < frames {
        let i = converter.pos as usize;
        let t = (converter.pos - i as f64) as f32;
        for c in 0..channels {
            let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
            converter.output.push_back(a + (b - a) * t);
        }
        converter.pos += f64::from(converter.pitch);
        converter.pitch = target;
    }

    let used = (converter.pos as usize).min(frames);
    converter.input_head += used * channels;
    converter.pos -= used as f64;
    converter.compact_input();
    used
}

#[test]
fn constant_pitch_loop_matches_production() {
    for channels in [1, 2] {
        for start_pitch in [0.125, 0.5, 1.0, 2.0, 8.0] {
            for target in [0.125, 0.5, 1.0, 2.0, 8.0, f32::NAN, f32::INFINITY] {
                for frames in [0, 1, 2, 256, 1024] {
                    let input = (0..frames * channels)
                        .map(|i| [0.0, -0.0, 0.25, -0.75][i % 4])
                        .collect::<Vec<_>>();
                    let mut current = Converter::new(channels, start_pitch);
                    let mut candidate = Converter::new(channels, start_pitch);
                    current.input.extend(input.iter().copied());
                    candidate.input.extend(input.iter().copied());

                    assert_eq!(
                        run_current(&mut current, target),
                        run_constant_pitch(&mut candidate, target),
                        "channels={channels} start={start_pitch} target={target} frames={frames}",
                    );
                    assert_eq!(current.pitch.to_bits(), candidate.pitch.to_bits());
                    assert_eq!(current.pos.to_bits(), candidate.pos.to_bits());
                    assert_eq!(current.input_head, candidate.input_head);
                    assert_eq!(current.input.len(), candidate.input.len());
                    assert!(
                        current
                            .input
                            .iter()
                            .zip(&candidate.input)
                            .all(|(a, b)| a.to_bits() == b.to_bits())
                    );
                    assert_eq!(current.output.len(), candidate.output.len());
                    assert!(
                        current
                            .output
                            .iter()
                            .zip(&candidate.output)
                            .all(|(a, b)| a.to_bits() == b.to_bits())
                    );
                }
            }
        }
    }
}

/// Run with `cargo test -p larp-hle --lib resampler_bench::non_unity_resampler_benchmark -- --ignored --nocapture`.
#[test]
#[ignore = "manual release benchmark for the non-unity APU resampler"]
fn non_unity_resampler_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    const SAMPLES: usize = 7;
    const ITERATIONS: usize = 2_000;
    let cases = [
        ("mono-256-p0.5", 1, 256, 0.5),
        ("stereo-256-p0.5", 2, 256, 0.5),
        ("stereo-1024-p0.5", 2, 1024, 0.5),
        ("stereo-1024-p2.0", 2, 1024, 2.0),
    ];

    for (name, channels, frames, pitch) in cases {
        let block = (0..frames * channels)
            .map(|i| (i % 127) as f32 * 0.01)
            .collect::<Vec<_>>();
        let mut current_ns = [0u128; SAMPLES];
        let mut candidate_ns = [0u128; SAMPLES];

        let measure = |run: fn(&mut Converter, f32) -> usize| {
            let mut converter = Converter::new(channels, pitch);
            converter.input.extend(block.iter().copied());
            black_box(run(&mut converter, pitch));
            black_box(converter.output.as_slices());
            converter.output.clear();

            let started = Instant::now();
            for _ in 0..ITERATIONS {
                converter.input.extend(block.iter().copied());
                black_box(run(&mut converter, pitch));
                // Keep sample values observable; black-boxing only the length
                // can let optimized builds discard interpolation stores.
                black_box(converter.output.as_slices());
                converter.output.clear();
            }
            started.elapsed().as_nanos() / ITERATIONS as u128
        };

        // Alternate order to reduce thermal/frequency drift bias between variants.
        for sample in 0..SAMPLES {
            if sample % 2 == 0 {
                current_ns[sample] = measure(run_current);
                candidate_ns[sample] = measure(run_constant_pitch);
            } else {
                candidate_ns[sample] = measure(run_constant_pitch);
                current_ns[sample] = measure(run_current);
            }
        }

        current_ns.sort_unstable();
        candidate_ns.sort_unstable();
        let current = current_ns[SAMPLES / 2];
        let candidate = candidate_ns[SAMPLES / 2];
        let current_mean = current_ns.iter().sum::<u128>() as f64 / SAMPLES as f64;
        let candidate_mean = candidate_ns.iter().sum::<u128>() as f64 / SAMPLES as f64;
        let current_sd = (current_ns
            .iter()
            .map(|&sample| {
                let delta = sample as f64 - current_mean;
                delta * delta
            })
            .sum::<f64>()
            / (SAMPLES - 1) as f64)
            .sqrt();
        let candidate_sd = (candidate_ns
            .iter()
            .map(|&sample| {
                let delta = sample as f64 - candidate_mean;
                delta * delta
            })
            .sum::<f64>()
            / (SAMPLES - 1) as f64)
            .sqrt();
        let improvement = (current as f64 / candidate as f64 - 1.0) * 100.0;
        eprintln!(
            "{name}: current median={current} ns/block mean={current_mean:.0} sd={current_sd:.0} range={}..{}; candidate median={candidate} mean={candidate_mean:.0} sd={candidate_sd:.0} range={}..{}; improvement={improvement:.1}% (samples={SAMPLES}, iterations={ITERATIONS})",
            current_ns[0],
            current_ns[SAMPLES - 1],
            candidate_ns[0],
            candidate_ns[SAMPLES - 1],
        );
    }
}
