# Controls, Mouse & Keyboard, DualSense & Trainer Guide

---

## 1. Mouse & Keyboard (`LARP_CONTROLS=auto|direct|mnk|pad`)

`F10` → Controls → Controller → **Input mode** offers **auto**, **Keyboard & Mouse** (`direct`), **Gamepad-mapped keyboard** (`mnk`) and **Gamepad** (`pad`); it takes effect at the next start. Automatic mode retains the original gamepad-mapped keyboard and controller handoff; direct actions are enabled only by selecting `direct`. The latter retains the original controller mapping and its controls profiles. Direct mode normally sends configured input to the title's action identifiers. Attack, aircraft controls, the vehicle left-direction key, and supported equipment-wheel inputs use the existing gamepad reading path. Mapped inputs are combined with each connected controller, so the title-visible button, trigger or stick state changes while those keys are active. These routes need gameplay validation.

The equipment wheel's open actions use the left shoulder. Its known radial axes and face-button sources use the corresponding gamepad inputs while the wheel is open; slot navigation's mouse-wheel alternates (actions 17 and 18, `WheelUp`/`WheelDown` by default) cycle slots with the triggers whatever they are bound to, and its key actions (15 and 16) do not. The native game chooses which wheel to show; the code does not detect a motorcycle target. Some named quick-select actions have no verified controller equivalent and remain direct actions.

Direct bindings are read from the same `controls.ini` used by the existing mode. Use an action name such as `input_jump = Space`, or its numeric alias such as `action_49 = Space`. Separate alternatives with commas, prefix an axis source with `-` to reverse it, and use `none` to unbind. The wheel (action 74) also follows `weapon_wheel` (or `lb`) where neither `input_open_wheel_menu` nor `action_74` has a line; changing it in the **Key bindings** tab leaves the `weapon_wheel` line to the gamepad-mapped keyboard. Quick Equip Item (action 560) has a key of its own; while it shares the wheel's key, that key goes to the wheel alone. Mouse sources include `Mouse1` through `Mouse5`, `MouseX`, `MouseY`, `WheelUp` and `WheelDown`. The default catalog and numeric aliases are in `crates/larp-hle/src/modules/gameinput/actions.rs`. Unidentified actions and many inferred defaults have not been individually verified in gameplay.

Actions outside the indexed table use the named keys or `action_hash_XXXXXXXX` keys listed in `EXTRA_CATALOG`. They are resolved by the title at runtime and may not be registered in a given scene. The additional photo-mode action defaults to F12 because F6 is reserved for Larp's mouse-capture toggle. Binding cheat entry does not establish that text entry works.

The new-look F10 **Key bindings** tab edits grouped direct-action bindings, saves them to `controls.ini`, and updates the input and prompt bindings live. The classic Controls editor remains for the gamepad-mapped profile. Restart the game after editing the file outside the menu. Direct mode currently supports only the identified title build; other builds reject it rather than applying unverified offsets.

Contextual scenes have separate bindings. Prefix an action with the scene's prefix in `controls.ini` to change a scene binding, for example `photo_action_435 = Q` or `document_input_game_menu_cancel = Tab`. The prefixes (`SCENE_PREFIXES` in `actions.rs`) are `photo_`, `document_`, `phone_`, `vehicle_audio_`, `photo_dialog_`, `frontend_dialog_`, `radar_`, `vehicle_registration_`, `ladder_repair_`, `onfoot_shop_`, `gym_menu_`, `gym_workout_`, `order_menu_`, `fishing_`, `paper_inspect_`, `grapple_counter_`, `meditation_`, `browse_`, `drone_`, `nightclub_`, `bomb_placement_`, `selection_menu_`, `bed_`, `alarm_`, `television_`, `television_view_` and `wardrobe_`; each value is checked when the file is read. Scene recognition and the title's handling of these bindings have not been verified in gameplay.

Meditation focus follows the mouse and the keys bound to `meditation_action_699` (J/L by default) and `meditation_action_700` (I/K): the two add together, each axis limited to -1 to 1, and the mouse position resets when you leave meditation. An inspected paper turns with the mouse and with the keys bound to `paper_inspect_action_116` (`MouseX, L, -J` by default) and `paper_inspect_action_117` (`MouseY, K, -I`); `paper_inspect_action_426` (R by default) is its cancel action. A timed interaction follows the mouse and the left button together with the keys bound to the two move axes and the context action, so those keys keep working during it. The timed key press in a vehicle follows the keys bound to `input_veh_accelerate` and `input_veh_car_accelerate` (W by default), and its prompt shows the bound key. The drone pad uses fixed W/A/S/D, I/K, J/L and Q/E keys and does not follow `drone_action_*` rebinds. The mosquito pad uses fixed W/A/S/D for its left stick and Ctrl/Space for its triggers; mouse motion drives its right stick. It does not follow `drone_action_*` rebinds either.

Direct defaults include Q/E for previous/next vehicle radio, J/L for aircraft roll, I/K for nose up/down, H for the next-headlight action, Z for the player menu on foot and the vehicle menu in a vehicle, V for the camera and Ctrl to dive. R targets the map/photo right-stick action and X targets a precision-aim action. These bindings have not all been individually verified in gameplay.

Some menus and minigames also accept keys of their own beside the bound ones, because their prompts name those: Space accepts in the pause menu and the shops, and R goes back in the shops and the dialogs. Minigames without prompts of their own show their keys in the bottom right corner, and those aimed with the mouse show a pointer. A controller keeps working in all of them while direct mode is on.

