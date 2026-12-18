//! Reading a VODKA `bindings.ini`, so a player can bring their keys across.
//!
//! VODKA keeps its mouse and keyboard settings in `bindings.ini`, one
//! `Name = Keys` line each (`MoveUp = W`, `A = Shift, Enter`, `NativeAim = 1`).
//! When no `controls.ini` is found, a `bindings.ini` beside where it was
//! looked for (or the file `LARP_BINDINGS_INI` names; `0` there turns this
//! off) is read through
//! [`translate`]: a fixed table from VODKA's names to this file's, giving
//! `controls.ini` text. Names with no counterpart here are dropped, each
//! said once in the log with why. The VODKA file is never written: a change
//! made in F10 saves a `controls.ini` in this build's spelling, which from
//! then on is read instead.
//!
//! The names and their meanings follow VODKA's `gameinput/mnk.rs`
//! (`CONTROLS`, `DEFAULT_BINDINGS_INI`).

/// What becomes of one VODKA name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    /// The same setting under this `controls.ini` name.
    To(&'static str),
    /// No counterpart here; the reason, for the log.
    Drop(&'static str),
}

const NOT_PORTED: &str = "VODKA's native actions are not in this build; with LARP_CONTROLS=direct the game's own actions are bound by name (input_switch_shoulder, input_dive, input_detonate, ...)";
const NO_AUTO_SPRINT: &str = "auto-sprint is not in this build; with LARP_CONTROLS=direct, a double tap of the sprint key latches sprint";

/// VODKA's names, lower case (the file is read case-blind), and their fate.
pub(super) const TABLE: &[(&str, Rule)] = &[
    ("enabled", Rule::To("enabled")),
    // VODKA's stick-mode speed (0.135 by default), not the camera's
    // multiplier `sensitivity` is here: taking it over would make the
    // direct camera crawl. `AimSensitivity` is the direct camera's.
    ("sensitivity", Rule::Drop("VODKA's stick sensitivity has another scale; use aim_sensitivity / sensitivity")),
    ("nativeaim", Rule::To("native_aim")),
    ("aimsensitivity", Rule::To("aim_sensitivity")),
    ("inverty", Rule::To("invert_y")),
    ("menumouse", Rule::Drop("menu pointer hover is not in this build")),
    ("prompts", Rule::Drop("button icons are chosen in F10 or with LARP_PROMPTS")),
    ("autopadlayout", Rule::Drop("this build infers the pad layout itself (pad_layout to fix it)")),
    ("keyboarddriving", Rule::To("keyboard_driving")),
    ("vehicleautocenter", Rule::To("vehicle_auto_center")),
    ("nativeactions", Rule::Drop(NOT_PORTED)),
    ("wheelweaponswitch", Rule::Drop(NOT_PORTED)),
    ("quickthrow", Rule::Drop(NOT_PORTED)),
    ("switchshoulder", Rule::Drop(NOT_PORTED)),
    ("dive", Rule::Drop(NOT_PORTED)),
    ("vehicleaim", Rule::Drop(NOT_PORTED)),
    // VODKA's native headlights key; here the keyboard-driving headlights key.
    ("headlights", Rule::To("headlights")),
    ("horn", Rule::To("horn")),
    ("handbrake", Rule::To("handbrake")),
    ("aircraftyawleft", Rule::To("flight_yaw_left")),
    ("aircraftyawright", Rule::To("flight_yaw_right")),
    // Forward lowers the nose.
    ("aircraftpitchforward", Rule::To("flight_pitch_down")),
    ("aircraftpitchback", Rule::To("flight_pitch_up")),
    ("aircraftgear", Rule::To("flight_gear")),
    ("focus", Rule::To("focus")),
    ("rightstickmouse", Rule::To("right_stick_mouse")),
    ("moveup", Rule::To("move_up")),
    ("movedown", Rule::To("move_down")),
    ("moveleft", Rule::To("move_left")),
    ("moveright", Rule::To("move_right")),
    // VODKA's optional sprint-while-moving key, not its A button.
    ("sprint", Rule::Drop(NO_AUTO_SPRINT)),
    ("sprintmode", Rule::Drop(NO_AUTO_SPRINT)),
    ("rt", Rule::To("shoot_key")),
    ("lt", Rule::To("aim_key")),
    // The pad buttons, under this file's names for them.
    ("a", Rule::To("sprint")),
    ("b", Rule::To("reload")),
    ("x", Rule::To("jump")),
    ("y", Rule::To("enter_vehicle")),
    ("lb", Rule::To("weapon_wheel")),
    ("rb", Rule::To("cover")),
    ("ls", Rule::To("crouch")),
    ("rs", Rule::To("look_behind")),
    ("menu", Rule::To("menu")),
    ("view", Rule::To("view")),
    ("dpadup", Rule::To("dpad_up")),
    ("dpaddown", Rule::To("dpad_down")),
    ("dpadleft", Rule::To("dpad_left")),
    ("dpadright", Rule::To("dpad_right")),
    ("lookup", Rule::To("right_stick_up")),
    ("lookdown", Rule::To("right_stick_down")),
    ("lookleft", Rule::To("right_stick_left")),
    ("lookright", Rule::To("right_stick_right")),
];

/// The rule for a VODKA name (any case); `None`: not a VODKA name.
pub(super) fn rule(name: &str) -> Option<Rule> {
    let name = name.trim().to_ascii_lowercase();
    TABLE.iter().find(|(n, _)| *n == name).map(|&(_, r)| r)
}

/// `controls.ini` text for a VODKA `bindings.ini` (`text`), and one note per
/// line left out (`name: why`). `known_key` says whether a key name (one
/// comma part of a value) is understood here; a part that is not is left
/// out of its line and noted (VODKA's `WheelUp` / `WheelDown` binds).
pub(super) fn translate(text: &str, known_key: impl Fn(&str) -> bool) -> (String, Vec<String>) {
    let mut out = String::from(
        "; Read from a VODKA bindings.ini. A change in F10 saves this as controls.ini.\nprofile = custom\n",
    );
    let mut notes = Vec::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let code = line.split(['#', ';']).next().unwrap_or("").trim();
        let Some((name, value)) = code.split_once('=') else { continue };
        let (name, value) = (name.trim(), value.trim());
        match rule(name) {
            None => notes.push(format!("{name}: not a VODKA name this build knows")),
            Some(Rule::Drop(why)) => notes.push(format!("{name}: {why}")),
            Some(Rule::To(ours)) => {
                let value = if is_binding(ours) { keep_known(name, value, &known_key, &mut notes) } else { value.to_owned() };
                out.push_str(&format!("{ours} = {value}\n"));
            }
        }
    }
    (out, notes)
}

