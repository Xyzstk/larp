import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import zone_live


def line(record):
    return json.dumps(record).encode() + b"\n"


def record(number, ms=None, **extra):
    return {"kind": "frame", "frame": number, "plots": {} if ms is None else {"frame ms": ms}, **extra}


def zone(name, ns, **owner):
    return dict(name=name, self_ns=ns, total_ns=ns, calls=1, max_ns=ns, **owner)


class TailTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "trace.jsonl"

    def test_partial_and_old_history_not_replayed(self):
        self.path.write_bytes(line(record(1, 200)) + b'{"old":')
        tail = zone_live.Tail(self.path)
        with self.path.open("ab") as stream:
            stream.write(b'1}\n' + line(record(2, 45))[:-1])
        self.assertEqual(list(tail.poll()), [])
        with self.path.open("ab") as stream:
            stream.write(b"\n")
        events = list(tail.poll())
        self.assertEqual(len(events), 1)
        self.assertEqual(json.loads(events[0][1])["frame"], 2)

    def test_rewrite_larger_drops_old_fragment_and_restarts(self):
        self.path.write_bytes(line(record(1)))
        tail = zone_live.Tail(self.path)
        with self.path.open("ab") as stream:
            stream.write(b'{"kind":')
        self.assertEqual(list(tail.poll()), [])
        self.path.write_bytes(line(record(12, 42, build_id="different build")))
        events = list(tail.poll())
        self.assertEqual(events[0], ("reset", None))
        self.assertEqual(json.loads(events[1][1])["frame"], 12)

    def test_truncate_to_empty_drops_old_fragment(self):
        tail = zone_live.Tail(self.path)
        self.path.write_bytes(b'{"kind":')
        self.assertEqual(list(tail.poll()), [])
        self.path.write_bytes(b"")
        self.assertEqual(list(tail.poll()), [("reset", None)])
        self.path.write_bytes(line(record(1)))
        self.assertEqual(json.loads(list(tail.poll())[0][1])["frame"], 1)

    def test_oversized_unfinished_line_discards_until_newline(self):
        tail = zone_live.Tail(self.path, max_line=32)
        self.path.write_bytes(b"x" * 60)
        self.assertEqual(list(tail.poll()), [("oversized", None)])
        self.assertEqual(len(tail.pending), 0)
        with self.path.open("ab") as stream:
            stream.write(b"xxxxx\n{}\n")
        self.assertEqual(list(tail.poll()), [("line", b"{}")])

    def test_duration_validation_and_legacy_no_duration(self):
        self.assertEqual(zone_live.frame(record(1)), (1, None))
        self.assertIsNone(zone_live.frame({"kind": "summary"}))
        for bad in (True, -1, "20", float("nan"), float("inf")):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                zone_live.frame(record(5, bad))

    def test_monitor_with_live_dummy_writer(self):
        self.path.write_bytes(line(record(999, 300)))
        command = [
            sys.executable, "-B", str(Path(zone_live.__file__)), str(self.path),
            "--threshold-ms", "30", "--top", "1", "--seconds", "60",
        ]
        long = record(
            3, 55, build_id="synthetic", present_frame=44,
            cpu=[zone("CPU low", 250, thread="main", tid=2), zone("CPU high", 2_500_000, thread="main", tid=2)],
            gpu=[zone("GPU high", 3_000_000, queue="graphics")],
        )
        with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as follower:
            try:
                self.assertIn("Watching new", follower.stdout.readline())
                with self.path.open("ab") as stream:
                    stream.write(line(record(1, 12)) + line(record(2)) + b"not-json\n")
                    stream.write(line(record(0, -1)) + line(long)[:-1])
                    stream.flush()
                    stream.write(b"\n" + line(record(4, 33, cpu=[{"name": "invalid"}])))
                    stream.write(line({"kind": "cap", "reason": "bytes", "recorded_frames": 4}))
                    stream.write(line(record(5, 88)) + b'{"kind":')
                stdout, stderr = follower.communicate(timeout=60)
            finally:
                if follower.poll() is None:
                    follower.kill()
                    follower.wait()
            self.assertEqual(follower.returncode, 0, stderr)
        self.assertIn('frame=3 present=44 build_id="synthetic" duration=55.000 ms', stdout)
        self.assertIn('"CPU high" self=2.500 ms', stdout)
        self.assertIn('"GPU high" self=3.000 ms', stdout)
        for unseen in ("CPU low", "frame=999", "frame=1 ", "frame=4", "frame=5"):
            self.assertNotIn(unseen, stdout)
        self.assertIn("Trace capped by bytes; writer recorded 4 frames.", stdout)
        self.assertIn("3 frames (1 without duration), 1 long, 3 invalid records", stdout)

    def test_zero_frame_cap_exits_without_waiting_for_more_records(self):
        command = [sys.executable, "-B", str(Path(zone_live.__file__)), str(self.path)]
        with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as follower:
            try:
                self.assertIn("Watching new", follower.stdout.readline())
                self.path.write_bytes(line({"kind": "cap", "reason": "time", "recorded_frames": 0}) + line(record(1, 200)))
                stdout, stderr = follower.communicate(timeout=60)
            finally:
                if follower.poll() is None:
                    follower.kill()
                    follower.wait()
            self.assertEqual(follower.returncode, 0, stderr)
        self.assertIn("Trace capped by time; writer recorded 0 frames.", stdout)
        self.assertIn("Stopped: 0 frames", stdout)
        self.assertNotIn("Long frame:", stdout)


if __name__ == "__main__":
    unittest.main()
