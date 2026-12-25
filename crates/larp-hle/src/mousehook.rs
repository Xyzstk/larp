//! Direct 1:1 mouse camera (`LARP_MOUSE_CAMERA=direct`, default on when MnK is
//! active), for build 1.0.2.1 (RVAs from the preferred base `0x140000000`). Set
//! `LARP_MOUSE_CAMERA=stick` (or `0`/`off`) to restore emulated right-stick
//! camera control (`gameinput::mouse`).
//!
//! Ported from Darner (`crates/darner-hle/src/mousehook.rs`, GPL-3.0,
//! TrustNo1, git.gtahub.st/trustno1/Darner): the look hook and the radial
//! wheel check.
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, or
//! the title has not asked for the camera lately (menus, the map), the mouse
//! goes to the right stick as before. Nothing is hooked unless the hook's
//! prologue matches that build's bytes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

/// The weapon / equipment / radio wheel.
const HUD_QUICK_SELECT: u32 = crate::namehash::joaat("hud_quick_select");
const HUD_PAUSE_MENU: u32 = crate::namehash::joaat("pause_menu");
const HUD_SHOP_MENU: u32 = crate::namehash::joaat("shop_menu");

/// Radians per mouse count at `sensitivity = 1.0` (Darner's default).
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently.
const LIVE_US: u64 = 100_000;
/// Preserve recent direct-camera motion across a brief frame hitch.
const HITCH_US: u64 = 250_000;
/// How often the look's delivery summary is logged while the mouse moves.
#[cfg(any(test, feature = "diagnostics"))]
const STATS_EVERY_US: u64 = 5_000_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The mapped title image once its build-1.0.2.1 prologue matched (0: not matched).
/// Populated whenever MnK is enabled so HUD/wheel queries work under both
/// `LARP_MOUSE_CAMERA=direct` and `LARP_MOUSE_CAMERA=stick`.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the 8 ms poll so `look_returned` avoids
/// walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Mouse counts not yet given to the camera, with when non-zero motion was
/// last received (µs since [`START`]; 0: none since the last clear).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Motion {
    dx: i32,
    dy: i32,
    last_us: u64,
}

impl Motion {
    const NONE: Self = Self {
        dx: 0,
        dy: 0,
        last_us: 0,
    };
}

/// One lock for the counts and their stamp: a packet, a hand-out and a clear
/// each see and leave the three together, so a hand-out is judged by the
/// stamp of the counts it takes. Held for a few loads and stores only; the
/// input thread is its one writer per packet.
static MOTION: Mutex<Motion> = Mutex::new(Motion::NONE);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// How the motion reached the look lately (`LookStats`); diagnostics only.
#[cfg(feature = "diagnostics")]
static LOOK_STATS: Mutex<LookStats> = Mutex::new(LookStats::NEW);
/// `(block, when, dx, dy)` of the last hand-out, for the second camera.
static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated"),
    }
}

/// Direct 1:1 mouse camera is on by default when mouse and keyboard are active,
/// unless opted out via `native_aim = 0` in `controls.ini` (which wins) or
/// `LARP_MOUSE_CAMERA=stick|0|off|false|emulated`.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    mouse::mnk_enabled()
        && mouse::native_aim()
            .unwrap_or_else(|| parse_direct_camera(std::env::var("LARP_MOUSE_CAMERA").ok().as_deref()))
});

/// Radians per count at `sensitivity = 1.0`: `aim_sensitivity` in
/// `controls.ini` (live), else `LARP_MOUSE_CAMERA_SENS`, else the default.
fn camera_sens() -> f32 {
    mouse::aim_sensitivity().unwrap_or(*CAMERA_SENS)
}

/// Radians per count at `sensitivity = 1.0` (`LARP_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LARP_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed (`LARP_MOUSE_CAMERA=direct`).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Result of probing the title's pause/shop HUD state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMenuState {
    /// Title HUD probe is not available (e.g. another build or uninitialized image base):
    /// do not suppress vehicle overrides.
    Unavailable,
    /// HUD table resolved and no pause/shop menu is open.
    Closed,
    /// Frontend/pause flag or `pause_menu` / `shop_menu` component is visible.
    Open,
    /// HUD probe is active on build 1.0.2.1, but the local player pointer is
    /// null or `hud_table()` could not resolve: fail closed for vehicle overrides.
    Unknown,
}

