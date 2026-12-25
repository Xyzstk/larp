use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use larp_formats::gfx;

use super::{BLACK, Glyph, Refusal, WHITE, cap, icon_number, label, parameter_label, read_icons};

pub(super) const FIRST_ICON: u32 = 1024;
pub(super) const MOUSE_LEFT: u32 = 0x1000;
const GYM_SPACE_ICON: u32 = 10003;
pub(super) const UNBOUND_ICON: u32 = 8192;
pub(super) const MOVE_CLUSTER: u32 = 0x2000;
const LOOK_CLUSTER: u32 = 0x2001;
const MOUSE_MOVE: u32 = 0x2004;
const UP_DOWN_ICON: u32 = 0x2002;
pub(super) const SCROLL_ICON: u32 = 0x2003;
pub(super) const MAX_ICONS: usize = 6;

struct Bindings {
    sources: RwLock<Arc<HashMap<u32, Vec<u32>>>>,
    active: fn() -> bool,
}

impl Bindings {
    fn replace(&self, bindings: Vec<(u32, Vec<u32>)>) {
        *self.sources.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(bindings.into_iter().collect());
    }

    fn snapshot(&self) -> Arc<HashMap<u32, Vec<u32>>> {
        self.sources.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

static BINDINGS: OnceLock<Bindings> = OnceLock::new();
static DRAWN: OnceLock<HashSet<u32>> = OnceLock::new();
static DRESS_KEY: AtomicBool = AtomicBool::new(false);

/// Selects the R keycap for the contextual dress interaction.
pub fn dress_key_prompt(active: bool) { DRESS_KEY.store(active, Ordering::Release); }

static SHOWER_PROMPTS: AtomicBool = AtomicBool::new(false);

/// Selects the W/ASD movement cluster and R exit prompts during the shower interaction.
pub fn shower_prompts(active: bool) { SHOWER_PROMPTS.store(active, Ordering::Release); }

static AI_SCAN_PROMPTS: AtomicBool = AtomicBool::new(false);

/// Selects the T keycap for the back prompt in the AI scan phone app.
pub fn ai_scan_prompts(active: bool) { AI_SCAN_PROMPTS.store(active, Ordering::Release); }

static TALK_CHOICE: AtomicBool = AtomicBool::new(false);
static DANCE_STOP: AtomicBool = AtomicBool::new(false);

/// Selects the contextual F dialogue choice and R minigame exit prompts.
pub fn context_interaction_prompts(talk: bool, dance: bool) {
    TALK_CHOICE.store(talk, Ordering::Release);
    DANCE_STOP.store(dance, Ordering::Release);
}

static BINOCULAR_MOUSE: AtomicBool = AtomicBool::new(false);

/// Selects the unpressed mouse icon in the binocular selection hint.
pub fn binocular_mouse_prompt(active: bool) { BINOCULAR_MOUSE.store(active, Ordering::Release); }

pub(super) fn binocular_mouse_active() -> bool {
    BINOCULAR_MOUSE.load(Ordering::Acquire) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}

static FOOT_SHOP_HINTS: AtomicBool = AtomicBool::new(false);
static AMMO_REFILL: AtomicBool = AtomicBool::new(false);
static OUTFIT_SAVE: AtomicBool = AtomicBool::new(false);

/// Selects shop style, ammunition refill and outfit-save hints.
pub fn shop_extra_prompts(shop: bool, ammo: bool, outfit: bool) {
    FOOT_SHOP_HINTS.store(shop, Ordering::Release);
    AMMO_REFILL.store(ammo, Ordering::Release);
    OUTFIT_SAVE.store(outfit, Ordering::Release);
}

static BUDDY_AVAILABLE: AtomicBool = AtomicBool::new(false);
static BUDDY_SPLIT_SHOWN: AtomicBool = AtomicBool::new(false);

/// Activates companion remapping once the split-up prompt is visible.
pub fn buddy_menu_bindings(available: bool) -> bool {
    BUDDY_AVAILABLE.store(available, Ordering::Release);
    if !available { BUDDY_SPLIT_SHOWN.store(false, Ordering::Release); }
    available && BUDDY_SPLIT_SHOWN.load(Ordering::Acquire)
}

static CONTEXTUAL_AD: AtomicBool = AtomicBool::new(false);

/// Selects A/D for the contextual horizontal-only navigation hint.
pub fn contextual_ad_prompt(active: bool) { CONTEXTUAL_AD.store(active, Ordering::Release); }

static PAINT_DIALOG: AtomicBool = AtomicBool::new(false);
static PAINT_TYPE: AtomicBool = AtomicBool::new(false);

/// Selects R cancellation and the footer-only W/S paint-type hint.
pub fn paint_shop_prompts(dialog: bool, paint_type: bool) {
    PAINT_DIALOG.store(dialog, Ordering::Release);
    PAINT_TYPE.store(paint_type, Ordering::Release);
}

static DESTINATION_AVAILABLE: AtomicBool = AtomicBool::new(false);
static DESTINATION_PROMPTS: AtomicU8 = AtomicU8::new(0);

/// Enables destination input after the four menu prompts have been observed.
pub fn destination_bindings_active(available: bool) -> bool {
    DESTINATION_AVAILABLE.store(available, Ordering::Release);
    if !available { DESTINATION_PROMPTS.store(0, Ordering::Release); }
    available && DESTINATION_PROMPTS.load(Ordering::Acquire) == 15
}

static VEHICLE_SHOP: AtomicBool = AtomicBool::new(false);

/// Selects Space purchase and R exit keycaps in the vehicle shop.
pub fn vehicle_shop_controls(active: bool) { VEHICLE_SHOP.store(active, Ordering::Release); }

static FRONTEND_MENU_SELECT: AtomicBool = AtomicBool::new(false);
static FRONTEND_MENU_DELETE: AtomicBool = AtomicBool::new(false);

/// Selects Space confirmation and R deletion keycaps for the sampled frontend menus.
pub fn frontend_menu_controls(select: bool, delete: bool) {
    FRONTEND_MENU_SELECT.store(select, Ordering::Release);
    FRONTEND_MENU_DELETE.store(delete, Ordering::Release);
}

static GALLERY_ENTRY: AtomicBool = AtomicBool::new(false);
static GALLERY_VIEW: AtomicBool = AtomicBool::new(false);

/// Keeps the gallery binding active only while its entry action is available.
pub fn gallery_entry_active(available: bool) -> bool {
    if !available { GALLERY_ENTRY.store(false, Ordering::Release); }
    available && GALLERY_ENTRY.load(Ordering::Acquire)
}

/// Selects gallery navigation prompts independently of the phone home screen.
pub fn gallery_view_prompt(active: bool) { GALLERY_VIEW.store(active, Ordering::Release); }

static FOOT_RADIO_MENU: AtomicBool = AtomicBool::new(false);

/// Selects mouse-button prompts while the on-foot radio menu is open.
pub fn foot_radio_menu_prompt(active: bool) { FOOT_RADIO_MENU.store(active, Ordering::Release); }


static READY: AtomicBool = AtomicBool::new(false);
static MINIGAME_TRIGGER: AtomicBool = AtomicBool::new(false);
static GYM_SPACE: AtomicBool = AtomicBool::new(false);
static MEDITATION: AtomicBool = AtomicBool::new(false);
static GRAPPLE_COUNTER: AtomicBool = AtomicBool::new(false);
static POOL_PLACEMENT: AtomicBool = AtomicBool::new(false);
static RADAR_LOCATION: AtomicBool = AtomicBool::new(false);
static WHEEL_HEAL_PROMPT: AtomicBool = AtomicBool::new(false);
static AIRCRAFT_PROMPTS: AtomicBool = AtomicBool::new(false);
static VEHICLE_REGISTRATION: AtomicBool = AtomicBool::new(false);
static PHONE_BUTTONS: RwLock<Option<[u32; 4]>> = RwLock::new(None);
static PHOTO_BUTTONS: RwLock<Option<[u32; 8]>> = RwLock::new(None);
static FISHING_ACTIONS: RwLock<Option<[u32; 3]>> = RwLock::new(None);
static INSPECT_ROTATION: RwLock<Option<[u32; 2]>> = RwLock::new(None);
static PAPER_INSPECT_ZOOM: AtomicBool = AtomicBool::new(false);
static BROWSE_MOUSE: AtomicBool = AtomicBool::new(false);
static WARDROBE: AtomicBool = AtomicBool::new(false);
static FOCUS_MOUSE: AtomicBool = AtomicBool::new(false);
static TELEVISION_VIEW: AtomicBool = AtomicBool::new(false);
static TELEVISION: AtomicBool = AtomicBool::new(false);
static COMPUTER_MOVE: AtomicBool = AtomicBool::new(false);
static VEHICLE_ARM: AtomicBool = AtomicBool::new(false);
static VIEW_MENU: AtomicBool = AtomicBool::new(false);
static MENU_SCROLL: AtomicBool = AtomicBool::new(false);
static PUZZLE_STICK_MODE: AtomicU8 = AtomicU8::new(0);
static COUCH_TELEVISION: AtomicBool = AtomicBool::new(false);
static ALARM: AtomicBool = AtomicBool::new(false);
static BOMB_PLACEMENT: AtomicBool = AtomicBool::new(false);
static NIGHTCLUB: AtomicBool = AtomicBool::new(false);
static NIGHTCLUB_EFFECTS: AtomicBool = AtomicBool::new(false);
/// The nightclub's remappable keys while the nightclub scene is on ([`NightclubKeys`]).
static NIGHTCLUB_KEYS: RwLock<Option<NightclubKeys>> = RwLock::new(None);
static CAMERA_VIEW: AtomicBool = AtomicBool::new(false);
static TIMED_MOUSE: AtomicBool = AtomicBool::new(false);
static VIDEO_GAME_MOUSE: AtomicBool = AtomicBool::new(false);
static VIDEO_GAME_MOVE: AtomicBool = AtomicBool::new(false);
static VIDEO_GAME_TWIN: AtomicBool = AtomicBool::new(false);
static VIDEO_GAME_CARDS: AtomicBool = AtomicBool::new(false);
static FOURTH_VIDEO_GAME: AtomicBool = AtomicBool::new(false);
static THIRD_VIDEO_GAME: AtomicBool = AtomicBool::new(false);
static PHONE_QE: AtomicBool = AtomicBool::new(false);
static PHONE_AMOUNT: AtomicBool = AtomicBool::new(false);
static SHOP_RETURN: AtomicBool = AtomicBool::new(false);
static SHOP_UNLOAD: AtomicBool = AtomicBool::new(false);
static WITHDRAW: AtomicBool = AtomicBool::new(false);
static ATM: AtomicBool = AtomicBool::new(false);
static MAP_MENU: AtomicBool = AtomicBool::new(false);
static ARCADE_SELECTION: AtomicBool = AtomicBool::new(false);
static VEHICLE_AUDIO_TRANSITION: AtomicBool = AtomicBool::new(false);
static VEHICLE_AUDIO_ACTIONS: RwLock<Option<[u32; 6]>> = RwLock::new(None);

const CALL_IDLE: u8 = 0;
const CALL_PENDING: u8 = 1;
const CALL_RINGING: u8 = 2;
const CALL_WAIT_RELEASE: u8 = 3;
const CALL_CONNECTED: u8 = 4;

#[derive(Default)]
struct PhoneCall { phase: AtomicU8 }

impl PhoneCall {
    fn context(&self, present: bool, key_held: bool) {
        if !present { self.phase.store(CALL_IDLE, Ordering::Release); return; }
        let _ = self.phase.compare_exchange(CALL_IDLE, CALL_PENDING, Ordering::AcqRel, Ordering::Acquire);
        if !key_held {
            let _ = self.phase.compare_exchange(CALL_WAIT_RELEASE, CALL_CONNECTED, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    fn prompt(&self, token: &[u8]) {
        if token == b"INPUTHC_0x4cf871d0" {
            let _ = self.phase.compare_exchange(CALL_PENDING, CALL_RINGING, Ordering::AcqRel, Ordering::Acquire);
        } else if token == b"INPUTHC_0xed3bb0ff" {
            let _ = self.phase.fetch_update(Ordering::AcqRel, Ordering::Acquire, |phase|
                matches!(phase, CALL_PENDING | CALL_RINGING).then_some(CALL_WAIT_RELEASE));
        }
    }

    fn phase(&self) -> u8 { self.phase.load(Ordering::Acquire) }
}

// The prompt thread publishes the call phase to the input thread through this atomic.
static PHONE_CALL: PhoneCall = PhoneCall { phase: AtomicU8::new(CALL_IDLE) };

/// Tracks the call context and the release of its shared answer/hang-up binding.
pub fn phone_call_context(present: bool, key_held: bool) { PHONE_CALL.context(present, key_held); }

/// Whether the answer action may be sent for the current call.
pub fn phone_call_answer_allowed() -> bool { PHONE_CALL.phase() < CALL_WAIT_RELEASE }

/// Whether the hang-up action may be sent for the current call.
pub fn phone_call_hangup_ready() -> bool { PHONE_CALL.phase() == CALL_CONNECTED }

pub(super) fn note_phone_prompt(token: &[u8]) { PHONE_CALL.prompt(token); }

pub fn use_action_keys(bindings: Vec<(u32, Vec<u32>)>, active: fn() -> bool) -> bool {
    BINDINGS.set(Bindings { sources: RwLock::new(Arc::new(bindings.into_iter().collect())), active }).is_ok()
}

pub fn update_action_keys(bindings: Vec<(u32, Vec<u32>)>) -> bool {
    let Some(current) = BINDINGS.get() else { return false };
    current.replace(bindings);
    true
}

/// The single key (prompt parameter) on each of the nightclub's remappable actions in the
/// scene's effective bindings, `None` where an action has none or more than one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NightclubKeys {
    /// Cancel (426).
    pub cancel: Option<u32>,
    /// The two look axes' directions: 449 positive and negative, 450 positive and negative.
    pub look: [Option<u32>; 4],
    /// Previous and next (803, 804).
    pub pair: [Option<u32>; 2],
}

/// The nightclub's keys ([`NightclubKeys`]), published with the scene's bindings.
pub fn nightclub_keys(keys: Option<NightclubKeys>) {
    *NIGHTCLUB_KEYS.write().unwrap_or_else(|e| e.into_inner()) = keys;
}

pub fn phone_button_actions(actions: Option<[u32; 4]>) {
    *PHONE_BUTTONS.write().unwrap_or_else(|e| e.into_inner()) = actions;
}

pub fn fishing_actions(actions: Option<[u32; 3]>) {
    *FISHING_ACTIONS.write().unwrap_or_else(|e| e.into_inner()) = actions;
}

pub fn inspect_rotation_actions(actions: Option<[u32; 2]>) {
    *INSPECT_ROTATION.write().unwrap_or_else(|e| e.into_inner()) = actions;
}

/// Selects the mouse button zoom prompt while inspecting an object.
pub fn paper_inspect_zoom_prompt(active: bool) { PAPER_INSPECT_ZOOM.store(active, Ordering::Release); }

pub fn browse_mouse_prompt(active: bool) { BROWSE_MOUSE.store(active, Ordering::Release); }
pub fn wardrobe_prompt(active: bool) { WARDROBE.store(active, Ordering::Release); }
pub fn focus_mouse_prompt(active: bool) { FOCUS_MOUSE.store(active, Ordering::Release); }
pub fn television_view_prompt(active: bool) { TELEVISION_VIEW.store(active, Ordering::Release); }
pub fn television_prompt(active: bool) { TELEVISION.store(active, Ordering::Release); }
pub fn computer_move_prompt(active: bool) { COMPUTER_MOVE.store(active, Ordering::Release); }
pub fn vehicle_arm_prompt(active: bool) { VEHICLE_ARM.store(active, Ordering::Release); }
pub fn view_menu_prompt(active: bool) { VIEW_MENU.store(active, Ordering::Release); }
pub fn menu_scroll_prompt(active: bool) { MENU_SCROLL.store(active, Ordering::Release); }
pub fn puzzle_stick_prompt(mode: u8) { PUZZLE_STICK_MODE.store(mode, Ordering::Release); }
pub(super) fn puzzle_stick_mode() -> u8 {
    if READY.load(Ordering::Acquire) { PUZZLE_STICK_MODE.load(Ordering::Acquire) } else { 0 }
}
pub fn couch_television_prompt(active: bool) { COUCH_TELEVISION.store(active, Ordering::Release); }
pub fn alarm_prompt(active: bool) { ALARM.store(active, Ordering::Release); }
pub fn bomb_placement_prompt(active: bool) { BOMB_PLACEMENT.store(active, Ordering::Release); }
pub fn nightclub_prompt(active: bool, effects: bool) { NIGHTCLUB.store(active, Ordering::Release); NIGHTCLUB_EFFECTS.store(active && effects, Ordering::Release); }
pub fn camera_view_prompt(active: bool) { CAMERA_VIEW.store(active, Ordering::Release); }
pub fn video_game_cards_prompt(active: bool) { VIDEO_GAME_CARDS.store(active, Ordering::Release); }
pub fn fourth_video_game_prompt(active: bool) { FOURTH_VIDEO_GAME.store(active, Ordering::Release); }
pub fn third_video_game_prompt(active: bool) { THIRD_VIDEO_GAME.store(active, Ordering::Release); }
pub fn phone_qe_prompt(active: bool) { PHONE_QE.store(active, Ordering::Release); }
/// Selects left and right arrow prompts for the phone amount control.
pub fn phone_amount_prompt(active: bool) { PHONE_AMOUNT.store(active, Ordering::Release); }
pub fn shop_return_prompt(active: bool) { SHOP_RETURN.store(active, Ordering::Release); }
pub fn shop_unload_prompt(active: bool) { SHOP_UNLOAD.store(active, Ordering::Release); }
pub fn withdraw_prompt(active: bool) { WITHDRAW.store(active, Ordering::Release); }
/// Selects keyboard and mouse prompts for the ATM interface.
pub fn atm_prompt(active: bool) { ATM.store(active, Ordering::Release); }
pub fn map_menu_prompt(active: bool) { MAP_MENU.store(active, Ordering::Release); }
pub fn arcade_selection_prompt(active: bool) { ARCADE_SELECTION.store(active, Ordering::Release); }
pub fn video_game_move_prompt(active: bool) { VIDEO_GAME_MOVE.store(active, Ordering::Release); }
pub fn video_game_twin_prompt(active: bool) { VIDEO_GAME_TWIN.store(active, Ordering::Release); }
pub(super) fn video_game_twin_active() -> bool { VIDEO_GAME_TWIN.load(Ordering::Acquire) }
pub(super) fn video_game_move_active() -> bool {
    (VIDEO_GAME_MOVE.load(Ordering::Acquire) || VIDEO_GAME_MOUSE.load(Ordering::Acquire)) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}
pub(super) fn video_game_drag_active() -> bool {
    VIDEO_GAME_MOVE.load(Ordering::Acquire) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}
pub fn video_game_mouse_prompt(active: bool) { VIDEO_GAME_MOUSE.store(active, Ordering::Release); }
pub(super) fn video_game_mouse_active() -> bool {
    VIDEO_GAME_MOUSE.load(Ordering::Acquire) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}
pub fn timed_mouse_prompt(active: bool) { TIMED_MOUSE.store(active, Ordering::Release); }
pub(super) fn timed_mouse_active() -> bool {
    TIMED_MOUSE.load(Ordering::Acquire) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}

pub fn photo_button_actions(actions: Option<[u32; 8]>) {
    *PHOTO_BUTTONS.write().unwrap_or_else(|e| e.into_inner()) = actions;
}

/// Keeps vehicle menu prompts stable while the title rebuilds the page.
pub fn vehicle_audio_transition_prompt(active: bool) { VEHICLE_AUDIO_TRANSITION.store(active, Ordering::Relaxed); }

pub fn vehicle_audio_actions(actions: Option<[u32; 6]>) {
    *VEHICLE_AUDIO_ACTIONS.write().unwrap_or_else(|e| e.into_inner()) = actions;
}

pub fn vehicle_registration_prompt(active: bool) { VEHICLE_REGISTRATION.store(active, Ordering::Release); }

pub fn aircraft_prompts(active: bool) { AIRCRAFT_PROMPTS.store(active, Ordering::Release); }

pub fn wheel_heal_prompt(active: bool) { WHEEL_HEAL_PROMPT.store(active, Ordering::Release); }

pub fn radar_location_prompt(active: bool) { RADAR_LOCATION.store(active, Ordering::Release); }

pub fn minigame_trigger_prompt(active: bool) {
    MINIGAME_TRIGGER.store(active, Ordering::Release);
}

struct VehicleRevObserver { frame: fn(), active: fn() -> bool, accelerate: [u32; 2] }
static VEHICLE_REV_OBSERVER: OnceLock<VehicleRevObserver> = OnceLock::new();

/// Connects the live trigger prompt to the build-checked vehicle interaction observer. The key it
/// shows is the one bound to the first of the `accelerate` actions that has one.
pub fn vehicle_rev_observer(frame: fn(), active: fn() -> bool, accelerate: [u32; 2]) {
    let _ = VEHICLE_REV_OBSERVER.set(VehicleRevObserver { frame, active, accelerate });
}

/// The icon class of the key that accelerates in the timed vehicle interaction, as bound now.
/// `None` without a picture of that key.
pub(super) fn vehicle_rev_key() -> Option<&'static [u8]> {
    static CLASSES: OnceLock<HashMap<u32, Box<[u8]>>> = OnceLock::new();
    let (observer, bindings, drawn) = (VEHICLE_REV_OBSERVER.get()?, BINDINGS.get()?, DRAWN.get()?);
    let number = accelerate_icon(observer.accelerate, &bindings.snapshot(), drawn)?;
    CLASSES.get_or_init(|| {
        drawn.iter().map(|parameter| FIRST_ICON + parameter).chain([UNBOUND_ICON])
            .map(|number| (number, super::icon_class(b"platform_xbsx", number).into_boxed_slice())).collect()
    }).get(&number).map(|class| &**class)
}

fn accelerate_icon(actions: [u32; 2], bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<u32> {
    let Some(keys) = actions.iter().filter_map(|action| bindings.get(action)).find(|keys| !keys.is_empty()) else {
        return Some(UNBOUND_ICON);
    };
    keys.iter().find(|key| drawn.contains(key)).map(|key| FIRST_ICON + key)
}

pub(super) fn vehicle_rev_frame() {
    if let Some(observer) = VEHICLE_REV_OBSERVER.get() { (observer.frame)(); }
}

pub(super) fn vehicle_rev_active() -> bool {
    READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
        && VEHICLE_REV_OBSERVER.get().is_some_and(|observer| (observer.active)())
}

pub fn gym_space_prompt(active: bool) { GYM_SPACE.store(active, Ordering::Release); }
pub fn meditation_prompt(active: bool) { MEDITATION.store(active, Ordering::Release); }

pub(super) fn meditation_active() -> bool {
    MEDITATION.load(Ordering::Acquire) && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}
pub fn grapple_counter_prompt(active: bool) { GRAPPLE_COUNTER.store(active, Ordering::Release); }
pub fn pool_placement_prompt(active: bool) { POOL_PLACEMENT.store(active, Ordering::Release); }

pub(super) fn gym_space_active() -> bool {
    GYM_SPACE.load(Ordering::Acquire)
        && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}

pub(super) fn minigame_trigger_active() -> bool {
    MINIGAME_TRIGGER.load(Ordering::Acquire)
        && READY.load(Ordering::Acquire)
        && BINDINGS.get().is_some_and(|bindings| (bindings.active)())
}

pub(super) fn configured() -> bool { BINDINGS.get().is_some() || super::native::configured() }

pub(super) fn set_ready(ready: bool) { READY.store(ready, Ordering::Release); }

pub(super) fn is_ready() -> bool { READY.load(Ordering::Acquire) }

fn parameters() -> impl Iterator<Item = u32> {
    (0..=0xff).chain([0x1000, 0x1001, 0x1002, 0x1003, 0x1004, 0x1008, 0x1009, 0x100a, 0x100b])
}

fn polygon(points: &[(i32, i32)]) -> gfx::Contour {
    let point = |(x, y)| gfx::Point { x, y };
    gfx::Contour { start: point(points[0]), edges: points[1..].iter().copied().chain([points[0]]).map(|p| gfx::Edge::Line(point(p))).collect() }
}

fn mouse_shapes(parameter: u32) -> Option<Vec<gfx::ShapeBody>> {
    let vk = match parameter {
        0x1000 => Some(0x01), 0x1001 => Some(0x02), 0x1002 => Some(0x04),
        0x1003 => Some(0x05), 0x1004 => Some(0x06), _ => None,
    };
    if let Some(vk) = vk {
        let button = super::mouse_icons::MouseButton::from_virtual_key(vk)?;
        return super::mouse_icons::render_mouse_icon(button, &[0, 0, 0]);
    }
    let directions: &[bool] = match parameter { 0x1008 => &[true], 0x1009 => &[false], SCROLL_ICON => &[true, false], _ => return None };
    let mouse = super::mouse_icons::layers(super::mouse_icons::MouseButton::Middle);
    let scale = |contour: &gfx::Contour| contour.map(|point| gfx::Point {
        x: 640 + (point.x - 640) * 7 / 10,
        y: 640 + (point.y - 640) * 7 / 10,
    });
    let mut casing: Vec<_> = mouse.casing.iter().map(scale).collect();
    let panels: Vec<_> = mouse.inactive.iter().map(scale).collect();
    let mut active: Vec<_> = mouse.active.iter().map(scale).collect();
    for &up in directions {
        let (outer, inner) = if up {
            (polygon(&[(640, 32), (430, 190), (850, 190)]), polygon(&[(640, 68), (512, 166), (768, 166)]))
        } else {
            (polygon(&[(430, 1090), (640, 1248), (850, 1090)]), polygon(&[(512, 1114), (640, 1212), (768, 1114)]))
        };
        casing.push(outer);
        active.push(inner);
    }
    Some(vec![
        gfx::shape(0, super::mouse_icons::CASING_BLACK, &casing)?,
        gfx::shape(0, super::mouse_icons::INACTIVE_WHITE, &panels)?,
        gfx::shape(0, super::mouse_icons::ACCENT_PINK, &active)?,
    ])
}

fn key_cluster(letters: [char; 4], glyphs: &HashMap<char, Glyph>) -> Option<Vec<gfx::ShapeBody>> {
    let positions = [(460, 260), (70, 640), (460, 640), (850, 640)];
    let mut caps = Vec::new();
    let mut ink = Vec::new();
    for (letter, (x, y)) in letters.into_iter().zip(positions) {
        caps.push(cap().map(|point| gfx::Point {
            x: x + (point.x - super::CAP_MARGIN_TWIPS) * 360 / (super::CELL_TWIPS - 2 * super::CAP_MARGIN_TWIPS),
            y: y + (point.y - super::CAP_MARGIN_TWIPS) * 360 / (super::CELL_TWIPS - 2 * super::CAP_MARGIN_TWIPS),
        }));
        let text = letter.to_string();
        for contour in label(&[&text], glyphs)? {
            ink.push(contour.map(|point| gfx::Point { x: x + point.x * 360 / 1280, y: y + (point.y - 640) * 500 / 1280 + 180 }));
        }
    }
    Some(vec![gfx::shape(0, WHITE, &caps)?, gfx::shape(0, BLACK, &ink)?])
}

fn draw(movie: &[u8], glyph: &dyn Fn(char) -> Option<Glyph>) -> Result<(Vec<u8>, HashSet<u32>), Refusal> {
    let icons = read_icons(movie)?;
    let classes = icons.movie.classes().ok_or(Refusal::Unreadable)?;
    let prefix = classes.iter().find_map(|(_, name)| {
        (icon_number(name) == Some(33)).then(|| {
            let end = name.iter().rposition(|&b| b == b'_')? + 1;
            std::str::from_utf8(name.get(..end)?).ok()
        }).flatten()
    }).ok_or(Refusal::Unreadable)?;
    let mut glyphs = HashMap::new();
    let mut asked = HashSet::new();
    let labels: Vec<_> = parameters().filter_map(|parameter| Some((parameter, parameter_label(parameter)?))).collect();
    for character in labels.iter().flat_map(|(_, text)| text.chars()).chain("--".chars()) {
        if asked.insert(character) && let Some(shape) = glyph(character) {
            glyphs.insert(character, shape);
        }
    }
    let mut symbols = Vec::new();
    let mut drawn = HashSet::new();
    for (parameter, text) in labels {
        if parameter == 0x20 {
            let shapes = vec![
                gfx::shape(0, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?,
                gfx::shape(0, BLACK, &[super::space_symbol()]).ok_or(Refusal::Unreadable)?,
            ];
            symbols.push((format!("{prefix}{}", FIRST_ICON + parameter), shapes));
            drawn.insert(parameter);
            continue;
        }
        if let Some(shapes) = mouse_shapes(parameter) {
            symbols.push((format!("{prefix}{}", FIRST_ICON + parameter), shapes));
            drawn.insert(parameter);
            continue;
        }
        let text = text.replace(' ', "\n");
        let Some(contours) = label(&[&text], &glyphs) else { continue };
        let shapes = vec![
            gfx::shape(0, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?,
            gfx::shape(0, BLACK, &contours).ok_or(Refusal::Unreadable)?,
        ];
        symbols.push((format!("{prefix}{}", FIRST_ICON + parameter), shapes));
        drawn.insert(parameter);
    }
    if let Some(shapes) = mouse_shapes(SCROLL_ICON) {
        symbols.push((format!("{prefix}{}", FIRST_ICON + SCROLL_ICON), shapes));
        drawn.insert(SCROLL_ICON);
    }
    let mouse = super::mouse_icons::layers(super::mouse_icons::MouseButton::Left);
    let mut panels = mouse.inactive;
    panels.extend(mouse.active);
    symbols.push((format!("{prefix}{}", FIRST_ICON + MOUSE_MOVE), vec![
        gfx::shape(0, super::mouse_icons::CASING_BLACK, &mouse.casing).ok_or(Refusal::Unreadable)?,
        gfx::shape(0, super::mouse_icons::INACTIVE_WHITE, &panels).ok_or(Refusal::Unreadable)?,
    ]));
    drawn.insert(MOUSE_MOVE);
    for (parameter, letters) in [(MOVE_CLUSTER, ['W', 'A', 'S', 'D']), (LOOK_CLUSTER, ['I', 'J', 'K', 'L'])] {
        if let Some(shapes) = key_cluster(letters, &glyphs) {
            symbols.push((format!("{prefix}{}", FIRST_ICON + parameter), shapes));
            drawn.insert(parameter);
        }
    }
    let up_down = polygon(&[(640, 200), (410, 450), (525, 450), (525, 830), (410, 830), (640, 1080), (870, 830), (755, 830), (755, 450), (870, 450)]);
    symbols.push((format!("{prefix}{}", FIRST_ICON + UP_DOWN_ICON), vec![
        gfx::shape(0, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?,
        gfx::shape(0, BLACK, &[up_down]).ok_or(Refusal::Unreadable)?,
    ]));
    drawn.insert(UP_DOWN_ICON);
    let contours = label(&["--"], &glyphs).ok_or(Refusal::NothingDrawn)?;
    symbols.push((format!("{prefix}{UNBOUND_ICON}"), vec![
        gfx::shape(0, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?,
        gfx::shape(0, BLACK, &contours).ok_or(Refusal::Unreadable)?,
    ]));
    symbols.extend(super::native::pictures(&drawn, &glyphs).into_iter().map(|(number, shapes)| (format!("{prefix}{number}"), shapes)));
    let movie = icons.movie.append_symbols(&symbols).ok_or(Refusal::Unreadable)?;
    Ok((movie, drawn))
}

pub(super) fn key_caps(movie: &[u8], glyph: &dyn Fn(char) -> Option<Glyph>) -> Result<Vec<u8>, Refusal> {
    let (movie, drawn) = draw(movie, glyph)?;
    tracing::info!(labels = drawn.len(), "prompts: keyboard keycap symbols added; original controller symbols retained");
    let _ = DRAWN.set(drawn);
    Ok(movie)
}

fn action_hash(token: &[u8]) -> Option<u32> {
    let digits = token.strip_prefix(b"INPUTHC_0x")?;
    if digits.len() != 8 || !digits.iter().all(u8::is_ascii_hexdigit) { return None; }
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// The actions a prompt's token names, in order; `None` for a token that
/// names a controller icon by its number, or none that `group` knows.
pub(super) fn token_actions(token: &[u8], mut group: impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let mut actions = Vec::new();
    for part in token.split(|&b| b == b',') {
        if part.strip_prefix(b"INPUT_").is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit)) { return None; }
        if part.starts_with(b"INPUTHC_") {
            actions.push(action_hash(part)?);
        } else if part.starts_with(b"ACTION") || part.starts_with(b"INPUT") {
            actions.extend(group(part)?);
        } else { return None }
    }
    Some(actions)
}

fn select(
    token: &[u8], bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>,
    group: impl FnMut(&[u8]) -> Option<Vec<u32>>,
) -> Option<Vec<u32>> {
    let actions = token_actions(token, group)?;
    if actions.is_empty() { return None; }
    let mut icons = Vec::new();
    for hash in actions {
        for parameter in bindings.get(&hash)? {
            if !drawn.contains(parameter) { return None; }
            let icon = FIRST_ICON + parameter;
            if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
        }
    }
    if (icons == [FIRST_ICON + 0x1008, FIRST_ICON + 0x1009]
        || icons == [FIRST_ICON + 0x1009, FIRST_ICON + 0x1008])
        && drawn.contains(&SCROLL_ICON)
    {
        return Some(vec![FIRST_ICON + SCROLL_ICON]);
    }
    if icons.is_empty() { icons.push(UNBOUND_ICON); }
    Some(icons)
}

/// The nightclub prompts whose keys follow the scene's bindings: cancel, the look axes and
/// previous/next. Where these cannot be shown, the title keeps its own prompt.
const NIGHTCLUB_CANCEL_TOKEN: &[u8] = b"INPUTHC_0x308588e6";
const NIGHTCLUB_LOOK_TOKEN: &[u8] = b"INPUTHC_0x4685aa33,INPUTHC_0x60c65eb4";

fn nightclub_icons(
    token: &[u8],
    effects: bool,
    keys: Option<NightclubKeys>,
    drawn: &HashSet<u32>,
) -> Option<Vec<u32>> {
    let keys = keys.unwrap_or_default();
    let parameters: &[Option<u32>] = match token {
        NIGHTCLUB_CANCEL_TOKEN => std::slice::from_ref(&keys.cancel),
        NIGHTCLUB_LOOK_TOKEN => &keys.look,
        NIGHTCLUB_PAIR_TOKEN => &keys.pair,
        b"INPUTHC_0xc7b5340a" if effects => &[Some(MOUSE_LEFT)],
        b"INPUTHC_0xf431d57a,INPUTHC_0x226eb1ef" => &[Some(MOVE_CLUSTER)],
        _ => return None,
    };
    parameters
        .iter()
        .map(|parameter| parameter.filter(|parameter| drawn.contains(parameter)).map(|parameter| FIRST_ICON + parameter))
        .collect()
}

/// The title's previous/next prompt in the nightclub.
const NIGHTCLUB_PAIR_TOKEN: &[u8] = b"INPUTHC_0x1c698089,INPUTHC_0x8e0362ed";

pub(super) fn input_icons(token: &[u8], mut group: impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() { return None; }
    if AI_SCAN_PROMPTS.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0x308588e6" | b"INPUT_GAME_MENU_CANCEL")
        && DRAWN.get()?.contains(&u32::from(b'T'))
    {
        return Some(vec![FIRST_ICON + u32::from(b'T')]);
    }
    if SHOWER_PROMPTS.load(Ordering::Acquire) {
        if token == b"INPUTHC_0xf431d57a,INPUTHC_0x226eb1ef" && DRAWN.get()?.contains(&MOVE_CLUSTER) {
            return Some(vec![FIRST_ICON + MOVE_CLUSTER]);
        }
        if matches!(token, b"INPUTHC_0x308588e6" | b"INPUT_GAME_MENU_CANCEL") && DRAWN.get()?.contains(&u32::from(b'R')) {
            return Some(vec![FIRST_ICON + u32::from(b'R')]);
        }
    }
    let interaction_key = if TALK_CHOICE.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0x26a18f47" | b"INPUT_INTERACT_LOCKON_NEG") { Some(u32::from(b'F')) }
    else if DANCE_STOP.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0xe9094ba0" | b"INPUT_MINIGAME_QUIT") { Some(u32::from(b'R')) }
    else { None };
    if let Some(key) = interaction_key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    if binocular_mouse_active() && token == b"INPUTGROUP_HUD_QUICK_SELECT_RSTICK_ANALOG_ALL"
        && DRAWN.get()?.contains(&MOUSE_MOVE) { return Some(vec![FIRST_ICON + MOUSE_MOVE]); }
    let shop_key = if AMMO_REFILL.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0xfbd7b3e6" | b"INPUT_GAME_MENU_OPTION") { Some(u32::from(b'G')) }
    else if OUTFIT_SAVE.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0xd596cfb0" | b"INPUT_GAME_MENU_EXTRA_OPTION") { Some(u32::from(b'F')) }
    else { None };
    if let Some(key) = shop_key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    if FOOT_SHOP_HINTS.load(Ordering::Acquire) && token == b"INPUTHC_0x11e33690"
        && DRAWN.get()?.contains(&u32::from(b'W')) && DRAWN.get()?.contains(&u32::from(b'S')) {
        return Some(vec![FIRST_ICON + u32::from(b'W'), FIRST_ICON + u32::from(b'S')]);
    }
    if BUDDY_AVAILABLE.load(Ordering::Acquire) {
        let key = match token {
            b"INPUTHC_0x771d6e13" => { BUDDY_SPLIT_SHOWN.store(true, Ordering::Release); Some(0x20) },
            b"INPUTHC_0x37933367" => Some(u32::from(b'E')),
            b"INPUTHC_0xe624c062" => Some(u32::from(b'R')),
            b"INPUTHC_0x22a3b800" => Some(u32::from(b'F')),
            _ => None,
        };
        if let Some(key) = key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    }
    if CONTEXTUAL_AD.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0x1f8eef84,INPUTHC_0x5418d8ab" | b"INPUTHC_0x5418d8ab,INPUTHC_0x1f8eef84")
        && DRAWN.get()?.contains(&u32::from(b'A')) && DRAWN.get()?.contains(&u32::from(b'D')) {
        return Some(vec![FIRST_ICON + u32::from(b'A'), FIRST_ICON + u32::from(b'D')]);
    }
    if PAINT_DIALOG.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0xe7d49e21" | b"INPUT_671")
        && DRAWN.get()?.contains(&u32::from(b'R')) {
        return Some(vec![FIRST_ICON + u32::from(b'R')]);
    }
    if PAINT_TYPE.load(Ordering::Acquire) && token == b"INPUTHC_0x11e33690"
        && DRAWN.get()?.contains(&u32::from(b'W')) && DRAWN.get()?.contains(&u32::from(b'S')) {
        return Some(vec![FIRST_ICON + u32::from(b'W'), FIRST_ICON + u32::from(b'S')]);
    }

    if DESTINATION_AVAILABLE.load(Ordering::Acquire) {
        let entry = match token {
            b"INPUTHC_0xd596cfb0" => Some((1, b'E')),
            b"INPUTHC_0xfbd7b3e6" => Some((2, b'R')),
            b"INPUTHC_0x43dbf61f" => Some((4, b'F')),
            b"INPUTHC_0x308588e6" => Some((8, 0x20)),
            _ => None,
        };
        if let Some((bit, key)) = entry && DRAWN.get()?.contains(&u32::from(key)) {
            DESTINATION_PROMPTS.fetch_or(bit, Ordering::AcqRel);
            return Some(vec![FIRST_ICON + u32::from(key)]);
        }
    }
    if VEHICLE_SHOP.load(Ordering::Acquire) {
        let key = match token {
            b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f" => Some(0x20),
            b"INPUT_GAME_MENU_CANCEL" | b"INPUTHC_0x308588e6" => Some(u32::from(b'R')),
            _ => None,
        };
        if let Some(key) = key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    }
    let menu_key = if FRONTEND_MENU_SELECT.load(Ordering::Acquire)
        && matches!(token, b"INPUT_FRONTEND_ACCEPT" | b"INPUTHC_0xc7b5340a" | b"INPUT_396"
            | b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f" | b"INPUT_425") {
        Some(0x20)
    } else if FRONTEND_MENU_DELETE.load(Ordering::Acquire)
        && matches!(token, b"INPUT_FRONTEND_X" | b"INPUTHC_0x6db8c62f" | b"INPUT_398") {
        Some(u32::from(b'R'))
    } else { None };
    if let Some(key) = menu_key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    if matches!(token, b"INPUTHC_0x360f061b" | b"INPUT_58") {
        GALLERY_ENTRY.store(true, Ordering::Release);
        if DRAWN.get()?.contains(&u32::from(b'T')) { return Some(vec![FIRST_ICON + u32::from(b'T')]); }
    }
    if GALLERY_VIEW.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0x7f725989" | b"INPUTGROUP_GAME_MENU_LR")
        && DRAWN.get()?.contains(&u32::from(b'Q')) && DRAWN.get()?.contains(&u32::from(b'E')) {
        return Some(vec![FIRST_ICON + u32::from(b'Q'), FIRST_ICON + u32::from(b'E')]);
    }
    if DRESS_KEY.load(Ordering::Acquire)
        && matches!(token, b"INPUT_INTERACT_LOCKON_NEG" | b"INPUTHC_0x26a18f47" | b"INPUT_532")
        && DRAWN.get()?.contains(&u32::from(b'R')) { return Some(vec![FIRST_ICON + u32::from(b'R')]); }
    if FOOT_RADIO_MENU.load(Ordering::Acquire) {
        let mouse = match token {
            b"INPUT_HUD_QUICK_SELECT_AUDIO_SELECTION_PREV" | b"INPUTHC_0x04f86f46" | b"INPUTHC_0xb8cf12de" | b"INPUT_34" => Some(MOUSE_LEFT),
            b"INPUT_HUD_QUICK_SELECT_AUDIO_SELECTION_NEXT" | b"INPUTHC_0x034f3142" | b"INPUTHC_0x46493f28" | b"INPUT_36" => Some(0x1001),
            _ => None,
        };
        if let Some(mouse) = mouse && DRAWN.get()?.contains(&mouse) { return Some(vec![FIRST_ICON + mouse]); }
    }
    if matches!(token, b"INPUT_PLAYER_MENU" | b"INPUTHC_0x80f28e95" | b"INPUT_124") {
        return select(b"INPUTHC_0x80f28e95", &bindings.snapshot(), DRAWN.get()?, |_| None);
    }
    if PAPER_INSPECT_ZOOM.load(Ordering::Acquire)
        && matches!(token, b"INPUT_INSPECT_ZOOM" | b"INPUTHC_0x53296b75" | b"INPUT_114")
        && DRAWN.get()?.contains(&MOUSE_LEFT) { return Some(vec![FIRST_ICON + MOUSE_LEFT]); }
    if ATM.load(Ordering::Acquire) {
        if token == b"INPUTHC_0x7f725989" && DRAWN.get()?.contains(&u32::from(b'A')) && DRAWN.get()?.contains(&u32::from(b'D')) {
            return Some(vec![FIRST_ICON + u32::from(b'A'), FIRST_ICON + u32::from(b'D')]);
        }
        let parameter = match token {
            b"INPUT_INSPECT_ZOOM" | b"INPUTHC_0x53296b75" | b"INPUT_114" => Some(MOUSE_LEFT),
            b"INPUT_GAME_MENU_ACCEPT" | b"INPUT_FRONTEND_ACCEPT" | b"INPUTHC_0x43dbf61f" | b"INPUTHC_0xc7b5340a" => Some(0x20),
            b"INPUT_GAME_MENU_CANCEL" | b"INPUT_FRONTEND_CANCEL" | b"INPUTHC_0x308588e6" | b"INPUTHC_0x156f7119" => Some(u32::from(b'R')),
            _ => None,
        };
        if let Some(parameter) = parameter && DRAWN.get()?.contains(&parameter) { return Some(vec![FIRST_ICON + parameter]); }
    }
    if WITHDRAW.load(Ordering::Acquire) {
        if matches!(token, b"INPUTHC_0xcbd5b26e,INPUTHC_0x110ad1d2" | b"INPUTHC_0x110ad1d2,INPUTHC_0xcbd5b26e") && DRAWN.get()?.contains(&u32::from(b'Q')) && DRAWN.get()?.contains(&u32::from(b'E')) { return Some(vec![FIRST_ICON + u32::from(b'Q'), FIRST_ICON + u32::from(b'E')]); }
        if matches!(token, b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" | b"INPUTHC_0x65f9ec5b,INPUTHC_0xad7fcc5b") && DRAWN.get()?.contains(&u32::from(b'A')) && DRAWN.get()?.contains(&u32::from(b'D')) { return Some(vec![FIRST_ICON + u32::from(b'A'), FIRST_ICON + u32::from(b'D')]); }
    }
    if MAP_MENU.load(Ordering::Acquire) && matches!(token, b"INPUTHC_0xe4fbd04e" | b"INPUT_523") && DRAWN.get()?.contains(&0x20) { return Some(vec![FIRST_ICON + 0x20]); }
    if MAP_MENU.load(Ordering::Acquire) && matches!(token, b"INPUT_MAP_MENU_RIGHT" | b"INPUTHC_0x4ce9b3cb" | b"INPUT_522") && DRAWN.get()?.contains(&u32::from(b'D')) { return Some(vec![FIRST_ICON + u32::from(b'D')]); }
    if SHOP_RETURN.load(Ordering::Acquire) {
        let key = match token {
            b"INPUT_GAME_MENU_TAB_LEFT" | b"INPUTHC_0xcbd5b26e" => Some(b'Q'),
            b"INPUT_GAME_MENU_TAB_RIGHT" | b"INPUTHC_0x110ad1d2" => Some(b'E'),
            _ => None,
        };
        if let Some(key) = key && DRAWN.get()?.contains(&u32::from(key)) { return Some(vec![FIRST_ICON + u32::from(key)]); }
    }
    if SHOP_UNLOAD.load(Ordering::Acquire) && matches!(token, b"INPUT_GAME_MENU_EXTRA_OPTION" | b"INPUTHC_0xd596cfb0") && DRAWN.get()?.contains(&u32::from(b'E')) { return Some(vec![FIRST_ICON + u32::from(b'E')]); }
    if SHOP_RETURN.load(Ordering::Acquire) && matches!(token, b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f") && DRAWN.get()?.contains(&u32::from(b'F')) { return Some(vec![FIRST_ICON + u32::from(b'F')]); }
    if SHOP_RETURN.load(Ordering::Acquire) && matches!(token, b"INPUT_GAME_MENU_CANCEL" | b"INPUTHC_0x308588e6" | b"INPUT_FRONTEND_CANCEL" | b"INPUTHC_0x156f7119") && DRAWN.get()?.contains(&u32::from(b'R')) { return Some(vec![FIRST_ICON + u32::from(b'R')]); }
    if PHONE_AMOUNT.load(Ordering::Acquire) {
        let keys: &[u32] = match token {
            b"INPUT_GAME_MENU_LEFT" | b"INPUTHC_0xad7fcc5b" => &[0x25],
            b"INPUT_GAME_MENU_RIGHT" | b"INPUTHC_0x65f9ec5b" => &[0x27],
            b"INPUTHC_0x7f725989" | b"INPUTGROUP_GAME_MENU_LR" | b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" => &[0x25, 0x27],
            _ => &[],
        };
        if !keys.is_empty() && keys.iter().all(|key| DRAWN.get().is_some_and(|drawn| drawn.contains(key))) {
            return Some(keys.iter().map(|&key| FIRST_ICON + key).collect());
        }
    }
    if PHONE_QE.load(Ordering::Acquire) {
        let keys: &[u8] = match token {
            b"INPUT_GAME_MENU_LEFT" | b"INPUTHC_0xad7fcc5b" => b"Q",
            b"INPUT_GAME_MENU_RIGHT" | b"INPUTHC_0x65f9ec5b" => b"E",
            b"INPUTHC_0x7f725989" | b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" | b"INPUTGROUP_GAME_MENU_LR" => b"QE",
            _ => b"",
        };
        if !keys.is_empty() && keys.iter().all(|&key| DRAWN.get().is_some_and(|drawn| drawn.contains(&u32::from(key)))) {
            return Some(keys.iter().map(|&key| FIRST_ICON + u32::from(key)).collect());
        }
    }
    if FOURTH_VIDEO_GAME.load(Ordering::Acquire) && matches!(token, b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f") && DRAWN.get()?.contains(&0x20) { return Some(vec![FIRST_ICON + 0x20]); }
    if THIRD_VIDEO_GAME.load(Ordering::Acquire) && token == b"INPUTGROUP_GAME_MENU_ALL" && DRAWN.get()?.contains(&MOVE_CLUSTER) { return Some(vec![FIRST_ICON + MOVE_CLUSTER]); }
    if FOURTH_VIDEO_GAME.load(Ordering::Acquire) && token == b"INPUTGROUP_GAME_MENU_ALL" && DRAWN.get()?.contains(&MOVE_CLUSTER) { return Some(vec![FIRST_ICON + MOVE_CLUSTER]); }
    if token == b"INPUTGROUP_LOOK" && video_game_twin_active() && DRAWN.get()?.contains(&0x1001) { return Some(vec![FIRST_ICON + 0x1001]); }
    if token == b"INPUT_MINIGAME_ARCADE_SURVIVOR_SPRINT" && DRAWN.get()?.contains(&0x10) { return Some(vec![FIRST_ICON + 0x10]); }
    if token == b"INPUT_MINIGAME_ARCADE_TWINSHOOTER_POWER" && DRAWN.get()?.contains(&0x1002) { return Some(vec![FIRST_ICON + 0x1002]); }
    if token == b"INPUT_MINIGAME_ARCADE_TWINSHOOTER_RELOAD" && DRAWN.get()?.contains(&u32::from(b'R')) { return Some(vec![FIRST_ICON + u32::from(b'R')]); }
    if ARCADE_SELECTION.load(Ordering::Acquire) || TELEVISION_VIEW.load(Ordering::Acquire) {
        let key = match token {
            b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f" | b"INPUT_FRONTEND_ACCEPT" | b"INPUTHC_0xc7b5340a" => Some(0x20),
            b"INPUT_GAME_MENU_CANCEL" | b"INPUTHC_0x308588e6" | b"INPUT_FRONTEND_CANCEL" | b"INPUTHC_0x156f7119" => Some(u32::from(b'R')),
            _ => None,
        };
        if let Some(key) = key && DRAWN.get()?.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    }
    let sources = bindings.snapshot();
    let drawn = DRAWN.get()?;
    if VIDEO_GAME_CARDS.load(Ordering::Acquire) {
        let keys: &[u8] = match token {
            b"INPUTGROUP_GAME_MENU_LR" => b"AD",
            b"INPUT_GAME_MENU_LEFT" | b"INPUTHC_0x06c089d4" | b"INPUTHC_0xad7fcc5b" => b"Q",
            b"INPUT_GAME_MENU_RIGHT" | b"INPUTHC_0x5bdbe841" | b"INPUTHC_0x65f9ec5b" => b"E",
            b"INPUT_GAME_MENU_ACCEPT" | b"INPUTHC_0x43dbf61f" => if VIDEO_GAME_MOVE.load(Ordering::Acquire) { &[0x20] } else { b"F" },
            b"INPUT_GAME_MENU_EXTRA_OPTION" | b"INPUTHC_0xd596cfb0" => b"E",
            b"INPUT_GAME_MENU_CANCEL" | b"INPUTHC_0x308588e6" => b"B",
            _ => b"",
        };
        let drawn = DRAWN.get()?;
        if !keys.is_empty() && keys.iter().all(|key| drawn.contains(&u32::from(*key))) {
            return Some(keys.iter().map(|key| FIRST_ICON + u32::from(*key)).collect());
        }
    }
    if token == b"INPUT_MAINTAIN_RADAR_MODE" && DRAWN.get()?.contains(&0x12) { return Some(vec![FIRST_ICON + 0x12]); }
    if let Some(icons) = phone_hangup_selection(token, PHONE_CALL.phase(), &sources, DRAWN.get()?) { return Some(icons); }
    if WARDROBE.load(Ordering::Acquire) {
        let icon = match token {
            b"INPUT_GAME_MENU_TAB_LEFT" | b"INPUTHC_0xcbd5b26e" => Some(FIRST_ICON + b'Q' as u32),
            b"INPUT_GAME_MENU_TAB_RIGHT" | b"INPUTHC_0x110ad1d2" => Some(FIRST_ICON + b'E' as u32),
            b"INPUTHC_0x308588e6" => Some(FIRST_ICON + b'R' as u32),
            b"INPUTHC_0x43dbf61f" | b"INPUT_GAME_MENU_ACCEPT" => Some(FIRST_ICON + b'F' as u32),
            _ => None,
        };
        if let Some(icon) = icon && all_drawn(&[icon], drawn) { return Some(vec![icon]); }
    }
    if FOCUS_MOUSE.load(Ordering::Acquire) && matches!(token, b"INPUTHC_0xa09d7e9b" | b"INPUTHC_0xf2b5002a") && DRAWN.get()?.contains(&0x1001) {
        return Some(vec![FIRST_ICON + 0x1001]);
    }
    if COMPUTER_MOVE.load(Ordering::Acquire)
        && matches!(token, b"INPUTHC_0xf431d57a,INPUTHC_0x226eb1ef" | b"INPUTHC_0x226eb1ef,INPUTHC_0xf431d57a")
        && drawn.contains(&MOVE_CLUSTER)
    {
        return Some(vec![FIRST_ICON + MOVE_CLUSTER]);
    }
    if VEHICLE_ARM.load(Ordering::Acquire) && token == b"INPUTHC_0x231477f0" && drawn.contains(&SCROLL_ICON) {
        return Some(vec![FIRST_ICON + SCROLL_ICON]);
    }
    if VIEW_MENU.load(Ordering::Acquire)
        && matches!(token, b"INPUT_INSPECT_ZOOM" | b"INPUTHC_0x53296b75" | b"INPUT_114")
        && drawn.contains(&MOUSE_LEFT)
    {
        return Some(vec![FIRST_ICON + MOUSE_LEFT]);
    }
    if (MENU_SCROLL.load(Ordering::Acquire) || VIEW_MENU.load(Ordering::Acquire))
        && matches!(token, b"INPUTHC_0x308588e6" | b"INPUT_GAME_MENU_CANCEL")
        && drawn.contains(&u32::from(b'R'))
    {
        return Some(vec![FIRST_ICON + u32::from(b'R')]);
    }
    if COUCH_TELEVISION.load(Ordering::Acquire) {
        let icons: &[u32] = match token {
            b"INPUT_GAME_MENU_OPTION" | b"INPUTHC_0xfbd7b3e6" => &[FIRST_ICON + b'E' as u32],
            b"INPUT_GAME_MENU_UP" | b"INPUTHC_0x911cb09e" => &[FIRST_ICON + b'T' as u32],
            b"INPUT_GAME_MENU_CANCEL" | b"INPUTHC_0x308588e6" => &[FIRST_ICON + b'R' as u32],
            b"INPUTHC_0x911cb09e,INPUTHC_0x4403f97f" => &[FIRST_ICON + SCROLL_ICON],
            b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" => &[FIRST_ICON + b'Q' as u32, FIRST_ICON + b'E' as u32],
            _ => &[],
        };
        if all_drawn(icons, drawn) { return Some(icons.to_vec()); }
    }
    if TELEVISION_VIEW.load(Ordering::Acquire) {
        let icons: &[u32] = match token {
            b"INPUTHC_0x465e9946" => &[FIRST_ICON + b'R' as u32],
            b"INPUTHC_0x911cb09e,INPUTHC_0x4403f97f" => &[FIRST_ICON + SCROLL_ICON],
            b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" => &[FIRST_ICON + b'Q' as u32, FIRST_ICON + b'E' as u32],
            _ => &[],
        };
        if all_drawn(icons, drawn) { return Some(icons.to_vec()); }
    }
    if TELEVISION.load(Ordering::Acquire) {
        let icons: &[u32] = match token {
            b"INPUTHC_0x465e9946" => &[FIRST_ICON + b'F' as u32],
            b"INPUTHC_0x911cb09e,INPUTHC_0x4403f97f" => &[FIRST_ICON + SCROLL_ICON],
            b"INPUTHC_0xad7fcc5b,INPUTHC_0x65f9ec5b" => &[FIRST_ICON + b'Q' as u32, FIRST_ICON + b'E' as u32],
            _ => &[],
        };
        if all_drawn(icons, drawn) { return Some(icons.to_vec()); }
    }
    if ALARM.load(Ordering::Acquire) && matches!(token, b"INPUTHC_0x911cb09e,INPUTHC_0x4403f97f" | b"INPUTHC_0x4403f97f,INPUTHC_0x911cb09e") && DRAWN.get()?.contains(&SCROLL_ICON) {
        return Some(vec![FIRST_ICON + SCROLL_ICON]);
    }
    if BOMB_PLACEMENT.load(Ordering::Acquire) && matches!(token, b"INPUTHC_0xfda83190,INPUTHC_0x4d8fb4c1" | b"INPUTHC_0x4d8fb4c1,INPUTHC_0xfda83190") && DRAWN.get()?.contains(&MOVE_CLUSTER) {
        return Some(vec![FIRST_ICON + MOVE_CLUSTER]);
    }
    if NIGHTCLUB.load(Ordering::Acquire) {
        let keys = *NIGHTCLUB_KEYS.read().unwrap_or_else(|e| e.into_inner());
        let icons = nightclub_icons(token, NIGHTCLUB_EFFECTS.load(Ordering::Acquire), keys, drawn);
        if icons.is_some() || [NIGHTCLUB_CANCEL_TOKEN, NIGHTCLUB_LOOK_TOKEN, NIGHTCLUB_PAIR_TOKEN].contains(&token) {
            return icons;
        }
    }
    if CAMERA_VIEW.load(Ordering::Acquire) {
        let key = match token { b"INPUTHC_0xcbd5b26e" => Some(b'Q'), b"INPUTHC_0x110ad1d2" => Some(b'E'), _ => None };
        if let Some(key) = key && DRAWN.get()?.contains(&u32::from(key)) { return Some(vec![FIRST_ICON + u32::from(key)]); }
    }
    if token == b"INPUTHC_0xb28245d7" && DRAWN.get()?.contains(&0x1b) {
        return Some(vec![FIRST_ICON + 0x1b]);
    }
    if video_game_move_active() && matches!(token, b"INPUT_16" | b"INPUT_17" | b"INPUT_20" | b"INPUT_58") && DRAWN.get()?.contains(&MOVE_CLUSTER) {
        return Some(vec![FIRST_ICON + MOVE_CLUSTER]);
    }
    if video_game_drag_active() && matches!(token, b"INPUT_25" | b"INPUT_26") && DRAWN.get()?.contains(&MOUSE_LEFT) {
        return Some(vec![FIRST_ICON + MOUSE_LEFT]);
    }
    if video_game_mouse_active() && matches!(token, b"INPUT_25" | b"INPUT_26") && DRAWN.get()?.contains(&MOUSE_MOVE) {
        return Some(vec![FIRST_ICON + MOUSE_MOVE]);
    }
    if meditation_active() {
        let icon = match token { b"INPUT_35" => Some(10009), b"INPUT_37" => Some(10010), b"INPUT_16" => Some(10011), b"INPUT_25" => Some(10016), b"INPUT_17" => Some(10013), b"INPUT_26" => Some(10015), _ => None };
        if let Some(icon) = icon { return Some(vec![icon]); }
    }
    if token == b"INPUT_32" && GRAPPLE_COUNTER.load(Ordering::Acquire) && drawn.contains(&MOUSE_LEFT) { return Some(vec![10008]); }
    if POOL_PLACEMENT.load(Ordering::Acquire) && drawn.contains(&MOVE_CLUSTER) {
        let number = match token { b"INPUT_16" => Some(10004), b"INPUT_17" => Some(10005), b"INPUT_20" => Some(10006), b"INPUT_58" => Some(10007), _ => None };
        if let Some(number) = number { return Some(vec![number]); }
    }
    if let Some(icons) = aircraft_selection(token, AIRCRAFT_PROMPTS.load(Ordering::Acquire), &sources, drawn) { return Some(icons); }
    if let Some(icons) = wheel_heal_selection(token, WHEEL_HEAL_PROMPT.load(Ordering::Acquire), &sources, drawn) { return Some(icons); }
    if token == b"INPUT_37" && minigame_trigger_active() && drawn.contains(&MOUSE_LEFT) {
        return Some(vec![FIRST_ICON + MOUSE_LEFT]);
    }
    if token == b"INPUT_30" && gym_space_active() && drawn.contains(&0x20) {
        return Some(vec![GYM_SPACE_ICON]);
    }
    let phone = *PHONE_BUTTONS.read().unwrap_or_else(|e| e.into_inner());
    if matches!(token, b"INPUTHC_0x81c1294d" | b"INPUTHC_0xcbd5b26e,INPUTHC_0x110ad1d2" | b"INPUTHC_0x110ad1d2,INPUTHC_0xcbd5b26e" | b"INPUTHC_0xe885ef16,INPUTHC_0x17bec168" | b"INPUTHC_0x17bec168,INPUTHC_0xe885ef16")
        && let Some(icons) = phone_literal(b"INPUT_34,INPUT_36", phone, &sources, drawn) { return Some(icons); }
    if let Some(icons) = phone_literal(token, phone, &sources, drawn) { return Some(icons); }
    let fishing = *FISHING_ACTIONS.read().unwrap_or_else(|e| e.into_inner());
    if let Some(icons) = fishing_group(token, fishing, drawn, &mut group) { return Some(icons); }
    let inspect = *INSPECT_ROTATION.read().unwrap_or_else(|e| e.into_inner());
    if let Some(icons) = inspect_rotation_group(token, inspect, &sources, drawn, &mut group) { return Some(icons); }
    let photo = *PHOTO_BUTTONS.read().unwrap_or_else(|e| e.into_inner());
    if let Some(icons) = photo_literal(token, photo, &sources, drawn) { return Some(icons); }
    if let Some(icons) = photo_group(token, photo, &sources, drawn, &mut group) { return Some(icons); }
    let vehicle = *VEHICLE_AUDIO_ACTIONS.read().unwrap_or_else(|e| e.into_inner());
    if vehicle.is_some() || VEHICLE_AUDIO_TRANSITION.load(Ordering::Relaxed) {
        let key = match token {
            b"INPUT_HUD_QUICK_SELECT_QUICK_USE_PRIMARY" | b"INPUTHC_0x2401939b" | b"INPUT_778" => u32::from(b'F'),
            b"INPUT_HUD_QUICK_SELECT_TOGGLE_STATS_ALT" | b"INPUTHC_0x2a0d44d3" | b"INPUT_824" => 0x09,
            b"INPUT_HUD_QUICK_SELECT_AUDIO_SELECTION_PREV" => MOUSE_LEFT,
            b"INPUT_HUD_QUICK_SELECT_AUDIO_SELECTION_NEXT" => 0x1001,
            b"INPUT_GAME_MENU_RIGHT_AXIS_Y" if vehicle.is_none() => SCROLL_ICON,
            _ => 0,
        };
        if key != 0 && drawn.contains(&key) { return Some(vec![FIRST_ICON + key]); }
    }
    if let Some(icons) = vehicle_audio_token(token, vehicle, &sources, drawn, &mut group) { return Some(icons); }
    select(token, &sources, drawn, group)
}

/// Whether there are `icons` and each has a picture; without one the title shows nothing in its place.
fn all_drawn(icons: &[u32], drawn: &HashSet<u32>) -> bool {
    !icons.is_empty() && icons.iter().all(|icon| icon.checked_sub(FIRST_ICON).is_some_and(|key| drawn.contains(&key)))
}

fn phone_hangup_selection(token: &[u8], phase: u8, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if token != b"INPUTHC_0xed3bb0ff" || phase < CALL_WAIT_RELEASE { return None; }
    select(b"INPUTHC_0x4cf871d0", bindings, drawn, |_| None)
}

fn wheel_heal_selection(token: &[u8], active: bool, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !active || !matches!(token, b"INPUT_GAME_MENU_OPTION" | b"INPUTHC_0xfbd7b3e6") { return None; }
    select(b"INPUTHC_0x4fa794df", bindings, drawn, |_| None)
}

fn vehicle_audio_token(token: &[u8], actions: Option<[u32; 6]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>, group: &mut impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let actions = actions?;
    for part in token.split(|&byte| byte == b',') {
        if matches!(part, b"INPUT_21" | b"INPUT_22" | b"INPUT_27" | b"INPUT_GAME_MENU_RIGHT_AXIS_Y") { continue; }
        let hashes = if part.starts_with(b"INPUTHC_") { vec![action_hash(part)?] }
            else if part.starts_with(b"ACTION") || part.starts_with(b"INPUT") { group(part)? }
            else { return None };
        if hashes.is_empty() || hashes.iter().any(|hash| !actions.contains(hash)) { return None; }
    }
    vehicle_audio_keys(actions, bindings, drawn)
}

fn vehicle_audio_keys(actions: [u32; 6], bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    let up = bindings.get(&actions[1])?;
    let down = bindings.get(&actions[2])?;
    if up.as_slice() == [0x1008] && down.as_slice() == [0x1009] && drawn.contains(&SCROLL_ICON) {
        return Some(vec![FIRST_ICON + SCROLL_ICON]);
    }
    if up.as_slice() == [0x26] && down.as_slice() == [0x28] && drawn.contains(&UP_DOWN_ICON) {
        return Some(vec![FIRST_ICON + UP_DOWN_ICON]);
    }
    let mut icons = Vec::new();
    for source in up.iter().chain(down) {
        if !drawn.contains(source) { return None; }
        let icon = FIRST_ICON + source;
        if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
    }
    if icons.is_empty() { icons.push(UNBOUND_ICON); }
    Some(icons)
}

fn aircraft_selection(token: &[u8], active: bool, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !active { return None; }
    let mut icons = Vec::new();
    for part in token.split(|&b| b == b',') {
        let source = if part.eq_ignore_ascii_case(b"INPUT_VEH_PLANE_THROTTLE_UP") || part.eq_ignore_ascii_case(b"INPUTHC_0x0a51c67e") {
            b"INPUTHC_0x7232bab3".as_slice()
        } else if part.eq_ignore_ascii_case(b"INPUT_VEH_PLANE_PITCH_UP_ONLY") || part.eq_ignore_ascii_case(b"INPUTHC_0x6a924faf") {
            b"INPUTHC_0x6280ba1a".as_slice()
        } else if part.eq_ignore_ascii_case(b"INPUT_VEH_PLANE_YAW_LEFT") || part.eq_ignore_ascii_case(b"INPUTHC_0xa8d423c5") {
            b"INPUTHC_0x31589ad1".as_slice()
        } else if part.eq_ignore_ascii_case(b"INPUT_VEH_PLANE_YAW_RIGHT") || part.eq_ignore_ascii_case(b"INPUTHC_0x74906321") {
            b"INPUTHC_0xbd143fc6".as_slice()
        } else { return None };
        for icon in select(source, bindings, drawn, |_| None)? {
            if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
        }
    }
    Some(icons)
}

pub(super) fn vehicle_registration_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !VEHICLE_REGISTRATION.load(Ordering::Acquire) || !(bindings.active)() { return None; }
    vehicle_registration_selection(original)
}

fn vehicle_registration_selection(original: &[u32]) -> Option<Vec<u32>> {
    let mut changed = false;
    let result = original.iter().map(|&id| match id {
        31 => { changed = true; 10000 },
        34 => { changed = true; 10001 },
        36 => { changed = true; 10002 },
        _ => id,
    }).collect();
    changed.then_some(result)
}

pub(super) fn radar_location_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() || !RADAR_LOCATION.load(Ordering::Acquire) { return None; }
    let drawn = DRAWN.get()?;
    radar_location_selection(original, drawn)
}

fn radar_location_selection(original: &[u32], drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !original.iter().any(|id| matches!(id, 25 | 39)) { return None; }
    let mut result = Vec::new();
    for &id in original {
        let parameter = match id { 25 => MOUSE_LEFT, 39 => u32::from(b'M'), _ => { result.push(id); continue; } };
        if !drawn.contains(&parameter) { return None; }
        result.push(FIRST_ICON + parameter);
    }
    Some(result)
}

pub(super) fn puzzle_stick_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let mode = puzzle_stick_mode();
    if mode == 0 || !DRAWN.get()?.contains(&MOUSE_MOVE) { return None; }
    let is_stick = |id: u32| ((mode & 1 != 0) && matches!(id, 13..=20 | 58))
        || ((mode & 2 != 0) && matches!(id, 21..=29 | 59));
    if !original.iter().any(|&id| is_stick(id)) { return None; }
    Some(original.iter().map(|&id| if is_stick(id) { FIRST_ICON + MOUSE_MOVE } else { id }).collect())
}

pub(super) fn minigame_trigger_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    minigame_trigger_original_selection(original, minigame_trigger_active(), DRAWN.get()?)
}

pub(super) fn video_game_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let move_active = video_game_move_active();
    let third_active = THIRD_VIDEO_GAME.load(Ordering::Acquire) && READY.load(Ordering::Acquire) && BINDINGS.get().is_some_and(|bindings| (bindings.active)());
    let mouse_active = video_game_mouse_active() || third_active;
    let drag_active = video_game_drag_active();
    if !move_active && !mouse_active && !drag_active { return None; }
    let drawn = DRAWN.get()?;
    let mut changed = false;
    let result = original.iter().map(|&id| match id {
        39 if move_active && drawn.contains(&u32::from(b'B')) => { changed = true; FIRST_ICON + u32::from(b'B') },
        16 | 17 | 20 | 58 if (move_active || third_active) && drawn.contains(&MOVE_CLUSTER) => { changed = true; FIRST_ICON + MOVE_CLUSTER },
        25 | 26 if drag_active && drawn.contains(&MOUSE_LEFT) => { changed = true; FIRST_ICON + MOUSE_LEFT },
        25 | 26 if mouse_active && drawn.contains(&MOUSE_MOVE) => { changed = true; FIRST_ICON + MOUSE_MOVE },
        _ => id,
    }).collect();
    changed.then_some(result)
}

pub(super) fn meditation_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    meditation_original_selection(original, meditation_active())
}

fn meditation_original_selection(original: &[u32], active: bool) -> Option<Vec<u32>> {
    if !active { return None; }
    let mut changed = false;
    let result = original.iter().map(|&icon| match icon {
        35 => { changed = true; 10009 }, 37 => { changed = true; 10010 },
        16 => { changed = true; 10011 }, 25 => { changed = true; 10016 },
        17 => { changed = true; 10013 }, 26 => { changed = true; 10015 },
        _ => icon,
    }).collect();
    changed.then_some(result)
}

pub(super) fn grapple_counter_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    grapple_counter_selection(original, READY.load(Ordering::Acquire) && (bindings.active)() && GRAPPLE_COUNTER.load(Ordering::Acquire), DRAWN.get()?)
}

fn grapple_counter_selection(original: &[u32], active: bool, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !active || !drawn.contains(&MOUSE_LEFT) || !original.contains(&32) { return None; }
    Some(original.iter().map(|&icon| if icon == 32 { 10008 } else { icon }).collect())
}

pub(super) fn pool_placement_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() || !POOL_PLACEMENT.load(Ordering::Acquire) || !DRAWN.get()?.contains(&MOVE_CLUSTER) { return None; }
    let mut changed = false;
    let result = original.iter().map(|&icon| match icon {
        16 => { changed = true; 10004 },
        17 => { changed = true; 10005 },
        20 => { changed = true; 10006 },
        58 => { changed = true; 10007 },
        _ => icon,
    }).collect();
    changed.then_some(result)
}

pub(super) fn gym_space_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    gym_space_original_selection(original, gym_space_active(), DRAWN.get()?)
}

fn gym_space_original_selection(original: &[u32], active: bool, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !active || !drawn.contains(&0x20) || !original.contains(&30) { return None; }
    Some(original.iter().map(|&icon| if icon == 30 { GYM_SPACE_ICON } else { icon }).collect())
}

fn minigame_trigger_original_selection(original: &[u32], active: bool, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !active || !drawn.contains(&MOUSE_LEFT) || !original.contains(&37) { return None; }
    Some(original.iter().map(|&icon| if icon == 37 { FIRST_ICON + MOUSE_LEFT } else { icon }).collect())
}

pub(super) fn vehicle_audio_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() { return None; }
    let vehicle = *VEHICLE_AUDIO_ACTIONS.read().unwrap_or_else(|e| e.into_inner());
    vehicle_audio_original_selection(original, vehicle, &bindings.snapshot(), DRAWN.get()?)
}

