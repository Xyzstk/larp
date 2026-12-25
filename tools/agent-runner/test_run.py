"""Test command construction with synthetic paths and a mocked process."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import run


def link_directory(link, target, kind):
    """Make `link` a directory link to `target`: a junction (Windows; needs no
    privilege) or a symbolic link (may need one on Windows)."""
    if kind == "junction":
        subprocess.run(
            ["cmd", "/c", "mklink", "/J", str(link), str(target)],
            check=True, capture_output=True,
        )
    else:
        link.symlink_to(target, target_is_directory=True)


class RunnerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.binary = self.root / "runtime" / "layer.exe"
        self.binary.parent.mkdir()
        self.title = self.root / "input with spaces.exe"
        self.binary.touch()
        self.title.touch()

    def options(self, action):
        return argparse.Namespace(
            action=action, binary=self.binary, title=self.title,
            runner=["example-runner"], state=self.root / "state",
            capture_dir=self.root / "captures", shader_replace=None, console="series-s",
        )

    @patch.object(run, "require_windows")
    @patch.object(run, "command")
    def test_build_passes_the_profile_and_only_diag_adds_diagnostics(self, command, _require_windows):
        for profile, features in (
            ("release", []), ("diag", ["--features", "diagnostics"]), ("local-fast", []),
        ):
            with self.subTest(profile=profile):
                options = run.parser().parse_args(["build", "--profile", profile])
                options.handler(options)
                self.assertEqual(command.call_args.args[0], [
                    "cargo", "build", "--locked", "-p", "larp", "--profile", profile, *features,
                ])

    @patch.object(run, "command")
    def test_smoke_inspects_without_executing_title(self, command):
        with patch.dict(os.environ, {"LARP_D3D12_DRED": "1", "RUNNER_TEST": "kept"}):
            run.runtime(self.options("smoke"))
        commands = [call.args[0] for call in command.call_args_list]
        self.assertEqual(commands[0][-1], "--help")
        for call in command.call_args_list:
            self.assertEqual(call.kwargs["cwd"], self.binary.parent.resolve())
            self.assertNotIn("LARP_D3D12_DRED", call.kwargs["env"])
            self.assertEqual(call.kwargs["env"]["RUNNER_TEST"], "kept")
        self.assertEqual(commands[1][-3:], [
            "inspect", run.windows_path(self.title.resolve(), ["example-runner"]), "--imports",
        ])

    @patch.object(run, "command")
    def test_launch_uses_explicit_paths_and_exits_on_existing_capture_dir(self, command):
        options = self.options("run")
        with patch.dict(os.environ, {"LARP_DATA_DIR": "from-environment"}):
            run.runtime(options)
        args = command.call_args.args[0]
        self.assertEqual(args[-3:], ["--console", "series-s", "--execute"])
        self.assertEqual(command.call_args.kwargs["cwd"], self.binary.parent.resolve())
        env = command.call_args.kwargs["env"]
        self.assertEqual(env["LARP_DATA_DIR"], run.windows_path(
            options.state.resolve() / "data", options.runner,
        ))
        self.assertTrue(options.capture_dir.is_dir())

        command.reset_mock()
        with self.assertRaises(FileExistsError):
            run.runtime(options)
        command.assert_not_called()

    @patch.object(run, "command")
    def test_smoke_rejects_directory_as_title(self, command):
        options = self.options("smoke")
        options.title = self.root
        with self.assertRaisesRegex(ValueError, "title must be an executable file"):
            run.runtime(options)
        command.assert_not_called()

    @patch.object(run, "command")
    def test_run_rejects_using_launcher_directory_as_state(self, command):
        options = self.options("run")
        options.state = self.binary.parent
        with self.assertRaisesRegex(ValueError, "separate from the launcher directory"):
            run.runtime(options)
        command.assert_not_called()

        options = self.options("run")
        options.state = self.binary.parent / "state"
        with self.assertRaisesRegex(ValueError, "separate from the launcher directory"):
            run.runtime(options)
        command.assert_not_called()

        for name in ("cache", "data"):
            with self.subTest(state_child=name):
                options = self.options("run")
                options.state /= name
                options.capture_dir /= name
                options.binary = options.state / name / "layer.exe"
                options.binary.parent.mkdir(parents=True)
                options.binary.touch()
                with self.assertRaisesRegex(ValueError, "separate from the launcher directory"):
                    run.runtime(options)
                command.assert_not_called()
                self.assertFalse(options.capture_dir.exists())

    @patch.object(run, "command")
    def test_run_rejects_overlapping_or_misplaced_resolved_outputs(self, command):
        cases = (
            ("cache", self.binary.parent / "data", "beneath --state"),
            ("cache", self.root / "other-output", "beneath --state"),
            ("cache", "", "beneath --state"),
            ("shared", "shared", "must not overlap"),
            ("shared", "shared/data", "must not overlap"),
            ("shared/cache", "shared", "must not overlap"),
        )
        real_resolve = run.external_path
        for index, (cache, data, message) in enumerate(cases):
            options = self.options("run")
            state = options.state = options.state / str(index)
            options.capture_dir = options.capture_dir / str(index)
            cache, data = state / cache, state / data
            command.reset_mock()
            with self.subTest(cache=cache, data=data):
                # Model resolved aliases without requiring Windows Developer
                # Mode or writing anything into a real launcher directory.
                aliases = {state / "cache": cache, state / "data": data}
                with patch.object(run, "external_path", side_effect=lambda path:
                                  real_resolve(aliases.get(path, path))):
                    with self.assertRaisesRegex(ValueError, message):
                        run.runtime(options)
                command.assert_not_called()
                self.assertFalse(state.exists())
                self.assertFalse(options.capture_dir.exists())

    @patch.object(run, "command")
    def test_run_rejects_real_directory_links_out_of_state(self, command):
        # Real links, so the check sees what the file system resolves, not the
        # path as written. A junction needs no privilege, so it always runs on
        # Windows; a symbolic link there is skipped if it cannot be made.
        kinds = ("junction", "symlink") if sys.platform == "win32" else ("symlink",)
        cases = (
            ("data", self.binary.parent / "sub"),  # into the launcher directory
            ("cache", self.root / "elsewhere"),  # out of --state
        )
        for kind in kinds:
            for index, (name, target) in enumerate(cases):
                with self.subTest(kind=kind, link=name, target=target):
                    options = self.options("run")
                    state = options.state = options.state / f"{kind}-{index}"
                    options.capture_dir = options.capture_dir / f"{kind}-{index}"
                    target.mkdir(exist_ok=True)
                    state.mkdir(parents=True)
                    try:
                        link_directory(state / name, target, kind)
                    except OSError as error:
                        if kind == "junction":
                            raise
                        self.skipTest(f"cannot make a symbolic link here: {error}")
                    command.reset_mock()
                    with self.assertRaisesRegex(ValueError, "beneath --state"):
                        run.runtime(options)
                    command.assert_not_called()
                    self.assertFalse(options.capture_dir.exists())
                    self.assertEqual(list(target.iterdir()), [])

    def test_child_observes_launcher_directory_and_external_state(self):
        state = self.root / "state"
        capture = self.root / "captures"
        program = (
            "import json, os; from pathlib import Path; "
            "print(Path.cwd()); print(json.dumps({k: v for k, v in os.environ.items() "
            "if k.upper().startswith('LARP_') or k == 'RUNNER_TEST'}))"
        )
        inherited = {
            **os.environ,
            "LARP_D3D12_DRED": "1",
            "LARP_PRELOAD_THREADS": "max",
            "LARP_TEXTURE_AT_CACHE": "1",
            "LARP_KEEP_WORLD_LOAD": "1",
            "LARP_SHADER_REPLACE": "stale-path",
            "LARP_PIPELINE_CACHE_DIR": "stale-pipeline-cache",
            "larp_frame_rate": "30",
            "LARP_SAFE_MODE": "1",
            "RUNNER_TEST": "kept",
        }
        result = subprocess.run(
            [sys.executable, "-B", str(Path(run.__file__).resolve()), "run",
             "--binary", str(self.binary), "--title", str(self.title), "--state", str(state),
             "--capture-dir", str(capture), "--runner", sys.executable,
             "--runner=-c", f"--runner={program}"],
            capture_output=True, text=True, env=inherited,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        cwd, env = result.stdout.splitlines()
        self.assertEqual(cwd, str(self.binary.parent.resolve()))
        self.assertEqual(json.loads(env), {
            "LARP_CACHE_DIR": run.windows_path(state.resolve() / "cache", [sys.executable]),
            "LARP_DATA_DIR": run.windows_path(state.resolve() / "data", [sys.executable]),
            "LARP_CAPTURE": run.windows_path(capture.resolve(), [sys.executable]),
            "LARP_SAFE_MODE": "0",
            "RUNNER_TEST": "kept",
        })

    @patch.object(run, "command")
    def test_shader_replacement_is_selected_only_from_explicit_or_build_paths(self, command):
        replacements = self.root / "target" / "shader-replace"
        replacements.mkdir(parents=True)
        self.binary = self.root / "target" / "release" / "layer.exe"
        self.binary.parent.mkdir()
        self.binary.touch()
        external = self.root / "explicit-shaders"
        external.mkdir()
        with patch.object(run, "ROOT", self.root), patch.dict(
            os.environ, {"LARP_SHADER_REPLACE": "stale-path", "LARP_CAPTURE": "stale-capture"},
        ):
            for requested, expected in ((None, replacements), (external, external)):
                with self.subTest(shader_replace=requested):
                    options = self.options("run")
                    options.capture_dir = None
                    options.shader_replace = requested
                    run.runtime(options)
                    env = command.call_args.kwargs["env"]
                    self.assertEqual(
                        env["LARP_SHADER_REPLACE"], run.windows_path(expected.resolve(), options.runner),
                    )
                    self.assertNotIn("LARP_CAPTURE", env)

    def test_rejects_tree_marked_as_checkout(self):
        output = self.root / "capture"
        self.assertEqual(run.external_path(output), output)
        for marker in (".larp-root", ".git"):
            with self.subTest(marker=marker):
                checkout = self.root / marker.lstrip(".")
                checkout.mkdir()
                (checkout / marker).touch()
                with self.assertRaisesRegex(ValueError, "outside the source tree"):
                    run.external_path(checkout / "capture")

        (self.root / ".git").mkdir()
        with self.assertRaisesRegex(ValueError, "outside the source tree"):
            run.external_path(output)

    def test_exit_conversion_keeps_signed_windows_range_and_posix_signals(self):
        with patch.object(run.sys, "platform", "win32"):
            self.assertEqual(run.process_exit_code(0xC0000005), -1073741819)
            self.assertEqual(run.process_exit_code(-1073741819), -1073741819)
            self.assertEqual(run.process_exit_code(7), 7)
        with patch.object(run.sys, "platform", "linux"):
            self.assertEqual(run.process_exit_code(-15), 143)
            self.assertEqual(run.process_exit_code(7), 7)

    @unittest.skipUnless(sys.platform == "win32", "Windows process exit codes")
    def test_cli_preserves_high_bit_windows_exit_codes(self):
        for code in (0xC0000005, 0x80004005):
            with self.subTest(code=hex(code)):
                # Return the bit pattern without actually crashing or running a title.
                result = subprocess.run(
                    [sys.executable, "-B", str(Path(run.__file__).resolve()), "smoke",
                     "--binary", str(self.binary), "--runner", sys.executable,
                     "--runner=-c", f"--runner=raise SystemExit({code - (1 << 32)})"],
                    capture_output=True, text=True, timeout=15,
                )
                self.assertEqual(result.returncode, code, result.stderr)

    def test_cli_propagates_runner_failure(self):
        result = subprocess.run(
            [sys.executable, "-B", str(Path(run.__file__).resolve()), "smoke",
             "--binary", str(self.binary), "--runner", sys.executable,
             "--runner=-c", "--runner=raise SystemExit(7)"],
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 7, result.stderr)