impl HudMenuState {
    /// Whether vehicle keyboard overrides (`driving` / `flying`) must yield.
    pub fn blocks_vehicle_overrides(self) -> bool {
        matches!(self, Self::Open | Self::Unknown)
    }
}

/// Refreshes the cached HUD state `(radial_wheel, hud_menu)` from the 8 ms input poll thread.
pub fn refresh_hud_state_cache() -> (bool, HudMenuState) {
    let (wheel, hud_menu) = query_hud_state();
    RADIAL_WHEEL_CACHED.store(wheel, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    static LAST_HUD_MENU: AtomicU8 = AtomicU8::new(u8::MAX);
    note_hud_menu(&LAST_HUD_MENU, hud_menu);
    (wheel, hud_menu)
}

/// Logs `state` when it differs from the last one noted in `last`, and says
/// whether it did. The state decides whether the vehicle keys drive, and a
/// release build's log shows info lines only.
fn note_hud_menu(last: &AtomicU8, state: HudMenuState) -> bool {
    let changed = last.swap(state as u8, Ordering::Relaxed) != state as u8;
    if changed {
        tracing::info!(
            ?state,
            vehicle_keys_yield = state.blocks_vehicle_overrides(),
            "vehicle controls: pause / shop menu state changed"
        );
    }
    changed
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 && (dx != 0 || dy != 0) {
        add_motion_at(dx, dy, now_us());
    }
}

/// [`add_motion`] for a packet received at `now`: its counts and its stamp
/// go in together.
fn add_motion_at(dx: i32, dy: i32, now: u64) {
    let mut motion = MOTION.lock().unwrap_or_else(|e| e.into_inner());
    motion.dx = motion.dx.wrapping_add(dx);
    motion.dy = motion.dy.wrapping_add(dy);
    motion.last_us = now;
}

/// The look scales the title left in the block (`+0x30` heading, `+0x34`
/// pitch; less while zoomed or aiming), or `None` when it zeroed both: the
/// title has locked the look (a minigame or scripted camera), and the stick
/// moves nothing there, so the mouse must not either. A value out of range
/// otherwise counts as 1.
fn look_scale(zoom_x: f32, zoom_y: f32) -> Option<(f32, f32)> {
    if zoom_x == 0.0 && zoom_y == 0.0 {
        return None;
    }
    let pick = |z: f32| if z.is_finite() && (0.02..=2.0).contains(&z) { z } else { 1.0 };
    Some((pick(zoom_x), pick(zoom_y)))
}

/// Counts of how raw motion reached the look, for one log line every
/// [`STATS_EVERY_US`] while the mouse moves. A *hole* is an ask that got no
/// motion between two that did: with the mouse turning steadily, that is a
/// frame whose motion was still waiting in a message queue, and the next
/// ask gets two frames' worth (the stall-then-jump of a batched pump).
#[cfg(any(test, feature = "diagnostics"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LookStats {
    since_us: u64,
    asks: u32,
    moving: u32,
    holes: u32,
    dropped: u32,
    max_counts: u32,
    /// Whether the last two asks got motion (newest in bit 0).
    recent: u8,
}

#[cfg(any(test, feature = "diagnostics"))]
impl LookStats {
    const NEW: Self = Self { since_us: 0, asks: 0, moving: 0, holes: 0, dropped: 0, max_counts: 0, recent: 0 };

    /// One ask that took `counts` (`|dx| + |dy|`); `dropped`: its motion
    /// was not fresh and was thrown away.
    fn note(&mut self, counts: u32, dropped: bool) {
        self.asks += 1;
        if dropped {
            self.dropped += 1;
        }
        let moved = counts > 0;
        if moved {
            self.moving += 1;
            self.max_counts = self.max_counts.max(counts);
            // ..., moved, still, moved now.
            if self.recent & 0b11 == 0b10 {
                self.holes += 1;
            }
        }
        self.recent = (self.recent << 1) | u8::from(moved);
    }

