"""Mocked PGO workflow tests: never run Cargo, LLVM or a game."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("pgo_windows", (Path(__file__).resolve().parent.parent / "pgo_windows.py"))
pgo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pgo)

SUMMARY = "Instrumentation level: IR\nTotal functions: 23\nMaximum function count: 42\n"
IDENTITY = {"compiler": {"toolchain": "test", "rustc_path": "rustc.exe", "cargo_path": "cargo"},
            "lto": "fat", "codegen_units": 1, "source": "a", "tree": "b"}


class PgoTests(unittest.TestCase):
    def setUp(self):
        # Keep the fixture beside this checkout, not in its source tree.
        self.tmp = tempfile.TemporaryDirectory(prefix="larp-pgo-tests-", dir=pgo.ROOT.parent)
        self.addCleanup(self.tmp.cleanup)
        self.session = Path(self.tmp.name).resolve()
        (self.session / "raw").mkdir()

    def test_isolated_flags_with_spaces_and_no_inherited_override(self):
        base = {"RUSTFLAGS": "-Ctarget-cpu=native", "CARGO_ENCODED_RUSTFLAGS": "bad",
                "RUSTC": "wrapper", "CARGO_PROFILE_RELEASE_LTO": "false",
                "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS": "bad", "PATH": "good",
                "LLVM_PROFILE_FILE": "old"}
        target = self.session / "target with space"
        flag = "profile-use=C:/folder with space/merged.profdata"
        env = pgo.isolated_env(base, target, "fat", 1, flag, rustc="rustc.exe")
        self.assertEqual(env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f"),
                         ["-C", "target-cpu=x86-64-v3", "-C", flag])
        self.assertEqual(env["RUSTC"], "rustc.exe")
        self.assertEqual(env["RUSTC_WRAPPER"], "")
        self.assertEqual(env["CARGO_PROFILE_RELEASE_LTO"], "fat")
        self.assertEqual(env["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"], "1")
        self.assertEqual(env["PATH"], "good")
        self.assertNotIn("RUSTFLAGS", env)
        self.assertNotIn("LLVM_PROFILE_FILE", env)
        self.assertEqual(base["RUSTFLAGS"], "-Ctarget-cpu=native")
        self.assertNotIn("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS", env)
        control = pgo.isolated_env(base, target, "fat", 1, rustc="rustc.exe")
        self.assertEqual(control["CARGO_ENCODED_RUSTFLAGS"].split("\x1f"), ["-C", "target-cpu=x86-64-v3"])
        with self.assertRaises(ValueError):
            pgo.isolated_env(base, target, "fat", 1, "profile-use=a\x1fb")

    def test_profile_summary_rejects_empty_or_unknown(self):
        self.assertEqual(pgo.profile_summary(SUMMARY),
                         {"Total functions": 23, "Maximum function count": 42})
        for bad in ["", SUMMARY.replace("23", "0"), SUMMARY.replace("42", "0"),
                    SUMMARY.replace("Maximum function count", "Wrong")]:
            with self.assertRaises(ValueError):
                pgo.profile_summary(bad)

    def test_name_and_raw_inputs(self):
        raw = self.session / "raw"
        (raw / "city-1.profraw").write_bytes(b"fixture")
        (raw / "ignored.profraw").write_bytes(b"decoy")
        inputs = pgo.capture_inputs(raw, ["city-1.profraw"])
        self.assertEqual([x["name"] for x in inputs], ["city-1.profraw"])
        self.assertEqual(inputs[0]["bytes"], 7)
        for names in [[], ["city-1.profraw", "city-1.profraw"], ["../other.profraw"],
                      ["CON.profraw"], ["dir/city.profraw"], ["city.txt"]]:
            with self.assertRaises(ValueError):
                pgo.capture_inputs(raw, names)
        (raw / "empty.profraw").touch()
        with self.assertRaises(ValueError):
            pgo.capture_inputs(raw, ["empty.profraw"])

    def test_physical_raw_aliases_rejected(self):
        raw = self.session / "raw"
        original = raw / "One.profraw"
        original.write_bytes(b"same")
        os.link(original, raw / "hardlink.profraw")
        with self.assertRaisesRegex(ValueError, "duplicate physical"):
            pgo.capture_inputs(raw, [original.name, "hardlink.profraw"])
        if (raw / "one.profraw").exists():
            with self.assertRaisesRegex(ValueError, "duplicate physical"):
                pgo.capture_inputs(raw, [original.name, "one.profraw"])
        (raw / "different.profraw").write_bytes(b"same")
        self.assertEqual(len(pgo.capture_inputs(raw, [original.name, "different.profraw"])), 2)

    def test_context_fingerprints_config_and_environment_without_values(self):
        home = self.session / "home"
        home.mkdir()
        root = self.session / "repo"
        root.mkdir()
        cfg = home / "config.toml"
        before = pgo.build_context({"PATH": "secret", "RUSTFLAGS": "ignored"}, root, home)
        self.assertNotIn("secret", json.dumps(before))
        self.assertEqual(before, pgo.build_context({"PATH": "secret", "RUSTFLAGS": "different"}, root, home))
        self.assertNotEqual(before, pgo.build_context({"PATH": "changed"}, root, home))
        cfg.write_text("[target.mock]\nlinker = 'private'\n")
        after = pgo.build_context({"PATH": "secret"}, root, home)
        self.assertNotEqual(before, after)
        self.assertNotIn("private", json.dumps(after))
        cfg.write_text("[target.mock]\nlinker = 'changed'\n")
        self.assertNotEqual(after, pgo.build_context({"PATH": "secret"}, root, home))

    def test_toolchain_queries_and_returns_hashed_absolute_cargo(self):
        root = self.session / "toolchain"
        bindir = root / "bin"
        profdir = root / "lib" / "rustlib" / pgo.TARGET / "bin"
        bindir.mkdir(parents=True)
        profdir.mkdir(parents=True)
        for file in (bindir / "cargo.exe", bindir / "rustc.exe", profdir / "llvm-profdata.exe"):
            file.write_bytes(file.name.encode())
        def fake(argv, **kwargs):
            if argv[-1] == "-vV":
                return "host: " + pgo.TARGET
            if argv[-1] == "sysroot":
                return str(root)
            if argv[0] == str(bindir / "cargo.exe"):
                return "cargo exact"
            self.assertEqual(argv[0], str(profdir / "llvm-profdata.exe"))
            return "LLVM exact"
        with patch.object(pgo, "run", side_effect=fake):
            cargo, _, spec = pgo.toolchain("stable")
        self.assertEqual(cargo, [str(bindir / "cargo.exe")])
        self.assertEqual(spec["cargo_path"], cargo[0])
        self.assertEqual(spec["cargo_sha256"], pgo.digest(Path(cargo[0])))

    def test_incompatible_profile_diagnostics_fail_use_only(self):
        log = self.session / "log"
        log.write_text("warning: profile hash mismatch\n")
        with self.assertRaisesRegex(ValueError, "incompatible"):
            pgo.validate_build_log(log, "use")
        pgo.validate_build_log(log, "baseline")
        log.write_text("warning: profile has missing function counts\n")
        pgo.validate_build_log(log, "use")

    def test_ledger_hash_and_profile_identity(self):
        out = self.session / "merged.profdata"
        out.write_bytes(b"mock indexed profile")
        receipt = {"spec": IDENTITY, "profile_sha256": pgo.digest(out),
                   "summary": pgo.profile_summary(SUMMARY)}
        pgo.write_json(self.session / "profile.json", receipt)
        with patch.object(pgo, "run", return_value=SUMMARY) as run:
            self.assertEqual(pgo.verify_profile(self.session, IDENTITY, Path("llvm-profdata")),
                             (out, receipt["profile_sha256"]))
            run.assert_called_once()
            with self.assertRaisesRegex(ValueError, "differ"):
                pgo.verify_profile(self.session, dict(IDENTITY, source="other"), Path("llvm-profdata"))
            out.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "changed"):
                pgo.verify_profile(self.session, IDENTITY, Path("llvm-profdata"))

    def test_profile_mutation_during_reader_fails(self):
        out = self.session / "merged.profdata"
        out.write_bytes(b"mock")
        pgo.write_json(self.session / "profile.json", {"spec": IDENTITY,
            "profile_sha256": pgo.digest(out), "summary": pgo.profile_summary(SUMMARY)})
        def mutate(*a, **k):
            out.write_bytes(b"modified")
            return SUMMARY
        with patch.object(pgo, "run", side_effect=mutate):
            with self.assertRaisesRegex(ValueError, "no longer match"):
                pgo.verify_profile(self.session, IDENTITY, Path("llvm-profdata"))

    def test_input_recheck_before_artifact_publication(self):
        target = self.session / "target-use" / pgo.TARGET / "release"
        def fake_build(argv, env, log, mode):
            target.mkdir(parents=True)
            (target / "larp.exe").write_bytes(b"synthetic executable")
            log.write_text("mock successful build")

        with patch.object(pgo, "identity", return_value=(["cargo"], None, IDENTITY)), \
             patch.object(pgo, "run_build", side_effect=fake_build) as run:
            def reject():
                raise ValueError("profile drift")
            with self.assertRaisesRegex(ValueError, "profile drift"):
                pgo.build_binary(["cargo"], IDENTITY, self.session, "use", "profile-use=a", reject)
            self.assertFalse((self.session / "use").exists())
            run.assert_called_once()
        import shutil
        shutil.rmtree(self.session / "target-use")
        (self.session / "use-build.log").unlink()
        with patch.object(pgo, "identity", return_value=(["cargo"], None, IDENTITY)), \
             patch.object(pgo, "run_build", side_effect=fake_build) as run:
            out = pgo.build_binary(["cargo"], IDENTITY, self.session, "use", "profile-use=a")
            self.assertEqual(out.read_bytes(), b"synthetic executable")
            self.assertEqual(run.call_args.args[0],
                             ["cargo", "build", "--release", "--locked", "--offline",
                              "-p", "larp", "--target", pgo.TARGET])
            with self.assertRaisesRegex(ValueError, "already exists"):
                pgo.build_binary(["cargo"], IDENTITY, self.session, "use", "profile-use=a")
            run.assert_called_once()

    def test_training_identity_rejects_changed_compiler_source_and_flags(self):
        pgo.expect_identity(IDENTITY, dict(IDENTITY))
        for change in [{"source": "other"}, {"lto": "thin"}, {"codegen_units": 8},
                       {"compiler": {"toolchain": "new"}}]:
            with self.assertRaises(ValueError):
                pgo.expect_identity(IDENTITY, dict(IDENTITY, **change))
        with self.assertRaises(ValueError):
            pgo.session_path(pgo.ROOT / "nested" / ".." / "output")

    def test_merge_records_selected_workloads_and_not_decoys(self):
        raw = self.session / "raw"
        (raw / "city.profraw").write_bytes(b"mock raw")
        (raw / "decoy.profraw").write_bytes(b"decoy")
        ledger = self.session / "ledger.json"
        ledger.write_text(json.dumps([{"file": "city.profraw", "scene": "city", "settings": "same cap"}]))
        def fake(argv, **kwargs):
            if argv[1] == "merge":
                self.assertEqual(argv[-1], str(raw / "city.profraw"))
                self.assertNotIn(str(raw / "decoy.profraw"), argv)
                Path(argv[3]).write_bytes(b"mock indexed")
                return ""
            return SUMMARY
        with patch.object(pgo, "open_session", return_value=(self.session, [], Path("llvm"), IDENTITY)), \
             patch.object(pgo, "run", side_effect=fake):
            pgo.merge(argparse.Namespace(session=str(self.session), workloads=ledger))
        receipt = pgo.read_json(self.session / "profile.json")
        self.assertEqual(receipt["profile_sha256"], pgo.digest(self.session / "merged.profdata"))
        self.assertEqual(receipt["raw_inputs"][0]["name"], "city.profraw")
        self.assertEqual(receipt["workloads"][0]["scene"], "city")


if __name__ == "__main__":
    unittest.main()
