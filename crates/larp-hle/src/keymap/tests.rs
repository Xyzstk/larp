//! The default key table and its rules, checked without the title.

use std::collections::HashSet;

use super::conflicts::{
    MEASURED_TSV, PAIRS_TSV, apparent, conflicts_of, from_of, measured_pairs, measured_sets, mirror_pairs_as_its_twin,
    on_together, same_pad_button,
};
use super::file::{apply_user, parse_user, render_user};
use super::plan::{SEQ_DIRECT, key_flags, plan_of};
use super::routes::{ALIAS_CODES, is_alias, routable};
use super::*;
use crate::inputnames;
use crate::namehash::joaat;

const KEY_A: u32 = 0x41;
const KEY_C: u32 = 0x43;
const KEY_E: u32 = 0x45;
const KEY_F: u32 = 0x46;
const KEY_H: u32 = 0x48;
const KEY_N: u32 = 0x4e;
const KEY_O: u32 = 0x4f;
const KEY_Q: u32 = 0x51;
const KEY_S: u32 = 0x53;
const KEY_W: u32 = 0x57;
const KEY_BACK: u32 = 0x08;
const KEY_CAPITAL: u32 = 0x14;
const KEY_SPACE: u32 = 0x20;
const KEY_UP: u32 = 0x26;
const MOUSE_LEFT: u32 = 0x1000;
const MOUSE_RIGHT: u32 = 0x1001;
const MOUSE_SIDE_1: u32 = 0x1003;
const MOUSE_SIDE_2: u32 = 0x1004;
const WHEEL_UP: u32 = 0x1008;
const WHEEL_DOWN: u32 = 0x1009;

const IN_VEHICLE: u32 = 0x579f_fac8;
const ON_FOOT: u32 = 0xf5a6_38b9;
const RADAR_MODE: u32 = 0x3053_af51;
/// A minigame whose script reads both triggers as values.
const DRILL: u32 = 0x6603_ad5f;

/// A state no route asks for.
const PLAY: u32 = !crate::input_state::ARMED;

/// Two actions of F with a route by prompt: the first by a marker in the
/// prompt's text, the second for as long as its prompt is shown.
const F_BY_MARKER: u32 = 0x4749_6305;
const F_WHILE_SHOWN: u32 = 0x28ca_46bf;

/// The default table with its routes.
struct Fixture {
    bindings: Vec<Binding>,
    routes: Routes,
}

impl Fixture {
    fn new() -> Self {
        let (bindings, bad) = parse_default(DEFAULT_TSV);
        assert!(bad.is_empty(), "{bad:?}");
        let routes = Routes::of(&bindings);
        Self { bindings, routes }
    }

    fn row(&self, id: &str) -> &Binding {
        self.bindings.iter().find(|b| b.id == id).unwrap_or_else(|| panic!("{id} in the table"))
    }

    fn at(&self, id: &str) -> usize {
        self.bindings.iter().position(|b| b.id == id).unwrap_or_else(|| panic!("{id} in the table"))
    }

    /// The number the row's key is mapped on first.
    fn slot(&self, id: &str, key: u32) -> u32 {
        self.routes.slot_param(self.row(id), key)
    }

    /// Every number the row's key is mapped on.
    fn slots(&self, id: &str, key: u32) -> Vec<u32> {
        self.routes.slot_params(self.row(id), key)
    }

    /// Where a press goes with no prompt on screen and no state known.
    fn press(&self, key: u32, on: &[u32]) -> u32 {
        self.routes.param(key, on, &[], 0)
    }

    fn conflicts(&self) -> Vec<Conflict> {
        conflicts_of(&self.bindings, &Routes::of(&self.bindings))
    }

    fn analog(&self, button: u32, on: &[u32]) -> Vec<u32> {
        analog_actions_of(&analog_triggers(&self.bindings), button, on).collect()
    }
}

fn plan_for(bindings: Vec<Binding>, sequences: &dyn Fn(u32) -> Vec<u32>, reel: bool) -> Plan {
    plan_of(Arc::new(Live::of(bindings)), sequences, &|_, _| Some(2), reel)
}

fn listed(real: &[Conflict]) -> Vec<String> {
    real.iter().map(|c| format!("{} {} x {}", c.key, c.first, c.second)).collect()
}

/// The pair `a` x `b` is among the conflicts, in either order.
fn has_pair(real: &[Conflict], a: &str, b: &str) -> bool {
    real.iter().any(|c| (c.first == a && c.second == b) || (c.first == b && c.second == a))
}

// ---- the table -------------------------------------------------------------

/// The mode was not asked for in the tests: the virtual pad keeps the keys.
#[test]
fn the_pad_keeps_its_keys_with_the_mode_off() {
    assert!(!live());
    assert!(!pad_keys_off());
    assert!(!apply());
}

#[test]
fn w_drives_every_vehicle_with_a_trigger() {
    let t = Fixture::new();
    for (action, context) in [
        ("INPUT_VEH_PUSHBIKE_PEDAL_ALT", 0xca19_59ff),
        ("INPUT_VEH_OAR_DRIVEN_BOAT_ACCELERATE", 0xcec8_acbb),
        ("INPUT_VEH_BOAT_ACCELERATE", 0xcec8_acbb),
    ] {
        let b = t.row(action);
        assert_eq!(b.keys[0], Some(KEY_W), "{action}");
        assert_eq!(b.pad, "PAD_R2", "{action}");
        assert!(b.own_contexts.contains(&context), "{action}");
    }
    // The pedal without a pad source can be bound, but has no key of its own.
    assert_eq!(t.row("INPUT_VEH_PUSHBIKE_PEDAL").keys, [None; 2]);
    assert_eq!(t.row("INPUT_VEH_CAR_ACCELERATE").keys[0], Some(KEY_W));
}

/// Each side button has one action, wherever the title lets it on.
#[test]
fn the_side_buttons_have_one_action_each() {
    let t = Fixture::new();
    for (id, key, button) in
        [("INPUT_WEAPON_SPECIAL", KEY_H, MOUSE_SIDE_1), ("INPUT_SPECIAL_ABILITY", KEY_CAPITAL, MOUSE_SIDE_2)]
    {
        let b = t.row(id);
        assert_eq!(b.keys, [Some(key), Some(button)], "{id}");
        assert!(b.route.is_none() && b.prompt_route.is_none(), "{id}");
        assert_eq!(t.slots(id, key), vec![key], "{id}");
        assert_eq!(t.slots(id, button), vec![button], "{id}");
        assert_eq!(t.press(button, &[ON_FOOT]), button, "{id}");
        let rows: Vec<&str> =
            t.bindings.iter().filter(|b| b.keys.contains(&Some(button))).map(|b| b.id.as_str()).collect();
        assert_eq!(rows, vec![id], "{button:#x}");
    }
}

