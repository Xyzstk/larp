# Compare frame timing windows

## Check the capture tools first

```powershell
python tools/frame-report/diagnostics_preflight.py --executable target/diag/larp.exe
```

It prints as JSON whether Windows Performance Recorder and Analyzer,
PresentMon and a Windows debugger are there, and whether the executable has
its symbol file (`.pdb`) beside it. It only looks: it starts no program and no
capture. Tools are searched on `PATH`; give the path of any other one, for
example `--presentmon C:\tools\PresentMon-x64.exe`. With `--require wpr
--require pdb` it ends with exit code 2 when one of them is missing.

A symbol file that is there may still belong to another build, and a recorder
that is there may still need administrator rights to record.

## Local zone traces

Run a diagnostics build with `LARP_ZONE_TRACE=run.jsonl` to replace that
file with one JSON object per presented frame and an orderly-exit summary.
For per-draw and per-list details also set `LARP_TRACY_FINE=1`. Use matching
settings for both runs. To print summaries to stderr only, set
`LARP_ZONE_TRACE=1`.

For JSONL file output only, optionally set `LARP_ZONE_TRACE_MAX_BYTES`
(at least 128 bytes) and/or `LARP_ZONE_TRACE_MAX_SECONDS` (1–86400 seconds
from when the writer receives its first record, including idle time afterward).
Unset or 0 disables each cap. A bad value disables the capture rather than
opening an unexpectedly unbounded file. At either cap the recorder stops,
leaves complete lines, and writes a terminal `cap` record with a reason and
the number of saved frames. The report then uses saved frames only. An
in-progress OS write cannot be interrupted, and actual I/O failures may leave
no terminal record. Console-only summaries are unaffected.

    python zone_trace.py run.jsonl --top 20 --hitches 3
    python zone_trace.py --compare base.jsonl candidate.jsonl

To follow a trace while the game writes it:

    python zone_live.py run.jsonl --threshold-ms 33.3 --top 3

It prints each new frame at or above the threshold with its longest zones, and
one line every two seconds. Records written before it started are skipped. It
ends with the trace's `cap` record, after `--seconds`, or at Ctrl+C. A long
zone shows where time went in that interval, not why.

Self time excludes nested zones. Total time includes them. CPU time is
charged when a zone closes and GPU time when its timestamps are read back.
Parallel threads and queues can overlap. The report groups like names and
keeps separate threads (by `tid` and name) and queue rows distinct. Hitches
include every site and plot. Compare reports candidate minus base in self
milliseconds per frame across aggregate CPU and each GPU queue.

Frames are written one present late. Each record's `frame` is the recorder's
interval number. An optional `present_frame` is the application's present-call
number that closed that interval, not a DXGI success count or the owner of all
CPU and GPU work reported in the interval. Older readers can ignore it.

Means use the summary when available, including late worker batches, the
unfinished tail, frames dropped by the bounded writer (`dropped_frames`), and
invalid GPU timestamp batches discarded from capture (`rejected_gpu_spans`). Percentiles use recorded frames only
(nearest rank, absent zones count as zero). The first present can lack a frame
time. A worker publishes on its next zone completion after a frame change or
on thread exit. Shutdown collects the calling thread and published results.
Still-private samples on other live threads and a writer blocked past the
250 ms shutdown budget can leave an incomplete trace.

## Presentation logs

For repeated launches, [reuse a locally warmed benchmark snapshot](warm-snapshot.md).

Run with Python 3.9 or newer. Give the log, a start (inclusive), an end
(exclusive) and a new output stem. Use the same scene and settings for each run.

    python frame_report.py run.log 2026-01-01T09:00:00-03:00 2026-01-01T12:02:00Z sample
    python -m unittest

This example selects two minutes starting at noon UTC. Both boundaries and
the presentation summary timestamps must include `Z` or a numeric offset
such as `+05:30`. Log timestamps may have up to six fractional digits. The
start and end also accept the seven fractional digits that PowerShell writes
with `[DateTime]::UtcNow.ToString('o')`, preserving the exact boundaries. The
tool compares instants in UTC and writes UTC timestamps ending in `Z`.
It rejects missing offsets, invalid timestamps and empty or reversed intervals.

The CSV keeps individual reports, selected by the timestamp of the presentation
summary. The JSON reports two frame rates:

