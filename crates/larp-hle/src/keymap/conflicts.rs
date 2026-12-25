//! Which two bindings on one key would really fire together.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use super::routes::Routes;
use super::table::{Binding, KEY_ESC_GAME};

/// A key on two bindings that are on together.
#[derive(Clone, Debug)]
pub struct Conflict {
    pub key: String,
    pub first: String,
    pub second: String,
    pub group: String,
}

/// Not a player's action (scripts read the raw pad; minigames, replay,
/// multiplayer, touch, creator have contexts of their own).
fn not_player(name: &str) -> bool {
    [
        "SCRIPT", "REPLAY", "DEBUG", "_MP_", "MULTIPLAYER", "CREATOR", "TOUCH", "SPECTATE", "CHEAT", "DEPRECATED",
        "MINIGAME_", "HORSE", "CAMP_", "BENCHMARK", "LEADERBOARD", "SOCIAL_CLUB", "PUSH_TO_TALK", "TEXT_CHAT",
        "ENDSCREEN", "CELLPHONE_CAMERA",
    ]
    .iter()
    .any(|w| name.contains(w))
}

/// The vehicle kind of a `INPUT_VEH_*` action (`""` = any vehicle), `None`
/// for the rest.
fn vehicle_kind(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("INPUT_VEH_")?;
    let kind = rest.split('_').next().unwrap_or("");
    Some(
        if ["CAR", "BOAT", "FLY", "PUSHBIKE", "SUB", "DRAFT", "HANDCART", "BIKE", "PASSENGER", "HELI", "PLANE"].contains(&kind) {
            kind
        } else {
            ""
        },
    )
}

/// The way a menu's list scroll goes (`UP`/`DOWN`), for the bindings that
/// scroll a menu's list or text: the wheel is on both, as the default PC layout scrolls
/// its menus by the wheel.
fn menu_scroll(id: &str) -> Option<&'static str> {
    match id {
        "INPUT_GAME_MENU_RIGHT_AXIS_Y:UP"
        | "INPUT_GAME_MENU_SCROLL_FORWARD"
        | "INPUT_FRONTEND_RIGHT_AXIS_Y:UP"
        | "INPUT_HUD_QUICK_SELECT_STICK_UP" => Some("UP"),
        "INPUT_GAME_MENU_RIGHT_AXIS_Y:DOWN"
        | "INPUT_GAME_MENU_SCROLL_BACKWARD"
        | "INPUT_FRONTEND_RIGHT_AXIS_Y:DOWN"
        | "INPUT_HUD_QUICK_SELECT_STICK_DOWN" => Some("DOWN"),
        _ => None,
    }
}

/// The sets of the title's contexts measured on together (the slots' tops): hashes per line, before the first tab.
pub(super) const MEASURED_TSV: &str = include_str!("../keymap_contexts.tsv");

pub(super) fn measured_sets() -> &'static [Vec<u32>] {
    static SETS: LazyLock<Vec<Vec<u32>>> = LazyLock::new(|| {
        MEASURED_TSV
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                l.split('\t')
                    .next()
                    .unwrap_or("")
                    .split(',')
                    .filter_map(|h| u32::from_str_radix(h.trim(), 16).ok())
                    .collect()
            })
            .collect()
    });
    &SETS
}

/// The pairs of actions measured on together (`keymap_pairs.tsv`:
/// one key's press gave both in the same frame): the direct proof, also where the
/// contexts on top do not show it (OnFoot inherits entering and the melee
/// attack from its children).
pub(super) const PAIRS_TSV: &str = include_str!("../keymap_pairs.tsv");

pub(super) fn measured_pairs() -> &'static HashSet<(u32, u32)> {
    static PAIRS: LazyLock<HashSet<(u32, u32)>> = LazyLock::new(|| {
        PAIRS_TSV
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| {
                let mut f = l.split('\t');
                let a = u32::from_str_radix(f.next()?.trim(), 16).ok()?;
                let b = u32::from_str_radix(f.next()?.trim(), 16).ok()?;
                Some(if a < b { (a, b) } else { (b, a) })
            })
            .collect()
    });
    &PAIRS
}

