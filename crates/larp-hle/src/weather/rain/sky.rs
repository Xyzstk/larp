//! The `weather_rain_sky` option (`LARP_WEATHER_RAIN_SKY=1|N`): the
//! seasons' rain types get a sky with rain clouds (the checked build).
//!
//! Each weather type's entry (0x38 bytes) points at +0x28 to its sky preset
//! (what the frame draws: clouds, their textures, the rain the preset
//! carries) and at +0x30 to its info (whose hash is the type's name, which
//! the phone's app shows). No type of the seasons named for rain (DRIZZLE,
//! SHOWER, RAIN, ...) points at a preset with rain: the winter's drizzle
//! (60) and shower (61) draw the sky of "scattered clouds" (59), whose cloud
//! cover leaves the rain map empty over the player.
//!
//! On, each such type's +0x28 points at the preset of the base type
//! (0-15) of its name; with `N`, at type N's (36: the mission's rain, whose
//! dense clouds were seen to rain). Only those pointers change, in memory:
//! the calendar, the types' components, the info and the save stay as they
//! are, and nothing of it outlives the process: opening the game without
//! the switch is the way back. A table loaded anew is changed again; a
//! table the checks refuse is left as it is.
//!
//! Each frame's look runs whole under the title's script mutex (which the
//! weather natives hold while they set a transition), taken without waiting
//! ([`tick`]): the lock word is read only by the take's atomic Acquire load;
//! then the manager's globals are copied in one read, looked at, the change
//! decided and written, and what the log says copied, before the unlock.
//! While another thread holds the mutex nothing of the manager is read and
//! nothing of the look's state changes.
//!
//! The table itself is read with no lock by the weather task's readers, in
//! the task this runs in (the title's job workers run it, a different one
//! almost every frame). Its only writer is the reallocation at
//! `+0x5bac890`, from the type loader of the session's start
//! (`+0x15ddcb0`), which takes no lock and runs once, before the first
//! weather frame (traced on a session's load: no frame ran while it did).
//! The mutex does not hold that writer off, so the change is also made only
//! after the table was seen steady for two looks.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_game::hooks::{WeatherManager, WeatherRain};

use super::with_script_lock;

/// A type entry's size, its preset pointer and its info pointer.
const ENTRY: usize = 0x38;
const PRESET: usize = 0x28;
const INFO: usize = 0x30;
/// The checked build's counts: types, presets, infos.
const TYPES: u32 = 168;
const PRESETS: u32 = 25;
const INFOS: u32 = 26;
/// The base types, whose hash is their name's and their preset's.
const BASE_TYPES: usize = 16;
/// How often a change already made is checked for a table loaded anew in place.
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// How long a change waits for a rain type to leave the weather shown.
const HOLD_AT_MOST: Duration = Duration::from_secs(120);

/// The title's name hash (`joaat`, lower case).
pub(super) const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Rain names of the seasons' types, and the base type whose preset each gets.
const RAIN: [(&str, &str); 7] = [
    ("DRIZZLE", "DRIZZLE"),
    ("SHOWER", "SHOWER"),
    ("RAIN", "RAIN"),
    ("THUNDER", "THUNDER"),
    ("THUNDERSTORM", "THUNDERSTORM"),
    // No base type of these names: the nearest.
    ("HEAVYRAIN", "RAIN"),
    ("TROPICALSTORM", "THUNDERSTORM"),
];
/// Base types checked by hash before anything is written (with the ones `RAIN` names).
const SENTINELS: [&str; 3] = ["SUNNY", "CLOUDS", "OVERCAST"];

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    /// Each rain type gets the preset of the base type of its name.
    Base,
    /// Every rain type gets type N's preset.
    Type(u32),
}

/// The mode of the option (`on`) and of the variable's text: off when the
/// option is off; a type 2-167 the variable names; else the base types.
pub(super) fn mode_of(on: bool, value: Option<&str>) -> Mode {
    if !on {
        return Mode::Off;
    }
    match value.map(str::trim).map(str::parse::<u32>) {
        Some(Ok(n)) if (2..TYPES).contains(&n) => Mode::Type(n),
        _ => Mode::Base,
    }
}

/// The title's memory as this module sees it (a fake one in the tests).
pub(super) trait Mem {
    /// Fills `out` from an address; false where it is not all readable.
    fn read(&self, at: usize, out: &mut [u8]) -> bool;
    /// Whether 8 bytes at `at` can be written.
    fn writable(&self, at: usize) -> bool;
    /// Writes 8 bytes; false where it would not.
    ///
    /// # Safety
    /// `at` is an entry's preset pointer of a table [`plan`] read and
    /// checked, and [`Mem::writable`] said yes; the script mutex is held.
    unsafe fn write_ptr(&mut self, at: usize, value: usize) -> bool;
}

/// The title's script mutex and the manager's globals it guards (a fake one
/// in the tests).
pub(super) trait Script {
    /// Runs `f` with the script mutex held, taken without waiting; `None`
    /// (and `f` not run) while another thread holds it.
    fn locked<R>(&self, f: impl FnOnce() -> R) -> Option<R>;
    /// The table's print and the six types shown, in one read; only with
    /// the mutex held. `None` where they do not read.
    fn snapshot(&self) -> Option<(Print, [i64; 6])>;
}

fn read_u32(mem: &impl Mem, at: usize) -> Option<u32> {
    let mut b = [0; 4];
    mem.read(at, &mut b).then(|| u32::from_le_bytes(b))
}

fn read_usize(mem: &impl Mem, at: usize) -> Option<usize> {
    let mut b = [0; 8];
    mem.read(at, &mut b).then(|| u64::from_le_bytes(b) as usize)
}

/// The table as the image globals give it: where, how many types, the presets' table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Print {
    pub table: usize,
    pub count: u32,
    pub presets: usize,
    pub preset_count: u32,
    pub info_count: u32,
}

/// One type's entry, as read.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    hash: u32,
    preset: usize,
    info: usize,
}

/// One change: the type, its original preset, ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub index: usize,
    pub original: usize,
    pub ours: usize,
}

/// Why nothing was written.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Counts(u32, u32, u32),
    Unreadable(usize),
    NullPreset(usize),
    BaseHash(&'static str),
    Source(u32),
}

