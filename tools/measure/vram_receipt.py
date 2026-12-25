#!/usr/bin/env python3
"""Bind a fixed-budget scored window to existing GPU, host and log evidence.

Offline validation only: "available" means the supplied evidence is bound and
covered, not that residency, rendering, effective settings or performance
were independently verified. Existing measure-report and pacing receipts stay
unchanged; add the optional vram block described in ANALYZE.md.
"""
from __future__ import annotations

import argparse
import csv
from datetime import timedelta
import hashlib
import io
import itertools
import json
import math
from pathlib import Path
import re
import statistics
import sys

import analyze
import sample_gpu
import sample_memory

# Use the same timestamp and complete-window rules as the existing scene runner.
FRAME_REPORT = Path(__file__).resolve().parents[1] / "frame-report"
if str(FRAME_REPORT) not in sys.path:
    sys.path.insert(0, str(FRAME_REPORT))
from frame_report import _logical_lines, timestamp, windows  # noqa: E402
from pacing_compare import MATCH  # noqa: E402
from route_bench import complete_rows  # noqa: E402

SCHEMA = "larp-vram-evidence@1"
SHA = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
LUID = re.compile(r"0x[0-9a-f]{1,8}:0x[0-9a-f]{1,8}")
RUN_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")
MAX_META_BYTES = 2 * 1024 * 1024
MAX_RAW_BYTES = 64 * 1024 * 1024
MAX_ROWS = 100_000
MAX_ROW_BYTES = 256 * 1024
MIN_WINDOW_SECONDS = 20
MIN_SAMPLE_SHARE = 0.90
HOST_FIELDS = ("process_private_bytes", "process_working_set_bytes",
               "physical_available_bytes", "commit_headroom_bytes")
DXGI_FIELDS = ("vram_used_mb", "vram_budget_mb", "shared_used_mb", "shared_budget_mb")
CARD_LIMIT = re.compile(r"card memory: budget (\d+) MB \(--card-budget\);")
STREAM_LIMIT = re.compile(r"streamed memory: the title's pool budget lowered from \d+ MB to (\d+) MB \(--stream-budget\)")
SOURCE_NAMES = ("report", "gpu_jsonl", "gpu_summary", "memory_csv", "memory_summary")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def number(value, *, positive=False):
    return (type(value) in (int, float) and math.isfinite(value)
            and (value > 0 if positive else value >= 0))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read_bounded(path, label, limit):
    try:
        with path.open("rb") as source:
            data = source.read(limit + 1)
    except OSError as exc:
        raise ValueError(f"{label}: cannot read source") from exc
    require(len(data) <= limit, f"{label}: exceeds offline size limit")
    return data


def unique_object(pairs):
    out = {}
    for key, value in pairs:
        require(key not in out, "duplicate JSON key")
        out[key] = value
    return out


def reject_constant(_value):
    raise ValueError("nonfinite JSON value")


def json_object(data, label):
    try:
        value = json.loads(data, object_pairs_hook=unique_object, parse_constant=reject_constant)
        require(type(value) is dict, "expected JSON object")
        return value
    except (ValueError, UnicodeError, RecursionError) as exc:
        raise ValueError(f"{label}: invalid JSON object ({exc})") from exc


def matched_data(path, label, expected, limit=MAX_RAW_BYTES):
    require(type(expected) is str and SHA.fullmatch(expected), f"{label}: missing source digest")
    data = read_bounded(path, label, limit)
    require(digest(data) == expected, f"{label}: source digest mismatch")
    return data


def sample_summary(summary, schema, pid, count, label):
    require(summary.get("schema") == schema, f"{label}: incompatible summary schema")
    require(type(summary.get("pid")) is int and summary["pid"] == pid,
            f"{label}: summary PID mismatch")
    metrics = summary.get("metrics")
    require(type(metrics) is dict and type(metrics.get("samples")) is int
            and metrics["samples"] == count, f"{label}: summary sample count mismatch")
    interval = summary.get("interval_ms")
    require(type(interval) is int and 0 < interval <= 10_000,
            f"{label}: invalid sampling interval")
    return interval / 1000