fn vehicle_audio_original_selection(original: &[u32], actions: Option<[u32; 6]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    if !original.iter().any(|icon| matches!(icon, 21 | 22 | 27)) { return None; }
    let replacement = vehicle_audio_keys(actions?, bindings, drawn)?;
    let mut result = Vec::new();
    for &icon in original {
        let ids = if matches!(icon, 21 | 22 | 27) { replacement.as_slice() } else { std::slice::from_ref(&icon) };
        for &id in ids {
            if !result.contains(&id) && result.len() < MAX_ICONS { result.push(id); }
        }
    }
    Some(result)
}

pub(super) fn photo_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() { return None; }
    let photo = *PHOTO_BUTTONS.read().unwrap_or_else(|e| e.into_inner());
    photo_original_selection(original, photo, &bindings.snapshot(), DRAWN.get()?)
}

pub(super) fn phone_original_icons(original: &[u32]) -> Option<Vec<u32>> {
    let bindings = BINDINGS.get()?;
    if !READY.load(Ordering::Acquire) || !(bindings.active)() { return None; }
    let phone = *PHONE_BUTTONS.read().unwrap_or_else(|e| e.into_inner());
    phone_original_selection(original, phone, &bindings.snapshot(), DRAWN.get()?)
}

fn phone_original_selection(original: &[u32], phone: Option<[u32; 4]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    phone?;
    if (original == [34, 36] || original == [36, 34])
        && let Some(icons) = phone_literal(b"INPUT_34,INPUT_36", phone, bindings, drawn)
        && icons == [FIRST_ICON + SCROLL_ICON] { return Some(icons); }
    if (original == [21, 22] || original == [22, 21])
        && let Some(icons) = phone_literal(b"INPUT_27", phone, bindings, drawn)
        && icons == [FIRST_ICON + SCROLL_ICON] { return Some(icons); }
    let mut changed = false;
    let mut result = Vec::new();
    for &icon in original {
        let token = match icon { 21 => Some(b"INPUT_21".as_slice()), 22 => Some(b"INPUT_22".as_slice()), 27 => Some(b"INPUT_27".as_slice()), 34 => Some(b"INPUT_34".as_slice()), 36 => Some(b"INPUT_36".as_slice()), _ => None };
        if let Some(replacement) = token.and_then(|token| phone_literal(token, phone, bindings, drawn)) {
            changed = true;
            for id in replacement {
                if !result.contains(&id) && result.len() < MAX_ICONS { result.push(id); }
            }
        } else if result.len() < MAX_ICONS {
            result.push(icon);
        }
    }
    changed.then_some(result)
}

