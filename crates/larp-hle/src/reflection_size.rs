//! Ray-traced reflections at the full render size at global illumination
//! High, as at Ultra.
//!
//! The title keeps one row per GI tier in its ray-tracing quality table
//! (stride 0x100). Three dwords of a row, at +0x20, +0x24 and +0x28, are the
//! reflection size shifts: the stochastic reflection reset (`SR_RESET`)
//! makes every reflection texture at the render size divided by
//! `1 << shift`. Retail High has `[1, 1, 1]` (half size, one ray per 4 x 4
//! block of the screen a frame), Ultra `[0, 0, 0]`. Beside the table, one
//! byte (`SR_UPSCALE`) says whether the trace result is upscaled to the
//! render size; retail keeps it at 1 for every tier, Ultra too, so at Ultra
//! full-size textures go through the half-size upscale (the 8 x 8 dot grid
//! on cars and metal).
//!
//! So, at start, the High row's shifts are set to 0 when they are retail,
//! and `SR_UPSCALE` follows the tier: 0 when the live tier's reflections
//! are full size, 1 below. It is set at the entry of `SR_RESET`, which the
//! title runs when the tier changes, before it sizes the textures, and as the
//! title's render thread begins a frame ([`frame`]): for the start, and in
//! case the title writes the byte back. GI's own values in the High row
//! (probe spacing, passes, roughness) stay High's.
//!
//! On whose thread: the GI setting is one whose change waits for the title's
//! frame reset (`larp_game::settings::When::Reset`), which the render thread
//! runs at a frame's end: it commits the setting and then has the targets
//! made again. So the commit, the reset and the next frame's begin follow one
//! another on that thread, and both places here are on it. A place on the
//! update side is not: a reset can run while the update thread builds the
//! next frame (`larp_gpu::dlss`). That `SR_RESET` is run there follows from
//! this and is checked in every run: should a reset come on another thread
//! than the frames, [`frame`] leaves the globals alone from then on and only
//! the reset's entry writes, where the title itself is about to read them.
//!
//! `LARP_RT_HIGH_FULL_REFLECTIONS=0` is the game's own path at every tier:
//! nothing of the image is read, changed or hooked, so High stays at half
//! size and Ultra keeps the game's upscale byte.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

use larp_loader::callhook::{self, Regs};

/// The retail build these offsets are for (1.0.2.1, the BLAKE3 of the exe).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The ray-tracing quality table's High (tier 2) and Ultra (tier 3) rows.
const HIGH_ROW: usize = 0x6b4_d960;
const ULTRA_ROW: usize = 0x6b4_da60;
/// A row's three reflection size shifts.
const SHIFTS: [usize; 3] = [0x20, 0x24, 0x28];
/// The live GI tier (0 Low .. 3 Ultra), a dword.
const GI_TIER: usize = 0x6b4_def4;
/// The reflection upscale byte: 1 upscales a half-size trace result.
const SR_UPSCALE: usize = 0x6b4_df58;
/// `SR_RESET`: push rbp ; push r15 ; push r14 ; push r13.
const SR_RESET: usize = 0x1ee_a9e0;
const SR_RESET_PROLOGUE: [u8; 7] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];

/// Whether GI `tier` traces reflections at the full render size once
/// [`install`] has set the High row: High and Ultra.
fn full_at(tier: i32) -> bool {
    tier >= 2
}

/// What [`install`] does with the image, from the switch and the build
/// alone: decided before anything of the image is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    /// `LARP_RT_HIGH_FULL_REFLECTIONS=0`: the game's own path at every tier.
    Off,
    /// Not the build the offsets are for.
    OtherBuild,
    /// Check the globals and the reset's first bytes, then set and hook.
    Look,
}

fn start(wanted: bool, blake3_hex: &str) -> Start {
    if !wanted {
        Start::Off
    } else if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        Start::OtherBuild
    } else {
        Start::Look
    }
}