def select_samples(rows, start, end, interval, label):
    """Select samples in a scored window; no interpolation or extrapolation."""
    instants = [row[0] for row in rows]
    require(all(b > a for a, b in zip(instants, instants[1:])),
            f"{label}: non-increasing sample timestamps")
    selected = [row for row in rows if start <= row[0] <= end]
    duration = (end - start).total_seconds()
    expected = math.floor(duration / interval)
    require(len(selected) >= max(3, math.ceil(expected * MIN_SAMPLE_SHARE)),
            f"{label}: insufficient samples in scored window")
    require(instants[0] <= start and instants[-1] >= end,
            f"{label}: raw capture does not bracket the scored window")
    slack = timedelta(seconds=2 * interval)
    require(selected[0][0] - start <= slack and end - selected[-1][0] <= slack,
            f"{label}: missing scored-window boundary samples")
    require(all(b[0] - a[0] <= slack for a, b in zip(selected, selected[1:])),
            f"{label}: gap in scored window")
    return selected


def check_summary_clock(summary, rows, interval, label):
    started = timestamp(summary.get("started_utc", ""))
    first, last = rows[0][0], rows[-1][0]
    slack = 2 * interval
    require(0 <= (first - started).total_seconds() <= slack, f"{label}: start timestamp mismatch")
    requested = summary.get("duration_sec_requested")
    require(number(requested, positive=True), f"{label}: invalid requested duration")
    actual = summary.get("duration_sec_actual", requested)
    require(number(actual, positive=True) and abs((last - started).total_seconds() - actual) <= slack
            and actual >= requested - slack, f"{label}: incomplete or inconsistent capture duration")


def stats(values):
    return {"samples": len(values), "min": min(values), "median": statistics.median(values),
            "max": max(values)}


def gpu_observations(data, summary, start, end, pid, luid):
    rows = []
    with io.BytesIO(data) as source:
        for i in range(MAX_ROWS + 1):
            line = source.readline(MAX_ROW_BYTES + 1)
            if not line:
                break
            require(i < MAX_ROWS and len(line) <= MAX_ROW_BYTES, "GPU JSONL: capture exceeds row limit")
            raw = json_object(line, "GPU JSONL")
            require(type(raw.get("pid")) is int and raw["pid"] == pid,
                    "GPU JSONL: row PID mismatch")
            at = timestamp(raw.get("timestamp_utc", ""))
            rows.append((at, raw))
    interval = sample_summary(summary, "larp-gpu-telemetry@1", pid, len(rows), "GPU")
    # The producer's counter inventory attests the measurement basis. A separate
    # DXGI QueryVideoMemoryInfo process measures its own scope, even when it
    # records the game's PID/LUID as labels; it is not PDH process memory.
    counters = summary.get("available_counters")
    require(type(counters) is list and all(type(counter) is dict for counter in counters),
            "GPU: missing PDH counter inventory")
    for kind in ("dedicated_bytes", "shared_bytes"):
        require(sum(counter.get("kind") == "memory" and counter.get("memory_kind") == kind
                    for counter in counters) == 1, "GPU: missing or ambiguous PDH process memory counters")
    selected = select_samples(rows, start, end, interval, "GPU")
    check_summary_clock(summary, rows, interval, "GPU")
    computed = sample_gpu.summarize([raw for _, raw in rows])
    require(json.dumps(summary["metrics"], sort_keys=True, allow_nan=False)
            == json.dumps(computed, sort_keys=True, allow_nan=False),
            "GPU: summary metrics differ from raw samples")
    dedicated, shared = [], []
    for _, row in selected:
        require("pdh_collection_status" in row and row["pdh_collection_status"] is None
                and row.get("pdh_array_errors") == [], "GPU: PDH error in scored window")
        memory, engines = row.get("memory"), row.get("engines")
        require(type(memory) is list and len(memory) == 1 and type(memory[0]) is dict
                and memory[0].get("luid") == luid, "GPU: missing or ambiguous adapter LUID")
        require(type(engines) is list and all(type(e) is dict and e.get("luid") == luid for e in engines),
                "GPU: another/unknown adapter in engine samples")
        for field, values in (("dedicated_bytes", dedicated), ("shared_bytes", shared)):
            value = memory[0].get(field)
            require(type(value) is int and 0 <= value < 2**64, f"GPU: missing or invalid {field}")
            values.append(value)
    return {"basis": "Windows PDH per-process adapter memory", "pid": pid, "luid": luid,
            "interval_ms": round(interval * 1000), "selected_samples": len(selected),
            "dedicated_bytes": stats(dedicated), "shared_bytes": stats(shared)}


