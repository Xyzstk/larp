//! The switch of the native keyboard and mouse mode, and the one place that
//! puts its hooks in: every part names the bytes it relies on and its hooks
//! first, and they go in together or not at all.

use std::sync::atomic::{AtomicBool, Ordering};

use larp_loader::HookSet;

/// The first 16 hex digits of the BLAKE3 hash of build 1.0.2.1, the only
/// build the mode's addresses are for.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// The mapped title image.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Image {
    pub base: usize,
    pub size: usize,
}

/// A module of the mode that needs the title's code.
pub(crate) struct Part {
    pub name: &'static str,
    /// Adds what the part relies on and its hooks to the set. Writes
    /// nothing to the title. An error keeps the whole mode off.
    pub plan: fn(&Image, &mut HookSet) -> Result<(), String>,
    /// Every hook of every part is in; no title thread runs yet.
    pub placed: fn(&Image),
}

/// Every part of the mode, in the order they learn that the hooks are in.
const PARTS: &[Part] = &[
    crate::inputcontexts::PART,
    super::PART,
    crate::fishing_mouse::consumer::PART,
    crate::lastinput::PART,
    crate::menucursor::PART,
    crate::menumappings::PART,
    crate::mouselook::PART,
    crate::mousesens::PART,
    crate::playerstate::PART,
    crate::firstbinding::PART,
    crate::promptwatch::PART,
    crate::nativeprompts::PART,
    crate::carryprobe::PART,
    crate::titletext::PART,
];

/// The part without which the title's menus know no keys: with the mode on
/// and without it, nobody could leave a menu.
const MENUS: &str = "key mappings";

/// The hooks of the mode are in.
static ON: AtomicBool = AtomicBool::new(false);

/// The mode was asked for (`LARP_NATIVE_KBM`, `crate::input_gates`). It may
/// still be off: see [`on`].
pub fn asked() -> bool {
    crate::input_gates::gates().native
}

/// The mode is on: asked for, the title is build 1.0.2.1, every byte it
/// relies on was found and every hook is in. False until then, and for the
/// whole run when any of that failed.
pub fn on() -> bool {
    #[cfg(test)]
    if ON_HERE.get() {
        return true;
    }
    ON.load(Ordering::Acquire)
}

#[cfg(test)]
thread_local! {
    static ON_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`on`] says yes on this thread until this drops: for the code of the
/// other modules that asks. No hook is in.
#[cfg(test)]
pub(crate) struct OnHere(());

#[cfg(test)]
pub(crate) fn on_in_this_test() -> OnHere {
    ON_HERE.set(true);
    OnHere(())
}

#[cfg(test)]
impl Drop for OnHere {
    fn drop(&mut self) {
        ON_HERE.set(false);
    }
}

/// The parts make a mode that a player can use.
fn complete(parts: &[Part]) -> bool {
    parts.iter().any(|p| p.name == MENUS)
}

fn known_build(blake3_hex: &str) -> bool {
    blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1)
}

/// The set of every part of `parts`.
fn plan(parts: &[Part], image: &Image) -> Result<HookSet, String> {
    let mut set = HookSet::new();
    for part in parts {
        (part.plan)(image, &mut set).map_err(|why| format!("{}: {why}", part.name))?;
    }
    Ok(set)
}

/// Puts the mode in when it was asked for; without it nothing is read or
/// written. When one check or one hook fails, no hook stays, one line says
/// why, and the direct mode serves the keyboard and mouse as without the
/// switch.
///
/// # Safety
/// `[base, base + size)` is the mapped title image, whose BLAKE3 hash is
/// `blake3_hex`, and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !asked() {
        return;
    }
    if !known_build(blake3_hex) {
        tracing::warn!("native keyboard and mouse: off, it only knows title build 1.0.2.1");
        return;
    }
    if !complete(PARTS) {
        tracing::warn!("native keyboard and mouse: off, this version has no keys for the title's menus yet");
        return;
    }
    let image = Image { base, size };
    let set = match plan(PARTS, &image) {
        Ok(set) => set,
        Err(why) => {
            tracing::warn!("native keyboard and mouse: off, {why}");
            return;
        }
    };
    let hooks = set.len();
    // SAFETY: the mapped image, before any title thread, by contract; each
    // part gives whole instructions of build 1.0.2.1 and hooks of the
    // replaced functions' signatures.
    match unsafe { set.place(base, size) } {
        // The hooks stay for the whole run.
        Ok(placed) => drop(placed),
        Err(why) => {
            tracing::warn!("native keyboard and mouse: off, {why}");
            return;
        }
    }
    ON.store(true, Ordering::Release);
    #[cfg(feature = "diagnostics")]
    larp_gpu::on_report(crate::nativeprompts::report_slow_path);
    for part in PARTS {
        (part.placed)(&image);
    }
    tracing::info!(hooks, "native keyboard and mouse: on; it takes the place of the direct mode");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_build_1_0_2_1_is_known() {
        assert!(known_build("B99F876B74D4A77F00"));
        assert!(!known_build("a99f876b74d4a77f00"));
        assert!(!known_build("b99f"));
    }

    #[test]
    fn a_part_that_refuses_keeps_the_others_out() {
        fn fine(_: &Image, set: &mut HookSet) -> Result<(), String> {
            set.patch("a patch", 0, &[1], &[2]);
            Ok(())
        }
        fn refuses(_: &Image, _: &mut HookSet) -> Result<(), String> {
            Err("no".to_owned())
        }
        fn nothing(_: &Image) {}
        let image = Image { base: 0, size: 0 };
        let good = Part { name: "good", plan: fine, placed: nothing };
        let bad = Part { name: "bad", plan: refuses, placed: nothing };
        assert_eq!(plan(std::slice::from_ref(&good), &image).map(|s| s.len()), Ok(1));
        assert_eq!(plan(&[good, bad], &image).err().as_deref(), Some("bad: no"));
    }

    #[test]
    fn a_mode_without_menu_keys_stays_off() {
        fn plans(_: &Image, _: &mut HookSet) -> Result<(), String> {
            Ok(())
        }
        fn nothing(_: &Image) {}
        let part = |name| Part { name, plan: plans, placed: nothing };
        assert!(!complete(&[part("mouse look")]));
        assert!(complete(&[part("mouse look"), part(MENUS)]));
    }

    /// Every hook of the real parts lies apart from the others, and no two
    /// parts expect different bytes at one place.
    #[test]
    fn the_parts_fit_together() {
        let _lock = crate::fishing_mouse::consumer::GETTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let image = Image { base: 0x1_4000_0000, size: usize::MAX / 2 };
        let set = plan(PARTS, &image).unwrap_or_else(|why| panic!("{why}"));
        assert!(!set.is_empty());
        assert_eq!(set.conflicts(), Vec::<String>::new());
    }
}