/// Where `key` comes from in a binding: the `key_from` of the table's slot
/// that has it, so only while the binding has that key as the table gives
/// it (column 9 tells where the table's keys of the action come from). A
/// key the user put there (`set_key`, `keymappings.xml`) comes from no
/// layout (`0`), whatever slot it is in: the slot's origin was its old key's.
pub(super) fn from_of(b: &Binding, key: u32) -> u8 {
    if !b.keys.contains(&Some(key)) {
        return b'0';
    }
    b.defaults.iter().position(|&k| k == Some(key)).map_or(b'0', |i| b.key_from[i])
}

/// Whether two bindings are on at the same time: a context of the title both have as
/// their own, or one own context of each in a set measured on together.
/// Inheritance without a measurement does not count (planes, bikes,
/// parachute: to be measured).
pub(super) fn on_together(a: &Binding, b: &Binding) -> bool {
    let pair = if a.action_hash < b.action_hash { (a.action_hash, b.action_hash) } else { (b.action_hash, a.action_hash) };
    if measured_pairs().contains(&pair) {
        return true;
    }
    if a.own_contexts.iter().any(|c| b.own_contexts.contains(c)) {
        return true;
    }
    measured_sets()
        .iter()
        .any(|set| a.own_contexts.iter().any(|c| set.contains(c)) && b.own_contexts.iter().any(|c| set.contains(c)))
}

/// Why two bindings on the same key are never on together (`None`: a real
/// conflict).
pub(super) fn apparent(a: &Binding, b: &Binding, key: u32) -> Option<&'static str> {
    if let Some(why) = same_pad_button(a, b) {
        return Some(why);
    }
    if !on_together(a, b) {
        return Some("never on at the same time (own contexts, measured sets)");
    }
    apparent_together(a, b, key)
}

/// The two bindings are the same pad button (`None`: different buttons).
pub(super) fn same_pad_button(a: &Binding, b: &Binding) -> Option<&'static str> {
    let pad = |x: &Binding| x.pad.split('/').next().unwrap_or("").to_owned();
    let (pa, pb) = (pad(a), pad(b));
    if !pa.is_empty() && pa == pb && a.sources.iter().any(|s| b.sources.contains(s)) {
        return Some("same pad button (the same named source of the pad)");
    }
    // The same digital button among the sources: the
    // pad fires both (LB: `TAB_LEFT` and `TAB_LEFT_ALT`), the key mirrors it.
    if a.buttons.iter().any(|x| b.buttons.contains(x)) {
        return Some("same pad button (a digital button both actions' sources have)");
    }
    None
}

/// The reasons of [`apparent`] for two bindings that are on together.
fn apparent_together(a: &Binding, b: &Binding, key: u32) -> Option<&'static str> {
    let pad = |x: &Binding| x.pad.split('/').next().unwrap_or("").to_owned();
    let (pa, pb) = (pad(a), pad(b));
    if menu_scroll(&a.id).is_some() && menu_scroll(&a.id) == menu_scroll(&b.id) {
        return Some("the same menu scroll, same way (the wheel scrolls the list, as the default PC layout)");
    }
    match (vehicle_kind(&a.action), vehicle_kind(&b.action)) {
        (Some(x), Some(y)) if (!x.is_empty() || !y.is_empty()) && x != y => return Some("other vehicle kinds"),
        _ => {}
    }
    // By name, not by context: the reel's two sticks share W, A, S and D in
    // one context on purpose.
    if a.action.contains("SCRIPTED_FLY") || b.action.contains("SCRIPTED_FLY") || not_player(&a.action) || not_player(&b.action) {
        return Some("script or minigame action");
    }
    // Sharing a key is proven only by the game the key comes from in BOTH.
    let (fa, fb) = (from_of(a, key), from_of(b, key));
    if matches!(fa, b'r' | b'b') && matches!(fb, b'r' | b'b') {
        return Some("the default PC layout has both on the key");
    }
    if matches!(fa, b'g' | b'b') && matches!(fb, b'g' | b'b') {
        return Some("the classic PC layout has both on the key");
    }
    let stick = |p: &str| p == "PAD_LX" || p == "PAD_LY";
    let trigger = |p: &str| p == "PAD_R2" || p == "PAD_L2";
    if (stick(&pa) && trigger(&pb)) || (stick(&pb) && trigger(&pa)) {
        return Some("walking stick and a trigger (W walks and accelerates, as on the classic PC layout)");
    }
    if (pa == "PAD_LX" || pa == "PAD_LY") && (pb == "PAD_LX" || pb == "PAD_LY") {
        return Some("the same way of the left stick (the pad moves both)");
    }
    if a.action.starts_with("0x") && b.action.starts_with("0x") && a.origin == "role" && b.origin == "role" {
        return Some("both by the pad button's role");
    }
    None
}

