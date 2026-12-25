//! DLSS Ray Reconstruction: DLSS's denoising upscaler in place of its
//! super resolution, fed guides made from the title's G-buffer.
//!
//! Host-side work only: what the title renders is not changed, and no
//! console API is behind it. The title's G-buffer pass is found by the
//! shape of its bind and its first draw ([`PASS`], [`gbuffer`]); at the
//! upscaler's dispatch its albedo, normal and specular targets are converted
//! into the three guides ([`preflight`], [`gather`], `convert`).
//!
//! # Where the conversion runs
//!
//! The title records its lists side by side, so a list's recording knows the
//! layout of a target only where the list itself drew into it or moved it:
//! there the conversion is recorded in the list, ahead of the upscaler's
//! evaluation. A dispatch in another list than the pass's leaves the
//! conversion to its submission ([`Place::Prelude`]): then the layouts every
//! list before it left are known, and it runs in a list of its own just
//! ahead of the dispatch's. Between the two there is no right barrier to
//! record, and the frame goes without guides.
//!
//! A title may give a target's memory to another texture of the alias pool
//! at the start of a frame and draw the target again later in it, in a list
//! submitted ahead of the dispatch's. A target the lists submitted so far
//! left in no layout says nothing of those lists, so another list's pass
//! with such a target is left to the submission too
//! ([`Place::PreludeGivenAway`]).
//!
//! The evaluation is in the dispatch's list by then and reads the guides
//! whatever becomes of the pass, so the submission looks again at what it
//! converts ([`settle`]): the pass submitted last, be it another than the
//! recording found. With none it can read, the guides get their defaults,
//! and the next evaluation starts a new history ([`prelude_skipped`]).
//!
//! # When it runs
//!
//! Asked for in the settings ([`ask`]), on an NVIDIA host whose NGX has the
//! feature ([`set_available`]), with DLSS as the upscaler, and not stopped
//! after failures ([`evaluation_failed`]): then [`active`], the one flag the
//! bind path reads. A frame that cannot be given guides goes without them
//! and super resolution answers it, for one of the reasons of [`Fallback`]:
//! each is counted on the session watch's line a minute ([`minute_line`])
//! and the report line (`report_into`) and, but for the loading screens' and
//! menus' lack of a G-buffer, said once. The settings menu tells what runs
//! and why ([`status`]), and the log each start and stop ([`say_running`]).
//!
//! Super resolution starts its history again at such a frame (it missed every
//! frame before it), and ray reconstruction starts its own again at the next
//! (it missed this one). So where the G-buffer pass was drawn but cannot be
//! read at this dispatch ([`Fallback::earlier_guides_stand_in`]), the guides
//! of a frame next to it stand in ([`earlier_guides`]), as long as one was
//! converted within [`FRESH_FRAMES`] of it.

mod convert;
pub(crate) mod gbuffer;
pub(crate) mod hit;
pub(crate) mod water;

/// Scene-table word offset of the full-resolution depth SRV used by reflection passes.
pub(crate) const SCENE_DEPTH: u64 = 752;

use std::fmt::Write as _;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R16G16_FLOAT,
};
use windows::core::Interface;

use crate::barriers::{LAYOUT_RENDER_TARGET, LAYOUT_UNDEFINED, ReadBracket, classify_compute_read};
use crate::host::HostList;
use crate::resource::HeldTexture;

pub(crate) use convert::{Prelude, Source, ZONE};

/// [`active`], worked out by [`refresh`].
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// What the settings asked: [`UNSET`], [`OFF`] or [`ON`].
static ASKED: AtomicU8 = AtomicU8::new(UNSET);
const UNSET: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

/// NGX has the feature on this host (`crate::dlss` `prepare`).
static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Held while [`ACTIVE`] is worked out: the last of two racing refreshes
/// reads what the first stored.
static REFRESH: Mutex<()> = Mutex::new(());

/// Cached once the host device exists, so menu redraws never re-query the
/// adapter description and refreshes read a consistent value under [`REFRESH`].
static NVIDIA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// The upscaler [`on_upscaler_changed`] last saw.
static UPSCALER: AtomicU32 = AtomicU32::new(u32::MAX);

/// Evaluations in a row that failed, and whether [`GIVE_UP_AFTER`] of them
/// stopped ray reconstruction until [`start_again`].
static EVAL_FAIL_STREAK: AtomicU32 = AtomicU32::new(0);
static STOPPED_AFTER_FAILURES: AtomicBool = AtomicBool::new(false);
/// Half a second to a second of frames: a failure that lasts so long does
/// not go by itself.
const GIVE_UP_AFTER: u32 = 30;

/// Frames are upscaled with ray reconstruction now, for [`status`]: set by a
/// frame that was, cleared when it is turned off or stopped and after
/// [`WAITING_AFTER`] frames in a row without it.
static ACTIVE_RUNNING: AtomicBool = AtomicBool::new(false);
static FALLBACK_STREAK: AtomicU32 = AtomicU32::new(0);
/// More than a camera cut or a late G-buffer costs, so the status does not
/// flicker between two texts.
const WAITING_AFTER: u32 = 8;
/// The last 64 frames, the latest in the lowest bit: set for one that went
/// without ray reconstruction. Clear before the first.
static LATELY: AtomicU64 = AtomicU64::new(0);
/// Of those, as many without it as [`status`] speaks of: the picture then
/// changes between the two upscalers. A camera cut costs fewer.
const PARTLY_FROM: u32 = 4;
/// Why the last frame without it went without, as [`Fallback::index`] + 1; 0
/// for none yet.
static LAST_WHY: AtomicU32 = AtomicU32::new(0);

/// What the log said last: ray reconstruction runs ([`say_running`]), and
/// when, by `crate::host::now_ms`.
static SAID_RUNNING: AtomicBool = AtomicBool::new(false);
static SAID_AT_MS: AtomicU64 = AtomicU64::new(0);
/// The least between two lines of [`say_running`]: a scene that changes
/// between the two upscalers all the time does not fill the log.
const SAY_EVERY_MS: u64 = 10_000;

/// Per-RR-feature history invalidation token shared between a DLSS RR
/// feature and every [`Prelude`] recorded for it. When a prelude cannot read
/// a G-buffer at submission and writes neutral guide defaults instead,
/// [`prelude_skipped`] marks only that feature's token so another context's
/// RR feature cannot consume or clear the pending reset.
///
/// NGX records its `Reset` parameter with the command list, before a prelude
/// recorded ahead of it is submitted. So while one of another evaluation
/// waits, whether that frame had guides is not known, and an evaluation
/// recorded then starts the history again ([`HistoryToken::evaluates`]). It
/// never reads the defaults that prelude may write either: it has guides of
/// its own, or was given none ([`convert::Use::ConvertOrClear`]).
#[derive(Clone, Default)]
pub(crate) struct HistoryToken(Arc<TokenState>);

#[derive(Default)]
struct TokenState {
    dirty: AtomicBool,
    /// The feature's preludes recorded and not submitted yet.
    waiting: AtomicUsize,
}

impl HistoryToken {
    /// A fresh clean history token for one RR feature.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Marks this feature's history dirty so its next recorded evaluation
    /// restarts temporal accumulation.
    pub(crate) fn mark_dirty(&self) {
        self.0.dirty.store(true, Relaxed);
    }

    /// Returns whether this feature's history was marked dirty since the last
    /// evaluation recording, clearing the flag once read.
    pub(crate) fn take_dirty(&self) -> bool {
        self.0.dirty.swap(false, Relaxed)
    }

    /// A prelude of the feature is recorded: it waits until its submission, or
    /// until its recording goes.
    pub(crate) fn wait(&self) -> PreludeWait {
        self.0.waiting.fetch_add(1, Relaxed);
        PreludeWait { token: self.clone(), over: AtomicBool::new(false) }
    }

    /// The `Reset` of an evaluation recorded now: the title's own, that of a
    /// prelude that skipped, or because one that waits still may. `own`: the
    /// evaluation has a prelude itself, which is not one of those.
    pub(crate) fn evaluates(&self, own: bool, title_reset: bool) -> bool {
        // Ahead of the flag, which a prelude sets before it stops waiting.
        let waits = self.0.waiting.load(Acquire) > usize::from(own);
        let reset = self.take_dirty() || title_reset;
        if waits && !reset {
            RESET_BESIDE_PRELUDE.fetch_add(1, Relaxed);
        }
        waits || reset
    }
}

/// A prelude's wait for its submission ([`HistoryToken::wait`]).
pub(crate) struct PreludeWait {
    token: HistoryToken,
    over: AtomicBool,
}

impl PreludeWait {
    /// What the prelude does is known, and told where it skips
    /// ([`prelude_skipped`]).
    pub(crate) fn submitted(&self) {
        if !self.over.swap(true, Relaxed) {
            self.token.0.waiting.fetch_sub(1, Release);
        }
    }
}

impl Drop for PreludeWait {
    fn drop(&mut self) {
        self.submitted();
    }
}

/// Whether ray reconstruction runs: asked for, on an NVIDIA host, with DLSS
/// as the active upscaler and the feature there, and not stopped.
fn ready_from(asked: bool, nvidia: bool, dlss: bool, available: bool, stopped: bool) -> bool {
    asked && nvidia && dlss && available && !stopped
}

/// The host is an NVIDIA card on NVIDIA's driver; false before the host is
/// made (it is made before NGX tells availability, which refreshes).
fn nvidia_host() -> bool {
    if let Some(&yes) = NVIDIA.get() {
        return yes;
    }
    let Some(host) = crate::host::host_if_initialized() else {
        return false;
    };
    *NVIDIA.get_or_init(|| host.is_discrete_nvidia())
}

fn refresh() {
    // Prime the cached adapter flag outside the lock so no host call runs under it.
    let _ = nvidia_host();
    let held = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    // The lock orders these reads after the stores of any refresh before it.
    let on = ready_from(
        asked(),
        NVIDIA.get().copied().unwrap_or(false),
        crate::dlss::upscaler() == crate::dlss::DLSS,
        AVAILABLE.load(Relaxed),
        STOPPED_AFTER_FAILURES.load(Relaxed),
    );
    ACTIVE.store(on, Relaxed);
    if !on {
        ACTIVE_RUNNING.store(false, Relaxed);
    }
    drop(held);
    if !on && SAID_RUNNING.swap(false, Relaxed) {
        // No frame says it any more ([`say_running`]).
        tracing::info!("ray reconstruction: stops: {}", status_text(standing()).1);
    }
}

/// Forgets what the frames so far told of themselves, for [`status`].
fn tell_anew() {
    ACTIVE_RUNNING.store(false, Relaxed);
    FALLBACK_STREAK.store(0, Relaxed);
    LATELY.store(0, Relaxed);
    LAST_WHY.store(0, Relaxed);
}

/// A frame was upscaled with ray reconstruction (`running`) or is one of
/// [`WAITING_AFTER`] or more in a row without it, `why`: said in the log
/// where the last line said otherwise, [`SAY_EVERY_MS`] after that line at
/// the earliest. Told at every such frame, so a change held back is said as
/// soon as it may be, if it still holds.
fn say_running(running: bool, why: &str, now_ms: u64) -> bool {
    if SAID_RUNNING.load(Relaxed) == running {
        return false;
    }
    let last = SAID_AT_MS.load(Relaxed);
    if last != 0 && now_ms.saturating_sub(last) < SAY_EVERY_MS {
        return false;
    }
    if SAID_RUNNING.swap(running, Relaxed) == running {
        // Another thread's frame said it.
        return false;
    }
    SAID_AT_MS.store(now_ms.max(1), Relaxed);
    if running {
        tracing::info!("ray reconstruction: starts: it upscales the frames from here on");
    } else {
        tracing::info!("ray reconstruction: stops: super resolution upscales the frames from here on: {why}");
    }
    true
}

/// Forgets the failures: ray reconstruction may be tried again from here on,
/// because something it depends on changed.
fn start_again() {
    EVAL_FAIL_STREAK.store(0, Relaxed);
    if STOPPED_AFTER_FAILURES.swap(false, Relaxed) {
        refresh();
    }
}

/// Lets go of what frames left behind: the G-buffer passes found and the
/// guides. Lists that used the guides keep them until they have run.
pub(crate) fn forget() {
    hit::forget();
    reset_guides(None);
    release_targets();
}

/// The active upscaler may have changed: works out [`active`] again, forgets
/// the failures if it did change, and lets everything go where ray
/// reconstruction no longer runs (after switching to FSR, for instance).
pub(crate) fn on_upscaler_changed() {
    let now = crate::dlss::upscaler();
    if UPSCALER.swap(now, Relaxed) != now {
        start_again();
    }
    refresh();
    if !active() {
        forget();
    }
}

/// The render or output size of the upscaler's dispatches changed: what
/// failed at the one before may work at this one.
pub(crate) fn on_size_changed() {
    // Output-only changes invalidate water history but keep render-sized
    // guides. GuidesState::admitted retires incompatible render sizes.
    water::release();
    start_again();
}

/// The swap chain is made again, with no submission in flight: the passes
/// found, the guides and the failures belong to the picture before it.
pub(crate) fn on_swap_chain_recreated() {
    forget();
    start_again();
}

/// The last of the DLSS contexts is gone (`crate::dlss`), whether it ever ran
/// ray reconstruction or not: what its frames left behind goes, and what is
/// told of them starts anew.
pub(crate) fn on_last_context_destroyed() {
    forget();
    start_again();
    tell_anew();
    // The next context starts a new diagnostic lifetime as well.
    SAID_RUNNING.store(false, Relaxed);
    SAID_AT_MS.store(0, Relaxed);
}

/// Asks for ray reconstruction (`Some(true)`), against it (`Some(false)`),
/// or neither (`None`, which leaves it off). From any thread. Turned off, it
/// lets the G-buffer passes and the guides go at once; its NGX feature goes
/// with the upscaler's next dispatch. Turned on or off, its failures are
/// forgotten.
pub fn ask(on: Option<bool>) {
    let now = match on {
        None => UNSET,
        Some(false) => OFF,
        Some(true) => ON,
    };
    let was = ASKED.swap(now, Relaxed);
    if (was == ON) != (now == ON) {
        start_again();
        // No frame of what is asked now was upscaled yet.
        tell_anew();
    }
    refresh();
    if now != ON {
        forget();
    }
}

/// NGX on this host has the feature (`yes`) or not.
pub(crate) fn set_available(yes: bool) {
    AVAILABLE.store(yes, Relaxed);
    refresh();
}

pub(crate) fn reclaim_idle_guides() {
    convert::reclaim_idle();
}

/// Ray reconstruction runs (module comment): the bind path's one check.
#[inline]
pub(crate) fn active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Frames are upscaled with ray reconstruction now: it is [`active`], the
/// last frame that could be was, and fewer than [`WAITING_AFTER`] in a row
/// went without it since. A dispatch that began before it was turned off
/// may still tell a frame with it afterwards ([`note_used`]): not running
/// all the same.
pub(crate) fn running() -> bool {
    active() && ACTIVE_RUNNING.load(Relaxed)
}

/// Ray reconstruction is asked for.
pub(crate) fn asked() -> bool {
    ASKED.load(Relaxed) == ON
}

