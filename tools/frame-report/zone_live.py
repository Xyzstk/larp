#!/usr/bin/env python3
"""Follow new LARP_ZONE_TRACE frame records without loading trace history."""

import argparse
import heapq
import json
import math
import os
import sys
import time
from pathlib import Path

from zone_trace import NS_PER_MS, U64_MAX, atoms

READ_BYTES = 256 * 1024
MAX_LINE_BYTES = 1024 * 1024
ANCHOR_BYTES = 64


class Tail:
    """Read one bounded chunk per poll and retain only an unfinished line."""

    def __init__(self, path, max_line=MAX_LINE_BYTES):
        self.path = Path(path)
        self.max_line = max_line
        self.identity = None
        self.position = 0
        self.anchor = b""
        self.pending = bytearray()
        self.discard = False
        self.first = True
        self.more = False
        try:
            with self.path.open("rb") as stream:
                self.identity = self.key(os.fstat(stream.fileno()))
                self.position = stream.seek(0, os.SEEK_END)
                self.anchor = self.read_anchor(stream)
                # The writer may have already written part of its next line.
                self.discard = bool(self.anchor and not self.anchor.endswith(b"\n"))
                self.first = False
        except FileNotFoundError:
            pass

    @staticmethod
    def key(stat):
        return stat.st_dev, stat.st_ino

    def read_anchor(self, stream):
        count = min(self.position, ANCHOR_BYTES)
        stream.seek(self.position - count)
        return stream.read(count)

    def poll(self):
        self.more = False
        try:
            with self.path.open("rb") as stream:
                stat = os.fstat(stream.fileno())
                identity = self.key(stat)
                if self.first:
                    self.first = False
                elif self.identity != identity or stat.st_size < self.position or self.anchor != self.read_anchor(stream):
                    self.position = 0
                    self.anchor = b""
                    self.pending.clear()
                    self.discard = False
                    yield "reset", None
                self.identity = identity
                stream.seek(self.position)
                chunk = stream.read(READ_BYTES)
                self.position += len(chunk)
                self.anchor = (self.anchor + chunk)[-ANCHOR_BYTES:]
                self.more = len(chunk) == READ_BYTES
        except FileNotFoundError:
            # Keep waiting for a replacement file. If it reappears, don't
            # join its first fragment to an unfinished old record.
            if not self.first:
                self.identity = None
            return
        parts = chunk.split(b"\n")
        for line in parts[:-1]:
            if not self.discard:
                if len(self.pending) + len(line) > self.max_line:
                    yield "oversized", None
                else:
                    self.pending.extend(line)
                    yield "line", bytes(self.pending)
            self.pending.clear()
            self.discard = False
        tail = parts[-1]
        if not self.discard:
            if len(self.pending) + len(tail) > self.max_line:
                self.pending.clear()
                self.discard = True
                yield "oversized", None
            else:
                self.pending.extend(tail)


def frame(record):
    if not isinstance(record, dict):
        raise ValueError("expected object")
    if record.get("kind") == "summary":
        return None
    if record.get("kind") != "frame":
        raise ValueError("unexpected record kind")
    number = record.get("frame")
    if type(number) is not int or not 0 <= number <= U64_MAX:
        raise ValueError("invalid frame ID")
    plots = record.get("plots", {})
    if not isinstance(plots, dict):
        raise ValueError("expected plots object")
    ms = plots.get("frame ms")
    if "frame ms" in plots and (type(ms) not in (int, float) or not math.isfinite(ms) or ms < 0):
        raise ValueError("invalid frame duration")
    return number, ms


def printable(value):
    return json.dumps(value[:120], ensure_ascii=True) if isinstance(value, str) else str(value)


