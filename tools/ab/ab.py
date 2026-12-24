#!/usr/bin/env python3
"""Reads the A/B phases a run logged (LARP_AB, see crates/larp-gpu/src/ab.rs) and
says what each flag gained.

Usage: python3 -I tools/ab/ab.py LOG [MIN_DRAWS_A_FRAME]

LOG is UTF-8 (logs/play.log) or, with its byte order mark, UTF-16 (a launcher's
Tee-Object log). A log with no phase in it is an error, and so is a log with
phases of more than one run (each line names its run and the flags in bit order).

Each phase "bits B" is paired with the phase of the same cycle whose bits differ
by that flag only (the distance varies in Gray-code order).
Every other cycle runs in reverse order, so in half of the pairs the flag is on
first and in the other half off first; each order is also given on its own, so a
drift over the run (heat, clocks, caches warming up) shows as the two disagreeing.
For every flag, over the pairs:
  - the median ratio of the frame time with the flag on to the frame time with it
    off (gain in frames a second = 1 / ratio - 1), with a sign test and a 95 %
    interval (bootstrap over the pairs);
  - the same for the process's CPU time a frame.
Pairs whose draws a frame differ by more than 15 % (the scene moved) or that hold
fewer than 5 frames are left out. Pairs whose two sides are equal are ties: they
are counted apart and left out of the sign test. MIN_DRAWS_A_FRAME keeps the heavy scenes only.
A phase with no frame time (mean 0.0 ms) is left out, and so is a pair whose two
phases ran for very different times (frames x mean under 75 % of the other side's):
one of them was cut short or stalled.

A flag's result is "inconclusive" instead of a gain when it has fewer than 6 pairs
that are not ties (a sign test cannot reach p < 0.05 below that), when all its pairs
are ties, or when phase numbers are missing between logged phases (a phase that was not
logged). Every pair used is printed with both phases' numbers and
mean frame times, so the result can be checked by hand.

A state that lasts longer than a phase (caches, residency) can run over into the
next phase: that brings the two sides closer (the gain is under-stated), it does
not make one up. For such a flag use phases of 10 to 12 s.
"""
import codecs
import math
import random
import re
import statistics
import sys

LINE = re.compile(
    r"A/B test: run (\d+) flags \[([^\]]*)\] phase (\d+) bits (\d+) on \[([^\]]*)\]: (\d+) frames, mean ([0-9.]+) ms, median ([0-9.]+), "
    r"p90 ([0-9.]+), ([0-9.]+) draws a frame(?:, cpu ([0-9.]+) ms a frame)?"
)


def encoding(path):
    """UTF-16 when the log starts with its byte order mark, else UTF-8."""
    with open(path, "rb") as log:
        head = log.read(2)
    return "utf-16" if head in (codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE) else "utf-8"


def read(path):
    phases = {}
    run = None
    with open(path, encoding=encoding(path), errors="replace") as log:
        for raw in log:
            if "A/B test: run" not in raw:
                continue
            m = LINE.search(re.sub(r"\x1b\[[0-9;]*m", "", raw))
            if m:
                this = (m.group(1), tuple(m.group(2).split()))
                if run is not None and this != run:
                    raise ValueError(
                        "phases of more than one run (run %s flags [%s], run %s flags [%s]); analyze one run per log"
                        % (run[0], " ".join(run[1]), this[0], " ".join(this[1]))
                    )
                run = this
                number = int(m.group(3))
                if number in phases:
                    raise ValueError(f"duplicate phase {number}; analyze one run per log")
                phases[number] = dict(
                    bits=int(m.group(4)),
                    on=m.group(5).split(),
                    flags=list(this[1]),
                    frames=int(m.group(6)),
                    image=float(m.group(7)),
                    draws=float(m.group(10)),
                    cpu=float(m.group(11)) if m.group(11) else None,
                )
    return phases


def sign_test(n, fewer):
    """Two-sided sign test: p of a split at least as lopsided as `fewer` of `n`
    pairs that are not ties."""
    return min(1.0, 2 * sum(math.comb(n, i) for i in range(max(fewer, n - fewer), n + 1)) / 2**n)


def interval(ratios, rng):
    """95 % interval of the median ratio, by resampling the pairs."""
    n = len(ratios)
    boot = sorted(statistics.median(rng.choices(ratios, k=n)) for _ in range(5000))
    return boot[125], boot[4874]


# Fewest untied pairs a flag needs for a result: below 6 a two-sided sign test
# cannot reach p < 0.05 even when every pair goes one way.
MIN_PAIRS = 6
# Shortest share of the other side's run time a phase of a pair may have.
MIN_DURATION_SHARE = 0.75


def missing(phases):
    """Phase numbers absent between the first and the last phase logged."""
    if not phases:
        return []
    return [n for n in range(min(phases), max(phases) + 1) if n not in phases]


def duration(p):
    """A phase's run time in ms, from its frames and mean frame time."""
    return p["frames"] * p["image"]


def flag_names(phases):
    """The flags by bit: as the run logged them, else from the phases with one flag on."""
    logged = next(iter(phases.values()), {}).get("flags")
    if logged:
        return dict(enumerate(logged))
    names = {}
    for p in phases.values():
        b = p["bits"]
        if b and b & (b - 1) == 0 and len(p["on"]) == 1:
            names[b.bit_length() - 1] = p["on"][0]
    return names