fn photo_original_selection(original: &[u32], photo: Option<[u32; 8]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    photo?;
    let mut changed = false;
    let mut result = Vec::new();
    for &icon in original {
        let token = match icon {
            16 | 17 | 20 | 58 => Some(b"INPUT_17".as_slice()),
            25 | 26 | 29 | 59 => Some(b"INPUT_26".as_slice()),
            35 => Some(b"INPUT_35".as_slice()),
            37 => Some(b"INPUT_37".as_slice()),
            _ => None,
        };
        if let Some(replacement) = token.and_then(|token| photo_literal(token, photo, bindings, drawn)) {
            changed = true;
            for id in replacement {
                if !result.contains(&id) && result.len() < MAX_ICONS { result.push(id); }
            }
        } else if result.len() < MAX_ICONS {
            result.push(icon);
        }
    }
    changed.then_some(result)
}

fn photo_literal(token: &[u8], actions: Option<[u32; 8]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    let actions = actions?;
    let axis_matches = |indices: [usize; 2], expected: [[u32; 2]; 2]| {
        indices.into_iter().zip(expected).all(|(index, want)| bindings.get(&actions[index]).is_some_and(|actual| actual.as_slice() == want))
    };
    let mut icons = Vec::new();
    for part in token.split(|&byte| byte == b',') {
        let cluster = match part {
            b"INPUT_16" | b"INPUT_17" | b"INPUT_18" | b"INPUT_19" | b"INPUT_20" => Some((MOVE_CLUSTER, [0, 1], [[b'D' as u32, b'A' as u32], [b'S' as u32, b'W' as u32]])),
            b"INPUT_25" | b"INPUT_26" | b"INPUT_27" | b"INPUT_28" | b"INPUT_29" => Some((LOOK_CLUSTER, [2, 3], [[b'L' as u32, b'J' as u32], [b'K' as u32, b'I' as u32]])),
            _ => None,
        };
        if let Some((parameter, indices, expected)) = cluster {
            if !drawn.contains(&parameter) || !axis_matches(indices, expected) { return None; }
            let icon = FIRST_ICON + parameter;
            if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
            continue;
        }
        let index = match part { b"INPUT_35" => 4, b"INPUT_37" => 5, _ => return None };
        for source in bindings.get(&actions[index])? {
            if !drawn.contains(source) { return None; }
            let icon = FIRST_ICON + source;
            if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
        }
    }
    if icons.is_empty() { icons.push(UNBOUND_ICON); }
    Some(icons)
}

