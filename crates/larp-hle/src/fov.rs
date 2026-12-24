//! The gameplay camera's field of view, build 1.0.2.1 only: the settings'
//! four `fov_*` rows (third and first person, on foot and in a vehicle).
//!
//! The title keeps the frame of the camera it renders (matrix, then at
//! `+0x50` the vertical field of view in degrees, near and far), copies it
//! each tick and makes the main viewport from the copy. The one call that
//! does that is redirected and the copy's field of view widened: the
//! projection, culling, the upscaler's and frame generation's camera all
//! follow from the viewport, and the title's own frame is not written, so
//! nothing compounds. Cutscenes and cinematic cameras are left alone.
//!
//! A value chosen is the horizontal field of view at 16:9 that the title's
//! normal view ([`TITLE_VERTICAL`]) becomes; other views are widened by the
//! same factor on the tangent of the half angle, less the more the title
//! has zoomed in (none from [`ZOOM_VERTICAL`] down, a weapon's scope). A
//! choice never narrows the title's view.

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use larp_game::settings::FovView;
use larp_loader::callhook::{self, Regs};

use crate::vehicle::{self, Seat};

/// The first 16 hex digits of build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// `0x144a24896: call 0x140874e80`, the viewport made from a camera frame
/// (`rcx` the viewport, `rdx` the frame).
const VIEWPORT_CALL_SITE: usize = 0x04a2_4896;
const VIEWPORT_FROM_FRAME: usize = 0x0087_4e80;
/// The vertical field of view in a camera frame, degrees (`f32`).
const FRAME_FOV: usize = 0x50;

/// The title's normal gameplay field of view, vertical degrees: third person
/// on foot (49.6 read in play). First person reads about 54 on foot and 43 in
/// a vehicle, so a value chosen comes out wider or narrower there.
const TITLE_VERTICAL: f32 = 50.0;
/// At and below this the title is zoomed in: not widened.
const ZOOM_VERTICAL: f32 = 20.0;
/// No view is made wider than this, vertical degrees.
const WIDEST_VERTICAL: f32 = 130.0;
/// The time constant of the change from one view's factor to another's.
const EASE_SECONDS: f32 = 0.15;

/// The horizontal degrees chosen for each view, `f32` bits; 0 the title's.
static CHOSEN: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Choice bits keep the hook active; the easing bit keeps it alive while
/// returning to the title's field of view after the last choice is cleared.
const EASING_ACTIVE: u8 = 1 << 4;
const CHOICE_ACTIVE: u8 = EASING_ACTIVE - 1;
static ACTIVE: AtomicU8 = AtomicU8::new(0);

fn update_choice_activity(active: &AtomicU8, slot: usize, bits: u32) {
    let bit = 1u8 << slot;
    if bits == 0 {
        active.fetch_and(!bit, Ordering::Release);
    } else {
        active.fetch_or(bit, Ordering::Release);
    }
}

fn update_easing_activity(active: &AtomicU8, factor: f32) {
    if factor == 1.0 {
        active.fetch_and(!EASING_ACTIVE, Ordering::Release);
    } else {
        active.fetch_or(EASING_ACTIVE, Ordering::Release);
    }
}

fn active() -> bool {
    ACTIVE.load(Ordering::Acquire) != 0
}

fn slot(view: FovView) -> usize {
    match view {
        FovView::ThirdOnFoot => 0,
        FovView::ThirdVehicle => 1,
        FovView::FirstOnFoot => 2,
        FovView::FirstVehicle => 3,
    }
}

/// The option's value for `view` (`crate::settings`); `None` the title's.
pub fn set(view: FovView, horizontal: Option<f32>) {
    let slot = slot(view);
    let bits = horizontal.map_or(0, f32::to_bits);
    CHOSEN[slot].store(bits, Ordering::Release);
    update_choice_activity(&ACTIVE, slot, bits);
    if bits == 0 {
        forget_easing_time_if_idle(&ACTIVE, &EASED);
    }
}

/// The factor on the tangent of the half angle that makes the title's
/// normal view `horizontal` degrees wide at 16:9; at least 1.
fn factor_of(horizontal: f32) -> f32 {
    if horizontal <= 0.0 {
        return 1.0;
    }
    let wanted = (horizontal.to_radians() / 2.0).tan() * 9.0 / 16.0;
    (wanted / (TITLE_VERTICAL.to_radians() / 2.0).tan()).max(1.0)
}

