//! A water prepass reads the surface after opaque geometry. Snapshot its two inputs
//! while the title still binds them. A list holds both ends of each GPU use.
//! The pool owns no descriptor slots and never rewrites an in-flight pair.

use super::{
    convert,
    hit::{self, SnapshotPair},
};
use crate::{descriptor::View, host::HostList, resource::held_texture};
use std::sync::{Arc, Mutex, OnceLock, atomic::Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(super) const SURFACE: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
pub(super) const DEPTH: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
pub(super) const COPY: &str = r#"
Texture2D<float4> surface : register(t0);
Texture2D<float> depth : register(t1);
RWTexture2D<unorm float4> saved : register(u0);
RWTexture2D<float> saved_depth : register(u1);
cbuffer Params : register(b0) { uint width; uint height; };
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < width && id.y < height) {
        saved[id.xy] = surface[id.xy];
        saved_depth[id.xy] = depth[id.xy];
    }
}
"#;

const SWITCH: &str = "LARP_RR_WATER";
const MAX_PAIRS: usize = 3;

fn setting(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in(SWITCH, value).unwrap_or(false)
}

/// Read once, only on the RR path.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| setting(std::env::var_os(SWITCH).as_deref()))
}

#[derive(Default)]
struct Route {
    view: Option<([u32; 2], u64)>,
    capture: Option<(u64, u64)>,
    submitted: bool,
    blocked: Option<u64>,
    last_water: Option<u64>,
}

impl Route {
    // Lists for consecutive frames can be recorded in parallel. Late work
    // must not consume a newer pair or reopen an already rejected frame.
    fn stale(&self, frame: u64) -> bool {
        self.capture.is_some_and(|(last, _)| frame < last)
            || self.blocked.is_some_and(|last| frame < last)
            || self.last_water.is_some_and(|last| frame < last)
            || self.view.is_some_and(|(_, last)| frame < last)
    }

    fn begin(&mut self, size: [u32; 2], frame: u64, list: u64) -> bool {
        if !self
            .view
            .is_some_and(|(s, f)| s == size && super::fresh(f, frame))
            || self.stale(frame)
            || self.blocked == Some(frame)
        {
            return false;
        }
        if self.capture.is_some_and(|(f, _)| f == frame) {
            self.blocked = Some(frame);
            self.capture = None;
            return false;
        }
        self.capture = Some((frame, list));
        self.submitted = false;
        true
    }

    // A replay of an inline conversion reruns only its own producer. Deferred
    // conversions can also use submitted producers through the one-shot SRV.
    fn take(&mut self, size: [u32; 2], frame: u64, list: u64, deferred: bool) -> bool {
        if self.stale(frame) {
            return false;
        }
        let same = self
            .view
            .replace((size, frame))
            .is_some_and(|(s, _)| s == size);
        self.blocked = Some(frame);
        self.capture
            .take()
            .is_some_and(|(f, l)| same && f == frame && (l == list || (deferred && self.submitted)))
    }

    fn discard(&mut self, frame: u64) {
        if self.stale(frame) {
            return;
        }
        if self.capture.is_some_and(|(f, _)| f <= frame) {
            self.capture = None;
        }
        self.blocked = Some(frame);
    }

    fn idle(&self, frame: u64) -> bool {
        self.last_water
            .is_some_and(|last| frame.saturating_sub(last) > super::FRESH_FRAMES)
    }
}

#[derive(Default)]
struct Water {
    route: Route,
    pool: Vec<Arc<SnapshotPair>>,
    ready: Option<Capture>,
}

// One recording may be executed more than once. Its copies always target
// the same pair, even while a later evaluation holds that pair out of the pool.
// Submission order on the graphics queue serializes submit and claim_water.
#[derive(Default)]
pub(super) struct Producer {
    first: OnceLock<()>,
    replay: OnceLock<()>,
    superseded: OnceLock<()>,
}

impl Producer {
    pub(super) fn supersede(&self) {
        let _ = self.superseded.set(());
    }