- `fps` uses the host's logged `ms/frame`, rounded to 0.1 ms. The tool weights
  this value by each report's frame count before converting to FPS. Since
  larpcity/larp#2039 (`399096496` on `main`), the host logs the
  average over the whole reporting window. Earlier builds logged the last
  one-second sample in each window.
- `present_fps` divides the number of measured present intervals
  (`present_frames`) by their combined duration in seconds, using the
  microsecond totals directly. Only reports with a positive `total interval`
  count toward `present_frames`. Reports with a missing or zero total still
  contribute to `fps`. Without usable totals, `present_frames` is zero and
  `present_fps` is null.

For example, 60 intervals spanning exactly one second give `present_fps` of
60.00. A logged average of 16.7 ms/frame gives `fps` of 59.88 for that window.
The JSON also gives the median of window P95 values and the largest reported
interval. A full-run P95 cannot be reconstructed from window percentiles.
Boundaries select whole reports.

Compare `interval_change_p95_ms` in the CSV when two windows have similar FPS
but one looks less smooth. It is the 95th percentile of the absolute difference
between consecutive title-present intervals in that window, in milliseconds.
The JSON gives the median of these window P95s and the number of windows with
a measurement. Older logs without the change statistic leave it blank.
These timings describe title presents; display scanout and generated frames
need a separate measurement.

The frame summary reports `gpu_wait_ms`, the host time blocked waiting for the
GPU per frame. It can round to 0.0 while the GPU continues working.
`gpu_busy_pct` estimates the share of time at least one monitored queue had
work queued. Both come from the standard frame summary and do not require
`LARP_CARD_TIMES`.
The JSON summary reports frame-weighted means and unweighted window
distribution (`median_window_gpu_wait_ms`, `p95_window_gpu_wait_ms`,
`peak_window_gpu_wait_ms`, and equivalent `gpu_busy_pct` fields). CSV retains
each window value.

Detailed queue-timing columns need `LARP_CARD_TIMES=1` and a matching frame
count. The logger lists only the heaviest zones. A missing metric stays
unknown and coverage counts reports containing each metric. Queue waits may
overlap.

Use a separate run with `LARP_CARD_TIMES` unset to measure normal FPS. In
one RTX 2060 SUPER test, enabling GPU timestamps in the same scene raised
frame time from about 41 ms to 61–64 ms. The cost can vary with the work
being measured. Keep the switch the same across runs when comparing FPS or
frame time. Measurements and settings are in larpcity/larp#4172.

When the log includes the card-memory summary, the CSV also records per-window
VRAM and shared GPU-memory use and budgets. The JSON reports peak VRAM and
shared-memory use, their peak budget percentages, and per-field coverage.

## Diagnostic host-device pool snapshots

A diagnostics build with the `larp_gpu::hostmem` debug target enabled logs
`host memory account: ` followed by a `larp-hostmem-account@1` JSON object at
the existing host-memory report cadence (about every 30 seconds; default
release/info logging does not emit it). Keep the same log filter and build
in each diagnostic A/B arm. There is no extra look at DXGI or the allocator;
the numeric line uses the same readings as the human account line. Retain the
raw timestamped log and only select complete objects within the scored UTC
window. The optional `hostmem_account` object in `frame_report.py`'s existing JSON
summary retains those exact complete byte-valued snapshots with their UTC
timestamps in the requested inclusive/exclusive window. The reader accepts
the producer's timestamped DEBUG target and raw indented JSON continuations;
hard-wrapped/corrupt numbers or partial objects are not reconstructed. Use raw
logs. Older captures without selected markers keep the same output format,
and the frame-window CSV and existing pacing metrics are unchanged.

`sampled_only` means the records cover the nominal 30 s cadence hint without
detected missing/corrupt records; it never certifies continuous coverage.
`incomplete` indicates malformed/unbound or non-increasing records, fewer
samples than the nominal floor of duration / 30 s, or a gap including window
edges over 60 s. Valid sparse observations remain diagnostic. Coverage includes
the selected sample count and largest gap, not an interpolated trace.
Present windows and these account snapshots have different cadences; do not
interpolate a missing snapshot or infer a true instantaneous peak.

All numeric memory fields are integer **bytes**:

- `pool_bytes_card_pc` uses stable untranslated pool keys, with one
  `[card, pc]` pair for every pool including zero. These counters represent
  tagged committed/whole-heap allocations and pieces, including allocations
  waiting for their last reference or resource destruction; they are not live
  title payload or measured resident bytes.