Stock `larp` only supported keyboard-as-gamepad buttons with no mouse input. Our **Enhanced Fork (v2+)** adds Raw Input (`WM_INPUT`) mouse camera look, mouse triggers, scroll-wheel cycling, PC keyboard key-cap prompts, and customizable `controls.ini` keybinds.

### Native keyboard and mouse (`LARP_NATIVE_KBM`)

Off by default, experimental, build 1.0.2.1 only. Turn it on with `LARP_NATIVE_KBM=1` or in
**F10 → Controls**, then start the game again.

The other modes turn keys and mouse into a pad. This one attaches the engine's own keyboard and
mouse device beside the pad and maps keys to the game's actions, so:

- a key can do different things in different places (Q: cover on foot, radio in a car), and what
  a prompt on screen asks for goes to that prompt;
- the mouse turns the camera without a stick's dead zone or speed limit, with the game's own mouse
  sensitivity rows (Settings, Controls; look and aim, each per axis) and its invert option;
- the pad and the keyboard can be used in turn, and the game follows the last one used;
- in minigames that read how far a trigger is pushed, the mouse buttons press slowly; roll the
  wheel to hold the pressure;
- a reel is turned by moving the mouse in circles, or with A, S, D and W; with
  `LARP_NATIVE_REEL_MOUSE=0` the mouse stays the camera's there;
- while a prompt to carry somebody is on screen, the key for it (R, or the one you set) does that
  and does not reload; looting stays on E. This knows the English and the Chinese prompt; in other
  languages carrying is on E too. `LARP_CARRY_ON_R=0` puts it on E everywhere.

While it is on, `LARP_CONTROLS=direct` and the direct mouse camera do nothing, and the stand-in
pad presses nothing for the keyboard; its hotkeys (`F5`, `F6`, `F11`, `[`, `]`) are off. If the
device cannot be attached, the stand-in pad goes on as before. If the build or one byte at an
address the mode uses is not as expected, the whole mode stays off and the log says why.

Prompts show the key of the action they name:

- the keys that move something are one picture (`W` `A` `S` `D` as a cluster), mouse movement and
  the wheel have their own, and an action without a key shows `--`;
- a prompt you hold a key for has a round cap that fits its ring;
- changing between keyboard and pad changes the prompts on screen; with the pad they are the ones
  you have without the mode;
- a key you set later shows at once, except that a new pair or cluster shows as single keys until
  the next start;
- sign keys show what your keyboard layout prints on them, as it was at the start;
- with a fixed pad style (`LARP_PROMPTS=xbox`, `playstation` or `nintendo`) the prompts keep it.

In the menus the mouse is a pointer: hover and click items, tabs, arrows and sliders; the wheel
goes through a list, scrolls a panel or changes the tab it is over. On the world map a click on the
side bar or tab bar is the menu's, anywhere else the map's. On the weapon wheel a click chooses an
item, or uses it when the wheel offers that.

**F10 → Key bindings** shows the keys of this mode: two for each action, with a question before a
key is taken from another action, and a way back to the defaults. The page is in our menu only; the
game's own settings do not list the keys.

The default keys are in [key-tables.md](key-tables.md). They are Windows' virtual keys: they follow
the letters of your layout, not their place on the keyboard.

### Capturing & Releasing the Mouse
- In `auto`, an active physical controller takes priority. Keyboard/mouse mapping returns after the last active pad has been idle for 300 ms, or immediately when it disconnects. A stick or trigger that rests off centre without moving does not count as active, up to half of its way. `mnk` keeps the configured bindings available regardless of past controller input.
- While captured, every sampled button/trigger press reaches the game, also through a hitch: a press and release between two of the game's reads arrives as one press, several as that many (down, up, down, ...), each mouse wheel notch is a press of its own, and a click whose down and up messages arrive together still counts. A press waits up to 1 s for the game to read it, at most 8 per button. This does not change key bindings or extend mouse movement.
- **Capture mouse:** Wait for startup shader compilation to finish, then **left-click inside the game window** (when no controller is active, or anytime when `LARP_CONTROLS=mnk`).
- **Release mouse:** Press **`F10`** (opens the settings overlay) or **`Alt+Tab`** out of the window.
- **Toggle capture without a menu:** **`F6`** releases the mouse, or captures it again.
- **Mouse camera timing (opt-in):** `mouse_raw_thread = 1` in `controls.ini` (or `LARP_MOUSE_RAW_THREAD=1`) reads the mouse on a thread of its own instead of through the game window's messages, which the game takes once a frame. With the direct camera (build 1.0.2.1) each frame then turns by the motion made up to that moment, instead of sometimes nothing and then twice as much on the next frame. In diagnostics builds, every 5 s of mouse movement `play.log` has a `mouse camera: delivery over the last 5 s` line; its `holes` count (frames with no motion between two with motion) is what this switch is meant to bring down. If the thread is not ready within half a second of the camera hook going in, the game window keeps the mouse for that session (`play.log` says so), and the thread does not take it later.
- **Direct camera in `controls.ini`:** `native_aim = 0` puts the mouse on the right stick instead of the direct camera (`1` forces the direct camera; unset, `LARP_MOUSE_CAMERA` decides), read at start. `aim_sensitivity` sets the direct camera's radians per mouse count (default `0.0015`, range `0.00005`-`0.05`; `LARP_MOUSE_CAMERA_SENS` when unset) and applies live; `sensitivity` and `[` / `]` still multiply it. VODKA's `NativeAim` and `AimSensitivity` lines are read too, so they can be copied over.
- **Reload on save (opt-in):** with `live_reload = 1` and the gamepad-mapped keyboard (Automatic or `mnk`), `controls.ini` is read again about a second after it is saved. Under `direct`, the Key bindings tab in F10 applies its changes live; restart after editing the file by hand. Key bindings, the profile, `sensitivity`, `invert_y`, `wheel_invert`, `vehicle_auto_center`, `keyboard_driving` and `aim_sensitivity` change at once; other options wait for the next start. A save caught while the file is still being written is read again on the next check, even if the file does not change after that. `play.log` says `controls.ini changed on disk`.
- **Slow frames:** a frame of up to 250 ms while you keep moving the mouse keeps its motion on the camera (before, anything over 100 ms dropped it and sent the mouse to the right stick for a moment). When the game locks the look (both look scales zero, as in some minigames), the direct camera adds nothing either.
- **Mouse on the game's menus (opt-in):** `menu_hover = 1` in `controls.ini` (or `LARP_MENU_HOVER=1`), read at start, build 1.0.2.1, with the gamepad-mapped keyboard (Automatic or `mnk`; under `direct` it is not installed, and `play.log` says `menu hover: not with LARP_CONTROLS=direct`; nor with the native keyboard and mouse, which has a pointer of its own). While a menu of the game's is up (pause, shop, frontend, a prompt), moving the mouse shows the Windows pointer and selects the entry under it; left click is A, right click B, the wheel D-pad up / down and the side buttons LB / RB. A click made while the pointer is still hidden only shows it. The mouse is captured again when the menu closes. `play.log` says `menu hover: hover-to-select hook installed` when it is on, and `menu hover: the pointer selected its first menu entry of this kind` the first time it selects each kind of entry (`kind`: a widget or a list item, of a focus controller or a focus manager).
- **Look sensitivity:** while the mouse is captured, each press of **`]`** multiplies it by 1.15 and each press of **`[`** divides it by 1.15, so one undoes the other (0.05 to 10). The new value is saved to `controls.ini` as `sensitivity`.