fn entries(mem: &impl Mem, print: &Print) -> Result<Vec<Entry>, Refusal> {
    let mut bytes = vec![0u8; print.count as usize * ENTRY];
    if print.table == 0 || !mem.read(print.table, &mut bytes) {
        return Err(Refusal::Unreadable(print.table));
    }
    let out = bytes
        .chunks_exact(ENTRY)
        .map(|e| Entry {
            hash: u32::from_le_bytes(e[..4].try_into().unwrap_or_default()),
            preset: u64::from_le_bytes(e[PRESET..PRESET + 8].try_into().unwrap_or_default())
                as usize,
            info: u64::from_le_bytes(e[INFO..INFO + 8].try_into().unwrap_or_default()) as usize,
        })
        .collect::<Vec<_>>();
    if let Some(i) = out.iter().position(|e| e.preset == 0) {
        return Err(Refusal::NullPreset(i));
    }
    Ok(out)
}

/// The base type of a name, if its hash and its preset's are the name's.
fn base_of(mem: &impl Mem, types: &[Entry], name: &'static str) -> Result<usize, Refusal> {
    let hash = joaat(name);
    let i = types
        .get(..BASE_TYPES)
        .ok_or(Refusal::BaseHash(name))?
        .iter()
        .position(|e| e.hash == hash)
        .ok_or(Refusal::BaseHash(name))?;
    match read_u32(mem, types[i].preset) {
        Some(h) if h == hash => Ok(i),
        Some(_) => Err(Refusal::BaseHash(name)),
        None => Err(Refusal::Unreadable(types[i].preset)),
    }
}

/// The changes `mode` asks of the table, or why none.
pub(super) fn plan(mem: &impl Mem, print: &Print, mode: Mode) -> Result<Vec<Change>, Refusal> {
    if (print.count, print.preset_count, print.info_count) != (TYPES, PRESETS, INFOS) {
        return Err(Refusal::Counts(
            print.count,
            print.preset_count,
            print.info_count,
        ));
    }
    let types = entries(mem, print)?;
    for name in SENTINELS {
        base_of(mem, &types, name)?;
    }
    let mut sources = Vec::new();
    for (info_name, base_name) in RAIN {
        let source = match mode {
            Mode::Off => return Ok(Vec::new()),
            Mode::Base => types[base_of(mem, &types, base_name)?].preset,
            Mode::Type(n) => types.get(n as usize).ok_or(Refusal::Source(n))?.preset,
        };
        sources.push((joaat(info_name), source));
    }
    // Each type's name: its info's hash, or the type's own hash where it has no info (the base).
    let mut names = Vec::with_capacity(types.len());
    for e in &types {
        names.push(if e.info == 0 {
            e.hash
        } else {
            read_u32(mem, e.info).ok_or(Refusal::Unreadable(e.info))?
        });
    }
    let rainy = |h: u32| RAIN.iter().any(|(n, _)| joaat(n) == h);
    // The skies some type without rain draws. A rain type on one of them is the defect; a rain
    // type with a sky of its own (the mission's 36, say) already draws rain and is left alone.
    let plain: Vec<usize> = types
        .iter()
        .zip(&names)
        .filter(|&(_, &h)| !rainy(h))
        .map(|(e, _)| e.preset)
        .collect();
    let mut changes = Vec::new();
    for (index, e) in types.iter().enumerate().skip(BASE_TYPES) {
        if e.info == 0 || !plain.contains(&e.preset) {
            continue;
        }
        if let Some(&(_, ours)) = sources.iter().find(|&&(h, _)| h == names[index])
            && ours != e.preset
        {
            changes.push(Change {
                index,
                original: e.preset,
                ours,
            });
        }
    }
    Ok(changes)
}

/// Writes the changes, all or none: none where one of their entries is not
/// writable. Returns the ones written.
pub(super) fn apply(mem: &mut impl Mem, print: &Print, changes: &[Change]) -> Vec<Change> {
    let at = |c: &Change| print.table + c.index * ENTRY + PRESET;
    if !changes.iter().all(|c| mem.writable(at(c))) {
        return Vec::new();
    }
    changes
        .iter()
        .copied()
        // SAFETY: the entries of the table `plan` checked, each said writable just above.
        .filter(|c| unsafe { mem.write_ptr(at(c), c.ours) })
        .collect()
}

/// The title's own memory: reads through `ReadProcessMemory`, which fails
/// instead of faulting on memory that went away.
struct Title;

impl Mem for Title {
    fn read(&self, at: usize, out: &mut [u8]) -> bool {
        super::super::copy(at, out)
    }

    fn writable(&self, at: usize) -> bool {
        writable(at)
    }

    unsafe fn write_ptr(&mut self, at: usize, value: usize) -> bool {
        // SAFETY: the caller's promise: an entry's preset pointer of a table `plan` read and
        // checked, in committed writable memory, 8 bytes, aligned (`writable` checked it; entries
        // are 0x38 apart from an aligned table). One atomic store: a reader sees the old preset
        // or ours, never half of each. Both are the title's own presets, built at the table's
        // load and only read since, so nothing behind the pointer needs publishing. Release,
        // with the script mutex held: the weather update that reads it next runs on this thread
        // after the hook returns, and a thread that takes the mutex next sees it through the
        // title's unlock.
        unsafe { AtomicUsize::from_ptr(at as *mut usize) }.store(value, Ordering::Release);
        true
    }
}

/// Whether 8 bytes at `at` are aligned and in committed read-write memory.
fn writable(at: usize) -> bool {
    if !at.is_multiple_of(8) {
        return false;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
            VirtualQuery,
        };
        // SAFETY: plain data, filled by the call.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query; `info` is writable for its size.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, std::mem::size_of_val(&info)) };
        got != 0
            && info.State == MEM_COMMIT
            && matches!(info.Protect, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)
            && at + 8 <= info.BaseAddress as usize + info.RegionSize
    }
    #[cfg(not(windows))]
    false
}

/// What a look remembers between frames.
#[derive(Debug, Default)]
pub(super) struct State {
    /// The table's print when it was changed, and the changes.
    done: Option<(Print, Vec<Change>)>,
    /// The print of the last frame, and whether it held for two frames.
    last: Option<Print>,
    checked: Option<Instant>,
    /// A refusal or a wait was said for this print (said once; looked at
    /// again once a [`CHECK_EVERY`]).
    refused: Option<Print>,
    /// Since when a change waits for its type to leave the weather shown.
    held: Option<Instant>,
    /// A table with an entry that would not take a write: left alone until
    /// its print changes.
    unwritable: Option<Print>,
}

