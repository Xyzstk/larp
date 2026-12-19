"""Print a Markdown A/B table for two captured frame logs."""
import argparse
from pathlib import Path

import frame_report

HEAVY_DRAWS = 8000


def column(lines, heavy_draws=HEAVY_DRAWS):
    """Summarize complete windows, showing partial coverage in windows."""
    rows = list(frame_report.windows(lines))
    stats = frame_report.summarize(rows)
    heavy = [row for row in rows if row["draws"] >= heavy_draws]
    total = len(rows)

    def metric(key, source=None, precision=2):
        value = stats[key]
        if value is None:
            return "n/a"
        count = stats["coverage"][source or key]
        suffix = "" if count == total else f" ({count}/{total})"
        return f"{value:.{precision}f}{suffix}"

    return {
        "Complete windows": str(total),
        "Frames": str(stats["frames"]),
        "FPS": f"{stats['fps']:.2f}",
        f"FPS (>={heavy_draws} draws/frame)": (
            f"{frame_report.summarize(heavy)['fps']:.2f} ({len(heavy)}/{total})" if heavy else "n/a"
        ),
        "Median window d95 (ms)": metric("median_window_interval_change_p95_ms", "interval_change_p95_ms"),
        "CPU preparation (ms/frame)": metric("prep"),
        "GPU graphics queue (ms/frame)": metric("gpu"),
        "Peak reported local memory (MB)": metric("peak_vram_used_mb", "vram_used_mb", 0),
    }


def main():
    """Read both inputs before emitting any rows."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--heavy-draws", type=int, default=HEAVY_DRAWS,
                        help="minimum draws/frame for heavy windows (default: %(default)s)")
    args = parser.parse_args()
    if args.heavy_draws < 0:
        parser.error("--heavy-draws must be nonnegative")

    def read(path):
        try:
            with path.open(encoding=frame_report.log_encoding(path)) as src:
                return column(src, args.heavy_draws)
        except (ValueError, ArithmeticError, OSError) as exc:
            parser.error(f"{path.name}: {exc.strerror if isinstance(exc, OSError) else exc}")

    before, after = read(args.before), read(args.after)
    print("| Metric | Before | After |")
    print("| :--- | ---: | ---: |")
    for label, value in before.items():
        print(f"| {label} | {value} | {after[label]} |")


if __name__ == "__main__":
    main()