    pub(super) fn submit(&self) {
        if self.first.set(()).is_err() {
            let _ = self.replay.set(());
        }
    }

    /// Only the first submission can use a snapshot from an unreplayed producer.
    pub(super) fn claim(&self, submitted: &OnceLock<()>) -> bool {
        submitted.set(()).is_ok() && !self.replayed()
    }

    pub(super) fn replayed(&self) -> bool {
        self.replay.get().is_some()
    }
}

#[cfg(test)]
pub(super) fn previous_view(size: [u32; 2]) {
    release();
    water().route.view = Some((size, crate::frame::current()));
}

struct Capture {
    submitted_pass: Option<super::gbuffer::Bound>,
    producer: Arc<Producer>,
    pair: Arc<SnapshotPair>,
    // Weak identity prevents pointer reuse without keeping the title texture alive.
    scene: std::sync::Weak<crate::resource::HostTexture>,
}

fn same_scene<T>(saved: &std::sync::Weak<T>, current: &Arc<T>) -> bool {
    saved.ptr_eq(&Arc::downgrade(current))
}

impl Water {
    fn expire(&mut self, frame: u64) -> Option<Self> {
        if self.route.stale(frame) || !self.route.idle(frame) {
            return None;
        }
        let old = std::mem::take(self);
        // Dry evaluations still tell us the size of the next wet frame.
        self.route.view = old
            .route
            .view
            .filter(|&(_, last)| super::fresh(last, frame));
        self.route.blocked = old.route.blocked;
        Some(old)
    }
}

static WATER: Mutex<Water> = Mutex::new(Water {
    route: Route {
        view: None,
        capture: None,
        submitted: false,
        blocked: None,
        last_water: None,
    },
    pool: Vec::new(),
    ready: None,
});

fn water() -> std::sync::MutexGuard<'static, Water> {
    WATER.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn release() {
    let old = std::mem::take(&mut *water());
    drop(old);
}

/// Stop retaining textures when no further DLSS dispatch arrives.
pub(super) fn tick(frame: u64) {
    let old = water().expire(frame);
    drop(old);
}

/// One upscaler attempt owns its frame's capture, even if a missing input,
/// conventional depth or an early error prevents it from reaching `apply`.
pub(crate) struct Evaluation(pub(crate) u64);

impl Drop for Evaluation {
    fn drop(&mut self) {
        discard(self.0);
    }
}

fn discard(frame: u64) {
    water().route.discard(frame);
}

pub(super) fn submitted(recording: u64) {
    // A view can reuse the same scene depth and even the same G-buffer
    // resources. Pin the exact submission before a later pass replaces it.
    let Some(size) = water().ready.as_ref().map(|c| c.pair.grid) else {
        return;
    };
    let pass = super::gbuffer::latest_submitted_for(size).pass().ok();
    let mut w = water();
    if w.route.capture.is_some_and(|(_, l)| l == recording)
        && !w.route.submitted
        && let Some(capture) = w.ready.as_mut()
        && capture.pair.grid == size
    {
        capture.submitted_pass = pass;
        w.route.submitted = true;
    }
}

fn depth_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DEPTH,
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    })
}

fn depth_binding(format: DXGI_FORMAT, explicit: u32) -> Option<DXGI_FORMAT> {
    let view = depth_view(format)?;
    (explicit == view.0 as u32).then_some(view)
}

struct Bound {
    address: usize,
    texture: crate::resource::HeldTexture,
    format: u32,
}

/// Both tables must name complete, aligned descriptors in the same bound
/// view heap. descriptor::view reads title memory directly.
#[derive(Clone, Copy)]
pub(crate) struct Tables([u64; 3]);

