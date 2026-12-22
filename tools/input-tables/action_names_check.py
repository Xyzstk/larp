#!/usr/bin/env python3
"""Check the input action names of ``crates/larp-hle/src/actionnames.rs`` against your own copy
of the title's executable.

The executable stores no action names, only two hashes per action: its action enum holds the
hash of the name as written, and a parallel table, indexed the same way, holds the hash of the
name with case ignored. A name is right when both hashes match at the same index. Two 32-bit
hashes, so a chance match is about one in 2^64.

The tables sit at fixed addresses in one build only, so the executable's identity is checked
first: its SHA-256 must be a known build's. Another build needs its own addresses
(``--build-rvas``); without them the check refuses to read anything.

It uses only the Python standard library and only reads the two files it is given.

Exit codes: 0 every name passes, 1 a name fails, 2 bad input or an unknown build.
"""

from __future__ import annotations

import argparse
import hashlib
import re
import struct
import sys
from pathlib import Path
from typing import NamedTuple

from namehash import joaat


class Layout(NamedTuple):
    """Where a build keeps the two tables (RVAs from the preferred base 0x140000000)."""

    enum_rva: int  # entries of 12 bytes: {hash as written: u32, index: i32, 0: u32}
    lower_rva: int  # u32 per index: the hash with case ignored
    count: int


# SHA-256 of the whole executable -> (build, layout). Build 1.0.2.1 is the executable whose
# BLAKE3 starts with b99f876b74d4a77f, the build check of crates/larp-hle/src/vehicle.rs.
KNOWN_BUILDS = {
    "e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993": (
        "1.0.2.1",
        Layout(0x618E9F0, 0x6191240, 858),
    ),
}


class BadInput(Exception):
    pass


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def parse_rvas(text: str) -> Layout:
    """``ENUM_RVA,LOWER_RVA,COUNT``, numbers in hex (``0x...``) or decimal."""
    parts = text.split(",")
    if len(parts) != 3:
        raise BadInput("--build-rvas takes ENUM_RVA,LOWER_RVA,COUNT")
    try:
        enum_rva, lower_rva, count = (int(p.strip(), 0) for p in parts)
    except ValueError as e:
        raise BadInput(f"--build-rvas: {e}") from None
    if count <= 0:
        raise BadInput("--build-rvas: COUNT must be positive")
    return Layout(enum_rva, lower_rva, count)


def choose_layout(sha256: str, expect: str | None, rvas: str | None) -> tuple[str, Layout]:
    """The build and table layout to read, or BadInput if the executable is not one we know."""
    if expect is not None and expect.strip().lower() != sha256:
        raise BadInput(f"the executable's SHA-256 is {sha256}, not the expected {expect.strip().lower()}")
    if rvas is not None:
        return "given by --build-rvas", parse_rvas(rvas)
    if sha256 in KNOWN_BUILDS:
        return KNOWN_BUILDS[sha256]
    known = ", ".join(build for build, _ in KNOWN_BUILDS.values())
    raise BadInput(
        f"unknown build (SHA-256 {sha256}). The table addresses are known for build {known} only; "
        "for another build give its addresses with --build-rvas ENUM_RVA,LOWER_RVA,COUNT"
    )


def file_offset(image: bytes, rva: int) -> int:
    if image[:2] != b"MZ":
        raise BadInput("not a PE executable")
    pe = struct.unpack_from("<I", image, 0x3C)[0]
    sections = struct.unpack_from("<H", image, pe + 6)[0]
    optional = struct.unpack_from("<H", image, pe + 20)[0]
    for i in range(sections):
        o = pe + 24 + optional + i * 40
        _, va, raw_size, raw_ptr = struct.unpack_from("<IIII", image, o + 8)
        if va <= rva < va + raw_size:
            return raw_ptr + rva - va
    raise BadInput(f"RVA {rva:#x} is in no section")


def names_of(source: Path) -> list[str]:
    text = source.read_text(encoding="utf-8")
    body = re.search(r"const ACTIONS: \[&str; (\d+)\] = \[(.*?)\];", text, re.S)
    if body is None:
        raise BadInput(f"{source}: no ACTIONS array")
    names = re.findall(r'"([^"]+)"', body.group(2))
    if not names:
        # Nothing to check is not a pass.
        raise BadInput(f"{source}: the ACTIONS array is empty")
    if len(names) != int(body.group(1)):
        raise BadInput(f"{source}: {len(names)} names, the array says {body.group(1)}")
    return names


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", type=Path, required=True, help="the title's executable")
    ap.add_argument("--source", type=Path, required=True, help="crates/larp-hle/src/actionnames.rs")
    ap.add_argument("--expect-sha256", metavar="HEX", help="refuse unless the executable has this SHA-256")
    ap.add_argument(
        "--build-rvas",
        metavar="ENUM_RVA,LOWER_RVA,COUNT",
        help="the table addresses of a build that is not known here (required for one)",
    )
    args = ap.parse_args(argv)
    try:
        sha256 = sha256_of(args.exe)
        build, layout = choose_layout(sha256, args.expect_sha256, args.build_rvas)
        image = args.exe.read_bytes()
        enum_at = file_offset(image, layout.enum_rva)
        enum = [struct.unpack_from("<IiI", image, enum_at + 12 * i) for i in range(layout.count)]
        lower = struct.unpack_from(f"<{layout.count}I", image, file_offset(image, layout.lower_rva))
        names = names_of(args.source)
    except (BadInput, OSError, struct.error) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    if any(index != i or zero != 0 for i, (_, index, zero) in enumerate(enum)):
        print(f"error: no action enum at {layout.enum_rva:#x} (build {build})", file=sys.stderr)
        return 2
    print(f"executable: build {build}, SHA-256 {sha256}")
    index_of = {h: i for i, (h, _, _) in enumerate(enum)}
    failed = 0
    for name in names:
        i = index_of.get(joaat(name, ignore_case=False))
        if i is None or lower[i] != joaat(name):
            failed += 1
            print(f"FAIL {name}: " + ("no enum entry has its hash" if i is None else f"index {i}, case-ignored hash differs"))
    print(f"{len(names) - failed} of {len(names)} names pass both hashes ({layout.count} actions in the enum)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