fn inspect_rotation_group(token: &[u8], actions: Option<[u32; 2]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>, group: &mut impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let [x, y] = actions?;
    // The pair of keys, alone or after the axis's mouse source (a paper turns with both).
    let keys = |action: &u32, mouse: u32, keys: [u32; 2]| bindings.get(action)
        .is_some_and(|sources| sources.strip_prefix(&[mouse]).unwrap_or(sources) == keys);
    if !drawn.contains(&LOOK_CLUSTER)
        || !keys(&x, 0x100a, [b'L' as u32, b'J' as u32])
        || !keys(&y, 0x100b, [b'K' as u32, b'I' as u32]) { return None; }
    let mut found = [false; 2];
    for part in token.split(|&b| b == b',') {
        let hashes = if part.starts_with(b"INPUTHC_") { vec![action_hash(part)?] }
            else if part.starts_with(b"ACTION") || part.starts_with(b"INPUT") { group(part)? }
            else { return None };
        if hashes.is_empty() || hashes.iter().any(|hash| *hash != x && *hash != y) { return None; }
        for hash in hashes { if hash == x { found[0] = true; } if hash == y { found[1] = true; } }
    }
    if !found.into_iter().all(|value| value) { return None; }
    if BROWSE_MOUSE.load(Ordering::Acquire) && drawn.contains(&MOUSE_MOVE) { Some(vec![10015]) } else { Some(vec![10014]) }
}

