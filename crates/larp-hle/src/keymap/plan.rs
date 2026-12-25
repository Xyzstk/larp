//! What the key table puts into the title's mapper: a named source per key
//! of a binding, and a mapping `{action, sequence, source}` for each of the
//! sequences the title's own pad mapping of the action uses.

use std::collections::HashMap;
use std::sync::Arc;

use super::Live;
use super::routes::Routes;
use super::table::{Binding, Dir};
use crate::namehash::joaat;

/// The sequence of a plain press.
pub(super) const SEQ_DIRECT: u32 = 0x96d0_4da8;
/// The origin of a row that only repeats a named action of its pad button.
const MIRROR: &str = "mirror";

/// One slot of ours: its named source and compiled source, the parameter
/// and the flags.
pub(crate) struct Slot {
    pub named: u32,
    pub source: u32,
    pub param: u32,
    pub flags: u8,
}

/// What goes in: the slots (named + compiled sources) and the mappings.
pub(crate) struct Plan {
    /// The reel's four aliases, when the mouse is to drive them.
    pub reel_aliases: Option<[u8; 4]>,
    pub slots: Vec<Slot>,
    /// `{action, sequence, source}`, with the binding's index.
    pub mappings: Vec<(u32, u32, u32, usize)>,
    /// The bindings and routes it was made from: what the mapper has once
    /// the plan is in ([`super::note_in_mapper`]).
    pub(super) made_from: Arc<Live>,
}

/// The reel's aliases carry its five links and nothing else, so the mouse
/// may send values on them: a player can put another action on the same key.
pub(crate) fn reel_aliases_exclusive(plan: &Plan) -> bool {
    let Some(aliases) = plan.reel_aliases else { return false };
    if (1..aliases.len()).any(|i| aliases[..i].contains(&aliases[i])) {
        return false;
    }
    let links = crate::fishing_mouse::alias_links(aliases);
    let mut found = [false; 5];
    let params: HashMap<u32, u32> = plan.slots.iter().map(|s| (s.source, s.param)).collect();
    for (action, _, source, _) in &plan.mappings {
        let Some(&param) = params.get(source) else { return false };
        let Some(alias) = u8::try_from(param).ok().filter(|p| aliases.contains(p)) else { continue };
        let Some(i) = links.iter().position(|&link| link == (*action, alias)) else { return false };
        found[i] = true;
    }
    found.into_iter().all(|seen| seen)
}

/// The names of a slot's source; `extra`: one more parameter of the same key.
fn source_names(id: &str, slot: usize, extra: Option<u32>) -> (u32, u32) {
    let tail = extra.map_or_else(String::new, |p| format!("_{p:x}"));
    (joaat(&format!("larp_kn_{id}_{slot}{tail}")), joaat(&format!("larp_ks_{id}_{slot}{tail}")))
}

/// The flags that make a key (value 1) give what the stick gives at `dir`
/// with the pad mapping's flags `pad` (`0xee9030`: bit 0 inverts, then
/// without bit 1 `max(0, v)`).
pub(super) fn key_flags(pad: u8, dir: Dir) -> u8 {
    let v = dir.stick_value();
    let v = if pad & 1 != 0 { -v } else { v };
    let v = if pad & 2 != 0 { v } else { v.max(0) };
    match v {
        1 => 0,
        -1 => 3,
        // This way does not move the action now: the key gives 0.
        _ => 1,
    }
}

/// The plan of `live`: `sequences(action)` are the sequences of the title's
/// own mappings of the action, `stick(action, axis)` the flags of its active
/// pad mapping on that stick; `native_reel`: the mouse may drive the reel.
pub(super) fn plan_of(
    live: Arc<Live>,
    sequences: &dyn Fn(u32) -> Vec<u32>,
    stick: &dyn Fn(u32, u32) -> Option<u8>,
    native_reel: bool,
) -> Plan {
    let routes: &Routes = &live.routes;
    let reel_aliases = native_reel.then(|| routes.reel_aliases()).flatten();
    let (mut slots, mut mappings) = (Vec::new(), Vec::new());
    let mut known: HashMap<u32, Vec<u32>> = HashMap::new();
    for (i, b) in live.bindings.iter().enumerate() {
        // A slot without a key gets no mapping: the title never updates one
        // on an invalid source, and it would keep its last state for good.
        if b.keys == [None; 2] {
            continue;
        }
        let seqs = known.entry(b.action_hash).or_insert_with(|| {
            let mut s = sequences(b.action_hash);
            s.dedup();
            s
        });
        let direct = [SEQ_DIRECT];
        let seqs: &[u32] = match seqs.as_slice() {
            // A mirror counts only while its pad pair is in the active set.
            [] if b.origin == MIRROR => continue,
            [] => &direct,
            some => some,
        };
        let flags = flags_of(b, stick);
        for (slot, key) in b.keys.iter().enumerate() {
            let Some(key) = *key else { continue };
            for (n, param) in routes.reel_slot_params(b, key, reel_aliases).into_iter().enumerate() {
                let (named, source) = source_names(&b.id, slot, (n > 0).then_some(param));
                slots.push(Slot { named, source, param, flags });
                mappings.extend(seqs.iter().map(|&seq| (b.action_hash, seq, source, i)));
            }
        }
    }
    Plan { reel_aliases, slots, mappings, made_from: live }
}

fn flags_of(b: &Binding, stick: &dyn Fn(u32, u32) -> Option<u8>) -> u8 {
    if b.dir == Dir::Button { 0 } else { key_flags(stick(b.action_hash, b.axis).unwrap_or(b.default_flags), b.dir) }
}
