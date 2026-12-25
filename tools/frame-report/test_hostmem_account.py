"""Optional exact hostmem account samples, not frame windows or residency."""
from copy import deepcopy
from datetime import timedelta
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import frame_report as fr

START = fr.timestamp("2026-01-01T00:00:00Z")
POOL_KEYS = (
    "pool.streamed", "pool.textures", "pool.copies", "pool.fed_heap",
    "pool.geometry", "pool.ray_tracing", "pool.bind", "pool.frame_gen",
    "pool.sharpen", "pool.stabilise", "pool.ray_reconstruction", "pool.upload",
    "pool.read_back", "pool.diagnostics", "pool.alias_pool",
)


def stamp(seconds):
    return (START + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")


def payload(number=0, *, allocator=True, dxgi=True):
    return {
        "schema": "larp-hostmem-account@1",
        "pool_bytes_card_pc": {key: [number + 1024 * i, 512 * i] for i, key in enumerate(POOL_KEYS)},
        "heap_free_bytes_card_pc": [2**64 - 2, 2**64 - 3],
        "streamed_heap_free_bytes": 123,
        "kept_mip_bytes": 17,
        "streamed_allocator": {"heap_bytes": 1000, "taken_bytes": 877} if allocator else None,
        "dxgi": {"local_used_bytes": 701, "local_budget_bytes": 809,
                 "nonlocal_used_bytes": 107, "nonlocal_budget_bytes": 1009} if dxgi else None,
        "untagged_objects_since_start": 3,
    }


def record(seconds, account=None, *, raw=None, color=False):
    """Match the Rust emitter's comma-separated, two-space JSON continuation."""
    if raw is None:
        raw = json.dumps(payload() if account is None else account, separators=(", ", ":"))
    message = "host memory account: " + raw
    pieces = message.split(", ")
    lines = [pieces[0]]
    for piece in pieces[1:]:
        if len(lines[-1]) + 3 + len(piece) > 200:
            lines[-1] += ","
            lines.append("  " + piece)
        else:
            lines[-1] += ", " + piece
    if color:
        lines[0] = "\x1b[2m" + stamp(seconds) + "\x1b[0m DEBUG larp_gpu::hostmem: " + lines[0]
    else:
        lines[0] = stamp(seconds) + " DEBUG larp_gpu::hostmem: " + lines[0]
    return lines


def frame(seconds):
    return [
        stamp(seconds) + " INFO times between presents over 10 frames: median 12, 95th percentile 18, longest 25",
        "50 fps, 20 ms/frame, 100 draws/frame; dropped per frame: 0",
    ]


def collect(lines, end=120, start=0, *, start_tick=0, end_tick=0):
    collector = fr.HostmemAccounts(START + timedelta(seconds=start), START + timedelta(seconds=end),
                                   start_tick=start_tick, end_tick=end_tick)
    observed = list(collector.observe(lines))
    assert observed == lines, "collector must pass physical input through unchanged"
    return collector.summary()


class HostmemAccountTests(unittest.TestCase):
    def test_exact_bytes_null_fields_and_scored_window_selection(self):
        before = record(-30, payload(9999999))
        expected = [payload(0), payload(5, allocator=False, dxgi=False),
                    payload(11), payload(19)]
        selected = sum((record(t, p, color=t == 30) for t, p in zip((0, 30, 60, 90), expected)), [])
        after = record(120, payload(9999999))
        result = collect(before + selected + after)
        self.assertEqual(result["status"], "sampled_only")
        self.assertEqual(result["selected_sample_count"], 4)
        self.assertEqual(result["nominal_floor_samples"], 4)
        self.assertEqual(result["largest_gap_including_window_edges_seconds"], 30)
        self.assertEqual([x["account"] for x in result["samples"]], expected)
        self.assertEqual([x["utc"] for x in result["samples"]], [stamp(t) for t in (0, 30, 60, 90)])
        self.assertEqual(result["samples"][0]["account"]["heap_free_bytes_card_pc"], [2**64-2, 2**64-3])
        self.assertFalse(result["continuous_coverage_verified"])

    def test_truncated_record_does_not_consume_next_timestamp_or_frame(self):
        incomplete = record(0)[:-1]
        lines = incomplete + frame(10) + record(30, payload(9)) + frame(35)
        collector = fr.HostmemAccounts(START, START + timedelta(seconds=60))
        rows = list(fr.windows(collector.observe(lines)))
        self.assertEqual([r["utc"] for r in rows], [stamp(10), stamp(35)])
        result = collector.summary()
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["invalid_records"], 1)
        self.assertEqual(result["selected_sample_count"], 1)
        self.assertEqual(result["samples"][0]["account"], payload(9))

    def test_strict_schema_types_duplicate_fields_and_malformed_json(self):
        variants = []
        for field, value in (("schema", "wrong-version"), ("kept_mip_bytes", True),
                             ("streamed_heap_free_bytes", -1), ("untagged_objects_since_start", 2**64),
                             ("heap_free_bytes_card_pc", [1, 2.0]),
                             ("streamed_allocator", {"heap_bytes": 1}),
                             ("dxgi", {"local_used_bytes": 1})):
            bad = payload()
            bad[field] = value
            variants.append(record(0, bad))
        for value in (None, [-1, 2], [1, True], [1.0, 2], [1, 2**64], [1], [1, 2, 3]):
            bad = payload()
            bad["pool_bytes_card_pc"]["pool.streamed"] = value
            variants.append(record(0, bad))
        bad = payload()
        del bad["pool_bytes_card_pc"]["pool.copies"]
        variants.append(record(0, bad))
        bad = payload()
        bad["pool_bytes_card_pc"]["pool.unknown"] = [0, 0]
        variants.append(record(0, bad))
        good = json.dumps(payload())
        variants.append(record(0, raw=good.replace('"kept_mip_bytes": 17', '"kept_mip_bytes": 17, "kept_mip_bytes": 18')))
        variants.append(record(0, raw=good + "{}"))
        variants.append(record(0, raw=good.replace('"kept_mip_bytes": 17', '"kept_mip_bytes": NaN')))
        for i, lines in enumerate(variants):
            with self.subTest(case=i):
                result = collect(lines + record(30, payload(55)))
                self.assertEqual(result["status"], "incomplete")
                self.assertEqual(result["invalid_records"], 1)
                self.assertEqual(result["selected_sample_count"], 1)
                self.assertEqual(result["samples"][0]["account"], payload(55))

    def test_duplicate_regressive_and_sparse_samples_are_not_complete(self):
        lines = record(0) + record(0, payload(1)) + record(90, payload(2)) + record(60, payload(3))
        result = collect(lines)
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["invalid_records"], 2)
        self.assertEqual(result["selected_sample_count"], 2)
        self.assertEqual(result["largest_gap_including_window_edges_seconds"], 90)
        sparse = collect(record(45), end=120)
        self.assertEqual(sparse["status"], "incomplete")
        self.assertEqual(sparse["invalid_records"], 0)

    def test_seventh_digit_boundary_and_unbound_marker(self):
        result = collect(record(0) + record(30), end=30, start_tick=1, end_tick=1)
        self.assertEqual([x["utc"] for x in result["samples"]], [stamp(30)])
        self.assertEqual(result["window_start_utc"], "2026-01-01T00:00:00.0000001Z")
        self.assertEqual(result["window_end_utc"], "2026-01-01T00:00:30.0000001Z")
        short = collect(record(1), end=30, start_tick=1)
        self.assertEqual(short["nominal_floor_samples"], 0)
        broken = record(0)
        broken[0] = broken[0].replace(stamp(0), "bad-clock")
        result = collect(broken)
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["unbound_records"], 1)
        self.assertEqual(result["selected_sample_count"], 0)

    def test_hard_wrapped_json_digits_are_not_reconstructed(self):
        # The producer's legitimate comma wrap never splits a number. A
        # corrupted/raw external wrap inside digits cannot be guessed.
        lines = record(0)
        for i, line in enumerate(lines):
            if "18446744073709551614" in line:
                split = line.index("18446744073709551614") + 10
                lines[i:i+1] = [line[:split], "  " + line[split:]]
                break
        result = collect(lines + record(30))
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["invalid_records"], 1)
        self.assertEqual(result["selected_sample_count"], 1)

    def test_record_bound_rejects_oversize_continuation_without_hiding_next_sample(self):
        broken = record(0)[:1] + ["  " + "9" * fr._HOSTMEM_MAX_RECORD]
        result = collect(broken + record(30))
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["invalid_records"], 1)
        self.assertEqual(result["selected_sample_count"], 1)

    def test_absence_outside_window_and_unrelated_mention_omit_summary(self):
        self.assertIsNone(collect(frame(5)))
        self.assertIsNone(collect(record(-1) + record(120) + frame(5)))
        self.assertIsNone(collect([stamp(0) + " INFO other: host memory account: unrelated"] + frame(5)))
        mention = stamp(110) + " INFO unrelated: see larp_gpu::hostmem: host memory account: example"
        self.assertIsNone(collect([mention]))
        result = collect(record(0) + record(30) + record(60) + record(90) + [mention])
        self.assertEqual(result["status"], "sampled_only")
        self.assertEqual(result["unbound_records"], 0)

    def test_wrapped_producer_header_remains_unbound(self):
        for prefix in ("larp_gpu::hostmem:", "  DEBUG larp_gpu::hostmem:",
                       "  bad-clock DEBUG larp_gpu::hostmem:"):
            with self.subTest(prefix=prefix):
                result = collect([prefix + " host memory account: {}"])
                self.assertEqual(result["status"], "incomplete")
                self.assertEqual(result["unbound_records"], 1)


    def test_cli_optional_json_without_changing_frame_csv_or_summary(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "run.log"
            lines = frame(0) + record(0) + frame(30) + record(30, payload(1))
            old = frame(0) + frame(30)
            results = {}
            for name, data in (("legacy", old), ("numeric", lines)):
                log.write_text("\n".join(data) + "\n", encoding="utf-8")
                out = Path(folder) / name
                result = subprocess.run([sys.executable, fr.__file__, log, stamp(0), stamp(60), out],
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                results[name] = json.loads(result.stdout)
            self.assertNotIn("hostmem_account", results["legacy"])
            optional = results["numeric"].pop("hostmem_account")
            self.assertEqual(optional["status"], "sampled_only")
            self.assertEqual(optional["selected_sample_count"], 2)
            self.assertEqual(results["numeric"], results["legacy"])
            self.assertEqual((Path(folder) / "legacy.csv").read_bytes(),
                             (Path(folder) / "numeric.csv").read_bytes())


if __name__ == "__main__":
    unittest.main()
