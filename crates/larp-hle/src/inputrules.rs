//! Rules of the keyboard and mouse taken from the title's input-context
//! data (`keymap_context_actions.tsv`, build 1.0.2.1), not from lists of
//! screen names: per context, its game group (`GameMenu`, `Minigame`,
//! `GameMode`, `MAIN`...) and its OWN actions. The children of the game's
//! own contexts (group `MAIN`) are left out on purpose: through them `OnFoot`
//! holds the menu cancels and the cursor actions, and Esc would never be the
//! pause on foot.
//!
//! - [`esc_route`]: Esc is a screen's "back" when a context on now (not of
//!   group `MAIN`) has an action the key table binds to Esc that is not the
//!   pause, in its `Actions` or through its child contexts
//!   (`keymap_context_tree.tsv`); an action it only lets through
//!   (`AllowedActions`) does not count. Else Esc is the pause. The caller
//!   gives the contexts on and the table's Esc actions, so a rebind follows.
//! - [`reads_cursor`]: the context owns `INPUT_CURSOR_X` / `_ACCEPT`.
//! - [`menu_cursor_data`]: a screen where the mouse is let go: it
//!   reads the cursor; or it has no walking action of its own and is in
//!   `GameMenu`, or is a list menu (own up, down, accept and cancel) outside
//!   `MAIN`, `GameMode` and `Minigame`.

use std::collections::HashMap;
use std::sync::LazyLock;

pub use crate::namehash::joaat;

const TSV: &str = include_str!("keymap_context_actions.tsv");

/// One input context of the title.
#[derive(Debug)]
pub struct Context {
    /// The name, empty when the data has only the hash.
    pub name: &'static str,
    /// The game group (`hash_216B8348`), 0 for none.
    pub group: u32,
    /// Its own actions (hashes).
    pub actions: Vec<u32>,
}

static TABLE: LazyLock<HashMap<u32, Context>> = LazyLock::new(|| {
    let mut out = HashMap::new();
    for line in TSV.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&'static str> = line.split('\t').collect();
        let Some(hash) = f
            .first()
            .and_then(|h| u32::from_str_radix(h.trim(), 16).ok())
        else {
            continue;
        };
        out.insert(
            hash,
            Context {
                name: f.get(1).map_or("", |s| s.trim()),
                group: f
                    .get(2)
                    .and_then(|g| u32::from_str_radix(g.trim(), 16).ok())
                    .unwrap_or(0),
                actions: f
                    .get(4)
                    .map(|v| {
                        v.split(',')
                            .filter_map(|a| u32::from_str_radix(a.trim(), 16).ok())
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        );
    }
    out
});

pub fn context(hash: u32) -> Option<&'static Context> {
    TABLE.get(&hash)
}

/// How many contexts the data has (the table's header says which are left out).
#[cfg(test)]
fn count() -> usize {
    TABLE.len()
}

const GROUP_GAME_MENU: u32 = joaat("GameMenu");
const GROUP_MAIN: u32 = joaat("MAIN");
const GROUP_GAME_MODE: u32 = joaat("GameMode");
const GROUP_MINIGAME: u32 = joaat("Minigame");
const CURSOR_ACTIONS: [u32; 2] = [joaat("INPUT_CURSOR_X"), joaat("INPUT_CURSOR_ACCEPT")];
const WALKING: [u32; 2] = [joaat("INPUT_MOVE_LR"), joaat("INPUT_MOVE_UD")];
const LIST_GAME_MENU: [u32; 4] = [
    joaat("INPUT_GAME_MENU_UP"),
    joaat("INPUT_GAME_MENU_DOWN"),
    joaat("INPUT_GAME_MENU_ACCEPT"),
    joaat("INPUT_GAME_MENU_CANCEL"),
];
const LIST_FRONTEND: [u32; 4] = [
    joaat("INPUT_FRONTEND_UP"),
    joaat("INPUT_FRONTEND_DOWN"),
    joaat("INPUT_FRONTEND_ACCEPT"),
    joaat("INPUT_FRONTEND_CANCEL"),
];

/// The title reads the mouse pointer in this context (its own
/// `INPUT_CURSOR_X` or `INPUT_CURSOR_ACCEPT`).
pub fn reads_cursor(hash: u32) -> bool {
    context(hash).is_some_and(|c| c.actions.iter().any(|a| CURSOR_ACTIONS.contains(a)))
}

/// Why the mouse is let go in this context (`None`: not a menu).
pub fn menu_cursor_data(hash: u32) -> Option<&'static str> {
    let c = context(hash)?;
    if reads_cursor(hash) {
        return Some("reads the cursor (INPUT_CURSOR_*)");
    }
    if c.actions.iter().any(|a| WALKING.contains(a)) {
        return None;
    }
    if c.group == GROUP_GAME_MENU {
        return Some("game group GameMenu");
    }
    let all = |set: &[u32; 4]| set.iter().all(|a| c.actions.contains(a));
    if (all(&LIST_GAME_MENU) || all(&LIST_FRONTEND))
        && ![GROUP_MAIN, GROUP_GAME_MODE, GROUP_MINIGAME].contains(&c.group)
    {
        return Some("list menu (own up, down, accept and cancel)");
    }
    None
}

