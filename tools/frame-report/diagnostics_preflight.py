"""Read-only local preflight for an optional Windows diagnostics session."""

import argparse
import json
import shutil
import stat
from pathlib import Path


TOOLS = {
    "wpr": ("wpr.exe",),
    "wpa": ("wpa.exe",),
    "presentmon": ("PresentMon.exe", "PresentMon.Console.exe"),
    "debugger": ("cdb.exe", "WinDbg.exe", "WinDbgX.exe"),
}


def local_file(path, allow_empty=False):
    if path is None:
        return None
    try:
        info = path.stat()
    except OSError:
        return None
    if not stat.S_ISREG(info.st_mode) or not (allow_empty or info.st_size > 0):
        return None
    return str(path)


def find_tool(explicit, names, which):
    # A program from the Microsoft Store (WinDbg) is on PATH as an alias of size 0.
    if explicit is not None:
        # An invalid user override is not silently replaced by PATH.
        return local_file(explicit, allow_empty=True)
    for name in names:
        found = which(name)
        if found is not None and (path := local_file(Path(found), allow_empty=True)) is not None:
            return path
    return None


def preflight(args, which=shutil.which):
    paths = {key: find_tool(getattr(args, key), names, which) for key, names in TOOLS.items()}
    image = local_file(args.executable)
    requested_pdb = args.pdb if args.pdb is not None else (
        args.executable.with_suffix(".pdb") if image is not None else None
    )
    pdb = local_file(requested_pdb)
    capabilities = {**paths, "executable": image, "pdb": pdb}
    return {
        "tools": paths,
        "executable": image,
        "pdb": pdb,
        "pdb_status": "present; binary match not verified" if pdb and image else "not verified",
        "capture_started": False,
        "build_feature_verified": False,
        "missing_required": [key for key in args.require if not capabilities[key]],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for key in TOOLS:
        parser.add_argument(f"--{key}", type=Path, help=f"explicit {key} executable if not on PATH")
    parser.add_argument("--executable", type=Path, help="existing LARP executable to inventory")
    parser.add_argument("--pdb", type=Path, help="PDB to inventory (otherwise adjacent to --executable)")
    parser.add_argument(
        "--require", action="append", default=[], choices=[*TOOLS, "executable", "pdb"],
        help="exit 2 if this item is missing; a found PDB is not proof of a binary match",
    )
    args = parser.parse_args(argv)
    report = preflight(args)
    print(json.dumps(report, indent=2))
    return 2 if report["missing_required"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