/// The mapper gives a press to one binding of a button only, so two script
/// actions that are on together never share a mouse button, unless they are
/// the same pad button.
#[test]
fn script_actions_of_one_context_never_share_a_mouse_button() {
    let t = Fixture::new();
    assert_eq!(t.row("INPUT_SCRIPT_LT").keys, [Some(MOUSE_RIGHT), None]);
    assert_eq!(t.row("INPUT_SCRIPT_RT").keys, [Some(MOUSE_LEFT), None]);
    assert_eq!(t.row("INPUT_SCRIPT_RRIGHT").keys, [Some(KEY_ESCAPE), Some(KEY_BACK)]);
    assert_eq!(t.row("INPUT_SCRIPT_RUP").keys, [Some(KEY_E), None]);
    let quit = t.row("INPUT_SCRIPT_RRIGHT");
    for id in ["INPUT_MINIGAME_QUIT", "INPUT_FRONTEND_CANCEL"] {
        let other = t.row(id);
        assert!(other.keys.contains(&Some(KEY_BACK)), "{id} on Backspace");
        assert!(quit.sources.iter().any(|s| other.sources.contains(s)), "{id}: the same pad button");
    }
    let script: Vec<&Binding> = t.bindings.iter().filter(|b| b.action.starts_with("INPUT_SCRIPT_")).collect();
    let mut shared = Vec::new();
    for (i, a) in script.iter().enumerate() {
        for b in &script[i + 1..] {
            let key = a.keys.iter().flatten().find(|&&k| (0x1000..0x1005).contains(&k) && b.keys.contains(&Some(k)));
            let together = a.own_contexts.iter().any(|c| b.own_contexts.contains(c));
            let same_button = a.sources.iter().any(|s| b.sources.contains(s));
            if let Some(&k) = key
                && together
                && !same_button
            {
                shared.push(format!("{} {} x {}", name_of(k), a.id, b.id));
            }
        }
    }
    assert!(shared.is_empty(), "{shared:?}");
}

#[test]
fn the_label_column_is_read() {
    let row = "InVehicle\t0x16C4FD80\t\t\t-\tPAD_R2\tInVehicle\t\t0\t\t\t\tdriver's seat\n";
    let (bindings, bad) = parse_default(row);
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(bindings[0].label, "driver's seat");
    assert!(Fixture::new().row("INPUT_JUMP").label.is_empty());
}

/// A bad line is told and left out; the others stay.
#[test]
fn a_bad_line_of_the_table_is_named() {
    let text = "OnFoot\tINPUT_JUMP\tKEY_NOSUCH\t\t-\t\tOnFoot\t\nshort\tline\nOnFoot\tINPUT_JUMP:SIDEWAYS\t\t\t-\t\tOnFoot\t\nOnFoot\tINPUT_MOVE_UD:UP\t\t\t-\tPAD_RDOWN\tOnFoot\t\n";
    let (bindings, bad) = parse_default(text);
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].keys, [None; 2]);
    assert_eq!(bad.len(), 4, "{bad:?}");
}

// ---- Esc -------------------------------------------------------------------

#[test]
fn esc_goes_back_and_does_not_pause_there() {
    let t = Fixture::new();
    let esc = esc_cancel_actions_of(&t.bindings, &t.routes);
    for back in ["INPUT_GAME_MENU_CANCEL", "INPUT_FRONTEND_CANCEL", "INPUT_SCRIPT_RRIGHT"] {
        assert!(esc.contains(&joaat(back)), "{back}");
    }
    for pause in ["INPUT_FRONTEND_PAUSE", "INPUT_FRONTEND_PAUSE_ALTERNATE"] {
        assert!(!esc.contains(&joaat(pause)), "{pause}");
    }
    // The rules' own tests use a copy of these actions.
    let mut fixture = crate::inputrules::tests::ESC_CANCEL_ACTIONS.to_vec();
    fixture.sort_unstable();
    assert_eq!(esc, fixture);
}

/// An edited table that was not compiled yet changes nothing of what the
/// mapper has: Esc, the routes and the keys shown follow the mapper. The
/// only test that writes `LIVE` and `GENERATION`.
#[test]
fn an_edit_counts_only_once_it_is_in_the_mapper() {
    let _lock = crate::testtitle::test_lock();
    let before = in_mapper();
    let cancel = joaat("INPUT_FRONTEND_CANCEL");
    let mut edited = before.bindings.clone();
    let i = edited
        .iter()
        .position(|b| b.action_hash == cancel && b.keys.contains(&Some(KEY_ESCAPE)))
        .expect("Esc goes back in the menus");
    edited[i].keys = edited[i].keys.map(|k| k.filter(|&k| k != KEY_ESCAPE));
    let id = edited[i].id.clone();
    let plan = plan_for(edited, &|_| vec![SEQ_DIRECT], false);
    let generation_before = generation();
    assert!(esc_cancel_actions().contains(&cancel), "a plan alone writes nothing");

    assert!(note_in_mapper(&plan));
    assert_eq!(generation(), generation_before + 1);
    assert!(!esc_cancel_actions().contains(&cancel));
    let shown = bindings_in_mapper();
    assert!(!shown.iter().find(|b| b.id == id).expect("the row").keys.contains(&Some(KEY_ESCAPE)));
    // The title compiled the same keys again: nothing new.
    assert!(!note_in_mapper(&plan));
    assert_eq!(generation(), generation_before + 1);

    assert!(note_in_mapper(&plan_for(before.bindings.clone(), &|_| vec![SEQ_DIRECT], false)));
    assert!(esc_cancel_actions().contains(&cancel));
}

// ---- pressure --------------------------------------------------------------

/// Both buttons give the same values in a minigame that reads both triggers,
/// and never let go to press again while the script's action follows them.
#[test]
fn both_buttons_press_the_same_way_in_a_minigame() {
    use crate::triggerpressure::{Config, Ramp, Rearm, title_reads};
    let t = Fixture::new();
    let on = [ON_FOOT, DRILL];
    let script = |h: u32| t.bindings.iter().any(|b| b.action_hash == h && b.action.starts_with("INPUT_SCRIPT_"));
    let on_there = |h: u32| {
        t.bindings.iter().any(|b| b.action_hash == h && b.own_contexts.iter().any(|c| on.contains(c)))
    };
    // Held 90 updates, let go 30, held 30 with two notches down at the 10th, let go 60.
    let pattern: Vec<(bool, i32)> = (0..210)
        .map(|n| match n {
            0..90 => (true, 0),
            90..120 => (false, 0),
            130 => (true, -2),
            120..150 => (true, 0),
            _ => (false, 0),
        })
        .collect();
    let config = Config::of([None; 2], [None; 3]);
    let curve = |button: u32| {
        let actions = t.analog(button, &on);
        assert!(!actions.is_empty(), "{button:#x}");
        let (mut ramp, mut rearm) = (Ramp::default(), Rearm::new());
        let mut last = 0.0;
        let mut out = Vec::new();
        for &(held, notches) in &pattern {
            // The title has read the last update's value.
            let states = actions.iter().map(|&h| Some((on_there(h), if script(h) { last } else { 0.0 })));
            let v = ramp.step(held, 1.0 / 60.0, notches, &config);
            assert!(!(held && rearm.observe(v, title_reads(states))), "{button:#x}: let go while it rises");
            last = v;
            out.push(v);
        }
        out
    };
    let (left, right) = (curve(MOUSE_LEFT), curve(MOUSE_RIGHT));
    assert_eq!(left, right);
    assert_eq!(left[89], 1.0, "held: up to the full press");
    assert!(left[119] > 0.6 && left[119] < 0.75, "let go: down slowly, {}", left[119]);
    assert!((left[131] - left[130]).abs() < 1e-6 && left[140] == left[130], "the wheel holds the value");
}

