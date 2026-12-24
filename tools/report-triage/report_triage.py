#!/usr/bin/env python3
"""Summarise a player's bug report: a `larp zip-logs` ZIP, or an unpacked folder.

Read-only, Python 3.9+, standard library. Nothing is unpacked to disk, memory
dumps are skipped, and user names in paths are left out of the output.
"""

import argparse
import re
import sys
import zipfile
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

MEMBER_MOST = 256 * 1024 * 1024  # A log above this is read from its end.
MAX_MATCHED_MEMBERS = 32
MAX_TOTAL_SCAN = 1024 * 1024 * 1024
MAX_TOTAL_RETAINED = 256 * 1024 * 1024
WANTED = re.compile(r"(^|/)(play\.log(\.err)?|crashes\.log|BUILD\.txt|system-info\.txt|options\.ini|user\.env)$", re.I)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
# The name may have spaces, so it goes to the next separator, or to what cannot be in a name.
# Wine writes a Linux home as Z:\\home\\name.
HOME = re.compile(r"(?i)([\\/]+(?:home|users)[\\/]+)[^\\/\r\n\"<>|:*?]+")
HEAD = re.compile(r"^unix time (\d+), process (\d+)\s*$")
CODES = {
    "0x887A0005": "device removed",
    "0x887A0006": "device hung: the card did not answer in time",
    "0x887A0007": "device reset",
    "0x887A0020": "driver internal error",
}


def clean(text):
    return HOME.sub(r"\1<user>", ANSI.sub("", text))


def _reserve_member(size, count, scanned, retained):
    if count >= MAX_MATCHED_MEMBERS:
        raise ValueError(f"report has more than {MAX_MATCHED_MEMBERS} matching files")
    kept = min(size, MEMBER_MOST)
    if scanned + size > MAX_TOTAL_SCAN:
        raise ValueError("selected report files exceed the 1 GiB scan budget")
    if retained + kept > MAX_TOTAL_RETAINED:
        raise ValueError("selected report files exceed the 256 MiB retained-text budget")
    return count + 1, scanned + size, retained + kept


def read_members(path):
    """{name: text} of selected report files, within fixed scan and memory budgets."""
    out = {}
    count = scanned = retained = 0
    if path.is_dir():
        for f in path.rglob("*"):
            if f.is_symlink():
                continue
            name = f.relative_to(path).as_posix()
            if f.is_file() and WANTED.search(name):
                size = f.stat().st_size
                count, scanned, retained = _reserve_member(size, count, scanned, retained)
                with f.open("rb") as h:
                    h.seek(max(0, size - MEMBER_MOST))
                    out[name] = clean(h.read(MEMBER_MOST).decode("utf-8", "replace"))
        return out
    with zipfile.ZipFile(path) as z:
        for info in z.infolist():
            name = info.filename.replace("\\", "/")
            if info.is_dir() or not WANTED.search(name):
                continue
            count, scanned, retained = _reserve_member(info.file_size, count, scanned, retained)
            with z.open(info) as h:
                skip = max(0, info.file_size - MEMBER_MOST)
                while skip > 0:
                    got = len(h.read(min(skip, 1 << 20)))
                    if not got:
                        break
                    skip -= got
                out[name] = clean(h.read(MEMBER_MOST).decode("utf-8", "replace"))
    return out


def crashes(text):
    """The entries of crashes.log, oldest first: time, what failed, known cause, help."""
    found, now = [], None
    for line in text.splitlines():
        head = HEAD.match(line)
        if head:
            now = {"time": int(head[1]), "what": "", "cause": "", "helps": ""}
            found.append(now)
        elif now is not None:
            part = line.strip()
            if part.startswith("larp:") and not now["what"]:
                now["what"] = part[5:].strip()
            elif part.startswith("known cause:"):
                now["cause"] = part[12:].strip()
            elif part.startswith("what helps:"):
                now["helps"] = part[11:].strip()
    # An entry that only says where the dump went belongs to the crash before it.
    return [c for c in found if c["what"] and not c["what"].startswith("memory dump")]


