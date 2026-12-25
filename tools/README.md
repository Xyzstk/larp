# Tools

What the repository has for players, testers and developers. Each folder's README has the details.

## For players: built into `larp.exe`

Run them from the `Larp` folder, as `bin\larp.exe <command>`. `--help` after a command lists its options.

| Command | What it does |
|---|---|
| `doctor` | Checks that the replacement shaders are found, and says how to fix it if not |
| `recommend` | Shows the settings that suit your PC beside what is set now; changes nothing without `--apply` |
| `gpu-report` | Prints what your card and driver can do, for a support question |
| `zip-logs` | Packs the latest logs and settings for a bug report |
| `check-files` | Names game files (`.rpf`) that are missing, cut off or partly zeros after an interrupted copy, and says what to do; only reads them |
| `startup-report` | Shows where the time of the last start went |
| `saves` | Finds, checks and backs up your saves |
| `nv-profile` | NVIDIA on Windows: shows or sets the shader heap and the driver's shader cache |
| `tdr` | Windows: shows or sets how long the card may take before Windows resets it |

All commands: [CLI & Environment Variables](../docs/environment-variables.md).

## Bug reports

| Tool | What it does |
|---|---|
| [report-triage](report-triage/README.md) | Summarises a player's report ZIP: PC, settings, crashes by cause, warnings |
| [caps-probe](caps-probe/README.md) | Asks a card directly which Direct3D 12 features it has, when LARP says it is not supported |

## Speed and picture

| Tool | What it does |
|---|---|
| [frame-report](frame-report/README.md) | Compares frame times of two runs, reads zone traces, and checks that the tools for a capture are there |
| [queue-report](queue-report/README.md) | Shows when work was recorded and when the card ran it |
| [measure](measure/ANALYZE.md) | Turns a measurement run into a report without private data, and compares two; also samples memory on [Windows](measure/MEMORY_PRESSURE.md) and [Linux](measure/MEMORY_PRESSURE_LINUX.md), and the use of the graphics card on Windows (`sample_gpu.py`) |
| [frame-compare](frame-compare/README.md) | Compares two folders of screenshots |
| [indirect-report](indirect-report/README.md) | Decodes the arguments of indirect draws from a GPU capture |
| [descriptor_locks.rs](descriptor_locks.rs) | Benchmark of the locks around descriptor writes |

## Building and checking

| Tool | What it does |
|---|---|
| [agent-runner](agent-runner/README.md) | Builds, checks and starts LARP from a source checkout |
| [build-windows-x86-64-v3.ps1](build-windows-x86-64-v3.ps1) | Builds `larp.exe` for processors without AVX-512 |
| [audio-tests](audio-tests/README.md) | Runs the audio tests on Linux and macOS |
| [input-tables](input-tables/README.md) | Rebuilds or checks the input tables from your own copy of the title |
| [shader_replacement_audit](shader_replacement_audit/README.md) | Compares the replacement shaders of two packages |

## Reviews, CI and releases

| Tool | What it does |
|---|---|
| [pr-groups](pr-groups/README.md) | Finds open pull requests that should be reviewed together |
| [ci-queue](ci-queue/README.md) | Shows what waits in the CI queue and which runs may be spare |
| [markdown-xml](markdown-xml/README.md) | Finds characters that break the feed of the release notes |
| [release](release/) | Checks and repairs file permissions in a Linux release ZIP |

## Elsewhere

Not part of LARP, not tested or supported by us, and not needed to play.

| Project | What it is |
|---|---|
| [RPFPackLib](https://github.com/Nenkai/RPFPackLib) | A C# library that documents the layout of RPF9 archives (MIT). It comes without keys, and we do not help with getting any. Its author does not want it used by AI tools |

## Adding a tool

Give it a folder with a README and tests named `test_*.py`, which CI runs, and add a row here. Prefer the Python
standard library. Never commit files of the title, binaries, keys or a player's logs.