/// Only what the scripts read as a value gets one, and only in a minigame.
#[test]
fn the_buttons_have_pressure_only_for_the_scripts() {
    let t = Fixture::new();
    assert!(crate::inputrules::is_minigame(DRILL));
    for ctx in [DRILL, 0x8f9c_561c, 0x27d8_df74, 0x956d_3cae] {
        assert!(!t.analog(MOUSE_LEFT, &[ON_FOOT, ctx]).is_empty(), "{ctx:08X} left");
        assert!(!t.analog(MOUSE_RIGHT, &[ON_FOOT, ctx]).is_empty(), "{ctx:08X} right");
    }
    assert_eq!(t.analog(MOUSE_LEFT, &[ON_FOOT, DRILL]), vec![joaat("INPUT_SCRIPT_RT")], "the attack stays a key");
    assert!(t.analog(KEY_E, &[ON_FOOT, DRILL]).is_empty(), "a button's key");
    assert!(t.analog(MOUSE_RIGHT, &[ON_FOOT]).is_empty(), "the aim on foot");
    // Minigames that read the title's own aim and attack as pressed or not.
    for ctx in [
        0x4835_32c3, 0x5197_811d, 0x674c_40dd, 0x85cc_2f50, 0x9fd6_c80b, 0x9311_5be1, 0xbf89_d293, 0xab2b_3010,
        0xc90e_fcc4, 0x2d8a_f884, 0x3761_c5e5, 0x7e37_76ab, 0xb452_c1da, 0x58d7_da3c, 0xe2a0_c887, 0xdc45_d1f4,
    ] {
        assert!(t.analog(MOUSE_RIGHT, &[ON_FOOT, ctx]).is_empty(), "{ctx:08X}: the right button");
    }
    for ctx in [
        0xab2b_3010, 0xc90e_fcc4, 0x2d8a_f884, 0x3761_c5e5, 0x7e37_76ab, 0xdc45_d1f4, 0x58d7_da3c, 0xb452_c1da,
        0x52c2_5ae5,
    ] {
        assert!(t.analog(MOUSE_LEFT, &[ON_FOOT, ctx]).is_empty(), "{ctx:08X}: the left button");
    }
}

// ---- routes ----------------------------------------------------------------

/// Q is one number in a vehicle and another elsewhere; an unrouted binding
/// of Q hears both; a key without routes stays itself.
#[test]
fn a_context_chooses_the_route() {
    let t = Fixture::new();
    let route = |id: &str| t.row(id).route.as_ref().map(Route::text);
    assert_eq!(route("INPUT_VEH_OPEN_VEHICLE_MENU").as_deref(), Some("579FFAC8"));
    assert_eq!(route("INPUT_COVER").as_deref(), Some("!579FFAC8"));
    let in_car = t.slot("INPUT_VEH_OPEN_VEHICLE_MENU", KEY_Q);
    let on_foot = t.slot("INPUT_COVER", KEY_Q);
    assert!(is_alias(in_car) && is_alias(on_foot) && in_car != on_foot, "{in_car:#x} {on_foot:#x}");
    assert_eq!(t.press(KEY_Q, &[IN_VEHICLE]), in_car);
    assert_eq!(t.press(KEY_Q, &[ON_FOOT]), on_foot);
    assert_eq!(t.press(KEY_Q, &[]), on_foot, "contexts not known: not in a vehicle");
    assert_eq!(t.press(KEY_F, &[IN_VEHICLE]), KEY_F);
    let brake = t.bindings.iter().find(|b| b.route.is_none() && b.prompt_route.is_none() && b.keys.contains(&Some(KEY_Q)));
    let params = t.routes.slot_params(brake.expect("an unrouted binding of Q"), KEY_Q);
    assert!([KEY_Q, in_car, on_foot].iter().all(|p| params.contains(p)), "{params:x?}");
    assert_eq!(t.routes.alias_key(in_car), Some(KEY_Q));
}

/// A menu over the car owns "switch": Q goes to it there, though its route
/// keeps it out of the car. A route that names its contexts stays as it is.
#[test]
fn a_context_on_top_wins_over_a_base_route() {
    const MENU_IN_CAR: u32 = 0x4c3e_62d7;
    const AIMING: u32 = 0x9914_3149;
    let t = Fixture::new();
    let switch = t.slot("INPUT_SWITCH_CHARACTER", KEY_Q);
    let radio = t.slot("INPUT_VEH_OPEN_VEHICLE_MENU", KEY_Q);
    assert!(is_alias(switch) && is_alias(radio) && switch != radio);
    assert_eq!(t.press(KEY_Q, &[IN_VEHICLE]), radio);
    assert_eq!(t.press(KEY_Q, &[IN_VEHICLE, MENU_IN_CAR]), switch);
    assert_eq!(t.press(KEY_Q, &[MENU_IN_CAR, IN_VEHICLE]), switch, "whatever the order");
    assert_eq!(t.press(KEY_Q, &[ON_FOOT, MENU_IN_CAR]), switch);
    assert_eq!(t.press(KEY_Q, &[ON_FOOT]), switch);
    assert_eq!(t.press(MOUSE_LEFT, &[ON_FOOT, AIMING]), MOUSE_LEFT);
}

/// In every set of contexts measured on together, a route that only keeps an
/// action off a base context does not hide it from a context on top.
#[test]
fn a_route_never_hides_an_action_of_a_context_on_top() {
    let t = Fixture::new();
    let mut checked = 0;
    let mut hidden = Vec::new();
    for set in measured_sets() {
        let tops: Vec<u32> = set.iter().copied().filter(|&c| !crate::inputrules::is_main(c)).collect();
        for b in &t.bindings {
            let Some(r) = b.route.as_ref().filter(|r| r.is_context()) else { continue };
            let base_only = r.not && r.contexts.iter().all(|&c| crate::inputrules::is_main(c));
            if !base_only || !b.own_contexts.iter().any(|c| tops.contains(c)) {
                continue;
            }
            for &k in b.keys.iter().flatten().filter(|&&k| r.applies_to(k)) {
                let Some((alias, _)) = t.routes.aliases_of(k).find(|(_, other)| *other == r) else { continue };
                checked += 1;
                let got = t.press(k, set);
                if got != alias {
                    hidden.push(format!("{} {} in {set:08X?}: {}", name_of(k), b.id, t.routes.name(got)));
                }
            }
        }
    }
    assert!(checked > 0);
    assert!(hidden.is_empty(), "{hidden:?}");
}