/// The mapped title image, 0 until [`install`] placed the hook.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The GI tier [`say_tier`] last said in the log (`i32::MIN` before the first).
static LOGGED_TIER: AtomicI32 = AtomicI32::new(i32::MIN);
/// The thread the title begins its frames on ([`frame`]), its render thread.
static FRAMES_ON: OnceLock<ThreadId> = OnceLock::new();
/// A reset or a frame came on another thread than [`FRAMES_ON`]: [`frame`] touches nothing any more.
static APART: AtomicBool = AtomicBool::new(false);
/// Serializes [`sync`]'s read of the tier and write of the upscale byte across its two callers,
/// the `SR_RESET` entry hook and [`frame`]. Both are the render thread's once frames begin; at the
/// start, and in a title that does otherwise ([`APART`]), they need not be, and unserialized one
/// could read the old tier, the other change it, size the textures and write the new byte, and the
/// first then write its stale one over it (full-size Ultra textures through the half-size upscale:
/// the dot grid). It orders our two callers and nothing of the title's: that is what their place is
/// for (module comment). Held only around those reads and that write: no title call, wait or log
/// line under it. [`frame`] takes it only when the byte has to change ([`in_step`]); the reset's
/// entry always does: were it to leave a byte that fits alone, a frame already in its step with the
/// old tier could still write over it.
static SYNC: Mutex<()> = Mutex::new(());

/// `LARP_RT_HIGH_FULL_REFLECTIONS`: on unless an off word.
fn high_full_wanted() -> bool {
    larp_core::switch::asked("LARP_RT_HIGH_FULL_REFLECTIONS").unwrap_or(true)
}

/// What the title's globals must be before anything is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Found {
    high: [i32; 3],
    ultra: [i32; 3],
    upscale: u8,
}

/// Why the globals are not the retail ones (`None` when they are).
fn not_retail(found: Found) -> Option<String> {
    if found.ultra != [0; 3] {
        return Some(format!(
            "Ultra's reflection size shifts are {:?}, not [0, 0, 0]",
            found.ultra
        ));
    }
    if found.high != [1; 3] {
        return Some(format!(
            "High's reflection size shifts are {:?}, not [1, 1, 1]",
            found.high
        ));
    }
    if found.upscale != 1 {
        return Some(format!(
            "the reflection upscale byte is {}, not 1",
            found.upscale
        ));
    }
    None
}

/// A dword of the title's. Read and written as an atomic: the title's own
/// code moves it whole, in one aligned instruction.
///
/// # Safety
/// `base` is the mapped title image of the retail build; `rva` is one of
/// its data globals above, a dword.
unsafe fn dword<'a>(base: usize, rva: usize) -> &'a AtomicI32 {
    // SAFETY: the caller's; the image stays mapped for the run and the globals are aligned.
    unsafe { AtomicI32::from_ptr((base + rva) as *mut i32) }
}

/// A byte of the title's, as [`dword`].
///
/// # Safety
/// As [`dword`], a byte.
unsafe fn byte<'a>(base: usize, rva: usize) -> &'a AtomicU8 {
    // SAFETY: the caller's; the image stays mapped for the run.
    unsafe { AtomicU8::from_ptr((base + rva) as *mut u8) }
}

/// The GI tier's name in the game's settings.
fn tier_name(tier: i32) -> &'static str {
    match tier {
        0 => "Low",
        1 => "Medium",
        2 => "High",
        3 => "Ultra",
        _ => "unknown",
    }
}

/// Sets the upscale byte for the live tier, and says in the log when the
/// tier is not the one it last saw (once at the first reset or frame, then
/// at each change of the GI setting).
///
/// # Safety
/// `base` is the mapped retail image whose globals [`install`] checked.
unsafe fn sync(base: usize) {
    // SAFETY: the caller's.
    let (gi_tier, upscale) = unsafe { (dword(base, GI_TIER), byte(base, SR_UPSCALE)) };
    let (tier, full) = serialized(
        || gi_tier.load(Relaxed),
        full_at,
        |full| {
            let value = u8::from(!full);
            if upscale.load(Relaxed) != value {
                upscale.store(value, Relaxed);
            }
        },
    );
    say_tier(tier, full);
}

