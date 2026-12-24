//! Manual A/B benchmark for the direct-list compute copy introduced by PR #1086.
//!
//! Run on Windows with `LARP_COMPUTE_COPY_DIRECT=1`:
//! `cargo test -p larp-gpu --lib direct_compute_copy_ab_bench --release -- --ignored --nocapture --test-threads=1`
//!
//! On non-NVIDIA adapters, set `LARP_NARROW_BUFFERS=1` only when testing the
//! explicitly supported override. The test skips if the host or compute path
//! is unavailable. It reports CPU recording and submit-plus-GPU-completion
//! time separately; each sample batches independent buffer pairs and both
//! methods use the same barriers and direct queue. A seeded full-buffer readback
//! validates both methods after warmup, outside timed samples. For correctness
//! only run the ignored `direct_compute_copy_seeded_validation` test.

use super::*;
use std::sync::Arc;
use std::time::Instant;

const MAX_BYTES: u64 = 256 * 1024;
const SIZES: [u64; 5] = [4, 256, 4 * 1024, 64 * 1024, MAX_BYTES];
const PAIR_COUNT: usize = 8;
const COPIES: usize = 64;
const SAMPLES: usize = 5;

type Pair = (Arc<Shadow>, Arc<Shadow>);

fn make_pairs(host: &Host) -> Option<Vec<Pair>> {
    let mut pairs = Vec::with_capacity(PAIR_COUNT);
    let pair_stride = MAX_BYTES.checked_mul(2)?;
    for i in 0..PAIR_COUNT {
        let index = u64::try_from(i).ok()?;
        let offset = index.checked_mul(pair_stride)?;
        let start = 0x1000_0000u64.checked_add(offset)?;
        let dst_start = start.checked_add(MAX_BYTES)?;
        let src = Shadow::test_owned_uav_buffer(host, start, MAX_BYTES)?;
        let dst = Shadow::test_owned_uav_buffer(host, dst_start, MAX_BYTES)?;
        pairs.push((src, dst));
    }
    Some(pairs)
}

fn measure_compute(host: &Host, pairs: &[Pair], bytes: u64) -> Option<(u128, u128)> {
    let list = host.new_list().ok()?;
    let started = Instant::now();
    for (src, dst) in pairs.iter().cycle().take(COPIES) {
        if !ComputeCopyEngine::record(&list, host, (src, src.span().0), (dst, dst.span().0), bytes)
        {
            list.close();
            return None;
        }
    }
    list.close();
    let record_ns = started.elapsed().as_nanos() / COPIES as u128;

    let started = Instant::now();
    host.execute(&[&list]);
    let execute_ns = started.elapsed().as_nanos() / COPIES as u128;
    Some((record_ns, execute_ns))
}

fn measure_copy_region(host: &Host, pairs: &[Pair], bytes: u64) -> Option<(u128, u128)> {
    let list = host.new_list().ok()?;
    let started = Instant::now();
    for (src, dst) in pairs.iter().cycle().take(COPIES) {
        barriers::copy_buffers(&list, barriers::Wait::CopyBefore, src, dst);
        // SAFETY: the pair vector owns both distinct committed buffers through
        // host.execute, and production copy barriers bracket this byte range.
        unsafe {
            list.list
                .CopyBufferRegion(&dst.buffer, 0, &src.buffer, 0, bytes)
        };
        barriers::copy_buffers(&list, barriers::Wait::CopyAfter, src, dst);
    }
    list.close();
    let record_ns = started.elapsed().as_nanos() / COPIES as u128;

    let started = Instant::now();
    host.execute(&[&list]);
    let execute_ns = started.elapsed().as_nanos() / COPIES as u128;
    Some((record_ns, execute_ns))
}

