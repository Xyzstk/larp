//! What `LARP_PIPELINE_GRACE_MS` says: which draws stay out while their pipeline
//! is being made, instead of holding the frame.
//!
//! By default those the title is known to make again in every frame
//! ([`redraws`], `make::Pending::redrawn`), for as long as the making takes
//! (`make::skip_until_made`); `0` has them wait as every other draw does.
//!
//! A number of milliseconds adds a grace window for all other non-lasting
//! graphics pipelines that missed the frame's wait budget.
//!
//! Ported from larp-frontier / larp-more-better v0.6.3 (`viking_drop.rs`, by
//! CuddlyBlanket, GPL-3.0-or-later), as carried in Amelo32's fork (`frontier`
//! branch). There it is on by default; here the window is opt-in, because this title
//! build waits for every pipeline (`make::waits_for_all`): dropping work the
//! title sets up once and carries across frames left hair and lighting wrong.
//!
//! Under a wait budget, a pipeline that missed it is skipped for the rest of
//! that frame, and every later frame waits in full for it (`make::budgeted_wait`,
//! #335). With a window, later frames keep spending only the budget and leaving
//! the draw out, until the background workers have made it, or until the window
//! is used up: at least [`FRAMES`] distinct frames and the window's time, or the
//! window times [`CEILING`] whatever the frames. Then the next ask waits in full
//! (a draw the title makes only once, left out before that, is not made again).
//!
//! Each Pending allocates its Grace state only on the first enabled missed budget.
//! The state is guarded by its own lock.
//! No shared table or global cap is needed.

use std::sync::OnceLock;
use std::time::Duration;

/// The switch: the window in milliseconds; unset, empty, `0` or not a number is no window.
pub(crate) const SWITCH: &str = "LARP_PIPELINE_GRACE_MS";

/// Distinct title frames a pipeline must have lost draws in before its window
/// can be used up (with the window's time passed as well).
pub(crate) const FRAMES: u32 = 8;

/// The window times this, in time alone, ends a pipeline's grace whatever the frames.
const CEILING: u32 = 10;

/// The frame budget the window implies where none is set or defaulted.
pub(crate) const IMPLIED_BUDGET: Duration = Duration::from_millis(1);

fn parse(raw: Option<&std::ffi::OsStr>) -> Option<Duration> {
    let ms = larp_core::switch::number_in::<u64>(SWITCH, raw)?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// The window, if the switch sets one. Read once; logged by `make::pipeline_wait_budget`,
/// which knows whether a budget makes it take effect.
pub(crate) fn window() -> Option<Duration> {
    static WINDOW: OnceLock<Option<Duration>> = OnceLock::new();
    *WINDOW.get_or_init(|| parse(std::env::var_os(SWITCH).as_deref()))
}

/// What the budget is, given the one set or defaulted (`given`), whether
/// `LARP_PIPELINE_WAIT_MS` was set to a value (`set`, `0` included) and whether
/// the window is on: the window implies [`IMPLIED_BUDGET`] only where nothing
/// was set and nothing defaulted (so an Arc's 8 ms default stays).
pub(crate) fn budget(given: Option<Duration>, set: bool, window_on: bool) -> Option<Duration> {
    given.or_else(|| (window_on && !set).then_some(IMPLIED_BUDGET))
}

/// What the first draw left out by default waits in its frame where no wait budget is set
/// or defaulted. The pipelines waited for in play in 20 players' runs came from their
/// blob in 10 ms on average: most make the frame that asks for them.
const FIRST_WAIT: Duration = Duration::from_millis(16);

fn parse_redraws(raw: Option<&std::ffi::OsStr>) -> bool {
    use larp_core::switch::{on_off, unquoted};
    raw.and_then(std::ffi::OsStr::to_str).and_then(|text| on_off(unquoted(text))) != Some(false)
}

/// Whether draws the title makes again in every frame are left out while their pipeline is
/// being made: unless the switch is `0`.
pub(crate) fn redraws() -> bool {
    parse_redraws(std::env::var_os(SWITCH).as_deref())
}

/// The first wait of those draws, with [`redraws`] in `on` and `given` and `set` as for
/// [`budget`]; `None` if they wait in full, also with `LARP_PIPELINE_WAIT_MS=0`, which asks
/// for just that.
pub(crate) fn redraw_budget(on: bool, given: Option<Duration>, set: bool) -> Option<Duration> {
    if !on {
        return None;
    }
    given.or_else(|| (!set).then_some(FIRST_WAIT))
}

/// One pipeline's window: when it first lost a draw (ms, `crate::host::now_ms`) and
/// the distinct frames it lost draws in, up to [`FRAMES`] (`seen[..frames]`). Each
/// frame counts once however late its miss is reported, so waits that end out of
/// order cannot count a frame twice.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct State {
    generation: u64,
    first_ms: Option<u64>,
    seen: [u64; FRAMES as usize],
    frames: u32,
}

