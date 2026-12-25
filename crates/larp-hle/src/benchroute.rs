//! A fixed benchmark route, build 1.0.2.1 only: `LARP_BENCH_ROUTE=downtown`.
//! Off, and nothing hooked, without the variable.
//!
//! `downtown` flies the player in a small car with its collision off around
//! a 2400 m square over the city (corner -2600, -1000), at 30 m/s, 40 m above
//! the ground (followed and smoothed), the camera sweeping 60 degrees each
//! way every 6 seconds. One lap is about 5 min 20 s and the flight goes on
//! lapping. Before it starts the clock is set to 12:00 and paused, the
//! weather to clear and held, the wanted level capped at zero (a chase would
//! make every run different) and the player made invincible. Every run, on
//! every machine, sees the same places from the same height at the same
//! time of day; only traffic and pedestrians differ.
//!
//! The log says when the flight starts (`bench route: downtown: start`) and
//! gives the frame times of each lap when it ends ([`larp_gpu::laps`]). The
//! first lap warms the caches up; the two after it are the result
//! ([`Score`]). The flight goes by the clock and not by the frames, so a
//! slower build sees the same places in the same time.
//!
//! The title runs on a copy of the player's save, made anew before each run
//! (`apps/larp/src/benchsave.rs`); [`install`] is only called with it.
//!
//! How. The title's scripts call natives through handlers
//! `void(NativeContext*)`, arguments and results in 8-byte cells (an entity
//! or a vector takes two). The handlers used here are found by their offsets
//! in 1.0.2.1, and each is checked to be the native expected: a handler
//! opens with `cmp dword [rcx+10h], 0` (the argument count) and a `js` to a
//! cold block that writes the native's 64-bit id with `mov r64, imm64`,
//! which must be the id asked for. One difference, or another build, places
//! nothing.
//!
//! The route runs on the title's script update path: PLAYER_PED_ID's handler
//! gets an entry hook ([`callhook::hook_entry`]), as nearly every script
//! calls it every frame. Once per game frame (GET_FRAME_COUNT changes), and
//! always in the same script thread (GET_ID_OF_THIS_THREAD; elected as the
//! one that calls on the most of 60 frames, as many entity flags belong to
//! the script thread that set them), the route takes one step. Non-elected
//! script threads exit before locking once an elected thread is active and
//! current. Every native call goes through a guard with an exception handler
//! of its own: a fault in the title's code stops the route with a log line
//! and restores player/vehicle collision, freeze, invincibility, and the
//! paused clock where checked natives exist.
//!
//! The car is made with the title's asynchronous create native, held
//! strongly until the create task is done, then taken out of it.
//!
//! Credits. Ported from VIctory-xmem's `bench_route.rs` (GPL-3.0; the
//! downtown route as reviewed there). The script hook, the native-call
//! guard, the thread election and the spawn follow ViceHook
//! (<https://github.com/0x000NULL/vicehook>, MIT, Copyright (c) 2026 Ethan
//! Aldrich); the flight follows ViceMenu's `flybench`. The native ids and
//! argument layouts follow the NativeDB carried by ViceHook's
//! `sdk/inc/natives.h` (CC BY 4.0). See `docs/benchmark-route.md`.

use std::ffi::OsStr;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};

use larp_loader::callhook::{self, Regs};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, RtlUnwindEx};

/// The retail build these offsets are for (1.0.2.1, the BLAKE3 of the exe).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Supported routes for `LARP_BENCH_ROUTE`.
const ROUTES: [&str; 1] = ["downtown"];

/// A native: its name, its id and its handler's offset in 1.0.2.1.
#[derive(Clone, Copy)]
struct Native {
    name: &'static str,
    id: u64,
    rva: usize,
}

macro_rules! natives {
    ($($konst:ident = $name:literal, $id:literal, $rva:literal;)*) => {
        $(const $konst: Native = Native { name: $name, id: $id, rva: $rva };)*
        const ALL: &[Native] = &[$($konst),*];
    };
}

natives! {
    PLAYER_PED_ID = "PLAYER_PED_ID", 0x6471_F11F_F69D_8A77, 0x450_4480;
    GET_FRAME_COUNT = "GET_FRAME_COUNT", 0x030E_FF3E_8820_56A7, 0x3E8_5700;
    GET_ID_OF_THIS_THREAD = "GET_ID_OF_THIS_THREAD", 0x9410_969F_AAAD_A3CB, 0x446_8FF0;
    SET_ENTITY_COORDS_NO_OFFSET = "SET_ENTITY_COORDS_NO_OFFSET", 0x53E2_5C7A_DC65_CCAE, 0x3C1_36D0;
    SET_ENTITY_HEADING = "SET_ENTITY_HEADING", 0xBA3B_9AE4_30D4_63F9, 0x3C1_3B80;
    SET_ENTITY_INVINCIBLE = "SET_ENTITY_INVINCIBLE", 0x3BD9_0347_5A3C_78C9, 0x3C1_4370;
    SET_ENTITY_COLLISION = "SET_ENTITY_COLLISION", 0xF6BA_C473_0990_7DF6, 0x3C1_34D0;
    FREEZE_ENTITY_POSITION = "FREEZE_ENTITY_POSITION", 0x294E_68AB_8261_0485, 0x3C0_8A00;
    GET_GROUND_Z = "GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD", 0x9CE6_1954_D5D6_3565, 0x3E8_5910;
    SET_CAM_RELATIVE = "_0x19A22EB794602C16 (camera heading, pitch)", 0x19A2_2EB7_9460_2C16, 0x3CD_0020;
    SET_PED_INTO_VEHICLE = "SET_PED_INTO_VEHICLE", 0x61E3_F9C2_08A4_F29D, 0x4BF_8EA0;
    CREATE_VEHICLE = "CREATE_VEHICLE_ASYNC", 0xE964_9529_58DE_F7B3, 0x4A8_0260;
    SET_CLOCK_TIME = "SET_CLOCK_TIME", 0x04D2_1127_C5AD_3A60, 0x3CD_69A0;
    PAUSE_CLOCK = "PAUSE_CLOCK", 0x6D40_C881_B2E5_A6F3, 0x3CD_53C0;
    SET_WEATHER_TYPE = "SET_WEATHER_TYPE", 0x01F6_A4A5_A6E8_B0E5, 0x3E9_20D0;
    REQUEST_COLLISION_AT_COORD = "REQUEST_COLLISION_AT_COORD", 0x9D5F_CC36_F5C8_DF0E, 0x446_9E80;
    SET_MAX_WANTED_LEVEL = "SET_MAX_WANTED_LEVEL", 0x11DC_91E6_D75B_42D3, 0x3E9_0B70;
}

/// PLAYER_PED_ID's handler's first 14 bytes (`push rsi; push rdi; push rbx;
/// sub rsp, 30h; cmp dword [rcx+10h], 0; mov rsi, rcx`): whole
/// instructions, position independent.
const PLAYER_PED_ID_PROLOGUE: [u8; 14] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce,
];

/// Spawning: the strong-handle helpers `(holder, object)` and `(holder)`,
/// the vehicle create task type (its record hash), the small car's model
/// key, and how long a create may take.
const PIN: usize = 0x381_A110;
const UNPIN: usize = 0x205_D410;
const VEHICLE_TASK: u64 = 0xB160_382E_3F59_FF92;
const CAR_MODEL: u64 = 0x2C2A_ED8C_DC20_8C27;
const SPAWN_WAIT: Duration = Duration::from_secs(30);

/// The script thread election (frames).
const ELECT_FRAMES: i64 = 60;
const LOST_FRAMES: i64 = 90;
/// How high the player is held over the start while its ground streams in.
const HOLD_Z: f32 = 300.0;
/// The time constant of the flight's ground-follow smoothing, in seconds.
const GROUND_SMOOTH: f32 = 0.33;
/// From the player's first appearance to the route's setup.
const SETTLE: Duration = Duration::from_secs(15);
/// The longest the start waits for the ground to stream in (under Proton
/// the corner's collision took 43 s in one run and more than 60 s in
/// another).
const GROUND_WAIT: Duration = Duration::from_secs(180);

/// The square's corner (x, y), the ground height the flight is measured
/// from where the ground has not streamed in yet, the side in metres, the
/// speed in m/s and the height above the ground.
const CORNER: (f32, f32) = (-2600.0, -1000.0);
const REFERENCE_GROUND: f32 = 5.0;
const SIDE: f32 = 2400.0;
const SPEED: f32 = 30.0;
const UP: f32 = 40.0;

/// The title's heading (degrees, 0 north, counter-clockwise) of travel from
/// `from` to `to`.
fn heading(from: (f32, f32), to: (f32, f32)) -> f32 {
    (-(to.0 - from.0)).atan2(to.1 - from.1).to_degrees()
}

