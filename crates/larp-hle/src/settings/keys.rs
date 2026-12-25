//! The key page of the native keyboard and mouse mode.
//!
//! In that mode the title's own actions have keys (`crate::keymap`), so the
//! "Key bindings" tab shows those instead of the rows of [`super::bindings`],
//! which belong to the direct mode. The well-known actions come first, under
//! the names the direct page has for them; every other named action of the
//! table follows, named after its identifier. Working out a change is
//! `crate::keybinds`; this file puts it into the table, the mapper and the
//! player's file.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::keybinds::{self, Binds, Edit, Keys};
use crate::keymap::{self, Binding};
use crate::modules::gameinput::mouse;

/// The well-known actions: the label of a row of [`super::bindings::ROWS`]
/// and the bindings that stand for it here. A row's bindings have the same
/// default keys (tested); the first one's keys are shown.
const KNOWN: &[(&str, &[&str])] = &[
    ("bindings.action.interact", &["INPUT_CONTEXT_Y"]),
    ("bindings.action.enter_exit", &["INPUT_ENTER", "INPUT_VEH_EXIT"]),
    ("bindings.action.pickup", &["INPUT_PICKUP"]),
    ("bindings.action.behind", &["INPUT_LOOK_BEHIND"]),
    ("bindings.action.phone", &["INPUT_PHONE"]),
    ("bindings.action.map", &["INPUT_MAP"]),
    ("bindings.action.character", &["INPUT_SHOW_SWITCH_CHARACTER", "INPUT_CHARACTER_WHEEL"]),
    ("bindings.action.forward", &["INPUT_MOVE_UD:UP", "INPUT_MOVE_UP_ONLY"]),
    ("bindings.action.backward", &["INPUT_MOVE_UD:DOWN", "INPUT_MOVE_DOWN_ONLY"]),
    ("bindings.action.left", &["INPUT_MOVE_LR:LEFT", "INPUT_MOVE_LEFT_ONLY"]),
    ("bindings.action.right", &["INPUT_MOVE_LR:RIGHT", "INPUT_MOVE_RIGHT_ONLY"]),
    ("bindings.action.sprint", &["INPUT_SPRINT"]),
    ("bindings.action.jump", &["INPUT_JUMP"]),
    ("bindings.action.crouch", &["INPUT_DUCK"]),
    ("bindings.action.attack", &["INPUT_ATTACK"]),
    ("bindings.action.aim", &["INPUT_AIM"]),
    ("bindings.action.focus", &["INPUT_FOCUS_CAM_HOLD"]),
    ("bindings.action.scope", &["INPUT_TOGGLE_WEAPON_SCOPE"]),
    ("bindings.action.reload", &["INPUT_RELOAD"]),
    ("bindings.action.wheel", &["INPUT_OPEN_WHEEL_MENU"]),
    ("bindings.action.next_weapon", &["INPUT_NEXT_WEAPON", "INPUT_SELECT_NEXT_WEAPON"]),
    ("bindings.action.prev_weapon", &["INPUT_PREV_WEAPON", "INPUT_SELECT_PREV_WEAPON"]),
    ("bindings.action.holster", &["INPUT_TOGGLE_HOLSTER"]),
    ("bindings.action.cover", &["INPUT_COVER"]),
    ("bindings.action.melee", &["INPUT_MELEE_ATTACK", "INPUT_MELEE_ATTACK_LIGHT", "INPUT_MELEE_ATTACK_HOLD_ON"]),
    ("bindings.action.melee_heavy", &["INPUT_MELEE_ATTACK_HEAVY"]),
    ("bindings.action.block", &["INPUT_MELEE_BLOCK"]),
    ("bindings.action.accelerate", &["INPUT_VEH_ACCELERATE"]),
    ("bindings.action.brake", &["INPUT_VEH_BRAKE"]),
    ("bindings.action.steer_left", &["INPUT_VEH_MOVE_LR:LEFT", "INPUT_VEH_MOVE_LEFT_ONLY"]),
    ("bindings.action.steer_right", &["INPUT_VEH_MOVE_LR:RIGHT", "INPUT_VEH_MOVE_RIGHT_ONLY"]),
    ("bindings.action.handbrake", &["INPUT_VEH_HANDBRAKE"]),
    ("bindings.action.horn", &["INPUT_VEH_HORN"]),
    ("bindings.action.lights", &["INPUT_VEH_HEADLIGHT", "INPUT_VEH_HEADLIGHT_NEXT"]),
    ("bindings.action.vehicle_fire", &["INPUT_VEH_ATTACK", "INPUT_VEH_CAR_ATTACK", "INPUT_VEH_PASSENGER_ATTACK"]),
    ("bindings.action.vehicle_aim", &["INPUT_VEH_AIM"]),
    ("bindings.action.throttle_up", &["INPUT_VEH_FLY_THROTTLE_UP"]),
    ("bindings.action.throttle_down", &["INPUT_VEH_FLY_THROTTLE_DOWN"]),
    ("bindings.action.yaw_left", &["INPUT_VEH_FLY_YAW_LEFT"]),
    ("bindings.action.yaw_right", &["INPUT_VEH_FLY_YAW_RIGHT"]),
    ("bindings.action.roll_left", &["INPUT_VEH_FLY_ROLL_LR:LEFT", "INPUT_VEH_FLY_ROLL_LEFT_ONLY"]),
    ("bindings.action.roll_right", &["INPUT_VEH_FLY_ROLL_LR:RIGHT", "INPUT_VEH_FLY_ROLL_RIGHT_ONLY"]),
    ("bindings.action.pitch_up", &["INPUT_VEH_FLY_PITCH_UD:UP", "INPUT_VEH_FLY_PITCH_UP_ONLY"]),
    ("bindings.action.pitch_down", &["INPUT_VEH_FLY_PITCH_UD:DOWN", "INPUT_VEH_FLY_PITCH_DOWN_ONLY"]),
    ("bindings.action.flight_fire", &["INPUT_VEH_FLY_ATTACK", "INPUT_VEH_PLANE_ATTACK"]),
    ("bindings.action.vtol", &["INPUT_VEH_FLY_VERTICAL_FLIGHT_MODE"]),
    ("bindings.action.boat_accelerate", &["INPUT_VEH_BOAT_ACCELERATE"]),
    ("bindings.action.boat_brake", &["INPUT_VEH_BOAT_BRAKE"]),
    ("bindings.action.boat_left", &["INPUT_VEH_BOAT_TURN_LR:LEFT", "INPUT_VEH_BOAT_TURN_LEFT_ONLY"]),
    ("bindings.action.boat_right", &["INPUT_VEH_BOAT_TURN_LR:RIGHT", "INPUT_VEH_BOAT_TURN_RIGHT_ONLY"]),
    ("bindings.action.ascend", &["INPUT_VEH_SUB_ASCEND"]),
    ("bindings.action.descend", &["INPUT_VEH_SUB_DESCEND"]),
    ("bindings.action.marker", &["INPUT_MAP_POI"]),
    ("bindings.action.accept", &["INPUT_FRONTEND_ACCEPT"]),
    ("bindings.action.cancel", &["INPUT_FRONTEND_CANCEL"]),
    ("bindings.action.pause", &["INPUT_FRONTEND_PAUSE"]),
    ("bindings.action.skip", &["INPUT_SKIP_CUTSCENE"]),
];