impl State {
    const fn new() -> Self {
        Self {
            done: None,
            last: None,
            checked: None,
            refused: None,
            held: None,
            unwritable: None,
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());

/// Whether this frame looks: a change made, or a table refused, waited for
/// or left alone, is looked at once a [`CHECK_EVERY`], without the mutex in
/// between; else every frame. From the look's own state only.
fn due(state: &State, now: Instant) -> bool {
    let lately = state
        .checked
        .is_some_and(|t| now.duration_since(t) < CHECK_EVERY);
    let settled = state.done.is_some() || state.refused.is_some() || state.unwritable.is_some();
    !(lately && settled)
}

/// What a frame's look decides.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Look {
    /// No table yet (or being replaced): look again next frame.
    NotLoaded,
    /// The table's print moved since the last frame.
    Unsteady,
    /// The change made still stands.
    Kept,
    /// Nothing to do now (refused, nothing to change, or looked at lately).
    Quiet,
    /// The weather shown is one of the types to change: up to [`HOLD_AT_MOST`].
    Wait,
    /// Write these, still under the script mutex, then [`record`] what was written.
    Write(Vec<Change>),
}

/// One frame's look at the table, with the script mutex held, from what
/// [`tick`] read of the title under it: the table's `print`, the six types
/// `shown` (the blend's two, the transition's target, the pin, the script's
/// pair; -1 none) and the time. Writes nothing.
pub(super) fn advance(
    mem: &impl Mem,
    state: &mut State,
    print: Print,
    shown: [i64; 6],
    now: Instant,
    mode: Mode,
) -> Look {
    if mode == Mode::Off {
        return Look::Quiet;
    }
    if print.table == 0 || print.count == 0 || print.presets == 0 {
        state.last = Some(print);
        return Look::NotLoaded;
    }
    if let Some((was, changes)) = &state.done {
        if *was != print {
            // Loaded anew elsewhere: the old table is not ours to write.
            tracing::info!("weather rain sky: the type table was loaded anew; changing it again");
            state.done = None;
        } else {
            if state
                .checked
                .is_some_and(|t| now.duration_since(t) < CHECK_EVERY)
            {
                return Look::Kept;
            }
            state.checked = Some(now);
            let stands = changes
                .iter()
                .all(|c| read_usize(mem, print.table + c.index * ENTRY + PRESET) == Some(c.ours));
            if stands {
                return Look::Kept;
            }
            tracing::info!(
                "weather rain sky: the type table was written anew in place; changing it again"
            );
            state.done = None;
        }
    }
    // The same print two frames running: not a table being built.
    let steady = state.last == Some(print);
    state.last = Some(print);
    if !steady {
        // Another table: a wait for a type shown starts again with it.
        state.held = None;
        return Look::Unsteady;
    }
    if state.unwritable == Some(print) {
        // Left alone until its print changes: looked at again a CHECK_EVERY from now (`due`).
        state.checked = Some(now);
        return Look::Quiet;
    }
    // A table refused (or with nothing to change, or waiting) is looked at again once a while.
    if state.refused == Some(print)
        && state
            .checked
            .is_some_and(|t| now.duration_since(t) < CHECK_EVERY)
    {
        return Look::Quiet;
    }
    state.checked = Some(now);
    let said = state.refused == Some(print);
    match plan(mem, &print, mode) {
        Ok(changes) if changes.is_empty() => {
            if !said {
                tracing::info!("weather rain sky: nothing to change ({mode:?})");
            }
            state.refused = Some(print);
            Look::Quiet
        }
        Ok(changes) => {
            // A sky changed under the weather shown cuts at once, and its textures may wait
            // for the next transition: wait for it to go, up to HOLD_AT_MOST, then change.
            if changes.iter().any(|c| shown.contains(&(c.index as i64))) {
                let since = *state.held.get_or_insert_with(|| {
                    tracing::info!(
                        "weather rain sky: the weather shown is a rain type; waiting for it to go"
                    );
                    now
                });
                if now.duration_since(since) < HOLD_AT_MOST {
                    state.refused = Some(print);
                    return Look::Wait;
                }
            }
            Look::Write(changes)
        }
        Err(why) => {
            if !said {
                tracing::warn!(
                    "weather rain sky: not the checked build's table, nothing changed: {why:?}"
                );
            }
            state.refused = Some(print);
            Look::Quiet
        }
    }
}

/// After a [`Look::Write`]: what was written becomes the change made.
pub(super) fn record(state: &mut State, print: Print, written: Vec<Change>, now: Instant) {
    if written.is_empty() {
        state.refused = Some(print);
        return;
    }
    state.held = None;
    // A wait's refusal ends here: a change undone in place is made again at the look that sees it.
    state.refused = None;
    state.done = Some((print, written));
    state.checked = Some(now);
}

/// The manager's globals from its type count through the script's pair, the
/// span one read of [`manager_snapshot`] covers (the checked build's).
const SNAPSHOT: usize = 0x370;

/// The manager's globals of the checked image at `base`, in one read
/// through the kernel (which fails instead of faulting); with the script
/// mutex held, so no weather native is halfway through a transition.
fn manager_snapshot(m: &WeatherManager, base: usize) -> Option<(Print, [i64; 6])> {
    let mut bytes = [0u8; SNAPSHOT];
    if !super::super::copy(base.checked_add(m.type_count)?, &mut bytes) {
        return None;
    }
    snapshot_of(m, &bytes)
}

/// The `N` bytes of the global at `rva` out of `bytes`, a copy of the globals from `from` on.
fn field<const N: usize>(bytes: &[u8], from: usize, rva: usize) -> Option<[u8; N]> {
    let start = rva.checked_sub(from)?;
    bytes.get(start..start.checked_add(N)?)?.try_into().ok()
}

/// The print and the types shown out of `bytes`, a copy of the manager's
/// globals from its type count on; `None` where a field lies outside it.
fn snapshot_of(m: &WeatherManager, bytes: &[u8]) -> Option<(Print, [i64; 6])> {
    let u32_at =
        |rva: usize| -> Option<u32> { field(bytes, m.type_count, rva).map(u32::from_le_bytes) };
    let i32_at = |rva: usize| -> Option<i64> { u32_at(rva).map(|v| i64::from(v as i32)) };
    let usize_at = |rva: usize| -> Option<usize> {
        field(bytes, m.type_count, rva).map(|b| u64::from_le_bytes(b) as usize)
    };
    let print = Print {
        table: usize_at(m.types)?,
        count: u32_at(m.type_count)?,
        presets: usize_at(m.presets)?,
        preset_count: u32_at(m.preset_count)?,
        info_count: u32_at(m.info_count)?,
    };
    let shown = [
        i64::from(u32_at(m.prev)?),
        i64::from(u32_at(m.next)?),
        i32_at(m.transition_target)?,
        i32_at(m.pinned)?,
        i32_at(m.script_from)?,
        i32_at(m.script_to)?,
    ];
    Some((print, shown))
}

/// The title's script mutex and manager at `base`.
struct TitleScript<'a> {
    t: &'a WeatherRain,
    base: usize,
}

