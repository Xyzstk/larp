"""Summarize Larp windows. A median of window P95s is not a global percentile."""
import argparse
import csv
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import statistics

HOST = {
    "ms": r"fps, ([\d.]+) ms/frame",
    "prep": r"\(([\d.]+) ms preparing",
    "gpu_wait_ms": r"; ([\d.]+) ms on the GPU",
    "gpu_busy_pct": r"the card about ([\d.]+)% busy\b",
    "draws": r"(\d+) draws/frame",
    "dropped": r"dropped per frame: (\d+(?:\.\d+)?)(?=[\s;]|$)",
}
CARD = {
    "gpu": r"graphics queue ([\d.]+) ms",
    "unsent": r"a submission not yet sent ([\d.]+)",
    "queued": r"a submission sent and not begun ([\d.]+)",
    "copy_wait": r"behind a wait for the copy queue ([\d.]+)",
    "bvh": r"ray-tracing structure builds ([\d.]+)",
}
MEMORY = {
    "vram_used_mb": r"the card's own in use ([\d.]+) MB",
    "vram_budget_mb": r"the card's own in use [\d.]+ MB of a budget of ([\d.]+) MB",
    "shared_used_mb": r"the PC's shared with the card in use ([\d.]+) MB",
    "shared_budget_mb": r"the PC's shared with the card in use [\d.]+ MB of ([\d.]+) MB",
}


def number(line, pattern):
    match = re.search(pattern, line)
    return float(match[1]) if match else None


def timestamp(text):
    """Parse an explicitly zoned log or CLI timestamp at microsecond precision."""
    match = re.fullmatch(
        r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d{1,6}))?(Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)",
        text,
    )
    if not match:
        raise ValueError(f"expected ISO timestamp with Z or ±HH:MM, got {text!r}")
    clock, fraction, zone = match.groups()
    # Python 3.9 needs a numeric offset and a three- or six-digit fraction.
    if fraction:
        clock += "." + fraction.ljust(6, "0")
    try:
        return datetime.fromisoformat(clock + zone.replace("Z", "+00:00")).astimezone(timezone.utc)
    except (ValueError, OverflowError) as exc:
        raise ValueError(f"invalid timestamp {text!r}") from exc


def time_bound(text):
    """Keep the seventh fractional digit emitted by .NET's round-trip format."""
    match = re.fullmatch(r"(.+\.\d{6})(\d)(Z|[+-]\d\d:\d\d)", text)
    if match:
        return timestamp(match[1] + match[3]), int(match[2])
    return timestamp(text), 0


def log_encoding(path):
    """UTF-16 for a log that starts with its byte order mark, as Windows PowerShell writes it; else UTF-8."""
    with path.open("rb") as src:
        mark = src.read(2)
    # Both codecs drop the mark, which would otherwise precede the first timestamp.
    return "utf-16" if mark in (b"\xff\xfe", b"\xfe\xff") else "utf-8-sig"


_ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
_UNKNOWN_BUSY = "the card's busy share unknown (no card clock)"
# A physical line starting a new known log line (after ANSI has been stripped).
_NEW_LINE_RE = re.compile(
    r"(?:\d{4}-\d\d-\d\dT|\S+\.exe[ \t]+:[ \t]+|\+ (?:CategoryInfo|FullyQualifiedErrorId)|At line:"
    r"|\s*(?:INFO|WARN|WARNING|ERROR|DEBUG|TRACE)(?=\s|$))"
)
# Structure a continuation chunk of a marker/fps/card/memory line can carry, whatever its length.
_CONTINUATION_FRAGMENTS = (
    "times between presents over", "; change", "change from one to the next", "median", "95th percentile",
    "99th percentile", "longest", "shortest", "largest", "presents over",
    "ms/frame", "ms preparing", "draws/frame", "dropped per frame:",
    "without a host pipeline", "indirect executions", "the card about", "the card's busy share",
    "per frame over", "graphics queue", "compute queue", "a submission not yet sent",
    "a submission sent and not begun", "behind a wait for the copy queue", "ray-tracing structure builds",
    "the card's own in use", "of a budget of", "the PC's shared with the card in use", "MB of",
)
_WORD_ENDINGS = frozenset({
    "about", "begun", "behind", "budget", "builds", "card", "change", "compute", "copy", "dropped", "for", "fps", "frame",
    "frames", "from", "graphics", "in", "largest", "longest", "median", "memory", "ms", "next", "not", "of", "one",
    "over", "per", "percentile", "presents", "private", "queue", "ray-tracing", "sent", "shared", "shortest", "structure",
    "submission", "system", "the", "to", "use", "wait", "with", "yet", "mb",
})