/// What [`status`] tells from.
#[derive(Clone, Copy)]
struct Standing {
    asked: bool,
    nvidia: bool,
    dlss: bool,
    available: bool,
    stopped: bool,
    running: bool,
    /// Of the last 64 frames, those without it.
    without: u32,
    /// Why the last of them went without; none without one yet.
    why: Option<Fallback>,
}

fn standing() -> Standing {
    Standing {
        asked: asked(),
        nvidia: nvidia_host(),
        dlss: crate::dlss::upscaler() == crate::dlss::DLSS,
        available: AVAILABLE.load(Relaxed),
        stopped: STOPPED_AFTER_FAILURES.load(Relaxed),
        running: running(),
        without: LATELY.load(Relaxed).count_ones(),
        why: LAST_WHY
            .load(Relaxed)
            .checked_sub(1)
            .and_then(|i| Fallback::ALL.get(i as usize).copied()),
    }
}

/// The settings menu's text key and its English text, for a locale that
/// does not have it: the first of its needs that is missing, else whether
/// frames get it. (`{0}`: why not, [`Fallback::told`]; `{1}`: how many of
/// the last 64 frames.)
fn status_text(s: Standing) -> (&'static str, &'static str) {
    if !s.asked {
        ("status.rr_off", "Ray Reconstruction off.")
    } else if !s.nvidia {
        (
            "status.rr_no_rtx",
            "Ray Reconstruction needs an NVIDIA RTX card.",
        )
    } else if !s.dlss {
        (
            "status.rr_no_dlss",
            "Ray Reconstruction needs DLSS as the upscaler.",
        )
    } else if !s.available {
        (
            "status.rr_no_runtime",
            "Ray Reconstruction needs nvngx_dlssd.dll in the dlss folder.",
        )
    } else if s.stopped {
        (
            "status.rr_stopped",
            "Ray Reconstruction stopped after repeated failures; turn it off and on to try again.",
        )
    } else if s.running && s.without >= PARTLY_FROM && s.why.is_some() {
        (
            "status.rr_partly",
            "Ray Reconstruction on, but {1} of the last 64 frames went without it: {0}.",
        )
    } else if s.running {
        ("status.rr_on", "Ray Reconstruction on.")
    } else if s.why.is_some() {
        (
            "status.rr_fell_back",
            "Ray Reconstruction is on, but DLSS Super Resolution runs in its place: {0}.",
        )
    } else {
        (
            "status.rr_waiting",
            "Ray Reconstruction is ready and waits for a frame it can use.",
        )
    }
}

/// For the settings menu: whether frames are upscaled with ray
/// reconstruction now, or what it lacks or waits for.
pub fn status() -> String {
    let s = standing();
    let (key, english) = status_text(s);
    match s.why.map(|why| larp_core::i18n::text(why.told())) {
        Some(why) if english.contains("{0}") => larp_core::i18n::format(key, &[&why, &s.without]),
        _ => larp_core::i18n::lookup(key).unwrap_or(english).to_owned(),
    }
}

/// The render targets of the title's G-buffer pass, by their view formats
/// (DXGI), and whether it binds a depth target: what a bind must match to
/// be taken for it.
pub(crate) struct PassShape {
    pub(crate) formats: [u32; 6],
    pub(crate) depth: bool,
}

const RGBA8: u32 = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
const RGBA8_SRGB: u32 = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB.0 as u32;
const RG16F: u32 = DXGI_FORMAT_R16G16_FLOAT.0 as u32;

/// The title's G-buffer pass: six targets, R8G8B8A8_UNORM_SRGB (29), three
/// R8G8B8A8_UNORM (28), R16G16_FLOAT (34), R8G8B8A8_UNORM (28), and a
/// depth target. The guides read three:
///
/// - [`ALBEDO`]: the diffuse albedo, sRGB-encoded (its sRGB view reads it
///   linear).
/// - [`NORMALS`]: `.r` the gloss (1 - perceptual roughness), `.gba` the
///   world-space normal in 24 octahedral bits.
/// - [`SPECULAR`]: the specular F0 per channel, stored as `x`, read as
///   `x² (2 - x²)`.
///
/// The decoding (`convert`) is the inverse of the title's encoding, in the
/// title's arithmetic (`docs/agents/shaders.md`).
pub(crate) const PASS: PassShape = PassShape {
    formats: [RGBA8_SRGB, RGBA8, RGBA8, RGBA8, RG16F, RGBA8],
    depth: true,
};
const _: () = assert!(PASS.formats[0] == 29 && PASS.formats[1] == 28 && PASS.formats[4] == 34);

/// The pass's targets the guides are made from, in the order of the
/// conversion's reads (t0, t1, t2).
const ALBEDO: usize = 0;
const NORMALS: usize = 1;
const SPECULAR: usize = 2;

/// Frames a drawn G-buffer pass stays usable for: the pass and the
/// upscaler's dispatch share a frame, and two absorb frame generation's
/// overlap of one frame's recording with the next. As far apart, the guides
/// converted for one frame stand in for another's ([`earlier_guides`]).
const FRESH_FRAMES: u64 = 2;

/// The legacy state of a read by a compute shader
/// (`D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`).
const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;

/// Why a frame went without ray reconstruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// No G-buffer pass in the list or in one submitted before it (loading
    /// screens and menus: not said).
    NoGbuffer,
    /// The last G-buffer pass is more than [`FRESH_FRAMES`] away from the
    /// dispatch's frame.
    Stale,
    /// A target is not at the render size.
    Size,
    /// A target's title texture is gone or stands for another host texture.
    Reused,
    /// A target's memory was given to another texture, as the list that
    /// drew the pass and dispatches has it. (For another list's pass that is
    /// known only at the submission: [`Place::PreludeGivenAway`].)
    Aliased,
    /// A target lies in the alias pool and an aliasing barrier with a NULL
    /// side, which may hand over any of the pool's memory, came after the
    /// pass.
    AliasedWildcard,
    /// A target is in no known layout, in one a compute shader cannot read
    /// it from, or used by the list in a way that leaves neither the list nor
    /// its submission a place to convert it ([`Place`]).
    Layout,
    /// The dispatch is in a list of one of the title's compute queues, whose
    /// work may run beside the graphics queue's: the guides are written on
    /// one queue only.
    Queue,
    /// The conversion pass or its guides could not be made, or a target
    /// takes no view it can be read through.
    Conversion,
    /// The card has no room for the guides.
    Budget,
    /// Every slot of the conversion's views is held by a list in flight.
    RingFull,
    /// NGX refused the feature.
    Refused,
    /// NGX's evaluation failed.
    Evaluate,
    /// Turned off or stopped since the dispatch began.
    Stopped,
}

impl Fallback {
    const ALL: [Fallback; 14] = [
        Fallback::NoGbuffer,
        Fallback::Stale,
        Fallback::Size,
        Fallback::Reused,
        Fallback::Aliased,
        Fallback::AliasedWildcard,
        Fallback::Layout,
        Fallback::Queue,
        Fallback::Conversion,
        Fallback::Budget,
        Fallback::RingFull,
        Fallback::Refused,
        Fallback::Evaluate,
        Fallback::Stopped,
    ];
    const COUNT: usize = Self::ALL.len();

    /// Its words on the report line and in its warning.
    fn label(self) -> &'static str {
        match self {
            Fallback::NoGbuffer => "no G-buffer pass",
            Fallback::Stale => "G-buffer pass of another frame",
            Fallback::Size => "G-buffer not at the render size",
            Fallback::Reused => "G-buffer target reused",
            Fallback::Aliased => "G-buffer target aliased",
            Fallback::AliasedWildcard => "G-buffer target aliased by a barrier with a NULL side",
            Fallback::Layout => "G-buffer target in no readable layout",
            Fallback::Queue => "dispatch not on the graphics queue",
            Fallback::Conversion => "guides not made",
            Fallback::Budget => "no video memory for the guides",
            Fallback::RingFull => "guide views all in flight",
            Fallback::Refused => "NGX refused the feature",
            Fallback::Evaluate => "NGX evaluation failed",
            Fallback::Stopped => "turned off meanwhile",
        }
    }

    /// The text key of its words for the player ([`status`]); the log has
    /// the exact ones ([`Self::label`]).
    fn told(self) -> &'static str {
        match self {
            Fallback::NoGbuffer => "status.rr_why_no_scene",
            Fallback::Stale
            | Fallback::Size
            | Fallback::Reused
            | Fallback::Aliased
            | Fallback::AliasedWildcard
            | Fallback::Layout
            | Fallback::Queue
            | Fallback::RingFull => "status.rr_why_unreadable",
            Fallback::Budget => "status.rr_why_memory",
            Fallback::Refused => "status.rr_why_refused",
            Fallback::Conversion | Fallback::Evaluate | Fallback::Stopped => "status.rr_why_failed",
        }
    }

    /// Its place in [`Fallback::ALL`] and the counters.
    fn index(self) -> usize {
        self as usize
    }

    /// Whether the guides of a frame next to this one may stand in for its
    /// own ([`earlier_guides`]): its G-buffer pass was drawn but cannot be
    /// read at this dispatch, which lasts a frame or two. Not for a frame
    /// with no G-buffer (a menu), at another size, on a compute queue, with
    /// no room on the card, or where NGX or ray reconstruction itself is
    /// the cause.
    fn earlier_guides_stand_in(self) -> bool {
        matches!(
            self,
            Fallback::Stale
                | Fallback::Reused
                | Fallback::Aliased
                | Fallback::AliasedWildcard
                | Fallback::Layout
                | Fallback::RingFull
        )
    }
}

impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

const _: () = assert!(Fallback::COUNT <= u32::BITS as usize);

/// Totals since the start, in every build: each line that says them keeps
/// what it said last ([`Since`]).
static FELL_BACK: [AtomicU64; Fallback::COUNT] = [const { AtomicU64::new(0) }; Fallback::COUNT];
// Statistics only. Relaxed loads and increments publish no guide state.
static WATER_APPLIED: AtomicU64 = AtomicU64::new(0);
static WATER_REFUSED: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static PRELUDES_SKIPPED: AtomicU64 = AtomicU64::new(0);
/// Evaluations that started the history again only because a prelude of the
/// feature still waited ([`HistoryToken::evaluates`]).
static RESET_BESIDE_PRELUDE: AtomicU64 = AtomicU64::new(0);
static STOOD_IN: [AtomicU64; Fallback::COUNT] = [const { AtomicU64::new(0) }; Fallback::COUNT];
/// Frames whose conversion was left to their list's submission for a target
/// given away ([`Place::PreludeGivenAway`]), counted at the recording as the
/// frames with it are; one whose submission then reads nothing is among the
/// preludes skipped too.
static LEFT_GIVEN_AWAY: AtomicU64 = AtomicU64::new(0);
#[cfg(any(feature = "diagnostics", test))]
static KEPT_PAST_NULL_BARRIER: AtomicU64 = AtomicU64::new(0);
/// The reasons said, a bit each by [`Fallback::index`].
static WARNED: AtomicU32 = AtomicU32::new(0);
/// The reasons said for which a frame next to it gave a frame its guides
/// ([`earlier_guides`]), a bit each by [`Fallback::index`].
static SAID_STOOD_IN: AtomicU32 = AtomicU32::new(0);

/// A frame went without ray reconstruction, for `why`: counted, and said
/// once a reason but for [`Fallback::NoGbuffer`].
pub(crate) fn fell_back(why: Fallback) {
    let idx = why.index();
    FELL_BACK[idx].fetch_add(1, Relaxed);
    frame_told(true);
    LAST_WHY.store(idx as u32 + 1, Relaxed);
    if FALLBACK_STREAK.fetch_add(1, Relaxed).saturating_add(1) >= WAITING_AFTER {
        ACTIVE_RUNNING.store(false, Relaxed);
        say_running(false, why.label(), crate::host::now_ms());
    }
    if why != Fallback::NoGbuffer && WARNED.fetch_or(1 << idx, Relaxed) & (1 << idx) == 0 {
        tracing::warn!(
            "ray reconstruction: a frame went without it, with super resolution in its place: {} (said once)",
            why.label()
        );
    }
}

/// A frame's place in [`LATELY`].
fn frame_told(without: bool) {
    let _ = LATELY.fetch_update(Relaxed, Relaxed, |bits| Some(bits << 1 | u64::from(without)));
}

/// A check kept a pass although an aliasing barrier with a NULL side came
/// after it, none of its targets lying in the alias pool
/// ([`gbuffer::alias_check`]).
#[cfg(any(feature = "diagnostics", test))]
fn kept_past_null_barrier() {
    KEPT_PAST_NULL_BARRIER.fetch_add(1, Relaxed);
}

/// A frame was upscaled with ray reconstruction.
pub(crate) fn note_used() {
    USED.fetch_add(1, Relaxed);
    frame_told(false);
    EVAL_FAIL_STREAK.store(0, Relaxed);
    FALLBACK_STREAK.store(0, Relaxed);
    ACTIVE_RUNNING.store(true, Relaxed);
    // Not for the frame of a dispatch that began before it was turned off:
    // no later one would take the line back.
    if active() {
        say_running(true, "", crate::host::now_ms());
    }
}

/// A conversion left to its list's submission ([`Place::Prelude`]) could not
/// read a G-buffer, for `why`: that frame is upscaled with neutral guide
/// defaults (or, if even command-list creation failed, prior guide contents).
/// Marks only `history` (the owning RR feature's token) so its next recorded
/// evaluation restarts history without affecting any other RR context.
pub(crate) fn prelude_skipped(history: &HistoryToken, why: std::fmt::Arguments<'_>) {
    PRELUDES_SKIPPED.fetch_add(1, Relaxed);
    history.mark_dirty();
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            "ray reconstruction: a frame's guides were not made from its G-buffer at its submission, so the history \
             starts again behind it: {why} (said once)"
        );
    }
}

/// NGX's evaluation failed ([`Fallback::Evaluate`], counted here): whether
/// ray reconstruction is stopped, by the [`GIVE_UP_AFTER`]th in a row, until
/// [`start_again`]. The guides go then; the caller lets its feature go.
pub(crate) fn evaluation_failed() -> bool {
    fell_back(Fallback::Evaluate);
    if EVAL_FAIL_STREAK.fetch_add(1, Relaxed).saturating_add(1) < GIVE_UP_AFTER {
        return false;
    }
    if STOPPED_AFTER_FAILURES.swap(true, Relaxed) {
        return true;
    }
    refresh();
    forget();
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            "ray reconstruction: stopped after {GIVE_UP_AFTER} failed evaluations in a row, super resolution \
             answers; turning it off and on, another size or another upscaler tries it again (said once)"
        );
    }
    true
}

/// Forgets the G-buffer passes found: all of them for `None`, else those
/// drawn before frame `keep`.
pub(crate) fn reset_guides(keep: Option<u64>) {
    water::release();
    gbuffer::reset(keep);
    // Nor do guides converted from them stand in ([`earlier_guides`]).
    convert::cut(keep);
}

/// Expire idle water textures even if the title no longer dispatches DLSS.
pub(crate) fn tick(frame: u64) {
    if active() && water::enabled() {
        water::tick(frame);
    }
}

