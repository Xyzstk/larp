//! The title's frame reset, asked for only when it can run to its end.
//!
//! The reset makes the title's targets, pools and passes again: a loop of 48
//! callbacks the render thread runs at a frame's end when the request byte is
//! up. An option of the settings that the title takes this way
//! (`larp_game::settings::When::Reset`), the upscaler and its render size
//! ([`crate::dlss`]) all need it while the title runs. Two things make such a
//! reset end the title:
//!
//! - **The thread that raises the request.** The render thread tests the byte
//!   twice at a frame's end, before and after it lets the update thread go
//!   on. A request found only at the second test runs the reset while the
//!   update thread builds the next frame, which is then recorded with
//!   pointers the reset freed. The title's settings manager raises the byte
//!   on the update side, right where that thread has gone on, when it is
//!   given a change of its restart list. So the byte is taken back there
//!   ([`handing_over`]) and raised by the render thread as it begins a frame,
//!   for as long as the manager holds the change back
//!   ([`frame_begins`]): the frame's end finds it at the first test.
//! - **A pass whose objects are not there.** One of the callbacks makes a
//!   pass's states again from its render target and its effect, and reads
//!   through both without a look. With either missing the request waits
//!   ([`State::holds_off`]), as it does while a reset runs or is held off by
//!   the title. For a reset the title asks for itself, the callback is left
//!   out ([`pass_may_run`]): the pass keeps the states its last run made, which
//!   depend on the target's format and not on its size.
//!
//! `LARP_RESET_GUARD=0` leaves the request where the title raises it and the
//! callback as it is.

use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// Addresses in the mapped title of what is read and written here
/// (`larp_game::hooks::ResetState`).
#[derive(Clone, Copy, Debug)]
pub struct Places {
    /// The request, a byte: 1 has the render thread run the reset.
    pub request: usize,
    /// The reset loop's two bytes: 1 while its callbacks run, and 1 for a
    /// reset that runs them without the loop's lock.
    pub running: usize,
    pub forced: usize,
    /// How many hold the loop off (a u32): it runs only at 0.
    pub blockers: usize,
    /// The pointers to the pass's render target and to its effect.
    pub target: usize,
    pub effect: usize,
}

/// What the title's frame reset stands at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    running: u8,
    forced: u8,
    blockers: u32,
    target: usize,
    effect: usize,
}

/// Why the title is not asked for its frame reset now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Hold {
    Running = 1,
    Forced,
    Blocked,
    NoTarget,
    NoEffect,
}

impl Hold {
    fn says(self) -> &'static str {
        match self {
            Hold::Running => "one runs now",
            Hold::Forced => "the title runs one without its lock",
            Hold::Blocked => "the title holds its resets off",
            Hold::NoTarget => "the render target of a pass it makes again is not there",
            Hold::NoEffect => "the effect of a pass it makes again is not there",
        }
    }
}

impl State {
    fn holds_off(self) -> Option<Hold> {
        if self.running != 0 {
            Some(Hold::Running)
        } else if self.forced != 0 {
            Some(Hold::Forced)
        } else if self.blockers != 0 {
            Some(Hold::Blocked)
        } else if self.target == 0 {
            Some(Hold::NoTarget)
        } else if self.effect == 0 {
            Some(Hold::NoEffect)
        } else {
            None
        }
    }

    /// The pass's callback reads through both.
    fn pass_may_run(self) -> bool {
        self.target != 0 && self.effect != 0
    }
}

impl Places {
    /// # Safety
    /// The addresses are those of the title's globals in its mapped image,
    /// each aligned for its kind, or of memory laid out the same.
    unsafe fn state(&self) -> State {
        // SAFETY: by contract; the title writes them on its own threads, so
        // each is read once and none is followed.
        unsafe {
            State {
                running: (self.running as *const u8).read_volatile(),
                forced: (self.forced as *const u8).read_volatile(),
                blockers: (self.blockers as *const u32).read_volatile(),
                target: (self.target as *const usize).read_volatile(),
                effect: (self.effect as *const usize).read_volatile(),
            }
        }
    }

    /// [`handing_over`].
    ///
    /// # Safety
    /// As [`Self::state`]; `restart_flag` is the address of the manager's
    /// restart-pending byte.
    unsafe fn hand_over<R>(&self, restart_flag: usize, set: impl FnOnce() -> R) -> R {
        // SAFETY: by contract.
        let up = || unsafe { (self.request as *const u8).read_volatile() != 0 };
        let before = up();
        let result = set();
        // SAFETY: by contract.
        let held_back = unsafe { (restart_flag as *const u8).read_volatile() != 0 };
        // A request that was up already is somebody else's.
        if held_back && !before && up() {
            // SAFETY: by contract: a byte the title only sets and tests.
            unsafe { (self.request as *mut u8).write_volatile(0) };
        }
        result
    }

