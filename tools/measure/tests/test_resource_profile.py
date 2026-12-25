"""Offline resource-profile smoke and negative controls; no child or OS calls."""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest

import support  # Adds the measurement tool directory for focused discovery.
import resource_profile as rp

REQUEST_HASH = "a" * 64
REPORT_HASH = "b" * 64


def request(platform="windows", preset="vram-4g", overrides=None):
    return {"schema": rp.REQUEST_SCHEMA, "run_id": "town-A1", "platform": platform,
            "preset": preset, "overrides": overrides or {}}


def report(req):
    return {
        "schema": rp.REPORT_SCHEMA, "run_id": req["run_id"], "platform": req["platform"],
        "request_sha256": REQUEST_HASH, "binary_sha256": "c" * 64, "source_commit": "d" * 40,
        "hardware": {"logical_cpus": 16, "physical_ram_bytes": 48 * 1024**3,
                     "gpu_local_total_bytes": 12 * 1024**3},
        "observations": {("process_working_set_peak_bytes" if req["platform"] == "windows"
                          else "process_rss_peak_bytes"): 6 * 1024**3,
                         "dxgi_local_usage_max_bytes": 3 * 1024**3,
                         "dxgi_local_budget_min_bytes": 9 * 1024**3},
        "readbacks": {},
    }


def readback(req, rep, field, value, status="readback"):
    mechanism = (rp.COMMON_MECHANISMS | rp.PLATFORM_MECHANISMS[req["platform"]])[field][0]
    rep["readbacks"][field] = {"mechanism": mechanism, "status": status, "value": value}


def vram_sidecar(req, rep):
    # Synthetic data-only fixture matching the #1294 available receipt shape;
    # do not import the separate, unmerged raw-capture validator.
    values = rp.normalize_request(req)
    card, stream = values["card_budget_mib"], values["stream_budget_mib"]
    return {
        "schema": rp.VRAM_SCHEMA, "status": "available",
        "run_id": req["run_id"], "binary_sha256": rep["binary_sha256"],
        "source_commit": rep["source_commit"], "effective_sha256": "e" * 64,
        "card_budget_mib": card, "stream_budget_mib": stream,
        "resource_profile": {
            "profile": "fixed explicit LARP budgets",
            "card_requested_mib": card, "card_effective_layer_ceiling_mib": card,
            "stream_requested_mib": stream, "stream_effective_pool_ceiling_mib": stream,
            "hard_physical_vram_limit": False,
        },
        "source_sha256": {name: "f" * 64 for name in rp.VRAM_SOURCE_NAMES},
        "gpu_process_memory": {"basis": "Windows PDH per-process adapter memory"},
        "host_memory": {"basis": "Windows process/system memory sampler"},
        "dxgi_log_memory": {"basis": "LARP log DXGI local/nonlocal CurrentUsage and Budget (MiB)"},
    }


def fixed_vram_report(req):
    rep = report(req)
    values = rp.normalize_request(req)
    for field in ("card_budget_mib", "stream_budget_mib"):
        readback(req, rep, field, values[field])
    return rep