def describe(record, number, ms, top):
    labels = [f"frame={number}"]
    present = record.get("present_frame")
    if type(present) is int and 0 <= present <= U64_MAX:
        labels.append(f"present={present}")
    for key in ("build_id", "build_commit"):
        value = record.get(key)
        if isinstance(value, str) and value:
            labels.append(f"{key}={printable(value)}")

    names = {}
    grouped = atoms(record, names)
    output = [f"Long frame: {' '.join(labels)} duration={ms:.3f} ms"]
    for kind in ("cpu", "gpu"):
        candidates = ((key, row) for key, row in grouped.items() if key[0] == kind and key[1] is not None)
        ranked = heapq.nlargest(top, candidates, key=lambda item: item[1].self_ns)
        if not ranked:
            output.append(f"  {kind.upper()}: no recorded zones")
        for (_, owner, name), row in ranked:
            lane = f"{printable(names[owner])} tid={owner}" if kind == "cpu" else printable(owner)
            output.append(f"  {kind.upper()} {lane} {printable(name)} self={row.self_ns / NS_PER_MS:.3f} ms calls={row.calls}")
    return "\n".join(output)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Existing traces start at EOF: a terminal cap written before attachment is not replayed.",
    )
    parser.add_argument("trace", type=Path, help="existing or soon-to-be-created JSONL trace")
    parser.add_argument("--threshold-ms", type=float, default=33.3, help="show frames at or above this time")
    parser.add_argument("--top", type=int, default=3, help="zones per CPU/GPU group (1–20)")
    parser.add_argument("--seconds", type=float, help="optional monitor duration; default until Ctrl+C")
    args = parser.parse_args(argv)
    if not math.isfinite(args.threshold_ms) or args.threshold_ms <= 0 or not 1 <= args.top <= 20:
        parser.error("threshold must be positive and finite; --top must be 1–20")
    if args.seconds is not None and (not math.isfinite(args.seconds) or args.seconds <= 0):
        parser.error("--seconds must be positive and finite")
    frames = long = invalid = oversized = untimed = 0
    start = time.monotonic()
    status_due = start + 2.0
    latest = None
    capped = False
    stop = None if args.seconds is None else start + args.seconds
    try:
        tail = Tail(args.trace)
        print(f"Watching new frame records from {args.trace}. Zone times are observations, not causes.", flush=True)
        while not capped and (stop is None or time.monotonic() < stop):
            for event, data in tail.poll():
                if event == "reset":
                    latest = None
                    print("Trace restarted or replaced; frame IDs may restart.", flush=True)
                elif event == "oversized":
                    oversized += 1
                else:
                    try:
                        record = json.loads(data.decode("utf-8"))
                        if isinstance(record, dict) and record.get("kind") == "cap":
                            reason, count = record.get("reason"), record.get("recorded_frames")
                            if reason not in ("bytes", "time") or type(count) is not int or not 0 <= count <= U64_MAX:
                                raise ValueError("invalid capture cap record")
                            print(f"Trace capped by {reason}; writer recorded {count} frames.", flush=True)
                            capped = True
                            break
                        found = frame(record)
                        if found is None:
                            continue
                        number, ms = found
                        if ms is not None and ms >= args.threshold_ms:
                            print(describe(record, number, ms, args.top), flush=True)
                            long += 1
                        latest = (number, ms)
                        frames += 1
                        untimed += ms is None
                    except (ValueError, KeyError, OverflowError, RecursionError):
                        invalid += 1
            if capped:
                break
            now = time.monotonic()
            if now >= status_due:
                current = "waiting for a frame"
                if latest is not None:
                    number, ms = latest
                    duration = "duration unavailable" if ms is None else f"{ms:.3f} ms"
                    current = f"last frame={number} {duration}"
                print(f"Live: {current}; {frames} frames read, {long} long.", flush=True)
                status_due = now + 2.0
            if not tail.more:
                time.sleep(0.1)
    except KeyboardInterrupt:
        pass
    except OSError as error:
        print(f"Cannot follow trace: {error}", file=sys.stderr)
        return 1
    print(f"Stopped: {frames} frames ({untimed} without duration), {long} long, "
          f"{invalid} invalid records, {oversized} oversized records.", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
