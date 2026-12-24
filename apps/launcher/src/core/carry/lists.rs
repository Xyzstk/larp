// SPDX-License-Identifier: GPL-3.0-or-later
//! Read/copy the three existing line-based pipeline manifests, keeping their
//! spelling, order, original bytes and historical handling of a torn tail.

use super::LINE;
use std::collections::HashSet;

type Key = [u8; LINE as usize - 1];

fn keys(bytes: &[u8]) -> impl Iterator<Item = &Key> {
    bytes.split(|&b| b == b'\n').filter_map(|line| {
        // The usual row has exactly 32 ASCII bytes. For all other lengths retain
        // str::trim, including CRLF and Unicode whitespace in older input files.
        // A lossy replacement for invalid UTF-8 is neither whitespace nor hex,
        // so an invalid line could not have been a key in the old parser either.
        let key = if line.len() == size_of::<Key>() {
            line
        } else {
            std::str::from_utf8(line).ok()?.trim().as_bytes()
        };
        let key: &Key = key.try_into().ok()?;
        key.iter().all(u8::is_ascii_hexdigit).then_some(key)
    })
}

fn visit_missing<'src>(source: &'src [u8], current: &[u8], mut take: impl FnMut(&'src Key)) -> u64 {
    // All keys are fixed-length references into the two input buffers. No String
    // allocations, and no copy for entries already present or repeated in source.
    let mut have: HashSet<&Key> = keys(current).collect();
    let mut count = 0;
    for key in keys(source) {
        if have.insert(key) {
            take(key);
            count += 1;
        }
    }
    count
}

pub(super) fn count(source: &[u8], current: &[u8]) -> u64 {
    visit_missing(source, current, |_| {})
}

pub(super) fn merge(source: &[u8], mut text: Vec<u8>) -> (Vec<u8>, u64) {
    // Keep references only to new *source* entries. The destination can then be
    // extended in place without invalidating the set used to compare both inputs.
    let mut new = Vec::new();
    let count = visit_missing(source, &text, |key| new.push(key));
    let last = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    if text.len() > last {
        if text.len() - last < size_of::<Key>() {
            text.truncate(last);
        } else {
            text.push(b'\n');
        }
    }
    text.reserve(new.len().saturating_mul(LINE as usize));
    for key in new {
        text.extend_from_slice(key);
        text.push(b'\n');
    }
    (text, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Kept only in this test: byte-for-byte reference for legacy behavior.
    fn legacy(source: &[u8], mut text: Vec<u8>) -> (Vec<u8>, u64) {
        fn legacy_keys(bytes: &[u8]) -> Vec<String> {
            String::from_utf8_lossy(bytes)
                .lines()
                .map(str::trim)
                .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                .map(str::to_owned)
                .collect()
        }
        let mut have: HashSet<_> = legacy_keys(&text).into_iter().collect();
        let last = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        if text.len() > last {
            if text.len() - last < 32 {
                text.truncate(last);
            } else {
                text.push(b'\n');
            }
        }
        let mut added = 0;
        for key in legacy_keys(source) {
            if have.insert(key.clone()) {
                text.extend_from_slice(key.as_bytes());
                text.push(b'\n');
                added += 1;
            }
        }
        (text, added)
    }

    #[test]
    fn exact_bytes_order_case_and_tail_match_the_legacy_reader() {
        let lower = "af".repeat(16);
        let upper = lower.to_uppercase();
        let other = "b3".repeat(16);
        let lines: Vec<Vec<u8>> = vec![
            vec![],
            b"\n".to_vec(),
            b"broken".to_vec(),
            vec![b'0'; 31],
            vec![b'0'; 33],
            lower.as_bytes().to_vec(),
            format!("{upper}\r\n").into_bytes(),
            format!("\u{2003}{lower}\u{a0}\n").into_bytes(),
            format!("{lower}\n{other}\n{lower}").into_bytes(),
            [b"\xff\xfe\n", &other.as_bytes()[..]].concat(),
            [lower.as_bytes(), b"\xff\n"].concat(),
            format!("\n{other}\n{upper}\n{lower}\nend").into_bytes(),
        ];
        for a in &lines {
            for b in &lines {
                let expected = legacy(a, b.clone());
                assert_eq!(count(a, b), expected.1);
                assert_eq!(merge(a, b.clone()), expected);
            }
        }
    }

    #[test]
    fn duplicate_heavy_inputs_keep_the_first_source_spelling_in_order() {
        let mut source = Vec::new();
        let mut dest = Vec::new();
        for n in 0..700 {
            let key = format!("{:032x}\n", ((n * 263) % 317));
            source.extend_from_slice(key.as_bytes());
            if n % 4 == 0 {
                dest.extend_from_slice(key.as_bytes());
            }
        }
        let expected = legacy(&source, dest.clone());
        assert_eq!(count(&source, &dest), expected.1);
        assert!(expected.1 > 0);
        assert_eq!(merge(&source, dest), expected);
    }

    /// A portable timing check; results are for caller-owned input buffers only,
    /// not a game frame, storage latency, or the full launcher UI. Build optimized.
    #[test]
    #[ignore = "manual release-mode warm synthetic timing; temp I/O is not measured"]
    fn compare_large_manifest_counts_and_merged_bytes() {
        use std::{fmt::Write as _, hint::black_box, time::Instant};
        for (label, current_n, first, period) in [
            ("unchanged", 74_000, 0, 74_000),
            ("half-new", 74_000, 37_000, 74_000),
            ("all-new", 0, 0, 74_000),
            ("duplicate-heavy", 7_000, 0, 12_000),
        ] {
            let mut source = String::new();
            let mut current = String::new();
            for i in 0..74_000 {
                writeln!(source, "{:032x}", first + (i % period)).unwrap();
            }
            for i in 0..current_n {
                writeln!(current, "{i:032x}").unwrap();
            }
            let source = source.as_bytes();
            let current = current.as_bytes();
            let expected = legacy(source, current.to_vec());
            assert_eq!(merge(source, current.to_vec()), expected);
            assert_eq!(count(source, current), expected.1);
            for preview in [true, false] {
                let mut arms = [Vec::new(), Vec::new()];
                for i in 0..10 {
                    for old in if i % 2 == 0 {
                        [true, false]
                    } else {
                        [false, true]
                    } {
                        // The file reader gives both implementations an owned Vec;
                        // create it before the clock for both arms.
                        let bytes = black_box(current.to_vec());
                        let start = Instant::now();
                        let n = if old && preview {
                            legacy(source, bytes).1
                        } else if preview {
                            count(source, &bytes)
                        } else {
                            let (out, n) = if old {
                                legacy(source, bytes)
                            } else {
                                merge(source, bytes)
                            };
                            black_box(out);
                            n
                        };
                        let elapsed = start.elapsed();
                        assert_eq!(n, expected.1);
                        if i != 0 {
                            arms[usize::from(!old)].push(elapsed);
                        }
                    }
                }
                for arm in &mut arms {
                    arm.sort_unstable();
                }
                eprintln!(
                    "{label} {} old/new median over 9 pairs: {:?} / {:?}",
                    if preview { "preview" } else { "merge" },
                    arms[0][4],
                    arms[1][4]
                );
            }
        }
    }
}
