"""Validate benchmark resource-profile metadata offline; never apply a limit.

A valid receipt binds reported values to a request and run identity. It is not
evidence that a process was actually contained, a quota stayed effective, or a
GPU was equivalent to a smaller physical device.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

REQUEST_SCHEMA = "larp-resource-profile-request@1"
REPORT_SCHEMA = "larp-resource-profile-reported@1"
RECEIPT_SCHEMA = "larp-resource-profile-receipt@1"
VRAM_SCHEMA = "larp-vram-evidence@1"
VRAM_SOURCE_NAMES = ("report", "gpu_jsonl", "gpu_summary", "memory_csv",
                     "memory_summary", "log", "receipt")
LIMITS = ("preload_workers", "subrender_workers", "cpu_quota", "ram_limit_mib",
          "card_budget_mib", "stream_budget_mib")
PRESETS = {
    "unrestricted": {},
    "vram-4g": {"card_budget_mib": 4096, "stream_budget_mib": 2000},
    "explicit": {},
}
HASH = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
RUN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")
MAX_META = 128 * 1024
MAX_BYTES = 2**64 - 1
# Match apps/larp/src/main.rs::parse_budget_mb / MAX_BUDGET_MB.
MAX_LARP_BUDGET_MIB = 1_048_576
HARDWARE_FIELDS = ("logical_cpus", "physical_ram_bytes", "gpu_local_total_bytes")
COMMON_OBSERVATIONS = ("dxgi_local_usage_max_bytes", "dxgi_local_budget_min_bytes",
                       "dxgi_shared_usage_max_bytes")
PLATFORM_OBSERVATIONS = {
    "windows": ("process_working_set_peak_bytes", "process_private_commit_peak_bytes",
                "job_cpu_user_kernel_time_100ns"),
    "linux": ("process_rss_peak_bytes", "cgroup_memory_peak_bytes", "cgroup_cpu_usage_usec"),
}
COMMON_MECHANISMS = {
    "preload_workers": ("LARP_PRELOAD_THREADS", "pipeline compiler pool, not CPU quota"),
    "subrender_workers": ("LARP_SUBRENDER_WORKERS", "render recording pool, not CPU quota"),
    "card_budget_mib": ("--card-budget", "layer ceiling informed by advisory DXGI budget, not physical VRAM quota"),
    "stream_budget_mib": ("--stream-budget", "title streaming pool ceiling, not process RAM quota"),
}
PLATFORM_MECHANISMS = {
    "windows": {
        "cpu_quota": ("windows_job_cpu_hard_cap", "job CPU cycles relative to system or parent job"),
        "ram_limit_mib": ("windows_job_process_memory_limit", "each associated process's committed virtual memory"),
    },
    "linux": {
        "cpu_quota": ("linux_cgroup_cpu_max", "cgroup fair-scheduler CPU time per period, including descendants"),
        "ram_limit_mib": ("linux_cgroup_memory_max", "cgroup aggregate memory including descendants and file cache"),
    },
}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def integer(value, low, high, field):
    require(type(value) is int and low <= value <= high, f"invalid {field}")
    return value


def keys(value, expected, label, *, partial=False):
    require(type(value) is dict, f"{label}: expected object")
    require(set(value) <= set(expected) if partial else set(value) == set(expected),
            f"{label}: missing or unknown field")


def no_duplicates(pairs):
    value = {}
    for key, item in pairs:
        require(key not in value, "duplicate JSON field")
        value[key] = item
    return value


def reject_constant(_value):
    raise ValueError("nonfinite JSON value")


def metadata(path):
    with path.open("rb") as source:
        raw = source.read(MAX_META + 1)
    require(len(raw) <= MAX_META, "metadata too large")
    doc = json.loads(raw, object_pairs_hook=no_duplicates, parse_constant=reject_constant)
    require(type(doc) is dict, "expected metadata object")
    return doc, hashlib.sha256(raw).hexdigest()


def validate_value(platform, field, value):
    if value is None:
        return None
    if field == "preload_workers":
        return integer(value, 1, 32, field)
    if field == "subrender_workers":
        return integer(value, 5, 8, field)
    if field == "ram_limit_mib":
        return integer(value, 1, MAX_BYTES // (1024 * 1024), field)
    if field in ("card_budget_mib", "stream_budget_mib"):
        return integer(value, 1, MAX_LARP_BUDGET_MIB, field)
    if platform == "windows":
        keys(value, ("rate_per_10000",), field)
        integer(value["rate_per_10000"], 1, 10_000, "rate_per_10000")
    else:
        keys(value, ("quota_us", "period_us"), field)
        integer(value["quota_us"], 1000, MAX_BYTES, "quota_us")
        integer(value["period_us"], 1000, 1_000_000, "period_us")
    return value


def normalize_request(request):
    keys(request, ("schema", "run_id", "platform", "preset", "overrides"), "request")
    require(request["schema"] == REQUEST_SCHEMA, "unsupported request schema")
    require(type(request["run_id"]) is str and RUN.fullmatch(request["run_id"]), "invalid run ID")
    platform = request["platform"]
    require(type(platform) is str and platform in PLATFORM_MECHANISMS, "unsupported platform")
    preset = request["preset"]
    require(type(preset) is str and preset in PRESETS, "unknown preset")
    overrides = request["overrides"]
    keys(overrides, LIMITS, "overrides", partial=True)
    values = {field: validate_value(platform, field, overrides.get(field, PRESETS[preset].get(field)))
              for field in LIMITS}
    require(preset != "unrestricted" or all(value is None for value in values.values()),
            "unrestricted preset cannot add constraints; use explicit")
    return values


def report_values(report, request, request_hash):
    keys(report, ("schema", "run_id", "platform", "request_sha256", "binary_sha256",
                  "source_commit", "hardware", "observations", "readbacks"), "report")
    require(report["schema"] == REPORT_SCHEMA, "unsupported report schema")
    require(report["run_id"] == request["run_id"] and report["platform"] == request["platform"]
            and report["request_sha256"] == request_hash, "report identity mismatch")
    require(type(report["binary_sha256"]) is str and HASH.fullmatch(report["binary_sha256"]),
            "invalid binary digest")
    require(type(report["source_commit"]) is str and COMMIT.fullmatch(report["source_commit"]),
            "invalid source commit")
    hardware = report["hardware"]
    keys(hardware, HARDWARE_FIELDS, "hardware")
    for field in HARDWARE_FIELDS:
        if hardware[field] is not None:
            integer(hardware[field], 1, MAX_BYTES, field)
    obs = report["observations"]
    keys(obs, COMMON_OBSERVATIONS + PLATFORM_OBSERVATIONS[request["platform"]], "observations", partial=True)
    for field, value in obs.items():
        if value is not None:
            integer(value, 0, MAX_BYTES, field)
    readbacks = report["readbacks"]
    keys(readbacks, LIMITS, "readbacks", partial=True)
    mechanisms = COMMON_MECHANISMS | PLATFORM_MECHANISMS[request["platform"]]
    for field, entry in readbacks.items():
        keys(entry, ("mechanism", "status", "value"), "readback")
        require(entry["mechanism"] == mechanisms[field][0], "readback mechanism mismatch")
        require(entry["status"] in ("readback", "unsupported", "failed", "not_observed"),
                "unknown readback status")
        if entry["status"] == "readback":
            validate_value(request["platform"], field, entry["value"])
        else:
            require(entry["value"] is None, "unavailable readback must not invent a value")


def build_receipt(request, request_hash, report=None, report_hash=None):
    require(type(request_hash) is str and HASH.fullmatch(request_hash), "missing request digest")
    require(report is not None or report_hash is None, "report digest without report")
    requested = normalize_request(request)
    platform = request["platform"]
    mechanisms = COMMON_MECHANISMS | PLATFORM_MECHANISMS[platform]
    if report is not None:
        require(type(report_hash) is str and HASH.fullmatch(report_hash), "missing report digest")
        report_values(report, request, request_hash)
    limits = {}
    unresolved = []
    for field, want in requested.items():
        entry = report["readbacks"].get(field) if report is not None else None
        status = entry["status"] if entry is not None else "not_observed"
        got = entry["value"] if entry is not None and status == "readback" else None
        if status == "readback" and want is not None:
            status = "reported_match" if got == want else "reported_mismatch"
        elif status == "readback":
            # Not requested means no extra limit, not a proof of absent
            # ambient quotas or zero runtime-default workers/budgets.
            status = "not_requested_readback"
        if want is not None and status != "reported_match":
            unresolved.append(field)
        limits[field] = {
            "requested": want,
            "reported_effective": got,
            "readback_status": status,
            "mechanism": mechanisms[field][0],
            "scope": mechanisms[field][1],
            "enforcement_verified": False,
        }
    return {
        "schema": RECEIPT_SCHEMA,
        "run_id": request["run_id"], "platform": platform, "preset": request["preset"],
        "source_sha256": {"request": request_hash, "reported": report_hash},
        "binary_sha256": report["binary_sha256"] if report else None,
        "source_commit": report["source_commit"] if report else None,
        "requested_profile": "constrained" if any(v is not None for v in requested.values()) else "unrestricted_requested",
        "status": "plan_only" if report is None else ("unresolved" if unresolved else "reported_unverified"),
        "unresolved_requested_limits": unresolved,
        "limits": limits,
        "hardware_reported": report["hardware"] if report else None,
        "observations_reported": report["observations"] if report else None,
        "measurement_comparable": False,
        "enforcement_verified": False,
        "hard_physical_vram_limit": False,
    }


def link_vram_receipt(profile, vram, vram_hash):
    """Check identity and fixed-limit agreement; bind the exact sidecar bytes.

    Raw capture validation belongs to vram_receipt.py. Do not copy its numeric
    measurements into the profile, or change profile status/enforcement flags.
    """
    require(type(vram_hash) is str and HASH.fullmatch(vram_hash), "missing VRAM receipt digest")
    require(type(vram) is dict and vram.get("schema") == VRAM_SCHEMA
            and vram.get("status") == "available", "VRAM evidence unavailable or incompatible")
    require(profile["status"] in ("reported_unverified", "unresolved"),
            "resource profile is not a reported run")
    require(profile["platform"] == "windows", "VRAM receipt requires Windows profile")
    for field in ("run_id", "binary_sha256", "source_commit"):
        require(profile[field] == vram.get(field), f"VRAM receipt {field} mismatch")
    sources = vram.get("source_sha256")
    keys(sources, VRAM_SOURCE_NAMES, "VRAM source digests")
    require(all(type(value) is str and HASH.fullmatch(value) for value in sources.values())
            and type(vram.get("effective_sha256")) is str and HASH.fullmatch(vram["effective_sha256"]),
            "invalid VRAM source or configuration digest")
    require(all(type(vram.get(field)) is dict for field in
                ("gpu_process_memory", "host_memory", "dxgi_log_memory")),
            "VRAM receipt missing observation families")
    fixed = vram.get("resource_profile")
    require(type(fixed) is dict and fixed.get("profile") == "fixed explicit LARP budgets"
            and fixed.get("hard_physical_vram_limit") is False,
            "VRAM receipt does not identify fixed advisory ceilings")
    for field, requested_key, effective_key in (
            ("card_budget_mib", "card_requested_mib", "card_effective_layer_ceiling_mib"),
            ("stream_budget_mib", "stream_requested_mib", "stream_effective_pool_ceiling_mib")):
        values = (vram.get(field), fixed.get(requested_key), fixed.get(effective_key))
        require(all(type(value) is int and 1 <= value <= MAX_LARP_BUDGET_MIB for value in values),
                f"VRAM receipt invalid {field}")
        limit = profile["limits"][field]
        require(limit["readback_status"] == "reported_match"
                and limit["requested"] == values[0] == values[1]
                and limit["reported_effective"] == values[0] == values[2],
                f"VRAM receipt {field} mismatch")
    return {"schema": VRAM_SCHEMA, "sha256": vram_hash, "status": "linked_identity_only"}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--request", required=True, type=Path)
    parser.add_argument("--reported", type=Path, help="optional external reporter metadata")
    parser.add_argument("--vram-receipt", type=Path, help="optional available fixed-budget VRAM sidecar")
    parser.add_argument("--out", required=True, type=Path, help="new validation receipt")
    args = parser.parse_args(argv)
    try:
        request, request_hash = metadata(args.request)
        report, report_hash = metadata(args.reported) if args.reported else (None, None)
        receipt = build_receipt(request, request_hash, report, report_hash)
        if args.vram_receipt:
            vram, vram_hash = metadata(args.vram_receipt)
            receipt["linked_vram_receipt"] = link_vram_receipt(receipt, vram, vram_hash)
    except (OSError, ValueError, TypeError, RecursionError):
        print("resource profile: invalid or unreadable metadata", file=sys.stderr)
        return 2
    try:
        with args.out.open("x", encoding="utf-8", newline="\n") as out:
            json.dump(receipt, out, indent=2, allow_nan=False)
            out.write("\n")
    except (OSError, ValueError):
        print("resource profile: cannot create new output", file=sys.stderr)
        return 2
    print("resource profile: " + receipt["status"])
    return 2 if receipt["status"] == "unresolved" else 0


if __name__ == "__main__":
    sys.exit(main())
