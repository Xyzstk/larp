//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`): where the interface is drawn into the texture the title
//! presents by one triangle of the interface composite, the texture as it
//! is before that draw is copied into one of our textures in front of it,
//! and the present after the list's submission tags the frame with the
//! copy. Mirrors `victory-gpu`'s `streamline.rs` hudless capture.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while frame generation is on ([`wanted`]): the target is one
//! the title presents ([`SHOWN`]) and the draw is the title's interface
//! composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one
//! instance). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission
//! ([`submitted`], from `crate::host`), and the present of its target
//! ([`presented`], from `crate::dlssfg`) takes the first copy submitted
//! for it since the target's last present attempt. A skipped present
//! discards its target's submitted copies without tagging a frame.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits), as `victory-gpu` names the same draw.
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// Whether draws are looked at for the colour without the interface:
/// frame generation is on (`crate::dlssfg`), and the capture has not been
/// switched off with `LARP_FG_HUDLESS=0` (the escape hatch if the composite
/// detection ever misbehaves on a machine: frame generation then works
/// exactly as it did before this capture existed).
#[inline]
pub(crate) fn wanted() -> bool {
    static OFF: AtomicBool = AtomicBool::new(false);
    static CHECKED: AtomicBool = AtomicBool::new(false);
    if !CHECKED.load(Ordering::Relaxed) {
        let disabled = std::env::var("LARP_FG_HUDLESS").is_ok_and(|v| {
            larp_core::switch::match_word(&v, &["0", "off", "false", "no"]).is_some()
        });
        OFF.store(disabled, Ordering::Relaxed);
        CHECKED.store(true, Ordering::Relaxed);
        if disabled {
            tracing::info!("hudless: LARP_FG_HUDLESS=0, interface capture off");
        }
    }
    // Under Streamline's frame generation too, which larp's own
    // (`generated_each`) is off for.
    !OFF.load(Ordering::Relaxed)
        && (crate::dlssfg::generated_each() != 0 || (crate::slfg::live() && crate::dlssfg::asked_count() != 0))
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
pub(crate) struct Copied<T = Capture> {
    /// The recording's identifier on the command list.
    pub(crate) id: u64,
    /// The host texture copied (its address).
    pub(crate) target: usize,
    /// The colour captured before the interface draw.
    pub(crate) texture: T,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

const CAPTURE_SLOTS: usize = 4;

/// A raw capture and its lease. The manual path holds the same Arc from
/// recording through the last consumer's completed graphics fence.
pub(crate) type Capture = Arc<CaptureTexture>;

/// The owned texture with a marker for conservative lease handling.
pub(crate) struct CaptureTexture {
    texture: ID3D12Resource,
    leased: bool,
}

impl CaptureTexture {
    /// The raw captured colour, for recording its read.
    pub(crate) fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }
}

enum LeaseSlot<T> {
    Empty,
    Allocating,
    Ready(Arc<T>),
}

enum LeaseClaim<T> {
    Reuse(Arc<T>),
    Allocate(usize),
    Full,
}

/// The sole-owner slot is safe to write: no recording, queued capture or
/// consumer holds it. Claim/clone occurs while the pool lock is held, and
/// a reservation counts toward the cap while allocation runs unlocked.
struct LeasePool<T> {
    slots: [LeaseSlot<T>; CAPTURE_SLOTS],
    generation: Arc<()>,
}

impl<T> LeasePool<T> {
    fn new() -> Self {
        Self { slots: std::array::from_fn(|_| LeaseSlot::Empty), generation: Arc::new(()) }
    }

    fn claim(&mut self, start: usize) -> LeaseClaim<T> {
        let start = start % CAPTURE_SLOTS;
        for i in 0..CAPTURE_SLOTS {
            let at = (start + i) % CAPTURE_SLOTS;
            if let LeaseSlot::Ready(texture) = &self.slots[at]
                && Arc::strong_count(texture) == 1
            {
                return LeaseClaim::Reuse(texture.clone());
            }
        }
        for i in 0..CAPTURE_SLOTS {
            let at = (start + i) % CAPTURE_SLOTS;
            if matches!(self.slots[at], LeaseSlot::Empty) {
                self.slots[at] = LeaseSlot::Allocating;
                return LeaseClaim::Allocate(at);
            }
        }
        LeaseClaim::Full
    }

    fn finish(&mut self, generation: &Arc<()>, at: usize, made: Option<T>) -> Option<Arc<T>> {
        if !Arc::ptr_eq(&self.generation, generation) || !matches!(self.slots[at], LeaseSlot::Allocating) {
            return None;
        }
        let made = made.map(Arc::new);
        self.slots[at] = made.as_ref().map_or(LeaseSlot::Empty, |texture| LeaseSlot::Ready(texture.clone()));
        made
    }

    /// The textures made so far, in use or not.
    fn ready(&self) -> usize {
        self.slots.iter().filter(|slot| matches!(slot, LeaseSlot::Ready(_))).count()
    }
}

enum CapturePool {
    Legacy([Capture; CAPTURE_SLOTS]),
    Leased(LeasePool<CaptureTexture>),
}

impl CapturePool {
    fn leased(&self) -> bool {
        matches!(self, Self::Leased(_))
    }
}

#[cfg(test)]
mod lease_pool_tests {
    use super::{CAPTURE_SLOTS, LeaseClaim, LeasePool};
    use std::sync::Arc;

    fn take(pool: &mut LeasePool<u32>, id: usize, allocs: &mut u32) -> Arc<u32> {
        match pool.claim(id) {
            LeaseClaim::Reuse(texture) => texture,
            LeaseClaim::Allocate(at) => {
                *allocs += 1;
                let generation = pool.generation.clone();
                pool.finish(&generation, at, Some(*allocs)).unwrap()
            }
            LeaseClaim::Full => panic!("expected free capture"),
        }
    }

    #[test]
    fn one_sequential_capture_allocates_once_and_two_in_flight_only_allocate_two() {
        let mut pool = LeasePool::new();
        let mut allocs = 0;
        for id in 0..1000 {
            let capture = take(&mut pool, id, &mut allocs);
            assert_eq!(*capture, 1);
            drop(capture);
        }
        assert_eq!(allocs, 1);
        let mut previous = take(&mut pool, 0, &mut allocs);
        for id in 1..1000 {
            let next = take(&mut pool, id, &mut allocs);
            assert!(!Arc::ptr_eq(&previous, &next), "an earlier read still holds its capture");
            previous = next;
        }
        assert_eq!(allocs, 2);
        assert_eq!(pool.ready(), 2, "what the log says a run needs");
    }

    #[test]
    fn recording_and_last_consumer_hold_independent_leases_even_if_pending_is_discarded() {
        let mut pool = LeasePool::new();
        let mut allocs = 0;
        let capture = take(&mut pool, 0, &mut allocs);
        let recorded_list = capture.clone();
        let present_consumer = capture.clone();
        drop(capture); // pending/submitted record gone
        let mut blockers: Vec<_> = (1..CAPTURE_SLOTS).map(|id| take(&mut pool, id, &mut allocs)).collect();
        assert_eq!(allocs, CAPTURE_SLOTS as u32);
        assert!(matches!(pool.claim(0), LeaseClaim::Full));
        drop(recorded_list); // producing list done, consumer still reads
        assert!(matches!(pool.claim(0), LeaseClaim::Full));
        drop(present_consumer); // actual last consumer fence completed
        let returned = take(&mut pool, 0, &mut allocs);
        assert_eq!(*returned, 1);
        assert_eq!(allocs, CAPTURE_SLOTS as u32);
        blockers.clear();
    }

    #[test]
    fn reservations_count_toward_cap_and_failed_allocation_can_retry() {
        let mut pool: LeasePool<u32> = LeasePool::new();
        let mut positions = Vec::new();
        for id in 0..CAPTURE_SLOTS {
            let LeaseClaim::Allocate(at) = pool.claim(id) else { panic!("expected claim") };
            positions.push(at);
        }
        assert!(matches!(pool.claim(0), LeaseClaim::Full));
        let generation = pool.generation.clone();
        assert!(pool.finish(&generation, positions[0], None).is_none());
        let LeaseClaim::Allocate(at) = pool.claim(0) else { panic!("failure must give back reservation") };
        assert_eq!(at, positions[0]);
        assert_eq!(*pool.finish(&generation, at, Some(99)).unwrap(), 99);
    }

    #[test]
    fn a_resolution_or_provider_replacement_cannot_publish_an_old_allocation_or_reuse_a_live_capture() {
        let mut old = LeasePool::new();
        let mut allocs = 0;
        let live = take(&mut old, 0, &mut allocs);
        let weak = Arc::downgrade(&live);
        let LeaseClaim::Allocate(at) = old.claim(1) else { panic!("expected another allocation") };
        let old_generation = old.generation.clone();

        let mut new: LeasePool<u32> = LeasePool::new();
        let LeaseClaim::Allocate(new_at) = new.claim(at) else { panic!("new pool") };
        assert!(new.finish(&old_generation, new_at, Some(100)).is_none());
        let new_generation = new.generation.clone();
        assert_eq!(*new.finish(&new_generation, new_at, Some(101)).unwrap(), 101);
        drop(old);
        assert!(weak.upgrade().is_some(), "consumer owns the old capture after detachment");
        drop(live);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn a_failed_signal_quarantine_never_allows_the_capture_to_be_written_again() {
        let mut pool = LeasePool::new();
        let mut allocs = 0;
        let capture = take(&mut pool, 0, &mut allocs);
        let quarantine = capture.clone();
        drop(capture);
        for id in 1..100 {
            let next = take(&mut pool, id, &mut allocs);
            assert!(!Arc::ptr_eq(&next, &quarantine));
        }
        assert_eq!(allocs, 2);
    }
}

/// The textures the copies go to in turn, with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    pool: CapturePool,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

/// Sticky after a Streamline present: a detached manual pool must never
/// be reused when the present provider changes. Updated under HUD_TEXTURES;
/// the provider may skip that lock only after an Acquire observes detachment.
static STREAMLINE_SEEN: AtomicBool = AtomicBool::new(false);

// A failed manual run may have submitted work before failing to signal.
// Retain those leases until shutdown, not the preceding fence's value.
static QUARANTINED: Mutex<Vec<Capture>> = Mutex::new(Vec::new());

fn lazy_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_FG_HUDLESS_LAZY", value).unwrap_or(false)
}

fn lazy_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| lazy_value(std::env::var_os("LARP_FG_HUDLESS_LAZY").as_deref()))
}