### Default PC Keyboard & Mouse Bindings

| Action | Default Key / Mouse Button | Xbox Equivalent |
|---|---|---|
| **Move / Steer** | `W` `A` `S` `D` | Left Stick |
| **Camera Look / Aim** | **Mouse Movement** *(or `I` `J` `K` `L` by default; rebindable in F10 → Controls)* | Right Stick |
| **Mouse as Right Stick (minigames)** | Hold `Alt` | Right Stick |
| **Shoot / Accelerate (Gas)** | **Left Mouse Button** *(or `X`)* | Right Trigger (`RT`) |
| **Aim / Brake / Reverse** | **Right Mouse Button** *(or `Z`)* | Left Trigger (`LT`) |
| **Sprint** | `Shift` | `L3` |
| **Walk** | Hold `G` | Left Stick pushed part-way (`walk_scale`, 0.4) |
| **Confirm / Accept** | `Enter` | `A` |
| **Jump / Handbrake** | `Space` | `A` |
| **Crouch / Back** | `Ctrl` / `Backspace` | `B` |
| **Melee** | `B` | `X` |
| **Interact / Enter or Exit Vehicle** | `F` or `E` | `Y` |
| **Weapon / Item Wheel** | Hold `Tab` | Left Bumper (`LB`) |
| **Next Inventory Panel** | Middle click while holding `Tab` | `LB` + `RB` |
| **Take Cover** | `Q` or middle click | Right Bumper (`RB`) |
| **Cycle Weapons / D-Pad Left-Right** | **Mouse Scroll Wheel** | D-Pad Left / Right |
| **Look Behind** | `C` | Right Stick Click (`R3`) |
| **Focus / Special** | `CapsLock` *(default; configurable as `focus` in `controls.ini`)* | Left + Right Stick Click (`LS+RS`) |
| **Phone / D-Pad** | `T` for phone, arrow keys for D-pad | D-Pad Up / Down / Left / Right |
| **Map** | `M` or `V` | View |
| **Pause** | `Esc` or `P` | Menu |
| **Larp Settings Menu** | **`F10`** | `View` + `Menu` (`Create` + `Options` on PlayStation), or `LB` + `RB` + `View` |
| **First-person view** *(build 1.0.2.1)* | **`F7`** | — |
| **Larp Performance Overlay** | **`F9`** | — |
| **Analog Trigger Keys (minigames)** | **`F11`** | — |
| **Borderless Window Toggle** | **`Alt + Enter`** | — |

### Controls profiles
`F10` → Controls starts with a **Controls profile** row. **Classic PC** is the default above and uses the game's **Default** controller scheme. **Modern PC** is the previous built-in layout. Picking a preset replaces the bindings and keeps the mouse options. Editing a binding saves the layout as **Custom**.

At startup, Classic PC enables progressive A/D steering while driving. If neither `smooth_steering` nor `LARP_SMOOTH_STEERING` is set, the Classic default is saved as `smooth_steering = 1` before a binding edit can switch the profile to Custom, so a rebind keeps progressive steering. Radial-panel scrolling remains opt-in and is off by default in every profile: with Tab held, scrolling up does nothing because LB is already held; enable it with `wheel_radial_panels = 1` in `controls.ini` or `LARP_WHEEL_RADIAL_PANELS=1`. Set `smooth_steering = 0` to disable progressive steering. Set `smooth_throttle = 1` (or `50`-`1000`, in milliseconds) to have the throttle and brake keys build up while driving instead of going all the way down at once. These settings are read at startup.