/// Where the flight is `seconds` after it started: (x, y), the heading, and
/// the laps completed. Corner, then +x, +y, back -x, -y.
fn flight_at(seconds: f32) -> ((f32, f32), f32, u32) {
    let corners = [
        (0.0, 0.0),
        (SIDE, 0.0),
        (SIDE, SIDE),
        (0.0, SIDE),
        (0.0, 0.0),
    ];
    let travelled = seconds.max(0.0) * SPEED;
    let d = travelled % (4.0 * SIDE);
    let leg = ((d / SIDE) as usize).min(3);
    let f = (d - leg as f32 * SIDE) / SIDE;
    let (a, b) = (corners[leg], corners[leg + 1]);
    let (x0, y0) = CORNER;
    let at = (x0 + a.0 + (b.0 - a.0) * f, y0 + a.1 + (b.1 - a.1) * f);
    (at, heading(a, b), (travelled / (4.0 * SIDE)) as u32)
}

/// The camera's sweep (radians, relative to the heading) `seconds` into the
/// flight: +-60 degrees over a 6 s period.
fn sweep(seconds: f32) -> f32 {
    (seconds * std::f32::consts::TAU / 6.0).sin() * 60f32.to_radians()
}

/// The flight's height over the smoothed ground (none yet: the reference
/// height).
fn height(ground: Option<f32>) -> f32 {
    let floor = REFERENCE_GROUND + UP;
    ground.map_or(floor, |g| floor.max(g + UP))
}

/// Whether `LARP_BENCH_ROUTE` selects a supported route (`downtown`).
/// Off words, empty, and unset return `false` quietly; any other value
/// logs a warning through `larp_core::switch::word_in` and returns `false`.
fn asked_in(value: Option<&OsStr>) -> bool {
    if value
        .and_then(OsStr::to_str)
        .and_then(larp_core::switch::on_off)
        == Some(false)
    {
        return false;
    }
    larp_core::switch::word_in("LARP_BENCH_ROUTE", value, &ROUTES).is_some()
}

/// Whether the route is asked for, read once.
pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| asked_in(std::env::var_os("LARP_BENCH_ROUTE").as_deref()))
}

/// Whether the offsets here are those of the build with this hash.
pub fn knows_build(blake3_hex: &str) -> bool {
    blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD)
}

/// The save this run started from ([`install`]).
static SAVE: OnceLock<String> = OnceLock::new();
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static TICKING: AtomicBool = AtomicBool::new(false);
/// Setup has begun to change the world (time, weather, invincibility,
/// position).
static SETUP_BEGAN: AtomicBool = AtomicBool::new(false);
/// The route ended: the hook only passes calls on.
static DONE: AtomicBool = AtomicBool::new(false);
static LAST_FRAME: AtomicI64 = AtomicI64::new(-1);
/// Elected script thread id (0 = none) and last frame seen there, mirrored
/// from [`Driver::chosen`] so non-elected threads skip locking [`STATE`].
static CHOSEN_THREAD: AtomicI64 = AtomicI64::new(0);
static CHOSEN_SEEN: AtomicI64 = AtomicI64::new(-1);
/// Spawned mover vehicle cells, published before changing its flags for abort cleanup.
static MOVER_CELLS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static MOVER_READY: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static MOVER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static STATE: Mutex<Option<Driver>> = Mutex::new(None);
/// Where the last fault caught by the guard was.
static FAULT_AT: AtomicUsize = AtomicUsize::new(0);

/// Clears [`TICKING`] on every exit, a Rust unwind out of the step included.
struct Ticking;

impl Drop for Ticking {
    fn drop(&mut self) {
        TICKING.store(false, Release);
    }
}

// The guard: `larp_route_guard(f, a, b, out)` calls `f(a, b)`, stores its
// rax in `*out` and returns 0; an exception in `f` that nothing below
// handles reaches `larp_route_except`, which unwinds to the landing with the
// exception code in eax (what `__try`/`__except` does in C).
std::arch::global_asm!(
    ".globl larp_route_guard",
    ".globl larp_route_landing",
    ".def larp_route_guard",
    ".scl 2",
    ".type 32",
    ".endef",
    ".seh_proc larp_route_guard",
    "larp_route_guard:",
    "push rbx",
    ".seh_pushreg rbx",
    "sub rsp, 32",
    ".seh_stackalloc 32",
    ".seh_endprologue",
    ".seh_handler larp_route_except, @except",
    "mov rbx, r9",
    "mov rax, rcx",
    "mov rcx, rdx",
    "mov rdx, r8",
    "call rax",
    "mov qword ptr [rbx], rax",
    "xor eax, eax",
    "larp_route_landing:",
    "add rsp, 32",
    "pop rbx",
    "ret",
    ".seh_endproc",
);

unsafe extern "system" {
    fn larp_route_guard(f: usize, a: usize, b: usize, out: *mut u64) -> u32;
    fn larp_route_landing();
}

/// The guard's exception handler (an x64 language handler).
#[unsafe(no_mangle)]
unsafe extern "system" fn larp_route_except(
    record: *mut EXCEPTION_RECORD,
    frame: *mut core::ffi::c_void,
    context: *mut CONTEXT,
    _dispatcher: *mut core::ffi::c_void,
) -> i32 {
    // EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND | EXCEPTION_TARGET_UNWIND
    // | EXCEPTION_COLLIDED_UNWIND: an unwind passing through, not ours to take.
    const UNWIND: u32 = 0x66;
    // SAFETY: the system passes the exception being dispatched.
    let (flags, code, at) = unsafe {
        (
            (*record).ExceptionFlags,
            (*record).ExceptionCode as u32,
            (*record).ExceptionAddress as usize,
        )
    };
    if flags & UNWIND != 0 {
        return 1; // ExceptionContinueSearch
    }
    FAULT_AT.store(at, Relaxed);
    // SAFETY: unwinds to the guard's own frame (`frame` is its establisher
    // frame) and resumes at its landing with the code as its result, as
    // `__C_specific_handler` does for `__except`. Does not return.
    unsafe {
        RtlUnwindEx(
            frame,
            larp_route_landing as *const core::ffi::c_void,
            record,
            code as usize as *const core::ffi::c_void,
            context,
            std::ptr::null(),
        );
    }
    1
}

/// A fault in a guarded call: the exception code.
#[derive(Clone, Copy, Debug)]
struct Fault(u32);

/// Calls `f(a, b)` under the guard.
///
/// # Safety
/// `f` is a function taking two integer arguments, callable here.
unsafe fn guarded(f: usize, a: usize, b: usize) -> Result<u64, Fault> {
    let mut out = 0u64;
    // SAFETY: forwarded from the caller; `out` lives across the call.
    match unsafe { larp_route_guard(f, a, b, &mut out) } {
        0 => Ok(out),
        code => Err(Fault(code)),
    }
}

/// What a native handler is given.
#[repr(C)]
struct NativeContext {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

const _: () = assert!(size_of::<NativeContext>() == 24);
const _: () = assert!(std::mem::offset_of!(NativeContext, args) == 0);
const _: () = assert!(std::mem::offset_of!(NativeContext, ret) == 8);
const _: () = assert!(std::mem::offset_of!(NativeContext, argc) == 16);
const _: () = assert!(std::mem::offset_of!(NativeContext, retc) == 20);

/// The id the handler at `at` writes in its cold block, if it has the
/// usual shape.
///
/// # Safety
/// `at` and the 0x50 bytes after it are mapped code in the image of `size`
/// bytes at `base`; its cold block is checked separately before it is read.
unsafe fn handler_id(base: usize, size: usize, at: usize) -> Option<u64> {
    let image_end = base.checked_add(size)?;
    if at < base || at.checked_add(0x50)? > image_end {
        return None;
    }
    // SAFETY: as the caller promises, and checked above.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, 0x50) };
    let o = code
        .windows(4)
        .position(|w| w == [0x83, 0x79, 0x10, 0x00])?;
    let mut cold = None;
    for k in o + 4..(o + 16).min(code.len() - 6) {
        if code[k] == 0x78 {
            cold = at
                .checked_add(k + 2)?
                .checked_add_signed(code[k + 1] as i8 as isize);
            break;
        }
        if code[k] == 0x0f && code[k + 1] == 0x88 {
            let rel = i32::from_le_bytes([code[k + 2], code[k + 3], code[k + 4], code[k + 5]]);
            cold = at.checked_add(k + 6)?.checked_add_signed(rel as isize);
            break;
        }
    }
    let cold = cold?;
    if cold < base || cold.checked_add(24)? > image_end {
        return None;
    }
    let mut block = [0u8; 24];
    // SAFETY: `cold..cold + 24` lies inside the caller's mapped image or test buffer (checked above).
    if !unsafe { crate::memcheck::read_bytes(cold, &mut block) } {
        return None;
    }
    (0..14)
        .find(|&k| matches!(block[k], 0x48 | 0x49) && (0xb8..=0xbf).contains(&block[k + 1]))
        .map(|k| {
            let mut id = [0u8; 8];
            id.copy_from_slice(&block[k + 2..k + 10]);
            u64::from_le_bytes(id)
        })
}

/// Why the route stops.
#[derive(Debug)]
enum RouteError {
    Fault(&'static str, Fault),
    Failed(String),
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteError::Fault(name, Fault(code)) => {
                write!(
                    f,
                    "{name} faulted (exception {code:#010x} at {:#x})",
                    FAULT_AT.load(Relaxed)
                )
            }
            RouteError::Failed(why) => f.write_str(why),
        }
    }
}

type Step<T> = Result<T, RouteError>;