def _starts_new_line(line):
    stripped = line.lstrip()
    if not stripped:
        return True
    if _NEW_LINE_RE.match(stripped):
        return True
    if stripped.startswith(("card's time by what ran", "card memory, the system's count:", "gpu            ")):
        return True
    return re.match(r"[\d.]+ fps,", stripped) is not None


def _relevant(line):
    return ("times between presents over " in line or "dropped per frame:" in line
            or "card's time by what ran" in line or "card memory, the system's count:" in line
            or re.search(r"\bfps, [\d.]+ ms/frame\b", line) is not None
            or "copystat: memory:" in line)


def _host_fields(line):
    """Return a complete FPS record. Older reports omit preparation time."""
    fields = {k: number(line, p) for k, p in HOST.items()}
    if any(fields[k] is None for k in ("ms", "draws", "dropped")):
        return None
    if "preparing" in line:
        if fields["prep"] is None:
            return None
        has_busy = fields["gpu_busy_pct"] is not None or _UNKNOWN_BUSY in line
        # Abbreviated reports put the busy share directly after the count.
        if has_busy and re.search(HOST["dropped"] + r"\s*;", line):
            return fields
        # A wrap can split the dropped count. Older hosts ended the line
        # after indirect executions; a semicolon promises the busy share.
        tail = re.search(HOST["dropped"] + r" without a host pipeline \(\d+ being made\), "
                         r"\d+ indirect executions\s*(?P<busy>;|$)", line)
        if not tail or (tail["busy"] and not has_busy):
            return None
    return fields


def _incomplete(line):
    """Whether a relevant logical line is still missing a field its readers need, so its next chunk is owed."""
    if "times between presents over " in line:
        timing, sep, changes = line.partition("; change from one to the next:")
        if (not number(timing, r"presents over (\d+)")
                or any(number(timing, key + r" ([\d.]+)") is None for key in ("median", "95th percentile", "longest"))):
            return True
        if sep and number(changes, r"95th percentile ([\d.]+)") is None:
            return True
    if "card's time by what ran" in line:
        if (number(line, r"per frame over (\d+) frames") is None
                or all(number(line, p) is None for p in CARD.values())):
            return True
    if "card memory, the system's count:" in line:
        if any(number(line, p) is None for p in MEMORY.values()):
            return True
    if "dropped per frame:" in line or re.search(r"\bfps, [\d.]+ ms/frame\b", line):
        if _host_fields(line) is None:
            return True
    if "copystat: memory:" in line:
        # Keep joining the detailed copystat record until its final card-buffer
        # counter, even when a physical break splits the private-memory field.
        return re.search(r"\d+ card buffers [\d.]+ MB\s*$", line) is None
    return False


def _join_needs_space(logical, previous, physical):
    """Whether a wrapped join lost the space between the chunks (a word wrap), versus a hard break inside a word.

    A Tee-Object break keeps every character, so a space adjacent to the break survives on one side and this
    never fires for it. A word wrap consumes the breaking space: after ",;:" punctuation a space is owed, a
    number followed by a word owed one, and a letter boundary owed one when the previous chunk ends a whole
    word (a known ending, a contraction like "PC's", or a chunk shorter than the 79 floor a full-width break
    cannot produce). A break inside a word or number (letter+lowercase, digit+digit) gets none.
    """
    if not previous or not physical or previous[-1].isspace() or physical[0].isspace():
        return False
    before, after = previous[-1], physical[0]
    if before in ",;:":
        return after.isalnum()
    if before == "%" and after.isalpha():
        return True
    if before.isdigit() and after.isalpha():
        return True
    if logical.endswith("'s") and after.isalnum():
        return True
    if "dropped per frame:" in logical and before.isalpha() and (after.isalnum() or after == "("):
        # A second hard break can split the busy text even after a short
        # continuation. Restore only word boundaries in the two host tails.
        return logical.endswith((" without", " without a", " host", " pipeline", " being", " indirect",
                                 " the", " card", " about", " busy", " share", " unknown", "(no"))
    if after == "(" and before.isalnum():
        match = re.search(r"[A-Za-z][A-Za-z-]*$", previous)
        return bool(match and (match.group(0).lower() in _WORD_ENDINGS or len(previous) < 79))
    if before.isalpha() and after.isalnum():
        match = re.search(r"[A-Za-z][A-Za-z-]*$", previous)
        if not match:
            return False
        return match.group(0).lower() in _WORD_ENDINGS or len(previous) < 79
    return False


