//! A request can arrive before the first host device. Only explicit off or a
//! successful start is final; probing early must not disable later calls.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    Workers,
    Adaptive,
}

impl Mode {
    pub(super) const WORDS: &[&str] =
        &["1", "on", "true", "yes", "0", "off", "false", "no", "auto"];

    pub(super) fn from_word(word: Option<&str>) -> Option<Self> {
        match word {
            Some("1" | "on" | "true" | "yes") => Some(Self::Workers),
            Some("auto") => Some(Self::Adaptive),
            _ => None,
        }
    }
}

pub(super) fn active(
    decided: &OnceLock<bool>,
    requested: impl FnOnce() -> Option<Mode>,
    host_ready: impl FnOnce() -> bool,
    start: impl FnOnce(Mode),
) -> bool {
    if let Some(&answer) = decided.get() {
        return answer;
    }
    let Some(mode) = requested() else {
        return *decided.get_or_init(|| false);
    };
    if !host_ready() {
        return false;
    }
    *decided.get_or_init(|| {
        start(mode);
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn early_probe_does_not_spoil_either_opt_in() {
        for mode in [Mode::Workers, Mode::Adaptive] {
            let state = OnceLock::new();
            assert!(!active(
                &state,
                || Some(mode),
                || false,
                |_| panic!("started too early")
            ));
            assert!(state.get().is_none());
            let starts = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        assert!(active(
                            &state,
                            || Some(mode),
                            || true,
                            |actual| {
                                assert_eq!(actual, mode);
                                starts.fetch_add(1, Ordering::Relaxed);
                            }
                        ))
                    });
                }
            });
            assert_eq!(starts.load(Ordering::Relaxed), 1);
            assert!(active(
                &state,
                || panic!("read mode twice"),
                || panic!("probed twice"),
                |_| panic!("started twice")
            ));
        }
    }

    #[test]
    fn off_never_probes_or_starts() {
        let state = OnceLock::new();
        assert!(!active(
            &state,
            || None,
            || panic!("probed despite off"),
            |_| panic!("started despite off")
        ));
        assert!(!active(
            &state,
            || panic!("read mode twice"),
            || panic!("probed despite off"),
            |_| panic!("started despite off")
        ));
    }

    #[test]
    fn only_explicit_opt_in_enables_the_recorder() {
        for word in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("no"),
            Some("not-a-mode"),
        ] {
            assert_eq!(Mode::from_word(word), None);
        }
        for word in ["1", "on", "true", "yes"] {
            assert_eq!(Mode::from_word(Some(word)), Some(Mode::Workers));
        }
        assert_eq!(Mode::from_word(Some("auto")), Some(Mode::Adaptive));
    }
}