/// The title's vertical `fov` widened by `factor`.
fn widened(fov: f32, factor: f32) -> f32 {
    if factor <= 1.0 || !(1.0..WIDEST_VERTICAL).contains(&fov) {
        return fov;
    }
    let weight = ((fov - ZOOM_VERTICAL) / (TITLE_VERTICAL - ZOOM_VERTICAL)).clamp(0.0, 1.0);
    if weight == 0.0 {
        return fov;
    }
    let factor = 1.0 + (factor - 1.0) * weight;
    let wide = 2.0 * ((fov.to_radians() / 2.0).tan() * factor).atan();
    wide.to_degrees().min(WIDEST_VERTICAL)
}

fn view_of(first_person: bool, seat: Seat) -> FovView {
    match (first_person, seat != Seat::None) {
        (false, false) => FovView::ThirdOnFoot,
        (false, true) => FovView::ThirdVehicle,
        (true, false) => FovView::FirstOnFoot,
        (true, true) => FovView::FirstVehicle,
    }
}

/// The view in play last seen, held while a menu or pause is up: 0 none, else
/// its [`slot`] and 1. Kept apart from [`EASED`], as the hook also stores it
/// at rest, where it takes no lock and reads no clock.
struct Held(AtomicU8);

static HELD: Held = Held(AtomicU8::new(0));

impl Held {
    fn get(&self) -> Option<FovView> {
        match self.0.load(Ordering::Acquire) {
            1 => Some(FovView::ThirdOnFoot),
            2 => Some(FovView::ThirdVehicle),
            3 => Some(FovView::FirstOnFoot),
            4 => Some(FovView::FirstVehicle),
            _ => None,
        }
    }

    /// The view for this tick: `now` in play, else the one held.
    fn see(&self, playing: bool, now: impl FnOnce() -> Option<FovView>) -> Option<FovView> {
        if !playing {
            return self.get();
        }
        let view = now();
        self.0
            .store(view.map_or(0, |v| slot(v) as u8 + 1), Ordering::Release);
        view
    }
}

struct Eased {
    /// The view of the tick before.
    view: Option<FovView>,
    factor: f32,
    at: Option<Instant>,
}

impl Eased {
    /// The factor for this tick: eased from one view to another, at once
    /// into and out of a camera that is not ours (a cut).
    fn step(&mut self, view: Option<FovView>, wanted: f32, seconds: f32) -> f32 {
        let cut = self.view.is_none() || view.is_none();
        self.view = view;
        let part = if cut {
            1.0
        } else {
            1.0 - (-seconds / EASE_SECONDS).exp()
        };
        self.factor += (wanted - self.factor) * part;
        if (self.factor - wanted).abs() < 0.001 {
            self.factor = wanted;
        }
        self.factor
    }

    /// [`Eased::step`] with the time since the last tick. At rest in the
    /// title's view the time is forgotten: the hook may not run again until
    /// something is chosen, and that long gap would make the ease a jump.
    fn tick(&mut self, view: Option<FovView>, wanted: f32, now: Instant) -> f32 {
        let seconds = self
            .at
            .map_or(0.0, |was| now.duration_since(was).as_secs_f32());
        let factor = self.step(view, wanted, seconds);
        self.at = (factor != 1.0 || wanted != 1.0).then_some(now);
        factor
    }
}

static EASED: Mutex<Eased> = Mutex::new(Eased {
    view: None,
    factor: 1.0,
    at: None,
});

/// Forget a completed ease when the last choice makes the hook idle.
/// If the factor is still changing, EASING_ACTIVE keeps the hook alive.
fn forget_easing_time_if_idle(active: &AtomicU8, eased: &Mutex<Eased>) {
    if active.load(Ordering::Acquire) & CHOICE_ACTIVE != 0 {
        return;
    }

    let mut eased = eased.lock().unwrap_or_else(PoisonError::into_inner);
    if eased.factor == 1.0 {
        eased.at = None;
    }
    update_easing_activity(active, eased.factor);
}

/// The view the title renders now; `None` for a cutscene or cinematic
/// camera, or before the first tick in play.
fn current_view() -> Option<FovView> {
    HELD.see(vehicle::playing(), || {
        (!vehicle::is_cinematic_camera_active())
            .then(|| view_of(crate::firstperson::on(), vehicle::seat()))
    })
}

