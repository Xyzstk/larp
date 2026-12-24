//! What a list knows of a depth texture and its colour twin
//! (`crate::resource::Twin`): whether the two hold the same texels, so that
//! the next copy between them would change nothing.
//!
//! Known within one list only, and only from what that list records: nothing
//! of another list can run between two commands of one. It starts at
//! [`Sides::Unknown`] and goes back there at anything that is not known to
//! leave both alone.
//!
//! - Out of unordered access the depth texture is given its twin. While the
//!   title then only reads the depth texture, the copy back into the twin at
//!   the next entry into unordered access has nothing to bring. (A shader
//!   writes the twin only while the title has the texture in unordered
//!   access, so a write through a view picked by a computed index, which no
//!   list sees, does not fall in between.)
//! - Into unordered access the twin is given the depth texture. If no command
//!   at all was recorded until the title leaves unordered access again, the
//!   copy out has nothing to bring. Any command ends that, for the same views.
//!
//! With `LARP_TWIN_COPY_SKIP=1` such a copy is left out
//! (`crate::host::HostList::twin_in`, `twin_out`); with `count` it is recorded
//! and counted. Without either a list follows nothing of this: it reads its
//! own [`Mode`], a plain value, and goes on.

/// `LARP_TWIN_COPY_SKIP`, as a list is made with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Nothing is followed, and every copy is recorded.
    #[default]
    Off,
    /// Copies with nothing to bring are counted, and recorded.
    Count,
    /// Copies with nothing to bring are counted, and left out.
    Skip,
}

impl Mode {
    /// What the switch asks: off unless it says otherwise.
    pub(crate) fn asked() -> Self {
        static ASKED: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| Self::of(std::env::var_os("LARP_TWIN_COPY_SKIP").as_deref()))
    }

    fn of(value: Option<&std::ffi::OsStr>) -> Self {
        match value {
            Some(v) if v.to_str().is_some_and(|v| larp_core::switch::unquoted(v).eq_ignore_ascii_case("count")) => Self::Count,
            v if larp_core::switch::value_on("LARP_TWIN_COPY_SKIP", v) => Self::Skip,
            _ => Self::Off,
        }
    }

    /// Whether a list notes what it knows of the two sides.
    pub(crate) fn follows(self) -> bool {
        self != Self::Off
    }

    /// Invalidates remembered equality only when tracking is active.
    #[inline]
    pub(crate) fn forget(self, sides: &mut Sides) {
        if self.follows() {
            *sides = Sides::Unknown;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sides {
    /// They may differ.
    #[default]
    Unknown,
    /// Equal since the entry into unordered access, when the list had
    /// recorded this many commands.
    Entered(u64),
    /// Equal since the depth texture left unordered access for a layout that
    /// is only read.
    Left,
}

/// Where a barrier of the title's leaves the depth texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    UnorderedAccess,
    /// A layout nothing writes a texture in.
    ReadOnly,
    /// Any other, unknown ones included.
    Other,
}

impl Sides {
    /// A barrier of the title's on the depth texture, ahead of the twin copy it
    /// may ask for. `lost`: it gives up what the texture holds.
    pub(crate) fn barrier(self, lost: bool, after: After) -> Self {
        match self {
            _ if lost => Self::Unknown,
            Self::Left if after == After::Other => Self::Unknown,
            // (Out of unordered access, `left` has the last word.)
            sides => sides,
        }
    }

    /// Whether the twin holds what the copy into it would bring.
    pub(crate) fn enters_equal(self) -> bool {
        self == Self::Left
    }

    /// Whether the depth texture holds what the copy into it would bring.
    pub(crate) fn leaves_equal(self, commands: u64) -> bool {
        self == Self::Entered(commands)
    }

    /// The two were made equal, or were, as the texture left unordered access.
    pub(crate) fn left(after: After) -> Self {
        if after == After::ReadOnly { Self::Left } else { Self::Unknown }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_counts_or_skips() {
        let of = |v: &str| Mode::of(Some(std::ffi::OsStr::new(v)));
        assert_eq!([Mode::of(None), of(""), of("0"), of("off")], [Mode::Off; 4]);
        assert_eq!(
            [of("count"), of(" COUNT "), of("\"count\""), of(" \" COUNT \" ")],
            [Mode::Count; 4]
        );
        assert_eq!([of("1"), of("on"), of("\"1\"")], [Mode::Skip; 3]);
        assert_eq!(of("\"0\""), Mode::Off);
        assert_eq!([Mode::Off, Mode::Count, Mode::Skip].map(Mode::follows), [false, true, true]);
    }

    #[test]
    fn forgetting_sides_only_writes_when_following() {
        for mode in [Mode::Off, Mode::Count, Mode::Skip] {
            for before in [Sides::Unknown, Sides::Entered(7), Sides::Left] {
                let mut sides = before;
                mode.forget(&mut sides);
                assert_eq!(
                    sides,
                    if mode == Mode::Off { before } else { Sides::Unknown },
                    "{mode:?} {before:?}"
                );
            }
        }
    }

    #[test]
    fn only_reads_between_leaving_and_entering_leave_the_twin_current() {
        let left = Sides::left(After::ReadOnly);
        assert!(left.enters_equal());
        let read_twice = left.barrier(false, After::ReadOnly).barrier(false, After::ReadOnly);
        assert!(read_twice.barrier(false, After::UnorderedAccess).enters_equal());
        // Through a depth target, a copy's destination, an unknown layout.
        let written = left.barrier(false, After::Other).barrier(false, After::ReadOnly);
        assert!(!written.barrier(false, After::UnorderedAccess).enters_equal());
        assert!(!Sides::left(After::Other).enters_equal());
    }

    #[test]
    fn a_discard_ends_both() {
        assert_eq!(Sides::Left.barrier(true, After::ReadOnly), Sides::Unknown);
        assert_eq!(Sides::Left.barrier(true, After::UnorderedAccess), Sides::Unknown);
        assert_eq!(Sides::Entered(3).barrier(true, After::UnorderedAccess), Sides::Unknown);
    }

    #[test]
    fn any_command_in_unordered_access_asks_for_the_copy_out() {
        let entered = Sides::Entered(3).barrier(false, After::ReadOnly);
        assert!(entered.leaves_equal(3));
        assert!(!entered.leaves_equal(4));
        assert!(!entered.enters_equal());
        assert!(!Sides::Left.leaves_equal(3) && !Sides::Unknown.leaves_equal(0) && !Sides::Unknown.enters_equal());
    }
}