def _joins(logical, previous, physical):
    return bool(not _starts_new_line(physical) and _relevant(logical)
                and (len(previous) >= 79 or _incomplete(logical)
                     or (logical.rstrip().endswith(" indirect executions") and physical.lstrip().startswith(";"))
                     or any(fragment in physical for fragment in _CONTINUATION_FRAGMENTS)))


def _logical_lines(lines):
    """Yield logical lines, undoing Tee-Object's breaks for frame and host-memory reports.

    A chunk joins the previous marker/fps/card-time/card-memory/host-memory logical line when it does not start a new
    known log line and any of: the previous physical line was 79+ visible characters (queue_timing's floor),
    the chunk carries a fragment of such a line, or the logical line is incomplete yet. This preprocessing
    covers the line kinds consumed by frame_report and memory_report.
    """
    logical = None
    start = 1
    previous = ""
    for lineno, raw in enumerate(lines, 1):
        line = raw.rstrip("\r\n")
        if "\x1b" in line:
            line = _ANSI_RE.sub("", line)
        if logical is None:
            logical, start = line, lineno
        elif _joins(logical, previous, line):
            if _join_needs_space(logical, previous, line):
                logical += " "
            logical += line
        else:
            yield start, logical
            logical, start = line, lineno
        previous = line
    if logical is not None:
        yield start, logical


HOSTMEM_MARKER = "host memory account: "
HOSTMEM_SCHEMA = "larp-hostmem-account@1"
HOSTMEM_POOLS = frozenset({
    "pool.streamed", "pool.textures", "pool.copies", "pool.fed_heap",
    "pool.geometry", "pool.ray_tracing", "pool.bind", "pool.frame_gen",
    "pool.sharpen", "pool.stabilise", "pool.ray_reconstruction", "pool.upload",
    "pool.read_back", "pool.diagnostics", "pool.alias_pool",
})
_HOSTMEM_HEADER = re.compile(r"^(\S+)\s+DEBUG\s+larp_gpu::hostmem:\s+host memory account: (.*)$")
_HOSTMEM_UNBOUND_HEADER = re.compile(r"^\s*(?:(?:\S+\s+)?DEBUG\s+)?larp_gpu::hostmem:\s+host memory account: ")
_HOSTMEM_FIELDS = {"schema", "pool_bytes_card_pc", "heap_free_bytes_card_pc",
                   "streamed_heap_free_bytes", "kept_mip_bytes", "streamed_allocator",
                   "dxgi", "untagged_objects_since_start"}
_HOSTMEM_ALLOCATOR_FIELDS = {"heap_bytes", "taken_bytes"}
_HOSTMEM_DXGI_FIELDS = {"local_used_bytes", "local_budget_bytes",
                        "nonlocal_used_bytes", "nonlocal_budget_bytes"}
_HOSTMEM_CADENCE = 30
_HOSTMEM_MAX_RECORD = 16_384
_HOSTMEM_MAX_SAMPLES = 10_000


def _hostmem_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError("duplicate host-memory field")
        obj[key] = value
    return obj


def _hostmem_u64(value):
    return type(value) is int and 0 <= value < 2**64


def _hostmem_pair(value):
    return type(value) is list and len(value) == 2 and all(_hostmem_u64(x) for x in value)


def _hostmem_fields(value, fields):
    return type(value) is dict and set(value) == fields


def _hostmem_optional_counts(value, fields):
    return value is None or (_hostmem_fields(value, fields) and all(_hostmem_u64(x) for x in value.values()))