/// Calls a native: `args` its cells; the first result cells back. A call
/// to PLAYER_PED_ID goes through the hook, which passes it on (the step
/// holds [`TICKING`]).
fn call(n: Native, args: &[u64]) -> Step<[u64; 4]> {
    let mut cells = [0u64; 32];
    if args.len() > cells.len() {
        return Err(RouteError::Failed(format!(
            "{} received too many arguments ({})",
            n.name,
            args.len()
        )));
    }
    let handler = BASE
        .load(Relaxed)
        .checked_add(n.rva)
        .ok_or_else(|| RouteError::Failed(format!("{} handler address overflow", n.name)))?;
    cells[..args.len()].copy_from_slice(args);
    let mut ret = [0u64; 16];
    let mut ctx = NativeContext {
        args: cells.as_mut_ptr(),
        ret: ret.as_mut_ptr(),
        argc: args.len() as i32,
        retc: 4,
    };
    // SAFETY: a handler checked at start to be this native's; the context
    // and its cells live across the call.
    unsafe { guarded(handler, &mut ctx as *mut NativeContext as usize, 0) }
        .map_err(|f| RouteError::Fault(n.name, f))?;
    Ok([ret[0], ret[1], ret[2], ret[3]])
}

/// A script entity reference (two cells); all zero is none.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Entity([u64; 2]);

impl Entity {
    fn valid(self) -> bool {
        self.0 != [0, 0]
    }
}

fn f(v: f32) -> u64 {
    u64::from(v.to_bits())
}

fn int(v: i32) -> u64 {
    u64::from(v as u32)
}

fn flag(v: bool) -> u64 {
    u64::from(v)
}

/// A vector: x and y in the first cell, z in the second.
fn vector(x: f32, y: f32, z: f32) -> [u64; 2] {
    [f(x) | f(y) << 32, f(z)]
}

fn player() -> Step<Entity> {
    let r = call(PLAYER_PED_ID, &[])?;
    Ok(Entity([r[0], r[1]]))
}

/// The ground's height under (x, y), once it has streamed in.
fn ground_z(x: f32, y: f32) -> Step<Option<f32>> {
    let mut z = 0f32;
    let mut normal = [0f32; 4];
    let v = vector(x, y, 1000.0);
    // The native writes through plain pointers (float*, vector*).
    let r = call(
        GET_GROUND_Z,
        &[
            v[0],
            v[1],
            &mut z as *mut f32 as u64,
            normal.as_mut_ptr() as u64,
        ],
    )?;
    Ok((r[0] & 0xff != 0).then_some(z))
}

fn set_invincible(e: Entity, on: bool) -> Step<()> {
    call(SET_ENTITY_INVINCIBLE, &[e.0[0], e.0[1], flag(on)]).map(drop)
}

fn set_collision(e: Entity, on: bool) -> Step<()> {
    call(
        SET_ENTITY_COLLISION,
        &[e.0[0], e.0[1], flag(on), flag(on), flag(on)],
    )
    .map(drop)
}

fn freeze(e: Entity, on: bool) -> Step<()> {
    call(FREEZE_ENTITY_POSITION, &[e.0[0], e.0[1], flag(on)]).map(drop)
}

fn teleport(e: Entity, x: f32, y: f32, z: f32) -> Step<()> {
    let v = vector(x, y, z);
    call(
        SET_ENTITY_COORDS_NO_OFFSET,
        &[e.0[0], e.0[1], v[0], v[1], 0, 0, 0, f(0.0)],
    )
    .map(drop)
}

/// Noon, the clock stopped, clear weather held and no wanted level, for
/// the same light and the same streets on every run.
fn fix_time_and_weather() -> Step<()> {
    call(SET_CLOCK_TIME, &[int(12), int(0), int(0), flag(false)])?;
    call(PAUSE_CLOCK, &[flag(true), flag(false)])?;
    // instant, and held until cleared
    call(
        SET_WEATHER_TYPE,
        &[
            u64::from(crate::namehash::joaat("sunny")),
            flag(true),
            flag(true),
            flag(false),
            f(0.0),
            flag(false),
            flag(false),
        ],
    )?;
    call(SET_MAX_WANTED_LEVEL, &[int(0)])?;
    tracing::info!("bench route: time 12:00 (clock paused), weather clear (held), no wanted level");
    Ok(())
}

// ---------------------------------------------------------------------------
// Spawning
// ---------------------------------------------------------------------------

/// Reads a value of the title's memory via [`crate::memcheck::read`].
///
/// # Safety
/// Same as [`crate::memcheck::read`]: `[at, at + size_of::<T>())` must belong
/// to the title (or non-Rust/unmutated memory), not Rust memory being mutated.
unsafe fn read<T: crate::memcheck::Plain>(at: u64) -> Option<T> {
    let addr = usize::try_from(at).ok()?;
    // SAFETY: forwarded from caller to `crate::memcheck::read`.
    unsafe { crate::memcheck::read(addr) }
}

/// Copies `out.len()` bytes from the title's memory via [`crate::memcheck::read_bytes`].
///
/// # Safety
/// Same as [`crate::memcheck::read_bytes`].
unsafe fn read_bytes(at: u64, out: &mut [u8]) -> bool {
    let Ok(addr) = usize::try_from(at) else {
        return false;
    };
    // SAFETY: forwarded from caller to `crate::memcheck::read_bytes`.
    unsafe { crate::memcheck::read_bytes(addr, out) }
}

/// The title's TLS slot holding its per-thread block (found on a script
/// thread; -1 before).
static TLS_SLOT: AtomicI64 = AtomicI64::new(-1);

fn tls_array() -> u64 {
    let array: u64;
    // SAFETY: reads this thread's TLS array pointer from its TEB.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly)) };
    array
}

/// The title's TLS block of this thread: the slot whose block holds, at
/// +0x1478, a script context with its vtable in the title's image (and one
/// at +0x1470).
fn title_block() -> Option<u64> {
    let array = tls_array();
    if array < 0x1_0000 {
        return None;
    }
    let slot = TLS_SLOT.load(Relaxed);
    if slot >= 0 {
        let entry = u64::try_from(slot)
            .ok()
            .and_then(|s| s.checked_mul(8))
            .and_then(|off| array.checked_add(off))?;
        // SAFETY: `entry` is in this thread's own TEB TLS array; only this
        // thread or loader init modifies its slots.
        return unsafe { read::<u64>(entry) }.filter(|b| *b != 0);
    }
    let base = BASE.load(Relaxed) as u64;
    let size = SIZE.load(Relaxed) as u64;
    let image_end = base.saturating_add(size);
    for slot in 0..64u64 {
        let Some(entry) = array.checked_add(slot * 8) else {
            break;
        };
        // SAFETY: `entry` is in this thread's own TEB TLS array.
        let Some(block) = (unsafe { read::<u64>(entry) }).filter(|b| *b != 0) else {
            continue;
        };
        // SAFETY: probing candidate title TLS blocks via fault-safe `memcheck::read`.
        let context = block
            .checked_add(0x1478)
            .and_then(|p| unsafe { read::<u64>(p) })
            .filter(|c| *c != 0);
        // SAFETY: reading candidate vtable pointer through `memcheck::read`.
        let vtable = context.and_then(|c| unsafe { read::<u64>(c) });
        // SAFETY: reading candidate companion context pointer through `memcheck::read`.
        let other = block
            .checked_add(0x1470)
            .and_then(|p| unsafe { read::<u64>(p) })
            .filter(|c| *c != 0);
        if vtable.is_some_and(|v| v >= base && v < image_end) && other.is_some() {
            TLS_SLOT.store(slot as i64, Relaxed);
            tracing::info!(slot, "bench route: the title's TLS block found");
            return Some(block);
        }
    }
    None
}

/// The calling script program: `[block + 0x1478]->vtbl[4]()`.
fn current_program() -> Step<u64> {
    let fail = || RouteError::Failed("no script program on this thread".into());
    let block = title_block().ok_or_else(fail)?;
    // SAFETY: `block` is this script thread's title TLS block.
    let context = block
        .checked_add(0x1478)
        .and_then(|p| unsafe { read::<u64>(p) })
        .filter(|c| *c != 0)
        .ok_or_else(fail)?;
    // SAFETY: reading the script context's vtable and slot 4 in title memory.
    let get = unsafe { read::<u64>(context) }
        .and_then(|vt| vt.checked_add(4 * 8))
        .and_then(|slot| unsafe { read::<u64>(slot) })
        .ok_or_else(fail)?;
    let get_addr = usize::try_from(get).map_err(|_| fail())?;
    let ctx_addr = usize::try_from(context).map_err(|_| fail())?;
    // SAFETY: the context's own method, called with it, as the title's task
    // builder does.
    unsafe { guarded(get_addr, ctx_addr, 0) }
        .map_err(|f| RouteError::Fault("the script context", f))
}

