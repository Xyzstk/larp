#!/usr/bin/env python3
"""Build, validate, and run the layer from a checkout."""

import argparse
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
PORTABLE = ("core", "formats", "game", "pe", "pipeline", "shader", "tracy")


def command(args, *, cwd=ROOT, **kwargs):
    print("+", subprocess.list2cmdline([str(arg) for arg in args]), file=sys.stderr)
    subprocess.run(args, cwd=cwd, check=True, **kwargs)


def external_path(path):
    path = path.resolve()
    if any((parent / marker).exists() for parent in (path, *path.parents)
           for marker in (".larp-root", ".git")):
        raise ValueError("runtime inputs and outputs must be outside the source tree")
    return path


def check(args):
    if args.suite == "portable":
        command(["cargo", "test", "--locked", *[
            flag for name in PORTABLE for flag in ("-p", f"larp-{name}")
        ]])
    elif args.suite == "windows":
        require_windows()
        command(["cargo", "test", "--locked", "--workspace"])
    else:
        require_windows()
        test = "shader_page_boundaries_dispatch" if args.suite == "gpu" else "same_page_x4_dxil"
        if args.suite == "dxil" and not shutil.which("dxc"):
            raise ValueError("put dxc on PATH to run the DXIL checks")
        command([
            "cargo", "test", "--locked", "-p", "larp-shader", "--features", "host",
            "--test", "page_boundaries", test, "--", "--ignored", "--nocapture",
        ])


def require_windows():
    if sys.platform != "win32":
        raise ValueError("this workflow requires native Windows; see tools/agent-runner/README.md")


def doctor(_args):
    print(f"{platform.platform()} / Python {platform.python_version()}")
    for tool in ("cargo", "rustc", "cargo-xwin", "clang-cl", "lld-link", "dxc", "wine"):
        print(f"{tool:12} {shutil.which(tool) or 'not found'}")


def build(args):
    cargo = ["cargo"]
    target = []
    if args.xwin:
        if not shutil.which("cargo-xwin"):
            raise ValueError("put cargo-xwin on PATH for --xwin")
        cargo.append("xwin")
        target = ["--target", "x86_64-pc-windows-msvc"]
    else:
        require_windows()
    flags = ["--features", "diagnostics"] if args.profile == "diag" else []
    command([*cargo, "build", "--locked", "-p", "larp", "--profile", args.profile, *target, *flags])


def windows_path(path, runner):
    # A Wine runner uses the standard Z: mapping for host absolute paths.
    return "Z:" + str(path).replace("/", "\\") if runner and sys.platform != "win32" else str(path)


def runtime(args):
    binary = args.binary.resolve(strict=True)
    if not binary.is_file():
        raise ValueError("launcher must be an executable file")
    launch_dir = binary.parent
    runner = list(args.runner or [])
    if runner and os.path.dirname(runner[0]):
        runner[0] = str(Path(runner[0]).absolute())
    if not runner:
        require_windows()
    launch = [*runner, str(binary)]
    title = None
    if args.title:
        title = external_path(args.title).resolve(strict=True)
        if not title.is_file():
            raise ValueError("title must be an executable file")

    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("LARP_")}
    if args.action == "smoke":
        command([*launch, "--help"], cwd=launch_dir, env=env)
        if title:
            command([*launch, "inspect", windows_path(title, runner), "--imports"], cwd=launch_dir, env=env)
        return

    state = external_path(args.state)
    if state.is_relative_to(launch_dir) or launch_dir.is_relative_to(state):
        raise ValueError("--state must be separate from the launcher directory")
    outputs = {}
    for key, name in (("LARP_CACHE_DIR", "cache"), ("LARP_DATA_DIR", "data")):
        output = external_path(state / name)
        if output == state or not output.is_relative_to(state):
            raise ValueError(f"{key} must resolve to a directory beneath --state")
        outputs[key] = output
    cache, data = outputs["LARP_CACHE_DIR"], outputs["LARP_DATA_DIR"]
    if cache.is_relative_to(data) or data.is_relative_to(cache):
        raise ValueError("the resolved cache and data directories must not overlap")
    for key, output in outputs.items():
        env[key] = windows_path(output, runner)

    if args.shader_replace is not None:
        replacements = args.shader_replace.resolve(strict=True)
        if not replacements.is_dir():
            raise ValueError("--shader-replace must be a directory")
        env["LARP_SHADER_REPLACE"] = windows_path(replacements, runner)
    elif binary.is_relative_to(ROOT / "target"):
        replacements = ROOT / "target" / "shader-replace"
        if replacements.is_dir():
            env["LARP_SHADER_REPLACE"] = windows_path(replacements, runner)

    # Nobody answers the question a start asks after a run that did not end cleanly.
    env["LARP_SAFE_MODE"] = "0"
    state.mkdir(parents=True, exist_ok=True)
    if args.capture_dir:
        capture = external_path(args.capture_dir)
        capture.mkdir(parents=True, exist_ok=False)
        env["LARP_CAPTURE"] = windows_path(capture, runner)
    command([
        *launch, "run", windows_path(title, runner), "--console", args.console, "--execute",
    ], cwd=launch_dir, env=env)


def parser():
    top = argparse.ArgumentParser(description=__doc__)
    sub = top.add_subparsers(dest="action", required=True)

    sub.add_parser("doctor", help="list available build and test tools").set_defaults(handler=doctor)

    checks = sub.add_parser("check", help="run one explicit test suite")
    checks.add_argument("suite", nargs="?", choices=("portable", "windows", "gpu", "dxil"),
                        default="portable")
    checks.set_defaults(handler=check)

    build_cmd = sub.add_parser("build", help="build the Windows launcher")
    build_cmd.add_argument("--profile", choices=("release", "diag", "local-fast"), default="release")
    build_cmd.add_argument("--xwin", action="store_true", help="cross-build with cargo-xwin")
    build_cmd.set_defaults(handler=build)

    for name in ("smoke", "run"):
        launches = sub.add_parser(name, help=("check the CLI and optionally inspect a PE"
                                              if name == "smoke" else "launch an explicit local title"))
        launches.add_argument("--binary", type=Path, required=True)
        launches.add_argument("--runner", action="append",
                              help="Wine command or argument (repeat for multiple arguments)")
        launches.add_argument("--title", type=Path, required=name == "run")
        if name == "run":
            launches.add_argument("--state", type=Path, required=True)
            launches.add_argument("--capture-dir", type=Path)
            launches.add_argument("--shader-replace", type=Path, help="explicit replacement shader directory")
            launches.add_argument("--console", choices=("series-s", "series-x"), default="series-x")
        launches.set_defaults(handler=runtime)
    return top


def process_exit_code(returncode):
    if sys.platform == "win32":
        # Windows reports an unsigned DWORD. A signed value preserves the
        # same bits and also fits older CPython's signed SystemExit conversion.
        code = returncode & 0xFFFFFFFF
        return code if code < (1 << 31) else code - (1 << 32)
    return returncode if returncode >= 0 else 128 - returncode


if __name__ == "__main__":
    options = parser().parse_args()
    try:
        options.handler(options)
    except subprocess.CalledProcessError as error:
        sys.exit(process_exit_code(error.returncode))
    except (OSError, ValueError) as error:
        sys.exit(f"error: {error}")
