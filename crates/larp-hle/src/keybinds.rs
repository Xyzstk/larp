//! What a key page does with the player's keys: waiting for one, placing it,
//! asking when another action has it, and going back to the defaults.
//!
//! Pure logic over [`Binds`], so that it runs without the title and without
//! the live key table: a change is worked out as a list of [`Edit`]s, the
//! conflicts are asked for *with* those edits, and the table changes only
//! once the player agreed. The mapper can therefore never pick up a key that
//! was only being tried.

use std::time::{Duration, Instant};

/// The two keys of a binding, as input parameters (`crate::inputnames`): a
/// virtual key below 0x100, or a mouse button or wheel notch from 0x1000.
pub type Keys = [Option<u32>; 2];

pub const BACKSPACE: u32 = 0x08;
pub const ESCAPE: u32 = 0x1b;
pub const DELETE: u32 = 0x2e;
/// Opens and closes this menu, whatever the title does with it.
const MENU_KEY: u32 = 0x79;

/// How long a press may take before the page stops waiting.
const WAIT: Duration = Duration::from_secs(30);
/// A key held for this long since before the page began to wait is taken for
/// stuck, and the page listens to the others.
const STUCK_AFTER: Duration = Duration::from_millis(800);

/// One binding's new keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub id: String,
    pub keys: Keys,
}

/// The key table, as far as a page needs it.
pub trait Binds {
    fn keys(&self, id: &str) -> Option<Keys>;
    fn defaults(&self, id: &str) -> Option<Keys>;
    /// The pairs of bindings that would share a key where both are in use,
    /// once `edits` are in. The table itself does not change.
    fn conflicts(&self, edits: &[Edit]) -> Vec<[String; 2]>;
}

/// Why a key cannot be given to a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not a key the title's input knows, or one the page keeps for itself.
    Key,
    /// The row names no binding of the table.
    Row,
}

/// A change worked out but not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The row's own bindings.
    pub edits: Vec<Edit>,
    /// The key asked for; of default keys coming back, those others have.
    pub keys: Vec<u32>,
    /// The bindings that have such a key where the row's are in use too, sorted.
    pub taken_from: Vec<String>,
}

impl Change {
    /// The edits that also take the keys away from the bindings that had them.
    pub fn taking_over(mut self, table: &impl Binds) -> Vec<Edit> {
        for id in &self.taken_from {
            if let Some(keys) = table.keys(id) {
                let keys = keys.map(|k| k.filter(|k| !self.keys.contains(k)));
                self.edits.push(Edit { id: id.clone(), keys });
            }
        }
        self.edits
    }
}

/// The input parameter of a key code as the menu gets it: Windows' virtual
/// keys, with the wheel under 0x07 and 0x0a as `mouse::vk_name` has it. A
/// modifier without a side is the left one, the one the title has.
pub fn param_of(vk: u8) -> Option<u32> {
    Some(match vk {
        0x01 => 0x1000,
        0x02 => 0x1001,
        0x04 => 0x1002,
        0x05 => 0x1003,
        0x06 => 0x1004,
        0x07 => 0x1008,
        0x0a => 0x1009,
        0x10 => 0xa0,
        0x11 => 0xa2,
        0x12 => 0xa4,
        0x00 | 0x03 | 0xff => return None,
        vk => u32::from(vk),
    })
}

/// The way back from [`param_of`], for the key's name.
pub fn vk_of(param: u32) -> Option<u8> {
    Some(match param {
        0x1000 => 0x01,
        0x1001 => 0x02,
        0x1002 => 0x04,
        0x1003 => 0x05,
        0x1004 => 0x06,
        0x1008 => 0x07,
        0x1009 => 0x0a,
        param => u8::try_from(param).ok()?,
    })
}

/// `key` in `slot`. A binding has a key once: when the other slot has it, the
/// two change places.
fn with_key(keys: Keys, slot: usize, key: u32) -> Keys {
    let mut out = keys;
    if keys[1 - slot] == Some(key) {
        out[1 - slot] = keys[slot];
    }
    out[slot] = Some(key);
    out
}

/// The bindings of a row that the table has, or [`Refused::Row`].
fn known<'a>(table: &impl Binds, ids: &[&'a str]) -> Result<Vec<(&'a str, Keys)>, Refused> {
    let known: Vec<_> = ids.iter().filter_map(|&id| Some((id, table.keys(id)?))).collect();
    if known.is_empty() { Err(Refused::Row) } else { Ok(known) }
}