/// `keymap_ui_menu_contexts.tsv` (made from the UI's input contexts): the
/// `ActionContext` of each `uiSimpleMenuInputContext` that lets the mouse go
/// (the shops, ATM, task log, laptop...), `menu` = 1. The wheels, cameras,
/// the map and the in-play ones are not listed.
const UI_MENU_TSV: &str = include_str!("keymap_ui_menu_contexts.tsv");

static UI_MENUS: LazyLock<Vec<u32>> = LazyLock::new(|| {
    UI_MENU_TSV
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let hash = u32::from_str_radix(f.first()?.trim(), 16).ok()?;
            (f.get(2).map(|m| m.trim()) == Some("1")).then_some(hash)
        })
        .collect()
});

/// The context is the `ActionContext` of a menu input context of the UI
/// (the UI asks for it, kept, while a screen with that input context has
/// the focus: `ShopMenu` in the four shops and services measured).
pub fn ui_menu_context(hash: u32) -> bool {
    UI_MENUS.contains(&hash)
}

/// Why Esc is a screen's "back" now: the context on and its action (its own
/// or one of its child contexts').
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EscCancel {
    pub context: u32,
    pub action: u32,
}

/// The title's input contexts as a tree (`keymap_context_tree.tsv`: context,
/// type, children, own = `Actions` - `DisallowedActions`, disallowed,
/// allowed; only the key table's actions).
pub(crate) const TREE_TSV: &str = include_str!("keymap_context_tree.tsv");

/// One context of the tree.
struct TreeNode {
    children: Vec<u32>,
    own: Vec<u32>,
    disallowed: Vec<u32>,
}

static TREE: LazyLock<HashMap<u32, TreeNode>> = LazyLock::new(|| {
    TREE_TSV
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let hash = u32::from_str_radix(f.first()?.trim(), 16).ok()?;
            Some((
                hash,
                TreeNode {
                    children: f.get(2).map(|v| hashes(v)).unwrap_or_default(),
                    own: f.get(3).map(|v| hashes(v)).unwrap_or_default(),
                    disallowed: f.get(4).map(|v| hashes(v)).unwrap_or_default(),
                },
            ))
        })
        .collect()
});

/// Each context's effective actions as the title works them out: its own,
/// plus its children's effective ones, minus its disallowed ones
/// (`AllowedActions` is not part of it).
/// Sorted.
static EFFECTIVE: LazyLock<HashMap<u32, Vec<u32>>> = LazyLock::new(|| {
    fn eff(c: u32, memo: &mut HashMap<u32, Vec<u32>>, path: &mut Vec<u32>) -> Vec<u32> {
        if let Some(s) = memo.get(&c) {
            return s.clone();
        }
        let Some(node) = TREE.get(&c) else { return Vec::new() };
        if path.contains(&c) {
            return Vec::new();
        }
        path.push(c);
        let mut s = node.own.clone();
        for &ch in &node.children {
            s.extend(eff(ch, memo, path));
        }
        s.retain(|a| !node.disallowed.contains(a));
        s.sort_unstable();
        s.dedup();
        path.pop();
        memo.insert(c, s.clone());
        s
    }
    let mut memo = HashMap::new();
    let mut keys: Vec<u32> = TREE.keys().copied().collect();
    keys.sort_unstable();
    for c in keys {
        eff(c, &mut memo, &mut Vec::new());
    }
    memo
});

/// The context is one of the game's own (group `MAIN`: on foot, in a
/// vehicle). Also read by the routes by context (`crate::keymap`: a context
/// on top of these wins over a route that only the base contexts turn off).
pub(crate) fn is_main(hash: u32) -> bool {
    context(hash).is_some_and(|c| c.group == GROUP_MAIN)
}

/// The context is a minigame's (group `Minigame`): Esc's "back" by the pad's B
/// ([`context_back`]) and the triggers' partial pressure (`crate::triggerpressure`).
pub(crate) fn is_minigame(hash: u32) -> bool {
    context(hash).is_some_and(|c| c.group == GROUP_MINIGAME)
}