def _hostmem_account(text):
    """Validate the producer's versioned numeric object; never infer missing values."""
    account = json.loads(text, object_pairs_hook=_hostmem_object)
    if not (_hostmem_fields(account, _HOSTMEM_FIELDS) and account["schema"] == HOSTMEM_SCHEMA
            and _hostmem_fields(account["pool_bytes_card_pc"], HOSTMEM_POOLS)
            and all(_hostmem_pair(x) for x in account["pool_bytes_card_pc"].values())
            and _hostmem_pair(account["heap_free_bytes_card_pc"])
            and all(_hostmem_u64(account[key]) for key in ("streamed_heap_free_bytes", "kept_mip_bytes",
                                                            "untagged_objects_since_start"))
            and _hostmem_optional_counts(account["streamed_allocator"], _HOSTMEM_ALLOCATOR_FIELDS)
            and _hostmem_optional_counts(account["dxgi"], _HOSTMEM_DXGI_FIELDS)):
        raise ValueError("invalid host-memory account object")
    return account


def _elapsed_ticks(left, right):
    delta = right[0] - left[0]
    return (delta.days * 86_400 + delta.seconds) * 10_000_000 + delta.microseconds * 10 + right[1] - left[1]


def _bound_utc(instant, tick=0):
    if tick:
        return instant.isoformat(timespec="microseconds").replace("+00:00", f"{tick}Z")
    return instant.isoformat().replace("+00:00", "Z")


class HostmemAccounts:
    """Optional raw numeric account snapshots in an explicit scored UTC range.

    Observe the same physical line iterator as the presentation parser. Only
    accept the producer's timestamped DEBUG record and raw two-space JSON
    continuations; do not apply the legacy heuristic for wrapped prose to
    digits or JSON strings.
    """
    def __init__(self, start, end, *, start_tick=0, end_tick=0):
        self.start, self.end = start, end
        self.start_tick, self.end_tick = start_tick, end_tick
        self.pending = None
        self.samples = []
        self.last = None
        self.invalid = 0
        self.unbound = 0

    def _finish(self):
        if self.pending is None:
            return
        instant, text = self.pending
        self.pending = None
        try:
            account = _hostmem_account(text)
        except (ValueError, RecursionError):
            self.invalid += 1
            return
        self.samples.append((instant, account))

    def _append(self, instant, text):
        if len(text) > _HOSTMEM_MAX_RECORD:
            self.invalid += 1
            self.pending = None
            return
        self.pending = (instant, text)
        # Each producer continuation except the last ends in a comma.
        # Finish immediately at a possible JSON end, never consume another
        # record or arbitrary prose after a complete object.
        if text.rstrip().endswith("}"):
            self._finish()

    def _feed(self, raw):
        if self.pending is None and HOSTMEM_MARKER not in raw:
            return
        line = _ANSI_RE.sub("", raw.rstrip("\r\n"))
        if self.pending is not None:
            if line.startswith("  ") and not _starts_new_line(line) and HOSTMEM_MARKER not in line:
                instant, text = self.pending
                if len(text) + 1 + len(line) > _HOSTMEM_MAX_RECORD:
                    self.invalid += 1
                    self.pending = None
                else:
                    self._append(instant, text + "\n" + line)
                return
            self._finish()
        if HOSTMEM_MARKER not in line:
            return
        match = _HOSTMEM_HEADER.fullmatch(line)
        if not match:
            # A wrapped or unzoned producer marker cannot be timed safely.
            # Ignore a mention of the marker by another log target.
            if _HOSTMEM_UNBOUND_HEADER.match(line):
                self.unbound += 1
            return
        try:
            instant = timestamp(match[1])
        except ValueError:
            self.unbound += 1
            return
        if not ((self.start, self.start_tick) <= (instant, 0) < (self.end, self.end_tick)):
            return
        if (self.last is not None and instant <= self.last) or len(self.samples) >= _HOSTMEM_MAX_SAMPLES:
            self.invalid += 1
            return
        self.last = instant
        self._append(instant, match[2])

    def observe(self, lines):
        for raw in lines:
            self._feed(raw)
            yield raw
        self._finish()

    def summary(self):
        if not self.samples and not self.invalid and not self.unbound:
            return None
        instants = [instant for instant, _ in self.samples]
        left, right = (self.start, self.start_tick), (self.end, self.end_tick)
        cadence_ticks = _HOSTMEM_CADENCE * 10_000_000
        nominal_floor = _elapsed_ticks(left, right) // cadence_ticks
        # Coverage is a cadence hint, not knowledge of what occurred between
        # samples. Keep even the seventh bound digit for the gap checks.
        edges = [left, *((instant, 0) for instant in instants), right]
        largest_gap = max(_elapsed_ticks(a, b) for a, b in zip(edges, edges[1:]))
        incomplete = (self.invalid or self.unbound or not instants
                      or len(instants) < nominal_floor or largest_gap > 2 * cadence_ticks)
        return {
            "status": "incomplete" if incomplete else "sampled_only",
            "window_start_utc": _bound_utc(self.start, self.start_tick),
            "window_end_utc": _bound_utc(self.end, self.end_tick),
            "nominal_interval_seconds": _HOSTMEM_CADENCE,
            "nominal_floor_samples": nominal_floor,
            "selected_sample_count": len(instants),
            "invalid_records": self.invalid,
            "unbound_records": self.unbound,
            "largest_gap_including_window_edges_seconds": largest_gap / 10_000_000 if instants else None,
            "continuous_coverage_verified": False,
            "samples": [{"utc": _bound_utc(instant), "account": account}
                        for instant, account in self.samples],
        }


