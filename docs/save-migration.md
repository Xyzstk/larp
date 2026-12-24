# Finding, Checking & Backing Up Game Saves

Saves are shared by Darner, VIctory, FoxHound and Larp: each keeps a profile as
**two folders side by side**, `saves\` and `storage\`, under the title's data
folder (`data\7952987A\`). Larp can find those folders, check them, and archive
them **without starting the game**.

> [!IMPORTANT]
> If you only copy `saves` without `storage`, or accidentally create an extra
> nested folder (`Larp\data\7952987A\7952987A\saves`), the game will treat the
> profile as empty, start from scratch, and overwrite it! Always keep a backup
> copy first.

> [!IMPORTANT]
> Do **NOT** copy `settings.ini` or `temp\` from another port. Only `saves\`
> and `storage\` belong to the profile. An extra nested folder
> (`Larp\data\7952987A\7952987A\saves`) has the same effect as an empty
> profile.

## 1. Find candidate profiles

```powershell
larp.exe saves locate
larp.exe saves locate --json
```

`locate` checks, in order:

| Label | Folder |
|---|---|
| `LARP_DATA_DIR` / `larp data (default)` | `LARP_DATA_DIR\7952987A` (default `%LOCALAPPDATA%\larp\data\7952987A`) |
| `beside larp.exe` | `<Larp root>\data\7952987A` |
| `Darner` | `%LOCALAPPDATA%\darner\data\7952987A` |
| `VIctory` | `%LOCALAPPDATA%\victory\data\7952987A` |
| `FoxHound` | `%LOCALAPPDATA%\foxhound\data\7952987A` |

For every candidate it shows whether `saves` and `storage` exist, the number of
save slots and files, the total size, and the last-modified time. A missing
folder is normal for a port you never used.

## 2. Check a profile before launching

Point `verify` at either the profile folder or the `data` folder above it:

```powershell
larp.exe saves verify "C:\Larp\data\7952987A"
larp.exe saves verify "C:\Larp\data"
larp.exe saves verify "C:\Larp\data\7952987A" --json
```

`verify` reports **PASS**, **WARN** or **FAIL** with a one-line fix for each
problem, and exits with code `1` on `FAIL`:

- **FAIL — missing `storage\`:** the profile would be treated as empty and
  overwritten. Copy `storage\` next to `saves\` before launching.
- **FAIL — extra nested `7952987A` folder:** the game reads the outer folder,
  not the nested one. Back up both folders first. If the nested folder holds the
  profile you want, replace (do not merge) the outer `saves\` and `storage\`
  with its copies, then move the nested folder out.
- **FAIL — unreadable files, a slot with no complete version, or duplicate
  slots in one provider:** restore the affected slot from a backup. A slot
  passes when any version the game would load is complete, as the game falls
  back to it.
- **WARN — `settings.ini` mentions Darner, VIctory or FoxHound in a setting:**
  if it was copied from another port, close the game and move it to a backup
  folder; Larp writes its own settings file.
- **WARN — file in use:** the game (or a sync tool) holds it. Close the game
  and run `verify` again; this is not damage.
- **WARN — `temp\` present:** it is not part of a save transfer. Move it to a
  backup folder if it was copied from another port.
- **WARN — empty slot or no save slots found:** check that you copied the right
  profile.

`verify` never needs you to delete anything: move files aside instead.

## 3. Back up both folders

**Close the game first.** `backup` refuses while another `larp` process is
running (`--allow-running` overrides this): the game writes and holds save
files while it runs, and a backup reading them can make a save fail.

```powershell
larp.exe saves backup
larp.exe saves backup --root "D:\Darner\data\7952987A"
larp.exe saves backup --root "D:\Darner\data\7952987A" --out "E:\backups\saves.zip" --json
```

With no `--root`, `backup` uses `LARP_DATA_DIR`'s `7952987A` folder. With no
`--out`, it writes `%LOCALAPPDATA%\larp\backups\saves-<timestamp>.zip`.

The zip is a standard uncompressed (Store) zip containing:

- `saves/...`
- `storage/...`
- `manifest.txt` — one line per file: BLAKE3, size, CRC-32, relative path

`--json` prints the zip path, the folder backed up, file count, total bytes, the
BLAKE3 hash of the manifest, and any entries left out. Safety rules:

- Both `saves` and `storage` must exist; a missing `storage` is refused with the
  data-loss warning above.
- The output is never overwritten. An explicit `--out` that exists is refused;
  the default timestamped name gets a `-2`, `-3`, ... suffix instead.
- The output is refused inside any folder that contains a `.larp-root` marker
  (a Larp source tree), and inside the save folder itself.
- The game is not started.
- The zip is written under a temporary name (`<name>.<pid>.partial`), flushed to
  disk, and only then moved to its final name, so an interrupted backup never
  leaves an incomplete zip that looks finished. A leftover `.partial` file can be
  deleted.
- Each file is read once while being archived; its size and modification time
  are compared before and after, and the folder listing is compared again
  before the zip is kept. If a file was added, removed or changed (for example,
  by the game or a sync tool), the backup aborts and the partial zip is removed.
  This catches changes that touch a file's size or time; it is not a snapshot,
  which is why the game must be closed.
- Links and junctions are never followed. They, and anything that resolves
  outside the save folder, are left out and listed in the output.
- Limitations of this first version: only the top-level `saves/` and `storage/`
  folders are stored as folder entries, so empty folders deeper in the tree are
  not kept; and entries carry no timestamps, so a restore does not keep file
  times.

**Restoring is manual for now:** extract the zip and copy its `saves\` and
`storage\` folders into `Larp\data\7952987A\`, keeping the same level. Do not copy
`settings.ini` or `temp\`. An `larp saves import`/`apply` command is a follow-up;
this MVP only makes safe backups so data loss is avoidable today. The LarpCity
Launcher copies a profile in for you, with a backup first: Settings, Save backups,
**Bring in existing saves** (see [Launcher](launcher.md)). To play on two PCs in
turn, see [Save sync](launcher.md#save-sync).