/// F goes to the action whose prompt is on screen; with none, or two that
/// last as long, F stays F.
#[test]
fn a_prompt_on_screen_chooses_the_route() {
    let t = Fixture::new();
    let marked = t.slot("0x47496305", KEY_F);
    let shown = t.slot("0x28CA46BF", KEY_F);
    assert!(is_alias(marked) && is_alias(shown) && marked != shown);
    assert_eq!(t.slot("0x47496305", KEY_E), KEY_E, "its other key has no route");
    let press = |prompts: &[u32]| t.routes.param(KEY_F, &[ON_FOOT], prompts, 0);
    assert_eq!(press(&[F_BY_MARKER]), marked);
    assert_eq!(press(&[F_WHILE_SHOWN]), shown);
    assert_eq!(press(&[]), KEY_F);
    assert_eq!(press(&[F_BY_MARKER, F_WHILE_SHOWN]), shown, "the one that lasts wins");
    assert_eq!(press(&[F_WHILE_SHOWN, joaat("INPUT_SHOP_SPECIAL")]), KEY_F, "two that last: neither");
    assert_eq!(press(&[0x1234_5678]), KEY_F, "a prompt of another action");
    assert_eq!(t.slots("INPUT_ENTER", KEY_F), vec![KEY_F], "entering a vehicle is not on their numbers");
}

/// A shared rule: with the prompt the key does only that action, without it
/// the key is where it was.
#[test]
fn a_shared_prompt_route_keeps_the_key() {
    let t = Fixture::new();
    let aim = t.row("INPUT_AIM");
    assert!(aim.prompt_shared);
    assert_eq!(aim.prompt_route.as_ref().map(|(k, _)| *k), Some(MOUSE_RIGHT));
    let params = t.slots("INPUT_AIM", MOUSE_RIGHT);
    assert!(params.contains(&MOUSE_RIGHT) && params.iter().any(|&p| is_alias(p)), "{params:x?}");

    let info = t.row("INPUT_INTERACT_LOCKON_TARGET_INFO");
    assert!(info.prompt_shared);
    let on_foot = t.press(KEY_Q, &[ON_FOOT]);
    assert_ne!(on_foot, KEY_Q);
    let params = t.slots(&info.id, KEY_Q);
    assert!(params.contains(&on_foot), "{params:x?}");
    let with_prompt = t.routes.param(KEY_Q, &[ON_FOOT], &[info.action_hash], 0);
    assert!(params.contains(&with_prompt) && with_prompt != on_foot);

    assert!(t.row("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X:LEFT").prompt_shared);
    assert!(t.slots("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X:LEFT", KEY_A).contains(&KEY_A));
}

/// While the reel's prompt is up S moves both halves of the reel's stick and
/// neither walks nor moves the rod; without it S is everybody's.
#[test]
fn both_halves_of_the_reels_stick_follow_its_prompt() {
    const FISHING: u32 = 0xe12b_dd1b;
    let t = Fixture::new();
    let (reel, half) = ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y:DOWN", "INPUT_MINIGAME_FISHING_RIGHT_AXIS_DOWN_ONLY");
    let (walk, rod) = ("INPUT_MOVE_UD:DOWN", "INPUT_MINIGAME_FISHING_LEFT_AXIS_Y:DOWN");
    let on = [ON_FOOT, FISHING];
    let hears = |id: &str, p: u32| t.slots(id, KEY_S).contains(&p);
    let plain = t.press(KEY_S, &on);
    assert!([reel, half, walk, rod].iter().all(|id| hears(id, plain)));
    let p = t.routes.param(KEY_S, &on, &[t.row(reel).action_hash], 0);
    assert!(is_alias(p), "{p:#x}");
    assert!(hears(reel, p) && hears(half, p));
    assert!(!hears(walk, p) && !hears(rod, p));
}

/// A rule with a window of its own; without its prompt the key is another
/// action's, which is never on its number.
#[test]
fn a_prompt_rule_can_have_a_window() {
    let t = Fixture::new();
    let detach = t.row("INPUT_VEH_DETACH");
    assert_eq!(detach.prompt_route.as_ref().map(|(k, m)| (*k, m.as_str())), Some((KEY_O, "@750")));
    let alias = t.slot("INPUT_VEH_DETACH", KEY_O);
    assert!(is_alias(alias));
    assert_eq!(t.routes.param(KEY_O, &[IN_VEHICLE], &[detach.action_hash], 0), alias);
    assert_eq!(t.press(KEY_O, &[IN_VEHICLE]), KEY_O);
    assert_eq!(t.slots("0x5D1BFA76", KEY_O), vec![KEY_O]);
}

#[test]
fn a_state_route_parses_and_holds() {
    use crate::input_state::ARMED;
    let r = Route::parse("MOUSE_RIGHT:!state:armed;579FFAC8").expect("a state route");
    assert_eq!(r.state, Some(StateRoute { name: "armed", bit: ARMED, not: true, key: Some(MOUSE_RIGHT) }));
    assert_eq!((r.not, r.contexts.as_slice(), r.prompt), (false, &[IN_VEHICLE][..], None));
    assert_eq!(Route::parse(&r.text()).as_ref(), Some(&r), "{}", r.text());
    assert!(r.applies_to(MOUSE_RIGHT) && !r.applies_to(KEY_UP));
    assert!(r.holds_state(&[IN_VEHICLE], PLAY));
    assert!(!r.holds_state(&[IN_VEHICLE], PLAY | ARMED));
    assert!(!r.holds_state(&[ON_FOOT], PLAY), "its context off");
    assert!(!r.holds_state(&[], 0), "contexts not known: not in a vehicle");
    let plain = Route::parse("state:armed").expect("no key, no contexts");
    assert_eq!(plain.state.map(|s| (s.key, s.not)), Some((None, false)));
    assert!(plain.contexts.is_empty() && plain.applies_to(KEY_UP) && plain.applies_to(MOUSE_RIGHT));
    assert!(plain.holds_state(&[], ARMED) && !plain.holds_state(&[IN_VEHICLE], PLAY));
    assert_eq!(plain.text(), "state:armed");
    let off_car = Route::parse("state:armed;!579FFAC8").expect("negated contexts");
    assert!(off_car.holds_state(&[ON_FOOT], ARMED) && !off_car.holds_state(&[IN_VEHICLE], ARMED));
    for bad in [
        "state:", "state:swimming", "!state:xyz", "KEY_XYZZY:state:armed", "MOUSE_RIGHT!state:armed", "state:armed;",
        "state:armed;zz",
    ] {
        assert_eq!(Route::parse(bad), None, "{bad}");
    }
    let ctx = Route::parse("579FFAC8").expect("a context route");
    assert!(ctx.state.is_none() && !ctx.holds_state(&[IN_VEHICLE], ARMED) && ctx.applies_to(KEY_UP));
}

