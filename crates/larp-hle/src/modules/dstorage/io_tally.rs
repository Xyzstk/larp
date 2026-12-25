//! Logical DirectStorage file I/O, not block-device traffic.
use std::io;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Asset,
    /// Sector-rounded bytes returned during the existing uncached inflate retry.
    AssetUncachedRetry,
    StoreRecord,
}

/// Per logical read; no atomics, allocations or locks inside its syscall loop.
#[derive(Default)]
pub(super) struct ReadTally {
    #[cfg(any(feature = "diagnostics", test))]
    bytes: u64,
    #[cfg(any(feature = "diagnostics", test))]
    calls: u64,
}

impl ReadTally {
    pub(super) fn read(
        &mut self,
        buffer: &mut [u8],
        read: impl FnOnce(&mut [u8]) -> io::Result<usize>,
    ) -> io::Result<usize> {
        #[cfg(any(feature = "diagnostics", test))]
        let requested = buffer.len();
        let result = read(buffer);
        #[cfg(any(feature = "diagnostics", test))]
        {
            self.calls = self.calls.saturating_add(1);
            if let Ok(n) = result
                && n <= requested
            {
                self.bytes = self.bytes.saturating_add(n as u64);
            }
        }
        result
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (u64, u64) {
        (self.calls, self.bytes)
    }
}

/// Clocks and totals are compiled out without diagnostics.
pub(super) fn measure<T, E>(
    kind: Kind,
    run: impl FnOnce(&mut ReadTally) -> Result<T, E>,
) -> Result<T, E> {
    measure_with(kind, run, Result::is_err)
}

/// Same accounting for the existing best-effort uncached read loop.
pub(super) fn measure_optional<T>(
    kind: Kind,
    run: impl FnOnce(&mut ReadTally) -> Option<T>,
) -> Option<T> {
    measure_with(kind, run, Option::is_none)
}

fn measure_with<T>(
    _kind: Kind,
    run: impl FnOnce(&mut ReadTally) -> T,
    _failed: impl FnOnce(&T) -> bool,
) -> T {
    let mut tally = ReadTally::default();
    #[cfg(feature = "diagnostics")]
    let start = std::time::Instant::now();
    let result = run(&mut tally);
    #[cfg(feature = "diagnostics")]
    on::add(_kind, tally, _failed(&result), start.elapsed());
    result
}

#[cfg(feature = "diagnostics")]
pub(super) use on::report;

#[cfg(feature = "diagnostics")]
mod on {
    use super::{Kind, ReadTally};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Duration;

    struct Counters {
        reads: AtomicU64,
        calls: AtomicU64,
        failed: AtomicU64,
        bytes: AtomicU64,
        ns: AtomicU64,
    }

    impl Counters {
        const fn new() -> Self {
            Self {
                reads: AtomicU64::new(0),
                calls: AtomicU64::new(0),
                failed: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                ns: AtomicU64::new(0),
            }
        }
    }

    static ASSET: Counters = Counters::new();
    static ASSET_UNCACHED_RETRY: Counters = Counters::new();
    static STORE_RECORD: Counters = Counters::new();

    pub(super) fn add(kind: Kind, tally: ReadTally, failed: bool, wall: Duration) {
        if tally.calls == 0 {
            return;
        }
        let counters = match kind {
            Kind::Asset => &ASSET,
            Kind::AssetUncachedRetry => &ASSET_UNCACHED_RETRY,
            Kind::StoreRecord => &STORE_RECORD,
        };
        counters.reads.fetch_add(1, Relaxed);
        counters.calls.fetch_add(tally.calls, Relaxed);
        counters.failed.fetch_add(u64::from(failed), Relaxed);
        counters.bytes.fetch_add(tally.bytes, Relaxed);
        counters
            .ns
            .fetch_add(wall.as_nanos().min(u128::from(u64::MAX)) as u64, Relaxed);
    }

    // Independent atomic deltas are approximate at the report boundary.
    pub(in super::super) fn report() {
        for (kind, counters) in [
            ("asset source", &ASSET),
            ("asset uncached retry (sector-rounded)", &ASSET_UNCACHED_RETRY),
            ("decoded store record", &STORE_RECORD),
        ] {
            let reads = counters.reads.swap(0, Relaxed);
            let calls = counters.calls.swap(0, Relaxed);
            let failed = counters.failed.swap(0, Relaxed);
            let bytes = counters.bytes.swap(0, Relaxed);
            let ns = counters.ns.swap(0, Relaxed);
            if reads | calls | failed | bytes | ns != 0 {
                tracing::debug!(
                    "dstorage file reads: {kind}, {reads} read loops ({failed} failed), \
                     {calls} read calls, {bytes} bytes returned, {:.2} ms summed read-loop wall \
                     (includes OS cache hits and retries, not physical disk wait)",
                    ns as f64 / 1e6,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_bytes_returned_without_changing_the_read_result() {
        let mut tally = ReadTally::default();
        let mut buf = [0; 8];
        assert_eq!(tally.counts(), (0, 0));
        assert_eq!(tally.read(&mut buf, |_| Ok(3)).unwrap(), 3);
        assert!(
            tally
                .read(&mut buf, |_| Err(io::ErrorKind::Interrupted.into()))
                .is_err()
        );
        assert_eq!(tally.read(&mut buf[3..], |_| Ok(2)).unwrap(), 2);
        assert_eq!(tally.read(&mut buf[5..], |_| Ok(0)).unwrap(), 0);
        assert_eq!(tally.read(&mut buf[5..], |_| Ok(9)).unwrap(), 9);
        assert_eq!(tally.counts(), (5, 5));
    }
}