def signature(what):
    """What two crashes with the same cause have in common."""
    code = next((c for c in CODES if c.lower() in what.lower()), None)
    if code:
        return f"graphics card lost, {code} ({CODES[code]})"
    at = re.search(r"exception (0x[0-9a-f]+) at (\S+)", what, re.I)
    if at:
        module = re.sub(r"larp-image-[0-9a-f]+\.dll", "title", at[2])
        return f"exception {at[1]} at {module}"
    return re.sub(r"\s+", " ", what)[:160]


def log_facts(text):
    """Repeated warnings and errors of play.log, and the frame rates it noted."""
    said, fps = Counter(), []
    for line in text.splitlines():
        rate = re.search(r"\bhost: ([\d.]+) fps", line)
        if rate:
            fps.append(float(rate[1]))
        level = re.match(r"\S+\s+(WARN|ERROR)\s+(.*)", line)
        if level:
            message = re.sub(r"0x[0-9a-f]+|\d+(\.\d+)?", "#", level[2], flags=re.I)
            said[f"{level[1]} {message[:200]}"] += 1
    return said, fps


def shown_member(name):
    """Use a leading separator for a relative Users/ or home/ path; keep lookup keys untouched."""
    return clean("/" + name)[1:]


def report(members):
    out = []
    for name in sorted(members):
        if name.lower().endswith(("build.txt", "system-info.txt")):
            lines = [x.strip() for x in members[name].splitlines() if x.strip()][:12]
            out += [f"## {shown_member(name)}", *[f"- {x[:200]}" for x in lines], ""]
    for name in sorted(members):
        if name.lower().endswith(("options.ini", "user.env")):
            rows = [x.strip() for x in members[name].splitlines()]
            rows = [x for x in rows if x and x[0] not in ";#["]
            if rows:
                out += [f"## Settings in {shown_member(name)}", *[f"- `{x[:200]}`" for x in rows], ""]
    groups = {}
    for name in sorted(members):
        if name.lower().endswith("crashes.log"):
            for c in crashes(members[name]):
                groups.setdefault(signature(c["what"]), []).append(c)
    out.append("## Crashes")
    if not groups:
        out.append("None noted.")
    for sign, items in sorted(groups.items(), key=lambda g: -max(c["time"] for c in g[1])):
        last = max(items, key=lambda c: c["time"])
        when = datetime.fromtimestamp(last["time"], timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
        out.append(f"- **{len(items)} x {sign}**, last {when}")
        out += [f"  - {label}: {last[key]}" for key, label in (("cause", "Known cause"), ("helps", "What helps")) if last[key]]
    out.append("")
    for name in sorted(members):
        if re.search(r"(^|/)play\.log(\.err)?$", name, re.I):
            said, fps = log_facts(members[name])
            out.append(f"## {shown_member(name)}")
            if fps:
                middle = sorted(fps)[len(fps) // 2]
                out.append(f"- Frame rate: middle {middle:.1f}, lowest {min(fps):.1f}, highest {max(fps):.1f} fps ({len(fps)} readings)")
            out += [f"- {n} x {m}" for m, n in said.most_common(15)]
            if not said and not fps:
                out.append("- No warnings, errors or frame rates.")
            out.append("")
    return "\n".join(out)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("report", type=Path, help="the ZIP or the unpacked folder")
    path = ap.parse_args(argv).report
    try:
        members = read_members(path)
    except (OSError, ValueError, zipfile.BadZipFile) as e:
        print(f"cannot read the report: {e}", file=sys.stderr)
        return 2
    if not members:
        print("no log, settings or build file of LarpCity in there", file=sys.stderr)
        return 1
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    print(report(members))
    return 0


if __name__ == "__main__":
    sys.exit(main())