fn adjusted(fov: f32) -> f32 {
    let mut eased = EASED.lock().unwrap_or_else(PoisonError::into_inner);
    // Also the ticks at rest count as the tick before.
    eased.view = HELD.get();
    let view = current_view();
    let wanted = view.map_or(1.0, |v| {
        factor_of(f32::from_bits(CHOSEN[slot(v)].load(Ordering::Acquire)))
    });
    let was_easing = eased.factor != 1.0;
    let factor = eased.tick(view, wanted, Instant::now());
    if was_easing != (factor != 1.0) {
        update_easing_activity(&ACTIVE, factor);
    }
    widened(fov, factor)
}

/// Before the viewport is made: the camera frame's field of view widened.
unsafe extern "C" fn making_viewport(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let frame = unsafe { (*regs).rdx } as usize;
    if frame == 0 {
        return;
    }
    if !active() {
        // Nothing to widen. The view is still kept, so that a first choice
        // made in a paused menu shows at once.
        let _ = std::panic::catch_unwind(current_view);
        return;
    }
    let at = (frame + FRAME_FOV) as *mut f32;
    // SAFETY: the call's second argument, the title's local copy of the camera frame.
    let fov = unsafe { at.read_unaligned() };
    if let Ok(made) = std::panic::catch_unwind(|| adjusted(fov))
        && made != fov
    {
        // SAFETY: as above.
        unsafe { at.write_unaligned(made) };
    }
}