/// Works out `key` in `slot` (0 or 1) of a row standing for the bindings
/// `ids`. Nothing changes until the edits are written.
pub fn assign(table: &impl Binds, ids: &[&str], slot: usize, key: u32) -> Result<Change, Refused> {
    let slot = slot.min(1);
    let known = known(table, ids)?;
    if matches!(key, BACKSPACE | DELETE | MENU_KEY) {
        return Err(Refused::Key);
    }
    let edits: Vec<Edit> =
        known.iter().map(|&(id, keys)| Edit { id: id.to_owned(), keys: with_key(keys, slot, key) }).collect();
    let taken_from = taken_from(table, ids, &edits, &[key]);
    Ok(Change { edits, keys: vec![key], taken_from })
}

/// The bindings outside `ids` that have one of `keys` where the row's are in
/// use too, once `edits` are in.
fn taken_from(table: &impl Binds, ids: &[&str], edits: &[Edit], keys: &[u32]) -> Vec<String> {
    let mut taken_from: Vec<String> = table
        .conflicts(edits)
        .into_iter()
        .filter_map(|[a, b]| match (ids.contains(&a.as_str()), ids.contains(&b.as_str())) {
            (true, false) => Some(b),
            (false, true) => Some(a),
            _ => None,
        })
        // A conflict on a key the row had already was there before.
        .filter(|id| has_one_of(table, id, keys))
        .collect();
    taken_from.sort_unstable();
    taken_from.dedup();
    taken_from
}

fn has_one_of(table: &impl Binds, id: &str, keys: &[u32]) -> bool {
    table.keys(id).is_some_and(|has| has.iter().flatten().any(|k| keys.contains(k)))
}

/// The edits that leave `slot` of the row empty.
pub fn clear(table: &impl Binds, ids: &[&str], slot: usize) -> Result<Vec<Edit>, Refused> {
    let known = known(table, ids)?;
    Ok(known
        .into_iter()
        .map(|(id, mut keys)| {
            keys[slot.min(1)] = None;
            Edit { id: id.to_owned(), keys }
        })
        .collect())
}

/// The edits that put the row's default keys back, only where they differ.
pub fn restore(table: &impl Binds, ids: &[&str]) -> Vec<Edit> {
    ids.iter()
        .filter_map(|&id| {
            let defaults = table.defaults(id)?;
            (table.keys(id)? != defaults).then(|| Edit { id: id.to_owned(), keys: defaults })
        })
        .collect()
}

/// [`restore`] with what stands in its way: another action may have got a
/// default key of the row meanwhile.
pub fn restoring(table: &impl Binds, ids: &[&str]) -> Change {
    let edits = restore(table, ids);
    let coming_back = |e: &Edit| {
        let has = table.keys(&e.id).unwrap_or_default();
        e.keys.into_iter().flatten().filter(move |&k| !has.contains(&Some(k)))
    };
    let mut keys: Vec<u32> = edits.iter().flat_map(coming_back).collect();
    keys.sort_unstable();
    keys.dedup();
    let taken_from = taken_from(table, ids, &edits, &keys);
    keys.retain(|&k| taken_from.iter().any(|id| has_one_of(table, id, &[k])));
    Change { edits, keys, taken_from }
}

/// Whether Esc is a key of the row by default. Only there it can be bound:
/// everywhere else it is the way out of the page.
fn has_escape(table: &impl Binds, ids: &[&str]) -> bool {
    ids.iter().filter_map(|id| table.defaults(id)).any(|keys| keys.contains(&Some(ESCAPE)))
}

/// What the wait for a key came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    Key(u32),
    /// Delete: the slot empty.
    Clear,
    /// Backspace: the row's defaults.
    Restore,
    /// Esc, the pad's way back, no key in time, or the window lost the focus.
    Cancelled,
}

/// What is held at one poll of the menu.
#[derive(Clone, Copy, Debug)]
pub struct Held<'a> {
    /// The keyboard's virtual keys.
    pub keys: &'a [u8],
    /// A mouse button or wheel notch since the last poll.
    pub clicked: Option<u8>,
    /// The pad button that confirms is down.
    pub confirm: bool,
    /// The pad button that goes back is down.
    pub back: bool,
    pub focused: bool,
}

