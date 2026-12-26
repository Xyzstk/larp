# LarpCity Launcher

The launcher is an optional window in front of the same files the `.cmd` launchers use. It sets up LARP, keeps it up to date, edits its settings and starts the game. Everything it does can still be done by hand as described in [Setup and quickstart](setup-and-quickstart.md); the launcher changes no file format and adds no service.

Its source is in `apps/launcher`. It is built on Voltage's (Hi_Voltag3) launcher design, with the interface and logos by owsware.

## First start

1. **Select Your Game Folder.** Choose the folder that holds `appxmanifest.xml` and the game's executable, or type its path and press Enter; the line under the field says whether the manifest is there. **Find it for me** looks in the `XboxGames` folder of each drive and takes the game it finds (or lists them when there are several). The launcher reads the game's name, version, icon and banner from that folder to show them; it copies nothing out of it.
2. **Saves and Cache.** Keep the defaults (`data` and `cache` inside the Larp folder) or choose other folders. The compiled shader cache is several GB, so a fast drive with room helps.
3. **How Should the Game Open?** Full screen or a window. Full screen is marked, and **Continue** uses the marked answer. It is kept as **Window mode** in Settings and in the F10 menu, so you can change it at any time, or press `Alt + Enter` while you play. You are asked only if there are no settings and no saves yet; otherwise nothing is changed.
4. **Choose Your Look.** Light or dark. This and the text size can be changed later in Settings.

If the launcher is started from inside an unpacked LARP release (it sits in the `Larp` folder or beside it), it uses that copy. Otherwise it offers to download LARP on the Versions page.

If another Larp folder is set already, because you unpacked a new version beside the old one, Home says which version **PLAY** starts and asks:

- **Use the launcher's folder** switches to the folder the launcher sits in. If nobody has played from it yet, `user.env`, `user.ps1`, `controls.ini`, `bindings.ini`, the values of `options.ini`, what you set in the F10 menu, the play time and the achievements come along, and you are asked whether to copy the saves. Files that are there already are not replaced. The old folder is only read, and mods stay there.
- **Keep the folder in use** changes nothing. The launcher does not ask again about that version. **Use another Larp folder** in Settings changes it later.

## Home

