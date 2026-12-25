# analyze.py: a redacted report of one measurement run

For offline resource-limit request and readback metadata, see [resource profiles](RESOURCE_PROFILES.md). That companion does not enforce limits or launch a game.

`analyze.py` reads the files one `Measure-Scene.ps1` run writes (`<tag>.summary.json`,
`<tag>.presentmon.csv`, `<tag>.log`; the capture scripts, from larpcity/larp#664, are not on `main`) and needs nothing else: Python 3.10+, standard
library only, no title, GPU or PresentMon.

`analyze.py` (optional, Python 3.10+, standard library only) checks one run's evidence and writes a redacted
`<tag>.report.json` (schema `larp-measure-report@1`, see `report.schema.json`) plus a short `<tag>.summary.md`
that is safe to review before attaching. It never starts the title and never parses or runs a game file. The
identity hashes (`--game`, `--save`, ...) read the whole files you name, locally; only their SHA-256 digests go into
the report.

If you plan to share a Windows capture, run `analyze.py` on the PC that recorded it.
`host.cpu` and `host.ram_bytes` describe the PC running the analyzer. Copying the same
three input files to another PC can therefore change those fields while the captured frame
times stay the same. For a log you received from someone else, its startup `cpu` line
names the original processor. The first number on its `memory` line gives physical RAM
in whole MiB. The later commit-limit number includes the page file.
`host.gpu` and `host.driver` come from the log's `gpu` line, so they name the card larp ran
on and its driver even on another PC (NVIDIA's public driver number when the line gives one).
Only for an older log without that line does the analyzer fall back to `nvidia-smi`.

```powershell
python tools\measure\analyze.py --summary measure-out\main-1.summary.json `
  --scene-id town --measure-sec 300 --presentmon-exit 0 `
  --game D:\game\<title>.exe --save D:\larp-measure\data\<title id>\saves\<save> `
  --presentmon C:\tools\PresentMon.exe
```

The CSV and log are inferred beside the summary (`--csv` / `--log` override). PresentMon v2 (`TimeInMs` /
`CPUStartTimeInMs` / `CPUStartTime`), v1 (`TimeInSeconds`) and older CSVs are all read; without a usable time
column the duration is the sum of the frame gaps. When both the summary and the CSV give a duration,
the report uses the shorter one to check how much of the requested window was captured. Exit code and `status`:

- **pass (0)** — summary `valid`, usable PresentMon capture, recognized log, no crash or device removal,
  log not stale, full timing versus `--measure-sec`.
- **fail (1)** — a confirmed crash or GPU device removal in the log or exit code.
- **inconclusive (2)** — the evidence does not support a verdict: unreadable/invalid summary, black/menu
  run, missing or unusable CSV/log, unknown or stale log, incomplete timing, non-zero PresentMon exit.

Usernames, absolute paths, hostnames, e-mails and IPs are stripped from the report; version fields and
hashes are kept. Metrics are observations, not gates. Tests: `python -m unittest discover -s tools/measure/tests -v`.

## Compare two measurement reports

analyze.py writes one redacted report per run. Use compare.py to compare baseline and candidate reports and flag differences in game, save, host, or PresentMon identity:

    python tools\measure\compare.py measure-out\before.report.json measure-out\after.report.json --threshold-percent 5

The command writes after.report.compare.json and after.report.compare.md. Frame-time and hitch metrics are lower-is-better; FPS is higher-is-better. VRAM and working-set deltas are reported as resource observations and do not determine the performance verdict. Configuration differences are listed as warnings. A scene, game, save, host, or PresentMon identity mismatch, or a requested/captured duration difference over 5%, makes the result inconclusive unless --allow-mismatch is explicitly supplied. Add --fail-on-regression to return exit code 3 when a comparable run regresses beyond the threshold.

## Memory-pressure correlation

**sample_memory.py** records the running process's private bytes and working set together with
system commit headroom, available physical memory, page-in rates, and disk-read counters.
It uses Windows' English PDH counter API, so its CSV headers stay stable on localized Windows
installations. Python 3.10+ and Windows 10+ are required.

Get the PID of the intended larp.exe process from Task Manager's **Details** tab, then capture
during the same run as the log:

```powershell
python tools/measure/sample_memory.py --pid 12345 --duration-sec 300 --interval-ms 1000 --out measure-out/run.memory.csv
python tools/measure/correlate_memory.py path/to/play.log measure-out/run.memory.csv --window-seconds 2 --output measure-out/run.memory.correlation.json
```

The sampler also writes a .summary.json beside the CSV. The correlator redacts log messages
before writing JSON and attaches only the nearest sample inside the requested time window.
Missing counters and out-of-window samples remain null; they are never treated as zero.

## Memory-pressure A/B comparison

`compare_memory.py before.summary.json after.summary.json` produces a Markdown comparison; add `--json` for machine-readable output. It warns when either capture covers less than 90% of its requested sampling window, even when both captures are equally incomplete, and separately warns when relative coverage differs by more than 10%. A complete 300-second capture at a 1,000 ms interval has about 300 samples; two samples cover only about 0.7% and are not a usable A/B pair.

For `correlate_memory.py`, standard PDH/PerfMon CSV input recognizes English counter names and the German names covered
by the regression fixture. Other translated headers are not inferred; if no supported names
match, the file is rejected with a collection hint. Use sample_memory.py on other localized
Windows installations for its stable, language-independent schema. PDH's recorded Windows
timezone bias is honored; other CSVs with naive local timestamps require an explicit
--timezone-offset such as +03:00.


## GPU engine and memory sampling (Windows)

sample_gpu.py records per-process GPU engine utilization and dedicated/shared GPU memory through the English Windows PDH API. It does not use NVML or `nvidia-smi`, does not require elevation, and only observes an already-running process.

```powershell
$larpPid = (Get-Process larp).Id
python tools/measure/sample_gpu.py --pid $larpPid --duration-sec 300 --interval-ms 1000 --out ..\..\Temp\run.gpu.jsonl
```

The command writes JSONL samples and a sibling `run.gpu.summary.json` file. Each sample contains the target PID, adapter LUID, engine type/index utilization, and per-adapter dedicated/shared process memory. LUID identifies the adapter; keep engine types and indices separate rather than summing them, since a process can expose multiple engines of the same type.

The first engine-utilization sample is intentionally `null` because PDH needs an elapsed interval to calculate utilization; process-memory counters can be populated immediately. Missing or invalid counters remain `null` and are never treated as zero. Check `pdh_collection_status` and `pdh_array_errors` when a capture has gaps.

This is GPU activity/memory telemetry, not a frame-time profiler. Pair it with PresentMon or the in-game frame report for A/B runs, and keep scene, quality settings, duration, and sample interval identical between runs. The sampler does not launch or control the game.


## Fixed-budget VRAM evidence receipt (offline)

For an opt-in constrained Windows run, retain the existing `analyze.py`
report, `play.log`, GPU JSONL + its summary, and host memory CSV + its
summary. `vram_receipt.py` joins those existing sources in the **same scored UTC
window** and writes a separate `larp-vram-evidence@1` JSON sidecar
(`vram_receipt.schema.json`). It neither runs the game nor modifies existing
reports, captures, settings, resource limits or the pacing receipt. A caller
must verify the selected game process remained the same process throughout
the capture (PID alone cannot detect reuse), that the selected adapter was
the game's adapter, and that the actual scene/settings/visuals match. Keep
private captures and receipt inputs outside the source checkout.

Use the capture window from `route_bench.py`'s per-run `capture_start` /
`capture_end` or the two valid scored laps of the built-in
[benchmark route](../../docs/benchmark-route.md). For the built-in downtown
route use the timestamp of warm-up lap 1's end and the timestamp of
`result of laps 2 to 3`; a run that logs `no result:` is not valid. Start both
existing memory samplers before that window and keep them running through
its end, on the same UTC clock. The report's PresentMon duration must cover
the declared scored duration, but PresentMon's relative clock is not used as
a UTC origin by this validator. Retain the independent raw frame samples for
pacing analysis and the actual run boundaries.

Extend a copy of the receipt described in
[frame-report/PACING.md](../frame-report/PACING.md) with a top-level `vram`
object. Its existing `run_id`, `binary_sha256`, `effective` and `treatment`
fields are reused, with all effective settings filled in. Use the actual
source commit of the binary (from its build receipt, **not** whichever
checkout happens to be current). The original analyzer report must have
positive-length valid capture evidence, the same binary digest, GPU/driver/
CPU/OS identity, and game, save and settings hashes (see `analyze.py --game`,
`--save` and `--settings`). Example `vram` block (replace all values):

```json
{
  "vram": {
    "version": 1,
    "source_commit": "<full build commit SHA>",
    "pid": 12345,
    "adapter_luid": "0x00000000:0x0000b2fb",
    "scene_id": "downtown",
    "capture_start_utc": "2026-01-01T12:05:00Z",
    "capture_end_utc": "2026-01-01T12:15:40Z",
    "source_sha256": {
      "report": "<sha256 of run.report.json>",
      "gpu_jsonl": "<sha256 of run.gpu.jsonl>",
      "gpu_summary": "<sha256 of run.gpu.summary.json>",
      "memory_csv": "<sha256 of run.memory.csv>",
      "memory_summary": "<sha256 of run.memory.summary.json>"
    }
  }
}
```

On Windows use `Get-FileHash -Algorithm SHA256` for the digests (record
lowercase hex), or use any equivalent local SHA-256 tool. The report already
binds the raw log's digest and the source frame capture. Do not copy a
receipt from another run or identify an adapter by a guessed GPU index.

Validate without starting a game:

```powershell
python tools/measure/vram_receipt.py --receipt measure-out/run.receipt.json `
  --report measure-out/run.report.json --log measure-out/run.log `
  --gpu-jsonl measure-out/run.gpu.jsonl --gpu-summary measure-out/run.gpu.summary.json `
  --memory-csv measure-out/run.memory.csv --memory-summary measure-out/run.memory.summary.json `
  --out measure-out/run.vram-evidence.json
```

The example paths are local captures, not repository files. A new output
file is required. Exit 0 (`available`) means the selected evidence is
bound, not an FPS, visual or physical-residency verdict. Exit 2
(`inconclusive`) gives a reason and no numeric metrics. Raw file digests,
sample count and summary consistency, one PID and adapter LUID, and actual
scored-window coverage must match. Both samplers must bracket the scored
window, provide at least 90% of expected observations, and have no in-window
gap over two nominal sampling intervals. Missing memory counters, ambiguous
multi-adapter observations, unproved budgets, failed/incomplete scored laps,
or inconsistent sources fail closed. Scored windows must last 20–86400
seconds; sample intervals must be <=10 seconds. The offline inputs are
bounded (64 MiB per raw file, 100000 rows, 256 KiB per GPU JSONL row, 2 MiB
per metadata JSON). Collect a suitably bounded fresh capture instead of
editing or trimming failed evidence.

### Resource profile and scope

| Profile | Requested and effective limits | Enforcement and evidence |
|---|---|---|
| Unrestricted | No explicit limits; use the game's and card's ordinary policies. | Measure separately with the existing analysis tools; this strict fixed-budget sidecar intentionally does not declare unrestricted runs equivalent. |
| Fixed example (small-card scenario) | Explicit `--card-budget 4096 --stream-budget 2000` MiB; retain the same quality, resolution, RT, FG, cache, save and route in both arms. | The startup log must show the explicit card budget and title pool lowered by `--stream-budget`; this validator rejects elastic/automatic pool budgets and any scored local DXGI budget below the explicit card cap. The layer uses the lower of its cap and the advisory DXGI budget. This is **not** a hard physical VRAM quota or an equivalent 4 GiB device. |
| CPU worker/affinity/quota | Record requested and effective worker count/affinity or CPU quota separately, when used. | Workers limit one pool, affinity restricts eligible processors, and a CPU-time quota constrains CPU service. This validator establishes none of these. |
| RAM limits | Record requested and effective limits and mechanism, when used. | Windows Job Object process memory limits constrain committed virtual memory, not working-set residency. Linux cgroup v2 memory.max accounts cgroup memory, including file cache, not solely private process bytes. This validator applies neither mechanism. |

The sidecar records the requested and effective explicit layer/pool ceilings
separately from these observed families. Never add, subtract or substitute
them for one another:

- local/nonlocal `DXGI CurrentUsage` and `Budget` from complete log report
  windows (MiB), not an all-process physical-card counter;
- Windows PDH dedicated/shared per-process adapter memory (bytes), not a
  direct physical-residency measurement. The GPU summary must identify the
  PDH process-memory counters; a separate sampler's
  IDXGIAdapter3::QueryVideoMemoryInfo returns the calling process's scope,
  not the game's, even if its output labels use the game's PID or LUID;
- Windows host working set/private bytes and physical availability/system
  commit headroom (bytes). Paging/disk signals, if needed, remain in the
  existing memory sampler and correlation tools. The Linux sampler uses a
  different schema and is not accepted as Windows PDH evidence.

Reported min/median/max are **sampled observations**, not an interpolation
or a true instantaneous peak between polls. The output includes all input
digests and an effective-configuration digest; the receipt's non-budget
effective settings and build commit remain caller-supplied, not proof of
runtime state.

For a VRAM optimization compare at least three independent matched runs of
each arm in alternating order. Require available sidecars for each and the
same effective digest, comparable duration, hardware/driver, saved game,
visual quality and cache warmth. The treatment label is the intended
difference, not a way to silently change quality or budgets. Compare
per-run medians and ranges for GPU local/dedicated use **and** GPU shared,
host private/working set and system commit headroom; also inspect actual
frame interval p95/p99/1% low and base-texture stability. A lower sampled
dedicated usage with higher shared/host backing or a timing/visual regression
is not automatically a win. This is a supplemental evidence check, not an
automatic merge or release gate. Follow
[performance evidence rules](../../docs/agents/performance.md). No OS quota
is created or enforced by the sidecar.

Synthetic tests (including the existing report and sampler formats) run
with `python -m unittest discover -s tools/measure/tests -v`; no game, GPU,
PresentMon, OS quota or timing assertion is needed.