impl Script for TitleScript<'_> {
    fn locked<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        // SAFETY: made by `step` only, under its caller's promise: the checked image at `base`,
        // in the weather task before the weather update.
        unsafe { with_script_lock(self.t, self.base, f) }
    }

    fn snapshot(&self) -> Option<(Print, [i64; 6])> {
        manager_snapshot(&self.t.manager, self.base)
    }
}

#[cfg(windows)]
pub(super) fn this_thread() -> u32 {
    // SAFETY: no arguments, no state.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
pub(super) fn this_thread() -> u32 {
    0
}

fn name_of(hash: u32) -> &'static str {
    RAIN.iter()
        .find(|(n, _)| joaat(n) == hash)
        .map_or("?", |(n, _)| n)
}

/// One change as the log tells it: the type, its name's hash and its
/// presets' (the original's, ours), read before the mutex is let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Said {
    pub index: usize,
    pub name: u32,
    pub from: u32,
    pub to: u32,
}

fn said(mem: &impl Mem, print: &Print, c: &Change) -> Said {
    let info = read_usize(mem, print.table + c.index * ENTRY + INFO);
    Said {
        index: c.index,
        name: info.and_then(|i| read_u32(mem, i)).unwrap_or(0),
        from: read_u32(mem, c.original).unwrap_or(0),
        to: read_u32(mem, c.ours).unwrap_or(0),
    }
}

/// What a frame's [`tick`] did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Tick {
    /// Off, or not due: neither the mutex nor the manager touched.
    Idle,
    /// Another thread holds the script mutex: nothing of the manager read,
    /// the look's state as it was.
    Busy,
    /// The manager's globals did not read: nothing changed.
    Unreadable,
    /// The look, with nothing to write.
    Looked(Look),
    /// An entry would not take the write: nothing written, this table left
    /// alone.
    Unwritable,
    /// Written, with what the log says of each change, and whether a type
    /// shown waited its most.
    Written(Vec<Said>, bool),
}

/// One frame: the script mutex taken without waiting, then under it the
/// manager's globals read in one snapshot, the look, the writes it decides
/// and the log's values; the mutex let go. Held elsewhere: nothing read,
/// nothing of `state` changed, looked at again next frame.
pub(super) fn tick(
    mem: &mut impl Mem,
    script: &impl Script,
    state: &mut State,
    now: Instant,
    mode: Mode,
) -> Tick {
    if mode == Mode::Off || !due(state, now) {
        return Tick::Idle;
    }
    let locked = script.locked(|| {
        let Some((print, shown)) = script.snapshot() else {
            return Tick::Unreadable;
        };
        let changes = match advance(&*mem, state, print, shown, now, mode) {
            Look::Write(changes) => changes,
            look => return Tick::Looked(look),
        };
        let written = apply(mem, &print, &changes);
        if written.is_empty() {
            state.unwritable = Some(print);
            return Tick::Unwritable;
        }
        let told: Vec<Said> = written.iter().map(|c| said(&*mem, &print, c)).collect();
        let waited = written.iter().any(|c| shown.contains(&(c.index as i64)));
        record(state, print, written, now);
        Tick::Written(told, waited)
    });
    locked.unwrap_or(Tick::Busy)
}

