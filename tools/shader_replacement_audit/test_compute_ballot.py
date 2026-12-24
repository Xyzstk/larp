"""Exercise the two-wave ballot in the replacement without a GPU or a dump."""

import operator
import re
import unittest
from pathlib import Path


SHADER = Path(__file__).resolve().parents[2] / "shaders/replace/f0c91b4d2578f5bf.compute.hlsl"


def ballot_program(source):
    """Read the scalar dependency chain of the ballot, failing on unknown operations."""
    definitions = dict(re.findall(r"(?:uint|bool) (v\d+) = ([^;]+);", source))
    operations = {
        "+": operator.add, "&": operator.and_, "<<": operator.lshift,
        ">>": operator.rshift, "==": operator.eq, "!=": operator.ne,
    }

    def compile_value(name):
        if name.endswith("u"):
            return lambda state: int(name[:-1])
        expr = definitions[name]
        if expr == "WaveGetLaneIndex()":
            return lambda state: state["lane"]
        if expr == "WaveReadLaneFirst(v8)":
            return lambda state: state["v8"]
        if match := re.fullmatch(r"lds\[(v\d+)\]", expr):
            index = compile_value(match[1])
            return lambda state: state["lds"][index(state)]
        if match := re.fullmatch(r"countbits\((v\d+)\)", expr):
            value = compile_value(match[1])
            return lambda state: bin(value(state)).count("1")
        if match := re.fullmatch(r"(v\d+) \? (\d+u) : (\d+u)", expr):
            cond, yes, no = map(compile_value, match.groups())
            return lambda state: yes(state) if cond(state) else no(state)
        a, op, b = expr.split()
        left, right = compile_value(a), compile_value(b)
        evaluate = operations[op]
        return lambda state: evaluate(left(state), right(state))

    store = re.search(r"lds\[(v\d+)\] = v172\.x;", source)
    if not store:
        raise AssertionError("missing shared store of the 32-bit ballot")
    return tuple(map(compile_value, ("v7", "v11", store[1], "v180", "v181", "v184", "v185")))


class ComputeBallotTests(unittest.TestCase):
    def test_wave_orders_and_group_decision(self):
        source = " ".join(SHADER.read_text(encoding="utf-8").split())
        self.assertIn("[WaveSize(32)] [numthreads(64, 1, 1)]", source)
        self.assertIn("if (tid.x == 0u) lds[2u] = 0u; GroupMemoryBarrierWithGroupSync();", source)
        self.assertIn("InterlockedAdd(lds[2u], v7, v8); uint v9 = WaveReadLaneFirst(v8);", source)
        self.assertIn("uint4 v172 = WaveActiveBallot(v97);", source)
        self.assertIn("= v172.x; GroupMemoryBarrierWithGroupSync();", source)
        self.assertIn("= lds[v177]; GroupMemoryBarrierWithGroupSync();", source)
        self.assertIn("if (v185) {", source)
        increment, logical, slot, low, high, count, active = ballot_program(source)
        # The reference group consists of 64 logical lanes. Each wave claims 32
        # consecutive lanes, irrespective of which physical wave arrives first.
        cases = {0, (1 << 64) - 1, (1 << 31) | (1 << 32)}
        cases.update(1 << i for i in range(64))
        cases.update(((1 << a) - 1) | (((1 << b) - 1) << 32)
                     for a in range(33) for b in range(33))
        for order in ((0, 1), (1, 0)):
            lanes = []
            counter = 0
            for wave in order:
                base = counter
                for lane in range(32):
                    state = {"lane": lane, "v8": base}
                    self.assertEqual(increment(state), 32 if lane == 0 else 0)
                    counter += increment(state)
                    self.assertEqual(logical(state), len(lanes))
                    self.assertEqual(slot(state), len(lanes) // 32)
                    lanes.append((wave, state))
            for mask in cases:
                words = (mask & 0xffffffff, mask >> 32)
                shared = [None, None]
                for wave, state in lanes:
                    shared[slot(state)] = words[wave]
                for _, state in lanes:
                    state["lds"] = shared
                    self.assertEqual((low(state), high(state)), (words[order[0]], words[order[1]]))
                    self.assertEqual(count(state), bin(mask).count("1"))
                    self.assertEqual(active(state), bool(mask))