    /// [`frame_begins`]: whether the request was raised, or why it waits.
    ///
    /// # Safety
    /// As [`Self::hand_over`]; `restart_flag` may be 0 for no manager yet.
    unsafe fn begin_frame(&self, asked: bool, restart_flag: usize) -> Result<bool, Hold> {
        // SAFETY: by contract.
        let held_back = restart_flag != 0 && unsafe { (restart_flag as *const u8).read_volatile() != 0 };
        if !asked && !held_back {
            return Ok(false);
        }
        // SAFETY: by contract.
        if let Some(hold) = unsafe { self.state() }.holds_off() {
            return Err(hold);
        }
        // SAFETY: by contract: the byte the title's own code sets to 1.
        unsafe { (self.request as *mut u8).write_volatile(1) };
        Ok(true)
    }
}

static PLACES: OnceLock<Places> = OnceLock::new();
/// The restart-pending byte of the title's settings manager, once a change
/// was handed to it; 0 before.
static RESTART_FLAG: AtomicUsize = AtomicUsize::new(0);

/// Whether the title's frame reset is guarded (`LARP_RESET_GUARD`, on unless
/// an off word). Read once.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::asked("LARP_RESET_GUARD").unwrap_or(true))
}

/// Guards the title's frame reset from here on. Call it once the render
/// thread's frames call [`frame_begins`]: a request taken back in
/// [`handing_over`] is raised nowhere else.
///
/// # Safety
/// The addresses are those of the title's globals in its mapped image, each
/// aligned for its kind, and stay mapped.
pub unsafe fn placed(places: Places) {
    let _ = PLACES.set(places);
}

/// Whether the title can be asked for its frame reset now; always where it is
/// not guarded.
pub fn ready() -> bool {
    // SAFETY: the addresses are `placed`'s.
    PLACES.get().is_none_or(|p| unsafe { p.state() }.holds_off().is_none())
}

/// Calls `set`, which hands the title's settings manager a change on the
/// title's update side. Where the manager holds it back for the frame reset
/// (`restart_flag`, the address of its restart-pending byte), the request it
/// raises there is taken back, and the render thread raises it
/// ([`frame_begins`]).
///
/// # Safety
/// `restart_flag` is the address of that byte, which stays mapped.
pub unsafe fn handing_over<R>(restart_flag: usize, set: impl FnOnce() -> R) -> R {
    let Some(places) = PLACES.get() else { return set() };
    // Release: pairs with the Acquire load in `frame_begins`, which reads the
    // byte at this address. Stored first: a request taken back always has a
    // frame that finds the byte.
    RESTART_FLAG.store(restart_flag, Release);
    // SAFETY: the addresses are `placed`'s; the byte is the caller's.
    unsafe { places.hand_over(restart_flag, set) }
}

/// The title's render thread begins a frame: raises the request for its frame
/// reset if the layer wants one (`asked`) or the title's settings manager
/// holds a change back for it, as soon as the reset can run to its end.
/// False where the reset is not guarded: the caller raises its own then.
pub fn frame_begins(asked: bool) -> bool {
    let Some(places) = PLACES.get() else { return false };
    static HELD: AtomicU32 = AtomicU32::new(0);
    // SAFETY: the addresses are `placed`'s and `handing_over`'s.
    let hold = unsafe { places.begin_frame(asked, RESTART_FLAG.load(Acquire)) }.err();
    let was = HELD.load(Relaxed);
    let now = hold.map_or(0, |h| h as u32);
    if was != now {
        HELD.store(now, Relaxed);
        match hold {
            Some(hold) => tracing::info!(
                because = hold.says(),
                "frame reset: a changed setting waits for it, tried again at each frame"
            ),
            None => tracing::info!("frame reset: nothing holds it off any more"),
        }
    }
    true
}