def pairs_of(phases, bit, least=0):
    """The pairs (on phase number, off phase number) for flag `bit`, and how many
    were left out because their run times differ too much."""
    # The producer runs each combination once in a cycle, reversing every
    # other cycle. Gray-code neighbors have no fixed distance for a given bit.
    switches = max((p["bits"].bit_length() for p in phases.values()), default=0)
    by_cycle_bits = {(n >> switches, p["bits"]): n for n, p in phases.items()}
    found, unbalanced = [], 0
    for n, p in sorted(phases.items()):
        if p["bits"] >> bit & 1 == 0 or p["frames"] < 5 or p["draws"] < least or p["image"] <= 0:
            continue
        m = by_cycle_bits.get((n >> switches, p["bits"] ^ (1 << bit)))
        if m is None:
            continue
        q = phases[m]
        if q["frames"] < 5 or q["draws"] < least or q["image"] <= 0:
            continue
        if min(p["draws"], q["draws"]) / max(p["draws"], q["draws"], 1) < 0.85:
            continue
        if min(duration(p), duration(q)) / max(duration(p), duration(q)) < MIN_DURATION_SHARE:
            unbalanced += 1
            continue
        found.append((n, m))
    return found, unbalanced


def verdict(ratios, gaps):
    """None when a gain may be given, else why the result is inconclusive."""
    untied = sum(1 for x in ratios if x != 1)
    if gaps:
        return "phases missing from the log: %s" % ", ".join(map(str, gaps))
    if ratios and untied == 0:
        return "all %d pairs are ties" % len(ratios)
    if untied < MIN_PAIRS:
        return "%d pairs that are not ties, %d needed" % (untied, MIN_PAIRS)
    return None


def report(phases, least=0, out=print):
    """Prints each flag's result; gives back {flag name: verdict or None}."""
    names = flag_names(phases)
    gaps = missing(phases)
    out("%d phases; flags: %s" % (len(phases), ", ".join("%d=%s" % kv for kv in sorted(names.items()))))
    if gaps:
        out("phases missing from the log: %s" % ", ".join(map(str, gaps)))
    rng = random.Random(1)
    results = {}
    for bit in range(max(names) + 1 if names else 0):
        name = names.get(bit, str(bit))
        pairs, unbalanced = pairs_of(phases, bit, least)
        image = [phases[n]["image"] / phases[m]["image"] for n, m in pairs]
        # The ratios with the flag off first (earlier phase) and on first.
        by_order = {"off first": [], "on first": []}
        for (n, m), ratio in zip(pairs, image):
            by_order["off first" if m < n else "on first"].append(ratio)
        cpu = [phases[n]["cpu"] / phases[m]["cpu"] for n, m in pairs if phases[n]["cpu"] and phases[m]["cpu"]]
        why = verdict(image, gaps) if image else "no usable pair"
        results[name] = why
        left = " (%d left out: unequal run times)" % unbalanced if unbalanced else ""
        if why:
            out("%-28s %3d pairs; inconclusive: %s%s" % (name, len(image), why, left))
        else:
            median = statistics.median(image)
            low, high = interval(image, rng)
            faster = sum(1 for x in image if x < 1)
            untied = sum(1 for x in image if x != 1)
            out(
                "%-28s %3d pairs; frames a second %+.1f %% (95 %% interval %+.1f to %+.1f %%); on faster in %d of %d "
                "(%d ties), sign test p = %.4f%s"
                % (name, len(image), (1 / median - 1) * 100, (1 / high - 1) * 100, (1 / low - 1) * 100,
                   faster, untied, len(image) - untied, sign_test(untied, faster), left)
            )
            for order, ratios in by_order.items():
                if ratios:
                    out("%-28s     %-9s %3d pairs; frames a second %+.1f %%"
                        % ("", order, len(ratios), (1 / statistics.median(ratios) - 1) * 100))
            if len(cpu) >= MIN_PAIRS:
                low, high = interval(cpu, rng)
                lower = sum(1 for x in cpu if x < 1)
                untied = sum(1 for x in cpu if x != 1)
                out(
                    "%-28s     CPU a frame %+.1f %% (95 %% interval %+.1f to %+.1f %%); on uses less in %d of %d "
                    "(%d ties), sign test p = %.4f"
                    % ("", (statistics.median(cpu) - 1) * 100, (low - 1) * 100, (high - 1) * 100,
                       lower, untied, len(cpu) - untied, sign_test(untied, lower))
                )
        # The raw pairs, so the result can be checked by hand.
        for n, m in pairs:
            out("%-28s     on phase %d %.2f ms, off phase %d %.2f ms" % ("", n, phases[n]["image"], m, phases[m]["image"]))
    return results


def main():
    path = sys.argv[1]
    least = float(sys.argv[2]) if len(sys.argv) > 2 else 0
    try:
        phases = read(path)
    except ValueError as error:
        sys.exit(f"{path}: {error}")
    if not phases:
        sys.exit("%s: no A/B test phase found (LARP_AB set? a UTF-16 log needs its byte order mark)" % path)
    report(phases, least)


if __name__ == "__main__":
    main()