/// Whether the upscale byte is the live tier's already, read without a lock:
/// what nearly every frame finds. Then there is nothing to write, so nothing
/// [`SYNC`] would have to order.
///
/// # Safety
/// As [`sync`].
unsafe fn in_step(base: usize) -> bool {
    // SAFETY: the caller's.
    let (gi_tier, upscale) = unsafe { (dword(base, GI_TIER), byte(base, SR_UPSCALE)) };
    let tier = gi_tier.load(Relaxed);
    let full = full_at(tier);
    if upscale.load(Relaxed) != u8::from(!full) {
        return false;
    }
    say_tier(tier, full);
    true
}

/// The log line of [`sync`] and [`in_step`], when `tier` is another one than the last.
fn say_tier(tier: i32, full: bool) {
    if LOGGED_TIER.load(Relaxed) != tier && LOGGED_TIER.swap(tier, Relaxed) != tier {
        let size = if full { "full" } else { "half" };
        tracing::info!(
            "RT reflection size: GI {} (tier {tier}): reflections at the {size} render size",
            tier_name(tier)
        );
    }
}

/// Under [`SYNC`]: the live tier (`read_tier`), whether its reflections are full size (`full_at`),
/// and the upscale byte written for it (`write`), as one step; the tier and that answer.
fn serialized(
    read_tier: impl FnOnce() -> i32,
    full_at: impl FnOnce(i32) -> bool,
    write: impl FnOnce(bool),
) -> (i32, bool) {
    let _held = SYNC.lock().unwrap_or_else(|e| e.into_inner());
    let tier = read_tier();
    let full = full_at(tier);
    write(full);
    (tier, full)
}

/// Whether a reset or a frame has come on another thread than the frames
/// began on (`frames_on`), this call's among them. Said once.
fn apart(frames_on: ThreadId) -> bool {
    if std::thread::current().id() != frames_on && !APART.swap(true, Relaxed) {
        tracing::warn!(
            "RT reflection size: the reflection reset is not on the thread the frames begin on; the upscale byte is set at the reset alone from here on"
        );
    }
    APART.load(Relaxed)
}

unsafe extern "C" fn on_sr_reset(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base != 0 {
        // Before the first frame there is no other place to be apart from.
        if let Some(&frames_on) = FRAMES_ON.get() {
            apart(frames_on);
        }
        // SAFETY: set by `install` after its checks.
        unsafe { sync(base) };
    }
}

/// The title's render thread begins a frame: keeps the upscale byte with
/// the live tier. To be called there and nowhere else (module comment).
/// Nothing before [`install`] placed the hook.
pub fn frame() {
    let base = BASE.load(Relaxed);
    if base != 0 && !apart(*FRAMES_ON.get_or_init(|| std::thread::current().id())) {
        // SAFETY: set by `install` after its checks.
        unsafe {
            if !in_step(base) {
                sync(base);
            }
        }
    }
}

