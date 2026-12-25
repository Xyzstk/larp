# Input tables of the native keyboard and mouse

The native keyboard and mouse mode (`LARP_NATIVE_KBM=1`) reads tab-separated tables from
`crates/larp-hle/src/`, compiled in with `include_str!`. Common rules:

- `#` starts a comment line; an empty cell means "none".
- Hashes are 8 upper-case hex digits. An action or context hash is the joaat of its lower-case
  name (`crate::namehash::joaat`).
- Hash lists are comma-separated, without repeats. Files are ASCII.
- The tests in `keymap/tests.rs` check the form of the tables and that they agree with each other.

The tables hold what the code needs of the title's input system (build 1.0.2.1): names the engine
uses for its actions, hashes and numbers. No file of the title is included.

## keymap_default.tsv: default keys (`keymap/table.rs`)

One row per action, or stick direction, with 16 positional columns:

| # | Column | Meaning |
|---|---|---|
| 1 | group | Where the row is listed (`OnFoot`, `InVehicle`, `FrontendMenu`, `Other`...) |
| 2 | id | `INPUT_*` name, or `0xHASH` when no name is known; `:UP`, `:DOWN`, `:LEFT`, `:RIGHT`: the key moves the stick that way |
| 3, 4 | keys | `KEY_*` / `MOUSE_*` names (`crate::inputnames`) |
| 5 | origin | The rule the key came from, see below |
| 6 | pad | The action's pad source, with `/flags` for a stick axis |
| 7, 8 | unused | empty |
| 9 | key origin | Per key: `r` or `g`, one of two public default PC layouts of the engine; `b` both; `0` neither. Two rows share a key without a conflict only when it comes from the same layout in both |
| 10 | own contexts | The input contexts that own the action |
| 11 | pad sources | Hashes of the action's named pad sources; rows sharing one are the same pad button |
| 12, 13 | name, label | Shown for an action without a name; empty for now |
| 14 | pad buttons | The digital pad buttons of all the action's sources |
| 15 | route | Optional, see below |
| 16 | prompt route | Optional, see below |

**Column 15** limits where a key reaches the action. `HASH,HASH`: with one of these contexts on;
`!HASH,HASH`: with none of them on; `[KEY:]` in front: only that key of the row.
`[KEY:][!]state:armed[;contexts]`: by the player's state. A `!` route that names only base
contexts (on foot, in a vehicle) gives way when a context on top of them owns the action.

**Column 16** gives a key to an action while its prompt is on screen: `[+]KEY:MARKER[@how long]`.
With `+` the key also stays where it is without the prompt. `MARKER` is a piece of the prompt's
markup (several split by `|`, or nothing for any prompt). How long the prompt counts:

- nothing: 250 ms after the title last built it (`LARP_PROMPT_ROUTE_MS`);
- `@MS`: this many milliseconds;
- `@ctx=HASH,HASH`: while one of these contexts stays on;
- `@shown`: until the title takes the prompt away.

How the keys were chosen (column 5), first match wins: `title`, an explicit choice; `classic` and
`pcref`, the key the action of the same name has in one of the two public layouts; `stick`, W, A,
S and D by the stick's direction; `role`, the key of that pad button's role; `prompt` and
`prompt_button`, the key by the action's prompt; `name`, the key of an action named alike;
`mirror`, the key of the pad button's named action, only while the title has that pad mapping;
`free`, the first free key; `mouse`, the mouse's motion (`keymap_mouse_axes.tsv`); `-`, no key: the row
names the action for the key page.

A conflict is one key on two rows that are on at the same time and are not the same pad button.
A test keeps the default table free of them; the key page uses the same rule. F9 and F10 open larp's
own panels, so neither the table nor the key page puts an action on them.

## keymap_contexts.tsv and keymap_pairs.tsv: on together (`keymap/conflicts.rs`)

Measured in test runs: `keymap_contexts.tsv` has sets of contexts that were on at the same time,
one sorted list per line; `keymap_pairs.tsv` has pairs of actions that one key press gave in the
same frame, where the contexts alone do not show it.

## keymap_context_actions.tsv, keymap_context_tree.tsv, keymap_ui_menu_contexts.tsv (`inputrules.rs`)

- `keymap_context_actions.tsv`: context, name, game group, unused, own actions in the data's
  order. Only the contexts and actions the rules can match are listed.
- `keymap_context_tree.tsv`: context, type, children, own actions, disallowed actions, and
  actions it lets through without owning them; for the actions a context has by its children.
- `keymap_ui_menu_contexts.tsv`: the UI's menu contexts, in which the mouse is let go.

`tools/input-tables` rebuilds or checks the first and the last from your own copy of the title.

## keymap_mouse_axes.tsv: the mouse on the right stick (`inputrules::mouse_axis_rows`)

Columns: action; mouse axis `X` or `Y`; contexts; mode:

- `delta`: the motion;
- `position:<contexts>`: the title reads a stick's position there, so the axis is a centred stick;
- `position-click:<contexts>`: the same, sent only while the left button is held;
- `flight`: an aircraft's pitch and roll in the pilot's seat, with `LARP_NATIVE_FLIGHT_MOUSE=1`.

## The player's file

Changed keys are kept in `Larp\keymappings.xml` (`LARP_KEYMAP_FILE`), only what differs from the
table:

```xml
<?xml version="1.0" encoding="UTF-8"?>

<CustomMappings>
  <Actions>
    <Item key="INPUT_JUMP">
      <Item>
        <Item>KEY_J</Item>
      </Item>
      <Item />
    </Item>
  </Actions>
</CustomMappings>
```

Each action has two slots; `<Item />` is a slot without a key. An entry with an action or key this
version does not know is reported in the log, changes nothing and stays in the file. A file that
is not in this form, or cannot be read (it must be UTF-8), is reported and never overwritten.

Keys are Windows' virtual keys, so they follow the letters of the keyboard's layout, not their
place: on an AZERTY keyboard W, A, S and D are not side by side and need other keys.
