# Input tables from your own copy of the title

Run with Python 3.10 or newer, standard library only. These tools rebuild or check data tables
of `crates/larp-hle/src` from the installed title (build 1.0.2.1). Nothing of the title is stored
here: you pass the files, and the tools only read them.

| Tool | What it does | Table |
|---|---|---|
| `context_tables.py` | Builds the input-context tables | `keymap_context_actions.tsv`, `keymap_ui_menu_contexts.tsv` |
| `action_names_check.py` | Checks every action name against the executable's two hashes | `actionnames.rs` |
| `namehash.py` | The title's name hash (folded or as written), shared by both scripts | (none) |
| `fixtures/` | Made-up inputs for the tests and the first run below (no file of the title) | (none) |

Run the tests from this folder:

    python -m unittest

## 1. Get the inputs

The two metadata entries are converted to XML with
[OpenRAGE](https://github.com/Two-Play/openrage) (GPL-3.0, a third-party tool; `openrage xml`
only reads). `<game>` is the folder of your installed copy:

    openrage xml --game <game> "data.rpf/data/control/common.rpf/entries/000000_8926d3ab3823c9a7.#mt" -o contexts.xml
    openrage xml --game <game> "data.rpf/data/ui/ui_content.rpf/entries/000405_49a805635e0a62d2.#mt" -o ui.xml