Use `profile = classic`, `profile = modern` or `profile = custom` in `controls.ini`. A file with an older or unknown profile name is recognised by its layout: the Classic PC layout loads as Classic PC, anything else as Custom. Existing Classic PC preset files pick up the inventory and puzzle shortcuts automatically. Edited layouts retain their bindings. Some INI names predate the game's Default layout. For example, `sprint` sends Xbox A, `crouch` sends L3, and `reload` sends Xbox B. The table above lists what those buttons do in the game.

In **F10 → Controls**, mouse sensitivity, invert Y, wheel direction and vehicle auto-center remain editable even when their environment variables are set. On startup, each row uses the value in `controls.ini` if present. Otherwise it starts from `LARP_MOUSE_SENS`, `LARP_MOUSE_INVERT_Y`, `LARP_WHEEL_SCROLL_INVERT` or `LARP_VEHICLE_AUTO_CENTER`, respectively. Selecting a value saves it in `controls.ini` for the next launch. Mouse and wheel changes take effect immediately. Vehicle auto-center takes effect immediately when its camera hook is active.

### Sharing `F10` settings (export / import)
`F10` → Picture → **Export settings** writes every `F10` setting to `larp-settings-export.ini` beside `settings.ini` and shows it in Explorer; **Import settings** (same tab; `F10` → Display → Menu in the new look) reads such a file chosen in the Windows file dialog and applies it through the menu's own save. The file has `[larp-settings]` (`format`, `version = 1`), `[settings]` (the `settings.ini` options), `[menu]` (the menu's own options and start options) and `[controls]` (profile, mouse options, keyboard driving and, for a Custom profile, every binding). Unknown keys are ignored; invalid values are skipped, and the result line says how many were applied, skipped and ignored and whether some wait for the next start. Never exported or imported: folders and paths (`pipeline_cache_dir`, anything `*_dir` / path / DLL / device-like), and the memory budgets (`stream_budget`, `card_budget`), which depend on the machine. An option fixed by an environment variable or the command line is skipped.

### Vehicle Controls
- **Keyboard driving** (on by default in Classic PC, configurable with `keyboard_driving` in `controls.ini`). At the wheel, `W` / `S` are gas / brake, `A` / `D` steer, `Space` is the handbrake, and `Shift` / `Ctrl` lean. In the Cinematic Camera and other non-gameplay vehicle cameras (body / mod shop menus) `Shift` / `Ctrl` keep their normal bindings, so Classic PC `Ctrl` is **B** (back / exit) there. While the weapon / item / radio wheel is open, `Shift`, `Ctrl` and `Space` also keep their normal bindings, so the keys its prompts show work (Modern PC: `Shift` puts an item on, `Space` uses one).
- **Putting the phone away at the wheel** (`wheel_phone_back`, on by default). The phone's back / put-away prompt is **B**, which Classic PC shows as `Ctrl`, but at the wheel `Ctrl` leans. After you press the phone key (`T` / `Up`) at the wheel, a lean key bound to B (Classic PC: `Ctrl`) sends B instead of leaning until 8 seconds pass without phone input (arrow keys, `Enter`, `Backspace`, `Ctrl`) or you leave the driver's seat. `Backspace` always works too. Set `wheel_phone_back = 0` to keep `Ctrl` a lean key.
- **No vehicle camera auto-center** (`vehicle_auto_center = 0`, or `LARP_VEHICLE_AUTO_CENTER=0`): with mouse and keyboard control, the camera stays where you left it. A gamepad keeps the title's **Camera → Follow Speed** / follow-delay behavior.
- **`F8`** cycles vehicle camera auto-center between `auto`, `off` and `on`, and saves the choice as `vehicle_auto_center` in `controls.ini`. It works only while the auto-center hook is active (build 1.0.2.1).
- **`F5`** switches on-foot keys on and off. While it's on, keyboard driving and the flight keys are off, so in a vehicle your keys do what they do on foot. It isn't saved, so it is always off when the game starts.

- **Horn / radio / headlights** (Classic PC binds `G`, `Q` and `H`). With keyboard driving enabled, these keys sound the horn, open the radio / vehicle menu, and toggle headlights. While the weapon / item wheel key (`Tab`) is held they keep their on-foot action, so `Tab` + `Q` switches the wheel's panel (RB) on a bike or in a car as it does on foot. For NOS in a boost-equipped vehicle, try the horn key (`G` by default in Classic PC). It sends left-stick click (`LS`) at the wheel; rebind `horn` in `controls.ini` to change it.

- **Pilot-seat flight keys** (Classic PC, configurable with the flight bindings in `controls.ini`). Hold `W` to accelerate or climb in a helicopter and `S` to brake or descend. `A` / `D` work the rudder. To take off in a plane, build speed with `W` and keep it held while pulling the nose up with `Num5` or `K`. `Num8` / `I` lower the nose. `Num4` / `J` and `Num6` / `L` roll left and right. `Num+` / `Num-` are alternate throttle keys and `Num7` / `Num9` are alternate rudder keys. `Space` / `Num0` fire and `G` toggles the landing gear. Turn NumLock on to use the numpad. Mouse buttons keep their trigger inputs unless a flight binding claims them. Set `flight_mouse = 1` (or `LARP_FLIGHT_MOUSE=1`) to control pitch and roll with the mouse in the pilot seat.

These need build 1.0.2.1 (checked at start) and change nothing when left off.

### Puzzle drag (swipe / drag / turn minigames)
When a puzzle shows the **R** stick icon, hold **R** or **Mouse5** and move the mouse in the indicated direction. You can keep the mouse still to hold the angle, or trace a circle to turn the stick. Release the button to center it.