/// In a vehicle the right button aims with a weapon in hand, even with a
/// person's prompt up, and interacts without one; out of it the button is
/// itself. The up arrow interacts either way.
#[test]
fn the_right_button_follows_the_weapon_in_hand() {
    use crate::input_state::ARMED;
    let t = Fixture::new();
    let lockon = joaat("INPUT_INTERACT_LOCKON_VEH");
    let interact = t.slot("INPUT_INTERACT_LOCKON_VEH", MOUSE_RIGHT);
    let aim = t.slot("INPUT_VEH_AIM", MOUSE_RIGHT);
    assert!(is_alias(interact) && is_alias(aim) && aim != interact);
    assert_eq!(t.slots("INPUT_INTERACT_LOCKON_VEH", MOUSE_RIGHT), vec![interact]);
    assert_eq!(t.slots("INPUT_INTERACT_LOCKON_VEH", KEY_UP), vec![KEY_UP]);
    for id in ["INPUT_VEH_AIM", "INPUT_VEH_CAR_AIM", "INPUT_VEH_PASSENGER_AIM", "INPUT_VEH_BOAT_AIM"] {
        assert_eq!(t.slots(id, MOUSE_RIGHT), vec![aim], "{id}");
    }
    // An unrouted binding of the button stays off the state's numbers.
    let on_foot = t.slots("INPUT_AIM", MOUSE_RIGHT);
    assert!(on_foot.len() == 2 && !on_foot.contains(&aim) && !on_foot.contains(&interact), "{on_foot:x?}");
    let press = |on: &[u32], prompts: &[u32], bits| t.routes.param(MOUSE_RIGHT, on, prompts, bits);
    let car = [IN_VEHICLE];
    assert_eq!(press(&car, &[], PLAY | ARMED), aim);
    assert_eq!(press(&car, &[lockon], PLAY | ARMED), aim);
    assert_eq!(press(&car, &[], PLAY), interact);
    assert_eq!(press(&car, &[], 0), interact, "state not read: no weapon");
    assert_eq!(press(&[ON_FOOT], &[], PLAY | ARMED), MOUSE_RIGHT);
    assert_eq!(t.routes.param(KEY_UP, &car, &[], PLAY | ARMED), KEY_UP);
}

/// In the weapon wheel a notch pages the items, elsewhere it goes through
/// the radar's places; the wheel's unrouted actions hear both.
#[test]
fn a_notch_follows_the_weapon_wheel() {
    const WEAPON_WHEEL: u32 = 0x632d_f0af;
    let t = Fixture::new();
    let places = t.press(WHEEL_UP, &[ON_FOOT]);
    assert!(is_alias(places) && t.routes.alias_key(places) == Some(WHEEL_UP));
    assert_eq!(t.press(WHEEL_UP, &[ON_FOOT, WEAPON_WHEEL]), WHEEL_UP);
    assert_eq!(t.slots("INPUT_POI_CYCLE_PREV", WHEEL_UP), vec![places]);
    assert!(t.slots("INPUT_HUD_QUICK_SELECT_PREV_ITEM", WHEEL_UP).contains(&WHEEL_UP));
    for (id, notch) in [("INPUT_TOGGLE_WEAPON_SCOPE", WHEEL_UP), ("INPUT_ACCURATE_AIM", WHEEL_DOWN)] {
        let params = t.slots(id, notch);
        assert!(params.contains(&notch) && params.contains(&t.press(notch, &[ON_FOOT])), "{id}: {params:x?}");
    }
}

/// The left button sets the destination in the radar mode and only there:
/// no attack then, no destination on a shot.
#[test]
fn the_left_button_sets_the_destination_only_in_the_radar_mode() {
    let t = Fixture::new();
    assert_eq!(t.row("INPUT_PING_SP").keys, [Some(KEY_N), Some(MOUSE_LEFT)]);
    let ping = t.press(MOUSE_LEFT, &[ON_FOOT, RADAR_MODE]);
    assert!(is_alias(ping) && t.routes.alias_key(ping) == Some(MOUSE_LEFT));
    assert_eq!(t.press(MOUSE_LEFT, &[IN_VEHICLE, RADAR_MODE]), ping);
    assert_eq!(t.press(MOUSE_LEFT, &[ON_FOOT]), MOUSE_LEFT);
    assert_eq!(t.press(MOUSE_LEFT, &[IN_VEHICLE]), MOUSE_LEFT);
    assert_eq!(t.slots("INPUT_PING_SP", MOUSE_LEFT), vec![ping]);
    // The attack has the button with a weapon in hand, not in the radar mode.
    let attack = t.slot("INPUT_ATTACK", MOUSE_LEFT);
    assert!(is_alias(attack) && attack != ping);
    assert_eq!(t.slots("INPUT_ATTACK", MOUSE_LEFT), vec![attack]);
    assert_eq!(t.routes.param(MOUSE_LEFT, &[ON_FOOT], &[], crate::input_state::ARMED), attack);
    assert!(is_alias(t.press(KEY_N, &[ON_FOOT, RADAR_MODE])));
    assert_eq!(t.press(KEY_N, &[ON_FOOT]), KEY_N);
}

/// C focuses on foot and in the car, with "look behind" of the same pad
/// button on the same number; in the radar mode it is the radar's.
#[test]
fn c_focuses_everywhere_but_in_the_radar_mode() {
    let t = Fixture::new();
    let focus = t.slot("INPUT_FOCUS_CAM_HOLD", KEY_C);
    let radar = t.slot("INPUT_REGULAR_RADAR", KEY_C);
    assert!(is_alias(focus) && is_alias(radar) && focus != radar);
    assert_eq!(t.press(KEY_C, &[IN_VEHICLE]), focus);
    assert_eq!(t.press(KEY_C, &[ON_FOOT]), focus);
    assert_eq!(t.press(KEY_C, &[IN_VEHICLE, RADAR_MODE]), radar);
    let behind = t.slots("INPUT_LOOK_BEHIND", KEY_C);
    assert!(behind.contains(&focus) && behind.contains(&radar), "{behind:x?}");
}

/// A route on a context the rules do not know would never hold.
#[test]
fn routes_name_known_contexts() {
    let t = Fixture::new();
    assert!(t.bindings.iter().any(|b| b.route.is_some()), "no route read");
    let unknown: Vec<String> = t
        .bindings
        .iter()
        .flat_map(|b| b.route.iter().flat_map(|r| &r.contexts).chain(&b.own_contexts).map(move |h| (b, *h)))
        .filter(|&(_, h)| crate::inputrules::context(h).is_none())
        .map(|(b, h)| format!("{} {h:08X}", b.id))
        .collect();
    assert!(unknown.is_empty(), "{unknown:?}");
}

