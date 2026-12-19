"""Synthetic logs for presence-based draw and ray tracing checks."""
from io import StringIO
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import fidelity_check

MARKER = "2026-01-01T00:00:00Z times between presents over 10 frames: median 20, 95th percentile 25, longest 40\n"
HOST = "50 fps, 20 ms/frame, 100 draws/frame; dropped per frame: 0\n"
WINDOW = MARKER + HOST
DRAW = "WARN larp_gpu::draw: draw: dropped, a root UAV without a bound view heap\n"
DISPATCH = "WARN larp_gpu::draw: dispatch: dropped, no host pipeline pipeline=123\n"


class FidelityTest(unittest.TestCase):
    def test_reasons_and_decoys(self):
        for reason in (
            "draw: a draw or mesh dispatch with another kind of pipeline is dropped",
            "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or no free slot)",
            "host ray tracing: a program translated with ray queries is dispatched before the host side is ready "
            "(no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is",
            "host ray tracing: a structure's host size is larger than the range the title gave it; refused (the first 8 are said)",
            "host ray tracing: a build's scratch is not in memory the card owns; refused",
            "host ray tracing: a build larger than the range the title gave the structure; refused",
            "host command signature: refused",
        ):
            with self.subTest(reason=reason):
                lines = f"INFO {reason}\nWARN unrelated\n\x1b[33mWARN\x1b[0m {reason} at=123\n"
                found, unknown = fidelity_check.inspect_log(StringIO(lines + WINDOW))
                self.assertEqual(len(found), 1)
                self.assertIn(next(iter(found)), reason)
                self.assertEqual(unknown, 1)
                self.assertFalse(fidelity_check.inspect_log(StringIO(f"INFO {reason}\n" + WINDOW))[0])

    def test_reject_incomplete_or_incompatible(self):
        self.assertEqual(fidelity_check.inspect_log(StringIO(WINDOW)), (set(), 0))
        for text in ("", "foreign\n", DRAW, HOST, MARKER, WINDOW + MARKER, WINDOW + HOST,
                     WINDOW + "WARN partial", WINDOW + "\0\n", WINDOW + "50 fps, 20 ms/frame\n"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                fidelity_check.inspect_log(StringIO(text))

    def test_cli_new_vs_repeated_and_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            a, b = Path(tmp) / "a.log", Path(tmp) / "b.log"
            a.write_bytes((DRAW + WINDOW).replace("\n", "\r\n").encode("utf-8-sig"))

            def run(text):
                b.write_text(text, encoding="utf-8")
                return subprocess.run([sys.executable, fidelity_check.__file__, str(a), str(b)],
                                      text=True, capture_output=True)

            same = run(DRAW * 3 + "WARN private detail\n" + WINDOW * 2)
            self.assertEqual(same.returncode, 0)
            self.assertIn("before=0, after=1", same.stdout)
            self.assertNotIn("private detail", same.stdout)
            changed = run(DISPATCH * 2 + WINDOW)
            self.assertEqual(changed.returncode, 1)
            self.assertEqual(changed.stdout.count("NEW: dispatch: dropped"), 1)
            self.assertNotIn("pipeline=123", changed.stdout)
            self.assertEqual(run(WINDOW.replace("frame: 0", "frame: 1")).returncode, 1)
            invalid = run(WINDOW + MARKER)
            self.assertEqual(invalid.returncode, 2)
            self.assertIn("b.log: expected complete", invalid.stderr)
            self.assertFalse(invalid.stdout)

    def test_wrapped_tee_object_lines_and_command_signature(self):
        def wrap(line, width):
            body = line.rstrip("\n")
            return "".join(body[i:i + width] + "\n" for i in range(0, len(body), width))

        long_marker = (
            "2026-01-01T00:00:00.123456Z times between presents over 10 frames: median 20.0, "
            "95th percentile 25.0, longest 40.0; change from one to the next: 95th percentile 3.2; "
            "total interval 200000 us\n"
        )
        long_host = (
            "50.0 fps, 20.0 ms/frame (4.1 ms preparing; 15.2 ms on the GPU), 100 draws/frame; "
            "dropped per frame: 0 without a host pipeline (0 being made), 12 indirect executions; "
            "the card about 91% busy\n"
        )
        long_dispatch = (
            "2026-01-01T00:00:00.123456Z  WARN larp_gpu::draw: shader=0x0123456789abcdef "
            "pass=compute_tile_012345678901234567890 dispatch: dropped, no host pipeline pipeline=123\n"
        )
        long_sig = (
            "2026-01-01T00:00:00.123456Z  WARN larp_gpu::draw: command_list=0x0123456789abcdef "
            "stage=indirect_012345678901234567890 host command signature: refused kind=1 stride=16 error=E_INVALIDARG\n"
        )
        long_info = (
            "2026-01-01T00:00:00.123456Z  INFO larp_gpu::draw: command_list=0x0123456789abcdef "
            "stage=indirect_012345678901234567890 host command signature: refused kind=1 stride=16 error=E_INVALIDARG\n"
        )

        with tempfile.TemporaryDirectory() as tmp:
            a, b = Path(tmp) / "a.log", Path(tmp) / "b.log"
            for width in (80, 120):
                for line in (long_marker, long_host, long_dispatch, long_sig, long_info):
                    self.assertGreater(len(line.rstrip("\n")), width)
                wrapped_window = wrap(long_marker, width) + wrap(long_host, width)
                a.write_text(wrapped_window, encoding="utf-8")
                b.write_text(wrapped_window, encoding="utf-8")
                clean = subprocess.run([sys.executable, fidelity_check.__file__, str(a), str(b)],
                                       text=True, capture_output=True)
                self.assertEqual(clean.returncode, 0, f"width={width}: {clean.stderr}")

                b.write_text(wrap(long_dispatch, width) + wrapped_window, encoding="utf-8")
                reg = subprocess.run([sys.executable, fidelity_check.__file__, str(a), str(b)],
                                     text=True, capture_output=True)
                self.assertEqual(reg.returncode, 1, f"width={width}: {reg.stdout}")
                self.assertIn("NEW: dispatch: dropped, no host pipeline", reg.stdout)

                b.write_text(wrap(long_sig, width) + wrapped_window, encoding="utf-8")
                sig_reg = subprocess.run([sys.executable, fidelity_check.__file__, str(a), str(b)],
                                         text=True, capture_output=True)
                self.assertEqual(sig_reg.returncode, 1, f"width={width}: {sig_reg.stdout}")
                self.assertIn("NEW: host command signature: refused", sig_reg.stdout)

                found, unknown = fidelity_check.inspect_log(
                    StringIO(wrap(long_info, width) + wrapped_window)
                )
                self.assertEqual((found, unknown), (set(), 0))

    def test_level_is_anchored_to_prefix(self):
        text = (
            "2026-01-01T00:00:00.123456Z  INFO larp_gpu::core: started\n"
            "unprefixed INFO token: host command signature: refused\n"
            "unprefixed message mentioning WARN without a prefix\n"
            + WINDOW
        )
        found, unknown = fidelity_check.inspect_log(StringIO(text))
        self.assertEqual(found, {"host command signature: refused"})
        self.assertEqual(unknown, 0)
