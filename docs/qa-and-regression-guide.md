# Shipping runtime changes without regressions: a field guide for larp contributors

This guide comes from several weeks of measuring the same runtime code on one Windows PC: the faults that reached
the screen, the false alarms we raised ourselves, and the checks that would have caught each. Every rule has an
incident behind it. Numbers carry their conditions; most come from one PC (a current high-end NVIDIA desktop card,
a 16-core processor) and a handful of starts, so read them as orders of magnitude, not thresholds. Where a tool we
describe is our own and not in the fork, it says so. Statements about the fork's code are as of tag v1.2.0 unless
marked otherwise.

## 1. Summary: six habits that would have stopped most of it

1. **Look at the picture in the game before a change that can alter it ships:** same save, same spots, default
   settings, against the last tag. Two changes in one day (the TAA bypass, and a wait-budget skip for one kind of
   pipeline variant) each came with a unit test, and each test asserted the new behaviour; the first reached
   players' screens. A unit test proves the code does what its author meant; only the game proves the premise.
2. **Change defaults only with evidence in the PR.** New behaviour lands behind a switch that is off and becomes the
   default once a before/after from the game is attached. The log already prints every setting the runtime overrides
   (`ours put in: …`); a changed value there is a default change, even where the PR's description does not mention it.
3. **Quote frame times from an outside tool at matched load, with every diagnostic off.** One build read 30.2 to
   33.5 ms across six untouched starts on the same PC: one start each side cannot decide a 2 ms question.
4. **Read what the run says it did before trusting its number:** which switches were on, cold or warm, which
   adapter, what each counter actually counts. Several of our wrong conclusions sat in plain sight in the log header.
5. **Keep tests off the player's card unless they must touch it, and print the adapter they ran on.** A software
   adapter pass says nothing about the card; a card test that stalls a queue resets the display driver.
6. **Before blaming the newest change, look for the fault in two older builds,** then bisect by switch inside one
   session rather than across separate starts.

## 2. The diagnostic stack

### 2.1 Outside tools are the judges

After three home-made tools misreported within a day, our rule became: an established tool decides each quantity;
the runtime's counters only explain it, and a new counter is shown to agree with its judge before anyone uses it.

| Question | Judge | How to run it against larp | Quote in the PR |
|---|---|---|---|
| Faster, smoother? | PresentMon 2.x (its CSV) | Keep only the rows whose `ProcessID` is `larp.exe`'s; read `FrameTime` (older CSVs: `MsBetweenPresents`) and `GPUBusy` (`MsGPUBusy`); a fixed span from the settle (2.3); same save, route, settings both sides | Median and nearest-rank p95 of `FrameTime`; frames over 50 and 100 ms; median `GPUBusy`; optionally the 1% low as we compute it: 1000 divided by the mean of the slowest 1% of `FrameTime` values. Card, driver, warm start |
| Why does it freeze? What is a thread waiting on, and what woke it? | Windows Performance Recorder and Analyzer | Elevated shell, **in memory, never file mode across a load**. What worked here: `wpr -start CPU -start VirtualAllocation -start FileIO`, then `wpr -stop "C:\traces\stall 1.etl" "what you saw"` within about 15 s of the stall (those three held roughly the last 20 to 40 s of play). Each provider shortens the buffer: add `VirtualAllocation` or `FileIO` only when memory or storage is suspected. Stacks need the build's symbols (PDBs) | The waiting thread's stack, and the thread that readied it |
| Which of our zones grew? | Tracy | Build with `--features tracy`; it also plots "pipelines being made" over time | The zone or plot that changed, before and after |
| Card time per pass | PIX; Nsight Graphics GPU Trace (NVIDIA); **AMD Radeon GPU Profiler (RGP)** (AMD) | `LARP_PIX`; `LARP_NAME_OBJECTS` names resources. Nsight needs the driver's GPU performance counters enabled; RGP captures via Radeon Developer Panel (`LARP_NAME_OBJECTS=1` labels passes/barriers) | GPU time of the named passes at the same view, before and after |
| One frame's draws | A PIX GPU capture, or RenderDoc | RenderDoc may not capture with a vendor upscaler or ray tracing active: capture with the upscaler off, or use PIX | The draw, its inputs, a still |
| Did the picture change? | ffmpeg | On stills of the same view: `ssim` and `psnr` per crop, and mean brightness per crop (`signalstats`). On the recording: freeze and black detection | Per crop: SSIM and mean-brightness change, with the stills |
| Why was the device removed? | DRED; NVIDIA Aftermath (NVIDIA); **AMD Radeon GPU Detective (RGD)** (AMD); the D3D12 debug layer with GPU-based validation | `LARP_D3D12_DRED`; `--features aftermath` with `LARP_AFTERMATH`; RGD via Radeon Developer Panel crash-analysis mode; `LARP_D3D12_DEBUG` with `LARP_D3D12_GBV`. Validation is slow: use it for short windows on small scenes. Do not lengthen Windows' GPU hang timeout to make room for a tool: that hides a hang instead of finding it | DRED: the last breadcrumbs (they carry the runtime's own command markers) and the page-fault address. Aftermath / RGD: what its decoder reports (in-flight shaders, markers, page-fault resource). Debug layer: its message |
| Does every program translate? | The DXIL validator; LLVM's AMDGPU disassembler to cross-check the decoder | `.\larp.exe translate --validate --pipelines --list "D:\title files\shaders"` (one quoted path per folder or file; `--pipelines` makes its pipelines on the adapter `LARP_WARP` picks, see 2.2) | Counts by outcome and reason, before and after, settings named |
| Where does memory go? | A counter log over the whole run (Performance Monitor or a sampler like ours); VMMap for one moment's detail | Log commit, available memory and the process's card memory every few seconds; read peaks from the log, never by eye minutes in | Peak commit and card memory, lowest available memory |