/// No alias is a key a keyboard sends, a key the title names, one the key
/// page offers or one of the default table.
#[test]
fn aliases_are_no_real_key() {
    // Codes Windows' table leaves unassigned, undefined or reserved, or
    // keeps for makers and terminals no PC layout has.
    let unused = |p: u32| {
        matches!(p, 0x0e..=0x0f | 0x3a..=0x40 | 0x5e | 0x97..=0x9f | 0xb8..=0xb9 | 0xe0 | 0xe3..=0xe4
            | 0xe9..=0xef | 0xf6..=0xfc)
    };
    for (i, &p) in ALIAS_CODES.iter().enumerate() {
        assert!(p != KEY_ESCAPE && p != KEY_ESC_GAME, "{p:#x}");
        assert!(!ALIAS_CODES[..i].contains(&p), "{p:#x} twice");
        assert!(unused(p), "{p:#x}: a keyboard may send it");
        assert!(inputnames::first_name(p).is_none(), "{p:#x} has a name in the title's key table");
    }
    assert!(bindable_keys().iter().all(|(p, _)| !is_alias(*p)));
    assert!(Fixture::new().bindings.iter().all(|b| b.keys.iter().flatten().all(|k| !is_alias(*k))));
}

#[test]
fn every_route_of_the_table_has_a_number() {
    let t = Fixture::new();
    assert_eq!(t.routes.left_out(), 0);
    let mut routed = 0;
    for b in &t.bindings {
        for &k in b.keys.iter().flatten() {
            let wants = b.prompt_route.as_ref().is_some_and(|(pk, _)| *pk == k)
                || b.route.as_ref().is_some_and(|r| r.applies_to(k));
            if !wants || !routable(k) {
                continue;
            }
            routed += 1;
            let alias = t.routes.routed_param(b, k).unwrap_or_else(|| panic!("{} {}: no number", b.id, name_of(k)));
            assert!(is_alias(alias) && t.routes.alias_key(alias) == Some(k), "{} {alias:#x}", b.id);
        }
    }
    assert!(routed > 0, "no route read");
}

/// Keys the player moves around use up no numbers: each table counts anew.
#[test]
fn edits_do_not_use_up_the_numbers() {
    let mut t = Fixture::new();
    let i = t.at("INPUT_COVER");
    for key in (0x41..=0x5a).chain(0x30..=0x39) {
        t.bindings[i].keys = [Some(key), None];
        assert_eq!(Routes::of(&t.bindings).left_out(), 0, "{}", name_of(key));
    }
}

/// More routes than numbers: the rest go as their keys and are counted.
#[test]
fn a_route_without_a_number_goes_as_its_key() {
    let mut row = Fixture::new().row("INPUT_COVER").clone();
    let rows: Vec<Binding> = (0..60)
        .map(|n| {
            row.route = Some(Route { key: None, not: false, contexts: vec![n], prompt: None, state: None });
            row.clone()
        })
        .collect();
    let routes = Routes::of(&rows);
    assert_eq!(routes.left_out(), 60 - ALIAS_CODES.len());
    assert_eq!(routes.slot_param(&rows[59], KEY_Q), KEY_Q);
    assert_eq!(routes.param(KEY_Q, &[59], &[], 0), KEY_Q);
}

// ---- the plan --------------------------------------------------------------

/// A key gets the sequence of the title's own pad mapping, also a chord's.
#[test]
fn a_key_gets_the_titles_own_sequence() {
    const CHORD: u32 = 0xfbe1_582a;
    let t = Fixture::new();
    let special = t.row("INPUT_SPECIAL_ABILITY").action_hash;
    let plan = plan_for(t.bindings.clone(), &|a| vec![if a == special { CHORD } else { SEQ_DIRECT }], false);
    let seqs: Vec<u32> = plan.mappings.iter().filter(|m| m.0 == special).map(|m| m.1).collect();
    assert!(!seqs.is_empty() && seqs.iter().all(|&s| s == CHORD), "{seqs:x?}");
}

/// A row that repeats a pad button's named action goes in only while the
/// title has that pad mapping.
#[test]
fn a_mirror_row_needs_the_pad_mapping() {
    let t = Fixture::new();
    let named: HashSet<u32> = t.bindings.iter().filter(|b| b.origin != "mirror").map(|b| b.action_hash).collect();
    let mirrors: HashSet<u32> = t
        .bindings
        .iter()
        .filter(|b| b.origin == "mirror" && b.keys != [None; 2] && !named.contains(&b.action_hash))
        .map(|b| b.action_hash)
        .collect();
    assert!(!mirrors.is_empty());
    let mapped = |p: &Plan| p.mappings.iter().filter(|m| mirrors.contains(&m.0)).count();
    assert_eq!(mapped(&plan_for(t.bindings.clone(), &|_| Vec::new(), false)), 0);
    assert!(mapped(&plan_for(t.bindings.clone(), &|_| vec![SEQ_DIRECT], false)) > 0);
}

/// Two slots of one name would share a source in the title.
#[test]
fn every_slot_of_the_plan_has_a_name_of_its_own() {
    let plan = plan_for(Fixture::new().bindings, &|_| vec![SEQ_DIRECT], true);
    let names: HashSet<u32> = plan.slots.iter().flat_map(|s| [s.named, s.source]).collect();
    assert_eq!(names.len(), plan.slots.len() * 2);
}

/// The key gives what the stick gives at its end, as the pad's flags say.
#[test]
fn a_key_moves_as_the_stick_does() {
    // (pad flags, way, the key's flags)
    for (pad, dir, want) in [
        (2, Dir::Right, 0),
        (2, Dir::Left, 3),
        (3, Dir::Right, 3),
        (3, Dir::Left, 0),
        (0, Dir::Down, 0),
        (0, Dir::Up, 1),
        (1, Dir::Up, 0),
        (1, Dir::Down, 1),
    ] {
        assert_eq!(key_flags(pad, dir), want, "{pad} {dir:?}");
    }
}

/// While the mouse drives the reel, only the table's own keys of its stick
/// are on the four numbers; a key the player added stays itself.
#[test]
fn the_reel_takes_only_the_tables_keys() {
    let t = Fixture::new();
    let aliases = [0xef, 0xe3, 0xe4, 0xf6];
    for (id, i) in [
        ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X:LEFT", 0),
        ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X:RIGHT", 1),
        ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y:DOWN", 2),
        ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_DOWN_ONLY", 2),
        ("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y:UP", 3),
    ] {
        let (row, k) = (t.row(id), crate::fishing_mouse::KEYS[i]);
        assert_eq!(t.routes.reel_slot_params(row, k, Some(aliases)), [u32::from(aliases[i])], "{id}");
        assert!(t.routes.reel_slot_params(row, k, None).contains(&k), "{id} without the mouse");
        assert!(t.routes.reel_slot_params(row, 0x4c, Some(aliases)).contains(&0x4c), "{id} on a key of the player's");
    }
    for row in t.bindings.iter().filter(|r| crate::fishing_mouse::pad_for(r.action_hash).is_none()) {
        for &k in row.keys.iter().flatten() {
            assert_eq!(t.routes.reel_slot_params(row, k, Some(aliases)), t.routes.slot_params(row, k), "{}", row.id);
        }
    }
}

