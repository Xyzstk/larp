#!/usr/bin/env python3
"""Sample per-process GPU engine utilization and GPU memory on Windows.

Uses English PDH counters rather than NVML/nvidia-smi. It observes an already
running process and never starts, stops, or controls the target.
Windows 10+; Python 3.10+; standard library only.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import re
import sys
import time
from collections import defaultdict
from ctypes import wintypes
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

PDH_FMT_DOUBLE = 0x00000200
PDH_FMT_LARGE = 0x00000400
PDH_CSTATUS_VALID_DATA = 0
PDH_CSTATUS_NEW_DATA = 1
PDH_MORE_DATA = 0x800007D2
PDH_CSTATUS_NO_OBJECT = 0x800007D0
PDH_CSTATUS_NO_INSTANCE = 0x800007D1

GPU_ENGINE_PATH = r"\GPU Engine(*)\Utilization Percentage"
GPU_DEDICATED_PATH = r"\GPU Process Memory(*)\Dedicated Usage"
GPU_SHARED_PATH = r"\GPU Process Memory(*)\Shared Usage"

_PID_RE = re.compile(r"(?:^|[_(])pid_(\d+)(?:_|[)])", re.IGNORECASE)
_LUID_RE = re.compile(r"(?:^|_)luid_(0x[0-9a-f]+)_(0x[0-9a-f]+)(?:_|$)", re.IGNORECASE)
_ENGINE_RE = re.compile(r"(?:^|_)eng_(\d+)(?:_|$)", re.IGNORECASE)
_ENGINE_TYPE_RE = re.compile(r"(?:^|_)engtype_([^_]+)(?:_|$)", re.IGNORECASE)


class _PDH_VALUE(ctypes.Union):
    _fields_ = [
        ("longValue", ctypes.c_long),
        ("doubleValue", ctypes.c_double),
        ("largeValue", ctypes.c_longlong),
        ("ansiStringValue", ctypes.c_char_p),
        ("wideStringValue", wintypes.LPWSTR),
    ]


class PDH_FMT_COUNTERVALUE(ctypes.Structure):
    _fields_ = [("CStatus", wintypes.DWORD), ("Value", _PDH_VALUE)]


class PDH_FMT_COUNTERVALUE_ITEM_W(ctypes.Structure):
    _fields_ = [
        ("szName", wintypes.LPWSTR),
        ("FmtValue", PDH_FMT_COUNTERVALUE),
    ]


@dataclass(frozen=True)
class CounterSpec:
    kind: str
    path: str
    value_format: int
    memory_kind: str | None = None


def _status_code(status: int) -> int:
    return int(status) & 0xFFFFFFFF


def _instance_pid(instance: str) -> int | None:
    match = _PID_RE.search(instance)
    return int(match.group(1)) if match else None


def _instance_luid(instance: str) -> str:
    match = _LUID_RE.search(instance)
    if not match:
        raise ValueError(f"GPU counter instance has no adapter LUID: {instance}")
    return f"{match.group(1).lower()}:{match.group(2).lower()}"


def parse_engine_instance(instance: str, pid: int) -> dict | None:
    """Parse one PDH GPU Engine instance, ignoring other processes."""
    if _instance_pid(instance) != pid:
        return None
    engine = _ENGINE_RE.search(instance)
    engine_type = _ENGINE_TYPE_RE.search(instance)
    if engine is None or engine_type is None:
        raise ValueError(f"unrecognized GPU Engine instance: {instance}")
    return {
        "luid": _instance_luid(instance),
        "engine_type": engine_type.group(1).upper(),
        "engine_index": int(engine.group(1)),
    }


def parse_memory_instance(instance: str, pid: int) -> dict | None:
    """Parse one PDH GPU Process Memory instance, ignoring other processes."""
    if _instance_pid(instance) != pid:
        return None
    return {"luid": _instance_luid(instance)}


def _formatted_value(value: PDH_FMT_COUNTERVALUE, value_format: int):
    if value.CStatus not in (PDH_CSTATUS_VALID_DATA, PDH_CSTATUS_NEW_DATA):
        return None
    if value_format == PDH_FMT_DOUBLE:
        number = float(value.Value.doubleValue)
        return number if math.isfinite(number) else None
    number = int(value.Value.largeValue)
    return number if number >= 0 else None


def read_counter_array(
    pdh, counter, value_format: int
) -> list[tuple[str, int | float | None]]:
    """Read one wildcard counter's per-instance values from PDH."""
    buffer_size = wintypes.DWORD(0)
    item_count = wintypes.DWORD(0)
    status = _status_code(
        pdh.PdhGetFormattedCounterArrayW(
            counter,
            value_format,
            ctypes.byref(buffer_size),
            ctypes.byref(item_count),
            None,
        )
    )
    if status in (PDH_CSTATUS_NO_OBJECT, PDH_CSTATUS_NO_INSTANCE):
        return []
    if status not in (0, PDH_MORE_DATA):
        raise OSError(f"PdhGetFormattedCounterArrayW failed: 0x{status:08X}")
    if buffer_size.value == 0:
        return []

    for _attempt in range(3):
        raw_buffer = ctypes.create_string_buffer(buffer_size.value)
        capacity = wintypes.DWORD(buffer_size.value)
        count = wintypes.DWORD(item_count.value)
        items = ctypes.cast(
            raw_buffer, ctypes.POINTER(PDH_FMT_COUNTERVALUE_ITEM_W)
        )
        status = _status_code(
            pdh.PdhGetFormattedCounterArrayW(
                counter,
                value_format,
                ctypes.byref(capacity),
                ctypes.byref(count),
                items,
            )
        )
        if status == PDH_MORE_DATA:
            buffer_size = capacity
            item_count = count
            continue
        if status in (PDH_CSTATUS_NO_OBJECT, PDH_CSTATUS_NO_INSTANCE):
            return []
        if status != 0:
            raise OSError(f"PdhGetFormattedCounterArrayW failed: 0x{status:08X}")

        result = []
        for index in range(count.value):
            item = items[index]
            name = item.szName or ""
            result.append((name, _formatted_value(item.FmtValue, value_format)))
        return result

    raise OSError("PDH wildcard counter array kept changing while being read")