def memory_observations(data, summary, start, end, pid):
    rows = []
    reader = csv.DictReader(io.StringIO(data.decode("utf-8-sig"), newline=""))
    fields = reader.fieldnames or []
    require(len(fields) == len(set(fields)) and {"timestamp_utc", "pid", *HOST_FIELDS} <= set(fields),
            "host memory CSV: missing or duplicate columns")
    for row in reader:
        require(len(rows) < MAX_ROWS and None not in row and row.get("pid") == str(pid),
                "host memory CSV: invalid row or PID mismatch")
        at = timestamp(row.get("timestamp_utc", ""))
        rows.append((at, row))
    interval = sample_summary(summary, "larp-memory-pressure@1", pid, len(rows), "host memory")
    selected = select_samples(rows, start, end, interval, "host memory")
    check_summary_clock(summary, rows, interval, "host memory")

    def bytes_value(row, field):
        raw = row.get(field)
        require(type(raw) is str and raw.isascii() and raw.isdecimal() and len(raw) <= 20,
                f"host memory: missing or invalid {field}")
        value = int(raw)
        require(value < 2**64, f"host memory: invalid {field}")
        return value

    typed = [{field: bytes_value(row, field) for field in HOST_FIELDS} for _, row in rows]
    recomputed = sample_memory.summarize(typed)
    for field in ("peak_process_working_set_mib", "peak_process_private_mib",
                  "min_physical_available_mib", "min_commit_headroom_mib"):
        require(summary["metrics"].get(field) == recomputed[field],
                "host memory: summary metrics differ from raw samples")
    observations = {field: stats([bytes_value(row, field) for _, row in selected])
                    for field in HOST_FIELDS}
    return {"basis": "Windows process/system memory sampler", "pid": pid,
            "interval_ms": round(interval * 1000), "selected_samples": len(selected), **observations}


def scored_route(text, start, end):
    """For the in-title downtown route, bind only its two valid scored laps."""
    marker = "bench route: downtown:"
    route = [line for _, line in _logical_lines(io.StringIO(text)) if marker in line]
    if not route:
        return "caller-marked UTC window"
    require(not any("no result:" in line for line in route), "log: benchmark route has no result")
    laps = {}
    for n in (1, 2, 3):
        prefix = f"{marker} lap {n}:"
        found = [line for line in route if prefix in line]
        require(len(found) == 1, "log: missing or repeated benchmark lap")
        require(n == 1 or "does not count" not in found[0], "log: scored benchmark lap does not count")
        laps[n] = found[0]
    results = [line for line in route if f"{marker} result of laps 2 to 3:" in line]
    require(len(results) == 1, "log: missing or repeated scored benchmark result")
    left = timestamp(laps[1].split(maxsplit=1)[0])
    right = timestamp(results[0].split(maxsplit=1)[0])
    require(abs((left - start).total_seconds()) <= 1 and abs((right - end).total_seconds()) <= 1,
            "log: receipt window is not the scored benchmark laps")
    return "downtown scored laps 2-3"


