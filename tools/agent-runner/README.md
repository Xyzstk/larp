# Build, check, and launch LARP

This standalone runner was originally written by Tevan Carrell and is ported
from the preserved `pr/1987` ref (source revision `059e3933007020f44bf47b90d8e48d3980619b35`).

Run these commands from the checkout root with Python 3.10+ and the Rust
toolchain in `rust-toolchain.toml`.

```sh
python tools/agent-runner/run.py doctor
python tools/agent-runner/run.py check
python -B -m unittest discover -s tools/agent-runner
```

The default check runs the portable Rust crates with the lockfile. On native
Windows, `check windows` runs the workspace suite, `check dxil` runs the
synthetic disassembly test with `dxc` on PATH, and `check gpu` dispatches
synthetic shaders on a D3D12 device with Shader Model 6.6. Each suite runs
independently.

On Windows, install the MSVC C++ toolchain and Windows SDK, and provide
dxc.exe on PATH for the check dxil suite. Run
`python tools/agent-runner/run.py build` for a locked release build. Append
`--profile diag` for diagnostics, or `--profile local-fast` for quick rebuilds
while you try edits. With cargo-xwin and LLVM configured on Linux,
use `build --xwin`.

```sh
python tools/agent-runner/run.py smoke --binary /outside/runtime/larp.exe
python tools/agent-runner/run.py run --binary /outside/runtime/larp.exe --title /outside/input/title.exe --state /outside/state
```

`smoke` executes the supplied launcher and optional runner to check CLI
startup. An optional `--title` adds PE import inspection. Use a launcher and
runner you trust. The wrapper does not sandbox either executable.
`run` explicitly executes the supplied title, with cache and save directories
under `--state`. Use the same state path to reuse caches or separate state paths
for independent runs. Add `--capture-dir` with a fresh path to enable capture.
Both commands start the child in the resolved launcher directory. Use a
launcher installed in a directory you trust, with a separate directory for
`--state`. Keep title inputs, state, and captures outside the checkout.

For Wine, add `--runner /path/to/wine` for an already configured runtime using
the standard `Z:` host mapping. Repeat `--runner` for arguments, using
`--runner=VALUE` when the value begins with a dash. The wrapper forwards
platform settings such as `PATH` and Wine configuration.

Both commands start with inherited `LARP_*` variables cleared. For `run`,
the wrapper sets the cache and data paths, sets `LARP_SAFE_MODE=0` so that a
start after a crash does not wait for an answer, and enables capture when
`--capture-dir` is present. Supply `--shader-replace PATH` to select a
replacement shader directory explicitly. Builds under `target/` otherwise
use `target/shader-replace/` if it exists. Packaged builds use the
launcher's default shader lookup.
