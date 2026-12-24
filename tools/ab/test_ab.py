"""Tests for tools/ab/ab.py: python3 -I tools/ab/test_ab.py"""
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ab  # noqa: E402


def bits(number, switches=1):
    """The producer's forward and reversed cycles (ab.rs schedule test)."""
    cycle = {1: (0, 1, 1, 0), 2: (0, 1, 3, 2, 2, 3, 1, 0)}[switches]
    return cycle[number % len(cycle)]


def run(count, on_ms=9.0, off_ms=10.0, frames=600, skip=(), short=()):
    """One flag, `count` phases; the flag on runs at `on_ms` a frame."""
    phases = {}
    for n in range(count):
        if n in skip:
            continue
        b = bits(n)
        ms = on_ms if b else off_ms
        phases[n] = dict(bits=b, on=["LARP_X"] if b else [], frames=frames // 3 if n in short else frames,
                         image=ms, draws=1000.0, cpu=ms / 2)
    return phases


def result(phases):
    lines = []
    return ab.report(phases, out=lines.append)["LARP_X"], lines


def run_two_flags(count=32):
    """Two flags with independent frame-time gains over all combinations."""
    phases = {}
    for n in range(count):
        b = bits(n, switches=2)
        on = []
        if b & 1:
            on.append("LARP_FAST_HEAP_TABLES")
        if b & 2:
            on.append("LARP_OPT_RELEASE_HELD")
        ms = 10.0 - (1.0 if b & 1 else 0.0) - (2.0 if b & 2 else 0.0)
        phases[n] = dict(
            bits=b, on=on, frames=600, image=ms, draws=1000.0, cpu=ms / 2
        )
    return phases


class Verdicts(unittest.TestCase):
    def test_enough_pairs_give_a_gain(self):
        why, lines = result(run(24))
        self.assertIsNone(why)
        self.assertTrue(any("frames a second +11.1 %" in line for line in lines))

    def test_few_pairs_are_inconclusive(self):
        why, lines = result(run(8))
        self.assertIn("not ties", why)
        self.assertFalse(any("frames a second" in line for line in lines))

    def test_all_tied_pairs_are_inconclusive(self):
        why, _ = result(run(24, on_ms=10.0))
        self.assertIn("ties", why)

    def test_a_missing_phase_makes_it_inconclusive(self):
        why, lines = result(run(24, skip={7}))
        self.assertIn("missing", why)
        self.assertTrue(any("phases missing from the log: 7" == line for line in lines))

    def test_unequal_run_times_are_left_out(self):
        # Phases 1 and 2 are the on sides of the first two pairs.
        phases = run(24, short={1, 2})
        pairs, unbalanced = ab.pairs_of(phases, 0)
        self.assertEqual(unbalanced, 2)
        self.assertNotIn(1, [n for n, _ in pairs])
        _, lines = result(phases)
        self.assertTrue(any("2 left out: unequal run times" in line for line in lines))

    def test_two_flags_pair_only_phases_that_differ_in_the_requested_bit(self):
        phases = run_two_flags()
        results = ab.report(phases, out=lambda _: None)
        self.assertEqual(
            set(results),
            {"LARP_FAST_HEAP_TABLES", "LARP_OPT_RELEASE_HELD"},
        )
        self.assertTrue(all(why is None for why in results.values()))
        for bit in (0, 1):
            pairs, unbalanced = ab.pairs_of(phases, bit)
            self.assertEqual(unbalanced, 0)
            self.assertEqual(len(pairs), 16)
            self.assertTrue(all(n // 4 == m // 4 for n, m in pairs))
            self.assertEqual(len({m for _, m in pairs}), 16)
            self.assertTrue(
                all(phases[n]["bits"] ^ phases[m]["bits"] == 1 << bit for n, m in pairs)
            )
            self.assertEqual(
                {"off first" if m < n else "on first" for n, m in pairs},
                {"off first", "on first"},
            )

    def test_gray_pairs_use_the_same_cycle_even_if_the_nearest_phase_is_earlier(self):
        phases = run_two_flags(count=8)
        self.assertEqual(ab.pairs_of(phases, 1), ([(2, 1), (3, 0), (4, 7), (5, 6)], 0))
        del phases[7]
        self.assertEqual(ab.pairs_of(phases, 1), ([(2, 1), (3, 0), (5, 6)], 0))

    def test_read_parses_decimal_bits_for_two_flags(self):
        line = Path(__file__).with_name("test_ab_report_line.txt").read_text(
            encoding="utf-8"
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ab.log"
            path.write_text(line, encoding="utf-8")
            phases = ab.read(path)
        self.assertEqual(phases[2]["bits"], 2)
        self.assertEqual(phases[2]["on"], ["LARP_OPT_RELEASE_HELD"])
        # The names come from the logged flag order, not from which phases exist.
        self.assertEqual(ab.flag_names(phases), {0: "LARP_FAST_HEAP_TABLES", 1: "LARP_OPT_RELEASE_HELD"})

    def test_duplicate_phase_from_partial_second_run_is_rejected(self):
        def line(number, mean):
            return (
                f"A/B test: run 7 flags [LARP_X] phase {number} bits 0 on []: 600 frames, mean {mean} ms, "
                "median 10.0, p90 10.0, 1000 draws a frame\n"
            )

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ab.log"
            first = line(1, 10.0) + line(0, 10.0)
            path.write_text(first, encoding="utf-8")
            self.assertEqual(set(ab.read(path)), {0, 1})  # Out of order is valid.
            path.write_text(first + line(0, 11.0), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "duplicate phase 0"):
                ab.read(path)

    def test_phases_of_two_runs_are_rejected_even_without_a_duplicate(self):
        def line(run, flag, number):
            b = bits(number)
            on = flag if b else ""
            return (
                f"A/B test: run {run} flags [{flag}] phase {number} bits {b} on [{on}]: 600 frames, "
                "mean 10.0 ms, median 10.0, p90 10.0, 1000 draws a frame\n"
            )

        # Phases 0-5 of one run spliced to phases 6-11 of another: no gap and no
        # duplicate, but a different run and flag.
        first = "".join(line(11, "LARP_FAST_HEAP_TABLES", n) for n in (1, 0, 2, 3, 5, 4))
        second = "".join(line(12, "LARP_OPT_RELEASE_HELD", n) for n in range(6, 12))
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ab.log"
            path.write_text(first, encoding="utf-8")
            self.assertEqual(set(ab.read(path)), set(range(6)))  # Out of order is valid.
            path.write_text(first + second, encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "more than one run"):
                ab.read(path)
            # The same run id with another flag list is not the same run either.
            path.write_text(first + line(11, "LARP_OPT_RELEASE_HELD", 6), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "more than one run"):
                ab.read(path)

    def test_raw_pairs_are_printed(self):
        _, lines = result(run(8))
        self.assertTrue(any("on phase 1 9.00 ms, off phase 0 10.00 ms" in line for line in lines))


if __name__ == "__main__":
    unittest.main()
