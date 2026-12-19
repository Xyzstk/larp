"""Synthetic comparisons using the local frame report format."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import compare


def sample(frames, ms, draws):
    return [
        f"2026-01-01T00:00:00Z times between presents over {frames} frames: "
        "median 20, 95th percentile 25, longest 50",
        f"50 fps, {ms} ms/frame ({ms} ms preparing; 9 ms on the GPU), "
        f"{draws} draws/frame; dropped per frame: 0; the card about 20% busy",
    ]


class CompareTest(unittest.TestCase):
    def test_weighting_threshold_and_coverage(self):
        lines = sample(100, 20, 7999)
        lines.append("card's time by what ran, per frame over 99 frames: graphics queue 99 ms")
        lines.append("card memory, the system's count: the card's own in use 900 MB")
        more = sample(50, 40, 8000)
        more[0] += "; change from one to the next: median 1 ms, 95th percentile 3, largest 8"
        more.append("card's time by what ran, per frame over 50 frames: graphics queue 0 ms")
        result = compare.column(lines + more + sample(100, 10, 9000)[:1])
        self.assertEqual(result["FPS"], "37.50")
        self.assertEqual(result["FPS (>=8000 draws/frame)"], "25.00 (1/2)")
        self.assertEqual(result["CPU preparation (ms/frame)"], "26.67")
        self.assertEqual(result["GPU graphics queue (ms/frame)"], "0.00 (1/2)")
        self.assertEqual(result["Median window d95 (ms)"], "3.00 (1/2)")
        self.assertEqual(result["Peak reported local memory (MB)"], "900 (1/2)")

    def test_median_and_peak(self):
        lines = []
        for frames, change, memory in [(10, 2, 400), (90, 8, 100)]:
            window = sample(frames, 20, 100)
            window[0] += f"; change from one to the next: median 1 ms, 95th percentile {change}"
            lines.extend(window)
            lines.append(f"card memory, the system's count: the card's own in use {memory} MB")
        result = compare.column(lines)
        self.assertEqual(result["Median window d95 (ms)"], "5.00")
        self.assertEqual(result["Peak reported local memory (MB)"], "400")
        self.assertEqual(result["GPU graphics queue (ms/frame)"], "n/a")

    def test_cli_encodings_and_invalid_after(self):
        with tempfile.TemporaryDirectory() as tmp:
            a, b = Path(tmp) / "a.log", Path(tmp) / "b.log"
            a.write_bytes("\r\n".join(sample(10, 20, 500)).encode("utf-8-sig"))
            b.write_bytes("\r\n".join(sample(20, 40, 499)).encode("utf-16"))
            cmd = [sys.executable, compare.__file__, str(a), str(b), "--heavy-draws", "500"]
            report = subprocess.check_output(cmd, text=True)
            self.assertIn("| FPS (>=500 draws/frame) | 50.00 (1/1) | n/a |", report)
            self.assertIn("| Frames | 10 | 20 |", report)
            self.assertNotIn(tmp, report)
            b.write_text("unrelated", encoding="utf-8")
            failed = subprocess.run(cmd, capture_output=True, text=True)
            self.assertEqual(failed.returncode, 2)
            self.assertFalse(failed.stdout)
            self.assertIn("b.log: No matching complete windows", failed.stderr)