def log_observations(data, start, end, card_mib, stream_mib):
    # Same BOM rule as frame_report.log_encoding, but use the bytes whose
    # digest was already verified rather than reopen the file.
    encoding = "utf-16" if data[:2] in (b"\xff\xfe", b"\xfe\xff") else "utf-8-sig"
    text = data.decode(encoding)
    route_basis = scored_route(text, start, end)
    # The explicit limits in the startup log are evidence of the requested cap.
    # The observed local DXGI budget must also never be below that cap.
    require({int(n) for n in CARD_LIMIT.findall(text)} == {card_mib},
            "log: explicit card budget not established")
    require({int(n) for n in STREAM_LIMIT.findall(text)} == {stream_mib}
            and "the pool's budget may rise" not in text, "log: fixed stream budget not established")
    rows = list(itertools.islice(windows(io.StringIO(text)), MAX_ROWS + 1))
    require(len(rows) <= MAX_ROWS, "log: capture exceeds row limit")
    # windows() intentionally omits incomplete presentation reports. A long
    # subsequent frame can explain a missing time interval but cannot prove
    # an explicitly emitted incomplete report had a DXGI observation.
    markers = []
    for _, line in _logical_lines(io.StringIO(text)):
        if "times between presents over " in line:
            at = timestamp(line.split(maxsplit=1)[0])
            if start <= at <= end:
                require(len(markers) < MAX_ROWS, "log: capture exceeds marker limit")
                markers.append(at)
    parsed = [timestamp(row["utc"]) for row in rows
              if start <= timestamp(row["utc"]) <= end]
    require(markers == parsed, "log: incomplete or ambiguous presentation marker")
    selected = complete_rows(rows, start, end, min_draws=1)
    # complete_rows excludes the window that crosses the left boundary. Count
    # coverage using the preceding presentation marker, rather than inventing
    # frame intervals or treating the first selected endpoint as its start.
    first_index = next(i for i, row in enumerate(rows) if row is selected[0])
    left = timestamp(rows[first_index - 1]["utc"])
    right = timestamp(selected[-1]["utc"])
    require((right - left).total_seconds() >= (end - start).total_seconds() * MIN_SAMPLE_SHARE,
            "log: incomplete scored-window coverage")
    for row in selected:
        require(all(number(row.get(field)) for field in DXGI_FIELDS),
                "log: missing DXGI memory observation")
        require(row["vram_budget_mb"] >= card_mib, "log: local DXGI budget below fixed card cap")
    return {"basis": "LARP log DXGI local/nonlocal CurrentUsage and Budget (MiB)",
            "route_basis": route_basis, "selected_windows": len(selected),
            **{field: stats([row[field] for row in selected]) for field in DXGI_FIELDS}}


