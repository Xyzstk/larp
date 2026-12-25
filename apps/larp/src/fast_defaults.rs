//! The performance options that are on by default (`LARP_FAST_DEFAULTS`).
//!
//! Each was made as an option that is off unless asked for, so players only
//! had them if they knew every name. This is the set ExzoTikStyle plays with.
//! At the start each variable of it that is not set gets its value here, before
//! anything reads it, so every reader, the shader cache's keys and the warm
//! manifest see one and the same value. A variable the player set, to
//! whatever value, is left alone. `LARP_FAST_DEFAULTS=0` leaves all of them
//! alone, as does Safe Mode when asked for.
//!
//! The start after a crash ([`Part::Shaders`]) leaves out the options that
//! change how the work is sent to the card and keeps those that change the
//! shaders: without them every shader would be translated again, and once
//! more at the start after that. If that start crashes too, the next one
//! leaves out all of them, so that the shaders are ruled out as well.
//!
//! Not in the set, though ExzoTikStyle's list has them:
//! - `LARP_HOST_FLOAT` above the card's default. Bit 4 relaxes
//!   medians, fractions and the zeros of sine and cosine, which has not been
//!   compared in the game, and bit 3 puts
//!   back the plain product where the title reads the console's zero.
//! - `LARP_DIRTY_UPLOAD`: a closed lock used to wait for the other locks on its
//!   buffer. That is repaired; a comparison in the game comes first.
//! - `LARP_D3D12_DEFERRED_RT_BARRIERS` and `LARP_DRIVER_CACHE_TRIM`: the only
//!   measurement of each is a lower frame rate, and the first also puts aside
//!   what `LARP_SCOPED_RT_BARRIERS` does for ray tracing.
//! - `LARP_DEFER_LISTS=1` and `LARP_MERGE_TITLE_LISTS`, which needs it. Where
//!   the title keeps the cores busy, threads of ours make the frames come long
//!   and short in turn (`list/thin/adapt.rs`), so the set gives `auto`, which
//!   tries both ways while the title runs and keeps the better one.
//! - `LARP_SUBRENDER_WORKERS=5`: without it a supported build records on eight
//!   threads. Five let the title use async compute, which is what
//!   `LARP_NATIVE_COMPUTE_QUEUE` is for, but that was only measured against
//!   five without it. Where `auto` settles on the title's own threads, five
//!   would do what eight do otherwise.
//! - `LARP_MIP_AHEAD_PRESSURE`: the textures it does not make ahead are all
//!   made by the next drain, on the thread that submits. A full card stays at
//!   the level it acts from, so that thread would make them for most of the
//!   run on the cards with the least room.

use std::ffi::{OsStr, OsString};

use crate::safe_mode::LastRun;

/// Turns the set off (`0`).
const SWITCH: &str = "LARP_FAST_DEFAULTS";
/// The names given a value here, separated by commas. A relaunched larp gets
/// this process' environment and must not take them for the player's, unless
/// the value is another by then.
const GIVEN: &str = "LARP_FAST_DEFAULTS_GIVEN";

/// Options that change the translated shaders or which replacement is used.
const SHADERS: &[(&str, &str)] = &[
    ("LARP_FAST_BUF_ADDR", "1"),
    ("LARP_FAST_REPLACE", "1"),
    ("LARP_SHADER_D2", "1"),
    ("LARP_SHADER_OPT", "1279"),
    ("LARP_USER_DATA_DENSE", "1"),
    ("LARP_USER_TABLE_WORDS", "1"),
];

