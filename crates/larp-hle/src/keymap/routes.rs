//! Where a key goes: the routes of a key table, worked out from its
//! bindings alone.
//!
//! The title's mapper knows a key by its number only, so a key that does
//! different things in different places reaches it under different numbers.
//! Each (key, route) of the table gets one of [`ALIAS_CODES`]: the routed
//! binding is mapped on the alias, an unrouted binding of that key on the key
//! and on its context aliases. At a press [`Routes::param`] picks the number;
//! the release uses the same one (`crate::nativekbm`).
//!
//! A [`Routes`] belongs to one set of bindings and is never changed: the one
//! in use is that of the keys the mapper has, whatever the player edits.

use std::collections::HashMap;

use super::prompts::{PromptRule, parse_prompt_rule};
use super::table::{Binding, KEY_ESC_GAME, KEY_ESCAPE, Route, name_of};
use crate::namehash::joaat;

/// The numbers the routes use: virtual keys Windows gives to no key
/// (unassigned, undefined, reserved, OEM and legacy codes of no PC layout).
/// No keyboard sends them and the title's key table names none of them.
pub(crate) const ALIAS_CODES: [u32; 38] = [
    0x97, 0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9D, 0x9E, 0x9F, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x0E, 0x0F, 0x5E,
    0xB8, 0xB9, 0xE0, 0xFC, 0xE9, 0xEA, 0xEB, 0xEC, 0xED, 0xEE, 0xEF, 0xE3, 0xE4, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB,
];

/// The pause actions: Esc on them is "only outside the menus".
const PAUSE_ACTIONS: [u32; 2] = [joaat("INPUT_FRONTEND_PAUSE"), joaat("INPUT_FRONTEND_PAUSE_ALTERNATE")];

const BUTTONS: std::ops::Range<u32> = 0x1000..0x1005;
const WHEEL: std::ops::Range<u32> = 0x1008..0x100a;

/// `param` is one of the aliases.
pub(crate) fn is_alias(param: u32) -> bool {
    ALIAS_CODES.contains(&param)
}

/// A key, button or notch that can have routes: not the mouse's axes, and
/// not Esc, which has a rule of its own.
pub(super) fn routable(key: u32) -> bool {
    (key < 0x100 || BUTTONS.contains(&key) || WHEEL.contains(&key))
        && key != KEY_ESCAPE
        && key != KEY_ESC_GAME
        && !is_alias(key)
}

/// The stick of a pad source (`PAD_RY/0` -> `PAD_RY`), `None` for a button.
fn stick_base(pad: &str) -> Option<&str> {
    let base = pad.split('/').next()?;
    matches!(base, "PAD_LX" | "PAD_LY" | "PAD_RX" | "PAD_RY").then_some(base)
}

/// Each routed action of an alias, with the action's own contexts.
type Owners = Vec<(u32, Vec<u32>)>;

/// The routes of one set of bindings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Routes {
    /// (key, route, alias), in the table's order.
    aliases: Vec<(u32, Route, u32)>,
    /// The actions each context alias carries by their route.
    owners: HashMap<u32, Owners>,
    /// The aliases of the shared prompt routes on a stick, by key and stick:
    /// an unrouted half of the same stick on that key goes on them too, as
    /// the pad moves both.
    sticks: HashMap<(u32, String), Vec<u32>>,
    prompts: HashMap<u32, PromptRule>,
    /// Routes that found no alias left: their keys go as themselves.
    left_out: usize,
}

impl Routes {
    /// The routes of `bindings`.
    pub(crate) fn of(bindings: &[Binding]) -> Self {
        let mut out = Self::default();
        for b in bindings {
            if let Some(r) = &b.route {
                for &k in b.keys.iter().flatten().filter(|&&k| r.applies_to(k)) {
                    let Some(alias) = out.give(k, r) else { continue };
                    if r.is_context() {
                        let list = out.owners.entry(alias).or_default();
                        if !list.iter().any(|(a, _)| *a == b.action_hash) {
                            list.push((b.action_hash, b.own_contexts.clone()));
                        }
                    }
                }
            }
            let Some((key, rule)) = &b.prompt_route else { continue };
            let rule = parse_prompt_rule(rule);
            out.prompts.insert(b.action_hash, rule);
            // The rule is for the table's key: a binding the player moved
            // away from it has no use for an alias.
            if !b.keys.contains(&Some(*key)) {
                continue;
            }
            if let (Some(alias), true, Some(base)) =
                (out.give(*key, &Route::by_prompt(b.action_hash)), b.prompt_shared, stick_base(&b.pad))
            {
                let list = out.sticks.entry((*key, base.to_owned())).or_default();
                if !list.contains(&alias) {
                    list.push(alias);
                }
            }
        }
        out
    }