impl Tables {
    // 049459e0c78e0d50 and 11276d0c8bbe180a sample table 1 at byte offsets
    // 288 and 96 (dwords 72 and 24). We require RGBA8 UNORM for the packed
    // surface and snapshot depth as R32_FLOAT. Table 0 dword 752 is the
    // scene key in 63381c3250b287fa (+3008 bytes), checked against the evaluation depth.
    pub(crate) fn new([scene, water]: [u64; 2], start: u64, end: u64) -> Option<Self> {
        let slot = |base: u64, words: u64| {
            let at = base.checked_add(words.checked_mul(4)?)?;
            (base != 0 && base.checked_sub(start)?.is_multiple_of(32) && at.checked_add(32)? <= end)
                .then_some(at)
        };
        Some(Self([
            slot(scene, super::SCENE_DEPTH)?,
            slot(water, 72)?,
            slot(water, 24)?,
        ]))
    }
}

fn bound(slot: u64) -> Option<Bound> {
    let source = crate::descriptor::view(slot)?;
    let (address, desc) = binding(source)?;
    let texture = held_texture(address)?;
    let format = match desc {
        Some(d) if crate::descriptor::host::in_texture(&texture.resource, &d, 4, false) => d[0],
        None if !crate::barriers::typeless(texture.format) => texture.format,
        _ => return None,
    };
    Some(Bound {
        address,
        texture,
        format,
    })
}

