#!/usr/bin/env python3
"""Build the input-context tables of ``crates/larp-hle/src`` from your own copy of the title.

Writes ``keymap_context_actions.tsv`` (read by ``inputrules``: each input context, its game
group and the actions it owns) and ``keymap_ui_menu_contexts.tsv`` (the UI menu contexts that let
the mouse go). The inputs are two metadata entries of the installed title, converted to XML by
the caller (see README.md); nothing of the title is stored here.

It uses only the Python standard library. It reads the two XML files it is given, and optionally
the key table and lists of candidate names, and writes the two tables. ``--check`` compares the
result with the tables already in a tree instead of writing, so a new build of the title can be
re-verified in one command.

A table that already exists in ``--out`` is replaced only with ``--force`` and ``--key-table``:
a run without ``--check`` cannot overwrite the tracked tables by mistake, or with an unfiltered
dump.

Exit codes: 0 written or identical, 1 different (``--check``), 2 bad input or a table already in
``--out``.
"""

from __future__ import annotations

import argparse
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

from namehash import joaat

# Fields of the control-data entry (metadata root ``hash_BC2A7828``) as the XML converter writes
# them: the title stores them by hash only. The meaning of each was read off the data.
ROOT = "hash_BC2A7828"
CONTEXTS = "hash_1E20D9E1"  # the list of input contexts
NAME = "hash_ACEC22BE"  # the context's hash (joaat of its name)
GROUP = "hash_216B8348"  # the game group the context belongs to (0 = none)
ACTIONS = "hash_18526E8A"  # actions the context owns
ALLOWED = "hash_600B2A99"  # actions it lets through from below
DISALLOWED = "hash_0E151B2C"  # actions it blocks
# Its children (``hash_273C25C4``) are not followed: the rules read a context's own actions only.

GAME_MENU = "GameMenu"
CURSOR_ACTIONS = ("INPUT_CURSOR_X", "INPUT_CURSOR_ACCEPT")

# Names that match a hash but are left out of the table (the row keeps the hash only): they carry
# a third-party service brand.
NAMES_LEFT_OUT = {0x5DA5A7EB, 0x4F5979C8, 0xC09D15BE}

# UI input contexts of the menu kind (``uiSimpleMenuInputContext``) that keep the mouse: the
# wheels and cameras own the mouse axes, the map has its own mouse handling, and the rest are used
# during play.
UI_KEEP_MOUSE = (
    "HudQuickSelectMenu",
    "HudQuickSelectMenuAudio",
    "CellPhoneCamera",
    "CellPhoneCameraThirdPerson",
    "PhotoMode",
    "Map",
    "PromptPickerMenu",
    "GeneralFeedMessage",
    "ScoreboardUI",
    "CellPhoneUI",
    "CellphoneContactCallUI",
    "CellPhoneHomeUI",
)
UI_MENU_TYPE = "uiSimpleMenuInputContext"
UI_ROOT = "rage__fwuiInputContextCollection"  # the UI input-context collection

HEADER_FILTERED = (
    "# Input contexts: hash, name (empty if unknown), game group hash, group name (unused), own actions\n"
    "# (Actions + AllowedActions - DisallowedActions, no children; only key-table and cursor actions).\n"
    "# Contexts with none of those outside GameMenu are omitted: every rule reads them as no context.\n"
)
HEADER_ALL = (
    "# Input contexts: hash, name (empty if unknown), game group hash, group name (unused), own actions\n"
    "# (Actions + AllowedActions - DisallowedActions, no children), every context of the title's control\n"
    "# data.\n"
)
HEADER_UI = (
    "# The UI's menu input contexts that let the mouse go (inputrules::ui_menu_context): the hash of\n"
    "# the context's ActionContext, its name, menu (1).\n"
)


def hash_of(value: str) -> int:
    """A value as the converter writes it: ``0x1234ABCD``, ``hash_1234ABCD`` or a plain name."""
    v = value.strip()
    if not v:
        return 0
    if v.lower().startswith("0x"):
        return checked_u32(int(v, 16), value)
    if v.startswith("hash_"):
        return checked_u32(int(v[5:], 16), value)
    return joaat(v)


def checked_u32(n: int, value: str) -> int:
    """A written hash must fit the title's 32 bits; anything else is bad input."""
    if not 0 <= n <= 0xFFFFFFFF:
        raise BadInput(f"hash {value!r} does not fit in 32 bits")
    return n


class BadInput(Exception):
    pass


def read_contexts(path: Path) -> list[dict]:
    root = ET.parse(path).getroot()
    if root.tag != ROOT:
        raise BadInput(f"{path}: root is {root.tag}, expected {ROOT} (the control-data input contexts)")
    items = root.find(CONTEXTS)
    if items is None:
        raise BadInput(f"{path}: no {CONTEXTS} list")

    def hashes(item, tag):
        node = item.find(tag)
        if node is None:
            return []
        return [hash_of(x.get("value", "")) for x in node if x.get("value")]

    out = []
    for item in items:
        name = item.find(NAME)
        group = item.find(GROUP)
        if name is None:
            raise BadInput(f"{path}: a context without {NAME}")
        own = []
        for h in hashes(item, ACTIONS) + hashes(item, ALLOWED):
            if h and h not in own:
                own.append(h)
        blocked = set(hashes(item, DISALLOWED))
        out.append(
            {
                "hash": hash_of(name.get("value", "")),
                "group": hash_of(group.get("value", "")) if group is not None else 0,
                "actions": [h for h in own if h not in blocked],
            }
        )
    return out


