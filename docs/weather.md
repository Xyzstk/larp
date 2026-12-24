# Weather fix (game build 1.0.2.1)

The title's weather can stay on one preset (usually clear and sunny), and its season on the first chapter's
winter, for a whole playthrough. It is the title's own behaviour, on the consoles as here, and the layer does not
cause it. The `weather_fix` option puts three things right. It is **off by default** and experimental.

## Turning it on

- `F10` → *Weather fix* → on (Classic: the Picture page; New Look: Display → Weather), then restart the game, or
- `weather_fix = on` in `data\7952987A\settings.ini`, or
- `LARP_WEATHER_FIX=1` (`LARP_WEATHER_FIX=0` forces it off, whatever the file says).

It is read once at start. `play.log` then has one line: `weather fix: on for build 1.0.2.1 ...`, or why it was left
out. On any other game build nothing is read or changed.

## What it does

| The title's fault | What the fix does |
|---|---|
| A timed weather hold is only cleared after its end time on a path the weather update skips while a weather type is forced or frozen, so the hold stays. | Clears a hold the title's own test says is past, as the title does. |
| Scripts force a weather type (missions and activities do, on purpose) and some never let go. | Lets go of it through the title's own release (which also ends a freeze) when it is still on ten in-game minutes after a save (the title does not save during a mission), or has been on for a whole in-game day. Never while a timed transition or hold runs. |
| The season stays the first chapter's winter whatever the story's progress, and saves keep it. | Asks the title, through its own function, for the season of the furthest story chapter reached: only forward, only at start, after a load or a time skip, or at a new chapter, and never over a season a script has picked since. |

Which weather a day gets stays the title's schedule: four seasons of two cycles each, every cycle dozens of
authored 24-hour patterns. An in-game day is about 48 minutes. Winter is mostly clear by design; the later seasons
bring the showers and storms. So after turning the fix on, expect the sky to start changing within an in-game day
or two, not at once.

Not covered by `weather_fix`: rain falling under a clear sky, or a rainy sky with no rain. That is a different
report; see [Rain (opt-in)](#rain-opt-in).

## What it touches

- One hook at the entry of the title's weather update. Before it is placed, 23 instructions of the title that use
  the addresses involved, and the first bytes of the four functions hooked or called, are compared with build
  1.0.2.1's. One difference places nothing.
- No file is written and no save is edited. The season and the released lock are set through the title's own
  functions, so a save made afterwards holds them as it holds any season the title sets itself. Turning the fix off
  does not take a season back.
- The title's tables behind pointers are copied before they are looked at, with their sizes capped; a table that is
  not as expected leaves the weather alone.

Lines in `play.log` when it acts: `weather fix: cleared an expired weather hold`, `weather fix: let go of a weather
lock a script left behind`, `weather fix: season set to <season>, as the story stands`.

## Rain (opt-in)

The calendar's rain types (drizzle, shower, rain, thunder, ...) get a rain value, but most of them point at the sky
preset (the field at +0x28 of the type's record) of a type without rain. Their clouds leave the rain map almost
empty: the sky clouds over and the ground gets wet, but little or no rain falls, while a mission's rain (type 36)
rains. Two switches, **off by default**, independent of `weather_fix` (either, both or none can be on):

- **Rain sky**: the `F10` `weather_rain_sky` row, `weather_rain_sky = on` in `settings.ini`, or
  `LARP_WEATHER_RAIN_SKY=1` (the variable wins). Those types draw the sky preset of the base type of their name
  (heavy rain takes rain's, the tropical storm the thunderstorm's). `LARP_WEATHER_RAIN_SKY=<type>` (2-167, the
  variable only) gives all of them that type's preset instead; `36` is a mission's rain. Read once at start; memory
  only, nothing is saved, and starting without it is the way back.
- `LARP_WEATHER_RAIN_LINEAR=1` (`LARP_WEATHER_RAIN_LINEAR_EXP`, environment only): the rain map's coverage value is
  sent to the card raised to a power below 1, so a partial rain covers more. The title's own value is not written.

Game build 1.0.2.1 only; on any other build nothing is read or written. Each switch compares its sites before it
places anything and says in `play.log` why it stayed off (`weather rain sky: ...`, `weather rain linear: ...`). The
rain sky checks the type table before any write: its counts (168 types, 25 presets, 26 infos), and the base types'
names against their presets' names. It changes only the preset pointer of a rain type that shares its sky with a
type without rain. It is placed before the `weather_fix` hook, whose jump replaces the first bytes it compares. It
writes only in the weather task (on the title's job workers), before the weather update, holding the script mutex
the weather natives take. The mutex is taken without waiting: while another thread holds it, nothing of the weather
state is read, and the rain sky tries again at the next frame. The whole look runs under the mutex: the manager's
globals are copied in one read, the type table is checked, and the change is planned and written before the mutex
is let go. A change made, or a table refused, is looked at again once a second. While a rain type is shown, the
change waits up to 120 s for it to go. See `docs/environment-variables.md`.

When it acts: `weather rain sky: <n> rain types now draw a sky with rain (Base)`.

## Credits

- [lowbit/ps5-gta6-weather](https://github.com/lowbit/ps5-gta6-weather) (GPL-3.0): the analysis of the three
  faults, and the logic for the expired hold, the locks left behind and when a season is asked for, ported from it.
- [VI-Patch](https://github.com/ZiZc3/VI-Patch) "Weather fix" by ZiZc3, TaPiOn- and idarius: the story flags and
  the season each stands for.
- [sov87/larp-weather-fix](https://github.com/sov87/larp-weather-fix) (GPL-3.0-or-later): the forward-only season
  and the release through the title's own function follow it.
- Ports to this build: boludoz (PR 4458, from lowbit's), FIocker (PR 3744: the hook, the address checks, the season
  through the title's own function), maxdoorman (PR 3715, from sov87's).
- [KetcappDev/Larp-Universal-Rain-Fix](https://github.com/KetcappDev/Larp-Universal-Rain-Fix) (MIT): the finding
  that the calendar's rain types point at sky presets without rain, and repointing them at the title's own rainy
  presets. The rain sky here is written for larp from that idea; no code of it is used.
- zorde23 (PRs 5574 and 5618): the rain sky and the rain linear for this build, and the analysis of the rain map.
