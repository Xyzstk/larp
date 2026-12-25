#!/usr/bin/env python3
"""Offline pacing evidence from ordered LARP_ZONE_TRACE records, never scanout FPS.

Consecutive-interval metric and incomplete-evidence policy adapted from
Vodka VIrage by skuzadev, 63ae05627b2e414693879fa0466c08b630581687 and
eb79f9bfdbada1795750f3264470bb2463a7ac2e (GPL-3.0).
"""
import argparse
from decimal import Decimal
import hashlib
import json
from pathlib import Path
import re
import statistics
import sys

# Effective values, not the label of a preset. Additional keys are compared too.
MATCH = frozenset(("scene", "window", "hardware", "driver", "build_profile",
                   "output_resolution", "render_resolution", "console_profile",
                   "quality", "rt", "upscaler", "frame_generation", "frame_generator",
                   "frame_cap", "vsync", "cache_state", "card_budget_mib", "stream_budget_mib"))
SHA = re.compile(r"[0-9a-f]{64}")
BASIS = "larp-host-present-interval"
MIN_INTERVALS = 30
MIN_COVERAGE_MS = 5000
# Small end-of-window differences are normal; large differences are not a pair.
DURATION_TOLERANCE_MS = 1000
DURATION_TOLERANCE_FRACTION = 0.10


def integer(value, minimum=0):
    if type(value) is not int or value < minimum:
        raise ValueError("invalid integer")
    return value


def positive_interval(value):
    if type(value) not in (int, Decimal):
        raise ValueError("invalid frame ms")
    value = Decimal(value)
    if not value.is_finite() or not Decimal('0.000001') <= value <= Decimal('1000000000'):
        raise ValueError("invalid frame ms")
    return value


def linear_rank(sorted_values, percent):
    # Donor VIrage uses interpolation at (n - 1) * q for pacing p95.
    lo, rem = divmod((len(sorted_values) - 1) * percent, 100)
    return sorted_values[lo] + (sorted_values[min(lo + 1, len(sorted_values) - 1)]
                                - sorted_values[lo]) * Decimal(rem) / 100


def nearest_rank(sorted_values, per_mille):
    rank = (len(sorted_values) * per_mille + 999) // 1000
    return sorted_values[rank - 1]


def pacing_stats(changes):
    if not changes:
        return None
    changes = sorted(changes)
    jumps = sum(change > 10 for change in changes)
    return dict(median_abs_delta_ms=float(statistics.median(changes)),
                p95_abs_delta_ms=float(linear_rank(changes, 95)),
                jumps_gt_10_ms=jumps, pairs=len(changes),
                jump_percent=100 * jumps / len(changes))


def frame_stats(times):
    if not times:
        return None
    values = sorted(times)
    total = sum(values)
    return dict(samples=len(values), observed_interval_ms=float(total),
                interval_fps_estimate=float(1000 * len(values) / total),
                p50_ms=float(nearest_rank(values, 500)),
                p95_ms=float(nearest_rank(values, 950)),
                p99_ms=float(nearest_rank(values, 990)),
                p999_ms=float(nearest_rank(values, 999)),
                max_ms=float(values[-1]),
                hitches_per_minute={str(ms): float(Decimal(sum(x > ms for x in values) * 60_000) / total)
                                    for ms in (50, 100)})


def validate_frame_range(start_frame=None, end_frame=None):
    if start_frame is not None:
        start_frame = integer(start_frame, 1)
    if end_frame is not None:
        end_frame = integer(end_frame, 1)
    if start_frame is not None and end_frame is not None and end_frame < start_frame:
        raise ValueError("invalid frame range")
    return dict(start=start_frame, end=end_frame)