def windows(lines, start=None, end=None, *, start_tick=0, end_tick=0):
    row = None
    for lineno, line in _logical_lines(lines):
        if "times between presents over " in line:
            if row and row.get("ms"):
                yield row
            row = None
            try:
                instant = timestamp(line.split(maxsplit=1)[0])
            except ValueError as exc:
                raise ValueError(f"line {lineno}: {exc}") from exc
            # Log instants are whole microseconds. Truncating a bound can move a window across it.
            if ((start is not None and (instant, 0) < (start, start_tick)) or
                    (end is not None and (instant, 0) >= (end, end_tick))):
                continue
            timing, _, changes = line.partition("; change from one to the next:")
            count = number(timing, r"presents over (\d+)")
            if not count or any(number(timing, key + r" ([\d.]+)") is None
                                for key in ("median", "95th percentile", "longest")):
                continue
            row = dict(
                utc=instant.isoformat().replace("+00:00", "Z"),
                frames=int(count),
                interval_change_p95_ms=number(changes, r"95th percentile ([\d.]+)"),
                p50=number(timing, r"median ([\d.]+)"),
                p95=number(timing, r"95th percentile ([\d.]+)"),
                p99=number(timing, r"99th ([\d.]+)"),
                worst=number(timing, r"longest ([\d.]+)"),
            )
            total = re.search(r"\btotal interval (\d+) us\b", line)
            if total:
                row["present_us"] = int(total[1])
        elif row and "dropped per frame:" in line:
            if "ms" in row:
                # Another FPS report without a presents marker starts an untracked window.
                if row.get("ms"):
                    yield row
                row = None
                continue
            fields = _host_fields(line)
            if fields is None:
                row = None
                continue
            row.update(fields)
        elif row and "card's time by what ran" in line:
            count = number(line, r"per frame over (\d+) frames")
            if count == row["frames"]:
                row.update({k: number(line, p) for k, p in CARD.items()})
        elif row and "card memory, the system's count:" in line:
            row.update({k: number(line, p) for k, p in MEMORY.items()})
    if row and row.get("ms"):
        yield row


