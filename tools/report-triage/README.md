# Read a player's bug report

Summarises the ZIP that `larp zip-logs` or the launcher's *Collect logs for a bug report* makes: build, PC,
settings, crashes grouped by cause (with the known cause and what helps, where LARP noted them), frame rates and
the most frequent warnings.

```sh
python tools/report-triage/report_triage.py larp-report.zip
```

An unpacked folder works too. Python 3.9 or newer, standard library only. Nothing is unpacked to disk, memory
dumps are skipped, and user names in paths are left out. The scan is capped at 32 selected files, 1 GiB of
uncompressed data and 256 MiB of retained text; larger reports are refused. Read the output before you post it: it is
still made from someone's private files.

Tests: `python -m unittest discover -s tools/report-triage`