fn fishing_group(token: &[u8], actions: Option<[u32; 3]>, drawn: &HashSet<u32>, group: &mut impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let [x, y, down] = actions?;
    if !drawn.contains(&SCROLL_ICON) { return None; }
    let mut found = [false; 2];
    for part in token.split(|&b| b == b',') {
        let hashes = if part.starts_with(b"INPUTHC_") { vec![action_hash(part)?] }
            else if part.starts_with(b"ACTION") || part.starts_with(b"INPUT") { group(part)? }
            else { return None };
        if hashes.is_empty() || hashes.iter().any(|hash| *hash != x && *hash != y && *hash != down) { return None; }
        for hash in hashes { if hash == x { found[0] = true; } if hash == y || hash == down { found[1] = true; } }
    }
    found.into_iter().all(|v| v).then_some(vec![FIRST_ICON + SCROLL_ICON])
}

fn photo_group(token: &[u8], actions: Option<[u32; 8]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>, group: &mut impl FnMut(&[u8]) -> Option<Vec<u32>>) -> Option<Vec<u32>> {
    let actions = actions?;
    if !token.starts_with(b"ACTION") || token.contains(&b',') { return None; }
    let hashes = group(token)?;
    let has_pair = |a: usize, b: usize| hashes.contains(&actions[a]) && hashes.contains(&actions[b]);
    let literal = if has_pair(0, 1) || has_pair(6, 7) { b"INPUT_17".as_slice() }
        else if has_pair(2, 3) { b"INPUT_26".as_slice() } else { return None };
    photo_literal(literal, Some(actions), bindings, drawn)
}