Classic PC uses **Mouse4** for left-stick puzzles. Both drag bindings are editable in F10 or with `left_stick_drag` and `right_stick_drag`. The camera pauses during a drag. With both held, the mouse moves only the stick whose key was pressed last and the other stays where it was left, so two-stick puzzles such as hotwiring are set one stick at a time. `stick_drag_range` (default 400 mouse counts) sets how far you move the mouse to reach the edge of the stick's range.

### Analog Trigger Keys (`F11`)
A key presses a trigger all the way, but some minigames want a trigger held part of the way: the safe drill wants both triggers held at different pressures. **`F11`** turns the analog trigger keys on; a note on the screen and a system sound say whether they are on or off. **F10 → Controls → Analog trigger keys (F11)** does the same for the gamepad-mapped keyboard. In native keyboard and mouse mode this stand-in-pad option is hidden; partial trigger pressure there is controlled by `LARP_TRIGGER_PRESSURE`. While the stand-in keys are on:
- the **move right / move left** keys (`D` / `A` by default) raise and lower the **left trigger**, and the **D-pad up / down** keys (`Up` / `Down`, also `1` / `2`) raise and lower the **right trigger**;
- a trigger stays where it is when no key is held;
- those keys no longer move the left stick or press the D-pad, and the mouse buttons press no trigger.

A held key moves a trigger all the way in 0.8 s. **`F11`** again turns them off and lets both triggers go. They are off at every start. While enabled, the left trigger still has its normal in-game meaning: on foot with a weapon, raising it above halfway also engages aim (and any configured ADS look-sensitivity change). Turn F11 off for ordinary aiming. F11 remains a bindable key: if `controls.ini` also assigns an action to F11, that action fires alongside the analog-trigger toggle, like F5/F6/F8.