/// The scene of the rows that are not well known.
pub(super) const MORE: &str = "bindings.scene.more";

#[derive(Debug)]
pub(super) enum Label {
    /// A key of the locale files.
    Text(&'static str),
    /// An identifier made readable; the same in every language.
    Action(String),
}

#[derive(Debug)]
pub(super) struct Row {
    pub scene: &'static str,
    pub category: &'static str,
    pub label: Label,
    pub ids: Vec<String>,
}

impl Row {
    pub fn name(&self) -> String {
        match &self.label {
            Label::Text(key) => super::look::text(key).to_owned(),
            Label::Action(name) => name.clone(),
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.ids.iter().map(String::as_str).collect()
    }
}

/// Whether the tab shows the native keys: the mode's hooks are in.
pub(super) fn on() -> bool {
    crate::nativekbm::on()
}

/// `INPUT_VEH_FLY_YAW_LEFT` as "Veh fly yaw left", a stick's side as an arrow.
fn readable(id: &str) -> String {
    let (name, side) = id.split_once(':').unwrap_or((id, ""));
    let name = name.strip_prefix("INPUT_").unwrap_or(name).replace('_', " ").to_ascii_lowercase();
    let mut letters = name.chars();
    let name: String = letters.next().map(|c| c.to_ascii_uppercase()).into_iter().chain(letters).collect();
    match side {
        "UP" => name + " ↑",
        "DOWN" => name + " ↓",
        "LEFT" => name + " ←",
        "RIGHT" => name + " →",
        _ => name,
    }
}

/// The heading for one of the table's groups.
fn category(group: &str) -> &'static str {
    match group {
        "OnFoot" | "InteractionLockOn" | "PrecisionAimContext" => "bindings.native.group.on_foot",
        "InVehicle" => "bindings.native.group.vehicle",
        "PARACHUTE" => "bindings.native.group.parachute",
        "FrontendMenu" | "GameMenu" | "DocumentMenus" | "InspectItem" | "map" => "bindings.native.group.menus",
        _ => "bindings.native.group.other",
    }
}

/// The rows for a table with `ids` and their groups.
fn build<'a>(table: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<Row> {
    let table: Vec<(&str, &str)> = table.collect();
    let there: HashSet<&str> = table.iter().map(|&(id, _)| id).collect();
    let mut placed = HashSet::new();
    let mut rows = Vec::new();
    for direct in super::bindings::ROWS {
        let Some((label, ids)) = KNOWN.iter().find(|(label, _)| *label == direct.label) else { continue };
        let ids: Vec<String> = ids.iter().filter(|id| there.contains(**id)).map(|&id| id.to_owned()).collect();
        if ids.is_empty() {
            continue;
        }
        placed.extend(ids.iter().cloned());
        rows.push(Row { scene: direct.scene, category: direct.category, label: Label::Text(label), ids });
    }
    // An action known only by its hash says nothing to a player; it can
    // still be given a key in the file.
    let mut more: Vec<Row> = table
        .iter()
        .filter(|(id, _)| !placed.contains(*id) && !id.starts_with("0x"))
        .map(|&(id, group)| Row {
            scene: MORE,
            category: category(group),
            label: Label::Action(readable(id)),
            ids: vec![id.to_owned()],
        })
        .collect();
    let order = |c: &str| {
        ["bindings.native.group.on_foot", "bindings.native.group.vehicle", "bindings.native.group.parachute", "bindings.native.group.menus"]
            .iter()
            .position(|&k| k == c)
            .unwrap_or(usize::MAX)
    };
    more.sort_by(|a, b| (order(a.category), &a.ids).cmp(&(order(b.category), &b.ids)));
    rows.extend(more);
    rows
}