class WindowsGpuSampler:
    """Low-overhead PDH sampler for one existing process."""

    def __init__(self, pid: int):
        if sys.platform != "win32":
            raise OSError("sample_gpu.py requires Windows")
        if pid <= 0:
            raise ValueError("PID must be positive")
        self.pid = pid
        self.pdh = None
        self.query = None
        self.counters: list[tuple[CounterSpec, wintypes.HANDLE]] = []
        self.counter_errors: list[dict] = []
        self._skip_first_engine_sample = True
        self._open_pdh()

    def _open_pdh(self) -> None:
        pdh = ctypes.WinDLL("pdh", use_last_error=True)
        pdh.PdhOpenQueryW.argtypes = [
            wintypes.LPCWSTR,
            ctypes.c_size_t,
            ctypes.POINTER(wintypes.HANDLE),
        ]
        pdh.PdhOpenQueryW.restype = wintypes.LONG
        pdh.PdhAddEnglishCounterW.argtypes = [
            wintypes.HANDLE,
            wintypes.LPCWSTR,
            ctypes.c_size_t,
            ctypes.POINTER(wintypes.HANDLE),
        ]
        pdh.PdhAddEnglishCounterW.restype = wintypes.LONG
        pdh.PdhCollectQueryData.argtypes = [wintypes.HANDLE]
        pdh.PdhCollectQueryData.restype = wintypes.LONG
        pdh.PdhGetFormattedCounterArrayW.argtypes = [
            wintypes.HANDLE,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.POINTER(wintypes.DWORD),
            ctypes.POINTER(PDH_FMT_COUNTERVALUE_ITEM_W),
        ]
        pdh.PdhGetFormattedCounterArrayW.restype = wintypes.LONG
        pdh.PdhCloseQuery.argtypes = [wintypes.HANDLE]
        pdh.PdhCloseQuery.restype = wintypes.LONG

        query = wintypes.HANDLE()
        status = pdh.PdhOpenQueryW(None, 0, ctypes.byref(query))
        if status != 0:
            code = _status_code(status)
            raise OSError(f"PdhOpenQueryW failed: 0x{code:08X}")

        self.pdh = pdh
        self.query = query
        specs = (
            CounterSpec("engine", GPU_ENGINE_PATH, PDH_FMT_DOUBLE),
            CounterSpec(
                "memory", GPU_DEDICATED_PATH, PDH_FMT_LARGE, "dedicated_bytes"
            ),
            CounterSpec("memory", GPU_SHARED_PATH, PDH_FMT_LARGE, "shared_bytes"),
        )
        try:
            for spec in specs:
                counter = wintypes.HANDLE()
                status = pdh.PdhAddEnglishCounterW(
                    query, spec.path, 0, ctypes.byref(counter)
                )
                if status == 0:
                    self.counters.append((spec, counter))
                else:
                    self.counter_errors.append(
                        {
                            "kind": spec.kind,
                            "memory_kind": spec.memory_kind,
                            "status": f"0x{_status_code(status):08X}",
                        }
                    )

            if not self.counters:
                raise OSError(
                    "no Windows GPU PDH counters are available; "
                    f"counter errors: {self.counter_errors}"
                )

            status = pdh.PdhCollectQueryData(query)
            if status != 0:
                code = _status_code(status)
                raise OSError(f"PdhCollectQueryData prime failed: 0x{code:08X}")
        except Exception:
            pdh.PdhCloseQuery(query)
            self.query = None
            self.counters.clear()
            raise

    @property
    def available_counters(self) -> list[dict]:
        return [
            {
                "kind": spec.kind,
                "memory_kind": spec.memory_kind,
            }
            for spec, _counter in self.counters
        ]

    def sample(self) -> dict:
        status = self.pdh.PdhCollectQueryData(self.query)
        collection_status = (
            None if status == 0 else f"0x{_status_code(status):08X}"
        )
        skip_engine = self._skip_first_engine_sample
        self._skip_first_engine_sample = False

        engines = []
        memory: dict[str, dict] = {}
        array_errors = []
        if collection_status is None:
            for spec, counter in self.counters:
                try:
                    items = read_counter_array(
                        self.pdh, counter, spec.value_format
                    )
                except OSError as exc:
                    array_errors.append(
                        {
                            "kind": spec.kind,
                            "memory_kind": spec.memory_kind,
                            "error": str(exc),
                        }
                    )
                    continue

                for instance, number in items:
                    if spec.kind == "engine":
                        parsed = parse_engine_instance(instance, self.pid)
                        if parsed is None:
                            continue
                        engines.append(
                            {
                                **parsed,
                                "utilization_percent": (
                                    None if skip_engine else number
                                ),
                            }
                        )
                    else:
                        parsed = parse_memory_instance(instance, self.pid)
                        if parsed is None:
                            continue
                        entry = memory.setdefault(
                            parsed["luid"],
                            {
                                "luid": parsed["luid"],
                                "dedicated_bytes": None,
                                "shared_bytes": None,
                            },
                        )
                        entry[spec.memory_kind] = number

        return {
            "timestamp_utc": datetime.now(timezone.utc)
            .isoformat()
            .replace("+00:00", "Z"),
            "pid": self.pid,
            "pdh_collection_status": collection_status,
            "pdh_array_errors": array_errors,
            "engines": sorted(
                engines,
                key=lambda item: (
                    item["luid"],
                    item["engine_type"],
                    item["engine_index"],
                ),
            ),
            "memory": [memory[key] for key in sorted(memory)],
        }

    def close(self) -> None:
        if self.query is not None:
            self.pdh.PdhCloseQuery(self.query)
            self.query = None

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.close()