// Distinct values for each pair and each validation submission. The tag also
// prevents a skipped readback from reusing a previous successful result.
fn source_byte(pair: usize, offset: usize, tag: u8) -> u8 {
    let n = (offset as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (n ^ (n >> 17) ^ (n >> 41)) as u8 ^ (pair as u8).wrapping_mul(29) ^ tag
}

fn expected_byte(pair: usize, offset: usize, copied: usize, tag: u8) -> u8 {
    let src = source_byte(pair, offset, tag);
    if offset < copied { src } else { !src }
}

fn first_mismatch(data: &[u8], pair: usize, copied: usize, tag: u8) -> Option<(usize, u8, u8)> {
    assert!(copied <= data.len());
    data.iter()
        .copied()
        .enumerate()
        .find_map(|(offset, actual)| {
            let expected = expected_byte(pair, offset, copied, tag);
            (actual != expected).then_some((offset, expected, actual))
        })
}

#[test]
fn seeded_copy_oracle_checks_prefix_tail_identity_and_freshness() {
    for size in [4, 16, 32] {
        let valid: Vec<_> = (0..32)
            .map(|offset| expected_byte(2, offset, size, 47))
            .collect();
        assert_eq!(first_mismatch(&valid, 2, size, 47), None);
        let mut no_copy = valid.clone();
        no_copy[size - 1] = !source_byte(2, size - 1, 47);
        assert_eq!(first_mismatch(&no_copy, 2, size, 47).unwrap().0, size - 1);
        if size < valid.len() {
            let mut over_copy = valid.clone();
            over_copy[size] = source_byte(2, size, 47);
            assert_eq!(first_mismatch(&over_copy, 2, size, 47).unwrap().0, size);
        }
        assert_eq!(first_mismatch(&valid, 3, size, 47).unwrap().0, 0);
        assert_eq!(first_mismatch(&valid, 2, size, 48).unwrap().0, 0);
    }
}

fn staging_buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, bytes: u64) -> ID3D12Resource {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: kind,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let state = match kind {
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        _ => unreachable!("test staging only"),
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: committed test-owned staging buffer with its required fixed heap state.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut resource,
        )
    }
    .expect("seeded copy staging allocation");
    resource.expect("seeded copy staging resource")
}

fn completed(host: &Host, list: &HostList) {
    list.close();
    host.execute(&[list]); // synchronous graphics submission/fence wait
    // SAFETY: plain query of the live device; a failed submission is not evidence.
    unsafe { host.device.GetDeviceRemovedReason() }.expect("seeded copy submission completed");
}

fn seed_pairs(host: &Host, pairs: &[Pair], upload: &ID3D12Resource, tag: u8) {
    let pair_bytes = MAX_BYTES as usize;
    let total = pair_bytes * pairs.len() * 2;
    let no_read = D3D12_RANGE { Begin: 0, End: 0 };
    let written = D3D12_RANGE {
        Begin: 0,
        End: total,
    };
    let mut at = std::ptr::null_mut();
    // SAFETY: upload has total bytes, is CPU-writable, and no previous submission
    // still reads it (completed waits before every reuse).
    unsafe {
        upload
            .Map(0, Some(&no_read), Some(&mut at))
            .expect("map seeded upload");
        assert!(!at.is_null());
        let mapped = std::slice::from_raw_parts_mut(at.cast::<u8>(), total);
        for (pair, both) in mapped.chunks_exact_mut(pair_bytes * 2).enumerate() {
            let (src, dst) = both.split_at_mut(pair_bytes);
            for (offset, (s, d)) in src.iter_mut().zip(dst).enumerate() {
                *s = source_byte(pair, offset, tag);
                *d = !*s;
            }
        }
        upload.Unmap(0, Some(&written));
    }
    let list = host.new_list().expect("seed upload list");
    list.keep(upload);
    barriers::wait(&list, barriers::Wait::CopyBefore);
    for (i, (src, dst)) in pairs.iter().enumerate() {
        let offset = i as u64 * MAX_BYTES * 2;
        list.keep(&src.buffer);
        list.keep(&dst.buffer);
        // SAFETY: all buffers and offsets are live, distinct and in bounds. Upload
        // remains GENERIC_READ. Dedicated default-heap buffers start COMMON;
        // the production-style global buffer copy waits order access without
        // changing texture layouts. The separate submission completes before reuse.
        unsafe {
            list.list
                .CopyBufferRegion(&src.buffer, 0, upload, offset, MAX_BYTES);
            list.list
                .CopyBufferRegion(&dst.buffer, 0, upload, offset + MAX_BYTES, MAX_BYTES);
        }
    }
    barriers::wait(&list, barriers::Wait::CopyAfter);
    completed(host, &list);
}