/// The classic PC layout: E is the
/// car's horn and "interact" on foot (out of the vehicles): never a conflict between the two.
fn horn_and_interact(a: &Binding, b: &Binding, key: u32) -> bool {
    const KEY_E: u32 = 0x45;
    let interact = |x: &Binding| x.origin != "classic" && !x.action.starts_with("INPUT_VEH_") && x.group != "InVehicle";
    key == KEY_E && ((a.action == "INPUT_VEH_HORN" && interact(b)) || (b.action == "INPUT_VEH_HORN" && interact(a)))
}

/// The conflicts of `bindings` with their `routes`: keys, as they reach the
/// mapper, on two bindings of different actions and pad buttons that a
/// context of the title has on together, with no reason of [`apparent`].
pub(super) fn conflicts_of(bindings: &[Binding], routes: &Routes) -> Vec<Conflict> {
    let mut by_param: BTreeMap<u32, Vec<&Binding>> = BTreeMap::new();
    for b in bindings {
        for &k in b.keys.iter().flatten() {
            for p in routes.slot_params(b, k) {
                by_param.entry(p).or_default().push(b);
            }
        }
    }
    // Every binding there opens the pause.
    by_param.remove(&KEY_ESC_GAME);
    let mut out = Vec::new();
    for (param, list) in by_param {
        let key = routes.alias_key(param).unwrap_or(param);
        for (i, a) in list.iter().enumerate() {
            for b in &list[i + 1..] {
                if a.action_hash == b.action_hash
                    || apparent(a, b, key).is_some()
                    || horn_and_interact(a, b, key)
                    || mirror_pairs_as_its_twin(&list, a, b, key)
                {
                    continue;
                }
                out.push(Conflict {
                    key: routes.name(param),
                    first: a.id.clone(),
                    second: b.id.clone(),
                    group: a.group.clone(),
                });
            }
        }
    }
    out
}

/// A pad mirror (origin `mirror`: an action without a name given the key of the named action on its
/// pad source) pairs with what its twin pairs with: the twin is a named binding on the same key and
/// the same pad button (the pad presses both with one button), and the twin and the other binding
/// are apparent on the key (the reference layout's pair, a stick's way...).
pub(super) fn mirror_pairs_as_its_twin(on_key: &[&Binding], a: &Binding, b: &Binding, key: u32) -> bool {
    let twin_of = |m: &Binding| {
        on_key
            .iter()
            .copied()
            .find(|t| t.origin != "mirror" && t.action_hash != m.action_hash && same_pad_button(m, t).is_some())
    };
    let check = |m: &Binding, other: &Binding| {
        m.origin == "mirror" && twin_of(m).is_some_and(|t| t.action_hash != other.action_hash && apparent(t, other, key).is_some())
    };
    check(a, b) || check(b, a)
}