/// Waiting for the key of a row's slot.
#[derive(Clone, Debug)]
pub struct Wait {
    since: Instant,
    /// The keys held since before the wait began; not listened to until they
    /// come up. `None` before the first poll.
    before: Option<Vec<u8>>,
    armed: bool,
    /// The pad's way back was seen up: a press of it is a new one.
    back_up: bool,
    escape: bool,
}

impl Wait {
    pub fn new(table: &impl Binds, ids: &[&str], now: Instant) -> Self {
        Self { since: now, before: None, armed: false, back_up: false, escape: has_escape(table, ids) }
    }

    /// One poll. `None`: still waiting.
    pub fn poll(&mut self, held: Held, now: Instant) -> Option<Heard> {
        if !held.focused || now.duration_since(self.since) >= WAIT {
            return Some(Heard::Cancelled);
        }
        if held.back && self.back_up {
            return Some(Heard::Cancelled);
        }
        self.back_up |= !held.back;
        let before = self.before.get_or_insert_with(|| held.keys.to_vec());
        before.retain(|vk| held.keys.contains(vk));
        let fresh: Vec<u8> = held.keys.iter().copied().filter(|vk| !before.contains(vk)).collect();
        if !self.armed {
            // The press that began the wait is still down: a click or a
            // notch now belongs to it.
            self.armed = (before.is_empty() && !held.confirm) || now.duration_since(self.since) >= STUCK_AFTER;
            if !fresh.contains(&0x1b) {
                return None;
            }
        }
        if fresh.contains(&0x1b) && !self.escape {
            return Some(Heard::Cancelled);
        }
        // A key together with a modifier is the key; a modifier's own side
        // before its general code.
        let general = |vk: &u8| matches!(vk, 0x10..=0x12);
        let modifier = |vk: &u8| general(vk) || matches!(vk, 0xa0..=0xa5);
        let vk = held
            .clicked
            .or_else(|| fresh.iter().copied().find(|vk| !modifier(vk)))
            .or_else(|| fresh.iter().copied().find(|vk| !general(vk)))
            .or_else(|| fresh.first().copied())?;
        Some(match param_of(vk)? {
            DELETE => Heard::Clear,
            BACKSPACE => Heard::Restore,
            key => Heard::Key(key),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const W: u32 = 0x57;
    const E: u32 = 0x45;
    const F: u32 = 0x46;

    /// A table of bindings with the scene each is used in: two of one scene
    /// that share a key are in conflict.
    struct Fake(BTreeMap<&'static str, (u8, Keys, Keys)>);

    impl Fake {
        fn new() -> Self {
            Self(BTreeMap::from([
                ("walk", (1, [Some(W), None], [Some(W), None])),
                ("walk_only", (1, [Some(W), None], [Some(W), None])),
                ("enter", (1, [Some(F), None], [Some(F), None])),
                ("use", (1, [Some(E), Some(F)], [Some(E), None])),
                ("horn", (2, [Some(E), None], [Some(E), None])),
                ("pause", (3, [Some(ESCAPE), None], [Some(ESCAPE), None])),
            ]))
        }

        fn write(&mut self, edits: &[Edit]) {
            for e in edits {
                self.0.get_mut(e.id.as_str()).unwrap().1 = e.keys;
            }
        }
    }

    impl Binds for Fake {
        fn keys(&self, id: &str) -> Option<Keys> {
            self.0.get(id).map(|b| b.1)
        }
        fn defaults(&self, id: &str) -> Option<Keys> {
            self.0.get(id).map(|b| b.2)
        }
        fn conflicts(&self, edits: &[Edit]) -> Vec<[String; 2]> {
            let keys = |id: &str| edits.iter().find(|e| e.id == id).map_or(self.0[id].1, |e| e.keys);
            let ids: Vec<&str> = self.0.keys().copied().collect();
            let mut out = Vec::new();
            for (i, a) in ids.iter().enumerate() {
                for b in &ids[i + 1..] {
                    let shared = keys(a).iter().flatten().any(|k| keys(b).contains(&Some(*k)));
                    if self.0[a].0 == self.0[b].0 && shared {
                        out.push([(*a).to_owned(), (*b).to_owned()]);
                    }
                }
            }
            out
        }
    }

    #[test]
    fn a_key_goes_to_every_binding_of_the_row() {
        let table = Fake::new();
        let change = assign(&table, &["walk", "walk_only"], 0, 0x49).unwrap();
        assert!(change.taken_from.is_empty(), "the row's own bindings share the key: {change:?}");
        assert_eq!(change.edits.len(), 2);
        assert!(change.edits.iter().all(|e| e.keys == [Some(0x49), None]));
    }

    #[test]
    fn a_conflict_is_asked_about_and_the_table_stays_as_it_was() {
        let mut table = Fake::new();
        let change = assign(&table, &["walk"], 1, F).unwrap();
        assert_eq!(change.taken_from, ["enter", "use"]);
        assert_eq!(table.keys("walk"), Some([Some(W), None]), "nothing changed before the answer");
        let edits = change.taking_over(&table);
        table.write(&edits);
        assert_eq!(table.keys("walk"), Some([Some(W), Some(F)]));
        assert_eq!(table.keys("enter"), Some([None, None]));
        assert_eq!(table.keys("use"), Some([Some(E), None]), "its other key stays");
    }

    #[test]
    fn neither_another_scene_nor_an_old_conflict_is_asked_about() {
        let table = Fake::new();
        // `horn` has E in a scene of its own.
        assert_eq!(assign(&table, &["walk"], 0, E).unwrap().taken_from, ["use"]);
        // `enter` and `use` share F already; a new first key is no news.
        assert!(assign(&table, &["use"], 0, 0x49).unwrap().taken_from.is_empty());
    }

    #[test]
    fn a_binding_has_a_key_once() {
        assert_eq!(with_key([Some(E), Some(F)], 0, F), [Some(F), Some(E)]);
        assert_eq!(with_key([Some(E), None], 1, E), [None, Some(E)]);
        assert_eq!(with_key([Some(E), Some(F)], 0, E), [Some(E), Some(F)]);
    }

    #[test]
    fn keys_the_page_needs_and_unknown_rows_are_refused() {
        let table = Fake::new();
        for key in [DELETE, BACKSPACE, MENU_KEY] {
            assert_eq!(assign(&table, &["walk"], 0, key), Err(Refused::Key));
        }
        assert_eq!(assign(&table, &["nothing"], 0, W), Err(Refused::Row));
        assert_eq!(clear(&table, &["nothing"], 0), Err(Refused::Row));
        assert!(assign(&table, &["walk"], 0, 0x78).is_ok());
    }

    #[test]
    fn restoring_edits_only_what_differs() {
        let mut table = Fake::new();
        assert_eq!(restore(&table, &["use", "horn"]), [Edit { id: "use".into(), keys: [Some(E), None] }]);
        let cleared = clear(&table, &["walk", "walk_only"], 0).unwrap();
        table.write(&cleared);
        assert_eq!(table.keys("walk"), Some([None, None]));
        assert_eq!(restore(&table, &["walk", "walk_only"]).len(), 2);
    }

    /// Its default key was given to another action of the same scene.
    #[test]
    fn restoring_a_key_another_action_got_is_a_question_too() {
        let mut table = Fake::new();
        table.write(&assign(&table, &["walk", "walk_only"], 0, 0x49).unwrap().edits);
        assert!(restoring(&table, &["walk", "walk_only"]).taken_from.is_empty(), "W is free");
        table.write(&assign(&table, &["enter"], 1, W).unwrap().edits);
        let change = restoring(&table, &["walk", "walk_only"]);
        assert_eq!((change.keys.as_slice(), change.taken_from.as_slice()), (&[W][..], &["enter".to_owned()][..]));
        table.write(&change.taking_over(&table));
        assert_eq!(table.keys("walk"), Some([Some(W), None]));
        assert_eq!(table.keys("enter"), Some([Some(F), None]), "its other key stays");
        // Nothing comes back here: `use` only loses F, which `enter` has.
        assert!(restoring(&table, &["use"]).taken_from.is_empty());
    }

    #[test]
    fn key_codes_go_both_ways() {
        for vk in [0x01, 0x02, 0x04, 0x05, 0x06, 0x07, 0x0a, 0x41, 0x70, 0xa1, 0xba] {
            assert_eq!(param_of(vk).and_then(vk_of), Some(vk), "{vk:#x}");
        }
        assert_eq!(param_of(0x10), Some(0xa0));
        assert_eq!(param_of(0), None);
        assert_eq!(vk_of(0x3000), None, "a pad button has no key code");
    }

    fn held(keys: &[u8]) -> Held<'_> {
        Held { keys, clicked: None, confirm: false, back: false, focused: true }
    }

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn the_press_that_began_the_wait_is_not_the_answer() {
        let t = Instant::now();
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        let click = |confirm| Held { clicked: Some(0x01), confirm, ..held(&[]) };
        assert_eq!(wait.poll(held(&[0x0d]), t), None);
        assert_eq!(wait.poll(held(&[0x0d]), after(t, 20)), None);
        assert_eq!(wait.poll(click(true), after(t, 40)), None);
        assert_eq!(wait.poll(held(&[]), after(t, 60)), None);
        assert_eq!(wait.poll(held(&[0x0d]), after(t, 80)), Some(Heard::Key(0x0d)), "Enter pressed anew counts");
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        assert_eq!(wait.poll(held(&[]), t), None);
        assert_eq!(wait.poll(click(false), after(t, 20)), Some(Heard::Key(0x1000)));
    }

    #[test]
    fn a_stuck_key_does_not_block_the_page() {
        let t = Instant::now();
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        assert_eq!(wait.poll(held(&[0x41]), t), None);
        assert_eq!(wait.poll(held(&[0x41, 0x42]), after(t, 100)), None);
        assert_eq!(wait.poll(held(&[0x41]), after(t, 900)), None, "the stuck key itself is not taken");
        assert_eq!(wait.poll(held(&[0x41, 0x42]), after(t, 1000)), Some(Heard::Key(0x42)));
    }

    #[test]
    fn a_lost_focus_and_a_long_silence_end_the_wait() {
        let t = Instant::now();
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        assert_eq!(wait.poll(held(&[]), t), None);
        assert_eq!(wait.poll(Held { focused: false, ..held(&[0x41]) }, after(t, 50)), Some(Heard::Cancelled));
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        assert_eq!(wait.poll(held(&[]), after(t, 29_000)), None);
        assert_eq!(wait.poll(held(&[]), after(t, 30_000)), Some(Heard::Cancelled));
    }

    #[test]
    fn escape_leaves_unless_the_row_has_it_by_default() {
        let t = Instant::now();
        let press = |ids: &[&str]| {
            let mut wait = Wait::new(&Fake::new(), ids, t);
            assert_eq!(wait.poll(held(&[]), t), None);
            wait.poll(held(&[0x1b]), after(t, 20))
        };
        assert_eq!(press(&["walk"]), Some(Heard::Cancelled));
        assert_eq!(press(&["pause"]), Some(Heard::Key(ESCAPE)));
    }

    #[test]
    fn the_pads_way_back_leaves_the_wait() {
        let t = Instant::now();
        let back = Held { back: true, ..held(&[]) };
        // Also where Esc is a key like any other.
        for ids in [["walk"], ["pause"]] {
            let mut wait = Wait::new(&Fake::new(), &ids, t);
            assert_eq!(wait.poll(held(&[]), t), None);
            assert_eq!(wait.poll(back, after(t, 20)), Some(Heard::Cancelled));
        }
        let mut wait = Wait::new(&Fake::new(), &["walk"], t);
        assert_eq!(wait.poll(back, t), None, "down since before the wait");
        assert_eq!(wait.poll(back, after(t, 20)), None);
        assert_eq!(wait.poll(held(&[]), after(t, 40)), None);
        assert_eq!(wait.poll(back, after(t, 60)), Some(Heard::Cancelled));
    }

    #[test]
    fn delete_backspace_and_modifiers() {
        let t = Instant::now();
        let press = |keys: &[u8]| {
            let mut wait = Wait::new(&Fake::new(), &["walk"], t);
            assert_eq!(wait.poll(held(&[]), t), None);
            wait.poll(held(keys), after(t, 20))
        };
        assert_eq!(press(&[0x2e]), Some(Heard::Clear));
        assert_eq!(press(&[0x08]), Some(Heard::Restore));
        assert_eq!(press(&[0x10, 0xa1]), Some(Heard::Key(0xa1)), "the side is kept");
        assert_eq!(press(&[0x11]), Some(Heard::Key(0xa2)));
        assert_eq!(press(&[0x10, 0xa0, 0x4b]), Some(Heard::Key(0x4b)));
    }
}