fn validate_destinations(
    host: &Host,
    pairs: &[Pair],
    readback: &ID3D12Resource,
    bytes: u64,
    tag: u8,
    method: &str,
) {
    let list = host.new_list().expect("seed readback list");
    list.keep(readback);
    barriers::wait(&list, barriers::Wait::CopyBefore);
    for (i, (_, dst)) in pairs.iter().enumerate() {
        list.keep(&dst.buffer);
        // SAFETY: default buffer and fixed COPY_DEST readback, full pair
        // payload and non-overlapping readback ranges, held through the fence.
        unsafe {
            list.list
                .CopyBufferRegion(readback, i as u64 * MAX_BYTES, &dst.buffer, 0, MAX_BYTES)
        };
    }
    barriers::wait(&list, barriers::Wait::CopyAfter);
    completed(host, &list);
    let total = MAX_BYTES as usize * pairs.len();
    let range = D3D12_RANGE {
        Begin: 0,
        End: total,
    };
    let no_write = D3D12_RANGE { Begin: 0, End: 0 };
    let mut at = std::ptr::null_mut();
    // SAFETY: synchronous submission/fence wait has completed, mapping covers
    // every copied byte; the CPU does not write into the readback staging.
    let bad = unsafe {
        readback
            .Map(0, Some(&range), Some(&mut at))
            .expect("map seeded readback");
        assert!(!at.is_null());
        let data = std::slice::from_raw_parts(at.cast::<u8>(), total);
        let bad = data
            .chunks_exact(MAX_BYTES as usize)
            .enumerate()
            .find_map(|(i, data)| {
                first_mismatch(data, i, bytes as usize, tag)
                    .map(|(offset, expected, actual)| (i, offset, expected, actual))
            });
        readback.Unmap(0, Some(&no_write));
        bad
    };
    if let Some((pair, offset, expected, actual)) = bad {
        panic!(
            "{method}, {bytes} B, pair {pair}, offset {offset}: expected {expected:#04x}, got {actual:#04x}"
        );
    }
}

// Validation is outside every timed sample. Re-seed before each method, then
// use exactly the same recorded workload and helpers the A/B measures.
fn validate_seeded_copies(host: &Host, pairs: &[Pair]) {
    assert_eq!(pairs.len(), PAIR_COUNT);
    let total = MAX_BYTES * pairs.len() as u64;
    let upload = staging_buffer(&host.device, D3D12_HEAP_TYPE_UPLOAD, total * 2);
    let readback = staging_buffer(&host.device, D3D12_HEAP_TYPE_READBACK, total);
    for (i, bytes) in SIZES.into_iter().enumerate() {
        for compute in [true, false] {
            let tag = (i * 2 + usize::from(!compute) + 1) as u8;
            seed_pairs(host, pairs, &upload, tag);
            let method = if compute {
                measure_compute(host, pairs, bytes).expect("seeded compute copy");
                "compute"
            } else {
                measure_copy_region(host, pairs, bytes).expect("seeded CopyBufferRegion");
                "CopyBufferRegion"
            };
            validate_destinations(host, pairs, &readback, bytes, tag, method);
        }
    }
    let cases = 2 * SIZES.len() * pairs.len();
    let checked = cases as u64 * MAX_BYTES;
    let copied = SIZES.into_iter().sum::<u64>() * 2 * pairs.len() as u64;
    eprintln!(
        "DIRECT_COPY_SEEDED_VALIDATED: adapter={} cases={cases} checked_bytes={checked} copied_bytes={copied} untouched_bytes={}",
        host::wait_test_support::adapter_name(host),
        checked - copied,
    );
}

fn summarize(samples: &[(u128, u128)]) -> (u128, u128, u128, u128) {
    debug_assert_eq!(samples.len(), SAMPLES);
    let mut record = samples.iter().map(|sample| sample.0).collect::<Vec<_>>();
    let mut execute = samples.iter().map(|sample| sample.1).collect::<Vec<_>>();
    record.sort_unstable();
    execute.sort_unstable();
    (
        record[SAMPLES / 2],
        record[SAMPLES - 1] - record[0],
        execute[SAMPLES / 2],
        execute[SAMPLES - 1] - execute[0],
    )
}

