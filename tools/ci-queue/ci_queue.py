#!/usr/bin/env python3
"""Show what waits in the CI queue of a repository and which runs may be spare.

Read-only: it lists, it never cancels. Needs Python 3.9+ and a signed-in `gh`.
"""

import argparse
import json
import subprocess
import sys
from datetime import datetime, timezone


def gh(*args):
    done = subprocess.run(["gh", "api", *args], capture_output=True, text=True, encoding="utf-8")
    if done.returncode:
        raise RuntimeError(done.stderr.strip() or "gh failed")
    return done.stdout


def fetch(repo):
    # A run that starts between the two queries is in both: the later answer counts.
    runs = {}
    for status in ("queued", "in_progress"):
        text = gh("--paginate", f"repos/{repo}/actions/runs?status={status}&per_page=100",
                  "--jq", ".workflow_runs[] | {id, name, event, status, head_branch, head_sha, created_at, actor: .actor.login}")
        for line in text.splitlines():
            if line:
                run = json.loads(line)
                runs[run["id"]] = run
    text = gh("--paginate", f"repos/{repo}/pulls?state=open&per_page=100", "--jq", ".[] | {number, sha: .head.sha}")
    heads = {}
    for line in text.splitlines():
        if line:
            pr = json.loads(line)
            heads[pr["sha"]] = pr["number"]
    return list(runs.values()), heads


def note(run, runs, heads):
    """Why a waiting run may be spare, or an empty text. A hint to look at, not a verdict."""
    if run["event"] == "merge_group" or run["status"] != "queued":
        return ""
    twin = any(o["id"] != run["id"] and o["head_sha"] == run["head_sha"] and o["name"] == run["name"]
               and o["event"] == "pull_request" for o in runs)
    if run["event"] == "workflow_dispatch" and twin:
        return "same commit as a pull request run"
    if run["event"] == "pull_request" and run["head_sha"] not in heads:
        return "not the head of an open pull request"
    return ""


def table(runs, heads, now):
    out = ["| Waits | State | Event | PR | Branch | Started by | Run | Note |", "|---|---|---|---|---|---|---|---|"]
    for r in sorted(runs, key=lambda r: r["created_at"]):
        since = datetime.fromisoformat(r["created_at"].replace("Z", "+00:00"))
        minutes = int((now - since).total_seconds() // 60)
        pr = heads.get(r["head_sha"])
        out.append(f"| {minutes // 60}:{minutes % 60:02} | {r['status']} | {r['event']} | {pr or ''} | {r['head_branch']} | {r['actor']} | {r['id']} | {note(r, runs, heads)} |")
    waiting = [r for r in runs if r["status"] == "queued"]
    spare = sum(bool(note(r, runs, heads)) for r in waiting)
    return "\n".join([f"{len(waiting)} waiting, {len(runs) - len(waiting)} running, {spare} may be spare", "", *out])


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("repo", help="owner/name")
    ap.add_argument("--workflow", default="CI", help="name of the workflow (default: CI)")
    a = ap.parse_args(argv)
    try:
        runs, heads = fetch(a.repo)
    except (OSError, RuntimeError) as e:
        print(f"cannot read the queue: {e}", file=sys.stderr)
        return 2
    print(table([r for r in runs if r["name"] == a.workflow], heads, datetime.now(timezone.utc)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