/// The step for this frame, before the weather update.
///
/// # Safety
/// The checked image at `base` (the sites of `t`), in the weather task before the weather
/// update.
pub(super) unsafe fn step(t: &WeatherRain, base: usize, mode: Mode) {
    let Ok(mut guard) = STATE.try_lock() else {
        return;
    };
    let script = TitleScript { t, base };
    // The mutex is let go when `tick` returns; the log uses only what it copied.
    match tick(&mut Title, &script, &mut guard, Instant::now(), mode) {
        Tick::Unwritable => tracing::warn!(
            "weather rain sky: a type entry is not writable; nothing changed, this table is left alone"
        ),
        Tick::Written(told, waited) => {
            for s in &told {
                tracing::debug!(
                    "weather rain sky: type {} {} preset {:#010x} -> {:#010x}",
                    s.index,
                    name_of(s.name),
                    s.from,
                    s.to
                );
            }
            tracing::info!(
                "weather rain sky: {} rain types now draw a sky with rain ({mode:?}){}",
                told.len(),
                if waited {
                    "; the weather shown is one of them (waited the most)"
                } else {
                    ""
                }
            );
        }
        Tick::Idle | Tick::Busy | Tick::Unreadable | Tick::Looked(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MUTEX_FREE, ScriptMutex, Taken, try_take};
    use super::*;
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    /// A fake title: a type table, presets and infos at made-up addresses.
    struct Fake {
        bytes: BTreeMap<usize, u8>,
        /// Addresses that refuse a write.
        locked: Vec<usize>,
        /// Reads made.
        reads: Cell<usize>,
    }

    impl Fake {
        fn put(&mut self, at: usize, data: &[u8]) {
            for (i, b) in data.iter().enumerate() {
                self.bytes.insert(at + i, *b);
            }
        }
    }

    impl Mem for Fake {
        fn read(&self, at: usize, out: &mut [u8]) -> bool {
            self.reads.set(self.reads.get() + 1);
            for (i, o) in out.iter_mut().enumerate() {
                match self.bytes.get(&(at + i)) {
                    Some(b) => *o = *b,
                    None => return false,
                }
            }
            true
        }
        fn writable(&self, at: usize) -> bool {
            !self.locked.contains(&at)
        }
        unsafe fn write_ptr(&mut self, at: usize, value: usize) -> bool {
            if !self.writable(at) {
                return false;
            }
            self.put(at, &(value as u64).to_le_bytes());
            true
        }
    }

    const TABLE: usize = 0x10_0000;
    const PRESET_AT: usize = 0x20_0000;
    const INFO_AT: usize = 0x30_0000;
    const BASE_NAMES: [&str; 16] = [
        "HIGHPRESSURE",
        "SUNNY",
        "B2",
        "B3",
        "CLOUDS",
        "OVERCAST",
        "B6",
        "DRIZZLE",
        "RAIN",
        "THUNDER",
        "THUNDERSTORM",
        "HURRICANE",
        "SHOWER",
        "B13",
        "B14",
        "B15",
    ];
    const SPARSE: u32 = 0x6c98_f28e;

    /// 168 types: the base with own presets; 59, 60 (DRIZZLE), 61 (SHOWER) on the sparse preset;
    /// 36 (RAIN) on a dense one; 45 (HURRICANE); the rest SUNNY by name on the sparse preset.
    fn fake() -> (Fake, Print) {
        let mut f = Fake {
            bytes: BTreeMap::new(),
            locked: Vec::new(),
            reads: Cell::new(0),
        };
        let preset = |k: usize| PRESET_AT + k * 0x200;
        let info = |k: usize| INFO_AT + k * 0x40;
        // Presets 0-15: the base's; 16: sparse; 17: dense.
        for (k, n) in BASE_NAMES.iter().enumerate() {
            f.put(preset(k), &joaat(n).to_le_bytes());
        }
        f.put(preset(16), &SPARSE.to_le_bytes());
        f.put(preset(17), &0xd117_1f87u32.to_le_bytes());
        let names = ["SUNNY", "DRIZZLE", "SHOWER", "RAIN", "HURRICANE", "CLOUDS"];
        for (k, n) in names.iter().enumerate() {
            f.put(info(k), &joaat(n).to_le_bytes());
        }
        for i in 0..TYPES as usize {
            let mut e = [0u8; ENTRY];
            let (hash, p, inf) = if i < 16 {
                (joaat(BASE_NAMES[i]), preset(i), 0)
            } else {
                let (p, inf) = match i {
                    60 => (preset(16), info(1)),
                    61 => (preset(16), info(2)),
                    36 => (preset(17), info(3)),
                    45 => (preset(11), info(4)),
                    58 => (preset(5), info(5)),
                    _ => (preset(16), info(0)),
                };
                (0x1000_0000 + i as u32, p, inf)
            };
            e[..4].copy_from_slice(&hash.to_le_bytes());
            e[PRESET..PRESET + 8].copy_from_slice(&(p as u64).to_le_bytes());
            e[INFO..INFO + 8].copy_from_slice(&(inf as u64).to_le_bytes());
            f.put(TABLE + i * ENTRY, &e);
        }
        (
            f,
            Print {
                table: TABLE,
                count: TYPES,
                presets: 0x40_0000,
                preset_count: PRESETS,
                info_count: INFOS,
            },
        )
    }

    fn preset_of(f: &Fake, i: usize) -> usize {
        read_usize(f, TABLE + i * ENTRY + PRESET).unwrap()
    }

    #[test]
    fn names_hash_as_the_title_hashes_them() {
        assert_eq!(joaat("DRIZZLE"), 0x995c_7f44);
        assert_eq!(joaat("SHOWER"), 0xe726_79d5);
        assert_eq!(joaat("SUNNY"), 0x614a_1f91);
        assert_eq!(joaat("OVERCAST"), 0xbb89_8d2d);
    }

    #[test]
    fn the_switch_reads_on_a_type_or_off() {
        // On (the option, or the variable's switch words): the base types, or the type named.
        assert_eq!(mode_of(true, Some("1")), Mode::Base);
        assert_eq!(mode_of(true, Some("on")), Mode::Base);
        assert_eq!(mode_of(true, None), Mode::Base);
        assert_eq!(mode_of(true, Some(" 36 ")), Mode::Type(36));
        // Out of the types' range: no type, so the base types.
        assert_eq!(mode_of(true, Some("168")), Mode::Base);
        // Off whatever the variable's text (the settings layer turns `0` and `off` into off).
        assert_eq!(mode_of(false, Some("36")), Mode::Off);
        assert_eq!(mode_of(false, None), Mode::Off);
        assert_eq!(super::super::sky_type("36"), Some(36));
        assert_eq!(super::super::sky_type("1"), None);
        assert_eq!(super::super::sky_type("168"), None);
        assert_eq!(super::super::sky_type("x"), None);
    }

    #[test]
    fn only_the_seasons_rain_types_change() {
        let (mut f, p) = fake();
        let before: Vec<usize> = (0..TYPES as usize).map(|i| preset_of(&f, i)).collect();
        let changes = plan(&f, &p, Mode::Base).unwrap();
        apply(&mut f, &p, &changes);
        let changed: Vec<usize> = changes.iter().map(|c| c.index).collect();
        // 36 draws a sky of its own (rain): left alone.
        assert_eq!(changed, vec![60, 61]);
        assert_eq!(preset_of(&f, 60), before[7]);
        assert_eq!(preset_of(&f, 61), before[12]);
        for i in (0..TYPES as usize).filter(|i| !changed.contains(i)) {
            assert_eq!(preset_of(&f, i), before[i], "type {i}");
        }
    }

    #[test]
    fn a_type_number_gives_its_preset_to_every_rain_type() {
        let (mut f, p) = fake();
        let dense = preset_of(&f, 36);
        let changes = plan(&f, &p, Mode::Type(36)).unwrap();
        apply(&mut f, &p, &changes);
        assert_eq!(
            changes.iter().map(|c| c.index).collect::<Vec<_>>(),
            vec![60, 61]
        );
        assert_eq!(preset_of(&f, 60), dense);
        assert_eq!(preset_of(&f, 61), dense);
    }

    #[test]
    fn another_build_is_left_alone() {
        let (f, mut p) = fake();
        p.count = 167;
        assert!(matches!(plan(&f, &p, Mode::Base), Err(Refusal::Counts(..))));
        let (mut f, p) = fake();
        f.put(PRESET_AT + 7 * 0x200, &0u32.to_le_bytes());
        assert_eq!(plan(&f, &p, Mode::Base), Err(Refusal::BaseHash("DRIZZLE")));
        let (mut f, p) = fake();
        f.put(TABLE + 70 * ENTRY + PRESET, &0u64.to_le_bytes());
        assert_eq!(plan(&f, &p, Mode::Base), Err(Refusal::NullPreset(70)));
        let (mut f, p) = fake();
        f.bytes.remove(&(TABLE + 100 * ENTRY));
        assert_eq!(plan(&f, &p, Mode::Base), Err(Refusal::Unreadable(TABLE)));
    }

    #[test]
    fn a_second_plan_after_the_change_is_empty() {
        let (mut f, p) = fake();
        let changes = plan(&f, &p, Mode::Base).unwrap();
        apply(&mut f, &p, &changes);
        assert!(plan(&f, &p, Mode::Base).unwrap().is_empty());
    }

    const NONE: [i64; 6] = [59, 59, -1, -1, -1, -1];

    /// One frame's look and the writes it decides, as `tick` makes them under the mutex: the
    /// look, and the writes made.
    fn frame(
        f: &mut Fake,
        state: &mut State,
        print: Print,
        shown: [i64; 6],
        at: Instant,
    ) -> (Look, usize) {
        let look = advance(f, state, print, shown, at, Mode::Base);
        let mut wrote = 0;
        if let Look::Write(changes) = &look {
            let written = apply(f, &print, changes);
            wrote = written.len();
            record(state, print, written, at);
        }
        (look, wrote)
    }

    #[test]
    fn a_table_not_loaded_is_waited_for_then_changed() {
        let (mut f, p) = fake();
        let t0 = Instant::now();
        for missing in [
            Print { table: 0, ..p },
            Print { count: 0, ..p },
            Print { presets: 0, ..p },
        ] {
            let mut state = State::new();
            let before = f.bytes.clone();
            for k in 0..5 {
                let (look, wrote) = frame(
                    &mut f,
                    &mut state,
                    missing,
                    NONE,
                    t0 + Duration::from_secs(k),
                );
                assert_eq!((look, wrote), (Look::NotLoaded, 0));
            }
            assert_eq!(f.bytes, before);
        }
        let mut state = State::new();
        assert_eq!(
            frame(&mut f, &mut state, Print { table: 0, ..p }, NONE, t0).0,
            Look::NotLoaded
        );
        // Loaded: one frame to see it hold still, then the change.
        assert_eq!(frame(&mut f, &mut state, p, NONE, t0).0, Look::Unsteady);
        let (look, wrote) = frame(&mut f, &mut state, p, NONE, t0);
        assert!(matches!(look, Look::Write(_)));
        assert_eq!(wrote, 2);
        assert_eq!(
            frame(&mut f, &mut state, p, NONE, t0 + Duration::from_secs(5)).0,
            Look::Kept
        );
    }

    #[test]
    fn a_refused_table_is_never_written() {
        let (mut f, mut p) = fake();
        p.count = 167;
        let before = f.bytes.clone();
        let mut state = State::new();
        let t0 = Instant::now();
        for k in 0..300 {
            let (look, wrote) = frame(
                &mut f,
                &mut state,
                p,
                NONE,
                t0 + Duration::from_millis(500 * k),
            );
            assert!(!matches!(look, Look::Write(_)));
            assert_eq!(wrote, 0);
        }
        assert_eq!(f.bytes, before);
    }

    #[test]
    fn a_type_shown_waits_its_most_then_changes() {
        let (mut f, p) = fake();
        let before = f.bytes.clone();
        // A scripted transition heading for 60 (DRIZZLE), one of the types to change.
        let shown = [59, 59, 60, -1, -1, -1];
        let mut state = State::new();
        let t0 = Instant::now();
        let s = |k: u64| t0 + Duration::from_secs(k);
        assert_eq!(frame(&mut f, &mut state, p, shown, s(0)).0, Look::Unsteady);
        // The wait starts at the first steady look and lasts its 120 s.
        for k in [1, 2, 60, 120] {
            assert_eq!(
                frame(&mut f, &mut state, p, shown, s(k)),
                (Look::Wait, 0),
                "at {k} s"
            );
        }
        assert_eq!(f.bytes, before);
        let (look, wrote) = frame(&mut f, &mut state, p, shown, s(121));
        assert!(matches!(look, Look::Write(_)));
        assert_eq!(wrote, 2);
    }

    #[test]
    fn one_unwritable_entry_writes_none() {
        let (mut f, p) = fake();
        f.locked.push(TABLE + 61 * ENTRY + PRESET);
        let before = f.bytes.clone();
        let changes = plan(&f, &p, Mode::Base).unwrap();
        assert_eq!(changes.len(), 2);
        assert!(apply(&mut f, &p, &changes).is_empty());
        assert_eq!(f.bytes, before);
    }

    const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    #[test]
    fn one_snapshot_holds_the_managers_globals() {
        let m = larp_game::hooks::hooks(RETAIL)
            .and_then(|h| h.weather_rain.as_ref())
            .expect("build 1.0.2.1 has the rain sites")
            .manager;
        let mut bytes = [0u8; SNAPSHOT];
        let mut put = |rva: usize, v: &[u8]| {
            bytes[rva - m.type_count..][..v.len()].copy_from_slice(v);
        };
        put(m.types, &(TABLE as u64).to_le_bytes());
        put(m.type_count, &TYPES.to_le_bytes());
        put(m.presets, &0x40_0000u64.to_le_bytes());
        put(m.preset_count, &PRESETS.to_le_bytes());
        put(m.info_count, &INFOS.to_le_bytes());
        put(m.prev, &59u32.to_le_bytes());
        put(m.next, &60u32.to_le_bytes());
        put(m.transition_target, &60i32.to_le_bytes());
        put(m.pinned, &(-1i32).to_le_bytes());
        put(m.script_from, &(-1i32).to_le_bytes());
        put(m.script_to, &36i32.to_le_bytes());
        let (_, p) = fake();
        assert_eq!(snapshot_of(&m, &bytes), Some((p, [59, 60, 60, -1, -1, 36])));
        // A copy one byte short: the script's pair is not in it, so nothing is read.
        assert_eq!(snapshot_of(&m, &bytes[..SNAPSHOT - 1]), None);
    }

    /// Thread ids: this test's frame, and a weather native's.
    const READER: u32 = 5;
    const WRITER: u32 = 77;

    /// A fake title's script mutex (its lock word, taken as the title's lock takes it) and the
    /// manager's globals, with the snapshots counted.
    struct Manager {
        mutex: ScriptMutex,
        print: Mutex<Print>,
        shown: Mutex<[i64; 6]>,
        snapshots: AtomicUsize,
    }

    impl Manager {
        fn new(print: Print, shown: [i64; 6]) -> Self {
            Self {
                mutex: ScriptMutex {
                    word: AtomicU64::new(MUTEX_FREE),
                    _waiters: AtomicU64::new(0),
                    recursion: AtomicU32::new(0),
                },
                print: Mutex::new(print),
                shown: Mutex::new(shown),
                snapshots: AtomicUsize::new(0),
            }
        }

        fn free(&self) -> bool {
            self.mutex.word.load(Ordering::Relaxed) == MUTEX_FREE
                && self.mutex.recursion.load(Ordering::Relaxed) == 0
        }
    }

    /// The title's unlock, with no waiters: the count one less, and the word free at 0.
    fn let_go(m: &ScriptMutex) {
        if m.recursion.fetch_sub(1, Ordering::Relaxed) == 1 {
            m.word.store(MUTEX_FREE, Ordering::Release);
        }
    }

    /// The manager as thread `me` sees it.
    struct FakeScript<'a> {
        m: &'a Manager,
        me: u32,
    }

    impl Script for FakeScript<'_> {
        fn locked<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
            if try_take(&self.m.mutex, self.me) == Taken::No {
                return None;
            }
            let out = f();
            let_go(&self.m.mutex);
            Some(out)
        }

        fn snapshot(&self) -> Option<(Print, [i64; 6])> {
            self.m.snapshots.fetch_add(1, Ordering::Relaxed);
            Some((*self.m.print.lock().unwrap(), *self.m.shown.lock().unwrap()))
        }
    }

    fn preset_in(f: &Fake, table: usize, i: usize) -> usize {
        read_usize(f, table + i * ENTRY + PRESET).unwrap()
    }

    #[test]
    fn a_writer_holding_the_mutex_is_waited_out_then_seen_whole() {
        let (mut f, p) = fake();
        // The table the writer moves the manager to: the same types at another address.
        const MOVED: usize = 0x50_0000;
        for i in 0..TYPES as usize {
            let mut e = [0u8; ENTRY];
            assert!(f.read(TABLE + i * ENTRY, &mut e));
            f.put(MOVED + i * ENTRY, &e);
        }
        let moved = Print {
            table: MOVED,
            presets: p.presets + 0x1000,
            ..p
        };
        let m = Manager::new(p, NONE);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        let s = |k: u64| t0 + Duration::from_secs(k);
        let base = Mode::Base;
        assert_eq!(
            tick(&mut f, &script, &mut state, s(0), base),
            Tick::Looked(Look::Unsteady)
        );
        // Written, with what the log says read under the mutex.
        let Tick::Written(told, false) = tick(&mut f, &script, &mut state, s(0), base) else {
            panic!("not written");
        };
        let drizzle = joaat("DRIZZLE");
        assert_eq!(told.len(), 2);
        assert_eq!(
            told[0],
            Said {
                index: 60,
                name: drizzle,
                from: SPARSE,
                to: drizzle
            }
        );
        assert!(m.free());
        let first = f.bytes.clone();
        let was = format!("{state:?}");
        let reads = f.reads.get();
        let (paused, go) = (Barrier::new(2), Barrier::new(2));
        // Asserted once both threads are through, so that a failure does not leave one waiting.
        let (busy, writer_took) = std::thread::scope(|threads| {
            let writer = threads.spawn(|| {
                // A weather native: the mutex, the table moved, a pause, the presets moved.
                let took = try_take(&m.mutex, WRITER);
                m.print.lock().unwrap().table = MOVED;
                paused.wait();
                go.wait();
                m.print.lock().unwrap().presets = moved.presets;
                if took != Taken::No {
                    let_go(&m.mutex);
                }
                took
            });
            paused.wait();
            // Halfway through, and due a look.
            let busy = [2, 3, 10].map(|k| tick(&mut f, &script, &mut state, s(k), base));
            go.wait();
            (busy, writer.join().unwrap())
        });
        assert_eq!(writer_took, Taken::Fresh);
        // Nothing read, written or changed.
        assert_eq!(busy, [Tick::Busy, Tick::Busy, Tick::Busy]);
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 2);
        assert_eq!(f.reads.get(), reads);
        assert_eq!(f.bytes, first);
        assert_eq!(format!("{state:?}"), was);
        assert!(m.free());
        // Let go: the table moved whole, seen once; a look later it is changed, the old one
        // left as it was.
        assert_eq!(
            tick(&mut f, &script, &mut state, s(11), base),
            Tick::Looked(Look::Unsteady)
        );
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 3);
        assert!(matches!(
            tick(&mut f, &script, &mut state, s(11), base),
            Tick::Written(ref w, false) if w.len() == 2
        ));
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 4);
        assert_eq!(preset_in(&f, MOVED, 60), preset_in(&f, TABLE, 60));
        assert_eq!(preset_in(&f, MOVED, 61), preset_in(&f, TABLE, 61));
        for i in 0..TYPES as usize {
            let mut e = [0u8; ENTRY];
            assert!(FakeView(&first).read(TABLE + i * ENTRY, &mut e));
            let mut now = [0u8; ENTRY];
            assert!(f.read(TABLE + i * ENTRY, &mut now));
            assert_eq!(now, e, "type {i} of the old table");
        }
        assert!(m.free());
    }

    #[test]
    fn the_mutex_this_thread_holds_is_entered_again() {
        let (mut f, p) = fake();
        let m = Manager::new(p, NONE);
        // This thread holds it already (a native's frame, say).
        assert_eq!(try_take(&m.mutex, READER), Taken::Fresh);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        assert_eq!(
            tick(&mut f, &script, &mut state, t0, Mode::Base),
            Tick::Looked(Look::Unsteady)
        );
        assert!(matches!(
            tick(&mut f, &script, &mut state, t0, Mode::Base),
            Tick::Written(ref w, false) if w.len() == 2
        ));
        // Given back as it was taken: still this thread's, once.
        assert_eq!(
            m.mutex.word.load(Ordering::Relaxed),
            u64::from(READER) << 32 | 1
        );
        assert_eq!(m.mutex.recursion.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn another_build_is_refused_under_the_mutex_once_a_second() {
        let (mut f, mut p) = fake();
        p.count = 167;
        let before = f.bytes.clone();
        let m = Manager::new(p, NONE);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        for k in 0..300 {
            let t = tick(
                &mut f,
                &script,
                &mut state,
                t0 + Duration::from_millis(500 * k),
                Mode::Base,
            );
            assert!(
                matches!(t, Tick::Idle | Tick::Looked(Look::Unsteady | Look::Quiet)),
                "{t:?}"
            );
        }
        assert_eq!(f.bytes, before);
        // Two looks to be steady, then one a second: the frames at 1.5 s, 2.5 s, ... 149.5 s.
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 151);
        assert!(m.free());
    }

    #[test]
    fn an_unwritable_entry_writes_none_and_leaves_the_table_alone() {
        let (mut f, p) = fake();
        f.locked.push(TABLE + 60 * ENTRY + PRESET);
        let before = f.bytes.clone();
        let m = Manager::new(p, NONE);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        let mut at = |ms: u64| {
            tick(
                &mut f,
                &script,
                &mut state,
                t0 + Duration::from_millis(ms),
                Mode::Base,
            )
        };
        assert_eq!(at(0), Tick::Looked(Look::Unsteady));
        assert_eq!(at(0), Tick::Unwritable);
        // Left alone, and looked at once a second: of a frame every 100 ms for 10 s, only the
        // ones at 1 s, 2 s, ... 10 s take the mutex and read the manager.
        let mut looks = Vec::new();
        for ms in (100..=10_000).step_by(100) {
            match at(ms) {
                Tick::Idle => {}
                Tick::Looked(Look::Quiet) => looks.push(ms),
                t => panic!("at {ms} ms: {t:?}"),
            }
        }
        assert_eq!(looks, (1..=10u64).map(|s| s * 1000).collect::<Vec<_>>());
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 2 + 10);
        assert_eq!(f.bytes, before);
        assert!(m.free());
    }

    #[test]
    fn a_change_undone_in_place_after_a_wait_is_made_again_at_once() {
        let (mut f, p) = fake();
        let original = [60, 61].map(|i| preset_of(&f, i));
        // DRIZZLE's and SHOWER's own presets (base types 7 and 12): what 60 and 61 are given.
        let rainy = [7, 12].map(|i| preset_of(&f, i));
        // A scripted transition heading for 60 (DRIZZLE): the change waits for it to go.
        let m = Manager::new(p, [59, 59, 60, -1, -1, -1]);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        let s = |k: u64| t0 + Duration::from_secs(k);
        assert_eq!(
            tick(&mut f, &script, &mut state, s(0), Mode::Base),
            Tick::Looked(Look::Unsteady)
        );
        assert_eq!(
            tick(&mut f, &script, &mut state, s(0), Mode::Base),
            Tick::Looked(Look::Wait)
        );
        // The transition over, the next look makes the change.
        *m.shown.lock().unwrap() = NONE;
        let t = tick(&mut f, &script, &mut state, s(1), Mode::Base);
        assert!(
            matches!(t, Tick::Written(ref w, false) if w.len() == 2),
            "{t:?}"
        );
        assert_eq!([60, 61].map(|i| preset_of(&f, i)), rainy);
        // The entries written anew in place (the same print): the look that sees it makes the
        // change again, not a CHECK_EVERY later.
        for (i, was) in [60, 61].into_iter().zip(original) {
            f.put(TABLE + i * ENTRY + PRESET, &(was as u64).to_le_bytes());
        }
        let t = tick(&mut f, &script, &mut state, s(2), Mode::Base);
        assert!(
            matches!(t, Tick::Written(ref w, false) if w.len() == 2),
            "{t:?}"
        );
        assert_eq!([60, 61].map(|i| preset_of(&f, i)), rainy);
        assert!(m.free());
    }

    #[test]
    fn off_touches_neither_the_mutex_nor_the_manager() {
        let (mut f, p) = fake();
        let m = Manager::new(p, NONE);
        let script = FakeScript { m: &m, me: READER };
        let mut state = State::new();
        let t0 = Instant::now();
        for k in 0..3 {
            assert_eq!(
                tick(
                    &mut f,
                    &script,
                    &mut state,
                    t0 + Duration::from_secs(k),
                    Mode::Off
                ),
                Tick::Idle
            );
        }
        assert_eq!(m.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(f.reads.get(), 0);
        assert!(m.free());
    }

    #[test]
    fn a_change_made_is_looked_at_once_a_second_without_the_mutex_between() {
        let mut state = State::new();
        let at = Instant::now();
        assert!(due(&state, at));
        state.checked = Some(at);
        state.done = Some((Print::default(), Vec::new()));
        assert!(!due(&state, at + CHECK_EVERY / 2));
        assert!(due(&state, at + CHECK_EVERY));
        state.done = None;
        state.refused = Some(Print::default());
        assert!(!due(&state, at + CHECK_EVERY / 2));
        state.refused = None;
        state.unwritable = Some(Print::default());
        assert!(!due(&state, at + CHECK_EVERY / 2));
        // Neither made nor refused (a table being loaded): every frame.
        state.unwritable = None;
        assert!(due(&state, at + CHECK_EVERY / 2));
    }

    /// Reads a snapshot of a fake's bytes.
    struct FakeView<'a>(&'a BTreeMap<usize, u8>);

    impl Mem for FakeView<'_> {
        fn read(&self, at: usize, out: &mut [u8]) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                match self.0.get(&(at + i)) {
                    Some(b) => *o = *b,
                    None => return false,
                }
            }
            true
        }
        fn writable(&self, _at: usize) -> bool {
            false
        }
        unsafe fn write_ptr(&mut self, _at: usize, _value: usize) -> bool {
            false
        }
    }
}