pub(super) fn rows() -> &'static [Row] {
    static ROWS: LazyLock<Vec<Row>> = LazyLock::new(|| {
        let table = keymap::bindings();
        build(table.iter().map(|b| (b.id.as_str(), b.group.as_str())))
    });
    &ROWS
}

/// The key table as it is now, read once for a whole page.
pub(super) struct Table {
    by_id: HashMap<String, (Keys, Keys)>,
}

impl Table {
    pub fn now() -> Self {
        let one = |b: Binding| (b.id, (b.keys, b.defaults));
        Self { by_id: keymap::bindings().into_iter().map(one).collect() }
    }

    /// The names of the row's two keys, empty for none.
    pub fn cells(&self, row: &Row) -> [String; 2] {
        let keys = row.ids.first().and_then(|id| self.keys(id)).unwrap_or_default();
        keys.map(|k| k.map(key_name).unwrap_or_default())
    }

    pub fn changed(&self, row: &Row) -> bool {
        !keybinds::restore(self, &row.ids()).is_empty()
    }
}

impl Binds for Table {
    fn keys(&self, id: &str) -> Option<Keys> {
        self.by_id.get(id).map(|b| b.0)
    }

    fn defaults(&self, id: &str) -> Option<Keys> {
        self.by_id.get(id).map(|b| b.1)
    }

