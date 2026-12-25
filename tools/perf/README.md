# CPU profile and live-metrics tools (Windows)

Two helpers for questions the frame line and `LARP_CARD_TIMES` cannot answer: which threads and
functions of `larp.exe` use the CPU, and what the GPU engines, threads and memory do while the game
runs. Nothing here changes larp's code, settings or caches. For log parsing and A/B runs see
`tools/frame-report/` and `tools/measure/`.

| Tool | What it does |
|---|---|
| `profile-larp-cpu.ps1` | Records a CPU sampling profile of the running `larp.exe` with [samply](https://github.com/mstange/samply) for a fixed time, then converts it with `samply import`. Asks for one administrator prompt (ETW), which runs `profile-larp-cpu-elevated.ps1`. |
| `profile-summary/` | Standalone Rust crate: the busiest threads of a samply profile and their hottest functions by self and inclusive CPU time, weighted by `threadCPUDelta`, filtered by process name. |
| `capture-larp-metrics.ps1` | While the game runs, every second: `nvidia-smi`, GPU engine utilisation of `larp.exe` by engine type (3D / Compute / Copy), commit and hard faults, per-core CPU and per-thread CPU of `larp.exe`, into CSV. |

## CPU profile

Tested with samply 0.13.1. `samply import --unstable-presymbolicate` is, by its name, not a stable
interface: if a newer samply changes it, install that version. It may fetch and cache symbols
outside the output folder (samply's own symbol cache). Install Windows Performance Toolkit
and put its `xperf.exe` on PATH for samply recording.

```powershell
cargo install samply --version 0.13.1 --locked
cargo build --release --locked --manifest-path tools\perf\profile-summary\Cargo.toml
# in the world, in a heavy scene:
powershell -File tools\perf\profile-larp-cpu.ps1 -DurationS 60 -OutDir .\larp-profile\candidate
tools\perf\profile-summary\target\release\profile-summary.exe .\larp-profile\candidate\larp-cpu.json.gz 6 25 larp
```

-OutDir must be a new directory; existing paths are rejected rather than overwritten. The raw
ETL is retained when recording or import fails and is deleted only after a successful,
non-empty conversion unless -KeepEtl is passed. The elevated recorder explicitly imports the
Windows EventTracingManagement module to inspect and stop only its own kernel session.
- `samply record -p <pid>` on Windows ignores its duration and waits for Ctrl+C, and keeps the
  "NT Kernel Logger" session and its `.kernel.etl` growing until then (7 GB in 6 minutes here). The
  elevated script therefore stops, after `-DurationS`, the samply it started (by process id, no
  other) and its kernel session, then the trace is converted with `samply import`.
- **The "NT Kernel Logger" is one session for the whole system.** The script stops it only when it
  is provably this run's: it must log to this run's `larp-cpu.kernel.etl`, in a folder the run
  requires to be new. The file is read with `Get-EtwTraceSession`, whose `LocalFilePath` does not
  depend on the Windows language. If another tool holds the session before, during or after the
  recording (WPR/xperf, another profiler, a vendor or anti-cheat tool), it is left running and
  `samply-record.log` reports a skipped or incomplete trace. If a session is still visible after
  a failed capture, the recorder logs its file and tells you how to stop it once ownership is verified.
  The rule is in `kernel-session.ps1`;
  `tests\kernel-session.Tests.ps1` replays those races with fakes (no elevation, no real session):
  `powershell -NoProfile -ExecutionPolicy Bypass -File tools\perf\tests\kernel-session.Tests.ps1`.
- `-ProcessId` picks the process when more than one matches (default: the largest `larp`).
- `-RateHz` is passed on to xperf, which sets the system-wide sampling interval until something
  changes it again. The default, 1000, is Windows' own 1 ms.
- If the recording is interrupted (Ctrl+C or an error in the elevated window), the script still
  stops the samply it started and its own kernel session, and keeps the ETL. If the window was
  closed before it could, the parent prints how to stop a session that still logs to this run's
  file.
- The elevated script is a file of this repository and gets its paths as `-File` parameters: no
  path is pasted into script text, so a folder name with an apostrophe is only a name.
- An ETW import samples every thread of the system, sleeping ones too. `profile-summary` weights by
  `threadCPUDelta` (CPU time actually used) and filters by process name, so idle threads do not
  dominate. Its figures are therefore weight units, not a number of samples. The first delta of a
  thread is left out, as the format asks. A sample whose delta is null was not measured: it is not
  counted, and the output says how many there were. A profile without `threadCPUDelta` counts each
  sample's `weight`, or 1.
- `profile-summary` decodes one thread at a time from the file, so its memory is about the file's
  size plus one thread. Its tests
  (`cargo test --locked`) pin the self/inclusive accounting on a small fixture.
- Function names need the build's `larp.pdb` next to its `larp.exe` (a local `cargo build` has it;
  packaged builds do not, and may show `larp.pdb+0x...`).

## Live metrics

```powershell
powershell -File tools\perf\capture-larp-metrics.ps1 -DurationS 90 -OutDir .\larp-capture\baseline
# a second card, or PresentMon outside PATH:
powershell -File tools\perf\capture-larp-metrics.ps1 -GpuIndex 1 -PresentMon C:\Tools\PresentMon-2.3.0-x64.exe
```

-OutDir must be a new directory; existing paths are rejected so previous CSV captures are not
overwritten. If the game exits or capture fails early, the script stops the PresentMon process
it started.
- Task Manager's "GPU %" is the busiest single engine. The per-engine split shows whether the 3D
  engine is really saturated, and `nvidia-smi` power and clocks next to it show whether it is
  computing or waiting (e.g. 3D engine 92% busy at 100 W of a 170 W limit, no throttle reason).
- `nvidia-smi` reads the card `-GpuIndex` (default 0; `nvidia-smi -L` lists them).
- Memory, CPU and the GPU engines come from the locale-independent WMI performance classes,
  because `Get-Counter` paths are localized on non-English Windows (`\GPU Engine(*)` fails on a
  German or Portuguese one).
- If `nvidia-smi` fails (a driver reset, a wrong `-GpuIndex`), the script says so once and leaves
  its columns out. `-ProcessId` picks the process when more than one matches.
- PresentMon (a 2.x console build, which takes `--process_id` / `--output_file`) runs alongside
  when given with `-PresentMon` or when `PresentMon.exe` is on `PATH`; it is not downloaded.
  **PresentMon needs an elevated prompt or membership of the Performance Log Users group**; the
  rest of the script needs no admin. Without it PresentMon exits at once, and the script says so.
  It also warns when `presentmon.csv` is missing or empty at the end. `--stop_existing_session`
  clears a PresentMon session that an earlier, stopped capture left behind.
- `system.csv` has the union of every sample's columns: a GPU engine first seen later gets its
  column, written blank for the samples before it.