- `contexts.xml` must have the root `hash_BC2A7828` (the control data's input contexts). The title
  stores them by hash only, so every value in it is a hash.
- `ui.xml` must have the root `rage__fwuiInputContextCollection`. Its `ActionContext` values are
  names, stored as text in the title's UI data.
- The entry file names carry hashes. In another build, look for the entry by its root instead.
- `context_tables.py` checks both roots and refuses a file with another root (exit 2).

The action-name check reads the executable itself.

## 2. Build or check the context tables

### What the filtered check needs

| Input | Option | Where it comes from | Needed |
|---|---|---|---|
| `contexts.xml` | `--contexts` | your copy, step 1 | always |
| `ui.xml` | `--ui` | your copy, step 1 | always |
| a full `keymap_default.tsv` | `--key-table` | a file supplied for the same build (not tracked on current `main`) | needed for the filtered `inputrules` table; optional for unfiltered discovery |
| `keymap_context_actions.tsv` and `keymap_ui_menu_contexts.tsv` | `--out` | `crates/larp-hle/src/` (tracked on current `main`, read by `inputrules.rs`) | compared by `--check` |
| candidate names | `--names` | any text file | never: names are labels |

On current `main`, the two generated output tables are tracked in `crates/larp-hle/src/` and read by
`inputrules.rs`; the full `keymap_default.tsv` is not tracked. For a filtered rebuild/check, supply a
full key table from the same build with `--key-table`. Without it, the tool writes every context and
action: useful for discovery, but not comparable to the filtered table used by `inputrules.rs`.
`--check` reports a table missing from `--out` as `MISSING` or a different table as `DIFFERENT`
(exit 1). A `--names` file that does not exist is bad input (exit 2), so leave `--names` out when
there is no table to take names from.

### First run, on the made-up fixtures

`fixtures/` holds small made-up inputs (no file of the title): the same files the tests use. From
this folder, in a POSIX shell, generate into an empty scratch directory without `--names`, check
that directory, change one row and check again. Each command is followed by what it prints and its
exit code; `test_input_tables.py` runs this block and compares.

<!-- first-run: begin -->
    inputs="--contexts fixtures/contexts.xml --ui fixtures/ui.xml --key-table fixtures/keymap_default.tsv"
    scratch=$(mktemp -d)
    python context_tables.py $inputs --out "$scratch"
    # keymap_context_actions.tsv: written (6 lines)
    # keymap_ui_menu_contexts.tsv: written (3 lines)
    # exit 0
    python context_tables.py $inputs --out "$scratch" --check
    # keymap_context_actions.tsv: identical (6 lines)
    # keymap_ui_menu_contexts.tsv: identical (3 lines)
    # exit 0
    python -c "import pathlib, sys; p = pathlib.Path(sys.argv[1], 'keymap_context_actions.tsv'); p.write_text(p.read_text().replace('33333333', '44444444'))" "$scratch"
    # exit 0
    python context_tables.py $inputs --out "$scratch" --check
    # keymap_context_actions.tsv: DIFFERENT (6 lines)
    # keymap_ui_menu_contexts.tsv: identical (3 lines)
    # exit 1
<!-- first-run: end -->

### Check the tables of a tree

With your own `contexts.xml` and `ui.xml`, from the repository root of a tree that holds the two
generated tables. Supply the full key table from the same build to compare the filtered action
table. The table being checked is also passed as `--names`, so its names are kept:

    python tools/input-tables/context_tables.py --contexts contexts.xml --ui ui.xml \
        --key-table path/to/keymap_default.tsv \
        --names crates/larp-hle/src/keymap_context_actions.tsv \
        --out crates/larp-hle/src --check

### What a row of `keymap_context_actions.tsv` holds

Each row holds:

- the context's hash;
- its name, when one is known;
- the hash and name of its game group;
- its own actions: `Actions` + `AllowedActions` − `DisallowedActions`. Its children are not
  followed.

All the hashes and action sets come from `contexts.xml`.

### `--key-table`

With `--key-table`, only the actions of that table and `INPUT_CURSOR_X`/`INPUT_CURSOR_ACCEPT` are
kept. A context left with none of them, outside the group `GameMenu`, is dropped: every rule of
`inputrules` reads such a context as "no context".

Use the full key table, every action, including those without a default key. Without
`--key-table`, every context and every action is written.

### `--names`

`--names` takes any text file, and can be repeated. Each identifier in it is a candidate name. A
candidate is used only when its hash is one of the title's hashes in `contexts.xml`. The first
candidate for a hash wins.

The names are labels: no rule reads them, and the Rust test `every_name_is_its_hash` checks each
one. Candidate sources:

- the table already in the tree, so its names are kept;
- a public community list of the input contexts of the engine's earlier PC release;
- strings of the title's executable.

Three names that match are left out because they carry a third-party service brand.

### `keymap_ui_menu_contexts.tsv`

It keeps the `ActionContext` of the `uiSimpleMenuInputContext` entries. Those that keep the mouse
are left out:

- the wheels and cameras, which own the mouse axes;
- the map, which has its own mouse handling;
- the in-play feed, scoreboard and phone.

### `--check`

`--check` compares with the tables in `--out` instead of writing them.

Without `--check`, a table that already exists in `--out` is not replaced: the tool writes
nothing and exits 2, so a run without `--check` cannot overwrite the tables of a tree by
mistake. To replace them, pass `--force` together with `--key-table`; an unfiltered table
(no `--key-table`) is never written over an existing one.

| Exit code | Meaning |
|---|---|
| 0 | written, or identical |
| 1 | different, or a table missing from `--out` |
| 2 | bad input, or a table already in `--out` (without `--check`) |

## 3. Check the action names

    python tools/input-tables/action_names_check.py --exe <game>/<executable> --source crates/larp-hle/src/actionnames.rs

The executable stores no action names, only two hashes per action. Its action enum (RVA
`0x618E9F0`, 858 entries of 12 bytes) holds the hash of the name as written. A parallel table
(RVA `0x6191240`) holds the hash with case ignored.

A name passes when both hashes match at the same index. That is two 32-bit hashes, so a chance
match is about one in 2^64.

The table addresses belong to one build, so the tool checks the executable's identity before it
reads anything:

- **Build 1.0.2.1** is recognised by the SHA-256 of the whole executable:
  `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`. This is the executable
  whose BLAKE3 starts with `b99f876b74d4a77f`, the build check of `vehicle.rs`. The tool computes
  SHA-256 because the standard library has no BLAKE3.
- **Any other executable** is refused, unless you give that build's addresses:

      python tools/input-tables/action_names_check.py --exe <executable> --source crates/larp-hle/src/actionnames.rs \
          --build-rvas <ENUM_RVA>,<LOWER_RVA>,<COUNT>

- **`--expect-sha256 <hex>`** also refuses an executable whose SHA-256 differs. Use it to pin a
  build in a script.
- **The enum is checked as well.** Its 12-byte entries must carry their own index, so wrong
  addresses fail rather than read garbage.

| Exit code | Meaning |
|---|---|
| 0 | every name passes |
| 1 | a name fails |
| 2 | bad input, or an unknown build |

## Re-verifying on a new build

1. Extract the two entries as in step 1.
2. Run `context_tables.py ... --check` with that build's full key table. Identical means the filtered
   tables still hold for that build. A difference is a new table and a new pull request, with the
   same tests. Only the filtered table, built with `--key-table` (`--force` to replace the
   tracked one), belongs in a pull request, never an unfiltered discovery dump.
3. Run `action_names_check.py`. On a new build it refuses until you give that build's table
   addresses with `--build-rvas`; add the build's SHA-256 to `KNOWN_BUILDS` once they are confirmed.
4. Run `cargo test -p larp-hle`.
