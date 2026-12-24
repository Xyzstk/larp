import contextlib
import io
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import report_triage as rt

CRASHES = """unix time 1000, process 1
larp: host GPU failure: device removed: text (0x887A0006); no messages

unix time 2000, process 2
larp: host GPU failure: another text (0x887a0006)

unix time 3000, process 3
larp: unhandled exception 0x80000003 at larp-image-b99f876b74d4a77f.dll+0x10
  known cause: a cause
  what helps: some help
  rax 0x2

unix time 3000, process 3
larp: memory dump written: C:\\Users\\Someone\\crash.dmp (1 MB)
"""
PLAY = (
    "\x1b[2m2026-01-01T00:00:00Z\x1b[0m  WARN larp: slot 12 of 0xff\n"
    "2026-01-01T00:00:01Z  WARN larp: slot 13 of 0xfe\n"
    "2026-01-01T00:00:02Z  INFO larp: host: 30.0 fps, 33 ms/frame\n"
    "2026-01-01T00:00:03Z  INFO larp: host: 10.0 fps, 99 ms/frame\n"
    "2026-01-01T00:00:04Z  INFO larp: host: 20.0 fps, 50 ms/frame\n"
)


class ReportTriage(unittest.TestCase):
    def test_crashes_with_one_cause_are_one_line(self):
        got = rt.report({"a/crashes.log": rt.clean(CRASHES)})
        self.assertIn("2 x graphics card lost, 0x887A0006", got)
        self.assertIn("1 x exception 0x80000003 at title+0x10", got)
        self.assertIn("Known cause: a cause", got)
        self.assertIn("What helps: some help", got)
        self.assertNotIn("dump", got)
        self.assertLess(got.index("title+0x10"), got.index("0x887A0006"), "the newest comes first")

    def test_warnings_that_differ_in_numbers_are_counted_together(self):
        got = rt.report({"logs/play.log": rt.clean(PLAY)})
        self.assertIn("2 x WARN larp: slot # of #", got)
        self.assertIn("middle 20.0, lowest 10.0, highest 30.0 fps (3 readings)", got)

    def test_user_names_are_left_out(self):
        for path in (r"C:\Users\Someone\Larp", "C:/Users/Someone/Larp", "/home/someone/larp"):
            self.assertNotIn("omeone", rt.clean(path))

    def test_report_headings_redact_member_paths_without_losing_members(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp, "report.zip")
            with zipfile.ZipFile(archive, "w") as z:
                z.writestr("Users/First Player/logs/play.log", "host: 30.0 fps")
                z.writestr("Users/Second Player/logs/play.log", "host: 45.0 fps")
                z.writestr("bundle/home/Third Player/BUILD.txt", "test build")
                z.writestr("bundle/Users/Fourth Player/options.ini", "scale=1")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(rt.main([str(archive)]), 0)
            shown = out.getvalue()
            self.assertNotIn(" Player", shown)
            self.assertEqual(shown.count("## Users/<user>/logs/play.log"), 2)
            for detail in ("30.0 fps", "45.0 fps", "bundle/home/<user>/BUILD.txt",
                           "bundle/Users/<user>/options.ini", "test build", "scale=1"):
                self.assertIn(detail, shown)

    def test_user_names_with_spaces_are_left_out(self):
        for path in (r"C:\Users\Jane Doe\Larp", "C:/Users/Jane Doe/Larp",
                     "/home/Jane Doe/larp", "/users/Jane Doe/larp"):
            cleaned = rt.clean(path)
            self.assertIn("<user>", cleaned)
            self.assertNotIn("Jane", cleaned)
            self.assertNotIn("Doe", cleaned)

    def test_a_name_at_the_end_of_a_line_takes_no_other_line_with_it(self):
        got = rt.clean("home is /home/Jane Doe\nthe next line\nread C:\\Users\\Jane Doe: not found\nZ:\\home\\jane\\larp")
        self.assertEqual(got, "home is /home/<user>\nthe next line\nread C:\\Users\\<user>: not found\nZ:\\home\\<user>\\larp")

    def test_zip_matching_member_count_is_bounded(self):
        with tempfile.TemporaryDirectory() as tmp:
            packed = Path(tmp, "r.zip")
            with zipfile.ZipFile(packed, "w") as z:
                z.writestr("one/play.log", "1")
                z.writestr("two/play.log", "2")
            with mock.patch.object(rt, "MAX_MATCHED_MEMBERS", 1):
                with self.assertRaisesRegex(ValueError, "matching files"):
                    rt.read_members(packed)

    def test_zip_total_scan_budget_is_enforced(self):
        with tempfile.TemporaryDirectory() as tmp:
            packed = Path(tmp, "r.zip")
            with zipfile.ZipFile(packed, "w") as z:
                z.writestr("one/play.log", "123")
                z.writestr("two/play.log", "456")
            with mock.patch.object(rt, "MEMBER_MOST", 3), \
                 mock.patch.object(rt, "MAX_TOTAL_SCAN", 4):
                with self.assertRaisesRegex(ValueError, "scan budget"):
                    rt.read_members(packed)
                error = io.StringIO()
                with contextlib.redirect_stderr(error):
                    self.assertEqual(rt.main([str(packed)]), 2)
                self.assertIn("scan budget", error.getvalue())

    def test_zip_total_retained_budget_is_enforced(self):
        with tempfile.TemporaryDirectory() as tmp:
            packed = Path(tmp, "r.zip")
            with zipfile.ZipFile(packed, "w") as z:
                z.writestr("one/play.log", "123")
                z.writestr("two/play.log", "456")
            with mock.patch.object(rt, "MEMBER_MOST", 3), \
                 mock.patch.object(rt, "MAX_TOTAL_SCAN", 10), \
                 mock.patch.object(rt, "MAX_TOTAL_RETAINED", 4):
                with self.assertRaisesRegex(ValueError, "retained-text budget"):
                    rt.read_members(packed)

    def test_folder_symlinks_are_not_followed(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp, "report")
            folder.mkdir()
            outside = Path(tmp, "play.log")
            outside.write_text(PLAY, encoding="utf-8")
            try:
                (folder / "play.log").symlink_to(outside)
            except (OSError, NotImplementedError):
                self.skipTest("symlink creation is not permitted")
            self.assertEqual(rt.read_members(folder), {})

    def test_a_zip_and_its_folder_give_the_same_and_dumps_are_not_read(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp, "r")
            (folder / "logs").mkdir(parents=True)
            (folder / "logs" / "play.log").write_text(PLAY, encoding="utf-8")
            (folder / "crash-1.dmp").write_bytes(b"MDMP")
            packed = Path(tmp, "r.zip")
            with zipfile.ZipFile(packed, "w") as z:
                z.write(folder / "logs" / "play.log", "logs/play.log")
                z.writestr("crash-1.dmp", b"MDMP")
            self.assertEqual(list(rt.read_members(packed)), ["logs/play.log"])
            self.assertEqual(rt.report(rt.read_members(packed)), rt.report(rt.read_members(folder)))

    def test_what_is_no_report_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stderr(io.StringIO()):
            bad = Path(tmp, "x.zip")
            bad.write_bytes(b"no zip")
            self.assertEqual(rt.main([str(bad)]), 2)
            self.assertEqual(rt.main([tmp]), 1)


if __name__ == "__main__":
    unittest.main()