    /// The counts so far when [`STATS_EVERY_US`] has passed since the last
    /// summary and the mouse moved in it; starts the next period then.
    fn take_due(&mut self, now: u64) -> Option<Self> {
        if self.since_us == 0 {
            self.since_us = now;
            return None;
        }
        if now.saturating_sub(self.since_us) < STATS_EVERY_US {
            return None;
        }
        let out = *self;
        *self = Self { since_us: now, recent: self.recent, ..Self::NEW };
        (out.moving > 0 || out.dropped > 0).then_some(out)
    }
}

#[cfg(feature = "diagnostics")]
fn note_look_stats(counts: u32, dropped: bool, now: u64) {
    let due = {
        let mut s = LOOK_STATS.lock().unwrap_or_else(|e| e.into_inner());
        s.note(counts, dropped);
        s.take_due(now)
    };
    if let Some(s) = due {
        tracing::info!(
            asks = s.asks,
            with_motion = s.moving,
            holes = s.holes,
            dropped = s.dropped,
            max_counts = s.max_counts,
            raw_thread = mouse::raw_thread_active(),
            "mouse camera: delivery over the last 5 s (holes: an ask without motion between two with it)"
        );
    }
}

/// Drops motion not yet given to the camera (the mouse was let go), with its
/// stamp.
pub fn clear_motion() {
    *MOTION.lock().unwrap_or_else(|e| e.into_inner()) = Motion::NONE;
}

/// Whether the mouse turns the camera directly now: the hook is in, the
/// title asked for the camera recently (or recent motion crossed a short frame
/// hitch), and no weapon / radio wheel is open. Otherwise it goes to the stick.
///
/// The 250 ms hitch grace deliberately does not query pause/shop menu or map
/// state on the camera hook. If one opens mid-hitch, direct motion can remain live
/// until that grace expires; radial-wheel and right-stick suppression remain immediate.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0 || mouse::right_stick_mouse_active() {
        return false;
    }
    look_live_at(now_us()) && !cached_radial_wheel_active()
}

/// [`camera_live`]'s timing at `now`: the title asked for the camera within
/// [`LIVE_US`], or within [`HITCH_US`] with mouse motion in the last
/// [`LIVE_US`].
fn look_live_at(now: u64) -> bool {
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    let (gap_us, motion_age_us) = motion_timing(now, last, || {
        MOTION.lock().unwrap_or_else(|e| e.into_inner()).last_us
    });
    last != 0 && motion_fresh(gap_us, motion_age_us)
}

/// A normal look interval is live; after a hitch, recent physical motion is
/// required to keep camera control through a brief frame gap.
fn motion_timing(now: u64, last_look: u64, last_motion: impl FnOnce() -> u64) -> (u64, u64) {
    let gap_us = now.saturating_sub(last_look);
    let motion_age_us = if last_look == 0 || gap_us < LIVE_US {
        0
    } else {
        let last_motion = last_motion();
        if last_motion == 0 {
            u64::MAX
        } else {
            now.saturating_sub(last_motion)
        }
    };
    (gap_us, motion_age_us)
}

fn motion_fresh(gap_us: u64, motion_age_us: u64) -> bool {
    gap_us < LIVE_US || (gap_us < HITCH_US && motion_age_us < LIVE_US)
}

/// The motion since the last hand-out; repeated for the second camera that
/// asks within [`BLEND_US`]. Motion gathered while the camera was not asked
/// for is dropped unless it is fresh enough for the bounded hitch grace; stale
/// menu/map input therefore cannot jump the view when camera control resumes.
fn take_motion(block: usize) -> (i32, i32) {
    take_motion_at(block, now_us())
}