fn leased_allowed(requested: bool, streamline_ready: bool, streamline_seen: bool) -> bool {
    requested && !streamline_ready && !streamline_seen
}

// Called under the pool lock. Publish the sticky flag only after detach;
// a second Streamline present may then bypass that lock.
fn detach_for_streamline(slot: &mut Option<HudlessTextures>, seen: &AtomicBool) -> Option<HudlessTextures> {
    let old = if slot.as_ref().is_some_and(|t| t.pool.leased()) { slot.take() } else { None };
    seen.store(true, Ordering::Release);
    old
}

#[cfg(feature = "diagnostics")]
static LEASE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static LEASE_REUSED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static LEASE_DISCARDED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static LEASE_FAILED: AtomicU64 = AtomicU64::new(0);

/// A failed submission did not prove the capture's last read completed.
/// Keep its lease even if the presentation's ordinary retirement runs.
pub(crate) fn quarantine(capture: &Capture) {
    if capture.leased {
        let mut held = lock(&QUARANTINED);
        if !held.iter().any(|other| Arc::ptr_eq(other, capture)) {
            held.push(capture.clone());
        }
    }
}

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let composite =
        triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                hashes = ?hashes,
                after_the_copy_in_its_list = list.hudless() != 0,
                "frame generation: this pipeline draws into the texture the title presents (the scene's \
                 composite does; an interface drawn here before the interface composite would be in the \
                 colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    let Some(layout) = list.layout_now(&host_texture) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return;
    };
    let Some(copy) = hudless_texture(texture, id) else { return };
    crate::cardzones::own(list, CARD_COPY);
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw uses (`before_shown_target` runs inside `if ran` after `prepare`
    // and before the draw call; `targets_used` emits no barriers for
    // title-owned presented textures, so `layout_now` is unchanged).
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(copy.texture(), texture) };
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
    list.keep(copy.texture());
    if copy.leased {
        // A dropped/evicted pending entry cannot release a still-recorded
        // or in-flight capture: the actual host list owns its lease too.
        list.hold(Box::new(copy.clone()));
    }
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