def read_names(paths: list[Path], wanted: set[int]) -> dict[int, str]:
    """Candidate names, any text: each identifier-like word is a candidate. The first candidate
    whose hash is wanted names it."""
    names: dict[int, str] = {}
    for p in paths:
        if not p.is_file():
            raise BadInput(f"{p}: no such names file (--names is optional: leave it out on a first run)")
        for word in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", p.read_text(encoding="utf-8", errors="replace")):
            h = joaat(word)
            if h in wanted and h not in names:
                names[h] = word
    return names


def key_table_actions(path: Path) -> set[int]:
    """The actions of a ``keymap_default.tsv``: column 2, ``INPUT_*`` or ``0xHASH``, with an
    optional ``:UP``/``:DOWN``/``:LEFT``/``:RIGHT``."""
    out = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("#") or not line.strip():
            continue
        cols = line.split("\t")
        if len(cols) < 2:
            raise BadInput(f"{path}: a row without an id")
        out.add(hash_of(cols[1].split(":")[0]))
    return out


def contexts_table(contexts: list[dict], names: dict[int, str], keep: set[int] | None) -> str:
    game_menu = joaat(GAME_MENU)
    rows = []
    for c in contexts:
        actions = c["actions"] if keep is None else [a for a in c["actions"] if a in keep]
        if keep is not None and not actions and c["group"] != game_menu:
            continue

        def label(h):
            return "" if h in NAMES_LEFT_OUT else names.get(h, "")

        rows.append(
            "\t".join(
                [
                    f"{c['hash']:08X}",
                    label(c["hash"]),
                    f"{c['group']:08X}",
                    label(c["group"]) if c["group"] else "",
                    ",".join(f"{a:08X}" for a in actions),
                ]
            )
        )
    header = HEADER_ALL if keep is None else HEADER_FILTERED
    # Empty trailing fields are not written (a context with no own action ends after its
    # group): no line ends in a tab, so `git diff --check` stays clean, and the reader
    # (inputrules) takes a missing field as empty.
    return header + "".join(r.rstrip("\t") + "\n" for r in rows)


def ui_menus_table(path: Path) -> str:
    root = ET.parse(path).getroot()
    if root.tag != UI_ROOT:
        raise BadInput(f"{path}: root is {root.tag}, expected {UI_ROOT} (the UI input-context collection)")
    resources = root.find("Resources")
    if resources is None:
        raise BadInput(f"{path}: no Resources in the UI input-context collection")
    order: list[str] = []
    kinds: dict[str, set[str]] = {}
    for item in resources:
        node = item.find("ActionContext")
        text = (node.text or "").strip() if node is not None else ""
        if not text:
            continue
        if text not in kinds:
            order.append(text)
            kinds[text] = set()
        kinds[text].add(item.get("type", ""))
    rows = [
        f"{joaat(n):08X}\t{n}\t1\n"
        for n in order
        if kinds[n] == {UI_MENU_TYPE} and n not in UI_KEEP_MOUSE
    ]
    return HEADER_UI + "".join(rows)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--contexts", type=Path, required=True, help="the control-data input contexts, as XML")
    ap.add_argument("--ui", type=Path, required=True, help="the UI input-context collection, as XML")
    ap.add_argument(
        "--key-table",
        type=Path,
        help="a keymap_default.tsv: keep only its actions and the cursor actions (without it: every context, every action)",
    )
    ap.add_argument("--names", type=Path, action="append", default=[], help="a file of candidate names (repeatable)")
    ap.add_argument("--out", type=Path, required=True, help="the folder of the tables (crates/larp-hle/src)")
    ap.add_argument("--check", action="store_true", help="compare with the tables in --out instead of writing")
    ap.add_argument(
        "--force",
        action="store_true",
        help="replace tables that already exist in --out (only with --key-table)",
    )
    args = ap.parse_args(argv)

    try:
        contexts = read_contexts(args.contexts)
        wanted = {c["hash"] for c in contexts} | {c["group"] for c in contexts}
        names = read_names(args.names, wanted)
        keep = None
        if args.key_table:
            keep = key_table_actions(args.key_table) | {joaat(a) for a in CURSOR_ACTIONS}
        tables = {
            "keymap_context_actions.tsv": contexts_table(contexts, names, keep),
            "keymap_ui_menu_contexts.tsv": ui_menus_table(args.ui),
        }
    except (BadInput, ET.ParseError, OSError, ValueError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2

    if not args.check:
        # Both targets are looked at before either is written: a refusal leaves both as they were.
        existing = [name for name in tables if (args.out / name).exists()]
        refusal = None
        if existing and not args.force:
            refusal = "already in --out; compare with --check, or replace with --force and --key-table"
        elif existing and not args.key_table:
            refusal = "already in --out; an unfiltered table (no --key-table) never replaces one"
        if refusal:
            print(f"error: {', '.join(existing)}: {refusal}; nothing written", file=sys.stderr)
            return 2

    status = 0
    for name, text in tables.items():
        target = args.out / name
        data = text.encode("utf-8")
        if args.check:
            if not target.exists():
                print(f"{name}: MISSING in {args.out}")
                status |= 1
                continue
            same = target.read_bytes().replace(b"\r\n", b"\n") == data
            print(f"{name}: {'identical' if same else 'DIFFERENT'} ({text.count(chr(10))} lines)")
            status |= 0 if same else 1
        else:
            target.write_bytes(data)
            print(f"{name}: written ({text.count(chr(10))} lines)")
    return status


if __name__ == "__main__":
    sys.exit(main())
