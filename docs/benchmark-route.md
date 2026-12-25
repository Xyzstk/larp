# The benchmark route (`LARP_BENCH_ROUTE=downtown`)

A fixed flight over the city for comparing builds and settings: the same save,
the same places, the same light and speed in every run, and the frame times of
each lap in `play.log`. Off unless the variable is set; without it nothing is
hooked and nothing is copied. Setting it keeps the pipeline warm manifest.
Game build 1.0.2.1 only: with another build, or if the title's code is not as
expected, the launch ends with the reason.

## Your save is not touched

The route moves the player and changes the time, the weather and the wanted
level, and the game saves by itself. So the game gets a copy, in the data
folder beside your own:

| Folder | What it is |
|---|---|
| `7952987A\` | Your own save. The route only reads it. |
| `bench-route\7952987A\start\` | Your save as it was at the first run. Every run starts from it, also after you have played on. |
| `bench-route\7952987A\run\` | What the game gets, made anew from `start\` before each run. |

- Before the first run, play until you walk freely in the city, save and quit.
- To start from a newer save, delete `start\`.
- `settings.ini` is copied from your own folder at each run, so you can compare
  settings. What you change in F10 during a run is lost with the run. Options
  of the game's own menu are in the save: change them, save, and delete
  `start\`.
- If a copy cannot be made, the game does not start. The same goes for links: if
  one leads from your own folder into `bench-route\` or the other way, or if
  there is a link in `bench-route\`, the launch ends with the reason and
  your save stays as it is. A save kept elsewhere through a link is fine.
- One game at a time: while another game (any `larp.exe`) runs, with the route or
  without, a start waits up to 15 seconds for it to end and then gives up. Nothing
  is copied or removed before that.
- The game's temporary files (`T:`) and the time played go to `run\` too. In your
  own folder only `crashes.log` can change, if the game crashes.
- The copies need as much room as your save, twice. Delete `bench-route\` when
  you are done.

## What it does

1. Load the save from the game's menu as usual. When the player is in the world
   the route waits 15 seconds, sets the clock to 12:00 and stops it, sets clear
   weather, caps the wanted level at zero and makes the player invincible.
2. The player is held over the corner (-2600, -1000) until the ground there has
   loaded (up to 180 s), and gets a small car.
3. The car flies around a 2400 m square at 30 m/s, 40 m above the ground, the
   camera turning 60 degrees to each side every 6 seconds. A lap takes 320 s.

The flight goes by the clock, not by the frames: a slower build sees the same
places in the same time, with fewer frames. Traffic and pedestrians still
differ from run to run.

## The result

```
bench route: downtown: start (corner -2600 -1000, 2400 m square, 40 m up, 30 m/s, a lap about 320 s, save 1a2b3c4d5e6f)
bench route: downtown: lap 1: frames=... save=1a2b3c4d5e6f (warm-up, does not count)
bench route: downtown: lap 2: frames=... save=1a2b3c4d5e6f
bench route: downtown: lap 3: frames=... save=1a2b3c4d5e6f
bench route: downtown: result of laps 2 to 3: frames=... save=1a2b3c4d5e6f
```

The first lap fills the shader and texture caches. The result is made of every
frame of laps 2 and 3, about 17 minutes after the start. Then the flight goes
on; quit when you like.

| Name | Meaning |
|---|---|
| `fps` | frames divided by seconds |
| `low1_fps` | frame rate of the slowest 1 % of the frames, taken together |
| `median_ms`, `p95_ms`, `p99_ms`, `p999_ms`, `longest_ms` | time from one present of the game to the next |
| `change_p95_ms` | 95th percentile of the difference between one frame and the next: uneven motion |
| `over_50ms` | frames longer than 50 ms |
| `save` | names the contents of the save. Compare only runs with the same one |

These are the game's own presents. Frames made by frame generation are not in
them; the `frame generation shown` line has those.

A gap of more than 3 seconds between route updates appears as
`route_update_gap_s`. A gap is counted only if an observed long present
interval overlaps at least a third of that particular gap; a hitch elsewhere
in the lap cannot hide menu or paused frames. If the presents do not establish that the gap was measured
(including an unobserved boundary interval), the lap has no result. This is
a conservative timing heuristic, not a diagnosis of the cause. The same
goes for a skipped lap boundary and for a scored lap without frames; the
`no result` line gives the reason.

## A fair comparison

1. Turn off VSync and any frame limit, and keep the resolution, the upscaler and
   the frame generation the same.
2. Fly the route once with each build or setting without counting it, so the
   pipelines of both are compiled.
3. Run off, on, on, off (four starts), or better off, on, on, off, off, on.
   Let nothing else run, and do not touch the game during the laps.
4. Take the `result` line of each run:
   `findstr /c:"downtown: result" play.log`
5. Give the median of each side and the smallest and largest value. A difference
   smaller than the spread between two runs of the same side is not a result.
   Look at `p99_ms` and `low1_fps` as well as at `fps`.

Compare route runs with route runs only: the route runs a little code in every
frame.

## If it stops

`bench route: stopped: <why>` is logged. The clock runs again and the player and
the car get their usual behaviour back; the weather and the wanted level stay
as set. Known causes: the ground at the corner did not load in 180 s, the script
the route runs in ended, or one of the game's functions faulted (caught, the game
goes on). Start the game again before measuring.

## How it works

The route calls the title's script functions (natives) as its own scripts do. An
entry hook on the handler of PLAYER_PED_ID, which nearly every script calls in
every frame, takes one step of the route per frame in one chosen script thread.
Each handler is found at its place in build 1.0.2.1 and must carry the expected
native id before anything is hooked. Each call runs under an exception guard.
Code: `crates/larp-hle/src/benchroute.rs`, the copy of the save
`apps/larp/src/benchsave.rs`, the figures `crates/larp-gpu/src/laps.rs`.

## Credits

ExzoTikStyle wrote the route for this project, after the `bench_route.rs` of
VIctory-xmem (GPL-3.0). The native ids and argument layouts follow the NativeDB
carried by ViceHook's `sdk/inc/natives.h`, licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/); only the ids used
here were taken, written as Rust constants. The script hook, the guard, the
choice of the thread and the making of the car follow
[ViceHook](https://github.com/0x000NULL/vicehook), the flight its menu's
`flybench`, under this licence:

> MIT License
>
> Copyright (c) 2026 Ethan Aldrich
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.
