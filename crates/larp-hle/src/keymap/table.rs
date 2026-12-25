//! The key table: what a row says and how the default table is read.

use crate::inputnames;
use crate::namehash::joaat;

use super::routes::is_alias;

pub(super) const DEFAULT_TSV: &str = include_str!("../keymap_default.tsv");

/// The key Esc is sent as outside the menus (VK 0xE8 is unassigned).
pub(crate) const KEY_ESC_GAME: u32 = 0xe8;
pub(crate) const KEY_ESCAPE: u32 = 0x1b;
pub(super) const MOUSE_FIRST: u32 = 0x1000;
pub(super) const MOUSE_END: u32 = 0x100a;

/// Which way a binding moves its action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// A button (the key's value, 0 or 1).
    Button,
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    /// The stick's value that way: the engine's sticks are +1 right and down.
    pub(super) fn stick_value(self) -> i32 {
        match self {
            Dir::Right | Dir::Down => 1,
            Dir::Left | Dir::Up => -1,
            Dir::Button => 1,
        }
    }
}

/// Where a binding's keys are live (column 15 (route)): `[KEY:]` for one key
/// of the binding (none: every key), then with any of these contexts of the
/// title on, or (`!`) with none of them on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub key: Option<u32>,
    pub not: bool,
    pub contexts: Vec<u32>,
    /// A route by prompt: the action whose prompt on screen picks the alias
    /// (the contexts are then empty and unused).
    pub prompt: Option<u32>,
    /// A route by the player's state (`crate::playerstate`): its contexts,
    /// when there are any, must hold too.
    pub state: Option<StateRoute>,
}

/// The state part of a route (column 15 `[KEY:][!]state:NAME[;contexts]`,
/// "armed, the right button aims in the car; unarmed, it interacts").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateRoute {
    /// The name in the table (`armed`).
    pub name: &'static str,
    /// Its bit of `crate::playerstate::bits`.
    pub bit: u32,
    /// `!state:...`: the bit off.
    pub not: bool,
    /// `KEY:state:...`: only that key of the binding is routed (the
    /// binding's other key stays everywhere: the d-pad's up arrow
    /// interacts armed or not).
    pub key: Option<u32>,
}

/// The states a route can name, and their bits.
const STATE_NAMES: [(&str, u32); 1] = [("armed", crate::input_state::ARMED)];

impl Route {
    /// `[KEY:]579FFAC8`, `[KEY:]!579FFAC8`, `A,B` (hashes in hex); a state route
    /// (see [`StateRoute`]); `None` for empty or malformed.
    pub(super) fn parse(text: &str) -> Option<Route> {
        let t = text.trim();
        if t.contains("state:") {
            return Route::parse_state(t);
        }
        let (key, rest) = match t.split_once(':') {
            Some((k, c)) => (Some(parse_key(k.trim())?), c),
            None => (None, t),
        };
        let (not, contexts) = parse_contexts(rest);
        (!contexts.is_empty()).then_some(Route { key, not, contexts, prompt: None, state: None })
    }

    /// `[KEY:][!]state:NAME[;[!]HASH,HASH]`.
    fn parse_state(t: &str) -> Option<Route> {
        let at = t.find("state:")?;
        let (head, tail) = t.split_at(at);
        let (head, not) = match head.strip_suffix('!') {
            Some(h) => (h, true),
            None => (head, false),
        };
        let key = match head {
            "" => None,
            h => Some(parse_key(h.strip_suffix(':')?)?),
        };
        let rest = &tail["state:".len()..];
        let (name, contexts) = match rest.split_once(';') {
            Some((n, c)) => (n, Some(parse_contexts(c))),
            None => (rest, None),
        };
        let &(name, bit) = STATE_NAMES.iter().find(|(n, _)| *n == name.trim())?;
        let (ctx_not, contexts) = match contexts {
            Some((_, list)) if list.is_empty() => return None,
            Some(c) => c,
            None => (false, Vec::new()),
        };
        Some(Route { key: None, not: ctx_not, contexts, prompt: None, state: Some(StateRoute { name, bit, not, key }) })
    }

    /// The route of `action` by its prompt on screen.
    pub(super) fn by_prompt(action: u32) -> Route {
        Route { key: None, not: false, contexts: Vec::new(), prompt: Some(action), state: None }
    }

    /// A route by the title's contexts alone.
    pub(crate) fn is_context(&self) -> bool {
        self.prompt.is_none() && self.state.is_none()
    }

    /// Whether the route holds with these contexts on (none known: none on,
    /// so a `!` route holds and a plain one does not).
    pub(crate) fn holds(&self, on: &[u32]) -> bool {
        self.contexts.iter().any(|c| on.contains(c)) != self.not
    }

    /// A state route holds with these contexts on and the player's state
    /// `bits` (its contexts, if any, and its bit on or, `!`, off).
    pub(crate) fn holds_state(&self, on: &[u32], bits: u32) -> bool {
        let Some(s) = self.state else {
            return false;
        };
        (self.contexts.is_empty() || self.holds(on)) && ((bits & s.bit != 0) != s.not)
    }

