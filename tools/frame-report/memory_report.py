"""Summarize host memory samples from Larp logs.

The process's private bytes are commit charge, not bytes currently paged out.
The working set is total resident memory. GlobalMemoryStatusEx supplies
available physical memory and how much more the calling process can commit.
Use a diagnostics build that logs larp_gpu::copystat at DEBUG. The shorter
INFO line ("memory: process ... MB private and resident") lacks these counters.
Run from this directory:
    python memory_report.py run.log 2026-12-07T19:00:00Z 2026-12-07T20:00:00Z memory
The command writes memory.csv and memory.json.
"""
import argparse
import csv
import json
import re
from pathlib import Path

from frame_report import _logical_lines, log_encoding, timestamp

FIELDS = (
    "private_commit_mb",
    "working_set_mb",
    "available_physical_mb",
    "commit_headroom_mb",
    "host_copies_mb",
    "snapshot_buffers_mb",
    "host_textures_mb",
    "upload_buffers_mb",
    "shared_buffers_mb",
    "card_buffers_mb",
)

MEMORY_MARKER = "memory:"
MEMORY_LINE = re.compile(
    rf"{MEMORY_MARKER}\s+([\d.]+) MB private "
    r"\(([\d.]+) MB of it in memory; the PC has "
    r"([\d.]+) MB free and ([\d.]+) MB left to commit\)"
)
OPTIONAL = {
    "host_copies_mb": re.compile(r"host copies of title memory: \d+ alive ([\d.]+) MB"),
    "snapshot_buffers_mb": re.compile(r"snapshot buffers kept: \d+ reserving ([\d.]+) MB"),
    "host_textures_mb": re.compile(r"host textures: \d+ alive ([\d.]+) MB"),
    "upload_buffers_mb": re.compile(r"made so far: \d+ upload buffers ([\d.]+) MB"),
    "shared_buffers_mb": re.compile(r"\d+ shared buffers ([\d.]+) MB"),
    "card_buffers_mb": re.compile(r"\d+ card buffers ([\d.]+) MB"),
}


def memory_samples(lines, start=None, end=None, *, require_records=False):
    """Yield detailed samples in [start, end). The CLI also checks the capture format."""
    seen_record = False
    for lineno, line in _logical_lines(lines):
        if MEMORY_MARKER not in line:
            continue
        match = MEMORY_LINE.search(line)
        if not match:
            continue
        seen_record = True
        try:
            instant = timestamp(line.split(maxsplit=1)[0])
        except (ValueError, IndexError) as exc:
            raise ValueError(f"line {lineno}: {exc}") from exc
        if (start is not None and instant < start) or (end is not None and instant >= end):
            continue

        values = [float(value) for value in match.groups()]
        sample = {
            "utc": instant.isoformat().replace("+00:00", "Z"),
            "private_commit_mb": values[0],
            "working_set_mb": values[1],
            "available_physical_mb": values[2],
            "commit_headroom_mb": values[3],
        }
        for field, pattern in OPTIONAL.items():
            value = pattern.search(line)
            sample[field] = float(value[1]) if value else None
        yield sample
    if require_records and not seen_record:
        raise ValueError(
            "No detailed memory records in this log. Use a diagnostics build with "
            "larp_gpu::copystat at DEBUG. The INFO memory summary lacks these counters."
        )


def summarize(samples):
    if not samples:
        raise ValueError("No matching host memory samples")

    minimum_fields = {"available_physical_mb", "commit_headroom_mb"}
    result = {
        "start": samples[0]["utc"],
        "end": samples[-1]["utc"],
        "samples": len(samples),
    }
    coverage = {}
    for field in FIELDS:
        find_minimum = field in minimum_fields
        extreme = None
        count = 0
        for sample in samples:
            value = sample.get(field)
            if value is None:
                continue
            count += 1
            if extreme is None or (value < extreme if find_minimum else value > extreme):
                extreme = value
        prefix = "minimum" if find_minimum else "peak"
        result[f"{prefix}_{field}"] = round(extreme, 2) if extreme is not None else None
        coverage[field] = count
    result["coverage"] = coverage
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("start", help="inclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("end", help="exclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("output", type=Path, help="new output stem for CSV and JSON")
    args = parser.parse_args(argv)
    try:
        start, end = timestamp(args.start), timestamp(args.end)
        if start >= end:
            parser.error("start must be earlier than end")
        with args.log.open(encoding=log_encoding(args.log), errors="replace") as src:
            samples = list(memory_samples(src, start, end, require_records=True))
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    if not samples:
        parser.error("No host memory samples in this UTC range")
    csv_path = args.output.parent / (args.output.name + ".csv")
    json_path = args.output.parent / (args.output.name + ".json")
    if csv_path.exists() or json_path.exists():
        parser.error("Choose a new output name")

    with csv_path.open("x", newline="", encoding="utf-8") as dest:
        writer = csv.DictWriter(dest, fieldnames=("utc", *FIELDS))
        writer.writeheader()
        writer.writerows(samples)
    result = summarize(samples)
    result["series"] = samples
    output = json.dumps(result, indent=2)
    with json_path.open("x", encoding="utf-8") as dest:
        dest.write(output + "\n")
    print(output)


if __name__ == "__main__":
    main()