/// [`take_motion`] for a look at `now`.
fn take_motion_at(block: usize, now: u64) -> (i32, i32) {
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    // Both counts leave with the stamp they are judged by, in one step: a
    // packet lands wholly before this hand-out or wholly after it. The stamp
    // stays for `camera_live`. Lock order: BLEND_LATCH, then MOTION (only
    // here are both held).
    let (dx, dy, last_motion) = {
        let mut motion = MOTION.lock().unwrap_or_else(|e| e.into_inner());
        let taken = (motion.dx, motion.dy, motion.last_us);
        (motion.dx, motion.dy) = (0, 0);
        taken
    };
    let (gap_us, motion_age_us) = motion_timing(now, last, || last_motion);
    let fresh = last != 0 && motion_fresh(gap_us, motion_age_us);
    #[cfg(feature = "diagnostics")]
    let counts = dx.unsigned_abs().saturating_add(dy.unsigned_abs());
    let (dx, dy) = if fresh { (dx, dy) } else { (0, 0) };
    *latch = (block, now, dx, dy);
    drop(latch);
    #[cfg(feature = "diagnostics")]
    note_look_stats(if fresh { counts } else { 0 }, !fresh && counts > 0, now);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    if !mouse::mouse_captured() {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        clear_motion();
        // Keep `LAST_LOOK_US` fresh while the title is actively calling `look_pull`
        // so releasing Alt / drag / radial wheel hands back directly to `camera_live()`
        // without a 1-poll fallback into `smooth_mouse_stick`.
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    // SAFETY: `block` is the live `LookInputBlock` whose callee just filled
    // `+0x00..+0x38`.
    let (zoom_x, zoom_y) = unsafe {
        (
            (block as *const u8).add(0x30).cast::<f32>().read_unaligned(),
            (block as *const u8).add(0x34).cast::<f32>().read_unaligned(),
        )
    };
    let Some((sx, sy)) = look_scale(zoom_x, zoom_y) else {
        // The title locked the look on this block: hold the motion back
        // (another block may still take it this frame).
        return;
    };
    let (dx, dy) = take_motion(block as usize);
    if dx == 0 && dy == 0 {
        return;
    }
    let [dx, dy] = crate::modules::gameinput::relative_look_counts(dx as f32, dy as f32);
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = camera_sens() * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            // Z up, right handed: the mouse right (+dx) turns clockwise
            // (-heading), the mouse up (-dy) raises the pitch.
            let dh = -dx * sens * sx;
            let dp = if invert_y { dy } else { -dy } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            // The block's "looked lately" fields, as a stick that moved.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Returns the verified build-1.0.2.1 title image base for read-only HUD queries,
/// independent of whether the direct look hook (`BASE`) is installed.
fn hud_query_base() -> usize {
    IMAGE_BASE.load(Ordering::Acquire)
}

/// Classifies `(radial_wheel_active, HudMenuState)` from probe inputs so unit
/// tests can cover every fallback path without live title memory.
fn resolve_hud_state(
    hook_active: bool,
    pause_flag: bool,
    has_local_player: bool,
    table_result: Option<(bool, bool)>,
) -> (bool, HudMenuState) {
    if !hook_active {
        return (false, HudMenuState::Unavailable);
    }
    if pause_flag {
        return (false, HudMenuState::Open);
    }
    if !has_local_player {
        return (false, HudMenuState::Unknown);
    }
    match table_result {
        Some((_, true)) => (false, HudMenuState::Open),
        Some((wheel, false)) => (wheel, HudMenuState::Closed),
        None => (false, HudMenuState::Unknown),
    }
}

/// Queries `(radial_wheel_active, hud_menu_state)` from the title's HUD flags and table.
fn query_hud_state() -> (bool, HudMenuState) {
    let base = hud_query_base();
    if base == 0 {
        return resolve_hud_state(false, false, false, None);
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        let pause_flag = *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0;
        if pause_flag {
            return resolve_hud_state(true, true, false, None);
        }
        let has_local_player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned() != 0;
        if !has_local_player {
            return resolve_hud_state(true, false, false, None);
        }
        let table_result = hud_table(base).map(|(entries, count)| {
            let menu_or_shop = hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU);
            let wheel = !menu_or_shop && hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
            (wheel, menu_or_shop)
        });
        resolve_hud_state(true, false, true, table_result)
    }
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    query_hud_state().0
}

/// Places the look hook when `LARP_MOUSE_CAMERA=direct` and the image is
/// build 1.0.2.1 (its hook's prologue matches).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !mouse::mnk_enabled() {
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        if *WANTED {
            tracing::warn!(
                ?found,
                "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
            );
        }
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    // With the native mode the title's own look node turns the camera
    // (`crate::mouselook`).
    if !*WANTED || crate::nativekbm::on() {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            tracing::info!(
                at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                radians_per_count = camera_sens(),
                "mouse camera: direct 1:1 camera hook installed (LARP_MOUSE_CAMERA=direct)"
            );
            if mouse::raw_thread_wanted() {
                mouse::start_raw_thread();
            }
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use super::{
        BASE, HudMenuState, IMAGE_BASE, active, camera_live, hud_query_base, note_hud_menu,
        parse_direct_camera, resolve_hud_state,
    };

    static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

    /// A short gap keeps the motion; a hitch keeps it only while the mouse
    /// was moving; a menu-length gap never does.
    #[test]
    fn motion_survives_a_hitch_but_not_a_menu() {
        use super::{HITCH_US, LIVE_US, motion_fresh};
        assert!(motion_fresh(16_000, 1_000_000), "an ordinary frame, the mouse just started");
        assert!(motion_fresh(LIVE_US - 1, u64::MAX));
        assert!(motion_fresh(180_000, 3_000), "a 180 ms frame while turning");
        assert!(motion_fresh(HITCH_US - 1, LIVE_US - 1));
        assert!(!motion_fresh(180_000, LIVE_US), "a 180 ms frame, the mouse long still");
        assert!(!motion_fresh(HITCH_US, 0), "a menu or the map, even while moving");
        assert!(!motion_fresh(2_000_000, 0));
    }

    /// Both scales zeroed is the title's look lock; anything else scales the
    /// motion, with values out of range read as 1.
    #[test]
    fn look_scale_respects_the_titles_lock() {
        use super::look_scale;
        assert_eq!(look_scale(0.0, 0.0), None);
        assert_eq!(look_scale(-0.0, 0.0), None);
        assert_eq!(look_scale(1.0, 1.0), Some((1.0, 1.0)));
        assert_eq!(look_scale(0.35, 0.35), Some((0.35, 0.35)), "aiming / zoomed");
        assert_eq!(look_scale(0.0, 0.5), Some((1.0, 0.5)), "one axis alone is not a lock");
        assert_eq!(look_scale(f32::NAN, 5.0), Some((1.0, 1.0)));
    }

    /// Holes are asks without motion between two with it; a summary comes
    /// once per period and only when something moved.
    #[test]
    fn look_stats_count_holes_and_summarise_per_period() {
        use super::{LookStats, STATS_EVERY_US};
        let mut s = LookStats::NEW;
        assert_eq!(s.take_due(10), None, "the first call starts the period");
        for c in [5, 0, 7, 0, 0, 3, 4, 0, 9] {
            s.note(c, false);
        }
        s.note(0, true);
        assert_eq!(s.asks, 10);
        assert_eq!(s.moving, 5);
        assert_eq!(s.holes, 2, "5,0,7 and 4,0,9; 7,0,0,3 is two still asks, not a hole");
        assert_eq!(s.max_counts, 9);
        assert_eq!(s.dropped, 1);
        assert_eq!(s.take_due(10 + STATS_EVERY_US - 1), None);
        let out = s.take_due(10 + STATS_EVERY_US).expect("due");
        assert_eq!(out.holes, 2);
        assert_eq!((s.asks, s.holes, s.moving), (0, 0, 0), "the next period starts empty");
        s.note(0, false);
        assert_eq!(s.take_due(10 + 2 * STATS_EVERY_US), None, "nothing moved: no line");
    }

    /// The timing tests' "now" (µs since `START`): they pass fixed times to the
    /// `_at` functions, so no assertion depends on the wall clock.
    const NOW: u64 = 10_000_000;

    struct SavedMotionState {
        last_look: u64,
        motion: super::Motion,
        blend: (usize, u64, i32, i32),
    }

    impl SavedMotionState {
        fn capture() -> Self {
            Self {
                last_look: super::LAST_LOOK_US.load(Ordering::SeqCst),
                motion: *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()),
                blend: *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    impl Drop for SavedMotionState {
        fn drop(&mut self) {
            super::LAST_LOOK_US.store(self.last_look, Ordering::SeqCst);
            *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()) = self.motion;
            *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = self.blend;
        }
    }

    /// The last look and the last motion as ages before [`NOW`], the counts
    /// waiting, and no second-camera latch.
    fn set_motion_state(last_look_age: u64, last_motion_age: Option<u64>, dx: i32, dy: i32) {
        super::LAST_LOOK_US.store(NOW - last_look_age, Ordering::SeqCst);
        *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()) = super::Motion {
            dx,
            dy,
            last_us: last_motion_age.map_or(0, |age| NOW - age),
        };
        *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0, 0, 0);
    }

    /// The HUD names hash to the values the title's HUD manager keys by.
    #[test]
    fn hud_names_hash_to_the_titles_keys() {
        assert_eq!(super::HUD_QUICK_SELECT, 0x2c79_0e9c);
        assert_eq!(super::HUD_PAUSE_MENU, 0x01c4_6ad2);
        assert_eq!(super::HUD_SHOP_MENU, 0x4ce0_2008);
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn motion_fresh_preserves_recent_input_across_short_hitches_only() {
        assert!(super::motion_fresh(super::LIVE_US - 1, u64::MAX));
        assert!(super::motion_fresh(super::LIVE_US, super::LIVE_US - 1));
        assert!(super::motion_fresh(super::HITCH_US - 1, super::LIVE_US - 1));
        assert!(!super::motion_fresh(super::LIVE_US, super::LIVE_US));
        assert!(!super::motion_fresh(super::HITCH_US, 0));
        assert!(!super::motion_fresh(super::HITCH_US + 1, 0));
    }

    // The motion tests hold the gameinput tests' lock as well: those tests reach
    // `clear_motion` through `mouse::discard_motion` under it. Order: that
    // lock, then `TEST_STATE_LOCK`.

    #[test]
    fn take_motion_preserves_fresh_counts_across_a_150ms_hitch_once() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();
        set_motion_state(150_000, None, 0, 0);
        super::add_motion_at(17, -9, NOW - (super::LIVE_US - 1));

        assert!(super::look_live_at(NOW));
        assert_eq!(super::take_motion_at(0x1000, NOW), (17, -9));
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
    }

    #[test]
    fn take_motion_drops_stale_or_missing_motion_stamps() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        for (block, look_age, motion_age) in [
            (0x1000, 150_000, Some(super::LIVE_US)),
            (0x1001, 150_000, None),
            (0x1002, super::HITCH_US, Some(0)),
        ] {
            set_motion_state(look_age, motion_age, 17, -9);
            assert!(!super::look_live_at(NOW));
            assert_eq!(super::take_motion_at(block, NOW), (0, 0));
            // Dropped, not kept for the next look.
            assert_eq!(super::take_motion_at(block, NOW + 8_000), (0, 0));
        }
    }

    #[test]
    fn clear_motion_resets_freshness_and_disables_hitch_camera_grace() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();
        set_motion_state(150_000, Some(10_000), 17, -9);
        assert!(super::look_live_at(NOW));

        super::clear_motion();

        assert_eq!(
            *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()),
            super::Motion::NONE
        );
        assert!(!super::look_live_at(NOW));
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
    }

    #[test]
    fn a_packet_lands_wholly_before_or_after_a_hand_out() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        // Stale (17, 0) after a 150 ms look gap, and a fresh (0, 9) packet.
        // Before the hand-out: all of it goes out, once, and the second
        // camera that asks within `BLEND_US` gets the same.
        set_motion_state(150_000, Some(200_000), 17, 0);
        super::add_motion_at(0, 9, NOW);
        assert_eq!(super::take_motion_at(0x1000, NOW), (17, 9));
        assert_eq!(
            super::take_motion_at(0x2000, NOW + super::BLEND_US - 1),
            (17, 9)
        );
        assert_eq!(super::take_motion_at(0x1000, NOW + 8_000), (0, 0));

        // After it: the stale counts are dropped on their own, and the packet
        // goes out whole on the next look.
        set_motion_state(150_000, Some(200_000), 17, 0);
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
        super::add_motion_at(0, 9, NOW);
        assert_eq!(super::take_motion_at(0x1000, NOW + 8_000), (0, 9));
        assert_eq!(super::take_motion_at(0x1000, NOW + 16_000), (0, 0));
    }

    #[test]
    fn a_concurrent_packet_never_splits_a_hand_out() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        // The same stale (17, 0), with fresh (0, 9) packets arriving all the
        // time from another thread. A look either comes before every packet
        // and drops the stale counts, or takes them with whole packets:
        // never the stale counts judged by the stamp of a packet it left.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let split = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    super::add_motion_at(0, 9, NOW);
                }
            });
            let split = (0..20_000).find_map(|_| {
                set_motion_state(150_000, Some(200_000), 17, 0);
                let taken = super::take_motion_at(0x1000, NOW);
                let whole = matches!(taken, (0, 0) | (17, 9..)) && taken.1 % 9 == 0;
                (!whole).then_some(taken)
            });
            stop.store(true, Ordering::Relaxed);
            split
        });
        assert_eq!(split, None, "a hand-out split a packet from its stamp");
    }

    #[test]
    fn camera_live_is_true_immediately_after_fresh_last_look() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = super::BASE.swap(0x1000, std::sync::atomic::Ordering::SeqCst);
        let prev_last = super::LAST_LOOK_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let prev_wheel = super::RADIAL_WHEEL_CACHED.swap(false, std::sync::atomic::Ordering::SeqCst);
        let prev_wheel_us = super::RADIAL_WHEEL_CACHED_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let live = super::camera_live();
        super::BASE.store(prev_base, std::sync::atomic::Ordering::SeqCst);
        super::LAST_LOOK_US.store(prev_last, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED.store(prev_wheel, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED_US.store(prev_wheel_us, std::sync::atomic::Ordering::SeqCst);
        assert!(live);
    }

    #[test]
    fn radial_wheel_hud_query_base_is_independent_of_direct_hook() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = BASE.swap(0, Ordering::AcqRel);
        let prev_img = IMAGE_BASE.swap(0x14000_0000, Ordering::AcqRel);
        assert_eq!(hud_query_base(), 0x14000_0000);
        assert!(!active(), "direct look hook must still report inactive when BASE == 0");
        assert!(!camera_live(), "direct camera must remain inactive when BASE == 0");
        IMAGE_BASE.store(prev_img, Ordering::Release);
        BASE.store(prev_base, Ordering::Release);
    }

    #[test]
    fn resolve_hud_state_handles_unknown_table_and_uninstalled_hook() {
        assert_eq!(
            resolve_hud_state(false, false, false, None),
            (false, HudMenuState::Unavailable)
        );
        assert!(!HudMenuState::Unavailable.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, true, false, None),
            (false, HudMenuState::Open)
        );
        assert!(HudMenuState::Open.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, false, false, None),
            (false, HudMenuState::Unknown)
        );
        assert!(HudMenuState::Unknown.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, false, true, None),
            (false, HudMenuState::Unknown)
        );

        assert_eq!(
            resolve_hud_state(true, false, true, Some((false, true))),
            (false, HudMenuState::Open)
        );
        assert_eq!(
            resolve_hud_state(true, false, true, Some((true, false))),
            (true, HudMenuState::Closed)
        );
        assert!(!HudMenuState::Closed.blocks_vehicle_overrides());
        assert_eq!(
            resolve_hud_state(true, false, true, Some((false, false))),
            (false, HudMenuState::Closed)
        );
    }

    /// The menu state is logged once per change: the first state, then only a
    /// different one.
    #[test]
    fn hud_menu_state_is_noted_only_when_it_changes() {
        let last = std::sync::atomic::AtomicU8::new(u8::MAX);
        assert!(note_hud_menu(&last, HudMenuState::Closed), "first state");
        assert!(!note_hud_menu(&last, HudMenuState::Closed), "same state");
        assert!(note_hud_menu(&last, HudMenuState::Open), "menu opened");
        assert!(
            note_hud_menu(&last, HudMenuState::Unknown),
            "HUD unreadable"
        );
        assert!(
            !note_hud_menu(&last, HudMenuState::Unknown),
            "still unreadable"
        );
        assert!(note_hud_menu(&last, HudMenuState::Closed), "menu closed");
    }
}