/// One of the four textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all four
/// are in use.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<Capture> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut ours = desc;
    ours.Format = format;
    ours.Flags = D3D12_RESOURCE_FLAG_NONE;
    ours.Alignment = 0;
    let make = |leased| crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST)
        .map(|texture| CaptureTexture { texture, leased });

    let mut slot = lock(&HUD_TEXTURES);
    let leased = leased_allowed(lazy_requested(), crate::slfg::ready(), STREAMLINE_SEEN.load(Ordering::Relaxed));
    let old = if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0 || t.pool.leased() != leased) {
        let pool = if leased {
            CapturePool::Leased(LeasePool::new())
        } else {
            static SAID: AtomicBool = AtomicBool::new(false);
            if lazy_requested() && !SAID.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    "frame generation: LARP_FG_HUDLESS_LAZY has no effect here, as the device goes or went \
                     through Streamline: the four textures for the colour without the interface are made at once (said once)"
                );
            }
            // Previous eager pool, with the same four-slot rotation.
            let textures = (0..CAPTURE_SLOTS)
                .map(|_| make(false).map(Arc::new))
                .collect::<Option<Vec<_>>>()?;
            CapturePool::Legacy(textures.try_into().ok()?)
        };
        slot.replace(HudlessTextures { size, format: format.0, pool })
    } else {
        None
    };

    match &mut slot.as_mut()?.pool {
        CapturePool::Leased(pool) => {
            let claim = pool.claim(id as usize);
            let generation = pool.generation.clone();
            drop(slot);
            drop(old);
            match claim {
                LeaseClaim::Reuse(texture) => {
                    #[cfg(feature = "diagnostics")]
                    LEASE_REUSED.fetch_add(1, Ordering::Relaxed);
                    Some(texture)
                }
                LeaseClaim::Allocate(at) => {
                    // Allocation can enter the driver. A resize or provider
                    // switch may have detached this pool while we were there.
                    let made = make(true);
                    #[cfg(feature = "diagnostics")]
                    if made.is_some() {
                        LEASE_ALLOCATED.fetch_add(1, Ordering::Relaxed);
                    } else {
                        LEASE_FAILED.fetch_add(1, Ordering::Relaxed);
                    }
                    let mut slot = lock(&HUD_TEXTURES);
                    let Some(HudlessTextures { pool: CapturePool::Leased(pool), .. }) = slot.as_mut() else {
                        drop(slot);
                        #[cfg(feature = "diagnostics")]
                        if made.is_some() {
                            LEASE_DISCARDED.fetch_add(1, Ordering::Relaxed);
                        }
                        drop(made);
                        return None;
                    };
                    if !Arc::ptr_eq(&pool.generation, &generation) {
                        drop(slot);
                        #[cfg(feature = "diagnostics")]
                        if made.is_some() {
                            LEASE_DISCARDED.fetch_add(1, Ordering::Relaxed);
                        }
                        drop(made);
                        return None;
                    }
                    let made = pool.finish(&generation, at, made);
                    let textures = pool.ready();
                    drop(slot);
                    // At most four to a size: the highest number is what a run needs of them.
                    if made.is_some() {
                        tracing::info!(
                            textures,
                            most = CAPTURE_SLOTS,
                            width = size[0],
                            height = size[1],
                            format = format.0,
                            "frame generation: one more texture made for the colour without the interface \
                             (LARP_FG_HUDLESS_LAZY)"
                        );
                    }
                    made
                }
                LeaseClaim::Full => {
                    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicBool = AtomicBool::new(false);
                    if !SAID.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            "frame generation: the four textures for the colour without the interface are all in \
                             use, so the interface is not kept out of this generated frame (LARP_FG_HUDLESS_LAZY; \
                             said once, counted)"
                        );
                    }
                    None
                }
            }
        }
        CapturePool::Legacy(textures) => {
            // A texture a copy still to be presented names is not written over.
            let pending = lock(&HUD_PENDING);
            let submitted = lock(&HUD_SUBMITTED);
            let busy = |t: &Capture| {
                let at = t.texture().as_raw() as usize;
                pending.iter().chain(submitted.iter()).any(|c| c.texture.texture().as_raw() as usize == at)
            };
            let found = (0..CAPTURE_SLOTS)
                .map(|i| (id as usize % CAPTURE_SLOTS + i) % CAPTURE_SLOTS)
                .find(|&at| !busy(&textures[at]))
                .map(|at| textures[at].clone());
            drop((submitted, pending, slot, old));
            if found.is_none() {
                HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
            }
            found
        }
    }
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    // Same lock order as hudless_texture: pending, then submitted.
    let mut pending = lock(&HUD_PENDING);
    let mut submitted = lock(&HUD_SUBMITTED);
    submit_copy(&mut pending, &mut submitted, id);
}