/// The calling program's token for a task type: its type ranges are 24-byte
/// entries {module, ?, first token, end} at program +0x148 (count at
/// +0x144); a module's 136-byte type records are at [module + 0x30], the
/// type's hash at +0x10 of each.
fn token_for(type_hash: u64) -> Step<u32> {
    let program = current_program()?;
    let none = || RouteError::Failed("no vehicle task type in this script program".into());
    // SAFETY: reading the title script program's type-range header.
    let table = program
        .checked_add(0x148)
        .and_then(|p| unsafe { read::<u64>(p) })
        .ok_or_else(none)?;
    // SAFETY: reading the title script program's type-range count.
    let count = program
        .checked_add(0x144)
        .and_then(|p| unsafe { read::<u32>(p) })
        .ok_or_else(none)?;
    let mut records = vec![0u8; 136 * 4096];
    for i in 0..count.min(64) {
        let Some(entry) = table.checked_add(u64::from(i) * 24) else {
            continue;
        };
        // SAFETY: reading a 24-byte type-range entry in title memory.
        let (Some(module), Some(first), Some(end)) = (
            unsafe { read::<u64>(entry) },
            entry.checked_add(16).and_then(|p| unsafe { read::<u32>(p) }),
            entry.checked_add(20).and_then(|p| unsafe { read::<u32>(p) }),
        ) else {
            continue;
        };
        // SAFETY: reading the module's type-record pointer in title memory.
        let Some(recs) = module
            .checked_add(0x30)
            .and_then(|p| unsafe { read::<u64>(p) })
        else {
            continue;
        };
        let mut at = first;
        while at < end {
            let n = (end - at).min(4096);
            let buf = &mut records[..n as usize * 136];
            let Some(src) = recs.checked_add(u64::from(at - first) * 136) else {
                break;
            };
            // SAFETY: copying module type records from title memory into our scratch buffer.
            if !unsafe { read_bytes(src, buf) } {
                break;
            }
            if let Some(k) = buf
                .chunks_exact(136)
                .position(|r| r[0x10..0x18] == type_hash.to_le_bytes())
            {
                return Ok(at + k as u32);
            }
            at += n;
        }
    }
    Err(none())
}

/// Where a strong handle points now (the title's collector moves objects):
/// [block + 0x1470] -> [+0x1610] + slot * [+0x161C], each slot `object | 1
/// << 56`.
fn resolve_strong(handle: u32) -> Option<u64> {
    let block = title_block()?;
    // SAFETY: reading this script thread's collector context and slot table in title memory.
    let context = block
        .checked_add(0x1470)
        .and_then(|p| unsafe { read::<u64>(p) })?;
    // SAFETY: reading collector slot base in title memory.
    let slots = context
        .checked_add(0x1610)
        .and_then(|p| unsafe { read::<u64>(p) })?;
    // SAFETY: reading collector slot stride in title memory.
    let stride = context
        .checked_add(0x161c)
        .and_then(|p| unsafe { read::<u32>(p) })?;
    let slot_off = u64::from((handle >> 4) & 0xff_ffff).checked_mul(u64::from(stride))?;
    let slot_addr = slots.checked_add(slot_off)?;
    // SAFETY: reading the collector slot word in title memory.
    let v = unsafe { read::<u64>(slot_addr) }?;
    Some(v & 0x00ff_ffff_ffff_ffff)
}

/// A car being made: the create task, held strongly.
struct Spawning {
    /// The strong handle, if it is still ours to release.
    holder: Option<Box<[u64; 4]>>,
    since: Instant,
    /// The strong handle was released (or the task never got one).
    released: bool,
}

impl Drop for Spawning {
    fn drop(&mut self) {
        if !self.released {
            // A task still running stays held: releasing it corrupts the
            // heap, and the helper may still refer to the holder, so keep
            // both alive (a small leak) rather than free the box.
            if let Some(holder) = self.holder.take() {
                std::mem::forget(holder);
            }
        }
    }
}

/// Starts making the car at (x, y, z) facing `heading`.
fn spawn_car(x: f32, y: f32, z: f32, heading: f32) -> Step<Spawning> {
    let token = token_for(VEHICLE_TASK)?;
    // The 96-byte block as the title's own calls fill it: model at +0x00, no
    // setup (-1) at +0x1C, position at +0x20, heading at +0x30, flags
    // 0x10100 at +0x38, -1.0f at +0x54; then the cancel token (0) and the
    // type token.
    let p = vector(x, y, z);
    let mut cells = [0u64; 14];
    cells[0] = CAR_MODEL;
    cells[3] = 0xffff_ffff << 32;
    cells[4] = p[0];
    cells[5] = p[1];
    cells[6] = f(heading);
    cells[7] = 0x10100;
    cells[10] = 0xbf80_0000_0000_0000;
    cells[13] = u64::from(token);
    let task = call(CREATE_VEHICLE, &cells)?[0];
    let task_addr = usize::try_from(task)
        // SAFETY: `task` is the title pointer returned by `CREATE_VEHICLE_ASYNC`; check before passing to `PIN`.
        .ok()
        .filter(|&addr| unsafe { crate::memcheck::readable(addr, 0x40) })
        .ok_or_else(|| RouteError::Failed("the vehicle create native gave no task".into()))?;
    let mut holder = Box::new([0u64; 4]);
    let pin = BASE
        .load(Relaxed)
        .checked_add(PIN)
        .ok_or_else(|| RouteError::Failed("PIN helper address overflow".into()))?;
    // SAFETY: the title's strong-handle helper, with a holder of ours and
    // the task the create native returned.
    if let Err(f) = unsafe { guarded(pin, holder.as_mut_ptr() as usize, task_addr) } {
        // The helper may have written a handle before it faulted; keep the
        // holder alive rather than free memory the title might still mean.
        std::mem::forget(holder);
        return Err(RouteError::Fault("holding the create task", f));
    }
    if holder[0] as u32 == 0 {
        return Err(RouteError::Failed(
            "the vehicle create task could not be held".into(),
        ));
    }
    Ok(Spawning {
        holder: Some(holder),
        since: Instant::now(),
        released: false,
    })
}

impl Spawning {
    /// The car, once made. Task layout: status byte +0x12 (5 done), +0x20
    /// error (0 when none), +0x28 the entity reference.
    fn poll(&mut self) -> Step<Option<Entity>> {
        let mut bytes = [0u8; 64];
        let done = self
            .holder
            .as_ref()
            .and_then(|holder| resolve_strong(holder[0] as u32))
            .is_some_and(|at| {
                // SAFETY: `at` is the resolved title create-task object; copied into our local array.
                (unsafe { read_bytes(at, &mut bytes) }) && bytes[0x12] == 5
            });
        if !done {
            if self.since.elapsed() > SPAWN_WAIT {
                return Err(RouteError::Failed(format!(
                    "the car was not made in {} s",
                    SPAWN_WAIT.as_secs()
                )));
            }
            return Ok(None);
        }
        let unpin = BASE
            .load(Relaxed)
            .checked_add(UNPIN)
            .ok_or_else(|| RouteError::Failed("UNPIN helper address overflow".into()))?;
        let Some(holder) = self.holder.as_mut() else {
            return Err(RouteError::Failed(
                "the vehicle create task lost its holder".into(),
            ));
        };
        // SAFETY: the title's release helper, with our holder; only once the
        // task is done (an early release corrupted the heap).
        unsafe { guarded(unpin, holder.as_mut_ptr() as usize, 0) }
            .map_err(|f| RouteError::Fault("releasing the create task", f))?;
        self.released = true;
        let err = u64::from_le_bytes(bytes[0x20..0x28].try_into().expect("8-byte slice"));
        if err != 0 {
            return Err(RouteError::Failed("the title refused the car".into()));
        }
        let car = Entity([
            u64::from_le_bytes(bytes[0x28..0x30].try_into().expect("8-byte slice")),
            u64::from_le_bytes(bytes[0x30..0x38].try_into().expect("8-byte slice")),
        ]);
        if !car.valid() {
            return Err(RouteError::Failed("the vehicle create gave none".into()));
        }
        Ok(Some(car))
    }
}

// ---------------------------------------------------------------------------
// The route
// ---------------------------------------------------------------------------

enum Phase {
    /// Until the player is in the world.
    WaitPlayer,
    /// The settling time after it.
    Settle(Instant),
    /// The route's first steps.
    Setup,
    /// The player held at the corner until the ground loads.
    Ground(Instant),
    /// The car being made at the corner.
    Spawn(Spawning),
    Fly(Flight),
    Stopped,
}

struct Flight {
    mover: Entity,
    start: Instant,
    /// The last frame's time, for time-based ground smoothing.
    last: Instant,
    /// The smoothed ground height (none until first found).
    ground: Option<f32>,
    laps: u32,
    /// Route update gaps >3 s in this lap, with the same monotonic clock as presents.
    gaps: Vec<RouteGap>,
    score: Score,
}

/// Laps left out of the result: they fill the shader and texture caches.
const WARM_UP: u32 = 1;
/// Laps the result is made of.
const COUNTED: u32 = 2;
/// A route update gap worth reporting, in seconds. By itself it does not say
/// whether the title hung or was paused; the presents do ([`interrupted`]).
const REPORT_ROUTE_GAP: f32 = 3.0;

/// A route update gap, tied to the monotonic present clock.
#[derive(Clone, Copy)]
struct RouteGap {
    start: Instant,
    end: Instant,
}
impl RouteGap {
    fn seconds(self) -> f32 {
        self.end.duration_since(self.start).as_secs_f32()
    }
}