    /// The route is for `key` (a context or state route may name one key of the binding).
    pub(crate) fn applies_to(&self, key: u32) -> bool {
        self.key.or_else(|| self.state.and_then(|s| s.key)).is_none_or(|k| k == key)
    }

    pub(crate) fn text(&self) -> String {
        if let Some(action) = self.prompt {
            return format!("prompt:{action:08X}");
        }
        let list = self.contexts.iter().map(|c| format!("{c:08X}")).collect::<Vec<_>>().join(",");
        let list = if self.not { format!("!{list}") } else { list };
        let Some(s) = self.state else {
            let key = self.key.map_or_else(String::new, |k| format!("{}:", name_of(k)));
            return format!("{key}{list}");
        };
        let key = s.key.map_or_else(String::new, |k| format!("{}:", name_of(k)));
        let not = if s.not { "!" } else { "" };
        let ctx = if self.contexts.is_empty() { String::new() } else { format!(";{list}") };
        format!("{key}{not}state:{}{ctx}", s.name)
    }
}

/// `579FFAC8`, `!579FFAC8`, `A,B`: (`!`, the hashes).
fn parse_contexts(text: &str) -> (bool, Vec<u32>) {
    let t = text.trim();
    let (not, rest) = match t.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, t),
    };
    (not, rest.split(',').filter_map(|h| u32::from_str_radix(h.trim(), 16).ok()).collect())
}

/// One binding: an action (or a direction of an axis action) and two keys.
#[derive(Clone, Debug)]
pub struct Binding {
    /// The group it shows under (the context: `OnFoot`, `FrontendMenu`...).
    pub group: String,
    /// `INPUT_JUMP`, `INPUT_MOVE_UD:UP`, `0x1234ABCD`.
    pub id: String,
    /// `INPUT_JUMP` or `0x1234ABCD` (no name).
    pub action: String,
    /// The joaat of the lower-case name: what the control data holds.
    pub action_hash: u32,
    pub dir: Dir,
    /// The stick (`PAD_LX`...) of a direction, 0 for a button.
    pub axis: u32,
    /// Its flags in the default table (used while the title's are not known).
    pub default_flags: u8,
    /// The pad source in the title's data (`PAD_RDOWN`, `PAD_LY/2`).
    pub pad: String,
    /// Where the action is on (the groups of the table).
    pub contexts: Vec<String>,
    /// `title`, `classic`, `pcref`, `stick`, `role`, `-`.
    pub origin: String,
    pub note: String,
    /// The key follows the default PC layout (two such bindings on one key is what the default PC layout does):
    /// every key of the binding is the default PC layout's.
    pub pcref_like: bool,
    /// Where each key (slot order) comes from (column 9):
    /// `r` the default PC layout gives the action this key, `g` the classic PC layout's list does, `b`
    /// both, `0` another source. Two bindings share a key without a conflict
    /// only when it comes from the same layout in both (measured: the classic
    /// layout's F to enter and the default PC layout's F of the melee attack punched the car).
    pub key_from: [u8; 2],
    /// The title's contexts that have the action as their own (hash): two
    /// bindings are on together only if they share one.
    pub own_contexts: Vec<u32>,
    /// The pad sources of the action in the reference sets (hash of the
    /// mapping's source): "same pad button" only between bindings that
    /// share one of them.
    pub sources: Vec<u32>,
    /// The pad's digital buttons of all the action's sources, no axes
    /// (`botoes`, 14th column, optional): two bindings sharing one are the
    /// same pad button (the LB fires `TAB_LEFT` and `TAB_LEFT_ALT`).
    pub buttons: Vec<String>,
    /// The route of the binding's keys (column 15 (route)); `None`: everywhere.
    pub route: Option<Route>,
    /// The route by prompt (column 16 (route by prompt), `KEY:MARKER`): that key's
    /// slot goes only by the action's prompt on screen with the marker.
    pub prompt_route: Option<(u32, String)>,
    /// A SHARED route by prompt (column 16 `+KEY:MARKER`): with the prompt on
    /// screen the key goes only to this action, as any route by prompt; without
    /// it the slot stays on its key (and its context route) as if unrouted.
    pub prompt_shared: bool,
    /// The text the title drew with the action in a prompt (12th column): the display name of an action
    /// without an `INPUT_*` name; empty if none.
    pub prompt_name: String,
    /// The display label of an action without a name and without a prompt text
    /// (13th column).
    /// Display order: `prompt_name`, the `INPUT_*` name, then this.
    pub label: String,
    /// The table's keys and the keys in use (after the user's file).
    pub defaults: [Option<u32>; 2],
    pub keys: [Option<u32>; 2],
}

impl Binding {
    pub(super) fn differs(&self) -> bool {
        self.keys != self.defaults
    }
}

