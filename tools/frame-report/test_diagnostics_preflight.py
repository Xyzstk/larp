import argparse
import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from diagnostics_preflight import main, preflight


class ReadOnlyPreflight(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.args = argparse.Namespace(
            wpr=None, wpa=None, presentmon=None, debugger=None,
            executable=None, pdb=None, require=[],
        )

    def put(self, name):
        p = self.root / name
        p.write_bytes(b"synthetic file, deliberately not executable")
        return p

    def test_inventory_does_not_run_tools_or_claim_a_pdb_match(self):
        wpr = self.put("wpr.exe")
        self.args.executable = self.put("larp.exe")
        pdb = self.put("larp.pdb")
        with patch("subprocess.Popen", side_effect=AssertionError("must not launch anything")):
            report = preflight(self.args, lambda n: str(wpr) if n == "wpr.exe" else None)
        self.assertEqual(report["tools"]["wpr"], str(wpr))
        self.assertIsNone(report["tools"]["presentmon"])
        self.assertEqual(report["pdb"], str(pdb))
        self.assertEqual(report["pdb_status"], "present; binary match not verified")
        self.assertFalse(report["capture_started"])
        self.assertFalse(report["build_feature_verified"])

    def test_missing_override_not_replaced_and_require_fails_closed(self):
        self.args.wpr = self.root / "missing.exe"
        self.args.require = ["wpr", "presentmon"]
        wpr = self.put("wpr.exe")
        report = preflight(self.args, lambda n: str(wpr) if n == "wpr.exe" else None)
        self.assertEqual(report["missing_required"], ["wpr", "presentmon"])

        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = main(["--wpr", str(self.args.wpr), "--require", "wpr"])
        self.assertEqual(status, 2)
        self.assertEqual(json.loads(output.getvalue())["missing_required"], ["wpr"])

    def test_empty_pdb_and_directory_are_not_artifacts(self):
        self.args.executable = self.root
        self.args.pdb = self.root / "empty.pdb"
        self.args.pdb.touch()
        report = preflight(self.args, lambda _: None)
        self.assertIsNone(report["executable"])
        self.assertIsNone(report["pdb"])

    def test_executable_without_a_file_name_is_reported_missing(self):
        # Path(".") has no name, so no .pdb name can be made from it.
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = main(["--executable", ".", "--require", "executable", "--require", "pdb"])
        report = json.loads(output.getvalue())
        self.assertEqual(status, 2)
        self.assertEqual(report["missing_required"], ["executable", "pdb"])
        self.assertEqual(report["pdb_status"], "not verified")

    def test_store_alias_of_size_zero_counts_as_a_tool(self):
        alias = self.root / "WinDbgX.exe"
        alias.touch()
        report = preflight(self.args, lambda n: str(alias) if n == alias.name else None)
        self.assertEqual(report["tools"]["debugger"], str(alias))
        self.assertIsNone(report["tools"]["wpa"])
        self.args.debugger = alias
        self.assertEqual(preflight(self.args, lambda _: None)["tools"]["debugger"], str(alias))