/// The window which authorized this bounded wait; late completions may only
/// publish into that window. First-ever waits need no lock or Grace allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ticket(u64);

impl Ticket {
    pub(crate) const FIRST: Self = Self(0);
}

fn used_up(state: &State, now_ms: u64, window: Duration) -> bool {
    let Some(first) = state.first_ms else { return false };
    let passed = now_ms.saturating_sub(first);
    let window_ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
    (passed >= window_ms && state.frames >= FRAMES)
        || passed >= window_ms.saturating_mul(u64::from(CEILING))
}

/// [`State`] behind a lock of its own, taken only while the window is on and never
/// held through a compile or a wait, so a start-over and a first miss on another
/// thread cannot interleave (a cleared count under a newer window's start).
#[derive(Debug, Default)]
pub(crate) struct Grace(std::sync::Mutex<State>);

impl Grace {
    pub(crate) const fn new() -> Self {
        Self(std::sync::Mutex::new(State { generation: 0, first_ms: None, seen: [0; FRAMES as usize], frames: 0 }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A miss still belongs to the window which authorized its budgeted wait.
    /// It counts before expiry is observed, but cannot reopen a closed window.
    pub(crate) fn lost_for(&self, ticket: Ticket, frame: u64, now_ms: u64) {
        let mut state = self.state();
        // Compare and publish under the same lock as expiry. Never issue or
        // accept the saturated terminal generation (no possible ticket reuse).
        if state.generation != ticket.0 || state.generation == u64::MAX {
            return;
        }
        state.first_ms.get_or_insert(now_ms);
        let counted = state.frames as usize;
        if counted < state.seen.len() && !state.seen[..counted].contains(&frame) {
            state.seen[counted] = frame;
            state.frames += 1;
        }
    }

    /// Returns the ticket for a pipeline still within `window` at `now_ms`. One used up
    /// starts over (so its next ask waits in full); one that never lost a draw
    /// is not within.
    pub(crate) fn ticket(&self, now_ms: u64, window: Duration) -> Option<Ticket> {
        let mut state = self.state();
        state.first_ms?;
        if used_up(&state, now_ms, window) {
            *state = State { generation: state.generation.saturating_add(1), ..State::default() };
            return None;
        }
        Some(Ticket(state.generation))
    }

    #[cfg(test)]
    fn within(&self, now_ms: u64, window: Duration) -> bool {
        self.ticket(now_ms, window).is_some()
    }

    #[cfg(test)]
    pub(crate) fn lost(&self, frame: u64, now_ms: u64) {
        let ticket = Ticket(self.state().generation);
        self.lost_for(ticket, frame, now_ms);
    }

    #[cfg(test)]
    fn frames(&self) -> u32 {
        self.state().frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Duration = Duration::from_millis(3000);

    #[test]
    fn the_window_is_off_unless_the_switch_names_milliseconds() {
        assert_eq!(parse(None), None);
        let of = |text: &str| parse(Some(text.as_ref()));
        for off in ["", "on", "0", " 0 ", "\"0\"", "-1"] {
            assert_eq!(of(off), None, "{off:?}");
        }
        // Quoted, as `set LARP_PIPELINE_GRACE_MS="3000"` stores it.
        for on in ["3000", " 3000 ", "\"3000\""] {
            assert_eq!(of(on), Some(W), "{on:?}");
        }
    }

    #[test]
    fn the_budget_is_implied_only_where_none_is_set_or_defaulted() {
        let arc = Some(Duration::from_millis(8));
        assert_eq!(budget(None, false, true), Some(IMPLIED_BUDGET));
        assert_eq!(budget(None, false, false), None);
        assert_eq!(budget(None, true, true), None, "LARP_PIPELINE_WAIT_MS=0 keeps the unbounded wait");
        assert_eq!(budget(arc, false, true), arc, "an Arc's default stays");
        assert_eq!(budget(Some(Duration::from_millis(16)), true, true), Some(Duration::from_millis(16)));
    }

    #[test]
    fn redrawn_draws_stay_out_unless_the_switch_is_off() {
        let of = |text: &str| parse_redraws(Some(text.as_ref()));
        assert!(parse_redraws(None));
        for on in ["", " ", "3000", "\"3000\"", "1", "on", "soon"] {
            assert!(of(on), "{on:?}");
        }
        for off in ["0", " 0 ", "\"0\"", "off", "no"] {
            assert!(!of(off), "{off:?}");
        }
    }

    #[test]
    fn redrawn_draws_have_a_first_wait_unless_a_full_one_is_asked_for() {
        let ms = Duration::from_millis;
        assert_eq!(redraw_budget(true, None, false), Some(ms(16)));
        assert_eq!(redraw_budget(true, Some(ms(8)), false), Some(ms(8)), "an Arc's default stays");
        assert_eq!(redraw_budget(true, Some(ms(12)), true), Some(ms(12)));
        assert_eq!(redraw_budget(true, None, true), None, "LARP_PIPELINE_WAIT_MS=0 is the full wait");
        for given in [None, Some(ms(8))] {
            assert_eq!(redraw_budget(false, given, false), None, "LARP_PIPELINE_GRACE_MS=0");
        }
    }

    fn lost_in(g: &Grace, frames: std::ops::Range<u64>, at: u64) {
        for f in frames {
            g.lost(f, at);
        }
    }

    #[test]
    fn the_window_needs_both_its_time_and_its_frames() {
        let g = Grace::new();
        assert!(!g.within(0, W), "never lost: not within");
        lost_in(&g, 0..u64::from(FRAMES), 1000);
        assert!(g.within(3999, W));
        assert!(!g.within(4000, W));
        let few = Grace::new();
        lost_in(&few, 0..u64::from(FRAMES - 1), 1000);
        assert!(few.within(1000 + 29_999, W), "time alone does not use it up in long frames");
    }

    #[test]
    fn the_ceiling_ends_the_window_whatever_the_frames() {
        let g = Grace::new();
        g.lost(5, 0);
        assert!(g.within(30_000 - 1, W));
        assert!(!g.within(30_000, W));
    }

    #[test]
    fn a_frame_counts_once_however_many_draws_it_loses() {
        let g = Grace::new();
        g.lost(10, 0);
        g.lost(10, 1);
        g.lost(10, 2);
        assert_eq!(g.frames(), 1);
        g.lost(11, 3);
        g.lost(13, 4);
        assert_eq!(g.frames(), 3);
        assert_eq!(g.state().first_ms, Some(0), "the window runs from the first lost draw");
    }

    #[test]
    fn a_miss_racing_a_start_over_is_cleared_or_opens_the_next_window() {
        // A start-over and another thread's miss, in either order (raced many times):
        // either the miss landed in the old window and the start-over cleared it all
        // (the next ask waits in full), or it opened the new window with its frame counted.
        for _ in 0..64 {
            let g = std::sync::Arc::new(Grace::new());
            lost_in(&g, 0..u64::from(FRAMES), 0);
            let (expire, miss) = (std::sync::Arc::clone(&g), std::sync::Arc::clone(&g));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let (b1, b2) = (std::sync::Arc::clone(&barrier), std::sync::Arc::clone(&barrier));
            let a = std::thread::spawn(move || { b1.wait(); expire.within(3000, W) });
            let b = std::thread::spawn(move || { b2.wait(); miss.lost(100, 3000) });
            assert!(!a.join().unwrap(), "the old window was used up");
            b.join().unwrap();
            let state = g.state();
            assert_eq!(state.generation, 1);
            assert!(
                state.first_ms.is_none() && state.frames == 0
                    || (state.first_ms == Some(3000) && state.frames == 1 && state.seen[0] == 100),
                "{state:?}"
            );
        }
        // A new window after a start-over: frame-counted from its first miss.
        let g = Grace::new();
        lost_in(&g, 0..u64::from(FRAMES), 0);
        assert!(!g.within(3000, W));
        lost_in(&g, 100..100 + u64::from(FRAMES) - 1, 3000);
        assert!(g.within(6000, W), "seven distinct frames are not enough");
        g.lost(200, 6000);
        assert!(!g.within(6000, W), "the eighth ends it once the time has passed");
        g.lost(300, 10_000);
        assert!(g.within(10_000 + 29_999, W));
        assert!(!g.within(10_000 + 30_000, W), "the ceiling ends a window with one frame");
    }

    #[test]
    fn a_miss_reported_after_the_window_ran_out_does_not_renew_it() {
        // within passes before the window's time is up, the budgeted wait ends past
        // it, and lost reports the miss: the next ask must wait in full.
        // All eight frames counted, within passes just before the time is up.
        let g = Grace::new();
        lost_in(&g, 0..u64::from(FRAMES), 0);
        assert!(g.within(2999, W));
        g.lost(100, 3001);
        assert!(!g.within(3001, W), "eight frames and the time: used up, no new window");
        // The same at the ceiling, with one frame.
        let g = Grace::new();
        g.lost(5, 0);
        assert!(g.within(29_999, W));
        g.lost(6, 30_001);
        assert!(!g.within(30_001, W), "past the ceiling: used up, no new window");
    }

    #[test]
    fn a_wait_started_before_expiry_cannot_open_another_window() {
        let g = Grace::new();
        lost_in(&g, 0..u64::from(FRAMES), 0);
        // A qualifies before expiry. While A is waiting, B chooses a full wait.
        let a = g.ticket(2999, W).unwrap();
        assert_eq!(g.ticket(3000, W), None);
        g.lost_for(a, 100, 3001);
        assert_eq!(g.ticket(3002, W), None, "A's completion must not renew the window");
        assert_eq!(g.frames(), 0);
        // A concurrent first-ever wait, already under way before our first miss,
        // has the distinguished first ticket and must not reopen the window either.
        g.lost_for(Ticket::FIRST, 101, 3003);
        assert_eq!(g.ticket(3004, W), None);
        assert_eq!(g.frames(), 0);
    }

    #[test]
    fn a_frame_reported_late_counts_once() {
        // Frame 10's second wait ends after frame 11's: 10, 11, 10, then 12-16 is
        // seven distinct frames, not eight. Past the window's time, below the ceiling.
        let g = Grace::new();
        for frame in [10, 11, 10, 12, 13, 14, 15, 16] {
            g.lost(frame, 0);
        }
        assert_eq!(g.frames(), 7);
        assert!(g.within(3000, W), "seven distinct frames keep the window");
        g.lost(16, 3000);
        assert!(g.within(3000, W));
        g.lost(17, 3000);
        assert!(!g.within(3000, W), "the eighth distinct frame ends it");
        // The count stops at FRAMES; later frames change nothing.
        let full = Grace::new();
        lost_in(&full, 0..u64::from(FRAMES) + 5, 0);
        assert_eq!(full.frames(), FRAMES);
        assert!(full.within(29_999, Duration::from_millis(30_000)), "the time still has to pass");
    }

    #[test]
    fn a_used_up_window_starts_over_and_waits_in_full_once() {
        let g = Grace::new();
        lost_in(&g, 0..u64::from(FRAMES), 0);
        assert!(!g.within(3000, W));
        assert!(!g.within(3001, W), "stays out of the window until it loses a draw again");
        g.lost(100, 5000);
        assert!(g.within(5001, W), "a later miss opens a fresh window");
    }
}