def summarize(rows: list[dict]) -> dict:
    """Summarize valid observations; unavailable counters are never zero-filled."""
    if not rows:
        raise ValueError("at least one GPU sample is required")

    engine_values: dict[tuple[str, str, int], list[float]] = defaultdict(list)
    memory_values: dict[str, dict[str, list[int]]] = defaultdict(
        lambda: {"dedicated_bytes": [], "shared_bytes": []}
    )
    engine_keys: set[tuple[str, str, int]] = set()
    memory_keys: set[str] = set()
    collection_errors = 0
    array_errors = 0

    for row in rows:
        if row.get("pdh_collection_status") is not None:
            collection_errors += 1
        array_errors += len(row.get("pdh_array_errors", []))
        for engine in row.get("engines", []):
            key = (
                engine["luid"],
                engine["engine_type"],
                int(engine["engine_index"]),
            )
            engine_keys.add(key)
            value = engine.get("utilization_percent")
            if (
                isinstance(value, (int, float))
                and not isinstance(value, bool)
                and math.isfinite(value)
            ):
                engine_values[key].append(float(value))
        for item in row.get("memory", []):
            luid = item["luid"]
            memory_keys.add(luid)
            for field in ("dedicated_bytes", "shared_bytes"):
                value = item.get(field)
                if (
                    isinstance(value, int)
                    and not isinstance(value, bool)
                    and value >= 0
                ):
                    memory_values[luid][field].append(value)

    engines = []
    for luid, engine_type, engine_index in sorted(engine_keys):
        values = engine_values[(luid, engine_type, engine_index)]
        engines.append(
            {
                "luid": luid,
                "engine_type": engine_type,
                "engine_index": engine_index,
                "valid_samples": len(values),
                "average_utilization_percent": (
                    round(sum(values) / len(values), 2) if values else None
                ),
                "peak_utilization_percent": round(max(values), 2) if values else None,
            }
        )

    memory = []
    for luid in sorted(memory_keys):
        dedicated = memory_values[luid]["dedicated_bytes"]
        shared = memory_values[luid]["shared_bytes"]
        memory.append(
            {
                "luid": luid,
                "valid_dedicated_samples": len(dedicated),
                "peak_dedicated_bytes": max(dedicated) if dedicated else None,
                "valid_shared_samples": len(shared),
                "peak_shared_bytes": max(shared) if shared else None,
            }
        )

    return {
        "samples": len(rows),
        "pdh_collection_errors": collection_errors,
        "pdh_array_errors": array_errors,
        "engine_utilization": engines,
        "process_memory": memory,
    }


