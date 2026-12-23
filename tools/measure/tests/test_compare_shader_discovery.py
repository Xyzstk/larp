"""The sparse discovery comparator uses only generated inputs and rejects unequal work."""
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from subprocess import CompletedProcess

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compare_shader_discovery as bench


class DiscoveryMeter(unittest.TestCase):
    def test_synthetic_inputs_cover_negative_raw_and_packed_orders(self):
        with tempfile.TemporaryDirectory() as tmp:
            cases = {tag: (path.read_bytes(), expected)
                     for tag, path, expected in bench.fixtures(Path(tmp), 1 << 20)}
        self.assertEqual(len(cases), 7)
        self.assertFalse(any(m in cases["negative"][0] for m in (b"DXBC", b"SGD5")))
        self.assertEqual(cases["raw-dense"][0].count(b"DXBC"), 256)
        self.assertEqual(cases["raw-dense"][1][1], 255)
        table, expected = cases["raw-tables"]
        self.assertEqual(expected, (64, 8192 - 64, 1, 0, 0))
        self.assertEqual(table.count(b"DXBC"), 8192)
        self.assertEqual(struct.unpack_from("<II", table, 24), (96, 4))
        for index, offset in enumerate(struct.unpack_from("<4I", table, 32)):
            self.assertEqual(struct.unpack_from("<4sII", table, offset), (b"TEST", 4, index))
        self.assertEqual(table[:128], table[8192:8192 + 128])
        mixed = cases["mixed"][0]
        self.assertLess(mixed.index(b"\xe7\xdc\r\0"), mixed.index(b"DXBC"))
        self.assertLess(mixed.index(b"DXBC"), mixed.index(b"SGD5"))
        self.assertEqual(len(cases["tiny"][0]), 2048)

    def test_missing_duplicate_or_unexpected_results_are_rejected(self):
        good = "containers   1 unique, 0 duplicates; 1 files, 0 ignored, 0 unread or oversized, 2048 bytes read"
        for stdout in ("no result", good + "\n" + good, good.replace("0 duplicates", "1 duplicates")):
            with self.subTest(stdout=stdout), patch.object(
                bench.subprocess, "run", return_value=CompletedProcess([], 0, stdout, "")
            ):
                with self.assertRaises(ValueError):
                    bench.run(Path("synthetic-exe"), Path("synthetic-input"), (1, 0, 1, 0, 0), Path("."))

    def test_read_count_can_exceed_input_size_for_a_packed_replay(self):
        row = "containers   1 unique, 1 duplicates; 1 files, 0 ignored, 0 unread or oversized, 65536 bytes read"
        with patch.object(bench.subprocess, "run", return_value=CompletedProcess([], 0, row, "")) as do:
            _, read = bench.run(Path("synthetic-exe"), Path("synthetic-input"), (1, 1, 1, 0, 0), Path("."))
        self.assertEqual(read, 65536)
        self.assertEqual(do.call_args.args[0][1:3], ["prepare-shaders", "--dry-run"])


if __name__ == "__main__":
    unittest.main()