/// A gap not accounted for by sufficiently long presents overlapping it.
/// This remains a conservative heuristic, not a proof of why updates stopped.
/// A hitch elsewhere in the lap must never excuse frames presented during this gap.
fn interrupted(gap: RouteGap, lap: &larp_gpu::laps::Lap) -> bool {
    let still = gap.seconds();
    still > REPORT_ROUTE_GAP && lap.longest_overlap_s(gap.start, gap.end) * 3.0 < still
}

/// What the laps come to.
#[derive(Default)]
struct Score {
    kept: Vec<larp_gpu::laps::Lap>,
    last_lap: u32,
    missing_lap: bool,
    missing_frames: bool,
    interrupted: bool,
    longest_gap: f32,
    reported: bool,
}

impl Score {
    /// Lap boundary and the presentation intervals since the last boundary.
    /// A frame that hangs counts; a lap the title was paused in does not.
    fn lap(&mut self, n: u32, gaps: &[RouteGap], lap: larp_gpu::laps::Lap, save: &str) -> Vec<String> {
        let still = gaps.iter().map(|g| g.seconds()).fold(0.0, f32::max);
        let figures = larp_gpu::laps::figures(std::slice::from_ref(&lap));
        let gap = if still > REPORT_ROUTE_GAP {
            format!(" route_update_gap_s={still:.1}")
        } else {
            String::new()
        };
        let warm_up = if n <= WARM_UP { " (warm-up, does not count)" } else { "" };
        let n_before = std::mem::replace(&mut self.last_lap, n);
        let skipped = n > n_before.saturating_add(1);
        let sample = figures.as_deref().unwrap_or("no frames");
        let mut lines = vec![if skipped {
            format!("bench route: downtown: crossed lap boundaries {n_before} to {n}: {sample} save={save}{gap} (not a single lap)")
        } else {
            format!("bench route: downtown: lap {n}: {sample} save={save}{gap}{warm_up}")
        }];
        if self.reported {
            return lines;
        }

        let end = WARM_UP + COUNTED;
        self.missing_lap |= skipped;
        if n > WARM_UP && n <= end {
            self.missing_frames |= figures.is_none();
            self.interrupted |= gaps.iter().copied().any(|g| interrupted(g, &lap));
            self.longest_gap = self.longest_gap.max(still);
            self.kept.push(lap);
        }
        if n >= end {
            self.reported = true;
            let kept = std::mem::take(&mut self.kept);
            let reason = if self.missing_lap || kept.len() != COUNTED as usize {
                Some("a lap boundary was skipped")
            } else if self.missing_frames {
                Some("a scored lap had no presented frames")
            } else if self.interrupted {
                Some("a scored route gap lacks matching long presents (pause/menu or unobserved timing)")
            } else {
                None
            };
            if let Some(reason) = reason {
                lines.push(format!("bench route: downtown: no result: {reason}. Start the game again"));
            } else if let Some(all) = larp_gpu::laps::figures(&kept) {
                let first = WARM_UP + 1;
                let note = if self.longest_gap > REPORT_ROUTE_GAP {
                    format!(" route_update_gap_s={:.1}", self.longest_gap)
                } else {
                    String::new()
                };
                lines.push(format!("bench route: downtown: result of laps {first} to {end}: {all} save={save}{note}"));
            }
        }
        lines
    }
}

struct Driver {
    phase: Phase,
    /// The elected script thread, and the frame it was last seen.
    chosen: Option<(i64, i64)>,
    election: Option<(i64, Vec<(i64, i64, i64)>)>,
    /// The flight has started.
    started: bool,
    /// The elected thread ended after setup began.
    thread_lost: bool,
}

impl Driver {
    fn new() -> Driver {
        Driver {
            phase: Phase::WaitPlayer,
            chosen: None,
            election: None,
            started: false,
            thread_lost: false,
        }
    }

    /// Whether `thread` is the one to step in, at `frame`: the thread
    /// calling on the most of 60 frames; another is elected if it stops
    /// before setup, and the route stops if it stops after.
    fn elected(&mut self, frame: i64, thread: i64, setup_began: bool) -> bool {
        if let Some((id, seen)) = self.chosen {
            if thread == id {
                self.chosen = Some((id, frame));
                return true;
            }
            if frame - seen < LOST_FRAMES {
                return false;
            }
            if self.started || setup_began {
                self.thread_lost = true;
                return false;
            }
            tracing::info!(
                thread = id,
                "bench route: the script thread stopped; electing another"
            );
            self.chosen = None;
        }
        let (start, seen) = self.election.get_or_insert_with(|| (frame, Vec::new()));
        match seen.iter_mut().find(|s| s.0 == thread) {
            Some(s) if s.2 != frame => {
                s.1 += 1;
                s.2 = frame;
            }
            Some(_) => {}
            None => seen.push((thread, 1, frame)),
        }
        if frame - *start < ELECT_FRAMES {
            return false;
        }
        let best = seen
            .iter()
            .max_by(|x, y| x.1.cmp(&y.1).then(y.0.cmp(&x.0)))
            .map(|s| (s.0, s.1));
        let span = frame - *start;
        let threads = seen.len();
        self.election = None;
        let Some((id, frames)) = best else {
            return false;
        };
        self.chosen = Some((id, frame));
        tracing::info!(
            thread = id,
            frames,
            of = span,
            threads,
            "bench route: runs in this script thread"
        );
        id == thread
    }

    fn step(&mut self) -> Step<()> {
        let phase = std::mem::replace(&mut self.phase, Phase::Stopped);
        self.phase = match phase {
            Phase::WaitPlayer => {
                if player()?.valid() {
                    tracing::info!(
                        "bench route: downtown: the player is in the world; setup starts in {} s",
                        SETTLE.as_secs()
                    );
                    Phase::Settle(Instant::now())
                } else {
                    Phase::WaitPlayer
                }
            }
            Phase::Settle(since) if since.elapsed() < SETTLE => Phase::Settle(since),
            Phase::Settle(_) => {
                SETUP_BEGAN.store(true, Relaxed);
                Phase::Setup
            }
            Phase::Setup => {
                fix_time_and_weather()?;
                let me = player()?;
                set_invincible(me, true)?;
                let (x, y) = CORNER;
                // Held at the corner while the area streams in; the
                // collision is asked for each frame until the ground is found.
                freeze(me, true)?;
                teleport(me, x, y, HOLD_Z)?;
                tracing::info!(
                    "bench route: downtown: waiting for the ground at ({x:.0}, {y:.0}) to load"
                );
                Phase::Ground(Instant::now())
            }
            Phase::Ground(since) => {
                let (x, y) = CORNER;
                let v = vector(x, y, HOLD_Z - 200.0);
                call(REQUEST_COLLISION_AT_COORD, &[v[0], v[1]])?;
                match ground_z(x, y)? {
                    Some(z) => {
                        tracing::info!(
                            "bench route: downtown: the ground loaded in {:.0} s; the car is being made",
                            since.elapsed().as_secs_f32()
                        );
                        // The player beside the corner, the car on it.
                        let me = player()?;
                        teleport(me, x + 3.0, y, z + 1.0)?;
                        freeze(me, false)?;
                        Phase::Spawn(spawn_car(x, y, z + 0.5, 0.0)?)
                    }
                    None if since.elapsed() > GROUND_WAIT => {
                        return Err(RouteError::Failed(format!(
                            "the ground at the corner did not load in {} s",
                            GROUND_WAIT.as_secs()
                        )));
                    }
                    None => Phase::Ground(since),
                }
            }
            Phase::Spawn(mut spawning) => match spawning.poll()? {
                None => Phase::Spawn(spawning),
                Some(car) => {
                    let me = player()?;
                    call(
                        SET_PED_INTO_VEHICLE,
                        &[me.0[0], me.0[1], car.0[0], car.0[1], int(-1)],
                    )?;
                    let flight = start_flight(car)?;
                    self.started = true;
                    Phase::Fly(flight)
                }
            },
            Phase::Fly(mut flight) => {
                flight.step()?;
                Phase::Fly(flight)
            }
            Phase::Stopped => Phase::Stopped,
        };
        Ok(())
    }
}

/// The flight's start: registers `mover` for abort cleanup before making it
/// invincible, disabling collision, and freezing it in place; then moved
/// each frame.
fn start_flight(mover: Entity) -> Step<Flight> {
    start_flight_with(mover, set_invincible, set_collision, freeze)
}

fn start_flight_with(
    mover: Entity,
    mut set_invincible_fn: impl FnMut(Entity, bool) -> Step<()>,
    mut set_collision_fn: impl FnMut(Entity, bool) -> Step<()>,
    mut freeze_fn: impl FnMut(Entity, bool) -> Step<()>,
) -> Step<Flight> {
    // Register before changing any entity flags so abort cleanup still targets
    // the vehicle if a later setup call faults.
    store_mover(mover);
    set_invincible_fn(mover, true)?;
    set_collision_fn(mover, false)?;
    freeze_fn(mover, true)?;
    let (x, y) = CORNER;
    tracing::info!(
        "bench route: downtown: start (corner {x:.0} {y:.0}, {SIDE:.0} m square, {UP:.0} m up, {SPEED:.0} m/s, a lap about {:.0} s, save {})",
        4.0 * SIDE / SPEED,
        SAVE.get().map_or("", String::as_str)
    );
    larp_gpu::laps::start();
    let now = Instant::now();
    Ok(Flight {
        mover,
        start: now,
        last: now,
        ground: None,
        laps: 0,
        gaps: Vec::new(),
        score: Score::default(),
    })
}

