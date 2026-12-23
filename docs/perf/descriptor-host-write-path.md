# Descriptor host-heap write-path profiling

## Purpose

Collect a representative baseline before deciding whether to add the `write_ready` fast path or `RemakeBatch` batching to the host descriptor heap. This change adds diagnostics only; it does not change descriptor publication, locking, or remake behaviour.

## Capture

Build and run the application with the diagnostics feature:

```powershell
cargo run -p larp --release --features diagnostics
```

After warm-up, capture at least 60 seconds of a representative workload. Do not run another build, benchmark, or timing measurement concurrently. Keep the hardware, game scene, settings, build profile, and capture duration identical for comparisons.

Record the commit, GPU/driver, CPU, settings, scene, warm-up, capture duration, and the complete diagnostics log.

## Metrics

The periodic host descriptor line reports:

- **calls** — `By::Write` entries into the host-heap making path.
- **unchanged/no-force candidates** — writes where the slot's made key matches the current record and `Again::No` applies. This is an upper bound for a future lock-free ready check, not a count of guaranteed fast-path hits.
- **changed/forced** — all other writes.
- **stripe/slot waits** — contended stripe-mutex waits and waits for an ahead-slot reservation.
- **holds** — count and accumulated time from acquiring the stripe until its guard is released. Periodic counter publication runs after unlocking and does not add time to another writer's wait while this stripe is held.

The existing descriptor-record diagnostics report remake frequency. Compare it with the write counts and the measured wait/hold time; do not infer a benefit from the candidate ratio alone.

## Decision gate

- Consider a `write_ready` fast path only if unchanged/no-force candidates are frequent and the measured write wait is material. Any implementation must preserve the ready-publication and reservation ordering; the current relaxed made-key alone is not a safe publication signal.
- Consider `RemakeBatch` only if remakes are frequent enough to matter and profiling confirms repeated compatible SRV creation within the same remake workload.
- If the measured wait and remake costs are negligible, keep the simpler current path.

## Status and next step

The diagnostics counters are implemented behind the `diagnostics` feature. `cargo test -p larp-gpu --features diagnostics --lib descriptor::host` passed (79 passed, 3 ignored), and `cargo check -p larp-gpu --lib` passed without the feature. No representative in-game baseline has been captured yet, so the performance impact and whether either optimization is warranted remain **unverified**. The next step is to run the diagnostics build in a representative game session, attach the log and environment details, then decide from the measured data before changing the hot path.
