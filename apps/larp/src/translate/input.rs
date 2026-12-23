//! Large files with neither shader-container marker need not be held in RAM.
//! A marker is only a hint: the ordinary parser still decides every positive.

use std::io::{self, Read, Seek};

const BLOCK: usize = 64 * 1024;
const OVERLAP: usize = 3;
const PROBE_AT: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Probe {
    bytes: Vec<u8>,
}

pub(super) struct Input {
    /// Whole file for packed inputs; raw-only inputs may omit a verified marker-free prefix.
    pub(super) candidate: Option<Vec<u8>>,
    /// Bytes actually returned by reads, including a replay of a skipped prefix.
    pub(super) bytes_read: u64,
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "shader input grew beyond the size limit",
    )
}

fn finish(
    reader: &mut impl Read,
    prefix: &[u8],
    skipped: u64,
    length: u64,
    limit: u64,
    read: u64,
) -> io::Result<Input> {
    let have = skipped + prefix.len() as u64;
    let mut data = Vec::new();
    if length >= PROBE_AT {
        // Only reserve on a marker, and never trust a large or stale length blindly.
        // Leave one spare byte for the EOF probe at an exact power of two.
        let hint = length.saturating_sub(skipped).min(32 << 20) as usize + 1;
        data.try_reserve_exact(hint).map_err(io::Error::other)?;
    }
    data.extend_from_slice(prefix);
    let more = reader
        .take((limit - have).saturating_add(1))
        .read_to_end(&mut data)? as u64;
    if skipped + data.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(Input {
        candidate: Some(data),
        bytes_read: read + more,
    })
}

