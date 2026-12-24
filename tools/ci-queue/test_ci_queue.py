import json
import unittest
from datetime import datetime, timezone
from unittest import mock

import ci_queue as q


def run(id, event="pull_request", sha="a", status="queued", at="2026-01-01T00:00:00Z"):
    return {"id": id, "name": "CI", "event": event, "status": status, "head_branch": "b",
            "head_sha": sha, "created_at": at, "actor": "someone"}


class CiQueue(unittest.TestCase):
    def test_a_run_that_starts_between_the_queries_counts_once_as_running(self):
        def gh(*args):
            if "status=queued" in args[1]:
                return "\n".join(json.dumps(run(i)) for i in (1, 2))
            if "status=in_progress" in args[1]:
                return json.dumps(run(1, status="in_progress")) + "\n"
            return json.dumps({"number": 7, "sha": "a"})
        with mock.patch.object(q, "gh", gh):
            runs, heads = q.fetch("owner/name")
        self.assertEqual({r["id"]: r["status"] for r in runs}, {1: "in_progress", 2: "queued"})
        self.assertEqual(len(runs), 2)
        self.assertEqual(heads, {"a": 7})

    def test_notes(self):
        heads = {"a": 7}
        ours, twin, old = run(1), run(2, "workflow_dispatch"), run(3, sha="gone")
        alone, merge = run(4, "workflow_dispatch", sha="other"), run(5, "merge_group", sha="gone")
        running = run(6, sha="gone", status="in_progress")
        runs = [ours, twin, old, alone, merge, running]
        self.assertEqual([bool(q.note(r, runs, heads)) for r in runs], [False, True, True, False, False, False])

    def test_table_counts_and_puts_the_oldest_first(self):
        runs = [run(11, at="2026-01-01T01:30:00Z"), run(22), run(33, status="in_progress", at="2026-01-01T01:00:00Z")]
        got = q.table(runs, {"a": 7}, datetime(2026, 1, 1, 2, 5, tzinfo=timezone.utc))
        self.assertTrue(got.startswith("2 waiting, 1 running, 0 may be spare"))
        self.assertIn("| 2:05 | queued | pull_request | 7 |", got)
        self.assertLess(got.index("| 22 |"), got.index("| 11 |"))


if __name__ == "__main__":
    unittest.main()