/// Options that change how the title's work is recorded and sent to the card.
const RUNTIME: &[(&str, &str)] = &[
    ("LARP_ASYNC_READBACK_COPY", "1"),
    // Turns on LARP_EARLY_FEED_RANGE too, unless that is set.
    ("LARP_ASYNC_UNBLOCK_S0", "1"),
    ("LARP_BARRIER_COMPILER", "1"),
    ("LARP_BATCH_COPY_BARRIERS", "1"),
    ("LARP_COMPUTE_COPY_DIRECT", "1"),
    // Not `1`: that is right only where cores sit idle.
    ("LARP_DEFER_LISTS", "auto"),
    ("LARP_DENORMALS", "flush"),
    ("LARP_DESCRIPTOR_STRIPES", "1"),
    ("LARP_EARLY_PREFIX_SUBMIT", "1"),
    ("LARP_EXACT_UNTOLD", "1"),
    // Acts with five recording threads: more turn the title's async compute off.
    ("LARP_NATIVE_COMPUTE_QUEUE", "1"),
    ("LARP_OPT_DRAW_BIND", "1"),
    ("LARP_SCOPED_RT_BARRIERS", "1"),
    ("LARP_UPLOAD_SINGLEFLIGHT", "1"),
];

/// How much of the set a start gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    All,
    /// After a crash.
    Shaders,
    /// The start after a crash crashed too.
    AfterCrashes,
    /// Safe Mode was asked for.
    Nothing,
}

impl Part {
    pub fn of(last: LastRun, safe_asked: bool) -> Self {
        match last {
            _ if safe_asked => Part::Nothing,
            LastRun::Ended => Part::All,
            LastRun::Crashed => Part::Shaders,
            LastRun::CrashedAgain => Part::AfterCrashes,
        }
    }
}

/// What to do to the environment: the variables to set, and those a larp
/// before this one set that go.
#[derive(Debug, Default, PartialEq, Eq)]
struct Changes {
    set: Vec<(&'static str, &'static str)>,
    remove: Vec<&'static str>,
}

fn changes(part: Part, read: impl Fn(&str) -> Option<OsString>) -> Changes {
    let given = read(GIVEN).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let on = larp_core::switch::asked_in(SWITCH, read(SWITCH).as_deref()).unwrap_or(true);
    let mut out = Changes::default();
    for (options, wanted) in [(SHADERS, matches!(part, Part::All | Part::Shaders)), (RUNTIME, part == Part::All)] {
        for &(name, value) in options {
            let now = read(name);
            let ours = given.split(',').any(|n| n == name) && now.as_deref() == Some(OsStr::new(value));
            if !ours && now.is_some() {
                continue;
            }
            if on && wanted {
                out.set.push((name, value));
            } else if ours {
                out.remove.push(name);
            }
        }
    }
    out
}

/// Gives the variables of `part` that are not set their values. Call before
/// any thread or reader of them: at the start of a run and of
/// `prepare-shaders`, whose shaders the run is to find.
pub fn apply(part: Part) {
    let Changes { set, remove } = changes(part, |name| std::env::var_os(name));
    let names: Vec<&str> = set.iter().map(|&(name, _)| name).collect();
    // SAFETY: at the start of the command, before any thread of ours reads
    // the environment.
    unsafe {
        for name in remove {
            std::env::remove_var(name);
        }
        for &(name, value) in &set {
            std::env::set_var(name, value);
        }
        std::env::set_var(GIVEN, OsStr::new(&names.join(",")));
    }
    if part == Part::Nothing {
        return;
    }
    if part == Part::AfterCrashes {
        if let Some(line) = after_crashes(|name| std::env::var_os(name)) {
            println!("{line}");
            tracing::warn!("{line}");
        }
        return;
    }
    let list: Vec<String> = set.iter().map(|(name, value)| format!("{name}={value}")).collect();
    let what = match (set.is_empty(), part) {
        (true, _) => "none".to_owned(),
        (false, Part::Shaders) => format!("those of the shaders only, after a crash: {}", list.join(" ")),
        (false, _) => list.join(" "),
    };
    let line = format!("performance    {what} ({SWITCH}=0 turns them off)");
    println!("{line}");
    tracing::info!("{line}");
}

