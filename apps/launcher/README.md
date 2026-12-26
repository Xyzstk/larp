# LarpCity Launcher

A small desktop program that sets up, updates and starts LARP. Windows first, Linux second.

It finds your graphics card, offers the LARP build made for it, downloads and checks that build, remembers your game folder, edits LARP's settings files for you, starts the Series X or Series S profile, and collects logs for a bug report in one click.

> **Before any release (TODO).** This needs Voltage's license grant and owsware's OK for the art before release. The backend follows the design of Voltage's launcher, whose repository declares `GPL-3.0-or-later` in `Cargo.toml` but has no licence file, and the badge and wordmark are owsware's. Nothing here has been published.

## What it does

| Area | What you get |
|---|---|
| First start | Four steps, as in owsware's mockups: choose the game folder (the one with `appxmanifest.xml` and the game's executable), choose where saves and cache live, choose the light or dark look. A player without settings or saves is also asked whether the game opens in full screen or in a window. The folder can be picked, typed (the field says at once whether the manifest is there) or found for you ("Find it for me" looks in the `XboxGames` folder of each drive). |
| Home | The game's own title, icon and banner (read from your folder, never shipped; a banner picture of your own can be chosen instead), LARP version, PLAY / STOP, console profile (Series X or Series S), playtime, last played, sessions, average FPS, and as many achievements as fit in one row. |
| Versions | Card and system detection, the right build per card (NVIDIA, AMD, Intel Arc, Linux), pre-releases shown, install, repair, update, one step back. |
| Downloads | HTTPS only, resumable, every file checked against its published SHA-256 before anything is unpacked. A file without a published checksum is refused. |
| Game files | Finds `.rpf` files that are missing, cut off or partly zeros after an interrupted copy, and says what to do about each. Quick (samples) or complete, read-only. |
| Updates | Program files are replaced; `data`, `cache`, `logs`, `mods`, `user.env`, `user.ps1`, `options.ini`, `controls.ini`, `bindings.ini` and `game-dir.txt` are never touched. The files an update replaced are kept for one "Go back". An update or a "Go back" that fails partway is undone as a whole (files, version record and the earlier "Go back" together), and one cut short by a crash is undone at the next start. The folder that holds the files of the version before is deleted only when its plan was read and every file in it is back in place; a plan that is there and cannot be read (in use by another program, damaged) is not taken for a missing one: the folder is left as it is and the message names it. |
| Shader cache | Finds the cache of an older Larp folder when a new version sits in a new folder without one, and copies it after asking (size and free space shown, can be cancelled, the old folder only read). |
| Disk space | Settings says what the shader cache, logs, save backups and packages take, counted in the background, and clears the compiled shaders of graphics drivers and LARP versions that are gone, after asking. Never while the game is open, never through links, never saves. |
| Settings | 37 documented switches in 7 groups (display, upscaling and frame generation, performance, input, mods and safety, diagnostics, controls file), written to the file LARP reads (`user.env`, `options.ini`, `controls.ini`; on Linux `~/.config/larp/launch.ini`). Those the F10 menu has too go to that menu's own files (`settings.ini`, `menu_style.ini`), so F10 can still change them. Comments, order and line endings of your files are kept. Each switch has "Default", and one button resets them all. "Use recommended settings" shows what LARP's own table (`crates/larp-recommend`) gives for the card, sets it when the player agrees, and can put the old values back. `controls.ini` is edited only when the game has written one, and its key bindings are never touched. A file that is not UTF-8 text is left alone. Input presets match LARP's keyboard and gamepad launchers. A button opens your own `user.env` (Linux: `launch.ini`) in a text editor and makes it first if there is none; what you write there is taken over before the launcher writes the file. |
| Saves | Bring in the saves of another Larp folder (shown first, current saves backed up, the other folder only read), back up, restore (your current saves are backed up first; `saves` and `storage` always move together, and both are put back if either cannot be replaced), open the folder. Copied by itself before the game starts and after it has closed when the saves have changed: on by default, the newest 10 of these copies are kept, and a copy that fails never keeps the game from starting. |
| Save sync | Play on one PC and go on with another, through a folder both see (OneDrive, Google Drive, Dropbox, Syncthing, a network share, a USB stick). Off until a folder is chosen. Newer saves are brought in at PLAY, after a backup, and sent when the game has closed. If both PCs have new saves the player chooses, and the others are kept as a backup. See [Launcher, Save sync](../../docs/launcher.md#save-sync). |
| Mods | The mods of all three folders LARP's loader reads (`Larp\mods`, `Larp\bin\mods`, `%LOCALAPPDATA%\larp\mods`), folder by folder, each with a switch (off is a rename to `.off`, never a delete) and a note when a namesake in an earlier folder is loaded in its place. "Start without any mods" covers all three. `.dll` / `.asi` files dropped on the page are copied into the folder you choose (never beside or over a mod of the same name). A script hook installed as `xinput1_4.dll` beside `larp.exe` is outside that loader: it is shown in a row of its own, with the note that "Start without any mods" does not switch it off, and is never renamed or touched. |
| A new version in a new folder | The launcher notices that it sits in another Larp folder than the one set, and Home asks which to use. The new folder gets your settings, play time and achievements if nobody has played from it, and you are asked about the saves. The old folder is only read. "Keep" is remembered for that build. |
| Browse mods | A second tab of the Mods page: links to mods made by other people, by category, each with author, licence, what it needs and an "Open page" button to the author's own page. Links only: nothing is downloaded, installed or shipped. The list is `assets/mods-catalog.json`, built into the program. |
| Achievements | Progress LARP recorded locally. Names and pictures only from a pack folder you supply. |
| Console | What LARP prints while the game runs, copy, and "Collect logs for a bug report": one zip with `play.log`, crash lists, settings and system information, with your user name, home folder, PC name and game folder replaced. Saves are never included; a crash dump only if you tick it. |
| Its own files | Settings and statistics are saved whole, through a temporary file. A settings or statistics file that is there and cannot be understood is copied to `config.unreadable.json` / `stats.unreadable.json` before the defaults replace it; one that cannot be read at all is left alone, the defaults are used for that run and nothing is saved over it. Either way a message says so. |
| A run that fails | The message names the exit code and, under it, the reason from the end of `play.log`: in plain words for a missing `shader-replace` folder, a lost graphics driver, a card LARP does not support and a crash, else the last error line. Recognized local paths are shortened and known personal roots masked; check the message before sharing a screenshot. **Collect logs** in the message makes the zip for a report. |
| Search | Ctrl+K finds pages, actions and every setting. |
| While you play | The launcher stays open, or is minimised and comes back when the game ends (Settings, Game and folders). It is not closed: it records the session and says when the game crashed. |
| New versions | At its start the launcher asks the release source (git.larpcity.xyz) for the list of versions, and Home says when a newer one is there for the installed build (NVIDIA, AMD, Intel Arc or Linux). Nothing is downloaded or installed until you choose it in Versions. A look that fails is noted in the Console only. |
| Links | Support on Ko-fi, Website (larpcity.xyz, the one community link), About. |
| Discord | Rich presence, off until enabled and an application ID is set; the section is shown only when already configured. |
| Launcher updates | A notice only, from an address already configured; it never downloads or replaces the launcher. |
| NVIDIA shader heap | Windows with an NVIDIA card: Settings says whether it is set for `larp.exe`, the size recommended for the card's memory, and has the command to copy for an administrator's PowerShell. Home has a note while it is too small. |

## Accessibility

- Every control is reachable with Tab; Enter or Space activates; Esc closes dialogs; Ctrl+K opens search; Page Up and Page Down scroll, and a page that scrolls has a named scroll bar that takes Up, Down, Home and End.
- Focus rings appear when the keyboard is used (Tab or an arrow key) and not after a mouse click.
- Every control has a name for screen readers (AccessKit: UI Automation on Windows, AT-SPI on Linux). A test walks every page and fails on an unnamed control or an unnamed Tab stop.
- Both looks meet WCAG AA contrast (4.5:1 text, 3:1 for control outlines and focus); a test computes the ratios from the palette.
- Text size from 80 % to 200 %; "Reduce motion" removes animations; an option uses the system's title bar instead of the built-in one.
- Nothing is told by colour alone: messages start with "Note", "Done" or "Problem" and carry a mark, the current tab is an outlined pill, a switch shows its state by the side its knob is on (and says "On" or "Off" in Settings), the chosen look has a check badge, risky switches say "[Experimental]".
- Notes and confirmations leave after 8 seconds unless the pointer or the keyboard is on them; problems stay until dismissed; every message is also in the Console.
- The layout follows the window: below about 780 points of width the rows stack, the tabs keep only their icons and the settings grid puts each control under its label. Checked at 1400x800, 1280x720, 1024x640 and at 150 % text.

## Why egui

The launcher is native Rust on [egui](https://github.com/emilk/egui)/eframe with the OpenGL (glow) renderer and AccessKit:

- **One small file.** No WebView2 or other runtime to install, no installer, no helper processes. Measured figures are in the table below.
- **Accessibility is built in.** AccessKit gives a real platform accessibility tree on Windows and Linux.
- **Same toolkit as the launcher it descends from**, so its tested ideas carry over without a rewrite.
- **It idles.** egui repaints only on input. While a game or a download runs the window refreshes once a second; otherwise it draws nothing.
- **Testable headless.** The whole interface runs in tests without a window (`egui_kittest`), which is how the keyboard and accessibility checks work.

The cost: egui draws its own widgets, so they do not look like system controls, and text input methods are less polished than a native text box.

| Measure (Windows 11, release build) | Value |
|---|---|
| Program size | 5.53 MiB (5,797,888 bytes), one file, fonts and logos inside |
| Start | about 0.27 s to the third drawn frame (median of 7 starts) |
| Memory when idle | 83 MiB working set, 84 MiB private |
| Processor use when idle | 16 ms of processor time in 30 s (0.05 % of one core) |


## What it never does

- No telemetry, no account, no background service, no scheduled task, no autostart.
- No network use except: the release list of the sources in Settings (asked for at the start and in Versions, cached; "anything new?" requests only), the files you choose to install, and the update notice if you configured one.
- A `GITHUB_TOKEN` in the environment is sent to `api.github.com` and nowhere else.
- It does not contain, download, unpack or decrypt any game. It names no game: the title, icon and banner on screen come from your own game folder while the program runs.
- It loads no code from its own folder or from a download: it starts LARP's own `series-x.cmd` / `series-s.cmd` (Linux: `linux/run.sh`), and on Windows with an NVIDIA card `larp.exe nv-profile`, which only reads the driver's shader heap. It asks for no administrator rights.

## Build, run, test

```
cargo build --release          # target/release/larpcity-launcher(.exe)
cargo test                     # unit, end-to-end and interface tests
larpcity-launcher --demo <folder>
```

`--demo <folder>` builds a made-up game folder and a stand-in Larp folder under `<folder>` and runs against them, so the interface can be tried without LARP or a game. The demo runs as a made-up player whose home folder is inside `<folder>` too, so the settings, saves, logs and mods LARP keeps outside the Larp folder (on Linux nearly all of them) are stand-ins as well; the tests run the same way. A real player's files are never read or changed by either. `--screenshots <folder>` (with `--demo`) saves a picture of every screen in both looks.

The package is on its own, outside the LARP workspace, with its own `Cargo.lock`, so the toolkit's dependencies do not enter the main lockfile. It shares one crate with `larp.exe`, `crates/larp-archives` (the check of the game files), which has no dependencies. When it lives at `apps/launcher` in the LARP repository, the root `Cargo.toml` needs `exclude = ["apps/launcher"]` under `[workspace]` (the `apps/*` member pattern would otherwise claim it).

### Linux

At run time the launcher needs the usual desktop libraries (X11 or Wayland, OpenGL), and:

- on X11, `libxkbcommon-x11` (package `libxkbcommon-x11-0` on Debian and Ubuntu, `libxkbcommon-x11` on Fedora and Arch). Without it the window cannot be opened; the launcher says so in the terminal, and in a dialog if there is one, before it tries. Wayland does not need it.
- `zenity` or `kdialog` for the folder dialog. Without either the launcher says so, and the folder can always be typed instead.
- `xdg-open` (package `xdg-utils`) to open links and folders. When it is missing, or has no program set up for a link, the launcher says which.

LARP on Linux is the Windows `larp.exe` run under Proton by `linux/run.sh`, and that script decides where things are. The launcher follows its rules, in one place (`core::larp::places`):

| What | Where |
|---|---|
| Switches the Settings page writes | `~/.config/larp/launch.ini`, read as `run.sh` reads it (`;` comments, quotes taken off). `run.sh` passes on only the 37 switches it lists; the other settings are shown switched off with "Not used by the Linux build of LARP" (among them "Start without any mods" and the input presets). |
| Folder settings | `~/.config/larp/linux.env`, as `KEY='Z:\home\...'` lines (the path as `larp.exe` is given it). The file is a shell script; the launcher reads plain `NAME=value` lines in it and never runs it. |
| Saves, cache, play log | `~/.local/share/larp/data`, `~/.cache/larp`, `~/.local/share/larp/play.log`, or wherever `LARP_HOME`, `LARP_LINUX_DATA`, `LARP_LINUX_CACHE`, `LARP_LINUX_LOG`, `LARP_DATA_DIR`, `LARP_CACHE_DIR`, the `XDG_*` folders or `linux.env` put them. |
| Mods | `Larp/mods`, `Larp/bin/mods`, and `AppData/Local/larp/mods` of the user `steamuser` inside the Proton prefix (`$WINEPREFIX`, by default `~/.local/share/larp/pfx`). |

The game is started as `bash linux/run.sh <game exe> -- --console series-x|series-s`, with `-- -skipToIIS` added unless "Keep the game's intro video" is on, as the Windows launchers do. Stop asks the whole process group to end, waits up to five seconds so `run.sh` can tidy up, then ends what is left. "Find it for me" looks in the `XboxGames` folder of each drive mounted under `/mnt`, `/media/<user>` and `/run/media/<user>`, and in `~/Games`.

### Where things are kept

| What | Windows | Linux |
|---|---|---|
| Launcher settings, statistics, release list | `%LOCALAPPDATA%\LarpCity Launcher` | `~/.local/share/larpcity-launcher` |
| Log of the launcher's own starts | `start.log` in that folder | same |
| Downloads (only the last package is kept), save backups, reports | `downloads`, `save-backups`, `reports` in that folder | same |
| Which save backups the launcher made by itself | `save-copies.json` in that folder | same |
| What the save sync last did, and its random id for this PC | `save-sync.json` in that folder | same |
| LARP, when the launcher downloaded it | `Larp` in that folder | same |
| LARP, when the launcher sits inside a Larp folder | that folder, found automatically | same |

Set `LARPCITY_LAUNCHER_HOME` to keep all of it somewhere else (a portable copy).

## Code map

- `src/core/` has no interface code and holds the unit tests: `gpu` (card detection), `releases` (sources, build choice, checksums, cached list), `net` (HTTPS policy), `download` (resume, SHA-256), `ziputil` (safe unpacking), `install` (staged update, rollback, recovery), `failpoint` (failure injection for the recovery tests), `larp` (launch contract, process tree, where the player's files are on each system), `userenv` (whose folders: the real player's, or a made-up one for tests and the demo), `inifile` and `settings_schema` (settings files, and which of them each system reads), `gamesettings` (the F10 menu's own files), `safemode` (LARP's safe mode as its log tells it), `endreason` (why a run failed, from the end of its log), `saves`, `savesync` (`decide`: what to do, from content and history, as pure functions; `store`: the shared folder; `places`: cloud folders to offer), `mods` (the three folders, the hook beside the program), `catalog` (the Browse list), `achievements`, `stats`, `logs` (report zip, redaction), `game` (manifest reading), `update`, `discord`, `links`, `search`.
- `src/ui/` is the interface: `app` (state and actions), `views` (the window's frame and messages) with one module a screen under `views/`, `widgets`, `theme` (palette, fonts and contrast tests).
- `src/demo.rs` builds the made-up setup used by tests and `--demo`.
- `src/core/savecopies.rs` makes the copies of the saves around a session.
- `src/core/shaderheap.rs` reads NVIDIA's shader heap, as `larp.exe nv-profile` tells it.
- `tests/` has the end-to-end test (a local HTTP server and fixture releases), the interface tests and a guard that the tree names no game.

## Credits

- **Voltage (Hi_Voltag3)**, [C650Server/larpcity-launcher](https://github.com/C650Server/larpcity-launcher): the original launcher. Its ideas are the base of this backend: card detection and the asset-name rule per card, streaming SHA-256 verification, zip extraction through enclosed names with links skipped, staged install with a rename into place, and the launch contract (`game-dir.txt` as UTF-8 without a byte-order mark, `cmd /D /S /C call series-x.cmd`, `bash linux/run.sh`). The code here was written fresh against that design; its game-specific data and bundled files were not carried over.
- **owsware**: the interface design (onboarding, main window, palette) and the LarpCity palm badge and wordmark in `assets/`. The PNGs are scaled-down copies of his exports; the source SVGs should come from him before release.
- **Inter**, by The Inter Project Authors ([rsms/inter](https://github.com/rsms/inter)), under the SIL Open Font License 1.1: the typeface, in three weights cut down to Latin (about 59 KB each) in `assets/fonts/`, with its licence beside it. egui's own font has a single light weight, which left titles and values without emphasis.
- **The LarpCity contributors**: LARP itself and its documentation, which the settings list follows.

## Licence

`GPL-3.0-or-later`, to match LARP. See the TODO at the top: the licence position of the upstream launcher and permission for the artwork must be settled before this is released.

## Not in this version

- Optional third-party runtimes (for example an upscaler's files): needs a manifest of pinned versions and hashes from the maintainers.
- Sources that publish `.7z` packages or no checksums.
- A program icon and version resource in the `.exe`, and code signing.
- A key-binding editor, translations.
- macOS.