/// Lets the guides go; lists that used them keep them until they have run.
pub(crate) fn release_targets() {
    water::release();
    convert::release_targets();
}

/// The counts' totals since the start, or the change between two of them.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Counts {
    used: u64,
    fell_back: [u64; Fallback::COUNT],
    no_camera: u64,
    preludes_skipped: u64,
    reset_beside_prelude: u64,
    water_applied: u64,
    water_refused: u64,
    left_given_away: u64,
    stood_in: [u64; Fallback::COUNT],
    #[cfg(any(feature = "diagnostics", test))]
    barriers: gbuffer::AliasingBarriers,
    #[cfg(any(feature = "diagnostics", test))]
    kept_past_null_barrier: u64,
}

impl Counts {
    const ZERO: Counts = Counts {
        used: 0,
        fell_back: [0; Fallback::COUNT],
        no_camera: 0,
        preludes_skipped: 0,
        reset_beside_prelude: 0,
        water_applied: 0,
        water_refused: 0,
        left_given_away: 0,
        stood_in: [0; Fallback::COUNT],
        #[cfg(any(feature = "diagnostics", test))]
        barriers: gbuffer::AliasingBarriers { null_side: 0, pooled: 0 },
        #[cfg(any(feature = "diagnostics", test))]
        kept_past_null_barrier: 0,
    };

    /// The totals since the start.
    fn now() -> Counts {
        Counts {
            used: USED.load(Relaxed),
            fell_back: std::array::from_fn(|i| FELL_BACK[i].load(Relaxed)),
            no_camera: NO_CAMERA.load(Relaxed),
            preludes_skipped: PRELUDES_SKIPPED.load(Relaxed),
            reset_beside_prelude: RESET_BESIDE_PRELUDE.load(Relaxed),
            water_applied: WATER_APPLIED.load(Relaxed),
            water_refused: WATER_REFUSED.load(Relaxed),
            left_given_away: LEFT_GIVEN_AWAY.load(Relaxed),
            stood_in: std::array::from_fn(|i| STOOD_IN[i].load(Relaxed)),
            #[cfg(any(feature = "diagnostics", test))]
            barriers: gbuffer::aliasing_barriers(),
            #[cfg(any(feature = "diagnostics", test))]
            kept_past_null_barrier: KEPT_PAST_NULL_BARRIER.load(Relaxed),
        }
    }

    /// The change from the `earlier` totals to these.
    fn since(&self, earlier: &Counts) -> Counts {
        Counts {
            used: self.used.wrapping_sub(earlier.used),
            fell_back: std::array::from_fn(|i| {
                self.fell_back[i].wrapping_sub(earlier.fell_back[i])
            }),
            no_camera: self.no_camera.wrapping_sub(earlier.no_camera),
            preludes_skipped: self.preludes_skipped.wrapping_sub(earlier.preludes_skipped),
            reset_beside_prelude: self.reset_beside_prelude.wrapping_sub(earlier.reset_beside_prelude),
            water_applied: self.water_applied.wrapping_sub(earlier.water_applied),
            water_refused: self.water_refused.wrapping_sub(earlier.water_refused),
            left_given_away: self.left_given_away.wrapping_sub(earlier.left_given_away),
            stood_in: std::array::from_fn(|i| {
                self.stood_in[i].wrapping_sub(earlier.stood_in[i])
            }),
            #[cfg(any(feature = "diagnostics", test))]
            barriers: gbuffer::AliasingBarriers {
                null_side: self.barriers.null_side.wrapping_sub(earlier.barriers.null_side),
                pooled: self.barriers.pooled.wrapping_sub(earlier.barriers.pooled),
            },
            #[cfg(any(feature = "diagnostics", test))]
            kept_past_null_barrier: self.kept_past_null_barrier.wrapping_sub(earlier.kept_past_null_barrier),
        }
    }
}

/// The totals one line said last, so that it says the change since: each
/// line has its own, and all read the same totals.
struct Since(Mutex<Counts>);

impl Since {
    const fn new() -> Since {
        Since(Mutex::new(Counts::ZERO))
    }

    /// The change since the last call, whose totals this call's become.
    fn take(&self) -> Counts {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Counts::now();
        let change = now.since(&last);
        *last = now;
        change
    }
}

/// Ray reconstruction's line for the session watch's minute
/// (`crate::sessionwatch`), with the counts since its last line: none while
/// it is not asked for, or when nothing was counted.
pub(crate) fn minute_line() -> Option<String> {
    static SAID: Since = Since::new();
    minute_text(asked(), &SAID.take())
}

fn minute_text(asked: bool, c: &Counts) -> Option<String> {
    if !asked || *c == Counts::ZERO {
        return None;
    }
    let mut line = String::from("ray reconstruction: since the last line ");
    write_counts(&mut line, c);
    Some(line)
}

/// Appends ray reconstruction's part of the report line to `line`, with the
/// counts since the last call: nothing while it is not asked for and has
/// nothing to count.
#[cfg(any(feature = "diagnostics", test))]
pub(crate) fn report_into(line: &mut String) {
    static REPORTED: Since = Since::new();
    write_report(line, asked(), &REPORTED.take());
}

#[cfg(any(feature = "diagnostics", test))]
fn write_report(line: &mut String, asked: bool, c: &Counts) {
    if !asked && *c == Counts::ZERO {
        return;
    }
    if !line.is_empty() {
        line.push_str("; ");
    }
    line.push_str("ray reconstruction: ");
    write_counts(line, c);
}

/// The counts `c`, the frames with it first and then only those counted.
fn write_counts(line: &mut String, c: &Counts) {
    // Writing to a String cannot fail.
    let _ = write!(line, "{} frames with it", c.used);
    let mut first = true;
    for (why, &n) in Fallback::ALL.iter().zip(&c.fell_back) {
        if n == 0 {
            continue;
        }
        line.push_str(if first { ", without it: " } else { ", " });
        first = false;
        let _ = write!(line, "{} {n} frames", why.label());
    }
    let mut first = true;
    for (why, &n) in Fallback::ALL.iter().zip(&c.stood_in) {
        if n == 0 {
            continue;
        }
        line.push_str(if first {
            ", with the guides of a frame next to them: "
        } else {
            ", "
        });
        first = false;
        let _ = write!(line, "{} {n} frames", why.label());
    }
    if c.no_camera != 0 {
        let _ = write!(line, ", {} frames without the camera", c.no_camera);
    }
    if c.preludes_skipped != 0 {
        let _ = write!(
            line,
            ", {} frames without guides of their own",
            c.preludes_skipped
        );
    }
    if c.reset_beside_prelude != 0 {
        let _ = write!(
            line,
            ", {} frames that started the history again beside a list not submitted yet",
            c.reset_beside_prelude
        );
    }
    if c.water_applied != 0 {
        let _ = write!(line, ", water applied {} frames", c.water_applied);
    }
    if c.water_refused != 0 {
        let _ = write!(line, ", water refused {} frames", c.water_refused);
    }
    if c.left_given_away != 0 {
        let _ = write!(
            line,
            ", {} frames left to their submission for a target given away",
            c.left_given_away
        );
    }
    #[cfg(any(feature = "diagnostics", test))]
    if c.barriers.any() {
        let _ = write!(
            line,
            ", aliasing barriers: {} with a NULL side, {} naming pooled textures",
            c.barriers.null_side, c.barriers.pooled
        );
    }
    #[cfg(any(feature = "diagnostics", test))]
    if c.kept_past_null_barrier != 0 {
        let _ = write!(
            line,
            ", {} checks kept a pass past a NULL-side barrier (no target in the pool)",
            c.kept_past_null_barrier
        );
    }
}

/// The guides of a frame, at the render size, in the common layout once
/// the list has run to the conversion.
pub(crate) struct Guides {
    /// Converted for this frame. Those of a frame next to it
    /// ([`earlier_guides`]) are only read: no pass of this frame may write
    /// into them.
    pub(crate) own: bool,
    pub(crate) diffuse_albedo: ID3D12Resource,
    pub(crate) specular_albedo: ID3D12Resource,
    pub(crate) normals_roughness: ID3D12Resource,
    pub(crate) specular_hit_distance: Option<ID3D12Resource>,
}

/// What ray reconstruction keeps of one recording of a host list
/// Conversion state recorded on an [`OnList`].
const CONVERSION_NONE: u8 = 0;
const CONVERSION_INLINE: u8 = 1;
const CONVERSION_PRELUDE: u8 = 2;
/// None of its own: the list reads the guides as a frame next to its own
/// left them ([`earlier_guides`]).
const CONVERSION_EARLIER: u8 = 3;

/// (`HostList::rr`): gone with the recording, whether it ran or not.
#[derive(Default)]
pub(crate) struct OnList {
    /// The title's list it records for is one of the graphics queue's: the
    /// only ones that feed the guides or read them. Host lists are reused
    /// between title lists of every type, so each recording says it.
    graphics: AtomicBool,
    /// `gbuffer` holds something: a submission of any other list reads this
    /// alone.
    noted: AtomicBool,
    gbuffer: Mutex<gbuffer::OnList>,
    water_noted: AtomicBool,
    water_producer: Mutex<Option<Arc<water::Producer>>>,
    water_written: AtomicBool,
    /// `hits` holds reflection tile snapshots recorded on this list, published
    /// into `hit::submitted` only when this list is submitted.
    hit_noted: AtomicBool,
    hits: Mutex<Vec<hit::Route>>,
    /// Whether the list holds a conversion, and where it runs
    /// (`CONVERSION_*`): recorded in the list (`CONVERSION_INLINE`) or left to
    /// its submission (`CONVERSION_PRELUDE`); or reads the guides with none
    /// of its own (`CONVERSION_EARLIER`).
    conversion: AtomicU8,
    /// The last one recorded in the list, for its submission
    /// ([`OnList::guides_submitted`]).
    inline: Mutex<Option<convert::Conversion>>,
    /// The one left to its submission, which may run it more than once: it
    /// stays until the recording goes.
    prelude: Mutex<Option<Arc<Prelude>>>,
    /// The reads of a frame's guides next to its own, until the submission.
    earlier: Mutex<Vec<convert::Claim>>,
}

impl OnList {
    /// The host list records for a title list of type `kind` from here on.
    pub(crate) fn records_for(&self, kind: u32) {
        self.graphics.store(on_graphics_queue(Some(kind)), Relaxed);
    }

    /// The list, in its recording `recording_id`, drew into `pass` in
    /// `frame`: its own latest pass of that size, and every list's once it is
    /// submitted ([`gbuffer::submitted`]).
    pub(crate) fn note_gbuffer(
        &self,
        pass: gbuffer::GbufferCandidate,
        frame: u64,
        recording_id: u64,
    ) {
        if self.graphics.load(Relaxed) {
            self.noting().drew(pass, frame, recording_id);
        }
    }

    pub(crate) fn is_graphics(&self) -> bool {
        self.graphics.load(Relaxed)
    }

    /// A pooled aliasing barrier can invalidate a pass recorded on any queue.
    pub(crate) fn note_aliasing_barrier(
        &self,
        before: Option<Arc<crate::resource::HostTexture>>,
        after: Option<Arc<crate::resource::HostTexture>>,
        wildcard: bool,
    ) {
        if !active() || !(wildcard || before.is_some() || after.is_some()) {
            return;
        }
        #[cfg(any(feature = "diagnostics", test))]
        {
            static SAID: AtomicU32 = AtomicU32::new(0);
            let (kind, what) = if wildcard {
                (
                    1,
                    "with a NULL side, which retire the passes drawn into pooled textures before them",
                )
            } else {
                (2, "naming pooled textures")
            };
            if SAID.load(Relaxed) & kind == 0 && SAID.fetch_or(kind, Relaxed) & kind == 0 {
                tracing::debug!(
                    "ray reconstruction: the title records aliasing barriers {what} (said once)"
                );
            }
        }
        // Not `noting`: the water's capture is a copy the list made before, which
        // no barrier of the title's takes back.
        self.noted.store(true, Relaxed);
        self.events().aliasing_barrier(before, after, wildcard);
    }

    /// Whether a pass drawn on this list is still the active alias occupant;
    /// Err: why not ([`gbuffer::OnList::alias_check_here`]).
    pub(crate) fn alias_check_here(&self, bound: &gbuffer::Bound) -> Result<(), Fallback> {
        self.events().alias_check_here(bound)
    }

    /// The list bound the pass without a target it needs: no pass drawn
    /// before this point is the latest for `what`.
    pub(crate) fn forget_gbuffer(&self, what: &gbuffer::Forgotten) {
        if self.graphics.load(Relaxed) {
            self.noting().forget(what);
        }
    }