    fn give(&mut self, key: u32, route: &Route) -> Option<u32> {
        if !routable(key) {
            return None;
        }
        if let Some(alias) = self.alias(key, route) {
            return Some(alias);
        }
        let Some(&alias) = ALIAS_CODES.get(self.aliases.len()) else {
            self.left_out += 1;
            return None;
        };
        self.aliases.push((key, route.clone(), alias));
        Some(alias)
    }

    fn alias(&self, key: u32, route: &Route) -> Option<u32> {
        self.aliases.iter().find(|(k, r, _)| *k == key && r == route).map(|&(_, _, a)| a)
    }

    /// Routes that found no alias left.
    pub(crate) fn left_out(&self) -> usize {
        self.left_out
    }

    /// The aliases of a key with their routes; the first that holds wins.
    pub(crate) fn aliases_of(&self, key: u32) -> impl Iterator<Item = (u32, &Route)> {
        self.aliases.iter().filter(move |(k, _, _)| *k == key).map(|(_, r, a)| (*a, r))
    }

    /// The key an alias stands for.
    pub(crate) fn alias_key(&self, param: u32) -> Option<u32> {
        self.aliases.iter().find(|(_, _, a)| *a == param).map(|&(k, _, _)| k)
    }

    /// Some route has this key.
    pub(crate) fn has(&self, key: u32) -> bool {
        self.aliases.iter().any(|(k, _, _)| *k == key)
    }

    /// The rule of the action's route by prompt.
    pub(crate) fn rule(&self, action: u32) -> Option<&PromptRule> {
        self.prompts.get(&action)
    }

    /// The alias of the action's route by prompt.
    pub(crate) fn prompt_alias(&self, action: u32) -> Option<u32> {
        self.aliases.iter().find(|(_, r, _)| r.prompt == Some(action)).map(|&(_, _, a)| a)
    }

    /// The name of a parameter as it reaches the mapper, for logs.
    pub(crate) fn name(&self, param: u32) -> String {
        match self.aliases.iter().find(|(_, _, a)| *a == param) {
            Some((key, route, _)) => format!("{}@{}({param:#x})", name_of(*key), route.text()),
            None => name_of(param),
        }
    }

    /// The number a press of `key` goes to the mapper as, with the contexts
    /// `on` (newest first), the actions whose prompt is on screen (`shown`)
    /// and the player's state `bits`:
    ///
    /// 1. the first state route that holds (armed always aims);
    /// 2. the only prompt route whose prompt is on screen; of several, the
    ///    only one that lasts with its interaction; else none;
    /// 3. the first context route that holds, unless a context on top owns an
    ///    action only a base context keeps off ([`Self::overlay`]);
    /// 4. the key itself.
    pub(crate) fn param(&self, key: u32, on: &[u32], shown: &[u32], bits: u32) -> u32 {
        if let Some((alias, _)) = self.aliases_of(key).find(|(_, r)| r.holds_state(on, bits)) {
            return alias;
        }
        let shown: Vec<(u32, u32)> =
            self.aliases_of(key).filter_map(|(a, r)| r.prompt.filter(|p| shown.contains(p)).map(|p| (a, p))).collect();
        let lasting: Vec<(u32, u32)> =
            shown.iter().copied().filter(|&(_, p)| self.rule(p).is_some_and(PromptRule::lasts)).collect();
        match (shown.as_slice(), lasting.as_slice()) {
            (&[(alias, _)], _) | (_, &[(alias, _)]) => return alias,
            _ => {}
        }
        let chosen =
            self.aliases_of(key).filter(|(_, r)| r.is_context()).find(|(_, r)| r.holds(on)).map_or(key, |(a, _)| a);
        self.overlay(key, chosen, on).unwrap_or(chosen)
    }

