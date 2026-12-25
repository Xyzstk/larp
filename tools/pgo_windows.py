#!/usr/bin/env python3
"""Build a comparable Windows LLVM PGO training/use/control set.

No command starts the game. A training run is performed manually using the
instrumented executable and a fresh LLVM_PROFILE_FILE path. Profiles are
local build artifacts, not committed to the repository.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys

TARGET = "x86_64-pc-windows-msvc"
CPU = "x86-64-v3"
SCHEMA = 2
ROOT = Path(__file__).resolve().parents[1]
NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,80}\Z")


def fail(message):
    raise ValueError(message)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for data in iter(lambda: f.read(1 << 20), b""):
            h.update(data)
    return h.hexdigest()


def plain(path, directory=False):
    """Refuse redirects and non-regular session inputs."""
    path = Path(os.path.abspath(path))
    for part in (path, *path.parents):
        st = part.lstat()
        if stat.S_ISLNK(st.st_mode) or getattr(st, "st_file_attributes", 0) & 0x400:
            fail(f"redirected path: {part}")
    if not (path.is_dir() if directory else path.is_file()):
        fail(f"not a regular {'directory' if directory else 'file'}: {path}")
    return path


def one_name(value):
    if not NAME.fullmatch(value) or value in {".", ".."} or value.endswith("."):
        fail(f"invalid artifact name: {value!r}")
    stem = value.split(".", 1)[0].upper()
    if stem in {"CON", "PRN", "AUX", "NUL"} or re.fullmatch(r"(COM|LPT)[1-9]", stem):
        fail("reserved Windows artifact name")
    return value


def run(argv, *, env=None, capture=True):
    p = subprocess.run(argv, cwd=ROOT, env=env, check=True,
                       stdout=subprocess.PIPE if capture else None,
                       stderr=None, text=True, encoding="utf-8", errors="strict")
    return p.stdout.strip() if capture else ""


def isolated_env(base, target_dir, lto, units, profile_flag=None, rustc=None):
    """Match the two release arms; never alter caller environment."""
    env = dict(base)
    for k in list(env):
        name = k.upper()
        if (name in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC",
                     "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_TARGET",
                     "CARGO_BUILD_RUSTFLAGS", "CARGO_TARGET_DIR", "LLVM_PROFILE_FILE"}
                or name.startswith("CARGO_PROFILE_RELEASE_")
                or (name.startswith("CARGO_TARGET_") and name.endswith("_RUSTFLAGS"))):
            del env[k]
    flags = ["-C", f"target-cpu={CPU}"]
    if profile_flag:
        if "\x1f" in profile_flag:
            fail("profile path contains rustflags separator")
        flags += ["-C", profile_flag]
    env.update(CARGO_TARGET_DIR=str(target_dir),
               CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags),
               CARGO_PROFILE_RELEASE_LTO=lto,
               CARGO_PROFILE_RELEASE_CODEGEN_UNITS=str(units))
    # Empty wrappers override any user Cargo config wrappers. The selected
    # compiler comes from its own sysroot, not an inherited RUSTC override.
    env.update(RUSTC_WRAPPER="", RUSTC_WORKSPACE_WRAPPER="")
    if rustc is not None:
        env["RUSTC"] = str(rustc)
    return env


def toolchain(tool):
    one_name(tool)
    rustc = ["rustc", "+" + tool]
    cargo = ["cargo", "+" + tool]
    version = run([*rustc, "-vV"])
    if f"host: {TARGET}" not in version.splitlines():
        fail("explicit toolchain must be native x86_64 Windows MSVC")
    sysroot = Path(run([*rustc, "--print", "sysroot"]))
    profdata = sysroot / "lib" / "rustlib" / TARGET / "bin" / "llvm-profdata.exe"
    if not profdata.is_file():
        fail("selected rustup toolchain lacks llvm-tools; install it explicitly before building")
    llvm = run([str(profdata), "--version"])
    rustc_exe = sysroot / "bin" / "rustc.exe"
    cargo_exe = sysroot / "bin" / "cargo.exe"
    if not rustc_exe.is_file() or not cargo_exe.is_file():
        fail("selected toolchain has no native rustc/cargo executables")
    cargo = [str(cargo_exe)]
    if run([str(rustc_exe), "-vV"]) != version:
        fail("selected rustc executable disagrees with rustup")
    return cargo, profdata, {"toolchain": tool, "rustc": version,
                            "cargo": run([*cargo, "--version"]), "llvm_profdata": llvm,
                            "rustc_path": str(rustc_exe),
                            "rustc_sha256": digest(rustc_exe),
                            "cargo_path": str(cargo_exe),
                            "cargo_sha256": digest(cargo_exe),
                            "llvm_profdata_sha256": digest(profdata)}


def build_context(base, root, cargo_home):
    """Fingerprint inherited inputs, not their potentially sensitive values.

    Relative source and Cargo-home config locations are included even when
    absent. External SDK/linker binaries and transitive build-script file
    inputs remain a cooperative machine prerequisite, not a hermetic proof.
    """
    effective = isolated_env(base, "<session-target>", "thin", 1,
                             rustc="<selected-rustc>")
    canonical = sorted((k.upper(), v) for k, v in effective.items())
    env_sha = hashlib.sha256(json.dumps(canonical, ensure_ascii=True,
                                       separators=(",", ":")).encode()).hexdigest()
    configs = {}
    locations = [cargo_home, *(p / ".cargo" for p in (root, *root.parents))]
    for directory in locations:
        for name in ("config", "config.toml"):
            path = directory / name
            key = os.path.normcase(str(path))
            if key not in configs:
                # A dangling symlink or redirected file must not masquerade as absent.
                if path.exists() or path.is_symlink():
                    configs[key] = digest(plain(path))
                else:
                    configs[key] = None
    return {"environment_sha256": env_sha, "cargo_configs": configs}


def current_build_context():
    home = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")))
    home = Path(os.path.abspath(ROOT / home))
    return build_context(os.environ, ROOT, home)


def identity(tool, lto, units):
    if lto not in {"thin", "fat"} or type(units) is not int or not 1 <= units <= 256:
        fail("invalid release profile")
    if run(["git", "status", "--porcelain", "--untracked-files=normal"]):
        fail("PGO requires a clean committed source tree")
    cargo, profdata, compiler = toolchain(tool)
    spec = {"schema": SCHEMA, "source": run(["git", "rev-parse", "HEAD"]),
            "tree": run(["git", "rev-parse", "HEAD^{tree}"]),
            "cargo_lock_sha256": digest(ROOT / "Cargo.lock"),
            "compiler": compiler, "target": TARGET, "cpu": CPU,
            "lto": lto, "codegen_units": units, "package": "larp",
            "features": "default", "build": "release,locked,offline",
            "build_context": current_build_context()}
    return cargo, profdata, spec


def write_json(path, value):
    with path.open("x", encoding="utf-8") as f:
        json.dump(value, f, indent=2, sort_keys=True)
        f.write("\n")


def read_json(path):
    return json.loads(plain(path).read_text(encoding="utf-8"))


def expect_identity(recorded, current):
    if recorded != current:
        fail("source/compiler/flags differ from the training build; start a new session")


def profile_summary(output):
    fields = {}
    for key in ["Total functions", "Maximum function count"]:
        match = re.search(r"^" + key + r":\s*(\d+)\s*$", output, re.MULTILINE)
        if not match or int(match[1]) <= 0:
            fail("invalid or empty LLVM PGO summary: " + key)
        fields[key] = int(match[1])
    return fields


def validate_build_log(log, mode):
    if mode != "use":
        return
    # Preserve the log for manual inspection; reject known incompatible profile
    # diagnostics, not ordinary warnings about untrained/missing functions.
    bad = re.compile(r"(profile[^\r\n]*(?:hash mismatch|version mismatch|out of date|"
                     r"malformed|unsupported|invalid|incompatible|mismatched data)|"
                     r"function control flow change)", re.IGNORECASE)
    with log.open("r", encoding="utf-8", errors="replace") as f:
        for line in f:
            if bad.search(line):
                fail("incompatible PGO diagnostic; inspect the retained build log")


def run_build(argv, env, log, mode):
    with log.open("xb") as out:
        subprocess.run(argv, cwd=ROOT, env=env, check=True,
                       stdout=out, stderr=subprocess.STDOUT)
    validate_build_log(log, mode)


def build_binary(cargo, spec, session, mode, profile_flag, verify_inputs=lambda: None):
    target = session / ("target-" + mode)
    dest = session / mode
    # Fresh output artifact only; the private Cargo target may be reused after a failed build.
    if dest.exists():
        fail(f"output already exists: {dest}")
    if target.exists():
        fail("private Cargo target already exists; start a fresh session after failed build")
    env = isolated_env(os.environ, target, spec["lto"], spec["codegen_units"], profile_flag,
                       rustc=spec["compiler"]["rustc_path"])
    if cargo != [spec["compiler"]["cargo_path"]]:
        fail("Cargo command differs from recorded executable")
    log = session / (mode + "-build.log")
    run_build([*cargo, "build", "--release", "--locked", "--offline", "-p", "larp",
               "--target", TARGET], env, log, mode)
    # Verify source and compiler again before publishing a candidate.
    _, _, current = identity(spec["compiler"]["toolchain"], spec["lto"], spec["codegen_units"])
    expect_identity(spec, current)
    verify_inputs()
    exe = plain(target / TARGET / "release" / "larp.exe")
    dest.mkdir()
    out = dest / "larp.exe"
    shutil.copyfile(exe, out)
    return out


def session_path(value):
    path = Path(os.path.abspath(value))
    if "%" in str(path) or "\x1f" in str(path):
        fail("session path contains an LLVM substitution or rustflags separator")
    # Do not put generated data inside the checkout, where it could be
    # confused with source inputs or shipped as a tracked artifact.
    if path == ROOT or ROOT in path.parents:
        fail("choose a new session directory outside the source checkout")
    return path


def open_session(path):
    path = plain(session_path(path), directory=True)
    receipt = read_json(path / "training.json")
    spec = receipt["spec"]
    cargo, profdata, current = identity(spec["compiler"]["toolchain"],
                                      spec["lto"], spec["codegen_units"])
    expect_identity(spec, current)
    if digest(plain(path / "generate" / "larp.exe")) != receipt["binary_sha256"]:
        fail("training executable changed")
    return path, cargo, profdata, spec


def generate(args):
    session = session_path(args.session)
    plain(session.parent, directory=True)
    cargo, _, spec = identity(args.toolchain, args.lto, args.codegen_units)
    session.mkdir()
    raw = session / "raw"
    raw.mkdir()
    exe = build_binary(cargo, spec, session, "generate", f"profile-generate={raw.as_posix()}")
    write_json(session / "training.json", {"spec": spec, "binary_sha256": digest(exe),
               "build_log_sha256": digest(session / "generate-build.log")})
    print(f"Training binary: {exe}")
    print(f"Manually run with LLVM_PROFILE_FILE={raw / 'scene-%p-%m.profraw'}")
    print("Use distinct scene names, identical settings and orderly exit. No game was launched.")


def capture_inputs(raw, names):
    if not names or len(set(names)) != len(names):
        fail("pass distinct explicitly selected raw profile filenames")
    result = []
    identities = set()
    for name in names:
        one_name(name)
        if not name.endswith(".profraw"):
            fail("training input must be a .profraw file")
        path = plain(raw / name)
        before = path.stat()
        physical = (before.st_dev, before.st_ino)
        if not before.st_ino:
            fail("filesystem does not expose a stable raw file identity")
        if physical in identities:
            fail("duplicate physical training profile: " + name)
        identities.add(physical)
        if not before.st_size:
            fail("empty training profile: " + name)
        sha = digest(path)
        after = path.stat()
        if (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns) != (
                before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns):
            fail("raw training profile changed during inspection: " + name)
        result.append({"name": name, "bytes": before.st_size, "sha256": sha,
                       "file_identity": list(physical), "mtime_ns": before.st_mtime_ns})
    return result


def merge(args):
    session, _, tool, spec = open_session(args.session)
    raw = plain(session / "raw", directory=True)
    ledger = read_json(args.workloads)
    # The ledger is caller-reported, not a proof of play or orderly exit.
    if not isinstance(ledger, list) or not ledger:
        fail("workload ledger must be a non-empty JSON list")
    names = []
    for row in ledger:
        if not isinstance(row, dict) or not all(isinstance(row.get(k), str) and row[k].strip()
                                                 for k in ("file", "scene", "settings")):
            fail("each workload row needs file, scene and settings")
        names.append(row["file"])
    inputs = capture_inputs(raw, names)
    out = session / "merged.profdata"
    receipt = session / "profile.json"
    if out.exists() or receipt.exists():
        fail("merged profile or its receipt already exists; use a new session")
    run([str(tool), "merge", "-o", str(out), *[str(raw / n) for n in names]], capture=False)
    profile_hash = digest(plain(out))
    summary = profile_summary(run([str(tool), "show", str(out)]))
    if digest(out) != profile_hash or capture_inputs(raw, names) != inputs:
        fail("inputs changed during merge; merged file remains unapproved")
    write_json(receipt, {"spec": spec, "raw_inputs": inputs, "workloads": ledger,
                         "profile_sha256": profile_hash, "summary": summary})
    print(f"Merged and checked {len(inputs)} raw files: {out}")


def verify_profile(session, spec, tool):
    receipt = read_json(session / "profile.json")
    expect_identity(receipt["spec"], spec)
    path = plain(session / "merged.profdata")
    if digest(path) != receipt["profile_sha256"]:
        fail("merged profile changed")
    if profile_summary(run([str(tool), "show", str(path)])) != receipt["summary"] or digest(path) != receipt["profile_sha256"]:
        fail("merged profile summary or bytes no longer match")
    return path, receipt["profile_sha256"]


def build(args):
    session, cargo, tool, spec = open_session(args.session)
    profile = sha = None
    if args.mode == "use":
        profile, sha = verify_profile(session, spec, tool)
    flag = f"profile-use={profile.as_posix()}" if profile else None
    def recheck():
        if profile is not None and digest(plain(profile)) != sha:
            fail("profile changed during build; artifact is not published")
    exe = build_binary(cargo, spec, session, args.mode, flag, verify_inputs=recheck)
    write_json(exe.parent / "build.json", {"spec": spec, "mode": args.mode,
               "profile_sha256": sha, "binary_sha256": digest(exe),
               "build_log_sha256": digest(session / (args.mode + "-build.log"))})
    print(f"Candidate: {exe}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    g = commands.add_parser("generate")
    g.add_argument("--session", required=True)
    g.add_argument("--toolchain", required=True)
    g.add_argument("--lto", choices=["thin", "fat"], default="thin")
    g.add_argument("--codegen-units", type=int, default=1, choices=range(1, 257))
    m = commands.add_parser("merge")
    m.add_argument("--session", required=True)
    m.add_argument("--workloads", type=Path, required=True)
    b = commands.add_parser("build")
    b.add_argument("--session", required=True)
    b.add_argument("--mode", choices=["baseline", "use"], required=True)
    args = parser.parse_args()
    if os.name != "nt":
        fail("this PGO workflow is native Windows MSVC only")
    {"generate": generate, "merge": merge, "build": build}[args.command](args)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as e:
        print(f"PGO: {e}", file=sys.stderr)
        sys.exit(1)