### 2.2 The runtime's own diagnostics: glue, with costs

These are in the fork. Some act only in a diagnostics build (`--features diagnostics`), marked below where the fork's
code or docs say so; for any other, find the log line saying the switch is on before trusting a run that set it.

| Job | larp's switch or command | Cost or trap |
|---|---|---|
| Frame summary every 5 s | the `info` frame line: fps, ms preparing, ms on the GPU, draws/frame, "dropped … without a host pipeline (N being made)" | "N being made" is the count at the instant the line prints, not over its window (3.2) |
| Who waits for whom in a stall | `LARP_STALL_S=<s>` (default 20; in release builds too) | Blind to stops shorter than its threshold; we used 2, then 1 |
| Stacks | `LARP_STACKS=<seconds>`, `LARP_STACKS_AT_KILL=1`; `LARP_TITLE_WATCHDOG=0` keeps a long stall from ending as a crash | |
| Breadcrumbs | `LARP_D3D12_DRED` | A marker on every command. The fork's doc calls the cost small; it has not been measured on the fork. On an earlier build with the same mechanism it cost **17 ms a frame at 6,500 draws and 38 ms at 12,500**. Never on in a timed run |
| Debug layer | `LARP_D3D12_DEBUG`, `LARP_D3D12_GBV` | Read in every build, release included (the code says so) |
| Card timing | `LARP_GPU_TIMING=1`, `LARP_CARD_TIMES` | `LARP_GPU_TIMING=1` turns sent-ahead submissions off in every build; diagnostics builds also time each list separately and log slow ones. It changes what it times |
| Bisecting | `LARP_SKIP_PIPELINES`, `LARP_LEAVE_OUT`, `LARP_SHADER_REPLACE=0`, `LARP_BYTE_VIEWS=0`, `LARP_ONE_QUEUE=1`, `LARP_SHADER_OPT`, `LARP_SHADER_LOOP_LIMIT` | The last two are in the shader cache key: setting them re-translates everything. The loop limit is a diagnostic, never a fix |
| Loops, frame dumps | `LARP_LOOP_REPORT`, `LARP_DUMP_TARGETS` (diagnostics build) | |
| Pass recorder | `LARP_RECORD=<hashes>` (diagnostics build) | Gigabytes of card memory by default |
| Log filter, reports | `LARP_LOG`; `larp zip-logs`, `larp config` | Release builds cap the log at info |