/// A context that plays as a minigame for Esc's "back" by the script's B: of the `Minigame`
/// group, or outside it with an own `INPUT_MINIGAME_*` action (the touch swipes of the
/// interactions left out) and not a child of the game's own contexts: `050079F5` is outside the
/// group, owns `INPUT_MINIGAME_MOVE_LR`, and its B is the script's.
pub(crate) fn plays_as_minigame(ctx: u32) -> bool {
    let Some(c) = context(ctx) else { return false };
    if c.group == GROUP_MINIGAME {
        return true;
    }
    let own_minigame = c.actions.iter().any(|&a| {
        crate::actionnames::action_by_hash(a).is_some_and(|n| n.starts_with("INPUT_MINIGAME_") && !n.contains("TOUCH_SWIPE"))
    });
    let under_main = TREE.iter().any(|(&p, n)| is_main(p) && n.children.contains(&ctx));
    own_minigame && !is_main(ctx) && !under_main
}

/// A context's Esc "back": in its own `Actions` (`through_children` false)
/// or through its child contexts (true). `None` for the game's own contexts.
///
/// A script's pad mirror on Esc (`INPUT_SCRIPT_RRIGHT`, the pad's B the
/// scripts read: `crate::keymap::script_pad_action`) is a "back" only in a
/// minigame's context ([`plays_as_minigame`]); the lock-on, `NoPlayerControl`
/// and the menus that also list that action keep their own rule.
fn context_back(ctx: u32, through_children: bool, is_esc_cancel: &impl Fn(u32) -> bool) -> Option<u32> {
    if is_main(ctx) {
        return None;
    }
    let node = TREE.get(&ctx)?;
    let minigame = plays_as_minigame(ctx);
    let back = |a: u32| is_esc_cancel(a) && (minigame || !crate::keymap::script_pad_action(a));
    if !through_children {
        return node.own.iter().copied().find(|&a| back(a));
    }
    node.children
        .iter()
        .filter(|&&ch| !is_main(ch))
        .filter_map(|ch| EFFECTIVE.get(ch))
        .flat_map(|actions| actions.iter().copied())
        .find(|&a| back(a) && !node.disallowed.contains(&a))
}

/// Where Esc goes. `active`: the contexts on now (in the order the reason is
/// looked for); `is_esc_cancel(action)`: the table binds Esc to the action
/// and it is not the pause. `None`: Esc is the pause.
///
/// A context on gives Esc a "back" when the action is in its `Actions` or
/// reaches it through its child contexts, as the title works out a
/// context's actions (own + children - disallowed): `0x47A4970E` has only
/// `ACTION_INTERACT` of its own, its exit comes from its child `0x099F0FED`.
/// Contexts with their own "back" are looked for first (so a menu over such
/// a context keeps its own cancel as the reason).
///
/// No "back":
/// - the contexts of the game itself (group `MAIN`: on foot, in a vehicle)
///   and their children: there Esc is the pause. An interaction's exit that
///   the title also lists as an own action of `OnFoot` is a "back" only
///   through the interaction's own context;
/// - an action a context only lets through (`AllowedActions`): the
///   notification banner `0x376B7FD9` and the multi-input interactions let
///   the pad's B through to what is below, they do not take it.
pub fn esc_route(active: &[u32], is_esc_cancel: impl Fn(u32) -> bool) -> Option<EscCancel> {
    [false, true].into_iter().find_map(|through_children| {
        active.iter().find_map(|&ctx| {
            context_back(ctx, through_children, &is_esc_cancel).map(|action| EscCancel {
                context: ctx,
                action,
            })
        })
    })
}

// ---------------------------------------------------------------------------
// The mouse axes (`keymap_mouse_axes.tsv`).
// ---------------------------------------------------------------------------

/// The right-stick axes of the contexts that switch the camera off (the
/// stick minigames) and the aircraft's pitch and roll, fed by the mouse:
/// `action`, `X|Y`, contexts (hashes), mode (`delta`, `position:<hashes>`,
/// `flight`), tab-separated.
const MOUSE_AXES_TSV: &str = include_str!("keymap_mouse_axes.tsv");

/// The mouse's axis a row takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAxis {
    X,
    Y,
}

/// How the title reads a row's axis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AxisMode {
    /// As a motion.
    Delta,
    /// As the stick's POSITION in these contexts (a subset of the row's).
    Position(Vec<u32>),
    /// As the stick's POSITION in these contexts, sent only while the left
    /// button is held (0 when it is up): a twin-stick aim whose stick is also
    /// the trigger (`position-click:`, the arcade minigame `C8A2CAC4`).
    ClickPosition(Vec<u32>),
    /// The aircraft's pitch and roll, from the pilot's seat.
    Flight,
}