def validate(receipt_path, paths):
    receipt_data = read_bounded(receipt_path, "receipt", MAX_META_BYTES)
    receipt = json_object(receipt_data, "receipt")
    require(type(receipt.get("run_id")) is str and RUN_ID.fullmatch(receipt["run_id"]), "missing independent run ID")
    binary = receipt.get("binary_sha256")
    require(type(binary) is str and SHA.fullmatch(binary), "missing binary digest")
    effective = receipt.get("effective")
    require(type(effective) is dict and MATCH <= effective.keys(), "missing effective settings")
    budgets = ("card_budget_mib", "stream_budget_mib")
    require(all(type(effective.get(k)) is int and effective[k] > 0 for k in budgets),
            "missing effective memory budgets")
    require(all(type(effective.get(k)) is str and effective[k].strip().lower() not in ("", "auto", "unknown", "default")
                for k in MATCH - set(budgets)), "unknown effective setting")
    treatment = receipt.get("treatment")
    require(type(treatment) is str and len(treatment) <= 256 and "\n" not in treatment and "\r" not in treatment
            and treatment.strip().lower() not in ("", "auto", "unknown", "default"),
            "missing or invalid treatment description")
    vram = receipt.get("vram")
    require(type(vram) is dict and type(vram.get("version")) is int and vram["version"] == 1,
            "missing VRAM receipt block")
    commit = vram.get("source_commit")
    require(type(commit) is str and COMMIT.fullmatch(commit), "missing source commit")
    pid, luid = vram.get("pid"), vram.get("adapter_luid")
    require(type(pid) is int and pid > 0, "missing capture PID")
    require(type(luid) is str and LUID.fullmatch(luid), "missing exact adapter LUID")
    start = timestamp(vram.get("capture_start_utc", ""))
    end = timestamp(vram.get("capture_end_utc", ""))
    duration = (end - start).total_seconds()
    require(MIN_WINDOW_SECONDS <= duration <= 86_400, "invalid scored-window duration")
    source = vram.get("source_sha256")
    require(type(source) is dict and set(source) == set(SOURCE_NAMES), "missing source digests")
    report = json_object(matched_data(paths["report"], "report", source["report"], MAX_META_BYTES), "report")
    require(report.get("schema") == "larp-measure-report@1" and report.get("status") == "pass",
            "report: missing complete measurement report")
    identity, capture = report.get("identity"), report.get("capture")
    require(type(identity) is dict and identity.get("larp_sha256") == binary, "report: binary digest mismatch")
    require(all(type(identity.get(k)) is str and SHA.fullmatch(identity[k])
                for k in ("game_sha256", "save_sha256", "settings_sha256")),
            "report: missing workload identity digests")
    hardware = report.get("host")
    require(type(hardware) is dict and all(type(hardware.get(k)) is str
                and hardware[k].strip().lower() not in ("", "unknown", "n/a", "none")
                for k in ("gpu", "driver", "cpu", "os")), "report: missing recorded hardware identity")
    require(type(capture) is dict and capture.get("valid") is True
            and number(capture.get("seconds"), positive=True)
            and abs(capture["seconds"] - duration) <= max(1, duration * 0.05),
            "report: scored duration mismatch")
    require(type(vram.get("scene_id")) is str and vram["scene_id"].strip()
            and vram["scene_id"] == report.get("scene_id"), "report: scene identity mismatch")
    report_source = report.get("source")
    require(type(report_source) is dict, "report: missing source digests")
    gpu_summary = json_object(matched_data(paths["gpu_summary"], "GPU summary", source["gpu_summary"], MAX_META_BYTES),
                              "GPU summary")
    gpu = gpu_observations(matched_data(paths["gpu_jsonl"], "GPU JSONL", source["gpu_jsonl"]),
                           gpu_summary, start, end, pid, luid)
    memory_summary = json_object(matched_data(paths["memory_summary"], "host memory summary",
                                               source["memory_summary"], MAX_META_BYTES), "host memory summary")
    host = memory_observations(matched_data(paths["memory_csv"], "host memory CSV", source["memory_csv"]),
                               memory_summary, start, end, pid)
    dxgi = log_observations(matched_data(paths["log"], "log", report_source.get("log_sha256")),
                            start, end, effective[budgets[0]], effective[budgets[1]])
    return {"schema": SCHEMA, "status": "available", "run_id": receipt["run_id"],
            "binary_sha256": binary, "source_commit": commit, "treatment": analyze.redact(treatment),
            "effective_sha256": digest(json.dumps(effective, sort_keys=True, allow_nan=False).encode("utf-8")),
            "card_budget_mib": effective[budgets[0]], "stream_budget_mib": effective[budgets[1]],
            "resource_profile": {
                "profile": "fixed explicit LARP budgets",
                "card_requested_mib": effective[budgets[0]],
                "card_effective_layer_ceiling_mib": effective[budgets[0]],
                "stream_requested_mib": effective[budgets[1]],
                "stream_effective_pool_ceiling_mib": effective[budgets[1]],
                "card_enforcement": "LARP layer uses lower of explicit ceiling and advisory DXGI budget",
                "stream_enforcement": "explicit title streaming pool ceiling, not a process RAM cap",
                "hard_physical_vram_limit": False,
                "cpu_ram_quota": "not established by this sidecar",
            },
            "capture_start_utc": start.isoformat(), "capture_end_utc": end.isoformat(),
            "source_sha256": {**source, "log": report_source["log_sha256"], "receipt": digest(receipt_data)},
            "gpu_process_memory": gpu, "host_memory": host, "dxgi_log_memory": dxgi}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--receipt", required=True, type=Path)
    for name in (*SOURCE_NAMES, "log"):
        parser.add_argument("--" + name.replace("_", "-"), required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path, help="new sidecar JSON; never overwrite")
    args = parser.parse_args(argv)
    try:
        paths = {name: getattr(args, name) for name in (*SOURCE_NAMES, "log")}
        result = validate(args.receipt, paths)
    except (ValueError, TypeError, KeyError, OverflowError, RecursionError, csv.Error, OSError) as exc:
        result = {"schema": SCHEMA, "status": "inconclusive", "reason": analyze.redact(str(exc))}
    try:
        with args.out.open("x", encoding="utf-8", newline="\n") as out:
            json.dump(result, out, indent=2, allow_nan=False)
            out.write("\n")
    except (OSError, ValueError):
        print("VRAM receipt: cannot create new output", file=sys.stderr)
        return 2
    print("VRAM receipt: " + result["status"])
    return 0 if result["status"] == "available" else 2


if __name__ == "__main__":
    sys.exit(main())
