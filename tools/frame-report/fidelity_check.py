"""Compare warning signatures in two complete, newline-terminated frame logs.

Capture both stdout and stderr with the same logging filters and route.
Exit 1 for new drop/refusal indicators, 2 for invalid input. A clean comparison
cannot establish visual equivalence or detect missing warning streams.
"""
import argparse
from pathlib import Path
import re

import frame_report

# draw.rs and rt.rs warn once or cap reports per site. Compare presence per
# reason, ignoring changing structured fields such as addresses and slots.
SIGNATURES = (
    "draw: a draw or mesh dispatch with another kind of pipeline is dropped",
    "draw: dropped, its tables' lists could not be made",
    "draw: dropped, its shader reads title memory by address and no view heap holds its views",
    "draw: dropped, a root UAV without a bound view heap",
    "draw: dropped, a stage reads its tables through lists without a bound view heap",
    "draw: dropped, a stage's table lists could not be put in one scratch chunk",
    "draw: dropped, no scratch memory for a stage's table lists",
    "index buffer view: dropped the draw, its host copy has no bytes at the view's address",
    "descriptor table: a draw or dispatch reads one nothing described",
    "dispatch: dropped, its shader reads positions the host side does not have",
    "dispatch: dropped, no host pipeline",
    "dispatch: dropped, with a graphics pipeline",
    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures",
    "host ray tracing: a program translated with ray queries is dispatched before the host side is ready",
    "host ray tracing: a structure's host size is larger than the range the title gave it; refused",
    "host ray tracing: a build's scratch is not in memory the card owns; refused",
    "host ray tracing: a build larger than the range the title gave the structure; refused",
    "host command signature: refused",
)
LEVEL = re.compile(r"^\s*(?:\d{4}-\d{2}-\d{2}T\S+\s+)?(INFO|WARN(?:ING)?|ERROR|DEBUG|TRACE)\b")


def _logical_warning_lines(raw_lines):
    """Reassemble wrapped warning/log lines (e.g. PowerShell Tee-Object at 80/120 cols)."""
    logical = None
    previous = ""
    for raw in raw_lines:
        line = frame_report._ANSI_RE.sub("", raw.rstrip("\r\n"))
        if logical is None:
            logical = line
        elif (len(previous) >= 79
              and line.strip() and logical.strip()
              and not frame_report._relevant(logical)
              and not LEVEL.match(line)
              and not frame_report._starts_new_line(line)):
            logical += line
        else:
            yield logical
            logical = line
        previous = line
    if logical is not None:
        yield logical


def inspect_log(lines):
    """Return observed reasons and unknown warning count, requiring paired reports."""
    raw_lines = []
    for raw in lines:
        if not raw.endswith("\n") or "\0" in raw:
            raise ValueError("truncated line or invalid encoding")
        raw_lines.append(raw)

    observed = set()
    unknown = markers = hosts = fps_lines = 0
    for _, line in frame_report._logical_lines(raw_lines):
        markers += "times between presents over " in line
        hosts += "dropped per frame:" in line
        fps_lines += bool(re.search(r"\b[\d.]+ fps,", line))

    for line in _logical_warning_lines(raw_lines):
        if not line.strip():
            continue
        level = LEVEL.match(line)
        if level is None or level[1] in ("WARN", "WARNING"):
            reason = next((s for s in SIGNATURES if s in line), None)
            if reason:
                observed.add(reason)
            elif level:
                unknown += 1

    complete = 0
    for row in frame_report.windows(raw_lines):
        complete += 1
        if row["dropped"] > 0:
            observed.add("FPS report: nonzero drops per frame without a host pipeline")
    if not complete or not (complete == markers == hosts == fps_lines):
        raise ValueError("expected complete matching presents and FPS reports")
    return observed, unknown


def main():
    """Print stable warning reasons without echoing private log fields."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()

    def read(path):
        try:
            with path.open(encoding=frame_report.log_encoding(path)) as src:
                return inspect_log(src)
        except (ValueError, ArithmeticError, OSError) as exc:
            parser.error(f"{path.name}: {exc.strerror if isinstance(exc, OSError) else exc}")

    before, old_unknown = read(args.before)
    after, new_unknown = read(args.after)
    print(f"Unknown warning lines: before={old_unknown}, after={new_unknown}")
    for reason in sorted(before | after):
        status = "NEW" if reason not in before else "shared" if reason in after else "baseline only"
        print(f"{status}: {reason}")
    if after - before:
        return 1
    print("No new known fidelity warnings")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