/// A row of [`MOUSE_AXES_TSV`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxisRow {
    pub action: &'static str,
    pub axis: MouseAxis,
    pub contexts: Vec<u32>,
    pub mode: AxisMode,
}

fn hashes(text: &str) -> Vec<u32> {
    text.split(',').filter_map(|h| u32::from_str_radix(h.trim(), 16).ok()).collect()
}

/// One line of the table (`None`: a comment, a blank line or not a row).
fn parse_axis_row(line: &'static str) -> Option<AxisRow> {
    if line.starts_with('#') || line.trim().is_empty() {
        return None;
    }
    let f: Vec<&'static str> = line.split('\t').collect();
    let axis = match f.get(1).map(|s| s.trim()) {
        Some("X") => MouseAxis::X,
        Some("Y") => MouseAxis::Y,
        _ => return None,
    };
    let action = f[0].trim();
    if action.is_empty() {
        return None;
    }
    let contexts = f.get(2).map(|v| hashes(v)).unwrap_or_default();
    let mode = match f.get(3).map(|m| m.trim()) {
        Some("flight") => AxisMode::Flight,
        Some(m) if m.starts_with("position:") => {
            AxisMode::Position(hashes(&m["position:".len()..]).into_iter().filter(|h| contexts.contains(h)).collect())
        }
        Some(m) if m.starts_with("position-click:") => AxisMode::ClickPosition(
            hashes(&m["position-click:".len()..]).into_iter().filter(|h| contexts.contains(h)).collect(),
        ),
        _ => AxisMode::Delta,
    };
    Some(AxisRow { action, axis, contexts, mode })
}

/// The rows of the mouse axes' table.
pub fn mouse_axis_rows() -> &'static [AxisRow] {
    static ROWS: LazyLock<Vec<AxisRow>> = LazyLock::new(|| MOUSE_AXES_TSV.lines().filter_map(parse_axis_row).collect());
    &ROWS
}

/// A context whose own right-stick axes take the mouse: a stick minigame
/// (a row that is not the aircraft's).
pub fn is_mouse_axis_context(hash: u32) -> bool {
    mouse_axis_rows().iter().any(|r| r.mode != AxisMode::Flight && r.contexts.contains(&hash))
}

/// The contexts where the title reads a row's axis as the stick's POSITION
/// (there the mouse moves a centred stick, not a motion).
pub fn mouse_axis_position_contexts() -> &'static [u32] {
    static LIST: LazyLock<Vec<u32>> = LazyLock::new(|| {
        let mut out = Vec::new();
        for row in mouse_axis_rows() {
            if let AxisMode::Position(hashes) | AxisMode::ClickPosition(hashes) = &row.mode {
                for &h in hashes {
                    if !out.contains(&h) {
                        out.push(h);
                    }
                }
            }
        }
        out
    });
    &LIST
}

/// The position contexts whose stick is sent only while the left button is
/// held (`position-click:`): a twin-stick aim, where the stick is also the
/// trigger (the arcade minigame `C8A2CAC4` reads `INPUT_LOOK_LR` != 0 as
/// "aim and fire").
pub fn mouse_axis_click_contexts() -> &'static [u32] {
    static LIST: LazyLock<Vec<u32>> = LazyLock::new(|| {
        let mut out = Vec::new();
        for row in mouse_axis_rows() {
            if let AxisMode::ClickPosition(hashes) = &row.mode {
                for &h in hashes {
                    if !out.contains(&h) {
                        out.push(h);
                    }
                }
            }
        }
        out
    });
    &LIST
}

