# What waits in the CI queue

Lists the waiting and running CI runs, oldest first, with their pull request and who started them. It notes runs
that may be spare: one started by hand on a commit that a pull request run tests as well, or one whose commit is
no longer the head of an open pull request. The notes are hints to look at. The tool never cancels anything.

```sh
python tools/ci-queue/ci_queue.py OWNER/REPO
```

Python 3.9 or newer and a signed-in `gh`.

Tests: `python -m unittest discover -s tools/ci-queue`