/// Move a recorded copy to the end of the bounded submission queue.
pub(crate) fn submit_copy<T>(pending: &mut Vec<Copied<T>>, submitted: &mut Vec<Copied<T>>, id: u64) {
    if let Some(i) = pending.iter().position(|c| c.id == id) {
        let copied = pending.swap_remove(i);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// Remove just this target's copies, in order, for release outside the queue lock.
pub(crate) fn discard_submitted_for_target<T>(submitted: &mut Vec<Copied<T>>, target: usize) -> Vec<Copied<T>> {
    submitted.extract_if(.., |c| c.target == target).collect()
}

/// A skipped frame never reaches `presented`. Retire its submitted colours
/// without registering the target as shown or consuming pending recordings.
pub(crate) fn discard_skipped_present(shown: &ID3D12Resource) {
    let discarded = {
        let mut submitted = lock(&HUD_SUBMITTED);
        discard_submitted_for_target(&mut submitted, shown.as_raw() as usize)
    };
    drop(discarded);
}

/// Take the first submitted colour and return any duplicates for release after unlocking.
pub(crate) fn take_presented_copy<T>(
    submitted: &mut Vec<Copied<T>>,
    target: usize,
) -> (Option<T>, Vec<Copied<T>>) {
    let mut matches = submitted.extract_if(.., |c| c.target == target);
    (matches.next().map(|c| c.texture), matches.collect())
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// frame's present to take.
pub(crate) fn presented(shown: &ID3D12Resource) -> Option<Capture> {
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let (first, duplicates) = take_presented_copy(&mut lock(&HUD_SUBMITTED), shown_addr);
    drop(duplicates);
    if first.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        tracing::debug!(
            allocated = LEASE_ALLOCATED.swap(0, Ordering::Relaxed),
            reused = LEASE_REUSED.swap(0, Ordering::Relaxed),
            discarded = LEASE_DISCARDED.swap(0, Ordering::Relaxed),
            failed = LEASE_FAILED.swap(0, Ordering::Relaxed),
            "hudless: leased capture allocations and reuses, last ten seconds"
        );
        tracing::debug!(
            copies = take(HUD_COPIES),
            tagged = take(HUD_TAGGED),
            missing = take(HUD_MISSING),
            composites = take(HUD_COMPOSITES),
            again = take(HUD_AGAIN),
            others = take(HUD_OTHERS),
            busy = take(HUD_BUSY),
            "frame generation: hudless copies, last ten seconds"
        );
    }
    first
}

/// The Streamline consumer still uses its existing source-retirement fences.
/// If routing ever changes, detach the entire leased pool before the captured
/// source is handed to that consumer. It cannot then be selected for reuse.
pub(crate) fn presented_streamline(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    if !STREAMLINE_SEEN.load(Ordering::Acquire) {
        let old = {
            let mut slot = lock(&HUD_TEXTURES);
            detach_for_streamline(&mut slot, &STREAMLINE_SEEN)
        };
        drop(old);
    }
    presented(shown).map(|capture| capture.texture().clone())
}

/// Releases the HUD-less capture textures once frame generation is off and
/// no pending or submitted copies still reference them.
pub(crate) fn reclaim_idle_textures() {
    if wanted() {
        return;
    }
    let Ok(mut slot) = HUD_TEXTURES.try_lock() else { return };
    if slot.is_none() {
        return;
    }
    let Ok(pending) = HUD_PENDING.try_lock() else { return };
    let Ok(submitted) = HUD_SUBMITTED.try_lock() else { return };
    if !pending.is_empty() || !submitted.is_empty() {
        return;
    }
    let old = slot.take();
    drop((submitted, pending, slot));
    if let Some(HudlessTextures { pool: CapturePool::Legacy(textures), .. }) = old {
        // Preserve the legacy path's retirement. Leased captures are held
        // by their actual producers/consumers and need no extra pool hold.
        crate::host::retire_references(textures.iter().map(|t| t.texture().clone()).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run with `cargo test -p larp-gpu --lib --locked -- --ignored --exact hudless::tests::discard_on_hardware`.
    #[test]
    #[ignore = "requires a hardware D3D12 device"]
    fn discard_on_hardware() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4,
        };

        crate::host::alone_in_process::alone(module_path!(), "discard_on_hardware", &[], || {
            let adapter = crate::host::host().and_then(|host| {
                // SAFETY: query the live device's adapter through a local DXGI factory.
                unsafe {
                    CreateDXGIFactory1::<IDXGIFactory4>().ok()?
                        .EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()).ok()?
                        .GetDesc1().ok()
                }
            });
            let Some(card) = adapter.filter(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0) else {
                eprintln!("skipped: no host GPU here");
                return;
            };
            println!("hudless: {}", String::from_utf16_lossy(&card.Description).trim_end_matches('\0'));
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 16,
                Height: 16,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let make = || crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_COPY_DEST).expect("test texture");
            let (a, b, copy_b, future) = (make(), make(), make(), make());
            let record = |id, target: &ID3D12Resource, texture| Copied {
                id, target: target.as_raw() as usize, texture: Arc::new(CaptureTexture { texture, leased: false }),
            };
            let recordings = [
                record(20, &a, make()),
                record(21, &b, copy_b.clone()),
                record(22, &a, future.clone()),
                record(23, &a, make()),
            ];
            lock(&HUD_PENDING).extend(recordings);
            for id in [20, 21, 23] {
                submitted(id);
            }
            let queued = || lock(&HUD_SUBMITTED).iter().map(|c| c.id).collect::<Vec<_>>();
            assert_eq!(queued(), [20, 21, 23]);
            let stats = || HUD_COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
            let shown = || (SHOWN_NEXT.load(Ordering::Relaxed), SHOWN.each_ref().map(|s| s.load(Ordering::Relaxed)));
            let before = (stats(), shown());
            discard_skipped_present(&a);
            assert_eq!((stats(), shown()), before);
            assert_eq!(queued(), [21]);
            assert!(presented(&a).is_none());
            assert_eq!(presented(&b).map(|c| c.texture().clone()), Some(copy_b));
            submitted(22);
            assert_eq!(presented(&a).map(|c| c.texture().clone()), Some(future));
            assert!(lock(&HUD_PENDING).is_empty());
            assert!(lock(&HUD_SUBMITTED).is_empty());
        });
    }

    #[test]
    fn submission_order_survives_eviction_presentation_and_discard() {
        let mut pending: Vec<_> = (1..=10).map(|id| Copied { id, target: id as usize % 3, texture: id }).collect();
        let mut submitted = Vec::new();
        for id in [2, 1, 4, 3, 5, 6, 8, 7, 9, 4, 42] {
            submit_copy(&mut pending, &mut submitted, id);
        }
        assert_eq!(pending.iter().map(|c| c.id).collect::<Vec<_>>(), [10]);
        let ids = |copies: &[Copied<u64>]| copies.iter().map(|c| c.texture).collect::<Vec<_>>();
        assert_eq!(ids(&submitted), [1, 4, 3, 5, 6, 8, 7, 9]);
        let (first, extras) = take_presented_copy(&mut submitted, 1);
        assert_eq!(first, Some(1));
        assert_eq!(ids(&extras), [4, 7]);
        assert_eq!(ids(&submitted), [3, 5, 6, 8, 9]);
        assert_eq!(ids(&discard_submitted_for_target(&mut submitted, 0)), [3, 6, 9]);
        assert_eq!(ids(&submitted), [5, 8]);
        assert_eq!(take_presented_copy(&mut submitted, 0).0, None);
    }

    #[test]
    fn a_streamline_handoff_detaches_the_leased_pool_and_permanently_disables_reuse() {
        let seen = AtomicBool::new(false);
        let mut slot = Some(HudlessTextures { size: [1920, 1080], format: 28, pool: CapturePool::Leased(LeasePool::new()) });
        assert!(leased_allowed(true, false, false));
        assert!(!leased_allowed(true, true, false), "guard even before a Streamline present");
        assert!(!leased_allowed(false, false, false));
        let detached = detach_for_streamline(&mut slot, &seen);
        assert!(detached.is_some());
        assert!(slot.is_none());
        assert!(seen.load(Ordering::Acquire));
        assert!(!leased_allowed(true, false, seen.load(Ordering::Acquire)), "still disabled after provider fallback");
        assert!(detach_for_streamline(&mut slot, &seen).is_none());
    }

    #[test]
    fn lazy_capture_requires_an_explicit_on_word() {
        use std::ffi::OsStr;
        assert!(!lazy_value(None));
        for value in ["", "0", "off", " false ", "no", "maybe", "2"] {
            assert!(!lazy_value(Some(OsStr::new(value))), "{value:?}");
        }
        for value in ["1", "on", " true ", "yes"] {
            assert!(lazy_value(Some(OsStr::new(value))), "{value:?}");
        }
    }

    #[test]
    fn hudless_off_words_are_case_insensitive() {
        for value in [
            "0", "off", "OFF", "Off", "oFf", " off ", "false", "FALSE", "False", "fAlSe",
            " FALSE ", "no", "NO", "No", "nO",
        ] {
            assert!(
                larp_core::switch::match_word(value, &["0", "off", "false", "no"]).is_some(),
                "{value:?} should switch the capture off"
            );
        }
        for value in ["", "1", "on", "true", "yes", "offf", "nop"] {
            assert!(
                larp_core::switch::match_word(value, &["0", "off", "false", "no"]).is_none(),
                "{value:?} should leave the capture on"
            );
        }
    }
}