fn phone_literal(token: &[u8], actions: Option<[u32; 4]>, bindings: &HashMap<u32, Vec<u32>>, drawn: &HashSet<u32>) -> Option<Vec<u32>> {
    let actions = actions?;
    if matches!(token, b"INPUT_34,INPUT_36" | b"INPUT_36,INPUT_34")
        && bindings.get(&actions[0]).is_some_and(|sources| sources.as_slice() == [0x1008])
        && bindings.get(&actions[1]).is_some_and(|sources| sources.as_slice() == [0x1009])
        && drawn.contains(&SCROLL_ICON) { return Some(vec![FIRST_ICON + SCROLL_ICON]); }
    if matches!(token, b"INPUT_27" | b"INPUT_21,INPUT_22" | b"INPUT_22,INPUT_21")
        && bindings.get(&actions[2]).is_some_and(|sources| sources.contains(&0x1008))
        && bindings.get(&actions[3]).is_some_and(|sources| sources.contains(&0x1009))
        && drawn.contains(&SCROLL_ICON) { return Some(vec![FIRST_ICON + SCROLL_ICON]); }
    let mut icons = Vec::new();
    for part in token.split(|&byte| byte == b',') {
        let indices: &[usize] = match part { b"INPUT_34" => &[0], b"INPUT_36" => &[1], b"INPUT_21" => &[2], b"INPUT_22" => &[3], b"INPUT_27" => &[2, 3], _ => return None };
        for &index in indices {
            let sources = bindings.get(&actions[index])?;
            if sources.iter().any(|source| !drawn.contains(source)) { return None; }
            for source in sources {
                let icon = FIRST_ICON + source;
                if !icons.contains(&icon) && icons.len() < MAX_ICONS { icons.push(icon); }
            }
        }
    }
    if icons.is_empty() { icons.push(UNBOUND_ICON); }
    Some(icons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{fixtures::{icon_movie, known_icons}, Glyph};
    use larp_formats::gfx::{Contour, Edge};

    fn key(c: u8) -> u32 {
        u32::from(c)
    }

    fn defaults() -> NightclubKeys {
        NightclubKeys {
            cancel: Some(0x08),
            look: [b'1', b'2', b'3', b'4'].map(|c| Some(key(c))),
            pair: [Some(key(b'Q')), Some(key(b'E'))],
        }
    }

    fn icons(chars: &[u8]) -> Option<Vec<u32>> {
        Some(chars.iter().map(|&c| FIRST_ICON + key(c)).collect())
    }

    #[test]
    fn a_key_without_a_picture_leaves_the_prompt_to_the_title() {
        let drawn = HashSet::from([key(b'Q'), SCROLL_ICON]);
        assert!(all_drawn(&[FIRST_ICON + key(b'Q')], &drawn));
        assert!(all_drawn(&[FIRST_ICON + SCROLL_ICON, FIRST_ICON + key(b'Q')], &drawn));
        assert!(!all_drawn(&[FIRST_ICON + key(b'Q'), FIRST_ICON + key(b'E')], &drawn));
        assert!(!all_drawn(&[], &drawn) && !all_drawn(&[0], &drawn));
    }

    #[test]
    fn nightclub_prompts_require_every_keycap_to_be_drawn() {
        let drawn = HashSet::from([0x08, MOUSE_LEFT, MOVE_CLUSTER, key(b'1'), key(b'2'), key(b'3'), key(b'4'), key(b'Q'), key(b'E')]);
        let keys = Some(defaults());
        assert_eq!(nightclub_icons(NIGHTCLUB_CANCEL_TOKEN, false, keys, &drawn), Some(vec![FIRST_ICON + 0x08]));
        assert_eq!(nightclub_icons(b"INPUTHC_0xc7b5340a", true, keys, &drawn), Some(vec![FIRST_ICON + MOUSE_LEFT]));
        assert_eq!(nightclub_icons(b"INPUTHC_0xc7b5340a", false, keys, &drawn), None);
        assert_eq!(nightclub_icons(b"INPUTHC_0xf431d57a,INPUTHC_0x226eb1ef", false, keys, &drawn), Some(vec![FIRST_ICON + MOVE_CLUSTER]));
        assert_eq!(nightclub_icons(NIGHTCLUB_LOOK_TOKEN, false, keys, &drawn), icons(b"1234"));
        assert_eq!(nightclub_icons(NIGHTCLUB_PAIR_TOKEN, false, keys, &drawn), icons(b"QE"));
        let without_four = drawn.iter().copied().filter(|&p| p != key(b'4')).collect::<HashSet<_>>();
        assert_eq!(nightclub_icons(NIGHTCLUB_LOOK_TOKEN, false, keys, &without_four), None);
        assert_eq!(nightclub_icons(b"INPUTHC_unknown", false, keys, &drawn), None);
        assert_eq!(nightclub_icons(NIGHTCLUB_CANCEL_TOKEN, false, None, &drawn), None, "nothing published: the title's prompt");
    }

    #[test]
    fn the_nightclub_prompts_follow_remapped_bindings() {
        // Cancel on Tab, look on Z/-X and C/-V, previous/next on R/F: every original
        // keycap is drawn too, and the remapped keys are shown.
        let remapped = NightclubKeys {
            cancel: Some(0x09),
            look: [b'Z', b'X', b'C', b'V'].map(|c| Some(key(c))),
            pair: [Some(key(b'R')), Some(key(b'F'))],
        };
        let mut drawn = HashSet::from([0x08, 0x09, key(b'1'), key(b'2'), key(b'3'), key(b'4'), key(b'Q'), key(b'E')]);
        drawn.extend(b"ZXCVRF".iter().map(|&c| key(c)));
        let keys = Some(remapped);
        assert_eq!(nightclub_icons(NIGHTCLUB_CANCEL_TOKEN, false, keys, &drawn), Some(vec![FIRST_ICON + 0x09]));
        assert_eq!(nightclub_icons(NIGHTCLUB_LOOK_TOKEN, false, keys, &drawn), icons(b"ZXCV"));
        assert_eq!(nightclub_icons(NIGHTCLUB_PAIR_TOKEN, false, keys, &drawn), icons(b"RF"));
        // One remapped keycap not drawn: that prompt is the title's, the others still follow.
        let without_v = drawn.iter().copied().filter(|&p| p != key(b'V')).collect::<HashSet<_>>();
        assert_eq!(nightclub_icons(NIGHTCLUB_LOOK_TOKEN, false, keys, &without_v), None);
        assert_eq!(nightclub_icons(NIGHTCLUB_PAIR_TOKEN, false, keys, &without_v), icons(b"RF"));
        // An action with no single key (none, or two) keeps the title's prompt.
        let unrepresentable = NightclubKeys { cancel: None, look: [Some(key(b'Z')), None, Some(key(b'C')), Some(key(b'V'))], pair: [None, Some(key(b'F'))] };
        for token in [NIGHTCLUB_CANCEL_TOKEN, NIGHTCLUB_LOOK_TOKEN, NIGHTCLUB_PAIR_TOKEN] {
            assert_eq!(nightclub_icons(token, false, Some(unrepresentable), &drawn), None);
        }
    }

    #[test]
    fn meditation_icons_only_change_in_active_keyboard_mode() {
        let original = [35, 37, 16, 25, 17, 26, 30];
        assert_eq!(meditation_original_selection(&original, false), None);
        assert_eq!(meditation_original_selection(&original, true), Some(vec![10009, 10010, 10011, 10016, 10013, 10015, 30]));
        assert_eq!(meditation_original_selection(&[30], true), None);
    }

    #[test]
    fn space_icon_is_drawn_without_font_glyphs() {
        let original = icon_movie(&known_icons());
        let (movie, drawn) = draw(&original, &|c| if c == '-' { square(c) } else { None }).unwrap();
        assert!(drawn.contains(&0x20));
        let movie = gfx::Movie::parse(&movie).unwrap();
        let (id, _) = movie.classes().unwrap().into_iter().find(|(_, name)| icon_number(name) == Some(FIRST_ICON + 0x20)).unwrap();
        let sprite = movie.sprites().unwrap().into_iter().find(|sprite| sprite.id == id).unwrap();
        assert_eq!(sprite.placements.len(), 2);
    }

    #[test]
    fn mouse_buttons_and_wheels_use_vector_shapes() {
        use super::super::mouse_icons::{MouseButton, render_mouse_icon};
        for (parameter, button) in [(0x1000, MouseButton::Left), (0x1001, MouseButton::Right),
            (0x1002, MouseButton::Middle), (0x1003, MouseButton::Back), (0x1004, MouseButton::Forward)] {
            assert_eq!(mouse_shapes(parameter), render_mouse_icon(button, &[0, 0, 0]));
        }
        for parameter in [0x1008, 0x1009] { assert_eq!(mouse_shapes(parameter).unwrap().len(), 3); }
        assert_ne!(mouse_shapes(0x1008), mouse_shapes(0x1009));
        assert!(mouse_shapes(0x1005).is_none());
    }

    #[test]
    fn vehicle_registration_icons_keep_controller_mappings() {
        assert_eq!(vehicle_registration_selection(&[31, 34, 36, 30]), Some(vec![10000, 10001, 10002, 30]));
        assert_eq!(vehicle_registration_selection(&[30]), None);
    }

    #[test]
    fn aircraft_prompts_follow_throttle_and_pitch_up_bindings() {
        let mut bindings = HashMap::from([(0x7232_bab3, vec![u32::from(b'W')]), (0x6280_ba1a, vec![u32::from(b'K')]),
            (0x3158_9ad1, vec![u32::from(b'A')]), (0xbd14_3fc6, vec![u32::from(b'D')])]);
        let drawn = HashSet::from([u32::from(b'W'), u32::from(b'K'), u32::from(b'Z'), u32::from(b'A'), u32::from(b'D')]);
        for token in [b"INPUT_VEH_PLANE_THROTTLE_UP".as_slice(), b"INPUTHC_0x0a51c67e".as_slice()] {
            assert_eq!(aircraft_selection(token, true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'W')]));
            assert_eq!(aircraft_selection(token, false, &bindings, &drawn), None);
        }
        assert_eq!(aircraft_selection(b"INPUT_VEH_PLANE_PITCH_UP_ONLY", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'K')]));
        assert_eq!(aircraft_selection(b"INPUTHC_0x6a924faf", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'K')]));
        bindings.insert(0x6280_ba1a, vec![u32::from(b'Z')]);
        assert_eq!(aircraft_selection(b"INPUT_VEH_PLANE_PITCH_UP_ONLY", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Z')]));
        assert_eq!(aircraft_selection(b"INPUT_VEH_PLANE_YAW_LEFT,INPUT_VEH_PLANE_YAW_RIGHT", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'A'), FIRST_ICON + u32::from(b'D')]));
        assert_eq!(aircraft_selection(b"INPUTHC_0xa8d423c5", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'A')]));
        assert_eq!(aircraft_selection(b"INPUTHC_0x74906321", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'D')]));
        assert_eq!(aircraft_selection(b"INPUT_ATTACK", true, &bindings, &drawn), None);
    }

    #[test]
    fn phone_call_requires_a_release_after_the_hangup_prompt() {
        let call = PhoneCall::default();
        call.prompt(b"INPUTHC_0xed3bb0ff");
        assert_eq!(call.phase(), CALL_IDLE);
        call.context(true, false);
        assert_eq!(call.phase(), CALL_PENDING);
        call.prompt(b"INPUTHC_0x4cf871d0");
        assert_eq!(call.phase(), CALL_RINGING);
        call.context(true, true);
        call.prompt(b"INPUTHC_0xed3bb0ff");
        assert_eq!(call.phase(), CALL_WAIT_RELEASE);
        call.context(true, true);
        assert_eq!(call.phase(), CALL_WAIT_RELEASE);
        call.context(true, false);
        assert_eq!(call.phase(), CALL_CONNECTED);
        call.prompt(b"INPUTHC_0x4cf871d0");
        assert_eq!(call.phase(), CALL_CONNECTED);
        call.context(false, false);
        assert_eq!(call.phase(), CALL_IDLE);
    }

    #[test]
    fn phone_hangup_prompt_uses_the_answer_binding_only_during_a_call() {
        let token = b"INPUTHC_0xed3bb0ff";
        let bindings = HashMap::from([(0x4cf8_71d0, vec![u32::from(b'T')])]);
        let drawn = HashSet::from([u32::from(b'T')]);
        assert_eq!(phone_hangup_selection(token, CALL_RINGING, &bindings, &drawn), None);
        assert_eq!(phone_hangup_selection(token, CALL_WAIT_RELEASE, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'T')]));
        assert_eq!(phone_hangup_selection(token, CALL_CONNECTED, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'T')]));
        assert_eq!(phone_hangup_selection(b"INPUTHC_0x4cf871d0", CALL_CONNECTED, &bindings, &drawn), None);
    }

    #[test]
    fn wheel_healing_prompt_follows_the_actual_shortcut_binding() {
        let mut bindings = HashMap::from([(0x4fa7_94df, vec![u32::from(b'R')]), (0xfbd7_b3e6, vec![0x20])]);
        let drawn = HashSet::from([u32::from(b'R'), u32::from(b'Z'), 0x20]);
        for token in [b"INPUT_GAME_MENU_OPTION".as_slice(), b"INPUTHC_0xfbd7b3e6".as_slice()] {
            assert_eq!(wheel_heal_selection(token, true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'R')]));
            assert_eq!(wheel_heal_selection(token, false, &bindings, &drawn), None);
        }
        bindings.insert(0x4fa7_94df, vec![u32::from(b'Z')]);
        assert_eq!(wheel_heal_selection(b"INPUT_GAME_MENU_OPTION", true, &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Z')]));
        assert_eq!(wheel_heal_selection(b"INPUT_GAME_MENU_ACCEPT", true, &bindings, &drawn), None);
    }

    #[test]
    fn radar_location_icons_follow_view_and_stick_click() {
        let drawn = HashSet::from([MOUSE_LEFT, u32::from(b'M')]);
        assert_eq!(radar_location_selection(&[39, 25], &drawn), Some(vec![FIRST_ICON + u32::from(b'M'), FIRST_ICON + MOUSE_LEFT]));
        assert_eq!(radar_location_selection(&[30], &drawn), None);
    }

    #[test]
    fn minigame_trigger_replaces_only_the_right_trigger_icon() {
        let drawn = HashSet::from([MOUSE_LEFT]);
        assert_eq!(minigame_trigger_original_selection(&[16, 37, 30], true, &drawn), Some(vec![16, FIRST_ICON + MOUSE_LEFT, 30]));
        assert_eq!(minigame_trigger_original_selection(&[16, 37], false, &drawn), None);
        assert_eq!(minigame_trigger_original_selection(&[16, 37], true, &HashSet::new()), None);
        assert_eq!(minigame_trigger_original_selection(&[16], true, &drawn), None);
    }

    #[test]
    fn grapple_counter_replaces_only_the_x_icon() {
        let drawn = HashSet::from([MOUSE_LEFT]);
        assert_eq!(grapple_counter_selection(&[32, 30], true, &drawn), Some(vec![10008, 30]));
        assert_eq!(grapple_counter_selection(&[32], false, &drawn), None);
        assert_eq!(grapple_counter_selection(&[32], true, &HashSet::new()), None);
        assert_eq!(grapple_counter_selection(&[30], true, &drawn), None);
    }

    #[test]
    fn inspect_rotation_shows_the_key_cluster_with_or_without_the_mouse_axis() {
        let drawn = HashSet::from([LOOK_CLUSTER]);
        let keys = [vec![b'L' as u32, b'J' as u32], vec![b'K' as u32, b'I' as u32]];
        let with_mouse = [vec![0x100a, b'L' as u32, b'J' as u32], vec![0x100b, b'K' as u32, b'I' as u32]];
        let icons = |x: &Vec<u32>, y: &Vec<u32>| {
            let bindings = HashMap::from([(1, x.clone()), (2, y.clone())]);
            inspect_rotation_group(b"ACTION_INSPECT", Some([1, 2]), &bindings, &drawn, &mut |_| Some(vec![1, 2]))
        };
        // Browsing binds the keys alone; a paper has the mouse axis before them.
        assert_eq!(icons(&keys[0], &keys[1]), Some(vec![10014]));
        assert_eq!(icons(&with_mouse[0], &with_mouse[1]), Some(vec![10014]));
        // Anything else keeps the title's prompt: other keys, the mouse alone, the other axis's mouse source.
        assert_eq!(icons(&vec![b'D' as u32, b'A' as u32], &keys[1]), None);
        assert_eq!(icons(&vec![0x100a], &with_mouse[1]), None);
        assert_eq!(icons(&vec![0x100b, b'L' as u32, b'J' as u32], &with_mouse[1]), None);
        assert_eq!(icons(&with_mouse[0], &vec![0x100a, b'K' as u32, b'I' as u32]), None);
    }

    #[test]
    fn photo_literals_use_single_cluster_icons_and_configured_zoom_keys() {
        let ids = [1, 2, 3, 4, 5, 6, 7, 8];
        let bindings = HashMap::from([
            (1, vec![b'D' as u32, b'A' as u32]), (2, vec![b'S' as u32, b'W' as u32]),
            (3, vec![b'L' as u32, b'J' as u32]), (4, vec![b'K' as u32, b'I' as u32]),
            (5, vec![b'Q' as u32]), (6, vec![b'E' as u32]),
        ]);
        let drawn = HashSet::from([MOVE_CLUSTER, LOOK_CLUSTER, b'Q' as u32, b'E' as u32]);
        assert_eq!(photo_literal(b"INPUT_17", Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + MOVE_CLUSTER]));
        assert_eq!(photo_literal(b"INPUT_26", Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + LOOK_CLUSTER]));
        assert_eq!(photo_literal(b"INPUT_35,INPUT_37", Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + b'Q' as u32, FIRST_ICON + b'E' as u32]));
        assert_eq!(photo_literal(b"INPUT_17", None, &bindings, &drawn), None);
        assert_eq!(photo_group(b"ACTION_MOVEMENT", Some(ids), &bindings, &drawn, &mut |_| Some(vec![7, 8])), Some(vec![FIRST_ICON + MOVE_CLUSTER]));
        assert_eq!(photo_group(b"ACTION_LOOK", Some(ids), &bindings, &drawn, &mut |_| Some(vec![3, 4])), Some(vec![FIRST_ICON + LOOK_CLUSTER]));
        assert_eq!(photo_original_selection(&[35, 37], Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + b'Q' as u32, FIRST_ICON + b'E' as u32]));
        assert_eq!(photo_original_selection(&[17], Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + MOVE_CLUSTER]));
        assert_eq!(photo_original_selection(&[16], Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + MOVE_CLUSTER]));
        assert_eq!(photo_original_selection(&[26], Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + LOOK_CLUSTER]));
        assert_eq!(photo_original_selection(&[25], Some(ids), &bindings, &drawn), Some(vec![FIRST_ICON + LOOK_CLUSTER]));
        assert_eq!(photo_original_selection(&[30], Some(ids), &bindings, &drawn), None);
        assert_eq!(photo_original_selection(&[35], None, &bindings, &drawn), None);
        let mut changed = bindings.clone();
        changed.insert(1, vec![b'X' as u32]);
        assert_eq!(photo_literal(b"INPUT_17", Some(ids), &changed, &drawn), None);
    }

    #[test]
    fn photo_cluster_symbols_are_one_icon_each() {
        let original = icon_movie(&known_icons());
        let (redrawn, supported) = draw(&original, &square).unwrap();
        let movie = gfx::Movie::parse(&redrawn).unwrap();
        for parameter in [MOVE_CLUSTER, LOOK_CLUSTER, UP_DOWN_ICON] {
            assert!(supported.contains(&parameter));
            assert!(movie.classes().unwrap().iter().any(|(_, n)| icon_number(n) == Some(FIRST_ICON + parameter)));
        }
    }

    #[test]
    fn phone_literal_shoulders_use_the_current_tab_bindings_only_in_phone_mode() {
        let actions = [11, 12, 13, 14];
        let bindings = HashMap::from([(11, vec![u32::from(b'Q')]), (12, vec![u32::from(b'E')]), (13, vec![0x26]), (14, vec![0x28])]);
        let drawn = HashSet::from([u32::from(b'Q'), u32::from(b'E'), 0x26, 0x28]);
        assert_eq!(phone_literal(b"INPUT_34", Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Q')]));
        assert_eq!(phone_literal(b"INPUT_36", Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'E')]));
        assert_eq!(phone_literal(b"INPUT_34,INPUT_36", Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Q'), FIRST_ICON + u32::from(b'E')]));
        assert_eq!(phone_original_selection(&[34, 36], Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Q'), FIRST_ICON + u32::from(b'E')]));
        assert_eq!(phone_original_selection(&[34, 30], Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + u32::from(b'Q'), 30]));
        assert_eq!(phone_literal(b"INPUT_27", Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + 0x26, FIRST_ICON + 0x28]));
        assert_eq!(phone_original_selection(&[21, 22], Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + 0x26, FIRST_ICON + 0x28]));
        assert_eq!(phone_original_selection(&[27], Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + 0x26, FIRST_ICON + 0x28]));
        assert_eq!(phone_original_selection(&[34, 36], None, &bindings, &drawn), None);
        assert_eq!(phone_original_selection(&[30], Some(actions), &bindings, &drawn), None);
        assert_eq!(phone_literal(b"INPUT_34", None, &bindings, &drawn), None);
        assert_eq!(phone_literal(b"INPUT_35", Some(actions), &bindings, &drawn), None);
    }

    #[test]
    fn vehicle_audio_vertical_prompt_uses_one_icon_and_respects_rebinding() {
        let actions = [1, 2, 3, 4, 5, 6];
        let mut bindings = HashMap::from([(2, vec![0x26]), (3, vec![0x28])]);
        let drawn = HashSet::from([UP_DOWN_ICON, 0x26, 0x28, u32::from(b'W'), u32::from(b'S')]);
        let combined = Some(vec![FIRST_ICON + UP_DOWN_ICON]);
        assert_eq!(vehicle_audio_token(b"INPUT_27", Some(actions), &bindings, &drawn, &mut |_| None), combined);
        assert_eq!(vehicle_audio_token(b"INPUTHC_0x00000001", Some(actions), &bindings, &drawn, &mut |_| None), combined);
        assert_eq!(vehicle_audio_token(b"ACTION_SCROLL", Some(actions), &bindings, &drawn, &mut |_| Some(vec![2, 3])), combined);
        assert_eq!(vehicle_audio_token(b"ACTION_OTHER", Some(actions), &bindings, &drawn, &mut |_| Some(vec![2, 7])), None);
        assert_eq!(vehicle_audio_token(b"INPUT_27", None, &bindings, &drawn, &mut |_| None), None);
        assert_eq!(vehicle_audio_original_selection(&[21, 22, 30], Some(actions), &bindings, &drawn), Some(vec![FIRST_ICON + UP_DOWN_ICON, 30]));
        assert_eq!(vehicle_audio_original_selection(&[27], None, &bindings, &drawn), None);
        assert_eq!(vehicle_audio_original_selection(&[30], Some(actions), &bindings, &drawn), None);
        bindings.insert(2, vec![u32::from(b'W')]);
        bindings.insert(3, vec![u32::from(b'S')]);
        assert_eq!(vehicle_audio_token(b"INPUT_27", Some(actions), &bindings, &drawn, &mut |_| None), Some(vec![FIRST_ICON + u32::from(b'W'), FIRST_ICON + u32::from(b'S')]));
    }

    fn square(_: char) -> Option<Glyph> {
        Some(Glyph {
            contours: vec![Contour { start: [0.0, 0.0], edges: [[0.0, 0.5], [0.5, 0.5], [0.5, 0.0], [0.0, 0.0]].map(Edge::Line).to_vec() }],
            advance_ems: 0.6,
        })
    }

    #[test]
    fn keyboard_symbols_are_added_without_changing_original_controller_shapes() {
        let original = icon_movie(&known_icons());
        let (redrawn, supported) = draw(&original, &square).unwrap();
        let old = gfx::Movie::parse(&original).unwrap();
        let new = gfx::Movie::parse(&redrawn).unwrap();
        for (id, name) in old.classes().unwrap() { assert!(new.classes().unwrap().contains(&(id, name))); }
        for id in old.shape_counts().keys() { assert_eq!(old.shape_look(*id), new.shape_look(*id)); }
        assert!(new.classes().unwrap().iter().any(|(_, n)| icon_number(n) == Some(FIRST_ICON + u32::from(b'F'))));
        assert!(supported.contains(&0x1001));
        assert!(supported.contains(&0x1008));
    }

    #[test]
    fn action_symbols_survive_combining_controller_and_keyboard_looks() {
        let original = icon_movie(&known_icons());
        let (keys, _) = draw(&original, &square).unwrap();
        let (combined, _) = super::super::with_alternates(&keys, &[(None, &original), (Some(super::super::Style::KeyCaps), &keys)], false).unwrap();
        let movie = gfx::Movie::parse(&combined).unwrap();
        for parameter in [u32::from(b'F'), 0x1000, MOVE_CLUSTER, LOOK_CLUSTER, UP_DOWN_ICON] {
            assert!(movie.classes().unwrap().iter().any(|(_, name)| icon_number(name) == Some(FIRST_ICON + parameter)));
        }
        for name in [super::super::TRIGGER_LOOK_PROBE, super::super::VEHICLE_REV_KEY_PROBE, b"platform_xbsx.input_icons.Main_Button_5120", b"Main_Button_10000", b"Main_Button_10001", b"Main_Button_10002"] {
            assert!(combined.windows(name.len()).any(|window| window == name));
        }
    }

    #[test]
    fn added_symbol_names_match_the_native_platform_icon_selector() {
        let mut original = super::super::fixtures::parts(&known_icons());
        for (_, name) in &mut original.classes {
            let number = icon_number(name.as_bytes()).unwrap();
            *name = format!("platform_xbsx.input_icons.Main_Button_{number}");
        }
        let (redrawn, _) = draw(&original.movie(), &square).unwrap();
        let parsed = gfx::Movie::parse(&redrawn).unwrap();
        for number in [FIRST_ICON + u32::from(b'F'), FIRST_ICON + 0x1000, FIRST_ICON + 0x1001, UNBOUND_ICON] {
            let name = format!("platform_xbsx.input_icons.Main_Button_{number}");
            assert!(parsed.classes().unwrap().iter().any(|(_, n)| *n == name.as_bytes()));
        }
    }

    #[test]
    fn same_controller_button_can_show_different_action_keys() {
        let bindings = HashMap::from([(1, vec![u32::from(b'F')]), (2, vec![u32::from(b'E')]), (3, vec![])]);
        let drawn = HashSet::from([u32::from(b'F'), u32::from(b'E')]);
        assert_eq!(select(b"INPUTHC_0x00000001", &bindings, &drawn, |_| None), Some(vec![FIRST_ICON + u32::from(b'F')]));
        assert_eq!(select(b"INPUTHC_0x00000002", &bindings, &drawn, |_| None), Some(vec![FIRST_ICON + u32::from(b'E')]));
        assert_eq!(select(b"INPUTHC_0x00000003", &bindings, &drawn, |_| None), Some(vec![UNBOUND_ICON]));
        assert_eq!(select(b"INPUTHC_0x00000004", &bindings, &drawn, |_| None), None);
        assert_eq!(select(b"INPUT_33", &bindings, &drawn, |_| None), None);
        assert_eq!(select(b"INPUT_33", &bindings, &drawn, |_| Some(vec![1])), None);
        assert_eq!(select(b"INPUT_ENTER", &bindings, &drawn, |_| Some(vec![1])), Some(vec![FIRST_ICON + u32::from(b'F')]));
        assert_eq!(select(b"INPUTHC_0x000000010", &bindings, &drawn, |_| None), None);
    }

    #[test]
    fn the_timed_vehicle_prompt_shows_the_key_bound_to_accelerate() {
        let (w, up) = (u32::from(b'W'), 0x26);
        let drawn = HashSet::from([w, up]);
        let bindings = Bindings {
            sources: RwLock::new(Arc::new(HashMap::from([(1, vec![w]), (2, vec![w])]))),
            active: || true,
        };
        let shown = |first: Vec<u32>, second: Vec<u32>| {
            bindings.replace(vec![(1, first), (2, second)]);
            accelerate_icon([1, 2], &bindings.snapshot(), &drawn)
        };
        assert_eq!(accelerate_icon([1, 2], &bindings.snapshot(), &drawn), Some(FIRST_ICON + w));
        assert_eq!(shown(vec![up], vec![up]), Some(FIRST_ICON + up));
        assert_eq!(shown(vec![up, w], vec![w]), Some(FIRST_ICON + up), "the first key");
        assert_eq!(shown(vec![], vec![up]), Some(FIRST_ICON + up), "only the car's own action has one");
        assert_eq!(shown(vec![], vec![]), Some(UNBOUND_ICON));
        assert_eq!(shown(vec![0xfe], vec![w]), None, "never another key than the one bound");
        assert_eq!(shown(vec![0xfe, up], vec![]), Some(FIRST_ICON + up), "the one with a picture");
    }

    #[test]
    fn rebinding_replaces_the_snapshot_without_holding_a_lock_during_selection() {
        let bindings = Bindings {
            sources: RwLock::new(Arc::new(HashMap::from([(1, vec![u32::from(b'F')])]))),
            active: || true,
        };
        let before = bindings.snapshot();
        bindings.replace(vec![(1, vec![u32::from(b'E')])]);
        let current = bindings.snapshot();
        let drawn = HashSet::from([u32::from(b'F'), u32::from(b'E')]);
        assert_eq!(select(b"INPUTHC_0x00000001", &before, &drawn, |_| None), Some(vec![FIRST_ICON + u32::from(b'F')]));
        assert_eq!(select(b"INPUTHC_0x00000001", &current, &drawn, |_| None), Some(vec![FIRST_ICON + u32::from(b'E')]));
        assert_eq!(select(b"ACTION_EXAMPLE", &current, &drawn, |_| {
            assert!(bindings.sources.try_write().is_ok());
            Some(vec![1])
        }), Some(vec![FIRST_ICON + u32::from(b'E')]));
    }

    #[test]
    fn a_group_shows_only_its_bound_marker_key() {
        let bindings = HashMap::from([(854, vec![u32::from(b'Q')]), (855, vec![])]);
        let drawn = HashSet::from([u32::from(b'Q')]);
        assert_eq!(select(b"ACTION_MARKER", &bindings, &drawn, |_| Some(vec![854, 855])), Some(vec![FIRST_ICON + u32::from(b'Q')]));
    }

    #[test]
    fn groups_and_multiple_bindings_preserve_action_order_and_native_limit() {
        let bindings = HashMap::from([(1, vec![1, 2, 3, 4, 5]), (2, vec![5, 6, 7, 8])]);
        let drawn = (1..=8).collect();
        let icons = select(b"ACTION_EXAMPLE,INPUTHC_0x00000002", &bindings, &drawn, |token| {
            assert_eq!(token, b"ACTION_EXAMPLE"); Some(vec![1])
        }).unwrap();
        assert_eq!(icons, (1..=6).map(|p| FIRST_ICON + p).collect::<Vec<_>>());
    }
}