fn warm_pairs(host: &Host) -> Option<Vec<Pair>> {
    // Confirm the same opt-in gate used by list::copy_owned before allocating.
    let Some(gate) = host.new_list().ok() else {
        eprintln!("SKIP direct-copy A/B: could not create a D3D12 command list");
        return None;
    };
    if !gate.pending_barriers.compute_copy {
        gate.close();
        eprintln!(
            "SKIP direct-copy A/B: set LARP_COMPUTE_COPY_DIRECT=1 before starting the test process"
        );
        return None;
    }
    gate.close();

    let Some(pairs) = make_pairs(host) else {
        eprintln!("SKIP direct-copy A/B: could not allocate eligible dedicated UAV buffers");
        return None;
    };

    let Some(probe) = host.new_list().ok() else {
        eprintln!("SKIP direct-copy A/B: could not create the compute probe command list");
        return None;
    };
    let (src, dst) = &pairs[0];
    if !ComputeCopyEngine::record(&probe, host, (src, src.span().0), (dst, dst.span().0), 4) {
        probe.close();
        eprintln!(
            "SKIP direct-copy A/B: this adapter/configuration rejects the compute path (check LARP_NARROW_BUFFERS)"
        );
        return None;
    }
    probe.close();
    host.execute(&[&probe]); // pipeline creation and first dispatch are warmup

    // Warm both paths at every size before collecting alternating samples.
    for bytes in SIZES {
        if measure_compute(host, &pairs, bytes).is_none() {
            eprintln!("SKIP direct-copy A/B: compute warmup failed for {bytes} B");
            return None;
        }
        if measure_copy_region(host, &pairs, bytes).is_none() {
            eprintln!("SKIP direct-copy A/B: CopyBufferRegion warmup failed for {bytes} B");
            return None;
        }
    }

    Some(pairs)
}

#[test]
#[ignore = "requires a D3D12 device; seeded correctness only, no timing samples"]
fn direct_compute_copy_seeded_validation() {
    let Some(host) = host::host() else {
        eprintln!("SKIP direct-copy seed: no D3D12 host");
        return;
    };
    let Some(pairs) = warm_pairs(host) else {
        return;
    };
    validate_seeded_copies(host, &pairs);
}

#[test]
#[ignore = "manual Windows GPU A/B benchmark; see module documentation"]
fn direct_compute_copy_ab_bench() {
    let Some(host) = host::host() else {
        eprintln!("SKIP direct-copy A/B: no D3D12 host device");
        return;
    };

    let Some(pairs) = warm_pairs(host) else {
        return;
    };
    validate_seeded_copies(host, &pairs);

    println!(
        "direct-copy A/B vendor={:#x} pairs={PAIR_COUNT} copies/sample={COPIES} samples={SAMPLES}",
        host::host_vendor(),
    );
    for bytes in SIZES {
        let mut compute = Vec::with_capacity(SAMPLES);
        let mut copy_region = Vec::with_capacity(SAMPLES);
        for sample in 0..SAMPLES {
            if sample % 2 == 0 {
                let Some(compute_sample) = measure_compute(host, &pairs, bytes) else {
                    eprintln!("SKIP direct-copy A/B: compute sample failed for {bytes} B");
                    return;
                };
                compute.push(compute_sample);
                let Some(copy_sample) = measure_copy_region(host, &pairs, bytes) else {
                    eprintln!("SKIP direct-copy A/B: CopyBufferRegion sample failed for {bytes} B");
                    return;
                };
                copy_region.push(copy_sample);
            } else {
                let Some(copy_sample) = measure_copy_region(host, &pairs, bytes) else {
                    eprintln!("SKIP direct-copy A/B: CopyBufferRegion sample failed for {bytes} B");
                    return;
                };
                copy_region.push(copy_sample);
                let Some(compute_sample) = measure_compute(host, &pairs, bytes) else {
                    eprintln!("SKIP direct-copy A/B: compute sample failed for {bytes} B");
                    return;
                };
                compute.push(compute_sample);
            }
        }
        let c = summarize(&compute);
        let b = summarize(&copy_region);
        println!(
            "bytes={bytes} compute_record_ns/copy={} spread={} compute_execute_ns/copy={} spread={} CopyBufferRegion_record_ns/copy={} spread={} CopyBufferRegion_execute_ns/copy={} spread={}",
            c.0, c.1, c.2, c.3, b.0, b.1, b.2, b.3,
        );
    }
}
