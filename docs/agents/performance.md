# Performance-First Engineering

## Objective

Maximize verified product impact. Prefer runtime performance, memory efficiency, reliability, and user-visible improvements over administrative throughput. A code change that removes a real defect or bottleneck is the primary deliverable; tracking, comments, reports, and documentation support that work but do not replace it.

## Prioritization

Rank candidate work by expected impact, confidence in the diagnosis, breadth of affected workloads, implementation cost, and regression risk. Prefer broad, repeatable wins over isolated best-case gains. A useful heuristic is:

`priority = impact * confidence * reach / (cost * risk)`

Use the heuristic to compare tasks, not as a source of fabricated precision. When work is blocked by permissions, missing artifacts, unavailable hardware, an external dependency, or another agent actively working on the same item, record the exact blocker and next actionable step, then move to the highest-value unblocked task. Do not bypass ownership or repository rules. Do not let investigation continue indefinitely without a concrete decision.

## Measurement Before Optimization

1. Identify a reproducible workload and a measurable bottleneck. Profile before guessing whenever profiling is feasible.
2. Capture a baseline before changing code. State the optimization hypothesis and choose success metrics in advance.
3. Compare before/after using the same build configuration, hardware, scene/workload, settings, warm-up, and measurement procedure.
4. Choose metrics that match the claim:
   - For function-level hot-path changes, use a focused benchmark or ignored test described in `hot-paths.md`. Report throughput, latency, CPU time, or other measurements relevant to that function; do not require FPS or frame-time metrics for work that cannot affect frame pacing.
   - For whole-game frame-rate or pacing claims, report average FPS, frame-time percentiles, and 1% lows, plus relevant CPU/GPU timings.
   - For memory, bandwidth, or allocation claims, report the corresponding resource metrics.
5. Record hardware, build/commit, commands, sample count, and variance where available. Repeat runs enough to distinguish a real change from noise.
6. Run relevant correctness tests and representative regression workloads. A faster result that breaks correctness or worsens important workloads is not a win.

Never claim an FPS, latency, memory, or reliability improvement without measurements that support it. If hardware, artifacts, or a benchmark environment are unavailable, label impact as unverified. Estimates and theoretical upper bounds must never be presented as measured results.

## Validation and Reporting

Use `pull-requests.md` for PR descriptions and `verifying.md` for verification summaries. Include the measurement method, workload, build/hardware, and result relevant to the claim; explicitly label unavailable measurements as unverified. Do not introduce a second mandatory report template or require metrics unrelated to the claim.