impl Flight {
    /// One frame of the flight.
    fn step(&mut self) -> Step<()> {
        let now = Instant::now();
        let t = self.start.elapsed().as_secs_f32();
        let dt = now.duration_since(self.last).as_secs_f32();
        if dt > REPORT_ROUTE_GAP {
            self.gaps.push(RouteGap { start: self.last, end: now });
        }
        self.last = now;
        let ((x, y), heading, laps) = flight_at(t);
        // Follow the ground, smoothed over time; the last height where it
        // has not streamed in yet.
        if let Some(g) = ground_z(x, y)? {
            let alpha = 1.0 - (-dt / GROUND_SMOOTH).exp();
            self.ground = Some(self.ground.map_or(g, |h| h + (g - h) * alpha));
        }
        let z = height(self.ground);
        let p = vector(x, y, z);
        let e = self.mover;
        call(
            SET_ENTITY_COORDS_NO_OFFSET,
            &[e.0[0], e.0[1], p[0], p[1], 0, 0, 0, f(0.0)],
        )?;
        call(SET_ENTITY_HEADING, &[e.0[0], e.0[1], f(heading)])?;
        call(SET_CAM_RELATIVE, &[f(sweep(t)), f(-0.15)])?;
        if laps != self.laps {
            self.laps = laps;
            let gaps = std::mem::take(&mut self.gaps);
            let save = SAVE.get().map_or("", String::as_str);
            for line in self.score.lap(laps, &gaps, larp_gpu::laps::take(), save) {
                tracing::info!("{line}");
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The tick
// ---------------------------------------------------------------------------

fn int_result(n: Native) -> Step<i64> {
    Ok(i64::from(call(n, &[])?[0] as u32 as i32))
}

fn non_elected_skip(chosen_id: i64, chosen_seen: i64, frame: i64, thread: i64) -> bool {
    chosen_id > 0 && thread != chosen_id && frame.saturating_sub(chosen_seen) < LOST_FRAMES
}

fn sync_chosen(chosen: Option<(i64, i64)>) {
    match chosen {
        Some((id, seen)) if id > 0 => {
            CHOSEN_SEEN.store(seen, Relaxed);
            // Release: pairs with the Acquire load in `tick` so any non-elected
            // thread observing `id` sees `CHOSEN_SEEN` from at least `seen`.
            CHOSEN_THREAD.store(id, Release);
        }
        _ => {
            CHOSEN_THREAD.store(0, Release);
        }
    }
}

fn store_mover(car: Entity) {
    MOVER_CELLS[0].store(car.0[0], Relaxed);
    MOVER_CELLS[1].store(car.0[1], Relaxed);
    // Release: pairs with the Acquire load in `mover`, publishing both cells.
    MOVER_READY.store(true, Release);
}

fn mover() -> Option<Entity> {
    if !MOVER_READY.load(Acquire) {
        return None;
    }
    let e = Entity([MOVER_CELLS[0].load(Relaxed), MOVER_CELLS[1].load(Relaxed)]);
    e.valid().then_some(e)
}

/// Once per game frame, in the elected script thread: one step of the
/// route. Runs on every PLAYER_PED_ID call (one frame query when idle in the
/// frame, two guarded queries on non-elected threads before skipping), so
/// compare route runs with route runs, not with free roam.
fn tick() {
    let frame = match int_result(GET_FRAME_COUNT) {
        Ok(f) => f,
        Err(e) => return stop(&e),
    };
    if frame == LAST_FRAME.load(Relaxed) {
        return;
    }
    let thread = match int_result(GET_ID_OF_THIS_THREAD) {
        Ok(t) if t > 0 => t,
        Ok(_) => return,
        Err(e) => return stop(&e),
    };
    // Acquire: pairs with the Release store in `sync_chosen`.
    let chosen_id = CHOSEN_THREAD.load(Acquire);
    if non_elected_skip(chosen_id, CHOSEN_SEEN.load(Relaxed), frame, thread) {
        return;
    }
    // Move `Driver` out under the lock so no mutex is held across any call
    // into the title (`TICKING` guarantees single-entry execution).
    let mut driver = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(driver) = state.take() else {
            return;
        };
        driver
    };
    let elected = driver.elected(frame, thread, SETUP_BEGAN.load(Relaxed));
    sync_chosen(driver.chosen);
    if driver.thread_lost {
        sync_chosen(None);
        stop(&RouteError::Failed(
            "the script thread ended after setup began".into(),
        ));
        return;
    }
    if !elected {
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
        return;
    }
    LAST_FRAME.store(frame, Relaxed);
    if let Err(e) = driver.step() {
        sync_chosen(None);
        stop(&e);
        return;
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
}

/// Ends the route after `e`, once.
fn stop(e: &RouteError) {
    if !DONE.swap(true, Relaxed) {
        larp_gpu::laps::stop();
        // Best effort: put the player and vehicle back under the title's
        // control and resume the clock once setup began.
        if SETUP_BEGAN.load(Relaxed) {
            release_player();
            tracing::warn!(
                "bench route: stopped: {e} (clock resumed, player/vehicle unfrozen and vulnerability restored; weather hold and max wanted level 0 remain for this session, which runs on a copy of your save)"
            );
        } else {
            tracing::warn!("bench route: stopped: {e}");
        }
    }
}

fn release_entity_with(
    e: Entity,
    mut set_invincible_fn: impl FnMut(Entity, bool) -> Step<()>,
    mut set_collision_fn: impl FnMut(Entity, bool) -> Step<()>,
    mut freeze_fn: impl FnMut(Entity, bool) -> Step<()>,
) {
    let _ = set_invincible_fn(e, false);
    let _ = set_collision_fn(e, true);
    let _ = freeze_fn(e, false);
}

fn release_entity(e: Entity) {
    release_entity_with(e, set_invincible, set_collision, freeze);
}

fn release_mover_with(
    set_invincible_fn: impl FnMut(Entity, bool) -> Step<()>,
    set_collision_fn: impl FnMut(Entity, bool) -> Step<()>,
    freeze_fn: impl FnMut(Entity, bool) -> Step<()>,
) {
    if let Some(car) = mover() {
        release_entity_with(car, set_invincible_fn, set_collision_fn, freeze_fn);
    }
}

/// Restores what checked natives cover after an abort once setup began:
/// restarts the clock and undoes invincibility, collision, and freeze for the
/// player (and the route's mover vehicle if spawned). Weather hold and the
/// zero wanted-level cap stay for the session as no checked native clears them.
fn release_player() {
    let _ = call(PAUSE_CLOCK, &[flag(false), flag(false)]);
    if let Ok(me) = player()
        && me.valid()
    {
        release_entity(me);
    }
    release_mover_with(set_invincible, set_collision, freeze);
}

/// Before PLAYER_PED_ID's handler: one step of the route, unless the route
/// ended, a step is already under way (the step's own PLAYER_PED_ID calls
/// come here too) or the call is a query.
unsafe extern "C" fn on_player_ped_id(regs: *mut Regs) {
    // SAFETY: the thunk passes the saved registers; rcx is the title's
    // native context.
    let ctx = unsafe { (*regs).rcx } as *const NativeContext;
    // SAFETY: the title's native context, mapped for the call when non-low.
    let query = (ctx as usize) < 0x1_0000 || unsafe { (*ctx).argc } < 0;
    if query
        || DONE.load(Relaxed)
        || TICKING
            .compare_exchange(false, true, Acquire, Relaxed)
            .is_err()
    {
        return;
    }
    let _ticking = Ticking;
    if std::panic::catch_unwind(tick).is_err() {
        sync_chosen(None);
        stop(&RouteError::Failed("a step panicked".into()));
    }
}

/// Hooks PLAYER_PED_ID's handler, for a run on the copy of a save named
/// `save`. On another game build, or with a handler not as expected, nothing
/// is placed; the caller then does not start the title, which would go on in
/// the copy.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes, and no title thread
/// runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize, save: String) -> Result<(), String> {
    if !knows_build(blake3_hex) {
        return Err("bench route: the route knows game build 1.0.2.1 only".into());
    }
    for n in ALL {
        if n.rva.checked_add(0x100).is_none_or(|end| end > size) {
            return Err(format!("bench route: {} is outside the image", n.name));
        }
        // SAFETY: inside the mapped image (checked above); handler_id checks
        // the cold block it follows is inside the image too.
        if unsafe { handler_id(base, size, base + n.rva) } != Some(n.id) {
            return Err(format!("bench route: {} is not where 1.0.2.1 has it (another hook or script loader?)", n.name));
        }
    }
    let _ = SAVE.set(save);
    BASE.store(base, Relaxed);
    SIZE.store(size, Relaxed);
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Driver::new());
    // SAFETY: the handler's head, compared by hook_entry (whole
    // instructions, position independent); no title thread runs yet.
    unsafe { callhook::hook_entry(base + PLAYER_PED_ID.rva, &PLAYER_PED_ID_PROLOGUE, on_player_ped_id) }.map_err(|e| {
        DONE.store(true, Relaxed);
        format!("bench route: PLAYER_PED_ID not hooked: {e}")
    })?;
    tracing::info!(
        natives = ALL.len(),
        "bench route: downtown: natives checked; the route runs from the script tick (PLAYER_PED_ID), on a copy of the save"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn only_downtown_is_a_route() {
        assert!(!asked_in(None));
        for off in ["", " ", "0", "0 ", "off", "FALSE", "no"] {
            assert!(!asked_in(Some(OsStr::new(off))), "{off:?} should stay off");
        }
        for on in ["downtown", "Downtown", " DOWNTOWN "] {
            assert!(asked_in(Some(OsStr::new(on))), "{on:?} should enable downtown");
        }
        for unknown in ["drive", "1", "on", "downtown2"] {
            assert!(!asked_in(Some(OsStr::new(unknown))), "{unknown:?} should be ignored");
        }
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_route_value_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0x64, 0xD800]);
        assert!(!asked_in(Some(&bad)));
    }

    #[test]
    fn the_flight_goes_round_the_square() {
        let ((x, y), h, laps) = flight_at(0.0);
        assert_eq!((x, y, laps), (CORNER.0, CORNER.1, 0));
        assert!((h - -90.0).abs() < 1e-3, "east is -90 degrees, got {h}");
        let ((x, y), _, _) = flight_at(SIDE / SPEED * 1.5);
        assert!((x - (CORNER.0 + SIDE)).abs() < 0.5 && (y - (CORNER.1 + SIDE / 2.0)).abs() < 0.5);
        let ((x, y), _, laps) = flight_at(4.0 * SIDE / SPEED + 1.0);
        assert_eq!(laps, 1);
        assert!((x - (CORNER.0 + SPEED)).abs() < 0.5 && (y - CORNER.1).abs() < 0.5);
    }

    #[test]
    fn the_camera_sweeps_sixty_degrees_each_way() {
        assert!(sweep(0.0).abs() < 1e-6);
        assert!((sweep(1.5) - 60f32.to_radians()).abs() < 1e-4);
        assert!((sweep(4.5) + 60f32.to_radians()).abs() < 1e-4);
    }

    #[test]
    fn the_flight_keeps_its_height_over_low_ground() {
        assert_eq!(height(None), REFERENCE_GROUND + UP);
        assert_eq!(height(Some(-20.0)), REFERENCE_GROUND + UP);
        assert_eq!(height(Some(100.0)), 100.0 + UP);
    }

    fn a_lap() -> larp_gpu::laps::Lap {
        larp_gpu::laps::Lap::of(&[16_000, 17_000])
    }

    fn test_gap(seconds: f32) -> RouteGap {
        let start = Instant::now();
        RouteGap { start, end: start + Duration::from_secs_f32(seconds) }
    }

    #[test]
    fn the_result_is_laps_two_and_three() {
        let mut score = Score::default();
        let first = score.lap(1, &[], a_lap(), "abc");
        assert_eq!(first.len(), 1);
        assert!(first[0].starts_with("bench route: downtown: lap 1: frames=2 ") && first[0].ends_with("save=abc (warm-up, does not count)"));
        assert_eq!(score.lap(2, &[], a_lap(), "abc").len(), 1);
        let last = score.lap(3, &[], a_lap(), "abc");
        assert!(last[1].starts_with("bench route: downtown: result of laps 2 to 3: frames=4 "), "{last:?}");
        assert!(last[1].ends_with(" save=abc"));
        assert_eq!(score.lap(4, &[], a_lap(), "abc").len(), 1);
    }

    #[test]
    fn a_measured_long_frame_is_scored_and_a_gap_is_reported() {
        let mut score = Score::default();
        score.lap(1, &[test_gap(60.0)], a_lap(), "");
        let gap = test_gap(3.5);
        let lagged = larp_gpu::laps::Lap::of_timed(&[(gap.start, 16_000), (gap.end, 3_500_000)]);
        let lines = score.lap(2, &[gap], lagged, "");
        assert!(lines[0].contains("route_update_gap_s=3.5"), "{lines:?}");
        let last = score.lap(3, &[], a_lap(), "");
        assert!(last[1].contains("result of laps 2 to 3"), "{last:?}");
        assert!(last[1].contains("longest_ms=3500.0"), "{last:?}");
        assert!(last[1].contains("over_50ms=1"), "{last:?}");
        assert!(last[1].contains("route_update_gap_s=3.5"), "{last:?}");
    }

    #[test]
    fn five_fps_still_produces_a_score() {
        let mut score = Score::default();
        score.lap(1, &[], a_lap(), "");
        let slow = || larp_gpu::laps::Lap::of(&[200_000; 10]);
        score.lap(2, &[], slow(), "");
        let last = score.lap(3, &[], slow(), "");
        assert!(last[1].contains("result of laps 2 to 3"), "{last:?}");
        assert!(last[1].contains("fps=5.00 low1_fps=5.00"), "{last:?}");
    }

    #[test]
    fn a_pause_the_title_presented_through_gives_no_result() {
        // The menu's frames are short: the lap's own line shows the gap.
        for paused in [2, 3] {
            let mut score = Score::default();
            score.lap(1, &[], a_lap(), "");
            let mut last = Vec::new();
            for n in [2, 3] {
                let gaps = if n == paused { vec![test_gap(60.0)] } else { vec![] };
                last = score.lap(n, &gaps, a_lap(), "");
                assert_eq!(last[0].contains("route_update_gap_s=60.0"), n == paused, "{last:?}");
            }
            assert!(last[1].contains("no result: a scored route gap lacks matching long presents"), "{last:?}");
        }
        // A comparable long hitch outside the actual pause cannot hide it.
        let hitch = test_gap(3.5);
        let later = RouteGap { start: hitch.end + Duration::from_secs(10), end: hitch.end + Duration::from_secs_f32(13.5) };
        let lap = larp_gpu::laps::Lap::of_timed(&[(hitch.end, 3_500_000), (later.end, 16_000)]);
        assert!(!interrupted(hitch, &lap));
        assert!(interrupted(later, &lap));
        let mut score = Score::default();
        score.lap(1, &[], a_lap(), "");
        score.lap(2, &[hitch, later], lap, "");
        assert!(score.lap(3, &[], a_lap(), "")[1].contains("no result"));
        // A hang spread over two measured frames still qualifies.
        let gap = test_gap(3.5);
        let first = gap.start + Duration::from_millis(1700);
        let lap = larp_gpu::laps::Lap::of_timed(&[(first, 1_700_000), (gap.end, 1_800_000)]);
        assert!(!interrupted(gap, &lap));
        assert!(!interrupted(test_gap(REPORT_ROUTE_GAP), &a_lap()));
        // A boundary for which the long present has not yet been recorded is unverified.
        assert!(interrupted(gap, &larp_gpu::laps::Lap::of(&[3_500_000])));

        // A paused warm-up lap is not in the result.
        let mut score = Score::default();
        score.lap(1, &[test_gap(60.0)], a_lap(), "");
        score.lap(2, &[], a_lap(), "");
        let last = score.lap(3, &[], a_lap(), "");
        assert!(last[1].contains("result of laps 2 to 3"), "{last:?}");
        assert!(!last[1].contains("route_update_gap_s"), "{last:?}");
    }

    #[test]
    fn skipped_scoring_boundaries_report_incomplete_once() {
        for (before, after) in [(1, 3), (2, 4), (0, 2)] {
            let mut score = Score::default();
            for n in 1..=before {
                score.lap(n, &[], a_lap(), "");
            }
            let jumped = score.lap(after, &[test_gap(400.0)], a_lap(), "");
            assert!(jumped[0].contains("not a single lap"), "{jumped:?}");
            let final_lines = if after < WARM_UP + COUNTED {
                score.lap(after + 1, &[], a_lap(), "")
            } else {
                jumped
            };
            assert!(final_lines[1].contains("no result: a lap boundary was skipped"), "{final_lines:?}");
            assert_eq!(score.lap(5, &[], a_lap(), "").len(), 1);
        }
    }

    #[test]
    fn a_scored_lap_with_no_presents_is_incomplete() {
        let mut score = Score::default();
        score.lap(1, &[], a_lap(), "");
        score.lap(2, &[], larp_gpu::laps::Lap::default(), "");
        let last = score.lap(3, &[], a_lap(), "");
        assert!(last[1].contains("no result: a scored lap had no presented frames"), "{last:?}");
    }

    #[test]
    fn another_build_gets_no_route() {
        assert!(knows_build(RETAIL_BUILD) && !knows_build("00"));
        // SAFETY: refused before the image is read.
        assert!(unsafe { install("00", 0, 0, String::new()) }.is_err());
    }

    #[test]
    fn vectors_take_two_cells() {
        let v = vector(1.0, 2.0, 3.0);
        assert_eq!(v[0] as u32, 1.0f32.to_bits());
        assert_eq!((v[0] >> 32) as u32, 2.0f32.to_bits());
        assert_eq!(v[1], u64::from(3.0f32.to_bits()));
        assert_eq!(int(-1), 0xffff_ffff);
        assert_eq!(crate::namehash::joaat("sunny"), crate::namehash::joaat("SUNNY"));
    }

    #[test]
    fn a_handler_reads_the_id_in_its_cold_block() {
        let mut code = vec![0u8; 0x60];
        code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
        code[4..6].copy_from_slice(&[0x0f, 0x88]);
        // js rel32 from after the six-byte instruction to 0x40.
        code[6..10].copy_from_slice(&(0x40i32 - 10).to_le_bytes());
        code[0x40..0x42].copy_from_slice(&[0x48, 0xb8]);
        let id = 0x1122_3344_5566_7788u64;
        code[0x42..0x4a].copy_from_slice(&id.to_le_bytes());
        let base = code.as_ptr() as usize;
        // SAFETY: the test's own buffer is mapped and long enough.
        assert_eq!(unsafe { handler_id(base, code.len(), base) }, Some(id));
    }

    #[test]
    fn a_short_jump_and_another_register_encode_the_same_id() {
        for (jump, opcode) in [
            (vec![0x78, (0x40i8 - 6) as u8], [0x48u8, 0xb8]),
            (vec![0x0f, 0x88, 0x36, 0x00, 0x00, 0x00], [0x49, 0xba]),
        ] {
            let mut code = vec![0u8; 0x60];
            code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
            code[4..4 + jump.len()].copy_from_slice(&jump);
            code[0x40..0x42].copy_from_slice(&opcode);
            let id = 0x8877_6655_4433_2211u64;
            code[0x42..0x4a].copy_from_slice(&id.to_le_bytes());
            let base = code.as_ptr() as usize;
            // SAFETY: the test's own buffer is mapped and long enough.
            assert_eq!(unsafe { handler_id(base, code.len(), base) }, Some(id));
        }
    }

    #[test]
    fn a_cold_block_outside_the_image_is_refused() {
        let mut code = vec![0u8; 0x60];
        code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
        code[4..6].copy_from_slice(&[0x0f, 0x88]);
        // js rel32 to 0x1000, well outside this 0x60-byte image.
        code[6..10].copy_from_slice(&(0x1000i32 - 10).to_le_bytes());
        let base = code.as_ptr() as usize;
        // SAFETY: the test's own buffer is mapped and long enough.
        assert_eq!(unsafe { handler_id(base, code.len(), base) }, None);
    }

    #[test]
    fn a_handler_without_the_usual_head_is_refused() {
        let code = vec![0u8; 0x60];
        let base = code.as_ptr() as usize;
        // SAFETY: the test's own buffer is mapped and long enough.
        assert_eq!(unsafe { handler_id(base, code.len(), base) }, None);
    }

    #[test]
    fn election_needs_sixty_frames_and_replaces_a_lost_thread_before_setup() {
        let mut driver = Driver::new();
        for frame in 0..60 {
            assert!(!driver.elected(frame, 7, false));
        }
        assert!(driver.elected(60, 7, false));
        assert!(driver.elected(61, 7, false));
        assert!(!driver.elected(62, 8, false));
        assert!(!driver.elected(151, 8, false));
        for frame in 152..=210 {
            assert!(!driver.elected(frame, 8, false));
        }
        assert!(driver.elected(211, 8, false));
        assert!(!driver.thread_lost);
    }

    #[test]
    fn losing_the_thread_after_setup_is_reported() {
        let mut driver = Driver::new();
        for frame in 0..60 {
            assert!(!driver.elected(frame, 7, false));
        }
        assert!(driver.elected(60, 7, false));
        assert!(!driver.elected(151, 8, true));
        assert!(driver.thread_lost);
    }

    #[test]
    fn non_elected_threads_skip_locking_until_timeout() {
        // No thread chosen yet: must not skip.
        assert!(!non_elected_skip(0, 60, 61, 8));
        // Elected thread itself: must not skip.
        assert!(!non_elected_skip(7, 60, 61, 7));
        // Another thread while chosen is current: skips locking.
        assert!(non_elected_skip(7, 60, 61, 8));
        assert!(non_elected_skip(7, 60, 60 + LOST_FRAMES - 1, 8));
        // Another thread once LOST_FRAMES elapsed: must lock to detect thread loss.
        assert!(!non_elected_skip(7, 60, 60 + LOST_FRAMES, 8));
    }

    #[test]
    fn a_fault_in_a_guarded_call_is_caught() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        unsafe extern "system" fn fault(addr: usize, _: usize) -> u64 {
            let val: u64;
            // SAFETY: `addr` points to a committed `PAGE_NOACCESS` page owned by this
            // test; reading it deliberately triggers an access violation for the guard.
            unsafe {
                std::arch::asm!(
                    "mov {}, [{}]",
                    out(reg) val,
                    in(reg) addr,
                    options(nostack, readonly),
                );
            }
            val
        }
        // SAFETY: fresh single-page `PAGE_NOACCESS` allocation owned by this test.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_NOACCESS) };
        assert!(!page.is_null(), "VirtualAlloc(PAGE_NOACCESS) failed");
        // SAFETY: `fault` deliberately faults on `page`; the guard catches it.
        let caught = unsafe { guarded(fault as *const () as usize, page as usize, 0) };
        // SAFETY: `page` was allocated above and is no longer referenced.
        unsafe { VirtualFree(page, 0, MEM_RELEASE) };
        assert!(
            matches!(caught, Err(Fault(0xC000_0005))),
            "expected access violation 0xC0000005, got {caught:?}"
        );
    }