### Customizing Keybinds & Sensitivity (`controls.ini`)
`controls.ini` is **optional** (defaults work automatically without creating it). To customize bindings or sensitivity:
1. Copy [`docs/controls.example.ini`](controls.example.ini) into your main **`Larp\`** folder and rename it to **`controls.ini`** (next to `options.ini`).
2. Edit any key or sensitivity value and restart the game. The four `right_stick_*` bindings can also be changed live in **F10 → Controls**. They act only while the mouse is idle, and only in mouse & keyboard mode (with `LARP_CONTROLS=pad` the keyboard stand-in pad keeps `I` `J` `K` `L`).

F10 saves `controls.ini` as UTF-8. It reads UTF-16 files with a byte order mark and converts them to UTF-8 on the first save. Editing a setting or binding preserves an existing UTF-8 byte order mark. **Reset defaults** in the classic menu writes a fresh UTF-8 file without one.

### Bringing a VODKA `bindings.ini` across
With no `controls.ini` found, LarpCity reads a VODKA `bindings.ini` from the same places (or the file `LARP_BINDINGS_INI` names; `LARP_BINDINGS_INI=0` turns this off). Each line is translated to the name used here; the file is never written. Change anything in F10 and a `controls.ini` is saved, which from then on is read instead. `play.log` says `read a VODKA bindings.ini` and lists each line left out.

| VODKA name | Read here as |
|---|---|
| `MoveUp` / `MoveDown` / `MoveLeft` / `MoveRight` | `move_up` / `move_down` / `move_left` / `move_right` |
| `A` `B` `X` `Y` `LB` `RB` `LS` `RS` | `sprint` `reload` `jump` `enter_vehicle` `weapon_wheel` `cover` `crouch` `look_behind` (the same pad buttons) |
| `RT` / `LT` | `shoot_key` / `aim_key` |
| `Menu`, `View`, `DpadUp` ... `DpadRight` | `menu`, `view`, `dpad_up` ... `dpad_right` |
| `LookUp` / `LookDown` / `LookLeft` / `LookRight` | `right_stick_up` / `_down` / `_left` / `_right` |
| `NativeAim`, `AimSensitivity`, `InvertY` | `native_aim`, `aim_sensitivity`, `invert_y` (`native_aim` and `aim_sensitivity` are written as they are, and take effect only in a build that has those direct-camera options) |
| `KeyboardDriving`, `VehicleAutoCenter`, `Horn`, `Handbrake`, `Headlights` | the same names in lower case with underscores |
| `AircraftYawLeft` / `Right`, `AircraftPitchForward` / `Back`, `AircraftGear` | `flight_yaw_left` / `_right`, `flight_pitch_down` / `_up`, `flight_gear` |
| `Focus`, `RightStickMouse`, `Enabled` | `focus`, `right_stick_mouse`, `enabled` |

Left out, with a log line each: `Sensitivity` (VODKA's stick speed, on another scale than `sensitivity` here), `MenuMouse`, `Prompts` (use F10 or `LARP_PROMPTS`), `AutoPadLayout`, `Sprint` and `SprintMode` (VODKA's auto-sprint; under `LARP_CONTROLS=direct` a double tap of the sprint key latches sprint), and the native actions (`NativeActions`, `WheelWeaponSwitch`, `QuickThrow`, `SwitchShoulder`, `Dive`, `VehicleAim`; `LARP_CONTROLS=direct` binds the game's own actions by name), plus `WheelUp` / `WheelDown` as keys. The translated layout is a `profile = custom` one: keys VODKA's file does not name keep this build's defaults (`Enter` confirm, `Backspace` back, `P` pause, `M` map).

### Showing PC Key-Cap Button Prompts In-Game
With `LARP_PROMPTS=auto` (the default) and `LARP_CONTROLS=auto`, prompts follow the last device you used: key caps after a key, a mouse click or a deliberate mouse movement; PlayStation symbols after a DualSense/DS4; Xbox prompts after another pad. Prompts already on screen (doors, vehicle and quick-time prompts) switch as soon as you change device. With `LARP_CONTROLS=mnk` or `pad`, `auto` is chosen once at start (key caps for `mnk` or when no controller is connected). To force key caps always, set in `Larp\user.ps1` (copy `user.example.ps1` to make it; updates keep it, while they replace `bin\launch.ps1`):
```powershell
$env:LARP_PROMPTS = 'keys'
```

Original exported icon classes follow the live style too, including hint UI that caches a class instead of looking it up again. Consumers that do not execute the UI scripts retain stock Xbox artwork rather than a keyboard-styled snapshot.

---

## 2. PlayStation DualSense / DualSense Edge / DualShock 4

Enhanced `larp.exe` includes **native HID support** over **both USB and Bluetooth** — no third-party remappers needed!

1. For native effects, disable Steam Input for this game and close other remappers such as DS4Windows. Steam itself can stay open.
2. Connect your DualSense or DualShock 4 via USB or Bluetooth and launch `series-s.cmd` or `series-x.cmd`.
3. **PlayStation Prompts** (`Cross`, `Circle`, `Square`, `Triangle`, `L1`–`R2`, `Touchpad`) activate **automatically** when `LARP_PROMPTS=auto` detects a PlayStation controller.
4. **Full PS5 DualSense Features** activate **automatically** whenever a PlayStation pad is connected — including pads woken from sleep or plugged in **after** `larp` starts (build `1.0.2.1`; Xbox controllers keep stock Xbox rumble and trigger behavior while no PlayStation pad is connected, and with `LARP_CONTROLS=auto`, `LARP_PROMPTS=auto` switches to PlayStation prompts once the pad is used):
   - **Adaptive Triggers** (`LARP_DS_TRIGGERS=1`, default auto): byte-accurate PS5 trigger effects (`Weapon`, `Feedback`, `MultiFeedback`, `Slope`, `Vibration`, `MultiVibration`) on L2 & R2 over USB and Bluetooth. Active triggers are automatically released (`0x05`) and rumble motors stopped when the game exits so triggers do not stay stiff.
   - **Full press at 95%**: 95% of a DualSense trigger's travel reads as fully pressed, with or without adaptive triggers. The Xbox build expects a full pull in places, and DualSense triggers often stop a few percent short of their end (wear, unit variation, or an adaptive-trigger effect's resistance).
   - **R2 Vehicle Throttle Notch** & **PS5 Rumble Curve**: authentic PS5 70% R2 car throttle bump and PS5 dual-motor rumble split.
   - **Dynamic Light Bar**: follows the title's live PS5 light bar effects (e.g. flashing red/blue police lights) unless overridden via `LARP_DS_LIGHTBAR`.
   - **USB Audio Haptics (`PadHaptics`)** (`LARP_DS_HAPTICS=1`, default auto): streams the title's `PadHaptics` submix to channels 3–4 (the actuators) of the 4-channel USB DualSense audio endpoint when connected over USB. Channels 1–2 are zeroed, so the **DualSense built-in speaker stays silent**.
   - **Capacitive Touchpad** (`LARP_DS_TOUCHPAD`, default `auto`/`on`, USB and Bluetooth): on the world map (build `1.0.2.1`), **1-finger drag** pans the map and **2-finger pinch** zooms smoothly around the center reticle; during gameplay, deliberate **4-direction 1-finger swipes** emit D-pad taps (up/down/left/right) with deadzone and duration filtering to ignore accidental thumb brushes. Set `LARP_DS_TOUCHPAD=map` for map pan/pinch only, `split` to also split right-half clicks to `Menu` (left half stays `View`), or `0`/`off` to disable capacitive gestures (physical click stays `View`).
   - **Works with `SDL3.dll` too:** when `LARP_DUALSENSE` is not `0`, larp tells SDL3 to ignore Sony PlayStation controllers (`SDL_JOYSTICK_HIDAPI_PS4=0`, `SDL_JOYSTICK_HIDAPI_PS5=0`, and `SDL_GAMECONTROLLER_IGNORE_DEVICES`) so larp's native HID reader keeps owning DualSense and DualShock 4 pads even while `SDL3.dll` reads Switch Pro, 8BitDo, or other pads. These win over the same SDL variables set in `user.ps1` or by a launcher. If `SDL_GAMECONTROLLER_IGNORE_DEVICES` is already set (a list, or `@` and the path of a file holding one), larp adds the PlayStation pads to that list, so SDL3 still ignores the pads it names. `play.log` shows `host pads: from SDL <version> (<path>)` alongside `PlayStation pad connected` and `PlayStation pad active: ...`. The copy in `Larp\bin\sdl\` that packages carry from v1.4-rc.2 is not loaded from there. Set `$env:LARP_DUALSENSE = '0'` only if you specifically want SDL3 to read your PlayStation pad instead (without adaptive triggers, light bar, haptics, or capacitive touchpad).
5. **Optional Customization** (live in **`F10 → Controls → Pad`**, or via `Larp\user.ps1`):
   - **DualSense trigger intensity** (`LARP_DS_TRIGGER_STRENGTH`): scale adaptive trigger strength live between `Strong` (default), `Medium`, `Weak`, or `Off`
   - **DualSense light bar** (`LARP_DS_LIGHTBAR`): switch live between `Dynamic (game)`, `Off`, `Blue`, `Red`, `Amber`, `Magenta`, `White` (or set any `#RRGGBB` hex color in env)
   - **DualSense USB haptics & gain** (`LARP_DS_HAPTICS`, `LARP_HAPTICS_GAIN_DB`): toggle USB actuator haptics and adjust gain (`0` to `+14 dB`, default `+8 dB`) live in `F10 → Controls`
   - `$env:LARP_DS_TRIGGER_RUMBLE = 'wall'` (use rigid wall instead of 28–80 Hz vibration for scalar trigger rumble fallback)
   - `$env:LARP_PROMPTS = 'xbox'` (if you prefer Xbox ABXY icons on a PlayStation pad)