/// The camera's look actions (`INPUT_LOOK_LR/UD`) carry the centred stick
/// in this position context: there the camera's look node must run the
/// title's stick code (a held position, not a motion).
pub fn look_is_position(context: u32) -> bool {
    context != 0
        && mouse_axis_rows().iter().any(|r| {
            matches!(r.action, "INPUT_LOOK_LR" | "INPUT_LOOK_UD")
                && matches!(&r.mode, AxisMode::Position(h) | AxisMode::ClickPosition(h) if h.contains(&context))
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The actions the default key table binds to Esc, the two pauses left
    /// out (what the key table gives the rule; its own tests check this list).
    pub(crate) const ESC_CANCEL_ACTIONS: [u32; 14] = [
        joaat("INPUT_MINIGAME_QUIT"),
        joaat("INPUT_QUIT"),
        joaat("INPUT_FRONTEND_CANCEL"),
        joaat("INPUT_FRONTEND_RRIGHT"),
        joaat("INPUT_MAP_MENU_CANCEL"),
        joaat("INPUT_GAME_MENU_CANCEL"),
        joaat("INPUT_CAMERA_BACK"),
        joaat("INPUT_CELLPHONE_CANCEL"),
        joaat("INPUT_FEED_MESSAGE_BACK"),
        joaat("INPUT_FRONTEND_KEYMAPPING_CANCEL"),
        joaat("INPUT_REPLAY_TOGGLE_TIMELINE"),
        joaat("INPUT_SCRIPT_RRIGHT"),
        0xed3b_b0ff,
        // The desk interaction's exit (pad B; also an own action of `OnFoot`).
        0x514c_df47,
    ];

    fn esc_actions() -> Vec<u32> {
        ESC_CANCEL_ACTIONS.to_vec()
    }

    fn route(active: &[u32]) -> Option<EscCancel> {
        let esc = esc_actions();
        esc_route(active, |a| esc.contains(&a))
    }

    const ON_FOOT: u32 = joaat("OnFoot");
    /// The social feed menu's context (its name is left out of the data).
    const FEED_MENU: u32 = 0x5da5_a7eb;
    const IN_VEHICLE: u32 = joaat("InVehicle");

    #[test]
    fn the_kept_contexts_and_the_rule_for_the_rest() {
        assert_eq!(count(), 353);
        // A context left out is one every rule reads as no context: each
        // kept one has an action or is in GameMenu.
        assert!(TABLE.values().all(|c| !c.actions.is_empty() || c.group == GROUP_GAME_MENU));
        let shop = context(joaat("ShopCatalogue")).expect("ShopCatalogue");
        assert_eq!(shop.name, "ShopCatalogue");
        assert_eq!(shop.group, GROUP_GAME_MENU);
        assert!(shop.actions.contains(&joaat("INPUT_GAME_MENU_CANCEL")));
    }

    /// Every named row is the title's hash of its name: the tables hold ids
    /// and names only, and anyone can check them.
    #[test]
    fn every_name_is_its_hash() {
        for (&hash, c) in TABLE.iter().filter(|(_, c)| !c.name.is_empty()) {
            assert_eq!(joaat(c.name), hash, "{}", c.name);
        }
        for f in UI_MENU_TSV.lines().filter(|l| !l.starts_with('#')).map(|l| l.split('\t').collect::<Vec<_>>()) {
            assert_eq!(format!("{:08X}", joaat(f[1])), f[0], "{}", f[1]);
        }
    }

    #[test]
    fn the_hash_is_the_titles() {
        assert_eq!(joaat("GameMenu"), 0x0f1b_373c);
        assert_eq!(joaat("gamemenu"), joaat("GameMenu"));
        assert_eq!(joaat("INPUT_PREV_CAMERA"), 0x098c_0832);
    }

    #[test]
    fn the_pause_is_not_a_back() {
        for pause in ["INPUT_FRONTEND_PAUSE", "INPUT_FRONTEND_PAUSE_ALTERNATE"] {
            assert!(!ESC_CANCEL_ACTIONS.contains(&joaat(pause)), "{pause}");
        }
    }

    /// Esc in the drill's context `6603AD5F` (group `Minigame`) is its own B (`INPUT_SCRIPT_RRIGHT`, its quit), not the
    /// pause; on foot it stays the pause, and the contexts outside the minigames
    /// that also list that action (lock-on, `NoPlayerControl`) do not take Esc for it.
    #[test]
    fn esc_quits_a_minigame_by_its_b_and_stays_the_pause_elsewhere() {
        let drill = 0x6603_ad5f;
        let b = joaat("INPUT_SCRIPT_RRIGHT");
        assert_eq!(route(&[ON_FOOT, drill]), Some(EscCancel { context: drill, action: b }));
        assert_eq!(route(&[ON_FOOT]), None);
        // Every context outside the minigames that lists the B as its own action
        // (taken from the tree, not named by hand) leaves Esc to its other rules.
        let others: Vec<u32> = TREE
            .iter()
            .filter(|(c, n)| n.own.contains(&b) && !plays_as_minigame(**c))
            .map(|(c, _)| *c)
            .collect();
        assert!(!others.is_empty(), "some context outside the minigames lists the B");
        for other in others {
            assert_ne!(route(&[ON_FOOT, other]).map(|e| e.action), Some(b), "{other:#x}: not the minigame's B");
        }
    }

    /// `050079F5` is outside the `Minigame` group but owns `INPUT_MINIGAME_MOVE_LR`; its B
    /// (the script's) is Esc's back. A
    /// child of `OnFoot` with minigame actions (`4AEF07BB`) and `NoPlayerControl` are not minigames.
    #[test]
    fn a_context_with_minigame_actions_outside_the_group_quits_by_its_b() {
        let vault = 0x0500_79f5;
        let b = joaat("INPUT_SCRIPT_RRIGHT");
        assert!(plays_as_minigame(vault));
        assert_eq!(route(&[ON_FOOT, vault]).map(|e| e.action), Some(b));
        assert!(!plays_as_minigame(0x4aef_07bb), "a child of OnFoot");
        assert!(!plays_as_minigame(joaat("NoPlayerControl")));
        assert!(!plays_as_minigame(ON_FOOT));
    }

    /// An interaction's context `0xC30BB90F` on top of `OnFoot`; its exit (pad B) is Esc's "back",
    /// while `OnFoot` alone, which also lists that exit, keeps the pause.
    #[test]
    fn esc_leaves_the_desk_and_stays_the_pause_on_foot() {
        let desk = 0xc30b_b90f;
        assert_eq!(route(&[desk, ON_FOOT]), Some(EscCancel { context: desk, action: 0x514c_df47 }));
        assert_eq!(route(&[ON_FOOT, desk]), Some(EscCancel { context: desk, action: 0x514c_df47 }));
        assert_eq!(route(&[ON_FOOT]), None);
    }

    /// A shop (ShopCatalogue and NoPlayerControl, both asked for every
    /// frame): Esc is the shop's cancel.
    #[test]
    fn esc_in_the_shop_is_the_shops_cancel() {
        let r = route(&[ON_FOOT, joaat("NoPlayerControl"), joaat("ShopCatalogue")]);
        assert_eq!(
            r,
            Some(EscCancel {
                context: joaat("ShopCatalogue"),
                action: joaat("INPUT_GAME_MENU_CANCEL")
            })
        );
    }

    /// `esc_route` on its own, with the predicate given directly: the first
    /// context of `active` with an action the predicate takes wins; a context
    /// whose cancel is not bound is passed over; nothing bound is the pause.
    #[test]
    fn esc_route_follows_the_order_and_the_binding() {
        let shop = joaat("ShopCatalogue");
        let map = joaat("map");
        let game_cancel = joaat("INPUT_GAME_MENU_CANCEL");
        let map_cancel = joaat("INPUT_MAP_MENU_CANCEL");
        let both = |a: u32| a == game_cancel || a == map_cancel;

        // Both cancels bound: the first context in `active` gives its own.
        assert_eq!(
            esc_route(&[shop, map], both),
            Some(EscCancel {
                context: shop,
                action: game_cancel
            })
        );
        assert_eq!(
            esc_route(&[map, shop], both),
            Some(EscCancel {
                context: map,
                action: map_cancel
            })
        );

        // The shop still first, only the map's cancel bound (a rebind): the
        // shop has nothing bound, so Esc falls through to the map.
        assert_eq!(
            esc_route(&[shop, map], |a| a == map_cancel),
            Some(EscCancel {
                context: map,
                action: map_cancel
            })
        );

        // A predicate that takes neither: no context, Esc is the pause.
        assert_eq!(esc_route(&[shop, map], |_| false), None);
    }

    /// The menus that worked before keep their back.
    #[test]
    fn esc_in_the_old_menus_is_still_back() {
        let front = route(&[ON_FOOT, joaat("FrontendMenu")]).map(|r| r.action);
        assert!(
            front == Some(joaat("INPUT_FRONTEND_CANCEL"))
                || front == Some(joaat("INPUT_FRONTEND_RRIGHT")),
            "{front:x?}"
        );
        assert_eq!(
            route(&[ON_FOOT, joaat("map")]).map(|r| r.action),
            Some(joaat("INPUT_MAP_MENU_CANCEL"))
        );
        assert_eq!(
            route(&[ON_FOOT, 0xd60d_9673]).map(|r| r.action),
            Some(joaat("INPUT_FEED_MESSAGE_BACK"))
        );
        for menu in [
            "GameMenu", "Wardrobe", "LobbyMenu", "InspectItem", "DocumentMenus",
        ] {
            assert!(route(&[ON_FOOT, joaat(menu)]).is_some(), "{menu}");
        }
        assert!(route(&[ON_FOOT, FEED_MENU]).is_some());
    }

    /// Every set of contexts MEASURED on in play without a screen
    /// (`keymap_contexts.tsv`, the requests of the logs)
    /// keeps Esc for the pause.
    #[test]
    fn esc_in_play_is_the_pause() {
        let sets: [&[u32]; 13] = [
            &[ON_FOOT],
            &[IN_VEHICLE],
            &[joaat("NoPlayerControl")],
            &[ON_FOOT, joaat("InteractionLockOn")],
            &[ON_FOOT, joaat("PrecisionAimContext")],
            &[ON_FOOT, joaat("PrecisionAimContext"), 0x9914_3149],
            &[ON_FOOT, 0x9914_3149],
            &[IN_VEHICLE, 0x3053_af51],
            &[IN_VEHICLE, joaat("InteractionLockOn")],
            &[ON_FOOT, 0xf4fd_c93b],
            &[IN_VEHICLE, 0xd8f9_e406],
            &[ON_FOOT, 0x632d_f0af, 0xc13c_308e, 0x44b3_5e8f, 0x7b73_cede],
            &[0xa1d3_a97d, ON_FOOT, joaat("PARACHUTE")],
        ];
        for set in sets {
            assert_eq!(route(set), None, "{set:08x?}");
        }
    }

    /// `0x47A4970E` over `OnFoot`: its exit is `INPUT_GAME_MENU_CANCEL`,
    /// which it has only through its child `0x099F0FED`. Esc is its exit, not
    /// the pause; the pause menu opened over it keeps its own cancel as reason.
    #[test]
    fn esc_leaves_a_context_through_its_child_context() {
        const PARENT: u32 = 0x47a4_970e;
        let cancel = joaat("INPUT_GAME_MENU_CANCEL");
        assert!(!owns_by_tree(PARENT, cancel));
        assert!(owns_by_tree(0x099f_0fed, cancel));
        assert_eq!(route(&[ON_FOOT, PARENT]), Some(EscCancel { context: PARENT, action: cancel }));
        assert_eq!(route(&[PARENT, ON_FOOT]), Some(EscCancel { context: PARENT, action: cancel }));
        let front = route(&[ON_FOOT, PARENT, joaat("FrontendMenu")]).map(|r| r.context);
        assert_eq!(front, Some(joaat("FrontendMenu")));
    }

    /// The notification banner: a HUD overlay that only lets the pad's B through (`AllowedActions`); Esc
    /// stays the pause, on foot and in a vehicle. The same for the
    /// multi-input interactions, which also only let B through.
    #[test]
    fn esc_is_the_pause_under_the_notification_banner() {
        const BANNER: u32 = 0x376b_7fd9;
        assert!(context(BANNER).is_some_and(|c| c.actions.contains(&joaat("INPUT_GAME_MENU_CANCEL"))));
        assert_eq!(route(&[ON_FOOT, BANNER]), None);
        assert_eq!(route(&[IN_VEHICLE, BANNER]), None);
        assert_eq!(route(&[ON_FOOT, joaat("InteractionMultiInputRightTrigger")]), None);
        assert_eq!(route(&[ON_FOOT, joaat("InteractionMultiInputRightTriggerActiveUse")]), None);
        // A screen opened while the banner is up keeps its back.
        assert_eq!(
            route(&[ON_FOOT, BANNER, joaat("FrontendMenu")]).map(|r| r.context),
            Some(joaat("FrontendMenu"))
        );
    }

    /// `OnFoot` and `InVehicle` reach the menu cancels through their
    /// children (the phone, the frontend...): never a "back" by themselves.
    #[test]
    fn the_games_own_contexts_do_not_descend() {
        let cancel = joaat("INPUT_GAME_MENU_CANCEL");
        assert!(EFFECTIVE.get(&ON_FOOT).is_some_and(|e| e.contains(&cancel)));
        assert!(EFFECTIVE.get(&IN_VEHICLE).is_some_and(|e| e.contains(&cancel)));
        assert_eq!(route(&[ON_FOOT]), None);
        assert_eq!(route(&[IN_VEHICLE]), None);
        assert_eq!(route(&[ON_FOOT, IN_VEHICLE]), None);
    }

    /// The tree has every context of the actions' table, one hash aside
    /// (`0x56F093FA` there, `0x15D72674` in the tree).
    #[test]
    fn the_tree_has_every_context() {
        assert_eq!(TREE.len(), 508);
        let missing: Vec<u32> = TABLE.keys().copied().filter(|h| !TREE.contains_key(h)).collect();
        assert!(missing.is_empty() || missing == [0x56f0_93fa], "{missing:08X?}");
    }

    fn owns_by_tree(ctx: u32, action: u32) -> bool {
        TREE.get(&ctx).is_some_and(|n| n.own.contains(&action))
    }

    /// How many contexts read the mouse pointer.
    pub(crate) fn cursor_context_count() -> usize {
        TABLE.keys().filter(|&&h| reads_cursor(h)).count()
    }

    #[test]
    fn cursor_contexts_are_fourteen() {
        assert_eq!(cursor_context_count(), 14);
    }

    #[test]
    fn menu_cursor_by_data() {
        for menu in [
            "ShopCatalogue", "Wardrobe", "GameMenu", "LobbyMenu", "FrontendMenu",
            "map", "GameMenuMouse",
        ] {
            assert!(menu_cursor_data(joaat(menu)).is_some(), "{menu}");
        }
        for play in [
            "OnFoot", "InVehicle", "NoPlayerControl", "AnimalControlSet", "InteractionLockOn",
            "PrecisionAimContext", "PARACHUTE",
        ] {
            assert!(menu_cursor_data(joaat(play)).is_none(), "{play}");
        }
        assert!(menu_cursor_data(FEED_MENU).is_some());
        // The debug context that has every action walks: not a menu.
        assert!(menu_cursor_data(0x9207_1450).is_none());
    }

    /// The UI's menu input contexts are the twelve measured in the shops and
    /// services; the wheels, cameras, map and the in-play ones stay out.
    #[test]
    fn ui_menu_contexts_from_the_data() {
        let names = [
            "ShopMenu", "GenericMenu", "StorageManagementMenu", "TaskLogMenu", "ATM_UI",
            "LaptopUI", "SocialMenu", "ReadOverlayMenu", "ShootingRangeMenu", "ArcadeGameMenuUi",
            "StatusFeedMessage", "FrontendMenu",
        ];
        assert_eq!(UI_MENUS.len(), names.len());
        for n in names {
            assert!(ui_menu_context(joaat(n)), "{n}");
        }
        assert!(ui_menu_context(0xed4a_bc4c));
        for out in [
            "HudQuickSelectMenu", "HudQuickSelectMenuAudio", "CellPhoneCamera",
            "CellPhoneCameraThirdPerson", "PhotoMode", "Map", "GeneralFeedMessage", "OnFoot",
            "NoPlayerControl",
        ] {
            assert!(!ui_menu_context(joaat(out)), "{out}");
        }
    }

    /// The mouse axes' rows name only contexts of this table (the rules
    /// read the same contexts).
    #[test]
    fn mouse_axes_name_known_contexts() {
        let unknown: Vec<String> = mouse_axis_rows()
            .iter()
            .flat_map(|r| r.contexts.iter().map(move |&h| (r.action, h)))
            .filter(|&(_, h)| context(h).is_none())
            .map(|(a, h)| format!("{a} {h:08X}"))
            .collect();
        assert!(unknown.is_empty(), "{unknown:?}");
    }

    /// Every line of the mouse axes' table is a row and its mode parses.
    #[test]
    fn the_mouse_axes_rows_parse() {
        let rows = mouse_axis_rows();
        let lines = MOUSE_AXES_TSV.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).count();
        assert_eq!(rows.len(), lines);
        assert_eq!(rows.iter().filter(|r| r.mode == AxisMode::Flight).count(), 4);
        assert_eq!(rows.iter().filter(|r| r.mode == AxisMode::Delta).count(), 5);
        assert_eq!(mouse_axis_position_contexts(), &[0xd8f9_e406, 0xf4fd_c93b, 0xc8a2_cac4, 0xa21d_5243]);
        assert!(is_mouse_axis_context(0x243f_5354));
        // The aircraft's context is not a stick minigame's.
        assert!(!is_mouse_axis_context(0x5b9a_e1ea));
    }

    /// The arcade minigames `C8A2CAC4` and `A21D5243`: their look stick is a
    /// centred stick sent only with the left button held, and only there; the
    /// two lock contexts keep the plain position (their camera is off: the
    /// look actions are not theirs).
    #[test]
    fn the_arcade_aim_is_a_click_position_on_the_look_stick() {
        const ARCADE: u32 = 0xc8a2_cac4;
        const TWIN: u32 = 0xa21d_5243;
        assert_eq!(mouse_axis_click_contexts(), &[ARCADE, TWIN]);
        for action in ["INPUT_LOOK_LR", "INPUT_LOOK_UD"] {
            let row = mouse_axis_rows().iter().find(|r| r.action == action).expect(action);
            assert_eq!(row.contexts, vec![ARCADE, TWIN]);
            assert_eq!(row.mode, AxisMode::ClickPosition(vec![ARCADE, TWIN]));
        }
        assert!(look_is_position(ARCADE) && look_is_position(TWIN));
        // Outside them the look stays the camera's motion; the twin-shooter's variant without the
        // look (0xB8A70C2E) too.
        for other in [0, 0xf4fd_c93b, 0xd8f9_e406, 0xf5a6_38b9, 0x9e5e_209e, 0xb8a7_0c2e] {
            assert!(!look_is_position(other), "{other:08X}");
        }
        assert!(is_mouse_axis_context(ARCADE));
    }
}