- `heap_free_bytes_card_pc` is accounted free heap capacity. The
  `streamed_heap_free_bytes` is a subset of its card value. The
  `streamed_allocator` is the same allocator's heap/taken sample already
  included in streamed pool/free counters, or null before it is initialized.
  `kept_mip_bytes` is a separately sampled subset of streamed textures, not
  another allocation. Do not add these subsets again.
- `dxgi` gives the local/nonlocal budget and current usage sampled for the
  human account line, or null if unavailable. DXGI observations and allocation
  accounting are not interchangeable. The human report's difference between
  the two is not an authoritative driver-owned allocation count.
- `untagged_objects_since_start` is a cumulative number of objects whose
  private-data accounting tag was refused, not bytes. Sampling across
  atomics, the streamed allocator, and DXGI is not a single synchronized
  residency snapshot. A nonzero untagged count makes the account incomplete.

No field asserts immediately reclaimable or fence-releasable bytes; inspect
pool-specific lifetime evidence separately. This optional JSON block does
not supply a frame-window metric or a new comparison verdict. The existing
route runner and whole-run analyzer are otherwise unchanged; no global
pressure policy is introduced.

## Compare host-memory captures

`memory_ab.py` compares two timestamped `memory.csv` files, such as those
produced by the host-memory sampler. It reports medians and tail/boundary
values for private commit, the sampler's resident-memory field, available physical RAM,
system commit headroom, optional host-allocation counters, and paging counters when present:

```powershell
python memory_ab.py before-memory.csv after-memory.csv --json comparison.json
```

The files are compared as independent captures; timestamps are validated and
used to report each capture's duration, not treated as synchronized events.
A positive delta means the after-run value is larger. Private commit is not
pagefile I/O, and the report deliberately does not infer paging without
paging-specific counters or an ETW/WPR trace. The JSON output is created only
when the destination does not already exist.

## Run a paired scene comparison

On POSIX, `route_bench.py` runs a user-supplied launcher in baseline, candidate,
candidate, baseline order for each scene. Give it two executables and a new
output directory.

    python tools/frame-report/route_bench.py /outside/bench/scenes.json /outside/builds/baseline.exe /outside/builds/candidate.exe /outside/bench/results

Keep scene configurations, launcher adapters, runtime state, logs, and reports
outside the source checkout.

A minimal local configuration looks like this.

    {
      "command": ["/absolute/path/to/launch-scene", "{binary}", "{snapshot}", "{log}"],
      "scenes": [
        {
          "name": "interior",
          "snapshot": "snapshots/interior",
          "input_script": "input/interior.txt",
          "start_pattern": "checkpoint ready",
          "duration": 60,
          "settle": 5,
          "min_draws": 100
        }
      ]
    }

The launcher receives the binary and the scene's optional snapshot path.
Restore the same save, settings, and cache state in an isolated runtime before
each launch. The runner passes an optional input script through
`LARP_INPUT_SCRIPT`. Launchers that translate host paths must map it into the
runtime. The runner owns each launcher's process group. An adapter that starts
a separate scope or session must clean up that scope when the runner signals it.

The launcher can write the timestamped Larp log on stdout or to the `{log}`
path. It must emit or expose a timestamped line that matches `start_pattern`
once the scene is ready. Optional scene fields include `args` (extra arguments),
`startup_timeout` (180 s by default), `shutdown_timeout` (8 s from SIGTERM
before forced termination) and `reject_pattern` (a log event that
invalidates the run). The other argument placeholders are `{scene}`, `{output}`
(the per-run directory) and `{input_script}`. Scene file paths are relative to
the JSON file. Use `--blocks` for multiple A/B/B/A blocks per scene.

The runner waits for completed presentation reports, drops windows that
straddle the measurement boundaries, and rejects incomplete runs and
reports below the scene's draw threshold. A draw threshold cannot verify
that the camera followed the intended route. Check the same landmarks, settings,
and rendering in both builds. Each run keeps its raw log and JSON summary.
The comparison JSON records both binary hashes, all attempts, and per-arm
means. A rejected run keeps its reason and logs. The runner attempts the
remaining trials and exits with status 1 if it rejected any run. Only complete
A/B/B/A blocks contribute to the means or paired deltas. Each delta subtracts
the mean of the two baseline runs from the mean of the two candidate runs.
The report gives the minimum, maximum and count of available block deltas per
metric. Window p95 and p99 medians summarize the logged windows.