/// At the entry of the reset's callback that makes a pass's states again from
/// its render target and its effect: whether it may run. Without either it
/// would read through a null pointer.
pub fn pass_may_run() -> bool {
    // SAFETY: the addresses are `placed`'s.
    let Some(state) = PLACES.get().map(|p| unsafe { p.state() }) else { return true };
    if state.pass_may_run() {
        return true;
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            target = state.target != 0,
            effect = state.effect != 0,
            "frame reset: a pass is not made again, its render target or its effect is not there; it keeps the states it \
             had (said once)"
        );
    });
    false
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{Hold, Places, State};

    /// The title's globals, in memory of the test's own, all as between two
    /// resets of a started title.
    struct Title {
        words: Box<[AtomicU64; 8]>,
    }

    impl Title {
        fn new() -> Self {
            let title = Self { words: Box::new([const { AtomicU64::new(0) }; 8]) };
            title.words[4].store(0x2_0000_1000, Relaxed);
            title.effect(0x2_0000_2000);
            title
        }

        fn effect(&self, pointer: u64) {
            self.words[5].store(pointer, Relaxed);
        }

        fn places(&self) -> Places {
            let at = |i: usize| self.words.as_ptr() as usize + i * 8;
            Places { request: at(0), running: at(1), forced: at(2), blockers: at(3), target: at(4), effect: at(5) }
        }

        /// The address of the manager's restart-pending byte.
        fn restart_flag(&self) -> usize {
            self.words.as_ptr() as usize + 6 * 8
        }

        fn byte(&self, at: usize) -> u8 {
            // SAFETY: an address inside `words`.
            unsafe { (at as *const u8).read_volatile() }
        }

        fn put(&self, at: usize, value: u8) {
            // SAFETY: an address inside `words`, on this thread only.
            unsafe { (at as *mut u8).write_volatile(value) }
        }
    }

    const STEADY: State = State { running: 0, forced: 0, blockers: 0, target: 1, effect: 1 };

    #[test]
    fn a_reset_is_held_off_by_another_by_the_title_and_by_a_pass_without_its_objects() {
        assert_eq!(STEADY.holds_off(), None);
        for (state, hold) in [
            (State { running: 1, ..STEADY }, Hold::Running),
            (State { forced: 1, ..STEADY }, Hold::Forced),
            (State { blockers: 2, ..STEADY }, Hold::Blocked),
            (State { target: 0, ..STEADY }, Hold::NoTarget),
            (State { effect: 0, ..STEADY }, Hold::NoEffect),
        ] {
            assert_eq!(state.holds_off(), Some(hold));
        }
    }

    #[test]
    fn the_pass_is_left_out_only_without_its_target_or_its_effect() {
        assert!(STEADY.pass_may_run());
        // The reset itself is under way when the callback asks.
        assert!(State { running: 1, forced: 1, ..STEADY }.pass_may_run());
        assert!(!State { target: 0, ..STEADY }.pass_may_run());
        assert!(!State { effect: 0, ..STEADY }.pass_may_run());
    }

    /// The manager raises the request on the update side; it is down again
    /// before that thread goes on, and the render thread's next frame raises
    /// it, until the reset has taken the change.
    #[test]
    fn a_change_held_back_for_the_reset_is_asked_for_by_the_render_thread() {
        let title = Title::new();
        let (p, flag) = (title.places(), title.restart_flag());
        // SAFETY: the test's own memory, here and below.
        let given = unsafe {
            p.hand_over(flag, || {
                title.put(flag, 1);
                title.put(p.request, 1);
                7
            })
        };
        assert_eq!(given, 7, "what the set answers");
        assert_eq!(title.byte(p.request), 0, "not raised by the update thread");
        assert_eq!(unsafe { p.begin_frame(false, flag) }, Ok(true));
        assert_eq!(title.byte(p.request), 1);
        // The reset has run: the change is committed, the request down.
        title.put(p.request, 0);
        title.put(flag, 0);
        assert_eq!(unsafe { p.begin_frame(false, flag) }, Ok(false));
        assert_eq!(title.byte(p.request), 0, "one reset, not one a frame");
    }

    #[test]
    fn a_request_that_is_not_of_the_change_stays() {
        let title = Title::new();
        let (p, flag) = (title.places(), title.restart_flag());
        // Up before the change came.
        title.put(p.request, 1);
        // SAFETY: the test's own memory, here and below.
        unsafe { p.hand_over(flag, || title.put(flag, 1)) };
        assert_eq!(title.byte(p.request), 1);
        // The manager took the change at once: nothing of it waits for a
        // reset, so whoever raised the request meanwhile keeps it.
        title.put(p.request, 0);
        title.put(flag, 0);
        unsafe { p.hand_over(flag, || title.put(p.request, 1)) };
        assert_eq!(title.byte(p.request), 1);
    }

    #[test]
    fn a_request_waits_until_the_pass_has_its_objects() {
        let title = Title::new();
        title.effect(0);
        let (p, flag) = (title.places(), title.restart_flag());
        for (asked, held_back) in [(true, 0), (false, 1)] {
            title.put(flag, held_back);
            // SAFETY: the test's own memory.
            assert_eq!(unsafe { p.begin_frame(asked, flag) }, Err(Hold::NoEffect));
            assert_eq!(title.byte(p.request), 0);
        }
        title.effect(0x2_0000_2000);
        // SAFETY: the test's own memory; no manager known yet.
        assert_eq!(unsafe { p.begin_frame(true, 0) }, Ok(true));
        assert_eq!(title.byte(p.request), 1);
    }
}