def summarize(rows):
    if not rows:
        raise ValueError("No matching complete windows")

    def average(key):
        # Only the heaviest zones are printed. Missing is different from zero.
        pairs = [(r[key], r["frames"]) for r in rows if r.get(key) is not None]
        if not pairs:
            return None
        return round(sum(x * w for x, w in pairs) / sum(w for _, w in pairs), 3)

    def peak(key):
        values = [r[key] for r in rows if r.get(key) is not None]
        return round(max(values), 3) if values else None

    def peak_percent(used_key, budget_key):
        ratios = [
            100 * r[used_key] / r[budget_key]
            for r in rows
            if r.get(used_key) is not None and r.get(budget_key) not in (None, 0)
        ]
        return round(max(ratios), 2) if ratios else None

    def gpu_window_stats(key):
        values = [r[key] for r in rows if r.get(key) is not None]
        if not values:
            return None, None, None
        values.sort()
        count = len(values)
        middle = count // 2
        median = values[middle] if count % 2 else (values[middle - 1] + values[middle]) / 2
        rank = (count - 1) * 0.95
        lower = int(rank)
        upper = min(lower + 1, count - 1)
        p95 = round(values[lower] + (values[upper] - values[lower]) * (rank - lower), 3)
        return median, p95, values[-1]

    changes = [r["interval_change_p95_ms"] for r in rows if r.get("interval_change_p95_ms") is not None]
    metrics = {k: average(k) for k in (*HOST, *CARD)}
    measured = [r for r in rows if r.get("present_us", 0) > 0]
    present_us = sum(r["present_us"] for r in measured)
    present_frames = sum(r["frames"] for r in measured)
    gpu_wait_median, gpu_wait_p95, gpu_wait_peak = gpu_window_stats("gpu_wait_ms")
    gpu_busy_median, gpu_busy_p95, gpu_busy_peak = gpu_window_stats("gpu_busy_pct")
    p99s = [r["p99"] for r in rows if r.get("p99") is not None]
    memory = dict(
        peak_vram_used_mb=peak("vram_used_mb"),
        peak_vram_budget_percent=peak_percent("vram_used_mb", "vram_budget_mb"),
        peak_shared_used_mb=peak("shared_used_mb"),
        peak_shared_budget_percent=peak_percent("shared_used_mb", "shared_budget_mb"),
    )
    return dict(
        start=rows[0]["utc"],
        end=rows[-1]["utc"],
        windows=len(rows),
        frames=sum(r["frames"] for r in rows),
        fps=round(1000 / metrics["ms"], 2),
        present_fps=round(1_000_000 * present_frames / present_us, 2) if present_us else None,
        present_frames=present_frames,
        median_window_p95=statistics.median(r["p95"] for r in rows),
        median_window_gpu_wait_ms=gpu_wait_median,
        p95_window_gpu_wait_ms=gpu_wait_p95,
        peak_window_gpu_wait_ms=gpu_wait_peak,
        median_window_gpu_busy_pct=gpu_busy_median,
        p95_window_gpu_busy_pct=gpu_busy_p95,
        peak_window_gpu_busy_pct=gpu_busy_peak,
        median_window_interval_change_p95_ms=statistics.median(changes) if changes else None,
        median_window_p99=statistics.median(p99s) if p99s else None,
        worst=max(r["worst"] for r in rows),
        **metrics,
        **memory,
        coverage={
            k: sum(r.get(k) is not None for r in rows)
            for k in (*metrics, *MEMORY, "interval_change_p95_ms")
        },
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("start", help="inclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("end", help="exclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        start, end = time_bound(args.start), time_bound(args.end)
        if start >= end:
            parser.error("start must be earlier than end")
        hostmem = HostmemAccounts(start[0], end[0], start_tick=start[1], end_tick=end[1])
        with args.log.open(encoding=log_encoding(args.log), errors="replace") as src:
            rows = list(windows(hostmem.observe(src), start[0], end[0], start_tick=start[1], end_tick=end[1]))
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    if not rows:
        parser.error("No complete windows in this UTC range")
    result = summarize(rows)
    if (account := hostmem.summary()) is not None:
        result["hostmem_account"] = account
    csv_path = args.output.parent / (args.output.name + ".csv")
    json_path = args.output.parent / (args.output.name + ".json")
    if csv_path.exists() or json_path.exists():
        parser.error("Choose a new output name")
    with csv_path.open("x", newline="", encoding="utf-8") as dest:
        writer = csv.DictWriter(dest, fieldnames=list(dict.fromkeys(k for r in rows for k in r)))
        writer.writeheader()
        writer.writerows(rows)
    out = json.dumps(result, indent=2)
    with json_path.open("x", encoding="utf-8") as dest:
        dest.write(out + "\n")
    print(out)