/// Redirects the call that makes the main viewport, if the image is build
/// 1.0.2.1 (`blake3_hex`).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("field of view: not for this build, the FOV options do nothing");
        return;
    }
    // SAFETY: the caller's promise; the bytes are checked to be that call first.
    match unsafe {
        callhook::redirect_call(
            base + VIEWPORT_CALL_SITE,
            base + VIEWPORT_FROM_FRAME,
            making_viewport,
        )
    } {
        Ok(()) => {
            // SAFETY: the caller's image, of the build checked above.
            unsafe { vehicle::know_image(base) };
            tracing::info!("field of view: hook installed (F10, the four FOV rows)");
        }
        Err(e) => {
            tracing::warn!(error = %e, "field of view: not hooked, the FOV options do nothing")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewport_hook_stays_active_through_the_ease_out() {
        let active = AtomicU8::new(0);
        update_choice_activity(&active, 0, 100.0f32.to_bits());
        update_choice_activity(&active, 1, 110.0f32.to_bits());
        assert_eq!(active.load(Ordering::Relaxed), 0b0011);

        update_choice_activity(&active, 0, 0);
        assert_eq!(active.load(Ordering::Relaxed), 0b0010);

        update_easing_activity(&active, 1.5);
        assert_eq!(active.load(Ordering::Relaxed), 0b1_0010);

        update_choice_activity(&active, 1, 0);
        assert_eq!(active.load(Ordering::Relaxed), EASING_ACTIVE);

        update_easing_activity(&active, 1.0);
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn clearing_the_last_choice_without_a_final_hook_tick_forgets_idle_time() {
        use std::time::Duration;

        let active = AtomicU8::new(0b0001);
        let start = Instant::now();
        let eased = Mutex::new(Eased {
            view: Some(FovView::ThirdOnFoot),
            factor: 1.0,
            at: Some(start),
        });

        update_choice_activity(&active, 0, 0);
        forget_easing_time_if_idle(&active, &eased);
        assert_eq!(active.load(Ordering::Relaxed), 0);
        assert!(eased.lock().unwrap().at.is_none());

        update_choice_activity(&active, 0, 1.5f32.to_bits());
        assert_eq!(active.load(Ordering::Relaxed), 0b0001);

        let later = start + Duration::from_secs(600);
        let mut eased = eased.into_inner().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(eased.tick(Some(FovView::ThirdOnFoot), 1.5, later), 1.0);
        let next = eased.tick(
            Some(FovView::ThirdOnFoot),
            1.5,
            later + Duration::from_millis(16),
        );
        assert!(next > 1.0 && next < 1.2);
    }

    #[test]
    fn clearing_the_last_choice_keeps_the_hook_active_during_ease_out() {
        let active = AtomicU8::new(0b0001);
        let start = Instant::now();
        let eased = Mutex::new(Eased {
            view: Some(FovView::ThirdOnFoot),
            factor: 1.5,
            at: Some(start),
        });

        update_choice_activity(&active, 0, 0);
        forget_easing_time_if_idle(&active, &eased);

        assert_eq!(active.load(Ordering::Relaxed), EASING_ACTIVE);
        assert_eq!(eased.lock().unwrap().at, Some(start));
    }

    fn horizontal_at_16_by_9(vertical: f32) -> f32 {
        (2.0 * ((vertical.to_radians() / 2.0).tan() * 16.0 / 9.0).atan()).to_degrees()
    }

    #[test]
    fn the_titles_normal_view_becomes_the_width_chosen() {
        for chosen in [80.0, 100.0, 120.0] {
            let made = widened(TITLE_VERTICAL, factor_of(chosen));
            assert!(
                (horizontal_at_16_by_9(made) - chosen).abs() < 0.01,
                "{chosen}: {made}"
            );
        }
    }

    #[test]
    fn the_titles_view_is_untouched_by_default_and_never_narrowed() {
        assert_eq!(widened(TITLE_VERTICAL, factor_of(0.0)), TITLE_VERTICAL);
        assert_eq!(widened(TITLE_VERTICAL, factor_of(60.0)), TITLE_VERTICAL);
    }

    #[test]
    fn a_zoomed_view_is_widened_less_and_a_scope_not_at_all() {
        let factor = factor_of(120.0);
        assert_eq!(widened(ZOOM_VERTICAL, factor), ZOOM_VERTICAL);
        assert_eq!(widened(8.0, factor), 8.0);
        let aiming = widened(35.0, factor);
        assert!(
            aiming > 35.0 && aiming < widened(TITLE_VERTICAL, factor),
            "{aiming}"
        );
        assert!(widened(100.0, factor) <= WIDEST_VERTICAL);
    }

    #[test]
    fn the_factor_eases_between_views_and_cuts_to_a_cutscene() {
        let mut eased = Eased {
            view: None,
            factor: 1.0,
            at: None,
        };
        assert_eq!(eased.step(Some(FovView::ThirdOnFoot), 1.5, 0.0), 1.5);
        let next = eased.step(Some(FovView::ThirdVehicle), 2.0, 0.016);
        assert!(next > 1.5 && next < 2.0, "{next}");
        assert_eq!(eased.step(None, 1.0, 0.016), 1.0);
    }

    #[test]
    fn a_choice_after_a_long_rest_still_eases_in() {
        use std::time::Duration;
        let view = Some(FovView::ThirdOnFoot);
        let start = Instant::now();
        let mut eased = Eased {
            view,
            factor: 1.5,
            at: Some(start),
        };
        // Back to the title's view, where the hook stops running.
        assert_eq!(eased.tick(view, 1.0, start + Duration::from_secs(5)), 1.0);
        let later = start + Duration::from_secs(600);
        assert_eq!(eased.tick(view, 1.5, later), 1.0);
        let next = eased.tick(view, 1.5, later + Duration::from_millis(16));
        assert!(next > 1.0 && next < 1.2, "{next}");
    }

    #[test]
    fn a_first_choice_in_a_paused_menu_has_the_view_seen_at_rest() {
        use std::time::Duration;
        let views = [
            FovView::ThirdOnFoot,
            FovView::ThirdVehicle,
            FovView::FirstOnFoot,
            FovView::FirstVehicle,
        ];
        for view in views {
            let held = Held(AtomicU8::new(0));
            assert_eq!(held.see(false, || unreachable!()), None);
            // At rest in play, then paused.
            held.see(true, || Some(view));
            let mut eased = Eased {
                view: held.get(),
                factor: 1.0,
                at: None,
            };
            let paused = held.see(false, || unreachable!());
            assert_eq!(paused, Some(view));
            // It eases in while the menu is still up.
            let start = Instant::now();
            assert_eq!(eased.tick(paused, 1.5, start), 1.0);
            let next = eased.tick(paused, 1.5, start + Duration::from_millis(16));
            assert!(next > 1.0 && next < 1.2, "{next}");
            // A cutscene lets go of it.
            held.see(true, || None);
            assert_eq!(held.see(false, || unreachable!()), None);
        }
    }

    #[test]
    fn each_view_has_its_own_slot() {
        assert_eq!(view_of(false, Seat::None), FovView::ThirdOnFoot);
        assert_eq!(view_of(false, Seat::Passenger), FovView::ThirdVehicle);
        assert_eq!(view_of(true, Seat::None), FovView::FirstOnFoot);
        assert_eq!(view_of(true, Seat::AircraftPilot), FovView::FirstVehicle);
        let slots = [
            FovView::ThirdOnFoot,
            FovView::ThirdVehicle,
            FovView::FirstOnFoot,
            FovView::FirstVehicle,
        ]
        .map(slot);
        assert_eq!(slots, [0, 1, 2, 3]);
    }
}
