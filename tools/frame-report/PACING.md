# Raw host-present pacing comparison

`pacing_compare.py` is an offline companion to `zone_trace.py`: it reads only the explicitly supplied `LARP_ZONE_TRACE` JSONL, does not launch a game, download a benchmark, scan a cache, or change settings. Python 3.9+ standard library. The consecutive-frame interval change metric and incomplete-evidence policy are adapted from Vodka VIrage by skuzadev: `63ae05627b2e414693879fa0466c08b630581687`, `eb79f9bfdbada1795750f3264470bb2463a7ac2e` (GPL-3.0). LARP's frame IDs and final summary/cap replace VIrage's QPC/swapchain CSV validation.

Single capture: `python pacing_compare.py capture.jsonl`. Use `--start-frame N --end-frame M` to select an inclusive steady-state frame-ID window; choose a scene/camera segment that remains steady across the entire window, because matching frame IDs do not guarantee matching route position when A/B arms run at different speeds. The first selected frame is only the left boundary, so its cross-boundary interval is excluded. Without these options the whole capture is analyzed. It reports frame ms p50/p95/p99/p99.9 and maximum (nearest rank), observed interval FPS estimate, >50/100 ms hitches per minute, median and linearly interpolated p95 absolute changes between consecutive frame intervals, number of pairs and strict >10 ms jump share. This is the layer's host Present interval, **not displayed/scanout FPS**. Generated vs rendered vs displayed frames must not be conflated. Adjacent IDs only, no sorting, interpolation across gaps, or inference from 5-second aggregate FPS. Missing/invalid intervals, duplicate/regressive IDs anywhere in the trace, gaps inside the selected window, writer drop, inconsistent summary, capped/unsealed capture, or a requested range that is not fully present are incomplete; gaps outside an explicitly selected window do not affect its metrics; available samples remain diagnostic, not comparable. Values outside 1 ns–11.6 days per interval are invalid to keep finite numeric output. The first selected frame has no in-window interval by definition.

Compare two independent captures: `python pacing_compare.py a.jsonl b.jsonl --start-frame 3000 --end-frame 12000 --base-receipt a-receipt.json --candidate-receipt b-receipt.json`. The same inclusive frame-ID range is applied to both captures and bound into both receipts; differing ranges or a receipt for another range suppress the delta. A receipt is caller-supplied metadata, not trusted evidence of the applied settings; it binds a specific trace digest, selected frame range, binary digest, independent run ID, and a required `treatment` label describing the one intentional A/B difference. Example (replace *all* values with actual effective settings and full lowercase SHA256):

```json
{
  "trace_sha256": "sha256 of exact file",
  "binary_sha256": "sha256 of executable",
  "run_id": "same-scene-A1",
  "basis": "larp-host-present-interval",
  "treatment": "LARP_FRAME_WAITABLE_TIMER=0",
  "frame_range": {"start": 3000, "end": 12000},
  "effective": {
    "scene": "same route and camera",
    "window": "complete steady capture, same duration",
    "hardware": "CPU/GPU/RAM/OS/power/display",
    "driver": "exact driver/runtime",
    "build_profile": "same profile and diagnostics settings",
    "output_resolution": "1920x1080",
    "render_resolution": "1280x720",
    "console_profile": "Series S",
    "quality": "exact texture/detail/density/draw settings",
    "rt": "off",
    "upscaler": "DLSS quality, actual preset",
    "frame_generation": "off",
    "frame_generator": "none",
    "frame_cap": "60 fps",
    "vsync": "off",
    "cache_state": "equally warm, no shader misses",
    "card_budget_mib": 4096,
    "stream_budget_mib": 2000
  }
}
```

For the candidate receipt, use the same frame_range and effective settings, a distinct run_id, and treatment LARP_FRAME_WAITABLE_TIMER=1. All effective fields, including any extra keys, must match; unknown/default/auto placeholders fail closed. The required top-level `treatment` label is the one intentional difference (for example `LARP_FRAME_WAITABLE_TIMER=0` versus `LARP_FRAME_WAITABLE_TIMER=1`); it is reported but is not part of the effective-configuration match. Same binary and same treatment is an A/A `matched-control`; same binary with a different treatment is an A/B `matched-receipts` comparison. The `frame_range` receipt field must match the selected inclusive range; omit the CLI range to analyze the full trace and leave both range bounds null. Memory budgets must be positive effective MiB, not automatic placeholders. A matched comparison additionally needs at least 30 observed intervals and 5 seconds in each selected window. Observed interval duration must differ by no more than the greater of 1 second or 10% of the shorter capture; frame counts need not match because FPS may differ. This is a minimum evidence check, not a recommended benchmark duration. Same binary with the same treatment can provide an independent matched-control A/A repeat, never a candidate speedup. Identical trace/digest/run, mismatch or incomplete data suppresses numerical comparison and exits 2, printing individual diagnostics. `matched-receipts` is not a pass/fail release gate: repeat each arm at least three times, alternate order, compare medians/spread, independently verify scene/settings/cache warmth and visuals, no background compilation or debug configuration differences. Do not silently lower quality or enable FG in one arm. The tool does not verify physical scanout or actual GPU/display hardware and does not seal a capture.

Tests: `python -m unittest test_pacing_compare.py` from this folder; synthetic in-memory traces only.
