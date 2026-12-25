# Windows release PGO candidates

The ordinary release and development profiles are unchanged. This optional
tool builds a controlled native Windows MSVC experiment using the existing
orderly-shutdown training hook. The matched baseline and PGO use build use
the same x86-64-v3 target, LTO setting, codegen units, feature set, source,
Cargo.lock and exact selected Rust/LLVM toolchain. Fat LTO is an explicit
experimental choice, not a change to the default release profile.

## Prepare and train

From a clean committed checkout with all dependencies available offline,
Rust's x86_64-pc-windows-msvc toolchain, llvm-tools, SDK and usual LARP
build prerequisites installed:

```powershell
py tools/pgo_windows.py generate --session E:\Work\LARP\Temp\pgo-trial-01 --toolchain stable --lto fat --codegen-units 1
```

The session directory must be new and outside the source checkout. This
builds the instrumented runtime into its own target directory and writes a
receipt beside the standalone candidate executable. It does not open the
game, alter the normal dev target, or acquire a driver cache. For a real
trial use an isolated, complete runtime installation with its usual SDK/DLL
dependencies, verify the copied candidate's SHA-256, and set
`LLVM_PROFILE_FILE` only for that training session. Never use an
instrumented executable as a normal release.

Collect distinct workloads with fresh profile names, e.g.
`<session>\raw\startup-%p-%m.profraw`,
`<session>\raw\city-%p-%m.profraw`,
`<session>\raw\drive-%p-%m.profraw`. Close each run normally so the existing
MSVC training hook writes its counters. Do not copy a live profile or use a
profile from a different executable. Choose representative scenes/settings
(including the low-memory target if that is the experiment); note the exact
scene, route, preset, cap, duration, warm-cache policy and machine. These
are manually reported workloads, not automatically verified gameplay.

Create a JSON ledger of the exact resulting filenames, one row per selected
raw file:

```json
[
  {"file": "city-1234-example.profraw", "scene": "city route, 60s",
   "settings": "Series S, 1440p, 4096/2000 MiB, FG off, same saved route"},
  {"file": "drive-5678-example.profraw", "scene": "driving route, 60s",
   "settings": "Series S, 1440p, 4096/2000 MiB, FG off, same saved route"}
]
```

The filename examples are placeholders: use only the real finalized raw
files from the session. The tool rejects aliases/hardlinks of the same physical file and checks paths, sizes and hashes,
validates that the merged profile is nonempty and readable by the precise
toolchain's llvm-profdata, and refuses changed source/compiler/profile
inputs. Readability alone is not evidence that profile coverage is
representative. Record the workload separately; do not copy donor profdata.

```powershell
py tools/pgo_windows.py merge --session E:\Work\LARP\Temp\pgo-trial-01 --workloads E:\Work\LARP\Temp\pgo-trial-01\ledger.json
py tools/pgo_windows.py build --session E:\Work\LARP\Temp\pgo-trial-01 --mode baseline
py tools/pgo_windows.py build --session E:\Work\LARP\Temp\pgo-trial-01 --mode use
```

Each phase uses a fresh private target directory; a failed build requires a new session. Kept build logs are local and may contain paths or build output. Known incompatible profile diagnostics prevent use artifact publication; review all warnings and profile coverage manually. The output receipts record
exact artifact SHA-256, compiler versions/binary hashes, source, flags and
profile hash; a failed check does not publish an approved candidate. Do
not reuse a session after source/toolchain change or train on the baseline
or PGO-use binary. The script intentionally cleans conflicting inherited
rustflags and release-profile overrides only in its child environment.
The exact hashed Cargo executable is invoked directly. The receipt also
fingerprints the inherited effective environment (values are not recorded)
and direct Cargo configuration files in the checkout, ancestor directories,
and Cargo home, including absence. Use the same shell and build environment
throughout; changes are rejected. This is not a hermetic toolchain: keep
external linker/SDK components, transitive configuration, dependency cache
and build-script file inputs fixed manually; their contents are not
individually fingerprinted. Required SDK/runtime components still follow
the normal build rules.
No downloads, game launch, install/packaging, cache or driver-state changes
are performed by this tool. Existing source/toolchain/profile identity is
a compatibility guard in a cooperative private session, not authentication
against arbitrary changes by another local writer.

## Measure before promotion

Run at least three alternating matched baseline/use pairs on the same
hardware and driver, same scene, settings, cache warmup and game version.
Report AVG, 1% lows, p95/p99/max frametime, relevant CPU-preparation zones
and shader/PSO cache state. If evaluating fat versus thin LTO too, use a
separate matched control with the same codegen units and no PGO. Do not
attribute all differences to PGO when LTO/flags also differ. Keep the
default release untouched until the results and platform tests justify a
promotion. The generated artifacts and raw profiles are local only.

Mocked workflow tests: `python tools/pgo_windows_tests/test_pgo_windows.py`. They do not
invoke Cargo, LLVM or a game.