pub(super) fn parse_default(text: &str) -> (Vec<Binding>, Vec<String>) {
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 8 {
            bad.push(format!("line {}: {} columns", n + 1, f.len()));
            continue;
        }
        let id = f[1].trim();
        let (action, dir) = match id.split_once(':') {
            Some((a, "UP")) => (a, Dir::Up),
            Some((a, "DOWN")) => (a, Dir::Down),
            Some((a, "LEFT")) => (a, Dir::Left),
            Some((a, "RIGHT")) => (a, Dir::Right),
            Some(_) => {
                bad.push(format!("line {}: id {id}", n + 1));
                continue;
            }
            None => (id, Dir::Button),
        };
        let action_hash = match action.strip_prefix("0x") {
            Some(hex) => match u32::from_str_radix(hex, 16) {
                Ok(h) => h,
                Err(_) => {
                    bad.push(format!("line {}: hash {action}", n + 1));
                    continue;
                }
            },
            None => joaat(action),
        };
        let pad = f[5].trim().to_owned();
        let (axis, default_flags) = match pad.split_once('/') {
            Some((a, fl)) => (inputnames::param_by_name(a).unwrap_or(0), fl.parse::<u8>().unwrap_or(2)),
            None => (0, 0),
        };
        if dir != Dir::Button && !(0x3010..=0x3013).contains(&axis) {
            bad.push(format!("line {}: {id} has no stick ({pad})", n + 1));
            continue;
        }
        let mut key = |s: &str| -> Option<u32> {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            let k = parse_key(s).filter(|&k| is_bindable(k));
            if k.is_none() {
                bad.push(format!("line {}: key {s}", n + 1));
            }
            k
        };
        let defaults = [key(f[2]), key(f[3])];
        out.push(Binding {
            group: f[0].trim().to_owned(),
            id: id.to_owned(),
            action: action.to_owned(),
            action_hash,
            dir,
            axis: if dir == Dir::Button { 0 } else { axis },
            default_flags,
            pad,
            contexts: f[6].split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect(),
            origin: f[4].trim().to_owned(),
            note: f[7].trim().to_owned(),
            pcref_like: f.get(8).is_some_and(|v| {
                let v = v.trim();
                v == "1" || (!v.is_empty() && v.bytes().all(|c| c == b'r' || c == b'b'))
            }),
            key_from: f.get(8).map_or([b'0'; 2], |v| {
                let v = v.trim().as_bytes();
                if v == b"1" {
                    [b'r'; 2]
                } else {
                    [v.first().copied().unwrap_or(b'0'), v.get(1).copied().unwrap_or(b'0')]
                }
            }),
            own_contexts: f
                .get(9)
                .map(|v| v.split(',').filter_map(|h| u32::from_str_radix(h.trim(), 16).ok()).collect())
                .unwrap_or_default(),
            prompt_name: f.get(11).map(|v| v.trim().to_owned()).unwrap_or_default(),
            label: f.get(12).map(|v| v.trim().to_owned()).unwrap_or_default(),
            sources: f
                .get(10)
                .map(|v| v.split(',').filter_map(|h| u32::from_str_radix(h.trim(), 16).ok()).collect())
                .unwrap_or_default(),
            buttons: f
                .get(13)
                .map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect())
                .unwrap_or_default(),
            route: f.get(14).and_then(|v| Route::parse(v)),
            prompt_route: f.get(15).and_then(|v| {
                let (key, marker) = v.trim().split_once(':')?;
                Some((parse_key(key.strip_prefix('+').unwrap_or(key))?, marker.trim().to_owned()))
            }),
            prompt_shared: f.get(15).is_some_and(|v| v.trim().starts_with('+')),
            defaults,
            keys: defaults,
        });
    }
    (out, bad)
}

/// The name of a key, mouse button or wheel notch as the files have it.
pub(super) fn name_of(param: u32) -> String {
    if param == KEY_ESC_GAME {
        return "KEY_ESC_GAME(0xe8)".to_owned();
    }
    inputnames::first_name(param).map_or_else(|| format!("{param:#x}"), str::to_owned)
}

/// A key from a name: `KEY_SPACE`, `SPACE`, `Space`, `MOUSE_LEFT`, `W`.
pub fn parse_key(name: &str) -> Option<u32> {
    let n = name.trim();
    if n.is_empty() {
        return None;
    }
    let p = inputnames::param_by_name(n).or_else(|| inputnames::param_by_name(&format!("KEY_{n}")))?;
    (p < 0x100 || (MOUSE_FIRST..MOUSE_END).contains(&p)).then_some(p)
}

/// A key a binding can have: one a keyboard or mouse sends.
pub(super) fn is_bindable(param: u32) -> bool {
    (param < 0x100 && param != KEY_ESC_GAME && !is_alias(param)) || (MOUSE_FIRST..MOUSE_END).contains(&param)
}