---

## 3. Other Controllers via SDL3 (Switch Pro, 8BitDo, Generic Bluetooth/USB Pads)

Without extra files, `larp.exe` reads pads through **XInput**, which only sees Xbox controllers (and pads that pretend to be one). A Nintendo Switch Pro Controller, 8BitDo pads in Switch/Android mode, or a generic Bluetooth gamepad can work everywhere else in Windows and still do nothing in the game.

`larp.exe` can read those through **SDL3**'s gamepad API. It loads `SDL3.dll` at startup if the file is there. Packages up to v1.4-rc.1 do not ship it; from v1.4-rc.2 they carry a copy (SDL 3.4.22) in `Larp\bin\sdl\`, which larp does not load from there, so a PlayStation pad keeps its adaptive triggers and light bar until you opt in.

1. On a package with `Larp\bin\sdl\`, use the `SDL3.dll` there. Otherwise download the official Windows build from the [SDL releases](https://github.com/libsdl-org/SDL/releases): `SDL3-<version>-win32-x64.zip` (larp is built against SDL 3.4's headers; take a 3.4.x or newer release).
2. Copy **`SDL3.dll`** only into **`Larp\bin\`** (next to `larp.exe`). To keep it somewhere else (`Larp\bin\sdl\` included), set `$env:LARP_SDL_PATH` in `Larp\user.ps1` to that folder.
3. Start the game as usual. `Larp\logs\play.log` says which reader is in use:
   - without the DLL: `host pads: from XInput, and DualShock 4 / DualSense over HID: SDL3.dll not loaded from …` (with `LARP_DUALSENSE=0`: `host pads: from XInput only …`)
   - with it, when a pad connects: `host pads: connected: <pad name>`
4. Use the same Steam Input settings as for DualSense below.

Notes:
- **Steam Input:** Auto prefers the Steam mappings when SDL reports Steam handles and at least as many PS4 or PS5 virtual pads as open HID pads of the same family. A separate Xbox or the other PlayStation family still works alongside it. This matches by family, not by serial. If a remote Steam pad hides a separate local pad of the same family, set `LARP_DUALSENSE=1` to keep both. If the remapper only presents an unidentified Xbox pad or there are more HID pads than Steam pads of the same family, disable Steam Input for this game to keep native effects, or set `LARP_DUALSENSE=0` to use the remapper alone.
- **Button prompts follow the last device used** with `LARP_CONTROLS=auto`. SDL-recognized DualShock 4 / DualSense pads select PlayStation prompts, Switch Pro / paired Joy-Con pads select Nintendo prompts, and Xbox or other generic pads (including remappers presenting a controller as XInput) select Xbox prompts; force a fixed style in `user.ps1` if needed (for example `$env:LARP_PROMPTS = 'playstation'`). With `LARP_CONTROLS=mnk` or `pad`, prompts are chosen once at start.
- **Input follows pipeline compilation** the same as for any pad: on game build 1.0.2.1 the menu takes input while the count runs and the world loads once it reaches 100 %; on other builds input starts at 100 %.
- **The triggers of Xbox One and Xbox Series controllers vibrate** where the game asks for it. That needs `SDL3.dll`: XInput drives the two motors in the grips only.
- **DualSense/DS4 keep full HID features alongside `SDL3.dll`** (adaptive triggers, light bar, USB haptics, and touchpad gestures stay active unless `LARP_DUALSENSE=0`).

### Steam Controller (2026 / Gen 2) on Windows

If Steam's desktop layout sends keyboard or mouse input, you can use the controller directly through SDL for the sticks, d-pad and face buttons. Exit Steam, install the Windows x64 SDL3 DLL as described above, connect the controller and start your usual Series S or Series X launcher. SDL 3.4.22 was tested with the wireless puck.

In `Larp\logs\play.log`, `host pads: from SDL` identifies the SDL version and DLL path, and `host pads: connected: <pad name>` confirms LARP opened the controller. The messages can appear in either order.

### Nintendo Switch Pro and paired Joy-Con prompts

With **Controls** and **Button icons** both set to **Auto**, using an SDL-recognized Switch Pro or combined Joy-Con (L/R) selects Nintendo prompts. The style takes effect on first input from that controller. Face labels follow physical positions: Xbox A/B/X/Y become Nintendo B/A/Y/X, LB/RB become L/R, LT/RT become ZL/ZR, and Menu/View become +/−. Input bindings are unchanged. Prompts already on screen, including cached hints, use main's existing live selector. Keyboard/mouse or another controller selects its corresponding style again.

Pair both original Switch Joy-Cons with Windows over Bluetooth. SDL's default HIDAPI settings combine them into one **Nintendo Switch Joy-Con (L/R)** controller. Individual Joy-Cons have different layouts and are not automatically assigned this style. Family travels with each input snapshot, so a replacement controller cannot inherit a disconnected Nintendo pad's identity.

Choose **Nintendo** in **Button icons**, or set `LARP_PROMPTS=nintendo` (aliases `switch`, `switch-pro`), for a fixed style at the next launch. This also works when a receiver or streaming application presents the controller as Xbox and hides its Nintendo identity. Automatic detection needs SDL3.dll; no additional controller driver is introduced here.

Labels assume positional input mapping. A custom SDL mapping that swaps the face buttons to match their printed letters should instead use Xbox prompts (`LARP_PROMPTS=xbox`).

### Nintendo Layout: Buttons by Printed Letter Instead of Position

SDL reports face buttons **by position**: the bottom button is Xbox **A**, which on a Nintendo pad is printed **B**. So when the game shows "A", you press the button labelled B (and X/Y are swapped the same way). The shoulders, triggers, `+`/`−` and stick clicks already line up (L/R = LB/RB, ZL/ZR = LT/RT, `+` = Menu, `−` = View).

To have the printed letters match the on-screen Xbox letters instead, give SDL a mapping with A↔B and X↔Y swapped. SDL reads `SDL_GAMECONTROLLERCONFIG` from the environment when it starts, so add this line to `Larp\user.ps1`. It covers the **Nintendo Switch Pro Controller** over Bluetooth (`0500…`) and USB (`0300…`):

```powershell
$env:SDL_GAMECONTROLLERCONFIG = "0500b7e67e0500000920000000006803,Nintendo Switch Pro Controller,a:b1,b:b0,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,x:b3,y:b2,misc1:b11,`n0300b7e67e0500000920000000006803,Nintendo Switch Pro Controller,a:b1,b:b0,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,x:b3,y:b2,misc1:b11,"
```

- The mapping is SDL's own default for this pad with only `a`/`b` and `x`/`y` exchanged; `` `n `` separates the two lines.
- Other pads have their own GUID (the first field). Take that pad's default SDL mapping and swap the same four entries.
- Remove the line to go back to positional buttons. It is read only at startup.
- Updates keep `user.ps1`, so the line stays after an update. (They replace `bin\launch.ps1`: do not put it there.)