#[test]
fn the_reels_numbers_must_be_its_own() {
    let mut plan = plan_for(Fixture::new().bindings, &|_| vec![SEQ_DIRECT], true);
    assert!(reel_aliases_exclusive(&plan));
    let aliases = plan.reel_aliases.expect("the default table has the reel's routes");
    let source = plan.slots.iter().find(|s| s.param == u32::from(aliases[0])).expect("a slot on it").source;
    plan.mappings.push((joaat("INPUT_LOOK_LR"), SEQ_DIRECT, source, 0));
    assert!(!reel_aliases_exclusive(&plan), "another action on it");
    plan.mappings.pop();
    plan.mappings.retain(|(action, ..)| *action != crate::fishing_mouse::DOWN);
    assert!(!reel_aliases_exclusive(&plan), "one of its actions missing");
}

// ---- conflicts -------------------------------------------------------------

#[test]
fn the_default_table_has_no_conflict() {
    let real = Fixture::new().conflicts();
    assert!(real.is_empty(), "{:?}", listed(&real));
}

/// One press was measured to do both, so the pair on one key is a conflict.
#[test]
fn enter_and_melee_on_one_key_is_a_conflict() {
    let mut t = Fixture::new();
    let key = t.row("INPUT_ENTER").keys[0].expect("a key to enter");
    assert!(on_together(t.row("INPUT_ENTER"), t.row("INPUT_MELEE_ATTACK")));
    let i = t.at("INPUT_MELEE_ATTACK");
    // As if the table had it so, with the key's origin.
    t.bindings[i].keys = [Some(key), None];
    t.bindings[i].defaults = t.bindings[i].keys;
    t.bindings[i].key_from = [b'r', b'0'];
    let real = t.conflicts();
    assert!(has_pair(&real, "INPUT_ENTER", "INPUT_MELEE_ATTACK"), "{:?}", listed(&real));
}

/// A key the player put on a binding comes from no layout, whatever the
/// binding's old key came from.
#[test]
fn a_new_key_does_not_keep_the_old_ones_origin() {
    let mut t = Fixture::new();
    let (duck, jump) = (t.at("INPUT_DUCK"), t.at("INPUT_JUMP"));
    assert_eq!(t.bindings[jump].keys[0], Some(KEY_SPACE));
    assert!(matches!(t.bindings[duck].key_from[0], b'r' | b'b'));
    t.bindings[duck].keys[0] = Some(KEY_SPACE);
    assert_eq!(from_of(&t.bindings[duck], KEY_SPACE), b'0');
    let real = t.conflicts();
    assert!(has_pair(&real, "INPUT_DUCK", "INPUT_JUMP"), "{:?}", listed(&real));
    // The table's key in the other slot keeps its origin.
    t.bindings[jump].keys = [None, Some(KEY_SPACE)];
    assert_eq!(from_of(&t.bindings[jump], KEY_SPACE), t.bindings[jump].key_from[0]);
}

/// A row that repeats a pad button pairs as the named action of that button
/// does, and only while that one is on the key.
#[test]
fn a_mirror_row_pairs_as_its_twin() {
    let t = Fixture::new();
    let (mirror, action) = (t.row("0x17DA4117"), t.row("INPUT_CONTEXT_ACTION"));
    assert_eq!(mirror.keys, [Some(MOUSE_LEFT), None]);
    assert_eq!(mirror.origin, "mirror");
    assert!(apparent(mirror, action, MOUSE_LEFT).is_none(), "alone it is a conflict");
    let on_key: Vec<&Binding> = t.bindings.iter().filter(|b| b.keys.contains(&Some(MOUSE_LEFT))).collect();
    assert!(mirror_pairs_as_its_twin(&on_key, mirror, action, MOUSE_LEFT));
    let without: Vec<&Binding> =
        on_key.iter().copied().filter(|b| b.id == mirror.id || same_pad_button(mirror, b).is_none()).collect();
    assert!(!mirror_pairs_as_its_twin(&without, mirror, action, MOUSE_LEFT));
}

/// Asking about edits changes neither the table nor what the mapper has.
#[test]
fn asking_for_conflicts_changes_nothing() {
    let before = bindings();
    let real = conflicts_with(&[("INPUT_DUCK", [Some(KEY_SPACE), None])]);
    assert!(has_pair(&real, "INPUT_DUCK", "INPUT_JUMP"), "{:?}", listed(&real));
    let keys = |all: &[Binding]| all.iter().map(|b| b.keys).collect::<Vec<_>>();
    assert_eq!(keys(&before), keys(&bindings()));
}

// ---- the player's file -----------------------------------------------------

fn by_id(bindings: &[Binding]) -> HashMap<String, usize> {
    bindings.iter().enumerate().map(|(i, b)| (b.id.clone(), i)).collect()
}

#[test]
fn the_players_file_brings_back_the_same_keys() {
    let mut t = Fixture::new();
    let duck = t.at("INPUT_DUCK");
    t.bindings[duck].keys = [Some(KEY_SPACE), None];
    let xml = render_user(&t.bindings, &[]);
    let mut read = Fixture::new();
    let ids = by_id(&read.bindings);
    let (used, kept) = apply_user(&mut read.bindings, &ids, parse_user(&xml).expect("our own file"));
    assert_eq!((used, kept.len()), (1, 0));
    assert_eq!(read.bindings[duck].keys, [Some(KEY_SPACE), None]);
    assert!(has_pair(&read.conflicts(), "INPUT_DUCK", "INPUT_JUMP"));
}

/// A key or an action this version does not know changes nothing and is
/// written back as it was.
#[test]
fn what_the_file_says_and_we_do_not_know_stays_in_it() {
    let xml = "<CustomMappings><Actions>\
        <Item key=\"INPUT_DUCK\"><Item><Item>KEY_NOSUCH</Item></Item><Item /></Item>\
        <Item key=\"INPUT_OF_ANOTHER_VERSION\"><Item><Item>KEY_Q</Item></Item><Item /></Item>\
        </Actions></CustomMappings>";
    let mut t = Fixture::new();
    let ids = by_id(&t.bindings);
    let (used, kept) = apply_user(&mut t.bindings, &ids, parse_user(xml).expect("well formed"));
    assert_eq!((used, kept.len()), (0, 2));
    let duck = t.at("INPUT_DUCK");
    assert_eq!(t.bindings[duck].keys, t.bindings[duck].defaults);
    let again = parse_user(&render_user(&t.bindings, &kept)).expect("our own file");
    assert_eq!(again, kept);
    // A key the player gives it now replaces the one not known.
    t.bindings[duck].keys = [Some(KEY_SPACE), None];
    let last = parse_user(&render_user(&t.bindings, &kept)).expect("our own file");
    assert_eq!(last.iter().filter(|(id, _)| id == "INPUT_DUCK").count(), 1);
    assert_eq!(last.len(), 2);
}