    struct MoverReset;

    impl Drop for MoverReset {
        fn drop(&mut self) {
            MOVER_READY.store(false, Release);
            MOVER_CELLS[0].store(0, Relaxed);
            MOVER_CELLS[1].store(0, Relaxed);
        }
    }

    fn reset_mover_for_test() -> MoverReset {
        MOVER_READY.store(false, Release);
        MOVER_CELLS[0].store(0, Relaxed);
        MOVER_CELLS[1].store(0, Relaxed);
        MoverReset
    }

    fn record_release_calls(invincible_result: Step<()>) -> Vec<(&'static str, Entity, bool)> {
        let calls = std::cell::RefCell::new(Vec::new());
        let mut invincible_result = Some(invincible_result);
        release_mover_with(
            |e, on| {
                calls.borrow_mut().push(("invincible", e, on));
                invincible_result.take().unwrap_or(Ok(()))
            },
            |e, on| {
                calls.borrow_mut().push(("collision", e, on));
                Ok(())
            },
            |e, on| {
                calls.borrow_mut().push(("freeze", e, on));
                Ok(())
            },
        );
        calls.into_inner()
    }

    #[test]
    fn partial_start_flight_fault_still_registers_mover_for_release() {
        let _lock = MOVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = reset_mover_for_test();

        let car = Entity([0x1111_2222_3333_4444, 0x5555_6666_7777_8888]);
        let start_calls = std::cell::RefCell::new(Vec::new());
        let res = start_flight_with(
            car,
            |e, on| {
                assert_eq!(
                    mover(),
                    Some(car),
                    "mover must be registered before first entity flag change"
                );
                start_calls.borrow_mut().push(("invincible", e, on));
                Ok(())
            },
            |e, on| {
                start_calls.borrow_mut().push(("collision", e, on));
                Ok(())
            },
            |e, on| {
                start_calls.borrow_mut().push(("freeze", e, on));
                Err(RouteError::Fault("FREEZE_ENTITY_POSITION", Fault(0xC000_0005)))
            },
        );
        assert!(
            matches!(
                res,
                Err(RouteError::Fault("FREEZE_ENTITY_POSITION", Fault(0xC000_0005)))
            ),
            "expected freeze fault, got {}",
            res.err().map(|e| e.to_string()).unwrap_or_default()
        );
        assert_eq!(
            *start_calls.borrow(),
            vec![
                ("invincible", car, true),
                ("collision", car, false),
                ("freeze", car, true),
            ]
        );
        assert_eq!(mover(), Some(car));

        assert_eq!(
            record_release_calls(Ok(())),
            vec![
                ("invincible", car, false),
                ("collision", car, true),
                ("freeze", car, false),
            ]
        );
    }

    #[test]
    fn start_flight_and_release_mover_cover_noop_and_cleanup_faults() {
        let _lock = MOVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = reset_mover_for_test();

        assert_eq!(mover(), None);
        assert!(record_release_calls(Ok(())).is_empty());

        let car = Entity([0x9999_AAAA_BBBB_CCCC, 0x0000_0000_0000_0042]);
        let flight = start_flight_with(
            car,
            |_, _| Ok(()),
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
        .expect("all start_flight_with calls succeeded");
        assert_eq!(flight.mover, car);
        assert_eq!(mover(), Some(car));

        // Cleanup continues restoring remaining flags even if an earlier call faults.
        assert_eq!(
            record_release_calls(Err(RouteError::Fault(
                "SET_ENTITY_INVINCIBLE",
                Fault(0xC000_0005),
            ))),
            vec![
                ("invincible", car, false),
                ("collision", car, true),
                ("freeze", car, false),
            ]
        );
    }
}
