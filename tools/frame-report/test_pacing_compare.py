import copy
import io
import json
import unittest

from pacing_compare import BASIS, MATCH, compare, read_trace


def frame(number, ms=None):
    return dict(kind="frame", frame=number, plots={} if ms is None else {"frame ms": ms})


def summary(count, dropped=0):
    return dict(kind="summary", frames=count, dropped_frames=dropped)


def trace(rows, start_frame=None, end_frame=None):
    return read_trace(io.BytesIO("".join(json.dumps(row) + "\n" for row in rows).encode()),
                      start_frame, end_frame)


def complete(*ms):
    return trace([frame(1), *(frame(i, value) for i, value in enumerate(ms, 2)), summary(len(ms) + 1)])


def receipt(result, run, binary, treatment="unchanged"):
    effective = dict.fromkeys(MATCH, "same")
    effective.update(output_resolution="1920x1080", render_resolution="1280x720",
                     card_budget_mib=4096, stream_budget_mib=2000,
                     frame_generation="off", cache_state="equal warm")
    return dict(trace_sha256=result["trace_sha256"], binary_sha256=binary * 64,
                run_id=run, basis=BASIS, treatment=treatment,
                frame_range=result["frame_range"], effective=effective)


class PacingTest(unittest.TestCase):
    def test_interpolated_delta_and_strict_jump_boundary(self):
        data = complete(16, 30, 20, 20)
        self.assertEqual(data["status"], "available")
        self.assertEqual(data["pacing"]["pairs"], 3)
        self.assertEqual(data["pacing"]["median_abs_delta_ms"], 10)
        self.assertAlmostEqual(data["pacing"]["p95_abs_delta_ms"], 13.6)
        self.assertEqual(data["pacing"]["jumps_gt_10_ms"], 1)
        self.assertAlmostEqual(data["pacing"]["jump_percent"], 100 / 3)
        self.assertEqual(data["frames"]["p999_ms"], 30)
        self.assertEqual(complete(20.3, 10.3, 20.31)["pacing"]["jumps_gt_10_ms"], 1)

    def test_gap_duplicate_regression_and_missing_interval_do_not_bridge(self):
        data = trace([frame(1), frame(2, 16), frame(4, 50), frame(5, 40),
                      frame(5, 1), frame(3, 99), frame(6, 12), frame(7),
                      frame(8, 48), frame(9, 40), summary(9)])
        self.assertEqual(data["status"], "incomplete")
        self.assertEqual(data["pacing"]["pairs"], 2)
        self.assertEqual(data["pacing"]["median_abs_delta_ms"], 9)
        self.assertIn("frame ID gap or non-increasing ID", data["issues"])
        self.assertIn("missing frame interval", data["issues"])

    def test_invalid_interval_not_a_pair(self):
        for invalid in [True, -3, 0, float("nan"), float("inf"), 1e100, "15"]:
            data = complete(10, invalid, 30, 40)
            self.assertEqual(data["status"], "incomplete")
            self.assertEqual(data["pacing"]["pairs"], 1)
            self.assertIn("invalid frame interval", data["issues"])

    def test_cap_drop_unsealed_and_empty_pair(self):
        prefix = [frame(1), frame(2, 18), frame(3, 30)]
        for ending in [[], [summary(3, 1)], [summary(4)],
                       [dict(kind="cap", recorded_frames=3, reason="bytes")],
                       [dict(kind="summary", frames=3)]]:
            data = trace(prefix + ending)
            self.assertEqual(data["status"], "incomplete")
            self.assertEqual(data["pacing"]["pairs"], 1)
        self.assertIsNone(trace([frame(1), frame(2, 19), summary(2)])["pacing"])
        with self.assertRaises(ValueError):
            trace(prefix + [summary(3), frame(4, 22)])
        with self.assertRaises(ValueError):
            trace(prefix + [dict(kind="cap", recorded_frames=2, reason="time")])

    def test_matched_receipts_and_same_binary_control(self):
        a, b = complete(*([160, 180, 170] * 12)), complete(*([168, 172, 170] * 12))
        ra = receipt(a, "run-a", "a", treatment="LARP_FRAME_WAITABLE_TIMER=0")
        rb = receipt(b, "run-b", "b", treatment="LARP_FRAME_WAITABLE_TIMER=1")
        result = compare(a, b, ra, rb)
        self.assertEqual(result["status"], "matched-receipts")
        self.assertEqual(result["treatments"], {
            "baseline": "LARP_FRAME_WAITABLE_TIMER=0",
            "candidate": "LARP_FRAME_WAITABLE_TIMER=1"})
        self.assertLess(result["pacing_delta"]["median_abs_delta_ms"], 0)
        rb["binary_sha256"] = ra["binary_sha256"]
        # The same binary with a different declared runtime treatment is still A/B.
        self.assertEqual(compare(a, b, ra, rb)["status"], "matched-receipts")
        rb["treatment"] = ra["treatment"]
        self.assertEqual(compare(a, b, ra, rb)["status"], "matched-control")

    def test_frame_range_excludes_loading_and_menu_intervals(self):
        rows = [
            frame(1), frame(2, 500), frame(3, 450), frame(4, 400),
            frame(5, 16), frame(6, 17), frame(7, 16),
            frame(8, 300), frame(9, 500), summary(9)]
        full = trace(rows)
        selected = trace(rows, 5, 7)
        self.assertEqual(full["frames"]["max_ms"], 500)
        self.assertEqual(selected["status"], "available")
        self.assertEqual(selected["recorded_frames"], 9)
        self.assertEqual(selected["selected_frames"], 3)
        self.assertEqual(selected["frame_range"], {"start": 5, "end": 7})
        # The first selected frame's interval crosses the left boundary.
        self.assertEqual(selected["frames"]["samples"], 2)
        self.assertEqual(selected["frames"]["max_ms"], 17)
        self.assertEqual(selected["pacing"]["pairs"], 1)
        self.assertEqual(selected["pacing"]["median_abs_delta_ms"], 1)

    def test_frame_range_must_be_present_and_contiguous(self):
        gapped = trace([frame(1), frame(2, 16), frame(4, 20),
                        frame(5, 18), summary(4)], 2, 5)
        self.assertEqual(gapped["status"], "incomplete")
        self.assertIn("frame ID gap or non-increasing ID", gapped["issues"])
        missing_start = trace([frame(1), frame(2, 16), frame(4, 20), summary(3)], 3, 4)
        self.assertIn("selected frame range starts after requested frame", missing_start["issues"])
        missing_end = trace([frame(1), frame(2, 16), frame(3, 17), summary(3)], 2, 4)
        self.assertIn("selected frame range ends before requested frame", missing_end["issues"])
        with self.assertRaises(ValueError):
            trace([frame(1), summary(1)], 4, 3)

    def test_gaps_outside_selected_window_do_not_invalidate_it(self):
        rows = [frame(1), frame(3, 16), frame(4, 17), frame(5, 16),
                frame(6, 17), frame(7, 16), frame(9, 18), summary(7)]
        data = trace(rows, 5, 7)
        self.assertEqual(data["status"], "available")
        self.assertEqual(data["selected_frames"], 3)

    def test_duplicate_and_regressive_ids_outside_selected_window_remain_incomplete(self):
        rows = [frame(1), frame(1), frame(2, 16), frame(3, 17), frame(4, 16),
                frame(5, 16), frame(6, 17), frame(7, 16), frame(9, 18),
                frame(8, 19), summary(10)]
        data = trace(rows, 5, 7)
        self.assertEqual(data["status"], "incomplete")
        self.assertIn("frame ID gap or non-increasing ID", data["issues"])

    def test_frame_range_is_bound_to_receipts_and_both_arms(self):
        rows_a = [frame(1), *(frame(i, 16 + i % 2) for i in range(2, 8)), summary(7)]
        rows_b = [frame(1), *(frame(i, 17 + i % 2) for i in range(2, 8)), summary(7)]
        a, b = trace(rows_a, 2, 7), trace(rows_b, 2, 7)
        ra, rb = receipt(a, "run-a", "a"), receipt(b, "run-b", "b")
        wrong_receipt = copy.deepcopy(rb)
        wrong_receipt["frame_range"] = {"start": 3, "end": 7}
        result = compare(a, b, ra, wrong_receipt)
        self.assertEqual(result["status"], "diagnostic-only")
        self.assertTrue(any("receipt frame range mismatch" in reason for reason in result["reasons"]))
        full_a, full_b = trace(rows_a, 1, 7), trace(rows_b, 1, 7)
        full_ra, full_rb = receipt(full_a, "full-a", "a"), receipt(full_b, "full-b", "b")
        full_rb["frame_range"] = {"start": True, "end": 7}
        result = compare(full_a, full_b, full_ra, full_rb)
        self.assertTrue(any("receipt frame range mismatch" in reason for reason in result["reasons"]))
        other_window = trace(rows_b, 2, 6)
        result = compare(a, other_window, ra, receipt(other_window, "run-c", "c"))
        self.assertIn("selected frame ranges differ", result["reasons"])

    def test_treatment_is_required_but_does_not_allow_other_config_differences(self):
        a, b = complete(*([160, 180, 170] * 12)), complete(*([168, 172, 170] * 12))
        ra, rb = receipt(a, "run-a", "a", treatment="switch=off"), receipt(
            b, "run-b", "b", treatment="switch=on")
        missing = copy.deepcopy(rb)
        del missing["treatment"]
        result = compare(a, b, ra, missing)
        self.assertEqual(result["status"], "diagnostic-only")
        self.assertTrue(any("missing treatment description" in reason for reason in result["reasons"]))
        changed = copy.deepcopy(rb)
        changed["effective"]["frame_generation"] = "on"
        result = compare(a, b, ra, changed)
        self.assertEqual(result["status"], "diagnostic-only")
        self.assertIn("effective configuration differs", result["reasons"])

    def test_equal_declared_window_cannot_hide_actual_coverage_difference(self):
        a = complete(*([160, 180, 170] * 12))
        for b in (complete(10, 30, 20), complete(*([160, 180, 170] * 60)), complete(*([1000] * 6))):
            result = compare(a, b, receipt(a, "run-a", "a"), receipt(b, "run-b", "b"))
            self.assertEqual(result["status"], "diagnostic-only")
            self.assertNotIn("pacing_delta", result)
            self.assertTrue(any("duration" in reason or "interval count" in reason for reason in result["reasons"]))
        # Modest difference is allowed; do not require equal frame counts (FPS can differ).
        b = complete(*([150, 155, 160] * 13))
        self.assertEqual(compare(a, b, receipt(a, "run-a", "a"), receipt(b, "run-b", "b"))["status"], "matched-receipts")

    def test_mismatch_unbound_reuse_and_incomplete_suppress_delta(self):
        a, b = complete(*([160, 180, 170] * 12)), complete(*([168, 172, 170] * 12))
        ra, rb = receipt(a, "run-a", "a"), receipt(b, "run-b", "b")
        for key, value in [("frame_generation", "2x"), ("upscaler", "auto"),
                           ("render_resolution", "960x540"), ("card_budget_mib", 8192),
                           ("cache_state", "cold"), ("stream_budget_mib", 3000)]:
            changed = copy.deepcopy(rb)
            changed["effective"][key] = value
            result = compare(a, b, ra, changed)
            self.assertEqual(result["status"], "diagnostic-only", key)
            self.assertNotIn("pacing_delta", result)
        for changed in [None, dict(rb, trace_sha256="0" * 64), dict(rb, run_id="run-a"),
                        dict(rb, basis="displayed")]:
            self.assertNotIn("pacing_delta", compare(a, b, ra, changed))
        self.assertNotIn("pacing_delta", compare(a, a, ra, ra))
        capped = trace([frame(1), frame(2, 22), frame(3, 30),
                        dict(kind="cap", recorded_frames=3, reason="time")])
        self.assertNotIn("pacing_delta", compare(a, capped, ra, receipt(capped, "cap", "b")))


if __name__ == "__main__":
    unittest.main()