    fn conflicts(&self, edits: &[Edit]) -> Vec<[String; 2]> {
        let edits: Vec<(&str, Keys)> = edits.iter().map(|e| (e.id.as_str(), e.keys)).collect();
        keymap::conflicts_with(&edits).into_iter().map(|c| [c.first, c.second]).collect()
    }
}

/// A key as the keyboard layout in use prints it.
fn key_name(param: u32) -> String {
    match keybinds::vk_of(param) {
        Some(vk) => mouse::shown_key(&mouse::vk_name(vk)),
        None => keymap::key_name(param),
    }
}

/// Waiting for the key of a row's cell.
pub(super) struct Waiting {
    pub row: usize,
    pub slot: usize,
    wait: keybinds::Wait,
}

/// A key that other bindings have: the player is asked first.
pub(super) struct Question {
    pub row: usize,
    change: keybinds::Change,
    /// The line to show once it is taken over.
    done: &'static str,
}

impl Question {
    /// "R: used by Reload, Cover".
    pub fn text(&self) -> String {
        let ids = &self.change.taken_from;
        let keys: Vec<String> = self.change.keys.iter().map(|&k| key_name(k)).collect();
        let mut names: Vec<String> = Vec::new();
        for id in ids {
            let row = rows().iter().find(|r| r.ids.contains(id));
            let name = row.map_or_else(|| readable(id), Row::name);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        larp_core::i18n::format("bindings.native.conflict", &[&keys.join(", "), &names.join(", ")])
    }

    pub fn take_over(self) -> String {
        let table = Table::now();
        write(&self.change.taking_over(&table), self.done)
    }
}

/// What a change left to do.
pub(super) enum Ended {
    Note(String),
    Ask(Question),
}

/// Makes the change of `row`, or asks when others have the key.
fn change_or_ask(row: usize, change: keybinds::Change, done: &'static str) -> Ended {
    if change.taken_from.is_empty() {
        Ended::Note(write(&change.edits, done))
    } else {
        Ended::Ask(Question { row, change, done })
    }
}

fn text(key: &str) -> String {
    super::look::text(key).to_owned()
}

/// Puts `edits` into the table, the mapper and the player's file, and gives
/// the line to show.
fn write(edits: &[Edit], done: &str) -> String {
    for e in edits {
        for (slot, key) in e.keys.into_iter().enumerate() {
            if let Err(error) = keymap::set_key(&e.id, slot, key) {
                tracing::warn!(id = %e.id, slot, %error, "key page: the key table refused a key");
                return text("bindings.native.refused");
            }
        }
    }
    keymap::apply();
    match keymap::save() {
        Ok(_) => text(done),
        Err(error) => error,
    }
}

impl Waiting {
    pub fn new(row: usize, slot: usize) -> Self {
        mouse::set_capturing_action_rebind();
        let ids = rows()[row].ids();
        Self { row, slot, wait: keybinds::Wait::new(&Table::now(), &ids, std::time::Instant::now()) }
    }