/// Sets High's reflections to the full render size and hooks `SR_RESET`
/// when the image (BLAKE3 `blake3_hex` at `base`) is the retail build with
/// the globals and the hooked bytes as expected. One line in the log either
/// way; with the switch off or on another build nothing is read or written.
///
/// # Safety
/// `base` is the mapped title image; no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    match start(high_full_wanted(), blake3_hex) {
        Start::Off => {
            tracing::info!(
                "RT reflection size: off (LARP_RT_HIGH_FULL_REFLECTIONS=0): the game's own sizes at every tier, nothing changed"
            );
            return;
        }
        Start::OtherBuild => {
            tracing::info!(
                "RT reflection size: not for this game build (1.0.2.1 only), nothing changed"
            );
            return;
        }
        Start::Look => {}
    }
    let row = |at: usize| {
        // SAFETY: the retail image's data globals (the build was checked).
        SHIFTS.map(|s| unsafe { dword(base, at + s) }.load(Relaxed))
    };
    // SAFETY: as above.
    let found = Found {
        high: row(HIGH_ROW),
        ultra: row(ULTRA_ROW),
        upscale: unsafe { byte(base, SR_UPSCALE) }.load(Relaxed),
    };
    if let Some(why) = not_retail(found) {
        tracing::warn!("RT reflection size: left as the game has it: {why}");
        return;
    }
    // SAFETY: the title's mapped code, whole position-independent
    // instructions compared by `hook_entry` before it writes; no title
    // thread runs yet.
    if let Err(e) =
        unsafe { callhook::hook_entry(base + SR_RESET, &SR_RESET_PROLOGUE, on_sr_reset) }
    {
        tracing::warn!(
            "RT reflection size: left as the game has it: the reflection reset not hooked: {e}"
        );
        return;
    }
    for s in SHIFTS {
        // SAFETY: the retail image's data globals, checked above.
        unsafe { dword(base, HIGH_ROW + s) }.store(0, Relaxed);
    }
    BASE.store(base, Relaxed);
    tracing::info!(
        "RT reflection size: full render size at GI High and Ultra (LARP_RT_HIGH_FULL_REFLECTIONS=0 leaves the game's own sizes)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETAIL: Found = Found {
        high: [1, 1, 1],
        ultra: [0, 0, 0],
        upscale: 1,
    };

    /// The frame holds the serialization lock after reading High. While it is paused, the
    /// setting moves to Ultra and the reset starts. The reset must not enter its read/write step
    /// until the frame has finished with its old snapshot.
    #[test]
    fn a_stale_tier_read_never_lands_after_the_resets_write() {
        use std::sync::atomic::AtomicI32;
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let tier = Arc::new(AtomicI32::new(2));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let (read, seen) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (frame_done, frame_result) = mpsc::channel();
        let frame = {
            let (tier, writes) = (tier.clone(), writes.clone());
            std::thread::spawn(move || {
                let result = serialized(
                    || {
                        let snapshot = tier.load(Relaxed);
                        read.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(5)).unwrap();
                        snapshot
                    },
                    |t| t == 3,
                    |full| {
                        assert!(
                            matches!(SYNC.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                            "the frame must hold SYNC through its upscale write"
                        );
                        writes.lock().unwrap().push(("frame", full));
                    },
                );
                frame_done.send(result).unwrap();
            })
        };
        seen.recv_timeout(Duration::from_secs(5))
            .expect("frame must reach its paused tier read");
        tier.store(3, Relaxed);
        assert!(
            matches!(SYNC.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
            "the frame must hold SYNC from its tier read through its upscale write"
        );
        let (started, attempting) = mpsc::channel();
        let (reset_done, reset_result) = mpsc::channel();
        let reset = {
            let (tier, writes) = (tier.clone(), writes.clone());
            std::thread::spawn(move || {
                started.send(()).unwrap();
                let result = serialized(
                    || tier.load(Relaxed),
                    |t| t == 3,
                    |full| writes.lock().unwrap().push(("reset", full)),
                );
                reset_done.send(result).unwrap();
            })
        };
        attempting
            .recv_timeout(Duration::from_secs(5))
            .expect("reset thread must start");
        resume.send(()).expect("frame must still be waiting");
        assert_eq!(
            frame_result
                .recv_timeout(Duration::from_secs(5))
                .expect("frame must make progress"),
            (2, false)
        );
        assert_eq!(
            reset_result
                .recv_timeout(Duration::from_secs(5))
                .expect("reset must make progress after frame"),
            (3, true)
        );
        frame.join().expect("frame thread must not panic");
        reset.join().expect("reset thread must not panic");
        assert_eq!(*writes.lock().unwrap(), [("frame", false), ("reset", true)]);
    }

    /// Runs `test` in a process of its own (the statics are the hook's), with the hook's
    /// image set to memory that holds the retail upscale byte.
    fn with_image(test: impl FnOnce(&AtomicI32, &AtomicU8)) {
        const ALONE: &str = "TEST_REFLECTION_SIZE_CHILD";
        if std::env::var_os(ALONE).is_some() {
            let mut image = vec![0u64; SR_UPSCALE / 8 + 1];
            let base = image.as_mut_ptr() as usize;
            // SAFETY: both lie in `image`, which outlives the test.
            let (tier, upscale) = unsafe { (dword(base, GI_TIER), byte(base, SR_UPSCALE)) };
            upscale.store(1, Relaxed);
            BASE.store(base, Relaxed);
            test(tier, upscale);
            BASE.store(0, Relaxed);
            return;
        }
        let current = std::thread::current();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", current.name().expect("named libtest thread")])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn reset() {
        // SAFETY: the registers are not looked at, and the image is `with_image`'s.
        unsafe { on_sr_reset(std::ptr::null_mut()) };
    }

    /// The commit of the setting, the reset and the frames' begins on one thread, the title's
    /// render thread: the byte is the tier's at each of them.
    #[test]
    fn the_render_threads_resets_and_frames_keep_the_byte_with_the_tier() {
        with_image(|tier, upscale| {
            // A reset of the start, on whatever thread the title starts on, is no reason to
            // leave the frames out.
            tier.store(1, Relaxed);
            std::thread::scope(|s| s.spawn(reset).join().unwrap());
            assert_eq!(upscale.load(Relaxed), 1);
            // High without any reset yet: the first frame's begin sets it.
            tier.store(2, Relaxed);
            frame();
            assert_eq!(upscale.load(Relaxed), 0);
            // Written back by the title: the next frame's begin.
            upscale.store(1, Relaxed);
            frame();
            assert_eq!(upscale.load(Relaxed), 0);
            // Down to Medium and up to Ultra, each with its reset, then a frame.
            for (to, byte) in [(1, 1), (3, 0)] {
                tier.store(to, Relaxed);
                reset();
                assert_eq!(upscale.load(Relaxed), byte, "tier {to}");
                frame();
                assert_eq!(upscale.load(Relaxed), byte, "tier {to}");
            }
            assert!(!APART.load(Relaxed));
        });
    }

    /// With [`SYNC`] held elsewhere a frame ends all the same while the byte fits the tier, and
    /// says a new tier in the log; when the byte does not fit, it waits for the lock and then
    /// writes. A reset waits for the lock in either case.
    #[test]
    fn a_frame_takes_the_lock_only_to_change_the_byte() {
        use std::sync::mpsc;
        use std::time::Duration;

        with_image(|tier, upscale| {
            let (call, calls) = mpsc::channel::<fn()>();
            let (ended, end) = mpsc::channel();
            let long = Duration::from_secs(5);
            let short = Duration::from_millis(100);
            std::thread::scope(|s| {
                s.spawn(move || {
                    for step in calls {
                        step();
                        ended.send(()).unwrap();
                    }
                });
                for (to, fits) in [(0, 1), (1, 1), (2, 0), (3, 0)] {
                    tier.store(to, Relaxed);
                    upscale.store(fits, Relaxed);
                    let held = SYNC.lock().unwrap();
                    call.send(frame).unwrap();
                    let without_the_lock = end.recv_timeout(long);
                    drop(held);
                    assert!(
                        without_the_lock.is_ok(),
                        "tier {to}: nothing to change, yet it waits for the lock"
                    );
                    assert_eq!(upscale.load(Relaxed), fits);
                    assert_eq!(
                        LOGGED_TIER.load(Relaxed),
                        to,
                        "a new tier is said with the byte unchanged"
                    );

                    for (step, byte) in [(frame as fn(), 1 - fits), (reset as fn(), fits)] {
                        upscale.store(byte, Relaxed);
                        let held = SYNC.lock().unwrap();
                        call.send(step).unwrap();
                        let without_the_lock = end.recv_timeout(short);
                        let meanwhile = upscale.load(Relaxed);
                        drop(held);
                        assert!(
                            without_the_lock.is_err(),
                            "tier {to}: it must wait for the lock"
                        );
                        assert_eq!(meanwhile, byte, "tier {to}");
                        end.recv_timeout(long).unwrap();
                        assert_eq!(upscale.load(Relaxed), fits, "tier {to}");
                    }
                }
                drop(call);
            });
            assert!(!APART.load(Relaxed));
        });
    }

    /// Were the resets not on the frames' thread, nothing would order a frame's begin with the
    /// title's own write of the tier: from the first such reset on only the resets write.
    #[test]
    fn a_reset_on_another_thread_ends_the_frames_part() {
        with_image(|tier, upscale| {
            tier.store(2, Relaxed);
            frame();
            assert_eq!(upscale.load(Relaxed), 0);
            tier.store(1, Relaxed);
            std::thread::scope(|s| s.spawn(reset).join().unwrap());
            assert_eq!(
                upscale.load(Relaxed),
                1,
                "the reset's own entry always writes"
            );
            // The next change, committed on that other thread and its reset still to come.
            tier.store(3, Relaxed);
            frame();
            assert_eq!(
                upscale.load(Relaxed),
                1,
                "a frame's begin touches nothing any more"
            );
            std::thread::scope(|s| s.spawn(reset).join().unwrap());
            assert_eq!(upscale.load(Relaxed), 0);
        });
    }

    #[test]
    fn high_and_ultra_are_the_full_size_tiers() {
        // Tiers 0 Low, 1 Medium, 2 High, 3 Ultra.
        assert_eq!(
            (0..=3).map(full_at).collect::<Vec<_>>(),
            [false, false, true, true]
        );
    }

    /// The switch at off is the game's own path, on the retail build too: it is decided
    /// before the build is compared and before anything of the image is read, so no global
    /// is changed and the reset is not hooked, and [`frame`] finds no image to keep in step.
    #[test]
    fn the_off_switch_leaves_the_image_alone() {
        assert_eq!(start(false, RETAIL_BUILD), Start::Off);
        assert_eq!(start(false, "another build"), Start::Off);
        assert_eq!(start(true, "another build"), Start::OtherBuild);
        assert_eq!(start(true, RETAIL_BUILD), Start::Look);
        assert_eq!(start(true, &RETAIL_BUILD.to_ascii_uppercase()), Start::Look);
        assert_eq!(BASE.load(Relaxed), 0, "nothing in a test places the hook");
        frame();
    }

    #[test]
    fn only_the_retail_globals_are_changed() {
        assert_eq!(not_retail(RETAIL), None);
        let high_set = Found {
            high: [0, 0, 0],
            ..RETAIL
        };
        assert!(
            not_retail(high_set).is_some_and(|w| w.contains("High's")),
            "{:?}",
            not_retail(high_set)
        );
        let one_off = Found {
            high: [1, 0, 1],
            ..RETAIL
        };
        assert!(
            not_retail(one_off).is_some_and(|w| w.contains("High's")),
            "{:?}",
            not_retail(one_off)
        );
        let ultra_moved = Found {
            ultra: [1, 1, 1],
            ..RETAIL
        };
        assert!(
            not_retail(ultra_moved).is_some_and(|w| w.contains("Ultra's")),
            "{:?}",
            not_retail(ultra_moved)
        );
        let upscale_off = Found {
            upscale: 0,
            ..RETAIL
        };
        assert!(
            not_retail(upscale_off).is_some_and(|w| w.contains("upscale")),
            "{:?}",
            not_retail(upscale_off)
        );
    }
}