class ProfileTests(unittest.TestCase):
    def build(self, req, rep=None):
        return rp.build_receipt(req, REQUEST_HASH, rep, REPORT_HASH if rep is not None else None)

    def test_preset_and_explicit_disable_never_apply_limits(self):
        req = request(overrides={"stream_budget_mib": None, "preload_workers": 4})
        result = self.build(req)
        self.assertEqual(result["status"], "plan_only")
        self.assertEqual(result["limits"]["card_budget_mib"]["requested"], 4096)
        self.assertIsNone(result["limits"]["stream_budget_mib"]["requested"])
        self.assertIsNone(result["limits"]["card_budget_mib"]["reported_effective"])
        self.assertEqual(result["limits"]["preload_workers"]["requested"], 4)
        self.assertFalse(result["measurement_comparable"])
        self.assertFalse(result["enforcement_verified"])

    def test_unrestricted_is_requested_not_proven(self):
        req = request(preset="unrestricted")
        result = self.build(req)
        self.assertEqual(result["requested_profile"], "unrestricted_requested")
        self.assertTrue(all(l["requested"] is None for l in result["limits"].values()))
        self.assertFalse(result["enforcement_verified"])
        rep = report(req)
        readback(req, rep, "cpu_quota", {"rate_per_10000": 5000})
        result = self.build(req, rep)
        self.assertEqual(result["limits"]["cpu_quota"]["readback_status"], "not_requested_readback")
        self.assertEqual(result["limits"]["cpu_quota"]["reported_effective"], {"rate_per_10000": 5000})
        self.assertFalse(result["measurement_comparable"])

    def test_unrestricted_with_extra_constraint_rejected(self):
        with self.assertRaisesRegex(ValueError, "unrestricted"):
            self.build(request(preset="unrestricted", overrides={"preload_workers": 2}))

    def test_windows_job_rate_and_commit_not_residency(self):
        req = request(preset="explicit", overrides={"cpu_quota": {"rate_per_10000": 2500},
                                                    "ram_limit_mib": 8192})
        rep = report(req)
        readback(req, rep, "cpu_quota", {"rate_per_10000": 2500})
        readback(req, rep, "ram_limit_mib", 8192)
        rep["observations"]["process_private_commit_peak_bytes"] = 7 * 1024**3
        result = self.build(req, rep)
        self.assertEqual(result["status"], "reported_unverified")
        self.assertEqual(result["limits"]["ram_limit_mib"]["reported_effective"], 8192)
        self.assertIn("committed virtual memory", result["limits"]["ram_limit_mib"]["scope"])
        self.assertNotEqual(result["limits"]["ram_limit_mib"]["reported_effective"], 6 * 1024)
        self.assertEqual(result["observations_reported"]["process_private_commit_peak_bytes"], 7 * 1024**3)
        self.assertFalse(result["limits"]["cpu_quota"]["enforcement_verified"])

    def test_linux_quota_us_and_cgroup_memory_scope(self):
        req = request("linux", "explicit", {"cpu_quota": {"quota_us": 200000, "period_us": 100000},
                                            "ram_limit_mib": 8192})
        rep = report(req)
        readback(req, rep, "cpu_quota", {"quota_us": 200000, "period_us": 100000})
        readback(req, rep, "ram_limit_mib", 8192)
        rep["observations"]["cgroup_memory_peak_bytes"] = 7 * 1024**3
        result = self.build(req, rep)
        self.assertEqual(result["limits"]["cpu_quota"]["mechanism"], "linux_cgroup_cpu_max")
        self.assertIn("file cache", result["limits"]["ram_limit_mib"]["scope"])
        self.assertFalse(result["hard_physical_vram_limit"])

    def test_windows_percent_not_linux_quota(self):
        with self.assertRaisesRegex(ValueError, "cpu_quota"):
            self.build(request("linux", "explicit", {"cpu_quota": {"rate_per_10000": 2500}}))

    def test_linux_quota_not_windows_percent(self):
        with self.assertRaisesRegex(ValueError, "cpu_quota"):
            self.build(request("windows", "explicit", {"cpu_quota": {"quota_us": 1000, "period_us": 1000}}))

    def test_invalid_quota_and_worker_ranges_rejected(self):
        for overrides in ({"cpu_quota": {"rate_per_10000": 0}}, {"cpu_quota": {"rate_per_10000": 10001}},
                          {"subrender_workers": 4}, {"preload_workers": 33}, {"preload_workers": True},
                          {"ram_limit_mib": 0}, {"card_budget_mib": "4096"}):
            with self.subTest(overrides=overrides), self.assertRaises(ValueError):
                self.build(request(overrides=overrides))
        for quota in ({"quota_us": 999, "period_us": 10000}, {"quota_us": 10000, "period_us": 1000001}):
            with self.subTest(quota=quota), self.assertRaises(ValueError):
                self.build(request("linux", "explicit", {"cpu_quota": quota}))

    def test_vram_request_and_readback_match_runtime_budget_parser(self):
        # apps/larp/src/main.rs accepts 1..=1_048_576 MB. RAM metadata is
        # deliberately separate because it is not passed to that parser.
        cap = 1_048_576
        for field in ("card_budget_mib", "stream_budget_mib"):
            req = request(preset="explicit", overrides={field: cap, "ram_limit_mib": cap + 1})
            self.assertEqual(self.build(req)["limits"][field]["requested"], cap)
            for value in (0, cap + 1):
                with self.subTest(field=field, value=value), self.assertRaisesRegex(ValueError, field):
                    self.build(request(preset="explicit", overrides={field: value}))
            rep = report(req)
            readback(req, rep, field, cap + 1)
            with self.subTest(readback=field), self.assertRaisesRegex(ValueError, field):
                self.build(req, rep)
        self.assertEqual(self.build(req)["limits"]["ram_limit_mib"]["requested"], cap + 1)

    def test_worker_count_not_cpu_quota(self):
        req = request(preset="explicit", overrides={"preload_workers": 8, "subrender_workers": 5})
        result = self.build(req)
        self.assertIn("not CPU quota", result["limits"]["preload_workers"]["scope"])
        self.assertIn("not CPU quota", result["limits"]["subrender_workers"]["scope"])
        self.assertIsNone(result["limits"]["cpu_quota"]["requested"])

    def test_vram_observed_different_from_layer_ceiling(self):
        req = request()
        rep = report(req)
        readback(req, rep, "card_budget_mib", 4096)
        readback(req, rep, "stream_budget_mib", 2000)
        result = self.build(req, rep)
        self.assertEqual(result["status"], "reported_unverified")
        self.assertEqual(result["limits"]["card_budget_mib"]["reported_effective"], 4096)
        self.assertEqual(result["hardware_reported"]["gpu_local_total_bytes"], 12 * 1024**3)
        self.assertEqual(result["observations_reported"]["dxgi_local_budget_min_bytes"], 9 * 1024**3)
        self.assertFalse(result["hard_physical_vram_limit"])

    def test_mismatch_and_unsupported_are_not_comparable(self):
        req = request()
        rep = report(req)
        readback(req, rep, "card_budget_mib", 5120)
        readback(req, rep, "stream_budget_mib", None, "unsupported")
        result = self.build(req, rep)
        self.assertEqual(result["status"], "unresolved")
        self.assertEqual(result["unresolved_requested_limits"], ["card_budget_mib", "stream_budget_mib"])
        self.assertEqual(result["limits"]["card_budget_mib"]["readback_status"], "reported_mismatch")
        self.assertEqual(result["limits"]["stream_budget_mib"]["readback_status"], "unsupported")
        self.assertFalse(result["measurement_comparable"])

    def test_missing_readback_does_not_promote_requested_value(self):
        req = request()
        result = self.build(req, report(req))
        self.assertEqual(result["status"], "unresolved")
        self.assertIsNone(result["limits"]["card_budget_mib"]["reported_effective"])

    def test_unsupported_with_value_rejected(self):
        req = request()
        rep = report(req)
        readback(req, rep, "card_budget_mib", 4096, "unsupported")
        with self.assertRaisesRegex(ValueError, "invent"):
            self.build(req, rep)

    def test_mismatched_mechanism_and_cross_platform_observation_rejected(self):
        req = request(preset="explicit", overrides={"ram_limit_mib": 8192})
        rep = report(req)
        readback(req, rep, "ram_limit_mib", 8192)
        rep["readbacks"]["ram_limit_mib"]["mechanism"] = "working_set_trim"
        with self.assertRaisesRegex(ValueError, "mechanism mismatch"):
            self.build(req, rep)
        rep = report(req)
        rep["observations"]["cgroup_memory_peak_bytes"] = 123
        with self.assertRaisesRegex(ValueError, "observations"):
            self.build(req, rep)

    def test_wrong_report_identity_and_invalid_build_binding(self):
        req = request()
        original = report(req)
        for key, value in (("run_id", "town-B1"), ("platform", "linux"), ("request_sha256", "0"*64),
                           ("binary_sha256", "wrong"), ("source_commit", None)):
            rep = deepcopy(original)
            rep[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.build(req, rep)

    def test_unknown_fields_and_bad_numeric_observations_rejected(self):
        req = request()
        req["overrides"]["global_pressure"] = 1
        with self.assertRaisesRegex(ValueError, "unknown"):
            self.build(req)
        req = request()
        for value in (True, -1, 1.5, 2**64):
            rep = report(req)
            rep["observations"]["dxgi_local_usage_max_bytes"] = value
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.build(req, rep)

    def test_optional_vram_link_is_identity_only_and_does_not_change_profile(self):
        req = request()
        rep = fixed_vram_report(req)
        profile = self.build(req, rep)
        before = deepcopy(profile)
        linked = rp.link_vram_receipt(profile, vram_sidecar(req, rep), "1" * 64)
        self.assertEqual(linked, {"schema": rp.VRAM_SCHEMA, "sha256": "1" * 64,
                                  "status": "linked_identity_only"})
        self.assertEqual(profile, before)
        self.assertFalse(profile["enforcement_verified"])
        self.assertFalse(profile["measurement_comparable"])
        self.assertFalse(profile["hard_physical_vram_limit"])

    def test_vram_link_rejects_individually_valid_identity_mismatches(self):
        req = request()
        rep = fixed_vram_report(req)
        vram = vram_sidecar(req, rep)
        for field in ("run_id", "binary_sha256", "source_commit"):
            wrong_req, wrong_rep = deepcopy(req), deepcopy(rep)
            if field == "run_id":
                wrong_req[field] = wrong_rep[field] = "town-B2"
            else:
                wrong_rep[field] = "9" * (64 if field == "binary_sha256" else 40)
            profile = self.build(wrong_req, wrong_rep)
            self.assertEqual(profile["status"], "reported_unverified")
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                rp.link_vram_receipt(profile, vram, "1" * 64)

    def test_vram_link_rejects_individually_valid_fixed_budget_mismatches(self):
        req = request()
        rep = fixed_vram_report(req)
        vram = vram_sidecar(req, rep)
        for field, value in (("card_budget_mib", 4097), ("stream_budget_mib", 2001)):
            wrong = request(overrides={field: value})
            profile = self.build(wrong, fixed_vram_report(wrong))
            self.assertEqual(profile["status"], "reported_unverified")
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                rp.link_vram_receipt(profile, vram, "1" * 64)

    def test_vram_link_preserves_unresolved_non_gpu_limits(self):
        req = request(overrides={"ram_limit_mib": 8192})
        rep = fixed_vram_report(req)
        profile = self.build(req, rep)
        self.assertEqual(profile["status"], "unresolved")
        linked = rp.link_vram_receipt(profile, vram_sidecar(req, rep), "1" * 64)
        self.assertEqual(linked["status"], "linked_identity_only")
        self.assertEqual(profile["unresolved_requested_limits"], ["ram_limit_mib"])
        self.assertFalse(profile["enforcement_verified"])
        self.assertFalse(profile["measurement_comparable"])

    def test_vram_link_requires_windows_reported_run_and_gpu_readback(self):
        req = request()
        vram = vram_sidecar(req, fixed_vram_report(req))
        with self.assertRaisesRegex(ValueError, "not a reported run"):
            rp.link_vram_receipt(self.build(req), vram, "1" * 64)
        linux = request("linux")
        with self.assertRaisesRegex(ValueError, "Windows"):
            rp.link_vram_receipt(self.build(linux, fixed_vram_report(linux)), vram, "1" * 64)
        missing = fixed_vram_report(req)
        del missing["readbacks"]["card_budget_mib"]
        with self.assertRaisesRegex(ValueError, "card_budget_mib"):
            rp.link_vram_receipt(self.build(req, missing), vram, "1" * 64)

    def test_vram_link_rejects_incomplete_schema_source_and_inconsistent_caps(self):
        req = request()
        rep = fixed_vram_report(req)
        profile = self.build(req, rep)
        original = vram_sidecar(req, rep)
        for key, value in (("schema", "unexpected"), ("status", "inconclusive"),
                           ("source_sha256", {}), ("effective_sha256", "bad"),
                           ("gpu_process_memory", None), ("card_budget_mib", True)):
            vram = deepcopy(original)
            vram[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                rp.link_vram_receipt(profile, vram, "1" * 64)
        for key, value in (("card_requested_mib", 4097), ("stream_effective_pool_ceiling_mib", 2001),
                           ("hard_physical_vram_limit", True)):
            vram = deepcopy(original)
            vram["resource_profile"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                rp.link_vram_receipt(profile, vram, "1" * 64)

    def test_cli_vram_link_hashes_exact_bytes_and_rejects_mismatch(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            req, rep, vram, out = (path / n for n in ("request.json", "reported.json", "vram.json", "output.json"))
            source = request()
            req.write_text(json.dumps(source), encoding="utf-8")
            metadata = fixed_vram_report(source)
            metadata["request_sha256"] = hashlib.sha256(req.read_bytes()).hexdigest()
            rep.write_text(json.dumps(metadata), encoding="utf-8")
            available = vram_sidecar(source, metadata)
            vram.write_bytes((json.dumps(available) + "\n").encode())
            args = ["--request", str(req), "--reported", str(rep), "--out", str(out)]
            self.assertEqual(rp.main(args), 0)
            standalone = json.loads(out.read_bytes())
            self.assertNotIn("linked_vram_receipt", standalone)
            out.unlink()
            self.assertEqual(rp.main(args + ["--vram-receipt", str(vram)]), 0)
            linked = json.loads(out.read_bytes())
            self.assertEqual(linked.pop("linked_vram_receipt"),
                             {"schema": rp.VRAM_SCHEMA, "sha256": hashlib.sha256(vram.read_bytes()).hexdigest(),
                              "status": "linked_identity_only"})
            self.assertEqual(linked, standalone)
            out.unlink()
            available["source_commit"] = "9" * 40
            vram.write_text(json.dumps(available), encoding="utf-8")
            self.assertEqual(rp.main(args + ["--vram-receipt", str(vram)]), 2)
            self.assertFalse(out.exists())

    def test_cli_binds_exact_files_never_overwrites(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            req, rep, out = (path / n for n in ("request.json", "reported.json", "output.json"))
            source = request()
            req.write_text(json.dumps(source), encoding="utf-8")
            metadata = report(source)
            metadata["request_sha256"] = hashlib.sha256(req.read_bytes()).hexdigest()
            readback(source, metadata, "card_budget_mib", 4096)
            readback(source, metadata, "stream_budget_mib", 2000)
            rep.write_text(json.dumps(metadata), encoding="utf-8")
            args = ["--request", str(req), "--reported", str(rep), "--out", str(out)]
            self.assertEqual(rp.main(args), 0)
            before = out.read_bytes()
            receipt = json.loads(before)
            self.assertEqual(receipt["source_sha256"]["request"], hashlib.sha256(req.read_bytes()).hexdigest())
            self.assertEqual(receipt["source_sha256"]["reported"], hashlib.sha256(rep.read_bytes()).hexdigest())
            self.assertEqual(rp.main(args), 2)
            self.assertEqual(out.read_bytes(), before)
            out.unlink()
            req.write_text(json.dumps(source) + "\n", encoding="utf-8")
            self.assertEqual(rp.main(args), 2)
            self.assertFalse(out.exists())

    def test_cli_rejects_duplicate_and_oversize_metadata(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            req, out = path / "request.json", path / "output.json"
            args = ["--request", str(req), "--out", str(out)]
            req.write_text('{"schema":"a","schema":"b"}', encoding="utf-8")
            self.assertEqual(rp.main(args), 2)
            req.write_bytes(b" " * (rp.MAX_META + 1))
            self.assertEqual(rp.main(args), 2)
            self.assertFalse(out.exists())

    def test_cli_unresolved_returns_diagnostic_receipt(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            req, rep, out = (path / n for n in ("request.json", "reported.json", "output.json"))
            source = request()
            req.write_text(json.dumps(source), encoding="utf-8")
            metadata = report(source)
            metadata["request_sha256"] = hashlib.sha256(req.read_bytes()).hexdigest()
            rep.write_text(json.dumps(metadata), encoding="utf-8")
            self.assertEqual(rp.main(["--request", str(req), "--reported", str(rep), "--out", str(out)]), 2)
            self.assertEqual(json.loads(out.read_bytes())["status"], "unresolved")


if __name__ == "__main__":
    unittest.main()
