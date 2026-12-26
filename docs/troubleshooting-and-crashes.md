# Troubleshooting, Exit Codes & Crash Address Self-Diagnosis

Use this guide to diagnose any startup error, exit code, or mid-game crash in seconds using `Larp\logs\play.log` and `Larp\data\7952987A\crashes.log`.

---

## 1. Quick Exit Code Lookup Table

| Exit Code (Decimal) | Hex Code | Meaning | Primary Fix |
|---|---|---|---|
| **`-2005270523`** | `0x887A0005` | `DXGI_ERROR_DEVICE_REMOVED` (GPU hung / driver reset) | **NVIDIA:** Run `larp.exe nv-profile --mb 2048` (or `1024`) as Admin.<br>**AMD / Low VRAM:** Use `series-s.cmd`, lower Texture Detail in `F10`, delete `Larp\cache`; leave `stream_budget` at default on 6–8 GB cards (or pin to `2500` on 10–12 GB cards only if VRAM fills — never below the automatic value, see `+0x2279daa` in section 3). |
| **`-2005270522`** | `0x887A0006` | `DXGI_ERROR_DEVICE_HUNG` | See section 2A. Include the removal reason and DRED output from `play.log` when reporting the hang. |
| **`-1073741819`** | `0xC0000005` | Access violation | Check the unhandled exception in `crashes.log`. For `amdxc64.dll` during shader compilation on Windows Radeon, see section 2B. For `larp-image-…dll+0x56edab` reading `0xe` on Windows, see section 2F. |
| **`-1073740791`** | `0xC0000409` | Fast-fail / abort (several possible causes; see section 2C) | Read the last relevant diagnostic in `play.log` or `crashes.log`; the exit code alone does not identify the cause. |
| **`-1073741515`** | `0xC0000135` | Windows could not find a DLL that `larp.exe` needs to start | Install the [Microsoft Visual C++ 2015-2022 Redistributable (x64)](https://aka.ms/vs/17/release/vc_redist.x64.exe), then start Larp again. Restart Windows only if the installer asks. Don't download single DLL files from other sites. If it still happens, start `series-s.cmd` or `series-x.cmd` from a complete FULL package instead of a third-party launcher, and say in your report whether that works. |
| **`78`** | `0x4E` | larp's own stop: the GPU lacks a capability larp needs (`host device: unsupported GPU` in `play.log`). Either it does not support mesh shaders (SM 6.6), or it has no DirectX ray tracing. A GPU without `SV_Barycentrics` is not stopped: larp emulates them (`LARP_EMULATE_BARYCENTRICS`), and the line names them only when that is turned off | Not supported (see the GTX 10-Series entry in section 4). If the log line names mesh shaders, nothing bypasses it: there is no fallback. If it names `SV_Barycentrics`, remove `LARP_EMULATE_BARYCENTRICS=0`. Only for the ray tracing stop does `LARP_ALLOW_NO_RT=1` run anyway; expect a crash in 3D scenes. Under Wine/Proton these answers come from vkd3d-proton: keep it and the Vulkan driver current, and check `VKD3D_CONFIG` for `nodxr`. `host device: no usable D3D12 device` means no adapter could be used at all (the reason is in brackets, e.g. no enhanced barriers): update the GPU driver, run on the discrete GPU, and keep the `Larp\bin\D3D12\D3D12Core.dll` the package ships. `host device: the D3D12 device was made, but ... failed` names a setup step (a queue, fence or event) and its HRESULT: that is no missing feature; update the driver, and report it with `play.log` if it repeats. When `LARP_LOG` filters error-level events, the fatal refusal is printed directly to stderr rather than being dropped. |
| **`-2147483645`** | `0x80000003` | Engine breakpoint / assertion (`int3`) | Check the `+0x...` offset in `Larp\data\7952987A\crashes.log` against **Section 3** below! (Usually missing `ttdb_graphics.ttpf` or custom `resolution` in `settings.ini`). |
| **`-805306369`** | `0xCFFFFFFF` | Windows ended `larp.exe` after it stopped responding ("larp.exe is not responding" closed, by you or by Windows): a **hang**, not a crash, so there is no crash address | Before closing the window, wait about 30 s: if the title's own watchdog ends it first, the exit is `0x80000003` at `+0x2215c35`/`+0x23cf683` (section 3), and with `set LARP_STACKS_AT_KILL=1` `play.log` shows what every thread was stuck on. Report with `larp zip-logs`, the last lines of `play.log`, what you were doing, and whether sound kept playing. |

---

## Safe Mode (Crash Recovery)

Use Safe Mode for a title that crashes or hangs at startup, in the menu, or soon after loading, before deleting `Larp\cache` or reporting the crash. It starts the same title with the optional pieces that are the usual suspects turned off and with conservative memory budgets, so a crash caused by one of them can be told from one this PC cannot run at all.

### What it turns off

| Override | Effect |
|---|---|
| `LARP_NO_MODS=1` | No `.dll` / `.asi` mods from `mods\`. |
| `LARP_MFG_UNLOCKER=0`, `LARP_MFG_UNLOCKER_DLL=` | The MFG Unlocker loader is not asked for and no external DLL is named. Safe Mode suppresses larp's own mod/MFG loading, **not every third-party DLL Windows can load**: a `winmm.dll` proxy beside `larp.exe` can still be loaded by NVIDIA's API even with the mod loader off. Remove that file if it is the suspect. |
| `LARP_FRAME_GENERATION=off` | No generated frames, so the frame-generation path is not used. |
| `LARP_STAGING_CARD_CAP=0` | Restore uncapped card-mapped staging and normal idle retirement for crash recovery. |
| `LARP_DISPLAY_MODE=windowed` | A normal window instead of borderless or fullscreen. |
| `LARP_PIPELINE_CACHE_DIR=<cache>\safe-pipelines` | A separate pipeline cache. A stale or corrupt normal `cache\pipelines` is not read, and the normal one is not changed. |
| `LARP_DRIVER_CACHE_FILL=0` | No speculative background pipeline creation to refill the driver cache, including recovery with the normal pipeline cache. |

When the command line does not give them, Safe Mode also uses a **2000 MB** stream budget, a **4096 MB** card budget and **Series S**. Budgets and a console passed on the command line are kept. A start made safe only by the crash marker (below) keeps the budgets and console a normal start would have, and the normal pipeline cache (with `LARP_WARM_MANIFEST=0`, so the normal warm manifest is left untouched), unless Safe Mode is also asked for or `--safe-strict` is used: a stream budget this low stops the title in its streaming deadlock check, which would leave the marker again and make every start a Safe Mode crash.

`--safe-strict` (`LARP_SAFE_STRICT=1`) adds:

| Override | Effect |
|---|---|
| `LARP_UPSCALER=off` | The title's own upscaler path; no DLSS/FSR/DittoSR. |
| `LARP_SHADER_REPLACE=0` | Every shader as translated; no replacement shaders. |

`LARP_AGILITY=0` is **not** part of strict: the Agility SDK runtime is chosen before the command line is read. Set `LARP_AGILITY=0` in the environment yourself if you need to bisect a device removal on Windows' own D3D12 runtime.

The first Safe Mode start compiles pipelines again, because its cache starts empty. Later Safe Mode starts reuse it.

`larp run` also remembers an unclean end across starts. Before it loads mods and starts the title, it writes `<cache>\safe-mode.marker` with the title executable's path, size and modification time, and removes it when the run returns. If the process is killed, the next start of that same executable asks how to recover: **Start normally** is the default, while **Start in Safe Mode** applies the existing overrides for this launch only. Closing the Windows dialog starts normally. On Linux/Proton, the supported launcher runs the Windows executable under Proton; it does not invoke kdialog or zenity. The Win32 recovery dialog appears only if Wine exposes a visible interactive window station. If it does not, launch continues normally without waiting. Native non-Windows builds currently default to normal launch without a desktop or terminal prompt. Explicit `--safe`, `--safe-strict`, `LARP_SAFE_MODE=1` and `LARP_SAFE_STRICT=1` still request Safe Mode without another prompt; `LARP_SAFE_MODE=0` refuses marker-triggered recovery. A start that finds such a marker writes one `safe mode: ...` line to `play.log` saying whether the choice was offered and how the start went on: `recovery choice: start normally`, `recovery choice: start in Safe Mode (this launch only)`, the dialog cancelled or closed, no visible interactive window station, Safe Mode asked for explicitly, or `LARP_SAFE_MODE=0`. A start after a clean exit writes no such line. The marker is written atomically with a unique run identifier. A sidecar file lock, taken without waiting, gives one live run per cache the marker: the run holds it from the recovery check through the prompt and its own marker until it exits, and the operating system releases it if the process dies. Another start that uses the same cache while the lock is held skips crash recovery for that start: it logs one line, shows no prompt, writes or removes no marker, and starts normally without waiting. Its own crash is then not recorded. A run that crashed keeps the lock until its process has ended, which includes the time its memory dump is being written: a start made in that time skips recovery the same way, and the crash is offered on the first start after that process is gone. Clean shutdown removes only the marker belonging to that run, never a replacement from another run. A rebuilt or updated title has a different identity, so an old marker is cleared and the launch is normal. A truncated or corrupt marker is treated as absent and cleared, never as a crash.

### How to run it

- In a shell, from the `Larp` folder:
  ```powershell
  & bin\larp.exe run "<game_exe>" --execute --safe
  # or the stricter one:
  & bin\larp.exe run "<game_exe>" --execute --safe-strict
  ```
- With the launchers: **`6-Play-Safe-Mode.bat`** runs normally first and, if that exits non-zero, runs once more with `LARP_SAFE_MODE=1`. It prints both log paths.
- From any launcher or script, set `LARP_SAFE_MODE=1` (or `LARP_SAFE_STRICT=1`) before `larp.exe run`.

Every override, its reason, and the budgets and console in effect are printed at the top of the run and written to `logs\play.log`, starting with `SAFE MODE`. If the title still crashes in Safe Mode, the log and the crash address are what to report:

1. Attach `logs\play.log` (or `bin\larp.exe zip-logs`), including the `SAFE MODE` lines.
2. Say whether it was `--safe` or `--safe-strict`, and whether the normal start crashed differently.
3. From `data\<title id>\crashes.log`, include the `#0` line with the `+0x...` offset (see section 3 below).

---

## 2. Detailed Fixes for Common Errors

### A. Device removed (`0x887A0005`) or device hung (`0x887A0006`)
- **On NVIDIA GPUs:** Almost always caused by NVIDIA's default **512 MiB shader heap** filling up once ~2,200+ ray-tracing/compute pipelines are loaded right after the loading screen.
  - **Fix:** Open **PowerShell as Administrator** and run one command:
    ```powershell
    & "C:\path\to\Larp\bin\larp.exe" nv-profile --mb 2048
    ```
    *(Use `--mb 1024` on cards with 10 GB or less.)* Verify it applied by running `& "C:\path\to\Larp\bin\larp.exe" nv-profile`.
  - Make sure **Resizable BAR** is enabled in BIOS and Windows **Hardware-Accelerated GPU Scheduling (HAGS)** is on.
- **NVIDIA, removal minutes into play with the shader heap already set:** the log line `no breadcrumbs (... 0x887A0004)` in older builds is *not* the reason (it only means device-removed data was off); the reason is the `0x887A0005` after it. To find which part of the layer goes with the removal, run one change at a time from a `cmd` window in the `Larp` folder, each until it crashes or clearly outlasts the usual time:
  1. Enable `LARP_D3D12_DRED=1` and confirm that `play.log` says `device-removed data on`. Attach that log, including the submission count, breadcrumbs and any fault address. If the breadcrumbs are `[]` and no address is reported, the cause is still unknown. On NVIDIA, include the shader heap size reported at startup.
  2. `set LARP_BYTE_VIEWS=0` — buffer views by element instead of the 1.620 byte-offset views.
  3. `set LARP_SHADER_REPLACE=0` — no replacement shaders (first start rebuilds the affected pipelines).
  Then `series-s.cmd`. The first switch that makes the removal go away names the suspect. The log also names Windows' TDR settings (`TdrLevel`, `TdrDelay`, `TdrDdiDelay`), and warns when a GPU hang would freeze the PC or blue-screen it instead of ending the run with a device removal.
- **`play.log` gives the reason as `0x887A0007` (device reset), on any card:** Windows reset the graphics card. Another program's work may have caused the reset, but the code alone does not identify the cause. The game, another program, or the display driver may be involved.
  - Close what else uses the card: web browser, video player, screen recorder, overlays, the card maker's own app, tuning tools. Take back any overclock, and update or reinstall the display driver.
  - Open Windows' Event Viewer > Windows Logs > System and look at the time of the crash. A `Display` event 4101 says that the display driver stopped answering.
  - If it happens again, attach `zip-logs` and say which programs were open. The log shows what the game had on the card at that moment.
- **Intel Arc B570/B580 (`0x887A0006`):** Reports in [#2246](https://github.com/larpcity/larp/issues/2246) distinguish two failure paths.
  With RT off, DRED reports page faults during indirect mesh, copy, or compute work, including faults inside freed placed-buffer memory. With RT on, a separate failure can stop in an inline RayQuery compute dispatch.
  A separate Intel Xe2 shader-correctness change is proposed in [#4533](https://github.com/larpcity/larp/pull/4533): a TGSM-only LDS fence, safer constant-selector permutation lowering, and an Intel-specific shader-cache key. It does not claim to fix the RT-off placed-buffer lifetime fault described here.
  A community B580 v4.1 build reduced the frequency of failures, but its B570 bisect reproduced page faults within roughly 1.5–3 minutes when individual command-memory, list-cut, per-list-allocation, or mesh-rest guards were disabled; a run with the guards enabled still faulted. These are mitigations, not a confirmed root fix, and those switches are specific to that community build.
  Set `LARP_D3D12_DRED=1`, test RT on and off separately, and attach `zip-logs` with the GPU, driver, build, and RT state. Intel's DRED runtime may return `PageFaultVA` without its top 16 bits; current LARP logs show the raw address and its sign-extended `(read as ...)` form.
- **Intel Arc frame generation & OptiScaler / XeFG ([#5521](https://github.com/larpcity/larp/issues/5521)):**
  - Larp's DLSS Super Resolution and DLSS Frame Generation paths require NVIDIA NGX (`_nvngx.dll` / `nvngx.dll`), which is not available on Intel Arc. Because no DLSS-G inputs are produced on Arc, OptiScaler's DLSS-G → XeFG route generates no frames (`DLSS not there: no NGX core` in `play.log`).
  - Use the built-in **FSR** or **MVFG** frame generators (`frame_generator = fsr` or `mvfg`) with `upscaler = fsr` instead.
  - On Arc B580, scenes are typically draw-call bound rather than fill-rate bound, and overly aggressive LOD reductions (e.g. `object_detail_distance 0.5` + `small_cull_threshold 2` + `grass_lod 0.25`) have been observed to worsen frame pacing and trigger `igfxnd` driver resets.
- **On AMD GPUs (e.g., RX 6700 XT / 6900 XT / 7000 / 9000):**
  - Launch with **`series-s.cmd`** first (Series X mode allocates significantly larger heaps and ray-tracing pools).
  - Delete `Larp\cache` after updating drivers or `larp.exe`.
  - In `options.ini`, leave `stream_budget` unset on 8 GB cards (in `options.ini` and, if you use F10's new look (Menu style = new), Memory → Memory budgets → Streaming budget = default; automatic there — see the [setup guide](setup-and-quickstart.md)'s table) to prevent VRAM eviction hangs during world entry; on 10 GB cards leave it unset first and check the `streamed memory:` line in `play.log` (pin to `2500` only if VRAM fills); on 12 GB cards use the 12 GB row in the [setup guide](setup-and-quickstart.md) (`3000` when using Series X). A manual value replaces the automatic one: it can lower the title's budget but never raise it (below the automatic value it pins lower; above it, it gives back the withheld memory). That automatic value is the sane default on 8 GB, not yet measured there — if you see trouble with it unset, report it rather than assuming your config is wrong.
  - **Removed a few seconds after entering the world, every run (`0x887A0006`):** set `LARP_NO_LIVE_QUADS=all` (off by default) to translate the pixel shaders that triggered this in another form (#353). The log says so at start: `shader translation: killed pixels leave at the kill, not with their quad`; without the variable that line is not there. The first start after updating translates the shaders and recompiles most pipelines once.
- **Which D3D12 runtime runs:** larp.exe asks Windows for the Agility SDK runtime in `bin\D3D12\` (1.620). If that `D3D12Core.dll` is missing, or is another version, larp uses Windows' own runtime or the file's version, and says so in the log (`D3D12 runtime: asking Windows for SDK version ...`). To bisect a device removal, `set LARP_AGILITY=0` runs on Windows' own D3D12 runtime instead (it also turns byte-offset buffer views off).

### B. `exit -1073741819` (`0xC0000005`) on AMD RX 9060 XT / RX 9070 / RX 9070 XT
These steps apply when the unhandled exception in `crashes.log` names `amdxc64.dll` during compilation. For a title-image read at `+0x56edab`, see section 2F.

- **Cause:** AMD's `amdxc64.dll` shader compiler had two null-pointer crashes on RDNA 3/4 drivers:
  1. When a buffer's `getDimensions` size query shared a uniform heap handle with the buffer's loads.
  2. When compiling pixel shader `cad3ecfdcdcf2a7d` (breakable-glass alpha prepass).
- **Fix:**
  1. On the [Releases page](https://github.com/larpcitybackup/larp/releases), choose the newest **AMD Radeon [Test]** pre-release. Extract its Windows AMD **UPDATE** zip over your existing Larp installation, or choose **FULL** for a fresh install. See [release channels](releases.md#channels).
  2. **Delete the entire `Larp\cache` folder** (mandatory — otherwise previously cached DXIL before the translator fix will still be fed to `amdxc64.dll`!).
  3. Launch `series-s.cmd`.
  4. If a specific new shader hash still faults on an experimental AMD driver, you can skip it via `$env:LARP_LEAVE_OUT = '<16-char-hex-hash>'`.

### C. `exit -1073740791` (`(WaterTarget): no host copy of the texture; stopping`)
- **The exit code is not a diagnosis.** `0xC0000409` is shared by several termination paths. Check the last relevant diagnostics in `play.log` and `crashes.log` before changing GPU or page-file settings:
  - `(WaterTarget): no host copy of the texture; stopping` → follow the host-device and readback checks in this section.
  - `memory allocation of N bytes failed` → an allocator failure, not proof of commit exhaustion. Compare the process commit with the system commit limit under **High Memory Use: Commit and the Page File**. If the limit still has headroom, include the exact line in a report rather than assuming a larger page file or a lower `stream_budget` will help.
  - `title: aborts`, `title: calls terminate`, or `title: passed an invalid parameter` → a title-side CRT termination path; include its `from` callsite.
  - `title: exits` or `title: terminates the process` → the title requested process termination; include the logged exit code and `from` callsite.
  - `host abort (...)` → the host C runtime aborted; include the thread and stack from `crashes.log`.
  - An ERROR `unimplemented import: called`, with `larp: unimplemented import <dll>!<symbol> called` in `crashes.log` → the title called an unsupported import; include the DLL and symbol.
  - `larp: panic on thread ...` → a panic occurred in a LARP hook; include the panic message.
  - If none of these appear, attach the complete `play.log` and `crashes.log`. Do not infer VRAM or commit exhaustion from the exit code alone.
- **First check host-device initialization.** The final `WaterTarget` message means the CPU readback path has no usable host copy; by itself it does **not** prove VRAM exhaustion. Inspect the earlier startup lines in `play.log`:
  - Current builds do not start the title without a host device: they stop with exit code `78` and `host device: no usable D3D12 device (<error>)` (no adapter could be used; the error distinguishes missing enhanced-barrier support or interfaces, `D3D12_OPTIONS12.EnhancedBarriersSupported`, `ID3D12Device10` or `ID3D12GraphicsCommandList7`, from a failed `D3D12CreateDevice` call; the default-adapter fallback can report an earlier candidate's error) or `host device: the D3D12 device was made, but <step> failed` (command-queue, fence or event creation after adapter selection). Older builds logged `host device: no D3D12 device; command lists will not run` and went on. If the error points to missing capabilities, verify that your GPU meets the D3D12 requirements and update its driver.
  - `host device: skipping adapter without enhanced barriers` or `host device: skipping adapter (D3D12CreateDevice failed)` only means that candidate adapter was rejected; check whether `host device: selected high-performance adapter` appears afterward. If all enumerated candidates are skipped and the default adapter works, the log says `host device: default adapter (none picked by GPU preference)` instead, and startup continues normally.
- **If a host device was created successfully**, investigate why the texture/readback copy could not be made:
  - Scroll up above the final `ERROR` in `play.log` for a `WARN` line saying `no host texture`, which includes the creation error, resource description, and layout; include that line in bug reports.
  - **Laptops & desktop CPUs with an iGPU:** set `Larp\bin\larp.exe` to **High Performance** in **Windows Settings > System > Display > Graphics** so Windows does not route it to integrated graphics.
  - **Tight VRAM on 6–8 GB GPUs:** use **`series-s.cmd`** (not `series-x.cmd`), keep `stream_budget = default` (on cards with less than 10 GiB of dedicated VRAM, automatic sizing picks the smaller of dedicated VRAM and the process's current card budget, less 4096 MB, never below 2400 MB; never pin below the automatic value, which starves streaming and can crash at `+0x2279daa`, section 3; on 6 GB cards lower **Texture Detail** in `F10` instead), and close VRAM-heavy background apps (web browsers, Wallpaper Engine, hardware-accelerated overlays).
  - **Windows commit pressure:** press `Win+R`, run `SystemPropertiesPerformance.exe`, then open **Advanced > Virtual memory** and choose **System managed size** on an SSD with free space.

### D. `Error: no replacement shaders: none of these folders exists`
- **Cause:** The runtime could not resolve a readable replacement-shader folder beside the executable or in its Cargo build tree. An explicit `LARP_SHADER_REPLACE` value takes precedence; a custom `CARGO_TARGET_DIR` usually needs that override.
- **Fix:** Restore `Larp\bin\shader-replace\` inside the packaged executable's `bin\` directory, or set `LARP_SHADER_REPLACE` to a readable replacement folder. Run `larp.exe doctor` to see the resolved folder or, when none is found, the searched paths. For source builds, keep `target\shader-replace\` in place; with a custom `CARGO_TARGET_DIR`, point `LARP_SHADER_REPLACE` at that folder.

### E. Command Prompt Opens and Closes Immediately
- **Cause:** Either `configure.cmd` was never run (`no game-dir.txt`), `game-dir.txt` points to the wrong folder (no `game_scarlett_master.exe`), `options.ini` has an invalid value (`frame_rate` only accepts `30`, `40`, or `60`), or you double-clicked `larp.exe` directly.
- **Fix:** Run `configure.cmd` first, check `Larp\options.ini`, and run `series-s.cmd` from an open Command Prompt window to read any error message printed.
- If the [v1.2.4 Windows NVIDIA FULL launcher](https://github.com/larpcitybackup/larp/releases/tag/v1.2.4) stops with `options.ini: not an option`, check the key against the original `options.ini` from the same ZIP. For `wave_lanes = 32` or `wave_lanes = default`, put `;` at the start of that line in `Larp\options.ini`, save, and rerun the same Series S or Series X launcher.
- The [v1.3.0 Windows NVIDIA and AMD FULL launchers](https://github.com/larpcitybackup/larp/releases/tag/v1.3.0) warn `skipped, not an option of this version` and continue past an unknown key. If the window still closes, look for the next error in the open Command Prompt. An invalid value for a supported key such as `frame_rate` can still stop the launcher.
- **If the error says `options.ini: not an option: game_dir =`:** remove the `game_dir` line from `options.ini`. The launcher does not accept the game path as an `options.ini` setting; select the folder with `configure.cmd` (which writes `game-dir.txt`). When launching `larp.exe` directly, the equivalent runtime setting is the `LARP_GAME_DIR` environment variable.

### F. Title-image read at `+0x56edab` on Windows

Look for an unhandled exception at `larp-image-b99f876b74d4a77f.dll+0x56edab` reading `0xe`. Windows logs from the RX 6600, RX 9070 XT and GeForce RTX 3060 12 GB share the next two title frames, `+0x258e252` and `+0x1def3d3`. On the RX 9070 XT and RTX 3060, the startup pipeline queue had already drained. [RX 6600 report](https://github.com/larpcity/larp/issues/1618) · [RX 9070 XT logs](https://github.com/larpcity/larp/issues/2559#issuecomment-7488571634) · [RTX 3060 log](https://github.com/larpcity/larp/issues/4606)

On `v1.2.3-amd.2`, the startup message ending in `(LARP_COMPILER_GUARD=0: not)` means the guard setting is on; on later builds the guard is off unless `LARP_COMPILER_GUARD=1`, and the message ends in `(LARP_COMPILER_GUARD is on)`. It handles near-null access violations in `amdxc64.dll` while a pipeline worker is compiling. For a matching title-image read, attach the output of `bin\larp.exe zip-logs` to [tracking issue #2801](https://github.com/larpcity/larp/issues/2801) with the build commit and the point at which the crash occurred. The cause is still under investigation.

---

### G. High Memory Use: Commit and the Page File
- **Why larp's commit is so high:** Windows counts all of the graphics card's memory that larp uses in the process's commit, besides the PC memory it uses. So larp's commit is about **RAM in use + VRAM in use**: on an 8 GB card that is full, about 8 GB more than Task Manager's memory column; at 4K on a 24–32 GB card it can pass 30 GB. This is how Windows counts video memory, not a leak, and a bigger card raises it.
- **What the log says:** in builds after v1.3.1-rc.2 the once-a-minute `memory:` line in `play.log` ends with `process commit N MB; system commit N of N MB`: larp's own commit, and the whole PC's commit against its limit (RAM + page file). When the system commit reaches the limit, allocations fail and the game can crash or stop with an out-of-memory error.
- **Fix:** keep the page file at **System managed size** on an SSD with free space (`Win+R`, `SystemPropertiesPerformance.exe`, **Advanced > Virtual memory**), or at least **16 GB** on PCs with 16 GB of RAM, and close other memory-heavy apps.

### H. Title-image read of an address below `0x10000` at `+0x3de....` (a script of the game)
- **What it looks like:** `crashes.log` has an unhandled exception `0xc0000005` at `larp-image-b99f876b74d4a77f.dll+0x3de....` with `read 0x2c`, `read 0x8` or another small number, and `+0x3de2054` as the next frame. It comes while a save, a mission or a chapter loads, or shortly after.
- **Cause:** a script of the game reads through the address of something that is not there yet, or no longer: a character, a vehicle, an entry of a list.
- **Fix:** builds that know `LARP_EMPTY_READS` give the script a 0 for it, as if that memory were empty, and the game goes on. `play.log` then has a line that starts with `empty reads:`. The script does go on without what it asked for: if a mission step does not come after that line, load the last save.
- **If it still ends there:** `LARP_EMPTY_READS=0` is set, or the script did something else than read a value (it wrote, copied a whole block, or called through the address). Those are left alone, as an answer could damage the game's state. Attach the output of `bin\larp.exe zip-logs` to a report, with the mission and what you did before. A crash report that follows an answered read says so in its first lines.

## 3. Diagnosing `exit -2147483645` (`0x80000003`) by Exact Crash Offset

Whenever the game exits with **`-2147483645`**, open **`Larp\data\7952987A\crashes.log`** in Notepad and look at `#0` at the end of the file:
```text
larp: unhandled exception 0x80000003 at larp-image-b99f876b74d4a77f.dll+0x3e42541
```
Match the **`+0x...`** offset after `dll` to the table below:

### `+0x3e42541` — Crashes a Few Seconds After the Title Screen
- **Registers:** `rcx = 0x1f31873945e`, `rsi = 0xf98c39ca2f0cd62a`, `rdi = 0x29db39a8e9fc1f17`
- **Exact Cause:** Your game folder is missing **`data\ttdb\graphics\ttdb_graphics.ttpf`** (exact size **`34,411,776` bytes**). Incomplete game dumps sometimes only have `ttdb_peds.ttpf`, `ttdb_props.ttpf`, and `textures_loose.ttpf` inside `data\ttdb\` with no `graphics\` subfolder. When the game looks up a graphics texture database key while entering the world, it hits this exact breakpoint.
- **Fix:** Check `<game_dir>\data\ttdb\graphics\ttdb_graphics.ttpf`. Restore/recheck that file from a complete game package, and verify `Larp\game-dir.txt` points to the complete game directory.

### `+0x3e425da` — Crashes After a Long Session or as a Mission Changes the Area
- **Exact Cause:** The title keeps what its streaming knows of each texture in a pool of 40,000 records and stops itself when the pool is empty. larp has it made for 60,000 (`LARP_TEXTURE_ROOM`, on by default; `play.log`: `texture records: the title's pool holds 60000 instead of 40000`).
- **Fix:** Start again from the last save. If the line above is missing from `play.log`, remove `LARP_TEXTURE_ROOM=0` from your settings; if it is there and the crash came all the same, report it with `larp zip-logs`.

### `+0x247af2d` — Crashes Immediately at Startup (`System Init, Frame 0`) After Changing Resolution
- **Exact Cause:** On older builds, changing `resolution` away from the console preset's native output size (`3840x2160` on `series-x.cmd`, `1920x1080` on `series-s.cmd`) asserted the UI render-target pool check at `+0x247af2d`. Current builds automatically patch the retail UI pool (`+0x247AD4A` / `+0x247AD45`) for supported presets (`2560x1440`, `1920x1080`, `1664x936`, `1280x720`, plus the ultrawide and the 16:10 sizes) and for `3840x2160` when it is chosen on `series-x.cmd`, so this error now only triggers on older versions or unsupported custom dimensions.
- **Fix:**
  1. Update to a recent build that supports `2560x1440` / `1440p`, `1920x1080` / `1080p`, `1664x936` / `936p`, and `1280x720` / `720p` on Series X, or delete `resolution = ...` from `Larp\data\7952987A\settings.ini` to reset to console default. Without a chosen resolution the title starts with its own unpatched pool.
  2. You can also keep output resolution higher and lower **`Upscaler Scale`** in the `F10` menu (`Quality` / `Balanced` / `Performance`) to reduce internal rendering load.
  3. For **21:9 / 32:9 Ultrawide**, use `resolution = 3440x1440` or `5120x1440` (or [VI-Ultrawide](https://github.com/outcome/VI-Ultrawide)). Use one or the other, not both: with one of these resolutions larp patches the game's display mode itself, and it exits with `unexpected SDR mode` if another mod such as VI-Ultrawide has already changed it.

### `+0x2473e88` — Crashes Seconds After the First Frame, at a High Render Size
- **Registers:** `rcx = 0x80000000`, `rax` above it (for example `0x975d0000`)
- **Exact Cause:** The title's render-target alias pool is full: the render targets it needs at one step (`rax`) are more than the pool larp gives it (`rcx`, 2 GiB in v1.3.0 and v1.3.1-rc.2). Seen on Series X at `3840x2160` with `upscaler_mode = native` and every `[untested]` quality option at `ultra`.
- **Fix:** Fixed on the v1.3.1 release lines from v1.3.1-rc.3 (v1.3.1-linux-rc.3 on Linux): the pool is now as large as the title can count (4 GiB less 64 KiB; addresses only, no memory). On an older build, lower the render size (`upscaler_mode = quality` or `balanced`) or set the `[untested]` quality options in `settings.ini` back to `default`.

### Green/Red Fringes Along Water Edges or Colored Blocks in Focus (Shared Alias Pool)
- **Cause:** On cards whose DXGI local budget is under 10 GiB (under 16 GiB with Wine/Proton), on UMA hosts (APUs), on NVIDIA cards with a budget from 10 GiB to under 16 GiB on native Windows when the render targets would take over 20 % of that budget, and on native Windows on any card when live Windows commit headroom is under 3 GiB or the render targets would take over half of it, larp automatically enables shared memory for the render-target alias pool (`LARP_ALIAS_SHARE`) to save ~1–1.5 GiB of VRAM. Discarded render targets read without a fresh write could sample leftover data from other pool members, causing green/red fringes along water/object edges ([#5320](https://github.com/larpcity/larp/issues/5320)) or green/yellow blocks in Focus on Series S ([#4307](https://github.com/larpcity/larp/pull/4307)). Such targets are now given zeros first.
- **Workaround:** If such artifacts still appear, set `LARP_ALIAS_SHARE=0` (in `user.ps1` / `user.env`, or in your shell when you run `larp.exe` directly) to give each alias-pool target its own backing memory.

### `+0x2219650` — Crashes During Boot Screens

**Series S profile with native `1920x1080` DLAA**

- **Registers:** `rdx = rdi = 0x882000`, `r8 = rsi = 0x10000`.
- **Fix:** If the registers match and `Larp\data\7952987A\settings.ini` has `upscaler_mode = native`, try `quality` or `performance`, or launch with `series-x.cmd`.

**Intel Arc 140V with default upscaler settings**

- **Registers:** `rdx = rdi = 0x3fa`, `r8 = rsi = 0x10`, with caller `#1` at `+0x4fac413`.
- **Cause:** Unknown. Both v1.2.4 crashes used the Series S profile with `upscaler_mode = default`. [Logs from #2959](https://github.com/larpcity/larp/issues/2959#issuecomment-7501329901)

If you hit this breakpoint with another signature, attach the archive from `bin\larp.exe zip-logs` and give the build and profile. It includes the registers and caller in `crashes.log` and the messages leading up to the crash in `play.log`.

### `+0x2237178` or `+0x2237320` — Crashes Within 1 Second (`System Init, Frame 0`)
- **Exact Cause:** Package mount failure — `appdata0.rpf` is missing, corrupted, renamed (e.g. `appdata0 (1).rpf`), or `game_scarlett_master.exe` is in a parent folder above the `.rpf` files.
- **Fix:** Run [`bin\larp.exe check-files`](environment-variables.md) or **Check game files** in the launcher's Settings: it names missing and damaged `.rpf` files. Keep `game_scarlett_master.exe` in the exact same directory as `appdata0.rpf` and the other `.rpf` archives, and re-run `configure.cmd`.

### `+0x1ce6e13` or `+0x29defb1` — Crashes During Boot or 1–4 Minutes Into Loading Screen
- **Exact Cause:** Truncated or zero-filled `.rpf` files (for example, `pack\story000_restofworld\story000_restofworld.rpf`, `levels.rpf`, or `packs.rpf`). An interrupted copy or extraction can leave a file smaller than expected or leave zero-filled data in a file that still has the expected size.
- **Fix:** Run `bin\larp.exe check-files` or **Check game files** in the launcher's Settings, and copy every file it names again from your own backup. It takes seconds and reads samples; `check-files --full` (**Check every byte (slow)**) reads everything. It finds missing files, damaged headers, sizes that cannot be right and blocks of zeros of 1 MiB or more, but not a file cut off at a multiple of 16 bytes, and not wrong data that is not zeros. The quick check can also miss a block of zeros between two samples, so run `--full` before you rule the files out. If it finds nothing and the crash stays, compare the extracted files with your original backup ([report #5440](https://github.com/larpcity/larp/issues/5440)). Start with file sizes. If sizes match, compare SHA-256 hashes of the extracted file and a known-good copy to catch corruption that leaves the size unchanged. In PowerShell, run `Get-FileHash -Algorithm SHA256 -LiteralPath 'C:\path\to\packs.rpf'` for each copy. A passing archive integrity test only verifies the archive you tested. Check the extracted files separately. Re-copy or re-extract any mismatched files from your original backup.

### `+0x4dcbc9d` — Crashes About 15 Seconds After Launch (`Frame: 82`)
- **Registers:** `rax = 0x17fb0`, `rbx = 0x50`, `rsi = r8 = 0x6c0`
- **Exact Cause:** The game could not set up your default playback device (it uses Windows spatial audio, `ISpatialAudioClient`, on it) and went on without an audio output. In that mode its audio mix takes the audio stream lock and returns without giving it back (a bug in the game that a console never reaches). The audio thread then waits on that lock forever, nothing empties the effect command buffers the game fills every tick, and the game breaks when one is full.
- **Fix:** Fixed in larp: the game's early return now goes through its own unlocking exit, so the game keeps running. It has no sound while it has no output, and the log says so (`audio: the title found no audio output it could use`); it may stay silent until the playback device changes or you restart the game. What may help: on the one PC where this was seen, the default playback device had never had its spatial sound set, and setting it once (**Settings → System → Sound → your device → Spatial sound → Windows Sonic for Headphones**, then back to **Off** if you like) made the game's setup succeed from then on. Which step of the setup failed there is not known.

### `+0x27efbe` — A Job Whose Object Is Gone
- **Exact Cause:** A worker of the title came to a job whose object was destroyed while the job was queued, and called a method through memory that was used for something else by then. larp leaves such jobs out (`LARP_STALE_JOB_GUARD`, on by default; `play.log`: `stale jobs: 1 so far left out`); one whose object goes in the last moment can still end the run.
- **Fix:** Start again from the last save. If `LARP_STALE_JOB_GUARD=0` is in your settings, remove it; if it is not, report the crash with `larp zip-logs`.

### `+0x8f67e7` — Crashes After Minutes of Play Under Linux/Proton (Frame Batch Pool Empty)
- **Registers:** `eax = 0x1fffe` (the low half of `rax`), `rsi = 0xffffffff00000000`, the batch's kind in `r8`
- **Exact Cause:** Each parallel batch of the game's job system takes one of a small fixed pool of contexts (three on the Series S profile) and gives it back when its jobs are done. A batch that finds none free breaks the game at once instead of waiting. On the console that never happens; under Proton the pool is full most seconds of play, and a batch started during a hitch can find it empty even though a context comes back a few milliseconds later. Not a memory or VRAM problem.
- **Fix:** Fixed in larp (issue #2989): the game's breakpoint is caught, the batch waits for a context to come back (up to 5 seconds) and then takes it. It is installed wherever the title's code matches the table byte for byte, not only under Wine: the handler acts on that one breakpoint with the pool reading empty, and every other exception goes on to the search untouched, so a debugger's own breakpoint elsewhere still reaches it. The crash itself has only been reported under Proton so far, with fsync and ntsync both off, and nothing was reproduced on native Windows, so no Wine-only mechanism is claimed as the cause. A background thread summarizes the catches in `play.log`: `frame batch pool: N empty takes recovered since the last report, longest recovered wait observed since start M ms (#2989)` (the count is per report, the longest wait is the largest since the game started). If it still crashes here, either no context came back within 5 seconds, or the break came by another path to the same `int3` (another register pattern, for example `rsi` zero), which larp leaves alone. A timeout is summarized as `frame batch pool: N empty takes timed out after 5000 ms`, but the game can end before the reporter writes that line, so its absence does not tell the two cases apart. If the reporter could not start, `play.log` says `reporting thread not started`. Please add your `zip-logs` to issue #2989.

### `+0x2279daa` — Crashes Minutes Into Play at a Scripted Streaming Wait (Prologue, Prison → Heist, Bank Heist)
- **Seen on:** 6 GB and 8 GB cards, with the streaming budget lowered well below the title's (one report also ran `series-x.cmd` on an 8 GB card).
- **Exact Cause:** The title's own streaming deadlock check. The game is paused for a scripted prestream while its stream pool is full, the queued requests stop moving, and the title breaks. The pool is full because its budget is far below what the title is sized for: the title's own budget is just under 4000 MB with `series-s.cmd` and just under 6000 MB with `series-x.cmd`. On cards with less than 10 GiB of dedicated VRAM, larp lowers it automatically to the card's memory less 4096 MB, never below 2400 MB (`play.log`: `streamed memory: the title's pool budget lowered from N MB to M MB`), and a manual `stream_budget` can lower it further. During such a pause larp lets the pool grow past its budget by what the card has free, plus up to 512 MB that Windows may place in the PC's memory when the card is full (`play.log`: `hand-outs past the budget are lent in this pause up to N MB`). When the pause needs more than that, larp sends the title on behind its check instead of letting it end the run (`play.log`: `the title took a wait for its streaming for deadlocked`), gives the pool up to 256 MB more each time, and the title goes on waiting. A crash here means `LARP_STREAM_STOP=0` is set, or an older version. A scene that never loads with that line in `play.log` is the same shortage: use the steps below.
- **What helps (likely, not certain):**
  1. Remove any low manual `stream_budget` from `Larp\options.ini` (set it to `default`). Never set it below the automatic value.
  2. On 6–8 GB cards use `series-s.cmd` (not `series-x.cmd`) and lower **Texture Detail** in `F10` to save VRAM, rather than lowering `stream_budget`.
  3. If it still happens and the card has room (the `card memory` line in `play.log` shows its use below its budget), raise `stream_budget` a few hundred MB above the automatic value at a time.
  4. On 16 GB RAM PCs, give Windows a page file of 16 GB or more on an SSD (one report was nearly out of commit at the crash).

### `+0x2215c35` or `+0x23cf683` — Freeze for 30 Seconds Followed by Crash
The title's watchdog ends the run after about 30 seconds without progress. The crash address identifies where the watchdog fired. To find the blocked operation, check the thread stacks and the preceding lines in `play.log`.

- For an earlier snapshot, set `LARP_STALL_S=5` before launch. Look for `no frame begun` in the log. On `main` since #5891 the watcher requests stacks after 5 seconds without a new frame. In v1.3.1 it waits for the second report at 15 seconds. The watcher dumps stacks only once per run, so an earlier stall may already have used the snapshot.
- To capture stacks when the watchdog fires, set `LARP_STACKS_AT_KILL=1`. Record the full stack, including whether `+0x23cf683` appears above `+0x2215c35`. Check the render thread's waits as well as the main thread's.
- If the log shows pipeline compilation, relaunching can reuse completed blobs in `Larp\cache`. Setting `LARP_TITLE_WATCHDOG=0` lets a long stall continue, but a permanent hang will then need to be ended manually.

---

## 4. Visual, Audio & Input Quirks

- **Controller / Keyboard / Mouse Doesn't Respond at Title Screen:**
  - Wait for the pipeline compilation counter at the top of the screen to finish! Input is intentionally held until all queued pipelines finish compiling.
  - If a controller still doesn't respond afterward, close **Steam** (Steam Input hijacks controllers) and **DS4Windows** (not needed — DualSense & DS4 work natively in Enhanced `larp.exe`).
- **Grey Screen After the Compilation Counter Reaches 100%:**
  - Expected and not a hang: the title is sitting on its idle screen (IIS), which renders as a plain grey screen until it receives a Start press. Press **Enter** (keyboard) or **Start**/**A** (controller) and the title menu appears. Input is *not* held at this point — the title is simply waiting, with the process mostly idle and no errors in `play.log`.
  - If the screen stays grey/black for minutes with audio playing but no picture ever appearing (no logos, no menu), that is a different fault — attach `zip-logs` (see How to Report a Bug Properly below) instead of deleting the cache.
- **1440p Monitor Shows a White Picture When Pressing `Alt+Enter` on `series-x.cmd`:**
  - Known quirk when stretching a `3840x2160` Series X swapchain via `Alt+Enter` on certain `2560x1440` displays (opening the pause menu temporarily restores it).
  - **Workaround:** Play in the normal window (Windows DWM scales it cleanly without white-out), use a third-party borderless window utility (e.g. Borderless Gaming), or run `series-s.cmd`.
- **Missing Voices / Audio During Phone Calls:**
  - **Fixed in [`v2026.12.05-enhanced-v5`](https://github.com/larpcitybackup/larp/releases/latest)+** — ported full `DECODE_CONVERT_OPUS` and `CONVERT_PCM` sample-rate conversion (`xapu.dll`) along with XMA2 overlap-buffer carry/resume (`acphal.dll` / `larp-formats`). Replace `Larp\bin\larp.exe` with the latest release.
  - *(Note: if the caller icon or subtitles shimmer/flicker while FSR Frame Generation is enabled, try toggling **Frame Generation: Off** in `F10`.)*
- **Windows Defender Flagging `larp.exe` / `larp.zip`:**
  - False positive: `larp.exe` is an unsigned Rust compatibility layer that maps and patches an Xbox PE executable in memory, which triggers generic heuristic detections. Full GPL-3.0 source is in this repository if you prefer to audit and run `cargo build --release -p larp` yourself.
- **AMD RDNA 1 (RX 5500 / 5600 / 5700, 5700 XT): not supported:**
  - RDNA 1 lacks three things the title's translated pipelines need: `SV_Barycentrics`, DirectX 12 mesh shaders and DXR. larp stops when it makes its GPU device, with exit code 78 and `host device: unsupported GPU: it does not support mesh shaders (SM 6.6)` in `play.log`. On `main` larp emulates the missing `SV_Barycentrics` (`LARP_EMULATE_BARYCENTRICS`; with it set to `0` the line names `SV_Barycentrics and mesh shaders (SM 6.6)`), but it has no fallback for mesh shaders, and `LARP_ALLOW_NO_RT=1` does not get past this stop: it only bypasses the DXR check. The stop is larp's own, made on purpose before anything is drawn, and it is the same under `series-s` and `series-x`. Of the three missing features, `SV_Barycentrics` is the one most of the title's pipelines depend on (see the counts in [#2943](https://github.com/larpcity/larp/issues/2943)).
  - This stop is in `v1.2.5` and later. `v1.2.4` and `v1.2.4-amd` (the AMD build) check only DXR, so `LARP_ALLOW_NO_RT=1` reaches the world there. It is then drawn without its geometry (sky and HUD only, with a white haze), and `play.log` has a few hundred `host pipeline: refused error=E_INVALIDARG` lines: pixel shaders that use barycentrics and compute shaders that use ray tracing, which the card cannot build. A newer driver, a newer Agility SDK or a cleared cache does not change this; it is the card's hardware. Evidence and tracking: [#2943](https://github.com/larpcity/larp/issues/2943) (earlier reports: [#769](https://github.com/larpcity/larp/issues/769), [#659](https://github.com/larpcity/larp/issues/659), [#1030](https://github.com/larpcity/larp/issues/1030)). RDNA 2 (RX 6000 series) or newer is the minimum on AMD.
- **GTX 10-Series (Pascal, e.g., GTX 1080 Ti) / Older GPUs Without DXR or Mesh Shaders:**
  - The game uses DirectX 12 Ultimate features (Shader Model 6.6 mesh shaders, `SV_Barycentrics`, hardware ray tracing / DXR, tiled resources). When larp makes its GPU device it checks two separate gates, and either one stops it with exit code 78: first the shader capabilities, then the DXR tier. Which gate a card fails depends on the card and driver, not on its product family, so read the `host device:` line in `logs/play.log`. If the capability query itself fails, larp continues; a later `host GPU has no mesh shaders (or no shader model 6.6)` line then means the affected translated pipelines cannot be created, and missing geometry or black areas are a hardware-capability limit, not damaged game textures. Reinstalling the game or clearing its texture cache cannot add these D3D12 features.
  - **Shader-capability gate:** on a card without SM 6.6 mesh shaders (e.g. GTX 10-series, RX 5000 / RDNA 1, Vega, many integrated GPUs) larp stops when it makes its GPU device: `play.log` shows `host device: unsupported GPU: it does not support ...`, and larp exits with code 78. Missing `SV_Barycentrics` alone does not stop it: they are emulated unless `LARP_EMULATE_BARYCENTRICS=0`. `LARP_ALLOW_NO_RT` does not bypass this: translated pipelines cannot be built without mesh shaders.
  - **DXR gate** (checked only after the shader-capability gate passes): on a card with no DXR at all (tier 0.0, e.g. GTX 1650) larp stops when it makes its GPU device: `play.log` shows `host device: unsupported GPU`, and larp exits with code 78. `LARP_ALLOW_NO_RT=1` starts the title anyway, without host ray tracing; it is expected to stall or crash once 3D gameplay begins. A tier 1.0 card (e.g. GTX 1660) runs with a `host device: DXR tier 1.0` warning: host ray tracing stays off, so indirectly lit places are dark. Under Wine/Proton the tier comes from vkd3d-proton: make sure `VKD3D_CONFIG` has no `nodxr`.
- **Linux / Proton (`vkd3d-proton`):**
  - Use the **Linux/Proton release zip** and the `linux/` scripts inside it (see `README-LINUX.txt` in the zip) — do not use `configure.cmd`/`series-x.cmd` on Linux (Windows PowerShell wrappers). Scripts are pure LF.
  - Black world/models with visible UI can have several causes. If `play.log` reports a shader compiler error involving `RWByteAddressBuffer::Load4` or an unrecognized `cs_5_1` target, run `linux/setup.sh` to upgrade the known 2013 compiler. Use `linux/setup.sh --force-d3dcompiler` to replace a Wine builtin in the Larp prefix.
  - **NVIDIA GPUs with 12 GB VRAM running Series X:** if card memory fills during play (F9's VRAM row reaches its budget, then the frame rate drops and stays low), check that the alias pool shares memory (`alias pool: host memory sharing` near the start of `play.log`), and if not, set `LARP_ALIAS_SHARE=1` in `linux.env`. Under Wine/Proton sharing is on by default on cards with a budget under 16 GiB, so a 12 GB card already shares unless `LARP_ALIAS_SHARE=0` is set; on one RTX 4070 SUPER it lowered card memory in play by about 1 GB, and a busy area that had dropped to 11–15 fps stayed at 22–30 fps. If the water fringes or Focus blocks described under [Green/Red Fringes Along Water Edges](#greenred-fringes-along-water-edges-or-colored-blocks-in-focus-shared-alias-pool) appear, set it to `0`. If card memory is still exhausted while entering the world, try `LARP_WINE_NO_SPARSE=0` for one run (export it in the shell before starting `linux/run.sh`). This restores reserved/tiled buffers; one RTX 5070 12 GB A/B report measured about 0.2–0.6 GiB less whole-card use ([#897](https://github.com/larpcity/larp/issues/897)). Treat this as a per-system workaround, not a new default: `LARP_WINE_NO_SPARSE=1` remains the NVIDIA Wine default to avoid a known Proton/vkd3d-proton GPU-VA mapping failure (`intermapRegisterDmaMapping`). If that failure appears, switch back to `1`.
  - **AMD RDNA 2 / RADV warm-cache corruption (`#732`):** set `LARP_PIPELINE_BLOBS=0` in `linux.env` (skips disk blob deserialization while keeping `created-pipelines.bin` and Mesa's cache).
  - **AMD RADV copy queue (opt-in, `#498`):** set `LARP_RADV_TRANSFER_QUEUE=1` (or `RADV_EXPERIMENTAL=transfer_queue`) on Mesa RADV — reported ~2x frame-time improvement on RX 7900 XTX.
  - **AMD RADV compute ring timeout (`ring comp_1.1.0 timeout` after 10–90 min, `#4402`):** `journalctl -k` shows `amdgpu: ring comp_1.1.0 timeout` followed by a `vkd3d_queue` crash, traced to vkd3d-proton's zero-fill allocation clears. As a per-system diagnostic/workaround, export `VKD3D_CONFIG=memory_allocator_skip_clear` (combine with existing flags via comma if `VKD3D_CONFIG` is already set). In controlled A/B runs on an RX 7800 XT (Mesa 26.3.1, vkd3d-proton 3.2), this eliminated compute-ring hangs across 200+ minutes of play. Treat as an opt-in workaround, not a default.
  - **AMD RDNA 4 (RX 9060 / 9070) on RADV, device removed after a few minutes of play with ray tracing on (`#1761`):** `journalctl -k` shows an `amdgpu` GPUVM read fault from the `TCP` client (often at address `0x0`) and/or `ring gfx_0.0.0 timeout`, then larp reports `0x887A0005`. On Mesa 26.2.x with an RX 9000 card, `linux/run.sh` therefore adds `bvh4` to `RADV_DEBUG` (`LARP_RADV_BVH4=0` in `linux.env` turns that off, `1` turns it on with any Mesa version): RADV then builds ray-tracing acceleration structures in the RDNA 3 BVH4 layout instead of the RDNA 4 BVH8 one. On five RX 9070 XT systems this ran from 15 minutes to almost 2 hours per session without a fault (over 3 hours in total on one of them), against a fault within 3 to 30 minutes without it, at about the same frame rate. Mesa 26.3 has RDNA 4 BVH fixes that 26.2.x lacks: on one RX 9070 XT, Mesa 26.3.1 ran an hour without a fault and without the variable. With Mesa 26.3 or newer, or where the version cannot be read, nothing is set. Updating Mesa is the better fix.
  - `Unable to read VR Path Registry ... openvrpaths.vrpath` (`#472`) is harmless on non-VR setups — do not install SteamVR; inspect earlier `play.log` lines for the actual error.
- **AMD Radeon `0x887A0006` / `0x887A0005` (`-2005270523`) at World Entry:**
  - Use the **`v1.1.8-amd` (or newer `-amd` pre-release)** build, which adds **`LARP_NO_LIVE_QUADS`** (`#353`/`#430` live-quads kill-form fix) and raw null UAV views (`#761`/`#762`). If it still occurs, run once with `LARP_D3D12_DRED=1` and attach `zip-logs`.
- **240Hz+ DSC Monitor Shows "No Signal" in Borderless Fullscreen:**
  - **Fixed in v1.1.8 (`#804`)** — update to `v1.1.8+`.
- **DualSense R2 Trigger Stuck Stiff / Pressed with `LARP_DS_TRIGGERS=1`:**
  - **Fixed in v1.1.8 (`#875`)** — zero-strength mode `0x26` now emits `effect_off()` (`0x05`) and triggers release cleanly on exit.
- **`controls.ini` Seems Ignored / Wrong Keys:**
  - The log (`logs\play.log`) now tells you exactly: search `controls.ini` — either `loaded custom controls.ini path=... entries=N` or `no controls.ini found (default keybinds in use)` listing every path searched. Put `controls.ini` next to `options.ini` (the `Larp\` folder root), or set `LARP_CONTROLS_INI` to its full path. In-game, **F10 → Controls** (v1.1.3+) edits and saves it live.
- **Pipelines Compile Again on Every Launch (Same Version):**
  - The progress total counts queued work. **Loaded** means the driver accepted a cached blob. **Skipped** means a graphics cache entry was already on disk, so creation can wait until first use. **New** counts successful creations without a cached blob. These counters are sampled independently and may differ from the progress total. A large total with zero new creations is consistent with cache reuse. First use can still hitch.
  - Check the release's **Shader/pipeline cache** label first (NONE updates never recompile). If it still recompiles: (1) you are launching from a different folder than last time — `cache\` lives in the `Larp\` folder, so don't alternate between two extracts; (2) something deletes `cache\` (antivirus cleanup, extracting updates over the folder with "delete extra files"); (3) you updated across a FULL-cache release. Copy `cache\` + `data\` + `game-dir.txt` when moving folders.
- **Windows warns about low commit headroom during play**
  - If `play.log` says `Windows commit headroom fell below 4 GiB`, Larp has stopped retaining additional drawn pipelines and quad mask variants because Windows is close to its system-wide commit limit. In Task Manager, open **Performance → Memory** and compare the two **Committed** numbers (in use / limit). Under **Details**, right-click a column heading, choose **Select columns → Commit size**, then sort that column largest first. Compare readings over time to see which process is growing.
  - After a crash, check **Event Viewer → Windows Logs → System** around the warning. Convert timestamps ending in `Z` in `play.log` from UTC to Event Viewer's local time. If Windows recorded **Resource-Exhaustion-Detector** event **2004**, its message names the largest consumers at that moment. On an [RTX 3060 12 GB system](https://github.com/larpcity/larp/issues/2446#issuecomment-7534803812), a peripheral utility had committed 29.9 GB and Larp 22.8 GB. Check for a growing background process before changing the page file.
- **First Start After Updating From v1.1.x to v1.2+ Queues ~88,000 Pipelines Once (pipeline warmup investigation `#2675`, F10 item `#2714`):**
  - Expected one-time rebuild, not a hang. The v1.2.0 translator batch and the v1.2.2/`#1858` static-sampler places changed the compiled pipeline blobs' identity; the list format and pipeline keys did not change, but blobs written by v1.1.12 cannot be used by v1.2.3. The first v1.2.3 start therefore compiles the ~88,000 listed pipelines again, which can take a while and looks like a huge queue.
  - Let it finish once. Do **not** delete `cache\pipelines`: the run replaces the old blobs as it goes, and later starts load them. Expect the next start to be much shorter, compiling only new or changed pipelines.
  - `logs\play.log` now says which it is: `pipelines: warm start reusing N blobs, K made without (cold rebuild|warm reuse); S already on disk and skipped`. `N` counts only successful loads from a blob; `S` counts entries found on disk and skipped without being loaded. The rebuilding start says `(cold rebuild)`, a start whose listed entries were all already on disk and which made nothing says `(manifest skip)`, and a start that created at least a quarter of its pipelines from their blobs says `(warm reuse)`. This line is INFO, so it appears in normal release logs.
- **Pipelines That Were Compiled Before Hitch on First Use Again (Suspect Warm Manifest):**
  - The start skips pipelines whose compiled file is already on disk using per-identity `warm-manifest-v2-<id>.bin` files (`warm-manifest-v2-*.bin`, up to 16 most recently used identities kept on disk; `warm-manifest-v2.bin` is only a legacy read-only fallback) in `cache\pipelines\blobs-...\` (or under `LARP_PIPELINE_CACHE_DIR`). A new larp build and core translator/pipeline/driver/setting changes write a separate manifest for that identity automatically (pruning the oldest past 16), while edits to an individual replacement shader or scoped rule invalidate only affected pipelines (`LARP_LOG`, `LARP_PRELOAD*`, `LARP_KEEP_*`, `LARP_QUAD_PREWARM`, ... are ignored), and an entry whose blob is missing is compiled as usual. If you still suspect it, close larp and delete `warm-manifest-v2-*.bin` (plus any legacy `warm-manifest-v2.bin` — deleting only `warm-manifest-v2.bin` leaves the active `warm-manifest-v2-<id>.bin` intact; the next start translates every listed pipeline once and writes it again), or run once with `LARP_WARM_MANIFEST=verify` and look for `pipeline warm manifest: an entry names another blob` in `play.log`. `LARP_WARM_MANIFEST=0` turns it off. Do not delete the rest of `cache\` for this.
- **Stuck in First-Person View After an Update:**
  - First-person availability is configured independently for each context. Set `first_person_on_foot = off` and/or `first_person_vehicle = off` in `data\7952987A\settings.ini` (F10 → Picture has separate rows). F7 and the in-game camera prompt switch the active view only where first-person is enabled; the selected view is saved for the next start in `first_person = on/off`. The `LARP_FIRST_PERSON` environment variable overrides that start view.
- **Pixelated / Blocky Shadows (Worse Above 1080p):**
  - Try in order: in-game RT Local Shadows on **Low**, `series-s.cmd` (its shadow setup differs), and F10 *Texture detail* at full. If the blocks appear only while pipelines are still compiling at launch and clear after a minute, that's pipeline warm-up, not settings. Still blocky afterwards? Attach `zip-logs` — we need the first `refused`/`dropped` lines.
  - **NVIDIA sun-shadow workaround (e.g. RTX 3080 Ti, Series X & S):** if coarse square shadow blocks persist on sunlit surfaces, set `directional_screen_space_shadow_quality = 0`, `rt_directional_shadows = low`, and `shadow_soft_shadows = low` in `data\7952987A\settings.ini`.
- **Stutter Every 5 Seconds / Progressive Slowdown & Audio Crackle Over Time:**
  - **Update to v1.1.8+**, which removes the blocking 5-second GPU `settle()` hitch (`#464`), fixes the progressive host RAM leak (`#795`/`#826`), decouples XMA audio decoding from mixer stalls (`#515`), and adds `LARP_AUDIO_LOCK=1` (`#860`).
  - For shader-compile hitches while driving, launch with `LARP_PIPELINE_WAIT_MS=8`, keep your Windows pagefile on an SSD with room, and check pacing data in the `F9` panel.

---

## 5. How to Report a Bug Properly (`larp zip-logs`)

If your issue isn't solved above, bundle your logs with the following steps. The tool masks common Windows and Linux profile paths in text. Review file names and contents for personal information before sharing.

1. Open **PowerShell** or **Command Prompt** and run:
   ```powershell
   & "C:\path\to\Larp\bin\larp.exe" zip-logs
   & "C:\path\to\Larp\bin\larp.exe" gpu-report --out "$env:TEMP\larp-gpu-report.md"
   ```
   On Linux/Proton, run `./linux/run.sh --zip-logs` from the extracted Linux package root instead. Do not invoke `bin/larp.exe zip-logs` directly: the wrapper sets the Wine paths and writable Pressure Vessel mounts needed for collection.
   `gpu-report` writes the adapter, driver and D3D12 capability lines (and the upscaler files beside `larp.exe`) with no absolute paths or usernames. Add `--json` for a single machine-readable object. If device creation or a feature query fails, the report is still written in full with the enumerated adapters, failing stage and redacted reason, and `"partial": true` in JSON; the command then exits non-zero so scripts can notice the partial probe.
2. Find the generated `larp-logs-<timestamp>.zip` inside **`Larp\logs\`**.
3. Open a new issue at **[github.com/larpcitybackup/larp/issues](https://github.com/larpcitybackup/larp/issues)** and attach:
   - The `larp-logs-*.zip` file
   - The `gpu-report` output (Markdown or JSON), so the driver/capability lines can be matched with the hardware
   - Your **GPU model + VRAM**, **driver version**, **CPU**, and **RAM** (builds that print the header below already have them in the log)
   - Whether you launched **`series-s.cmd`** or **`series-x.cmd`**

The `.bat` launchers from `docs/launchers` run `zip-logs` by themselves when the game ends with a code other than `0`, and print the zip's path before the window closes.

**What the zip holds:** every `*.log` and `*.txt` (and `play.log.err`) in `logs\` and `bin\logs\`, the log a launcher passed with `--play-log`, `stalls.log` from the `LARP_DATA_DIR` folder when that variable is set, `options.ini`, `BUILD.txt`, `controls.ini`, each title's `crashes.log` and `settings.ini`, and the text files beside the compiled pipelines (`static-samplers.txt`, `quad-pipelines.txt`, `drawn-pipelines.txt`, under `cache/pipelines/` in the zip). Compiled pipelines, saves and Aftermath dumps are not included.

### What the first lines of `play.log` say

Each run starts its log with which larp it is and what it runs on, so a report can be read without asking:

```
larp           build v1.3.0-amd (AMD build), commit 0123456789ab
exe            larp.exe 41234432 bytes, SHA-256 <64 hex digits>
os             Windows 10.0 build 26100
cpu            AMD Ryzen 7 7800X3D 8-Core Processor, 16 logical processors
memory         32768 MB of RAM; commit limit 40960 MB (RAM and page file)
launch         --console series-s --execute; LARP_CONTROLS=mnk LARP_DATA_DIR=<path> ...
```

- `larp`: the release the program was built as. If it is not the version you meant to install, an older copy is being started.
- `exe`: compare the SHA-256 with the release's file to rule out a damaged or modified `larp.exe`.
- `os`: under Wine or Proton it names Wine's version and the host's kernel.
- `launch`: the options of `larp run` and every `LARP_*` variable set. A variable whose value is a path is listed by name only.
- `gpu` follows a few lines later, once the D3D12 device is made: the card's name, vendor and device id, driver version, its memory and the budget Windows gives the game.

No computer name, account name or serial number is written.

At a crash, `larp.exe` starts a second `larp.exe` for a moment to write the memory dump (`LARP_CRASH_DUMP` in [environment-variables.md](environment-variables.md)); `crashes.log` then ends with `larp: memory dump written: …` or `larp: no memory dump: <why>`. Neither line is there when the dump took longer than its limit and the second `larp.exe` had to end the game. A `crash-….dmp.part` file is a dump that was cut off, not one to open, unless the `no memory dump` line says it was kept because it could not be checked.

`zip-logs` leaves out the memory dumps (`crash-*.dmp`, next to `crashes.log` in `Larp\data\<title>\`). A dump can hold account names, paths and tokens from the game's memory, so **don't attach one to a public issue**. If a maintainer asks for it, share it privately.

### "does not translate" lines

`shader: 29 of the title's 29 compute programs without a DXIL part did not translate ... (known, harmless, see #81)` is expected on every run that translates shaders and is not a crash cause. A `WARN ... shader: does not translate` line with a `hash=` is a different program: include it in a report.

### What `gpu-report` shares (redaction contract)

`gpu-report` is built for public issue threads. It does **not** collect or emit:

- Windows usernames and profile names (absolute profile roots such as `C:\Users\<name>`, `/Users/<name>`, `/home/<name>` and Wine's `Z:\home\<name>` are replaced with `<profile>`; whole-identifier matches for the current account name are scrubbed to `<user>`, ignoring case for ASCII letters only, so a non-ASCII name is found only as it is written)
- absolute paths (library entries are file names plus relative folders such as `dlss\`)
- computer/host names or domains (free-form strings are scrubbed to `<host>` / `<domain>`)
- serial numbers, machine GUIDs, Windows product IDs, MAC addresses, IP addresses or account identifiers

It **intentionally includes** the fields support needs: adapter description, vendor/device/subsystem IDs, revision, the per-boot LUID, dedicated/shared VRAM and BAR1 sizes, driver version and date, Windows edition/build, D3D12 feature level/shader model plus the tiers a triage decision uses (tiled resources, DXR, mesh shaders, enhanced barriers, relaxed format casting, GPU upload heap, wave lanes), Agility SDK versions, and upscaler library file names, relative folders and file versions. On a multi-GPU system the Adapter section names the adapter the host device was made on (looked up by the device's own LUID) and lists every hardware adapter DXGI enumerated; failure reasons are scrubbed through the same redaction.

This is a **diagnostic report, not an acceptance gate**: missing capabilities are shown as WARN or INFO lines, and a probe stage that fails is a FAIL line. A probe that could not complete (no D3D12 runtime, no hardware adapter, a failed feature query) is written in full and marked partial, then exits non-zero; a value whose query failed is shown as unavailable rather than as missing; capability gaps alone do not fail the command. The launch path owns the runtime DXR fail-fast policy; the DXR line here is for triage only.