/// Whether `ours` takes key names (rather than a number or a switch word).
fn is_binding(ours: &str) -> bool {
    !matches!(
        ours,
        "enabled" | "native_aim" | "aim_sensitivity" | "invert_y" | "keyboard_driving" | "vehicle_auto_center"
    )
}

/// `value`'s comma parts that `known_key` understands; `none` when there are none.
fn keep_known(name: &str, value: &str, known_key: &impl Fn(&str) -> bool, notes: &mut Vec<String>) -> String {
    if matches!(value.to_ascii_lowercase().as_str(), "" | "none" | "unbound" | "off") {
        return "none".to_owned();
    }
    let mut kept = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if known_key(part) {
            kept.push(part);
        } else {
            notes.push(format!("{name}: key {part} has no counterpart here"));
        }
    }
    if kept.is_empty() { "none".to_owned() } else { kept.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(part: &str) -> bool {
        super::super::parse_vk(part).is_some()
    }

    #[test]
    fn every_name_is_lower_case_and_listed_once() {
        for (i, (name, _)) in TABLE.iter().enumerate() {
            assert_eq!(*name, name.to_ascii_lowercase());
            assert!(!TABLE[i + 1..].iter().any(|(n, _)| n == name), "{name} twice");
        }
    }

    #[test]
    fn names_values_and_drops() {
        let (text, notes) = translate(
            "MoveUp = W\nA = Shift, Enter\nSensitivity = 0.135\nAimSensitivity = 0.002\nRB = Q, WheelDown\nNativeActions = 1\nFoo = 1\n",
            known,
        );
        assert!(text.contains("move_up = W\n"));
        assert!(text.contains("sprint = Shift, Enter\n"));
        assert!(text.contains("aim_sensitivity = 0.002\n"));
        assert!(text.contains("cover = Q\n"), "WheelDown left out: {text}");
        assert!(text.contains("profile = custom\n"));
        assert!(!text.contains("sensitivity = 0.135"), "VODKA's stick sensitivity must not become ours");
        assert_eq!(notes.len(), 4, "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("Sensitivity:")));
        assert!(notes.iter().any(|n| n.contains("WheelDown")));
        assert!(notes.iter().any(|n| n.starts_with("NativeActions:")));
        assert!(notes.iter().any(|n| n.starts_with("Foo:")));
    }

    #[test]
    fn unbound_and_all_unknown_keys_read_as_none() {
        let (text, _) = translate("Horn = none\nLB = WheelUp\n", known);
        assert!(text.contains("horn = none\n"));
        assert!(text.contains("weapon_wheel = none\n"));
    }

    /// VODKA's own default file, read from its sources beside this checkout
    /// (skipped where they are not): every line is either translated or
    /// dropped on purpose, and the result binds what VODKA binds.
    #[test]
    fn vodkas_default_bindings_ini_translates() {
        let path = std::path::Path::new(r"F:\larp-v140\cmp\vodka\crates\larp-hle\src\modules\gameinput\mnk.rs");
        let Ok(source) = std::fs::read_to_string(path) else {
            eprintln!("VODKA sources not found at {}; skipped", path.display());
            return;
        };
        let start = source.find("const DEFAULT_BINDINGS_INI: &str = \"\\").expect("VODKA's default file") ;
        let body = &source[start..];
        let body = &body[body.find('\n').unwrap() + 1..];
        let body = &body[..body.find("\";").unwrap()];
        let (text, notes) = translate(body, known);
        for n in &notes {
            assert!(
                !n.contains("not a VODKA name"),
                "a name in VODKA's default file is missing from the table: {n}"
            );
        }
        let entries = super::super::parse_ini_text(&text);
        let get = |k: &str| entries.get(k).map(String::as_str);
        assert_eq!(get("move_up"), Some("W"));
        assert_eq!(get("jump"), Some("Space, X"));
        assert_eq!(get("sprint"), Some("Shift, Enter"));
        assert_eq!(get("shoot_key"), Some("Mouse1"));
        assert_eq!(get("aim_key"), Some("Mouse2"));
        assert_eq!(get("native_aim"), Some("1"));
        assert_eq!(get("aim_sensitivity"), Some("0.0015"));
        assert_eq!(get("vehicle_auto_center"), Some("auto"));
        assert_eq!(get("flight_pitch_down"), Some("Shift"));
        assert_eq!(get("auto_sprint"), None, "no auto-sprint in this build");
        assert!(notes.iter().any(|n| n.starts_with("Sprint:")), "{notes:?}");
        assert_eq!(get("sensitivity"), None);
        let b = super::super::build_bindings(&entries);
        assert_eq!(b.move_up, vec![b'W']);
        assert_eq!(b.right_trigger_vk, 0x01);
        assert!(b.buttons.contains(&(0x20, super::super::X)), "Space presses X");
        assert!(b.buttons.contains(&(b'R', super::super::B)), "R presses B");
    }
}
