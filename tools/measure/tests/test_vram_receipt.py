"""VRAM receipt coverage using the existing analyzer and sampler formats."""
from datetime import datetime, timedelta, timezone
import csv
import json
from pathlib import Path
import tempfile
import unittest

from support import make_csv, make_summary, run_analyze, write_run, validate
import sample_gpu
import sample_memory
import vram_receipt

START = datetime(2026, 1, 1, 12, 0, tzinfo=timezone.utc)
PID = 1234
LUID = "0x00000000:0x0000b2fb"
MIB = 1024 * 1024


def stamp(seconds):
    return (START + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")


def log_fixture():
    lines = [
        f"{stamp(-10)} INFO larp 0.1.0 build abc123 console series-s",
        f"{stamp(-9)} INFO card memory: budget 4096 MB (--card-budget); the lower of it and the system's holds",
        f"{stamp(-8)} INFO streamed memory: the title's pool budget lowered from 6000 MB to 2000 MB (--stream-budget), its category budgets from 5000 MB to 1800 MB",
        f"{stamp(-7)} INFO pipelines: every queued one is made, the title gets its input",
    ]
    for s in (0, 5, 10, 15, 20, 25):
        local = 3000 + s if 0 < s <= 20 else 9999
        lines += [
            f"{stamp(s)} INFO times between presents over 100 frames: median 50, 95th percentile 55, 99th 58, longest 60",
            "20 fps, 50 ms/frame (7 ms preparing), 300 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 3 indirect executions; the card about 81% busy",
            f"card memory, the system's count: the card's own in use {local} MB of a budget of 6000 MB, the PC's shared with the card in use 700 MB of 16000 MB",
        ]
    lines.append(f"{stamp(26)} INFO title exited with 0")
    return "\n".join(lines) + "\n"


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        binary = self.root / "synthetic-runtime.bin"
        binary.write_bytes(b"synthetic test binary identity; never run")
        self.binary = vram_receipt.digest(binary.read_bytes())
        self.paths = write_run(
            self.root, summary=make_summary(larp=str(binary), seconds=20.0, measure_sec=20),
            csv_text=make_csv([50.0] * 400), log_text=log_fixture(),
        )
        args = ["--scene-id", "downtown", "--measure-sec", "20"]
        for key in ("game", "save", "settings"):
            identity_file = self.root / (key + ".identity")
            identity_file.write_bytes(("synthetic " + key).encode("utf-8"))
            args.extend(["--" + key, str(identity_file)])
        code, report, _ = run_analyze(self.paths, args)
        self.assertEqual(code, 0, report)
        self.assertEqual(report["identity"]["larp_sha256"], self.binary)
        self.paths.update({n: self.root / n for n in ("gpu_jsonl", "gpu_summary", "memory_csv", "memory_summary")})
        self.gpu_rows = [{
            "timestamp_utc": stamp(i), "pid": PID, "pdh_collection_status": None,
            "pdh_array_errors": [], "engines": [{
                "luid": LUID, "engine_type": "3D", "engine_index": 0, "utilization_percent": 20.0}],
            "memory": [{"luid": LUID, "dedicated_bytes": 1000 + i if 0 <= i <= 20 else 999999,
                        "shared_bytes": 2000 + i if 0 <= i <= 20 else 888888}],
        } for i in range(-2, 23)]
        self.host_rows = [{
            "timestamp_utc": stamp(i), "pid": PID,
            "process_working_set_bytes": (100 + i if 0 <= i <= 20 else 999) * MIB,
            "process_private_bytes": (150 + i if 0 <= i <= 20 else 999) * MIB,
            "physical_available_bytes": (900 - i if 0 <= i <= 20 else 1) * MIB,
            "commit_headroom_bytes": (800 - i if 0 <= i <= 20 else 1) * MIB,
            "process_page_faults": 10 + i,
        } for i in range(-2, 23)]
        self.write_gpu()
        self.write_host()
        self.receipt_path = self.root / "run-receipt.json"
        effective = {k: "controlled" for k in vram_receipt.MATCH}
        effective.update(card_budget_mib=4096, stream_budget_mib=2000)
        self.receipt = {
            "run_id": "downtown-A1", "binary_sha256": self.binary, "treatment": "test=off",
            "effective": effective,
            "vram": {"version": 1, "source_commit": "a" * 40, "pid": PID, "adapter_luid": LUID, "scene_id": "downtown",
                     "capture_start_utc": stamp(0), "capture_end_utc": stamp(20)},
        }
        self.bind()

    def write_json(self, path, value):
        path.write_text(json.dumps(value), encoding="utf-8")

    def write_gpu(self):
        self.paths["gpu_jsonl"].write_text(
            "".join(json.dumps(row) + "\n" for row in self.gpu_rows), encoding="utf-8")
        self.write_json(self.paths["gpu_summary"], {
            "schema": "larp-gpu-telemetry@1", "pid": PID, "interval_ms": 1000,
            "started_utc": stamp(-2), "duration_sec_requested": 24, "duration_sec_actual": 24,
            "available_counters": [{"kind": "engine", "memory_kind": None},
                                   {"kind": "memory", "memory_kind": "dedicated_bytes"},
                                   {"kind": "memory", "memory_kind": "shared_bytes"}],
            "counter_errors": [],
            "metrics": sample_gpu.summarize(self.gpu_rows),
        })

    def write_host(self):
        with self.paths["memory_csv"].open("w", encoding="utf-8", newline="") as out:
            writer = csv.DictWriter(out, fieldnames=sample_memory.CSV_FIELDS)
            writer.writeheader()
            writer.writerows(self.host_rows)
        self.write_json(self.paths["memory_summary"], {
            "schema": "larp-memory-pressure@1", "pid": PID, "interval_ms": 1000,
            "started_utc": stamp(-2), "duration_sec_requested": 24,
            "metrics": sample_memory.summarize(self.host_rows),
        })

    def bind(self):
        self.receipt["vram"]["source_sha256"] = {
            n: vram_receipt.digest(self.paths[n].read_bytes()) for n in vram_receipt.SOURCE_NAMES}
        self.write_json(self.receipt_path, self.receipt)

    def verify(self):
        return vram_receipt.validate(self.receipt_path, self.paths)

    def reject(self, reason):
        with self.assertRaisesRegex(ValueError, reason):
            self.verify()

    def test_exact_window_keeps_three_measurement_bases_separate(self):
        result = self.verify()
        self.assertEqual(result["status"], "available")
        gpu = result["gpu_process_memory"]
        self.assertEqual(gpu["selected_samples"], 21)
        self.assertEqual(gpu["dedicated_bytes"], {"samples": 21, "min": 1000, "median": 1010, "max": 1020})
        self.assertEqual(gpu["shared_bytes"]["max"], 2020)
        self.assertEqual(result["dxgi_log_memory"]["selected_windows"], 4)
        self.assertEqual(result["dxgi_log_memory"]["vram_used_mb"]["max"], 3020)
        self.assertEqual(result["dxgi_log_memory"]["vram_budget_mb"]["min"], 6000)
        self.assertEqual(result["host_memory"]["process_private_bytes"]["max"], 170 * MIB)
        self.assertEqual(result["host_memory"]["commit_headroom_bytes"]["min"], 780 * MIB)
        self.assertEqual(result["card_budget_mib"], 4096)
        self.assertEqual(result["binary_sha256"], self.binary)
        self.assertEqual(result["source_commit"], "a" * 40)
        self.assertFalse(result["resource_profile"]["hard_physical_vram_limit"])
        self.assertEqual(result["resource_profile"]["card_effective_layer_ceiling_mib"], 4096)

    def test_changed_raw_source_rejected_even_if_valid_json(self):
        # Rebuild a well-formed raw capture AND matching producer summary, but
        # deliberately retain the original receipt's digests.
        self.gpu_rows[5]["memory"][0]["dedicated_bytes"] += 1
        self.write_gpu()
        self.reject("source digest mismatch")

    def test_rebound_wrong_pid_is_rejected(self):
        self.gpu_rows[5]["pid"] += 1
        self.write_gpu()
        self.bind()
        self.reject("row PID mismatch")

    def test_duplicate_adapter_entries_are_not_summed(self):
        self.gpu_rows[5]["memory"].append(dict(self.gpu_rows[5]["memory"][0]))
        self.write_gpu()
        self.bind()
        self.reject("ambiguous adapter LUID")

    def test_other_adapter_engine_is_ambiguous(self):
        self.gpu_rows[5]["engines"][0]["luid"] = "0x0:0x9999"
        self.write_gpu()
        self.bind()
        self.reject("another/unknown adapter")

    def test_missing_dedicated_value_is_not_zero(self):
        self.gpu_rows[5]["memory"][0]["dedicated_bytes"] = None
        self.write_gpu()
        self.bind()
        self.reject("missing or invalid dedicated_bytes")

    def test_sampler_scope_dxgi_is_not_game_process_pdh(self):
        # Even with matching PID, adapter, raw samples, summary stats and
        # digests, DXGI queried from the sampler itself is a different scope.
        self.assertEqual(self.verify()["status"], "available")
        summary = json.loads(self.paths["gpu_summary"].read_text())
        summary["available_counters"] = [
            {"kind": "dxgi_query_video_memory_info", "memory_kind": "dedicated_bytes"},
            {"kind": "dxgi_query_video_memory_info", "memory_kind": "shared_bytes"}]
        self.write_json(self.paths["gpu_summary"], summary)
        self.bind()
        self.reject("missing or ambiguous PDH process memory counters")

    def test_partial_gpu_window_rejected(self):
        self.gpu_rows = self.gpu_rows[:-8]
        self.write_gpu()
        self.bind()
        self.reject("insufficient samples")

    def test_internal_gpu_gap_rejected_despite_enough_samples(self):
        # 19 of 21 samples still satisfy the 90% count; a 3s gap does not.
        self.gpu_rows = [r for r in self.gpu_rows if r["timestamp_utc"] not in (stamp(8), stamp(9))]
        self.write_gpu()
        self.bind()
        self.reject("gap in scored window")

    def test_gpu_capture_must_bracket_window_even_if_sample_count_passes(self):
        self.gpu_rows = [r for r in self.gpu_rows if r["timestamp_utc"] >= stamp(1)]
        self.write_gpu()
        self.bind()
        self.reject("does not bracket")

    def test_gpu_summary_timestamp_disagrees_with_raw(self):
        summary = json.loads(self.paths["gpu_summary"].read_text())
        summary["started_utc"] = stamp(5)
        self.write_json(self.paths["gpu_summary"], summary)
        self.bind()
        self.reject("start timestamp mismatch")

    def test_gpu_summary_peak_disagrees_with_rehashed_raw(self):
        summary = json.loads(self.paths["gpu_summary"].read_text())
        summary["metrics"]["process_memory"][0]["peak_dedicated_bytes"] = 1
        self.write_json(self.paths["gpu_summary"], summary)
        self.bind()
        self.reject("summary metrics differ")

    def test_host_summary_peak_disagrees_with_rehashed_raw(self):
        summary = json.loads(self.paths["memory_summary"].read_text())
        summary["metrics"]["peak_process_private_mib"] = 1
        self.write_json(self.paths["memory_summary"], summary)
        self.bind()
        self.reject("summary metrics differ")

    def test_host_capture_wrong_pid_rejected(self):
        self.host_rows[5]["pid"] += 1
        self.write_host()
        self.bind()
        self.reject("invalid row or PID mismatch")

    def test_summary_sample_count_mismatch(self):
        summary = json.loads(self.paths["gpu_summary"].read_text())
        summary["metrics"]["samples"] += 1
        self.write_json(self.paths["gpu_summary"], summary)
        self.bind()
        self.reject("summary sample count mismatch")

    def test_host_missing_commit_headroom_is_not_zero(self):
        self.host_rows[5]["commit_headroom_bytes"] = None
        self.write_host()
        self.bind()
        self.reject("missing or invalid commit_headroom_bytes")

    def test_report_and_log_digests_are_bound(self):
        self.paths["log"].write_text(log_fixture() + "\n", encoding="utf-8")
        self.reject("log: source digest mismatch")

    def rebind_log(self, text):
        self.paths["log"].write_text(text, encoding="utf-8")
        report = json.loads(self.paths["report"].read_text())
        report["source"]["log_sha256"] = vram_receipt.digest(self.paths["log"].read_bytes())
        self.write_json(self.paths["report"], report)
        self.bind()

    def test_rebound_log_lower_system_budget_is_not_matched_cap(self):
        self.rebind_log(log_fixture().replace("budget of 6000", "budget of 4000"))
        self.reject("DXGI budget below fixed card cap")

    def test_rebound_log_missing_fixed_stream_budget(self):
        self.rebind_log(log_fixture().replace("to 2000 MB (--stream-budget)", "to 2500 MB (--stream-budget)"))
        self.reject("fixed stream budget not established")

    def test_dxgi_missing_observation_is_not_derived_from_pdh(self):
        text = log_fixture().replace("the card's own in use 3010 MB of a budget of 6000 MB", "not available")
        self.rebind_log(text)
        self.reject("missing DXGI memory observation")

    def test_dxgi_missing_window_is_rejected(self):
        text = log_fixture()
        lines = text.splitlines()
        at = next(i for i, line in enumerate(lines) if stamp(10) in line and "times between presents" in line)
        del lines[at:at+3]
        self.rebind_log("\n".join(lines)+"\n")
        self.reject("unexplained gap")

    def test_incomplete_marker_not_explained_away_by_long_frame(self):
        self.assertEqual(self.verify()["status"], "available")
        text = log_fixture().replace(
            f"{stamp(10)} INFO times between presents over 100 frames: median 50, 95th percentile 55, 99th 58, longest 60",
            f"{stamp(10)} INFO times between presents over 100 frames: incomplete").replace(
            f"{stamp(15)} INFO times between presents over 100 frames: median 50, 95th percentile 55, 99th 58, longest 60",
            f"{stamp(15)} INFO times between presents over 100 frames: median 50, 95th percentile 55, 99th 58, longest 5000")
        self.rebind_log(text)
        self.reject("incomplete or ambiguous presentation marker")

    def test_utf16_log_is_decoded_from_hash_verified_bytes(self):
        self.paths["log"].write_bytes(log_fixture().encode("utf-16"))
        report = json.loads(self.paths["report"].read_text())
        report["source"]["log_sha256"] = vram_receipt.digest(self.paths["log"].read_bytes())
        self.write_json(self.paths["report"], report)
        self.bind()
        self.assertEqual(self.verify()["dxgi_log_memory"]["vram_used_mb"]["max"], 3020)

    def test_builtin_route_requires_exact_scored_lap_boundaries(self):
        extra = (
            f"{stamp(0)} INFO bench route: downtown: lap 1: frames=100 save=abcd (warm-up, does not count)\n"
            f"{stamp(10)} INFO bench route: downtown: lap 2: frames=100 save=abcd\n"
            f"{stamp(20)} INFO bench route: downtown: lap 3: frames=100 save=abcd\n"
            f"{stamp(20)} INFO bench route: downtown: result of laps 2 to 3: frames=200 save=abcd\n"
        )
        self.rebind_log(log_fixture() + extra)
        self.assertEqual(self.verify()["dxgi_log_memory"]["route_basis"], "downtown scored laps 2-3")
        self.rebind_log(log_fixture() + extra.replace(stamp(20), stamp(23)))
        self.reject("not the scored benchmark laps")

    def test_builtin_route_generic_no_result_is_rejected(self):
        self.rebind_log(log_fixture() + f"{stamp(20)} INFO bench route: downtown: no result: arbitrary failed lap reason\n")
        self.reject("benchmark route has no result")

    def test_auto_stream_source_is_not_explicit_fixed_profile(self):
        self.rebind_log(log_fixture().replace("(--stream-budget)", "(auto for this card's memory)"))
        self.reject("fixed stream budget not established")

    def test_missing_source_commit_is_inconclusive(self):
        del self.receipt["vram"]["source_commit"]
        self.bind()
        self.reject("missing source commit")

    def test_missing_workload_identity_is_inconclusive(self):
        report = json.loads(self.paths["report"].read_text())
        report["identity"]["save_sha256"] = None
        self.write_json(self.paths["report"], report)
        self.bind()
        self.reject("missing workload identity")

    def test_unknown_budget_is_not_a_valid_effective_setting(self):
        self.receipt["effective"]["card_budget_mib"] = "auto"
        self.bind()
        self.reject("missing effective memory budgets")

    def test_output_is_new_sidecar_and_inconclusive_has_no_metrics(self):
        output = self.root / "evidence.json"
        args = ["--receipt", str(self.receipt_path), "--out", str(output)]
        for name in (*vram_receipt.SOURCE_NAMES, "log"):
            args.extend(["--" + name.replace("_", "-"), str(self.paths[name])])
        self.assertEqual(vram_receipt.main(args), 0)
        old = output.read_bytes()
        schema = json.loads(Path(vram_receipt.__file__).with_name("vram_receipt.schema.json").read_text())
        validate(json.loads(old), schema)
        self.assertEqual(vram_receipt.main(args), 2)
        self.assertEqual(output.read_bytes(), old)
        output.unlink()
        self.receipt["vram"]["adapter_luid"] = None
        self.bind()
        self.assertEqual(vram_receipt.main(args), 2)
        result = json.loads(output.read_text())
        self.assertEqual(result["status"], "inconclusive")
        self.assertNotIn("gpu_process_memory", result)
        validate(result, schema)


if __name__ == "__main__":
    unittest.main()