def capture(
    pid: int, duration_sec: float, interval_ms: int, output: Path
) -> tuple[list[dict], dict]:
    output.parent.mkdir(parents=True, exist_ok=True)
    rows: list[dict] = []
    with (
        WindowsGpuSampler(pid) as sampler,
        output.open("w", encoding="utf-8", newline="\n") as handle,
    ):
        started = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
        start = time.monotonic()
        deadline = start + duration_sec
        next_sample = start
        while True:
            row = sampler.sample()
            rows.append(row)
            handle.write(json.dumps(row, allow_nan=False, separators=(",", ":")) + "\n")
            handle.flush()
            now = time.monotonic()
            if now >= deadline:
                break
            next_sample += interval_ms / 1000.0
            if next_sample <= now:
                next_sample = now + interval_ms / 1000.0
            time.sleep(max(0.0, min(next_sample, deadline) - now))
        available_counters = sampler.available_counters
        counter_errors = list(sampler.counter_errors)
        actual_duration = max(0.0, time.monotonic() - start)

    summary = {
        "schema": "larp-gpu-telemetry@1",
        "pid": pid,
        "started_utc": started,
        "duration_sec_requested": duration_sec,
        "duration_sec_actual": round(actual_duration, 3),
        "interval_ms": interval_ms,
        "available_counters": available_counters,
        "counter_errors": counter_errors,
        "metrics": summarize(rows),
    }
    summary_path = output.with_name(output.stem + ".summary.json")
    summary_path.write_text(
        json.dumps(summary, indent=2, allow_nan=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return rows, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Sample one running process's GPU engine utilization and GPU memory "
            "through Windows PDH counters; NVML is not required."
        )
    )
    parser.add_argument(
        "--pid", required=True, type=int, help="PID of the running larp.exe"
    )
    parser.add_argument(
        "--duration-sec",
        type=float,
        default=300.0,
        help="capture duration (default: 300)",
    )
    parser.add_argument(
        "--interval-ms",
        type=int,
        default=1000,
        help="sample interval in milliseconds (default: 1000)",
    )
    parser.add_argument(
        "--out",
        required=True,
        type=Path,
        help="JSONL output path; a .summary.json is written beside it",
    )
    args = parser.parse_args(argv)
    if (
        args.pid <= 0
        or not math.isfinite(args.duration_sec)
        or args.duration_sec <= 0
        or args.interval_ms <= 0
    ):
        parser.error("--pid, --duration-sec and --interval-ms must be positive")

    try:
        rows, summary = capture(
            args.pid, args.duration_sec, args.interval_ms, args.out
        )
    except (AttributeError, OSError, ValueError) as exc:
        print(f"sample_gpu.py: {exc}", file=sys.stderr)
        return 2

    summary_path = args.out.with_name(args.out.stem + ".summary.json")
    print(f"samples: {len(rows)}")
    print(f"JSONL: {args.out}")
    print(f"summary: {summary_path}")
    print(json.dumps(summary["metrics"], indent=2))
    if not any(
        item["valid_samples"] for item in summary["metrics"]["engine_utilization"]
    ) and not any(
        item["valid_dedicated_samples"] or item["valid_shared_samples"]
        for item in summary["metrics"]["process_memory"]
    ):
        print(
            "sample_gpu.py: PDH counters were found but no valid "
            "GPU samples were returned",
            file=sys.stderr,
        )
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