impl Probe {
    pub(super) fn read(
        &mut self,
        mut reader: impl Read + Seek,
        length: u64,
        limit: u64,
    ) -> io::Result<Input> {
        if length > limit {
            return Err(too_large());
        }
        // Tiny input is the usual single-shader case. No preflight or scratch allocation.
        if length < PROBE_AT {
            return finish(&mut reader, &[], 0, length, limit, 0);
        }
        self.bytes.resize(BLOCK + OVERLAP, 0);
        let mut carry = 0;
        let mut read = 0u64;
        loop {
            let end = carry + (limit - read).saturating_add(1).min(BLOCK as u64) as usize;
            let n = match reader.read(&mut self.bytes[carry..end]) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if n == 0 {
                return Ok(Input {
                    candidate: None,
                    bytes_read: read,
                });
            }
            read += n as u64;
            if read > limit {
                return Err(too_large());
            }
            let bytes = &self.bytes[..carry + n];
            let packed = memchr::memmem::find(bytes, larp_game::sgd5::MAGIC).is_some();
            if packed || memchr::memmem::find(bytes, b"DXBC").is_some() {
                let skipped = read - bytes.len() as u64;
                if skipped == 0 {
                    return finish(&mut reader, bytes, 0, length, limit, read);
                }
                let mut consumed = read;
                if !packed {
                    // Nothing before this (overlapping) slice started a raw container.
                    // As long as the remaining file has no SGD5 marker, the raw scanner
                    // sees exactly the same ordered containers and needs no skipped bytes.
                    let suffix = finish(&mut reader, bytes, skipped, length, limit, read)?;
                    if !suffix.candidate.as_deref().is_some_and(|tail| {
                        memchr::memmem::find(tail, larp_game::sgd5::MAGIC).is_some()
                    }) {
                        return Ok(suffix);
                    }
                    consumed = suffix.bytes_read;
                }
                // Packed records may precede the SGD5 marker, including anywhere in
                // the skipped prefix. Re-read from the same handle, not a path or stale offsets.
                reader.rewind()?;
                return finish(&mut reader, &[], 0, length, limit, consumed);
            }
            carry = bytes.len().min(OVERLAP);
            let start = bytes.len() - carry;
            self.bytes.copy_within(start..start + carry, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn large_negative_uses_bounded_reusable_probe_and_reads_once() {
        let data = vec![b'X'; PROBE_AT as usize + 11];
        let mut probe = Probe::default();
        for _ in 0..2 {
            let input = probe
                .read(Cursor::new(&data), data.len() as u64, data.len() as u64)
                .unwrap();
            assert!(input.candidate.is_none());
            assert_eq!(input.bytes_read, data.len() as u64);
            assert_eq!(probe.bytes.len(), BLOCK + OVERLAP);
        }
    }

    #[test]
    fn early_and_split_late_markers_retain_exact_file_and_report_rereads() {
        let mut data = vec![b'X'; PROBE_AT as usize];
        let size = data.len() as u64;
        let mut probe = Probe::default();
        for marker in [*b"DXBC", *b"SGD5"] {
            for at in [
                0,
                BLOCK - 3,
                BLOCK - 2,
                BLOCK - 1,
                3 * BLOCK + 5,
                size as usize - 4,
            ] {
                data[at..at + 4].copy_from_slice(&marker);
                let found = probe.read(Cursor::new(&data), size, size).unwrap();
                let part = found.candidate.unwrap();
                if marker == *b"DXBC" && at >= BLOCK - 3 {
                    let offset = memchr::memmem::find(&part, b"DXBC").unwrap();
                    assert_eq!(&part[offset..], &data[at..]);
                    assert_eq!(found.bytes_read, size);
                } else {
                    assert_eq!(part, data);
                    assert_eq!(
                        found.bytes_read,
                        if at == 0 {
                            size
                        } else {
                            size + (at + 4).div_ceil(BLOCK) as u64 * BLOCK as u64
                        }
                    );
                }
                data[at..at + 4].fill(b'X');
            }
        }
    }

    #[test]
    fn short_reads_keep_split_marker_and_first_error_does_not_disappear() {
        struct Short {
            data: Cursor<Vec<u8>>,
            interrupted: bool,
        }
        impl Read for Short {
            fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let n = to.len().min(1);
                self.data.read(&mut to[..n])
            }
        }
        impl Seek for Short {
            fn seek(&mut self, at: io::SeekFrom) -> io::Result<u64> {
                self.data.seek(at)
            }
        }
        let bytes = b"xDXBCtail";
        let reader = Short {
            data: Cursor::new(bytes.to_vec()),
            interrupted: false,
        };
        let found = Probe::default().read(reader, PROBE_AT, PROBE_AT).unwrap();
        assert_eq!(found.candidate.as_deref(), Some(&bytes[1..]));
        assert_eq!(found.bytes_read, bytes.len() as u64);
    }

    #[test]
    fn late_sgd5_after_a_late_raw_shader_retains_earlier_packed_records() {
        let mut bytes = vec![b'X'; PROBE_AT as usize];
        let size = bytes.len() as u64;
        bytes[7..11].copy_from_slice(&[0xe7, 0xdc, 0x0d, 0]);
        bytes[BLOCK + 14..BLOCK + 18].copy_from_slice(b"DXBC");
        bytes[3 * BLOCK + 12..3 * BLOCK + 16].copy_from_slice(b"SGD5");
        let found = Probe::default()
            .read(Cursor::new(&bytes), size, size)
            .unwrap();
        assert_eq!(found.candidate.as_deref(), Some(bytes.as_slice()));
        assert_eq!(found.bytes_read, size * 2);
    }

    #[test]
    fn failed_replay_is_not_mistaken_for_an_empty_input() {
        struct NoReplay(Cursor<Vec<u8>>);
        impl Read for NoReplay {
            fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
                self.0.read(to)
            }
        }
        impl Seek for NoReplay {
            fn seek(&mut self, _: io::SeekFrom) -> io::Result<u64> {
                Err(io::Error::other("failed to revisit the same file"))
            }
        }
        let mut bytes = vec![b'X'; PROBE_AT as usize];
        bytes[3 * BLOCK..3 * BLOCK + 4].copy_from_slice(b"SGD5");
        let found = Probe::default().read(NoReplay(Cursor::new(bytes)), PROBE_AT, PROBE_AT);
        assert!(matches!(found,Err(e) if e.kind()==io::ErrorKind::Other));
    }

    #[test]
    fn checks_growth_for_both_probe_and_replay_and_small_inputs() {
        let size = PROBE_AT as usize;
        let mut bytes = vec![b'X'; size + 1];
        for marker in [None, Some(0), Some(3 * BLOCK)] {
            if let Some(at) = marker {
                bytes[at..at + 4].copy_from_slice(b"DXBC");
            }
            assert!(
                Probe::default()
                    .read(Cursor::new(&bytes), size as u64, size as u64)
                    .is_err()
            );
            if let Some(at) = marker {
                bytes[at..at + 4].fill(b'X');
            }
        }
        assert!(Probe::default().read(Cursor::new(b"12345"), 4, 4).is_err());
        let mut probe = Probe::default();
        assert_eq!(
            probe
                .read(Cursor::new(b"hi"), 2, 2)
                .unwrap()
                .candidate
                .unwrap(),
            b"hi"
        );
        assert!(probe.bytes.is_empty());
    }
}