Two traps. **Switch semantics changed after v1.2.0.** At v1.2.0, `LARP_D3D12_DRED`, `LARP_D3D12_GBV`,
`LARP_D3D12_DEBUG`, `LARP_DUMP_TARGETS`, `LARP_CAPTURE_WORLD`, `LARP_NAME_OBJECTS`, `LARP_PIX` and
`LARP_GPU_TIMING` were presence-checked, so `=0` enabled them. All eight now read through the shared
`larp_core::switch::on` parser, and `larp-shader` reads `LARP_D3D12_DEBUG` and `LARP_LOOP_REPORT` through it
too: `1e2ebf4` (#774, in v1.2.1), `a8b3526` (#1441) and `17ded00` (#1442, both in v1.3.0), and `10a9cd0`
(#6603, in v1.4-rc.1). Unset, empty, `0`, `off`, `false` and `no` are off; `1`, `on`, `true` and `yes` are
on; case, surrounding whitespace and one pair of surrounding double quotes are ignored. Any other word turns
the switch on with a warning, and a value that is not text reads off with a warning
(`crates/larp-core/src/switch.rs`). Do not apply the v1.2.0 rule to a later build.
**`LARP_WARP=1` is not a software-only test run.** It is read in one place, `larp-shader`'s `Host::new()`
(`crates/larp-shader/src/emit/host.rs`), and the CLI's pipeline check uses that host too:
`larp translate --pipelines` (`apps/larp/src/translate.rs`) creates its pipelines on the software adapter with
`LARP_WARP=1` and on the default adapter without it. Most GPU fixtures in the workspace do not read it.
`larp-shader`'s backend fixtures open the card and the software adapter themselves, run on each that opens, and
print a line such as `no SM 6.6 warp device (...); skipped` for one that does not; `larp-gpu`'s tests read no
adapter switch at all. So record the adapter each check actually used (the card for a CLI run without
`LARP_WARP=1`, the backends a fixture printed under `--nocapture`) and every skip, and do not describe a
workspace run as software-only. A workspace-wide software-adapter switch is worth adding, with two guarantees:
when asked for, tests run on the software adapter or fail, never falling back to the card; and a fixture that
can stall a queue refuses a hardware adapter.

Two fork commits after v1.2.0, both in v1.2.1: `0032e3d` (#1560) reports cumulative in-play pipeline creations and blocked
wait time (what 3.2's end-of-window counter misses); `a9a94f5` (#1549) bounds storage staging for fairness and caps
its workers by installed RAM, so storage timings across it differ.

### 2.3 Harness pieces worth rebuilding

You do not need our scripts; here is what each does and the failure it prevents.

- **A run wrapper** with a lock (one game run at a time: a GPU hang blanks every monitor), a save restored before
  every start, a scripted route, timed presses through the start screens (the fork waits for Start on an idle screen
  after its first compilation), a named settings file, the output kept in a file, and a refusal to time a run with a
  diagnostic set. About 40 of our runs were timed with DRED on because a warning went to a discarded output.
- **A per-run ledger:** one row a run, rebuilt from logs: frame figures, every switch differing from the settings
  file, cold or warm, diagnostics, load time.
- **A matched-draws comparison:** frame time follows draws, so we group each run's frame lines into bands of 3,000
  to 5,000, 5,000 to 7,000, 7,000 to 11,000 and over 11,000 draws a frame, need three lines in a band, warn at five or
  fewer, and warn when two runs' medians in a band are more than 300 draws apart. Refuse runs with markers on, first
  starts and runs without a settle; drop the first minute after the settle (still about 1 ms slow).
- **A settled-scene watcher:** three frame lines in a row at 1,000 draws or more, above a floor frame rate, within
  25% of each other, pipelines quiet. Windows and captures start from the settle, never from launch (a delay counted
  from launch caught the loading cutscene). It cannot tell a heavy, steady cutscene from the world.
- **An in-session flip (ours, not in the fork):** a switch turns on and off every N seconds in one start, each arm
  judged by PresentMon rows inside it, pairs matched by draws. Use arm lengths that do not divide the idle camera's
  cycle (17 or 23 s, not 30), and fix the pairing rule before seeing the data.
- **A recorded-frame replay (ours, not in the fork):** replays one recorded frame with and without a card-side
  change: three minutes, repeatable within 0.1 ms, against 75 minutes of builds and starts. It priced out two ideas
  before they were built and found one worth 5 ms. It cannot price a switch read once at start, nor CPU-side work.
- **Contact sheets** from each run's screen recording (a tile a second) and five frames around any artifact.
- **A picture check against reference stills,** with ffmpeg on named crops. Per crop: SSIM and PSNR against a
  reference of the same view, mean brightness against the reference's, and the share of near-black pixels; a frame
  is "frozen" only when two detectors agree on the recording. A crop "differs" when SSIM falls under 0.90 or mean
  brightness moves more than 1.5%, and only against a reference taken seconds earlier (good frames read SSIM 0.60 to
  0.84 in crops two seconds apart). SSIM cannot see a uniform darkening: our 10% brightness drops passed SSIM on
  every crop and were caught by mean brightness. Sparse specks need a tight crop with an SSIM limit near 1.
- **A preload with a failure list and a ratchet:** one line per program (hash, stage, outcome, reason, ms), and a
  check failing when any reason's count rises or a new reason appears.
- **A conditions record:** every few seconds, what else used the processor, available memory, and whether the game
  was in front. A run that fails it is rerun, not quoted.

## 3. What to look for in a PR, by area

### 3.1 Shader translation
- **Run fixtures at the card's wave size.** The software adapter has no 32-lane waves, so those fixtures skip there;
  three translator faults sat under a green suite until one fixture ran on a card.
- **A shape test is not a pixel:** one passed while the pixel stayed wrong. Draw, read back, compare, on a second
  vendor where possible (an Intel adapter showed undefined behaviour an NVIDIA card hid).
- **Translate with the run's own settings and wave size.** A translate at bare defaults reported "byte-identical"
  and hid 22 compute programs newly refused under real settings; a character's body stopped drawing.
- **Count failures by rule, not message text, and by container hash, not name** (one name covered 49 and 73
  containers). A program refused at pipeline creation never shows in offline counts.
- **A fix can add a fault beside the one it removes.** The release that fixed square blocks in sun shadows very
  likely also added bright specks in the air of one indoor corridor, seen only because that corridor was compared
  before and after; the change responsible has not been isolated. Look indoors and outdoors: a change judged in one
  says nothing of the other.

### 3.2 Pipelines and their caches
- **Derive cache impact from the key, not the folder.** Since v1.3.0 the translation key is scoped. Every program's
  key holds the text of the core `larp-shader` sources (`larp_shader::sources()`, inline `#[cfg(test)]` code
  included; the separate test and auxiliary files in `aux_sources()` and `tests/` are left out), the cache
  module's text (`crates/larp-gpu/src/shader_cache.rs`), the loop limit, the view-heap limits, whether the host
  runs 32-lane waves, the clean-up passes, and the translation switches in `larp_shader::SWITCHES` (among them
  `LARP_LOOP_REPORT`, `LARP_MESH_EDGE_FLAGS`, `LARP_SHADER_LOOP_LIMIT` and `LARP_SHADER_OPT`). The by-hash rule
  tables and the scoped subsystem sources key only the programs they match. Per program it also carries a diagnostics
  mark: in a diagnostics build a few programs with counted candidate bodies key apart, so diagnostics and release
  builds do not share those entries. A rebuild alone keeps players' caches, and so does editing a separate
  `larp-shader` test file. Pipeline blobs have a separate warm-manifest identity, not just an adapter/driver/PIX directory. Its global source digest includes `larp_shader::sources()`, the registered `PIPELINE_SOURCES` (`larp-gpu` pipeline and descriptor sources), hashed dependency records in `Cargo.lock`, and the `rustc` version. The identity also includes `LARP_BUILD_CONFIG`, effective translation settings, diagnostics/site-counting state, replacement mode/open status, driver and host capabilities, static samplers, D3D12 DLL identities, and global switches; each entry adds its own per-pipeline scope (matching per-hash rules, replacement content, and `emit/rect.rs` for rectangle synthesis). Thus a `PIPELINE_SOURCES`, dependency, toolchain or build-configuration change can invalidate warm pipeline manifests even when the translation cache itself survives. The `Cache:` label describes the translation cache only; disclose a warm-manifest rebuild on its own line in the PR template. For example, editing a registered pipeline source with adapter, driver, PIX mode and translation inputs fixed is `Cache: NONE` plus one warm-manifest rebuild. A test counts as the file it sits in, because both digests hash whole files: an inline `#[cfg(test)]` edit in a registered pipeline source is also `Cache: NONE` plus one warm-manifest rebuild, and one in a core `larp-shader` source is `Cache: FULL` plus one. Only a standalone test file outside both lists, such as an unregistered integration test under `crates/larp-shader/tests/`, is neither. The blob directory is additionally scoped by adapter, driver and PIX mode (or the Proton host).
- **No pipeline should be made on the title's drawing thread.** With the wait budget off (the default), a draw whose
  pipeline is not made yet waits for it on the title's own thread, unless it is one the title makes again in every
  frame (`Pending::redrawn` and `State::in_settled_view`, `LARP_PIPELINE_GRACE_MS`): that one is left out until a
  worker has made the pipeline. One stop measured 6,868 ms; the stall report
  showed one thread waiting 2,116 ms, then 1,404 ms, for two pipelines. Two of us had ruled pipelines out because the
  frame line said "0 being made". Check with `LARP_STALL_S=1` on a walk into a new area, plus a trace.
- **The wait budget skips a late pipeline once, then waits for it in full.** With `LARP_PIPELINE_WAIT_MS` set, the
  first draw that finds its pipeline unmade waits out the budget and is dropped; every later ask takes the default
  path and waits until it is made (`dropped_once`, #335, so that a one-time draw is lost only once): for another
  thread's make, or in the default wait, which can make the pipeline on the title's own thread. "Lasting" pipelines
  (whose loss persists) never take the budget and wait in full from the first ask. One such wait measured 3,391 ms
  at world entry with the budget at 8 ms (a quad-mask variant a worker was making). So the budget alone does not
  remove a first visit's stops, and a warm cache hides them. Judge a pipeline-wait change on ground the cache has
  not seen, and count the log's `waited for its pipeline in play` lines.
- **A speed option must not change the picture.** As of v1.2.0, `8a945e6be` let quad-mask variants skip the opt-in
  wait budget and draw with their base pipeline until made; the base ignores the title's quad sample mask, so a
  dithered fade draws solid until its variant exists. Its test asserted the skip. The fork has since changed this
  again in `d241fd1` (#1640, in v1.2.1): "a quad mask variant never holds the title's frame, and stays made
  once made". Look in the game with such an option on, while pipelines are still being made, and count the draws
  that take the fallback.
- **A build's first start is a warm-up, never a measurement or a picture verdict.** It builds pipelines in the
  world's first minutes and drops draws meanwhile. On this one PC, v1.2.0's first cold start took 24 minutes; with
  every shader translated ahead (a preload of 13 min 46 s), the next build's first start reached the world in about
  3 minutes, making 81,548 pipelines in about 1.5 minutes. On an earlier build an empty pipeline library lost
  characters' heads for a whole session.
- **A warm-up helps only if its keys match.** On an earlier build it cut a compile from 143 to 10 ms median, but every
  remaining slow compile had its static samplers in another order than the warm-up's. A preload PR reports
  first-use waits in play after it.

### 3.3 The frame and pacing
- **Frame time follows draws:** about 2.9 ms per 1,000 draws on an earlier build here. Compare at matched draws.
- **Frame generation counts only while the game's window is in front.** On one PC and driver it also added nothing,
  silently, while PresentMon's present mode read "Hardware Composed: Independent Flip": check the present mode first.
- **Nothing else runs beside a timed start.** Compilers beside the game read 19 fps where the same view read 24 with
  none; a video decode beside a measured turn spoiled its control; two batch audio jobs of another program took
  about nine cores and part of the card, and a walk read 13 fps until they were paused, then 35. Holding compilers
  is not enough: sample every process and the card's engines for a few seconds before the start, and name what
  you find.

### 3.4 Upscalers and anti-aliasing
- **Do not drop one of the title's own passes because an upscaler "replaces" it:** section 4.
- **Judge temporal effects over a strip of frames at a fixed time after a load,** not one frame: hair, soft edges
  and lighting settle over the first seconds.
- **An unknown setting value must never stop a start.** A preset one build wrote into a shared settings file
  refused every start of another build that does not know it.

### 3.5 Storage, streaming and memory
- **Late detail after a load may be streaming, not rendering; do not decide from timing alone.** About 16 GB streams
  in the two minutes after world entry here. One fault (hair drawn pale for the first minutes) fitted that tail on
  one run and outlasted it on the next, so it stays open. Read a storage timeline over the same minutes before a
  picture fix, and say "unresolved" until two runs agree.
- **A ranged `VirtualAlloc2` search in a full window may never return:** a test spun a core in the kernel, `taskkill
  /F` hung, only a restart cleared it. Fixtures walk the window's regions and fail on a deadline.
- **Available memory changes what a memory comparison measures:** pairs taken with under 1 GB available showed 4 GB
  more saving than the switch gives. Quote the lowest available memory; compare peaks of whole runs.
- **Vendors and card sizes differ.** NVIDIA's shader-visible view heap stops at 1,000,000 views where AMD took the
  title's whole heap; a 16 GB card at 4K output spilled into shared memory and ran a 32 GB PC out.

### 3.6 Threads, locks and the system-call layer
- **Design before code where correctness rests on lock order, races or memory ordering.** A half-page note (who
  holds what, in which order, which stores must be seen by which reads) is read by a second reviewer before code is
  written, then the code once. On one day, every such piece we built straight to code was rejected at review, at
  about an hour a round.
- **Keep the title's memory protocol.** A review rejected one audio change because it replaced the runtime's volatile
  store into the title's memory with an atomic release store, which gives no synchronization with a title polling
  that word. It landed after two rejected rounds, with the original store restored and a fixture checking the word
  before and after it. Add a stress fixture too: the contended path many times on several threads, with a deadline,
  so a lost wakeup or a deadlock fails the test instead of hanging the suite.

### 3.7 Input, audio, saves, settings
- **Save code is tested against what Windows does:** an antivirus or indexer holding a file, a crash between two
  steps, names differing only in case. Reviews of a save store found a transient hold could make the only whole
  save look absent, and deleting one slot could delete a differently cased older one.
- **Test pad effects on the device:** effects written by one path never reached a pad another library had opened.
- **Several sources set one value** (environment, settings file, menu file, a saved menu choice), and an in-game
  menu can write back into its file. Read the start's log line, not the file you edited.

### 3.8 Tests
- **A test that returns early when its prerequisite is missing still reports ok.** Ours print "skipped" and pass
  when an outside compiler is not configured. Count those before counting a pass.
- **`cargo test --workspace` on a contributor's PC draws on their card.** A fixture that left a queue stalled reset
  the card's engine 32 times in an hour; other tests opened visible windows and took keyboard focus from a running
  game. Fixtures that can stall refuse a hardware adapter; presenting tests draw off-screen.
- **Run the debug layer over the software-adapter fixtures.** It is silent about a target-format mismatch unless a
  pixel stage writes the target, so a fixture needs one to catch it.
- **One build folder per worktree.** Two worktrees sharing one `CARGO_TARGET_DIR` linked one's crate into the other's
  tests and ran the other's test binary ("running 0 tests").
- **A clippy run done in about a second may have checked nothing** (one "passed" in 0.1 s from cache): clean the
  members and rerun. A workspace run with `-D warnings` does not lint a crate whose dependency failed: lint each
  changed crate alone too (`-p <crate> --all-targets --no-deps`).

### 3.9 Packaging and antivirus
- **Never start an unsigned helper hidden, or copy one under another program's name.** Our own test stand-ins (not
  the fork's), built that way, were flagged 57 times in three days by Windows Defender's behaviour detection; a
  shipped helper started so would be flagged on players' PCs. Never answer with an exclusion.
- **Give the exe its version details and strip build paths.** A Rust exe has no product or company name unless its
  build script writes them (the publisher Windows shows comes from code signing), which antivirus heuristics mark
  down. Build paths leak twice: through panic messages unless remapped (`--remap-path-prefix`), and through the
  linker's PDB path.
- **Log bundles keep the start of each log** (switches, output size, adapter): one that kept only the last 4 MB lost
  exactly the lines support needed.

## 4. Case study: the anti-aliasing bypass

Blame-free: each step was reasonable on its own.

1. **The change.** `b76c36c`, "fix(settings): bypass game TAA when an external upscaler is active", sets the title's
   `taa` setting to 0 whenever DLSS, FSR or DittoSR answers the title's upscaler and the player set no TAA value, to
   prevent double temporal filtering. It added an opt-out, `LARP_KEEP_GAME_TAA=1`, and a unit test asserting the
   bypass.
2. **The scope.** The default upscaler is DLSS where ready, else FSR, so on most RTX and recent Radeon cards a default
   start runs the title with its TAA off. First tagged in v1.1.10.
3. **What players see.** Walls lit by bounce or sky light show a mosaic of bright squares; shadow edges on clothes
   step in blocks: effects the title renders noisy and resolves over time lose that temporal pass, which the `taa`
   setting appears to gate and the upscaler does not replace.
4. **How it was found.** Not by a test or a report, but by a person comparing the picture with an older build. The
   cause came from the log line `ours put in: … taa 0 (the title's 2)`, a comparison with v1.1.7 at the same save and
   spot, and one start of the same build with `LARP_KEEP_GAME_TAA=1`, which showed neither fault.
5. **What it cost.** About six hours from the tag to a confirmed cause; the confirming start took minutes once the
   log line was read. The default is unchanged in tag v1.2.0; the fork has since reverted the bypass and removed
   the opt-out in `e6f4f6c`, released in v1.2.1.

**Three checks that would have caught it before release:**
- **A default-settings diff between tags:** start the last tag and the candidate at defaults and diff the
  `ours put in:` line. `taa 0 (the title's 2)` appearing is a changed default that needs a reviewer's yes.
- **Stills at fixed spots against the last tag,** with the default upscaler: one indoor spot with bounce light, one
  cutscene. The mosaic is large and constant; one still shows it.
- **A premise test in one session:** the PR's own opt-out made it a single start, the same view with and without
  `LARP_KEEP_GAME_TAA=1`. "Prevents double filtering" is a claim about the picture and needs a picture.

## 5. A minimal regression gate a volunteer project can afford

"Both ways" below means once plain and once with `--features diagnostics`. After v1.2.0 the fork
gained a merge queue (`31e3e85`) and code owners on crate manifests and shader cache paths (`5f58c82`, `a520df3`):
the machine checks below belong in that queue.

**Every PR (machine only):**
- `cargo test --workspace`, each test printing its adapter, early returns counted; the debug layer on for the
  software-adapter fixtures, no new error allowed.
- `cargo check --workspace --features diagnostics` and `cargo build --release -p larp`, as today.
- `cargo clippy --workspace --all-targets` both ways, compared with the base's findings by crate, file and lint (not
  line), plus each changed crate alone with `--no-deps`.
- An asset check. CI today blocks binary and archive files by extension; a scan of added text files for dumps,
  listings, hex tables and save data would add the cases an extension cannot show.
- A line saying whether players' caches survive, derived from the key (3.2), not from the folders touched.

**Before a tag (one person, about an hour, an NVIDIA and if possible an AMD card):**
- One cold and one warm start on a fixed save and route, hands off, nothing else running.
- PresentMon on the warm start from the settle, against the last tag's at matched draws: median, p95, frames over
  100 ms. A difference inside the spread of two starts of one build is "no call".
- Stills at three to five fixed spots (indoor, outdoor, a cutscene) compared with the last tag's on crops.
- The `ours put in:` line diffed against the last tag: unchanged, or each change in the release notes.
- The preload's failure list against the last tag's: no new reason, no higher count.
- One short start with the debug layer on (a small scene, a minute): no new error.

**Before a release:** a 30-minute soak with area changes, a reload of the save and a focus change, logging commit,
available memory, card memory and the process's handle count. Judge the slope, not one reading: a fault called fixed
from four short orbits was back in a five-minute session, and a player's frame rate fell to 5 to 10 fps after about
five minutes with system and card memory full.

**What a reviewer asks for, by kind of change:**

| Kind | Ask for |
|---|---|
| Translator or replacement shader | A fixture failing before and passing after, run on a card at its wave size; translate counts with settings named; stills indoors and outdoors |
| A default, or a setting passed to the title | The `ours put in:` diff; stills both ways in one session with the opt-out |
| Speed: whole-game frame rate or pacing | PresentMon at matched draws, several starts a side (an in-session flip where a build has one); a look while pipelines are still being made |
| Speed: one function or resource path | A focused before/after of that path in the repo's style: an `#[ignore]` benchmark with its run command, or a bench target (`docs/agents/hot-paths.md`, `docs/agents/pull-requests.md`). No whole-game run is needed for a claim scoped to that path |
| Pipelines and caches | The cache line justified from the key; first-use waits in play with the stall report on |
| Locks, threads, memory ordering | The design note, read before the code; a stress fixture |
| Memory or storage | Peaks from a counter log over whole runs, lowest available memory; a run on a 16 GB card or smaller |
| Anything that draws or presents by default | One unattended start before merge (a counter overlay that passed its unit tests and a review hung the card at its first present, four starts of four) |
| Tests | No card stalls, no windows, adapter printed |
| Packaging or helpers | Version details, no hidden or renamed helper starts, a Defender scan |

## 6. Additions to the PR template, and a reviewer checklist

**Reviewer checklist:**
- [ ] Does it change what the title is told (a setting, a pass, a default)? Then the `ours put in:` diff and stills are attached.
- [ ] Do the tests assert the new behaviour or the outcome a player sees? If only the behaviour, ask for the look.
- [ ] Is a frame-rate or pacing number from PresentMon, warm, at matched draws, diagnostics off, several starts a side, and larger than the start-to-start spread? Is a claim for one function or path backed by a focused before/after of that path (`docs/agents/hot-paths.md`), and scoped to it?
- [ ] Is the cache impact derived from the key, test-file edits in `larp-shader` included?
- [ ] Is the changed path reached under default settings? (Find the switch's log line or counter in the "on" run.)
- [ ] For a fix: was the fault looked for in an older build, and does a fixture fail before it?
- [ ] Does it remove or bypass one of the title's own passes? Ask what replaces its output, shown on screen.
- [ ] The kind-specific asks in section 5's table are met (tests, locks, helpers included).
- [ ] Do callers and siblings of the change still hold? Read the functions, not only the hunks.

## 7. Traps in measuring: how we fooled ourselves

Sections 1 to 3 hold the rules; these are the ways we broke them.

- **A diagnostic left on faked a regression for six hours,** while every ledger row said DRED was on. Diff two runs'
  log headers before reading code.
- **A judge tuned after seeing the data** called differences that were not there in about a third of bands. Fix the
  pairing and decision rule before the run, and read the arms yourself.
- **A counter's label is not its meaning.** Beside "0 being made", a lock-wait figure counted only some of the lock's
  takers (38 ms against 108 ms at every site). A counter supports a cause only if it differs between runs with and
  without the symptom; read the code that increments it.
- **The trace changed what it measured.** A file-mode trace wrote about 24 GB a minute during pipeline making and
  slowed that making to about 6 a second; an earlier one's stop wrote 64 GB, filled the disk and saved nothing.
- **Instruments cost.** A per-frame thread census used about 200 ms of kernel time a frame and pushed out the lines it
  existed for; a dump tool changed the picture of the run that dumped.
- **Things ran elsewhere or not at all:** a switch from another naming scheme did nothing and tests drew on the
  hardware; gates reported for one GPU ran on a laptop's integrated one; a four-start comparison compared four
  identical runs because another switch disabled the one under test.
- **Starts never share a view.** The idle camera cuts away about 45 s after the last input, and a random idle pose
  darkened whole frames by about 2 code values in a third of starts. Compare the same shot cut from both recordings.
- **A comparison can compare black with black:** a replay's single-image output was flat black, so "identical" meant
  nothing. Check the inputs are real pictures before reading a score.