    /// A context on top wins over a base context's route: the title puts a
    /// context (not one of the group `MAIN`: on foot, in a vehicle) on top of
    /// the base one, and it owns an action whose route is `!` only of base
    /// contexts. The route fails only because of the base context, but the
    /// action is live there and the title draws its key. The alias is that
    /// action's when exactly one is, and when the alias the routes chose
    /// carries nothing of a context on top itself. A route that names the
    /// contexts it wants is a choice of the table and is not overridden.
    fn overlay(&self, key: u32, chosen: u32, on: &[u32]) -> Option<u32> {
        let main = crate::inputrules::is_main;
        let owned = |alias: u32| {
            self.owners
                .get(&alias)
                .is_some_and(|list| on.iter().any(|c| !main(*c) && list.iter().any(|(_, own)| own.contains(c))))
        };
        if on.iter().all(|&c| main(c)) || owned(chosen) {
            return None;
        }
        let mut found = self
            .aliases_of(key)
            .filter(|(_, r)| r.is_context() && r.not && r.contexts.iter().all(|&c| main(c)) && !r.holds(on))
            .map(|(a, _)| a)
            .filter(|&a| owned(a));
        found.next().filter(|_| found.next().is_none())
    }

    /// The alias of a binding's key routed by prompt: only that action is on it.
    fn prompt_param(&self, b: &Binding, key: u32) -> Option<u32> {
        b.prompt_route.as_ref().filter(|(k, _)| *k == key)?;
        self.alias(key, &Route::by_prompt(b.action_hash))
    }

    fn context_param(&self, b: &Binding, key: u32) -> Option<u32> {
        b.route.as_ref().filter(|r| r.applies_to(key)).and_then(|r| self.alias(key, r))
    }

    /// The alias a binding's key is mapped on (`None`: the key itself).
    pub(crate) fn routed_param(&self, b: &Binding, key: u32) -> Option<u32> {
        self.prompt_param(b, key).or_else(|| self.context_param(b, key))
    }

    /// The number a binding's key is mapped on first.
    pub(crate) fn slot_param(&self, b: &Binding, key: u32) -> u32 {
        if key == KEY_ESCAPE && (PAUSE_ACTIONS.contains(&b.action_hash) || b.pad == "PAD_START") {
            return KEY_ESC_GAME;
        }
        self.routed_param(b, key).unwrap_or(key)
    }

    /// Every number a binding's key is mapped on: its own and, for a key
    /// that only other bindings route, their context aliases of it.
    pub(crate) fn slot_params(&self, b: &Binding, key: u32) -> Vec<u32> {
        let mut own = self.slot_param(b, key);
        let mut out = vec![own];
        if b.prompt_shared && self.prompt_param(b, key) == Some(own) {
            // A shared rule: also where the key is without the prompt.
            own = self.context_param(b, key).unwrap_or(key);
            out.push(own);
        }
        // A prompt's or a state's alias is its action's alone. The buttons
        // keep their context routes to themselves too.
        let unrouted = b.route.as_ref().is_none_or(|r| !r.applies_to(key));
        if unrouted && (own < 0x100 || WHEEL.contains(&own)) {
            out.extend(self.aliases_of(own).filter(|(_, r)| r.is_context()).map(|(a, _)| a));
        }
        if b.prompt_route.is_none()
            && let Some(base) = stick_base(&b.pad)
            && let Some(aliases) = self.sticks.get(&(key, base.to_owned()))
        {
            for &a in aliases {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        out
    }

    /// The four aliases of the reel's prompt routes on A, D, S and W, when
    /// the table still has them all.
    pub(super) fn reel_aliases(&self) -> Option<[u8; 4]> {
        use crate::fishing_mouse::{KEYS, X, Y};
        let mut out = [0; 4];
        for (i, key) in KEYS.into_iter().enumerate() {
            let action = if i < 2 { X } else { Y };
            out[i] = u8::try_from(self.alias(key, &Route::by_prompt(action))?).ok()?;
        }
        Some(out)
    }

    /// [`Self::slot_params`], with the table's right stick of the reel on its
    /// four aliases only while the mouse drives them (`reel`).
    pub(crate) fn reel_slot_params(&self, b: &Binding, key: u32, reel: Option<[u8; 4]>) -> Vec<u32> {
        use crate::fishing_mouse::{KEYS, PAD_X, PAD_Y, pad_for};
        if let (Some(aliases), Some(pad)) = (reel, pad_for(b.action_hash))
            && let Some(i) = KEYS.iter().position(|&k| k == key)
            && b.defaults.contains(&Some(key))
            && (if i < 2 { PAD_X } else { PAD_Y }) == pad
        {
            return vec![u32::from(aliases[i])];
        }
        self.slot_params(b, key)
    }
}
