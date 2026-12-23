"""Compare two local LARP executables' opt-in offline shader discovery with synthetic data.

Example: python tools/measure/compare_shader_discovery.py --work D:/larp-bench baseline/larp.exe candidate/larp.exe
Both arms run only `prepare-shaders --dry-run`, do not receive a title or game directory,
and must report the same known counts. Times include process startup and warm filesystem
cache. No shader translations, cache writes or GPU/gameplay timing are measured.
"""
import argparse
import re
import statistics
import struct
import subprocess
import tempfile
import time
import zlib
from pathlib import Path


SUMMARY = re.compile(
    r"^containers\s+(\d+) unique, (\d+) duplicates; (\d+) files, "
    r"(\d+) ignored, (\d+) unread or oversized, (\d+) bytes read\s*$", re.MULTILINE
)


def fixtures(folder, size):
    raw = bytearray(32)
    raw[:4] = b"DXBC"
    struct.pack_into("<I", raw, 24, len(raw))
    packer = zlib.compressobj(6, zlib.DEFLATED, -15)
    payload = packer.compress(raw) + packer.flush()
    n = 12 + len(payload)
    record = b"\x00\x32" + struct.pack("<IIII", n, 0x000DDCE7, n, len(raw)) + payload
    for name in ("negative", "raw-dense", "raw-tables", "raw-late", "packed-late", "mixed", "tiny"):
        length = 2048 if name == "tiny" else size
        path = folder / (name + ".bin")
        with path.open("wb") as file:
            slab = bytearray(b"X" * min(65536, length))
            if name == "raw-dense":
                for pos in range(0, len(slab), 4096):
                    slab[pos:pos + len(raw)] = raw
            elif name == "raw-tables":
                # Four real parseable part headers, with 64 shader identities per
                # repeated slab. This measures duplicate table walks on dense input.
                for pos in range(0, len(slab), 128):
                    shader = bytearray(96)
                    shader[:4] = b"DXBC"
                    struct.pack_into("<I", shader, 4, (pos // 128) % 64)
                    struct.pack_into("<II", shader, 24, 96, 4)
                    for i in range(4):
                        offset = 48 + i * 12
                        struct.pack_into("<I", shader, 32 + i * 4, offset)
                        struct.pack_into("<4sII", shader, offset, b"TEST", 4, i)
                    slab[pos:pos + len(shader)] = shader
            count, tail = divmod(length, len(slab))
            for _ in range(count):
                file.write(slab)
            file.write(slab[:tail])
            if name in {"packed-late", "mixed"}:
                file.seek(64)
                file.write(record)
                file.seek(length - 4)
                file.write(b"SGD5")
            if name in {"raw-late", "mixed", "tiny"}:
                file.seek(length // 2 if name == "mixed" else length - len(raw))
                file.write(raw)
        unique = int(name != "negative")
        duplicates = length // 4096 - 1 if name == "raw-dense" else int(name == "mixed")
        if name == "raw-tables":
            unique = min(length // 128, 64)
            duplicates = length // 128 - unique
        yield name, path, (unique, duplicates, 1, 0, 0)


def run(exe, path, expected, cwd):
    start = time.perf_counter_ns()
    proc = subprocess.run([exe, "prepare-shaders", "--dry-run", path], cwd=cwd,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                          encoding="utf-8", errors="replace", timeout=120, check=True)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    rows = SUMMARY.findall(proc.stdout)
    if len(rows) != 1:
        raise ValueError(f"{exe.name}: expected one final discovery summary; got {len(rows)}")
    *counts, read = map(int, rows[0])
    if tuple(counts) != expected:
        raise ValueError(f"{exe.name}: wrong discovery result: {counts}, expected {expected}")
    return elapsed, read


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--work", type=Path, required=True, help="existing scratch directory")
    parser.add_argument("--mib", type=int, default=32, choices=range(1, 129), metavar="1..128")
    parser.add_argument("--samples", type=int, default=9, choices=range(3, 32), metavar="3..31")
    args = parser.parse_args()
    binaries = [args.baseline.resolve(), args.candidate.resolve()]
    if not args.work.is_dir() or not all(path.is_file() for path in binaries):
        parser.error("provide two local executables and an existing scratch directory")
    with tempfile.TemporaryDirectory(prefix="larp-discovery-", dir=args.work.resolve()) as tmp:
        folder = Path(tmp)
        for name, path, expected in fixtures(folder, args.mib << 20):
            times = [[], []]
            reads = [set(), set()]
            for k in range(args.samples + 1):
                for arm in [k % 2, 1 - k % 2]:
                    elapsed, read = run(binaries[arm], path, expected, folder)
                    if k:
                        times[arm].append(elapsed)
                        reads[arm].add(read)
            if any(len(values) != 1 for values in reads):
                raise ValueError(f"{name}: unstable read counts: {reads}")
            print(f"{name:12} old/new median ms: {statistics.median(times[0]):.2f} / "
                  f"{statistics.median(times[1]):.2f}; bytes read: "
                  f"{next(iter(reads[0]))} / {next(iter(reads[1]))}")
            path.unlink()


if __name__ == "__main__":
    main()