#[test]
fn a_file_in_another_form_is_refused() {
    for bad in [
        "",
        "<CustomMappings></CustomMappings>",
        "<Actions><Item key=\"INPUT_DUCK\"><Item><Item>KEY_Q</Item></Item></Item></Actions>",
        "<Actions><Item key=\"INPUT_DUCK\"><Item><Item>KEY_Q",
        "<Actions><Other /></Actions>",
    ] {
        assert!(parse_user(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_user("<CustomMappings><Actions /></CustomMappings>").map(|v| v.len()), Ok(0));
}

/// A file as an editor may leave it: its keys do not count, and no save goes
/// over it.
#[test]
fn a_file_that_cannot_be_read_is_not_saved_over() {
    let xml = "<CustomMappings><Actions>\
        <Item key=\"INPUT_DUCK\"><Item><Item>KEY_SPACE</Item></Item><Item /></Item>\
        </Actions></CustomMappings>";
    let utf16: Vec<u8> = "\u{feff}".encode_utf16().chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    let place = std::env::temp_dir().join(format!("larp-keymappings-{}.xml", std::process::id()));
    let read = |bytes: &[u8]| {
        std::fs::write(&place, bytes).expect("a file of the test's own");
        let bindings = Fixture::new().bindings;
        let by_id = by_id(&bindings);
        let mut t = Table { bindings, by_id, path: Some(place.clone()), kept: Vec::new() };
        read_user(&mut t);
        let duck = &t.bindings[t.by_id["INPUT_DUCK"]];
        (t.path.is_some(), duck.keys != duck.defaults)
    };
    let as_utf8 = read(xml.as_bytes());
    let as_utf16 = read(&utf16);
    let in_another_form = read(b"<Other />");
    std::fs::remove_file(&place).expect("the test's own file");
    assert_eq!(as_utf8, (true, true), "a save goes there, and its key counts");
    assert_eq!(as_utf16, (false, false));
    assert_eq!(in_another_form, (false, false));
}

#[test]
fn an_edit_must_be_a_key_a_player_can_have() {
    let t = Fixture::new();
    let jump = t.row("INPUT_JUMP");
    assert!(check_edit(jump, 0, Some(KEY_Q)).is_ok());
    assert!(check_edit(jump, 1, None).is_ok());
    assert!(check_edit(jump, 2, Some(KEY_Q)).is_err());
    for key in [ALIAS_CODES[0], KEY_ESC_GAME, 0x100a, 0x3000, KEY_BACK] {
        assert!(check_edit(jump, 0, Some(key)).is_err(), "{key:#x}");
    }
    let quit = t.row("INPUT_SCRIPT_RRIGHT");
    assert!(check_edit(quit, 1, Some(KEY_BACK)).is_ok(), "the table's own");
}

// ---- the tables' form ------------------------------------------------------

/// The data rows of a table, split on tabs.
fn tsv_rows(text: &str) -> Vec<Vec<&str>> {
    text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).map(|l| l.split('\t').collect()).collect()
}

fn is_hash(cell: &str) -> bool {
    cell.len() == 8 && cell.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

fn hash_list(cell: &str) -> Vec<&str> {
    cell.split(',').filter(|h| !h.is_empty()).collect()
}

const CONTEXT_ACTIONS_TSV: &str = include_str!("../keymap_context_actions.tsv");
const UI_MENUS_TSV: &str = include_str!("../keymap_ui_menu_contexts.tsv");

/// ASCII, a fixed number of columns, hashes as 8 upper-case hex digits,
/// lists without repeats, one row per id, each pair once and in order.
#[test]
fn tables_are_canonical() {
    struct Form<'a> {
        name: &'a str,
        text: &'a str,
        columns: usize,
        hashes: &'a [usize],
        lists: &'a [usize],
        /// The context tables keep the order of the title's data.
        sorted: bool,
    }
    let form = |name, text, columns, hashes, lists, sorted| Form { name, text, columns, hashes, lists, sorted };
    for t in [
        form("keymap_default.tsv", DEFAULT_TSV, 16, &[], &[9, 10], true),
        form("keymap_contexts.tsv", MEASURED_TSV, 1, &[], &[0], true),
        form("keymap_pairs.tsv", PAIRS_TSV, 2, &[0, 1], &[], true),
        form("keymap_context_actions.tsv", CONTEXT_ACTIONS_TSV, 5, &[0, 2], &[4], false),
        form("keymap_ui_menu_contexts.tsv", UI_MENUS_TSV, 3, &[0], &[], false),
    ] {
        let name = t.name;
        assert!(t.text.is_ascii(), "{name}: not ASCII");
        for row in tsv_rows(t.text) {
            assert_eq!(row.len(), t.columns, "{name}: {row:?}");
            assert!(t.hashes.iter().all(|&c| is_hash(row[c])), "{name}: {row:?}");
            for &c in t.lists {
                let list = hash_list(row[c]);
                assert!(list.iter().all(|h| is_hash(h)), "{name}: {row:?}");
                assert_eq!(list.iter().collect::<HashSet<_>>().len(), list.len(), "{name}: repeats in {row:?}");
                assert!(!t.sorted || list.windows(2).all(|w| w[0] < w[1]), "{name}: not sorted: {row:?}");
            }
        }
    }
    let ids: Vec<&str> = tsv_rows(DEFAULT_TSV).iter().map(|r| r[1]).collect();
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len(), "an id twice in keymap_default.tsv");
    let pairs: Vec<(&str, &str)> = tsv_rows(PAIRS_TSV).iter().map(|r| (r[0], r[1])).collect();
    assert!(pairs.iter().all(|(a, b)| a < b), "a pair not in order");
    assert!(pairs.windows(2).all(|w| w[0] < w[1]), "pairs not sorted or a pair twice");
}

/// F9 and F10 open the layer's panels: no action by default, and none by the key page.
#[test]
fn no_action_is_on_a_key_of_the_layers_own_panels() {
    for b in bindings() {
        assert!(!b.defaults.iter().flatten().any(|&k| layer_key(k)), "{}", b.id);
        for key in [0x78, 0x79] {
            assert!(check_edit(&b, 0, Some(key)).is_err(), "{} on {key:#x}", b.id);
        }
    }
}

/// The measurements speak only of actions the rules know and of contexts of
/// the tree (the rules leave out those without an action of the key table).
#[test]
fn measurements_name_known_actions_and_contexts() {
    let owned: HashSet<u32> = tsv_rows(CONTEXT_ACTIONS_TSV)
        .iter()
        .flat_map(|r| hash_list(r[4]))
        .filter_map(|h| u32::from_str_radix(h, 16).ok())
        .collect();
    let stray: Vec<u32> =
        measured_pairs().iter().flat_map(|&(a, b)| [a, b]).filter(|h| !owned.contains(h)).collect();
    assert!(stray.is_empty(), "{stray:08X?}");
    let tree: HashSet<u32> = tsv_rows(crate::inputrules::TREE_TSV)
        .iter()
        .filter_map(|r| u32::from_str_radix(r[0], 16).ok())
        .collect();
    let unknown: Vec<u32> = measured_sets().iter().flatten().copied().filter(|h| !tree.contains(h)).collect();
    assert!(unknown.is_empty(), "{unknown:08X?}");
    // Aiming over walking is one of them.
    assert!(measured_sets().iter().any(|s| s.contains(&0x9e5e_209e) && s.contains(&ON_FOOT)));
}