---

## 4. Native `mods\` Loader & Trainers (WorldSmith / Z-ROX / Kerosene)

Enhanced `larp.exe` loads `.dll` and `.asi` mods natively at startup — no `xinput1_4.dll` proxy needed:

1. Create a **`mods`** folder inside your `Larp\` folder (`Larp\mods\`).
2. Drop your trainer `.dll` or `.asi` (e.g., `worldsmith.dll`) into `Larp\mods\`.
   - **ViceHook plugins:** a mods folder with `ViceHook.dll` in it is a ViceHook plugin folder. ViceHook loads **every** `.asi` beside it itself (its plugins, such as ViceMenu or Kerosene), from a copy in `%TEMP%` so that Insert can reload them. ViceHook hooks `GetModuleFileName` so that each copy still reports its path in the mods folder, and a plugin finds the files beside its `.asi` there. If that hook cannot be enabled, ViceHook loads the plugins in place instead. So once ViceHook has loaded, larp leaves those `.asi` files to it instead of loading them a second time. If `ViceHook.dll` fails to load, larp loads them itself, as without ViceHook. To have a standalone `.asi` trainer loaded by larp alone, put it in another mods folder, such as `%LOCALAPPDATA%\larp\mods`.
3. **Z-ROX Controller Hold (`LARP_TRAINER=1`):** When `LARP_TRAINER=1` is set, `larp.exe` maps the shared Z-ROX memory page (`0x5A52_4F58_0000`) so navigating the Z-ROX menu on a gamepad pauses D-Pad / A / B / LB / RB inputs in-game automatically.
4. Set `$env:LARP_NO_MODS = '1'` if you want to temporarily boot with all mods disabled.

### Sharing mods on Linux / Proton

LARP also searches `%LOCALAPPDATA%\larp\mods` after `<larp-root>\mods` and `<exe-dir>\mods`. Builds started with the Linux release's `linux/run.sh` use the same Wine/Proton prefix by default (`~/.local/share/larp/pfx`), so they already share this folder. Run `linux/run.sh --print-env` to see the actual `WINEPREFIX`.

For separate prefixes, such as those for different Steam shortcuts, link each prefix's mods folder to the same Linux directory. With the game stopped, set `shared` to your existing mods directory and `prefix` to the prefix used to launch LARP. This example requires GNU coreutils for `ln -sT`:

```bash
shared="/absolute/path/to/shared-mods"
prefix="/absolute/path/to/prefix"  # Steam compatdata's pfx directory, if using Steam
local="$prefix/drive_c/users/steamuser/AppData/Local/larp"
mkdir -p "$local"
ln -sT "$shared" "$local/mods"
```

Repeat for each prefix. `steamuser` is common in Proton; use the actual Windows user and `%LOCALAPPDATA%` path for your prefix if different. If `mods` already exists, preserve or move its contents before creating the link; the command fails rather than replacing an existing directory or link. All linked prefixes can load the same DLLs and ASIs, so only share mods you trust. `LARP_NO_MODS=1` disables LARP's directory-based mod loading.

The Proton container must be able to access the link's target. Keep the shared directory under your home directory if possible. If it is outside the directories the container can see, add its path to `PRESSURE_VESSEL_FILESYSTEMS_RW`. For example, to launch `linux/run.sh` while preserving any existing entries:

```bash
PRESSURE_VESSEL_FILESYSTEMS_RW="${PRESSURE_VESSEL_FILESYSTEMS_RW:+$PRESSURE_VESSEL_FILESYSTEMS_RW:}$shared" linux/run.sh
```