/// What a start after two crashes says: without the options of [`SHADERS`]
/// the shaders have other keys in the cache, and a player who sees all of them
/// made again takes the cache for lost. `None` where that is not so: the set
/// is off, or each of these options has the player's own value.
fn after_crashes(read: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    let on = larp_core::switch::asked_in(SWITCH, read(SWITCH).as_deref()).unwrap_or(true);
    (on && SHADERS.iter().any(|(name, _)| read(name).is_none())).then(|| {
        "performance    all left out: the last two starts ended in a crash. Shaders are made without these options \
         for now, which can take a while once; those made before are kept and used again after a run that ends \
         normally"
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn with(env: &[(&str, &str)], part: Part) -> Changes {
        let env: HashMap<String, OsString> = env.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        changes(part, |name| env.get(name).cloned())
    }

    fn all() -> Vec<(&'static str, &'static str)> {
        SHADERS.iter().chain(RUNTIME).copied().collect()
    }

    #[test]
    fn everything_is_on_unless_the_player_says_otherwise() {
        assert_eq!(with(&[], Part::All), Changes { set: all(), remove: vec![] });
        // The player's value stands, off words and an empty one included.
        for value in ["0", "off", "", "127"] {
            let c = with(&[("LARP_SHADER_OPT", value)], Part::All);
            assert_eq!(c.set.len(), all().len() - 1, "{value:?}");
            assert!(c.set.iter().all(|s| s.0 != "LARP_SHADER_OPT") && c.remove.is_empty(), "{value:?}");
        }
        for off in ["0", "off", "false", "no"] {
            assert_eq!(with(&[(SWITCH, off)], Part::All), Changes::default(), "{off}");
        }
        assert_eq!(with(&[(SWITCH, "1")], Part::All).set, all());
    }

    /// One option that another follows must not be in the set: it would stay
    /// on when the player turns off the one it follows.
    #[test]
    fn an_option_that_follows_another_is_left_to_it() {
        assert!(all().iter().all(|o| o.0 != "LARP_EARLY_FEED_RANGE"));
        let c = with(&[("LARP_ASYNC_UNBLOCK_S0", "0")], Part::All);
        assert!(c.set.iter().all(|o| o.0 != "LARP_ASYNC_UNBLOCK_S0" && o.0 != "LARP_EARLY_FEED_RANGE"));
    }

    /// Each has a fault that is known, was slower where it was measured, or
    /// leaves some players with less than they have without the set: the head
    /// of this file says which.
    #[test]
    fn options_with_a_known_fault_or_cost_are_not_supplied() {
        for name in [
            "LARP_HOST_FLOAT",
            "LARP_DIRTY_UPLOAD",
            "LARP_D3D12_DEFERRED_RT_BARRIERS",
            "LARP_DRIVER_CACHE_TRIM",
            "LARP_MERGE_TITLE_LISTS",
            "LARP_MIP_AHEAD_PRESSURE",
            "LARP_SUBRENDER_WORKERS",
        ] {
            assert!(all().iter().all(|o| o.0 != name), "{name}");
        }
        assert!(all().contains(&("LARP_DEFER_LISTS", "auto")));
    }

    /// The set leaves LARP_HOST_FLOAT to the card's default: the forms above it
    /// are not exact. One of the player's counts on every card, and with
    /// `nvidia:` in front on NVIDIA cards only.
    #[test]
    fn the_float_mask_is_the_cards_unless_the_player_sets_one() {
        let mask = |env: &[(&str, &str)], nvidia| {
            let set = with(env, Part::All).set;
            assert!(set.iter().all(|o| o.0 != "LARP_HOST_FLOAT"));
            let players = env.iter().find(|o| o.0 == "LARP_HOST_FLOAT").map(|o| o.1);
            larp_shader::emit::host_float_bits_of(players.map(OsStr::new), nvidia)
        };
        assert_eq!((mask(&[], true), mask(&[], false)), (7, 0));
        assert_eq!((mask(&[(SWITCH, "0")], true), mask(&[(SWITCH, "0")], false)), (7, 0));
        for (players, bits) in [("255", 255), ("136", 136), ("on", 7), ("0", 0)] {
            for nvidia in [true, false] {
                assert_eq!(mask(&[("LARP_HOST_FLOAT", players)], nvidia), bits, "{players} {nvidia}");
            }
        }
        let players = [("LARP_HOST_FLOAT", "nvidia:255")];
        assert_eq!((mask(&players, true), mask(&players, false)), (255, 0));
    }

    #[test]
    fn a_start_after_a_crash_keeps_the_shaders_and_safe_mode_nothing() {
        assert_eq!(with(&[], Part::Shaders).set, SHADERS);
        assert_eq!(with(&[], Part::Nothing), Changes::default());
        assert_eq!(with(&[], Part::AfterCrashes), Changes::default());
        assert_eq!(Part::of(LastRun::Ended, false), Part::All);
        assert_eq!(Part::of(LastRun::Crashed, false), Part::Shaders);
        // The shader options can be the cause: the second crash in a row takes them out too.
        assert_eq!(Part::of(LastRun::CrashedAgain, false), Part::AfterCrashes);
        for last in [LastRun::Ended, LastRun::Crashed, LastRun::CrashedAgain] {
            assert_eq!(Part::of(last, true), Part::Nothing);
        }
    }

    /// Said only where the shaders do get other keys.
    #[test]
    fn a_start_after_two_crashes_says_why_shaders_are_made_again() {
        let said = |env: &[(&str, &str)]| {
            let env: HashMap<String, OsString> = env.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
            after_crashes(|name| env.get(name).cloned()).is_some()
        };
        assert!(said(&[]));
        assert!(said(&[("LARP_SHADER_OPT", "1279")]), "the others are still left out");
        assert!(!said(SHADERS), "all of them are the player's own");
        assert!(!said(&[(SWITCH, "0")]), "none is given at any start");
    }

    /// A relaunched larp finds what the one before it set.
    #[test]
    fn values_given_by_the_larp_before_are_not_the_players() {
        let names = all().iter().map(|(n, _)| *n).collect::<Vec<_>>().join(",");
        let mut env = all();
        env.push((GIVEN, &names));
        assert_eq!(with(&env, Part::All).set, all());
        let c = with(&env, Part::Shaders);
        assert_eq!(c.set, SHADERS);
        assert_eq!(c.remove, RUNTIME.iter().map(|o| o.0).collect::<Vec<_>>());
        for part in [Part::AfterCrashes, Part::Nothing] {
            let c = with(&env, part);
            assert!(c.set.is_empty());
            assert_eq!(c.remove.len(), all().len());
        }
        // One the player changed since is the player's, though its name is still there.
        for changed in ["0", "", "1023"] {
            env.iter_mut().find(|v| v.0 == "LARP_SHADER_OPT").expect("in the set").1 = changed;
            for part in [Part::All, Part::Shaders, Part::AfterCrashes, Part::Nothing] {
                let c = with(&env, part);
                assert!(c.set.iter().all(|o| o.0 != "LARP_SHADER_OPT"), "{changed:?} {part:?}");
                assert!(!c.remove.contains(&"LARP_SHADER_OPT"), "{changed:?} {part:?}");
            }
        }
        // One the player had set is in the environment and not among the names.
        let env = [("LARP_OPT_DRAW_BIND", "0"), (GIVEN, "LARP_DEFER_LISTS")];
        assert!(with(&env, Part::Nothing).remove.iter().all(|n| *n != "LARP_OPT_DRAW_BIND"));
    }

    #[test]
    fn each_option_is_there_once_and_in_the_documentation() {
        let docs = include_str!("../../../docs/environment-variables.md");
        let mut names: Vec<_> = all().iter().map(|o| o.0).collect();
        names.push(SWITCH);
        for name in &names {
            assert!(docs.contains(&format!("| `{name}` |")), "{name}");
        }
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }
}