- **PLAY** starts the profile chosen under **Console**: Series X or Series S. It runs LARP's own `series-x.cmd` or `series-s.cmd` (on Linux `linux/run.sh`), exactly as a double-click would. While the game runs the button reads **STOP**, which ends the game and whatever it started, and nothing else; afterwards the launcher says "Stopped", not that the game failed. While Series X is chosen on a card with less than 10 GB of memory, a line under PLAY recommends Series S (see [Recommended settings](recommended-settings.md)); the choice stays yours. On such a card the launcher starts with Series S if the saves folder is still empty when the first setup ends.
- On a card with 6 GB of memory or less, Home offers the **Small graphics card profile**: Series S at 1280x720 with lower textures, a shorter draw distance and fewer cars (the whole list is in [Recommended settings](recommended-settings.md#one-switch-for-cards-with-6-gb-or-less)). **Use the profile** switches it on for the next start, **No thanks** puts the offer away for good. Nothing is changed before you choose. The switch is also in Settings under Performance and in the F10 menu under Memory; your own settings are kept and come back when it is off. While it is on, **Console** shows Series S and cannot be changed.
- **Playtime**, **Last Played**, **Sessions Played**, **Longest Session** and **Average FPS** come from LARP's `playtime.txt`, from `logs\play.log` and from the sessions the launcher saw. Average FPS counts only frames of the 3D scene, not menus and loading screens.
- **Achievements** shows the progress LARP recorded on this PC: as many as fit in a row, and **View all** for the rest.
- The launcher stays open while you play. **While the game runs** in Settings, under Game and folders, minimises it instead; it comes back when the game ends, also when the start failed. It is not closed, because then the frame rate of the session, the message about a crash and **STOP** would be lost, and a launcher opened again would not know that the game runs. On Linux with Wayland a program cannot bring its own window back, so open it from the taskbar there.
- The banner is the picture your game's manifest names. Right-click it, or use **Banner picture** in Settings, to choose another picture of your own; only its path is remembered.

## Versions

The launcher reads your graphics card once and offers the build for it:

| Card | Package |
|---|---|
| NVIDIA | `larp-<version>-windows-FULL.zip` |
| AMD | `larp-<version>-windows-amd-FULL.zip` |
| Intel Arc | `larp-<version>-windows-arc-FULL.zip` |
| Linux | `larp-<version>-linux-FULL.zip` |

With a built-in and a separate card in one PC, the separate card decides. If no card is recognised, every build is listed and "Build for" lets you choose.

- **Install / Switch to / Repair** download the package, check it against the release's `SHA256SUMS.txt`, and only then unpack it. A package whose checksum is missing or wrong is refused and deleted. An interrupted download continues where it stopped.
- An **update** replaces program files only. Your `data`, `cache`, `logs`, `mods`, `user.env`, `user.ps1`, `options.ini`, `controls.ini`, `bindings.ini` and `game-dir.txt` stay as they are, so the shader cache is kept.
- **Go back to <version>** returns the program files to what they were before the last install. One step is kept.
- An install or a **Go back** that fails partway is undone as a whole: the files, the version shown and the earlier **Go back** stay as they were. If the launcher or the PC stops in the middle, the launcher settles it at its next start and before it installs, goes back or starts the game.
- **New versions.** When the launcher starts and LARP is installed, it asks git.larpcity.xyz for the list of versions, at most once in 30 minutes. If there is a newer one for your build (NVIDIA, AMD, Intel Arc or Linux), Home says so and leads you to Versions. Nothing is downloaded or installed until you choose it there. The request needs no account and carries nothing but the launcher's version number. If it fails, the game starts as usual and only the Console mentions it.
- **Use an existing Larp folder** points the launcher at a copy you unpacked yourself.

### Copying the shader cache of an older version

A new version unpacked into a new folder starts with an empty `cache`. The game then compiles its shaders and pipelines again, and because it also lacks the list of the pipelines used before, much of that happens while you play, as long stutters.

When the Larp folder in use has no cache to speak of, the launcher looks for an older one: in the Larp folders it was used with before, its own download folder, and the folders beside this Larp folder or beside the folder that one is in. It looks at no other place and never searches a drive. If it finds one, Home names its version and folder, with **Copy the old shader cache…**, **Choose another folder…** and **No thanks**. The same is always in Settings, under **Game and folders**, as **Copy an old shader cache**; there the path can also be typed. A Larp folder or a cache folder will do.

- You see the version, the number of files, their size and the free space first. Nothing is copied before you agree. A copy that would leave less than 1 GB free is refused.
- The old folder is only read. It keeps its cache.
- Files that are in the cache already are never replaced. The lists of pipelines used before are joined.
- The files are copied to a folder named `carry-over.tmp` beside their place and moved in when all are there. **Cancel** or an error before that leaves the cache as it was. After a power cut the launcher removes that folder at its next start. An empty file named `carry-over.lock` stays in both cache folders: it keeps a second launcher from copying to the same cache at the same time.
- It is refused while the game is open, from either folder, and the game cannot be started from the launcher until the copy is done.

| Copied | Left behind |
|---|---|
| `shaders` | `safe-mode.marker`, `safe-pipelines` |
| `pipelines\blobs*`, `warm-manifest-v2*.bin` | `pipelines\warm-bad.txt` (pipelines the driver failed on) |
| `created-pipelines.bin` and `created-shaders.bin`, unless the game has begun its own | `images`, `dstorage` (no shaders; the game fills them again) |
| `drawn-pipelines.txt`, `dispatched-pipelines.txt`, `quad-pipelines.txt`, `static-samplers.txt` | the card drivers' own caches, everything else |

Every part that is copied is stored under a key of what it was made from, so an entry that does not fit the new version is not used and only takes space. The first start still compiles what the new version changed. The card driver's own cache does not fit the new folder: larp gives the driver the copied pipelines again in the background (`LARP_DRIVER_CACHE_FILL` in [Environment variables](environment-variables.md)). Saves, settings and logs are not copied; for saves see **Bring in existing saves** below, and `update-from-old-folder.cmd` in the Windows package brings all of it at once.

The release list is cached; the launcher asks the server only whether anything changed.

## Settings

Each switch of [Environment variables](environment-variables.md) that players use has a row, grouped as Display, Upscaling and frame generation, Performance, Input, Mods and safety, Diagnostics, and Controls file. The links under the page title jump to a section and show which one is in view; a row's tooltip names the line it writes. A change is written at once to the file LARP reads:

| Setting | File |
|---|---|
| Frame rate target, streaming budget | `options.ini` |
| What the F10 menu has too: resolution, window mode, HDR, upscaler and its quality, frame generation, Reflex | the F10 menu's own files, `settings.ini` and `menu_style.ini` in the game's folder under `data` |
| Every other `LARP_*` switch | `user.env` (Linux: `~/.config/larp/launch.ini`) |
| Keyboard layout, mouse and driving options | `controls.ini`, only once the game has written one (change any control in F10 first). Key bindings in it are never touched. |

Your comments, the order of your lines and the file's line endings are kept. **Default** removes a line so LARP's own default applies, and **Reset LARP settings to defaults** does that for every row while leaving lines the launcher does not manage. Switches that are not in every build are marked **[Experimental]**.

**Open user.env** (Linux: **Open launch.ini**), under **Game and folders**, opens that file in a text editor for lines of your own, and makes it first if there is none. The game reads `user.env` and not `user.example.env`, which only shows examples. The launcher reads the file again before it changes it, so lines you add meanwhile stay.

### Recommended settings

**Use recommended settings**, at the top of the page, looks up your card in the same table as **Recommend settings for my PC** in the F10 menu (see [Recommended settings](recommended-settings.md)). A window lists every change: what it will be, what it is now, and why. Untick a line to keep your own choice. The console is not ticked when you already have saves. Nothing is written before you choose **Set these**.

- The files are read again at that moment. If a setting, a folder or the saves are not as the list showed them, nothing is written and the new list is shown with the reason.
- **Put my settings back** returns the replaced lines, also after the launcher was closed, and also when setting them was cut short. A setting you changed since then keeps your newer choice, also when you only edited the comment on its line, and also when it is the value an earlier recommendation had set. The button belongs to one LARP folder and its data folder: with another one in use it is not there. Records from earlier test builds without the written lines are still read, but groups with ambiguous non-menu lines are left alone because an edit to the same value or its comment cannot be distinguished.
- Going back to the other console when there are saves is asked first. There is one console for all your LARP folders, so it stays as it is when a later recommendation in another folder has set it.
- The console stays the launcher's own choice (**Console** on Home): it names the console at every start, so F10 cannot change it. The other settings can be changed in F10 afterwards.
- What is to be put back is saved in the launcher's own settings before the first file changes. If those cannot be saved, nothing is changed.
- A line that `user.ps1` or a value set by hand fixes is listed as not changed, with the reason.
- The game must be closed, and the game folder chosen.
- A card that LARP does not run on gets the reason instead of settings. When the system does not say which model the card is or how much memory it has, as on Linux, there is no recommendation here: use F10.

### Settings that the F10 menu has too

The launcher and the F10 menu write the same line, so a choice made in the launcher counts at the next start, F10 can change it afterwards, and the launcher then shows the new value.

- A `LARP_*` line in `user.env` wins over that file, and F10 shows its row as fixed. The launcher of v1.4-rc.3 wrote such lines. Settings names them and has a button, **Let the F10 menu change them too**, that moves them with their values. Without it they stay as they are and still count. Changing one of these settings in the launcher moves that one, and a message says so.
- A value that F10 has no step for (1200 nits, for example) stays in `user.env` and is shown as set by hand.
- A line in `user.ps1` wins over everything. The launcher does not change that file; the row says so instead.
- The game keeps these files in memory while it runs. The launcher does not change them then: use F10, or close the game first.
- The frame rate is the exception: the start scripts set it at every start from `options.ini`, so F10 cannot change it. Change it in the launcher.
- On Linux, frame generation and Reflex stay in `launch.ini`, because `run.sh` sets them itself on NVIDIA cards when that file does not.

### NVIDIA shader heap

On Windows with an NVIDIA card, **Game and folders** says whether the driver's shader heap is set for `larp.exe` and which size is recommended for the card's memory (the line names the card; of two NVIDIA cards it is the one with more memory): 1024 MiB below 11000 MiB of reported dedicated memory (the approximate 11 GB class), else 2048 MiB. This is the driver profile setting, not a reading or cap of actual VRAM residency. Setting it needs an administrator, and the launcher does not ask for those rights. **Copy the command** copies the line for a PowerShell that was opened as administrator; **Look again** reads the setting anew. It counts from the next start of the game. While it is too small, Home has a note.

### Safe mode after a crash

When a run did not end cleanly, LARP asks at the next start: **Yes** starts normally, **No** starts in safe mode, which has no mods, no frame generation (`LARP_FRAME_GENERATION=off`) and a window, for that run only. The launcher shows a message when a run is in safe mode, and F10 names safe mode as what fixes those rows. Your settings are not changed. **STOP** in the launcher does not count as a crash.

**Input preset** sets the same switches as the keyboard and gamepad launchers in `docs/launchers`.

Also in Settings: the look, text size (80 % to 200 %), reduce motion, the system title bar, the game folder, save and cache folders, save backups, save sync, release sources, and any previously configured Discord rich presence or launcher-update address (those sections are hidden when unused).

### Disk space

**Disk space**, under **Game and folders**, says how much the compiled shaders, the rest of the cache, the logs, the save backups and the downloaded packages take. It is counted in the background when Settings is opened, not while the game runs.

On Windows, **Clear ... of leftovers** deletes compiled shaders that nothing installed uses any more, after asking:

- the folders `pipelines\blobs-windows-v1-...` of a graphics driver that is not installed any more, when the same card has a folder for the driver that is;
- the folders `pipelines\blobs` and `pipelines\blobs-pix` of LARP versions that did not tell drivers apart.

If you go back to such a driver or version, its next start takes longer, because its shaders are compiled again. Everything else stays: the shaders in use, those of another card, saves and settings. Nothing is cleared while the game is open, and nothing in a folder that is reached through a link. The `shaders` folder also keeps what older versions made, and nothing in it says which version that was, so the launcher leaves it alone. If you delete the whole cache by hand, the next start takes as long as the very first one.

### Check game files

An interrupted copy or extraction can leave `.rpf` files that are missing, cut off or partly zeros, and the game crashes on those. **Check game files**, under **Game and folders**, looks at every `.rpf` file in the game folder and names each one with a problem, with what to do: copy that file again from your own backup. It reads samples and takes seconds on an SSD. Links in the game folder are followed, also to another drive or a network folder, because the game reads through them too. **Check every byte (slow)** reads the files completely; it shows its progress and can be cancelled. The files are only read, nothing is decrypted and nothing is sent anywhere. `larp.exe check-files` does the same without the launcher.

A check without findings is not proof that every file is whole: a file cut off at a multiple of 16 bytes, or with wrong data that is not zeros, is not noticed. The quick check can also miss a block of zeros that lies between two of its samples (in a file of 8 GB they are about 8 MB apart); **Check every byte (slow)** finds every block of zeros of 1 MiB or more. See [Troubleshooting](troubleshooting-and-crashes.md).

## Saves

**Back up saves now** writes a zip of every profile's `saves` and `storage` folders to the launcher's `save-backups` folder. **Restore** first backs up what is there now, then puts the chosen backup in place; the two folders always move together. If either cannot be replaced (the game is still open, for example), both are put back as they were. Should that fail as well, the message gives the full path of the backup made just before, and of the folder your saves were kept in.

**Copy saves by itself** is on until you turn it off. **PLAY** copies the saves before the game starts, and the launcher copies them again when the game has closed, each time only if there is no automatic copy of these very saves yet. They are named `saves-...-auto-before.zip` and `saves-...-auto-after.zip`. The newest 10 are kept. A backup you made yourself is never deleted, and neither is an automatic copy once you have pressed **Keep** beside it or restored it. A copy is made only while the game is closed, and only of saves that do not change meanwhile. If it cannot be made (the drive is full, for example), the launcher says so once and the game starts all the same; it also starts when the copy takes longer than 5 seconds.

If the launcher is closed or the PC goes off while saves are being replaced, `saves` and `storage` may not belong together. The next **PLAY** then asks before anything starts. **Restore the backup and play** goes back to the saves from before, **Play with what is there** starts with the saves as they are. Until you have chosen, save sync sends nothing.

**Bring in existing saves** copies the saves of another Larp folder into the one you use now. Each Larp folder has its own `data` folder, so a copy unpacked or downloaded somewhere else starts a new game. Choose the old Larp folder, its `data` folder or the game's folder in it. The launcher shows how many files it found, their size and when the game last saved, and copies them only after you agree. The current saves are backed up first and replaced as a whole. The old folder is only read. A folder without both `saves` and `storage` is refused, because the game may start anew without `storage`. Series X and Series S use the same saves. For a check in more detail, see [Finding, checking and backing up game saves](save-migration.md).

### Save sync

Play on one PC and go on with another. There is no LarpCity server or account: the launcher uses a folder that both PCs see. That can be a folder of OneDrive, Google Drive, Dropbox or Syncthing, a network share, or a USB stick.

1. On the PC with your saves, open Settings, **Save sync**, and choose the folder. Your saves are sent at once, into a folder `LarpCity saves` in it.
2. Wait until your cloud program is done, then choose the same folder on the other PC.
3. From then on, **PLAY** first brings in newer saves from the other PC, and your saves are sent when the game has closed. **Sync now** does both without starting the game.

Close the game and let the cloud program finish before you change PCs. The launcher cannot see how far the upload is.

- **New saves on both PCs.** Nothing is merged and nothing is picked for you. The launcher shows both with PC name, time and size, and you choose. The ones you do not choose are kept in **Save backups**, where **Restore** brings them back. You are also asked when a PC joins with saves of its own, and when this PC's saves look older than the synced ones, as after starting a new game.
- **Not fully arrived.** Each file is checked for size and content before it is used. If the newest saves are still on their way, the launcher says so: look again, or start with the saves on this PC.
- **The folder cannot be reached.** The game starts with the saves on this PC. After a few seconds without an answer it starts too. If the other PC had newer saves, you are asked at the next sync.
- **Backups.** Before saves are brought in, the current ones are backed up as `saves-...-before-sync.zip`. The newest 10 of these are kept. Your own backups are never removed.
- **What is sent.** The game's `saves` and `storage` folders, whole. `storage/cloudcache` is left out. `storage/settings/settings.xml` describes the display and console model of one PC: it is used only on a PC that has none. Settings, keys, mods, playtime, achievements and game files are not sent.
- **In the folder.** The newest 5 snapshots, and any version nobody has decided about yet. The launcher deletes only files it wrote. The snapshots are ordinary zips and are not encrypted: anyone who can read the folder can read your saves, the PC names and the times.
- **Turning it off** leaves the files in the folder.

Start the game with the launcher: saves made by a game started another way are sent the next time the launcher opens.

## Mods

LARP loads `.dll` and `.asi` files from three folders, in this order: `Larp\mods`, `Larp\bin\mods` (beside `larp.exe`) and `%LOCALAPPDATA%\larp\mods`. A file name it has loaded from an earlier folder is skipped in a later one. The Mods page lists all three, folder by folder, each mod with a switch, and says so when a mod is not loaded because a namesake in an earlier folder is. Switching a mod off renames it to `<name>.off`, which LARP skips; switching it on renames it back.

Files dropped on the page are copied into the folder you choose under **Dropped files go to**. A mod is never copied over or beside one of the same name in any of the three folders. **Start without any mods** writes `LARP_NO_MODS=1`, which covers all three folders, and renames nothing.

A script hook installed as `xinput1_4.dll` beside `larp.exe` (with its `bin\plugins` and `bin\scripts` folders) is not part of that loader: Windows loads it when the game starts. The page shows it as **Script hook installed in bin\** and says that **Start without any mods** does not switch it off. The launcher never renames or removes it; use the hook's own uninstall steps.

### Browse mods

The **Browse mods** tab links to mods made by other people, by category, with the author, the licence, what each needs and a note where there is something to know first. **Open page** opens the author's own page in your browser. The launcher downloads, installs and ships none of them. Both script hooks offer a mod menu while installing; their entries say how to decline it.

## Console and bug reports

The Console page shows what LARP's launcher prints. **Collect logs for a bug report** writes one zip to the launcher's `reports` folder and opens that folder:

- `logs\play.log` and the other logs, `BUILD.txt`, `options.ini`, `controls.ini`, `user.env`
- each profile's `crashes.log`, `stalls.log` and `settings.ini`
- system information: Windows version, processor, memory, graphics card and driver
- the newest crash dump only if you tick the box (it is large and holds game memory)

Your user name, home folder, PC name and game folder are replaced in every text file. Saves are never included. Look through the zip before attaching it to an issue.

When the game ends with an error, the message names the exit code and, under it, the reason LARP gave at the end of `play.log`. **Collect logs** in that message makes the same zip.

## Keyboard and screen readers

| Key | Does |
|---|---|
| Tab, Shift+Tab | Next and previous control |
| Enter or Space | Press the focused control |
| Ctrl+K | Search pages, actions and settings |
| Up, Down, Enter | Choose in the search list or a drop-down |
| Esc | Close search or a dialog |
| Page Up, Page Down | Scroll the page |
| Up, Down, Home, End on a scroll bar | Scroll; a page that scrolls has its bar after its last control |

Every control has a name for Narrator, NVDA and Orca. Focus rings show while you use the keyboard. Messages appear in the lower right corner and start with "Note", "Done" or "Problem", so nothing depends on colour; notes leave after a few seconds, problems stay until dismissed, and all of them are kept in the Console.

## On Linux

LARP on Linux is the Windows `larp.exe` run under Proton by `linux/run.sh`, and that script decides where things are (see [Linux](linux.md)). The launcher follows it:

| What | Where |
|---|---|
| `LARP_*` switches from the Settings page | `~/.config/larp/launch.ini`. `run.sh` passes on only the switches it lists; the other rows are shown switched off and marked **[Not on Linux]**, among them **Start without any mods** and the input presets. |
| Folder settings | `~/.config/larp/linux.env`, written as `larp.exe` is given the path (`Z:\home\...`). The launcher reads the plain `NAME=value` lines of that file and never runs it. |
| Saves, cache, play log | `~/.local/share/larp/data`, `~/.cache/larp` and `~/.local/share/larp/play.log`, or where `LARP_HOME`, the `LARP_LINUX_*` variables, the `XDG_*` folders or `linux.env` put them. |
| Mods | `Larp/mods`, `Larp/bin/mods`, and `AppData/Local/larp/mods` inside the Proton prefix. |

**PLAY** runs `bash linux/run.sh <game> -- --console series-x` (or `series-s`), and adds `-- -skipToIIS` unless **Keep the game's intro video** is on. **STOP** asks the whole process group to end, gives `run.sh` up to five seconds to tidy up, then ends what is left. Every version uses the one cache in `~/.cache/larp`, so there is nothing to copy after an update unless a variable moved it or an older Larp folder has a `cache` of its own; the launcher then offers it as on Windows. **Find it for me** looks in the `XboxGames` folder of each drive mounted under `/mnt`, `/media/<user>` and `/run/media/<user>`, and in `~/Games`.

The launcher needs `libxkbcommon-x11` on X11 (it says so before opening its window if it is missing), `zenity` or `kdialog` for the folder dialog (the path can always be typed), and `xdg-open` to open links and folders.

## Where the launcher keeps its own files

Windows: `%LOCALAPPDATA%\LarpCity Launcher`. Linux: `~/.local/share/larpcity-launcher`. Set `LARPCITY_LAUNCHER_HOME` to use another folder. Deleting that folder removes everything the launcher wrote, except a LARP copy you pointed it at.

## The launcher does not open

The window is shown only when its first picture is drawn. If there is none after 10 seconds, or the start fails, a message says what the launcher was doing, and `start.log` in the folder above has a line for every step.

- **Reading the Larp folder and the game folder:** a network or USB drive that does not answer holds the start up.
- **Opening or drawing the window:** this is where the graphics driver starts. Install the newest driver, and close programs that draw over other windows.

Attach `start.log` to a bug report. LARP does not need the launcher: `series-x.cmd` and `series-s.cmd` start the game without it.

## What it does not do

- It has no telemetry and no account, and installs no service, scheduled task or autostart entry.
- It never updates itself. With an update address configured it shows a notice with a link.
- It contains no game files and cannot obtain any. You need your own copy of the game, as for LARP itself.