def read_trace(stream, start_frame=None, end_frame=None):
    frame_range = validate_frame_range(start_frame, end_frame)
    start_frame, end_frame = frame_range["start"], frame_range["end"]

    def in_range(frame):
        return ((start_frame is None or frame >= start_frame)
                and (end_frame is None or frame <= end_frame))

    digest = hashlib.sha256()
    issues = set()
    times, changes = [], []
    previous = None
    last_id = None
    selected_first = None
    selected_last = None
    selected_frames = 0
    final = None
    seen = 0
    for number, line in enumerate(stream, 1):
        digest.update(line)
        try:
            row = json.loads(line, parse_float=Decimal, parse_constant=Decimal)
            if type(row) is not dict or final is not None:
                raise ValueError("expected record before final summary/cap")
            kind = row["kind"]
            if kind == "summary":
                final = kind
                if integer(row["frames"]) != seen:
                    issues.add("summary frame count differs from recorded frames")
                if "dropped_frames" not in row:
                    issues.add("missing writer drop count")
                elif integer(row["dropped_frames"]):
                    issues.add("writer dropped frames")
                continue
            if kind == "cap":
                final = kind
                if row["reason"] not in ("bytes", "time") or integer(row["recorded_frames"]) != seen:
                    raise ValueError("invalid cap")
                issues.add("capture capped (" + row["reason"] + ")")
                continue
            if kind != "frame":
                raise ValueError("unknown record kind")
            frame = integer(row["frame"], 1)
            seen += 1
            if last_id is not None and frame != last_id + 1 and in_range(last_id) and in_range(frame):
                issues.add("frame ID gap or non-increasing ID")
                previous = None
            if last_id is not None and frame <= last_id:
                # Duplicate/regressive IDs remain fatal even outside the selected window.
                issues.add("frame ID gap or non-increasing ID")
                previous = None
                continue
            last_id = frame
            plots = row["plots"]
            if type(plots) is not dict:
                raise ValueError("invalid plots")
            if not in_range(frame):
                continue
            selected_frames += 1
            selected_last = frame
            if selected_first is None:
                selected_first = frame
                expected = start_frame if start_frame is not None else 1
                if frame != expected:
                    issue = ("selected frame range starts after requested frame"
                             if start_frame is not None else "missing leading frame IDs")
                    issues.add(issue)
            if selected_frames == 1:
                # The first selected frame's interval crosses the left boundary.
                previous = None
                continue
            if "frame ms" not in plots:
                issues.add("missing frame interval")
                previous = None
                continue
            try:
                interval = positive_interval(plots["frame ms"])
            except ValueError:
                issues.add("invalid frame interval")
                previous = None
                continue
            times.append(interval)
            if previous is not None:
                changes.append(abs(interval - previous))
            previous = interval
        except (ValueError, KeyError, TypeError, UnicodeError) as error:
            raise ValueError(f"line {number}: {error}") from error
    if final is None:
        issues.add("no final summary or cap")
    if selected_frames == 0:
        issues.add("no frames in selected range")
    if end_frame is not None and selected_last != end_frame:
        issues.add("selected frame range ends before requested frame")
    pacing = pacing_stats(changes)
    if pacing is None:
        issues.add("no consecutive intervals")
    return dict(trace_sha256=digest.hexdigest(), basis=BASIS, recorded_frames=seen,
                selected_frames=selected_frames, frame_range=frame_range,
                status="incomplete" if issues else "available",
                issues=sorted(issues), frames=frame_stats(times), pacing=pacing)


def receipt_problem(receipt, trace):
    if type(receipt) is not dict:
        return "missing receipt"
    if receipt.get("trace_sha256") != trace["trace_sha256"]:
        return "receipt trace digest mismatch"
    if type(receipt.get("binary_sha256")) is not str or not SHA.fullmatch(receipt["binary_sha256"]):
        return "missing binary digest"
    if type(receipt.get("run_id")) is not str or not receipt["run_id"].strip():
        return "missing independent run ID"
    if receipt.get("basis") != BASIS:
        return "incompatible measurement basis"
    treatment = receipt.get("treatment")
    if (type(treatment) is not str
            or treatment.strip().lower() in ("", "unknown", "default", "auto")):
        return "missing treatment description"
    receipt_range = receipt.get("frame_range", dict(start=None, end=None))
    if (type(receipt_range) is not dict or set(receipt_range) != {"start", "end"}
            or any(value is not None and type(value) is not int for value in receipt_range.values())
            or receipt_range != trace["frame_range"]):
        return "receipt frame range mismatch"
    settings = receipt.get("effective")
    if type(settings) is not dict or not MATCH <= settings.keys():
        return "missing effective configuration"
    # Unknown/default placeholders cannot establish a controlled comparison.
    budgets = {"card_budget_mib", "stream_budget_mib"}
    if any(type(settings[k]) is not int or settings[k] <= 0 for k in budgets):
        return "missing effective memory budgets"
    if any(type(settings[k]) is not str or settings[k].strip().lower() in ("", "unknown", "default", "auto")
           for k in MATCH - budgets):
        return "unknown effective configuration"
    return None