    fn noting(&self) -> std::sync::MutexGuard<'_, gbuffer::OnList> {
        // A later draw or incomplete bind can reuse both the targets and
        // depth of a different view. Retire the capture once, before the
        // new event replaces the recording's previous G-buffer.
        if self.water_noted.load(Relaxed) {
            self.water_noted.store(false, Relaxed);
            if let Some(producer) = self.water_producer.lock().unwrap_or_else(|e| e.into_inner()).take() {
                producer.supersede();
            }
        }
        self.noted.store(true, Relaxed);
        self.events()
    }

    fn events(&self) -> std::sync::MutexGuard<'_, gbuffer::OnList> {
        self.gbuffer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The pass the list itself drew at `render` pixels.
    pub(crate) fn own_gbuffer(&self, render: [u32; 2]) -> Option<gbuffer::Bound> {
        if !self.noted.load(Relaxed) {
            return None;
        }
        self.events().own(render)
    }

    /// Whether the list bound the pass at `render` pixels without a target:
    /// an earlier list's is not its latest then.
    fn forgot_gbuffer(&self, render: [u32; 2]) -> bool {
        self.noted.load(Relaxed) && self.events().forgot(render)
    }

    /// What the list did to the pass, for its submission. It stays on the
    /// list: one named twice in a submission draws its passes twice.
    pub(crate) fn gbuffer_events(&self) -> Option<gbuffer::OnList> {
        self.noted.load(Relaxed).then(|| self.events().clone())
    }

    /// What the list did to the pass, taken off it.
    pub(crate) fn take_gbuffer(&self) -> Option<gbuffer::OnList> {
        if !self.noted.load(Relaxed) {
            return None;
        }
        self.noted.store(false, Relaxed);
        Some(std::mem::take(&mut *self.events()))
    }

    /// Whether the list reads ray reconstruction's shared guides: through a
    /// conversion of its own (inline or prelude), or as a frame next to its
    /// own left them.
    pub(crate) fn uses_guides(&self) -> bool {
        self.conversion.load(Relaxed) != CONVERSION_NONE
    }

    /// Whether the list itself records the conversion inline (and therefore
    /// issues enhanced barriers on the shared guides).
    pub(crate) fn has_inline_conversion(&self) -> bool {
        self.conversion.load(Relaxed) == CONVERSION_INLINE || self.water_written.load(Relaxed)
    }

    fn note_inline_conversion(&self, conversion: convert::Conversion) {
        // Its last release is host calls: none under the lock.
        let old = self.recorded().replace(conversion);
        drop(old);
        self.conversion.store(CONVERSION_INLINE, Relaxed);
    }

    /// The list goes to the card, each time it does: from here on the guides
    /// hold what it converts itself, if it does.
    ///
    /// What it reads of them with no conversion of its own is settled too:
    /// the conversions submitted from here on run behind it.
    pub(crate) fn guides_submitted(&self) {
        if self.uses_guides() {
            self.earlier.lock().unwrap_or_else(|e| e.into_inner()).iter().for_each(convert::Claim::submitted);
        }
        if self.has_inline_conversion()
            && let Some(conversion) = &*self.recorded()
        {
            conversion.submitted(true);
        }
    }

    fn recorded(&self) -> std::sync::MutexGuard<'_, Option<convert::Conversion>> {
        self.inline.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list holds `claim` on what it reads until it is submitted.
    fn hold_earlier(&self, claim: convert::Claim) {
        self.earlier.lock().unwrap_or_else(|e| e.into_inner()).push(claim);
    }

    /// The list reads the guides as they are, with no conversion of its own
    /// behind it: a list that holds one keeps its state.
    fn note_earlier_guides(&self) {
        let _ =
            self.conversion
                .compare_exchange(CONVERSION_NONE, CONVERSION_EARLIER, Relaxed, Relaxed);
    }

    fn set_prelude(&self, prelude: Prelude) {
        *self.left() = Some(Arc::new(prelude));
        self.conversion.store(CONVERSION_PRELUDE, Release);
    }

    /// The conversion left to the list's submission.
    pub(crate) fn prelude(&self) -> Option<Arc<Prelude>> {
        if self.conversion.load(Acquire) != CONVERSION_PRELUDE {
            return None;
        }
        self.left().clone()
    }

    fn left(&self) -> std::sync::MutexGuard<'_, Option<Arc<Prelude>>> {
        self.prelude.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the list must run for what it holds of ray reconstruction's.
    pub(crate) fn has_work(&self) -> bool {
        self.noted.load(Relaxed) || self.hit_noted.load(Relaxed) || self.water_noted.load(Relaxed) || self.uses_guides()
    }

    /// Publishes water only when its recording reaches the graphics queue.
    pub(crate) fn submit_water(&self, recording: u64) {
        if self.water_noted.load(Relaxed) {
            if let Some(producer) = self.water_producer.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                producer.submit();
            }
            water::submitted(recording);
        }
    }

    /// The recording goes, and what it did to the pass and left to its
    /// submission with it: not submitted, it is no other list's.
    pub(crate) fn note_hit(&self, route: hit::Route) {
        if self.graphics.load(Relaxed) {
            self.hits.lock().unwrap_or_else(|e| e.into_inner()).push(route);
            self.hit_noted.store(true, Release);
        }
    }

    pub(crate) fn hit_events(&self) -> Option<Vec<hit::Route>> {
        self.hit_noted
            .load(Acquire)
            .then(|| self.hits.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub(crate) fn take_hits(&self) {
        if self.hit_noted.swap(false, Relaxed) {
            self.hits.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    fn own_hit_tile(&self, frame: u64, render: [u32; 2]) -> Option<hit::HitTile> {
        if !self.hit_noted.load(Relaxed) {
            return None;
        }
        let guard = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        hit::take_from_slice(&guard, frame, render, None)
    }

    pub(crate) fn clear(&self) {
        self.graphics.store(false, Relaxed);
        self.take_gbuffer();
        if self.water_noted.swap(false, Relaxed) {
            self.water_producer.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        self.water_written.store(false, Relaxed);
        self.take_hits();
        // Its last release is host calls: none under the lock.
        let left = self.left().take();
        drop(left);
        let recorded = self.recorded().take();
        drop(recorded);
        self.earlier.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.conversion.store(CONVERSION_NONE, Relaxed);
    }
}

/// What [`preflight`] found for a frame, for [`gather`] in the same list:
/// the pass, its three targets, held, and how each is read.
pub(crate) struct Sources {
    hit_room: Option<u64>,
    bound: gbuffer::Bound,
    held: [HeldTexture; gbuffer::READ],
    reads: convert::Reads,
    render: [u32; 2],
    frame: u64,
    /// The list that dispatches drew the pass.
    drawn_here: bool,
}

/// Whether a list of the title's of type `kind` may write the guides. Only
/// its graphics queue's: the guides are the same three textures from frame
/// to frame, and nothing orders a compute queue's lists against that
/// queue's. (The host's lists are of one type for both its queues, so the
/// title's list says it, not the host's.)
fn on_graphics_queue(kind: Option<u32>) -> bool {
    crate::queues::direct_recording(kind)
}

/// Whether a pass drawn in frame `drawn` may feed a dispatch of frame `now`.
fn fresh(drawn: u64, now: u64) -> bool {
    now.checked_sub(drawn)
        .is_some_and(|age| age <= FRESH_FRAMES)
}

/// What a target's host texture is, as far as it decides whether it is read.
#[derive(Clone, Copy)]
struct Facts {
    host: usize,
    size: [u32; 2],
    mip_levels: u16,
    deny_shader_resource: bool,
}

/// Whether the texture a title target now stands for (`now`) is the one it
/// was bound as (`bound`) and one that can be read at `render` pixels.
fn usable(bound: &gbuffer::Target, now: Facts, render: [u32; 2]) -> Result<(), Fallback> {
    if now.host != bound.host {
        return Err(Fallback::Reused);
    }
    if now.deny_shader_resource || now.mip_levels == 0 {
        return Err(Fallback::Conversion);
    }
    if now.size != render {
        return Err(Fallback::Size);
    }
    Ok(())
}

/// The host texture of the pass's target `target`, held, where it still
/// stands for the title texture it did at the bind.
fn hold(target: &gbuffer::Target, render: [u32; 2]) -> Result<HeldTexture, Fallback> {
    let held = crate::resource::held_texture(target.title).ok_or(Fallback::Reused)?;
    if held.host.id() != target.host_id {
        return Err(Fallback::Reused);
    }
    let now = Facts {
        host: held.resource.as_raw() as usize,
        size: [held.width, held.height],
        mip_levels: held.mip_levels,
        deny_shader_resource: held.deny_shader_resource,
    };
    usable(target, now, render).map(|()| held)
}

/// The format of the view a target of view format `rendered` is read
/// through, by what its texture takes (`allows`), and whether the values
/// read are still sRGB-encoded.
fn read_format(rendered: u32, allows: impl Fn(u32) -> bool) -> Result<(u32, bool), Fallback> {
    if allows(rendered) {
        return Ok((rendered, false));
    }
    if rendered == RGBA8_SRGB && allows(RGBA8) {
        return Ok((RGBA8, true));
    }
    Err(Fallback::Conversion)
}

/// The pass's targets `targets`, held, and how a conversion at `render`
/// pixels reads them. Err where one no longer stands for the texture it was
/// bound as, or cannot be read.
fn readable(
    targets: &[gbuffer::Target; gbuffer::READ],
    render: [u32; 2],
) -> Result<([HeldTexture; gbuffer::READ], convert::Reads), Fallback> {
    let [albedo, normals, specular] = targets;
    let held = [
        hold(albedo, render)?,
        hold(normals, render)?,
        hold(specular, render)?,
    ];
    let view = |i: usize| {
        let (format, encoded) = read_format(targets[i].format, |f| held[i].allows_srv_format(f))?;
        Ok((
            convert::read_view(&held[i].resource, format, render)?,
            encoded,
        ))
    };
    let (albedo, decode_srgb) = view(ALBEDO)?;
    let reads = convert::Reads {
        textures: held.each_ref().map(|h| h.host.clone()),
        views: [albedo, view(NORMALS)?.0, view(SPECULAR)?.0],
        decode_srgb,
        hit: None,
    };
    Ok((held, reads))
}

/// What a dispatch's list and those submitted so far say of one target's
/// first level.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// The title has it in its alias pool, whether or not the host's copy
    /// shares memory there.
    alias: bool,
    /// Its layout by the list's own barriers so far.
    own: Option<u32>,
    /// The list writes it.
    written: bool,
    /// Its layout by the lists submitted so far.
    submitted: Option<u32>,
}

impl Seen {
    fn of(list: &HostList, h: &HeldTexture) -> Seen {
        Seen {
            alias: h.alias,
            own: list.own_layout_of(&h.host, 0),
            written: list.writes(&h.host),
            submitted: h.host.layout_of(0),
        }
    }

    /// A missing transition is not evidence of a layout. The only implicit
    /// RENDER_TARGET case is a write recorded by this list in `place`.
    fn known(self, layout: Option<u32>) -> Result<u32, Fallback> {
        layout
            .filter(|&l| l != LAYOUT_UNDEFINED)
            .ok_or(if self.alias {
                Fallback::Aliased
            } else {
                Fallback::Layout
            })
    }
}

/// Where a frame's conversion goes (module comment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Into the dispatch's list, with the layout each target is moved from
    /// for the read and back to, `None` where it is read in the one it is in.
    Inline([Option<u32>; gbuffer::READ]),
    /// Into a list that runs just ahead of the dispatch's, recorded at its
    /// submission.
    Prelude,
    /// As [`Place::Prelude`], for a pass with a target the lists submitted so
    /// far left in no layout, its memory the alias pool's, or gave to another
    /// texture by an aliasing barrier since an earlier frame drew it: whether a list
    /// still to be submitted ahead of the dispatch's draws it again is known
    /// at the submission alone, where [`settle`] reads the layout it is in
    /// then and refuses it in none.
    PreludeGivenAway,
}

/// Where the conversion of the targets `seen` goes, for a dispatch whose list
/// drew the pass (`drawn_here`) or not and reads the guides already
/// (`read_guides`, [`OnList::uses_guides`]) or not.
///
/// Inline conversion is allowed **only** when `drawn_here` is true: this list
/// itself drew the G-buffer pass, so no sibling list submitted ahead of it
/// can replace which pass is latest. Allowing inline conversion for an
/// externally sourced pass (`!drawn_here`) even when every target has a local
/// barrier would bake stale descriptors for pass A inline and bypass
/// submission-time reconciliation ([`settle`]) if a sibling list drawing
/// pass B is submitted ahead of this dispatch list.
///
/// A barrier names the layout a texture is in, so when `drawn_here` is true
/// each target uses its own local barrier layout or `LAYOUT_RENDER_TARGET`
/// (which drawing into it guarantees).
///
/// The guides are one set of textures written through enhanced barriers and
/// read by NGX through legacy implicit promotion from `COMMON`, which decays
/// back to `COMMON` only at the end of an `ExecuteCommandLists` call. One
/// command list therefore holds at most one conversion (inline or prelude),
/// and none behind a read of the guides without one ([`earlier_guides`]).
///
/// For an externally sourced pass (`!drawn_here`), the submission knows every
/// layout ahead of the list but none inside it, so [`Place::Prelude`] is used
/// only when the list neither moved nor wrote any of the targets; otherwise
/// we conservatively fall back to DLSS SR (`Err(Fallback::Layout)`). A
/// target given away is no refusal there ([`Place::PreludeGivenAway`]); every
/// other target must still be one a compute shader's read can be had from.
fn place(
    drawn_here: bool,
    read_guides: bool,
    seen: [Seen; gbuffer::READ],
) -> Result<Place, Fallback> {
    if read_guides {
        return Err(Fallback::Layout);
    }
    let read = |layout| classify_compute_read(layout).ok_or(Fallback::Layout);
    if drawn_here {
        let mut from = [None; gbuffer::READ];
        for (s, from) in seen.into_iter().zip(&mut from) {
            let layout = match s.own {
                Some(own) => s.known(Some(own))?,
                None if s.written => LAYOUT_RENDER_TARGET,
                None => s.known(s.submitted)?,
            };
            *from = match read(layout)? {
                ReadBracket::AlreadyReadable => None,
                ReadBracket::Transition { before_layout, .. } => Some(before_layout),
            };
        }
        return Ok(Place::Inline(from));
    }
    if seen.iter().any(|s| s.own.is_some() || s.written) {
        return Err(Fallback::Layout);
    }
    // Every target is looked at: one given away may be left to the
    // submission, one the lists ahead left unreadable may not.
    let mut given_away = false;
    for s in seen {
        match s.known(s.submitted) {
            Ok(layout) => {
                read(layout)?;
            }
            Err(Fallback::Aliased) => given_away = true,
            Err(why) => return Err(why),
        }
    }
    Ok(if given_away {
        Place::PreludeGivenAway
    } else {
        Place::Prelude
    })
}

/// [`place`] for the targets `held` of the pass `bound` as `list` has them now, for a
/// dispatch of `frame`.
fn place_in(
    list: &HostList,
    bound: &gbuffer::Bound,
    held: &[HeldTexture; gbuffer::READ],
    drawn_here: bool,
    frame: u64,
) -> Result<Place, Fallback> {
    // Another list's pass is the latest submitted so far. One of an earlier frame that
    // a barrier has retired since is no refusal yet: the list that draws this frame's
    // may still wait to be submitted ahead, and [`settle`] takes the latest pass there,
    // refused if it is retired too. One of the dispatch's own frame is gone.
    let retired = if drawn_here {
        list.rr.alias_check_here(bound)?;
        false
    } else {
        match gbuffer::alias_check(bound) {
            Ok(()) => false,
            Err(why) if bound.frame >= frame => return Err(why),
            Err(_) => true,
        }
    };
    if !held
        .iter()
        .all(|h| crate::barriers::takes_compute_read(&h.host))
    {
        return Err(Fallback::Layout);
    }
    let seen = held.each_ref().map(|h| Seen::of(list, h));
    Ok(match place(drawn_here, list.rr.uses_guides(), seen)? {
        Place::Prelude if retired => Place::PreludeGivenAway,
        place => place,
    })
}

/// Whether the dispatch of `frame` at `render` pixels, recorded into `list`
/// (the host's list of a title list of type `kind`), can be given guides,
/// with `headroom` bytes of the card free (`crate::cardmem::headroom`, read
/// before the title's list was locked): asked before NGX's feature is made,
/// so a frame without a G-buffer makes none. Records nothing. Err: why the
/// frame goes without them, for the caller to count ([`fell_back`]).
pub(crate) fn preflight(
    list: &HostList,
    kind: Option<u32>,
    render: [u32; 2],
    frame: u64,
    headroom: Option<u64>,
) -> Result<Sources, Fallback> {
    if !active() {
        return Err(Fallback::Stopped);
    }
    // Menus and loading screens may never reach admission.
    convert::check_pressure(headroom, FALLBACK_STREAK.load(Relaxed));
    // The water's guides are optional: they go first, also while the others stay.
    if convert::under_pressure(headroom) {
        water::release();
    }
    if !on_graphics_queue(kind) {
        return Err(Fallback::Queue);
    }
    let own = list.rr.own_gbuffer(render);
    let drawn_here = own.is_some();
    let bound = match own {
        Some(bound) => bound,
        None if list.rr.forgot_gbuffer(render) => return Err(Fallback::NoGbuffer),
        None => gbuffer::latest_submitted_for(render).pass()?,
    };
    // Not [`fresh`], as in [`reconcile`]: both are the frames their lists were opened
    // in, and the one that drew the pass may be opened after the dispatch's.
    if bound.frame.abs_diff(frame) > FRESH_FRAMES {
        return Err(Fallback::Stale);
    }
    let (held, reads) = readable(&bound.targets, render)?;
    let as_ = match place_in(list, &bound, &held, drawn_here, frame)? {
        Place::Inline(_) => convert::Use::Convert,
        Place::Prelude | Place::PreludeGivenAway => convert::Use::ConvertOrClear,
    };
    let hit_room = convert::admit(render, headroom, frame, as_)?;
    Ok(Sources {
        hit_room,
        bound,
        held,
        reads,
        render,
        frame,
        drawn_here,
    })
}

/// Records into `list`, or leaves to its submission ([`Place`]), the
/// conversion of what [`preflight`] found for it into the guides, with the
/// dispatch's camera where it is known. `history` is the owning RR feature's
/// invalidation token, stored on any deferred [`Prelude`]. Err: why the frame
/// goes without them, for the caller to count ([`fell_back`]); nothing was
/// recorded then.
pub(crate) fn gather(
    list: &HostList,
    state: &mut crate::draw::State,
    sources: &Sources,
    view: Option<crate::dlssfg::DispatchView>,
    history: &HistoryToken,
) -> Result<Guides, Fallback> {
    // Worked out again: a submission of another list may have left a target
    // in no layout since the preflight.
    let place = place_in(list, &sources.bound, &sources.held, sources.drawn_here, sources.frame)?;
    for h in &sources.held {
        list.keep(&h.resource);
    }
    let camera = view.as_ref().map(convert::Camera::of);
    if camera.is_none() {
        // (The specular albedo is then made at one view angle for every pixel.)
        NO_CAMERA.fetch_add(1, Relaxed);
    }
    let mut reads = sources.reads.clone();
    // `gbuffer::Bound` does not carry the depth texture identity, so pass `None`
    // and rely on `hit` selection to fail closed if multiple depth surfaces or
    // routes exist for the same frame (e.g. a second view of the same size).
    let attach_hit = |list: &HostList, tile: hit::HitTile, target: &mut convert::Reads| {
        let [dist_tex, owners_tex] = &tile.pair.textures;
        if let Ok(distance_view) = convert::read_view(
            dist_tex,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16_FLOAT.0 as u32,
            tile.grid,
        ) && let Ok(owners_view) = convert::read_view(
            owners_tex,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT.0 as u32,
            tile.grid,
        ) {
            list.hold(Box::new(Arc::clone(&tile.pair)));
            target.hit = Some(convert::HitRead {
                distance: dist_tex.clone(),
                distance_view,
                owners: owners_tex.clone(),
                owners_view,
                half_res: tile.half_res,
            });
        }
    };
    let (guides, specular_hit_distance) = match place {
        Place::Inline(from) => {
            if let Some(tile) = list.rr.own_hit_tile(sources.frame, sources.render) {
                attach_hit(list, tile, &mut reads);
            }
            let mut brackets = convert::Brackets::default();
            for ((target, h), from) in sources.bound.targets.iter().zip(&sources.held).zip(from) {
                if let Some(layout) = from {
                    brackets.add(&h.host, layout)?;
                }
                list.uses(
                    target.title as crate::object::This,
                    &h.host,
                    NON_PIXEL_SHADER_RESOURCE,
                );
            }
            let pass = convert::Pass {
                hit_room: sources.hit_room,
                render: sources.render,
                frame: sources.frame,
                reads: &reads,
                camera,
            };
            let (guides, hit_out, conversion) = convert::record(list, state, &pass, &brackets)?;
            // Taken to another layout and back: no read of another queue's may
            // run beside it, though the list writes none of them.
            for (h, from) in sources.held.iter().zip(from) {
                if from.is_some() {
                    list.note_bracket(&h.host);
                }
            }
            list.rr.note_inline_conversion(conversion);
            (guides, hit_out)
        }
        Place::Prelude | Place::PreludeGivenAway => {
            // Asked for here, where the frame can still go without.
            if !list.has_rr_side() {
                return Err(Fallback::Conversion);
            }
            // Do NOT bake a potentially unsubmitted snapshot into `prelude.reads.hit`
            // at record time; `rr::settle` selects a submitted exact-frame snapshot
            // right before the prelude side-list executes.
            let want_hit = hit::has_route_for(sources.render, sources.frame);
            let pass = convert::Pass {
                hit_room: sources.hit_room,
                render: sources.render,
                frame: sources.frame,
                reads: &reads,
                camera,
            };
            let prelude = convert::ahead(list, &pass, sources.bound, history.clone(), want_hit)?;
            let guides = prelude.guides();
            let hit_out = if want_hit { prelude.hit_guide() } else { None };
            // (The targets are not named as a use of the list's: it is none,
            // and the layouts inside the list stay the title's.)
            list.rr.set_prelude(prelude);
            if place == Place::PreludeGivenAway {
                LEFT_GIVEN_AWAY.fetch_add(1, Relaxed);
            }
            (guides, hit_out)
        }
    };
    let [diffuse_albedo, specular_albedo, normals_roughness] = guides;
    Ok(Guides {
        own: true,
        diffuse_albedo,
        specular_albedo,
        normals_roughness,
        specular_hit_distance,
    })
}

/// The guides a frame next to the dispatch's left
/// ([`convert::converted_near`]), for a dispatch of `frame` at `render`
/// pixels in `list` (the host's list of a title list of type `kind`) that
/// cannot have its own for `why`, where they may stand in
/// ([`Fallback::earlier_guides_stand_in`]). `list` keeps them until it has
/// run, and holds no conversion behind this read ([`OnList::uses_guides`]).
/// Err: `why`, where none stand in, for the caller to count ([`fell_back`]).
/// Those given it counts too, once the feature is there ([`stood_in`]).
/// None stand in for a dispatch that carries the title's own reset
/// (`title_reset`): its history starts again anyway, and from the wrong view.
pub(crate) fn earlier_guides(
    list: &HostList,
    kind: Option<u32>,
    why: Fallback,
    render: [u32; 2],
    frame: u64,
    title_reset: bool,
) -> Result<Guides, Fallback> {
    if title_reset || !why.earlier_guides_stand_in() || !active() || !on_graphics_queue(kind) {
        return Err(why);
    }
    let ([diffuse_albedo, specular_albedo, normals_roughness], claim) =
        convert::converted_near(list, render, frame).ok_or(why)?;
    list.rr.hold_earlier(claim);
    list.rr.note_earlier_guides();
    Ok(Guides {
        own: false,
        diffuse_albedo,
        specular_albedo,
        normals_roughness,
        // Its own reflections are not matched to another frame's guides.
        specular_hit_distance: None,
    })
}

/// A frame was given the guides of a frame next to it, its own G-buffer not
/// readable for `why`: counted, and said once a reason.
pub(crate) fn stood_in(why: Fallback) {
    let idx = why.index();
    STOOD_IN[idx].fetch_add(1, Relaxed);
    if SAID_STOOD_IN.fetch_or(1 << idx, Relaxed) & (1 << idx) == 0 {
        tracing::info!(
            "ray reconstruction: a frame went with the guides of a frame next to it, its own G-buffer not readable: \
             {} (said once)",
            why.label()
        );
    }
}

/// The pass a conversion left to its submission reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Latest {
    /// The targets its recording found, drawn to since or not.
    Picked,
    /// Those of another pass, submitted since.
    Another(gbuffer::Bound),
}

/// Which pass a dispatch of `frame` reads whose recording found `picked`,
/// where `found` is the latest one submitted ahead of it. Err: none.
///
/// Not [`fresh`]: the title's lists are recorded side by side, so one
/// submitted ahead of the dispatch's may have drawn the pass in a frame the
/// layer counts as a later one. The order of the submission is what makes it
/// the dispatch's.
fn reconcile(
    found: gbuffer::Found,
    picked: &gbuffer::Bound,
    frame: u64,
) -> Result<Latest, Fallback> {
    let now = found.pass()?;
    gbuffer::alias_check(&now)?;
    if now.frame.abs_diff(frame) > FRESH_FRAMES {
        return Err(Fallback::Stale);
    }
    Ok(if now.targets == picked.targets {
        Latest::Picked
    } else {
        Latest::Another(now)
    })
}

/// At the submission of `list`, with every list ahead of it submitted: what
/// the conversion `prelude` left to it reads, in the layouts those lists left
/// it in. The targets of another pass than the recording found are kept by
/// `list` from here on. Err: nothing can be read, and the conversion writes
/// the guides' defaults, for the caller to tell ([`prelude_skipped`]).
pub(crate) fn settle(list: &HostList, prelude: &Prelude) -> Result<Source, Fallback> {
    let render = prelude.render();
    let found = gbuffer::latest_submitted_for(render);
    let mut source = match reconcile(found, &prelude.picked, prelude.frame)? {
        // Held since the recording.
        Latest::Picked => Source::of(prelude.reads.clone())?,
        Latest::Another(pass) => {
            let (_, reads) = readable(&pass.targets, render)?;
            // Reject any replacement target that the dispatch list had already
            // written or transitioned on subresource 0 before recording its RR
            // evaluation: the prelude runs ahead of the dispatch list, so it
            // would otherwise read pre-modification contents.
            if reads
                .textures
                .iter()
                .any(|t| prelude.interfered_before_eval(t))
            {
                return Err(Fallback::Layout);
            }
            let source = Source::of(reads)?;
            for texture in source.held() {
                list.keep(&texture.texture);
            }
            list.hold(Box::new(source.held().clone()));
            source
        }
    };
    source.original = matches!(found, gbuffer::Found::Matched(bound) if bound == prelude.picked);
    // Select only an already-submitted exact-frame reflection snapshot at
    // submission time so the prelude never reads before the copy runs.
    source.set_hit(None);
    if prelude.hit_guide().is_some()
        && let Some(tile) = hit::take_submitted(prelude.frame, render, None)
    {
        let [dist_tex, owners_tex] = &tile.pair.textures;
        if let Ok(distance_view) = convert::read_view(
            dist_tex,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16_FLOAT.0 as u32,
            tile.grid,
        ) && let Ok(owners_view) = convert::read_view(
            owners_tex,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT.0 as u32,
            tile.grid,
        ) {
            list.hold(Box::new(Arc::clone(&tile.pair)));
            source.set_hit(Some(convert::HitRead {
                distance: dist_tex.clone(),
                distance_view,
                owners: owners_tex.clone(),
                owners_view,
                half_res: tile.half_res,
            }));
        }
    }
    Ok(source)
}

/// The tests that read or set this module's state take turns, and leave ray
/// reconstruction off.
#[cfg(test)]
pub(crate) struct Alone {
    _held: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Alone {
    pub(crate) fn new() -> Alone {
        static ALONE: Mutex<()> = Mutex::new(());
        let held = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        ask(None);
        start_again();
        // A test before may have told frames while it was not asked for.
        tell_anew();
        SAID_RUNNING.store(false, Relaxed);
        SAID_AT_MS.store(0, Relaxed);
        Alone { _held: held }
    }

    /// As if everything it needs were there (no test has NGX).
    pub(crate) fn active(&self) {
        ASKED.store(ON, Relaxed);
        ACTIVE.store(true, Relaxed);
    }

    /// The frames counted as given another's guides, for `why`, since the start.
    pub(crate) fn stood_in(&self, why: Fallback) -> u64 {
        STOOD_IN[why.index()].load(Relaxed)
    }

    /// The frames counted as without it, for `why`, since the start.
    pub(crate) fn fell_back(&self, why: Fallback) -> u64 {
        FELL_BACK[why.index()].load(Relaxed)
    }
}

#[cfg(test)]
impl Drop for Alone {
    fn drop(&mut self) {
        ask(None);
        start_again();
    }
}

/// Keeps stand-in guides at `render` pixels, the conversion of frame
/// `converted` submitted into them: their textures. Taken back by [`Alone`].
#[cfg(test)]
pub(crate) fn keep_converted_guides(render: [u32; 2], converted: u64) -> [ID3D12Resource; 3] {
    convert::keep_converted_for_test(render, Some(converted))
}

/// As [`keep_converted_guides`], with nothing converted into them yet.
#[cfg(test)]
pub(crate) fn keep_new_guides(render: [u32; 2]) -> [ID3D12Resource; 3] {
    convert::keep_converted_for_test(render, None)
}

/// `list` recorded a conversion of `frame` into the guides kept.
#[cfg(test)]
pub(crate) fn convert_in_for_test(list: &HostList, frame: u64) {
    list.rr.note_inline_conversion(convert::Conversion::for_test(frame));
}

#[cfg(test)]
mod hardware_test;

#[cfg(test)]
mod tests {
    use super::*;

    const RENDER: [u32; 2] = [2560, 1440];

    #[test]
    fn wildcard_alias_reports_an_unreadable_target_without_losing_the_precise_log_reason() {
        assert_eq!(Fallback::AliasedWildcard.told(), Fallback::Aliased.told());
        assert_eq!(Fallback::AliasedWildcard.told(), "status.rr_why_unreadable");
        assert_ne!(Fallback::AliasedWildcard.label(), Fallback::Aliased.label());
        // The guides of the frame before stand in for both.
        assert!(Fallback::Aliased.earlier_guides_stand_in());
        assert!(Fallback::AliasedWildcard.earlier_guides_stand_in());
    }

    #[test]
    fn ready_from_requires_every_need_and_no_stop() {
        assert!(
            ready_from(true, true, true, true, false),
            "positive control"
        );
        for (asked, nvidia, dlss, available, stopped) in [
            (false, true, true, true, false),
            (true, false, true, true, false),
            (true, true, false, true, false),
            (true, true, true, false, false),
            (true, true, true, true, true),
        ] {
            assert!(
                !ready_from(asked, nvidia, dlss, available, stopped),
                "asked {asked}, nvidia {nvidia}, dlss {dlss}, available {available}, stopped {stopped}"
            );
        }
    }

    #[test]
    fn status_names_the_first_missing_need_then_whether_frames_get_it() {
        let on = Standing {
            asked: true,
            nvidia: true,
            dlss: true,
            available: true,
            stopped: false,
            running: true,
            without: 0,
            why: None,
        };
        let key = |s| status_text(s).0;
        assert_eq!(key(on), "status.rr_on");
        assert_eq!(
            key(Standing {
                running: false,
                ..on
            }),
            "status.rr_waiting"
        );
        assert_eq!(
            key(Standing {
                stopped: true,
                ..on
            }),
            "status.rr_stopped"
        );
        assert_eq!(
            key(Standing {
                available: false,
                ..on
            }),
            "status.rr_no_runtime"
        );
        assert_eq!(key(Standing { dlss: false, ..on }), "status.rr_no_dlss");
        assert_eq!(
            key(Standing {
                nvidia: false,
                ..on
            }),
            "status.rr_no_rtx"
        );
        assert_eq!(key(Standing { asked: false, ..on }), "status.rr_off");
        // Of two missing, the one no setting changes comes first.
        assert_eq!(
            key(Standing {
                nvidia: false,
                dlss: false,
                ..on
            }),
            "status.rr_no_rtx"
        );
        assert_eq!(
            key(Standing {
                dlss: false,
                available: false,
                ..on
            }),
            "status.rr_no_dlss"
        );
    }

    /// The player's report: it went off while the game ran, and the menu did
    /// not say so.
    #[test]
    fn the_status_tells_that_it_fell_back_and_why() {
        let alone = Alone::new();
        alone.active();
        let key = || {
            // No test has a card or NGX.
            status_text(Standing { nvidia: true, dlss: true, available: true, ..standing() }).0
        };
        let why = || standing().why.map(Fallback::told);
        assert_eq!((key(), why()), ("status.rr_waiting", None), "no frame yet");
        note_used();
        // A camera cut's few frames are not spoken of.
        (1..PARTLY_FROM).for_each(|_| fell_back(Fallback::Stale));
        note_used();
        assert_eq!(key(), "status.rr_on");
        // One more, though never enough in a row to count as stopped.
        fell_back(Fallback::Layout);
        note_used();
        assert!(running());
        assert_eq!((key(), why()), ("status.rr_partly", Some("status.rr_why_unreadable")));
        assert_eq!(standing().without, PARTLY_FROM);
        // They pass out of the last 64.
        (0..64).for_each(|_| note_used());
        assert_eq!(key(), "status.rr_on");
        (0..WAITING_AFTER).for_each(|_| fell_back(Fallback::Budget));
        assert_eq!((key(), why()), ("status.rr_fell_back", Some("status.rr_why_memory")));
        note_used();
        assert!(running(), "it is back with the first frame");
        // Turned off and on: what the frames before told is gone.
        ask(Some(false));
        ask(Some(true));
        alone.active();
        assert_eq!((key(), why()), ("status.rr_waiting", None));
    }

    #[test]
    fn every_reason_and_status_has_a_text_with_a_place_for_what_it_is_given() {
        for why in Fallback::ALL {
            assert_ne!(larp_core::i18n::text(why.told()), why.told(), "{why:?}");
        }
        for (key, places) in [("status.rr_partly", &["{0}", "{1}"][..]), ("status.rr_fell_back", &["{0}"][..])] {
            let text = larp_core::i18n::text(key);
            assert!(places.iter().all(|p| text.contains(p)), "{key}: {text}");
        }
    }

    #[test]
    fn each_start_and_stop_is_said_once_and_not_more_often_than_every_ten_seconds() {
        let _alone = Alone::new();
        let say = |running, at| say_running(running, "why", at);
        assert!(!say(false, 5), "it never ran");
        assert!(say(true, 1_000), "the first start, at once");
        assert!(!say(true, 60_000), "said already");
        assert!(say(false, 60_000));
        assert!(!say(true, 69_999), "held back");
        assert!(!say(false, 69_999), "and gone before it might be said");
        assert!(say(true, 70_000), "said once it may be");
    }

    #[test]
    fn the_log_follows_the_frames_and_the_switch() {
        let alone = Alone::new();
        let said = || SAID_RUNNING.load(Relaxed);
        alone.active();
        fell_back(Fallback::NoGbuffer);
        assert!(!said());
        note_used();
        assert!(said());
        // Of long ago, so that nothing is held back.
        SAID_AT_MS.store(0, Relaxed);
        (1..WAITING_AFTER).for_each(|_| fell_back(Fallback::Budget));
        assert!(said(), "a few frames without it");
        fell_back(Fallback::Budget);
        assert!(!said());
        SAID_AT_MS.store(0, Relaxed);
        note_used();
        assert!(said());
        // Turned off: at once, and a frame still on its way does not take it back.
        ask(Some(false));
        assert!(!said());
        SAID_AT_MS.store(0, Relaxed);
        note_used();
        assert!(!said());
    }

    #[test]
    fn frames_are_said_to_run_only_while_they_do() {
        let alone = Alone::new();
        alone.active();
        assert!(!running(), "asked for, no frame yet");
        note_used();
        assert!(running());
        for frame in 1..WAITING_AFTER {
            fell_back(Fallback::NoGbuffer);
            assert!(running(), "{frame} frames without it");
        }
        fell_back(Fallback::NoGbuffer);
        assert!(!running(), "{WAITING_AFTER} in a row");
        // One frame with it starts the count anew.
        note_used();
        fell_back(Fallback::Stale);
        assert!(running());
        ask(Some(false));
        assert!(!running(), "turned off");
    }

    #[test]
    fn a_frame_told_after_it_was_turned_off_does_not_make_it_run() {
        let alone = Alone::new();
        alone.active();
        note_used();
        assert!(running());
        // The player turns it off while a dispatch that read `active` before
        // is still recording; that dispatch then tells its frame.
        ask(Some(false));
        note_used();
        assert!(!running(), "off: the late frame does not count");
        // Turned on again, no frame of it was upscaled yet.
        ask(Some(true));
        alone.active();
        assert!(!running(), "on again: it waits for its first frame");
    }

    #[test]
    fn thirty_failures_in_a_row_stop_it_until_something_changes() {
        let alone = Alone::new();
        let stopped = || STOPPED_AFTER_FAILURES.load(Relaxed);
        let fail = |times: u32| (0..times).map(|_| evaluation_failed()).collect::<Vec<_>>();
        alone.active();
        assert_eq!(fail(29), [false; 29]);
        assert!(!stopped() && active());
        // A success between them starts the count anew.
        note_used();
        assert_eq!(fail(29), [false; 29]);
        gbuffer::submit_for_test(RENDER, 1);
        assert!(matches!(
            gbuffer::latest_submitted_for(RENDER),
            gbuffer::Found::Matched(_)
        ));
        assert_eq!(fail(1), [true], "the thirtieth");
        assert!(stopped() && !active() && !ACTIVE_RUNNING.load(Relaxed));
        assert!(
            matches!(gbuffer::latest_submitted_for(RENDER), gbuffer::Found::None),
            "let go"
        );

        // Asked what it is asked already: nothing changed.
        ask(Some(true));
        assert!(stopped());
        let changes: [(&str, fn()); 4] = [
            ("turned off and on", || {
                ask(Some(false));
                ask(Some(true));
            }),
            ("another size", on_size_changed),
            ("another swap chain", on_swap_chain_recreated),
            ("another upscaler", || {
                UPSCALER.store(u32::MAX, Relaxed);
                on_upscaler_changed();
            }),
        ];
        for (what, change) in changes {
            STOPPED_AFTER_FAILURES.store(true, Relaxed);
            EVAL_FAIL_STREAK.store(GIVE_UP_AFTER, Relaxed);
            change();
            assert!(!stopped(), "{what}");
            assert_eq!(EVAL_FAIL_STREAK.load(Relaxed), 0, "{what}");
        }
        // The same upscaler told again is no change.
        STOPPED_AFTER_FAILURES.store(true, Relaxed);
        on_upscaler_changed();
        assert!(stopped());
    }

    #[test]
    fn turning_it_off_and_a_new_swap_chain_forget_the_passes_at_once() {
        let alone = Alone::new();
        let changes: [(&str, fn()); 3] = [
            ("off", || ask(Some(false))),
            ("unset", || ask(None)),
            ("a new swap chain", on_swap_chain_recreated),
        ];
        for (what, change) in changes {
            alone.active();
            gbuffer::submit_for_test(RENDER, 7);
            assert!(
                matches!(
                    gbuffer::latest_submitted_for(RENDER),
                    gbuffer::Found::Matched(_)
                ),
                "{what}"
            );
            change();
            assert!(
                matches!(gbuffer::latest_submitted_for(RENDER), gbuffer::Found::None),
                "{what}"
            );
        }
        // Off: a list that was on its way leaves no pass.
        ask(Some(false));
        gbuffer::submit_for_test(RENDER, 8);
        assert!(matches!(
            gbuffer::latest_submitted_for(RENDER),
            gbuffer::Found::None
        ));
    }

    #[test]
    fn the_last_context_takes_the_passes_the_guides_and_what_is_told_of_them() {
        let alone = Alone::new();
        alone.active();
        gbuffer::submit_for_test(RENDER, 7);
        note_used();
        fell_back(Fallback::Stale);
        EVAL_FAIL_STREAK.store(3, Relaxed);
        SAID_RUNNING.store(true, Relaxed);
        SAID_AT_MS.store(12_345, Relaxed);
        let generation = convert::generation();
        on_last_context_destroyed();
        assert!(matches!(
            gbuffer::latest_submitted_for(RENDER),
            gbuffer::Found::None
        ));
        assert_ne!(convert::generation(), generation);
        assert!(!ACTIVE_RUNNING.load(Relaxed));
        assert!(!SAID_RUNNING.load(Relaxed), "the next context must report a fresh start");
        assert_eq!(
            SAID_AT_MS.load(Relaxed),
            0,
            "the previous context must not throttle it"
        );
        assert!(
            say_running(true, "", 12_346),
            "the next context can report its first RR frame immediately"
        );
        let streaks = || {
            (
                FALLBACK_STREAK.load(Relaxed),
                EVAL_FAIL_STREAK.load(Relaxed),
            )
        };
        assert_eq!(streaks(), (0, 0));
        assert!(asked(), "what the settings ask stays");
        // Stopped by failures: it may start again with the next context.
        STOPPED_AFTER_FAILURES.store(true, Relaxed);
        on_last_context_destroyed();
        assert!(!STOPPED_AFTER_FAILURES.load(Relaxed));
    }

    #[test]
    fn a_pass_is_fresh_for_two_frames_and_never_ahead_of_the_dispatch() {
        for (drawn, now, is) in [
            (10, 10, true),
            (10, 11, true),
            (10, 12, true),
            (10, 13, false),
            (11, 10, false),
            (u64::MAX, 0, false),
            (0, u64::MAX, false),
        ] {
            assert_eq!(
                fresh(drawn, now),
                is,
                "drawn in {drawn}, dispatched in {now}"
            );
        }
    }

    #[test]
    fn only_the_graphics_queues_lists_may_write_the_guides() {
        // `D3D12_COMMAND_LIST_TYPE`: direct 0, bundle 1, compute 2, copy 3.
        assert!(on_graphics_queue(Some(0)));
        for kind in [Some(1), Some(2), Some(3), None] {
            assert!(!on_graphics_queue(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_target_is_read_only_as_the_texture_it_was_bound_as() {
        let bound = gbuffer::Target {
            title: 0x100,
            host: 0x200,
            host_id: 1,
            pooled: false,
            format: 28,
            size: RENDER,
        };
        let now = Facts {
            host: 0x200,
            size: RENDER,
            mip_levels: 1,
            deny_shader_resource: false,
        };
        let says = |now| usable(&bound, now, RENDER);
        assert_eq!(says(now), Ok(()), "positive control");
        assert_eq!(
            says(Facts {
                mip_levels: 5,
                ..now
            }),
            Ok(()),
            "its first level is read"
        );
        assert_eq!(says(Facts { host: 0x300, ..now }), Err(Fallback::Reused));
        assert_eq!(
            says(Facts {
                deny_shader_resource: true,
                ..now
            }),
            Err(Fallback::Conversion)
        );
        assert_eq!(
            says(Facts {
                mip_levels: 0,
                ..now
            }),
            Err(Fallback::Conversion)
        );
        assert_eq!(
            says(Facts {
                size: [2560, 1439],
                ..now
            }),
            Err(Fallback::Size)
        );
        assert_eq!(
            says(Facts {
                size: [1440, 2560],
                ..now
            }),
            Err(Fallback::Size)
        );
    }

    #[test]
    fn srgb_albedo_is_read_decoded_or_decoded_by_the_conversion() {
        // DXGI: 28 R8G8B8A8_UNORM, 29 R8G8B8A8_UNORM_SRGB.
        let takes = |formats: &'static [u32]| move |f| formats.contains(&f);
        assert_eq!(read_format(29, takes(&[28, 29])), Ok((29, false)));
        assert_eq!(read_format(29, takes(&[29])), Ok((29, false)));
        assert_eq!(
            read_format(29, takes(&[28])),
            Ok((28, true)),
            "encoded: the shader decodes"
        );
        assert_eq!(read_format(29, takes(&[])), Err(Fallback::Conversion));
        // The others are read as they were rendered or not at all.
        assert_eq!(read_format(28, takes(&[28])), Ok((28, false)));
        assert_eq!(read_format(28, takes(&[29])), Err(Fallback::Conversion));
    }

    /// A target the list neither moved nor wrote, submitted in `layout`.
    fn submitted_in(layout: u32) -> Seen {
        Seen {
            alias: false,
            own: None,
            written: false,
            submitted: Some(layout),
        }
    }

    /// `D3D12_BARRIER_LAYOUT`: common 0, generic read 1, render target 2,
    /// unordered access 3, depth write 4, shader resource 6, copy
    /// destination 8.
    #[test]
    fn a_list_converts_what_it_drew_from_the_layout_it_gave_it() {
        // When the list itself drew the pass, its own barrier decides,
        // whatever was submitted before.
        for other in [None, Some(0), Some(2), Some(LAYOUT_UNDEFINED)] {
            let own = |layout| Seen {
                own: Some(layout),
                submitted: other,
                ..submitted_in(0)
            };
            let at = |seen| place(true, false, seen);
            assert_eq!(
                at([own(2), own(3), own(8)]),
                Ok(Place::Inline([Some(2), Some(3), Some(8)]))
            );
            assert_eq!(at([own(0), own(1), own(6)]), Ok(Place::Inline([None; 3])));
            assert_eq!(
                at([own(6), own(6), own(4)]),
                Err(Fallback::Layout),
                "a depth layout"
            );
            // A second conversion in the same command list is refused
            // (no ExecuteCommandLists decay boundary between NGX and the
            // next enhanced barrier on the shared guides).
            assert_eq!(
                place(true, true, [own(2), own(3), own(8)]),
                Err(Fallback::Layout)
            );
            // An externally sourced pass (!drawn_here) is never converted
            // inline even when all three targets have local barriers: a
            // sibling list drawing another pass may be submitted ahead of
            // this list and would bypass prelude reconciliation.
            assert_eq!(
                place(false, false, [own(2), own(3), own(8)]),
                Err(Fallback::Layout),
                "externally sourced pass with all three locally moved must not convert inline"
            );
            assert_eq!(
                place(false, false, [own(0), own(1), own(6)]),
                Err(Fallback::Layout),
                "externally sourced pass with all three locally moved readable must not convert inline"
            );
        }
        // Drawn into and not moved since: a render target, though the lists
        // submitted so far left it readable.
        let drawn = Seen {
            written: true,
            ..submitted_in(6)
        };
        let moved = Seen {
            own: Some(1),
            ..drawn
        };
        assert_eq!(
            place(true, false, [drawn, moved, drawn]),
            Ok(Place::Inline([Some(2), None, Some(2)]))
        );
    }

    #[test]
    fn another_lists_pass_is_converted_at_the_submission_or_not_at_all() {
        let at = |seen| place(false, false, seen);
        // Any layout a compute shader's read can be had from.
        for layout in [0, 1, 2, 3, 6, 8] {
            assert_eq!(at([submitted_in(layout); 3]), Ok(Place::Prelude));
        }
        assert_eq!(at([submitted_in(4); 3]), Err(Fallback::Layout));
        // The list moved or wrote some or all of them: never converted inline
        // for an externally sourced pass, and the prelude cannot know local
        // layouts either, so conservatively fall back to SR.
        let still = submitted_in(6);
        let moved = Seen {
            own: Some(6),
            ..still
        };
        let written = Seen {
            written: true,
            ..still
        };
        for seen in [
            [moved, still, still],
            [still, moved, moved],
            [moved, moved, moved],
            [still, still, written],
            [moved, moved, written],
        ] {
            assert_eq!(at(seen), Err(Fallback::Layout), "{seen:?}");
        }
        // The list holds a conversion already.
        assert_eq!(place(false, true, [still; 3]), Err(Fallback::Layout));
    }

    /// For another list's pass with a target given away see
    /// `another_lists_pass_with_a_target_given_away_is_left_to_the_submission`.
    #[test]
    fn a_target_in_no_layout_is_refused() {
        for (alias, why) in [(true, Fallback::Aliased), (false, Fallback::Layout)] {
            for submitted in [None, Some(LAYOUT_UNDEFINED)] {
                let gone = Seen {
                    alias,
                    submitted,
                    ..submitted_in(6)
                };
                let seen = [submitted_in(6), gone, submitted_in(6)];
                assert_eq!(place(true, false, seen), Err(why), "{submitted:?}");
                if !alias {
                    // Nothing ever wrote it: no list can have drawn it.
                    assert_eq!(place(false, false, seen), Err(why), "{submitted:?}");
                }
            }
            // By the list's own barrier on a locally drawn pass, though it was
            // submitted as readable.
            let discarded = Seen {
                alias,
                own: Some(LAYOUT_UNDEFINED),
                ..submitted_in(6)
            };
            assert_eq!(place(true, false, [discarded; 3]), Err(why));
            assert_eq!(place(false, false, [discarded; 3]), Err(Fallback::Layout));
        }
    }

    #[test]
    fn an_untracked_submitted_gbuffer_layout_is_refused() {
        let seen = submitted_in(6);
        let unknown = Seen {
            submitted: None,
            ..seen
        };
        assert_eq!(unknown.known(unknown.submitted), Err(Fallback::Layout));
        assert_eq!(place(false, false, [unknown; 3]), Err(Fallback::Layout));
    }

    #[test]
    fn an_explicitly_undefined_gbuffer_layout_is_refused() {
        let submitted = submitted_in(LAYOUT_UNDEFINED);
        assert_eq!(place(false, false, [submitted; 3]), Err(Fallback::Layout));
        assert_eq!(place(true, false, [submitted; 3]), Err(Fallback::Layout));

        let own = Seen {
            own: Some(LAYOUT_UNDEFINED),
            ..submitted_in(6)
        };
        assert_eq!(place(true, false, [own; 3]), Err(Fallback::Layout));
    }

    /// Host copies may be independent while the title hands their memory on.
    /// The physical-pool wildcard tracker must not replace the title's alias
    /// classification when choosing the conversion's prelude.
    #[test]
    fn discarded_title_alias_with_unpooled_host_reaches_prelude() {
        use crate::resource::copyback_tests::{host_texture, listed_title_texture_hosted_by};
        use windows::core::Interface;
        let _alone = Alone::new();
        let copy = host_texture();
        let title = listed_title_texture_hosted_by(Arc::clone(&copy));
        let mut held = crate::resource::held_texture(title.as_raw() as usize).expect("held texture");
        assert!(!held.host.pooled() && !held.alias);
        held.host.stated(crate::barriers::WHOLE, LAYOUT_UNDEFINED);
        let (list, _) = crate::host::pix_test_support::mock_host_list();
        let ordinary = Seen::of(&list, &held);
        assert_eq!(place(false, false, [ordinary; 3]), Err(Fallback::Layout));

        // The title-pool classification itself is covered by resource's
        // a_texture_in_the_titles_pool_is_handed_on_without_shared_host_memory.
        held.alias = true;
        let discarded = Seen::of(&list, &held);
        assert_eq!(place(false, false, [discarded; 3]), Ok(Place::PreludeGivenAway));
    }

    #[test]
    fn a_written_gbuffer_uses_render_target_layout_inline() {
        let written = Seen {
            alias: false,
            own: None,
            written: true,
            submitted: None,
        };
        assert_eq!(
            place(true, false, [written; 3]),
            Ok(Place::Inline([Some(LAYOUT_RENDER_TARGET); 3]))
        );
    }

    #[test]
    fn an_explicitly_tracked_layout_is_preserved() {
        let common = submitted_in(crate::barriers::LAYOUT_COMMON);
        assert_eq!(
            common.known(common.submitted),
            Ok(crate::barriers::LAYOUT_COMMON)
        );
    }

    #[test]
    fn another_lists_pass_with_a_target_given_away_is_left_to_the_submission() {
        let at = |seen| place(false, false, seen);
        let readable = submitted_in(6);
        // Positive control: nothing given away is a plain prelude.
        assert_eq!(at([readable; 3]), Ok(Place::Prelude));
        for submitted in [None, Some(LAYOUT_UNDEFINED)] {
            let gone = Seen {
                alias: true,
                submitted,
                ..readable
            };
            // The normals and specular given away, the albedo readable; or
            // all three.
            let seen = [readable, gone, gone];
            assert_eq!(at(seen), Ok(Place::PreludeGivenAway), "{submitted:?}");
            assert_eq!(at([gone; 3]), Ok(Place::PreludeGivenAway), "{submitted:?}");
            // Still refused: the list holds a conversion already, or moved or
            // wrote a target, the one given away or another.
            assert_eq!(
                place(false, true, seen),
                Err(Fallback::Layout),
                "{submitted:?}"
            );
            let moved = Seen {
                own: Some(6),
                ..gone
            };
            let written = Seen {
                written: true,
                ..readable
            };
            for seen in [[readable, moved, gone], [written, gone, gone]] {
                assert_eq!(at(seen), Err(Fallback::Layout), "{seen:?}");
            }
            // In no layout and not the alias pool's: nothing ever wrote it.
            // And one left in a layout no compute read is had from (depth
            // write). Either refuses, after a target given away or before.
            let unwritten = Seen {
                alias: false,
                ..gone
            };
            let depth = submitted_in(4);
            for seen in [
                [readable, gone, unwritten],
                [unwritten, gone, readable],
                [readable, gone, depth],
                [depth, gone, readable],
            ] {
                assert_eq!(at(seen), Err(Fallback::Layout), "{seen:?}");
            }
            // The dispatch's list drew the pass: its own lists say all there
            // is, and it is refused as before.
            assert_eq!(
                place(true, false, seen),
                Err(Fallback::Aliased),
                "{submitted:?}"
            );
        }
    }

    /// The dispatch is recorded before its frame's G-buffer is submitted, and the
    /// frame before gave the targets' memory away at its end.
    #[test]
    fn a_pass_of_an_earlier_frame_retired_by_a_barrier_is_left_to_the_submission() {
        use crate::resource::copyback_tests::{listed_title_texture_hosted_by, pooled_host_texture};
        use windows::core::Interface;
        let alone = Alone::new();
        alone.active();
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let copies = [(); 3].map(|()| pooled_host_texture());
        let titles = copies.each_ref().map(|copy| listed_title_texture_hosted_by(Arc::clone(copy)));
        let held = titles.each_ref().map(|t| crate::resource::held_texture(t.as_raw() as usize).expect("held"));
        let ids = copies.each_ref().map(|copy| copy.id());
        let draw = |frame| {
            let mut events = gbuffer::OnList::default();
            events.drew(gbuffer::candidate_on_hosts_for_test(ids, RENDER), frame, 1);
            gbuffer::submitted(&events, frame);
            gbuffer::latest_submitted_for(RENDER).pass().expect("the pass")
        };
        let place_for = |bound: gbuffer::Bound, frame: u64| {
            place_in(&list, &bound, &held, false, frame)
        };
        for (barrier, why) in [
            ((Some(ids[NORMALS]), Some(0xdead)), Fallback::Aliased),
            ((None, None), Fallback::AliasedWildcard),
        ] {
            let before = draw(10);
            assert_eq!(place_for(before, 11), Ok(Place::Prelude), "nothing given away");
            gbuffer::submitted(&gbuffer::barriers_for_test(&[barrier]), 10);
            assert_eq!(place_for(before, 11), Ok(Place::PreludeGivenAway), "{why:?}");
            // The dispatch's own frame drew it: no other list brings it back.
            assert_eq!(place_for(before, 10), Err(why));
            // The submission refuses it, unless its frame's pass came in ahead.
            let latest = || gbuffer::latest_submitted_for(RENDER);
            assert_eq!(reconcile(latest(), &before, 11), Err(why));
            gbuffer::submitted(&gbuffer::barriers_for_test(&[(Some(0xdead), Some(ids[NORMALS]))]), 11);
            draw(11);
            assert_eq!(reconcile(latest(), &before, 11), Ok(Latest::Picked), "{why:?}");
        }
        drop(titles);
    }

    /// The title made its targets anew: the pass was drawn, only not into a texture
    /// that is still there, and the guides of the frame before stand in for that.
    #[test]
    fn a_pass_whose_texture_is_gone_is_told_as_reused() {
        let alone = Alone::new();
        alone.active();
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let ask = || preflight(&list, Some(0), RENDER, 5, None).err();
        let copy = crate::resource::copyback_tests::host_texture();
        let mut events = gbuffer::OnList::default();
        events.drew(gbuffer::candidate_on_hosts_for_test([copy.id(), 0x7001, 0x7002], RENDER), 5, 1);
        gbuffer::submitted(&events, 1);
        assert_eq!(ask(), Some(Fallback::Reused), "no live title texture");
        drop(copy);
        assert_eq!(ask(), Some(Fallback::Reused), "nor its host texture");
        assert!(Fallback::Reused.earlier_guides_stand_in());
        assert!(!Fallback::NoGbuffer.earlier_guides_stand_in());
    }

    /// A list's frame is the one it was opened in: the dispatch's may be opened before
    /// the title starts a frame and the one that draws the pass after.
    #[test]
    fn a_pass_of_a_list_opened_a_frame_later_is_not_stale() {
        let alone = Alone::new();
        alone.active();
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let ask = |frame| preflight(&list, Some(0), RENDER, frame, None).err();
        gbuffer::submit_for_test(RENDER, 11);
        // Past the frames, its title textures are no live ones.
        for frame in [9, 10, 11, 13] {
            assert_eq!(ask(frame), Some(Fallback::Reused), "dispatched in {frame}");
        }
        for frame in [8, 14] {
            assert_eq!(ask(frame), Some(Fallback::Stale), "dispatched in {frame}");
        }
    }

    #[test]
    fn a_dispatch_without_a_usable_pass_is_turned_away() {
        let alone = Alone::new();
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let ask = |kind, render, frame| preflight(&list, kind, render, frame, None).err();
        assert_eq!(
            ask(Some(0), RENDER, 5),
            Some(Fallback::Stopped),
            "not active"
        );
        alone.active();
        assert_eq!(ask(Some(0), RENDER, 5), Some(Fallback::NoGbuffer));
        gbuffer::submit_for_test(RENDER, 5);
        assert_eq!(
            ask(Some(2), RENDER, 5),
            Some(Fallback::Queue),
            "a compute list"
        );
        assert_eq!(ask(Some(0), [1920, 1080], 5), Some(Fallback::Size));
        assert_eq!(
            ask(Some(0), RENDER, 8),
            Some(Fallback::Stale),
            "three frames old"
        );
        assert_eq!(
            ask(Some(0), RENDER, 2),
            Some(Fallback::Stale),
            "of three frames later"
        );
        // Fresh and of the size, but its title textures are no live ones.
        assert_eq!(ask(Some(0), RENDER, 7), Some(Fallback::Reused));
        // The list bound the pass without a texture: the earlier one is not
        // its latest.
        list.rr.records_for(0);
        assert_eq!(gbuffer::note_bind(&list, &incomplete_bind()), None);
        assert_eq!(ask(Some(0), RENDER, 7), Some(Fallback::NoGbuffer));
        // Its own pass is, and the one it is asked about.
        list.rr
            .note_gbuffer(gbuffer::candidate_for_test(RENDER), 9, list.id());
        assert_eq!(ask(Some(0), RENDER, 5), Some(Fallback::Stale));
        assert_eq!(ask(Some(0), RENDER, 9), Some(Fallback::Reused));
    }

    /// A pass drawn in `frame` into targets of its own for each `base`.
    fn pass_of(base: usize, frame: u64) -> gbuffer::OnList {
        let mut events = gbuffer::OnList::default();
        events.drew(gbuffer::candidate_at_for_test(base, RENDER), frame, 1);
        events
    }

    /// The bind of the pass at `RENDER` without a texture.
    fn incomplete_bind() -> gbuffer::Bind {
        let mut bind = gbuffer::Bind::default();
        for format in PASS.formats {
            bind.push(gbuffer::Target {
                format,
                size: RENDER,
                ..Default::default()
            });
        }
        bind
    }

    #[test]
    fn the_submission_reads_the_pass_that_is_the_latest_there() {
        let alone = Alone::new();
        alone.active();
        let latest = || gbuffer::latest_submitted_for(RENDER);
        gbuffer::submitted(&pass_of(0x1000, 10), 1);
        let picked = latest().pass().expect("the recording's");
        let says = || reconcile(latest(), &picked, 10);
        assert_eq!(says(), Ok(Latest::Picked), "nothing submitted since");
        // Drawn to again since: the same targets, held already.
        gbuffer::submitted(&pass_of(0x1000, 11), 2);
        assert_eq!(says(), Ok(Latest::Picked));

        gbuffer::submitted(&pass_of(0x9000, 10), 3);
        let another = latest().pass().expect("another pass");
        assert_ne!(another.targets, picked.targets);
        assert_eq!(says(), Ok(Latest::Another(another)));
        // Its title textures are no live ones: nothing to read.
        assert_eq!(
            readable(&another.targets, RENDER).err(),
            Some(Fallback::Reused)
        );
        // One target of the three is another texture: another pass.
        let mut one = picked;
        one.targets[SPECULAR].host += 1;
        assert_eq!(
            reconcile(gbuffer::Found::Matched(one), &picked, 10),
            Ok(Latest::Another(one))
        );
    }

    #[test]
    fn a_pass_lost_since_the_recording_is_not_read_at_the_submission() {
        let alone = Alone::new();
        alone.active();
        let latest = || gbuffer::latest_submitted_for(RENDER);
        gbuffer::submitted(&pass_of(0x1000, 10), 1);
        let picked = latest().pass().expect("the recording's");
        let says = |frame| reconcile(latest(), &picked, frame);
        // Two frames either way: lists recorded side by side.
        for (frame, verdict) in [
            (8, Ok(Latest::Picked)),
            (12, Ok(Latest::Picked)),
            (7, Err(Fallback::Stale)),
            (13, Err(Fallback::Stale)),
        ] {
            assert_eq!(says(frame), verdict, "dispatched in {frame}");
        }
        // A list ahead bound the pass without its targets.
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        list.rr.records_for(0);
        assert_eq!(gbuffer::note_bind(&list, &incomplete_bind()), None);
        gbuffer::submitted(&list.rr.gbuffer_events().expect("the bind"), 2);
        assert_eq!(says(10), Err(Fallback::NoGbuffer));
        // Only a pass of another size is there.
        gbuffer::submit_for_test([1024; 2], 10);
        assert_eq!(says(10), Err(Fallback::Size));
    }

    #[test]
    fn a_frame_without_guides_of_its_own_restarts_only_its_features_history_once() {
        let _alone = Alone::new();
        let feature_a = HistoryToken::new();
        let feature_b = HistoryToken::new();
        assert!(!feature_a.take_dirty(), "nothing happened");
        assert!(!feature_b.take_dirty(), "nothing happened");

        // Context A skips a prelude twice: only A's token is marked dirty.
        let prelude_a = feature_a.clone();
        prelude_skipped(&prelude_a, format_args!("a test"));
        prelude_skipped(&prelude_a, format_args!("a test"));
        // Interleaved context B must not see or clear A's dirty reset.
        assert!(!feature_b.take_dirty(), "context B must not steal context A's reset");
        // Context A consumes its reset once.
        assert!(feature_a.take_dirty());
        assert!(!feature_a.take_dirty(), "told once");
        // Super resolution fallback does not mark any RR feature's token.
        fell_back(Fallback::Stale);
        assert!(!feature_a.take_dirty());
        assert!(!feature_b.take_dirty());
    }

    #[test]
    fn a_list_has_work_of_ray_reconstructions_until_it_is_cleared() {
        let _alone = Alone::new();
        drop(keep_new_guides(RENDER));
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        list.rr.records_for(0);
        assert!(!list.rr.has_work(), "every list is told whose it is");
        list.rr
            .note_gbuffer(gbuffer::candidate_for_test(RENDER), 1, list.id());
        assert!(list.rr.has_work());
        // One submission may name the list again: its work stays.
        for _ in 0..2 {
            assert!(list.rr.gbuffer_events().is_some());
            assert!(list.rr.has_work());
        }
        list.rr.clear();
        assert!(!list.rr.has_work() && list.rr.gbuffer_events().is_none());
        list.rr.note_inline_conversion(convert::Conversion::for_test(1));
        assert!(list.rr.has_work());
        list.rr.clear();
        assert!(!list.rr.has_work());
    }

    #[test]
    fn a_list_that_reads_earlier_guides_uses_them_and_converts_none_behind_the_read() {
        let _alone = Alone::new();
        drop(keep_new_guides(RENDER));
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        list.rr.records_for(0);
        assert!(!list.rr.uses_guides(), "positive control");
        list.rr.note_earlier_guides();
        assert!(list.rr.uses_guides() && list.rr.has_work());
        assert!(
            !list.rr.has_inline_conversion(),
            "no barrier of its own on the guides"
        );
        assert!(list.rr.prelude().is_none());
        let seen = [Seen {
            alias: false,
            own: Some(LAYOUT_RENDER_TARGET),
            written: true,
            submitted: None,
        }; gbuffer::READ];
        assert!(place(true, false, seen).is_ok(), "positive control");
        assert_eq!(
            place(true, list.rr.uses_guides(), seen),
            Err(Fallback::Layout)
        );
        // A conversion of its own keeps its state when the list reads them again.
        list.rr.clear();
        list.rr.note_inline_conversion(convert::Conversion::for_test(1));
        list.rr.note_earlier_guides();
        assert!(list.rr.has_inline_conversion());
    }

    /// The holds of `convert::Claim`, through the lists that have them.
    #[test]
    fn a_list_takes_no_guides_a_far_conversion_may_overwrite_before_it_runs() {
        let alone = Alone::new();
        alone.active();
        drop(keep_converted_guides(RENDER, 8));
        let list = || crate::host::pix_test_support::mock_host_list().0;
        let read = |list: &HostList| earlier_guides(list, Some(0), Fallback::Stale, RENDER, 10, false).map(drop);
        let (far, reads) = (list(), list());
        // Frame 14's is recorded, and could be submitted first.
        convert_in_for_test(&far, 14);
        assert_eq!(read(&reads), Err(Fallback::Stale));
        assert!(!reads.rr.uses_guides());
        // Its recording goes.
        far.rr.clear();
        assert_eq!(read(&reads), Ok(()));
        // Once the read is submitted, frame 14's may go into them (this panics if not).
        reads.rr.guides_submitted();
        convert_in_for_test(&far, 14);
        far.rr.guides_submitted();
        assert_eq!(read(&list()), Err(Fallback::Stale), "they hold frame 14's");
    }

    #[test]
    fn report_lists_used_and_nonzero_fallbacks_only() {
        let none = Counts {
            used: 0,
            fell_back: [0; Fallback::COUNT],
            no_camera: 0,
            preludes_skipped: 0,
            ..Counts::ZERO
        };
        let mut line = String::new();
        write_report(&mut line, false, &none);
        assert!(line.is_empty(), "not asked and nothing counted: {line:?}");
        write_report(&mut line, true, &none);
        assert_eq!(line, "ray reconstruction: 0 frames with it");

        let mut fell_back = [0; Fallback::COUNT];
        fell_back[Fallback::Stale.index()] = 2;
        fell_back[Fallback::Refused.index()] = 1;
        let mut stood_in = [0; Fallback::COUNT];
        stood_in[Fallback::Layout.index()] = 5;
        let counts = Counts {
            used: 118,
            fell_back,
            no_camera: 3,
            preludes_skipped: 4,
            stood_in,
            ..Counts::ZERO
        };
        let mut line = String::from("frames: 120");
        write_report(&mut line, true, &counts);
        assert_eq!(
            line,
            "frames: 120; ray reconstruction: 118 frames with it, without it: G-buffer pass of another frame \
             2 frames, NGX refused the feature 1 frames, with the guides of a frame next to them: G-buffer target \
             in no readable layout 5 frames, 3 frames without the camera, 4 frames without guides of their own"
        );

        let mut stood_in = [0; Fallback::COUNT];
        stood_in[Fallback::Aliased.index()] = 1;
        let only = Counts { stood_in, ..none };
        let mut line = String::new();
        write_report(&mut line, false, &only);
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, with the guides of a frame next to them: G-buffer target \
             aliased 1 frames",
            "counted even where it is not asked for any more"
        );

        // Aliasing barriers alone are worth a line; each refusal by its own words.
        let mut fell_back = [0; Fallback::COUNT];
        fell_back[Fallback::Aliased.index()] = 1;
        fell_back[Fallback::AliasedWildcard.index()] = 2;
        let barriers = Counts {
            barriers: gbuffer::AliasingBarriers {
                null_side: 5,
                pooled: 0,
            },
            ..none
        };
        let mut line = String::new();
        write_report(&mut line, false, &barriers);
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, aliasing barriers: 5 with a NULL side, 0 naming pooled textures"
        );
        let refused = Counts {
            fell_back,
            kept_past_null_barrier: 3,
            ..barriers
        };
        let mut line = String::new();
        write_report(&mut line, false, &refused);
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, without it: G-buffer target aliased 1 frames, G-buffer target \
             aliased by a barrier with a NULL side 2 frames, aliasing barriers: 5 with a NULL side, 0 naming pooled \
             textures, 3 checks kept a pass past a NULL-side barrier (no target in the pool)"
        );
    }

    /// A target names the title texture at an address and, by id, the host
    /// copy that stood for it at the bind: a host copy with another id is
    /// another texture, even at the same title and host addresses.
    #[test]
    fn a_target_is_held_only_while_its_host_copy_is_the_one_bound() {
        use crate::resource::copyback_tests::{host_texture, listed_title_texture_hosted_by};
        use windows::core::Interface;
        let _alone = Alone::new();
        // The fixture's host texture is 1x1 with one level.
        const SIZE: [u32; 2] = [1, 1];
        let copy = host_texture();
        let title = listed_title_texture_hosted_by(Arc::clone(&copy));
        let bound = gbuffer::Target {
            title: title.as_raw() as usize,
            host: copy.texture.as_raw() as usize,
            host_id: copy.id(),
            pooled: false,
            format: 0,
            size: SIZE,
        };
        let held = hold(&bound, SIZE).expect("the host copy bound");
        assert_eq!(held.host.id(), copy.id());
        drop(held);
        let earlier = host_texture();
        let recycled = gbuffer::Target {
            host_id: earlier.id(),
            ..bound
        };
        assert_eq!(hold(&recycled, SIZE).err(), Some(Fallback::Reused));
        // Released by the title, the texture is no longer there to hold.
        drop(title);
        assert_eq!(hold(&bound, SIZE).err(), Some(Fallback::Reused));
    }

    #[test]
    fn a_null_side_barrier_ahead_of_the_submission_retires_pooled_passes_only() {
        let alone = Alone::new();
        alone.active();
        let mut line = String::new();
        report_into(&mut line);
        let latest = || gbuffer::latest_submitted_for(RENDER);
        gbuffer::submitted(&pass_of(0x1000, 10), 1);
        let picked = latest().pass().expect("the recording's");
        assert_eq!(reconcile(latest(), &picked, 10), Ok(Latest::Picked));
        // A list of any queue, submitted ahead, has a barrier with a NULL side.
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        list.rr.note_aliasing_barrier(None, None, true);
        gbuffer::submitted(&list.rr.gbuffer_events().expect("the barrier"), 2);
        assert_eq!(
            reconcile(latest(), &picked, 10),
            Err(Fallback::AliasedWildcard)
        );
        // One naming a target retires the pass as aliased, whatever came before.
        let named =
            gbuffer::barriers_for_test(&[(Some(picked.targets[ALBEDO].host_id), Some(0xdead))]);
        gbuffer::submitted(&named, 3);
        assert_eq!(reconcile(latest(), &picked, 10), Err(Fallback::Aliased));

        // A pass with no target in the pool is kept past one, and counted.
        let mut independent = gbuffer::OnList::default();
        independent.drew(
            gbuffer::unpooled_candidate_at_for_test(0x5000, RENDER),
            11,
            2,
        );
        gbuffer::submitted(&independent, 4);
        let own = latest().pass().expect("the independent pass");
        gbuffer::submitted(&list.rr.gbuffer_events().expect("the barrier"), 5);
        assert_eq!(reconcile(latest(), &own, 11), Ok(Latest::Picked));
        line.clear();
        report_into(&mut line);
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, aliasing barriers: 2 with a NULL side, 0 naming pooled textures, \
             1 checks kept a pass past a NULL-side barrier (no target in the pool)"
        );
    }

    #[test]
    fn frames_left_for_a_target_given_away_are_said_when_any_were() {
        let counts = |used, preludes_skipped, left_given_away| Counts {
            used,
            fell_back: [0; Fallback::COUNT],
            no_camera: 0,
            preludes_skipped,
            left_given_away,
            ..Counts::ZERO
        };
        let plain = "ray reconstruction: 100 frames with it, 1 frames without guides of their own";
        let mut line = String::new();
        write_report(&mut line, true, &counts(100, 1, 0));
        assert_eq!(line, plain, "none left");
        line.clear();
        write_report(&mut line, true, &counts(100, 1, 3));
        assert_eq!(
            line,
            format!("{plain}, 3 frames left to their submission for a target given away")
        );
        line.clear();
        write_report(&mut line, true, &Counts { reset_beside_prelude: 2, ..counts(100, 1, 0) });
        assert_eq!(
            line,
            format!("{plain}, 2 frames that started the history again beside a list not submitted yet")
        );
        // Said when nothing else was counted and it is no longer asked for.
        line.clear();
        write_report(&mut line, false, &counts(0, 0, 2));
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, 2 frames left to their submission for a target given away"
        );
    }

    #[test]
    fn the_minute_line_says_nothing_unless_asked_and_something_was_counted() {
        let healthy = Counts {
            used: 3600,
            ..Counts::ZERO
        };
        assert_eq!(minute_text(false, &healthy), None, "not asked");
        assert_eq!(minute_text(true, &Counts::ZERO), None, "nothing counted");
        // A run where it upscaled every frame still says so.
        assert_eq!(
            minute_text(true, &healthy).as_deref(),
            Some("ray reconstruction: since the last line 3600 frames with it")
        );
        let mut fell_back = [0; Fallback::COUNT];
        fell_back[Fallback::Stale.index()] = 52;
        let counts = Counts {
            used: 3540,
            fell_back,
            preludes_skipped: 1,
            left_given_away: 3,
            ..Counts::ZERO
        };
        assert_eq!(
            minute_text(true, &counts).as_deref(),
            Some(
                "ray reconstruction: since the last line 3540 frames with it, without it: G-buffer pass of \
                 another frame 52 frames, 1 frames without guides of their own, 3 frames left to their \
                 submission for a target given away"
            )
        );
    }

    #[test]
    fn the_minute_line_and_the_report_each_say_a_count_once() {
        let alone = Alone::new();
        alone.active();
        // Each line starts from here.
        let _ = minute_line();
        let mut line = String::new();
        report_into(&mut line);
        line.clear();
        note_used();
        fell_back(Fallback::RingFull);
        let mut events = gbuffer::OnList::default();
        events.aliasing_barrier(None, None, true);
        gbuffer::submitted(&events, 1);
        kept_past_null_barrier();
        let counted = "1 frames with it, without it: guide views all in flight 1 frames, \
            aliasing barriers: 1 with a NULL side, 0 naming pooled textures, \
            1 checks kept a pass past a NULL-side barrier (no target in the pool)";
        assert_eq!(
            minute_line(),
            Some(format!("ray reconstruction: since the last line {counted}"))
        );
        report_into(&mut line);
        assert_eq!(
            line,
            format!("ray reconstruction: {counted}"),
            "the report reads the same counts as the minute's line"
        );
        assert_eq!(minute_line(), None, "said once");
        line.clear();
        report_into(&mut line);
        assert_eq!(line, "ray reconstruction: 0 frames with it", "counted once");
    }

    #[test]
    fn the_report_counts_frames_not_binds() {
        let _alone = Alone::new();
        let mut line = String::new();
        report_into(&mut line);
        line.clear();
        // A bind that lacks its textures is no frame without ray
        // reconstruction: the dispatch is, if it finds no pass.
        let mut bind = gbuffer::Bind::default();
        for format in PASS.formats {
            bind.push(gbuffer::Target {
                format,
                ..Default::default()
            });
        }
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        assert_eq!(gbuffer::note_bind(&list, &bind), None);
        report_into(&mut line);
        assert_eq!(line, "");
        fell_back(Fallback::RingFull);
        report_into(&mut line);
        assert_eq!(
            line,
            "ray reconstruction: 0 frames with it, without it: guide views all in flight 1 frames"
        );
        line.clear();
        report_into(&mut line);
        assert_eq!(line, "", "counted once");
    }

    #[test]
    fn fallback_indices_follow_all() {
        for (i, why) in Fallback::ALL.iter().enumerate() {
            assert_eq!(why.index(), i, "{why:?}");
        }
    }
}