    /// One poll of the menu, with the pad's buttons that confirm and go back;
    /// `None` while still waiting.
    pub fn poll(&mut self, keys: &[u8], confirm: bool, back: bool, now: std::time::Instant) -> Option<Ended> {
        let held = keybinds::Held { keys, clicked: mouse::take_rebind_mouse_vk(), confirm, back, focused: in_front() };
        let heard = self.wait.poll(held, now)?;
        mouse::set_capturing_rebind(false);
        let table = Table::now();
        let ids = rows()[self.row].ids();
        Some(Ended::Note(match heard {
            keybinds::Heard::Cancelled => text("bindings.cancelled"),
            keybinds::Heard::Restore => return Some(restore(self.row)),
            keybinds::Heard::Clear => match keybinds::clear(&table, &ids, self.slot) {
                Ok(edits) => write(&edits, "bindings.native.saved"),
                Err(_) => text("bindings.native.refused"),
            },
            keybinds::Heard::Key(key) => match keybinds::assign(&table, &ids, self.slot, key) {
                Ok(change) => return Some(change_or_ask(self.row, change, "bindings.native.saved")),
                Err(_) => text("bindings.native.refused"),
            },
        }))
    }
}

/// The row's default keys again; asks when another action has one now.
pub(super) fn restore(row: usize) -> Ended {
    change_or_ask(row, keybinds::restoring(&Table::now(), &rows()[row].ids()), "bindings.restored")
}

/// Every binding's default keys again, those without a row included.
pub(super) fn restore_all() -> String {
    keymap::reset_all();
    write(&[], "bindings.restored")
}

/// Whether a window of this process is in front.
#[cfg(windows)]
fn in_front() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut process = 0;
    // SAFETY: plain queries; the process id goes to our local variable, and
    // no window in front gives a null handle, which leaves it 0.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
        process == GetCurrentProcessId()
    }
}

#[cfg(not(windows))]
fn in_front() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_made_readable() {
        assert_eq!(readable("INPUT_VEH_FLY_YAW_LEFT"), "Veh fly yaw left");
        assert_eq!(readable("INPUT_MOVE_UD:UP"), "Move ud ↑");
    }

    #[test]
    fn every_known_row_is_in_the_table_with_one_pair_of_default_keys() {
        let table = Table::now();
        let mut used = HashSet::new();
        for (label, ids) in KNOWN {
            assert!(super::super::bindings::ROWS.iter().any(|r| r.label == *label), "{label}");
            let first = table.defaults(ids[0]).unwrap_or_else(|| panic!("{} is not in the table", ids[0]));
            assert!(first != [None, None], "{label} has no key");
            for id in *ids {
                assert_eq!(table.defaults(id), Some(first), "{label}: {id}");
                assert!(used.insert(*id), "{id} is in two rows");
            }
        }
    }

    #[test]
    fn every_named_binding_has_one_row() {
        let bindings = keymap::bindings();
        let named: HashSet<&str> = bindings.iter().map(|b| b.id.as_str()).filter(|id| !id.starts_with("0x")).collect();
        let mut seen = HashSet::new();
        for id in rows().iter().flat_map(|r| &r.ids) {
            assert!(seen.insert(id.as_str()), "{id} has two rows");
        }
        assert_eq!(seen, named);
        assert!(rows().iter().all(|r| r.scene != MORE || matches!(r.label, Label::Action(_))));
    }

    #[test]
    fn a_new_key_on_a_taken_one_is_a_question() {
        let table = Table::now();
        let reload = table.defaults("INPUT_RELOAD").unwrap()[0].unwrap();
        let change = keybinds::assign(&table, &["INPUT_JUMP"], 0, reload).unwrap();
        assert!(change.taken_from.iter().any(|id| id == "INPUT_RELOAD"), "{:?}", change.taken_from);
        let free = keybinds::assign(&table, &["INPUT_JUMP"], 1, 0x7e).unwrap();
        assert!(free.taken_from.is_empty(), "{:?}", free.taken_from);
    }
}