fn binding(view: View) -> Option<(usize, Option<[u32; 10]>)> {
    match view {
        View::Shader(r, None) => Some((r, None)),
        View::Shader(r, Some(d))
            if d[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32
                && d[2] == D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
                && d[4] == 0
                && d[5] != 0
                && d[6] == 0
                && d[7] == 0 =>
        {
            Some((r, Some(d)))
        }
        _ => None,
    }
}

/// Records after the indirect dispatch. True means the caller must restore title bindings.
pub(crate) fn capture(list: &HostList, table: Option<Tables>) -> bool {
    let frame = crate::frame::current();
    capture_with(table, |t| record(list, t, frame), || discard(frame))
}

fn capture_with(
    table: Option<Tables>,
    record: impl FnOnce(Tables) -> Option<()>,
    reject: impl FnOnce(),
) -> bool {
    if table.and_then(record).is_some() {
        return true;
    }
    // Even an ineligible dispatch or malformed second binding makes the first view ambiguous.
    reject();
    false
}

fn record(list: &HostList, Tables([scene, colour, z]): Tables, frame: u64) -> Option<()> {
    let Bound {
        address: scene_id,
        texture: scene_depth,
        format: sf,
    } = bound(scene)?;
    let Bound {
        address: a,
        texture: surface,
        format: af,
    } = bound(colour)?;
    let Bound {
        address: b,
        texture: depth,
        format: bf,
    } = bound(z)?;
    let size = [surface.width, surface.height];
    let view = depth_binding(DXGI_FORMAT(depth.format as i32), bf)?;
    let scene_view = depth_binding(DXGI_FORMAT(scene_depth.format as i32), sf)?;
    if size != [scene_depth.width, scene_depth.height]
        || size.contains(&0)
        || af != SURFACE.0 as u32
        || scene_id == b
    {
        return None;
    }
    for (address, t, fmt) in [
        (a, &surface, SURFACE),
        (b, &depth, view),
        (scene_id, &scene_depth, scene_view),
    ] {
        if crate::resource::alias_of(address as _).is_some() || !t.allows_srv_format(fmt.0 as u32) {
            return None;
        }
        convert::read_view(&t.resource, fmt.0 as u32, size).ok()?;
    }
    let id = list.id();
    let mut w = water();
    if !w.route.begin(size, frame, id) {
        return None;
    }
    // The pool always holds another reference to ready.
    w.ready = None;
    let reusable = w
        .pool
        .iter()
        .find(|p| p.grid == size && Arc::strong_count(p) == 1)
        .cloned();
    let new_pair = reusable.is_none();
    let full = w.pool.len() >= MAX_PAIRS;
    drop(w);
    let pair = hit::record_snapshot(list, &surface, &depth, Some(view), |device| {
        if let Some(pair) = reusable {
            // Pair with the release of the final list reference before reusing its textures.
            std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
            Some(pair)
        } else {
            if full || !convert::water_fits(device, size, frame) {
                return None;
            }
            let make = |fmt, label| hit::create_snapshot_texture(device, size, fmt, label);
            let pair = Arc::new(SnapshotPair {
                grid: size,
                textures: [
                    make(SURFACE, "RR water surface")?,
                    make(DEPTH, "RR water depth")?,
                ],
            });
            Some(pair)
        }
    })?;
    let producer = list
        .rr
        .water_producer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .clone();
    list.rr.water_noted.store(true, Relaxed);
    let mut w = water();
    if w.route.capture == Some((frame, id)) && (!new_pair || w.pool.len() < MAX_PAIRS) {
        if new_pair {
            w.pool.push(pair.clone());
        }
        w.route.last_water = Some(frame);
        w.ready = Some(Capture {
            submitted_pass: None,
            producer,
            pair,
            scene: Arc::downgrade(&scene_depth.host),
        });
    }
    Some(())
}

/// A guided evaluation counts only if NGX accepted it. A deferred conversion
/// knows whether the surface stays bound only at its first submission.
pub(crate) fn evaluated(recorded: Option<bool>, accepted: bool, prelude: Option<&Pending>) {
    if accepted && let Some(applied) = recorded {
        if applied && let Some(pending) = prelude {
            pending.0.store(true, Relaxed);
        } else {
            count(applied);
        }
    }
}

fn count(applied: bool) {
    let counter = if applied { &super::WATER_APPLIED } else { &super::WATER_REFUSED };
    counter.fetch_add(1, Relaxed);
}

/// Recording precedes submission. This flag only deduplicates statistics
/// across replays and publishes no resources, so relaxed ordering suffices.
#[derive(Default)]
pub(crate) struct Pending(std::sync::atomic::AtomicBool);

impl Pending {
    /// Count the final surface selection at most once per accepted evaluation.
    pub(crate) fn finish(&self, selected: bool) {
        if self.0.load(Relaxed) && self.0.swap(false, Relaxed) {
            count(selected);
        }
    }
}

/// Runs on the evaluation list, where the upscaler depth is readable even for a prelude.
pub(crate) fn apply(
    list: &HostList,
    state: &mut crate::draw::State,
    guides: &super::Guides,
    camera: Option<&crate::dlssfg::DispatchView>,
    scene: usize,
    raw: *mut std::ffi::c_void,
    size: [u32; 2],
    frame: u64,
) -> Option<()> {
    let mut w = water();
    if w.route.stale(frame) {
        return None;
    }
    let retired = w
        .route
        .view
        .is_some_and(|(s, _)| s != size)
        .then(|| std::mem::take(&mut *w));
    let external = w.route.capture.is_some_and(|(_, id)| id != list.id());
    let valid = w
        .route
        .take(size, frame, list.id(), !list.rr.has_inline_conversion());
    let pair = w.ready.take();
    drop(w);
    drop(retired);
    // Guides of a frame next to this one hold that frame's water, and other
    // lists may count on what they hold.
    if !valid || !guides.own {
        return None;
    }
    let (
        Some(Capture {
            submitted_pass,
            producer,
            pair,
            scene: saved,
        }),
        Some(depth),
    ) = (pair, held_texture(scene))
    else {
        return None;
    };
    if producer.superseded.get().is_some() {
        return None;
    }
    if external
        && !list
            .rr
            .prelude()
            .is_some_and(|pass| submitted_pass == Some(pass.picked))
    {
        return None;
    }
    if !same_scene(&saved, &depth.host)
        || depth.resource.as_raw() != raw
        || crate::resource::alias_of(scene as _).is_some()
    {
        return None;
    }
    let view = depth_view(DXGI_FORMAT(depth.format as i32))?;
    if !depth.allows_srv_format(view.0 as u32) {
        return None;
    }
    convert::water(
        list,
        guides,
        camera.map(convert::Camera::of),
        &pair,
        producer,
        &depth.resource,
        view,
    )?;
    list.rr.water_written.store(true, Relaxed);
    list.hold(Box::new(pair));
    list.keep(&depth.resource);
    state.after_foreign(list);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: [u32; 2] = [1280, 720];

    #[test]
    fn water_defaults_off_and_respects_the_shared_switch_parser() {
        assert!(!setting(None));
        assert!(setting(Some(" YES ".as_ref())));
        assert!(
            !setting(Some("".as_ref())),
            "clearing an override restores the default"
        );
        for off in ["0", "0 ", "off", "False", "no"] {
            assert!(!setting(Some(off.as_ref())), "{off}");
        }
    }

    #[test]
    fn captured_water_is_applied_once_and_reported_once_per_reader() {
        use super::super::{Alone, Since, minute_text, write_report};
        let _alone = Alone::new();
        let report = Since::new();
        let minute = Since::new();
        report.take();
        minute.take();
        evaluated(None, true, None);
        evaluated(Some(true), false, None);
        let mut route = Route::default();
        route.take(SIZE, 1, 7, true);
        assert!(capture_with(
            Tables::new([32, 64], 32, 4096),
            |Tables(slots)| {
                assert_eq!(slots, [3040, 352, 160]);
                route.begin(SIZE, 2, 7).then_some(())
            },
            || panic!("valid capture"),
        ));
        let producer = Producer::default();
        producer.submit();
        route.submitted = true;
        let submitted = OnceLock::new();
        let pending = Pending::default();
        evaluated(Some(route.take(SIZE, 2, 8, true)), true, Some(&pending));
        pending.finish(producer.claim(&submitted));
        pending.finish(producer.claim(&submitted));
        evaluated(Some(route.take(SIZE, 2, 8, true)), true, Some(&pending));
        let mut line = String::new();
        write_report(&mut line, true, &report.take());
        let suffix = ", water applied 1 frames, water refused 1 frames";
        assert!(line.ends_with(suffix), "{line}");
        let line = minute_text(true, &minute.take()).unwrap();
        assert!(line.ends_with(suffix), "{line}");
        for reader in [&report, &minute] {
            let counts = reader.take();
            assert_eq!((counts.water_applied, counts.water_refused), (0, 0));
        }
    }

    #[test]
    fn replay_refuses_pending_water_once_and_failed_evaluation_never_arms_it() {
        let _alone = super::super::Alone::new();
        let report = super::super::Since::new();
        report.take();
        let pending = Pending::default();
        evaluated(Some(true), false, Some(&pending));
        pending.finish(true);
        evaluated(Some(false), false, None);
        let producer = Producer::default();
        producer.submit();
        evaluated(Some(true), true, Some(&pending));
        let before = report.take();
        assert_eq!((before.water_applied, before.water_refused), (0, 0));
        producer.submit();
        pending.finish(producer.claim(&OnceLock::new()));
        pending.finish(true);
        let after = report.take();
        assert_eq!((after.water_applied, after.water_refused), (0, 1));
        evaluated(Some(true), true, None);
        let inline = report.take();
        assert_eq!((inline.water_applied, inline.water_refused), (1, 0));
    }

    #[test]
    fn only_a_single_ordered_prepass_reaches_its_own_frame() {
        let mut r = Route::default();
        assert!(!r.begin(SIZE, 1, 7));
        assert!(!r.take(SIZE, 1, 7, true));
        assert!(r.begin(SIZE, 2, 7));
        assert!(r.take(SIZE, 2, 7, true));
        assert!(!r.take(SIZE, 2, 7, true));
        assert!(r.begin(SIZE, 3, 7));
        assert!(!r.take(SIZE, 3, 8, true));
        assert!(r.begin(SIZE, 4, 7));
        r.submitted = true;
        assert!(r.take(SIZE, 4, 8, true));
        assert!(r.begin(SIZE, 5, 7));
        assert!(!r.begin(SIZE, 5, 8));
        assert!(!r.take(SIZE, 5, 7, true));
        assert!(r.begin(SIZE, 6, 7));
        assert!(!r.take(SIZE, 7, 7, true));
        assert!(r.begin(SIZE, 8, 7));
        assert!(!r.take([640, 360], 8, 7, true));
        r.take(SIZE, 9, 7, true);
        assert!(r.begin(SIZE, 10, 7));
        r.discard(10);
        assert!(!r.take(SIZE, 10, 7, true));
    }

    #[test]
    fn a_later_draw_on_the_producer_retires_its_water_before_submission() {
        let list = super::super::OnList::default();
        list.records_for(0);
        let producer = Arc::new(Producer::default());
        *list.water_producer.lock().unwrap() = Some(producer.clone());
        list.water_noted.store(true, Relaxed);
        list.note_gbuffer(super::super::gbuffer::candidate_for_test(SIZE), 1, 2);
        assert!(producer.superseded.get().is_some());
        assert!(!list.water_noted.load(Relaxed));
        assert!(list.own_gbuffer(SIZE).is_some());
    }

    /// The capture is a copy in textures of the layer's own, made ahead of the barrier.
    #[test]
    fn an_aliasing_barrier_behind_the_capture_leaves_it_its_water() {
        let alone = super::super::Alone::new();
        alone.active();
        let list = super::super::OnList::default();
        list.records_for(0);
        let producer = Arc::new(Producer::default());
        *list.water_producer.lock().unwrap() = Some(producer.clone());
        list.water_noted.store(true, Relaxed);
        list.note_aliasing_barrier(None, None, true);
        assert!(list.gbuffer_events().is_some(), "the barrier is kept");
        assert!(producer.superseded.get().is_none());
        assert!(list.water_noted.load(Relaxed));
    }

    #[test]
    fn replay_invalidates_a_previously_selected_pair() {
        let producer = Arc::new(Producer::default());
        producer.submit();
        let selected = producer.clone();
        assert!(!selected.replayed());
        producer.submit();
        assert!(selected.replayed());
        assert!(!selected.claim(&OnceLock::new()));
    }

    #[test]
    fn inline_replay_requires_its_own_water_producer() {
        let mut r = Route::default();
        r.take(SIZE, 1, 1, true);
        assert!(r.begin(SIZE, 2, 1));
        r.submitted = true;
        assert!(!r.take(SIZE, 2, 2, false));
        assert!(r.begin(SIZE, 3, 1));
        assert!(r.take(SIZE, 3, 1, false));
        assert!(r.begin(SIZE, 4, 1));
        r.submitted = true;
        assert!(r.take(SIZE, 4, 2, true));
    }

    #[test]
    fn late_work_cannot_take_or_reopen_the_next_frame() {
        let mut r = Route::default();
        r.take(SIZE, 1, 1, true);
        assert!(r.begin(SIZE, 3, 7));
        assert!(!r.take([640, 360], 2, 8, true));
        assert!(!r.begin(SIZE, 2, 8));
        r.discard(2);
        assert!(r.take(SIZE, 3, 7, true));
        assert!(r.begin(SIZE, 4, 7));
        assert!(!r.begin(SIZE, 4, 8));
        r.discard(3);
        assert!(!r.begin(SIZE, 4, 9));
        assert!(!r.take(SIZE, 4, 9, true));
        assert!(r.begin(SIZE, 5, 9));
    }

    #[test]
    fn skipped_evaluation_cannot_pass_water_to_another_view() {
        let _alone = super::super::Alone::new();
        water().route.take(SIZE, 1, 1, true);
        assert!(water().route.begin(SIZE, 2, 1));
        drop(Evaluation(2));
        assert!(!water().route.take(SIZE, 2, 1, true));
        assert!(water().route.begin(SIZE, 3, 1));
        assert!(water().route.take(SIZE, 3, 1, true));
    }

    #[test]
    fn dry_frames_and_reset_release_the_capture_even_when_rr_keeps_running() {
        let mut r = Route::default();
        r.take(SIZE, 1, 1, true);
        assert!(r.begin(SIZE, 2, 1));
        r.last_water = Some(2);
        assert!(r.take(SIZE, 2, 1, true));
        r.take(SIZE, 3, 1, true);
        r.take(SIZE, 4, 1, true);
        assert!(!r.idle(4));
        assert!(r.idle(5));
        let mut w = Water {
            route: r,
            ..Water::default()
        };
        assert!(w.expire(5).is_some());
        assert!(w.route.begin(SIZE, 5, 1));
        assert!(w.route.take(SIZE, 5, 1, true));
        let old = std::mem::take(&mut w);
        assert!(old.route.view.is_some());
        assert!(!w.route.begin(SIZE, 6, 1));
    }

    #[test]
    fn descriptors_must_fit_the_bound_heap_before_any_read() {
        let start = 32;
        let end = start + 752 * 4 + 32;
        assert!(Tables::new([start, start], start, end).is_some());
        for bases in [
            [0, start],
            [start, 1],
            [start + 1, start],
            [start, end - 32],
            [start + 32, start],
            [start, u64::MAX - 31],
        ] {
            assert!(Tables::new(bases, start, end).is_none());
        }
        assert!(Tables::new([start, start], start, end - 1).is_none());
    }

    #[test]
    fn ineligible_or_unreadable_second_dispatch_invalidates_the_first() {
        let valid = Tables::new([32, 64], 32, 4096);
        for table in [None, valid] {
            let mut r = Route::default();
            r.take(SIZE, 1, 1, true);
            assert!(capture_with(
                valid,
                |_| r.begin(SIZE, 2, 1).then_some(()),
                || panic!("eligible")
            ));
            assert!(!capture_with(table, |_| None, || r.discard(2)));
            assert!(!r.take(SIZE, 2, 1, true));
            assert!(!r.begin(SIZE, 2, 1));
        }
    }

    #[test]
    fn same_size_and_queue_order_cannot_substitute_for_scene_identity() {
        let a = Arc::new(SIZE);
        let b = Arc::new(SIZE);
        let saved = Arc::downgrade(&a);
        let mut r = Route::default();
        r.take(SIZE, 1, 7, true);
        assert!(r.begin(SIZE, 2, 7));
        r.submitted = true;
        assert!(r.take(SIZE, 2, 8, true));
        assert!(same_scene(&saved, &a));
        assert!(!same_scene(&saved, &b));
        drop(a);
        assert!(!same_scene(&saved, &b));
    }

    #[test]
    fn only_identity_mapped_surface_views_can_be_copied() {
        let mut d = [0; 10];
        d[0] = SURFACE.0 as u32;
        d[1] = D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32;
        d[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        d[5] = 1;
        assert_eq!(binding(View::Shader(7, Some(d))), Some((7, Some(d))));
        d[2] ^= 1;
        assert_eq!(binding(View::Shader(7, Some(d))), None);
    }

    #[test]
    fn explicit_depth_must_match_the_interpretation_used_for_visibility() {
        assert_eq!(
            depth_binding(DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UNORM.0 as u32),
            Some(DXGI_FORMAT_R16_UNORM)
        );
        assert_eq!(
            depth_binding(DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_FLOAT.0 as u32),
            None
        );
    }

    #[test]
    fn depth_views_refuse_typed_depth_stencil_and_float16() {
        assert_eq!(
            depth_view(DXGI_FORMAT_R32G8X24_TYPELESS),
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        );
        assert_eq!(depth_view(DXGI_FORMAT_R32_TYPELESS), Some(DEPTH));
        for format in [
            DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_D16_UNORM,
            DXGI_FORMAT_R16_FLOAT,
        ] {
            assert_eq!(depth_view(format), None);
        }
    }

    #[test]
    fn copy_compiles() {
        assert!(
            !crate::host::compile(COPY, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .unwrap()
                .is_empty()
        );
    }
}