def compare(base, candidate, base_receipt, candidate_receipt):
    reasons = []
    for label, trace, receipt in (("baseline", base, base_receipt), ("candidate", candidate, candidate_receipt)):
        if trace["status"] != "available":
            reasons.append(label + ": incomplete pacing evidence")
        if problem := receipt_problem(receipt, trace):
            reasons.append(label + ": " + problem)
        stats = trace["frames"]
        if stats is not None and (stats["samples"] < MIN_INTERVALS or stats["observed_interval_ms"] < MIN_COVERAGE_MS):
            reasons.append(label + ": insufficient observed duration or interval count")
    if base["frame_range"] != candidate["frame_range"]:
        reasons.append("selected frame ranges differ")
    if base["frames"] is not None and candidate["frames"] is not None:
        a, b = (tr["frames"]["observed_interval_ms"] for tr in (base, candidate))
        tolerance = max(DURATION_TOLERANCE_MS, min(a, b) * DURATION_TOLERANCE_FRACTION)
        if abs(a - b) > tolerance:
            reasons.append("observed capture durations differ")
    if base["trace_sha256"] == candidate["trace_sha256"]:
        reasons.append("same trace reused")
    if not reasons:
        if base_receipt["run_id"] == candidate_receipt["run_id"]:
            reasons.append("same run ID reused")
        if base_receipt["effective"] != candidate_receipt["effective"]:
            reasons.append("effective configuration differs")
    same_binary = (not reasons
                   and base_receipt["binary_sha256"] == candidate_receipt["binary_sha256"])
    same_treatment = (not reasons
                      and base_receipt["treatment"] == candidate_receipt["treatment"])
    control = same_binary and same_treatment
    status = "diagnostic-only" if reasons else "matched-control" if control else "matched-receipts"
    treatments = dict(
        baseline=base_receipt.get("treatment") if type(base_receipt) is dict else None,
        candidate=candidate_receipt.get("treatment") if type(candidate_receipt) is dict else None)
    result = dict(status=status, reasons=reasons, baseline=base, candidate=candidate,
                  treatments=treatments)
    # Receipts are caller-supplied, not proof of actual applied settings.
    # This is intentionally not an automatic release/pass gate.
    if not reasons:
        result["pacing_delta"] = {key: candidate["pacing"][key] - base["pacing"][key]
                                  for key in ("median_abs_delta_ms", "p95_abs_delta_ms", "jump_percent")}
    return result


def read_receipt(path):
    return json.loads(path.read_text(encoding="utf-8")) if path else None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--base-receipt", type=Path)
    parser.add_argument("--candidate-receipt", type=Path)
    parser.add_argument("--start-frame", type=int,
                        help="inclusive first frame ID for the steady-state window")
    parser.add_argument("--end-frame", type=int,
                        help="inclusive last frame ID for the steady-state window")
    args = parser.parse_args(argv)
    try:
        with args.baseline.open("rb") as source:
            base = read_trace(source, args.start_frame, args.end_frame)
        if args.candidate is None:
            result = base
        else:
            with args.candidate.open("rb") as source:
                candidate = read_trace(source, args.start_frame, args.end_frame)
            result = compare(base, candidate, read_receipt(args.base_receipt),
                             read_receipt(args.candidate_receipt))
        print(json.dumps(result, indent=2, allow_nan=False))
        return 2 if result["status"] in ("diagnostic-only", "incomplete") else 0
    except (OSError, ValueError, TypeError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
